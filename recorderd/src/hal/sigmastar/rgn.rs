//! The burn-in on the camera: [`osd`](super::osd) bitmaps shown through MI_RGN.
//!
//! Regions sit on the main streams only: the front's VPE channel 0 port 0 and the rear's DIVP
//! channel. The low-res streams stay clean (they feed the live view and the phone, where the
//! app draws its own overlay; a burned-in stamp there would be drawn twice).
//!
//! Drawing happens on a thread of its own: [`Osd::post`] never blocks the engine, and a frame
//! that arrives while the previous one is still drawing replaces it. The thread redraws only
//! when the text changes (once a second with the clock). A region's canvas only grows while
//! the burn-in settings stay the same (the date's width changes with the weekday), so a
//! region is recreated on growth or on a settings change, not every second.
//!
//! Regions must be gone before the channel they sit on is destroyed: [`Osd::suspend`] runs
//! before a channel stops and [`Osd::resume`] after it runs again. Any RGN failure only
//! loses the burn-in; recording goes on.
//!
//! The performance card ([`crate::perfcard`]) is a fifth region, on the front main stream
//! only, at the top left. A `perf-feed` thread follows perfd's live feed while
//! `burnin_performance` is on and posts each change of the card; the drawing thread redraws
//! only the card's fast cells (speed, timer, delta) at the GNSS rate, copying just those into
//! the region's canvas (`MI_RGN_GetCanvasInfo` / `MI_RGN_UpdateCanvas`). The stamp and the card
//! share one mailbox, each slot keeping only its newest value, so neither ever waits for or
//! drops the other. An RGN error on the card hides it for [`PERF_BACKOFF`] and touches
//! nothing else.

use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::api::{Api, check};
use super::osd::{self, Bitmap, Painted, PerfPainter, Rect, Scale};
use super::types::{
    ChnPort, RgnAttr, RgnBitmap, RgnChnAttr, RgnColor, RgnPalette, RgnSize, rgn_mod, rgn_pixfmt,
};
use crate::hal::{BurnIn, OverlayFrame};
use crate::perfcard::{Card, FeedConfig, FeedFlags};
use dtt_core::media::Camera;

/// After an RGN error on the performance card, it stays hidden this long.
pub const PERF_BACKOFF: Duration = Duration::from_secs(10);
/// Slot of the performance card (front only).
const PERF: usize = 4;

macro_rules! rgn_api {
    ($( $name:ident ( $($arg:ty),* ); )*) => {
        /// The MI_RGN functions, resolved apart from [`Api`] so that a library without them
        /// only costs the burn-in. Signatures after divinus `i6_rgn.h`.
        #[allow(non_snake_case)]
        struct RgnApi {
            $( $name: unsafe extern "C" fn($($arg),*) -> i32, )*
        }

        impl RgnApi {
            fn resolve(a: &Api) -> io::Result<Self> {
                Ok(Self {
                    $(
                        // SAFETY: the exported MI function of that name, with the C
                        // signature declared here.
                        $name: unsafe {
                            std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) -> i32>(
                                a.libs.need(stringify!($name))?,
                            )
                        },
                    )*
                })
            }
        }
    };
}

rgn_api! {
    MI_RGN_Init(*mut RgnPalette);
    MI_RGN_DeInit();
    MI_RGN_Create(u32, *const RgnAttr);
    MI_RGN_Destroy(u32);
    MI_RGN_AttachToChn(u32, *const ChnPort, *const RgnChnAttr);
    MI_RGN_DetachFromChn(u32, *const ChnPort);
    MI_RGN_SetBitMap(u32, *const RgnBitmap);
    MI_RGN_GetCanvasInfo(u32, *mut RgnCanvas);
    MI_RGN_UpdateCanvas(u32);
}

/// `MI_RGN_CanvasInfo_t`: the region's own buffer, mapped for the caller until
/// `MI_RGN_UpdateCanvas`. Layout as stock cardv uses it (its `mid_OSD_CleanWidget_Rgn` reads
/// the address at 8, width 12, height 16, stride 20, format 24; its MI trace shows the 64-bit
/// physical address at 0, e.g. `0cedb000 00000000 b5c1d000 280 50 140 3` for a 640×80 I4
/// region). The spare words only give a longer driver struct room; they are never read.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct RgnCanvas {
    phy: u64,
    virt: usize,
    size: RgnSize,
    stride: u32,
    pixfmt: u32,
    spare: [u32; 8],
}

// The camera's layout (armv7): what cardv's code reads.
#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(std::mem::offset_of!(RgnCanvas, virt) == 8);
    assert!(std::mem::offset_of!(RgnCanvas, size) == 12);
    assert!(std::mem::offset_of!(RgnCanvas, stride) == 20);
    assert!(std::mem::offset_of!(RgnCanvas, pixfmt) == 24);
};

