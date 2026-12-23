//! The GPS mux runtime (API.md §17.8, DECISIONS D20). It runs as a thread of `cardv-wrapper`,
//! cardv's parent, so the pty cardv reads lives exactly as long as cardv (cardv has
//! `PR_SET_PDEATHSIG`), and a crash of the Performance daemon never takes cardv's GPS away.
//!
//! Setup, before cardv starts ([`setup`]):
//! 1. `/dev/ttyS3` (the GPS UART) is renamed to `/dev/dtt-gps-uart`;
//! 2. the mux opens it raw at 9600 8N1, the chip's speed after power-on;
//! 3. a pty is created, its slave set raw and kept open;
//! 4. `/dev/ttyS3` becomes a symbolic link to the pty slave (atomic rename).
//!
//! Any failure undoes the steps and leaves the real UART to cardv ([`Mode::Direct`]): cardv
//! records as before, Performance mode has no GPS. A restart that finds the link and the moved
//! node reuses the node. [`restore`] puts the node back.
//!
//! The loop ([`Mux::step`]): chip lines go to every `subscribe`d socket client in full and to
//! cardv decimated to 2 Hz ([`crate::mux::Decimator`]); cardv's writes go to the chip through
//! [`crate::mux::CardvFilter`]. Writes to cardv never block: when its pty is full the bytes
//! are dropped (cardv may not be reading yet).
//!
//! Line speed (camera, lab15): the chip starts at 9600 baud. cardv sends `$PCAS01,5` soon
//! after it starts and then expects 115200; on its pty the speed means nothing, so the mux
//! forwards the command at the old speed, waits until it is out, and switches the UART
//! ([`crate::mux::pcas01_baud`]). When no line with a good checksum has come for 3 s, the mux
//! tries the other of 9600 and 115200 (a chip left at 115200 by an earlier run).
//!
//! Socket `/tmp/gps.sock`: mode 0660 group [`SOCKET_GROUP`] when the system has that group
//! (the camera image: speedcamd reads the GPS as its own user, without root), else 0600. One
//! command per line:
//! - `subscribe`: `{"ok":true}`, then every NMEA line as it arrives (lines start with `$`);
//! - `rate 2|5|10`: a lease on the fix rate held by this connection (the chip runs at the
//!   highest lease, 2 Hz without one; a closed connection drops its lease);
//! - `rate 20 gps` / `rate 25 gps`: the "GPS only, high rate" profile as a lease. While the
//!   highest lease is one of these, the chip gets `$PCAS03` with a trimmed sentence set, GPS
//!   only (`$PCAS04,1`) and the rate; when it goes, the rate, cardv's sentence set and the
//!   constellation mode are put back. Refused below 115200 baud (the line cannot carry it).
//!   Above 10 Hz is not documented for the chip ([`crate::mux::HIGH_RATES_HZ`]): `measured_hz`
//!   in `status` says what it really does;
//! - `mode 1..7|chip`: the constellation mode (`$PCAS04`, never saved to the chip's flash). It
//!   stays until changed or the mux stops; `chip` puts back the power-on mode. Sent again when
//!   the chip seems to have reset;
//! - `status`: `{"ok":true,"data":{…}}`.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::mux::{
    CARDV_SENTENCES, CHIP_MODE, CardvFilter, CardvWrite, Decimator, HIGH_RATE_MODE,
    HIGH_RATE_SENTENCES, LineSplitter, is_high_rate, mode_command, not_ours, own_sentences,
    pcas01_baud, rate_command,
};
use crate::nmea;

/// The group given read and write on the socket, when `/etc/group` has it.
pub const SOCKET_GROUP: &str = "gps";

const MAX_CLIENTS: usize = 8;
const MAX_OUT: usize = 64 * 1024;
const DEFAULT_HZ: u32 = 2;
/// The chip's line speed after power-on.
pub const START_BAUD: u32 = 9600;
/// No good line for this long: try the other speed.
const AUTOBAUD_S: f64 = 3.0;

fn speed(baud: u32) -> Option<libc::speed_t> {
    Some(match baud {
        4800 => libc::B4800,
        9600 => libc::B9600,
        19200 => libc::B19200,
        38400 => libc::B38400,
        57600 => libc::B57600,
        115200 => libc::B115200,
        _ => return None,
    })
}

/// Paths of the mux.
#[derive(Debug, Clone)]
pub struct Config {
    /// The node cardv opens (`/dev/ttyS3`).
    pub uart: PathBuf,
    /// Where the real node is moved (`/dev/dtt-gps-uart`).
    pub moved: PathBuf,
    /// The mux socket (`/tmp/gps.sock`).
    pub socket: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            uart: "/dev/ttyS3".into(),
            moved: "/dev/dtt-gps-uart".into(),
            socket: "/tmp/gps.sock".into(),
        }
    }
}

/// How cardv gets its GPS.
#[derive(Debug)]
pub enum Mode {
    /// Through the mux's pty.
    Pty(Pty),
    /// Straight from the UART (setup failed; the reason).
    Direct(String),
}

/// The open ends of the shared GPS.
#[derive(Debug)]
pub struct Pty {
    /// The real UART.
    pub uart: File,
    /// The pty master (the mux writes cardv's NMEA here).
    pub master: File,
    /// The pty slave, kept open so the master never sees a hang-up when cardv reopens it.
    pub slave: File,
    /// The slave's path (what `/dev/ttyS3` points to).
    pub slave_path: PathBuf,
}

fn last_os(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

/// Puts a tty in raw mode; `baud` sets the line speed (ignored by ptys).
pub fn make_raw(f: &File, baud: Option<libc::speed_t>) -> io::Result<()> {
    // SAFETY: plain termios calls on an open descriptor with a zeroed struct to fill.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(f.as_raw_fd(), &mut t) != 0 {
            return Err(io::Error::last_os_error());
        }
        libc::cfmakeraw(&mut t);
        t.c_cflag |= libc::CLOCAL | libc::CREAD;
        t.c_cc[libc::VMIN] = 0;
        t.c_cc[libc::VTIME] = 0;
        if let Some(b) = baud {
            libc::cfsetispeed(&mut t, b);
            libc::cfsetospeed(&mut t, b);
        }
        if libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &t) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Opens a tty nonblocking.
pub fn open_tty(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(path)
}

