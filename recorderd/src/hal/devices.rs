//! The camera's GPS and G-sensor as HAL sources (`recorderd run`).
//!
//! **GPS** (DECISIONS D20, CONTRACTS "GPS mux socket"): the chip has one UART, which Performance
//! mode (perfd) also needs. recorderd owns it in Phase 2 by running the same mux cardv-wrapper
//! runs in Phase 1 ([`perf::muxd::Mux`], here without a cardv pty): it serves `/tmp/gps.sock`
//! and keeps the fix-rate leases. recorderd is one more client of that socket
//! ([`GpsSocket`]), holding a lease of its own (10 Hz by default, `$PCAS02,100`; the mux never
//! sends `$PCAS00`). A node left moved by a cardv-wrapper that died is put back first.
//!
//! **G-sensor**: the MC3413 on i2c-2 at 0x4c, read the way perfd reads it
//! ([`perf::accel::i2c::Chip`]): sample registers only, never a write, because `comGsnr.ko`
//! owns the chip's configuration (32 Hz, ±2 g, its wake interrupt for parking). ±2 g clips
//! each axis at 2 g, so impact peaks above that are under-read (README, open questions).

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{Clock, GpsPort};

/// Processes other than this one with one of `paths` open, as `(pid, command)`.
fn fd_holders(paths: &[PathBuf]) -> Vec<(u32, String)> {
    let me = std::process::id();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
            continue;
        };
        if fds
            .flatten()
            .any(|f| std::fs::read_link(f.path()).is_ok_and(|t| paths.contains(&t)))
        {
            let comm = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
            out.push((pid, comm.trim().to_owned()));
        }
    }
    out
}

/// Refuses to take the GPS over while someone else has it: a mux already answering on
/// `socket` (cardv-wrapper's `--gps-mux`, lab15 and later), or a process holding the UART, its
/// moved node or the pty `/dev/ttyS3` points at. Starting anyway would remove the live
/// mux's socket and fight it for the chip.
fn check_gps_free(cfg: &perf::muxd::Config) -> io::Result<()> {
    if UnixStream::connect(&cfg.socket).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!(
                "another GPS mux serves {} (cardv-wrapper still running?)",
                cfg.socket.display()
            ),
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
    Ok(())
}

/// The command that moves the chip's UART to 115200 baud (CASIC `$PCAS01,5`), as cardv sends
/// it soon after it starts. Volatile: the chip is back at 9600 after a power cycle.
pub fn baud_115200_command() -> String {
    perf::nmea::sentence("PCAS01,5")
}

/// Waits until the UART has sent what was written to it (at most 200 ms), plus the
/// transmitter FIFO's time at 9600 baud.
fn drain_9600(f: &std::fs::File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let end = std::time::Instant::now() + Duration::from_millis(200);
        loop {
            let mut queued: libc::c_int = 0;
            // SAFETY: TIOCOUTQ writes one int, the bytes still queued for output.
            let r = unsafe { libc::ioctl(f.as_raw_fd(), libc::TIOCOUTQ, &mut queued) };
            if r != 0 || queued <= 0 || std::time::Instant::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = f;
    // 32 characters at 9600 baud.
    std::thread::sleep(Duration::from_millis(34));
}

/// Puts the chip and the UART on 115200 baud whatever speed the chip is at: the chip starts at
/// 9600 after power-on and only `$PCAS01,5` (cardv's, normally) moves it (camera, lab15).
/// Sent at 9600; a chip already at 115200 (cardv ran earlier this boot) sees noise and stays
/// there. 10 Hz needs it: at 9600 baud a 10 Hz RMC + GGA stream does not fit.
fn chip_to_115200(f: &mut std::fs::File) -> io::Result<()> {
    perf::muxd::make_raw(f, Some(libc::B9600))?;
    f.write_all(baud_115200_command().as_bytes())?;
    drain_9600(f);
    perf::muxd::make_raw(f, Some(libc::B115200))
}

/// Starts the GPS mux on `uart` serving `socket`, on a thread that ends when `stop` is set.
/// The chip is moved to 115200 baud first ([`chip_to_115200`]), before any client asks for a
/// fix rate; `$PCAS00` (save to flash) is never sent. Refuses while another
/// mux or process has the GPS ([`check_gps_free`]); a node left moved by a cardv-wrapper that
/// died is put back first, and must then be the real character device.
pub fn start_gps_mux(
    uart: &Path,
    socket: &Path,
    stop: &'static AtomicBool,
) -> io::Result<std::thread::JoinHandle<()>> {
    let cfg = perf::muxd::Config {
        uart: uart.to_path_buf(),
        socket: socket.to_path_buf(),
        ..perf::muxd::Config::default()
    };
    check_gps_free(&cfg)?;
    perf::muxd::restore(&cfg);
    let meta = std::fs::symlink_metadata(uart)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::other(format!(
            "{} is still a link (to a mux pty), not the UART",
            uart.display()
        )));
    }
    let mut f = perf::muxd::open_tty(uart)?;
    chip_to_115200(&mut f)?;
    let mut mux = perf::muxd::Mux::new(f, None, socket)?;
    mux.set_baud(115200);
    std::thread::Builder::new()
        .name("gps-mux".into())
        .spawn(move || mux.run(stop))
}

