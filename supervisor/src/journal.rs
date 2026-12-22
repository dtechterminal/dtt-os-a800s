//! The log store (supervisor/README.md "Logs"): every service's stdout and stderr, the
//! supervisor's own messages and the kernel's warnings, one line each with the uptime and the
//! source, kept in RAM for this boot and on the SD card (or `/data`) for the last boots.
//!
//! Two threads, so nothing a service writes ever waits for a card:
//!
//! - The **reader** owns every source: one pseudo-terminal per service start (a pty, not a
//!   pipe, so glibc programs such as cardv keep line-buffered output and lose nothing when
//!   they crash), a pipe for the supervisor's own stdout and stderr, and `/dev/kmsg`. It only
//!   reads, cuts lines and appends them to a bounded buffer in memory; a source that writes
//!   too much loses lines (counted), never blocks.
//! - The **writer** wakes every 2 s: redacts the new lines (dtt_core::redact, with the
//!   passphrases and network names it learns from `secret_files`), appends them to
//!   `current.log` in RAM (tmpfs), and every `flush_s` appends what the hourly write budget
//!   allows to the store's file, with one fsync, closing it again (an open file would keep
//!   cardv from unmounting the card). Rotation keeps `keep_boots` boots, `total_kb` in all and
//!   per boot the first part and the newest ones.
//!
//! If the writer hangs on a dying card, the reader keeps going and the buffer drops its oldest
//! lines. A supervisor restarted by init in the same boot (same `boot_id`) carries on with the
//! same boot number and skips the kernel messages it already had.

use std::collections::VecDeque;
use std::ffi::CString;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dtt_core::redact::Redactor;
use serde_json::{Value, json};

use crate::config::{LogConfig, StoreConfig};

/// Lines longer than this are cut (with `…`).
const MAX_LINE: usize = 1000;
/// The reader's buffer for the writer; beyond it the oldest lines go.
const PENDING_MAX: usize = 256 << 10;
/// Parts kept per boot: the first and the newest three.
const PARTS: u64 = 4;
/// A wall-clock line this often, so uptimes can be placed in time.
const MARK_EVERY: Duration = Duration::from_secs(600);
/// The writer's wake-up period (RAM file).
const TICK: Duration = Duration::from_secs(2);
/// How long after a failure the writer waits for its last lines before writing them.
const URGENT_SETTLE: Duration = Duration::from_secs(1);
/// How long the writer waits at shutdown for the reader to take what the services wrote last.
const DRAIN: Duration = Duration::from_millis(500);
/// Secrets are learned again this often.
const LEARN_EVERY: Duration = Duration::from_secs(60);
/// The largest file secrets are learned from (netd's are a few KiB).
const SECRETS_MAX: u64 = 64 << 10;

/// Seconds since boot (CLOCK_BOOTTIME where there is one).
pub fn uptime() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let clock = libc::CLOCK_BOOTTIME;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let clock = libc::CLOCK_MONOTONIC;
    // SAFETY: clock_gettime fills the timespec we pass.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// One formatted line: `   12.345 netd: text`.
pub fn format_line(up: f64, tag: &str, text: &str) -> String {
    format!("{up:>10.3} {tag}: {text}\n")
}

/// Strips carriage returns and ANSI escape sequences, cuts at [`MAX_LINE`].
pub fn clean_line(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {}
            '\u{1b}' => {
                if it.peek() == Some(&'[') {
                    it.next();
                    // Parameters, then one final byte in @..~.
                    for d in it.by_ref() {
                        if ('@'..='~').contains(&d) {
                            break;
                        }
                    }
                }
            }
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
        if out.len() >= MAX_LINE {
            out.push('…');
            break;
        }
    }
    out
}

/// A token bucket.
#[derive(Debug, Clone)]
pub struct Bucket {
    tokens: f64,
    cap: f64,
    rate: f64,
    last: f64,
}

impl Bucket {
    /// Starts full.
    pub fn new(cap: f64, per_s: f64, now: f64) -> Bucket {
        Bucket {
            tokens: cap,
            cap,
            rate: per_s,
            last: now,
        }
    }

    fn refill(&mut self, now: f64) {
        self.tokens = (self.tokens + (now - self.last).max(0.0) * self.rate).min(self.cap);
        self.last = now;
    }

    /// What is available now.
    pub fn available(&mut self, now: f64) -> f64 {
        self.refill(now);
        self.tokens
    }

    /// Takes `n` if there are that many.
    pub fn take(&mut self, n: f64, now: f64) -> bool {
        self.refill(now);
        if self.tokens >= n {
            self.tokens -= n;
            true
        } else {
            false
        }
    }

    /// Takes `n` (may go below zero only to zero).
    pub fn spend(&mut self, n: f64) {
        self.tokens = (self.tokens - n).max(0.0);
    }
}

/// Hears the kernel's messages ([`Journal::start`]).
pub type OnKernel = Box<dyn Fn(&str) + Send + Sync>;

// ------------------------------------------------------------------------------ shared

#[derive(Default)]
struct Buf {
    pending: Vec<u8>,
    dropped: u64,
    urgent: bool,
    stop: bool,
    reader_drained: bool,
}

