//! GPS log lines written by cardv to `/mnt/mmc/GPSData*.txt`: a `$V0n`
//! header, then `"%lld,%c,%f,%f,%d,%d,%.2f,%.2f,%.2f,%s,0,0,0"`. Only the
//! fields whose meaning is clear (time, fix, lat, lon) are interpreted; the
//! speed and heading columns pass through as numbers.

use serde::Serialize;

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct GpsPoint {
    pub t: i64,
    pub lat: f64,
    pub lon: f64,
    pub speed: f64,
    pub heading: f64,
}

/// Converts ddmm.mmmm to decimal degrees when the value is clearly not
/// already in degrees.
pub fn nmea_to_deg(v: f64, limit: f64) -> f64 {
    if v.abs() <= limit {
        return v;
    }
    let (sign, v) = if v < 0.0 { (-1.0, -v) } else { (1.0, v) };
    let deg = (v / 100.0).floor();
    sign * (deg + (v - deg * 100.0) / 60.0)
}

/// strconv.ParseInt(s, 10, 64) with the error ignored: 0 on syntax errors,
/// saturated on overflow.
fn parse_int_lossy(s: &str) -> i64 {
    crate::httputil::go_atoi(s)
}

/// strconv.ParseFloat(s, 64): decimal and exponent forms, inf/infinity/nan.
fn parse_float(s: &str) -> Option<f64> {
    if s.is_empty() || s.contains('_') {
        return None;
    }
    s.parse::<f64>().ok()
}

/// One line as the Go camweb's parseGPSFile read it: `None` for headers,
/// short lines, no-fix lines, unparsable coordinates and 0,0.
pub fn parse_line(line: &str) -> Option<GpsPoint> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('$') {
        return None;
    }
    let f: Vec<&str> = line.split(',').collect();
    if f.len() < 6 || f[1].trim() != "A" {
        return None;
    }
    let t = parse_int_lossy(f[0].trim());
    let lat = parse_float(f[2].trim())?;
    let lon = parse_float(f[3].trim())?;
    if lat == 0.0 && lon == 0.0 {
        return None;
    }
    let speed = parse_float(f[4].trim()).unwrap_or(0.0);
    let heading = parse_float(f[5].trim()).unwrap_or(0.0);
    Some(GpsPoint {
        t,
        lat: nmea_to_deg(lat, 90.0),
        lon: nmea_to_deg(lon, 180.0),
        speed,
        heading,
    })
}

/// Evenly downsamples to at most `max` points, keeping the last one.
pub fn downsample(pts: Vec<GpsPoint>, max: usize) -> Vec<GpsPoint> {
    if max == 0 || pts.len() <= max {
        return pts;
    }
    let step = pts.len() as f64 / max as f64;
    let mut out: Vec<GpsPoint> = (0..max).map(|i| pts[(i as f64 * step) as usize]).collect();
    if let (Some(o), Some(l)) = (out.last_mut(), pts.last()) {
        *o = *l;
    }
    out
}
