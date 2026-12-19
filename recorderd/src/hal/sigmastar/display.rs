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
//! already runs for the large stills) → DIVP 12 (896×512) → VDISP input channel 0. Switching
//! the view tears DIVP 12 down and builds it again, as cardv does. The rear and the
//! picture-in-picture layouts need a rear camera to trace (the bench has none, R1): they answer
//! `unsupported` until then, and the front keeps showing.
//!
//! The structures are written as the words cardv passed, in buffers far larger than the
//! library's structures (the same approach as `log_anadec`).

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::io;

use super::api::{Api, check};
use super::types::{ChnPort, DivpChn, DivpPort, SysWindow, bind, module, pixfmt};
use crate::hal::{VideoLayout, VideoOut};

macro_rules! disp_api {
    ($( $name:ident ( $($arg:ty),* ); )*) => {
        /// The MI_DISP and MI_VDISP functions, resolved apart from [`Api`] so that a library
        /// without them only costs the screen picture. Signatures from cardv's calls (trace1).
        struct DispApi {
            $( $name: unsafe extern "C" fn($($arg),*) -> i32, )*
        }

        impl DispApi {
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

disp_api! {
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

/// The panel, portrait (the UI is drawn landscape and rotated).
pub const PANEL: (u16, u16) = (480, 854);
/// The VDISP canvas, landscape (fb0's 896×512 page).
pub const CANVAS: (u16, u16) = (896, 512);
/// The preview source: VPE port 1 ([`super::pipeline::LARGE`]).
const PREVIEW_SRC: (u16, u16) = super::pipeline::LARGE;
/// cardv's DIVP channels: the preview scaler, the panel crop and the rotation.
const DIVP_PREVIEW: u32 = 12;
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
/// Frame rate of the display binds.
const FPS: u32 = 30;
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

const VDISP_OUT: ChnPort = ChnPort {
    module: module::VDISP,
    dev: 0,
    chn: 0,
    port: 0,
};
const VDISP_IN0: ChnPort = VDISP_OUT;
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

/// The display chain and the preview on it.
pub struct Display {
    a: &'static Api,
    d: DispApi,
    /// The base chain is up (DISP, VDISP, DIVP 14 and 15, their binds).
    up: bool,
    /// The front preview runs (DIVP 12 bound in).
    front: bool,
    /// The layout asked for last (kept across front restarts).
    layout: VideoLayout,
}

impl Display {
    /// Turns the panel's video path on, as cardv's `disp start` does, with no picture yet
    /// (the video layer shows black under fb0 until [`Display::show`] asks for one).
    pub fn start(a: &'static Api) -> io::Result<Self> {
        let d = DispApi::resolve(a)?;
        let mut s = Self {
            a,
            d,
            up: false,
            front: false,
            layout: VideoLayout::Off,
        };
        if let Err(e) = s.base() {
            s.stop();
            return Err(e);
        }
        Ok(s)
    }

    fn base(&mut self) -> io::Result<()> {
        let (a, d) = (self.a, &self.d);
        self.up = true;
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

    /// The front preview on (cardv's `CarDV_DispStartPreview`, camera 0).
    fn front_on(&mut self) -> io::Result<()> {
        if self.front {
            return Ok(());
        }
        let a = self.a;
        self.front = true;
        let r = start_divp(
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
        )
        .and_then(|()| bind_pair(a, &PREVIEW_VPE, &divp(DIVP_PREVIEW), "VPE 1 → DIVP 12"))
        .and_then(|()| bind_pair(a, &divp(DIVP_PREVIEW), &VDISP_IN0, "DIVP 12 → VDISP"));
        if r.is_err() {
            self.front_off();
        }
        r
    }

    /// The front preview off (cardv's `CarDV_DispStopPreview`); the layer shows black.
    fn front_off(&mut self) {
        if !std::mem::take(&mut self.front) {
            return;
        }
        let a = self.a;
        // SAFETY: plain calls; failures only mean the object was not there.
        unsafe {
            (a.MI_SYS_UnBindChnPort)(&PREVIEW_VPE, &divp(DIVP_PREVIEW));
            (a.MI_SYS_UnBindChnPort)(&divp(DIVP_PREVIEW), &VDISP_IN0);
            (a.MI_DIVP_StopChn)(DIVP_PREVIEW);
            (a.MI_DIVP_DestroyChn)(DIVP_PREVIEW);
        }
    }

    /// Before the front pipeline stops (a front restart): the preview lets go of VPE port 1.
    pub fn suspend_front(&mut self) {
        self.front_off();
    }

    /// After the front pipeline runs again: the preview comes back if it was showing.
    pub fn resume_front(&mut self) {
        let layout = self.layout;
        if let Err(e) = self.show(layout) {
            eprintln!("recorderd: display: front preview after a restart: {e}");
        }
    }

    /// Shows `layout`: the front preview, or none (`off`). The rear layouts need the rear
    /// traced first (module docs).
    pub fn show(&mut self, layout: VideoLayout) -> io::Result<()> {
        if !self.up {
            return Err(io::Error::other("display not running"));
        }
        let r = match layout {
            VideoLayout::Off => {
                self.front_off();
                Ok(())
            }
            VideoLayout::Front => self.front_on(),
            VideoLayout::FrontRear | VideoLayout::FrontRearHigh => {
                // The front alone until the rear inset is traced (a reported limitation).
                self.front_on()
            }
            VideoLayout::Rear => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "rear preview not yet traced (needs a rear camera)",
            )),
        };
        if r.is_ok() {
            self.layout = layout;
        }
        r
    }

    /// Tears the chain down in reverse (errors ignored), the panel back to its logo layer.
    pub fn stop(&mut self) {
        self.front_off();
        if !std::mem::take(&mut self.up) {
            return;
        }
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
    // SAFETY: valid ports, plain call.
    check(&format!("MI_SYS_BindChnPort2 {what}"), unsafe {
        (a.MI_SYS_BindChnPort2)(src, dst, FPS, FPS, bind::FRAME_BASE, 0)
    })
}

/// The engine's view of the display ([`VideoOut`]), shared with the backend's front restarts.
pub struct DisplayOut(pub std::sync::Arc<std::sync::Mutex<Display>>);

impl VideoOut for DisplayOut {
    fn show(&mut self, layout: VideoLayout) -> io::Result<()> {
        self.0.lock().expect("display").show(layout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