/// A new pty: `(master, slave, slave path)`, both ends nonblocking and raw.
pub fn open_pty() -> Result<(File, File, PathBuf), String> {
    // ptsname has one buffer for the process: without the lock two ptys opened at the same
    // moment could get the same path, and then one mux had the other's line.
    static PTSNAME: Mutex<()> = Mutex::new(());
    // SAFETY: posix_openpt returns a new descriptor or -1; ptsname's buffer is copied under the
    // lock, and nothing else here calls it.
    unsafe {
        let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if m < 0 {
            return Err(last_os("posix_openpt"));
        }
        let master = File::from_raw_fd(m);
        if libc::grantpt(m) != 0 {
            return Err(last_os("grantpt"));
        }
        if libc::unlockpt(m) != 0 {
            return Err(last_os("unlockpt"));
        }
        let path = {
            let _one = PTSNAME.lock().unwrap_or_else(|e| e.into_inner());
            let p = libc::ptsname(m);
            if p.is_null() {
                return Err(last_os("ptsname"));
            }
            PathBuf::from(std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
        };
        let flags = libc::fcntl(m, libc::F_GETFL);
        libc::fcntl(m, libc::F_SETFL, flags | libc::O_NONBLOCK);
        let slave = open_tty(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        make_raw(&slave, None).map_err(|e| format!("slave raw: {e}"))?;
        Ok((master, slave, path))
    }
}

/// Setup steps 1–4 (module documentation), undone on failure.
pub fn setup(cfg: &Config) -> Mode {
    match try_setup(cfg) {
        Ok(p) => Mode::Pty(p),
        Err(e) => {
            restore(cfg);
            Mode::Direct(e)
        }
    }
}

fn try_setup(cfg: &Config) -> Result<Pty, String> {
    let meta = std::fs::symlink_metadata(&cfg.uart).ok();
    let is_link = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
    if is_link {
        // A previous run's link: the real node must be at `moved`.
        if !cfg.moved.exists() {
            return Err(format!(
                "{} is a link but {} is missing",
                cfg.uart.display(),
                cfg.moved.display()
            ));
        }
    } else if meta.is_some() {
        std::fs::rename(&cfg.uart, &cfg.moved)
            .map_err(|e| format!("move {}: {e}", cfg.uart.display()))?;
    } else if !cfg.moved.exists() {
        return Err(format!("no {}", cfg.uart.display()));
    }
    let uart = open_tty(&cfg.moved).map_err(|e| format!("{}: {e}", cfg.moved.display()))?;
    make_raw(&uart, speed(START_BAUD)).map_err(|e| format!("uart raw: {e}"))?;
    let (master, slave, slave_path) = open_pty()?;
    let tmp = cfg.uart.with_extension("dtt-new");
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&slave_path, &tmp).map_err(|e| format!("symlink: {e}"))?;
    std::fs::rename(&tmp, &cfg.uart).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("link {}: {e}", cfg.uart.display())
    })?;
    Ok(Pty {
        uart,
        master,
        slave,
        slave_path,
    })
}

/// Waits until `f`'s output queue is empty, at most `max` (never blocks for good, as
/// `tcdrain` can on a pty nobody reads), plus the transmitter FIFO's time at `baud`.
pub fn drain(f: &File, baud: u32, max: Duration) {
    let end = Instant::now() + max;
    loop {
        let mut queued: libc::c_int = 0;
        // SAFETY: TIOCOUTQ writes one int, the bytes still queued for output.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), libc::TIOCOUTQ, &mut queued) };
        if r != 0 || queued <= 0 || Instant::now() >= end {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // The queue count leaves out the transmitter's FIFO: give it 32 characters' time
    // (33 ms at 9600 baud, 3 ms at 115200).
    std::thread::sleep(Duration::from_micros(
        320_000_000 / u64::from(baud.max(1200)),
    ));
}

/// Processes with one of `paths` open: `(pid, command name)`.
pub fn fd_holders(paths: &[PathBuf]) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in rd.filter_map(Result::ok) {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
            continue;
        };
        if fds
            .filter_map(Result::ok)
            .filter_map(|f| std::fs::read_link(f.path()).ok())
            .any(|t| paths.contains(&t))
        {
            let comm = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
            out.push((pid, comm.trim().to_string()));
        }
    }
    out
}

/// A mux of its own on the plain UART, with no cardv (`perfd mux`, for checks while cardv is
/// stopped; recorderd does the same in its own process). Refuses while another mux answers on
/// the socket, while anything holds the UART, its moved node or the pty `/dev/ttyS3` points at,
/// and while `/dev/ttyS3` is still a link. Then the chip goes to 115200 baud the way cardv does
/// it: `$PCAS01,5` at 9600 (a chip already at 115200 sees noise and stays), and the UART
/// follows. `$PCAS00` is never sent.
pub fn standalone(cfg: &Config) -> io::Result<Mux> {
    if UnixStream::connect(&cfg.socket).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another GPS mux serves {}", cfg.socket.display()),
        ));
    }
    let mut paths = vec![cfg.uart.clone(), cfg.moved.clone()];
    if let Ok(t) = std::fs::canonicalize(&cfg.uart) {
        paths.push(t);
    }
    let holders = fd_holders(&paths);
    if !holders.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("GPS UART in use: {holders:?}"),
        ));
    }
    if std::fs::symlink_metadata(&cfg.uart)?
        .file_type()
        .is_symlink()
    {
        return Err(io::Error::other(format!(
            "{} is still a link (cardv-wrapper's mux not undone)",
            cfg.uart.display()
        )));
    }
    let mut f = open_tty(&cfg.uart)?;
    make_raw(&f, speed(START_BAUD))?;
    f.write_all(crate::nmea::sentence("PCAS01,5").as_bytes())?;
    drain(&f, START_BAUD, Duration::from_millis(200));
    make_raw(&f, speed(115_200))?;
    let mut mux = Mux::new(f, None, &cfg.socket)?;
    mux.set_baud(115_200);
    Ok(mux)
}

/// Puts the real node back at `/dev/ttyS3` (when it was moved).
pub fn restore(cfg: &Config) {
    let is_link = std::fs::symlink_metadata(&cfg.uart).is_ok_and(|m| m.file_type().is_symlink());
    let missing = std::fs::symlink_metadata(&cfg.uart).is_err();
    if (is_link || missing) && cfg.moved.exists() {
        // rename() replaces the link atomically.
        if let Err(e) = std::fs::rename(&cfg.moved, &cfg.uart) {
            eprintln!("gps mux: restore {}: {e}", cfg.uart.display());
        }
    }
}

struct Client {
    stream: UnixStream,
    inbuf: Vec<u8>,
    out: Vec<u8>,
    subscribed: bool,
    rate: u32,
    dead: bool,
}

impl Client {
    fn send(&mut self, b: &[u8]) {
        if self.out.len() + b.len() > MAX_OUT {
            self.dead = true;
            return;
        }
        self.out.extend_from_slice(b);
    }
}

/// Counters for `status`.
#[derive(Debug, Default, Clone)]
pub struct Stats {
    /// Lines from the chip.
    pub lines: u64,
    /// Lines passed to cardv.
    pub to_cardv: u64,
    /// Lines held back from cardv (decimation).
    pub decimated: u64,
    /// Bytes dropped because cardv's pty was full.
    pub cardv_overflow: u64,
    /// cardv lines forwarded to the chip.
    pub cardv_forwarded: u64,
    /// cardv lines refused.
    pub cardv_refused: u64,
    /// Bad checksums from the chip.
    pub bad_checksums: u64,
    /// UART speed changes (cardv's `$PCAS01` or the 3 s fallback).
    pub baud_changes: u64,
    /// Poll rounds that had something to do (the chip, a client, cardv).
    pub wakeups: u64,
}

/// How long the loop waits after reading the chip before it polls again, so the rest of the
/// epoch's sentences arrive in one read. The UART wakes a reader every 2-3 characters: at
/// 115200 baud and 10 Hz that was about 1,050 wake-ups a second and 25 % of one core on the
/// camera (21 Dec 2026). A 10 Hz burst takes about 25 ms on the wire, so 5 ms makes it about
/// 5 reads. It also adds at most 5 ms to a line's arrival, which perf's fusion takes as part
/// of the GPS delay (the smallest of the last 20); its accelerometer period is 31 ms.
pub const CHIP_BATCH: Duration = Duration::from_millis(5);

/// The same wait while nobody asks for more than 2 Hz ([`Mux::batch`]): nobody times anything
/// then, and a burst every 500 ms is read in 2 or 3 reads. At 115200 baud 25 ms are at most 288
/// bytes, well within the 4 KiB the tty keeps. A command or a new lease waits as long at most.
pub const CHIP_BATCH_IDLE: Duration = Duration::from_millis(25);

