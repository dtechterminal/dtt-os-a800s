//! The burn-in on the camera: [`osd`](super::osd) bitmaps shown through MI_RGN.
//!
//! Regions sit on the main streams only: the front's VPE channel 0 port 0 and the rear's DIVP
//! channel. The low-res streams stay clean (they feed the live view and the phone, where the
//! app draws its own overlay; a burned-in stamp there would be drawn twice).
//!
//! Drawing happens on a thread of its own: [`Osd::post`] never blocks the engine, and a frame
//! that arrives while the previous one is still drawing replaces it. The thread redraws only
//! when the text changes (once a second with the clock, and the speed with each GPS fix whose
//! speed reads differently). A region's canvas only grows while the burn-in settings stay the
//! same (the date's width changes with the weekday), so a region is recreated on growth or on
//! a settings change, not every second.
//!
//! Regions must be gone before the channel they sit on is destroyed: [`Osd::suspend`] runs
//! before a channel stops and [`Osd::resume`] after it runs again. Any RGN failure only
//! loses the burn-in; recording goes on.
//!
//! The stamp's speed moves with every GPS fix: between the once-a-second frames the engine
//! posts only a new speed ([`Osd::post_speed`]), which goes into the last frame. The stamp
//! keeps its layout then, so the thread redraws only the speed's cell and copies just that
//! into the region's canvas (`MI_RGN_GetCanvasInfo` / `MI_RGN_UpdateCanvas`, rectangles in
//! the region's own coordinates: the stamp sits at its corner of a region that may be larger,
//! and is written mirrored for a mirroring channel). The logo is drawn only when its settings
//! or region change.
//!
//! The performance card ([`crate::perfcard`]) is a fifth region, on the front main stream
//! only, at the top left. A `perf-feed` thread follows perfd's live feed while
//! `burnin_performance` is on and posts each change of the card; the drawing thread redraws
//! only the card's fast cells (speed, timer, delta) at the GNSS rate, copying just those into
//! the region's canvas the same way. A region whose canvas does not check out is written with
//! `MI_RGN_SetBitMap` instead, for the rest of the run. The stamp and the card share one
//! mailbox, each slot keeping only its newest value, so neither ever waits for or drops the
//! other. An RGN error on the card hides it for [`PERF_BACKOFF`] and touches nothing else.

use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::api::{Api, check};
use super::osd::{self, Bitmap, Painted, PerfPainter, Rect, Scale, StampPainter};
use super::palette::Format;
use super::types::{
    ChnPort, RgnAttr, RgnBitmap, RgnChnAttr, RgnColor, RgnPalette, RgnSize, rgn_mod,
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
    /// Whether the driver's answer describes the `w`×`h` region of format `f` recorderd made;
    /// the canvas is written only then.
    fn fits(&self, w: u32, h: u32, f: Format) -> bool {
        let row = f.row_bytes(w);
        self.virt != 0
            && self.virt.is_multiple_of(4)
            && (self.size.w, self.size.h) == (w, h)
            && self.pixfmt == f.pixfmt()
            && self.stride >= row
            && self.stride <= row + 64
            && self.stride.is_multiple_of(2)
    }
}

/// What each canvas buffer of a region still lacks. Every paint is a generation with the
/// rectangles it changed (region coordinates); a buffer (known by its physical address: the
/// mapping moves between calls) gets what changed since it was last written, or everything
/// when that is no longer known. Right for one buffer per region (what cardv's trace shows)
/// and for more.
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

/// How a region is written: through its canvas or with `MI_RGN_SetBitMap`.
#[derive(Debug, Default)]
struct CanvasState {
    /// `None` until the first answer from `MI_RGN_GetCanvasInfo` is checked, `Some(false)`
    /// after one did not fit (then `MI_RGN_SetBitMap` of the whole card, for the rest of the
    /// run).
    ok: Option<bool>,
    log: CanvasLog,
    /// Size of the bitmap the canvas holds (a new size rewrites the padding around it).
    placed: Option<(u32, u32)>,
}

/// Where a card's bitmap sits in its region: at the anchor's corner of the `w`×`h` canvas,
/// transparent around it, and mirrored left to right for a mirroring channel. The same pixels
/// [`pad`] and [`mirror_rows`] give `MI_RGN_SetBitMap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    ox: u32,
    oy: u32,
    w: u32,
    h: u32,
    mirror: bool,
}

impl Place {
    /// `bm` in a `w`×`h` region (at least the bitmap's size).
    fn new(bm: &Bitmap, (w, h): (u32, u32), anchor: Anchor, mirror: bool) -> Self {
        let ox = match anchor {
            Anchor::BottomLeft | Anchor::TopLeft => 0,
            Anchor::BottomRight | Anchor::TopRight => w - bm.w,
        };
        let oy = match anchor {
            Anchor::TopLeft | Anchor::TopRight => 0,
            Anchor::BottomLeft | Anchor::BottomRight => h - bm.h,
        };
        Self {
            ox,
            oy,
            w,
            h,
            mirror,
        }
    }

