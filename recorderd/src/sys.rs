//! Operating-system helpers: atomic writes, directory sync, I/O priority, free space, resource
//! usage. The only `unsafe` of the crate is here (libc calls).

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// Syncs a directory, so that a created, renamed or removed entry survives a power cut. Errors
/// are ignored (some file systems refuse to fsync a directory).
pub fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(debug_assertions)]
    trace::note(trace::FsOp::DirSynced(dir.to_owned()));
}

/// Renames `from` to `to`. On the card a rename is only safe against a power cut once
/// [`sync_renamed`] has followed it.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)?;
    #[cfg(debug_assertions)]
    trace::note(trace::FsOp::Renamed(from.to_owned(), to.to_owned()));
    Ok(())
}

/// Puts a finished rename on the card. FAT makes the new directory entry without a size or a
/// first cluster and fills them in with the file's inode, seconds later, so the file is synced
/// under its new name as well as the folders. The order depends on what a cut in between may
/// leave:
///
/// - A move to another folder: the file, its new folder, the old one. The folders first would
///   write the empty entry and take the old name away, and a cut then costs the whole clip. A
///   cut between the two folders leaves both names on the same clusters:
///   [`crate::storage::moved_to_event`] keeps the loop off those,
///   [`crate::storage::second_names`] is for a delete.
/// - A temp file to its final name in the same folder: the folder, then the file. A cut leaves
///   an empty file. The file first would leave the temp name on the finished file's clusters,
///   and [`crate::recovery::prepare`] removes every leftover temp file, which frees them.
///
/// On an error of a move the old folder is not synced. The kernel reports a write error of the
/// file's data once, here: for a file that is being written it is that file's write error.
pub fn sync_renamed(from: &Path, to: &Path) -> io::Result<()> {
    let (old, new) = (from.parent(), to.parent());
    let moved = old != new;
    if !moved && let Some(d) = new {
        sync_dir(d);
    }
    File::open(to)?.sync_all()?;
    #[cfg(debug_assertions)]
    trace::note(trace::FsOp::FileSynced(to.to_owned()));
    if moved {
        for d in [new, old].into_iter().flatten() {
            sync_dir(d);
        }
    }
    Ok(())
}

/// The renames and syncs of the calling thread in their order, for the power-cut tests: what
/// of them a FAT card holds at each step. Not in a release build.
#[cfg(debug_assertions)]
pub mod trace {
    use std::cell::RefCell;
    use std::path::PathBuf;

    /// One step.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum FsOp {
        /// A file renamed: from, to.
        Renamed(PathBuf, PathBuf),
        /// A file synced under this name.
        FileSynced(PathBuf),
        /// A folder synced.
        DirSynced(PathBuf),
        /// An Incident journal removed.
        Removed(PathBuf),
    }

    thread_local! {
        static OPS: RefCell<Option<Vec<FsOp>>> = const { RefCell::new(None) };
    }

    /// Starts keeping the calling thread's steps.
    pub fn start() {
        OPS.set(Some(Vec::new()));
    }

    /// The steps since [`start`]; keeps none from here on.
    pub fn take() -> Vec<FsOp> {
        OPS.take().unwrap_or_default()
    }

    pub(crate) fn note(op: FsOp) {
        OPS.with_borrow_mut(|o| {
            if let Some(o) = o {
                o.push(op);
            }
        });
    }
}

/// The first half of [`write_atomic`]: `bytes` in a temp file beside `path` (`.<name>.tmp`),
/// synced. Returns the temp file, for the caller to [`rename`] to `path` (and to
/// [`sync_renamed`]), or to remove.
pub fn write_temp(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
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
        #[cfg(debug_assertions)]
        trace::note(trace::FsOp::FileSynced(tmp.clone()));
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map(|()| tmp)
}

/// Writes `bytes` to `path` atomically: temp file, sync, rename, sync of the rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = write_temp(path, bytes)?;
    if let Err(e) = rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    sync_renamed(&tmp, path)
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