/// The mux loop state.
pub struct Mux {
    uart: File,
    master: Option<File>,
    _slave: Option<File>,
    slave_path: Option<PathBuf>,
    listener: UnixListener,
    socket: PathBuf,
    clients: Vec<Client>,
    dec: Decimator,
    filter: CardvFilter,
    split: LineSplitter,
    rate: u32,
    rate_sent: Option<Instant>,
    mode: Option<u8>,
    epochs: std::collections::VecDeque<Instant>,
    last_tod: Option<u32>,
    started: Instant,
    /// The high-rate profile is on.
    high: bool,
    /// Without cardv: a sentence came that the mux's own set leaves out ([`not_ours`]), so the
    /// chip missed the command or has reset; the set and the rate are sent again.
    untrimmed: bool,
    /// cardv's last `$PCAS03` (what to put back after the high-rate profile).
    cardv_sentences: Option<String>,
    baud: u32,
    baud_since: Instant,
    last_good: Option<Instant>,
    /// Counters.
    pub stats: Stats,
    log_budget: u32,
}

/// Gives [`SOCKET_GROUP`] read and write on `socket` when `etc_group` has it (best effort: on
/// failure the socket stays 0600, root only, as before).
fn share_with_group(socket: &Path, etc_group: &str) {
    let Some(gid) = crate::daemon::group_id(etc_group, SOCKET_GROUP) else {
        return;
    };
    let r = std::os::unix::fs::chown(socket, None, Some(gid))
        .and_then(|()| std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o660)));
    if let Err(e) = r {
        eprintln!(
            "gps mux: {} stays 0600 (group {SOCKET_GROUP}: {e})",
            socket.display()
        );
    }
}