struct Shared {
    buf: Mutex<Buf>,
    cv: Condvar,
    /// The last kernel message sequence number read (for a restart in the same boot).
    kmsg_seq: AtomicU64,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Buf> {
        self.buf.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, line: &str) {
        let mut b = self.lock();
        if b.pending.len() + line.len() > PENDING_MAX {
            // Drop the oldest whole lines.
            let need = b.pending.len() + line.len() - PENDING_MAX;
            let cut = b.pending[need..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(b.pending.len(), |p| need + p + 1);
            b.pending.drain(..cut);
            b.dropped += cut as u64;
        }
        b.pending.extend_from_slice(line.as_bytes());
    }
}

/// A source the reader owns.
struct Source {
    tag: String,
    fd: OwnedFd,
    partial: Vec<u8>,
    kind: Kind,
    bucket: Bucket,
    dropped: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Stream,
    Kmsg,
}

/// The running log store. Cheap to share (`Arc`).
pub struct Journal {
    shared: Arc<Shared>,
    new_sources: Mutex<Vec<(String, OwnedFd)>>,
    wake: OwnedFd,
    burst: f64,
    rate: f64,
    done: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    on_kernel: Option<OnKernel>,
}

fn set_flags(fd: RawFd, nonblock: bool) {
    // SAFETY: fcntl on a descriptor we own.
    unsafe {
        if nonblock {
            libc::fcntl(
                fd,
                libc::F_SETFL,
                libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
            );
        }
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
    }
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe(2) into a 2-element array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created and are ours.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// A pseudo-terminal in raw mode (no echo, no `\n` → `\r\n`): (master, slave).
fn pty() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (mut m, mut s) = (0, 0);
    // SAFETY: openpty fills two descriptors; the name, termios and winsize are optional.
    let r = unsafe {
        libc::openpty(
            &mut m,
            &mut s,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: openpty returned two new descriptors.
    let (m, s) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    // SAFETY: termios of the slave we just opened.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(s.as_raw_fd(), &mut t) == 0 {
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(s.as_raw_fd(), libc::TCSANOW, &t);
        }
    }
    Ok((m, s))
}

impl Journal {
    /// Starts the reader and the writer. With `capture_self`, the supervisor's own stdout and
    /// stderr go to the log too (tag `supervisor`); the console copy is opened before that.
    /// `on_kernel` hears every kernel message of level warning or worse, on the reader's thread.
    pub fn start(
        cfg: LogConfig,
        capture_self: bool,
        on_kernel: Option<OnKernel>,
    ) -> std::io::Result<Arc<Journal>> {
        std::fs::create_dir_all(&cfg.ram_dir)?;
        let group = cfg.group.as_deref().and_then(|g| {
            crate::caps::lookup_group(
                &std::fs::read_to_string("/etc/group").unwrap_or_default(),
                g,
            )
        });
        dir_perms(&cfg.ram_dir, group);
        // `stderr`: a copy of the supervisor's own stderr from before the capture (the console
        // in a release image; in a debug image, dtt-sdlog's pty).
        let console = cfg.console.as_ref().and_then(|p| {
            if p.as_os_str() == "stderr" {
                // SAFETY: dup of our stderr; -1 (no stderr) gives no copy.
                let fd = unsafe { libc::dup(2) };
                // SAFETY: a new descriptor from dup.
                return (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) });
            }
            std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(p)
                .ok()
                .map(OwnedFd::from)
        });
        if let Some(c) = &console {
            set_flags(c.as_raw_fd(), true);
        }
        let (wake_r, wake_w) = pipe()?;
        set_flags(wake_r.as_raw_fd(), true);
        set_flags(wake_w.as_raw_fd(), true);
        let now = uptime();
        let prior = State::load(&cfg.ram_dir.join("state.json"));
        let boot_id = boot_id();
        let restarted = prior.as_ref().is_some_and(|p| p.boot_id == boot_id);
        let shared = Arc::new(Shared {
            buf: Mutex::new(Buf::default()),
            cv: Condvar::new(),
            kmsg_seq: AtomicU64::new(if restarted {
                prior.as_ref().map_or(0, |p| p.kmsg_seq)
            } else {
                0
            }),
        });
        let burst = f64::from(cfg.burst_lines);
        let rate = f64::from(cfg.lines_per_s);
        let mut sources = Vec::new();
        if cfg.kmsg
            && let Ok(f) = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open("/dev/kmsg")
        {
            let fd = OwnedFd::from(f);
            set_flags(fd.as_raw_fd(), true);
            sources.push(Source {
                tag: "kernel".into(),
                fd,
                partial: Vec::new(),
                kind: Kind::Kmsg,
                bucket: Bucket::new(burst, rate, now),
                dropped: 0,
            });
        }
        if capture_self {
            let (r, w) = pipe()?;
            set_flags(r.as_raw_fd(), true);
            // SAFETY: dup2 onto our own stdout and stderr; `w` stays open through them.
            unsafe {
                libc::dup2(w.as_raw_fd(), 1);
                libc::dup2(w.as_raw_fd(), 2);
            }
            sources.push(Source {
                tag: "supervisor".into(),
                fd: r,
                partial: Vec::new(),
                kind: Kind::Stream,
                bucket: Bucket::new(burst, rate, now),
                dropped: 0,
            });
        }
        let j = Arc::new(Journal {
            shared: shared.clone(),
            new_sources: Mutex::new(Vec::new()),
            wake: wake_w,
            burst,
            rate,
            done: Mutex::new(None),
            on_kernel,
        });
        shared.push(&format_line(
            now,
            "log",
            &format!(
                "dtt-log: {} (boot_id {boot_id}, release {})",
                if restarted {
                    "supervisor restarted in the same boot"
                } else {
                    "started"
                },
                release()
            ),
        ));
        {
            let j = j.clone();
            std::thread::Builder::new()
                .name("log-reader".into())
                .stack_size(64 << 10)
                .spawn(move || j.read_loop(wake_r, sources, console))?;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        *j.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(rx);
        let mut w = Writer::new(
            cfg,
            group,
            boot_id,
            if restarted { prior } else { None },
            shared,
        );
        std::thread::Builder::new()
            .name("log-writer".into())
            .stack_size(256 << 10)
            .spawn(move || {
                w.run(DRAIN);
                let _ = tx.send(());
            })?;
        Ok(j)
    }