/// NMEA lines from the mux socket. Reconnects (every second) if the socket goes away, so the
/// feeder never ends while the camera runs; `stop` ends it.
pub struct GpsSocket {
    path: PathBuf,
    hz: u32,
    clock: Arc<dyn Clock>,
    stop: &'static AtomicBool,
    conn: Option<BufReader<UnixStream>>,
    reported: bool,
}

impl GpsSocket {
    /// A client of the mux at `path` that asks for `hz` (2, 5 or 10) fixes a second.
    pub fn new(path: &Path, hz: u32, clock: Arc<dyn Clock>, stop: &'static AtomicBool) -> Self {
        Self {
            path: path.to_path_buf(),
            hz,
            clock,
            stop,
            conn: None,
            reported: false,
        }
    }

    fn connect(&mut self) -> io::Result<()> {
        let mut s = UnixStream::connect(&self.path)?;
        s.set_read_timeout(Some(Duration::from_millis(500)))?;
        s.write_all(format!("subscribe\nrate {}\n", self.hz).as_bytes())?;
        self.conn = Some(BufReader::new(s));
        Ok(())
    }
}

impl GpsPort for GpsSocket {
    fn next_line(&mut self) -> io::Result<Option<(u64, String)>> {
        let mut line = String::new();
        while !self.stop.load(Ordering::Relaxed) {
            if self.conn.is_none() {
                if let Err(e) = self.connect() {
                    if !self.reported {
                        eprintln!("recorderd: GPS socket {}: {e}", self.path.display());
                        self.reported = true;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
                self.reported = false;
            }
            let Some(c) = self.conn.as_mut() else {
                continue;
            };
            // On a read timeout `read_line` keeps what it read in `line`, so a line split
            // across timeouts is completed by the next call.
            match c.read_line(&mut line) {
                Ok(0) => {
                    self.conn = None;
                    line.clear();
                }
                Ok(_) => {
                    let l = line.trim_end().to_owned();
                    line.clear();
                    // Lines that are not NMEA are the mux's answers (`{"ok":true}`).
                    if l.starts_with('$') {
                        return Ok(Some((self.clock.mono_us(), l)));
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => {
                    self.conn = None;
                    line.clear();
                }
            }
        }
        Ok(None)
    }
}

/// The MC3413 through i2c-dev, sampled at the chip's own rate.
#[cfg(target_os = "linux")]
pub struct Mc3413 {
    chip: perf::accel::i2c::Chip,
    clock: Arc<dyn Clock>,
    stop: &'static AtomicBool,
    period_us: u64,
    next_us: u64,
}

#[cfg(target_os = "linux")]
impl Mc3413 {
    /// Opens the chip on `bus` (`/dev/i2c-2`) and checks its product code and configuration.
    pub fn open(bus: &str, clock: Arc<dyn Clock>, stop: &'static AtomicBool) -> io::Result<Self> {
        let chip = perf::accel::i2c::Chip::open(bus, perf::accel::ADDR)?;
        let period_us = (1e6 / chip.cfg.rate_hz.max(1.0)) as u64;
        Ok(Self {
            chip,
            next_us: clock.mono_us(),
            clock,
            stop,
            period_us,
        })
    }
}

#[cfg(target_os = "linux")]
impl super::MotionSensor for Mc3413 {
    fn next_sample(&mut self) -> io::Result<Option<super::MotionSample>> {
        while !self.stop.load(Ordering::Relaxed) {
            let now = self.clock.mono_us();
            if now < self.next_us {
                std::thread::sleep(Duration::from_micros(self.next_us - now));
            }
            // Never fall behind by more than one period (a stall skips samples, not time).
            self.next_us = (self.next_us + self.period_us).max(now);
            match self.chip.sample() {
                Ok(a) => {
                    return Ok(Some(super::MotionSample {
                        mono_us: self.clock.mono_us(),
                        accel_g: [a[0] as f32, a[1] as f32, a[2] as f32],
                        gyro_dps: None,
                    }));
                }
                // A bus error (the driver holding the bus) loses one sample.
                Err(_) => continue,
            }
        }
        Ok(None)
    }
}

/// No i2c-dev off Linux: host builds of `recorderd run` get no G-sensor.
#[cfg(not(target_os = "linux"))]
pub struct Mc3413;

#[cfg(not(target_os = "linux"))]
impl Mc3413 {
    /// Always fails: i2c-dev is Linux-only.
    pub fn open(
        _bus: &str,
        _clock: Arc<dyn Clock>,
        _stop: &'static AtomicBool,
    ) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "i2c-dev is Linux-only",
        ))
    }
}

#[cfg(not(target_os = "linux"))]
impl super::MotionSensor for Mc3413 {
    fn next_sample(&mut self) -> io::Result<Option<super::MotionSample>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::sim::SystemClock;
    use std::os::unix::net::UnixListener;