impl RgnCanvas {
    /// Whether the driver's answer describes the `w`×`h` ARGB4444 region recorderd made; the
    /// canvas is written only then.
    fn fits(&self, w: u32, h: u32) -> bool {
        self.virt != 0
            && self.virt.is_multiple_of(4)
            && (self.size.w, self.size.h) == (w, h)
            && self.pixfmt == rgn_pixfmt::ARGB4444
            && self.stride >= w * 2
            && self.stride <= w * 2 + 64
            && self.stride.is_multiple_of(4)
    }
}

/// What each canvas buffer of the performance card still lacks. Every paint is a generation
/// with the rectangles it changed; a buffer (known by its physical address: the mapping moves
/// between calls) gets what changed since it was last written, or everything when that is no
/// longer known. Right for one buffer per region (what cardv's trace shows) and for more.
#[derive(Debug, Default)]
struct CanvasLog {
    paints: u64,
    log: std::collections::VecDeque<(u64, Vec<Rect>)>,
    written: Vec<(u64, u64)>,
}

impl CanvasLog {
    const KEEP: usize = 8;

    /// A paint changed `rects`.
    fn record(&mut self, rects: &[Rect]) {
        self.paints += 1;
        self.log.push_back((self.paints, rects.to_vec()));
        while self.log.len() > Self::KEEP {
            self.log.pop_front();
        }
    }

    /// What buffer `phy` needs to show the newest paint (`None`: all of it).
    fn needs(&self, phy: u64) -> Option<Vec<Rect>> {
        let (_, last) = *self.written.iter().find(|(p, _)| *p == phy)?;
        let oldest = self.log.front().map_or(self.paints + 1, |(g, _)| *g);
        if last + 1 < oldest {
            return None;
        }
        Some(
            self.log
                .iter()
                .filter(|(g, _)| *g > last)
                .flat_map(|(_, r)| r.iter().copied())
                .collect(),
        )
    }

    /// Buffer `phy` now shows the newest paint.
    fn wrote(&mut self, phy: u64) {
        self.written.retain(|(p, _)| *p != phy);
        self.written.push((phy, self.paints));
        if self.written.len() > 4 {
            self.written.remove(0);
        }
    }
}

/// Where a card sits in the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    BottomLeft,
    BottomRight,
    TopLeft,
    TopRight,
}

/// One region: a card on one channel.
#[derive(Debug)]
struct Slot {
    handle: u32,
    dest: ChnPort,
    anchor: Anchor,
    /// Canvas size while the region exists.
    size: Option<(u32, u32)>,
    /// The settings the region was made for.
    made_for: Option<BurnIn>,
    /// Whether it was placed for a mirroring channel ([`Target::mirror`]).
    mirrored: bool,
}

/// A camera's output: what its regions attach to and the frame they sit in.
#[derive(Debug, Clone, Copy)]
pub struct Target {
    /// Channel and port.
    pub dest: ChnPort,
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// The channel mirrors its output after the regions are blended (the rear DIVP with
    /// `rear_mirror`, sw1 run: the rear burn-in read backwards). The cards are then drawn
    /// mirrored at the opposite corner, so the mirror puts them back.
    pub mirror: bool,
}

impl Target {
    fn scale(&self) -> Scale {
        if self.height >= 2000 {
            Scale::Uhd
        } else {
            Scale::Fhd
        }
    }
}

/// Region state shared by the drawing thread and the channel restarts.
struct Regions {
    rgn: RgnApi,
    /// Front stamp, front logo, rear stamp, rear logo, front performance card.
    slots: [Slot; 5],
    targets: [Option<Target>; 2],
    /// The last cards drawn, for re-showing after a resume.
    last: Option<OverlayFrame>,
    /// The performance card's bitmap and the burn-in it was drawn for.
    perf: PerfPainter,
    /// Whether the card shows (re-shown after a front resume).
    perf_on: Option<BurnIn>,
    /// The card's region is written through its canvas: `None` until the first answer from
    /// `MI_RGN_GetCanvasInfo` is checked, `Some(false)` after one did not fit (then
    /// `MI_RGN_SetBitMap` as for the other cards, for the rest of the run).
    canvas_ok: Option<bool>,
    canvas: CanvasLog,
    /// Time spent handing the card to MI_RGN in the last [`Regions::draw_perf`].
    upload: Duration,
}

fn cam_index(c: Camera) -> usize {
    match c {
        Camera::Front => 0,
        Camera::Rear => 1,
    }
}

impl Regions {
    fn hide(&mut self, i: usize) {
        if i == PERF {
            self.canvas = CanvasLog::default();
        }
        let s = &mut self.slots[i];
        if s.size.take().is_some() {
            // SAFETY: plain calls on a region this module created and attached.
            unsafe {
                (self.rgn.MI_RGN_DetachFromChn)(s.handle, &s.dest);
                (self.rgn.MI_RGN_Destroy)(s.handle);
            }
        }
        s.made_for = None;
    }

