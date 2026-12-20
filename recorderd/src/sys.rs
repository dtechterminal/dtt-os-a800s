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

/// Sets the calling thread's nice value (Linux `setpriority` on the thread id; a no-op
/// elsewhere). Raising it (lower priority) needs no privilege. Returns whether it was set.
pub fn set_thread_nice(nice: i32) -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: gettid has no arguments; setpriority takes integers.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            libc::setpriority(libc::PRIO_PROCESS, tid, nice) == 0
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = nice;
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

/// The RTC the kernel reads at boot (`hctosys`, `rtc0` on the A800S: `ms_rtcpwc`).
pub const RTC: &str = "/dev/rtc0";

/// Sets the system clock to `utc_us` (UTC, docs/CONTRACTS.md "Camera clock"; needs
/// CAP_SYS_TIME) and writes the RTC, so the next boot starts from it. The RTC write is best
/// effort: its error is returned beside the clock's success.
pub fn set_system_utc(utc_us: i64, rtc: &Path) -> io::Result<Option<io::Error>> {
    let ts = libc::timespec {
        tv_sec: utc_us.div_euclid(1_000_000) as _,
        tv_nsec: (utc_us.rem_euclid(1_000_000) * 1000) as _,
    };
    // SAFETY: clock_settime with a valid timespec.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(write_rtc(utc_us.div_euclid(1_000_000), rtc).err())
}

/// Writes UTC `unix_s` to the RTC (`RTC_SET_TIME`; whole seconds, as the RTC keeps them).
pub fn write_rtc(unix_s: i64, rtc: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        // _IOW('p', 0x0a, struct rtc_time): nine ints.
        const RTC_SET_TIME: u32 = 0x4024_700a;
        let f = OpenOptions::new().write(true).open(rtc)?;
        let tm = rtc_fields(unix_s);
        // SAFETY: RTC_SET_TIME reads a struct rtc_time (nine ints) from the pointer.
        if unsafe { libc::ioctl(f.as_raw_fd(), RTC_SET_TIME as _, tm.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (unix_s, rtc);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// `struct rtc_time` for UTC `unix_s`: sec, min, hour, mday, mon (0-11), year - 1900, wday,
/// yday, isdst.
pub fn rtc_fields(unix_s: i64) -> [libc::c_int; 9] {
    let days = unix_s.div_euclid(86_400);
    let secs = unix_s.rem_euclid(86_400);
    // Civil date from days (H. Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    const CUM: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let yday = CUM[(m - 1) as usize] + d - 1 + i64::from(leap && m > 2);
    [
        (secs % 60) as _,
        (secs / 60 % 60) as _,
        (secs / 3600) as _,
        d as _,
        (m - 1) as _,
        (y - 1900) as _,
        (days + 4).rem_euclid(7) as _,
        yday as _,
        0,
    ]
}

/// CPU time of the calling thread, user and system (`CLOCK_THREAD_CPUTIME_ID`), nanoseconds.
pub fn thread_cpu_ns() -> u64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: valid out-pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// CPU time of one task (a thread of this process, or a kernel thread), as `/proc` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCpu {
    /// Thread (or process) id.
    pub tid: u32,
    /// `comm`: the thread's name (`osd`, `perf-feed`, a kernel thread's own).
    pub name: String,
    /// User plus system time, milliseconds (`stat` fields 14 and 15, kernel ticks: 10 ms on
    /// the camera). System time includes the MI ioctls the thread makes.
    pub cpu_ms: u64,
    /// Time on a CPU, nanoseconds (`schedstat`'s first field), where the kernel keeps it:
    /// finer than the ticks.
    pub run_ns: Option<u64>,
}

/// (comm, ppid, utime + stime ticks) from a `/proc/<pid>/stat` line. The name sits in
/// parentheses and may itself hold spaces and parentheses: it ends at the last `)`.
pub fn parse_stat(s: &str) -> Option<(String, u32, u64)> {
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let name = s.get(open + 1..close)?.to_owned();
    // After the name: state (field 3), ppid (4), … utime (14), stime (15).
    let f: Vec<&str> = s.get(close + 1..)?.split_whitespace().collect();
    let ppid = f.get(1)?.parse().ok()?;
    let utime: u64 = f.get(11)?.parse().ok()?;
    let stime: u64 = f.get(12)?.parse().ok()?;
    Some((name, ppid, utime + stime))
}

fn task_cpu(dir: &Path, tid: u32, ms_per_tick: u64) -> Option<(TaskCpu, u32)> {
    let (name, ppid, ticks) = parse_stat(&std::fs::read_to_string(dir.join("stat")).ok()?)?;
    let run_ns = std::fs::read_to_string(dir.join("schedstat"))
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok());
    Some((
        TaskCpu {
            tid,
            name,
            cpu_ms: ticks * ms_per_tick,
            run_ns,
        },
        ppid,
    ))
}

fn ms_per_tick() -> u64 {
    // SAFETY: plain call.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz > 0 {
        (1000 / hz as u64).max(1)
    } else {
        10
    }
}

fn tasks(dir: &Path) -> impl Iterator<Item = (u32, std::path::PathBuf)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.parse().ok()?, e.path())))
}

/// Every thread of this process (`/proc/self/task`); empty where there is no `/proc`.
pub fn threads() -> Vec<TaskCpu> {
    let t = ms_per_tick();
    tasks(Path::new("/proc/self/task"))
        .filter_map(|(tid, p)| Some(task_cpu(&p, tid, t)?.0))
        .collect()
}