    /// Rectangle `r` of the bitmap in region coordinates.
    fn to_region(self, r: Rect) -> Rect {
        let x = r.x + self.ox;
        Rect {
            x: if self.mirror { self.w - (x + r.w) } else { x },
            y: r.y + self.oy,
            ..r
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

impl Slot {
    /// Whether the region exists for `burnin` on `t` as it is now.
    fn shown_on(&self, t: Target, burnin: BurnIn) -> bool {
        self.size.is_some()
            && self.made_for == Some(burnin)
            && self.dest == t.dest
            && self.mirrored == t.mirror
    }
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

/// What one [`Regions::draw`] did.
#[derive(Debug, Default)]
struct Drawn {
    errors: Vec<String>,
    /// The stamps: `Full` when either was drawn whole, else how many speed cells.
    what: Option<Painted>,
    /// Time spent handing the cards to MI_RGN.
    upload: Duration,
}

impl Drawn {
    fn add(&mut self, p: Painted) {
        self.what = Some(match (self.what.unwrap_or(Painted::Nothing), p) {
            (Painted::Full, _) | (_, Painted::Full) => Painted::Full,
            (Painted::Cells(a), Painted::Cells(b)) => Painted::Cells(a + b),
            (Painted::Nothing, x) | (x, Painted::Nothing) => x,
        });
    }
}

/// What the burn-in asked of MI_RGN: the part of its cost that is not painting. Counted by
/// [`Regions`], taken by the drawing thread for [`DrawStats`] and by the budget test.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Work {
    /// `MI_RGN_GetCanvasInfo` / `MI_RGN_UpdateCanvas` pairs.
    pub pairs: u32,
    /// Bytes written into canvases.
    pub canvas_bytes: u64,
    /// `MI_RGN_SetBitMap` calls and the bytes they handed over.
    pub bitmaps: u32,
    pub bitmap_bytes: u64,
}

impl Work {
    fn add(&mut self, o: Work) {
        self.pairs += o.pairs;
        self.canvas_bytes += o.canvas_bytes;
        self.bitmaps += o.bitmaps;
        self.bitmap_bytes += o.bitmap_bytes;
    }

    /// Every byte handed to MI_RGN.
    pub fn bytes(&self) -> u64 {
        self.canvas_bytes + self.bitmap_bytes
    }
}

/// Region state shared by the drawing thread and the channel restarts.
struct Regions {
    rgn: RgnApi,
    /// Front stamp, front logo, rear stamp, rear logo, front performance card.
    slots: [Slot; 5],
    /// How each slot is written.
    canvas: [CanvasState; 5],
    targets: [Option<Target>; 2],
    /// The last cards drawn, for re-showing after a resume.
    last: Option<OverlayFrame>,
    /// The front and rear stamps' bitmaps.
    stamps: [StampPainter; 2],
    /// The performance card's bitmap and the burn-in it was drawn for.
    perf: PerfPainter,
    /// Whether the card shows (re-shown after a front resume).
    perf_on: Option<BurnIn>,
    /// Time spent handing the card to MI_RGN in the last [`Regions::draw_perf`].
    upload: Duration,
    /// MI_RGN work per slot since it was last taken ([`Regions::take_work`]).
    work: [Work; 5],
    /// How the stamps' and the card's regions hold their pixels (the logos, drawn once, stay
    /// ARGB4444).
    format: Format,
}

fn cam_index(c: Camera) -> usize {
    match c {
        Camera::Front => 0,
        Camera::Rear => 1,
    }
}

/// What slot `i` holds, for the log.
fn label(i: usize) -> &'static str {
    match i {
        0 => "front stamp",
        1 => "front logo",
        2 => "rear stamp",
        3 => "rear logo",
        _ => "performance card",
    }
}

impl Regions {
    /// No region yet: the front's cards go on `front`, the rear's on `rear`; the busy regions
    /// in `format`.
    fn new(rgn: RgnApi, front: Target, rear: Option<Target>, format: Format) -> Self {
        let slot = |handle, dest, anchor| Slot {
            handle,
            dest,
            anchor,
            size: None,
            made_for: None,
            mirrored: false,
        };
        Regions {
            rgn,
            slots: [
                slot(0, front.dest, Anchor::BottomLeft),
                slot(1, front.dest, Anchor::BottomRight),
                slot(2, ChnPort::default(), Anchor::BottomLeft),
                slot(3, ChnPort::default(), Anchor::BottomRight),
                slot(4, front.dest, Anchor::TopLeft),
            ],
            canvas: Default::default(),
            targets: [Some(front), rear],
            last: None,
            stamps: Default::default(),
            perf: PerfPainter::default(),
            perf_on: None,
            upload: Duration::ZERO,
            work: Default::default(),
            format,
        }
    }

    /// The format of slot `i`'s region.
    fn format_of(&self, i: usize) -> Format {
        if i == 1 || i == 3 {
            Format::Argb4444
        } else {
            self.format
        }
    }

    /// The MI_RGN work of every slot since the last call.
    fn take_work(&mut self) -> Work {
        let mut w = Work::default();
        for s in std::mem::take(&mut self.work) {
            w.add(s);
        }
        w
    }

    fn hide(&mut self, i: usize) {
        let c = &mut self.canvas[i];
        c.log = CanvasLog::default();
        c.placed = None;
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

    /// The region size slot `i` needs for `bm`: the card's own for the performance card, else
    /// the largest card seen while the settings stay (a stamp's date changes its width).
    /// The width is whole bytes of the region's format.
    fn size_for(&self, i: usize, bm: &Bitmap, burnin: BurnIn) -> (u32, u32) {
        let s = &self.slots[i];
        let (w, h) = match s.size {
            Some((w, h)) if i != PERF && s.made_for == Some(burnin) => (w.max(bm.w), h.max(bm.h)),
            _ => (bm.w, bm.h),
        };
        (w.next_multiple_of(self.format_of(i).align()), h)
    }

    /// (Re)creates slot `i`'s region when it is not `size` for `burnin` on `t`.
    fn ensure(&mut self, i: usize, t: Target, size: (u32, u32), burnin: BurnIn) -> io::Result<()> {
        let s = &self.slots[i];
        if s.size != Some(size) || !s.shown_on(t, burnin) {
            self.hide(i);
            self.create(i, t, size.0, size.1)?;
            self.slots[i].made_for = Some(burnin);
        }
        Ok(())
    }

    /// Shows `bm` in slot `i` of `target` with `MI_RGN_SetBitMap` of the whole region,
    /// (re)creating the region when it must grow or the settings changed.
    fn show(&mut self, i: usize, target: Target, bm: &Bitmap, burnin: BurnIn) -> io::Result<()> {
        let size = self.size_for(i, bm, burnin);
        self.ensure(i, target, size, burnin)?;
        let (handle, anchor) = (self.slots[i].handle, self.slots[i].anchor);
        let (w, h) = size;
        // The card as it is when it fills the region and is not mirrored (no copy).
        let px: std::borrow::Cow<[u16]> = if (bm.w, bm.h) == (w, h) && !target.mirror {
            std::borrow::Cow::Borrowed(&bm.px)
        } else {
            let mut px = pad(bm, w, h, anchor);
            if target.mirror {
                mirror_rows(&mut px, w);
            }
            std::borrow::Cow::Owned(px)
        };
        let f = self.format_of(i);
        let bytes: Vec<u8>;
        let data = if f == Format::Argb4444 {
            px.as_ptr().cast()
        } else {
            let row = f.row_bytes(w) as usize;
            let mut b = vec![0u8; row * h as usize];
            for (o, p) in b.chunks_exact_mut(row).zip(px.chunks_exact(w as usize)) {
                f.encode(p, o);
            }
            bytes = b;
            bytes.as_ptr()
        };
        let b = RgnBitmap {
            pixfmt: f.pixfmt(),
            size: RgnSize { w, h },
            data: data.cast(),
        };
        // A canvas written before no longer knows what it holds.
        self.canvas[i].log = CanvasLog::default();
        self.canvas[i].placed = None;
        self.work[i].bitmaps += 1;
        self.work[i].bitmap_bytes += u64::from(f.row_bytes(w) * h);
        // SAFETY: `data` holds the w×h pixels in format `f` and lives across the call; the
        // driver copies it.
        check("MI_RGN_SetBitMap", unsafe {
            (self.rgn.MI_RGN_SetBitMap)(handle, &b)
        })
    }

    fn create(&mut self, i: usize, target: Target, w: u32, h: u32) -> io::Result<()> {
        let pixfmt = self.format_of(i).pixfmt();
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
            pixfmt,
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

    /// Draws `f` on every camera that has a target: each stamp as far as it changed, each
    /// logo when its settings or region changed.
    fn draw(&mut self, f: &OverlayFrame) -> Drawn {
        let mut d = Drawn::default();
        for cam in [Camera::Front, Camera::Rear] {
            let c = cam_index(cam);
            let Some(t) = self.targets[c] else {
                self.hide(c * 2);
                self.hide(c * 2 + 1);
                self.stamps[c].reset();
                if cam == Camera::Front {
                    self.hide(PERF);
                }
                continue;
            };
            match self.draw_stamp(c, t, f, &mut d.upload) {
                Ok(p) => d.add(p),
                Err(e) => {
                    d.errors.push(format!("{cam:?}: {e}"));
                    self.hide(c * 2);
                    self.stamps[c].reset();
                }
            }
            let i = c * 2 + 1;
            if self.slots[i].shown_on(t, f.burnin) {
                continue;
            }
            match osd::logo(&f.burnin, t.scale()) {
                Some(bm) => {
                    let t0 = Instant::now();
                    let r = self.show(i, t, &bm, f.burnin);
                    d.upload += t0.elapsed();
                    if let Err(e) = r {
                        d.errors.push(format!("{cam:?}: {e}"));
                        self.hide(i);
                    }
                }
                None => self.hide(i),
            }
        }
        self.last = Some(*f);
        d
    }

    /// Paints camera `c`'s stamp for `f` and shows what changed (adds the MI_RGN time to
    /// `upload`).
    fn draw_stamp(
        &mut self,
        c: usize,
        t: Target,
        f: &OverlayFrame,
        upload: &mut Duration,
    ) -> io::Result<Painted> {
        let i = c * 2;
        // The painter is taken out for the call, so its bitmap is shown without a copy.
        let mut painter = std::mem::take(&mut self.stamps[c]);
        let r = match painter.paint(f, t.scale()) {
            None => {
                self.hide(i);
                Ok(Painted::Nothing)
            }
            Some(Painted::Nothing) if self.slots[i].shown_on(t, f.burnin) => Ok(Painted::Nothing),
            Some(what) => {
                let (bm, dirty, rows) = painter.for_canvas(self.format_of(i));
                let bm = bm.expect("painted");
                let t0 = Instant::now();
                let r = self.show_canvas(i, t, bm, dirty, &rows, f.burnin);
                *upload += t0.elapsed();
                r.map(|()| what)
            }
        };
        self.stamps[c] = painter;
        r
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
        let (bm, dirty, rows) = painter.for_canvas(self.format_of(PERF));
        let bm = bm.expect("painted");
        let t0 = Instant::now();
        let r = if what == Painted::Nothing && self.perf_on == Some(burnin) {
            Ok(what)
        } else {
            self.show_canvas(PERF, t, bm, dirty, &rows, burnin)
                .map(|()| what)
        };
        self.upload = t0.elapsed();
        self.perf = painter;
        if r.is_ok() {
            self.perf_on = Some(burnin);
        }
        r
    }

    /// Shows `bm` in slot `i`: through the region's canvas, copying into each canvas buffer
    /// only what changed (`dirty`: the painter's rectangles since its last paint; `rows`: the
    /// palette indices of those copied from sprites, [`osd::ForCanvas`]), or with
    /// `MI_RGN_SetBitMap` of the whole card when the slot's canvas did not check out.
    fn show_canvas(
        &mut self,
        i: usize,
        t: Target,
        bm: &Bitmap,
        dirty: &[Rect],
        rows: &[Option<&[u8]>],
        burnin: BurnIn,
    ) -> io::Result<()> {
        if self.canvas[i].ok == Some(false) {
            return self.show(i, t, bm, burnin);
        }
        let size = self.size_for(i, bm, burnin);
        self.ensure(i, t, size, burnin)?;
        let place = Place::new(bm, size, self.slots[i].anchor, t.mirror);
        let cs = &mut self.canvas[i];
        if cs.placed != Some((bm.w, bm.h)) {
            cs.log.record(&[Rect::all(size.0, size.1)]);
            cs.placed = Some((bm.w, bm.h));
        } else if !dirty.is_empty() {
            let rects: Vec<Rect> = dirty.iter().map(|r| place.to_region(*r)).collect();
            cs.log.record(&rects);
        }
        // This paint's sprite rectangles in region coordinates: their pixels are the bitmap's
        // now, so a buffer needing that rectangle gets the indices as they are.
        let sprites: Vec<Sprite> = dirty
            .iter()
            .zip(rows)
            .filter_map(|(r, ix)| Some((place.to_region(*r), *r, (*ix)?)))
            .collect();
        if self.update_canvas(i, bm, place, &sprites)? {
            return Ok(());
        }
        eprintln!(
            "recorderd: {}: the region's canvas does not match it; MI_RGN_SetBitMap from now on",
            label(i)
        );
        self.canvas[i].ok = Some(false);
        self.show(i, t, bm, burnin)
    }

    /// Brings slot `i`'s canvas up to `bm` at `place`; false (nothing written) when the
    /// canvas is not what recorderd made. Every `MI_RGN_GetCanvasInfo` that succeeds is paired
    /// with one `MI_RGN_UpdateCanvas`, and both are only called on the region while it is
    /// attached.
    fn update_canvas(
        &mut self,
        i: usize,
        bm: &Bitmap,
        place: Place,
        sprites: &[Sprite],
    ) -> io::Result<bool> {
        let s = &self.slots[i];
        let Some((w, h)) = s.size else {
            return Err(io::Error::other(format!("{}: no region", label(i))));
        };
        let handle = s.handle;
        let f = self.format_of(i);
        let mut c = RgnCanvas::default();
        // SAFETY: `c` is larger than the driver's struct; a plain call on an attached region.
        let got = check("MI_RGN_GetCanvasInfo", unsafe {
            (self.rgn.MI_RGN_GetCanvasInfo)(handle, &mut c)
        });
        let cs = &mut self.canvas[i];
        if let Err(e) = got {
            return if cs.ok.is_none() {
                eprintln!("recorderd: {}: {e}", label(i));
                Ok(false)
            } else {
                Err(e)
            };
        }
        let fits = c.fits(w, h, f) && (place.w, place.h) == (w, h);
        if fits {
            if cs.ok.is_none() {
                eprintln!(
                    "recorderd: {}: drawn through its region's canvas ({w}x{h}, stride {})",
                    label(i),
                    c.stride
                );
                cs.ok = Some(true);
            }
            let rects = cs.log.needs(c.phy).unwrap_or_else(|| vec![Rect::all(w, h)]);
            let (dst, stride) = (c.virt as *mut u8, c.stride as usize);
            for r in rects {
                self.work[i].canvas_bytes += match sprites.iter().find(|s| s.0 == r) {
                    Some(&(_, b, ix)) => copy_indexed(bm, place, r, b, ix, dst, stride, f),
                    None => copy_placed(bm, place, r, dst, stride, f),
                };
            }
            cs.log.wrote(c.phy);
        }
        self.work[i].pairs += 1;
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
            && self.show_canvas(PERF, t, bm, &[], &[], b).is_err()
        {
            self.hide(PERF);
            self.perf_on = None;
        }
        self.perf = painter;
    }
}

/// Writes rectangle `r` of a region (region coordinates, clipped to it, widened to whole
/// bytes of format `f`) into its canvas at `dst`, whose rows are `stride` bytes apart: the
/// pixels of `bm` where it sits ([`Place`]), transparent elsewhere. Returns the bytes written.
fn copy_placed(bm: &Bitmap, p: Place, r: Rect, dst: *mut u8, stride: usize, f: Format) -> u64 {
    let x1 = (r.x + r.w).next_multiple_of(f.align()).min(p.w);
    let y1 = (r.y + r.h).min(p.h);
    let r = Rect {
        x: r.x - r.x % f.align(),
        ..r
    };
    if x1 <= r.x || y1 <= r.y {
        return 0;
    }
    let row_bytes = f.row_bytes(x1 - r.x) as usize;
    // The columns of the region the bitmap covers.
    let (a, b) = if p.mirror {
        (p.w - p.ox - bm.w, p.w - p.ox)
    } else {
        (p.ox, p.ox + bm.w)
    };
    let (lo, hi) = (a.max(r.x), b.min(x1));
    // A plain ARGB4444 row goes straight from the bitmap into the canvas: one copy, with
    // transparent pixels before and after it. Otherwise the row is put together first
    // (mirrored, or encoded) and copied once, so the canvas, which may be uncached, is
    // written in whole runs either way.
    let direct = f == Format::Argb4444 && !p.mirror;
    // I8 rows too are written from the bitmap straight into the encoded row.
    let direct8 = f == Format::I8 && !p.mirror;
    let mut row = if direct || direct8 {
        Vec::new()
    } else {
        vec![0u16; (x1 - r.x) as usize]
    };
    let mut out = if f == Format::Argb4444 {
        Vec::new()
    } else {
        vec![0u8; row_bytes]
    };
    for y in r.y..y1 {
        let src = (y >= p.oy && y < p.oy + bm.h && lo < hi)
            .then(|| &bm.px[((y - p.oy) * bm.w) as usize..][..bm.w as usize]);
        // SAFETY: the canvas holds p.h rows of `stride` ≥ row_bytes(p.w) bytes
        // (RgnCanvas::fits), and r.x is on a byte boundary, so row y < p.h from byte
        // row_bytes(r.x) on has room for the x1 − r.x ≤ p.w − r.x pixels.
        let d = unsafe { dst.add(y as usize * stride + f.row_bytes(r.x) as usize) };
        if direct {
            let (pre, mid) = match src {
                Some(_) => (((lo - r.x) * 2) as usize, ((hi - lo) * 2) as usize),
                None => (row_bytes, 0),
            };
            // SAFETY: pre + mid + the rest is row_bytes, inside the row (above); the source
            // is columns lo..hi of the bitmap's row, which it covers.
            unsafe {
                std::ptr::write_bytes(d, 0, pre);
                if let Some(s) = src {
                    let s = &s[(lo - a) as usize..(hi - a) as usize];
                    std::ptr::copy_nonoverlapping(s.as_ptr().cast::<u8>(), d.add(pre), mid);
                }
                std::ptr::write_bytes(d.add(pre + mid), 0, row_bytes - pre - mid);
            }
            continue;
        }
        if direct8 {
            // Entry 0 is transparent (palette::tests).
            out.fill(0);
            if let Some(s) = src {
                let o = &mut out[(lo - r.x) as usize..(hi - r.x) as usize];
                f.encode(&s[(lo - a) as usize..(hi - a) as usize], o);
            }
            // SAFETY: row_bytes inside the row (above).
            unsafe { std::ptr::copy_nonoverlapping(out.as_ptr(), d, row_bytes) };
            continue;
        }
        row.fill(0);
        if let Some(src) = src {
            let o = &mut row[(lo - r.x) as usize..(hi - r.x) as usize];
            if p.mirror {
                // Region column x shows bitmap column b − 1 − x.
                let s = &src[(b - hi) as usize..(b - lo) as usize];
                for (o, v) in o.iter_mut().zip(s.iter().rev()) {
                    *o = *v;
                }
            } else {
                o.copy_from_slice(&src[(lo - a) as usize..(hi - a) as usize]);
            }
        }
        let bytes: &[u8] = if f == Format::Argb4444 {
            // SAFETY: the u16 row seen as its bytes.
            unsafe { std::slice::from_raw_parts(row.as_ptr().cast::<u8>(), row_bytes) }
        } else {
            f.encode(&row, &mut out);
            &out
        };
        // SAFETY: row_bytes inside the row (above).
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), d, row_bytes) };
    }
    (row_bytes * (y1 - r.y) as usize) as u64
}

/// A rectangle copied from a sprite: in the region, in the bitmap, and its palette indices
/// (a byte a pixel, bitmap orientation).
type Sprite<'a> = (Rect, Rect, &'a [u8]);

