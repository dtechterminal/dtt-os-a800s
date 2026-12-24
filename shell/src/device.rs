//! The camera side: `/dev/fb0`, the `adc-keys` evdev device, local sockets, camweb's display
//! file, and the event loop. Compiles on any Unix so it is type-checked on the host; it only
//! does something useful on the camera.
//!
//! Hardware facts still to confirm in Phase 0 are marked "Phase 0".

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::gfx::{Canvas, H, PixelFormat, Rect, W};
use crate::model::{DisplayFile, Key, Settings};
use crate::shell::{Ctl, Display, Now, Service, Shell};

// ------------------------------------------------------------------ frame buffer

const FBIOGET_VSCREENINFO: u64 = 0x4600;
const FBIOPUT_VSCREENINFO: u64 = 0x4601;
const FBIOGET_FSCREENINFO: u64 = 0x4602;
const FBIOPAN_DISPLAY: u64 = 0x4606;
const FBIOBLANK: u64 = 0x4611;
const FB_BLANK_UNBLANK: libc::c_int = 0;
const FB_BLANK_POWERDOWN: libc::c_int = 4;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct VarInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    timing: [u32; 7],
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct FixInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

fn ioctl<T>(fd: libc::c_int, req: u64, arg: *mut T) -> io::Result<()> {
    // SAFETY: `arg` points to a live struct of the layout the request expects.
    let r = unsafe { libc::ioctl(fd, req as _, arg) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// `/dev/fb0`: the GOP overlay above the video layer, double-buffered by panning when the
/// driver offers a virtual height of two screens (`fbdev.ini` says two buffers).
pub struct FbDisplay {
    file: File,
    map: *mut u8,
    map_len: usize,
    stride: usize,
    format: PixelFormat,
    pages: u32,
    front: u32,
    prev_damage: Vec<Rect>,
    backlight: Option<PathBuf>,
}

impl FbDisplay {
    /// Opens the frame buffer and selects `format` (Phase 0: whether the SigmaStar fbdev driver
    /// accepts a format change through `FBIOPUT_VSCREENINFO`, or only through `fbdev.ini`).
    pub fn open(
        path: &Path,
        format: PixelFormat,
        backlight: Option<PathBuf>,
    ) -> io::Result<FbDisplay> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();
        let mut v = VarInfo::default();
        ioctl(fd, FBIOGET_VSCREENINFO, &mut v)?;
        v.xres = W as u32;
        v.yres = H as u32;
        v.xres_virtual = W as u32;
        v.yres_virtual = 2 * H as u32;
        v.xoffset = 0;
        v.yoffset = 0;
        let bf = |o, l| Bitfield {
            offset: o,
            length: l,
            msb_right: 0,
        };
        match format {
            PixelFormat::Argb8888 => {
                v.bits_per_pixel = 32;
                (v.transp, v.red, v.green, v.blue) = (bf(24, 8), bf(16, 8), bf(8, 8), bf(0, 8));
            }
            PixelFormat::Argb4444 => {
                v.bits_per_pixel = 16;
                (v.transp, v.red, v.green, v.blue) = (bf(12, 4), bf(8, 4), bf(4, 4), bf(0, 4));
            }
            PixelFormat::Argb1555 => {
                v.bits_per_pixel = 16;
                (v.transp, v.red, v.green, v.blue) = (bf(15, 1), bf(10, 5), bf(5, 5), bf(0, 5));
            }
        }
        if ioctl(fd, FBIOPUT_VSCREENINFO, &mut v).is_err() {
            // Fall back to one page.
            v.yres_virtual = H as u32;
            ioctl(fd, FBIOPUT_VSCREENINFO, &mut v)?;
        }
        ioctl(fd, FBIOGET_VSCREENINFO, &mut v)?;
        if v.bits_per_pixel as usize != format.bpp() * 8 || v.xres != W as u32 || v.yres != H as u32
        {
            return Err(io::Error::other(format!(
                "fb is {}x{} at {} bpp, wanted {W}x{H} {format:?}",
                v.xres, v.yres, v.bits_per_pixel
            )));
        }
        // SAFETY: FixInfo is plain data; the ioctl fills it.
        let mut f: FixInfo = unsafe { std::mem::zeroed() };
        ioctl(fd, FBIOGET_FSCREENINFO, &mut f)?;
        let stride = f.line_length as usize;
        let pages = (v.yres_virtual / v.yres).clamp(1, 2);
        let map_len = (f.smem_len as usize).min(stride * H as usize * pages as usize);
        // SAFETY: mapping the frame buffer device we opened read-write.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(FbDisplay {
            file,
            map: map.cast(),
            map_len,
            stride,
            format,
            pages,
            front: 0,
            prev_damage: Vec::new(),
            backlight,
        })
    }

    fn page(&mut self, n: u32) -> &mut [u8] {
        let len = self.stride * H as usize;
        // SAFETY: the mapping covers `pages` pages of `len` bytes.
        unsafe { std::slice::from_raw_parts_mut(self.map.add(n as usize * len), len) }
    }
}

impl Drop for FbDisplay {
    fn drop(&mut self) {
        // SAFETY: unmapping what `open` mapped.
        unsafe { libc::munmap(self.map.cast(), self.map_len) };
    }
}

/// What to convert into the back page: it missed the previous frame's damage too. Mostly the same
/// widgets change every frame, so the two lists are joined, not converted one after the other.
fn back_page_damage(damage: &[Rect], prev: &[Rect]) -> Vec<Rect> {
    crate::widget::merge([damage, prev].concat())
}

