//! Bring-up and tear-down of the capture and encode paths.
//!
//! The topology copies what the probe found cardv using (README, "SigmaStar integration"),
//! minus everything recorderd does not need (ADAS, the second H.264 streams, the display
//! chain until the shell asks for it):
//!
//! ```text
//! front  SNR pad 0 (IMX415) → VIF dev 0 chn 0 ═realtime═▶ VPE chn 0 ─port 0 (4K NV12)──▶ VENC 0 (H.265)
//!                                                                   │                  └▶ VENC 6 (JPEG photo)
//!                                                                   ├port 1 (1280×720)──▶ VENC 5 (JPEG large)
//!                                                                   └port 2 (640×360)───▶ VENC 2 (H.265)
//!                                                                                      └▶ VENC 4 (JPEG small)
//! rear   SNR pad 1 (TP9950) → VIF dev 2 chn 8 (UYVY) ──▶ DIVP 1 (NV12, mirror) ─────────▶ VENC 1 (H.265)
//!                                                                                      └▶ VENC 7 (JPEG)
//! ```
//!
//! JPEG channels are bound but receive pictures only while a still is being taken
//! ([`super::jpeg`]); VPE can feed one port to several encoders, as cardv does with its 4K
//! port. A JPEG channel that fails to start costs stills only, never recording.
//!
//! The front IQ file (`/bootconfig/iqfile/imx415_api.bin`, the camera's own tuning) is loaded
//! into the ISP once the VPE channel runs, as cardv does.

use std::ffi::CString;
use std::io;
use std::path::PathBuf;

use super::api::{Api, check};
use super::types::{
    ChnPort, DivpChn, DivpPort, SnrPad, SnrPlane, SnrRes, SysWindow, VencAttr, VencAttrU, VencChn,
    VencH26x, VencJpegAttr, VencRc, VifDev, VifPadMux, VifPort, VpeChn, VpeParam, VpePort, bind,
    codec, intf, module, pixfmt, rc, vif_work,
};
use crate::hal::RateControl;

/// VENC channel numbers (cardv's numbering, so `/proc/mi_modules/mi_venc` reads the same).
pub mod chn {
    /// Front main (4K H.265).
    pub const FRONT_MAIN: u32 = 0;
    /// Rear main (1080p H.265).
    pub const REAR_MAIN: u32 = 1;
    /// Front low-resolution.
    pub const FRONT_LOW: u32 = 2;
    /// Front JPEG from the low-res port (small stills, thumbnails).
    pub const JPEG_SMALL: u32 = 4;
    /// Front JPEG from VPE port 1, 1280×720 (large stills).
    pub const JPEG_LARGE: u32 = 5;
    /// Front JPEG from the main port (photos at full size).
    pub const JPEG_PHOTO: u32 = 6;
    /// Rear JPEG from the rear DIVP output.
    pub const JPEG_REAR: u32 = 7;
}

/// VENC channels this process created (bit per channel): tear-down touches only these. A
/// call on a channel that does not exist is not reliably harmless in libmi_venc.
static CREATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The source port and its frame rate of each VENC channel this process bound
/// ([`start_venc`]): [`set_rate`] re-binds with a new destination rate.
static BINDS: std::sync::Mutex<[Option<(ChnPort, u32)>; 8]> = std::sync::Mutex::new([None; 8]);

fn set_bind(chn: u32, v: Option<(ChnPort, u32)>) {
    if let Some(slot) = BINDS.lock().expect("binds").get_mut(chn as usize) {
        *slot = v;
    }
}

fn bind_of(chn: u32) -> Option<(ChnPort, u32)> {
    BINDS
        .lock()
        .expect("binds")
        .get(chn as usize)
        .copied()
        .flatten()
}

/// VPE port 1 (large stills) enabled by this process.
static PORT1: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Step tracing for tear-down and bring-up (`RECORDERD_TRACE=1`), to place a crash.
pub fn trace(step: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("RECORDERD_TRACE").is_some()) {
        eprintln!("trace: {step}");
    }
}

fn mark_created(chn: u32, on: bool) {
    use std::sync::atomic::Ordering;
    if on {
        CREATED.fetch_or(1 << chn, Ordering::SeqCst);
    } else {
        CREATED.fetch_and(!(1 << chn), Ordering::SeqCst);
    }
}

/// Whether the channel exists: it does not while its camera is down (a restart that failed).
pub(super) fn is_created(chn: u32) -> bool {
    CREATED.load(std::sync::atomic::Ordering::SeqCst) & (1 << chn) != 0
}

/// Size of the large-still port (VPE port 1).
pub const LARGE: (u16, u16) = (1280, 720);
/// JPEG quality (cardv: 50 for stills, 60 for thumbnails).
const JPEG_QUALITY: u32 = 60;

/// Rate control of one H.265 channel. All of it can change while recording
/// (`MI_VENC_SetChnAttr` with the same size), see [`set_rate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// Frames per second.
    pub fps: u32,
    /// Key-frame interval in frames.
    pub gop: u32,
    /// Bit-rate cap (VBR, AVBR) or target (CBR), bit/s.
    pub bitrate: u32,
    /// Rate control.
    pub rc: RateControl,
    /// QP range for VBR (`min`, `max`).
    pub qp: (u32, u32),
}