/// The pixel of `bm` region column `x`, row `y` shows ([`Place`]; transparent outside it).
fn region_px(bm: &Bitmap, p: Place, x: u32, y: u32) -> u16 {
    let a = if p.mirror { p.w - p.ox - bm.w } else { p.ox };
    if y < p.oy || y >= p.oy + bm.h || x < a || x >= a + bm.w {
        return 0;
    }
    let col = if p.mirror { a + bm.w - 1 - x } else { x - a };
    bm.px[((y - p.oy) * bm.w + col) as usize]
}

/// [`copy_placed`] for rectangle `r` of an indexed region that a sprite filled: its indices
/// `ix` (rectangle `b` of the bitmap) are copied, mirrored as the region is; only the pixel
/// a row gains at either end from I4's byte alignment is looked up.
#[allow(clippy::too_many_arguments)]
fn copy_indexed(
    bm: &Bitmap,
    p: Place,
    r: Rect,
    b: Rect,
    ix: &[u8],
    dst: *mut u8,
    stride: usize,
    f: Format,
) -> u64 {
    let x1 = (r.x + r.w).next_multiple_of(f.align()).min(p.w);
    let x0 = r.x - r.x % f.align();
    if (r.w, r.h) != (b.w, b.h)
        || ix.len() != (b.w * b.h) as usize
        || r.y + r.h > p.h
        || x1 < r.x + r.w
    {
        return copy_placed(bm, p, r, dst, stride, f);
    }
    let row_bytes = f.row_bytes(x1 - x0) as usize;
    let mut row = vec![0u8; (x1 - x0) as usize];
    let mut out = vec![0u8; row_bytes];
    let (lead, w) = ((r.x - x0) as usize, r.w as usize);
    for (src, y) in ix.chunks_exact(w).zip(r.y..r.y + r.h) {
        let mid = &mut row[lead..lead + w];
        if p.mirror {
            for (o, v) in mid.iter_mut().zip(src.iter().rev()) {
                *o = *v;
            }
        } else {
            mid.copy_from_slice(src);
        }
        if lead > 0 {
            row[0] = f.index_of(region_px(bm, p, x0, y));
        }
        if lead + w < row.len() {
            row[lead + w] = f.index_of(region_px(bm, p, r.x + r.w, y));
        }
        f.pack(&row, &mut out);
        // SAFETY: the canvas holds p.h rows of `stride` ≥ row_bytes(p.w) bytes
        // (RgnCanvas::fits); x0 is on a byte boundary and x1 ≤ p.w, y < p.h (checked above).
        unsafe {
            std::ptr::copy_nonoverlapping(
                out.as_ptr(),
                dst.add(y as usize * stride + f.row_bytes(x0) as usize),
                row_bytes,
            );
        }
    }
    (row_bytes * r.h as usize) as u64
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

/// What decides whether a frame needs a redraw: everything that ends up as pixels. The
/// clock and the position by value (formatting them for every speed was a third of the
/// stamp's cost); the speed as it reads, so a fix that reads the same draws nothing.
type DrawKey = (BurnIn, Option<i64>, String, Option<(u64, u64)>);

fn draw_key(f: &OverlayFrame) -> DrawKey {
    let b = &f.burnin;
    let time = f.local_s.filter(|_| b.datetime);
    let pos = f
        .position
        .filter(|_| b.gps)
        .map(|(la, lo)| (la.to_bits(), lo.to_bits()));
    (*b, time, b.speed_text(f.speed_mps), pos)
}

/// What waits for the drawing thread: the newest stamp frame and the newest card.
#[derive(Default)]
struct Mail {
    stamp: Option<OverlayFrame>,
    /// The newest frame posted whole; a new speed goes into it ([`Osd::post_speed`]).
    base: Option<OverlayFrame>,
    /// `Some(None)`: hide the card.
    perf: Option<Option<Card>>,
    stop: bool,
}

#[derive(Default)]
struct Mailbox {
    mail: Mutex<Mail>,
    cv: Condvar,
}

impl Mail {
    fn post(&mut self, f: &OverlayFrame) {
        self.stamp = Some(*f);
        self.base = Some(*f);
    }

    fn post_speed(&mut self, speed_mps: Option<f64>) {
        if let Some(b) = self.base.as_mut() {
            b.speed_mps = speed_mps;
            self.stamp = Some(*b);
        }
    }
}

impl Mailbox {
    fn put(&self, f: impl FnOnce(&mut Mail)) {
        f(&mut self.mail.lock().expect("osd mail"));
        self.cv.notify_one();
    }
}

/// Drawing time of a card, logged every [`DrawStats::EVERY`]: all of it, and the part spent
/// handing it to MI_RGN.
#[derive(Debug)]
struct DrawStats {
    /// The card, and what its partial draws are called in the line.
    what: &'static str,
    part: &'static str,
    since: Option<Instant>,
    full: u32,
    cells: u32,
    total: Duration,
    max: Duration,
    upload: Duration,
    work: Work,
}

impl DrawStats {
    const EVERY: Duration = Duration::from_secs(30);

    fn new(what: &'static str, part: &'static str) -> Self {
        Self {
            what,
            part,
            since: None,
            full: 0,
            cells: 0,
            total: Duration::ZERO,
            max: Duration::ZERO,
            upload: Duration::ZERO,
            work: Work::default(),
        }
    }

    /// One draw that took `took`, `upload` and `work` of it in MI_RGN; the period starts at
    /// the first draw (not at a call that drew nothing).
    fn add(
        &mut self,
        what: Painted,
        took: Duration,
        upload: Duration,
        work: Work,
    ) -> Option<String> {
        self.work.add(work);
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
            "recorderd: {}: {} draws in {:.0} s ({} whole, {} {}), \
             mean {:.2} ms (MI_RGN {:.2} ms: {:.1} KB, {:.1} canvas updates), max {:.2} ms",
            self.what,
            self.full + self.cells,
            since.elapsed().as_secs_f64(),
            self.full,
            self.cells,
            self.part,
            self.total.as_secs_f64() * 1000.0 / n,
            self.upload.as_secs_f64() * 1000.0 / n,
            self.work.bytes() as f64 / 1024.0 / n,
            f64::from(self.work.pairs) / n,
            self.max.as_secs_f64() * 1000.0
        );
        *self = Self::new(self.what, self.part);
        Some(line)
    }
}