impl Display for FbDisplay {
    fn present(&mut self, scene: &Canvas, damage: &[Rect]) -> io::Result<()> {
        let (fmt, stride) = (self.format, self.stride);
        if self.pages < 2 {
            let p = self.page(0);
            for r in damage {
                fmt.convert(scene, *r, p, stride);
            }
            return Ok(());
        }
        let back = 1 - self.front;
        let all = back_page_damage(damage, &self.prev_damage);
        let p = self.page(back);
        for r in &all {
            fmt.convert(scene, *r, p, stride);
        }
        let fd = self.file.as_raw_fd();
        let mut v = VarInfo::default();
        ioctl(fd, FBIOGET_VSCREENINFO, &mut v)?;
        v.yoffset = back * H as u32;
        ioctl(fd, FBIOPAN_DISPLAY, &mut v)?;
        self.front = back;
        self.prev_damage = damage.to_vec();
        Ok(())
    }

    fn set_power(&mut self, on: bool) -> io::Result<()> {
        let fd = self.file.as_raw_fd();
        let arg = if on {
            FB_BLANK_UNBLANK
        } else {
            FB_BLANK_POWERDOWN
        };
        // SAFETY: FBIOBLANK takes an integer argument.
        let r = unsafe { libc::ioctl(fd, FBIOBLANK as _, arg) };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn set_dim(&mut self, dim: bool) -> io::Result<()> {
        let Some(p) = &self.backlight else {
            return Ok(());
        };
        // Phase 0: the backlight's range (`max_brightness`) and whether it exists at all.
        let max: u32 = std::fs::read_to_string(p.with_file_name("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(255);
        let v = if dim { max * 4 / 10 } else { max };
        std::fs::write(p, format!("{v}\n"))
    }
}

// ------------------------------------------------------------------ keys

/// Whether an input device name is `name`, with or without the device-tree prefix the stock
/// kernel adds (the camera names the key device `soc:adc-keys`; camera, 19 Dec 2026).
pub fn input_name_matches(dev_name: &str, name: &str) -> bool {
    let n = dev_name.trim();
    n == name || n.rsplit_once(':').is_some_and(|(_, tail)| tail == name)
}

/// Finds `/dev/input/eventN` whose device name is `name` (`adc-keys`, per `adc-keys.ko`).
pub fn find_input(name: &str) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir("/sys/class/input")
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
        .filter(|e| {
            std::fs::read_to_string(e.path().join("device/name"))
                .is_ok_and(|n| input_name_matches(&n, name))
        })
        .map(|e| Path::new("/dev/input").join(e.file_name()))
        .collect();
    found.sort();
    found.into_iter().next()
}

/// Size of `struct input_event` for this ABI: a `timeval` of two `long`s, then type, code
/// and value. Kernel 4.9 has no 64-bit-time variant for 32-bit user space.
pub const EVENT_SIZE: usize = 2 * std::mem::size_of::<libc::c_long>() + 8;

/// Splits raw evdev bytes into `(time in ms, type, code, value)`. The time is on the clock the
/// device was told to use ([`monotonic_events`]), wall time by default.
pub fn parse_events(buf: &[u8]) -> Vec<(u64, u16, u16, i32)> {
    const LONG: usize = std::mem::size_of::<libc::c_long>();
    let t = 2 * LONG;
    buf.as_chunks::<EVENT_SIZE>()
        .0
        .iter()
        .map(|e| {
            let [s, us] = [0, LONG].map(|i| {
                let mut b = [0; LONG];
                b.copy_from_slice(&e[i..i + LONG]);
                libc::c_long::from_ne_bytes(b) as u64
            });
            (
                s.wrapping_mul(1000).wrapping_add(us / 1000),
                u16::from_ne_bytes([e[t], e[t + 1]]),
                u16::from_ne_bytes([e[t + 2], e[t + 3]]),
                i32::from_ne_bytes([e[t + 4], e[t + 5], e[t + 6], e[t + 7]]),
            )
        })
        .collect()
}

const EV_KEY: u16 = 1;
/// `_IOW('E', 0xa0, int)`: the clock an evdev descriptor stamps its events with.
const EVIOCSCLOCKID: u64 = 0x4004_45a0;

/// Has the kernel stamp this descriptor's events with CLOCK_MONOTONIC ([`mono_ms`]); wall time,
/// the default, jumps when a phone or the GPS sets the clock. Whether it did.
fn monotonic_events(keys: &File) -> bool {
    let mut clock: libc::c_int = libc::CLOCK_MONOTONIC as _;
    ioctl(keys.as_raw_fd(), EVIOCSCLOCKID, &mut clock).is_ok()
}

/// CLOCK_MONOTONIC, milliseconds; [`Instant`] does not give its value.
fn mono_ms() -> u64 {
    // SAFETY: a zeroed timespec for clock_gettime to fill.
    let t = unsafe {
        let mut t: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
        t
    };
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

/// `shell probe-keys`: prints every key event so the owner can map the buttons (Phase 0).
pub fn probe_keys(name: &str) -> io::Result<()> {
    let path = find_input(name)
        .ok_or_else(|| io::Error::other(format!("no input device named {name}")))?;
    println!(
        "reading {} (press each button; Ctrl-C to stop)",
        path.display()
    );
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; EVENT_SIZE * 16];
    loop {
        let n = f.read(&mut buf)?;
        for (_, ty, code, value) in parse_events(&buf[..n]) {
            if ty == EV_KEY {
                let what = match value {
                    0 => "up",
                    1 => "down",
                    _ => "repeat",
                };
                println!("key code {code} {what}");
            }
        }
    }
}

// ------------------------------------------------------------------ exit

/// The signal number of a SIGTERM, SIGINT or SIGHUP ([`guard_overlay`]), 0 before one came:
/// [`run`] returns `Ok`, and the caller clears the overlay and ends by that signal
/// ([`end_by_stop_signal`]).
static STOP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// The frame buffer, for the panic hook and the fatal-signal handler.
static FB_PATH: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
/// What the overlay is cleared with: alpha 0 (transparent) in every pixel format.
static ZEROS: [u8; 16 * 1024] = [0; 16 * 1024];
/// Never write more than this (a frame buffer is 896×512×4×2 = 3.5 MiB at most).
const CLEAR_MAX: u64 = 64 << 20;

/// Whether a stop signal came ([`guard_overlay`]).
pub fn stop_requested() -> bool {
    STOP.load(std::sync::atomic::Ordering::Relaxed) != 0
}

/// After a stop signal: ends the process by that signal with its default action, so the
/// supervisor sees the same exit as before the handler (an exit it did not ask for counts as a
/// failure). Returns only when no stop signal came.
pub fn end_by_stop_signal() {
    let sig = STOP.load(std::sync::atomic::Ordering::Relaxed);
    if sig == 0 {
        return;
    }
    // SAFETY: default action back, then the signal to this process.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
    std::process::exit(128 + sig);
}

/// Writes zeros over the whole frame buffer (both pages), as `dd if=/dev/zero of=/dev/fb0`
/// did in dtt-ui: the overlay is transparent and the panel shows cardv's live view alone. A
/// device is written until it ends (ENOSPC); a regular file (tests, a bench `--fb`) up to its
/// size. Async-signal-safe (open, fstat, write, close; no allocation), so the fatal-signal
/// handler can use it. Whether it could be opened.
fn clear_fb(path: &std::ffi::CStr) -> bool {
    // SAFETY: a NUL-terminated path, a zeroed stat buffer, a static source buffer; the fd is
    // closed here.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return false;
        }
        let mut st: libc::stat = std::mem::zeroed();
        let limit = if libc::fstat(fd, &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        {
            (st.st_size as u64).min(CLEAR_MAX)
        } else {
            CLEAR_MAX
        };
        let mut done = 0u64;
        while done < limit {
            let n = (limit - done).min(ZEROS.len() as u64) as usize;
            let w = libc::write(fd, ZEROS.as_ptr().cast(), n);
            if w > 0 {
                done += w as u64;
            } else if w < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            } else {
                break;
            }
        }
        libc::close(fd);
    }
    true
}

