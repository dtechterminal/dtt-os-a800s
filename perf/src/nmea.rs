//! NMEA 0183 as the A800S's Unicore URANUS5 sends it (docs/research/a800s-firmware.md, "GPS
//! and motion sensors"): `$GNRMC`, `$GNGGA`, `$GNGLL`, two `$GNGSA`, `$GPGSV`, `$BDGSV`,
//! `$GPTXT`, one epoch at a time, time stamped `hhmmss.sss`.
//!
//! [`Assembler`] turns sentences into one [`Fix`] per epoch: RMC gives validity, speed, course
//! and date; GGA satellites, HDOP and altitude; GSA the fix type. A fix is emitted as soon as
//! the epoch has both RMC and GGA, or when the next epoch starts.

/// Checks the `*hh` checksum. Returns the body between `$` and `*` when it matches.
pub fn checked_body(line: &str) -> Option<&str> {
    let line = line.trim_end_matches(['\r', '\n']);
    let rest = line.strip_prefix('$')?;
    let (body, sum) = rest.rsplit_once('*')?;
    if sum.len() != 2 {
        return None;
    }
    let want = u8::from_str_radix(sum, 16).ok()?;
    (checksum(body) == want).then_some(body)
}

/// XOR of the bytes between `$` and `*`.
pub fn checksum(body: &str) -> u8 {
    body.bytes().fold(0, |a, b| a ^ b)
}

/// `$<body>*hh\r\n`.
pub fn sentence(body: &str) -> String {
    format!("${body}*{:02X}\r\n", checksum(body))
}

/// The sentence type without the talker (`RMC` for `$GNRMC`), for any well-formed line,
/// checksum not checked.
pub fn kind(line: &str) -> Option<&str> {
    let s = line.strip_prefix('$')?;
    let head = s.split([',', '*']).next()?;
    if head.starts_with('P') {
        // Proprietary: `$PCAS02` → `PCAS02`.
        return Some(head);
    }
    head.get(2..)
}

/// Time of day of a timed sentence, in milliseconds since midnight (`RMC`, `GGA`, `GLL`,
/// `ZDA`). Works on unchecked lines (the mux only routes).
pub fn time_of_day_ms(line: &str) -> Option<u32> {
    let k = kind(line)?;
    let body = line.strip_prefix('$')?.split('*').next()?;
    let f: Vec<&str> = body.split(',').collect();
    let t = match k {
        "RMC" | "GGA" | "ZDA" => f.get(1)?,
        "GLL" => f.get(5)?,
        _ => return None,
    };
    parse_hms_ms(t)
}

/// `hhmmss[.s…]` → milliseconds since midnight.
pub fn parse_hms_ms(t: &str) -> Option<u32> {
    if t.len() < 6 || !t.as_bytes()[..6].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let h: u32 = t[0..2].parse().ok()?;
    let m: u32 = t[2..4].parse().ok()?;
    let s: u32 = t[4..6].parse().ok()?;
    if h > 23 || m > 59 || s > 60 {
        return None;
    }
    let ms = match t.get(6..) {
        None | Some("") => 0,
        Some(frac) => {
            let frac = frac.strip_prefix('.')?;
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut v = 0u32;
            for (i, b) in frac.bytes().take(3).enumerate() {
                v += (b - b'0') as u32 * [100, 10, 1][i];
            }
            v
        }
    };
    Some(((h * 60 + m) * 60 + s) * 1000 + ms)
}

/// `ddmm.mmmm` + hemisphere → signed degrees.
pub fn parse_coord(v: &str, hemi: &str) -> Option<f64> {
    let dot = v.find('.').unwrap_or(v.len());
    if dot < 3 {
        return None;
    }
    let deg: f64 = v[..dot - 2].parse().ok()?;
    let min: f64 = v[dot - 2..].parse().ok()?;
    if !(0.0..60.0).contains(&min) {
        return None;
    }
    let d = deg + min / 60.0;
    match hemi {
        "N" | "E" => Some(d),
        "S" | "W" => Some(-d),
        _ => None,
    }
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// One epoch's solution.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fix {
    /// GPS time: Unix milliseconds when the RMC date is known, else milliseconds since
    /// midnight (see [`Fix::dated`]).
    pub t_ms: i64,
    /// `t_ms` is a Unix time (RMC carried a date).
    pub dated: bool,
    /// RMC status `A`.
    pub valid: bool,
    /// Degrees.
    pub lat: Option<f64>,
    /// Degrees.
    pub lon: Option<f64>,
    /// Ground speed, m/s (RMC knots × 0.514444…).
    pub speed_mps: f64,
    /// Course over ground, degrees, when given.
    pub heading_deg: Option<f64>,
    /// Satellites in use (GGA).
    pub satellites: Option<u32>,
    /// HDOP (GGA, else GSA).
    pub hdop: Option<f64>,
    /// Altitude above mean sea level, m (GGA).
    pub alt_m: Option<f64>,
    /// GSA fix type: 1 none, 2 2D, 3 3D.
    pub fix_type: Option<u8>,
    /// Horizontal accuracy, 1σ metres, from `GST` (latitude and longitude errors combined),
    /// when the receiver sends it.
    pub acc_m: Option<f64>,
    /// Satellites used per system, by NMEA system id (1 GPS, 2 GLONASS, 3 Galileo, 4 BeiDou),
    /// from the GSA lines (of the previous epoch: they follow RMC and GGA).
    pub used: [u32; 5],
    /// Satellites in view per system (GSV), same indexing and timing.
    pub in_view: [u32; 5],
}