/// The front camera's configuration.
#[derive(Debug, Clone)]
pub struct FrontConfig {
    /// Sensor mode: frame rate (the encoders never run faster).
    pub fps: u32,
    /// Sensor mode: width.
    pub width: u16,
    /// Sensor mode: height.
    pub height: u16,
    /// Main stream rate.
    pub main: Rate,
    /// Low-resolution stream size and rate (`None` = no low stream).
    pub low: Option<(u16, u16, Rate)>,
    /// Sensor mirror.
    pub mirror: bool,
    /// Sensor flip.
    pub flip: bool,
    /// 3D noise-reduction level 0–7 (cardv: 1).
    pub nr3d: i32,
    /// IQ (`api.bin`) file loaded into the ISP; `None` keeps the driver's default tuning.
    pub iq_file: Option<PathBuf>,
    /// JPEG channels for stills (and VPE port 1).
    pub stills: bool,
    /// This mode's normal main-stream rate. Owner and heat-policy bit rates are in 4K30 terms
    /// ([`REF_BITRATE`]) and scale by `nominal_bitrate / REF_BITRATE` (README "D18").
    pub nominal_bitrate: u32,
}

/// The 4K30 main-stream rate the owner's setting and the heat policy are expressed in.
pub const REF_BITRATE: u32 = 45_000_000;

impl FrontConfig {
    /// An owner or policy bit rate (4K30 terms) for this mode, at least 1 Mbit/s.
    pub fn scale_bitrate(&self, bps: u32) -> u32 {
        let v = u64::from(bps) * u64::from(self.nominal_bitrate) / u64::from(REF_BITRATE);
        u32::try_from(v).unwrap_or(u32::MAX).max(1_000_000)
    }

    /// A key-frame interval in frames at 30 fps (the setting's 0.5 / 1 / 2 s) for this mode.
    pub fn scale_gop(&self, gop: u32) -> u32 {
        (gop.saturating_mul(self.fps) / 30).max(1)
    }

    /// A heat-policy frame rate (30 fps terms) for this mode: never above the sensor, never
    /// below 15 fps (D18). 1080p60: 60 at steps 0–2, 30 at step 3 and parking.
    pub fn scale_fps(&self, fps: u32) -> u32 {
        (fps.saturating_mul(self.fps) / 30).clamp(15, self.fps.max(15))
    }

    /// The configuration for a `front_mode` setting (`2160p30`, `1440p30`, `1080p60`);
    /// unknown names give the default 4K30.
    pub fn for_mode(mode: &str) -> Self {
        let d = Self::default();
        let (w, h, fps, bitrate) = match mode {
            "1440p30" => (2560, 1440, 30, 24_000_000),
            "1080p60" => (1920, 1080, 60, 20_000_000),
            _ => return d,
        };
        Self {
            fps,
            width: w,
            height: h,
            main: Rate {
                fps,
                gop: fps,
                bitrate,
                ..d.main
            },
            nominal_bitrate: bitrate,
            ..d
        }
    }
}

impl Default for FrontConfig {
    fn default() -> Self {
        Self {
            fps: 30,
            width: 3840,
            height: 2160,
            main: Rate {
                fps: 30,
                gop: 30,
                bitrate: 45_000_000,
                rc: RateControl::Vbr,
                qp: (20, 44),
            },
            low: Some((
                640,
                360,
                Rate {
                    fps: 30,
                    gop: 30,
                    bitrate: 1_000_000,
                    rc: RateControl::Vbr,
                    qp: (20, 44),
                },
            )),
            mirror: false,
            flip: false,
            nr3d: 1,
            iq_file: Some(PathBuf::from("/bootconfig/iqfile/imx415_api.bin")),
            stills: true,
            nominal_bitrate: REF_BITRATE,
        }
    }
}

/// The rear camera's configuration.
#[derive(Debug, Clone)]
pub struct RearConfig {
    /// Source frame rate (AHD 1080p25: 25; the encoder never runs faster).
    pub fps: u32,
    /// TP9950 mode index (`MI_SNR_GetRes` on pad 1; cardv: 0 = AHD 1080p25).
    pub mode: u8,
    /// Encoded size.
    pub width: u16,
    /// Encoded height.
    pub height: u16,
    /// Rate.
    pub main: Rate,
    /// Mirror (cardv records the rear mirrored, like a rear-view mirror).
    pub mirror: bool,
    /// JPEG channel for stills.
    pub stills: bool,
}

impl Default for RearConfig {
    fn default() -> Self {
        Self {
            fps: 25,
            mode: 0,
            width: 1920,
            height: 1080,
            main: Rate {
                fps: 25,
                gop: 25,
                bitrate: 8_000_000,
                rc: RateControl::Vbr,
                qp: (20, 44),
            },
            mirror: true,
            stills: true,
        }
    }
}

fn port(module: u32, dev: u32, chn: u32, port: u32) -> ChnPort {
    ChnPort {
        module,
        dev,
        chn,
        port,
    }
}

fn venc_port(a: &Api, chn: u32) -> io::Result<ChnPort> {
    let mut dev = 0u32;
    // SAFETY: getter with a valid out pointer.
    check("MI_VENC_GetChnDevid", unsafe {
        (a.MI_VENC_GetChnDevid)(chn, &mut dev)
    })?;
    Ok(port(module::VENC, dev, chn, 0))
}