/// Waits until `len` bytes of `file` at `offset` have been written to the card, starting the
/// write-back of any of them that is still dirty first (`sync_file_range` with
/// `WAIT_BEFORE | WRITE | WAIT_AFTER`; nothing off Linux). It writes the data pages only: the
/// file's length and its clusters are on the card with the next `fdatasync`, so this is how
/// the card writer paces itself ([`crate::writer::Writeback::Paced`]), never what makes
/// bytes safe against a power cut.
///
/// An error is the write-back's: the card did not take pages of this file. On the camera's
/// 4.9 kernel the wait reads that error and clears it (`filemap_check_errors`), so the
/// `fdatasync` that follows would return success for data that never reached the card. The
/// caller has to treat an error here as the file's write error.
pub fn wait_writeback(file: &std::fs::File, offset: u64, len: u64) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: a valid descriptor and a range inside the file; the call writes and waits
        // for pages of that file and touches no memory of ours.
        let r = unsafe {
            libc::sync_file_range(
                file.as_raw_fd(),
                offset as libc::off64_t,
                len as libc::off64_t,
                libc::SYNC_FILE_RANGE_WAIT_BEFORE
                    | libc::SYNC_FILE_RANGE_WRITE
                    | libc::SYNC_FILE_RANGE_WAIT_AFTER,
            )
        };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, offset, len);
        Ok(())
    }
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
    statvfs_block(path).map(|(total, free, _)| (total, free))
}

/// [`statvfs`] with the file system's block size (`f_bsize`: the cluster size on FAT).
pub fn statvfs_block(path: &Path) -> io::Result<(u64, u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a valid out-pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let frsize = st.f_frsize as u64;
    Ok((
        st.f_blocks as u64 * frsize,
        st.f_bavail as u64 * frsize,
        st.f_bsize as u64,
    ))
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
    // Async-signal-safe: an atomic store, and one write(2) to the engine's bell, whose
    // `errno` the interrupted code must not see.
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
    // SAFETY: the thread's own errno, valid for as long as the thread runs.
    unsafe {
        #[cfg(target_os = "linux")]
        let errno = libc::__errno_location();
        #[cfg(not(target_os = "linux"))]
        let errno = libc::__error();
        let kept = *errno;
        crate::bell::ring_engine();
        *errno = kept;
    }
}

/// Makes SIGTERM (supervisor stop) and SIGINT set [`STOP`] instead of killing the process,
/// so the camera run can close its files and tear the MI pipelines down. An engine that
/// waits out a batch sees it at once ([`crate::bell`]).
pub fn install_stop_signals() {
    let handler: extern "C" fn(libc::c_int) = on_stop_signal;
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: installs a handler that only does what a handler may.
        unsafe {
            libc::signal(sig, handler as libc::sighandler_t);
        }
    }
}

/// The RTC the kernel reads at boot (`hctosys`, `rtc0` on the A800S: `ms_rtcpwc`).
pub const RTC: &str = "/dev/rtc0";

/// Sets the system clock to `utc_us` (UTC, docs/CONTRACTS.md "Camera clock"; needs
/// CAP_SYS_TIME) and, if the clock was far off ([`dtt_core::clock::rtc_write`]: a write costs
/// frames), the RTC, so the next boot starts from it. The RTC write is best effort: its error is
/// returned beside the clock's success.
pub fn set_system_utc(utc_us: i64, rtc: &Path) -> io::Result<Option<io::Error>> {
    let before = dtt_core::time::unix_now();
    let ts = libc::timespec {
        tv_sec: utc_us.div_euclid(1_000_000) as _,
        tv_nsec: (utc_us.rem_euclid(1_000_000) * 1000) as _,
    };
    // SAFETY: clock_settime with a valid timespec.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let utc_s = utc_us.div_euclid(1_000_000);
    if !dtt_core::clock::rtc_write(before, utc_s) {
        return Ok(None);
    }
    Ok(write_rtc(utc_s, rtc).err())
}