    /// stdout and stderr for a service about to start: both ends of a new pty's slave side
    /// (a pipe if there are no ptys). The master goes to the reader, tagged `tag`.
    pub fn attach(&self, tag: &str) -> Option<(OwnedFd, OwnedFd)> {
        let (r, w) = pty().or_else(|_| pipe()).ok()?;
        set_flags(r.as_raw_fd(), true);
        set_flags(w.as_raw_fd(), false);
        let w2 = w.try_clone().ok()?;
        self.new_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((tag.to_owned(), r));
        self.wake();
        Some((w, w2))
    }

    fn wake(&self) {
        // SAFETY: one byte to our own non-blocking pipe; a full pipe already means "wake".
        unsafe {
            libc::write(
                self.wake.as_raw_fd(),
                b"w".as_ptr() as *const libc::c_void,
                1,
            )
        };
    }

    /// A service failed: write to the store soon (within `urgent_s`).
    pub fn urgent(&self) {
        self.shared.lock().urgent = true;
        self.shared.cv.notify_all();
    }

    /// Shutdown: the reader drains what is readable, the writer writes everything to the
    /// store and stops. Waits at most `timeout` (a hung card must not hold up the reboot).
    pub fn finish(&self, timeout: Duration) {
        self.shared.lock().stop = true;
        self.wake();
        self.shared.cv.notify_all();
        let rx = self.done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(rx) = rx {
            let _ = rx.recv_timeout(timeout);
        }
    }