/// The rate-control block for `r`.
pub fn rc_of(r: &Rate) -> VencRc {
    let mut v = [0u32; 7];
    let mode = match r.rc {
        RateControl::Cbr => {
            v[..6].copy_from_slice(&[r.gop, 1, r.fps, 1, r.bitrate, 1]);
            rc::H265_CBR
        }
        // AVBR has the VBR layout (divinus: `h265Avbr` is an `i6_venc_rate_h26xvbr`).
        RateControl::Vbr | RateControl::Avbr => {
            v.copy_from_slice(&[r.gop, 0, r.fps, 1, r.bitrate, r.qp.1, r.qp.0]);
            if r.rc == RateControl::Avbr {
                rc::H265_AVBR
            } else {
                rc::H265_VBR
            }
        }
    };
    VencRc {
        mode,
        v,
        ext: std::ptr::null_mut(),
    }
}

/// The stream buffer (ring) an H.265 channel of `w`×`h` is created with: what the feed's ring
/// high-water mark is measured against ([`crate::hal::RingStat::capacity_bytes`]).
pub fn h265_buf_size(w: u32, h: u32) -> u32 {
    w * h / 2
}

fn h265_chn(w: u16, h: u16, r: &Rate) -> VencChn {
    let (w, h) = (u32::from(w), u32::from(h));
    VencChn {
        attr: VencAttr {
            codec: codec::H265,
            u: VencAttrU {
                h26x: VencH26x {
                    max_w: w,
                    max_h: h,
                    buf_size: h265_buf_size(w, h),
                    profile: 0,
                    by_frame: 1,
                    w,
                    h,
                    b_frames: 0,
                    ref_num: 0,
                },
            },
        },
        rc: rc_of(r),
    }
}

fn jpeg_chn(w: u16, h: u16, fps: u32) -> VencChn {
    let (w, h) = (u32::from(w), u32::from(h));
    let mut v = [0u32; 7];
    v[..3].copy_from_slice(&[fps, 1, JPEG_QUALITY]);
    VencChn {
        attr: VencAttr {
            codec: codec::JPEG,
            u: VencAttrU {
                jpeg: VencJpegAttr {
                    max_w: w,
                    max_h: h,
                    // cardv: w×h/4 for 4K, w×h for 1080p; capped at its 2 MB.
                    buf_size: (w * h).clamp(256 * 1024, 2 * 1024 * 1024),
                    by_frame: 1,
                    w,
                    h,
                    dcf_thumbs: 0,
                    mark_per_row: 0,
                },
            },
        },
        rc: VencRc {
            mode: rc::MJPEG_FIXQP,
            v,
            ext: std::ptr::null_mut(),
        },
    }
}

/// Creates a JPEG channel and binds `src` to it, without starting it (stills start and stop
/// it, `jpeg.rs`). Errors are logged: a missing JPEG channel costs stills only.
fn add_jpeg(a: &Api, chn: u32, src: ChnPort, w: u16, h: u16, fps: u32) {
    let c = jpeg_chn(w, h, fps);
    trace(&format!("jpeg {chn} create"));
    // SAFETY: valid attribute structure.
    let r = check("MI_VENC_CreateChn (JPEG)", unsafe {
        (a.MI_VENC_CreateChn)(chn, &c)
    })
    .inspect(|()| mark_created(chn, true))
    .and_then(|()| venc_port(a, chn))
    .and_then(|dst| {
        // SAFETY: valid ports.
        check("MI_SYS_BindChnPort2 → JPEG", unsafe {
            (a.MI_SYS_BindChnPort2)(&src, &dst, fps, fps, bind::FRAME_BASE, 0)
        })
    });
    if let Err(e) = r {
        eprintln!("recorderd: JPEG channel {chn}: {e}");
        stop_venc(a, chn, src);
    }
}

/// Creates an H.265 channel, binds `src` (running at `src_fps`) to it and starts it. MI_SYS
/// drops frames from `src_fps` down to the channel's rate (1080p60's 30 fps low stream).
fn start_venc(
    a: &Api,
    chn: u32,
    src: ChnPort,
    src_fps: u32,
    w: u16,
    h: u16,
    r: &Rate,
) -> io::Result<()> {
    let c = h265_chn(w, h, r);
    trace(&format!("venc {chn} create"));
    // SAFETY: valid attribute structure (layout checked on the camera).
    check("MI_VENC_CreateChn", unsafe {
        (a.MI_VENC_CreateChn)(chn, &c)
    })?;
    mark_created(chn, true);
    let dst = venc_port(a, chn)?;
    // SAFETY: valid ports.
    let dst_fps = r.fps.min(src_fps);
    check("MI_SYS_BindChnPort2 → VENC", unsafe {
        (a.MI_SYS_BindChnPort2)(&src, &dst, src_fps, dst_fps, bind::FRAME_BASE, 0)
    })?;
    set_bind(chn, Some((src, src_fps)));
    // SAFETY: plain call.
    check("MI_VENC_StartRecvPic", unsafe {
        (a.MI_VENC_StartRecvPic)(chn)
    })
}

/// Stops and destroys an H.265 channel bound from `src` (errors ignored: tear-down).
fn stop_venc(a: &Api, chn: u32, src: ChnPort) {
    if !is_created(chn) {
        return;
    }
    trace(&format!("venc {chn} stop"));
    // SAFETY: plain calls on a channel this process created.
    unsafe {
        (a.MI_VENC_StopRecvPic)(chn);
        trace(&format!("venc {chn} unbind"));
        if let Ok(dst) = venc_port(a, chn) {
            (a.MI_SYS_UnBindChnPort)(&src, &dst);
        }
        trace(&format!("venc {chn} destroy"));
        (a.MI_VENC_DestroyChn)(chn);
    }
    set_bind(chn, None);
    mark_created(chn, false);
}

