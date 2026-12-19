//! `mitrace`: an `LD_PRELOAD` library for the lab (docs/CAMERA-ISSUES.md R7, R9, R10;
//! docs/RECORDERD-VALIDATION.md G2, G3) that logs every SigmaStar MI set-up call of the sensor,
//! VIF, VPE, DIVP, SYS, audio-in (AI), region (RGN), audio-out (AO) and screen (DISP, VDISP,
//! PANEL) modules that `cardv` (or `recorderd`) makes, with its arguments and the bytes behind
//! them, so the two bring-ups can be compared line by line. Nothing vendor-made is in here: the
//! hooks forward to the camera's own libraries.
//!
//! - **Forwarding.** Each hook takes six raw 32-bit words and passes them on unchanged. On ARM
//!   EABI the first four words travel in r0–r3 and the rest on the stack, so forwarding the same
//!   six words keeps any signature of up to six words intact, 64-bit arguments included (none of
//!   the hooked calls has more). The real function is found with `dlsym(RTLD_NEXT)` (cardv
//!   links the libraries) or, for libraries opened at run time (recorderd), in the loaded copy
//!   at `/customer/.vendor/lib` (`RTLD_NOLOAD`).
//! - **Logging.** Only in a process named `cardv` or `recorderd` (or with `MITRACE=1`); in any
//!   other process the hooks only forward. One line per call: monotonic time in ms, thread id,
//!   name, the six words and the result. Every word that points at readable memory gets 96
//!   bytes dumped before the call (`in`) and again after it when they changed (`out`). Memory is
//!   read with `process_vm_readv` on the own process, so a word that only looks like a pointer
//!   gives an error, never a crash (`/proc/self/mem` where the kernel has no
//!   `process_vm_readv`). After 200 calls a function is no longer logged in full (per-frame
//!   calls such as `MI_AI_GetFrame` cannot flood the log); from then on one summary line at call
//!   256, 512, 1024, … gives the count and the latest result, so a call that starts failing late
//!   still shows.
//! - **Where.** `$MITRACE_LOG`, else `/run/dtt-sdlog/dtt-lab/mitrace-<name>-<pid>.log` (the card,
//!   mounted early by dtt-sdlog in lab images, so the log survives a reset), else `/tmp`.
//!
//! Lab images built with `DTT_LAB_MI_TRACE=1` preload it into cardv from boot
//! (os/README.md "Debug image: lab access"). Never panics: a panic would abort cardv.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

/// Bytes dumped behind a pointer-like word.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const DUMP: usize = 96;
/// Calls logged per function.
const MAX_CALLS: u32 = 200;
/// Where the camera's libraries are.
const LIB_DIR: &str = "/customer/.vendor/lib";

type Raw = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize) -> i32;

/// One hooked function.
pub struct Hook {
    /// Name with a trailing NUL.
    name: &'static str,
    /// Library that exports it.
    lib: &'static str,
    real: AtomicPtr<c_void>,
    calls: AtomicU32,
}

impl Hook {
    const fn new(name: &'static str, lib: &'static str) -> Self {
        Self {
            name,
            lib,
            real: AtomicPtr::new(std::ptr::null_mut()),
            calls: AtomicU32::new(0),
        }
    }

    fn label(&self) -> &str {
        self.name.trim_end_matches('\0')
    }