    fn read_loop(&self, wake: OwnedFd, mut sources: Vec<Source>, console: Option<OwnedFd>) {
        let mut buf = vec![0u8; 16 << 10];
        loop {
            let mut pfd: Vec<libc::pollfd> = std::iter::once(wake.as_raw_fd())
                .chain(sources.iter().map(|s| s.fd.as_raw_fd()))
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            // SAFETY: poll on descriptors we own.
            let n = unsafe { libc::poll(pfd.as_mut_ptr(), pfd.len() as libc::nfds_t, 1000) };
            if n < 0 {
                continue;
            }
            let stopping = self.shared.lock().stop;
            if pfd[0].revents != 0 {
                // SAFETY: draining our own non-blocking pipe.
                while unsafe {
                    libc::read(
                        wake.as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                } > 0
                {}
                let now = uptime();
                for (tag, fd) in self
                    .new_sources
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain(..)
                {
                    sources.push(Source {
                        tag,
                        fd,
                        partial: Vec::new(),
                        kind: Kind::Stream,
                        bucket: Bucket::new(self.burst, self.rate, now),
                        dropped: 0,
                    });
                }
            }
            let mut closed = Vec::new();
            for (k, s) in sources.iter_mut().enumerate() {
                let ev = pfd.get(k + 1).map_or(0, |p| p.revents);
                if ev == 0 && !stopping {
                    continue;
                }
                let open = match s.kind {
                    Kind::Kmsg => self.read_kmsg(s, &mut buf),
                    Kind::Stream => self.read_stream(s, &mut buf, console.as_ref()),
                };
                if !open {
                    closed.push(k);
                }
            }
            for k in closed.into_iter().rev() {
                let mut s = sources.remove(k);
                if !s.partial.is_empty() {
                    let p = std::mem::take(&mut s.partial);
                    self.emit(&mut s, &p, uptime(), console.as_ref());
                }
            }
            if stopping {
                self.shared.lock().reader_drained = true;
                self.shared.cv.notify_all();
            }
            self.shared.cv.notify_all();
        }
    }

    /// Reads what a stream has (at most 64 KiB a round, for fairness). False when it closed.
    fn read_stream(&self, s: &mut Source, buf: &mut [u8], console: Option<&OwnedFd>) -> bool {
        let mut total = 0;
        loop {
            // SAFETY: read into our buffer from a descriptor we own.
            let n = unsafe {
                libc::read(
                    s.fd.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n > 0 {
                let now = uptime();
                let mut rest = &buf[..n as usize];
                while let Some(p) = rest.iter().position(|&c| c == b'\n') {
                    let line = if s.partial.is_empty() {
                        rest[..p].to_vec()
                    } else {
                        let mut l = std::mem::take(&mut s.partial);
                        l.extend_from_slice(&rest[..p]);
                        l
                    };
                    self.emit(s, &line, now, console);
                    rest = &rest[p + 1..];
                }
                s.partial.extend_from_slice(rest);
                if s.partial.len() > 4 * MAX_LINE {
                    let p = std::mem::take(&mut s.partial);
                    self.emit(s, &p, now, console);
                }
                total += n as usize;
                if total >= 64 << 10 {
                    return true;
                }
                continue;
            }
            if n == 0 {
                return false;
            }
            let e = std::io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::EAGAIN) | Some(libc::EINTR) => true,
                // EIO: every slave end of the pty is closed (the service and its children exited).
                _ => false,
            };
        }
    }

    /// `/dev/kmsg`: one record per read, `prio,seq,usec,flags;text`. Keeps levels 0-4.
    fn read_kmsg(&self, s: &mut Source, buf: &mut [u8]) -> bool {
        for _ in 0..512 {
            // SAFETY: read into our buffer from a descriptor we own.
            let n = unsafe {
                libc::read(
                    s.fd.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                let e = std::io::Error::last_os_error().raw_os_error();
                // EPIPE: records were overwritten before we read them; carry on.
                return n < 0
                    && matches!(
                        e,
                        Some(libc::EAGAIN) | Some(libc::EINTR) | Some(libc::EPIPE)
                    );
            }
            if let Some((level, seq, ts, text)) = parse_kmsg(&buf[..n as usize]) {
                let last = self.shared.kmsg_seq.load(Ordering::Relaxed);
                if seq != 0 && seq <= last {
                    continue;
                }
                self.shared.kmsg_seq.store(seq, Ordering::Relaxed);
                if level <= 4 {
                    // Before the line budget: a burst of errors is what this is for.
                    if let Some(f) = &self.on_kernel {
                        f(&text);
                    }
                    // No console copy: the kernel prints to the console itself.
                    self.emit(s, text.as_bytes(), ts, None);
                }
            }
        }
        true
    }

    fn emit(&self, s: &mut Source, raw: &[u8], up: f64, console: Option<&OwnedFd>) {
        if !s.bucket.take(1.0, uptime()) {
            s.dropped += 1;
            return;
        }
        if s.dropped > 0 {
            let note = format_line(
                up,
                &s.tag,
                &format!(
                    "[dtt-log: {} lines dropped: more than {} a second]",
                    s.dropped, self.rate
                ),
            );
            self.shared.push(&note);
            s.dropped = 0;
        }
        let line = format_line(up, &s.tag, &clean_line(raw));
        if let Some(c) = console {
            // SAFETY: a non-blocking write to the console copy; EAGAIN drops the line there.
            unsafe {
                libc::write(
                    c.as_raw_fd(),
                    line.as_ptr() as *const libc::c_void,
                    line.len(),
                )
            };
        }
        self.shared.push(&line);
    }
}

/// `prio,seq,usec,flags;text` → (level, seq, seconds, text).
pub fn parse_kmsg(rec: &[u8]) -> Option<(u32, u64, f64, String)> {
    let s = String::from_utf8_lossy(rec);
    let (head, text) = s.split_once(';')?;
    let mut f = head.split(',');
    let prio: u32 = f.next()?.trim().parse().ok()?;
    let seq: u64 = f.next()?.trim().parse().ok()?;
    let usec: u64 = f.next()?.trim().parse().ok()?;
    // Continuation lines (` KEY=value`) follow the first line.
    let text = text.split('\n').next().unwrap_or("").to_owned();
    Some((prio & 7, seq, usec as f64 / 1e6, text))
}

/// The U-Boot variables the diagnostics bundle carries: `PackTime` (which vendor image) and
/// `dtt_*` (slots). Nothing else: the environment may hold addresses and serial numbers.
pub fn wanted_uboot_var(k: &str) -> bool {
    k == "PackTime" || k.starts_with("dtt_")
}

/// Parses a U-Boot environment image: a CRC32, then `name=value` strings ending in a NUL, the
/// last followed by another NUL. Only [`wanted_uboot_var`]s.
pub fn parse_uboot_env(raw: &[u8]) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    for kv in raw.get(4..).unwrap_or_default().split(|&b| b == 0) {
        if kv.is_empty() {
            break;
        }
        let kv = String::from_utf8_lossy(kv);
        if let Some((k, v)) = kv.split_once('=')
            && wanted_uboot_var(k)
        {
            m.insert(k.to_owned(), Value::String(v.to_owned()));
        }
    }
    m
}

/// Reads the environment named by the first line of `fw_env.config` (`device offset size`).
fn uboot_vars(config: &Path) -> Option<serde_json::Map<String, Value>> {
    use std::io::{Read, Seek, SeekFrom};
    let text = std::fs::read_to_string(config).ok()?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let f: Vec<&str> = line.split_whitespace().collect();
    let num = |s: &str| {
        s.strip_prefix("0x")
            .map_or_else(|| s.parse().ok(), |h| u64::from_str_radix(h, 16).ok())
    };
    let (dev, off, size) = (f.first()?, num(f.get(1)?)?, num(f.get(2)?)?);
    if size > 1 << 20 {
        return None;
    }
    let mut d = std::fs::File::open(dev).ok()?;
    d.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0u8; size as usize];
    d.read_exact(&mut buf).ok()?;
    Some(parse_uboot_env(&buf))
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("pid-{}", std::process::id()))
}

fn release() -> String {
    std::fs::read_to_string("/etc/dtt/release.json")
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["version"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

fn chown_group(p: &Path, gid: Option<u32>) {
    if let (Some(g), Ok(c)) = (gid, CString::new(p.as_os_str().as_encoded_bytes())) {
        // SAFETY: chown(2) of a path we created; -1 keeps the owner.
        unsafe { libc::chown(c.as_ptr(), u32::MAX as libc::uid_t, g as libc::gid_t) };
    }
}

fn dir_perms(p: &Path, gid: Option<u32>) {
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o750));
    chown_group(p, gid);
}

// ------------------------------------------------------------------------------ writer

/// What a restarted supervisor needs to carry on (`<ram_dir>/state.json`).
#[derive(Debug, Clone, Default)]
struct State {
    boot_id: String,
    kmsg_seq: u64,
    /// Per store (config order): the boot number and the open part.
    stores: Vec<Option<(u64, u64, u64)>>,
    active: Option<usize>,
}