/// Changes the rate control of a running channel (bitrate, fps, GOP, CBR/VBR, QP range). A
/// new frame rate also re-binds the channel's source with that destination rate: the VENC
/// rate only budgets bits, MI_SYS's bind is what drops frames (not yet run on the camera).
///
/// After an error the old rate runs, and the channel says so: the next request for the new
/// one finds a difference and binds again.
pub fn set_rate(a: &Api, chn: u32, r: &Rate) -> io::Result<()> {
    // SAFETY: zeroed POD, then filled by the getter.
    let mut c: VencChn = unsafe { std::mem::zeroed() };
    // SAFETY: getter with a valid out pointer.
    check("MI_VENC_GetChnAttr", unsafe {
        (a.MI_VENC_GetChnAttr)(chn, &mut c)
    })?;
    // Frame rate numerator: the third word in both the CBR and the VBR layout (`rc_of`).
    let old = c;
    let old_fps = old.rc.v[2];
    c.rc = rc_of(r);
    // The ports first: nothing has changed yet if they cannot be told.
    let rebind = match bind_of(chn).filter(|_| old_fps != r.fps) {
        Some((src, src_fps)) => Some((src, src_fps, venc_port(a, chn)?)),
        None => None,
    };
    // SAFETY: valid structure read back from the library, rate control replaced.
    check("MI_VENC_SetChnAttr", unsafe {
        (a.MI_VENC_SetChnAttr)(chn, &c)
    })?;
    let Some((src, src_fps, dst)) = rebind else {
        return Ok(());
    };
    trace(&format!("venc {chn} rebind {src_fps} -> {} fps", r.fps));
    let bind = |fps: u32| {
        // SAFETY: valid ports; the channel is this process's and stays started.
        check("MI_SYS_BindChnPort2 → VENC (rate)", unsafe {
            (a.MI_SYS_BindChnPort2)(&src, &dst, src_fps, fps.min(src_fps), bind::FRAME_BASE, 0)
        })
    };
    // SAFETY: as above.
    unsafe { (a.MI_SYS_UnBindChnPort)(&src, &dst) };
    bind(r.fps).inspect_err(|_| {
        // Unbound, the stream would stand still until its camera is restarted.
        if let Err(e) = bind(old_fps) {
            eprintln!("recorderd: channel {chn} stays unbound: {e}");
        }
        // SAFETY: the attributes read above.
        unsafe { (a.MI_VENC_SetChnAttr)(chn, &old) };
    })
}

/// Requests a key frame now.
pub fn request_idr(a: &Api, chn: u32) -> io::Result<()> {
    // SAFETY: plain call.
    check("MI_VENC_RequestIdr", unsafe {
        (a.MI_VENC_RequestIdr)(chn, 1)
    })
}

fn find_mode(a: &Api, pad: u32, w: u16, h: u16, fps: u32) -> io::Result<u8> {
    let mut n = 0u32;
    // SAFETY: getter.
    check("MI_SNR_QueryResCount", unsafe {
        (a.MI_SNR_QueryResCount)(pad, &mut n)
    })?;
    let mut best = None;
    for i in 0..n.min(32) as u8 {
        // SAFETY: zeroed POD filled by the getter.
        let mut r: SnrRes = unsafe { std::mem::zeroed() };
        // SAFETY: getter with a valid out pointer.
        check("MI_SNR_GetRes", unsafe {
            (a.MI_SNR_GetRes)(pad, i, &mut r)
        })?;
        let crop = r.crop;
        let max_fps = r.max_fps;
        if crop.w == w && crop.h == h && max_fps >= fps {
            // Prefer the mode with the lowest sufficient maximum frame rate (IMX415 has a
            // 4K20 and a 4K30 mode; 4K30 needs the 30 fps one).
            if best.is_none_or(|(_, m)| max_fps < m) {
                best = Some((i, max_fps));
            }
        }
    }
    best.map(|(i, _)| i).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("sensor pad {pad} has no {w}x{h}@{fps} mode"),
        )
    })
}

fn enable_sensor(
    a: &Api,
    pad: u32,
    mode: u8,
    fps: u32,
    mirror: bool,
    flip: bool,
) -> io::Result<SnrPlane> {
    // SAFETY (whole block): plain MI calls with valid arguments and out pointers.
    unsafe {
        check("MI_SNR_SetPlaneMode", (a.MI_SNR_SetPlaneMode)(pad, 0))?;
        check("MI_SNR_SetRes", (a.MI_SNR_SetRes)(pad, mode))?;
        check("MI_SNR_SetFps", (a.MI_SNR_SetFps)(pad, fps))?;
        check(
            "MI_SNR_SetOrien",
            (a.MI_SNR_SetOrien)(pad, u8::from(mirror), u8::from(flip)),
        )?;
        let mut plane: SnrPlane = std::mem::zeroed();
        check(
            "MI_SNR_GetPlaneInfo",
            (a.MI_SNR_GetPlaneInfo)(pad, 0, &mut plane),
        )?;
        check("MI_SNR_Enable", (a.MI_SNR_Enable)(pad))?;
        // Enable puts the sensor back on 30 fps: in 1080p60 mode (resolution 6, max 60) the pad
        // still ran at 29.98 fps with the rate set only before it (run31, 19 Dec). Set it again.
        check("MI_SNR_SetFps", (a.MI_SNR_SetFps)(pad, fps))?;
        let mut got = 0u32;
        if (a.MI_SNR_GetFps)(pad, &mut got) == 0 && got != fps {
            eprintln!("recorderd: sensor pad {pad} runs at {got} fps, asked for {fps}");
        }
        Ok(plane)
    }
}