/// Saves the system clock in the RTC when recording has ended, where the write costs no frames.
/// A clock that was never set is not saved.
pub fn save_clock(rtc: &Path) -> io::Result<()> {
    let now = dtt_core::time::unix_now();
    if now < dtt_core::clock::VALID_AFTER_S {
        return Ok(());
    }
    write_rtc(now, rtc)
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

/// The clock id of one thread's CPU time, user and system: what `pthread_getcpuclockid` gives
/// for a thread of this process, made from its id. As the kernel's `include/linux/posix-timers.h`
/// has it (`MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_SCHED)`): the id's complement above bit 2, bit 2
/// set for a thread, 2 for the scheduler's time.
pub fn thread_clock_id(tid: u32) -> i32 {
    const CPUCLOCK_SCHED: i32 = 2;
    const CPUCLOCK_PERTHREAD_MASK: i32 = 4;
    (!(tid as i32) << 3) | CPUCLOCK_SCHED | CPUCLOCK_PERTHREAD_MASK
}

/// Time thread `tid` of this process has been on a CPU, nanoseconds, up to this moment (its
/// CPU clock, [`thread_clock_id`]). The scheduler's own count, not the ticks', and there
/// without the kernel's schedstats. `None` for a thread that has ended or belongs to another
/// process (the kernel refuses it), and off Linux.
pub fn thread_run_ns(tid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
        // SAFETY: valid out-pointer; a clock id of no thread is an error, not undefined.
        if unsafe { libc::clock_gettime(thread_clock_id(tid), &mut ts) } != 0 {
            return None;
        }
        Some(ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = tid;
        None
    }
}

/// Where a task's CPU time ([`TaskCpu::run_ns`], else [`TaskCpu::cpu_ms`]) was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuSource {
    /// The thread's CPU clock ([`thread_run_ns`]): exact.
    CpuClock,
    /// `schedstat`: exact but for the slice a running thread is in.
    Schedstat,
    /// `stat` fields 14 and 15: whoever runs at a tick is charged the whole tick (10 ms on the
    /// camera).
    Ticks,
}

impl CpuSource {
    /// `cpuclock`, `schedstat` or `ticks`.
    pub fn name(self) -> &'static str {
        match self {
            Self::CpuClock => "cpuclock",
            Self::Schedstat => "schedstat",
            Self::Ticks => "ticks",
        }
    }
}

/// CPU time of one task (a thread of this process, or a kernel thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCpu {
    /// Thread (or process) id.
    pub tid: u32,
    /// `comm`: the thread's name (`osd`, `perf-feed`, a kernel thread's own).
    pub name: String,
    /// User plus system time, milliseconds (`stat` fields 14 and 15, kernel ticks: 10 ms on
    /// the camera). System time includes the MI ioctls the thread makes.
    pub cpu_ms: u64,
    /// Time on a CPU, nanoseconds: the thread's CPU clock (threads of this process), else
    /// `schedstat`'s first field where the kernel keeps it; finer than the ticks.
    pub run_ns: Option<u64>,
    /// Which of them.
    pub source: CpuSource,
    /// Page faults that needed no I/O (`stat` field 10).
    pub minflt: u64,
    /// Page faults that read from flash or the card (`stat` field 12).
    pub majflt: u64,
}

/// What recorderd reads from one `/proc/<pid>/stat` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatLine {
    /// `comm` (field 2).
    pub name: String,
    /// Parent process (field 4); 2 for a kernel thread.
    pub ppid: u32,
    /// Minor faults (field 10).
    pub minflt: u64,
    /// Major faults (field 12).
    pub majflt: u64,
    /// User plus system time, kernel ticks (fields 14 and 15).
    pub ticks: u64,
    /// Nice value (field 19).
    pub nice: i32,
    /// Real-time priority (field 40; 0 outside the real-time classes).
    pub rt_priority: u32,
    /// Scheduling policy (field 41): 0 other, 1 FIFO, 2 round robin, 3 batch, 5 idle.
    pub policy: u32,
}

impl StatLine {
    /// The scheduling class as a word: `other`, `fifo`, `rr`, `batch`, `idle`, or the number.
    pub fn class(&self) -> String {
        match self.policy {
            0 => "other".into(),
            1 => "fifo".into(),
            2 => "rr".into(),
            3 => "batch".into(),
            5 => "idle".into(),
            n => n.to_string(),
        }
    }
}

/// A `/proc/<pid>/stat` line. The name sits in parentheses and may itself hold spaces and
/// parentheses: it ends at the last `)`. `None` if the line stops before the CPU times; the
/// scheduling fields are 0 where an older kernel has none.
pub fn parse_stat_line(s: &str) -> Option<StatLine> {
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let name = s.get(open + 1..close)?.to_owned();
    // After the name: state (field 3) is index 0, so field n is index n - 3.
    let f: Vec<&str> = s.get(close + 1..)?.split_whitespace().collect();
    let num = |field: usize| f.get(field - 3).and_then(|v| v.parse::<u64>().ok());
    let utime = num(14)?;
    let stime = num(15)?;
    Some(StatLine {
        name,
        ppid: num(4)? as u32,
        minflt: num(10)?,
        majflt: num(12)?,
        ticks: utime + stime,
        nice: f.get(19 - 3).and_then(|v| v.parse().ok()).unwrap_or(0),
        rt_priority: num(40).unwrap_or(0) as u32,
        policy: num(41).unwrap_or(0) as u32,
    })
}

