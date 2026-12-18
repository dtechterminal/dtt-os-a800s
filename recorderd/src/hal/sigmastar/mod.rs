//! SigmaStar MI backend (feature `sigmastar`): a stub until the SDK headers are available.
//!
//! What the real backend needs is in recorderd/README.md, "SigmaStar integration". In short,
//! on the Infinity6E (SSC8629G) it opens the vendor's `libmi_*.so` at run time and drives:
//!
//! | HAL | MI modules (library) |
//! |---|---|
//! | init, binding, buffers, PTS base | SYS (`libmi_sys.so`): `MI_SYS_Init`, `MI_SYS_BindChnPort2`, `MI_SYS_InitPtsBase`/`MI_SYS_SyncPts`, `MI_SYS_SetChnOutputPortDepth` |
//! | sensor modes | SNR (`libmi_sensor.so`): `MI_SNR_SetRes`, `MI_SNR_SetFps`, `MI_SNR_Enable`; TP9950 through `MI_SNR_GetAnadecSrcAttr` |
//! | capture | VIF (`libmi_vif.so`): `MI_VIF_SetDevAttr`, `MI_VIF_EnableDev`, `MI_VIF_SetChnPortAttr`, `MI_VIF_EnableChnPort` |
//! | ISP and IQ | ISP (`libmi_isp.so`, `libispalgo.so`, `libcus3a.so`): `MI_ISP_API_CmdLoadBinFile`, AE/AWB |
//! | scaling (the "SCL" of newer families) | VPE (`libmi_vpe.so`), DIVP (`libmi_divp.so`) for extra outputs |
//! | H.265 and JPEG | VENC (`libmi_venc.so`): `MI_VENC_CreateChn`, `MI_VENC_GetFd` + `select`, `MI_VENC_GetStream`/`ReleaseStream`, `MI_VENC_RequestIdr`, `MI_VENC_SetRcParam`, `MI_VENC_SetJpegParam` (JPEG is a VENC channel type; there is no separate JPE library on this family) |
//! | microphone | AI (`libmi_ai.so`): `MI_AI_SetPubAttr`, `MI_AI_Enable`, `MI_AI_EnableChn`, `MI_AI_GetFrame`/`ReleaseFrame`, `MI_AI_EnableVqe` |
//!
//! Every constructor here returns [`NoSdk`] so that a build with the feature cannot be
//! mistaken for a working camera backend.

use std::io;

use dtt_core::media::Camera;

use crate::hal::{
    AccessUnit, AudioConfig, AudioFrame, AudioSource, EncoderControl, JpegEncoder, JpegSize,
    StreamId, StreamInfo, VideoSource,
};

/// The error every stub returns.
#[derive(Debug, Clone, Copy)]
pub struct NoSdk;

impl From<NoSdk> for io::Error {
    fn from(_: NoSdk) -> Self {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "SigmaStar MI backend not built: the SDK headers are not available (recorderd/README.md)",
        )
    }
}

/// One VENC channel (H.265), once implemented: `MI_VENC_GetFd` + `select`, then
/// `MI_VENC_Query` / `MI_VENC_GetStream` / `MI_VENC_ReleaseStream`, packs concatenated into an
/// Annex-B access unit with the pack's PTS.
pub struct VencSource {
    _info: StreamInfo,
}

impl VencSource {
    /// Would create the VIF→VPE→VENC path of `stream`.
    pub fn open(_stream: StreamId) -> io::Result<Self> {
        Err(NoSdk.into())
    }
}

impl VideoSource for VencSource {
    fn info(&self) -> StreamInfo {
        self._info.clone()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        Err(NoSdk.into())
    }
}

/// The microphone through MI_AI.
pub struct AiSource;

impl AudioSource for AiSource {
    fn config(&self) -> AudioConfig {
        AudioConfig {
            codec: crate::hal::AudioCodec::PcmS16le,
            sample_rate: 16_000,
            channels: 1,
        }
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        Err(NoSdk.into())
    }
}

/// JPEG through a VENC channel in JPEG mode.
pub struct VencJpeg;

impl JpegEncoder for VencJpeg {
    fn encode(&mut self, _camera: Camera, _size: JpegSize) -> io::Result<Vec<u8>> {
        Err(NoSdk.into())
    }
}

/// Rate control and channel restart through MI_VENC / MI_VIF.
pub struct VencControl;

impl EncoderControl for VencControl {
    fn set_rate(&mut self, _stream: StreamId, _max_bitrate_bps: u32, _fps: u32) -> io::Result<()> {
        Err(NoSdk.into())
    }

    fn restart(&mut self, _stream: StreamId) -> io::Result<()> {
        Err(NoSdk.into())
    }
}
