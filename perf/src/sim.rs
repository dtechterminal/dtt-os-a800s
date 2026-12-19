//! A simulated GPS for host development and tests: a synthetic drive written as NMEA into a pty
//! that plays the chip, under a real [`Mux`], so clients get the same `/tmp/gps.sock` as on
//! the camera, including the `rate` leases (the "chip" obeys `$PCAS02`).
//!
//! The drive repeats: stand 6 s; 0 → 120 km/h at 4.5 m/s²; cruise 4 s; brake to 0 at 8 m/s²;
//! stand 6 s; up to 72 km/h and four laps of a circle of 80 m radius; brake; stand 8 s. No real
//! GPS logs are used. The straight (acceleration, cruise and braking) falls at [`GRADE`], so
//! results carry a slope; the circle is level.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::muxd::{Mux, open_pty};
use crate::nmea;

/// Start of the drive (Berlin, an empty field).
pub const ORIGIN: (f64, f64) = (52.5200, 13.4050);
const R_EARTH: f64 = 6_371_000.0;
const LAP_RADIUS: f64 = 80.0;
const LAPS: u32 = 4;
/// Altitude at the start of the drive, metres.
pub const ALT0: f64 = 42.0;
/// Grade of the straight: −1 % (downhill).
pub const GRADE: f64 = -0.01;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Stand1,
    Accel,
    Cruise,
    Brake,
    Stand2,
    LapIn,
    Laps,
    LapOut,
    Stand3,
}

/// The simulated vehicle.
#[derive(Debug, Clone)]
pub struct Drive {
    /// Seconds since the start.
    pub t: f64,
    /// Degrees.
    pub lat: f64,
    /// Degrees.
    pub lon: f64,
    /// m/s.
    pub v: f64,
    /// Degrees.
    pub heading: f64,
    /// Metres above mean sea level.
    pub alt: f64,
    phase: Phase,
    phase_t: f64,
    turned: f64,
}

impl Default for Drive {
    fn default() -> Self {
        Drive {
            t: 0.0,
            lat: ORIGIN.0,
            lon: ORIGIN.1,
            v: 0.0,
            heading: 90.0,
            alt: ALT0,
            phase: Phase::Stand1,
            phase_t: 0.0,
            turned: 0.0,
        }
    }
}

impl Drive {
    fn next(&mut self, p: Phase) {
        self.phase = p;
        self.phase_t = 0.0;
    }

    /// Advances by `dt` seconds (small steps: call at 100 Hz or more).
    pub fn step(&mut self, dt: f64) {
        self.t += dt;
        self.phase_t += dt;
        match self.phase {
            Phase::Stand1 if self.phase_t >= 6.0 => self.next(Phase::Accel),
            Phase::Accel => {
                self.v += 4.5 * dt;
                if self.v >= 120.0 / 3.6 {
                    self.v = 120.0 / 3.6;
                    self.next(Phase::Cruise);
                }
            }
            Phase::Cruise if self.phase_t >= 4.0 => self.next(Phase::Brake),
            Phase::Brake => {
                self.v -= 8.0 * dt;
                if self.v <= 0.0 {
                    self.v = 0.0;
                    self.next(Phase::Stand2);
                }
            }
            Phase::Stand2 if self.phase_t >= 6.0 => self.next(Phase::LapIn),
            Phase::LapIn => {
                self.v += 3.0 * dt;
                if self.v >= 20.0 {
                    self.v = 20.0;
                    self.turned = 0.0;
                    self.next(Phase::Laps);
                }
            }
            Phase::Laps => {
                let w = self.v / LAP_RADIUS * dt;
                self.heading = (self.heading + w.to_degrees()).rem_euclid(360.0);
                self.turned += w;
                if self.turned >= std::f64::consts::TAU * f64::from(LAPS) + 0.5 {
                    self.next(Phase::LapOut);
                }
            }
            Phase::LapOut => {
                self.v -= 5.0 * dt;
                if self.v <= 0.0 {
                    self.v = 0.0;
                    self.next(Phase::Stand3);
                }
            }
            Phase::Stand3 if self.phase_t >= 8.0 => {
                let t = self.t;
                *self = Drive::default();
                self.t = t;
            }
            _ => {}
        }
        let d = self.v * dt;
        if matches!(self.phase, Phase::Accel | Phase::Cruise | Phase::Brake) {
            self.alt += GRADE * d;
        }
        let h = self.heading.to_radians();
        self.lat += (d * h.cos() / R_EARTH).to_degrees();
        self.lon += (d * h.sin() / (R_EARTH * self.lat.to_radians().cos())).to_degrees();
    }