impl State {
    fn load(p: &Path) -> Option<State> {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
        Some(State {
            boot_id: v["boot_id"].as_str()?.to_owned(),
            kmsg_seq: v["kmsg_seq"].as_u64().unwrap_or(0),
            stores: v["stores"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|s| {
                            Some((
                                s["seq"].as_u64()?,
                                s["part"].as_u64()?,
                                s["part_bytes"].as_u64()?,
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            active: v["active"].as_u64().map(|a| a as usize),
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "boot_id": self.boot_id,
            "kmsg_seq": self.kmsg_seq,
            "active": self.active,
            "stores": self.stores.iter().map(|s| match s {
                Some((seq, part, bytes)) => json!({"seq": seq, "part": part, "part_bytes": bytes}),
                None => Value::Null,
            }).collect::<Vec<_>>(),
        })
    }
}

/// A store's boot file name: `boot-00012-01.log` (boot 12, part 1).
pub fn part_name(seq: u64, part: u64) -> String {
    format!("boot-{seq:05}-{part:02}.log")
}

/// `boot-00012-01.log` → (12, 1).
pub fn parse_part_name(name: &str) -> Option<(u64, u64)> {
    let rest = name.strip_prefix("boot-")?.strip_suffix(".log")?;
    let (s, p) = rest.split_once('-')?;
    Some((s.parse().ok()?, p.parse().ok()?))
}

/// The boot files of a store: (seq, part, size, path), sorted.
pub fn list_parts(dir: &Path) -> Vec<(u64, u64, u64, PathBuf)> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let (s, p) = parse_part_name(&e.file_name().to_string_lossy())?;
            let len = e.metadata().ok()?.len();
            Some((s, p, len, e.path()))
        })
        .collect();
    v.sort();
    v
}

fn is_mount_point(mount: &Path) -> bool {
    let m = mount.to_string_lossy();
    std::fs::read_to_string("/proc/mounts").is_ok_and(|t| {
        t.lines().any(|l| {
            let mut f = l.split_whitespace();
            let (_, at, _, opts) = (f.next(), f.next(), f.next(), f.next().unwrap_or(""));
            at == Some(m.as_ref()) && opts.split(',').any(|o| o == "rw")
        })
    })
}

struct Writer {
    cfg: LogConfig,
    group: Option<u32>,
    shared: Arc<Shared>,
    red: Redactor,
    learned: Option<Instant>,
    state: State,
    failed: Vec<bool>,
    budget: Vec<Bucket>,
    next_flush: Instant,
    last_flush: Option<Instant>,
    /// Lines in RAM not yet in a store.
    unstored: VecDeque<u8>,
    unstored_dropped: u64,
    started: Instant,
    last_mark: Option<Instant>,
    ram_len: u64,
    /// The failure an early write is due for, and the newest one.
    urgent_since: Option<Instant>,
    urgent_last: Option<Instant>,
}

impl Writer {
    fn new(
        cfg: LogConfig,
        group: Option<u32>,
        boot_id: String,
        prior: Option<State>,
        shared: Arc<Shared>,
    ) -> Writer {
        let n = cfg.stores.len();
        let now = uptime();
        let mut state = prior.unwrap_or_default();
        state.boot_id = boot_id;
        state.stores.resize(n, None);
        let budget = cfg
            .stores
            .iter()
            .map(|s| {
                Bucket::new(
                    (s.hour_kb << 10) as f64,
                    (s.hour_kb << 10) as f64 / 3600.0,
                    now,
                )
            })
            .collect();
        let ram_len = std::fs::metadata(cfg.ram_dir.join("current.log")).map_or(0, |m| m.len());
        Writer {
            failed: vec![false; n],
            budget,
            next_flush: Instant::now(),
            last_flush: None,
            unstored: VecDeque::new(),
            unstored_dropped: 0,
            started: Instant::now(),
            last_mark: None,
            urgent_since: None,
            urgent_last: None,
            red: Redactor::new(),
            learned: None,
            ram_len,
            cfg,
            group,
            shared,
            state,
        }
    }

    /// Runs until a stop; then waits at most `drain` for the reader.
    fn run(&mut self, drain: Duration) {
        self.write_versions();
        loop {
            let (chunk, dropped, urgent, stop) = {
                let mut b = self.shared.lock();
                if !b.stop {
                    b = self
                        .shared
                        .cv
                        .wait_timeout(b, TICK)
                        .map(|(g, _)| g)
                        .unwrap_or_else(|e| e.into_inner().0);
                }
                if b.stop {
                    // Give the reader a moment to drain what the services wrote last. Until it
                    // has: it also signals after the round it was in when the stop came.
                    b = self
                        .shared
                        .cv
                        .wait_timeout_while(b, drain, |b| !b.reader_drained)
                        .map(|(g, _)| g)
                        .unwrap_or_else(|e| e.into_inner().0);
                }
                let urgent = std::mem::take(&mut b.urgent);
                (
                    std::mem::take(&mut b.pending),
                    std::mem::take(&mut b.dropped),
                    urgent,
                    b.stop,
                )
            };
            self.state.kmsg_seq = self.shared.kmsg_seq.load(Ordering::Relaxed);
            let mut text = String::from_utf8_lossy(&chunk).into_owned();
            if dropped > 0 {
                text.insert_str(
                    0,
                    &format_line(
                        uptime(),
                        "log",
                        &format!("[dtt-log: {dropped} bytes dropped: the writer fell behind]"),
                    ),
                );
            }
            if self.last_mark.is_none_or(|t| t.elapsed() >= MARK_EVERY) {
                self.last_mark = Some(Instant::now());
                text.push_str(&format_line(
                    uptime(),
                    "log",
                    &format!(
                        "wall clock {}",
                        dtt_core::time::format_rfc3339(dtt_core::time::unix_now())
                    ),
                ));
            }
            self.learn();
            let text = self.red.text(&text);
            self.ram_append(text.as_bytes());
            self.unstored.extend(text.as_bytes());
            self.cap_unstored();
            if urgent {
                self.urgent_last = Some(Instant::now());
                self.urgent_since = self.urgent_since.or(self.urgent_last);
            }
            let due = Instant::now() >= self.next_flush;
            // A failure: its last lines and the supervisor's note come a moment after the exit.
            let urgent_due = self
                .urgent_since
                .is_some_and(|t| t.elapsed() >= URGENT_SETTLE)
                && self.active_store().is_none_or(|s| {
                    self.last_flush
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(s.urgent_s))
                });
            if due || urgent_due || stop {
                // A failure a moment ago keeps its own early write: this one may be without
                // its last lines, and the next regular one is up to `flush_s` away.
                self.urgent_since = self.urgent_last.filter(|t| t.elapsed() < URGENT_SETTLE);
                self.flush(stop);
            }
            self.save_state();
            if stop {
                return;
            }
        }
    }

