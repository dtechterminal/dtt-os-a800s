//! `#[repr(C)]` declarations of the few SigmaStar MI (Infinity6E) structures recorderd uses.
//!
//! Written for recorderd with reference to OpenIPC divinus, `src/hal/star/i6_*.h`
//! (<https://github.com/OpenIPC/divinus>, commit 72ba36f, MIT License, Copyright (c) 2024
//! OpenIPC), which declares these structures independently of the SigmaStar SDK. No SigmaStar
//! header was copied. Field names are ours. Enumerations are plain `u32` so that a value the
//! library returns that is not listed here is never undefined behaviour.
//!
//! Sizes and offsets were checked on the owner's A800S (SSC8629G, MI builds of 2020/2021) with
//! `recorderd mi-probe`, which reads cardv's live configuration through the MI getters into
//! sentinel-filled buffers: see recorderd/README.md, "SigmaStar integration", for the table.
//! The `const` assertions below pin those sizes for the 32-bit ARM build.

use std::ffi::c_void;

/// MI module ids (`MI_SYS_ChnPort_t::module`), as numbered in `/proc/mi_modules/*`
/// `bind_module_id`.
pub mod module {
    /// Video encoder.
    pub const VENC: u32 = 2;
    /// Audio input.
    pub const AI: u32 = 4;
    /// Video input.
    pub const VIF: u32 = 6;
    /// Video processing (ISP + scaler).
    pub const VPE: u32 = 7;
    /// Scaler / deinterlacer / colour conversion.
    pub const DIVP: u32 = 12;
    /// Virtual display (composition).
    pub const VDISP: u32 = 14;
    /// Display.
    pub const DISP: u32 = 15;
}

/// Bind types for `MI_SYS_BindChnPort2` (`bind_Type` in `/proc/mi_modules`).
pub mod bind {
    /// Frame by frame through memory.
    pub const FRAME_BASE: u32 = 0x1;
    /// Hardware real-time link (VIF→VPE on the front camera).
    pub const REALTIME: u32 = 0x4;
}

/// One end of a binding.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChnPort {
    /// [`module`] id.
    pub module: u32,
    /// Device.
    pub dev: u32,
    /// Channel.
    pub chn: u32,
    /// Port.
    pub port: u32,
}

/// Width and height.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    /// Width.
    pub w: u16,
    /// Height.
    pub h: u16,
}

/// A rectangle.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    /// Left.
    pub x: u16,
    /// Top.
    pub y: u16,
    /// Width.
    pub w: u16,
    /// Height.
    pub h: u16,
}

/// Pixel formats used here (the MI pixel format enumeration).
pub mod pixfmt {
    /// Packed YUV 4:2:2 YUYV.
    pub const YUV422_YUYV: u32 = 0;
    /// Semi-planar YUV 4:2:0 (NV12): what VENC takes.
    pub const YUV420SP: u32 = 11;
    /// Packed YUV 4:2:2 UYVY (the TP9950's output).
    pub const YUV422_UYVY: u32 = 14;
    /// First Bayer format; `RGB_BAYER + precision * 12 + bayer id`.
    pub const RGB_BAYER: u32 = 20;
    /// Bayer ids per precision step.
    pub const BAYER_IDS: u32 = 12;
}

/// Sensor interface types (`intf`).
pub mod intf {
    /// BT.656.
    pub const BT656: u32 = 0;
    /// MIPI CSI-2.
    pub const MIPI: u32 = 4;
}

// ---- SNR -------------------------------------------------------------------------------

/// One sensor mode (`MI_SNR_GetRes`): 52 bytes, packed with 4-byte alignment.
#[repr(C, packed(4))]
#[derive(Debug, Clone, Copy)]
pub struct SnrRes {
    /// Crop inside the sensor array.
    pub crop: Rect,
    /// Output size.
    pub output: Size,
    /// Highest frame rate of the mode.
    pub max_fps: u32,
    /// Lowest frame rate.
    pub min_fps: u32,
    /// Description, e.g. `3840x2160@30fps`.
    pub desc: [u8; 32],
}