    /// Shows `bm` in slot `i` of `target`, (re)creating the region when it must grow or the
    /// settings changed.
    fn show(&mut self, i: usize, target: Target, bm: &Bitmap, burnin: BurnIn) -> io::Result<()> {
        let s = &self.slots[i];
        let fits = matches!(s.size, Some((w, h)) if bm.w <= w && bm.h <= h);
        if !fits
            || s.made_for != Some(burnin)
            || s.dest != target.dest
            || s.mirrored != target.mirror
        {
            let (w, h) = match s.size {
                Some((w, h)) if s.made_for == Some(burnin) => (w.max(bm.w), h.max(bm.h)),
                _ => (bm.w, bm.h),
            };
            self.hide(i);
            self.create(i, target, w, h)?;
            self.slots[i].made_for = Some(burnin);
        }
        let s = &self.slots[i];
        let (w, h) = s.size.unwrap_or((bm.w, bm.h));
        // The card as it is when it fills the region and is not mirrored (no copy).
        let px: std::borrow::Cow<[u16]> = if (bm.w, bm.h) == (w, h) && !target.mirror {
            std::borrow::Cow::Borrowed(&bm.px)
        } else {
            let mut px = pad(bm, w, h, s.anchor);
            if target.mirror {
                mirror_rows(&mut px, w);
            }
            std::borrow::Cow::Owned(px)
        };
        let b = RgnBitmap {
            pixfmt: rgn_pixfmt::ARGB4444,
            size: RgnSize { w, h },
            data: px.as_ptr().cast(),
        };
        // SAFETY: `px` holds w×h pixels and lives across the call; the driver copies it.
        check("MI_RGN_SetBitMap", unsafe {
            (self.rgn.MI_RGN_SetBitMap)(s.handle, &b)
        })
    }

    fn create(&mut self, i: usize, target: Target, w: u32, h: u32) -> io::Result<()> {
        let s = &mut self.slots[i];
        let (mx, my) = target.scale().margin();
        let x = match placed(s.anchor, target.mirror) {
            Anchor::BottomLeft | Anchor::TopLeft => mx,
            Anchor::BottomRight | Anchor::TopRight => target.width.saturating_sub(mx + w),
        } & !15;
        let y = match s.anchor {
            Anchor::TopLeft | Anchor::TopRight => my,
            Anchor::BottomLeft | Anchor::BottomRight => target.height.saturating_sub(my + h),
        } & !1;
        let attr = RgnAttr {
            kind: 0,
            pixfmt: rgn_pixfmt::ARGB4444,
            size: RgnSize { w, h },
        };
        let show = RgnChnAttr {
            show: 1,
            x,
            y,
            layer: 0,
            const_alpha: 0,
            alpha: [0, 0xff],
            ..RgnChnAttr::default()
        };
        // SAFETY: valid structures, plain calls.
        unsafe {
            check("MI_RGN_Create", (self.rgn.MI_RGN_Create)(s.handle, &attr))?;
            if let Err(e) = check(
                "MI_RGN_AttachToChn",
                (self.rgn.MI_RGN_AttachToChn)(s.handle, &target.dest, &show),
            ) {
                (self.rgn.MI_RGN_Destroy)(s.handle);
                return Err(e);
            }
        }
        s.dest = target.dest;
        s.mirrored = target.mirror;
        s.size = Some((w, h));
        Ok(())
    }

    /// Draws `f` on every camera that has a target.
    fn draw(&mut self, f: &OverlayFrame) -> Vec<String> {
        let mut errors = Vec::new();
        for cam in [Camera::Front, Camera::Rear] {
            let c = cam_index(cam);
            let Some(t) = self.targets[c] else {
                self.hide(c * 2);
                self.hide(c * 2 + 1);
                if cam == Camera::Front {
                    self.hide(PERF);
                }
                continue;
            };
            let cards = [osd::stamp(f, t.scale()), osd::logo(&f.burnin, t.scale())];
            for (k, card) in cards.iter().enumerate() {
                let i = c * 2 + k;
                match card {
                    Some(bm) => {
                        if let Err(e) = self.show(i, t, bm, f.burnin) {
                            errors.push(format!("{cam:?}: {e}"));
                            self.hide(i);
                        }
                    }
                    None => self.hide(i),
                }
            }
        }
        self.last = Some(*f);
        errors
    }

    /// Paints `card` and shows it on the front, or hides the card (`None`, or no front).
    fn draw_perf(&mut self, card: Option<&Card>, burnin: BurnIn) -> io::Result<Painted> {
        let (Some(c), Some(t)) = (card, self.targets[0]) else {
            self.hide(PERF);
            self.perf_on = None;
            if card.is_none() {
                self.perf.reset();
            }
            return Ok(Painted::Nothing);
        };
        // The painter is taken out for the call, so its bitmap is shown without a copy.
        let mut painter = std::mem::take(&mut self.perf);
        let what = painter.paint(c, burnin.background, t.scale()).1;
        if what != Painted::Nothing {
            self.canvas.record(painter.dirty());
        }
        let bm = painter.bitmap().expect("painted");
        let t0 = Instant::now();
        let r = if what == Painted::Nothing && self.perf_on == Some(burnin) {
            Ok(what)
        } else {
            self.show_perf(t, bm, burnin).map(|()| what)
        };
        self.upload = t0.elapsed();
        self.perf = painter;
        if r.is_ok() {
            self.perf_on = Some(burnin);
        }
        r
    }