/// Clears the overlay ([`clear_fb`]) and says so on stderr (the service log).
pub fn clear_overlay(fb: &Path, why: &str) {
    use std::os::unix::ffi::OsStrExt as _;
    let ok = std::ffi::CString::new(fb.as_os_str().as_bytes()).is_ok_and(|c| clear_fb(&c));
    if ok {
        eprintln!("shell: {why}: overlay cleared, live view only");
    } else {
        eprintln!(
            "shell: {why}: cannot open {} to clear the overlay",
            fb.display()
        );
    }
}

extern "C" fn on_stop(sig: libc::c_int) {
    STOP.store(sig, std::sync::atomic::Ordering::Relaxed);
}

extern "C" fn on_fatal(sig: libc::c_int) {
    if let Some(p) = FB_PATH.get() {
        clear_fb(p);
    }
    // SAFETY: back to the default action, then the same signal again: it is blocked while this
    // handler runs, so it is delivered (and ends the process as before) once this returns.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

fn handle(sig: libc::c_int, f: extern "C" fn(libc::c_int), flags: libc::c_int) {
    // SAFETY: a zeroed sigaction with an empty mask and a handler that only does
    // async-signal-safe work.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = f as *const () as libc::sighandler_t;
        sa.sa_flags = flags;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(sig, &sa, std::ptr::null_mut());
    }
}

/// Makes sure the overlay is cleared however the screen UI ends, so `dtt-ui` can `exec` the
/// shell instead of staying resident to clear it (docs/BOOT-TIERS.md):
/// - a panic: a hook after the default one (the camera build aborts on panic; the hook runs
///   first);
/// - SIGABRT (an allocation failure, an abort), SIGSEGV (also a stack overflow: on the
///   alternate stack std sets up), SIGBUS, SIGILL, SIGFPE: cleared in the handler, then the
///   signal's default action as before;
/// - SIGTERM, SIGINT, SIGHUP (the supervisor stops `ui` with SIGTERM): [`run`] returns, the
///   caller clears it ([`clear_overlay`]) and ends by the same signal
///   ([`end_by_stop_signal`]); an error return is cleared the same way.
///
/// Only SIGKILL leaves the last frame up; the next start draws over it.
pub fn guard_overlay(fb: &Path) {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(c) = std::ffi::CString::new(fb.as_os_str().as_bytes()) else {
        return;
    };
    let _ = FB_PATH.set(c);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prev(info);
        if let Some(p) = FB_PATH.get()
            && clear_fb(p)
        {
            eprintln!("shell: panic: overlay cleared, live view only");
        }
    }));
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // No SA_RESTART: poll(2) in the loop returns at once (EINTR).
        handle(sig, on_stop, 0);
    }
    for sig in [
        libc::SIGABRT,
        libc::SIGSEGV,
        libc::SIGBUS,
        libc::SIGILL,
        libc::SIGFPE,
    ] {
        handle(sig, on_fatal, libc::SA_ONSTACK);
    }
}

// ------------------------------------------------------------------ sockets

/// [`Ctl`] over Unix sockets, one connection per command.
pub struct UnixCtl {
    /// camweb's control socket.
    pub camweb: PathBuf,
    /// recorderd's socket.
    pub recorderd: PathBuf,
    /// powerd's socket.
    pub powerd: PathBuf,
    /// The netd feed.
    pub netd: PathBuf,
    /// perfd's socket.
    pub perfd: PathBuf,
    /// dtt-supervisor's control socket.
    pub supervisor: PathBuf,
}

