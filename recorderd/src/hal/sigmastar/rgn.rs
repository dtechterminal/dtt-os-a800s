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

use std::ffi::c_void;
use std::io;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};

use super::api::{Api, check};
use super::osd::{self, Bitmap, Scale};
use super::types::{
    ChnPort, RgnAttr, RgnBitmap, RgnChnAttr, RgnColor, RgnPalette, RgnSize, rgn_mod, rgn_pixfmt,
};
use crate::hal::{BurnIn, OverlayFrame};
use dtt_core::media::Camera;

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
}

/// Where a card sits in the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    BottomLeft,
    BottomRight,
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
    /// Front stamp, front logo, rear stamp, rear logo.
    slots: [Slot; 4],
    targets: [Option<Target>; 2],
    /// The last cards drawn, for re-showing after a resume.
    last: Option<OverlayFrame>,
}

fn cam_index(c: Camera) -> usize {
    match c {
        Camera::Front => 0,
        Camera::Rear => 1,
    }
}

impl Regions {
    fn hide(&mut self, i: usize) {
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
        let mut px = pad(bm, w, h, s.anchor);
        if target.mirror {
            mirror_rows(&mut px, w);
        }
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
            Anchor::BottomLeft => mx,
            Anchor::BottomRight => target.width.saturating_sub(mx + w),
        } & !15;
        let y = target.height.saturating_sub(my + h) & !1;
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
}

/// Where a region sits on the channel before its mirror: the opposite corner when mirrored.
fn placed(anchor: Anchor, mirror: bool) -> Anchor {
    match (anchor, mirror) {
        (a, false) => a,
        (Anchor::BottomLeft, true) => Anchor::BottomRight,
        (Anchor::BottomRight, true) => Anchor::BottomLeft,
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
    let oy = h - bm.h;
    let ox = match anchor {
        Anchor::BottomLeft => 0,
        Anchor::BottomRight => w - bm.w,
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

/// The burn-in: a drawing thread and the regions.
pub struct Osd {
    regions: Arc<Mutex<Regions>>,
    tx: SyncSender<OverlayFrame>,
    /// Last drawing error (reported by `status`), cleared by a clean draw.
    pub error: Arc<Mutex<Option<String>>>,
}

impl Osd {
    /// Initialises MI_RGN and starts the drawing thread. `front` and `rear` are the main
    /// streams' outputs (`rear` is `None` while the rear is down).
    pub fn start(a: &Api, front: Target, rear: Option<Target>) -> io::Result<Self> {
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
            ],
            targets: [Some(front), rear],
            last: None,
        }));
        let error = Arc::new(Mutex::new(None));
        let (tx, rx) = sync_channel::<OverlayFrame>(1);
        let (r2, e2) = (regions.clone(), error.clone());
        std::thread::Builder::new()
            .name("osd".into())
            .spawn(move || {
                let mut last_key = None;
                while let Ok(f) = rx.recv() {
                    let key = draw_key(&f);
                    if last_key.as_ref() == Some(&key) {
                        continue;
                    }
                    let errors = r2.lock().expect("regions").draw(&f);
                    let mut e = e2.lock().expect("osd error");
                    if errors.is_empty() {
                        *e = None;
                        last_key = Some(key);
                    } else {
                        if e.is_none() {
                            eprintln!("recorderd: burn-in: {}", errors.join("; "));
                        }
                        *e = Some(errors.join("; "));
                        // Retry with the next frame.
                        last_key = None;
                    }
                }
            })?;
        Ok(Self { regions, tx, error })
    }

    /// Hands a frame to the drawing thread; never blocks (a busy thread drops it).
    pub fn post(&self, f: &OverlayFrame) {
        match self.tx.try_send(*f) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Removes `cam`'s regions before its channel stops.
    pub fn suspend(&self, cam: Camera) {
        let mut r = self.regions.lock().expect("regions");
        let c = cam_index(cam);
        r.targets[c] = None;
        r.hide(c * 2);
        r.hide(c * 2 + 1);
    }

    /// Shows `cam`'s regions again on `target` (after its channel runs again).
    pub fn resume(&self, cam: Camera, target: Target) {
        let mut r = self.regions.lock().expect("regions");
        r.targets[cam_index(cam)] = Some(target);
        if let Some(f) = r.last {
            r.draw(&f);
        }
    }

    /// Removes every region and ends MI_RGN (before the pipelines stop).
    pub fn stop(&self) {
        let mut r = self.regions.lock().expect("regions");
        r.targets = [None, None];
        for i in 0..4 {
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
}