    /// `<ram_dir>/versions.json`: the release and the U-Boot variables camweb cannot read.
    fn write_versions(&self) {
        let uboot = self
            .cfg
            .fw_env
            .as_deref()
            .and_then(uboot_vars)
            .unwrap_or_default();
        let v = json!({"release": release(), "uboot": uboot});
        let p = self.cfg.ram_dir.join("versions.json");
        if std::fs::write(&p, v.to_string()).is_ok() {
            self.perms(&p);
        }
    }

    fn active_store(&self) -> Option<&StoreConfig> {
        self.state.active.and_then(|i| self.cfg.stores.get(i))
    }

    fn learn(&mut self) {
        if self.learned.is_some_and(|t| t.elapsed() < LEARN_EVERY) {
            return;
        }
        self.learned = Some(Instant::now());
        let mut red = Redactor::new();
        for f in &self.cfg.secret_files {
            // netd's files: whatever it left there must not block or fill this root process.
            if let Some(t) = dtt_core::clock::read_small(f, SECRETS_MAX) {
                red.learn_config(&t);
            }
        }
        self.red = red;
    }

    fn ram_append(&mut self, b: &[u8]) {
        if b.is_empty() {
            return;
        }
        let p = self.cfg.ram_dir.join("current.log");
        let cap = self.cfg.ram_kb << 10;
        if self.ram_len + b.len() as u64 > cap {
            // Keep the newest half.
            let old = std::fs::read(&p).unwrap_or_default();
            let keep_from = old.len().saturating_sub((cap / 2) as usize);
            let cut = old[keep_from..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(old.len(), |x| keep_from + x + 1);
            let mut v = format_line(
                uptime(),
                "log",
                "[dtt-log: older lines of this boot are in the store]",
            )
            .into_bytes();
            v.extend_from_slice(&old[cut..]);
            v.extend_from_slice(b);
            let tmp = p.with_extension("tmp");
            if std::fs::write(&tmp, &v).is_ok() && std::fs::rename(&tmp, &p).is_ok() {
                self.ram_len = v.len() as u64;
                self.perms(&p);
            }
            return;
        }
        let fresh = !p.exists();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o640)
            .open(&p)
            && f.write_all(b).is_ok()
        {
            self.ram_len += b.len() as u64;
            if fresh {
                self.perms(&p);
            }
        }
    }