    /// Shows the performance card: through the region's canvas, copying only what changed
    /// (the region made exactly the card's size), or with `MI_RGN_SetBitMap` when the canvas
    /// did not check out.
    fn show_perf(&mut self, t: Target, bm: &Bitmap, burnin: BurnIn) -> io::Result<()> {
        if self.canvas_ok == Some(false) || t.mirror {
            return self.show(PERF, t, bm, burnin);
        }
        let s = &self.slots[PERF];
        if s.size != Some((bm.w, bm.h))
            || s.made_for != Some(burnin)
            || s.dest != t.dest
            || s.mirrored
        {
            self.hide(PERF);
            self.create(PERF, t, bm.w, bm.h)?;
            self.slots[PERF].made_for = Some(burnin);
        }
        if self.update_canvas(bm)? {
            return Ok(());
        }
        eprintln!(
            "recorderd: performance card: the region's canvas does not match it; \
             MI_RGN_SetBitMap from now on"
        );
        self.canvas_ok = Some(false);
        self.show(PERF, t, bm, burnin)
    }

    /// Brings the card's canvas up to `bm`; false (nothing written) when the canvas is not
    /// what recorderd made. Every `MI_RGN_GetCanvasInfo` that succeeds is paired with one
    /// `MI_RGN_UpdateCanvas`, and both are only called on the region while it is attached.
    fn update_canvas(&mut self, bm: &Bitmap) -> io::Result<bool> {
        let s = &self.slots[PERF];
        let Some((w, h)) = s.size else {
            return Err(io::Error::other("performance card: no region"));
        };
        let handle = s.handle;
        let mut c = RgnCanvas::default();
        // SAFETY: `c` is larger than the driver's struct; a plain call on an attached region.
        let got = check("MI_RGN_GetCanvasInfo", unsafe {
            (self.rgn.MI_RGN_GetCanvasInfo)(handle, &mut c)
        });
        if let Err(e) = got {
            return if self.canvas_ok.is_none() {
                eprintln!("recorderd: performance card: {e}");
                Ok(false)
            } else {
                Err(e)
            };
        }
        let fits = c.fits(w, h) && (bm.w, bm.h) == (w, h);
        if fits {
            if self.canvas_ok.is_none() {
                eprintln!(
                    "recorderd: performance card: drawn through its region's canvas \
                     ({w}x{h}, stride {})",
                    c.stride
                );
                self.canvas_ok = Some(true);
            }
            let rects = self
                .canvas
                .needs(c.phy)
                .unwrap_or_else(|| vec![Rect::all(w, h)]);
            for r in rects {
                copy_rect(bm, r, c.virt as *mut u8, c.stride as usize);
            }
            self.canvas.wrote(c.phy);
        }
        // SAFETY: plain call, pairing the GetCanvasInfo above.
        check("MI_RGN_UpdateCanvas", unsafe {
            (self.rgn.MI_RGN_UpdateCanvas)(handle)
        })?;
        Ok(fits)
    }

    /// Shows the card again after a front resume.
    fn reshow_perf(&mut self) {
        let painter = std::mem::take(&mut self.perf);
        if let (Some(b), Some(t), Some(bm)) = (self.perf_on, self.targets[0], painter.bitmap())
            && self.show_perf(t, bm, b).is_err()
        {
            self.hide(PERF);
            self.perf_on = None;
        }
        self.perf = painter;
    }
}

/// Copies rectangle `r` of `bm` into a canvas at `dst` whose rows are `stride` bytes apart.
/// The rectangle is clipped to the bitmap, which the caller checked is the canvas's size.
fn copy_rect(bm: &Bitmap, r: Rect, dst: *mut u8, stride: usize) {
    let x1 = (r.x + r.w).min(bm.w);
    let y1 = (r.y + r.h).min(bm.h);
    if x1 <= r.x || y1 <= r.y {
        return;
    }
    let n = (x1 - r.x) as usize;
    for y in r.y..y1 {
        let src = &bm.px[(y * bm.w + r.x) as usize..][..n];
        // SAFETY: the canvas holds bm.h rows of `stride` ≥ bm.w×2 bytes (RgnCanvas::fits), so
        // row y from byte 2x on has room for n ≤ bm.w − x pixels; the source is n pixels.
        unsafe {
            std::ptr::copy_nonoverlapping(
                src.as_ptr().cast::<u8>(),
                dst.add(y as usize * stride + r.x as usize * 2),
                n * 2,
            );
        }
    }
}

/// Where a region sits on the channel before its mirror: the opposite corner when mirrored.
fn placed(anchor: Anchor, mirror: bool) -> Anchor {
    match (anchor, mirror) {
        (a, false) => a,
        (Anchor::BottomLeft, true) => Anchor::BottomRight,
        (Anchor::BottomRight, true) => Anchor::BottomLeft,
        (Anchor::TopLeft, true) => Anchor::TopRight,
        (Anchor::TopRight, true) => Anchor::TopLeft,
    }
}

