//! GPS: NMEA 0183 parsing (RMC, GGA, GSA from `/dev/ttyS3`), the fix state for the `gps`
//! status section, and the `GPSData*.txt` log in the stock line format (API.md §8.6).

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use dtt_core::events::GpsSection;

/// Knots to metres per second.
const KNOT_MPS: f64 = 0.514_444;

/// Current GPS state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpsState {
    /// `none`, `2d` or `3d`.
    pub fix: &'static str,
    /// Satellites in use (GGA).
    pub satellites: u32,
    /// Degrees.
    pub lat: Option<f64>,
    /// Degrees.
    pub lon: Option<f64>,
    /// m/s.
    pub speed_mps: Option<f64>,
    /// Degrees true.
    pub heading_deg: Option<f64>,
    /// HDOP (GGA).
    pub hdop: Option<f64>,
    /// UTC Unix seconds of the last valid RMC.
    pub utc_s: Option<i64>,
    /// Monotonic time the last valid RMC arrived (to pair GPS time with the camera clock).
    pub utc_mono_us: Option<u64>,
}

impl GpsState {
    /// The `gps` status section (position omitted without a fix).
    pub fn section(&self) -> GpsSection {
        let has_fix = self.fix != "none" && !self.fix.is_empty();
        GpsSection {
            fix: Some(
                if self.fix.is_empty() {
                    "none"
                } else {
                    self.fix
                }
                .to_owned(),
            ),
            satellites: Some(self.satellites),
            lat: self.lat.filter(|_| has_fix),
            lon: self.lon.filter(|_| has_fix),
            speed_mps: self.speed_mps.filter(|_| has_fix),
            heading_deg: self.heading_deg.filter(|_| has_fix),
            hdop: self.hdop,
        }
    }

    /// True with a valid position.
    pub fn has_fix(&self) -> bool {
        matches!(self.fix, "2d" | "3d") && self.lat.is_some()
    }
}

/// Checks `$...*hh` and returns the sentence body (between `$` and `*`).
pub fn checked_body(line: &str) -> Option<&str> {
    let line = line.trim();
    let body = line.strip_prefix('$')?;
    let (body, sum) = body.rsplit_once('*')?;
    let want = u8::from_str_radix(sum.get(..2)?, 16).ok()?;
    let got = body.bytes().fold(0u8, |a, b| a ^ b);
    (got == want).then_some(body)
}

/// NMEA `ddmm.mmmm` with hemisphere to signed degrees.
fn nmea_deg(v: &str, hemi: &str) -> Option<f64> {
    let x: f64 = v.parse().ok()?;
    let deg = (x / 100.0).trunc();
    let d = deg + (x - deg * 100.0) / 60.0;
    match hemi {
        "N" | "E" => Some(d),
        "S" | "W" => Some(-d),
        _ => None,
    }
}

/// `hhmmss(.ss)` + `ddmmyy` to Unix seconds (UTC; years 2000–2099).
fn rmc_time(t: &str, d: &str) -> Option<i64> {
    let n = |s: &str, r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (hh, mm, ss) = (n(t, 0..2)?, n(t, 2..4)?, n(t, 4..6)?);
    let (day, mon, yy) = (n(d, 0..2)?, n(d, 2..4)?, n(d, 4..6)?);
    let lt = dtt_core::media::LocalTime::parse(&format!(
        "{:04}-{mon:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}",
        2000 + yy
    ))?;
    Some(crate::timefmt::local_to_unix(&lt))
}

