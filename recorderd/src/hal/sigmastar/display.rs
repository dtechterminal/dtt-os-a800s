//! The panel's video layer (RECORDERD-VALIDATION G2): what cardv does with MI_DISP, so the
//! screen shows the shell (fb0, the display's graphics layer) over the live front picture in a
//! recorder switch boot.
//!
//! Every call, its order and its structure bytes are cardv's own, from the lab MI trace of a
//! cardv boot (`tools/mitrace`, trace1 in `~/a800s-dtt-build/recorderd-hw/`; CAMERA-ISSUES
//! U18). cardv runs it on the stock UI's `disp start`:
//!
//! - DISP device 0 on (the panel is set up by the kernel from U-Boot; cardv calls neither
//!   `MI_DISP_SetPubAttr` nor MI_PANEL), video layer 0 bound to it and on, input port 0 on the
//!   whole 480×854 portrait panel, sync mode 2. Without this the panel keeps scanning out the
//!   power-on logo, and fb0 is never shown (U18: TEST RUNNING in fb0, the logo on the panel);
//! - a VDISP canvas (device 0, input channel 0 on all of an 896×512 output);
//! - DIVP 15 rotates the canvas a quarter turn (896×512 → 512×896), DIVP 14 crops and scales it
//!   to the panel (480×854);
//! - binds VDISP → DIVP 15 → DIVP 14 → DISP, 30/30 fps, frame by frame.
//!
//! The front preview (`disp start` and `disp switch`): VPE port 1 (1280×720, which recorderd
//! already runs for the large stills) → DIVP 12 (896×512) → VDISP input channel 0. It is bound
//! at start and stays bound: tearing it down for `video off` left VDISP without a source, its
//! output task never finished and the panel froze (CAMERA-ISSUES R18, car test boot 139). cardv
//! rebuilds DIVP 12 on `disp switch` but always binds a preview straight back; recorderd needs
//! no rebuild, since every layout uses the same front preview: a layout change makes no MI call,
//! or, for a layout with another frame rate, binds VPE port 1 → DIVP 12 again
//! ([`crate::hal::panel`]).
//!
//! The rear full screen (`run --display-rear`; off by default until the camera shows it is
//! safe, RECORDERD-VALIDATION V8r): cardv's picture-in-picture (`CarDV_DispStartPreviewTwoCams`,
//! from its disassembly; never traced, the bench has no rear camera) adds DIVP 13 from the
//! second camera's last stage into VDISP input channel 16 at a quarter of the canvas, free
//! run, over channel 0. recorderd builds the same once, at the whole canvas: rear DIVP 1
//! (1920×1080 NV12, mirrored as recorded) → DIVP 13 (896×512) → VDISP channel 16, bound at
//! start and kept bound. `rear` enables channel 16 and a front layout disables it; nothing is
//! bound or unbound for a switch, and channel 0 keeps the front flowing. The inset layouts
//! still show the front alone (channel 16 has one size; an inset needs DIVP 13's output
//! resized, not built).
//!
//! The structures are written as the words cardv passed, in buffers far larger than the
//! library's structures (the same approach as `log_anadec`).

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::api::{Api, check, mi_group};
use super::types::{ChnPort, DivpChn, DivpPort, SysWindow, bind, module, pixfmt};
use crate::hal::panel::{FULL_FPS, PanelChain, PanelVideo, StallWatch};
use crate::tune::TUNE;

mi_group! {
    /// The MI_DISP and MI_VDISP functions. Signatures from cardv's calls (trace1).
    struct DispApi {
        MI_DISP_Enable(u32);
        MI_DISP_Disable(u32);
        MI_DISP_BindVideoLayer(u32, u32);
        MI_DISP_UnBindVideoLayer(u32, u32);
        MI_DISP_EnableVideoLayer(u32);
        MI_DISP_DisableVideoLayer(u32);
        MI_DISP_GetInputPortAttr(u32, u32, *mut c_void);
        MI_DISP_SetInputPortAttr(u32, u32, *const c_void);
        MI_DISP_EnableInputPort(u32, u32);
        MI_DISP_DisableInputPort(u32, u32);
        MI_DISP_SetInputPortSyncMode(u32, u32, u32);
        MI_VDISP_Init();
        MI_VDISP_Exit();
        MI_VDISP_OpenDevice(u32);
        MI_VDISP_CloseDevice(u32);
        MI_VDISP_SetInputChannelAttr(u32, u32, *const c_void);
        MI_VDISP_SetOutputPortAttr(u32, u32, *const c_void);
        MI_VDISP_EnableInputChannel(u32, u32);
        MI_VDISP_DisableInputChannel(u32, u32);
        MI_VDISP_StartDev(u32);
        MI_VDISP_StopDev(u32);
    }
}