    /// The real function, looked up once.
    fn real(&self) -> Option<Raw> {
        let mut p = self.real.load(Ordering::Acquire);
        if p.is_null() {
            // SAFETY: `name` is NUL-terminated; dlsym and dlopen are thread-safe.
            p = unsafe { libc::dlsym(libc::RTLD_NEXT, self.name.as_ptr().cast()) };
            if p.is_null() {
                let path = format!("{LIB_DIR}/{}\0", self.lib);
                // SAFETY: as above; RTLD_NOLOAD only returns an already-loaded library.
                unsafe {
                    let h = libc::dlopen(path.as_ptr().cast(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
                    if !h.is_null() {
                        p = libc::dlsym(h, self.name.as_ptr().cast());
                    }
                }
            }
            if p.is_null() {
                return None;
            }
            self.real.store(p, Ordering::Release);
        }
        // SAFETY: `p` is the exported MI function of this name; it is called with the same six
        // words the caller passed (module documentation, "Forwarding").
        Some(unsafe { std::mem::transmute::<*mut c_void, Raw>(p) })
    }
}

/// The open log, if this process is traced.
fn log() -> Option<&'static Mutex<std::fs::File>> {
    static LOG: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    LOG.get_or_init(open_log).as_ref()
}

fn open_log() -> Option<Mutex<std::fs::File>> {
    let comm = std::fs::read_to_string("/proc/self/comm").unwrap_or_default();
    let comm = comm.trim();
    let forced = std::env::var("MITRACE").is_ok_and(|v| v == "1");
    if !forced && comm != "cardv" && comm != "recorderd" {
        return None;
    }
    let name = format!("mitrace-{comm}-{}.log", std::process::id());
    let path = std::env::var("MITRACE_LOG").unwrap_or_else(|_| {
        if std::path::Path::new("/run/dtt-sdlog/dtt-lab").is_dir() {
            format!("/run/dtt-sdlog/dtt-lab/{name}")
        } else {
            format!("/tmp/{name}")
        }
    });
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    Some(Mutex::new(f))
}

/// Up to [`DUMP`] bytes at `addr` if it is readable memory of this process (Linux only; the
/// library is only used on the camera).
#[cfg(not(target_os = "linux"))]
fn peek(_addr: usize) -> Option<Vec<u8>> {
    None
}

/// Up to [`DUMP`] bytes at `addr` if it is readable memory of this process.
#[cfg(target_os = "linux")]
fn peek(addr: usize) -> Option<Vec<u8>> {
    if addr < 0x1_0000 {
        return None;
    }
    let mut buf = vec![0u8; DUMP];
    let local = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: DUMP,
    };
    let remote = libc::iovec {
        iov_base: addr as *mut c_void,
        iov_len: DUMP,
    };
    // SAFETY: reads this process's own memory into `buf`; an unmapped address is an error.
    let mut n = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
    if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS) {
        // The camera's kernel has no CONFIG_CROSS_MEMORY_ATTACH: read /proc/self/mem instead.
        n = read_self_mem(addr, &mut buf);
    }
    (n > 0).then(|| {
        buf.truncate(n as usize);
        buf
    })
}

/// pread64 of `/proc/self/mem` at `addr` (64-bit offset: stack addresses are above 2 GiB).
#[cfg(target_os = "linux")]
fn read_self_mem(addr: usize, buf: &mut [u8]) -> isize {
    use std::os::fd::AsRawFd;
    static MEM: OnceLock<Option<std::fs::File>> = OnceLock::new();
    let Some(f) = MEM.get_or_init(|| std::fs::File::open("/proc/self/mem").ok()) else {
        return -1;
    };
    // SAFETY: reads into `buf`, at most its length; an unmapped address is an error.
    unsafe {
        libc::pread64(
            f.as_raw_fd(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            addr as i64,
        )
    }
}

fn words(b: &[u8]) -> String {
    let mut s = String::new();
    for w in b.chunks(4) {
        let mut v = [0u8; 4];
        v[..w.len()].copy_from_slice(w);
        let _ = write!(s, " {:08x}", u32::from_le_bytes(v));
    }
    s
}

fn now_ms() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    (t.tv_sec as u64) * 1000 + (t.tv_nsec as u64) / 1_000_000
}