impl GpsState {
    /// Applies one NMEA line received at `mono_us`. Returns true if it was a valid RMC (the
    /// once-a-second point that the log records).
    pub fn apply(&mut self, mono_us: u64, line: &str) -> bool {
        let Some(body) = checked_body(line) else {
            return false;
        };
        let f: Vec<&str> = body.split(',').collect();
        let kind = f.first().map(|s| s.get(2..).unwrap_or("")).unwrap_or("");
        match kind {
            "RMC" if f.len() >= 10 => {
                if f[2] != "A" {
                    self.fix = "none";
                    self.lat = None;
                    self.lon = None;
                    return false;
                }
                self.lat = nmea_deg(f[3], f[4]);
                self.lon = nmea_deg(f[5], f[6]);
                self.speed_mps = f[7].parse::<f64>().ok().map(|k| k * KNOT_MPS);
                self.heading_deg = f[8].parse().ok();
                if let Some(t) = rmc_time(f[1], f[9]) {
                    self.utc_s = Some(t);
                    self.utc_mono_us = Some(mono_us);
                }
                if self.fix == "none" || self.fix.is_empty() {
                    self.fix = "2d";
                }
                self.lat.is_some() && self.lon.is_some()
            }
            "GGA" if f.len() >= 9 => {
                self.satellites = f[7].parse().unwrap_or(0);
                self.hdop = f[8].parse().ok();
                if f[6] == "0" {
                    self.fix = "none";
                }
                false
            }
            "GSA" if f.len() >= 3 => {
                self.fix = match f[2] {
                    "2" => "2d",
                    "3" => "3d",
                    _ => "none",
                };
                false
            }
            _ => false,
        }
    }
}

/// One `GPSData*.txt` line in the stock format
/// `"%lld,%c,%f,%f,%d,%d,%.2f,%.2f,%.2f,%s,0,0,0"`, in the A800S's units (API.md Q8,
/// CAMERA-ISSUES A20): `ts` UTC Unix seconds, decimal degrees, column 5 the heading in 0.01°
/// (0–35999), column 6 the speed in cm/s. Our choices: `a1–a3` the G-sensor x, y, z (g) of the
/// strongest reading in that second, `clip` the front clip name being written.
pub fn log_line(
    utc_s: i64,
    lat: f64,
    lon: f64,
    speed_mps: f64,
    heading: f64,
    g: [f32; 3],
    clip: &str,
) -> String {
    format!(
        "{utc_s},A,{lat:.6},{lon:.6},{},{},{:.2},{:.2},{:.2},{clip},0,0,0\n",
        ((heading.rem_euclid(360.0) * 100.0).round() as i64).rem_euclid(36_000),
        (speed_mps * 100.0).round() as i64,
        g[0],
        g[1],
        g[2]
    )
}

/// Appends to `GPSData<index>.txt` in the SD root.
pub struct GpsLog {
    path: PathBuf,
    file: File,
}

impl GpsLog {
    /// Opens a new log with the next free index and writes the `$V02` header.
    pub fn create(sd_root: &Path) -> io::Result<Self> {
        let mut next = 1u32;
        if let Ok(rd) = std::fs::read_dir(sd_root) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if let Some(i) = n
                    .strip_prefix("GPSData")
                    .and_then(|r| r.strip_suffix(".txt"))
                    .and_then(|d| d.parse::<u32>().ok())
                {
                    next = next.max(i + 1);
                }
            }
        }
        let path = sd_root.join(format!("GPSData{next:06}.txt"));
        let mut file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)?;
        file.write_all(b"$V02\n")?;
        Ok(Self { path, file })
    }

    /// Path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends a line (data reaches the card with the next clip fsync; the log is not evidence).
    pub fn append(&mut self, line: &str) -> io::Result<()> {
        self.file.write_all(line.as_bytes())
    }

    /// Flushes to the card.
    pub fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}