/// MIPI attributes of a sensor pad.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SnrMipi {
    /// Lane count.
    pub lanes: u32,
    /// RGB format on.
    pub rgb_fmt: u32,
    /// YUV order (the VIF `input` field).
    pub yuv_order: u32,
    /// Hsync mode.
    pub hsync_mode: u32,
    /// Sampling delay.
    pub samp_delay: u32,
    /// Hardware HDR mode.
    pub hw_hdr: u32,
    /// HDR virtual channel.
    pub virt_chn: u32,
    /// Long packet types.
    pub pack_type: [u32; 2],
}

/// Sync polarity and delays.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Sync {
    /// Vsync inverted.
    pub vsync_inv: i32,
    /// Hsync inverted.
    pub hsync_inv: i32,
    /// Pixel clock inverted.
    pub pclk_inv: i32,
    /// Vsync delay.
    pub vsync_delay: u32,
    /// Hsync delay.
    pub hsync_delay: u32,
    /// Pixel clock delay.
    pub pclk_delay: u32,
}

/// BT.656 attributes of a sensor pad.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SnrBt656 {
    /// Multiplexed channels.
    pub multiplex: u32,
    /// Sync.
    pub sync: Sync,
    /// Clock edge.
    pub edge: u32,
    /// Bit swap.
    pub bitswap: i32,
}

/// Interface attributes (union of MIPI, BT.656 and parallel).
#[repr(C)]
#[derive(Clone, Copy)]
pub union SnrIntfAttr {
    /// MIPI.
    pub mipi: SnrMipi,
    /// BT.656.
    pub bt656: SnrBt656,
    /// Parallel.
    pub parallel: Sync,
}

/// A sensor pad (`MI_SNR_GetPadInfo`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SnrPad {
    /// Planes.
    pub planes: u32,
    /// [`intf`].
    pub intf: u32,
    /// HDR mode.
    pub hdr: u32,
    /// Interface attributes.
    pub attr: SnrIntfAttr,
    /// Early init.
    pub early_init: u8,
}

/// A sensor plane (`MI_SNR_GetPlaneInfo`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SnrPlane {
    /// Plane id.
    pub plane: u32,
    /// Sensor name, e.g. `IMX415_MIPI`.
    pub name: [u8; 32],
    /// Capture window.
    pub capt: Rect,
    /// Bayer id (`RG GR BG GB …`; 12 or more for YUV sources).
    pub bayer: u32,
    /// Precision (0 = 8 bpp, 1 = 10, 2 = 12, 3 = 14, 4 = 16).
    pub precision: u32,
    /// HDR source.
    pub hdr_src: i32,
    /// Shutter in µs.
    pub shutter_us: u32,
    /// Sensor gain × 1024.
    pub sensor_gain: u32,
    /// Compensation gain.
    pub comp_gain: u32,
    /// Pixel format for YUV sources.
    pub pixfmt: u32,
}

impl SnrPlane {
    /// The VIF/VPE pixel format of this plane: Bayer from precision and id, else `pixfmt`.
    pub fn pixel_format(&self) -> u32 {
        if self.bayer >= pixfmt::BAYER_IDS {
            self.pixfmt
        } else {
            pixfmt::RGB_BAYER + self.precision * pixfmt::BAYER_IDS + self.bayer
        }
    }
}

// ---- VIF -------------------------------------------------------------------------------

/// One entry of the VIF device → sensor pad map (`MI_VIF_SetDev2SnrPadMux`), indexed by VIF
/// device; `0xff`/`0xff` marks an unused device. Layout from cardv's call site (an array of
/// three 8-byte entries and the length 3).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VifPadMux {
    /// Sensor pad.
    pub pad: u32,
    /// Plane of that pad.
    pub plane: u32,
}

/// VIF work modes.
pub mod vif_work {
    /// One multiplexed channel (BT.656 / YUV sources).
    pub const MUX1: u32 = 0;
    /// Bayer in real time (straight into the ISP).
    pub const RGB_REALTIME: u32 = 3;
    /// Bayer frame mode.
    pub const RGB_FRAME: u32 = 4;
}

