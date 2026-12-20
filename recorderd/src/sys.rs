//! Operating-system helpers: atomic writes, directory sync, I/O priority, free space, resource
//! usage. The only `unsafe` of the crate is here (libc calls).

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;

/// Syncs a directory, so that a created, renamed or removed entry survives a power cut. Errors
/// are ignored (some file systems refuse to fsync a directory).
pub fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Writes `bytes` to `path` atomically: temp file, sync, rename, sync of the directory.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    ));
    let res = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res?;
    sync_dir(dir);
    Ok(())
}

/// I/O priority classes used by DTT OS (PLAN §7: "recording always wins").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoPriority {
    /// Clip writer: real-time class, level 4 (needs `CAP_SYS_ADMIN`; falls back to
    /// best-effort 0).
    Recording,
    /// Hasher, recovery: best-effort, level 7.
    BestEffortLow,
    /// camweb downloads (API.md §8.4): idle class. Listed for completeness.
    Idle,
}

/// Sets the calling thread's I/O priority (Linux `ioprio_set`; a no-op elsewhere). Returns
/// whether the kernel accepted it. The CFQ/BFQ scheduler honours classes; with `noop` or
/// `deadline` on the SD card they are ignored (Phase 0 must read
/// `/sys/block/mmcblk0/queue/scheduler`).
pub fn set_io_priority(p: IoPriority) -> bool {
    #[cfg(target_os = "linux")]
    {
        const IOPRIO_WHO_PROCESS: libc::c_int = 1;
        const CLASS_SHIFT: libc::c_int = 13;
        let value = |class: libc::c_int, level: libc::c_int| (class << CLASS_SHIFT) | level;
        let set = |v: libc::c_int| {
            // SAFETY: ioprio_set(which, who, ioprio) takes three integers; who = 0 is the
            // calling thread.
            unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, v) == 0 }
        };
        match p {
            IoPriority::Recording => set(value(1, 4)) || set(value(2, 0)),
            IoPriority::BestEffortLow => set(value(2, 7)),
            IoPriority::Idle => set(value(3, 0)),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = p;
        false
    }
}

/// Starts writing `len` bytes of `file` at `offset` to the card without waiting
/// (`sync_file_range(SYNC_FILE_RANGE_WRITE)`; a no-op off Linux). Clip fragments go out as
/// they are written, so the periodic `sync_data` finds little left and blocks briefly (sw1:
/// about 600 ms per sync of 2 s of 4K, iowait 39 %).
pub fn start_writeback(file: &std::fs::File, offset: u64, len: u64) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: a valid descriptor and a range inside the file; the call only queues I/O.
        unsafe {
            libc::sync_file_range(
                file.as_raw_fd(),
                offset as libc::off64_t,
                len as libc::off64_t,
                libc::SYNC_FILE_RANGE_WRITE,
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (file, offset, len);
}

/// Drops `len` bytes of `file` at `offset` from the page cache once they are on the card
/// (`posix_fadvise(POSIX_FADV_DONTNEED)`; a no-op off Linux): clips are never read back while
/// recording, and their pages crowded out free memory (sw1: 4 MB free, 78 MB cache).
pub fn drop_cached(file: &std::fs::File, offset: u64, len: u64) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: a valid descriptor; advice only.
        unsafe {
            libc::posix_fadvise(
                file.as_raw_fd(),
                offset as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_DONTNEED,
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (file, offset, len);
}

/// Total and free bytes of the file system holding `path` (statvfs).
pub fn statvfs(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a valid out-pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let frsize = st.f_frsize as u64;
    Ok((st.f_blocks as u64 * frsize, st.f_bavail as u64 * frsize))
}

/// CPU time (user + system) and peak RSS of this process.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    /// User CPU seconds.
    pub user_s: f64,
    /// System CPU seconds.
    pub sys_s: f64,
    /// Peak resident set (bytes).
    pub max_rss_bytes: u64,
}

/// Reads `getrusage(RUSAGE_SELF)`.
pub fn usage() -> Usage {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: valid out-pointer.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    // ru_maxrss is bytes on macOS and kilobytes on Linux.
    let rss = if cfg!(target_os = "macos") {
        ru.ru_maxrss as u64
    } else {
        ru.ru_maxrss as u64 * 1024
    };
    Usage {
        user_s: tv(ru.ru_utime),
        sys_s: tv(ru.ru_stime),
        max_rss_bytes: rss,
    }
}

/// System uptime as `/proc/uptime` gives it (`"5.72"` seconds since the kernel started), for
/// the boot-time stamps in the log (README "Boot to recording"); `"?"` where there is none.
pub fn uptime() -> String {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next().map(str::to_owned))
        .unwrap_or_else(|| "?".into())
}

/// Set by SIGTERM or SIGINT once [`install_stop_signals`] ran.
pub static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_stop_signal(_sig: libc::c_int) {
    // Only an atomic store: async-signal-safe.
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Makes SIGTERM (supervisor stop) and SIGINT set [`STOP`] instead of killing the process,
/// so the camera run can close its files and tear the MI pipelines down.
pub fn install_stop_signals() {
    let handler: extern "C" fn(libc::c_int) = on_stop_signal;
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: installs a handler that only stores to an atomic.
        unsafe {
            libc::signal(sig, handler as libc::sighandler_t);
        }
    }
}