/// Brings up the analog decoder (TP9950) the way cardv's `CarDV_Vif_InitSensor` does: plane
/// mode, resolution, enable, and only then the plane query. No frame rate or orientation
/// calls: the decoder free-runs at the AHD source's rate and mirroring happens in the DIVP.
fn enable_decoder(a: &Api, pad: u32, mode: u8) -> io::Result<SnrPlane> {
    // SAFETY (whole block): plain MI calls with valid arguments and out pointers.
    unsafe {
        check("MI_SNR_SetPlaneMode", (a.MI_SNR_SetPlaneMode)(pad, 0))?;
        check("MI_SNR_SetRes", (a.MI_SNR_SetRes)(pad, mode))?;
        check("MI_SNR_Enable", (a.MI_SNR_Enable)(pad))?;
        let mut plane: SnrPlane = std::mem::zeroed();
        check(
            "MI_SNR_GetPlaneInfo",
            (a.MI_SNR_GetPlaneInfo)(pad, 0, &mut plane),
        )?;
        Ok(plane)
    }
}

/// Sets up and enables VIF device `dev` and its channel `chn` for sensor `pad`, filled the
/// way cardv's `vifInit` does: interface from the pad, double edge, the MIPI YUV order as
/// `input`, everything else zero. (`MI_VIF_GetDevAttr` reports a derived value in the last
/// word; passing that back in makes the driver treat device 0 as multi-device mapped, and
/// the rear device then never hands a frame on.)
fn enable_vif(
    a: &Api,
    pad: u32,
    dev: u32,
    chn: u32,
    work: u32,
    plane: &SnrPlane,
) -> io::Result<()> {
    // SAFETY: valid out pointer; a zeroed SnrPad is a valid value.
    let info = unsafe {
        let mut info: SnrPad = std::mem::zeroed();
        check("MI_SNR_GetPadInfo", (a.MI_SNR_GetPadInfo)(pad, &mut info))?;
        info
    };
    let input = if info.intf == intf::MIPI {
        // SAFETY: the pad reports MIPI, so the MIPI member is the one filled in.
        unsafe { info.attr.mipi.yuv_order }
    } else {
        0
    };
    let d = VifDev {
        intf: info.intf,
        work,
        hdr: 0,
        edge: 2,
        input,
        ..VifDev::default()
    };
    let capt = plane.capt;
    let p = VifPort {
        capt,
        dest: super::types::Size {
            w: capt.w,
            h: capt.h,
        },
        field: 3,
        interlaced: 0,
        pixfmt: plane.pixel_format(),
        frate: 0,
        frame_lines: u32::from(capt.h),
    };
    // SAFETY (whole block): valid structures, plain calls.
    unsafe {
        check("MI_VIF_SetDevAttr", (a.MI_VIF_SetDevAttr)(dev, &d))?;
        check("MI_VIF_EnableDev", (a.MI_VIF_EnableDev)(dev))?;
        check(
            "MI_VIF_SetChnPortAttr",
            (a.MI_VIF_SetChnPortAttr)(chn, 0, &p),
        )?;
        check("MI_VIF_EnableChnPort", (a.MI_VIF_EnableChnPort)(chn, 0))
    }
}

const FRONT_VIF: ChnPort = ChnPort {
    module: module::VIF,
    dev: 0,
    chn: 0,
    port: 0,
};
const FRONT_VPE_IN: ChnPort = ChnPort {
    module: module::VPE,
    dev: 0,
    chn: 0,
    port: 0,
};
/// The rear's VIF output as a bind source. The device is the VIF device (2), not 0: cardv binds
/// `{VIF, 2, 8, 0}` (its MI trace, CAMERA-ISSUES R7); with device 0 the port never got a VIF
/// pipe ("chn 8 pipe 255") and every rear frame failed.
const REAR_VIF: ChnPort = ChnPort {
    module: module::VIF,
    dev: 2,
    chn: 8,
    port: 0,
};
pub const REAR_DIVP: u32 = 1;

fn vpe_out(port_no: u32) -> ChnPort {
    port(module::VPE, 0, 0, port_no)
}

/// Maps VIF devices to sensor pads as cardv's `vifSetDevMap` does: device 0 <- pad 0
/// (IMX415), device 1 unused, device 2 <- pad 1 (TP9950). The plane is 0xff ("no plane",
/// plane mode 0) for both: cardv only names a plane for HDR sensors in plane mode 1.
/// Naming plane 0 makes the driver treat it as a multi-device map ("workmode 3, multidevmap
/// 1, not support" at the front's SetDevAttr), and the rear VIF device then never hands a
/// frame on. Without any map no VIF device receives frames.
pub fn map_vif_pads(a: &Api) -> io::Result<()> {
    let unused = VifPadMux {
        pad: 0xff,
        plane: 0xff,
    };
    let map = [
        VifPadMux {
            pad: 0,
            plane: 0xff,
        },
        unused,
        VifPadMux {
            pad: 1,
            plane: 0xff,
        },
    ];
    // SAFETY: a valid array of `map.len()` entries.
    check("MI_VIF_SetDev2SnrPadMux", unsafe {
        (a.MI_VIF_SetDev2SnrPadMux)(map.as_ptr(), map.len() as u8)
    })
}