/// A VIF device (`MI_VIF_SetDevAttr`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VifDev {
    /// [`intf`].
    pub intf: u32,
    /// [`vif_work`].
    pub work: u32,
    /// HDR mode.
    pub hdr: u32,
    /// Clock edge (2 = double, for MIPI).
    pub edge: u32,
    /// YUV order.
    pub input: u32,
    /// Bit swap.
    pub bitswap: u8,
    /// Sync.
    pub sync: Sync,
    /// A word after `sync` that divinus does not declare. cardv passes 0; the read-back shows
    /// a value the driver derives (1 for device 0, 4 for device 2). Keep it 0.
    pub tail: u32,
}

/// A VIF output port (`MI_VIF_SetChnPortAttr`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VifPort {
    /// Capture window.
    pub capt: Rect,
    /// Output size.
    pub dest: Size,
    /// Field selection (0 none, 1 top, 2 bottom, 3 both).
    pub field: i32,
    /// Interlaced input.
    pub interlaced: i32,
    /// [`pixfmt`].
    pub pixfmt: u32,
    /// Frame-rate decimation (0 = full).
    pub frate: u32,
    /// Line count for the frame-done interrupt (0 = default).
    pub frame_lines: u32,
}

// ---- VPE -------------------------------------------------------------------------------

/// VPE run modes.
pub mod vpe_mode {
    /// Real time from VIF (both halves).
    pub const REALTIME: u32 = 0x18;
}

/// A VPE channel (`MI_VPE_CreateChannel`): 108 bytes, divinus's Infinity6 `i6_vpe_chn`
/// layout (no LDC init block). cardv's `CarDV_Vpe_CreateChannel` fills exactly these
/// offsets: size 0, pixel format 4, HDR 8, sensor 12, six flag bytes 16 (zeroed), run mode
/// 24, ISP block 28/32/36, LDC flag 100, port mode 104. `MI_VPE_GetChannelAttr` on this
/// library hands back a different arrangement (run mode at 20, sensor 0-based), so a
/// read-back is not a template for a create.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VpeChn {
    /// Input size.
    pub capt: Size,
    /// Input [`pixfmt`].
    pub pixfmt: u32,
    /// HDR mode.
    pub hdr: u32,
    /// Sensor binding, 1-based (1 = sensor pad 0); 0 leaves the ISP channel uncreated.
    pub sensor: u32,
    /// Noise reduction, edge, edge smoothing, contrast, invert, rotate (all 0).
    pub flags: [u8; 6],
    /// [`vpe_mode`].
    pub mode: u32,
    /// ISP init block revision.
    pub isp_rev: u32,
    /// ISP init block data size.
    pub isp_size: u32,
    /// ISP init block data.
    pub isp_data: [u8; 64],
    /// LDC on.
    pub ldc_on: u8,
    /// Channel port mode.
    pub chn_port_mode: u32,
}

/// VPE channel parameters (`MI_VPE_SetChannelParam`): divinus's Infinity6 (not 6E) layout,
/// 28 bytes, as measured.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VpeParam {
    /// Reserved.
    pub reserved: [u8; 16],
    /// HDR mode.
    pub hdr: u32,
    /// 3D noise reduction level 0–7 (cardv: 1).
    pub nr3d_level: i32,
    /// Mirror.
    pub mirror: u8,
    /// Flip.
    pub flip: u8,
    /// Reserved.
    pub reserved2: u8,
    /// LDC on.
    pub ldc_on: u8,
}

/// A VPE output port (`MI_VPE_SetPortMode`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VpePort {
    /// Output size.
    pub size: Size,
    /// Mirror.
    pub mirror: u8,
    /// Flip.
    pub flip: u8,
    /// [`pixfmt`].
    pub pixfmt: u32,
    /// Compression (0 = none).
    pub compress: u32,
}

// ---- DIVP ------------------------------------------------------------------------------

/// A DIVP channel (`MI_DIVP_CreateChn`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DivpChn {
    /// Maximum input width.
    pub max_w: u32,
    /// Maximum input height.
    pub max_h: u32,
    /// Temporal noise reduction level.
    pub tnr: u32,
    /// Deinterlace type.
    pub di: u32,
    /// Rotation.
    pub rotate: u32,
    /// Input crop.
    pub crop: SysWindow,
    /// Horizontal mirror.
    pub mirror: u8,
    /// Vertical flip.
    pub flip: u8,
}