/// Sends one line and reads one JSON line back (2 s timeout).
pub fn request(path: &Path, cmd: &str) -> io::Result<Value> {
    request_within(path, cmd, Duration::from_secs(2))
}

fn request_within(path: &Path, cmd: &str, timeout: Duration) -> io::Result<Value> {
    let mut s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    s.write_all(format!("{cmd}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(s).take(64 * 1024).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(io::Error::other)
}

impl UnixCtl {
    fn path(&self, to: Service) -> &Path {
        match to {
            Service::Camweb => &self.camweb,
            Service::Recorderd => &self.recorderd,
            Service::Powerd => &self.powerd,
            Service::Netd => &self.netd,
            Service::Perfd => &self.perfd,
            Service::Supervisor => &self.supervisor,
        }
    }
}

/// *Forget all* also has netd change the Wi-Fi password: camweb answers within 9 s even when netd
/// does not, and an answer missed would tell the owner the wrong thing.
const FORGET_TIMEOUT: Duration = Duration::from_secs(12);

/// How long [`Ctl::ask`] waits.
const ASK_TIMEOUT: Duration = Duration::from_millis(300);

impl Ctl for UnixCtl {
    fn send(&mut self, to: Service, cmd: &str) -> io::Result<Value> {
        if cmd == "forget-all" {
            return request_within(self.path(to), cmd, FORGET_TIMEOUT);
        }
        request(self.path(to), cmd)
    }

    fn ask(&mut self, to: Service, cmd: &str) -> io::Result<Value> {
        request_within(self.path(to), cmd, ASK_TIMEOUT)
    }
}

/// A `subscribe` connection to a local service (CONTRACTS.md "Local service sockets").
pub struct Feed {
    /// Socket path.
    pub path: PathBuf,
    stream: Option<UnixStream>,
    buf: Vec<u8>,
    retry_at: Instant,
    sections: BTreeSet<String>,
    subscribe: &'static [u8],
}

impl Feed {
    /// A feed that connects on the first [`Feed::poll_connect`].
    pub fn new(path: PathBuf) -> Feed {
        Feed {
            path,
            stream: None,
            buf: Vec::new(),
            retry_at: Instant::now(),
            sections: BTreeSet::new(),
            subscribe: b"subscribe\n",
        }
    }

    /// perfd's feed: `subscribe live`, which adds `sample` lines (API.md §17.2).
    pub fn live(path: PathBuf) -> Feed {
        Feed {
            subscribe: b"subscribe live\n",
            ..Feed::new(path)
        }
    }

    fn poll_connect(&mut self) {
        if self.stream.is_some() || Instant::now() < self.retry_at {
            return;
        }
        self.retry_at = Instant::now() + Duration::from_secs(2);
        if let Ok(mut s) = UnixStream::connect(&self.path)
            && s.write_all(self.subscribe).is_ok()
            && s.set_nonblocking(true).is_ok()
        {
            self.stream = Some(s);
        }
    }

    fn fd(&self) -> Option<libc::c_int> {
        self.stream.as_ref().map(|s| s.as_raw_fd())
    }

    /// Reads what is available; returns parsed messages. On EOF, the sections this feed provided
    /// are forgotten (stale values must not stay on screen).
    fn read(&mut self, shell: &mut Shell, now: Now) {
        let Some(s) = self.stream.as_mut() else {
            return;
        };
        let mut chunk = [0u8; 4096];
        let closed = loop {
            match s.read(&mut chunk) {
                Ok(0) => break true,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break false,
                Err(_) => break true,
            }
            if self.buf.len() > 256 * 1024 {
                break true;
            }
        };
        while let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            match v["type"].as_str() {
                Some("snapshot") | Some("state") => {
                    if let Some(m) = v["data"].as_object() {
                        self.sections.extend(m.keys().cloned());
                    }
                    shell.on_status(&v["data"], now);
                }
                Some("event") => shell.on_event(&v["data"], now),
                Some("sample") => shell.on_perf_sample(&v["data"], now),
                _ => {}
            }
        }
        if closed {
            self.stream = None;
            self.buf.clear();
            for k in std::mem::take(&mut self.sections) {
                shell.forget(&k);
            }
            shell.render();
        }
    }
}

// ------------------------------------------------------------------ shell socket

/// The shell's own socket (CONTRACTS "shell socket", `src/shell/remote.rs`): camweb forwards
/// the app's display settings here, so `/data/shell.json` keeps one writer and a change shows
/// at once. Mode 0660 with the group `dtt-ctl` when it exists: camweb runs in that group, the
/// shell as root.
pub struct CtlServer {
    listener: UnixListener,
}

/// The group that may use the shell socket (camweb's, services.toml).
pub const SOCKET_GROUP: &str = "dtt-ctl";

/// The gid of `name` in an `/etc/group` text.
pub fn group_id(groups: &str, name: &str) -> Option<libc::gid_t> {
    groups.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next()? == name).then_some(())?;
        f.nth(1)?.trim().parse().ok()
    })
}

impl CtlServer {
    /// Binds `path` (a stale socket file is replaced).
    pub fn bind(path: &Path) -> io::Result<CtlServer> {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
        let groups = std::fs::read_to_string("/etc/group").unwrap_or_default();
        if let Some(gid) = group_id(&groups, SOCKET_GROUP)
            && let Ok(c) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        {
            // SAFETY: chown(2) on the socket file just created; the owner stays.
            unsafe { libc::chown(c.as_ptr(), libc::uid_t::MAX, gid) };
        }
        listener.set_nonblocking(true)?;
        Ok(CtlServer { listener })
    }