/// Brings up the front path. On error, whatever was created is torn down again.
pub fn start_front(a: &Api, cfg: &FrontConfig) -> io::Result<()> {
    let res = start_front_inner(a, cfg);
    if res.is_err() {
        stop_front(a);
    }
    res
}

fn start_front_inner(a: &Api, cfg: &FrontConfig) -> io::Result<()> {
    let fps = cfg.fps;
    let mode = find_mode(a, 0, cfg.width, cfg.height, fps)?;
    let plane = enable_sensor(a, 0, mode, fps, cfg.mirror, cfg.flip)?;
    enable_vif(a, 0, 0, 0, vif_work::RGB_REALTIME, &plane)?;
    let capt = plane.capt;
    let ch = VpeChn {
        capt: super::types::Size {
            w: capt.w,
            h: capt.h,
        },
        pixfmt: plane.pixel_format(),
        hdr: 0,
        // 1-based sensor binding (divinus: index + 1); with 0 the ISP channel is never
        // created ("ISP channel [0] have NOT been created") and no frame leaves the VPE.
        sensor: 1,
        flags: [0; 6],
        // Real time (VIF -> ISP directly). The driver rejects anything else for a VIF bound
        // in RGB_REALTIME ("mi_Vpe_HalGetMode: running mode 2 err") and the ISP never runs.
        mode: super::types::vpe_mode::REALTIME,
        isp_rev: 0,
        isp_size: 0,
        isp_data: [0; 64],
        ldc_on: 0,
        chn_port_mode: 0,
    };
    let param = VpeParam {
        nr3d_level: cfg.nr3d,
        ..VpeParam::default()
    };
    // SAFETY (whole block): valid structures, plain calls.
    unsafe {
        // cardv's order: parameters first, then the channel.
        check(
            "MI_VPE_SetChannelParam",
            (a.MI_VPE_SetChannelParam)(0, &param),
        )?;
        check("MI_VPE_CreateChannel", (a.MI_VPE_CreateChannel)(0, &ch))?;
        check("MI_VPE_StartChannel", (a.MI_VPE_StartChannel)(0))?;
        check(
            "MI_SYS_BindChnPort2 VIF → VPE",
            (a.MI_SYS_BindChnPort2)(&FRONT_VIF, &FRONT_VPE_IN, fps, fps, bind::REALTIME, 0),
        )?;
    }
    let mut outs = vec![(0u32, chn::FRONT_MAIN, cfg.width, cfg.height, cfg.main)];
    if let Some((w, h, r)) = cfg.low {
        outs.push((2, chn::FRONT_LOW, w, h, r));
    }
    for (p, venc, w, h, r) in outs {
        let mode = VpePort {
            size: super::types::Size { w, h },
            pixfmt: pixfmt::YUV420SP,
            ..VpePort::default()
        };
        // SAFETY: valid structure, plain calls.
        unsafe {
            check("MI_VPE_SetPortMode", (a.MI_VPE_SetPortMode)(0, p, &mode))?;
            check("MI_VPE_EnablePort", (a.MI_VPE_EnablePort)(0, p))?;
        }
        start_venc(a, venc, vpe_out(p), fps, w, h, &r)?;
    }
    // Stills: never fatal.
    if cfg.stills {
        add_jpeg(
            a,
            chn::JPEG_PHOTO,
            vpe_out(0),
            cfg.width,
            cfg.height,
            cfg.fps,
        );
        if let Some((w, h, _)) = cfg.low {
            add_jpeg(a, chn::JPEG_SMALL, vpe_out(2), w, h, cfg.fps);
        }
        let large = VpePort {
            size: super::types::Size {
                w: LARGE.0,
                h: LARGE.1,
            },
            pixfmt: pixfmt::YUV420SP,
            ..VpePort::default()
        };
        // SAFETY: valid structure, plain calls.
        let port1 = unsafe {
            check("MI_VPE_SetPortMode 1", (a.MI_VPE_SetPortMode)(0, 1, &large))
                .and_then(|()| check("MI_VPE_EnablePort 1", (a.MI_VPE_EnablePort)(0, 1)))
        };
        if port1.is_ok() {
            PORT1.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        match port1 {
            Ok(()) => add_jpeg(a, chn::JPEG_LARGE, vpe_out(1), LARGE.0, LARGE.1, cfg.fps),
            Err(e) => eprintln!("recorderd: large-still port: {e}"),
        }
    }
    Ok(())
}

/// Loads an IQ (`*_api.bin`) file into ISP channel 0. The key 1234 is the one SigmaStar's
/// samples and divinus use. The ISP must have processed frames first: called right after
/// bring-up, the library reads an uninitialised version block and refuses the file
/// ("SDK & iqbinfile major version is not match"), so [`load_iq_when_ready`] retries.
pub fn load_iq(a: &Api, path: &std::path::Path) -> io::Result<()> {
    let c = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in IQ path"))?;
    // SAFETY: valid C string; the library reads the file.
    check("MI_ISP_API_CmdLoadBinFile", unsafe {
        (a.MI_ISP_API_CmdLoadBinFile)(0, c.as_ptr(), 1234)
    })
}

/// Loads the IQ file, retrying every 500 ms for up to 10 s while the ISP starts.
pub fn load_iq_when_ready(a: &Api, path: &std::path::Path) -> io::Result<u32> {
    let mut last = None;
    for attempt in 1..=20 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        match load_iq(a, path) {
            Ok(()) => return Ok(attempt),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("IQ load not attempted")))
}