/// Forwards one call and logs it.
fn call(h: &'static Hook, a: [usize; 6]) -> i32 {
    let Some(real) = h.real() else {
        if let Some(l) = log()
            && let Ok(mut f) = l.lock()
        {
            let _ = writeln!(f, "{} {}: real function not found", now_ms(), h.label());
        }
        return -1;
    };
    let n = h.calls.fetch_add(1, Ordering::Relaxed);
    let traced = if n < MAX_CALLS { log() } else { None };
    let summary = if summary_due(n) { log() } else { None };
    let before: Vec<Option<Vec<u8>>> = match traced {
        Some(_) => a.iter().map(|&w| peek(w)).collect(),
        None => Vec::new(),
    };
    let t = now_ms();
    // SAFETY: the caller's own six words, to the function it meant to call.
    let r = unsafe { real(a[0], a[1], a[2], a[3], a[4], a[5]) };
    if let Some(l) = traced {
        #[cfg(target_os = "linux")]
        // SAFETY: plain syscall.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) };
        #[cfg(not(target_os = "linux"))]
        let tid = std::process::id();
        let mut s = format!(
            "{t} {tid} {}({:#x}, {:#x}, {:#x}, {:#x}, {:#x}, {:#x}) = {:#x}\n",
            h.label(),
            a[0],
            a[1],
            a[2],
            a[3],
            a[4],
            a[5],
            r as u32
        );
        for (i, b) in before.iter().enumerate() {
            let Some(b) = b else { continue };
            let _ = writeln!(s, "  a{i} in :{}", words(b));
            if let Some(after) = peek(a[i])
                && &after != b
            {
                let _ = writeln!(s, "  a{i} out:{}", words(&after));
            }
        }
        if n + 1 == MAX_CALLS {
            let _ = writeln!(s, "  ({} calls: no longer logged)", MAX_CALLS);
        }
        if let Ok(mut f) = l.lock() {
            let _ = f.write_all(s.as_bytes());
        }
    }
    if let Some(l) = summary
        && let Ok(mut f) = l.lock()
    {
        let _ = writeln!(
            f,
            "{t} {}: {} calls, latest = {:#x}",
            h.label(),
            n + 1,
            r as u32
        );
    }
    r
}

/// After the first [`MAX_CALLS`] calls, a summary line at the call counts that are powers of two.
fn summary_due(n: u32) -> bool {
    n >= MAX_CALLS && (n + 1).is_power_of_two()
}

macro_rules! hooks {
    ($($lib:literal => [$($name:ident),* $(,)?]),* $(,)?) => {
        $($(
            #[doc = concat!("Traced `", stringify!($name), "`.")]
            ///
            /// # Safety
            /// Called by C code with the real function's arguments; forwards them unchanged.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn $name(
                a0: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize,
            ) -> i32 {
                static H: Hook = Hook::new(concat!(stringify!($name), "\0"), $lib);
                call(&H, [a0, a1, a2, a3, a4, a5])
            }
        )*)*
    };
}