impl Mux {
    /// A mux over `pty` (or the UART alone, without cardv, for tools and tests).
    pub fn new(uart: File, pty: Option<(File, File, PathBuf)>, socket: &Path) -> io::Result<Mux> {
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket)?;
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
        share_with_group(
            socket,
            &std::fs::read_to_string("/etc/group").unwrap_or_default(),
        );
        listener.set_nonblocking(true)?;
        let (master, slave, slave_path) = match pty {
            Some((m, s, p)) => (Some(m), Some(s), Some(p)),
            None => (None, None, None),
        };
        let mut m = Mux {
            uart,
            master,
            _slave: slave,
            slave_path,
            listener,
            socket: socket.to_path_buf(),
            clients: Vec::new(),
            dec: Decimator::default(),
            filter: CardvFilter::default(),
            split: LineSplitter::default(),
            rate: 0,
            rate_sent: None,
            mode: None,
            epochs: Default::default(),
            last_tod: None,
            started: Instant::now(),
            high: false,
            untrimmed: false,
            cardv_sentences: None,
            baud: START_BAUD,
            baud_since: Instant::now(),
            last_good: None,
            stats: Stats::default(),
            log_budget: 50,
        };
        // A restarted mux may find the chip at 10 Hz: start from the default.
        m.set_rate(DEFAULT_HZ);
        Ok(m)
    }

    /// From a successful [`setup`].
    pub fn from_pty(p: Pty, socket: &Path) -> io::Result<Mux> {
        Mux::new(p.uart, Some((p.master, p.slave, p.slave_path)), socket)
    }

    fn log(&mut self, msg: &str) {
        if self.log_budget > 0 {
            self.log_budget -= 1;
            eprintln!("gps mux: {msg}");
        }
    }

    fn write_chip(&mut self, cmd: &str) {
        let _ = self.uart.write_all(cmd.as_bytes());
    }

    fn set_rate(&mut self, hz: u32) {
        let Some(cmd) = rate_command(hz) else { return };
        let high = is_high_rate(hz);
        if high {
            // Fewer sentences and one constellation first, then the faster rate. Sent again on
            // every re-send: a chip that lost its rate lost these too.
            self.write_chip(&crate::nmea::sentence(HIGH_RATE_SENTENCES));
            if let Some(m) = mode_command(HIGH_RATE_MODE) {
                self.write_chip(&m);
            }
            self.write_chip(&cmd);
            if !self.high {
                self.log(&format!("high-rate profile on: GPS only, {hz} Hz"));
            }
        } else {
            // Without cardv the sentence set is the mux's own, and it goes with the rate. Fewer
            // sentences before a faster rate, so the line never carries all of them at 10 Hz.
            let own = self.master.is_none();
            if own {
                self.write_chip(&crate::nmea::sentence(&own_sentences(hz)));
            }
            self.write_chip(&cmd);
            if self.high {
                // Slower first, then cardv's sentences and the constellation mode back.
                if !own {
                    let s = self
                        .cardv_sentences
                        .clone()
                        .unwrap_or_else(|| crate::nmea::sentence(CARDV_SENTENCES));
                    self.write_chip(&s);
                }
                if let Some(m) = mode_command(self.mode.unwrap_or(CHIP_MODE)) {
                    self.write_chip(&m);
                }
                self.log(&format!("high-rate profile off: {hz} Hz"));
            } else if let Some(m) = self.mode.and_then(mode_command) {
                // A chip that lost its rate lost its mode too.
                self.write_chip(&m);
            }
        }
        self.high = high;
        self.untrimmed = false;
        self.rate = hz;
        self.rate_sent = Some(Instant::now());
        self.dec.set_rate(hz);
    }

    /// Waits until the UART's output is on the line ([`drain`]).
    fn drain(&self, max: Duration) {
        drain(&self.uart, self.baud, max);
    }

    /// Tells the mux which speed the line is on, for a caller that moved the chip itself before
    /// creating the mux (recorderd sends `$PCAS01,5` at 9600 and opens at 115200; [`Mux::new`]
    /// assumes [`START_BAUD`]). Sets the UART to `baud` (a no-op when it already is) and
    /// restarts the 3 s fallback's clock. Unknown speeds are ignored.
    pub fn set_baud(&mut self, baud: u32) {
        self.switch_baud(baud, "caller");
    }

    /// The UART's speed as the mux set it.
    pub fn baud(&self) -> u32 {
        self.baud
    }

    /// Back to what the chip runs for cardv: the default rate, cardv's sentence set (its last
    /// `$PCAS03`, else the one seen on the camera) and the chip's own constellation mode, then
    /// waits until that is on the line. For a mux that is about to stop.
    pub fn put_back(&mut self) {
        self.write_chip(&rate_command(DEFAULT_HZ).unwrap_or_default());
        let s = self
            .cardv_sentences
            .clone()
            .unwrap_or_else(|| crate::nmea::sentence(CARDV_SENTENCES));
        self.write_chip(&s);
        if let Some(m) = mode_command(CHIP_MODE) {
            self.write_chip(&m);
        }
        self.high = false;
        self.mode = None;
        self.rate = DEFAULT_HZ;
        self.dec.set_rate(DEFAULT_HZ);
        self.drain(Duration::from_millis(200));
        self.log("put back: 2 Hz, cardv's sentences, chip mode");
    }

    /// Switches the UART to `baud` once what was written to it is out.
    fn switch_baud(&mut self, baud: u32, why: &str) {
        let Some(sp) = speed(baud) else { return };
        self.drain(Duration::from_millis(200));
        match make_raw(&self.uart, Some(sp)) {
            Ok(()) => {
                if baud != self.baud {
                    self.stats.baud_changes += 1;
                    self.log(&format!("UART {} -> {baud} baud ({why})", self.baud));
                }
                self.baud = baud;
                self.baud_since = Instant::now();
            }
            Err(e) => self.log(&format!("UART {baud} baud: {e}")),
        }
    }

    /// Fix rate measured over the last 2 s.
    pub fn measured_hz(&self) -> f64 {
        match (self.epochs.front(), self.epochs.back()) {
            (Some(a), Some(b)) if b > a => {
                (self.epochs.len() - 1) as f64 / b.duration_since(*a).as_secs_f64()
            }
            _ => 0.0,
        }
    }

    fn status(&self) -> Value {
        json!({
            "mode": if self.master.is_some() { "pty" } else { "uart_only" },
            "pty": self.slave_path.as_ref().map(|p| p.display().to_string()),
            "rate_hz": self.rate,
            "constellation": self.mode,
            "profile": if self.high { "gps_high_rate" } else { "normal" },
            "measured_hz": (self.measured_hz() * 10.0).round() / 10.0,
            "clients": self.clients.len(),
            "lines": self.stats.lines,
            "wakeups": self.stats.wakeups,
            "to_cardv": self.stats.to_cardv,
            "decimated": self.stats.decimated,
            "cardv_overflow_bytes": self.stats.cardv_overflow,
            "cardv_forwarded": self.stats.cardv_forwarded,
            "cardv_refused": self.stats.cardv_refused,
            "bad_checksums": self.stats.bad_checksums,
            "baud": self.baud,
            "baud_changes": self.stats.baud_changes,
            "uptime_s": self.started.elapsed().as_secs(),
        })
    }

    fn on_chip_line(&mut self, line: &str) {
        self.stats.lines += 1;
        if nmea::checked_body(line).is_none() {
            self.stats.bad_checksums += 1;
        } else {
            self.last_good = Some(Instant::now());
        }
        if self.master.is_none() && not_ours(nmea::kind(line)) {
            self.untrimmed = true;
        }
        // An epoch: an RMC with a new time, or any RMC without one (no fix yet).
        let tod = nmea::time_of_day_ms(line);
        if matches!(nmea::kind(line), Some("RMC")) && (tod.is_none() || self.last_tod != tod) {
            self.last_tod = tod;
            let now = Instant::now();
            self.epochs.push_back(now);
            while self
                .epochs
                .front()
                .is_some_and(|a| now.duration_since(*a).as_secs_f64() > 2.0)
            {
                self.epochs.pop_front();
            }
        }
        let mut bytes = Vec::with_capacity(line.len() + 2);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        for c in self.clients.iter_mut().filter(|c| c.subscribed) {
            c.send(&bytes);
        }
        if let Some(m) = self.master.as_mut() {
            if self.dec.pass(line) {
                self.stats.to_cardv += 1;
                let mut b = line.as_bytes().to_vec();
                b.extend_from_slice(b"\r\n");
                match m.write(&b) {
                    Ok(n) if n == b.len() => {}
                    Ok(n) => self.stats.cardv_overflow += (b.len() - n) as u64,
                    Err(_) => self.stats.cardv_overflow += b.len() as u64,
                }
            } else {
                self.stats.decimated += 1;
            }
        }
    }

    fn command(&mut self, i: usize, line: &str) -> Value {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        match verb {
            "subscribe" => {
                self.clients[i].subscribed = true;
                json!({"ok": true})
            }
            "rate" => {
                let (n, profile) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
                match (n.parse::<u32>(), profile) {
                    (Ok(0), "") => {
                        self.clients[i].rate = 0;
                        json!({"ok": true})
                    }
                    (Ok(hz), "") if crate::mux::RATES_HZ.contains(&hz) => {
                        self.clients[i].rate = hz;
                        json!({"ok": true})
                    }
                    (Ok(hz), "gps") if is_high_rate(hz) => {
                        if self.baud < 115_200 {
                            json!({"ok": false, "error": format!("the line is at {} baud", self.baud)})
                        } else {
                            self.clients[i].rate = hz;
                            json!({"ok": true})
                        }
                    }
                    (Ok(hz), "") if is_high_rate(hz) => {
                        json!({"ok": false, "error": format!("{hz} Hz is GPS only: rate {hz} gps")})
                    }
                    _ => json!({"ok": false, "error": "rate 0|2|5|10, or rate 20|25 gps"}),
                }
            }
            "mode" => {
                let n = match rest.trim() {
                    "chip" => Some(crate::mux::CHIP_MODE),
                    r => r.parse::<u8>().ok().filter(|n| (1..=7).contains(n)),
                };
                match n.and_then(crate::mux::mode_command) {
                    Some(cmd) => {
                        self.mode = (rest.trim() != "chip").then_some(n.unwrap_or(0));
                        if self.high {
                            // GPS only until the high-rate profile ends; then this mode.
                            json!({"ok": true, "deferred": "high rate"})
                        } else {
                            let _ = self.uart.write_all(cmd.as_bytes());
                            self.log(&format!("constellation mode {}", rest.trim()));
                            json!({"ok": true})
                        }
                    }
                    None => json!({"ok": false, "error": "mode must be 1-7 or chip"}),
                }
            }
            "pcas" => match crate::mux::probe_command(rest.trim()) {
                Some(cmd) => {
                    let _ = self.uart.write_all(cmd.as_bytes());
                    self.log(&format!("probe {}", rest.trim()));
                    json!({"ok": true})
                }
                None => json!({"ok": false, "error": "pcas PCAS06,<0-9> | PCAS04,<1-15>"}),
            },
            "status" => json!({"ok": true, "data": self.status()}),
            _ => json!({"ok": false, "error": "unknown command"}),
        }
    }

    /// One poll round (at most `timeout_ms`). Returns whether the chip had data: a loop then
    /// waits [`Mux::batch`] before the next round.
    pub fn step(&mut self, timeout_ms: i32) -> bool {
        let mut fds = vec![
            libc::pollfd {
                fd: self.uart.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        if let Some(m) = &self.master {
            fds.push(libc::pollfd {
                fd: m.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let base = fds.len();
        for c in &self.clients {
            let mut ev = libc::POLLIN;
            if !c.out.is_empty() {
                ev |= libc::POLLOUT;
            }
            fds.push(libc::pollfd {
                fd: c.stream.as_raw_fd(),
                events: ev,
                revents: 0,
            });
        }
        // SAFETY: fds is a valid array of pollfd for the duration of the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if n < 0 {
            return false;
        }
        if n > 0 {
            self.stats.wakeups += 1;
        }
        // Chip.
        let chip = fds[0].revents != 0;
        if chip {
            let mut buf = [0u8; 2048];
            loop {
                match self.uart.read(&mut buf) {
                    Ok(0) => break,
                    Ok(k) => {
                        let mut lines = Vec::new();
                        self.split.push(&buf[..k], |l| lines.push(l.to_string()));
                        for l in lines {
                            self.on_chip_line(&l);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        // cardv's writes.
        if base == 3 && fds[2].revents != 0 {
            let mut buf = [0u8; 512];
            let mut writes = Vec::new();
            if let Some(m) = self.master.as_mut() {
                loop {
                    match m.read(&mut buf) {
                        Ok(0) => break,
                        Ok(k) => writes.extend(self.filter.push(&buf[..k])),
                        Err(_) => break,
                    }
                }
            }
            for w in writes {
                match w {
                    CardvWrite::Forward(s) if nmea::kind(&s) == Some("PCAS03") => {
                        // cardv's sentence set: remembered, and held back while the high-rate
                        // profile has its own.
                        self.cardv_sentences = Some(s.clone());
                        if self.high {
                            self.stats.cardv_refused += 1;
                            self.log(&format!("held (high rate): {}", s.trim_end()));
                        } else {
                            self.stats.cardv_forwarded += 1;
                            let _ = self.uart.write_all(s.as_bytes());
                            self.log(&format!("cardv → chip: {}", s.trim_end()));
                        }
                    }
                    CardvWrite::Forward(s) => {
                        self.stats.cardv_forwarded += 1;
                        let _ = self.uart.write_all(s.as_bytes());
                        self.log(&format!("cardv → chip: {}", s.trim_end()));
                        if let Some(b) = pcas01_baud(&s) {
                            self.switch_baud(b, "cardv's $PCAS01");
                        }
                    }
                    CardvWrite::Dropped(why) => {
                        self.stats.cardv_refused += 1;
                        if !why.starts_with("not a command") {
                            self.log(&why);
                        }
                    }
                }
            }
        }
        // New clients.
        while let Ok((s, _)) = self.listener.accept() {
            if self.clients.len() >= MAX_CLIENTS || s.set_nonblocking(true).is_err() {
                continue;
            }
            self.clients.push(Client {
                stream: s,
                inbuf: Vec::new(),
                out: Vec::new(),
                subscribed: false,
                rate: 0,
                dead: false,
            });
        }
        // Client input.
        for i in 0..self.clients.len() {
            let mut buf = [0u8; 256];
            loop {
                match self.clients[i].stream.read(&mut buf) {
                    Ok(0) => {
                        self.clients[i].dead = true;
                        break;
                    }
                    Ok(k) => self.clients[i].inbuf.extend_from_slice(&buf[..k]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.clients[i].dead = true;
                        break;
                    }
                }
                if self.clients[i].inbuf.len() > 1024 {
                    self.clients[i].dead = true;
                    break;
                }
            }
            while let Some(p) = self.clients[i].inbuf.iter().position(|b| *b == b'\n') {
                let raw: Vec<u8> = self.clients[i].inbuf.drain(..=p).collect();
                let line = String::from_utf8_lossy(&raw).trim().to_string();
                let r = self.command(i, &line);
                let mut b = r.to_string().into_bytes();
                b.push(b'\n');
                self.clients[i].send(&b);
            }
        }
        // Output.
        for c in self.clients.iter_mut() {
            while !c.out.is_empty() && !c.dead {
                match c.stream.write(&c.out) {
                    Ok(0) => c.dead = true,
                    Ok(k) => {
                        c.out.drain(..k);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => c.dead = true,
                }
            }
        }
        self.clients.retain(|c| !c.dead);
        // Speed: no good line for a while, try the other one.
        let quiet = self
            .last_good
            .is_none_or(|t| t.elapsed().as_secs_f64() > AUTOBAUD_S);
        if quiet && self.baud_since.elapsed().as_secs_f64() > AUTOBAUD_S {
            let other = if self.baud == START_BAUD {
                115200
            } else {
                START_BAUD
            };
            self.switch_baud(other, "no NMEA for 3 s");
        }
        // Rate: the highest lease. Re-send when the chip seems to have reset or missed it
        // (measured rate far below the asked one, the default included: a command sent at the
        // wrong line speed is lost; or sentences come that our own set leaves out), at most
        // every 5 s.
        let want = self
            .clients
            .iter()
            .map(|c| c.rate)
            .max()
            .unwrap_or(0)
            .max(DEFAULT_HZ);
        let stale = self
            .rate_sent
            .is_none_or(|t| t.elapsed().as_secs_f64() > 5.0);
        let missed = self.untrimmed || self.measured_hz() < want as f64 * 0.7;
        if want != self.rate || (stale && missed) {
            self.set_rate(want);
        }
        chip
    }

    /// How long to wait after the chip had data: [`CHIP_BATCH`] while a client has a lease
    /// above 2 Hz, else [`CHIP_BATCH_IDLE`].
    pub fn batch(&self) -> Duration {
        if self.rate > DEFAULT_HZ {
            CHIP_BATCH
        } else {
            CHIP_BATCH_IDLE
        }
    }

    /// Runs until `stop` is set.
    pub fn run(&mut self, stop: &AtomicBool) {
        self.run_with(stop, std::thread::sleep);
    }

    /// [`Mux::run`] with the wait after a read of the chip given by the caller (tests).
    fn run_with(&mut self, stop: &AtomicBool, mut rest: impl FnMut(Duration)) {
        while !stop.load(Ordering::Relaxed) {
            if self.step(500) {
                rest(self.batch());
            }
        }
    }
}

impl Drop for Mux {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::sync::Arc;
    use std::time::Duration;

    fn read_some(f: &mut File, ms: u64) -> String {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut s = Vec::new();
        let mut b = [0u8; 4096];
        while Instant::now() < end {
            match f.read(&mut b) {
                Ok(n) if n > 0 => s.extend_from_slice(&b[..n]),
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        String::from_utf8_lossy(&s).into_owned()
    }

    /// With a `gps` group the socket is 0660 in that group (speedcamd reads it as its own
    /// user); without one, or when the chown is refused, it stays 0600.
    #[test]
    fn socket_group_when_the_system_has_one() {
        use std::os::unix::fs::MetadataExt as _;
        let p = std::env::temp_dir().join(format!("muxd-group-{}", std::process::id()));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().mode() & 0o777;
        // SAFETY: getgid has no preconditions.
        let gid = unsafe { libc::getgid() };
        for (etc, want) in [
            (String::new(), 0o600),
            ("staff:x:20:\n".to_string(), 0o600),
            (format!("wheel:x:0:\ngps:x:{gid}:speedcam\n"), 0o660),
        ] {
            std::fs::write(&p, b"").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            share_with_group(&p, &etc);
            assert_eq!(mode(&p), want, "{etc:?}");
            if want == 0o660 {
                assert_eq!(std::fs::metadata(&p).unwrap().gid(), gid);
            }
        }
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn shares_the_chip_with_cardv_and_clients() {
        // The "chip": a pty whose slave plays the UART.
        let (mut chip, uart, _p) = open_pty().unwrap();
        let (master, slave, cardv_path) = open_pty().unwrap();
        let sock = std::env::temp_dir().join(format!("gps-mux-{}.sock", std::process::id()));
        let mut mux = Mux::new(uart, Some((master, slave, cardv_path.clone())), &sock).unwrap();
        // The default rate went to the chip at start.
        mux.step(10);
        assert!(read_some(&mut chip, 50).contains("$PCAS02,500*1A"));
        let mut cardv = open_tty(&cardv_path).unwrap();
        let mut c = UnixStream::connect(&sock).unwrap();
        c.write_all(b"subscribe\nrate 10\n").unwrap();
        for _ in 0..5 {
            mux.step(10);
        }
        assert!(read_some(&mut chip, 50).contains("$PCAS02,100*1E"));
        // Constellations: set, refused, back to the chip's own.
        c.write_all(b"mode 7\nmode 9\nmode chip\n").unwrap();
        for _ in 0..5 {
            mux.step(10);
        }
        let got = read_some(&mut chip, 50);
        assert!(
            got.contains("$PCAS04,7*") && got.contains("$PCAS04,3*"),
            "{got}"
        );
        assert!(!got.contains("PCAS04,9") && !got.contains("PCAS00"));
        // Ten epochs at 10 Hz.
        for i in 0..10 {
            let t = format!("101500.{i}00");
            let l = nmea::sentence(&format!("GNRMC,{t},V,,,,,,,191226,,,N,V"));
            chip.write_all(l.as_bytes()).unwrap();
            mux.step(10);
        }
        for _ in 0..5 {
            mux.step(10);
        }
        let to_cardv = read_some(&mut cardv, 100);
        assert_eq!(to_cardv.matches("$GNRMC").count(), 2, "{to_cardv}");
        assert!(to_cardv.contains("101500.000") && to_cardv.contains("101500.500"));
        c.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut r = io::BufReader::new(c.try_clone().unwrap());
        let mut lines = vec![];
        for _ in 0..15 {
            let mut l = String::new();
            if r.read_line(&mut l).is_err() {
                break;
            }
            lines.push(l);
        }
        assert_eq!(lines[0].trim(), r#"{"ok":true}"#);
        lines.retain(|l| !l.starts_with('{'));
        assert_eq!(lines.iter().filter(|l| l.starts_with("$GNRMC")).count(), 10);
        // cardv asks for 1 Hz and something else.
        cardv
            .write_all(b"$PCAS02,1000*2E\r\n$PCAS06,0*1B\r\n")
            .unwrap();
        for _ in 0..5 {
            mux.step(10);
        }
        let got = read_some(&mut chip, 50);
        assert!(
            got.contains("$PCAS06,0*1B") && !got.contains("PCAS02,1000"),
            "{got}"
        );
        assert_eq!((mux.stats.cardv_forwarded, mux.stats.cardv_refused), (1, 1));
        // cardv's speed change goes to the chip, then the UART follows.
        assert_eq!(mux.baud, START_BAUD);
        cardv.write_all(b"$PCAS01,5*19\r\n").unwrap();
        for _ in 0..5 {
            mux.step(10);
        }
        assert!(read_some(&mut chip, 50).contains("$PCAS01,5*19"));
        assert_eq!((mux.baud(), mux.stats.baud_changes), (115200, 1));
        // A caller that moved the line itself says so; the same speed changes nothing.
        mux.set_baud(115200);
        assert_eq!((mux.baud(), mux.stats.baud_changes), (115200, 1));
        mux.set_baud(9600);
        assert_eq!((mux.baud(), mux.stats.baud_changes), (9600, 2));
        mux.set_baud(1234);
        assert_eq!(mux.baud(), 9600);
        // The lease goes with the connection.
        drop(r);
        drop(c);
        for _ in 0..5 {
            mux.step(10);
        }
        assert!(read_some(&mut chip, 50).contains("$PCAS02,500*1A"));
    }

    /// Every pty has its own path, also when several are opened at the same moment.
    #[test]
    fn ptys_opened_at_the_same_moment_are_not_mixed_up() {
        const THREADS: usize = 8;
        // macOS takes 10 ms to open one.
        const ROUNDS: usize = if cfg!(target_os = "linux") { 200 } else { 20 };
        let together = std::sync::Barrier::new(THREADS);
        let open_all = || -> Vec<Result<PathBuf, String>> {
            (0..ROUNDS)
                .map(|_| {
                    together.wait();
                    let pty = open_pty();
                    // Every pty of the round is open until the last one is.
                    together.wait();
                    pty.map(|p| p.2)
                })
                .collect()
        };
        let paths: Vec<_> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..THREADS).map(|_| s.spawn(open_all)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for round in 0..ROUNDS {
            let of_round: Vec<_> = paths.iter().map(|t| t[round].as_ref().unwrap()).collect();
            let distinct: std::collections::BTreeSet<_> = of_round.iter().collect();
            assert_eq!(distinct.len(), THREADS, "{of_round:?}");
        }
    }

    /// A chip burst that trickles in a few characters at a time (as the camera's UART wakes a
    /// reader every 2-3 characters) is read in a handful of rounds, not one per wake-up;
    /// with nobody asking for more than 2 Hz, in two or so.
    ///
    /// The line's time is the loop's own: while [`Mux::run`] waits after a read, the characters
    /// that 115200 baud brings in that time arrive, however long the test host takes. (With a
    /// thread that slept 260 us between characters the burst took 25 ms on one host and 240 ms
    /// on another, whose timers are coarser, and the number of rounds with it.)
    #[test]
    fn a_trickled_burst_is_read_in_a_few_wakeups() {
        let (mut chip, uart, _p) = open_pty().unwrap();
        let line = uart.try_clone().unwrap();
        let sock = std::env::temp_dir().join(format!("gps-mux-batch-{}.sock", std::process::id()));
        let mut mux = Mux::new(uart, None, &sock).unwrap();
        mux.step(10);
        let mut c = UnixStream::connect(&sock).unwrap();
        // The burst is about 22 ms on the wire: a read every 5 or 25 ms, and the first characters.
        for (lease, wait, most) in [
            ("rate 10\n", CHIP_BATCH, 6),
            ("rate 0\n", CHIP_BATCH_IDLE, 3),
        ] {
            c.write_all(lease.as_bytes()).unwrap();
            for _ in 0..5 {
                mux.step(10);
            }
            assert_eq!(mux.batch(), wait);
            read_a_burst(&mut mux, &mut chip, &line, most);
        }
    }

    /// Sends three sentences and lets [`Mux::run`] read them, in `most` rounds.
    fn read_a_burst(mux: &mut Mux, chip: &mut File, line: &File, most: u64) {
        let burst: String = (0..3)
            .map(|i| {
                nmea::sentence(&format!(
                    "GNRMC,10000{i}.000,A,5230.0000,N,01324.0000,E,10.0,90.0,191226,,,A,V"
                ))
            })
            .collect();
        let bytes = burst.into_bytes();
        // How many characters the mux has not read yet.
        let unread = || {
            let mut n: libc::c_int = 0;
            // SAFETY: FIONREAD writes one int.
            let r = unsafe { libc::ioctl(line.as_raw_fd(), libc::FIONREAD, &mut n) };
            assert_eq!(r, 0);
            n as usize
        };
        // Three characters at a time, all of them readable when it returns.
        let mut trickle = |b: &[u8]| {
            for c in b.chunks(3) {
                chip.write_all(c).unwrap();
            }
            let end = Instant::now() + Duration::from_secs(10);
            while unread() < b.len() {
                assert!(Instant::now() < end, "the pty holds characters back");
                std::thread::sleep(Duration::from_micros(100));
            }
        };
        let (before, lines) = (mux.stats.wakeups, mux.stats.lines);
        // The first characters wake the loop. After that only its own waits bring more.
        let (first, rest) = bytes.split_at(3);
        trickle(first);
        let mut rest = rest;
        let mut waits = 0;
        let stop = Arc::new(AtomicBool::new(false));
        // A loop that does not wait gets nothing more: the test ends here.
        let (over, guard) = std::sync::mpsc::channel::<()>();
        let gave_up = stop.clone();
        let guard = std::thread::spawn(move || {
            let _ = guard.recv_timeout(Duration::from_secs(20));
            gave_up.store(true, Ordering::Relaxed);
        });
        mux.run_with(&stop, |d| {
            waits += 1;
            if rest.is_empty() {
                stop.store(true, Ordering::Relaxed);
                return;
            }
            // 115200 baud: 11.52 characters a millisecond.
            let n = (d.as_micros() as usize * 1152 / 100_000).min(rest.len());
            let (now, later) = rest.split_at(n);
            trickle(now);
            rest = later;
        });
        drop(over);
        guard.join().unwrap();
        assert_eq!(mux.stats.lines, lines + 3);
        let wakeups = mux.stats.wakeups - before;
        assert!(wakeups <= most, "{wakeups} wake-ups for one burst");
        assert_eq!(waits, wakeups, "one wait after each read");
    }

    /// The wait after a read is long only while nobody asks for more than 2 Hz: a lease makes it
    /// short at once, and the end of the lease (or of its connection) long again.
    #[test]
    fn the_wait_after_a_read_follows_the_rate() {
        let (_chip, uart, _p) = open_pty().unwrap();
        let sock = std::env::temp_dir().join(format!("gps-mux-wait-{}.sock", std::process::id()));
        let mut mux = Mux::new(uart, None, &sock).unwrap();
        mux.step(10);
        assert_eq!(mux.batch(), CHIP_BATCH_IDLE);
        // Several epochs a second must still fit: 2 Hz is one every 500 ms.
        assert!(CHIP_BATCH_IDLE < Duration::from_millis(100));
        let mut wait_with = |c: &mut UnixStream, cmd: &str| {
            c.write_all(cmd.as_bytes()).unwrap();
            for _ in 0..5 {
                mux.step(10);
            }
            mux.batch()
        };
        let mut always = UnixStream::connect(&sock).unwrap();
        assert_eq!(wait_with(&mut always, "subscribe\n"), CHIP_BATCH_IDLE);
        assert_eq!(wait_with(&mut always, "rate 2\n"), CHIP_BATCH_IDLE);
        let mut perfd = UnixStream::connect(&sock).unwrap();
        assert_eq!(wait_with(&mut perfd, "rate 10\n"), CHIP_BATCH);
        assert_eq!(wait_with(&mut perfd, "rate 5\n"), CHIP_BATCH);
        drop(perfd);
        assert_eq!(wait_with(&mut always, "status\n"), CHIP_BATCH_IDLE);
    }

    /// Several clients at once, as perfd (on demand) and an always-on reader (a speed-camera
    /// alert service) will be: every subscriber gets every chip line; leases are per
    /// connection, the highest wins and the next one takes over when it goes; a client that
    /// stops reading is dropped at [`MAX_OUT`] without holding up the others or cardv.
    #[test]
    fn many_clients_leases_and_a_stalled_reader() {
        let (mut chip, uart, _p) = open_pty().unwrap();
        let (master, slave, cardv_path) = open_pty().unwrap();
        let sock = std::env::temp_dir().join(format!("gps-mux-many-{}.sock", std::process::id()));
        let mut mux = Mux::new(uart, Some((master, slave, cardv_path.clone())), &sock).unwrap();
        mux.step(10);
        let _ = read_some(&mut chip, 30);
        let mut cardv = open_tty(&cardv_path).unwrap();
        let drain = |c: &mut UnixStream, acc: &mut String| {
            c.set_nonblocking(true).unwrap();
            let mut b = [0u8; 8192];
            while let Ok(n) = c.read(&mut b) {
                if n == 0 {
                    break;
                }
                acc.push_str(&String::from_utf8_lossy(&b[..n]));
            }
        };
        // The always-on reader: subscribed, a 5 Hz lease. perfd: 10 Hz. A stalled client.
        let mut always = UnixStream::connect(&sock).unwrap();
        always.write_all(b"subscribe\nrate 5\n").unwrap();
        let mut perfd = UnixStream::connect(&sock).unwrap();
        perfd.write_all(b"subscribe\nrate 10\n").unwrap();
        let stalled = UnixStream::connect(&sock).unwrap();
        (&stalled).write_all(b"subscribe\n").unwrap();
        for _ in 0..5 {
            mux.step(10);
        }
        assert!(
            read_some(&mut chip, 50).contains("$PCAS02,100*1E"),
            "highest lease"
        );
        // A status query is a client of its own while it is connected.
        let clients = |mux: &mut Mux| {
            let mut q = UnixStream::connect(&sock).unwrap();
            ask(&mut q, mux, "status")["data"]["clients"]
                .as_u64()
                .unwrap()
                - 1
        };
        assert_eq!(clients(&mut mux), 3);
        let (mut a_got, mut p_got) = (String::new(), String::new());
        // About 150 KB of chip lines at 10 Hz: more than the stalled client may hold.
        let n = 2000;
        for i in 0..n {
            let t = format!(
                "{:02}{:02}{:02}.{}00",
                10,
                (i / 600) % 60,
                (i / 10) % 60,
                i % 10
            );
            let l = nmea::sentence(&format!(
                "GNRMC,{t},A,5230.0000,N,01324.0000,E,10.0,90.0,191226,,,A,V"
            ));
            chip.write_all(l.as_bytes()).unwrap();
            mux.step(0);
            if i % 10 == 0 {
                drain(&mut always, &mut a_got);
                drain(&mut perfd, &mut p_got);
                let _ = read_some(&mut cardv, 0);
            }
        }
        for _ in 0..20 {
            mux.step(5);
            drain(&mut always, &mut a_got);
            drain(&mut perfd, &mut p_got);
        }
        let rmc = |s: &str| s.lines().filter(|l| l.starts_with("$GNRMC")).count();
        assert_eq!(rmc(&a_got), n, "the always-on reader got every line");
        assert_eq!(rmc(&p_got), n, "perfd got every line");
        assert_eq!(mux.stats.lines, n as u64);
        assert_eq!(clients(&mut mux), 2, "the stalled client was dropped");
        drop(stalled);
        // perfd goes (idle exit): the always-on reader's 5 Hz lease takes over, not 2 Hz.
        drop(perfd);
        for _ in 0..5 {
            mux.step(10);
        }
        let got = read_some(&mut chip, 50);
        assert!(got.contains("$PCAS02,200*1D"), "{got}");
        // The always-on reader goes too: back to cardv's 2 Hz.
        drop(always);
        for _ in 0..5 {
            mux.step(10);
        }
        assert!(read_some(&mut chip, 50).contains("$PCAS02,500*1A"));
    }

    fn ask(c: &mut UnixStream, mux: &mut Mux, cmd: &str) -> Value {
        c.write_all(format!("{cmd}\n").as_bytes()).unwrap();
        c.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let mut got = Vec::new();
        let mut b = [0u8; 1024];
        for _ in 0..50 {
            mux.step(5);
            if let Ok(n) = c.read(&mut b) {
                got.extend_from_slice(&b[..n]);
                if got.ends_with(b"\n") {
                    break;
                }
            }
        }
        serde_json::from_slice(&got).unwrap()
    }

    #[test]
    fn high_rate_profile_is_explicit_and_put_back() {
        let (mut chip, uart, _p) = open_pty().unwrap();
        let (master, slave, cardv_path) = open_pty().unwrap();
        let sock = std::env::temp_dir().join(format!("gps-high-{}.sock", std::process::id()));
        let mut mux = Mux::new(uart, Some((master, slave, cardv_path.clone())), &sock).unwrap();
        let mut cardv = open_tty(&cardv_path).unwrap();
        mux.step(10);
        read_some(&mut chip, 30);
        let mut c = UnixStream::connect(&sock).unwrap();
        // Not without saying GPS only, and not at 9600 baud.
        let r = ask(&mut c, &mut mux, "rate 20");
        assert_eq!(r["ok"], false, "{r}");
        let r = ask(&mut c, &mut mux, "rate 20 gps");
        assert!(r["error"].as_str().unwrap().contains("9600"), "{r}");
        assert_eq!(ask(&mut c, &mut mux, "rate 15 gps")["ok"], false);
        // cardv's own sentence set, then the speed cardv asks for.
        cardv
            .write_all(b"$PCAS03,1,1,1,2,1,0,0,0*00\r\n$PCAS01,5*19\r\n")
            .unwrap();
        for _ in 0..5 {
            mux.step(10);
        }
        assert!(read_some(&mut chip, 50).contains("$PCAS03,1,1,1,2,1,0,0,0*00"));
        assert_eq!(ask(&mut c, &mut mux, "mode 7")["ok"], true);
        read_some(&mut chip, 30);
        // On: trimmed sentences, GPS only, 50 ms.
        assert_eq!(ask(&mut c, &mut mux, "rate 20 gps")["ok"], true);
        mux.step(10);
        let on = read_some(&mut chip, 50);
        let (a, b, d) = (
            on.find(&nmea::sentence(HIGH_RATE_SENTENCES)).unwrap(),
            on.find(&nmea::sentence("PCAS04,1")).unwrap(),
            on.find(&nmea::sentence("PCAS02,50")).unwrap(),
        );
        assert!(a < b && b < d, "{on}");
        assert_eq!(mux.status()["profile"], "gps_high_rate");
        // While on: a mode change waits, cardv's sentence set is held back.
        assert_eq!(ask(&mut c, &mut mux, "mode 5")["deferred"], "high rate");
        cardv.write_all(b"$PCAS03,1,1,1,1,1,0,0,0*00\r\n").unwrap();
        for _ in 0..5 {
            mux.step(10);
        }
        let held = read_some(&mut chip, 50);
        assert!(
            !held.contains("PCAS03") && !held.contains("PCAS04,5"),
            "{held}"
        );
        // Off when the lease goes: rate, then cardv's latest set, then the mode asked for.
        drop(c);
        for _ in 0..5 {
            mux.step(10);
        }
        let off = read_some(&mut chip, 50);
        let (a, b, d) = (
            off.find("$PCAS02,500*1A").unwrap(),
            off.find("$PCAS03,1,1,1,1,1,0,0,0*00").unwrap(),
            off.find(&nmea::sentence("PCAS04,5")).unwrap(),
        );
        assert!(a < b && b < d, "{off}");
        assert_eq!(mux.status()["profile"], "normal");
    }

    /// Without cardv the chip sends only what this software reads, in step with the rate, and
    /// is told again when other sentences come (it missed the command, or has reset). With
    /// cardv the sentence set stays cardv's.
    #[test]
    fn without_cardv_the_chip_sends_only_what_is_read() {
        let (mut chip, uart, _p) = open_pty().unwrap();
        let sock = std::env::temp_dir().join(format!("gps-own-{}.sock", std::process::id()));
        let mut mux = Mux::new(uart, None, &sock).unwrap();
        mux.step(10);
        let two = nmea::sentence("PCAS03,1,0,2,10,1,0,0,0");
        let got = read_some(&mut chip, 50);
        assert!(
            got.contains(&two) && got.contains("$PCAS02,500*1A"),
            "{got}"
        );
        let mut c = UnixStream::connect(&sock).unwrap();
        assert_eq!(ask(&mut c, &mut mux, "rate 10")["ok"], true);
        mux.step(10);
        let got = read_some(&mut chip, 50);
        let (a, b) = (
            got.find(&nmea::sentence("PCAS03,1,0,10,10,1,0,0,0"))
                .unwrap(),
            got.find("$PCAS02,100").unwrap(),
        );
        assert!(a < b, "fewer sentences before the faster rate: {got}");
        assert_eq!(ask(&mut c, &mut mux, "rate 0")["ok"], true);
        mux.step(10);
        read_some(&mut chip, 50);
        // The chip as told: its rate, and only the set's sentences. Nothing more to say.
        let feed = |mux: &mut Mux, kinds: &[&str]| {
            mux.epochs.clear();
            for i in 0..4 {
                let ago = Duration::from_millis(1500 - 500 * i);
                mux.epochs.push_back(Instant::now() - ago);
            }
            for k in kinds {
                mux.on_chip_line(nmea::sentence(k).trim());
            }
        };
        mux.rate_sent = Instant::now().checked_sub(Duration::from_secs(6));
        let set = [
            "GNGGA,,,,,,0,00,25.5,,,,,,",
            "GNGSA,A,1,,,,,,,,,,,,,25.5,25.5,25.5,1",
        ];
        feed(&mut mux, &set);
        mux.step(10);
        assert_eq!(read_some(&mut chip, 50), "");
        // A sentence the set leaves out: sent again, but not more often than every 5 s.
        feed(&mut mux, &["GNVTG,,,,,,,,,N"]);
        mux.step(10);
        assert!(read_some(&mut chip, 50).contains(&two));
        feed(&mut mux, &["GNVTG,,,,,,,,,N"]);
        mux.step(10);
        assert_eq!(read_some(&mut chip, 50), "");
        // The high-rate profile ends in this set, not in cardv's.
        mux.set_baud(115200);
        assert_eq!(ask(&mut c, &mut mux, "rate 20 gps")["ok"], true);
        mux.step(10);
        read_some(&mut chip, 50);
        assert_eq!(ask(&mut c, &mut mux, "rate 0")["ok"], true);
        mux.step(10);
        let off = read_some(&mut chip, 50);
        assert!(off.contains(&two), "{off}");
        assert!(!off.contains(&nmea::sentence(CARDV_SENTENCES)), "{off}");
    }

    #[test]
    fn standalone_moves_the_chip_to_115200_and_puts_back() {
        let dir = std::env::temp_dir().join(format!("gps-alone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut chip, held, uart_path) = open_pty().unwrap();
        let cfg = Config {
            uart: uart_path,
            moved: dir.join("dtt-gps-uart"),
            socket: dir.join("gps.sock"),
        };
        // A link at the UART's path (cardv-wrapper's mux not undone) is refused.
        let link = Config {
            uart: dir.join("ttyS3"),
            socket: dir.join("other.sock"),
            ..cfg.clone()
        };
        std::os::unix::fs::symlink(&cfg.uart, &link.uart).unwrap();
        // While a process has the UART open (this one, as cardv would) nothing is sent, and the
        // error names it. Seen in /proc, so on Linux only.
        #[cfg(target_os = "linux")]
        for c in [&cfg, &link] {
            let e = standalone(c).err().unwrap();
            assert_eq!(e.kind(), io::ErrorKind::ResourceBusy, "{e}");
            assert!(e.to_string().contains(&std::process::id().to_string()));
        }
        assert_eq!(read_some(&mut chip, 50), "");
        drop(held);
        let e = standalone(&link).err().unwrap();
        assert!(e.to_string().contains("is still a link"), "{e}");
        let mut mux = standalone(&cfg).unwrap();
        assert_eq!(mux.baud(), 115_200);
        mux.step(10);
        let got = read_some(&mut chip, 50);
        let (a, b) = (
            got.find("$PCAS01,5*19").unwrap(),
            got.find("$PCAS02,500*1A").unwrap(),
        );
        assert!(a < b, "{got}");
        // A second one finds the first answering.
        let e = standalone(&cfg).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse);
        // Put back: 2 Hz, cardv's sentences, the chip's mode.
        let mut c = UnixStream::connect(&cfg.socket).unwrap();
        assert_eq!(ask(&mut c, &mut mux, "rate 20 gps")["ok"], true);
        mux.step(10);
        read_some(&mut chip, 30);
        mux.put_back();
        let back = read_some(&mut chip, 50);
        assert!(
            back.contains("$PCAS02,500*1A")
                && back.contains(&nmea::sentence(crate::mux::CARDV_SENTENCES))
                && back.contains(&nmea::sentence("PCAS04,3")),
            "{back}"
        );
        drop(mux);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_moves_links_and_restores() {
        let dir = std::env::temp_dir().join(format!("gps-setup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A pty slave stands in for the UART node (a link to it, renamed like a node).
        let (_chip, _uart, uart_path) = open_pty().unwrap();
        let cfg = Config {
            uart: dir.join("ttyS3"),
            moved: dir.join("dtt-gps-uart"),
            socket: dir.join("gps.sock"),
        };
        std::os::unix::fs::symlink(&uart_path, &cfg.moved).unwrap();
        // Restart case: ttyS3 is a stale link, the node is at `moved`.
        std::os::unix::fs::symlink("/nonexistent", &cfg.uart).unwrap();
        let Mode::Pty(p) = setup(&cfg) else {
            panic!("setup failed")
        };
        assert_eq!(std::fs::read_link(&cfg.uart).unwrap(), p.slave_path);
        drop(p);
        restore(&cfg);
        assert_eq!(std::fs::read_link(&cfg.uart).unwrap(), uart_path);
        assert!(!cfg.moved.exists());
        // Nothing there at all: direct mode, nothing changed.
        let none = Config {
            uart: dir.join("nope"),
            moved: dir.join("nope-moved"),
            socket: dir.join("x.sock"),
        };
        assert!(matches!(setup(&none), Mode::Direct(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