/// The panel, portrait (the UI is drawn landscape and rotated).
pub const PANEL: (u16, u16) = (480, 854);
/// The VDISP canvas, landscape (fb0's 896×512 page).
pub const CANVAS: (u16, u16) = (896, 512);
/// The preview source: VPE port 1 ([`super::pipeline::LARGE`]).
const PREVIEW_SRC: (u16, u16) = super::pipeline::LARGE;
/// cardv's DIVP channels: the preview scaler, the panel crop and the rotation.
const DIVP_PREVIEW: u32 = 12;
/// cardv's second preview DIVP (its picture-in-picture camera); here the rear full screen.
const DIVP_REAR_PREVIEW: u32 = 13;
/// VDISP's overlay input channel (cardv's picture-in-picture channel), drawn over channel 0.
const VDISP_OVERLAY: u32 = 16;
const DIVP_PANEL: u32 = 14;
const DIVP_ROTATE: u32 = 15;
/// DIVP rotation code for the quarter turn (cardv's `eRotateType` 3).
const ROTATE_QUARTER: u32 = 3;
/// The panel crop of the rotated 512×896 canvas (cardv's numbers).
const PANEL_CROP: SysWindow = SysWindow {
    x: 18,
    y: 24,
    w: PANEL.0,
    h: PANEL.1,
};
/// Words passed as a structure: far larger than any of the library's.
type Words = [u32; 64];

fn port(module: u32, chn: u32, port: u32) -> ChnPort {
    ChnPort {
        module,
        dev: 0,
        chn,
        port,
    }
}

fn divp(chn: u32) -> ChnPort {
    port(module::DIVP, chn, 0)
}

/// The rear DIVP's output (the rear encoder's source, [`super::pipeline::REAR_DIVP`]).
fn rear_out() -> ChnPort {
    divp(super::pipeline::REAR_DIVP)
}

const VDISP_OUT: ChnPort = ChnPort {
    module: module::VDISP,
    dev: 0,
    chn: 0,
    port: 0,
};
const VDISP_IN0: ChnPort = VDISP_OUT;
const VDISP_IN_OVERLAY: ChnPort = ChnPort {
    module: module::VDISP,
    dev: 0,
    chn: VDISP_OVERLAY,
    port: 0,
};
const DISP_IN: ChnPort = ChnPort {
    module: module::DISP,
    dev: 0,
    chn: 0,
    port: 0,
};
const PREVIEW_VPE: ChnPort = ChnPort {
    module: module::VPE,
    dev: 0,
    chn: 0,
    port: 1,
};

/// `(w, h)` as one word, width low (cardv's 16-bit pairs).
fn wh(w: u16, h: u16) -> u32 {
    u32::from(w) | (u32::from(h) << 16)
}

/// The MI side of the panel's video path ([`PanelChain`]); [`PanelVideo`] decides when.
pub struct MiChain {
    a: &'static Api,
    d: DispApi,
    /// The rear DIVP's output size (the rear preview's source).
    rear: (u16, u16),
    /// Its pictures a second.
    rear_fps: u32,
}

/// The panel's video path on the camera.
pub type Display = PanelVideo<MiChain>;