// cardv's imports of these modules (its dynamic relocations), without the per-frame and memory
// calls (output buffers, cache, mmap, MMA, PTS, UUID).
hooks! {
    "libmi_sys.so" => [
        MI_SYS_Init, MI_SYS_Exit, MI_SYS_GetVersion, MI_SYS_BindChnPort2,
        MI_SYS_UnBindChnPort, MI_SYS_SetChnOutputPortDepth,
    ],
    "libmi_sensor.so" => [
        MI_SNR_Enable, MI_SNR_Disable, MI_SNR_GetAnadecSrcAttr, MI_SNR_GetFps, MI_SNR_GetPadInfo,
        MI_SNR_GetPlaneInfo, MI_SNR_GetRes, MI_SNR_QueryResCount, MI_SNR_SetFps, MI_SNR_SetOrien,
        MI_SNR_SetPlaneMode, MI_SNR_SetRes,
    ],
    "libmi_vif.so" => [
        MI_VIF_SetDev2SnrPadMux, MI_VIF_SetDevAttr, MI_VIF_EnableDev, MI_VIF_DisableDev,
        MI_VIF_SetChnPortAttr, MI_VIF_EnableChnPort, MI_VIF_DisableChnPort,
    ],
    "libmi_vpe.so" => [
        MI_VPE_CreateChannel, MI_VPE_DestroyChannel, MI_VPE_StartChannel, MI_VPE_StopChannel,
        MI_VPE_SetChannelParam, MI_VPE_GetChannelParam, MI_VPE_SetChannelCrop,
        MI_VPE_SetPortMode, MI_VPE_GetPortMode, MI_VPE_EnablePort, MI_VPE_DisablePort,
        MI_VPE_SkipFrame, MI_VPE_LDCBegViewConfig, MI_VPE_LDCEndViewConfig,
        MI_VPE_LDCSetViewConfig,
    ],
    // Audio in (R9): everything cardv imports, plus the per-frame pair (summarised after 200).
    "libmi_ai.so" => [
        MI_AI_InitDev, MI_AI_DeInitDev, MI_AI_SetPubAttr, MI_AI_GetPubAttr, MI_AI_ClrPubAttr,
        MI_AI_Enable, MI_AI_Disable, MI_AI_EnableChn, MI_AI_DisableChn, MI_AI_SetChnParam,
        MI_AI_GetChnParam, MI_AI_EnableReSmp, MI_AI_DisableReSmp, MI_AI_SetVqeAttr,
        MI_AI_GetVqeAttr, MI_AI_EnableVqe, MI_AI_DisableVqe, MI_AI_SetVqeVolume,
        MI_AI_GetVqeVolume, MI_AI_SetMute, MI_AI_GetFrame, MI_AI_ReleaseFrame,
    ],
    // Regions (R10): cardv's imports plus recorderd's MI_RGN_SetBitMap and MI_RGN_GetAttr.
    "libmi_rgn.so" => [
        MI_RGN_Init, MI_RGN_DeInit, MI_RGN_Create, MI_RGN_Destroy, MI_RGN_GetAttr,
        MI_RGN_AttachToChn, MI_RGN_DetachFromChn, MI_RGN_SetDisplayAttr, MI_RGN_GetDisplayAttr,
        MI_RGN_SetBitMap, MI_RGN_GetCanvasInfo, MI_RGN_UpdateCanvas,
    ],
    "libmi_divp.so" => [
        MI_DIVP_CreateChn, MI_DIVP_DestroyChn, MI_DIVP_StartChn, MI_DIVP_StopChn,
        MI_DIVP_SetChnAttr, MI_DIVP_GetChnAttr, MI_DIVP_SetOutputPortAttr,
        MI_DIVP_GetOutputPortAttr,
    ],
    // Sounds (G3): cardv's MI_AO imports; MI_AO_SendFrame is per clip chunk (summarised).
    "libmi_ao.so" => [
        MI_AO_InitDev, MI_AO_DeInitDev, MI_AO_SetPubAttr, MI_AO_GetPubAttr, MI_AO_Enable,
        MI_AO_Disable, MI_AO_EnableChn, MI_AO_DisableChn, MI_AO_PauseChn, MI_AO_ResumeChn,
        MI_AO_ClearChnBuf, MI_AO_QueryChnStat, MI_AO_SendFrame, MI_AO_SetVolume,
        MI_AO_GetVolume, MI_AO_SetMute, MI_AO_EnableReSmp, MI_AO_DisableReSmp, MI_AO_SetVqeAttr,
        MI_AO_EnableVqe, MI_AO_DisableVqe, MI_AO_SetAdecAttr, MI_AO_EnableAdec,
        MI_AO_DisableAdec,
    ],
    // Screen picture (G2): cardv's MI_DISP, MI_VDISP and MI_PANEL imports, plus the device and
    // layer set-up calls in case they are made from another library or process.
    "libmi_disp.so" => [
        MI_DISP_InitDev, MI_DISP_DeInitDev, MI_DISP_SetPubAttr, MI_DISP_GetPubAttr,
        MI_DISP_Enable, MI_DISP_Disable, MI_DISP_SetVideoLayerAttr, MI_DISP_GetVideoLayerAttr,
        MI_DISP_BindVideoLayer, MI_DISP_UnBindVideoLayer, MI_DISP_EnableVideoLayer,
        MI_DISP_DisableVideoLayer, MI_DISP_SetInputPortAttr, MI_DISP_GetInputPortAttr,
        MI_DISP_EnableInputPort, MI_DISP_DisableInputPort, MI_DISP_SetInputPortSyncMode,
        MI_DISP_SetVideoLayerRotateMode,
    ],
    "libmi_vdisp.so" => [
        MI_VDISP_Init, MI_VDISP_Exit, MI_VDISP_OpenDevice, MI_VDISP_CloseDevice,
        MI_VDISP_SetOutputPortAttr, MI_VDISP_SetInputChannelAttr, MI_VDISP_EnableInputChannel,
        MI_VDISP_DisableInputChannel, MI_VDISP_StartDev, MI_VDISP_StopDev,
    ],
    "libmi_panel.so" => [
        MI_PANEL_Init, MI_PANEL_DeInit, MI_PANEL_SetBackLight, MI_PANEL_SetBackLightLevel,
        MI_PANEL_SetPowerOn,
    ],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_little_endian_and_padded() {
        assert_eq!(words(&[1, 0, 0, 0, 0x38, 0x04]), " 00000001 00000438");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn peek_reads_own_memory_and_refuses_small_values() {
        let v = [7u8; 128];
        let b = peek(v.as_ptr() as usize).unwrap();
        assert_eq!(b.len(), DUMP);
        assert!(b.iter().all(|&x| x == 7));
        assert!(peek(0x438).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn self_mem_fallback_reads_own_memory() {
        let v = [9u8; 128];
        let mut b = vec![0u8; DUMP];
        assert_eq!(read_self_mem(v.as_ptr() as usize, &mut b), DUMP as isize);
        assert!(b.iter().all(|&x| x == 9));
    }

    #[test]
    fn summaries_after_the_cap_at_powers_of_two() {
        let due: Vec<u32> = (0..5000)
            .filter(|&n| summary_due(n))
            .map(|n| n + 1)
            .collect();
        assert_eq!(due, [256, 512, 1024, 2048, 4096]);
    }

    unsafe extern "C" fn fake(a: usize, b: usize, c: usize, d: usize, e: usize, f: usize) -> i32 {
        (a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f) as i32
    }

    #[test]
    fn calls_forward_all_six_words_and_the_result() {
        static H: Hook = Hook::new("fake\0", "none.so");
        H.real.store(fake as *mut c_void, Ordering::Release);
        assert_eq!(call(&H, [1, 2, 3, 4, 5, 6]), 1 + 4 + 9 + 16 + 25 + 36);
        assert_eq!(H.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn ai_and_rgn_hooks_are_exported() {
        // The symbols cardv imports from libmi_ai and libmi_rgn resolve to the hooks.
        let ai: unsafe extern "C" fn(usize, usize, usize, usize, usize, usize) -> i32 =
            MI_AI_GetFrame;
        let rgn: unsafe extern "C" fn(usize, usize, usize, usize, usize, usize) -> i32 =
            MI_RGN_AttachToChn;
        assert_ne!(ai as usize, rgn as usize);
    }

    #[test]
    fn ao_and_disp_hooks_are_exported() {
        // The screen and sound calls cardv imports resolve to the hooks too.
        let hooks: [unsafe extern "C" fn(usize, usize, usize, usize, usize, usize) -> i32; 4] = [
            MI_AO_SendFrame,
            MI_DISP_BindVideoLayer,
            MI_VDISP_StartDev,
            MI_PANEL_Init,
        ];
        let mut addrs: Vec<usize> = hooks.iter().map(|&h| h as usize).collect();
        addrs.sort_unstable();
        addrs.dedup();
        assert_eq!(addrs.len(), 4);
    }

    #[test]
    fn hooks_are_silent_outside_cardv_and_recorderd() {
        // The test binary is neither, and MITRACE is unset.
        if std::env::var_os("MITRACE").is_none() {
            assert!(log().is_none());
        }
    }
}