    fn perms(&self, p: &Path) {
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o640));
        chown_group(p, self.group);
    }

    /// Keeps the not yet stored lines under the active (or first) store's per-boot size.
    fn cap_unstored(&mut self) {
        let cap = self
            .active_store()
            .or(self.cfg.stores.first())
            .map_or(256 << 10, |s| (s.boot_kb << 10) as usize);
        if self.unstored.len() > cap {
            let mut drop = self.unstored.len() - cap;
            while drop < self.unstored.len() && self.unstored[drop - 1] != b'\n' {
                drop += 1;
            }
            self.unstored.drain(..drop);
            self.unstored_dropped += drop as u64;
        }
    }

    fn save_state(&self) {
        let p = self.cfg.ram_dir.join("state.json");
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, self.state.to_json().to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn available(&self, i: usize) -> bool {
        let s = &self.cfg.stores[i];
        if self.failed[i] || s.mount.as_ref().is_some_and(|m| !is_mount_point(m)) {
            return false;
        }
        std::fs::create_dir_all(&s.dir).is_ok()
    }

    /// Picks the store for this boot (module docs) and opens its boot number.
    fn choose(&mut self) -> Option<usize> {
        if let Some(i) = self.state.active
            && !self.failed[i]
        {
            return Some(i);
        }
        let waited = self.started.elapsed() >= Duration::from_secs(self.cfg.fallback_after_s);
        for i in 0..self.cfg.stores.len() {
            if self.available(i) {
                if self.state.stores[i].is_none() {
                    let seq = list_parts(&self.cfg.stores[i].dir)
                        .last()
                        .map_or(1, |p| p.0 + 1);
                    self.state.stores[i] = Some((seq, 0, 0));
                    self.prune_boots(i, seq);
                }
                dir_perms(&self.cfg.stores[i].dir, self.group);
                self.state.active = Some(i);
                // The whole boot so far goes to the new store.
                return Some(i);
            }
            let earlier_failed = self.failed[..=i].iter().all(|f| *f);
            if !waited && !earlier_failed {
                // Wait for the preferred store (the card is mounted late).
                return None;
            }
        }
        None
    }

    /// Deletes boots beyond `keep_boots` and beyond `total_kb` (keeping room for this one).
    fn prune_boots(&self, i: usize, current: u64) {
        let s = &self.cfg.stores[i];
        let parts = list_parts(&s.dir);
        let mut boots: Vec<(u64, u64)> = Vec::new();
        for (seq, _, len, _) in &parts {
            match boots.last_mut() {
                Some((b, n)) if b == seq => *n += len,
                _ => boots.push((*seq, *len)),
            }
        }
        boots.retain(|b| b.0 != current);
        let keep = self.cfg.keep_boots.saturating_sub(1) as usize;
        let mut total: u64 = boots.iter().map(|b| b.1).sum();
        let room = (s.total_kb - s.boot_kb) << 10;
        let mut gone = Vec::new();
        for (k, (seq, len)) in boots.iter().enumerate() {
            if boots.len() - k > keep || total > room {
                gone.push(*seq);
                total -= len;
            }
        }
        for (seq, _, _, p) in parts {
            if gone.contains(&seq) {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    /// Appends what the budget allows to the active store.
    fn flush(&mut self, last: bool) {
        let Some(i) = self.choose() else {
            if let Some(s) = self.cfg.stores.first() {
                self.next_flush = Instant::now() + Duration::from_secs(s.flush_s.min(30));
            }
            return;
        };
        let s = self.cfg.stores[i].clone();
        self.next_flush = Instant::now() + Duration::from_secs(s.flush_s);
        self.last_flush = Some(Instant::now());
        if self.unstored_dropped > 0 {
            let note = format_line(
                uptime(),
                "log",
                &format!(
                    "[dtt-log: {} bytes not stored: the write budget of {} KiB an hour or the store's size]",
                    self.unstored_dropped, s.hour_kb
                ),
            );
            let mut v: VecDeque<u8> = note.bytes().collect();
            v.extend(self.unstored.drain(..));
            self.unstored = v;
            self.unstored_dropped = 0;
        }
        if self.unstored.is_empty() {
            return;
        }
        let now = uptime();
        // At shutdown a little more than the budget: the last lines matter most.
        let grace = if last { 64 << 10 } else { 0 };
        let allowed = self.budget[i].available(now) as usize + grace;
        let data: Vec<u8> = self.unstored.iter().copied().collect();
        let mut n = data.len().min(allowed);
        if n < data.len() {
            n = data[..n]
                .iter()
                .rposition(|&c| c == b'\n')
                .map_or(0, |p| p + 1);
        }
        if n == 0 {
            return;
        }
        match self.write_store(i, &s, &data[..n]) {
            Ok(()) => {
                self.budget[i].spend(n as f64);
                self.unstored.drain(..n);
            }
            Err(e) => {
                self.failed[i] = true;
                self.state.active = None;
                let note = format_line(
                    uptime(),
                    "log",
                    &format!(
                        "[dtt-log: store {} failed: {e}; trying the next]",
                        s.dir.display()
                    ),
                );
                self.ram_append(note.as_bytes());
            }
        }
    }

    fn write_store(&mut self, i: usize, s: &StoreConfig, mut data: &[u8]) -> std::io::Result<()> {
        let part_max = ((s.boot_kb << 10) / PARTS).max(4096);
        while !data.is_empty() {
            let (seq, mut part, mut bytes) = self.state.stores[i].unwrap_or((1, 0, 0));
            if bytes >= part_max {
                part += 1;
                bytes = 0;
                self.prune_parts(s, seq, part);
            }
            let room = (part_max - bytes) as usize;
            let mut n = data.len().min(room);
            if n < data.len() {
                n = data[..n]
                    .iter()
                    .rposition(|&c| c == b'\n')
                    .map_or(n, |p| p + 1);
            }
            let path = s.dir.join(part_name(seq, part));
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o640)
                .open(&path)?;
            let mut head = Vec::new();
            if bytes == 0 {
                head = format!(
                    "# dtt-log boot {seq} part {part}; boot_id {}; release {}; written from uptime {:.0} s\n",
                    self.state.boot_id,
                    release(),
                    uptime()
                )
                .into_bytes();
                head.extend_from_slice(&data[..n]);
            }
            f.write_all(if bytes == 0 { &head } else { &data[..n] })?;
            f.sync_data()?;
            drop(f);
            if bytes == 0 {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640));
                chown_group(&path, self.group);
            }
            bytes += if bytes == 0 { head.len() } else { n } as u64;
            self.state.stores[i] = Some((seq, part, bytes));
            data = &data[n..];
        }
        Ok(())
    }

    /// Keeps part 0 and the newest `PARTS - 1` parts of this boot.
    fn prune_parts(&self, s: &StoreConfig, seq: u64, newest: u64) {
        for (bs, p, _, path) in list_parts(&s.dir) {
            if bs == seq && p != 0 && p + PARTS <= newest + 1 {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_cleaned() {
        assert_eq!(clean_line(b"\x1b[1;31mred\x1b[0m text\r"), "red text");
        assert_eq!(clean_line(b"tab\there\x07"), "tab\there");
        let long = vec![b'a'; 3000];
        assert_eq!(clean_line(&long).chars().count(), MAX_LINE + 1);
        assert_eq!(format_line(12.3456, "netd", "up"), "    12.346 netd: up\n");
    }

    #[test]
    fn kmsg_records() {
        assert_eq!(
            parse_kmsg(
                b"3,1234,5678901,-;mmc0: error -110 whilst initialising SD card\n SUBSYSTEM=mmc\n"
            ),
            Some((
                3,
                1234,
                5.678901,
                "mmc0: error -110 whilst initialising SD card".into()
            ))
        );
        assert_eq!(
            parse_kmsg(b"14,5,6,-;user message"),
            Some((6, 5, 0.000006, "user message".into()))
        );
        assert_eq!(parse_kmsg(b"garbage"), None);
    }

    #[test]
    fn uboot_env_keeps_only_wanted_vars() {
        let mut env = vec![0xde, 0xad, 0xbe, 0xef];
        for kv in [
            "bootdelay=0",
            "PackTime=20261220091530",
            "ethaddr=a4:5e:60:00:00:01",
            "serial#=XYZ123",
            "dtt_slot=b",
            "dtt_len_a=1234",
        ] {
            env.extend_from_slice(kv.as_bytes());
            env.push(0);
        }
        env.extend_from_slice(&[0, 0xff, 0xff]);
        let m = parse_uboot_env(&env);
        assert_eq!(m.len(), 3);
        assert_eq!(m["PackTime"], "20261220091530");
        assert_eq!(m["dtt_slot"], "b");
        assert!(!m.contains_key("ethaddr") && !m.contains_key("serial#"));
        let d = std::env::temp_dir().join(format!("journal-env-{}", std::process::id()));
        std::fs::write(&d, &env).unwrap();
        let conf = d.with_extension("config");
        std::fs::write(
            &conf,
            format!(
                "# Device Offset Env size\n{} 0x0 0x{:x}\n",
                d.display(),
                env.len()
            ),
        )
        .unwrap();
        assert_eq!(uboot_vars(&conf).unwrap()["PackTime"], "20261220091530");
        let _ = std::fs::remove_file(d);
        let _ = std::fs::remove_file(conf);
    }

    #[test]
    fn part_names() {
        assert_eq!(part_name(12, 1), "boot-00012-01.log");
        assert_eq!(parse_part_name("boot-00012-01.log"), Some((12, 1)));
        assert_eq!(parse_part_name("boot-x.log"), None);
    }

    #[test]
    fn buckets() {
        let mut b = Bucket::new(10.0, 1.0, 0.0);
        assert!(b.take(10.0, 0.0));
        assert!(!b.take(1.0, 0.5));
        assert!(b.take(1.0, 1.6));
        assert_eq!(b.available(100.0), 10.0);
    }

    fn shared(buf: Buf) -> Arc<Shared> {
        Arc::new(Shared {
            buf: Mutex::new(buf),
            cv: Condvar::new(),
            kmsg_seq: AtomicU64::new(0),
        })
    }

    /// A failure's last lines are written soon also when a regular write came between the
    /// failure and them (always so for a service that fails as the supervisor starts). It
    /// used to count as the failure's write, and the lines waited for the next one.
    #[test]
    fn a_regular_write_does_not_take_the_place_of_a_failures() {
        let dir = std::env::temp_dir().join(format!("journal-urgent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (ram, store) = (dir.join("ram"), dir.join("store"));
        std::fs::create_dir_all(&ram).unwrap();
        let cfg: LogConfig = serde_json::from_value(json!({
            "ram_dir": ram,
            "fallback_after_s": 0,
            "store": [{
                "dir": store, "boot_kb": 64, "total_kb": 256, "hour_kb": 64,
                "flush_s": 3600, "urgent_s": 0,
            }],
        }))
        .unwrap();
        let shared = shared(Buf {
            urgent: true,
            ..Buf::default()
        });
        let mut w = Writer::new(cfg, None, "test".into(), None, shared.clone());
        let writer = std::thread::spawn(move || w.run(DRAIN));
        let file = store.join(part_name(1, 0));
        let stored = |what: &str| std::fs::read_to_string(&file).is_ok_and(|t| t.contains(what));
        let end = Instant::now() + Duration::from_secs(20);
        // The first regular write comes at once; the failure's last lines only after it.
        while !stored("wall clock") && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!stored("last words"));
        while !stored("last words") {
            assert!(
                Instant::now() < end,
                "not stored before the next regular write"
            );
            shared.push("last words\n");
            shared.cv.notify_all();
            std::thread::sleep(Duration::from_millis(20));
        }
        {
            let mut b = shared.lock();
            (b.stop, b.reader_drained) = (true, true);
        }
        shared.cv.notify_all();
        writer.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// At a stop the writer waits for the reader's last lines, also when it is woken before
    /// they are there (the reader signals after every round, `finish` when it asks for the
    /// stop). It used to take the first signal for the last lines and stop without them.
    #[test]
    fn a_stop_waits_for_the_last_lines() {
        let ram = std::env::temp_dir().join(format!("journal-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ram);
        std::fs::create_dir_all(&ram).unwrap();
        let cfg: LogConfig = serde_json::from_value(json!({ "ram_dir": ram })).unwrap();
        let shared = shared(Buf {
            stop: true,
            ..Buf::default()
        });
        let mut w = Writer::new(cfg, None, "test".into(), None, shared.clone());
        let writer = std::thread::spawn(move || w.run(Duration::from_secs(60)));
        // Signals with nothing drained yet: it stays.
        for _ in 0..50 {
            shared.cv.notify_all();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!writer.is_finished());
        shared.push("the last line\n");
        shared.lock().reader_drained = true;
        shared.cv.notify_all();
        writer.join().unwrap();
        let log = std::fs::read_to_string(ram.join("current.log")).unwrap();
        assert!(log.contains("the last line"), "{log}");
        let _ = std::fs::remove_dir_all(&ram);
    }

    #[test]
    fn pending_drops_oldest_lines() {
        let s = shared(Buf::default());
        let line = format!("{}\n", "x".repeat(999));
        for _ in 0..300 {
            s.push(&line);
        }
        let b = s.lock();
        assert!(b.pending.len() <= PENDING_MAX);
        assert!(b.dropped > 0);
        assert!(b.pending.starts_with(b"xxx"));
        assert!(b.pending.ends_with(b"x\n"));
    }
}