/// NMEA system id of a GSV talker (`GP` 1, `GL` 2, `GA` 3, `GB`/`BD` 4).
pub fn talker_system(talker: &str) -> Option<usize> {
    match talker {
        "GP" => Some(1),
        "GL" => Some(2),
        "GA" => Some(3),
        "GB" | "BD" => Some(4),
        _ => None,
    }
}

impl Fix {
    /// Seconds (GPS time) as f64.
    pub fn t(&self) -> f64 {
        self.t_ms as f64 / 1000.0
    }

    /// `none`, `2d` or `3d`.
    pub fn fix_name(&self) -> &'static str {
        match (self.valid, self.fix_type) {
            (false, _) => "none",
            (true, Some(3)) => "3d",
            (true, Some(1)) => "none",
            (true, _) => "2d",
        }
    }
}

const KNOT_MPS: f64 = 1852.0 / 3600.0;

/// Groups sentences into epochs and emits one [`Fix`] per epoch.
#[derive(Debug, Default)]
pub struct Assembler {
    cur_tod: Option<u32>,
    cur: Fix,
    have_rmc: bool,
    have_gga: bool,
    emitted: bool,
    /// Last known date (Unix ms at midnight), so GGA-only epochs and later epochs keep a date.
    midnight_ms: Option<i64>,
    /// GSA comes after RMC and GGA, so a fix carries the previous epoch's fix type.
    last_fix_type: Option<u8>,
    gsa_seen: bool,
    /// GST, like GSA, may follow the epoch's RMC and GGA.
    last_acc: Option<f64>,
    epoch_used: [u32; 5],
    last_used: [u32; 5],
    epoch_view: [u32; 5],
    last_view: [u32; 5],
    /// Sentences with a bad checksum (diagnostics).
    pub bad_checksums: u64,
}