    fn fd(&self) -> libc::c_int {
        self.listener.as_raw_fd()
    }

    /// Answers every waiting connection: one line in (at most 256 bytes, 200 ms), one JSON
    /// line out. The loop is single-threaded, so a silent client costs at most 200 ms.
    pub fn serve(&self, shell: &mut Shell, now: Now) {
        while let Ok((s, _)) = self.listener.accept() {
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = s.set_write_timeout(Some(Duration::from_millis(200)));
            let mut line = String::new();
            if BufReader::new(&s).take(256).read_line(&mut line).is_err() {
                continue;
            }
            let reply = shell.on_ctl(line.trim(), now);
            let _ = (&s).write_all(format!("{reply}\n").as_bytes());
        }
    }
}

// ------------------------------------------------------------------ loop

/// Paths and options for [`run`].
#[derive(Clone, Debug)]
pub struct Config {
    /// Frame buffer.
    pub fb: PathBuf,
    /// Input device name.
    pub keys_device: String,
    /// camweb display file.
    pub display_file: PathBuf,
    /// camweb control socket.
    pub camweb_ctl: PathBuf,
    /// recorderd socket (proposed).
    pub recorderd: PathBuf,
    /// powerd socket.
    pub powerd: PathBuf,
    /// netd socket (proposed; `wifi` section).
    pub netd: PathBuf,
    /// perfd socket (Performance mode).
    pub perfd: PathBuf,
    /// The supervisor's control socket (`status`: cardv stopped for a test, switch boots).
    pub supervisor: PathBuf,
    /// speedcamd's feed (`speedcam` section: the camera-ahead badge).
    pub speedcam: PathBuf,
    /// The navigation add-on's program (docs/NAVIGATION.md "An add-on"): there or not.
    pub navd_file: PathBuf,
    /// Settings file.
    pub settings: PathBuf,
    /// The zone file camweb keeps (CONTRACTS "Camera clock"; read every 2 s).
    pub zone_file: PathBuf,
    /// The owner's start picture ([`crate::startpic`]), which camweb keeps.
    pub start_picture: PathBuf,
    /// The language pack ([`crate::pack`]), which camweb keeps.
    pub language_pack: PathBuf,
    /// The shell's own socket (the app's display settings through camweb).
    pub socket: PathBuf,
    /// Frame buffer format.
    pub format: PixelFormat,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            fb: "/dev/fb0".into(),
            keys_device: "adc-keys".into(),
            display_file: "/tmp/camweb-display.json".into(),
            camweb_ctl: "/tmp/camweb.ctl".into(),
            recorderd: "/tmp/recorderd.sock".into(),
            powerd: "/tmp/powerd.sock".into(),
            netd: "/tmp/netd.sock".into(),
            perfd: "/tmp/perfd.sock".into(),
            supervisor: "/run/dtt/supervisor.sock".into(),
            speedcam: "/tmp/speedcam.sock".into(),
            navd_file: dtt_navd::client::installed_file("/pkg".as_ref()),
            settings: "/data/shell.json".into(),
            zone_file: "/data/camweb/utc_offset_s".into(),
            start_picture: "/data/camweb/start-picture.bin".into(),
            language_pack: "/data/camweb/language.dttlang".into(),
            socket: "/tmp/shell.sock".into(),
            format: PixelFormat::Argb4444,
        }
    }
}

fn now(start: Instant) -> Now {
    let unix_s = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    Now {
        mono_ms: start.elapsed().as_millis() as u64,
        unix_s,
    }
}

/// How often the zone file is read (a phone's change shows within this).
const ZONE_POLL: Duration = Duration::from_secs(2);

/// The zone file's offset (seconds east of UTC, within ±14 h), if there is a valid one.
///
/// The directory is camweb's and the shell runs as root: a FIFO, a device or a link planted
/// there must not stop the screen or feed it without end, so only a regular file is read, and
/// at most 32 bytes of it.
pub fn read_zone(path: &std::path::Path) -> Option<i64> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    f.take(32).read_to_string(&mut text).ok()?;
    parse_zone(&text)
}

/// The zone file's text as an offset (dtt-core's `clock::parse_offset`, which the shell does not
/// link).
pub fn parse_zone(text: &str) -> Option<i64> {
    text.trim()
        .parse::<i64>()
        .ok()
        .filter(|o| o.abs() <= 14 * 3600)
}

/// How often the supervisor's `status` is read.
const SUPERVISOR_POLL: Duration = Duration::from_secs(3);

/// Seconds since boot (`/proc/uptime`).
fn boot_uptime_s() -> Option<u64> {
    let t = std::fs::read_to_string("/proc/uptime").ok()?;
    t.split('.').next()?.trim().parse().ok()
}

fn file_stamp(p: &Path) -> Option<(SystemTime, u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::metadata(p).ok()?;
    Some((m.modified().ok()?, m.len(), m.ino()))
}