/// Deletes `GPSData*.txt` logs not modified within `days` (setting `gps_log_days`, S12).
/// Returns the names removed.
///
/// The days count back from the newest log, not from `now`: a clock set too far ahead (a phone
/// with a wrong date, no GPS fix yet) would make every log look old, and they do not come back.
/// A log dated after `now` says nothing about today and does not count as the newest.
pub fn apply_retention(
    sd_root: &Path,
    days: u32,
    now: std::time::SystemTime,
    keep: &Path,
) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(sd_root) else {
        return Vec::new();
    };
    let mut logs = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if dtt_core::media::is_gps_log_name(&name)
            && let Ok(at) = e.metadata().and_then(|m| m.modified())
        {
            logs.push((name, at));
        }
    }
    let newest = logs.iter().map(|l| l.1).filter(|at| *at <= now).max();
    let limit = std::time::Duration::from_secs(u64::from(days) * 86_400);
    logs.retain(|(name, at)| {
        let path = sd_root.join(name);
        newest
            .and_then(|n| n.duration_since(*at).ok())
            .is_some_and(|age| age > limit)
            && path != keep
            && std::fs::remove_file(path).is_ok()
    });
    logs.into_iter().map(|l| l.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_sum(body: &str) -> String {
        let s = body.bytes().fold(0u8, |a, b| a ^ b);
        format!("${body}*{s:02X}")
    }

    #[test]
    fn rmc_gga_gsa() {
        let mut g = GpsState::default();
        assert!(!g.apply(
            1,
            &with_sum("GPGGA,091500.00,5231.2000,N,01324.3000,E,1,09,0.9,40.0,M,0.0,M,,")
        ));
        assert!(!g.apply(
            2,
            &with_sum("GPGSA,A,3,01,02,03,04,05,06,07,08,09,,,,1.5,0.9,1.2")
        ));
        assert!(g.apply(
            3,
            &with_sum("GPRMC,091500.00,A,5231.2000,N,01324.3000,E,21.6,45.0,181226,,,A")
        ));
        assert_eq!(g.fix, "3d");
        assert_eq!(g.satellites, 9);
        assert!((g.lat.unwrap() - 52.52).abs() < 1e-9);
        assert!((g.lon.unwrap() - 13.405).abs() < 1e-9);
        assert!((g.speed_mps.unwrap() - 11.112).abs() < 1e-3);
        assert_eq!(
            g.utc_s,
            Some(dtt_core::time::parse_rfc3339("2026-12-18T09:15:00Z").unwrap())
        );
        assert!(!g.apply(4, "$GPRMC,bad*00"));
        assert!(!g.apply(5, &with_sum("GPRMC,091501.00,V,,,,,,,181226,,,N")));
        assert!(!g.has_fix());
    }

    /// Retention keeps the logs of the last days that were driven, whatever the clock says.
    #[test]
    fn a_clock_set_ahead_does_not_make_every_log_old() {
        use std::time::{Duration, SystemTime};
        let dir = std::env::temp_dir().join(format!(
            "recorderd-gps-retention-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let day = |n: u64| SystemTime::UNIX_EPOCH + Duration::from_secs((20_000 + n) * 86_400);
        let put = |n: u32, at| {
            let p = dir.join(format!("GPSData{n:06}.txt"));
            let f = std::fs::File::create(&p).unwrap();
            f.set_modified(at).unwrap();
            p
        };
        let left = || {
            let mut v: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        put(1, day(0));
        put(2, day(10));
        let open = put(3, day(35));
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        // Two months ahead: only what is older than 30 days before the newest log goes.
        let removed = apply_retention(&dir, 30, day(100), &open);
        assert_eq!(removed, ["GPSData000001.txt"]);
        // The right time, and a log dated by a clock that was wrong: not the newest.
        put(4, day(400));
        assert!(apply_retention(&dir, 30, day(36), &open).is_empty());
        assert_eq!(
            left(),
            [
                "GPSData000002.txt",
                "GPSData000003.txt",
                "GPSData000004.txt",
                "notes.txt"
            ]
        );
        // The log that is open stays, however old; with no log to count from, none goes.
        put(5, day(80));
        assert_eq!(
            apply_retention(&dir, 30, day(81), &open),
            ["GPSData000002.txt"]
        );
        assert!(apply_retention(&dir, 30, day(1), Path::new("")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_line_parses_with_core_rules() {
        let line = log_line(
            1_797_584_400,
            52.52,
            13.405,
            10.0,
            270.12,
            [0.01, -0.02, 1.0],
            "NO20261218-101500-000101F.mp4",
        );
        // 10 m/s = 1000 cm/s in column 6, 270.12° = 27012 in column 5, as cardv writes them.
        assert!(line.contains(",27012,1000,"), "{line}");
        match dtt_core::media::parse_gps_line(&line) {
            dtt_core::media::GpsLine::Point { point } => {
                assert_eq!(point.t, 1_797_584_400);
                assert!((point.lat - 52.52).abs() < 1e-6);
                assert_eq!(point.speed, Some(36.0));
                assert_eq!(point.heading, Some(270.12));
                assert_eq!(point.clip.as_deref(), Some("NO20261218-101500-000101F.mp4"));
            }
            other => panic!("{other:?}"),
        }
    }
}