impl Assembler {
    /// Feeds one line; returns a fix when an epoch is complete.
    pub fn push(&mut self, line: &str) -> Option<Fix> {
        let Some(body) = checked_body(line) else {
            if line.starts_with('$') {
                self.bad_checksums += 1;
            }
            return None;
        };
        let f: Vec<&str> = body.split(',').collect();
        let k = f[0].get(2..).unwrap_or("");
        let mut out = None;
        let tod = match k {
            "RMC" | "GGA" => f.get(1).and_then(|t| parse_hms_ms(t)),
            _ => None,
        };
        if let Some(t) = tod
            && self.cur_tod != Some(t)
        {
            out = self.finish();
            self.cur_tod = Some(t);
            self.cur = Fix {
                t_ms: t as i64,
                fix_type: self.last_fix_type,
                acc_m: self.last_acc,
                used: if self.epoch_used.iter().any(|n| *n > 0) {
                    self.epoch_used
                } else {
                    self.last_used
                },
                in_view: if self.epoch_view.iter().any(|n| *n > 0) {
                    self.epoch_view
                } else {
                    self.last_view
                },
                ..Fix::default()
            };
            self.gsa_seen = false;
            if self.epoch_used.iter().any(|n| *n > 0) {
                self.last_used = self.epoch_used;
            }
            if self.epoch_view.iter().any(|n| *n > 0) {
                self.last_view = self.epoch_view;
            }
            self.epoch_used = [0; 5];
            self.epoch_view = [0; 5];
            if let Some(m) = self.midnight_ms {
                self.cur.t_ms = m + t as i64;
                self.cur.dated = true;
            }
            self.have_rmc = false;
            self.have_gga = false;
            self.emitted = false;
        }
        match k {
            "RMC" if f.len() >= 10 => self.rmc(&f),
            "GGA" if f.len() >= 10 => self.gga(&f),
            "GSA" if f.len() >= 3 => {
                if let Ok(t) = f[2].parse::<u8>() {
                    // Two GSA lines (GPS, BeiDou): keep the best type of this epoch.
                    let best = if self.gsa_seen {
                        self.last_fix_type.map_or(t, |o| o.max(t))
                    } else {
                        t
                    };
                    self.gsa_seen = true;
                    self.last_fix_type = Some(best);
                    self.cur.fix_type = Some(best);
                }
                if self.cur.hdop.is_none()
                    && let Some(h) = f.get(16).and_then(|v| v.parse::<f64>().ok())
                {
                    self.cur.hdop = Some(h);
                }
                // NMEA 4.10 system id in field 18; older talkers (GP/GL/BD) say it in the name.
                let sys = f
                    .get(18)
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|s| (1..=4).contains(s))
                    .or_else(|| talker_system(f[0].get(..2).unwrap_or("")));
                if let Some(sys) = sys {
                    let n = f[3..f.len().min(15)]
                        .iter()
                        .filter(|p| !p.is_empty())
                        .count();
                    self.epoch_used[sys] += n as u32;
                }
            }
            "GSV" if f.len() >= 4 => {
                if let (Some(sys), Ok(n)) = (
                    talker_system(f[0].get(..2).unwrap_or("")),
                    f[3].parse::<u32>(),
                ) {
                    self.epoch_view[sys] = n;
                }
            }
            "GST" if f.len() >= 8 => {
                let e = |i: usize| {
                    f[i].parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                };
                if let (Some(a), Some(b)) = (e(6), e(7)) {
                    let acc = (a * a + b * b).sqrt();
                    self.last_acc = Some(acc);
                    self.cur.acc_m = Some(acc);
                }
            }
            _ => {}
        }
        if self.have_rmc && self.have_gga && !self.emitted {
            self.emitted = true;
            return Some(self.cur.clone());
        }
        out
    }

    /// Ends the current epoch (e.g. at a timeout); returns its fix if not yet emitted.
    pub fn finish(&mut self) -> Option<Fix> {
        if self.have_rmc && !self.emitted {
            self.emitted = true;
            return Some(self.cur.clone());
        }
        None
    }

    fn rmc(&mut self, f: &[&str]) {
        self.have_rmc = true;
        self.cur.valid = f[2] == "A";
        if let (Some(lat), Some(lon)) = (parse_coord(f[3], f[4]), parse_coord(f[5], f[6])) {
            self.cur.lat = Some(lat);
            self.cur.lon = Some(lon);
        }
        self.cur.speed_mps = f[7].parse::<f64>().map_or(0.0, |k| k * KNOT_MPS);
        self.cur.heading_deg = f[8]
            .parse::<f64>()
            .ok()
            .filter(|h| (0.0..=360.0).contains(h));
        let d = f[9];
        if d.len() == 6 && d.bytes().all(|b| b.is_ascii_digit()) {
            let dd: u32 = d[0..2].parse().unwrap_or(0);
            let mm: u32 = d[2..4].parse().unwrap_or(0);
            let yy: i64 = d[4..6].parse().unwrap_or(0);
            if (1..=31).contains(&dd) && (1..=12).contains(&mm) {
                let midnight = days_from_civil(2000 + yy, mm, dd) * 86_400_000;
                self.midnight_ms = Some(midnight);
                if let Some(t) = self.cur_tod {
                    self.cur.t_ms = midnight + t as i64;
                    self.cur.dated = true;
                }
            }
        }
        if !self.cur.valid {
            self.cur.lat = None;
            self.cur.lon = None;
        }
    }

    fn gga(&mut self, f: &[&str]) {
        self.have_gga = true;
        self.cur.satellites = f[7].parse().ok();
        if let Ok(h) = f[8].parse::<f64>() {
            self.cur.hdop = Some(h);
        }
        self.cur.alt_m = f[9].parse().ok();
        if f[6] == "0" {
            self.cur.valid = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No-fix epoch as the owner's camera sends it at 2 Hz (research note).
    const NOFIX: &[&str] = &[
        "$GNRMC,101500.000,V,,,,,,,191226,,,N,V*",
        "$GNGGA,101500.000,,,,,0,00,25.5,,,,,,*",
        "$GNGSA,A,1,,,,,,,,,,,,,25.5,25.5,25.5,1*",
        "$GPGSV,1,1,00,0*",
    ];

    fn fix_line(body_without_star: &str) -> String {
        let b = body_without_star
            .trim_start_matches('$')
            .trim_end_matches('*');
        sentence(b)
    }

    #[test]
    fn checksum_round_trip() {
        let s = sentence("PCAS02,100");
        assert_eq!(s, "$PCAS02,100*1E\r\n");
        assert_eq!(sentence("PCAS02,500"), "$PCAS02,500*1A\r\n");
        assert!(checked_body(&s).is_some());
        assert!(checked_body("$PCAS02,100*1F").is_none());
        assert!(checked_body("PCAS02,100*1E").is_none());
    }

    #[test]
    fn times_and_kinds() {
        assert_eq!(parse_hms_ms("101500.500"), Some(36_900_500));
        assert_eq!(parse_hms_ms("101500.5"), Some(36_900_500));
        assert_eq!(parse_hms_ms("101500"), Some(36_900_000));
        assert_eq!(parse_hms_ms("1015"), None);
        assert_eq!(parse_hms_ms("251500.0"), None);
        assert_eq!(kind("$GNRMC,1"), Some("RMC"));
        assert_eq!(kind("$PCAS02,100*1E"), Some("PCAS02"));
        assert_eq!(
            time_of_day_ms("$GNGLL,,,,,101500.100,V,N*00"),
            Some(36_900_100)
        );
        assert_eq!(time_of_day_ms("$GNGSA,A,1*00"), None);
    }

    #[test]
    fn coords() {
        let lat = parse_coord("5231.2000", "N").unwrap();
        assert!((lat - 52.52).abs() < 1e-9);
        let lon = parse_coord("01324.3000", "W").unwrap();
        assert!((lon + 13.405).abs() < 1e-9);
        assert!(parse_coord("12", "N").is_none());
        assert!(parse_coord("5261.0", "N").is_none());
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 19), 20_806);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn no_fix_epoch() {
        let mut a = Assembler::default();
        let mut out = vec![];
        for l in NOFIX {
            out.extend(a.push(&fix_line(l)));
        }
        assert_eq!(out.len(), 1);
        let f = &out[0];
        assert!(!f.valid);
        assert!(f.dated);
        assert_eq!(f.t_ms, (20_806 * 86_400 + 36_900) * 1000);
        assert_eq!(f.satellites, Some(0));
        assert_eq!(f.fix_name(), "none");
    }

    #[test]
    fn valid_epochs_emit_once_each() {
        let mut a = Assembler::default();
        let lines = [
            "GNRMC,101500.100,A,5231.2000,N,01324.3000,E,19.438,90.50,191226,,,A,V",
            "GNGGA,101500.100,5231.2000,N,01324.3000,E,1,11,0.8,34.5,M,0.0,M,,",
            "GNGSA,A,3,01,02,03,,,,,,,,,,1.2,0.8,0.9,1",
            "GNGSA,A,3,21,22,,,,,,,,,,,1.2,0.8,0.9,4",
            "GNGST,101500.100,1.1,2.0,1.5,30.0,1.2,1.6,2.5",
            "GPGSV,3,1,11,01,40,083,46,02,17,308,41,03,07,344,39,04,22,228,45",
            "BDGSV,2,1,07,21,40,083,46,22,17,308,41,23,07,344,39,24,22,228,45",
            "GNRMC,101500.200,A,5231.2010,N,01324.3000,E,19.500,90.40,191226,,,A,V",
        ];
        let mut out = vec![];
        for l in lines {
            out.extend(a.push(&sentence(l)));
        }
        assert_eq!(out.len(), 1, "second epoch waits for its GGA");
        let f = &out[0];
        assert!(f.valid);
        assert!((f.speed_mps - 10.0).abs() < 0.001, "{}", f.speed_mps);
        assert_eq!(f.heading_deg, Some(90.5));
        assert_eq!(f.satellites, Some(11));
        assert_eq!(f.hdop, Some(0.8));
        assert_eq!(f.fix_type, None, "GSA came after the fix was emitted");
        assert_eq!(f.fix_name(), "2d");
        let last = a.finish().unwrap();
        assert_eq!(last.t_ms - f.t_ms, 100);
        assert_eq!(f.acc_m, None);
        assert!((last.acc_m.unwrap() - 2.0).abs() < 1e-9, "GST carried over");
        assert_eq!(last.used, [0, 3, 0, 0, 2], "GSA per system");
        assert_eq!(last.in_view, [0, 11, 0, 0, 7], "GSV per system");
        assert_eq!(
            last.fix_name(),
            "3d",
            "carried over from the previous epoch"
        );
        assert!(a.push("$GNRMC,garbage*00").is_none());
        assert_eq!(a.bad_checksums, 1);
    }
}