/// A window in 16-bit units (`MI_SYS_WindowRect_t`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SysWindow {
    /// Left.
    pub x: u16,
    /// Top.
    pub y: u16,
    /// Width.
    pub w: u16,
    /// Height.
    pub h: u16,
}

/// A DIVP output port (`MI_DIVP_SetOutputPortAttr`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DivpPort {
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
    /// [`pixfmt`].
    pub pixfmt: u32,
    /// Compression.
    pub compress: u32,
}

// ---- VENC ------------------------------------------------------------------------------

/// Encoder types.
pub mod codec {
    /// H.264.
    pub const H264: u32 = 2;
    /// H.265.
    pub const H265: u32 = 3;
    /// JPEG.
    pub const JPEG: u32 = 4;
}

/// Rate-control modes (Infinity6E numbering).
pub mod rc {
    /// H.265 constant bit rate.
    pub const H265_CBR: u32 = 8;
    /// H.265 variable bit rate.
    pub const H265_VBR: u32 = 9;
    /// H.265 fixed QP.
    pub const H265_FIXQP: u32 = 10;
    /// H.265 average VBR.
    pub const H265_AVBR: u32 = 11;
    /// JPEG fixed quality.
    pub const MJPEG_FIXQP: u32 = 7;
}

/// H.264/H.265 encoder attributes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VencH26x {
    /// Maximum width.
    pub max_w: u32,
    /// Maximum height.
    pub max_h: u32,
    /// Stream buffer size.
    pub buf_size: u32,
    /// Profile.
    pub profile: u32,
    /// Get the stream by frame (1) rather than by slice.
    pub by_frame: u8,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
    /// B-frames.
    pub b_frames: u32,
    /// Reference frames.
    pub ref_num: u32,
}

/// JPEG encoder attributes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VencJpegAttr {
    /// Maximum width.
    pub max_w: u32,
    /// Maximum height.
    pub max_h: u32,
    /// Stream buffer size.
    pub buf_size: u32,
    /// By frame.
    pub by_frame: u8,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
    /// DCF thumbnails.
    pub dcf_thumbs: u8,
    /// Markers per row.
    pub mark_per_row: u32,
}

/// Encoder attributes by codec.
#[repr(C)]
#[derive(Clone, Copy)]
pub union VencAttrU {
    /// H.264/H.265.
    pub h26x: VencH26x,
    /// JPEG.
    pub jpeg: VencJpegAttr,
}

/// Encoder attributes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VencAttr {
    /// [`codec`].
    pub codec: u32,
    /// By codec.
    pub u: VencAttrU,
}

/// Rate control. `v` is the union of the per-mode attribute structures as `u32` words:
/// CBR `[gop, stat_time, fps_num, fps_den, bitrate, avg_level]`, VBR and AVBR `[gop,
/// stat_time, fps_num, fps_den, max_bitrate, max_qp, min_qp]`, fixed QP `[gop, fps_num,
/// fps_den, i_qp, p_qp]`, JPEG fixed QP `[fps_num, fps_den, quality]`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VencRc {
    /// [`rc`] mode.
    pub mode: u32,
    /// Mode attributes.
    pub v: [u32; 7],
    /// Extension (unused, null).
    pub ext: *mut c_void,
}

/// A VENC channel (`MI_VENC_CreateChn`, `GetChnAttr`, `SetChnAttr`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VencChn {
    /// Encoder.
    pub attr: VencAttr,
    /// Rate control.
    pub rc: VencRc,
}

/// One NAL unit inside a pack.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VencPackInfo {
    /// NAL type.
    pub nal_type: u32,
    /// Offset in the pack.
    pub offset: u32,
    /// Length.
    pub len: u32,
    /// Slice id.
    pub slice: u32,
}

/// One pack of a stream (`MI_VENC_GetStream`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VencPack {
    /// Physical address.
    pub phys: u64,
    /// Data (mapped into this process).
    pub data: *mut u8,
    /// Length.
    pub len: u32,
    /// Timestamp (µs, `MI_SYS` PTS).
    pub pts: u64,
    /// Last pack of the frame.
    pub end_frame: u8,
    /// NAL type of the pack.
    pub nal_type: u32,
    /// Offset of the payload in `data`.
    pub offset: u32,
    /// NAL units in `info`.
    pub nal_count: u32,
    /// NAL units.
    pub info: [VencPackInfo; 8],
}