/// The burn-in threads' CPU, logged every [`CpuLog::EVERY`] while they work: user and system
/// time of `osd` and `perf-feed` (their MI_RGN ioctls run in them) against the budget of 2 %
/// of one core (README "Burn-in").
struct CpuLog {
    since: Instant,
    then: Vec<crate::sys::TaskCpu>,
}

impl CpuLog {
    const EVERY: Duration = Duration::from_secs(60);

    fn new() -> Self {
        Self {
            since: Instant::now(),
            then: crate::sys::threads(),
        }
    }

    /// The line, once a period is over.
    fn tick(&mut self) -> Option<String> {
        let secs = self.since.elapsed().as_secs_f64();
        if secs < Self::EVERY.as_secs_f64() {
            return None;
        }
        let now = crate::sys::threads();
        let used: Vec<(String, f64)> = crate::sys::cpu_since(&self.then, &now)
            .into_iter()
            .filter(|(n, _, _)| super::hwtest::OSD_THREADS.contains(&n.as_str()))
            .map(|(n, _, ms)| (n, ms / secs))
            .collect();
        *self = Self {
            since: Instant::now(),
            then: now,
        };
        Some(cpu_line(&used))
    }
}

/// `recorderd: burn-in CPU: osd 3.10 ms/s, perf-feed 0.40 ms/s: 0.35 % of one core (budget 2 %)`.
fn cpu_line(used: &[(String, f64)]) -> String {
    let total: f64 = used.iter().map(|(_, v)| v).sum();
    let each: Vec<String> = used
        .iter()
        .map(|(n, v)| format!("{n} {v:.2} ms/s"))
        .collect();
    format!(
        "recorderd: burn-in CPU: {}: {:.2} % of one core (budget {} %)",
        each.join(", "),
        total / 10.0,
        super::hwtest::OSD_BUDGET_MS_PER_S / 10.0
    )
}

/// The drawing thread's own state.
struct Painter {
    regions: Arc<Mutex<Regions>>,
    error: Arc<Mutex<Option<String>>>,
    last_key: Option<DrawKey>,
    burnin: Option<BurnIn>,
    card: Option<Card>,
    perf_off_until: Option<Instant>,
    stats: DrawStats,
    stamp_stats: DrawStats,
}