/// Mirrors each `w`-pixel row of `px` left to right.
fn mirror_rows(px: &mut [u16], w: u32) {
    for row in px.chunks_exact_mut(w as usize) {
        row.reverse();
    }
}

/// `bm` in a `w`×`h` transparent canvas, at the corner the card is anchored to.
fn pad(bm: &Bitmap, w: u32, h: u32, anchor: Anchor) -> Vec<u16> {
    if bm.w == w && bm.h == h {
        return bm.px.clone();
    }
    let mut out = vec![0u16; (w * h) as usize];
    let oy = match anchor {
        Anchor::TopLeft | Anchor::TopRight => 0,
        Anchor::BottomLeft | Anchor::BottomRight => h - bm.h,
    };
    let ox = match anchor {
        Anchor::BottomLeft | Anchor::TopLeft => 0,
        Anchor::BottomRight | Anchor::TopRight => w - bm.w,
    };
    for y in 0..bm.h {
        let src = &bm.px[(y * bm.w) as usize..((y + 1) * bm.w) as usize];
        let d = ((oy + y) * w + ox) as usize;
        out[d..d + bm.w as usize].copy_from_slice(src);
    }
    out
}

/// What decides whether a frame needs a redraw: everything that ends up as pixels.
fn draw_key(f: &OverlayFrame) -> (BurnIn, String, String, String) {
    let b = &f.burnin;
    let td = match (b.datetime, f.local_s) {
        (true, Some(t)) => {
            let (a, d) = osd::time_date(t, b);
            a + &d
        }
        _ => String::new(),
    };
    let sp = if b.speed {
        osd::speed(f.speed_mps, b.mph).0
    } else {
        String::new()
    };
    let pos = match (b.gps, f.position) {
        (true, Some((la, lo))) => osd::position(la, lo),
        _ => String::new(),
    };
    (*b, td, sp, pos)
}

/// What waits for the drawing thread: the newest stamp frame and the newest card.
#[derive(Default)]
struct Mail {
    stamp: Option<OverlayFrame>,
    /// `Some(None)`: hide the card.
    perf: Option<Option<Card>>,
    stop: bool,
}

#[derive(Default)]
struct Mailbox {
    mail: Mutex<Mail>,
    cv: Condvar,
}

impl Mailbox {
    fn put(&self, f: impl FnOnce(&mut Mail)) {
        f(&mut self.mail.lock().expect("osd mail"));
        self.cv.notify_one();
    }
}

/// Drawing time of the performance card, logged every [`PerfStats::EVERY`]: all of it, and
/// the part spent handing it to MI_RGN.
#[derive(Debug, Default)]
struct PerfStats {
    since: Option<Instant>,
    full: u32,
    cells: u32,
    total: Duration,
    max: Duration,
    upload: Duration,
}

impl PerfStats {
    const EVERY: Duration = Duration::from_secs(30);

    /// One draw; the period starts at the first draw (not at a call that drew nothing).
    fn add(&mut self, what: Painted, took: Duration, upload: Duration) -> Option<String> {
        match what {
            Painted::Full => self.full += 1,
            Painted::Cells(_) => self.cells += 1,
            Painted::Nothing => return None,
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        self.total += took;
        self.upload += upload;
        self.max = self.max.max(took);
        if since.elapsed() < Self::EVERY {
            return None;
        }
        let n = f64::from((self.full + self.cells).max(1));
        let line = format!(
            "recorderd: performance card: {} draws in {:.0} s ({} whole, {} cells only), \
             mean {:.2} ms (MI_RGN {:.2} ms), max {:.2} ms",
            self.full + self.cells,
            since.elapsed().as_secs_f64(),
            self.full,
            self.cells,
            self.total.as_secs_f64() * 1000.0 / n,
            self.upload.as_secs_f64() * 1000.0 / n,
            self.max.as_secs_f64() * 1000.0
        );
        *self = Self::default();
        Some(line)
    }
}

/// The drawing thread's own state.
struct Painter {
    regions: Arc<Mutex<Regions>>,
    error: Arc<Mutex<Option<String>>>,
    last_key: Option<(BurnIn, String, String, String)>,
    burnin: Option<BurnIn>,
    card: Option<Card>,
    perf_off_until: Option<Instant>,
    stats: PerfStats,
}

impl Painter {
    /// Draws a stamp frame; true when it also redrew the card (the burn-in changed).
    fn stamp(&mut self, f: &OverlayFrame) -> bool {
        let changed = self.burnin != Some(f.burnin);
        self.burnin = Some(f.burnin);
        let key = draw_key(f);
        if self.last_key.as_ref() != Some(&key) {
            let errors = self.regions.lock().expect("regions").draw(f);
            let mut e = self.error.lock().expect("osd error");
            if errors.is_empty() {
                *e = None;
                self.last_key = Some(key);
            } else {
                if e.is_none() {
                    eprintln!("recorderd: burn-in: {}", errors.join("; "));
                }
                *e = Some(errors.join("; "));
                // Retry with the next frame.
                self.last_key = None;
            }
        }
        // A new background, unit or the card switched off: the card follows at once.
        if changed {
            self.perf();
        }
        changed
    }