/// Turns the panel's video path on, as cardv's `disp start` does, with the front preview bound
/// in from the start and kept bound (CAMERA-ISSUES R18), and starts the kernel-log reader that
/// reports stalls ([`watch_kmsg`]). `rear` is the rear DIVP's output size and `rear_fps` its
/// rate, for the rear preview if it is asked for ([`PanelVideo::enable_rear`]).
pub fn start(a: &'static Api, rear: (u16, u16), rear_fps: u32) -> io::Result<Display> {
    let d = DispApi::resolve(a)?;
    let chain = MiChain {
        a,
        d,
        rear,
        rear_fps,
    };
    let p = PanelVideo::start(chain, &TUNE)?;
    watch_kmsg(p.watch(), p.epoch());
    Ok(p)
}

impl PanelChain for MiChain {
    fn start_base(&mut self) -> io::Result<()> {
        let (a, d) = (self.a, &self.d);
        // SAFETY (whole block): plain calls; every structure is a zero-filled word buffer
        // larger than the library's, holding the words cardv passed.
        unsafe {
            check("MI_DISP_Enable", (d.MI_DISP_Enable)(0))?;
            check("MI_DISP_BindVideoLayer", (d.MI_DISP_BindVideoLayer)(0, 0))?;
            check("MI_DISP_EnableVideoLayer", (d.MI_DISP_EnableVideoLayer)(0))?;
            let mut attr: Words = [0; 64];
            check(
                "MI_DISP_GetInputPortAttr",
                (d.MI_DISP_GetInputPortAttr)(0, 0, attr.as_mut_ptr().cast()),
            )?;
            // Display window at 0,0 over the whole panel, source the same size.
            attr[0] = 0;
            attr[1] = wh(PANEL.0, PANEL.1);
            attr[2] = wh(PANEL.0, PANEL.1);
            check(
                "MI_DISP_SetInputPortAttr",
                (d.MI_DISP_SetInputPortAttr)(0, 0, attr.as_ptr().cast()),
            )?;
            check("MI_DISP_EnableInputPort", (d.MI_DISP_EnableInputPort)(0, 0))?;
            check(
                "MI_DISP_SetInputPortSyncMode",
                (d.MI_DISP_SetInputPortSyncMode)(0, 0, 2),
            )?;
            check("MI_VDISP_Init", (d.MI_VDISP_Init)())?;
            check("MI_VDISP_OpenDevice", (d.MI_VDISP_OpenDevice)(0))?;
            // Input channel 0: x, y, width, height on the canvas, then cardv's 1.
            let mut chn: Words = [0; 64];
            chn[2] = u32::from(CANVAS.0);
            chn[3] = u32::from(CANVAS.1);
            chn[4] = 1;
            check(
                "MI_VDISP_SetInputChannelAttr",
                (d.MI_VDISP_SetInputChannelAttr)(0, 0, chn.as_ptr().cast()),
            )?;
            // Output: background (YUV black), pixel format, then the canvas size at words 5-6.
            let mut out: Words = [0; 64];
            out[0] = 0x0080_0080;
            out[1] = pixfmt::YUV420SP;
            out[5] = u32::from(CANVAS.0);
            out[6] = u32::from(CANVAS.1);
            check(
                "MI_VDISP_SetOutputPortAttr",
                (d.MI_VDISP_SetOutputPortAttr)(0, 0, out.as_ptr().cast()),
            )?;
            check(
                "MI_VDISP_EnableInputChannel",
                (d.MI_VDISP_EnableInputChannel)(0, 0),
            )?;
            check("MI_VDISP_StartDev", (d.MI_VDISP_StartDev)(0))?;
        }
        start_divp(
            a,
            DIVP_ROTATE,
            CANVAS,
            ROTATE_QUARTER,
            SysWindow {
                x: 0,
                y: 0,
                w: CANVAS.0,
                h: CANVAS.1,
            },
            (CANVAS.1, CANVAS.0),
        )?;
        start_divp(a, DIVP_PANEL, PANEL, 0, PANEL_CROP, PANEL)?;
        bind_pair(a, &VDISP_OUT, &divp(DIVP_ROTATE), "VDISP → DIVP 15")?;
        bind_pair(
            a,
            &divp(DIVP_ROTATE),
            &divp(DIVP_PANEL),
            "DIVP 15 → DIVP 14",
        )?;
        bind_pair(a, &divp(DIVP_PANEL), &DISP_IN, "DIVP 14 → DISP")?;
        Ok(())
    }