/// A stream (`MI_VENC_GetStream`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VencStream {
    /// Pack array, `count` long.
    pub packs: *mut VencPack,
    /// Packs.
    pub count: u32,
    /// Frame sequence number.
    pub seq: u32,
    /// Handle.
    pub handle: i32,
    /// Per-codec statistics (12 words for H.265).
    pub info: [u32; 12],
}

/// Channel status (`MI_VENC_Query`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VencStat {
    /// Pictures left.
    pub left_pics: u32,
    /// Bytes left.
    pub left_bytes: u32,
    /// Frames left.
    pub left_frames: u32,
    /// Milliseconds left.
    pub left_ms: u32,
    /// Packs of the current frame.
    pub cur_packs: u32,
    /// Pictures left to receive.
    pub left_recv: u32,
    /// Pictures left to encode.
    pub left_enc: u32,
    /// Frame rate numerator.
    pub fps_num: u32,
    /// Frame rate denominator.
    pub fps_den: u32,
    /// Bit rate.
    pub bitrate: u32,
}

/// JPEG parameters (`MI_VENC_SetJpegParam`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VencJpegParam {
    /// Quality 1–99.
    pub quality: u32,
    /// Luma quantisation table.
    pub q_luma: [u8; 64],
    /// Chroma quantisation table.
    pub q_chroma: [u8; 64],
    /// MCUs per ECS.
    pub mcu_per_ecs: u32,
}

// ---- ISP -------------------------------------------------------------------------------

/// AE exposure limits (`MI_ISP_AE_GetExposureLimit` / `SetExposureLimit`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct IspExpoLimit {
    /// Shortest shutter (µs).
    pub min_shutter_us: u32,
    /// Longest shutter (µs).
    pub max_shutter_us: u32,
    /// Smallest aperture ×10.
    pub min_fno_x10: u32,
    /// Largest aperture ×10.
    pub max_fno_x10: u32,
    /// Smallest sensor gain (×1024).
    pub min_sensor_gain: u32,
    /// Smallest ISP gain.
    pub min_isp_gain: u32,
    /// Largest sensor gain.
    pub max_sensor_gain: u32,
    /// Largest ISP gain.
    pub max_isp_gain: u32,
}

// ---- AI (microphone) ------------------------------------------------------------------

/// AI device attributes (`MI_AI_SetPubAttr`), 44 bytes as `MI_AI_GetPubAttr` wrote them on the
/// camera (after divinus `i6_aud_cnf`; its I2S block is shorter on this library).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiAttr {
    /// Sample rate (Hz).
    pub rate: u32,
    /// 0 = 16 bit.
    pub bit_width: u32,
    /// 0 = I2S master.
    pub intf: u32,
    /// 0 = mono.
    pub sound: u32,
    /// Frames buffered.
    pub frames: u32,
    /// Samples per frame.
    pub samples_per_frame: u32,
    /// Codec channels.
    pub codec_chns: u32,
    /// Channels.
    pub chns: u32,
    /// I2S settings (all 0 on the camera).
    pub i2s: [u32; 3],
}

// ---- RGN (on-screen display regions) -----------------------------------------------------
// After divinus `i6_rgn.h`.

/// Module ids in a region's target (`MI_RGN_ChnPort_t`). Infinity6 MI_RGN numbers its own
/// targets instead of using [`module`]: divinus `i6_hal.c` attaches with `.module = 0` for
/// the VPE, and mi_rgn's capability dump lists VPE, DIVP and LDC in that order. With
/// [`module::VPE`] (7) every attach failed with 0xa0032003 and the kernel logged
/// "_mi_rgn_drv_window_create … Get ch port List fail" (CAMERA-ISSUES R10). The newer
/// Infinity6C/M6 headers use the [`module`] ids here, which is why they look alike.
pub mod rgn_mod {
    /// VPE output port.
    pub const VPE: u32 = 0;
    /// DIVP channel (port 0 only).
    pub const DIVP: u32 = 1;
    /// LDC channel (port 0 only).
    pub const LDC: u32 = 2;
}