/// The camera main loop: one thread, `poll(2)` on keys and feeds, timers from the controller.
pub fn run(cfg: Config) -> io::Result<()> {
    let start = Instant::now();
    let start_mono = mono_ms();
    let settings = Settings::load(&cfg.settings);
    let keymap = settings.keymap.clone();
    let backlight = settings.backlight.clone().map(PathBuf::from);
    let display = FbDisplay::open(&cfg.fb, cfg.format, backlight)?;
    let ctl = UnixCtl {
        camweb: cfg.camweb_ctl.clone(),
        recorderd: cfg.recorderd.clone(),
        powerd: cfg.powerd.clone(),
        netd: cfg.netd.clone(),
        perfd: cfg.perfd.clone(),
        supervisor: cfg.supervisor.clone(),
    };
    crate::i18n::keep_in(&cfg.language_pack);
    match crate::i18n::reload(settings.language) {
        Err(why) if why != crate::i18n::NO_FILE => eprintln!("shell: language pack: {why}"),
        _ => {}
    }
    let mut shell = Shell::new(
        Box::new(display),
        Box::new(ctl),
        settings,
        Some(cfg.settings.clone()),
    );
    shell.set_clock(move || now(start).mono_ms);
    // The key device, and whether its events carry the time `start_mono` is on.
    let mut keys: Option<(File, bool)> = None;
    let mut keys_retry = Instant::now();
    let mut feeds: Vec<Feed> = [&cfg.powerd, &cfg.recorderd, &cfg.netd, &cfg.speedcam]
        .into_iter()
        .map(|p| Feed::new(p.clone()))
        .collect();
    feeds.push(Feed::live(cfg.perfd.clone()));
    // Without its socket the screen still works; only the app cannot change its settings.
    let ctl_server = CtlServer::bind(&cfg.socket)
        .inspect_err(|e| eprintln!("shell: socket {}: {e}", cfg.socket.display()))
        .ok();
    let mut df_stamp = None;
    let mut df_check = Instant::now();
    let mut sup_check = Instant::now();
    // The map drawer: a thread that sleeps until the map screen asks for a picture, and then
    // asks navd.
    match crate::mapview::Engine::threaded(
        crate::mapview::Navd::camera(Some(cfg.supervisor.clone())),
        // The route being driven (speedcamd, `speedcam::guide`): the phone's, or the one found
        // after a wrong turn.
        crate::mapview::RouteAt::File("/tmp/nav-follow/route.bin".into()),
    ) {
        Ok(e) => shell.set_map_engine(e),
        Err(e) => eprintln!("shell: map thread: {e}"),
    }
    shell.set_utc_offset(read_zone(&cfg.zone_file));
    let mut zone_check = Instant::now() + ZONE_POLL;
    // The boot screen's time runs from before the read: a picture never makes it longer.
    let begun = now(start);
    shell.set_start_picture(crate::startpic::StartPicture::read(&cfg.start_picture));
    shell.show_boot(begun);
    shell.on_timer(now(start));
    let mut evbuf = vec![0u8; EVENT_SIZE * 32];
    loop {
        // SIGTERM (the supervisor's stop) and friends: the caller clears the overlay.
        if stop_requested() {
            return Ok(());
        }
        // Gestures, control calls, panel on/off and errors: to the service log (the debug
        // image copies it to the SD card), so a bench test can see what the screen did.
        for l in shell.log.drain(..) {
            eprintln!("shell: {l}");
        }
        if keys.is_none() && Instant::now() >= keys_retry {
            keys_retry = Instant::now() + Duration::from_secs(5);
            keys = find_input(&cfg.keys_device).and_then(|p| {
                OpenOptions::new()
                    .read(true)
                    .custom_flags_nonblock()
                    .open(p)
                    .ok()
                    .map(|f| {
                        let timed = monotonic_events(&f);
                        (f, timed)
                    })
            });
        }
        for f in feeds.iter_mut() {
            f.poll_connect();
        }
        let mut fds: Vec<libc::pollfd> = Vec::new();
        if let Some((k, _)) = &keys {
            fds.push(libc::pollfd {
                fd: k.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        for f in &feeds {
            if let Some(fd) = f.fd() {
                fds.push(libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
        }
        if let Some(c) = &ctl_server {
            fds.push(libc::pollfd {
                fd: c.fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let t = now(start);
        let wait = shell.next_deadline().saturating_sub(t.mono_ms).min(500) as libc::c_int;
        // SAFETY: `fds` is a live array of pollfd.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        let t = now(start);
        if let Some((k, timed)) = keys.as_mut() {
            match k.read(&mut evbuf) {
                Ok(0) => keys = None,
                Ok(n) => {
                    for (ms, ty, code, value) in parse_events(&evbuf[..n]) {
                        if ty != EV_KEY || value == 2 {
                            continue;
                        }
                        if let Some((_, key)) = keymap.iter().find(|(c, _)| *c == code) {
                            // When it happened: this loop may have been waiting for a reply.
                            let at = if *timed {
                                ms.saturating_sub(start_mono)
                            } else {
                                t.mono_ms
                            };
                            shell.on_key_at(*key, value == 1, at, t);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => keys = None,
            }
        }
        for f in feeds.iter_mut() {
            f.read(&mut shell, t);
        }
        if let Some(c) = &ctl_server {
            c.serve(&mut shell, t);
        }
        if Instant::now() >= df_check {
            // camweb rewrites the file every second while a window is open.
            df_check = Instant::now() + Duration::from_millis(250);
            let st = file_stamp(&cfg.display_file);
            if st != df_stamp {
                df_stamp = st;
                let df = std::fs::read_to_string(&cfg.display_file)
                    .ok()
                    .and_then(|t| DisplayFile::parse(&t))
                    .unwrap_or_default();
                shell.on_display_file(df, t);
            }
        }
        if Instant::now() >= zone_check {
            zone_check = Instant::now() + ZONE_POLL;
            shell.set_utc_offset(read_zone(&cfg.zone_file));
        }
        if Instant::now() >= sup_check {
            sup_check = Instant::now() + SUPERVISOR_POLL;
            shell.set_navigation(cfg.navd_file.is_file());
            // No supervisor (the simulator, a bench run): nothing changes.
            if let Ok(st) = request(&cfg.supervisor, r#"{"op":"status"}"#) {
                shell.on_supervisor(&st, boot_uptime_s(), t);
            }
        }
        shell.on_timer(t);
    }
}

trait NonBlock {
    fn custom_flags_nonblock(&mut self) -> &mut Self;
}

impl NonBlock for OpenOptions {
    fn custom_flags_nonblock(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt as _;
        self.custom_flags(libc::O_NONBLOCK)
    }
}

/// Key for a code in a keymap (tests and tools).
pub fn map_key(keymap: &[(u16, Key)], code: u16) -> Option<Key> {
    keymap.iter().find(|(c, _)| *c == code).map(|(_, k)| *k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_the_kernel_abi() {
        assert_eq!(std::mem::size_of::<VarInfo>(), 160);
        let long = std::mem::size_of::<libc::c_ulong>();
        // id 16, smem_start, 4×u32, 3×u16 + pad, u32, mmio_start, 2×u32, u16 + 2×u16
        let fix = if long == 4 { 68 } else { 80 };
        assert_eq!(std::mem::size_of::<FixInfo>(), fix);
    }

    /// Counts what [`FbDisplay::present`] would convert.
    struct Counting {
        prev: Vec<Rect>,
        /// Converted, and what two passes over both frames' damage would convert.
        px: std::rc::Rc<std::cell::Cell<(i64, i64)>>,
    }

    impl Display for Counting {
        fn present(&mut self, _: &Canvas, damage: &[Rect]) -> io::Result<()> {
            let area = |r: &[Rect]| {
                r.iter()
                    .map(|r| i64::from(r.w) * i64::from(r.h))
                    .sum::<i64>()
            };
            let all = back_page_damage(damage, &self.prev);
            for r in damage.iter().chain(&self.prev) {
                for (x, y) in [(r.x, r.y), (r.right() - 1, r.bottom() - 1)] {
                    let p = Rect::new(x, y, 1, 1);
                    assert!(
                        all.iter().any(|a| a.intersect(&p) == p),
                        "{r:?} not covered"
                    );
                }
            }
            let (a, b) = self.px.get();
            self.px
                .set((a + area(&all), b + area(damage) + area(&self.prev)));
            self.prev = damage.to_vec();
            Ok(())
        }
        fn set_power(&mut self, _: bool) -> io::Result<()> {
            Ok(())
        }
        fn set_dim(&mut self, _: bool) -> io::Result<()> {
            Ok(())
        }
    }

    /// The Speed view with the speed changing every second: the same digits change each time,
    /// and are converted once per frame, not once per page they were missed on.
    #[test]
    fn a_frame_converts_repeated_damage_once() {
        use crate::sim::{FakeCtl, Fakes};
        let px = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
        let fakes = std::rc::Rc::new(std::cell::RefCell::new(Fakes::default()));
        let mut shell = Shell::new(
            Box::new(Counting {
                prev: Vec::new(),
                px: px.clone(),
            }),
            Box::new(FakeCtl(fakes)),
            Settings {
                driving_view: crate::model::DrivingView::Speed,
                ..Settings::default()
            },
            None,
        );
        for s in 0..20u64 {
            let t = Now {
                mono_ms: s * 1000,
                unix_s: 1_797_643_900 + s as i64,
            };
            let gps = serde_json::json!({"gps": {"fix": "3d", "speed_mps": 10.0 + s as f64}});
            shell.on_status(&gps, t);
            shell.on_timer(t);
        }
        let (once, twice) = px.get();
        assert!(once * 10 <= twice * 6, "{once} px of {twice}");
    }

    #[test]
    fn the_zone_file_is_a_small_regular_file_or_nothing() {
        let dir = std::env::temp_dir().join(format!("shell-zone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("utc_offset_s");
        assert_eq!(read_zone(&p), None);
        std::fs::write(&p, "19800\n").unwrap();
        assert_eq!(read_zone(&p), Some(19_800));
        let link = dir.join("link");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert_eq!(read_zone(&link), None, "a link");
        std::fs::write(&p, format!("19800{}1", " ".repeat(64 * 1024))).unwrap();
        assert_eq!(read_zone(&p), Some(19_800), "the rest is not read");
        // A FIFO nobody writes to: the open must not wait for a writer.
        let fifo = dir.join("fifo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(read_zone(&fifo)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_input_events() {
        let mut raw = vec![0u8; EVENT_SIZE * 2];
        let l = std::mem::size_of::<libc::c_long>();
        let t = 2 * l;
        raw[..l].copy_from_slice(&(61 as libc::c_long).to_ne_bytes());
        raw[l..t].copy_from_slice(&(250_900 as libc::c_long).to_ne_bytes());
        raw[t..t + 2].copy_from_slice(&1u16.to_ne_bytes());
        raw[t + 2..t + 4].copy_from_slice(&60u16.to_ne_bytes());
        raw[t + 4..t + 8].copy_from_slice(&1i32.to_ne_bytes());
        let ev = parse_events(&raw);
        assert_eq!(ev[0], (61_250, 1, 60, 1));
        assert_eq!(ev[1], (0, 0, 0, 0));
        assert_eq!(map_key(&Settings::default().keymap, 103), Some(Key::K2));
        // The camera's buttons, left to right, then power (docs/CAMERA-ISSUES.md U3).
        let km = Settings::default().keymap;
        let order: Vec<Option<Key>> = [139, 103, 108, 28, 116]
            .iter()
            .map(|c| map_key(&km, *c))
            .collect();
        assert_eq!(
            order,
            [Key::K1, Key::K2, Key::K3, Key::K4, Key::Power]
                .map(Some)
                .to_vec()
        );
        assert!(input_name_matches("soc:adc-keys\n", "adc-keys"));
        assert!(input_name_matches("adc-keys", "adc-keys"));
        assert!(!input_name_matches("soc:adc-keys-extra", "adc-keys"));
        assert!(!input_name_matches("gpio-keys", "adc-keys"));
    }

    #[test]
    fn unix_ctl_round_trip() {
        let dir = std::env::temp_dir().join(format!("shell-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("c.sock");
        let _ = std::fs::remove_file(&p);
        let l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        let th = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            assert_eq!(line, "clients\n");
            (&s).write_all(b"{\"ok\":true,\"clients\":[]}\n").unwrap();
        });
        let v = request(&p, "clients").unwrap();
        assert_eq!(v["ok"], true);
        th.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A busy recorder costs a question that can wait 300 ms, not the 2 s of a command.
    #[test]
    fn ask_gives_up_early() {
        let dir = std::env::temp_dir().join(format!("shell-ask-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("r.sock");
        let _ = std::fs::remove_file(&p);
        let _silent = std::os::unix::net::UnixListener::bind(&p).unwrap();
        let mut ctl = UnixCtl {
            camweb: p.clone(),
            recorderd: p.clone(),
            powerd: p.clone(),
            netd: p.clone(),
            perfd: p.clone(),
            supervisor: p.clone(),
        };
        let t = Instant::now();
        assert!(ctl.ask(Service::Recorderd, "video front").is_err());
        let took = t.elapsed();
        assert!(
            took >= ASK_TIMEOUT && took < Duration::from_millis(1500),
            "{took:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_socket_round_trip() {
        use crate::sim::{FakeCtl, Fakes, MemDisplay};
        assert_eq!(
            group_id("root:x:0:\ndtt-ctl:x:1007:camweb,updater\n", "dtt-ctl"),
            Some(1007)
        );
        assert_eq!(group_id("dtt-ctl-old:x:5:\n", "dtt-ctl"), None);
        let dir = std::env::temp_dir().join(format!("shell-sock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("shell.sock");
        std::fs::write(&p, b"stale").unwrap();
        let server = CtlServer::bind(&p).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o660);
        }
        let (d, _panel) = MemDisplay::new(PixelFormat::Argb4444);
        let fakes = std::rc::Rc::new(std::cell::RefCell::new(Fakes::default()));
        let mut shell = Shell::new(
            Box::new(d),
            Box::new(FakeCtl(fakes)),
            Settings::default(),
            None,
        );
        // Nobody waiting: returns at once.
        server.serve(&mut shell, Now::default());
        let q = p.clone();
        let th = std::thread::spawn(move || {
            let a = request(&q, "setting driving_keys shown").unwrap();
            let b = request(&q, "settings").unwrap();
            (a, b)
        });
        let until = Instant::now() + Duration::from_secs(5);
        while !th.is_finished() && Instant::now() < until {
            server.serve(&mut shell, Now::default());
            std::thread::sleep(Duration::from_millis(5));
        }
        let (a, b) = th.join().unwrap();
        assert_eq!(a, serde_json::json!({"ok": true}));
        assert_eq!(b["values"]["driving_keys"], "shown");
        assert_eq!(
            shell.settings.driving_keys,
            crate::model::DrivingKeys::Shown
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// camweb waits for netd before it answers `forget-all`: longer than for other commands.
    #[test]
    fn forget_all_waits_for_a_late_answer() {
        let dir = std::env::temp_dir().join(format!("shell-forget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("c.sock");
        let _ = std::fs::remove_file(&p);
        let l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        let th = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            assert_eq!(line, "forget-all\n");
            std::thread::sleep(Duration::from_millis(3_500));
            let _ = (&s).write_all(b"{\"ok\":true,\"revoked\":1,\"rotated\":true}\n");
        });
        let mut ctl = UnixCtl {
            camweb: p,
            recorderd: PathBuf::new(),
            powerd: PathBuf::new(),
            netd: PathBuf::new(),
            perfd: PathBuf::new(),
            supervisor: PathBuf::new(),
        };
        let v = ctl.send(Service::Camweb, "forget-all").unwrap();
        assert_eq!(v["rotated"], true);
        th.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn feed_merges_sections_and_forgets_them_when_the_service_goes() {
        use crate::sim::{FakeCtl, Fakes, MemDisplay};
        let dir = std::env::temp_dir().join(format!("shell-feed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("p.sock");
        let _ = std::fs::remove_file(&p);
        let l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let th = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            assert_eq!(line, "subscribe\n");
            // The shape powerd sends (powerd/README.md).
            (&s).write_all(br#"{"type":"snapshot","data":{"thermal":{"step":2,"step_name":"hot","battery_c":79.0,"actions":["screen_dim","live_off","downloads_paused"]},"power":{"source":"acc","acc":true,"parking":false,"battery":{"mv":4100,"charging":true}}}}"#).unwrap();
            (&s).write_all(b"\n").unwrap();
            rx.recv().unwrap();
        });
        let (d, _panel) = MemDisplay::new(PixelFormat::Argb4444);
        let fakes = std::rc::Rc::new(std::cell::RefCell::new(Fakes::default()));
        let mut shell = Shell::new(
            Box::new(d),
            Box::new(FakeCtl(fakes)),
            Settings::default(),
            None,
        );
        let mut f = Feed::new(p.clone());
        f.poll_connect();
        std::thread::sleep(Duration::from_millis(100));
        f.read(&mut shell, Now::default());
        assert_eq!(shell.status.thermal.as_ref().map(|t| t.step), Some(2));
        // powerd goes away: the next read sees EOF and forgets its sections.
        tx.send(()).unwrap();
        th.join().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        f.read(&mut shell, Now::default());
        assert!(shell.status.thermal.is_none() && shell.status.power.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