    /// The epoch's sentences at UTC milliseconds `utc_ms` (RMC, GGA, GSA, GST).
    pub fn nmea(&self, utc_ms: i64) -> Vec<String> {
        let days = utc_ms.div_euclid(86_400_000);
        let tod = utc_ms.rem_euclid(86_400_000);
        let (y, m, d) = civil(days);
        let hms = format!(
            "{:02}{:02}{:02}.{:03}",
            tod / 3_600_000,
            tod / 60_000 % 60,
            tod / 1000 % 60,
            tod % 1000
        );
        let date = format!("{d:02}{m:02}{:02}", y % 100);
        let lat = dm(self.lat, 2);
        let lon = dm(self.lon, 3);
        let kn = self.v / (1852.0 / 3600.0);
        vec![
            nmea::sentence(&format!(
                "GNRMC,{hms},A,{lat},N,{lon},E,{kn:.3},{:.2},{date},,,A,V",
                self.heading
            )),
            nmea::sentence(&format!(
                "GNGGA,{hms},{lat},N,{lon},E,1,14,0.7,{:.1},M,0.0,M,,",
                self.alt
            )),
            nmea::sentence("GNGSA,A,3,01,02,03,04,05,06,07,,,,,,1.2,0.7,1.0,1"),
            nmea::sentence(&format!("GNGST,{hms},1.0,1.5,1.2,40.0,0.9,1.1,2.0")),
        ]
    }
}

fn dm(deg: f64, w: usize) -> String {
    let a = deg.abs();
    let d = a.floor();
    format!("{:0w$}{:07.4}", d as u32, (a - d) * 60.0)
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A running simulator.
pub struct Sim {
    /// The thread.
    pub thread: JoinHandle<()>,
    /// GPS time of the latest epoch, UTC ms (a clock that runs at the simulation's speed).
    pub gps_ms: Arc<AtomicI64>,
}

/// Runs the simulated chip and a mux serving `socket` until `stop`; `speed` scales time
/// (2.0 = twice as fast as real time). GPS time starts at the real UTC time.
pub fn spawn(socket: &Path, speed: f64, stop: Arc<AtomicBool>) -> io::Result<Sim> {
    let (mut chip, uart, _) = open_pty().map_err(io::Error::other)?;
    let mut mux = Mux::new(uart, None, socket)?;
    // As on the camera once cardv's `$PCAS01,5` went through (the high-rate profile needs it).
    mux.set_baud(115_200);
    let speed = speed.clamp(0.1, 100.0);
    let clock = Arc::new(AtomicI64::new(0));
    let gps_clock = clock.clone();
    let thread = std::thread::spawn(move || {
        let mut drive = Drive::default();
        let mut rate_hz = 2u32;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let mut gps_ms = now_ms - now_ms.rem_euclid(500);
        gps_clock.store(gps_ms, Ordering::Relaxed);
        let start = Instant::now();
        let mut sim_s = 0.0;
        let mut cmd = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let period = 1.0 / f64::from(rate_hz);
            // Due when real time caught up with the next epoch's sim time.
            let due = start + Duration::from_secs_f64((sim_s + period) / speed);
            let wait = due.saturating_duration_since(Instant::now());
            mux.step((wait.as_millis() as i32).clamp(0, 50));
            // Commands to the chip.
            let mut b = [0u8; 256];
            while let Ok(n) = chip.read(&mut b) {
                if n == 0 {
                    break;
                }
                cmd.extend_from_slice(&b[..n]);
            }
            while let Some(p) = cmd.iter().position(|c| *c == b'\n') {
                let l: Vec<u8> = cmd.drain(..=p).collect();
                let l = String::from_utf8_lossy(&l);
                if let Some(ms) = l
                    .trim()
                    .strip_prefix("$PCAS02,")
                    .and_then(|r| r.split('*').next())
                    .and_then(|v| v.parse::<u32>().ok())
                    && ms > 0
                {
                    // Like the camera's chip as far as checked: up to 10 Hz; 20 and 25 Hz
                    // obeyed too here, as the high-rate profile hopes (not confirmed).
                    rate_hz = (1000 / ms).clamp(1, 25);
                    // Stay on the new rate's grid.
                    let step = i64::from(1000 / rate_hz);
                    gps_ms -= gps_ms.rem_euclid(step);
                }
            }
            if Instant::now() < due {
                continue;
            }
            let steps = (period * 200.0).ceil() as usize;
            for _ in 0..steps {
                drive.step(period / steps as f64);
            }
            sim_s += period;
            gps_ms += (period * 1000.0).round() as i64;
            gps_clock.store(gps_ms, Ordering::Relaxed);
            for l in drive.nmea(gps_ms) {
                if chip.write_all(l.as_bytes()).is_err() {
                    break;
                }
            }
        }
    });
    Ok(Sim {
        thread,
        gps_ms: clock,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nmea::Assembler;

    #[test]
    fn drive_shape_and_nmea() {
        let mut d = Drive::default();
        let mut a = Assembler::default();
        let mut fixes = vec![];
        let t0 = 1_797_584_400_000;
        for i in 0..1800 {
            for _ in 0..20 {
                d.step(0.005);
            }
            for l in d.nmea(t0 + i * 100) {
                fixes.extend(a.push(&l));
            }
        }
        assert!(fixes.len() >= 1790, "{}", fixes.len());
        let vmax = fixes.iter().map(|f| f.speed_mps).fold(0.0, f64::max);
        assert!((vmax - 33.33).abs() < 0.05, "{vmax}");
        let f = &fixes[100];
        assert!(f.valid && f.dated);
        assert_eq!(f.satellites, Some(14));
        assert!((f.acc_m.unwrap() - (0.81f64 + 1.21).sqrt()).abs() < 1e-9);
        assert_eq!(f.fix_name(), "3d");
        assert!((f.lat.unwrap() - ORIGIN.0).abs() < 1e-6);
    }
}