/// Region pixel formats (`MI_RGN_PixelFormat_e`).
pub mod rgn_pixfmt {
    /// 16 bit, 1 bit alpha.
    pub const ARGB1555: u32 = 0;
    /// 16 bit, 4 bit alpha: what recorderd draws.
    pub const ARGB4444: u32 = 1;
    /// 4 bit palette index, two pixels a byte (stock cardv's stamps).
    pub const I4: u32 = 3;
    /// 8 bit palette index.
    pub const I8: u32 = 4;
}

/// Width and height of a region (32-bit fields, unlike [`Size`]).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RgnSize {
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

/// A region (`MI_RGN_Create`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RgnAttr {
    /// 0 = OSD, 1 = cover.
    pub kind: u32,
    /// [`rgn_pixfmt`].
    pub pixfmt: u32,
    /// Canvas size.
    pub size: RgnSize,
}

/// A bitmap handed to `MI_RGN_SetBitMap` (copied by the driver).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RgnBitmap {
    /// [`rgn_pixfmt`].
    pub pixfmt: u32,
    /// Size.
    pub size: RgnSize,
    /// Pixels.
    pub data: *const c_void,
}

/// Luma inversion of an OSD (unused, zero).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RgnInvert {
    /// On.
    pub on: i32,
    /// Invert below the threshold instead of above.
    pub below: i32,
    /// Luma threshold.
    pub threshold: u32,
    /// Block width.
    pub div_w: u16,
    /// Block height.
    pub div_h: u16,
}

/// How a region shows on one channel (`MI_RGN_AttachToChn`, OSD variant of the union; the
/// cover variant is smaller).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RgnChnAttr {
    /// Shown.
    pub show: i32,
    /// Top-left x.
    pub x: u32,
    /// Top-left y.
    pub y: u32,
    /// Layer (higher on top).
    pub layer: u32,
    /// Use `alpha` for the whole region instead of the pixels' own alpha.
    pub const_alpha: i32,
    /// Background / foreground alpha (ARGB1555), or the constant alpha.
    pub alpha: [u8; 2],
    /// Padding.
    pub pad: [u8; 2],
    /// Inversion.
    pub invert: RgnInvert,
}

/// One palette entry (`MI_RGN_Init`; used by the indexed formats only).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RgnColor {
    /// Alpha.
    pub a: u8,
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

/// The palette `MI_RGN_Init` takes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RgnPalette(pub [RgnColor; 256]);

#[cfg(target_pointer_width = "32")]
const _: () = {
    use std::mem::size_of;
    assert!(size_of::<ChnPort>() == 16);
    assert!(size_of::<SnrRes>() == 52);
    assert!(size_of::<SnrPad>() == 52);
    assert!(size_of::<SnrPlane>() == 72);
    assert!(size_of::<VifDev>() == 52);
    assert!(size_of::<VifPadMux>() == 8);
    assert!(size_of::<VifPort>() == 32);
    assert!(size_of::<VpeChn>() == 108);
    assert!(size_of::<VpeParam>() == 28);
    assert!(size_of::<DivpChn>() == 32);
    assert!(size_of::<DivpPort>() == 16);
    assert!(size_of::<VpePort>() == 16);
    assert!(size_of::<VencH26x>() == 36);
    assert!(size_of::<VencAttr>() == 40);
    assert!(size_of::<VencRc>() == 36);
    assert!(size_of::<VencChn>() == 76);
    assert!(size_of::<VencPack>() == 168);
    assert!(size_of::<VencStream>() == 64);
    assert!(size_of::<VencStat>() == 40);
    assert!(size_of::<VencJpegParam>() == 136);
    assert!(size_of::<IspExpoLimit>() == 32);
    assert!(size_of::<AiAttr>() == 44);
    assert!(size_of::<RgnAttr>() == 16);
    assert!(size_of::<RgnBitmap>() == 16);
    assert!(size_of::<RgnChnAttr>() == 40);
    assert!(size_of::<RgnPalette>() == 1024);
};