impl Painter {
    /// Draws a stamp frame; true when it also redrew the card (the burn-in changed).
    fn stamp(&mut self, f: &OverlayFrame) -> bool {
        let changed = self.burnin != Some(f.burnin);
        self.burnin = Some(f.burnin);
        let key = draw_key(f);
        if self.last_key.as_ref() != Some(&key) {
            let t0 = Instant::now();
            let (d, work) = {
                let mut g = self.regions.lock().expect("regions");
                (g.draw(f), g.take_work())
            };
            let what = d.what.unwrap_or(Painted::Nothing);
            if let Some(line) = self.stamp_stats.add(what, t0.elapsed(), d.upload, work) {
                eprintln!("{line}");
            }
            let errors = d.errors;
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
        let (r, upload, work) = {
            let mut g = self.regions.lock().expect("regions");
            let r = g.draw_perf(card, b);
            (r, g.upload, g.take_work())
        };
        match r {
            Ok(what) => {
                if let Some(line) = self.stats.add(what, t0.elapsed(), upload, work) {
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
        format: Format,
    ) -> io::Result<Self> {
        let rgn = RgnApi::resolve(a)?;
        let mut pal = match format {
            Format::Argb4444 => RgnPalette([RgnColor::default(); 256]),
            _ => super::palette::palette(),
        };
        // SAFETY: valid palette; plain call.
        check("MI_RGN_Init", unsafe { (rgn.MI_RGN_Init)(&mut pal) })?;
        if format != Format::Argb4444 {
            eprintln!("recorderd: burn-in: stamps and card as {format:?} through a palette");
        }
        let regions = Arc::new(Mutex::new(Regions::new(rgn, front, rear, format)));
        let error = Arc::new(Mutex::new(None));
        let mail = Arc::new(Mailbox::default());
        let mut p = Painter {
            regions: regions.clone(),
            error: error.clone(),
            last_key: None,
            burnin: None,
            card: None,
            perf_off_until: None,
            stats: DrawStats::new("performance card", "cells only"),
            stamp_stats: DrawStats::new("stamp", "speed only"),
        };
        let m2 = mail.clone();
        std::thread::Builder::new()
            .name("osd".into())
            .spawn(move || {
                let mut cpu = CpuLog::new();
                loop {
                    if let Some(line) = cpu.tick() {
                        eprintln!("{line}");
                    }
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
        self.mail.put(|m| m.post(f));
    }

    /// Hands the drawing thread a new speed for the stamp: the last frame posted with
    /// `speed_mps` (nothing before the first frame). Never blocks.
    pub fn post_speed(&self, speed_mps: Option<f64>) {
        self.mail.put(|m| m.post_speed(speed_mps));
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

    /// What MI_RGN costs on this camera (`hw-test --rgn-bench`): for each format and two
    /// region sizes, a spare region on the front is made, and the calling thread's CPU time
    /// (user and system: the ioctls run in it) and wall time are taken per
    /// `GetCanvasInfo`/`UpdateCanvas` pair writing nothing, a digit's rectangle, and the
    /// whole canvas. The fit `pair + bytes × per_byte (+ region size)` is the burn-in's cost
    /// model (README "Burn-in"). Writes only transparent pixels; the burn-in must be idle.
    pub fn bench(&self) -> serde_json::Value {
        let r = self.regions.lock().expect("regions");
        let Some(t) = r.targets[0] else {
            return serde_json::json!({"error": "no front"});
        };
        let formats = [Format::Argb4444, Format::I8, Format::I4 { hi_first: false }];
        let mut out = Vec::new();
        for f in formats {
            for (w, h) in [(256u32, 128u32), (1136, 368)] {
                out.push(bench_one(&r.rgn, t, f, w, h));
            }
        }
        serde_json::Value::Array(out)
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

/// Handle of [`Osd::bench`]'s spare region (the slots use 0–4).
const BENCH_HANDLE: u32 = 7;

/// One region of [`Osd::bench`].
fn bench_one(rgn: &RgnApi, t: Target, f: Format, w: u32, h: u32) -> serde_json::Value {
    use serde_json::json;
    let attr = RgnAttr {
        kind: 0,
        pixfmt: f.pixfmt(),
        size: RgnSize { w, h },
    };
    let show = RgnChnAttr {
        show: 1,
        x: 64,
        y: 64,
        layer: 0,
        const_alpha: 0,
        alpha: [0, 0xff],
        ..RgnChnAttr::default()
    };
    let name = format!("{f:?} {w}x{h}");
    // SAFETY: valid structures, plain calls on a handle no slot uses.
    if let Err(e) = check("MI_RGN_Create", unsafe {
        (rgn.MI_RGN_Create)(BENCH_HANDLE, &attr)
    }) {
        return json!({"region": name, "error": e.to_string()});
    }
    // SAFETY: as above.
    if let Err(e) = check("MI_RGN_AttachToChn", unsafe {
        (rgn.MI_RGN_AttachToChn)(BENCH_HANDLE, &t.dest, &show)
    }) {
        // SAFETY: plain call on the region just made.
        unsafe { (rgn.MI_RGN_Destroy)(BENCH_HANDLE) };
        return json!({"region": name, "error": e.to_string()});
    }
    let mut phys = Vec::new();
    let mut info = RgnCanvas::default();
    let mut fits = false;
    // (bytes per row written, rows): nothing, a 4K speed digit (96×112), everything.
    let mut run = |cols: u32, rows: u32, n: u32| -> Result<(f64, f64), String> {
        let (c0, w0) = (crate::sys::thread_cpu_ns(), Instant::now());
        for _ in 0..n {
            let mut c = RgnCanvas::default();
            // SAFETY: `c` is larger than the driver's struct; a plain call.
            check("MI_RGN_GetCanvasInfo", unsafe {
                (rgn.MI_RGN_GetCanvasInfo)(BENCH_HANDLE, &mut c)
            })
            .map_err(|e| e.to_string())?;
            if !phys.contains(&c.phy) {
                phys.push(c.phy);
            }
            fits = c.fits(w, h, f);
            info = c;
            if fits {
                let row = f.row_bytes(cols.min(w)) as usize;
                for y in 0..rows.min(h) as usize {
                    // SAFETY: the canvas holds h rows of `stride` ≥ row_bytes(w) bytes.
                    unsafe {
                        std::ptr::write_bytes(
                            (c.virt as *mut u8).add(y * c.stride as usize),
                            0,
                            row,
                        )
                    };
                }
            }
            // SAFETY: plain call, pairing the GetCanvasInfo above.
            check("MI_RGN_UpdateCanvas", unsafe {
                (rgn.MI_RGN_UpdateCanvas)(BENCH_HANDLE)
            })
            .map_err(|e| e.to_string())?;
        }
        let n = f64::from(n);
        Ok((
            (crate::sys::thread_cpu_ns() - c0) as f64 / 1e3 / n,
            w0.elapsed().as_secs_f64() * 1e6 / n,
        ))
    };
    let us = |r: Result<(f64, f64), String>| match r {
        Ok((cpu, wall)) => json!({"cpu_us": (cpu * 10.0).round() / 10.0,
                                  "wall_us": (wall * 10.0).round() / 10.0}),
        Err(e) => json!({"error": e}),
    };
    let empty = us(run(0, 0, 200));
    let digit = us(run(96, 112, 200));
    let full = us(run(w, h, 100));
    // SAFETY: plain calls on the region made above.
    unsafe {
        (rgn.MI_RGN_DetachFromChn)(BENCH_HANDLE, &t.dest);
        (rgn.MI_RGN_Destroy)(BENCH_HANDLE);
    }
    json!({
        "region": name,
        "canvas": {"pixfmt": info.pixfmt, "stride": info.stride, "fits": fits,
                   "buffers": phys.len()},
        "pair_writing_nothing": empty,
        "pair_writing_a_digit": digit,
        "digit_bytes": f.row_bytes(96) * 112,
        "pair_writing_everything": full,
        "region_bytes": f.row_bytes(w) * h,
    })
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
    use crate::hal::sigmastar::osdload;
    use crate::hal::sigmastar::types::rgn_pixfmt;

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
        assert!(good.fits(640, 80, Format::Argb4444));
        assert!(!good.fits(656, 80, Format::Argb4444));
        assert!(!good.fits(640, 82, Format::Argb4444));
        // cardv's I4 region: another format and a quarter of the stride; it fits as I4.
        let i4 = RgnCanvas {
            stride: 320,
            pixfmt: 3,
            ..good
        };
        assert!(!i4.fits(640, 80, Format::Argb4444));
        assert!(i4.fits(640, 80, Format::I4 { hi_first: false }));
        assert!(!good.fits(640, 80, Format::I8));
        assert!(!RgnCanvas { virt: 0, ..good }.fits(640, 80, Format::Argb4444));
        assert!(
            !RgnCanvas {
                stride: 1200,
                ..good
            }
            .fits(640, 80, Format::Argb4444)
        );
        assert!(
            !RgnCanvas {
                stride: 4096,
                ..good
            }
            .fits(640, 80, Format::Argb4444)
        );
        assert!(
            RgnCanvas {
                stride: 1344,
                ..good
            }
            .fits(640, 80, Format::Argb4444)
        );
    }

    /// Copying a rectangle into a padded canvas touches only that rectangle.
    #[test]
    fn copy_placed_writes_only_the_rectangle() {
        let bm = Bitmap {
            w: 16,
            h: 4,
            px: (0..64).map(|i| i as u16 + 1).collect(),
        };
        let stride = 16 * 2 + 8;
        let mut canvas = vec![0u8; stride * 4];
        let p = Place::new(&bm, (16, 4), Anchor::TopLeft, false);
        assert_eq!(
            copy_placed(
                &bm,
                p,
                r(2, 1, 3, 2),
                canvas.as_mut_ptr(),
                stride,
                Format::Argb4444
            ),
            12
        );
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
        copy_placed(
            &bm,
            p,
            r(14, 3, 8, 8),
            canvas.as_mut_ptr(),
            stride,
            Format::Argb4444,
        );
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
    fn cpu_line_sums_the_burn_in_threads() {
        let line = cpu_line(&[("osd".into(), 3.1), ("perf-feed".into(), 0.4)]);
        assert_eq!(
            line,
            "recorderd: burn-in CPU: osd 3.10 ms/s, perf-feed 0.40 ms/s: 0.35 % of one core \
             (budget 2 %)"
        );
    }

    #[test]
    fn stats_period_starts_at_the_first_draw() {
        let mut s = DrawStats::new("performance card", "cells only");
        assert_eq!(
            s.add(
                Painted::Nothing,
                Duration::ZERO,
                Duration::ZERO,
                Work::default()
            ),
            None
        );
        assert!(s.since.is_none());
        assert_eq!(
            s.add(
                Painted::Full,
                Duration::from_millis(5),
                Duration::ZERO,
                Work {
                    pairs: 1,
                    canvas_bytes: 3072,
                    ..Work::default()
                }
            ),
            None
        );
        assert!(s.since.is_some());
        s.since = Some(Instant::now() - DrawStats::EVERY);
        let line = s
            .add(
                Painted::Cells(1),
                Duration::from_millis(3),
                Duration::from_millis(1),
                Work {
                    pairs: 2,
                    canvas_bytes: 1024,
                    ..Work::default()
                },
            )
            .expect("a line");
        assert!(line.contains("2.0 KB, 1.5 canvas updates"), "{line}");
        assert!(line.contains("2 draws"), "{line}");
        assert!(line.contains("(1 whole, 1 cells only)"), "{line}");
        assert!(line.contains("mean 4.00 ms (MI_RGN 0.50 ms: "), "{line}");
    }
    /// A stand-in for MI_RGN on the host: regions with one or two canvas buffers (rows padded
    /// past the width, as a driver may), what `SetBitMap` and `UpdateCanvas` were called for.
    mod fake {
        use super::*;
        use std::cell::RefCell;
        use std::collections::HashMap;

        pub struct Region {
            pub w: u32,
            pub h: u32,
            pub pixfmt: u32,
            pub stride: usize,
            /// u32 storage keeps the buffers 4-byte aligned, as `RgnCanvas::fits` wants.
            pub bufs: Vec<Vec<u32>>,
            pub next: usize,
            pub set_bitmaps: u32,
            pub updates: u32,
            pub mapped: bool,
        }

        /// Bytes of a row of `w` pixels in `pixfmt`.
        pub fn row_of(pixfmt: u32, w: u32) -> usize {
            match pixfmt {
                rgn_pixfmt::I8 => w as usize,
                rgn_pixfmt::I4 => w.div_ceil(2) as usize,
                _ => w as usize * 2,
            }
        }

        impl Region {
            /// Buffer `b`'s rows, without the padding.
            pub fn raw(&self, b: usize) -> Vec<u8> {
                let bytes: Vec<u8> = self.bufs[b].iter().flat_map(|v| v.to_ne_bytes()).collect();
                let row = row_of(self.pixfmt, self.w);
                (0..self.h as usize)
                    .flat_map(|y| bytes[y * self.stride..][..row].to_vec())
                    .collect()
            }

            /// Buffer `b` as w×h pixels (ARGB4444 regions).
            pub fn pixels(&self, b: usize) -> Vec<u16> {
                assert_eq!(self.pixfmt, rgn_pixfmt::ARGB4444);
                let bytes: Vec<u8> = self.bufs[b].iter().flat_map(|v| v.to_ne_bytes()).collect();
                (0..self.h as usize)
                    .flat_map(|y| {
                        let row = &bytes[y * self.stride..];
                        (0..self.w as usize)
                            .map(move |x| u16::from_ne_bytes([row[2 * x], row[2 * x + 1]]))
                    })
                    .collect()
            }

            /// Every pixel of every buffer set to [`POISON`]; returns what they held.
            pub fn poison(&mut self) -> Vec<Vec<u32>> {
                let word = u32::from(POISON) | (u32::from(POISON) << 16);
                let was = self.bufs.clone();
                for b in &mut self.bufs {
                    b.fill(word);
                }
                was
            }

            /// Puts back what [`Region::poison`] took where nothing was written since.
            pub fn unpoison(&mut self, was: &[Vec<u32>]) {
                for (b, w) in self.bufs.iter_mut().zip(was) {
                    for (v, old) in b.iter_mut().zip(w) {
                        let (lo, hi) = (*v & 0xffff, *v >> 16);
                        let (olo, ohi) = (*old & 0xffff, *old >> 16);
                        let lo = if lo == u32::from(POISON) { olo } else { lo };
                        let hi = if hi == u32::from(POISON) { ohi } else { hi };
                        *v = lo | (hi << 16);
                    }
                }
            }
        }

        /// A pixel no card ever has (no alpha, some colour).
        pub const POISON: u16 = 0x0123;

        #[derive(Default)]
        pub struct Driver {
            pub regions: HashMap<u32, Region>,
            /// Canvas buffers per region (1 when 0).
            pub buffers: usize,
            /// Answer `GetCanvasInfo` with another pixel format.
            pub wrong_format: bool,
        }

        thread_local! {
            pub static D: RefCell<Driver> = RefCell::new(Driver::default());
        }

        pub fn with<R>(f: impl FnOnce(&mut Driver) -> R) -> R {
            D.with(|d| f(&mut d.borrow_mut()))
        }

        unsafe extern "C" fn init(_: *mut RgnPalette) -> i32 {
            0
        }
        unsafe extern "C" fn deinit() -> i32 {
            0
        }
        unsafe extern "C" fn create(handle: u32, a: *const RgnAttr) -> i32 {
            // SAFETY: the caller passes a valid attribute.
            let a = unsafe { *a };
            with(|d| {
                let stride = (row_of(a.pixfmt, a.size.w) + 8).next_multiple_of(4);
                let n = d.buffers.max(1);
                let words = stride * a.size.h as usize / 4;
                d.regions.insert(
                    handle,
                    Region {
                        w: a.size.w,
                        h: a.size.h,
                        pixfmt: a.pixfmt,
                        stride,
                        bufs: vec![vec![0; words]; n],
                        next: 0,
                        set_bitmaps: 0,
                        updates: 0,
                        mapped: false,
                    },
                );
            });
            0
        }
        unsafe extern "C" fn destroy(handle: u32) -> i32 {
            with(|d| d.regions.remove(&handle).map_or(1, |_| 0))
        }
        unsafe extern "C" fn attach(_: u32, _: *const ChnPort, _: *const RgnChnAttr) -> i32 {
            0
        }
        unsafe extern "C" fn detach(_: u32, _: *const ChnPort) -> i32 {
            0
        }
        unsafe extern "C" fn set_bitmap(handle: u32, b: *const RgnBitmap) -> i32 {
            // SAFETY: the caller passes a bitmap of size.w × size.h pixels in its format.
            let b = unsafe { *b };
            let row = row_of(b.pixfmt, b.size.w);
            let data =
                unsafe { std::slice::from_raw_parts(b.data.cast::<u8>(), row * b.size.h as usize) };
            with(|d| {
                let r = d.regions.get_mut(&handle).expect("region");
                assert_eq!((b.size.w, b.size.h, b.pixfmt), (r.w, r.h, r.pixfmt));
                r.set_bitmaps += 1;
                let stride = r.stride;
                for buf in &mut r.bufs {
                    let bytes = buf.as_mut_ptr().cast::<u8>();
                    for (y, src) in data.chunks(row).enumerate() {
                        // SAFETY: row y of the buffer has room for a row of the format.
                        unsafe {
                            std::ptr::copy_nonoverlapping(src.as_ptr(), bytes.add(y * stride), row);
                        }
                    }
                }
            });
            0
        }
        unsafe extern "C" fn get_canvas(handle: u32, c: *mut RgnCanvas) -> i32 {
            with(|d| {
                let wrong = d.wrong_format;
                let Some(r) = d.regions.get_mut(&handle) else {
                    return 1;
                };
                assert!(!r.mapped, "GetCanvasInfo twice without UpdateCanvas");
                r.mapped = true;
                let b = r.next;
                // SAFETY: the caller passes room for the struct.
                unsafe {
                    *c = RgnCanvas {
                        phy: 0x0c00_0000 + u64::from(handle) * 0x10_0000 + b as u64 * 0x8_0000,
                        virt: r.bufs[b].as_mut_ptr() as usize,
                        size: RgnSize { w: r.w, h: r.h },
                        stride: r.stride as u32,
                        pixfmt: if wrong { 0x7f } else { r.pixfmt },
                        spare: [0; 8],
                    };
                }
                0
            })
        }
        unsafe extern "C" fn update_canvas(handle: u32) -> i32 {
            with(|d| {
                let r = d.regions.get_mut(&handle).expect("region");
                assert!(r.mapped, "UpdateCanvas without GetCanvasInfo");
                r.mapped = false;
                r.updates += 1;
                r.next = (r.next + 1) % r.bufs.len();
                0
            })
        }

        pub fn api() -> RgnApi {
            RgnApi {
                MI_RGN_Init: init,
                MI_RGN_DeInit: deinit,
                MI_RGN_Create: create,
                MI_RGN_Destroy: destroy,
                MI_RGN_AttachToChn: attach,
                MI_RGN_DetachFromChn: detach,
                MI_RGN_SetBitMap: set_bitmap,
                MI_RGN_GetCanvasInfo: get_canvas,
                MI_RGN_UpdateCanvas: update_canvas,
            }
        }
    }

    fn burnin() -> BurnIn {
        BurnIn {
            logo: true,
            datetime: true,
            speed: true,
            gps: true,
            background: crate::hal::Background::Translucent,
            date: crate::hal::DateStyle::Text,
            time_12h: false,
            mph: false,
            performance: true,
        }
    }

    fn frame(kmh: Option<f64>) -> OverlayFrame {
        OverlayFrame {
            burnin: burnin(),
            local_s: Some(1_797_197_076),
            speed_mps: kmh.map(|v| v / 3.6),
            position: Some((12.97194, 77.59369)),
        }
    }

    /// Front 4K and the rear 1080p mirrored (the default `rear_mirror`), on the fake driver
    /// with `buffers` canvas buffers per region.
    fn regions(buffers: usize, wrong_format: bool) -> Regions {
        regions_in(buffers, wrong_format, Format::Argb4444)
    }

    /// [`regions`] with the busy regions in `format`.
    fn regions_in(buffers: usize, wrong_format: bool, format: Format) -> Regions {
        fake::with(|d| {
            *d = fake::Driver {
                buffers,
                wrong_format,
                ..fake::Driver::default()
            }
        });
        Regions::new(
            fake::api(),
            front_target(3840, 2160),
            Some(rear_target(3, 1920, 1080, true)),
            format,
        )
    }

    /// What `MI_RGN_SetBitMap` would show for camera `c`'s stamp of `f` in its region.
    fn expected_stamp(r: &Regions, c: usize, f: &OverlayFrame) -> Vec<u16> {
        let t = r.targets[c].expect("target");
        let bm = osd::stamp(f, t.scale()).expect("stamp");
        let s = &r.slots[c * 2];
        let (w, h) = s.size.expect("region");
        let mut px = pad(&bm, w, h, s.anchor);
        if t.mirror {
            mirror_rows(&mut px, w);
        }
        px
    }

    fn region<R>(handle: u32, f: impl FnOnce(&mut fake::Region) -> R) -> R {
        fake::with(|d| f(d.regions.get_mut(&handle).expect("region")))
    }

    /// A new speed reaches the canvas as the speed's cell only, on the front and on the
    /// mirrored rear; every buffer ends up as `MI_RGN_SetBitMap` of the whole stamp would
    /// leave it. The logo is not drawn again.
    #[test]
    fn stamp_speed_redraws_only_its_cell_in_the_canvas() {
        for buffers in [1, 2] {
            let mut r = regions(buffers, false);
            let f = frame(Some(72.0));
            let d = r.draw(&f);
            assert!(d.errors.is_empty(), "{:?}", d.errors);
            assert_eq!(d.what, Some(Painted::Full));
            let logo_maps = [region(1, |g| g.set_bitmaps), region(3, |g| g.set_bitmaps)];
            assert_eq!(logo_maps, [1, 1]);
            let mut speeds = vec![73.0, 74.0, 79.0, 80.0, 100.0, 99.0];
            speeds.push(99.0);
            let mut last = f;
            for kmh in speeds {
                let g = OverlayFrame {
                    speed_mps: Some(kmh / 3.6),
                    ..last
                };
                // Poison every canvas: whatever is written now is no longer the sentinel.
                let saved = [region(0, |x| x.poison()), region(2, |x| x.poison())];
                let d = r.draw(&g);
                assert!(d.errors.is_empty(), "{:?}", d.errors);
                let same = speed_same(&last, &g);
                assert_eq!(
                    d.what,
                    Some(if same {
                        Painted::Nothing
                    } else {
                        Painted::Cells(2)
                    }),
                    "{kmh}"
                );
                for c in [0, 1] {
                    let t = r.targets[c].expect("target");
                    let (w, h) = r.slots[c * 2].size.expect("region");
                    let bm = r.stamps[c].bitmap().expect("bitmap");
                    let place = Place::new(bm, (w, h), r.slots[c * 2].anchor, t.mirror);
                    let dirty: Vec<Rect> = r.stamps[c]
                        .dirty()
                        .iter()
                        .map(|d| place.to_region(*d))
                        .collect();
                    let px = region(c as u32 * 2, |x| x.pixels((x.next + buffers - 1) % buffers));
                    let written: Vec<usize> =
                        (0..px.len()).filter(|i| px[*i] != fake::POISON).collect();
                    let inside = |i: usize| {
                        let (x, y) = (i as u32 % w, i as u32 / w);
                        dirty
                            .iter()
                            .any(|d| x >= d.x && x < d.x + d.w && y >= d.y && y < d.y + d.h)
                    };
                    if buffers == 1 || same {
                        // Only the cell's rectangle was written, and it is small.
                        assert!(written.iter().all(|i| inside(*i)), "{c} {kmh}");
                        let area: u32 = dirty.iter().map(|d| d.w * d.h).sum();
                        assert_eq!(written.len() as u32, area, "{c} {kmh}");
                        assert!(area < w * h / 8, "{c} {kmh}: {area} of {}", w * h);
                    }
                }
                region(0, |x| x.unpoison(&saved[0]));
                region(2, |x| x.unpoison(&saved[1]));
                last = g;
            }
            // Each buffer, when written, shows the newest stamp exactly as SetBitMap would.
            for _ in 0..buffers + 1 {
                let g = OverlayFrame {
                    speed_mps: last.speed_mps.map(|v| v + 1.0),
                    ..last
                };
                r.draw(&g);
                last = g;
                for c in [0, 1] {
                    let want = expected_stamp(&r, c, &last);
                    let got = region(c as u32 * 2, |x| x.pixels((x.next + buffers - 1) % buffers));
                    assert!(got == want, "camera {c}, {buffers} buffers");
                }
            }
            // No SetBitMap for the stamps, none again for the logos.
            assert_eq!(region(0, |g| g.set_bitmaps), 0);
            assert_eq!(region(2, |g| g.set_bitmaps), 0);
            assert_eq!(
                [region(1, |g| g.set_bitmaps), region(3, |g| g.set_bitmaps)],
                logo_maps
            );
        }
    }

    fn speed_same(a: &OverlayFrame, b: &OverlayFrame) -> bool {
        a.burnin.speed_text(a.speed_mps) == b.burnin.speed_text(b.speed_mps)
    }

    /// A stamp narrower than its region (the date got shorter) sits at the region's corner,
    /// transparent beside it, and its speed still goes in as the cell only.
    #[test]
    fn a_smaller_stamp_sits_at_its_corner_of_the_canvas() {
        let mut r = regions(1, false);
        // Without the position the date sets the width: take the widest and narrowest day of a
        // week.
        let day = |n: i64| {
            let mut f = OverlayFrame {
                local_s: Some(1_797_197_076 + n * 86_400),
                ..frame(Some(50.0))
            };
            f.burnin.gps = false;
            f
        };
        let widths: Vec<u32> = (0..7)
            .map(|n| osd::stamp(&day(n), Scale::Uhd).expect("stamp").w)
            .collect();
        let wide = (0..7).max_by_key(|n| widths[*n as usize]).expect("day");
        let narrow = (0..7).min_by_key(|n| widths[*n as usize]).expect("day");
        assert!(
            widths[wide as usize] > widths[narrow as usize],
            "{widths:?}"
        );
        r.draw(&day(wide));
        let size = r.slots[0].size;
        r.draw(&day(narrow));
        assert_eq!(r.slots[0].size, size, "the region does not shrink");
        let g = OverlayFrame {
            speed_mps: Some(61.0 / 3.6),
            ..day(narrow)
        };
        let saved = region(0, |x| x.poison());
        let d = r.draw(&g);
        assert_eq!(d.what, Some(Painted::Cells(2)));
        let written = region(0, |x| {
            x.pixels(0).iter().filter(|p| **p != fake::POISON).count()
        });
        let area: u32 = r.stamps[0].dirty().iter().map(|d| d.w * d.h).sum();
        assert_eq!(written as u32, area);
        region(0, |x| x.unpoison(&saved));
        for c in [0, 1] {
            assert!(region(c * 2, |x| x.pixels(0)) == expected_stamp(&r, c as usize, &g));
        }
    }

    /// A canvas that does not check out sends the stamp through SetBitMap, also for a new
    /// speed, and the picture is the same.
    #[test]
    fn stamp_falls_back_to_set_bitmap() {
        let mut r = regions(1, true);
        let f = frame(Some(30.0));
        assert!(r.draw(&f).errors.is_empty());
        assert_eq!(r.canvas[0].ok, Some(false));
        let g = OverlayFrame {
            speed_mps: Some(31.0 / 3.6),
            ..f
        };
        let d = r.draw(&g);
        assert!(d.errors.is_empty(), "{:?}", d.errors);
        assert_eq!(d.what, Some(Painted::Cells(2)));
        assert_eq!(region(0, |x| x.set_bitmaps), 2);
        assert_eq!(
            region(0, |x| x.updates),
            1,
            "only the first answer was tried"
        );
        for c in [0, 1] {
            assert!(region(c * 2, |x| x.pixels(0)) == expected_stamp(&r, c as usize, &g));
        }
    }

    /// The performance card still goes through its canvas, cells only.
    #[test]
    fn perf_card_through_the_canvas() {
        let mut r = regions(2, false);
        let card = |speed: &str| crate::perfcard::Card {
            kind: crate::perfcard::CardKind::Test,
            title: "0\u{2013}100 km/h".into(),
            state: "TIMING".into(),
            state_tone: crate::perfcard::Tone::Blue,
            speed: speed.into(),
            unit: "km/h",
            timer: "1.00".into(),
            timer_tone: crate::perfcard::Tone::Blue,
            timer_unit: "s",
            delta: None,
            rows: Vec::new(),
        };
        let b = burnin();
        assert_eq!(r.draw_perf(Some(&card("10")), b).ok(), Some(Painted::Full));
        assert_eq!(
            r.draw_perf(Some(&card("11")), b).ok(),
            Some(Painted::Cells(1))
        );
        assert_eq!(
            r.draw_perf(Some(&card("12")), b).ok(),
            Some(Painted::Cells(1))
        );
        // The buffer written last shows the newest card, the other the one before.
        let want = r.perf.bitmap().expect("card").px.clone();
        let last = region(PERF as u32, |x| (x.next + 1) % 2);
        assert!(region(PERF as u32, |x| x.pixels(last)) == want);
        let mut p = PerfPainter::default();
        p.paint(&card("10"), b.background, Scale::Uhd);
        let before = p.paint(&card("11"), b.background, Scale::Uhd).0.px.clone();
        assert!(region(PERF as u32, |x| x.pixels(1 - last)) == before);
        assert_eq!(region(PERF as u32, |x| x.set_bitmaps), 0);
    }

    /// A new speed goes into the newest whole frame; before any frame there is nothing to
    /// draw it in.
    #[test]
    fn a_new_speed_goes_into_the_last_frame() {
        let mut m = Mail::default();
        m.post_speed(Some(3.0));
        assert!(m.stamp.is_none());
        let f = frame(Some(10.0));
        m.post(&f);
        m.stamp = None;
        m.post_speed(Some(12.0));
        assert_eq!(
            m.stamp,
            Some(OverlayFrame {
                speed_mps: Some(12.0),
                ..f
            })
        );
        // The next whole frame replaces it, and later speeds go into that one.
        let mut g = f;
        g.local_s = Some(1_797_197_077);
        m.post(&g);
        m.post_speed(None);
        assert_eq!(
            m.stamp,
            Some(OverlayFrame {
                speed_mps: None,
                ..g
            })
        );
    }

    /// A rectangle in a mirrored region is the bitmap's rectangle reflected, and copying it
    /// gives the pixels `pad` and `mirror_rows` give.
    #[test]
    fn mirrored_placement_matches_set_bitmap() {
        let bm = Bitmap {
            w: 3,
            h: 2,
            px: vec![1, 2, 3, 4, 5, 6],
        };
        let p = Place::new(&bm, (5, 3), Anchor::BottomLeft, true);
        assert_eq!(
            p.to_region(r(0, 0, 1, 1)),
            r(4, 1, 1, 1),
            "the bitmap's top-left pixel lands at the region's right"
        );
        let stride = 5 * 2 + 2;
        let mut canvas = vec![0xffu8; stride * 3];
        copy_placed(
            &bm,
            p,
            Rect::all(5, 3),
            canvas.as_mut_ptr(),
            stride,
            Format::Argb4444,
        );
        let got: Vec<u16> = (0..3)
            .flat_map(|y| (0..5).map(move |x| (x, y)))
            .map(|(x, y)| {
                let o = y * stride + x * 2;
                u16::from_ne_bytes([canvas[o], canvas[o + 1]])
            })
            .collect();
        let mut want = pad(&bm, 5, 3, Anchor::BottomLeft);
        mirror_rows(&mut want, 5);
        assert_eq!(got, want);
    }

    /// The MI_RGN bench makes, times and removes its spare region in every format.
    #[test]
    fn rgn_bench_times_each_format_and_cleans_up() {
        for (f, buffers) in [(Format::Argb4444, 2), (Format::I4 { hi_first: false }, 1)] {
            regions_in(buffers, false, f);
            let v = bench_one(&fake::api(), front_target(3840, 2160), f, 256, 128);
            assert_eq!(v["canvas"]["fits"], true, "{v}");
            assert_eq!(v["canvas"]["buffers"], buffers, "{v}");
            assert_eq!(v["region_bytes"], f.row_bytes(256) * 128);
            assert!(v["pair_writing_a_digit"]["cpu_us"].is_number(), "{v}");
            assert!(fake::with(|d| d.regions.is_empty()), "the region is gone");
        }
    }

    /// The worst case for instruction counts under `qemu-arm -cpu cortex-a7` (README
    /// "Burn-in"): `DTT_OSD_SECONDS` simulated seconds (the first 22 settle), the busy regions
    /// in `DTT_OSD_FORMAT`. Two runs, 32 and 22 seconds, differ by 10 seconds of the steady
    /// state: painting and copying, the stand-in driver costing next to nothing.
    #[test]
    #[ignore = "run under qemu-arm for instruction counts"]
    fn overlay_budget_insns() {
        let env = |k: &str| std::env::var(k).ok();
        let secs = env("DTT_OSD_SECONDS")
            .and_then(|v| v.parse().ok())
            .unwrap_or(32);
        let f = env("DTT_OSD_FORMAT")
            .and_then(|v| v.parse().ok())
            .unwrap_or_default();
        play(osdload::Load::Worst, 1, f, secs, 22.min(secs));
    }

    /// `px` (`w` wide) as rows of format `f`.
    fn encoded(f: Format, px: &[u16], w: u32) -> Vec<u8> {
        let row = f.row_bytes(w) as usize;
        let mut out = vec![0u8; row * px.len() / w as usize];
        for (o, p) in out.chunks_exact_mut(row).zip(px.chunks_exact(w as usize)) {
            f.encode(p, o);
        }
        out
    }

    /// The indexed formats: the busy regions' canvases (the newest buffer) always hold the
    /// encoded cards, as `MI_RGN_SetBitMap` of them would; the logos stay ARGB4444. The same
    /// when the canvas does not check out and every frame goes through `SetBitMap`.
    #[test]
    fn indexed_canvases_match_set_bitmap() {
        let formats = [
            Format::I8,
            Format::I4 { hi_first: false },
            Format::I4 { hi_first: true },
        ];
        for (f, buffers, wrong) in formats
            .iter()
            .flat_map(|f| [(*f, 1, false), (*f, 2, false), (*f, 1, true)])
        {
            let script = osdload::Script {
                load: osdload::Load::Worst,
            };
            let mut r = regions_in(buffers, wrong, f);
            let mut tracker = crate::perfcard::Tracker::default();
            for k in 0..24 {
                let fr = script.frame(k);
                assert!(r.draw(&fr).errors.is_empty());
                tracker.on_line(&script.feed_line(k).expect("line"), k as f64 / 10.0);
                if let Some(card) = tracker.card(k as f64 / 10.0, false) {
                    r.draw_perf(Some(&card), fr.burnin).expect("card");
                }
                let newest = |g: &fake::Region| (g.next + g.bufs.len() - 1) % g.bufs.len();
                for c in [0, 1] {
                    let want = expected_stamp(&r, c, &fr);
                    let (w, _) = r.slots[c * 2].size.expect("region");
                    let got = region(c as u32 * 2, |g| {
                        assert_eq!(g.pixfmt, f.pixfmt());
                        g.raw(if wrong { 0 } else { newest(g) })
                    });
                    assert!(
                        got == encoded(f, &want, w),
                        "{f:?} {buffers} {wrong} step {k} cam {c}"
                    );
                    assert_eq!(region(c as u32 * 2 + 1, |g| g.pixfmt), rgn_pixfmt::ARGB4444);
                }
                if k > 0 {
                    let bm = r.perf.bitmap().expect("card");
                    let (w, h) = r.slots[PERF].size.expect("region");
                    let want = encoded(f, &pad(bm, w, h, Anchor::TopLeft), w);
                    let got = region(PERF as u32, |g| g.raw(if wrong { 0 } else { newest(g) }));
                    assert!(got == want, "{f:?} {buffers} {wrong} step {k} card");
                }
            }
            let sb = region(0, |g| g.set_bitmaps);
            assert_eq!(
                sb > 1,
                wrong,
                "{f:?} {buffers} {wrong}: SetBitMap only as a fallback"
            );
        }
    }

    /// What one simulated second of a [`osdload::Script`] asked of MI_RGN, per slot, and how
    /// long painting and copying took on this machine.
    struct Budget {
        /// Mean per second over the measured seconds, per slot.
        per_s: [Work; 5],
        /// Wall time per simulated second (painting and copying; the fake driver is free).
        cpu_per_s: Duration,
        /// Pixels composed per second (the rest of the painting is sprite copies).
        composed_per_s: u64,
    }

    impl Budget {
        fn total(&self) -> Work {
            let mut w = Work::default();
            for s in self.per_s {
                w.add(s);
            }
            w
        }
    }

    /// Plays `load` through [`Regions`] as the drawing thread would ([`Painter`]: a frame
    /// only when its text changed, the card only when it changed) for `seconds`, measuring
    /// from second `from` on (the sweep has drawn every digit once by then).
    fn play(load: osdload::Load, buffers: usize, f: Format, seconds: u64, from: u64) -> Budget {
        let script = osdload::Script { load };
        let mut r = regions_in(buffers, false, f);
        let mut tracker = crate::perfcard::Tracker::default();
        let (mut key, mut shown) = (None, None);
        let mut base = script.frame(0);
        let mut sum = [Work::default(); 5];
        let mut cpu = Duration::ZERO;
        let composed = |r: &Regions| {
            r.stamps.iter().map(StampPainter::composed).sum::<u64>() + r.perf.composed()
        };
        let mut composed0 = 0;
        // The load made beforehand, the same length whatever `seconds` (so two runs differ
        // only by the burn-in's work, [`overlay_budget_insns`]).
        let n_steps = seconds.max(32) * 10;
        let frames: Vec<OverlayFrame> = (0..n_steps).map(|k| script.frame(k)).collect();
        let lines: Vec<_> = (0..n_steps).map(|k| script.feed_line(k)).collect();
        for k in 0..seconds * 10 {
            if k == from * 10 {
                r.work = Default::default();
                composed0 = composed(&r);
            }
            let t0 = Instant::now();
            // The engine: a whole frame once a second, else only a speed that reads anew.
            let f = if osdload::Script::whole(k) {
                base = frames[k as usize];
                base
            } else {
                OverlayFrame {
                    speed_mps: frames[k as usize].speed_mps,
                    ..base
                }
            };
            let fk = draw_key(&f);
            if key.as_ref() != Some(&fk) {
                let d = r.draw(&f);
                assert!(d.errors.is_empty(), "{:?}", d.errors);
                key = Some(fk);
            }
            let now = k as f64 / 10.0;
            if let Some(line) = &lines[k as usize] {
                tracker.on_line(line, now);
            }
            let card = tracker.card(now, f.burnin.mph);
            if card != shown {
                r.draw_perf(card.as_ref(), f.burnin).expect("card");
                shown = card;
            }
            if k >= from * 10 {
                cpu += t0.elapsed();
            }
        }
        let n = (seconds - from).max(1) as u32;
        for (s, w) in sum.iter_mut().zip(r.work) {
            *s = Work {
                pairs: w.pairs / n,
                canvas_bytes: w.canvas_bytes / u64::from(n),
                bitmaps: w.bitmaps / n,
                bitmap_bytes: w.bitmap_bytes / u64::from(n),
            };
        }
        Budget {
            per_s: sum,
            cpu_per_s: cpu / n,
            composed_per_s: (composed(&r) - composed0) / u64::from(n),
        }
    }

    /// The overlay budget's host half: in the worst case (both cameras, the speed changing
    /// with every fix at 10 Hz, a lap card changing with every sample) the burn-in hands
    /// MI_RGN at most these many canvas updates and bytes a second, and never a whole bitmap
    /// once it runs. The camera half (what those cost there) is `hw-test --osd-load`.
    /// `cargo test -p recorderd --features sigmastar --release overlay_budget -- --nocapture`
    /// prints the table.
    #[test]
    fn overlay_budget() {
        use osdload::Load::{Idle, Worst};
        let i4 = Format::I4 { hi_first: false };
        // (load, canvas buffers, format, at most: updates/s, KB/s, px/s composed). The bounds
        // sit a few percent above what the design does (README "Burn-in", the budget table);
        // a change that hands MI_RGN more or composes glyphs it could copy fails here.
        let cases = [
            // A canvas update per busy region per fix; the whole frame rides on a fix.
            (Worst, 1, Format::Argb4444, 30, 800, 10_000),
            // A double-buffered canvas also catches up with the fix before.
            (Worst, 2, Format::Argb4444, 30, 1600, 10_000),
            (Worst, 1, Format::I8, 30, 400, 10_000),
            (Worst, 1, i4, 30, 205, 10_000),
            (Idle, 1, Format::Argb4444, 2, 6, 1_000),
            (Idle, 1, i4, 2, 2, 1_000),
        ];
        for (load, buffers, f, pairs, kb, px) in cases {
            let b = play(load, buffers, f, 32, 22);
            let t = b.total();
            let case = format!("{load:?}, {f:?}, {buffers} buffer(s)");
            for (i, w) in b.per_s.iter().enumerate().filter(|(_, w)| w.pairs > 0) {
                eprintln!(
                    "{case}: {:16} {:3} updates/s {:7.1} KB/s",
                    label(i),
                    w.pairs,
                    w.bytes() as f64 / 1024.0
                );
            }
            let got = t.bytes() as f64 / 1024.0;
            eprintln!(
                "{case}: total {} updates/s, {got:.1} KB/s, {} px/s composed, \
                 painting and copying {:.2} ms/s here",
                t.pairs,
                b.composed_per_s,
                b.cpu_per_s.as_secs_f64() * 1000.0
            );
            assert_eq!(t.bitmaps, 0, "{case}: no SetBitMap while it runs");
            assert!(t.pairs <= pairs, "{case}: {} updates/s", t.pairs);
            assert!(got <= f64::from(kb), "{case}: {got:.1} KB/s");
            let c = b.composed_per_s;
            assert!(c <= px, "{case}: {c} px/s composed");
        }
    }
}