    /// cardv's `CarDV_DispStartPreview`, camera 0.
    fn start_preview(&mut self, fps: u32) -> io::Result<()> {
        let a = self.a;
        start_divp(
            a,
            DIVP_PREVIEW,
            PREVIEW_SRC,
            0,
            SysWindow {
                x: 0,
                y: 0,
                w: PREVIEW_SRC.0,
                h: PREVIEW_SRC.1,
            },
            CANVAS,
        )?;
        self.feed(Some(fps))?;
        bind_pair(a, &divp(DIVP_PREVIEW), &VDISP_IN0, "DIVP 12 → VDISP")
    }

    fn feed(&mut self, fps: Option<u32>) -> io::Result<()> {
        let (a, what) = (self.a, "VPE 1 → DIVP 12");
        match fps {
            Some(fps) => bind_rate(a, &PREVIEW_VPE, &divp(DIVP_PREVIEW), (FULL_FPS, fps), what),
            None => unbind(a, &PREVIEW_VPE, &divp(DIVP_PREVIEW), what),
        }
    }

    fn pace(&mut self, fps: u32) -> io::Result<()> {
        self.feed(None)?;
        self.feed(Some(fps))
    }

    /// cardv's `CarDV_DispStopPreview`. Only at exit or after a failure: a layout change never
    /// stops the preview (CAMERA-ISSUES R18).
    fn stop_preview(&mut self) {
        let a = self.a;
        // SAFETY: plain calls; failures only mean the object was not there.
        unsafe {
            (a.MI_SYS_UnBindChnPort)(&PREVIEW_VPE, &divp(DIVP_PREVIEW));
            (a.MI_SYS_UnBindChnPort)(&divp(DIVP_PREVIEW), &VDISP_IN0);
            (a.MI_DIVP_StopChn)(DIVP_PREVIEW);
            (a.MI_DIVP_DestroyChn)(DIVP_PREVIEW);
        }
    }

    /// cardv's second camera of `CarDV_DispStartPreviewTwoCams`, at the whole canvas, left
    /// hidden (channel 16 disabled).
    fn start_rear(&mut self, fps: u32) -> io::Result<()> {
        let (a, d) = (self.a, &self.d);
        let (w, h) = self.rear;
        start_divp(
            a,
            DIVP_REAR_PREVIEW,
            (w, h),
            0,
            SysWindow { x: 0, y: 0, w, h },
            CANVAS,
        )?;
        // x, y, width, height on the canvas, free run (cardv's words for channel 16, at the
        // whole canvas instead of its quarter).
        let mut chn: Words = [0; 64];
        chn[2] = u32::from(CANVAS.0);
        chn[3] = u32::from(CANVAS.1);
        chn[4] = 1;
        // SAFETY: a zero-filled word buffer larger than the library's structure.
        check("MI_VDISP_SetInputChannelAttr 16", unsafe {
            (d.MI_VDISP_SetInputChannelAttr)(0, VDISP_OVERLAY, chn.as_ptr().cast())
        })?;
        self.rear_feed(Some(fps))?;
        bind_pair(
            a,
            &divp(DIVP_REAR_PREVIEW),
            &VDISP_IN_OVERLAY,
            "DIVP 13 → VDISP 16",
        )
    }

    fn rear_visible(&mut self, on: bool) -> io::Result<()> {
        let d = &self.d;
        // SAFETY: plain calls on the overlay channel of the open device.
        unsafe {
            if on {
                check(
                    "MI_VDISP_EnableInputChannel 16",
                    (d.MI_VDISP_EnableInputChannel)(0, VDISP_OVERLAY),
                )
            } else {
                check(
                    "MI_VDISP_DisableInputChannel 16",
                    (d.MI_VDISP_DisableInputChannel)(0, VDISP_OVERLAY),
                )
            }
        }
    }