/// Tears the front path down (errors ignored).
pub fn stop_front(a: &Api) {
    stop_venc(a, chn::JPEG_LARGE, vpe_out(1));
    stop_venc(a, chn::JPEG_SMALL, vpe_out(2));
    stop_venc(a, chn::JPEG_PHOTO, vpe_out(0));
    stop_venc(a, chn::FRONT_LOW, vpe_out(2));
    stop_venc(a, chn::FRONT_MAIN, vpe_out(0));
    // SAFETY: plain calls; failures only mean the object was not there.
    unsafe {
        trace("vpe ports off");
        (a.MI_VPE_DisablePort)(0, 2);
        if PORT1.swap(false, std::sync::atomic::Ordering::SeqCst) {
            (a.MI_VPE_DisablePort)(0, 1);
        }
        (a.MI_VPE_DisablePort)(0, 0);
        trace("vif → vpe unbind");
        (a.MI_SYS_UnBindChnPort)(&FRONT_VIF, &FRONT_VPE_IN);
        trace("vpe stop/destroy");
        (a.MI_VPE_StopChannel)(0);
        (a.MI_VPE_DestroyChannel)(0);
        trace("front vif/snr off");
        (a.MI_VIF_DisableChnPort)(0, 0);
        (a.MI_VIF_DisableDev)(0);
        (a.MI_SNR_Disable)(0);
        trace("front stopped");
    }
}

/// Brings up the rear path. On error, whatever was created is torn down again.
pub fn start_rear(a: &Api, cfg: &RearConfig) -> io::Result<()> {
    let res = start_rear_inner(a, cfg);
    if res.is_err() {
        stop_rear(a);
    }
    res
}

fn start_rear_inner(a: &Api, cfg: &RearConfig) -> io::Result<()> {
    let plane = enable_decoder(a, 1, cfg.mode)?;
    enable_vif(a, 1, 2, 8, vif_work::RGB_FRAME, &plane)?;
    log_anadec(a);
    let capt = plane.capt;
    let d = DivpChn {
        max_w: u32::from(capt.w),
        max_h: u32::from(capt.h),
        crop: SysWindow {
            x: 0,
            y: 0,
            w: capt.w,
            h: capt.h,
        },
        mirror: u8::from(cfg.mirror),
        ..DivpChn::default()
    };
    let out = DivpPort {
        w: u32::from(cfg.width),
        h: u32::from(cfg.height),
        pixfmt: pixfmt::YUV420SP,
        compress: 0,
    };
    let divp = port(module::DIVP, 0, REAR_DIVP, 0);
    let fps = cfg.fps;
    // SAFETY (whole block): valid structures, plain calls.
    unsafe {
        check("MI_DIVP_CreateChn", (a.MI_DIVP_CreateChn)(REAR_DIVP, &d))?;
        check(
            "MI_DIVP_SetOutputPortAttr",
            (a.MI_DIVP_SetOutputPortAttr)(REAR_DIVP, &out),
        )?;
        check("MI_DIVP_StartChn", (a.MI_DIVP_StartChn)(REAR_DIVP))?;
        check(
            "MI_SYS_BindChnPort2 VIF → DIVP",
            (a.MI_SYS_BindChnPort2)(&REAR_VIF, &divp, fps, fps, bind::FRAME_BASE, 0),
        )?;
    }
    start_venc(
        a,
        chn::REAR_MAIN,
        divp,
        fps,
        cfg.width,
        cfg.height,
        &cfg.main,
    )?;
    if cfg.stills {
        add_jpeg(a, chn::JPEG_REAR, divp, cfg.width, cfg.height, fps);
    }
    Ok(())
}