/// Every kernel thread (children of `kthreadd`, pid 2): where work an ioctl hands on runs.
pub fn kernel_threads() -> Vec<TaskCpu> {
    let t = ms_per_tick();
    tasks(Path::new("/proc"))
        .filter_map(|(pid, p)| task_cpu(&p, pid, t))
        .filter(|(c, ppid)| *ppid == 2 || c.tid == 2)
        .map(|(c, _)| c)
        .collect()
}

/// CPU milliseconds each task of `now` used since `then` (matched by id; a task new since
/// counts from zero), most first; the finer `schedstat` time where both have it.
pub fn cpu_since(then: &[TaskCpu], now: &[TaskCpu]) -> Vec<(String, u32, f64)> {
    let mut v: Vec<(String, u32, f64)> = now
        .iter()
        .map(|n| {
            let t = then.iter().find(|t| t.tid == n.tid);
            let ms = match (t.and_then(|t| t.run_ns), n.run_ns) {
                (Some(a), Some(b)) => b.saturating_sub(a) as f64 / 1e6,
                (None, Some(b)) if t.is_none() => b as f64 / 1e6,
                _ => n.cpu_ms.saturating_sub(t.map_or(0, |t| t.cpu_ms)) as f64,
            };
            (n.name.clone(), n.tid, ms)
        })
        .collect();
    v.sort_by(|a, b| b.2.total_cmp(&a.2));
    v
}

/// The mount flags recorderd puts back after formatting the card ([`mount`]): the ones
/// `/proc/mounts` lists among a mount's options.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MountFlags {
    pub read_only: bool,
    pub nosuid: bool,
    pub nodev: bool,
    pub noexec: bool,
    pub sync: bool,
    pub dirsync: bool,
    pub noatime: bool,
    pub nodiratime: bool,
    pub relatime: bool,
}

/// Flushes every file system's dirty data to its device (`sync(2)`).
pub fn sync_all() {
    #[cfg(unix)]
    // SAFETY: sync takes no arguments and cannot fail.
    unsafe {
        libc::sync()
    }
}

/// Unmounts `dir` (`umount2(dir, 0)`: never lazily, so a file still open on it is `EBUSY` and
/// the device is left alone). Linux only; elsewhere `Unsupported`.
pub fn umount(dir: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let c = cstr(dir.as_os_str().as_encoded_bytes())?;
        // SAFETY: a valid NUL-terminated path and flags 0.
        if unsafe { libc::umount2(c.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "umount: Linux only",
        ))
    }
}

/// Mounts `dev` at `dir` as `fstype` with `flags` and the file system's own options `data`
/// (`mount(2)`). Linux only; elsewhere `Unsupported`.
pub fn mount(dev: &str, dir: &Path, fstype: &str, flags: MountFlags, data: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut f: libc::c_ulong = 0;
        for (on, bit) in [
            (flags.read_only, libc::MS_RDONLY),
            (flags.nosuid, libc::MS_NOSUID),
            (flags.nodev, libc::MS_NODEV),
            (flags.noexec, libc::MS_NOEXEC),
            (flags.sync, libc::MS_SYNCHRONOUS),
            (flags.dirsync, libc::MS_DIRSYNC),
            (flags.noatime, libc::MS_NOATIME),
            (flags.nodiratime, libc::MS_NODIRATIME),
            (flags.relatime, libc::MS_RELATIME),
        ] {
            if on {
                f |= bit;
            }
        }
        let (d, t, ty, o) = (
            cstr(dev.as_bytes())?,
            cstr(dir.as_os_str().as_encoded_bytes())?,
            cstr(fstype.as_bytes())?,
            cstr(data.as_bytes())?,
        );
        // SAFETY: valid NUL-terminated strings that outlive the call; `data` is a string, as
        // every file system recorderd mounts expects.
        let r = unsafe { libc::mount(d.as_ptr(), t.as_ptr(), ty.as_ptr(), f, o.as_ptr().cast()) };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dev, dir, fstype, flags, data);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "mount: Linux only",
        ))
    }
}

#[cfg(target_os = "linux")]
fn cstr(b: &[u8]) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(b)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in a path"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_names_may_hold_spaces_and_parentheses() {
        let line = "812 (perf-feed) S 1 811 811 0 -1 4194368 120 0 0 0 37 12 0 0 20 0 9 0 \
                    5021 41000000 900 4294967295";
        assert_eq!(parse_stat(line), Some(("perf-feed".into(), 1, 49)));
        let odd = "77 (a (b) c) R 2 0 0 0 -1 0 0 0 0 0 5 6 0 0";
        assert_eq!(parse_stat(odd), Some(("a (b) c".into(), 2, 11)));
        assert_eq!(parse_stat("77 (x) R 2"), None);
    }

    #[test]
    fn cpu_since_prefers_schedstat_and_counts_new_tasks_from_zero() {
        let t = |tid, name: &str, cpu_ms, run_ns| TaskCpu {
            tid,
            name: name.into(),
            cpu_ms,
            run_ns,
        };
        let then = [
            t(1, "osd", 100, Some(5_000_000)),
            t(2, "perf-feed", 40, None),
        ];
        let now = [
            t(1, "osd", 120, Some(27_500_000)),
            t(2, "perf-feed", 70, None),
            t(3, "new", 10, None),
        ];
        assert_eq!(
            cpu_since(&then, &now),
            vec![
                ("perf-feed".into(), 2, 30.0),
                ("osd".into(), 1, 22.5),
                ("new".into(), 3, 10.0)
            ]
        );
    }

    #[test]
    fn this_process_has_threads_where_there_is_proc() {
        if Path::new("/proc/self/task").exists() {
            assert!(!threads().is_empty());
        } else {
            assert!(threads().is_empty());
        }
    }
}