    fn rear_feed(&mut self, fps: Option<u32>) -> io::Result<()> {
        let (a, what) = (self.a, "DIVP 1 → DIVP 13");
        match fps {
            Some(fps) => {
                let rate = rear_rate(self.rear_fps, fps);
                bind_rate(a, &rear_out(), &divp(DIVP_REAR_PREVIEW), rate, what)
            }
            None => unbind(a, &rear_out(), &divp(DIVP_REAR_PREVIEW), what),
        }
    }

    fn rear_pace(&mut self, fps: u32) -> io::Result<()> {
        self.rear_feed(None)?;
        self.rear_feed(Some(fps))
    }

    /// cardv's `CarDV_DispStopPreviewTwoCams` for the second camera, channel 16 disabled first.
    fn stop_rear(&mut self) {
        let (a, d) = (self.a, &self.d);
        // SAFETY: plain calls; failures only mean the object was not there.
        unsafe {
            (d.MI_VDISP_DisableInputChannel)(0, VDISP_OVERLAY);
            (a.MI_SYS_UnBindChnPort)(&divp(DIVP_REAR_PREVIEW), &VDISP_IN_OVERLAY);
            (a.MI_SYS_UnBindChnPort)(&rear_out(), &divp(DIVP_REAR_PREVIEW));
            (a.MI_DIVP_StopChn)(DIVP_REAR_PREVIEW);
            (a.MI_DIVP_DestroyChn)(DIVP_REAR_PREVIEW);
        }
    }

    fn stop_base(&mut self) {
        let (a, d) = (self.a, &self.d);
        // SAFETY: plain calls; failures only mean the object was not there.
        unsafe {
            (a.MI_SYS_UnBindChnPort)(&divp(DIVP_PANEL), &DISP_IN);
            (a.MI_SYS_UnBindChnPort)(&divp(DIVP_ROTATE), &divp(DIVP_PANEL));
            (a.MI_SYS_UnBindChnPort)(&VDISP_OUT, &divp(DIVP_ROTATE));
            for c in [DIVP_PANEL, DIVP_ROTATE] {
                (a.MI_DIVP_StopChn)(c);
                (a.MI_DIVP_DestroyChn)(c);
            }
            (d.MI_VDISP_StopDev)(0);
            (d.MI_VDISP_DisableInputChannel)(0, 0);
            (d.MI_VDISP_CloseDevice)(0);
            (d.MI_VDISP_Exit)();
            (d.MI_DISP_DisableInputPort)(0, 0);
            (d.MI_DISP_DisableVideoLayer)(0);
            (d.MI_DISP_UnBindVideoLayer)(0, 0);
            (d.MI_DISP_Disable)(0);
        }
    }
}

/// Reads the kernel log (`/dev/kmsg`, from now on) in a thread and feeds each record to the
/// stall watch; logs the first report of each stall. MI writes its watchdog reports there
/// (`output not finished`, `no wakeup event`). Without `/dev/kmsg` there is no stall report,
/// nothing else changes.
fn watch_kmsg(watch: Arc<Mutex<StallWatch>>, epoch: Instant) {
    let spawn = std::thread::Builder::new()
        .name("display-watch".into())
        .spawn(move || {
            let mut f = match std::fs::File::open("/dev/kmsg") {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("recorderd: display: no stall reports (/dev/kmsg: {e})");
                    return;
                }
            };
            // SAFETY: plain call on our descriptor; /dev/kmsg's SEEK_END skips the backlog.
            unsafe { libc::lseek(f.as_raw_fd(), 0, libc::SEEK_END) };
            let mut buf = vec![0u8; 8192];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => std::thread::sleep(Duration::from_secs(1)),
                    Ok(n) => {
                        // `prio,seq,time,flags;message` then continuation lines.
                        let rec = String::from_utf8_lossy(&buf[..n]);
                        let msg = rec.split_once(';').map_or(&*rec, |(_, m)| m);
                        let msg = msg.lines().next().unwrap_or("");
                        let now = epoch.elapsed().as_millis() as u64;
                        if let Some(m) = watch.lock().expect("stall watch").line(now, msg) {
                            eprintln!("recorderd: {m}");
                        }
                    }
                    // EPIPE: records were overwritten before we read them; go on.
                    Err(e)
                        if e.raw_os_error() == Some(libc::EPIPE)
                            || e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        eprintln!("recorderd: display: stall reports stopped (/dev/kmsg: {e})");
                        return;
                    }
                }
            }
        });
    if let Err(e) = spawn {
        eprintln!("recorderd: display: no stall reports (thread: {e})");
    }
}