    fn perf(&mut self) {
        let Some(b) = self.burnin else { return };
        let card = self.card.as_ref().filter(|_| b.performance);
        if card.is_some() && self.perf_off_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.perf_off_until = None;
        let t0 = Instant::now();
        let (r, upload) = {
            let mut g = self.regions.lock().expect("regions");
            let r = g.draw_perf(card, b);
            (r, g.upload)
        };
        match r {
            Ok(what) => {
                if let Some(line) = self.stats.add(what, t0.elapsed(), upload) {
                    eprintln!("{line}");
                }
            }
            Err(e) => {
                eprintln!(
                    "recorderd: performance card: {e}; hidden for {} s",
                    PERF_BACKOFF.as_secs()
                );
                *self.error.lock().expect("osd error") = Some(format!("performance card: {e}"));
                let mut r = self.regions.lock().expect("regions");
                r.hide(PERF);
                r.perf_on = None;
                r.perf.reset();
                self.perf_off_until = Some(Instant::now() + PERF_BACKOFF);
            }
        }
    }
}

/// The burn-in: a drawing thread, the regions and the performance feed.
pub struct Osd {
    regions: Arc<Mutex<Regions>>,
    mail: Arc<Mailbox>,
    flags: Arc<FeedFlags>,
    /// Last drawing error (reported by `status`), cleared by a clean draw.
    pub error: Arc<Mutex<Option<String>>>,
}

impl Osd {
    /// Initialises MI_RGN and starts the drawing thread. `front` and `rear` are the main
    /// streams' outputs (`rear` is `None` while the rear is down). `perfd`: perfd's socket for
    /// the performance card (`None`: no card).
    pub fn start(
        a: &Api,
        front: Target,
        rear: Option<Target>,
        perfd: Option<PathBuf>,
    ) -> io::Result<Self> {
        let rgn = RgnApi::resolve(a)?;
        let mut pal = RgnPalette([RgnColor::default(); 256]);
        // SAFETY: valid palette; plain call.
        check("MI_RGN_Init", unsafe { (rgn.MI_RGN_Init)(&mut pal) })?;
        let slot = |handle, dest, anchor| Slot {
            handle,
            dest,
            anchor,
            size: None,
            made_for: None,
            mirrored: false,
        };
        let regions = Arc::new(Mutex::new(Regions {
            rgn,
            slots: [
                slot(0, front.dest, Anchor::BottomLeft),
                slot(1, front.dest, Anchor::BottomRight),
                slot(2, ChnPort::default(), Anchor::BottomLeft),
                slot(3, ChnPort::default(), Anchor::BottomRight),
                slot(4, front.dest, Anchor::TopLeft),
            ],
            targets: [Some(front), rear],
            last: None,
            perf: PerfPainter::default(),
            perf_on: None,
            canvas_ok: None,
            canvas: CanvasLog::default(),
            upload: Duration::ZERO,
        }));
        let error = Arc::new(Mutex::new(None));
        let mail = Arc::new(Mailbox::default());
        let mut p = Painter {
            regions: regions.clone(),
            error: error.clone(),
            last_key: None,
            burnin: None,
            card: None,
            perf_off_until: None,
            stats: PerfStats::default(),
        };
        let m2 = mail.clone();
        std::thread::Builder::new()
            .name("osd".into())
            .spawn(move || {
                loop {
                    let (stamp, perf) = {
                        let mut m = m2.mail.lock().expect("osd mail");
                        while m.stamp.is_none() && m.perf.is_none() && !m.stop {
                            m = m2.cv.wait(m).expect("osd mail");
                        }
                        if m.stop {
                            return;
                        }
                        (m.stamp.take(), m.perf.take())
                    };
                    let new_card = perf.is_some();
                    if let Some(c) = perf {
                        p.card = c;
                    }
                    let redrawn = stamp.is_some_and(|f| p.stamp(&f));
                    if new_card && !redrawn {
                        p.perf();
                    }
                }
            })?;
        let flags = Arc::new(FeedFlags::default());
        if let Some(sock) = perfd {
            let m3 = mail.clone();
            crate::perfcard::spawn_feed(FeedConfig::new(sock), flags.clone(), move |c| {
                m3.put(|m| m.perf = Some(c));
            })?;
        }
        Ok(Self {
            regions,
            mail,
            flags,
            error,
        })
    }

    /// Hands a frame to the drawing thread; never blocks (a newer frame replaces one not yet
    /// drawn). The frame's `burnin_performance` and unit switch the performance feed.
    pub fn post(&self, f: &OverlayFrame) {
        self.flags
            .enabled
            .store(f.burnin.performance, Ordering::Relaxed);
        self.flags.mph.store(f.burnin.mph, Ordering::Relaxed);
        self.mail.put(|m| m.stamp = Some(*f));
    }