    static STOP: AtomicBool = AtomicBool::new(false);

    #[test]
    fn baud_command_is_cardvs() {
        assert_eq!(baud_115200_command(), "$PCAS01,5*19\r\n");
    }

    #[test]
    fn refuses_a_second_mux() {
        let dir = std::env::temp_dir().join(format!("recorderd-gps2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gps.sock");
        let _ = std::fs::remove_file(&path);
        let cfg = perf::muxd::Config {
            uart: dir.join("ttyS3"),
            moved: dir.join("dtt-gps-uart"),
            socket: path.clone(),
        };
        // No mux: free (no /proc holders of these paths).
        check_gps_free(&cfg).unwrap();
        // A live mux on the socket (connections queue in the backlog unaccepted).
        let _l = UnixListener::bind(&path).unwrap();
        let e = check_gps_free(&cfg).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_client_subscribes_and_reconnects() {
        let dir = std::env::temp_dir().join(format!("recorderd-gps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gps.sock");
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for line in ["$GNRMC,first*00\n", "$GNRMC,second*00\n"] {
                let (s, _) = l.accept().unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut a = String::new();
                r.read_line(&mut a).unwrap();
                let mut b = String::new();
                r.read_line(&mut b).unwrap();
                asked.push(format!("{}|{}", a.trim(), b.trim()));
                let mut s = s;
                s.write_all(b"{\"ok\":true}\n").unwrap();
                s.write_all(line.as_bytes()).unwrap();
                // Dropping `s` closes the connection: the client must reconnect.
            }
            asked
        });
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
        let mut g = GpsSocket::new(&path, 10, clock, &STOP);
        assert_eq!(g.next_line().unwrap().unwrap().1, "$GNRMC,first*00");
        assert_eq!(g.next_line().unwrap().unwrap().1, "$GNRMC,second*00");
        assert_eq!(
            server.join().unwrap(),
            vec!["subscribe|rate 10", "subscribe|rate 10"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
