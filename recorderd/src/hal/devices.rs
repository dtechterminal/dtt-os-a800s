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

/// Starts the GPS mux on `uart` serving `socket`, on a thread that ends when `stop` is set.
/// The UART runs raw at 115200 8N1 (the chip's rate on this camera).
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
    perf::muxd::restore(&cfg);
    let f = perf::muxd::open_tty(uart)?;
    perf::muxd::make_raw(&f, Some(libc::B115200))?;
    let mut mux = perf::muxd::Mux::new(f, None, socket)?;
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
