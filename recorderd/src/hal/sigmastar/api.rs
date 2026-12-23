//! The MI functions recorderd calls, resolved once from the camera's libraries.
//!
//! Signatures follow OpenIPC divinus (MIT, see `types.rs`) where it declares the function, and
//! the call sites visible in `cardv`'s import table otherwise; each was exercised on the camera
//! (README, "SigmaStar integration"). Every MI function returns 0 (`MI_SUCCESS`) or an error
//! code; [`check`] turns that into an `io::Error` naming the call.

#![allow(non_snake_case)]

use std::ffi::{c_char, c_void};
use std::io;
use std::sync::OnceLock;

use super::dl::Libs;
use super::types::{
    AiAttr, ChnPort, DivpChn, DivpPort, IspExpoLimit, SnrPad, SnrPlane, SnrRes, VencChn,
    VencJpegParam, VencStat, VencStream, VifDev, VifPadMux, VifPort, VpeChn, VpeParam, VpePort,
};

/// Turns an MI return code into a result.
pub fn check(call: &str, ret: i32) -> io::Result<()> {
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{call} failed: {:#010x}",
            ret as u32
        )))
    }
}

/// A group of MI functions resolved apart from [`Api`], so that a library without them only
/// costs that feature (the display, the speaker). Used as
/// `mi_group! { /// doc \n struct Name { MI_X_Fn(u32); ... } }` in the feature's module.
macro_rules! mi_group {
    ($(#[$m:meta])* struct $s:ident { $( $name:ident ( $($arg:ty),* ); )* }) => {
        $(#[$m])*
        struct $s {
            $( $name: unsafe extern "C" fn($($arg),*) -> i32, )*
        }

        impl $s {
            fn resolve(a: &$crate::hal::sigmastar::api::Api) -> std::io::Result<Self> {
                Ok(Self {
                    $(
                        // SAFETY: the exported MI function of that name, with the C
                        // signature declared here.
                        $name: unsafe {
                            std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn($($arg),*) -> i32>(
                                a.libs.need(stringify!($name))?,
                            )
                        },
                    )*
                })
            }
        }
    };
}
pub(crate) use mi_group;

macro_rules! mi_api {
    ($( $name:ident ( $($arg:ty),* ); )*) => {
        /// Function pointers into the camera's MI libraries.
        pub struct Api {
            /// The libraries (kept open).
            pub libs: Libs,
            $(
                #[doc = concat!("`", stringify!($name), "`")]
                pub $name: unsafe extern "C" fn($($arg),*) -> i32,
            )*
        }

        impl Api {
            fn resolve(libs: Libs) -> io::Result<Self> {
                Ok(Self {
                    $(
                        // SAFETY: the symbol is the exported MI function of that name; its
                        // C signature is the one declared here (checked on the camera).
                        $name: unsafe {
                            std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) -> i32>(
                                libs.need(stringify!($name))?,
                            )
                        },
                    )*
                    libs,
                })
            }
        }
    };
}

mi_api! {
    // SYS
    MI_SYS_Init();
    MI_SYS_Exit();
    MI_SYS_GetVersion(*mut c_void);
    MI_SYS_InitPtsBase(u64);
    MI_SYS_SyncPts(u64);
    MI_SYS_BindChnPort2(*const ChnPort, *const ChnPort, u32, u32, u32, u32);
    MI_SYS_UnBindChnPort(*const ChnPort, *const ChnPort);
    MI_SYS_SetChnOutputPortDepth(*const ChnPort, u32, u32);
    // SNR
    MI_SNR_SetPlaneMode(u32, u8);
    MI_SNR_GetPlaneMode(u32, *mut u8);
    MI_SNR_QueryResCount(u32, *mut u32);
    MI_SNR_GetRes(u32, u8, *mut SnrRes);
    MI_SNR_GetCurRes(u32, *mut u8, *mut SnrRes);
    MI_SNR_SetRes(u32, u8);
    MI_SNR_GetFps(u32, *mut u32);
    MI_SNR_SetFps(u32, u32);
    MI_SNR_GetOrien(u32, *mut u8, *mut u8);
    MI_SNR_SetOrien(u32, u8, u8);
    MI_SNR_GetPadInfo(u32, *mut SnrPad);
    MI_SNR_GetPlaneInfo(u32, u32, *mut SnrPlane);
    MI_SNR_GetAnadecSrcAttr(u32, u32, *mut c_void);
    MI_SNR_Enable(u32);
    MI_SNR_Disable(u32);
    // VIF
    MI_VIF_SetDev2SnrPadMux(*const VifPadMux, u8);
    MI_VIF_GetDevAttr(u32, *mut VifDev);
    MI_VIF_SetDevAttr(u32, *const VifDev);
    MI_VIF_EnableDev(u32);
    MI_VIF_DisableDev(u32);
    MI_VIF_GetChnPortAttr(u32, u32, *mut VifPort);
    MI_VIF_SetChnPortAttr(u32, u32, *const VifPort);
    MI_VIF_EnableChnPort(u32, u32);
    MI_VIF_DisableChnPort(u32, u32);
    // VPE
    MI_VPE_CreateChannel(u32, *const VpeChn);
    MI_VPE_GetChannelAttr(u32, *mut VpeChn);
    MI_VPE_DestroyChannel(u32);
    MI_VPE_GetChannelParam(u32, *mut VpeParam);
    MI_VPE_SetChannelParam(u32, *const VpeParam);
    MI_VPE_StartChannel(u32);
    MI_VPE_StopChannel(u32);
    MI_VPE_GetPortMode(u32, u32, *mut VpePort);
    MI_VPE_SetPortMode(u32, u32, *const VpePort);
    MI_VPE_EnablePort(u32, u32);
    MI_VPE_DisablePort(u32, u32);
    // DIVP
    MI_DIVP_CreateChn(u32, *const DivpChn);
    MI_DIVP_GetChnAttr(u32, *mut DivpChn);
    MI_DIVP_SetChnAttr(u32, *const DivpChn);
    MI_DIVP_DestroyChn(u32);
    MI_DIVP_GetOutputPortAttr(u32, *mut DivpPort);
    MI_DIVP_SetOutputPortAttr(u32, *const DivpPort);
    MI_DIVP_StartChn(u32);
    MI_DIVP_StopChn(u32);
    // VENC
    MI_VENC_CreateChn(u32, *const VencChn);
    MI_VENC_DestroyChn(u32);
    MI_VENC_GetChnAttr(u32, *mut VencChn);
    MI_VENC_SetChnAttr(u32, *const VencChn);
    MI_VENC_GetChnDevid(u32, *mut u32);
    MI_VENC_StartRecvPic(u32);
    MI_VENC_StopRecvPic(u32);
    MI_VENC_GetFd(u32);
    MI_VENC_CloseFd(u32);
    MI_VENC_Query(u32, *mut VencStat);
    MI_VENC_GetStream(u32, *mut VencStream, i32);
    MI_VENC_ReleaseStream(u32, *mut VencStream);
    MI_VENC_RequestIdr(u32, u8);
    MI_VENC_GetMaxStreamCnt(u32, *mut u32);
    MI_VENC_SetMaxStreamCnt(u32, u32);
    MI_VENC_GetJpegParam(u32, *mut VencJpegParam);
    MI_VENC_SetJpegParam(u32, *const VencJpegParam);
    MI_VENC_GetRcParam(u32, *mut c_void);
    // ISP (run-time image controls; channel 0 = front)
    MI_ISP_API_CmdLoadBinFile(u32, *const c_char, u32);
    MI_ISP_AE_GetExposureLimit(u32, *mut IspExpoLimit);
    MI_ISP_AE_SetExposureLimit(u32, *const IspExpoLimit);
    MI_ISP_AE_GetEVComp(u32, *mut c_void);
    MI_ISP_AE_SetEVComp(u32, *const c_void);
    MI_ISP_AE_GetFlicker(u32, *mut u32);
    MI_ISP_AE_SetFlicker(u32, *const u32);
    MI_ISP_AE_GetExpoMode(u32, *mut u32);
    MI_ISP_AWB_GetAttr(u32, *mut c_void);
    MI_ISP_AWB_SetAttr(u32, *const c_void);
    MI_ISP_IQ_GetBrightness(u32, *mut c_void);
    MI_ISP_IQ_SetBrightness(u32, *const c_void);
    MI_ISP_IQ_GetContrast(u32, *mut c_void);
    MI_ISP_IQ_SetContrast(u32, *const c_void);
    MI_ISP_IQ_GetSaturation(u32, *mut c_void);
    MI_ISP_IQ_SetSaturation(u32, *const c_void);
    MI_ISP_IQ_GetSharpness(u32, *mut c_void);
    MI_ISP_IQ_SetSharpness(u32, *const c_void);
    MI_ISP_IQ_GetLightness(u32, *mut c_void);
    MI_ISP_IQ_SetLightness(u32, *const c_void);
    MI_ISP_IQ_GetWDR(u32, *mut c_void);
    MI_ISP_IQ_GetNR3D(u32, *mut c_void);
    MI_ISP_IQ_GetColorToGray(u32, *mut c_void);
    MI_ISP_IQ_SetColorToGray(u32, *const c_void);
    // AI
    MI_AI_InitDev(*const c_void);
    MI_AI_DeInitDev();
    MI_AI_GetPubAttr(u32, *mut c_void);
    MI_AI_SetPubAttr(u32, *const AiAttr);
    MI_AI_Enable(u32);
    MI_AI_Disable(u32);
    MI_AI_SetVqeVolume(u32, u32, i32);
    MI_AI_EnableChn(u32, u32);
    MI_AI_DisableChn(u32, u32);
    MI_AI_GetFrame(u32, u32, *mut c_void, *mut c_void, i32);
    MI_AI_ReleaseFrame(u32, u32, *mut c_void, *mut c_void);
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// Opens the libraries in `lib_dir` and resolves [`Api`], once per process. Refused (and not
/// remembered) unless the subcommand allowed the MI libraries ([`super::dl::allow_mi_libraries`]).
pub fn api(lib_dir: &std::path::Path) -> io::Result<&'static Api> {
    if !super::dl::mi_libraries_allowed() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "this subcommand does not load the MI libraries (only run, mi-probe, hw-test and ab-test do)",
        ));
    }
    API.get_or_init(|| {
        Libs::open(lib_dir)
            .and_then(Api::resolve)
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(|e| io::Error::other(e.clone()))
}