/// (comm, ppid, utime + stime ticks) from a `/proc/<pid>/stat` line ([`parse_stat_line`]).
pub fn parse_stat(s: &str) -> Option<(String, u32, u64)> {
    parse_stat_line(s).map(|l| (l.name, l.ppid, l.ticks))
}

/// Reads a small `/proc` or `/sys` file with one `read`: no `fstat`, no second read for the
/// end of file (the sampler reads a file per thread every 10 s). `None` if it cannot be
/// opened or is not UTF-8; a file longer than the buffer is cut.
pub fn read_small<'a>(path: &str, buf: &'a mut [u8]) -> Option<&'a str> {
    use std::io::Read as _;
    let n = File::open(path).ok()?.read(buf).ok()?;
    std::str::from_utf8(&buf[..n]).ok()
}

/// One task from its `/proc` directory (`dir` without a trailing slash); `path` is scratch.
/// Its CPU time comes from `clock` ([`thread_run_ns`], only for threads of this process); if
/// that has none, from `schedstat`; if there is none either, the ticks are all there is.
fn task_cpu(
    dir: &str,
    tid: u32,
    ms_per_tick: u64,
    path: &mut String,
    clock: impl Fn(u32) -> Option<u64>,
) -> Option<(TaskCpu, u32)> {
    use std::fmt::Write as _;
    let mut buf = [0u8; 640];
    path.clear();
    let _ = write!(path, "{dir}/{tid}/stat");
    let st = parse_stat_line(read_small(path, &mut buf)?)?;
    let (run_ns, source) = match clock(tid) {
        Some(ns) => (Some(ns), CpuSource::CpuClock),
        None => {
            path.clear();
            let _ = write!(path, "{dir}/{tid}/schedstat");
            let ns =
                read_small(path, &mut buf).and_then(|s| s.split_whitespace().next()?.parse().ok());
            match ns {
                Some(ns) => (Some(ns), CpuSource::Schedstat),
                None => (None, CpuSource::Ticks),
            }
        }
    };
    Some((
        TaskCpu {
            tid,
            name: st.name,
            cpu_ms: st.ticks * ms_per_tick,
            run_ns,
            source,
            minflt: st.minflt,
            majflt: st.majflt,
        },
        st.ppid,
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

/// The numeric entries of a `/proc` directory: task or process ids.
pub fn task_ids(dir: &str) -> impl Iterator<Item = u32> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
}

/// Every thread of this process (`/proc/self/task`); empty where there is no `/proc`.
pub fn threads() -> Vec<TaskCpu> {
    let t = ms_per_tick();
    let mut path = String::with_capacity(48);
    task_ids("/proc/self/task")
        .filter_map(|tid| Some(task_cpu("/proc/self/task", tid, t, &mut path, thread_run_ns)?.0))
        .collect()
}

/// Every kernel thread (children of `kthreadd`, pid 2): where work an ioctl hands on runs.
pub fn kernel_threads() -> Vec<TaskCpu> {
    let t = ms_per_tick();
    let mut path = String::with_capacity(48);
    task_ids("/proc")
        .filter_map(|pid| task_cpu("/proc", pid, t, &mut path, |_| None))
        .filter(|(c, ppid)| *ppid == 2 || c.tid == 2)
        .map(|(c, _)| c)
        .collect()
}

/// The `stat` line of every kernel thread, for its scheduling class and nice value (the
/// preflight's one-off probe; nothing under `/proc/mi_modules` is opened: only numeric
/// entries of `/proc` are).
pub fn kernel_thread_stats() -> Vec<StatLine> {
    use std::fmt::Write as _;
    let mut path = String::with_capacity(32);
    let mut buf = [0u8; 640];
    task_ids("/proc")
        .filter_map(|pid| {
            path.clear();
            let _ = write!(path, "/proc/{pid}/stat");
            let st = parse_stat_line(read_small(&path, &mut buf)?)?;
            (st.ppid == 2 || pid == 2).then_some(st)
        })
        .collect()
}

/// What one task used between two samples.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskDelta {
    /// `comm`.
    pub name: String,
    /// Thread id.
    pub tid: u32,
    /// CPU milliseconds in the window: the finer [`TaskCpu::run_ns`] where both samples have it.
    pub cpu_ms: f64,
    /// Minor faults in the window.
    pub minflt: u64,
    /// Major faults in the window.
    pub majflt: u64,
}

/// What each task of `now` used since `then` (matched by id; a task new since counts from
/// zero), most CPU first.
pub fn since(then: &[TaskCpu], now: &[TaskCpu]) -> Vec<TaskDelta> {
    let mut v: Vec<TaskDelta> = now
        .iter()
        .map(|n| {
            let t = then.iter().find(|t| t.tid == n.tid);
            let cpu_ms = match (t.and_then(|t| t.run_ns), n.run_ns) {
                (Some(a), Some(b)) => b.saturating_sub(a) as f64 / 1e6,
                (None, Some(b)) if t.is_none() => b as f64 / 1e6,
                _ => n.cpu_ms.saturating_sub(t.map_or(0, |t| t.cpu_ms)) as f64,
            };
            TaskDelta {
                name: n.name.clone(),
                tid: n.tid,
                cpu_ms,
                minflt: n.minflt.saturating_sub(t.map_or(0, |t| t.minflt)),
                majflt: n.majflt.saturating_sub(t.map_or(0, |t| t.majflt)),
            }
        })
        .collect();
    v.sort_by(|a, b| b.cpu_ms.total_cmp(&a.cpu_ms));
    v
}

/// CPU milliseconds each task of `now` used since `then` ([`since`]), most first.
pub fn cpu_since(then: &[TaskCpu], now: &[TaskCpu]) -> Vec<(String, u32, f64)> {
    since(then, now)
        .into_iter()
        .map(|d| (d.name, d.tid, d.cpu_ms))
        .collect()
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
    fn stat_lines_give_faults_and_the_scheduling_class() {
        // A recorderd thread on the camera's 4.9 kernel: 52 fields.
        let line = "1290 (venc-front-main) S 1 1287 1287 0 -1 4194624 311 0 7 0 420 1380 0 0 \
                    5 -15 21 0 3100 98234368 2410 4294967295 65536 1500000 3200000000 0 0 0 0 \
                    4096 16386 0 0 0 -1 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0";
        let st = parse_stat_line(line).unwrap();
        assert_eq!(st.name, "venc-front-main");
        assert_eq!((st.ppid, st.minflt, st.majflt, st.ticks), (1, 311, 7, 1800));
        assert_eq!((st.nice, st.rt_priority, st.policy), (-15, 0, 0));
        assert_eq!(st.class(), "other");
        // A real-time kernel thread: priority field -99, rt_priority 98, policy 1 (FIFO).
        let rt = "412 (vif0_P0_MAIN) S 2 0 0 0 -1 2129984 0 0 0 0 0 9040 0 0 \
                  -99 0 1 0 900 0 0 4294967295 0 0 0 0 0 0 0 2147483647 0 0 0 0 -1 0 98 1 0 0 0";
        let st = parse_stat_line(rt).unwrap();
        assert_eq!((st.ppid, st.nice, st.rt_priority, st.policy), (2, 0, 98, 1));
        assert_eq!(st.class(), "fifo");
        // A line that stops after the CPU times still gives them; the class reads as 0.
        let short = "77 (a (b) c) R 2 0 0 0 -1 0 4 0 1 0 5 6 0 0";
        let st = parse_stat_line(short).unwrap();
        assert_eq!((st.minflt, st.majflt, st.ticks, st.policy), (4, 1, 11, 0));
    }

    #[test]
    fn since_gives_the_faults_of_the_window() {
        let t = |tid, cpu_ms, minflt, majflt| TaskCpu {
            tid,
            name: "tick".into(),
            cpu_ms,
            run_ns: None,
            source: CpuSource::Ticks,
            minflt,
            majflt,
        };
        let d = since(&[t(4, 100, 50, 2)], &[t(4, 130, 58, 3), t(9, 20, 6, 1)]);
        assert_eq!(
            (d[0].tid, d[0].cpu_ms, d[0].minflt, d[0].majflt),
            (4, 30.0, 8, 1)
        );
        assert_eq!(
            (d[1].tid, d[1].cpu_ms, d[1].minflt, d[1].majflt),
            (9, 20.0, 6, 1)
        );
    }

    #[test]
    fn small_files_are_read_in_one_go() {
        let p = std::env::temp_dir().join(format!("recorderd-small-{}", std::process::id()));
        std::fs::write(&p, b"noop [deadline] cfq\n").unwrap();
        let mut buf = [0u8; 64];
        assert_eq!(
            read_small(p.to_str().unwrap(), &mut buf),
            Some("noop [deadline] cfq\n")
        );
        let mut tiny = [0u8; 4];
        assert_eq!(read_small(p.to_str().unwrap(), &mut tiny), Some("noop"));
        assert_eq!(read_small("/no/such/file", &mut buf), None);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cpu_since_prefers_schedstat_and_counts_new_tasks_from_zero() {
        let t = |tid, name: &str, cpu_ms, run_ns: Option<u64>| TaskCpu {
            tid,
            name: name.into(),
            cpu_ms,
            run_ns,
            source: match run_ns {
                Some(_) => CpuSource::Schedstat,
                None => CpuSource::Ticks,
            },
            minflt: 0,
            majflt: 0,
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

    /// The clock id is the kernel's `MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_SCHED)`, and the
    /// kernel's own macros take the thread, the per-thread bit and the kind out of it again.
    #[test]
    fn a_thread_clock_id_is_what_the_kernel_takes_apart() {
        assert_eq!(thread_clock_id(1), -10);
        assert_eq!(thread_clock_id(1234), -9874);
        for tid in [1, 7, 299, 32_768, 4_194_304] {
            let id = thread_clock_id(tid);
            assert_eq!(!(id >> 3), tid as i32); // CPUCLOCK_PID
            assert_ne!(id & 4, 0); // CPUCLOCK_PERTHREAD
            assert_eq!(id & 3, 2); // CPUCLOCK_WHICH: CPUCLOCK_SCHED
        }
    }

    /// The CPU clock first, then `schedstat`, then the ticks alone.
    #[test]
    fn a_task_without_a_cpu_clock_falls_back_to_schedstat_and_then_to_ticks() {
        let dir = std::env::temp_dir().join(format!("recorderd-task-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("31")).unwrap();
        std::fs::write(
            dir.join("31/stat"),
            "31 (osd) S 1 0 0 0 -1 0 4 0 1 0 5 6 0 0 20 0\n",
        )
        .unwrap();
        std::fs::write(dir.join("31/schedstat"), "98000000 500 12\n").unwrap();
        let read = |clock: Option<u64>| {
            let d = dir.to_str().unwrap();
            let (t, _) = task_cpu(d, 31, 10, &mut String::new(), |_| clock).unwrap();
            assert_eq!(t.cpu_ms, 110);
            (t.source, t.run_ns)
        };
        assert_eq!(
            read(Some(101_500_000)),
            (CpuSource::CpuClock, Some(101_500_000))
        );
        assert_eq!(read(None), (CpuSource::Schedstat, Some(98_000_000)));
        std::fs::remove_file(dir.join("31/schedstat")).unwrap();
        assert_eq!(read(None), (CpuSource::Ticks, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On a real kernel: the id is `pthread_getcpuclockid`'s, another thread of this process
    /// is read exactly, and a thread that is not ours is refused.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_kernel_gives_the_cpu_time_of_another_thread_of_this_process() {
        use std::sync::atomic::{AtomicBool, Ordering};
        // SAFETY: gettid has no arguments; pthread_getcpuclockid gets a valid out-pointer.
        let (tid, id) = unsafe {
            let mut id: libc::clockid_t = 0;
            assert_eq!(
                libc::pthread_getcpuclockid(libc::pthread_self(), &mut id),
                0
            );
            (libc::syscall(libc::SYS_gettid) as u32, id)
        };
        assert_eq!(thread_clock_id(tid), id);
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let (tx, rx) = std::sync::mpsc::channel();
            let stop = &stop;
            s.spawn(move || {
                // SAFETY: gettid has no arguments.
                tx.send(unsafe { libc::syscall(libc::SYS_gettid) } as u32)
                    .unwrap();
                while thread_cpu_ns() < 30_000_000 {}
                tx.send(thread_cpu_ns() as u32).unwrap();
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            });
            let other = rx.recv().unwrap();
            let own = u64::from(rx.recv().unwrap());
            let ns = thread_run_ns(other).expect("a thread of this process");
            assert!(ns >= own, "{ns} < {own}");
            let mine = threads();
            let t = mine.iter().find(|t| t.tid == other).unwrap();
            assert_eq!(t.source, CpuSource::CpuClock);
            assert!(t.run_ns.unwrap() >= ns);
            stop.store(true, Ordering::Relaxed);
        });
        // Process 1 is another process's thread.
        if std::process::id() != 1 {
            assert_eq!(thread_run_ns(1), None);
        }
    }
}