    /// Removes `cam`'s regions before its channel stops.
    pub fn suspend(&self, cam: Camera) {
        let mut r = self.regions.lock().expect("regions");
        let c = cam_index(cam);
        r.targets[c] = None;
        r.hide(c * 2);
        r.hide(c * 2 + 1);
        if cam == Camera::Front {
            r.hide(PERF);
        }
    }

    /// Shows `cam`'s regions again on `target` (after its channel runs again).
    pub fn resume(&self, cam: Camera, target: Target) {
        let mut r = self.regions.lock().expect("regions");
        r.targets[cam_index(cam)] = Some(target);
        if let Some(f) = r.last {
            r.draw(&f);
        }
        if cam == Camera::Front {
            r.reshow_perf();
        }
    }

    /// Removes every region and ends MI_RGN (before the pipelines stop).
    pub fn stop(&self) {
        self.flags.stop.store(true, Ordering::Relaxed);
        self.mail.put(|m| m.stop = true);
        let mut r = self.regions.lock().expect("regions");
        r.targets = [None, None];
        for i in 0..r.slots.len() {
            r.hide(i);
        }
        // SAFETY: plain call, every region destroyed.
        unsafe { (r.rgn.MI_RGN_DeInit)() };
    }
}

/// The front main stream's output.
pub fn front_target(width: u16, height: u16) -> Target {
    Target {
        dest: ChnPort {
            module: rgn_mod::VPE,
            dev: 0,
            chn: 0,
            port: 0,
        },
        width: u32::from(width),
        height: u32::from(height),
        // The front mirrors at the sensor, before the regions.
        mirror: false,
    }
}

/// The rear main stream's output (`divp_chn` = the rear DIVP channel, `mirror` its
/// `rear_mirror`: DIVP mirrors after blending the regions).
pub fn rear_target(divp_chn: u32, width: u16, height: u16, mirror: bool) -> Target {
    Target {
        dest: ChnPort {
            module: rgn_mod::DIVP,
            dev: 0,
            chn: divp_chn,
            port: 0,
        },
        width: u32::from(width),
        height: u32::from(height),
        mirror,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_use_the_rgn_module_ids() {
        // MI_RGN's own numbering (VPE 0, DIVP 1), not the system module ids (7, 12).
        let f = front_target(3840, 2160).dest;
        assert_eq!((f.module, f.dev, f.chn, f.port), (0, 0, 0, 0));
        let r = rear_target(3, 1920, 1080, true).dest;
        assert_eq!((r.module, r.dev, r.chn, r.port), (1, 0, 3, 0));
    }

    #[test]
    fn mirrored_cards_sit_at_the_opposite_corner_drawn_backwards() {
        // Rear with rear_mirror: the stamp (bottom left in the clip) is placed bottom right
        // on the channel and drawn mirrored, so the DIVP mirror shows it readable, bottom left.
        assert_eq!(placed(Anchor::BottomLeft, true), Anchor::BottomRight);
        assert_eq!(placed(Anchor::BottomRight, true), Anchor::BottomLeft);
        assert_eq!(placed(Anchor::BottomLeft, false), Anchor::BottomLeft);
        let bm = Bitmap {
            w: 2,
            h: 1,
            px: vec![1, 2],
        };
        let mut px = pad(&bm, 3, 2, Anchor::BottomLeft);
        mirror_rows(&mut px, 3);
        assert_eq!(px, vec![0, 0, 0, 0, 2, 1]);
        assert!(rear_target(3, 1920, 1080, true).mirror);
        assert!(!front_target(3840, 2160).mirror);
    }

    #[test]
    fn pad_anchors_to_the_corner() {
        let bm = Bitmap {
            w: 2,
            h: 1,
            px: vec![1, 2],
        };
        assert_eq!(
            pad(&bm, 4, 2, Anchor::BottomLeft),
            vec![0, 0, 0, 0, 1, 2, 0, 0]
        );
        assert_eq!(
            pad(&bm, 4, 2, Anchor::BottomRight),
            vec![0, 0, 0, 0, 0, 0, 1, 2]
        );
        assert_eq!(pad(&bm, 2, 1, Anchor::BottomLeft), vec![1, 2]);
    }

    #[test]
    fn key_ignores_hidden_elements() {
        let b = BurnIn {
            logo: true,
            datetime: true,
            speed: false,
            gps: false,
            background: crate::hal::Background::Translucent,
            date: crate::hal::DateStyle::Text,
            time_12h: false,
            mph: false,
            performance: true,
        };
        let f = |speed, pos| OverlayFrame {
            burnin: b,
            local_s: Some(1_797_197_076),
            speed_mps: speed,
            position: pos,
        };
        assert_eq!(
            draw_key(&f(Some(3.0), None)),
            draw_key(&f(Some(9.0), Some((1.0, 2.0))))
        );
        let mut g = f(None, None);
        g.local_s = Some(1_797_197_077);
        assert_ne!(draw_key(&f(None, None)), draw_key(&g));
    }

    fn r(x: u32, y: u32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    /// A buffer gets everything first, then only what changed since it was last written;
    /// a buffer that fell too far behind gets everything again.
    #[test]
    fn canvas_log_sends_each_buffer_what_it_lacks() {
        let mut l = CanvasLog::default();
        l.record(&[Rect::all(64, 8)]);
        assert_eq!(l.needs(0xa000), None);
        l.wrote(0xa000);
        assert_eq!(l.needs(0xa000), Some(vec![]));
        l.record(&[r(0, 0, 16, 8)]);
        l.record(&[r(16, 0, 16, 8), r(32, 0, 16, 8)]);
        assert_eq!(
            l.needs(0xa000),
            Some(vec![r(0, 0, 16, 8), r(16, 0, 16, 8), r(32, 0, 16, 8)])
        );
        // A second buffer (double buffering) starts from nothing.
        assert_eq!(l.needs(0xb000), None);
        l.wrote(0xb000);
        l.record(&[r(0, 0, 16, 8)]);
        assert_eq!(
            l.needs(0xa000),
            Some(vec![
                r(0, 0, 16, 8),
                r(16, 0, 16, 8),
                r(32, 0, 16, 8),
                r(0, 0, 16, 8)
            ])
        );
        assert_eq!(l.needs(0xb000), Some(vec![r(0, 0, 16, 8)]));
        l.wrote(0xa000);
        for _ in 0..CanvasLog::KEEP {
            l.record(&[r(0, 0, 16, 8)]);
        }
        assert_eq!(l.needs(0xb000), None);
        assert_eq!(l.needs(0xa000).map(|v| v.len()), Some(CanvasLog::KEEP));
    }

    #[test]
    fn canvas_must_be_the_region_recorderd_made() {
        let good = RgnCanvas {
            phy: 0xcedb000,
            virt: 0xb5c1_d000,
            size: RgnSize { w: 640, h: 80 },
            stride: 1280,
            pixfmt: rgn_pixfmt::ARGB4444,
            spare: [0; 8],
        };
        assert!(good.fits(640, 80));
        assert!(!good.fits(656, 80));
        assert!(!good.fits(640, 82));
        // cardv's I4 region: another format and half the stride.
        assert!(
            !RgnCanvas {
                stride: 320,
                pixfmt: 3,
                ..good
            }
            .fits(640, 80)
        );
        assert!(!RgnCanvas { virt: 0, ..good }.fits(640, 80));
        assert!(
            !RgnCanvas {
                stride: 1200,
                ..good
            }
            .fits(640, 80)
        );
        assert!(
            !RgnCanvas {
                stride: 4096,
                ..good
            }
            .fits(640, 80)
        );
        assert!(
            RgnCanvas {
                stride: 1344,
                ..good
            }
            .fits(640, 80)
        );
    }

    /// Copying a rectangle into a padded canvas touches only that rectangle.
    #[test]
    fn copy_rect_writes_only_the_rectangle() {
        let bm = Bitmap {
            w: 16,
            h: 4,
            px: (0..64).map(|i| i as u16 + 1).collect(),
        };
        let stride = 16 * 2 + 8;
        let mut canvas = vec![0u8; stride * 4];
        copy_rect(&bm, r(2, 1, 3, 2), canvas.as_mut_ptr(), stride);
        for y in 0..4usize {
            for x in 0..16usize {
                let o = y * stride + x * 2;
                let v = u16::from_ne_bytes([canvas[o], canvas[o + 1]]);
                let inside = (2..5).contains(&x) && (1..3).contains(&y);
                assert_eq!(v, if inside { bm.px[y * 16 + x] } else { 0 }, "{x},{y}");
            }
        }
        assert!(
            canvas
                .chunks(stride)
                .all(|row| row[32..].iter().all(|b| *b == 0))
        );
        // Clipped to the bitmap.
        let mut canvas = vec![0u8; stride * 4];
        copy_rect(&bm, r(14, 3, 8, 8), canvas.as_mut_ptr(), stride);
        let written: Vec<(usize, u16)> = canvas
            .chunks(2)
            .enumerate()
            .map(|(i, b)| (i, u16::from_ne_bytes([b[0], b[1]])))
            .filter(|(_, v)| *v != 0)
            .collect();
        let at = |x: usize, y: usize| (y * stride) / 2 + x;
        assert_eq!(written, vec![(at(14, 3), 63), (at(15, 3), 64)]);
    }

    #[test]
    fn stats_period_starts_at_the_first_draw() {
        let mut s = PerfStats::default();
        assert_eq!(
            s.add(Painted::Nothing, Duration::ZERO, Duration::ZERO),
            None
        );
        assert!(s.since.is_none());
        assert_eq!(
            s.add(Painted::Full, Duration::from_millis(5), Duration::ZERO),
            None
        );
        assert!(s.since.is_some());
        s.since = Some(Instant::now() - PerfStats::EVERY);
        let line = s
            .add(
                Painted::Cells(1),
                Duration::from_millis(3),
                Duration::from_millis(1),
            )
            .expect("a line");
        assert!(line.contains("2 draws"), "{line}");
        assert!(line.contains("(1 whole, 1 cells only)"), "{line}");
        assert!(line.contains("mean 4.00 ms (MI_RGN 0.50 ms)"), "{line}");
    }
}