/// The analog decoder's source attributes (`MI_SNR_GetAnadecSrcAttr(pad 1, plane 0, ..)`):
/// the return code and the first 16 words. Word 0 is the status cardv's `vifDetectTask` polls:
/// 0 not ready (the decoder did not answer), 1 no signal, 2 connected; the tp9950 driver fills
/// it from TP9950 register 0x01 (video loss bit 7, lock bits 6 and 5) and writes nothing else
/// (crate::presence, CAMERA-ISSUES R19). One I2C read in the driver, up to three 40 ms apart
/// while the decoder is not locked. A getter: safe beside a running pipeline, also from another
/// process (`rear-probe`).
pub fn anadec(a: &Api) -> (i32, [u32; 16]) {
    let mut buf = [0u8; 256];
    // SAFETY: getter into a zeroed buffer larger than the library's structure (cardv passes
    // 56 bytes).
    let r = unsafe { (a.MI_SNR_GetAnadecSrcAttr)(1, 0, buf.as_mut_ptr().cast()) };
    let mut words = [0u32; 16];
    for (w, b) in words.iter_mut().zip(buf.chunks(4)) {
        *w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    (r, words)
}

/// Logs [`anadec`] right after the rear VIF set-up, as cardv's `vifInit` reads it once. Right
/// after the bring-up the decoder has not locked yet: 1 there says nothing about the camera
/// (every car boot with the rear connected logged 1). Never fatal.
fn log_anadec(a: &Api) {
    let (r, w) = anadec(a);
    let words: Vec<String> = w.iter().map(|x| format!("{x:08x}")).collect();
    eprintln!(
        "recorderd: rear MI_SNR_GetAnadecSrcAttr = {r:#x}: {}",
        words.join(" ")
    );
}

/// Tears the rear path down (errors ignored).
pub fn stop_rear(a: &Api) {
    let divp = port(module::DIVP, 0, REAR_DIVP, 0);
    stop_venc(a, chn::JPEG_REAR, divp);
    stop_venc(a, chn::REAR_MAIN, divp);
    // SAFETY: plain calls; failures only mean the object was not there.
    unsafe {
        trace("rear vif → divp unbind");
        (a.MI_SYS_UnBindChnPort)(&REAR_VIF, &divp);
        trace("rear divp stop/destroy");
        (a.MI_DIVP_StopChn)(REAR_DIVP);
        (a.MI_DIVP_DestroyChn)(REAR_DIVP);
        trace("rear vif/snr off");
        (a.MI_VIF_DisableChnPort)(8, 0);
        (a.MI_VIF_DisableDev)(2);
        (a.MI_SNR_Disable)(1);
        trace("rear stopped");
    }
}

/// Sensor mirror and flip of the front camera, live.
pub fn set_front_orientation(a: &Api, mirror: bool, flip: bool) -> io::Result<()> {
    // SAFETY: plain call.
    check("MI_SNR_SetOrien", unsafe {
        (a.MI_SNR_SetOrien)(0, u8::from(mirror), u8::from(flip))
    })
}

/// Rear mirror, live (DIVP channel attribute).
pub fn set_rear_mirror(a: &Api, mirror: bool) -> io::Result<()> {
    // SAFETY: zeroed POD filled by the getter.
    let mut d: DivpChn = unsafe { std::mem::zeroed() };
    // SAFETY: getter, then the same structure back with one field changed.
    unsafe {
        check(
            "MI_DIVP_GetChnAttr",
            (a.MI_DIVP_GetChnAttr)(REAR_DIVP, &mut d),
        )?;
        d.mirror = u8::from(mirror);
        check("MI_DIVP_SetChnAttr", (a.MI_DIVP_SetChnAttr)(REAR_DIVP, &d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::targets;

    #[test]
    fn rear_binds_from_vif_device_2() {
        // As cardv does (MI trace, CAMERA-ISSUES R7); the VIF device of the rear pad is 2.
        assert_eq!(
            (REAR_VIF.module, REAR_VIF.dev, REAR_VIF.chn, REAR_VIF.port),
            (module::VIF, 2, 8, 0)
        );
    }

    #[test]
    fn front_modes() {
        let d = FrontConfig::for_mode("2160p30");
        assert_eq!(
            (d.width, d.height, d.fps, d.main.bitrate),
            (3840, 2160, 30, 45_000_000)
        );
        assert_eq!(FrontConfig::for_mode("nonsense").width, 3840);
        let m = FrontConfig::for_mode("1080p60");
        assert_eq!((m.width, m.height, m.fps), (1920, 1080, 60));
        assert_eq!(
            (m.main.fps, m.main.gop, m.main.bitrate),
            (60, 60, 20_000_000)
        );
        // The low stream stays at 30 fps: the bind drops every other frame.
        assert_eq!(m.low.map(|(_, _, r)| r.fps), Some(30));
        assert_eq!(FrontConfig::for_mode("1440p30").main.bitrate, 24_000_000);
    }

    #[test]
    fn owner_settings_scale_to_the_mode() {
        let k = FrontConfig::default();
        assert_eq!(k.scale_bitrate(45_000_000), 45_000_000);
        assert_eq!(k.scale_gop(30), 30);
        let m = FrontConfig::for_mode("1080p60");
        assert_eq!(m.scale_bitrate(45_000_000), 20_000_000);
        assert_eq!(m.scale_bitrate(80_000_000), 35_555_555);
        assert_eq!(m.scale_bitrate(0), 1_000_000);
        // 0.5 / 1 / 2 s stay 0.5 / 1 / 2 s at 60 fps.
        assert_eq!([15, 30, 60].map(|g| m.scale_gop(g)), [30, 60, 120]);
    }

    /// README "D18": what the heat steps and parking give each front mode.
    #[test]
    fn heat_steps_per_mode() {
        let rows = |c: &FrontConfig| {
            (0..=3u8)
                .map(|s| targets(s, false).front)
                .chain([targets(0, true).front])
                .map(|r| {
                    (
                        c.scale_bitrate(r.max_bitrate_bps) / 100_000,
                        c.scale_fps(r.fps),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&FrontConfig::default()),
            [(450, 30), (400, 30), (300, 30), (300, 15), (80, 15)]
        );
        assert_eq!(
            rows(&FrontConfig::for_mode("1080p60")),
            [(200, 60), (177, 60), (133, 60), (133, 30), (35, 30)]
        );
    }
}