/// Creates, sets up and starts DIVP channel `chn`: input up to `max`, rotation `rotate`,
/// input crop `crop`, output `out` in YUV420SP (cardv's attributes).
fn start_divp(
    a: &Api,
    chn: u32,
    max: (u16, u16),
    rotate: u32,
    crop: SysWindow,
    out: (u16, u16),
) -> io::Result<()> {
    let c = DivpChn {
        max_w: u32::from(max.0),
        max_h: u32::from(max.1),
        rotate,
        crop,
        ..DivpChn::default()
    };
    let o = DivpPort {
        w: u32::from(out.0),
        h: u32::from(out.1),
        pixfmt: pixfmt::YUV420SP,
        compress: 0,
    };
    // SAFETY: valid structures, plain calls.
    unsafe {
        check("MI_DIVP_CreateChn", (a.MI_DIVP_CreateChn)(chn, &c))?;
        check(
            "MI_DIVP_SetOutputPortAttr",
            (a.MI_DIVP_SetOutputPortAttr)(chn, &o),
        )?;
        check("MI_DIVP_StartChn", (a.MI_DIVP_StartChn)(chn))
    }
}

fn bind_pair(a: &Api, src: &ChnPort, dst: &ChnPort, what: &str) -> io::Result<()> {
    bind_rate(a, src, dst, (FULL_FPS, FULL_FPS), what)
}

/// Binds `src` → `dst` frame by frame at `rate`: of the first number of pictures `dst` takes
/// the second (MI drops the rest).
fn bind_rate(
    a: &Api,
    src: &ChnPort,
    dst: &ChnPort,
    rate: (u32, u32),
    what: &str,
) -> io::Result<()> {
    // SAFETY: valid ports, plain call.
    check(
        &format!("MI_SYS_BindChnPort2 {what} at {} of {} fps", rate.1, rate.0),
        unsafe { (a.MI_SYS_BindChnPort2)(src, dst, rate.0, rate.1, bind::FRAME_BASE, 0) },
    )
}

fn unbind(a: &Api, src: &ChnPort, dst: &ChnPort, what: &str) -> io::Result<()> {
    // SAFETY: valid ports, plain call.
    check(&format!("MI_SYS_UnBindChnPort {what}"), unsafe {
        (a.MI_SYS_UnBindChnPort)(src, dst)
    })
}

/// The rear preview's bind for `fps` pictures a second from a camera of `camera` a second:
/// every picture, as cardv binds it (30 of 30), unless the camera has more.
fn rear_rate(camera: u32, fps: u32) -> (u32, u32) {
    if fps < camera {
        (camera, fps)
    } else {
        (FULL_FPS, FULL_FPS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rear_preview_takes_every_picture_unless_the_camera_has_more() {
        assert_eq!(rear_rate(25, 30), (30, 30), "as before the switch");
        assert_eq!(rear_rate(25, 25), (30, 30));
        assert_eq!(rear_rate(25, 15), (25, 15));
        assert_eq!(rear_rate(25, 5), (25, 5));
    }

    #[test]
    fn words_are_cardvs() {
        // trace1: SetInputPortAttr words 1-2 0x035601e0; VDISP output size 0x380 × 0x200.
        assert_eq!(wh(PANEL.0, PANEL.1), 0x0356_01e0);
        assert_eq!((u32::from(CANVAS.0), u32::from(CANVAS.1)), (0x380, 0x200));
        // DIVP 14's crop words: 0x00180012, 0x035601e0.
        assert_eq!(wh(PANEL_CROP.x, PANEL_CROP.y), 0x0018_0012, "x 18, y 24");
        assert_eq!(PREVIEW_SRC, (1280, 720));
        assert_eq!(pixfmt::YUV420SP, 0xb);
    }
}
