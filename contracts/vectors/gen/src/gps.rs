//! GPS log line vectors (Go camweb gps.go is the reference for today).

use crate::clip::is_v1_clip;
use serde_json::{Value, json};

/// Plain decimal float syntax accepted by both Go `strconv.ParseFloat` and Rust: an optional
/// sign, digits with an optional fraction (or a bare fraction), an optional exponent. Inputs
/// outside this subset (hex floats, inf/nan, underscores) are not used for camweb assertions.
fn go_float_syntax(s: &str) -> bool {
    let b = s.strip_prefix(['+', '-']).unwrap_or(s).as_bytes();
    let mut i = 0;
    let int_digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    i += int_digits;
    let mut frac_digits = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac_digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        i += frac_digits;
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        if exp == 0 {
            return false;
        }
        i += exp;
    }
    i == b.len()
}

fn go_float(s: &str) -> Option<f64> {
    go_float_syntax(s).then(|| s.parse().expect("checked syntax"))
}

fn go_int(s: &str) -> Option<i64> {
    let d = s.strip_prefix(['+', '-']).unwrap_or(s);
    (!d.is_empty() && d.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse().expect("digits"))
}

/// v1: `^[+-]?[0-9]+(\.[0-9]+)?$`.
fn v1_decimal(s: &str) -> Option<f64> {
    let d = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = d.split_once('.').unwrap_or((d, "1"));
    let all = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit());
    (all(int) && all(frac)).then(|| s.parse().expect("decimal"))
}

/// camweb gps.go nmeaToDeg.
fn nmea_to_deg(v: f64, limit: f64) -> f64 {
    if v.abs() <= limit {
        return v;
    }
    let (sign, v) = if v < 0.0 { (-1.0, -v) } else { (1.0, v) };
    let deg = (v / 100.0).floor();
    sign * (deg + (v - deg * 100.0) / 60.0)
}

/// Go camweb parseGPSFile() for one line (bufio.ScanLines already dropped \n and \r).
pub fn camweb_gps(line: &str) -> Value {
    let line = line.trim();
    if line.is_empty() || line.starts_with('$') {
        return json!({"accepted": false});
    }
    let f: Vec<&str> = line.split(',').map(str::trim).collect();
    if f.len() < 6 || f[1] != "A" {
        return json!({"accepted": false});
    }
    let t = go_int(f[0]).unwrap_or(0); // error ignored -> 0
    let (Some(lat), Some(lon)) = (go_float(f[2]), go_float(f[3])) else {
        return json!({"accepted": false});
    };
    if lat == 0.0 && lon == 0.0 {
        return json!({"accepted": false});
    }
    json!({"accepted": true, "t": t, "lat": nmea_to_deg(lat, 90.0), "lon": nmea_to_deg(lon, 180.0),
           "speed": go_float(f[4]).unwrap_or(0.0), "heading": go_float(f[5]).unwrap_or(0.0)})
}

pub fn v1_gps(line: &str) -> Value {
    let line = line.trim();
    if line.is_empty() {
        return json!({"kind": "empty"});
    }
    if let Some(v) = line.strip_prefix('$') {
        return json!({"kind": "header", "version": v});
    }
    let f: Vec<&str> = line.split(',').map(str::trim).collect();
    if f.len() < 6 {
        return json!({"kind": "invalid", "error": "fields"});
    }
    if f[1] != "A" {
        return json!({"kind": "nofix", "status": f[1]});
    }
    if !(1..=12).contains(&f[0].len()) || !f[0].bytes().all(|c| c.is_ascii_digit()) {
        return json!({"kind": "invalid", "error": "ts"});
    }
    let (Some(lat), Some(lon)) = (v1_decimal(f[2]), v1_decimal(f[3])) else {
        return json!({"kind": "invalid", "error": "latlon"});
    };
    if lat == 0.0 && lon == 0.0 {
        return json!({"kind": "invalid", "error": "zero"});
    }
    let (lat, lon) = (nmea_to_deg(lat, 90.0), nmea_to_deg(lon, 180.0));
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return json!({"kind": "invalid", "error": "range"});
    }
    let num = |i: usize| f.get(i).and_then(|s| v1_decimal(s));
    let clip = f.get(9).copied().filter(|c| is_v1_clip(c));
    // Column 5 is the heading in 0.01 degrees, column 6 the speed in cm/s (Q8): v1 gives degrees
    // and km/h (cm/s x 36 / 1000).
    json!({"kind": "point", "t": f[0].parse::<i64>().expect("digits"), "lat": lat, "lon": lon,
           "speed": num(5).map(|v| v * 36.0 / 1000.0), "heading": num(4).map(|v| v / 100.0),
           "aux": [num(6), num(7), num(8)], "clip": clip})
}

pub fn vectors() -> Value {
    let lines: [(&str, &str); 23] = [
        ("$V02", "header line"),
        (
            "1797584400,A,52.520000,13.405000,40,45,0.00,0.00,0.00,NO20261217-101500-000101F.mp4,0,0,0",
            "decimal degrees as written by the camweb mock",
        ),
        (
            "1766000002,A,5231.2000,01324.3000,41,46,0,0,0,x,0,0,0",
            "ddmm.mmmm, from camweb TestGPSParse; clip field not a clip name",
        ),
        ("1766000001,V,0,0,0,0,0,0,0,x,0,0,0", "status V = no fix"),
        (
            "1797584401,A,-33.856784,151.215297,0,270,0.12,-0.98,0.05,EV20261217-101642-000201F.mp4,0,0,0",
            "southern hemisphere, negative latitude, aux values",
        ),
        (
            "1797584402,A,-3351.4070,15112.9178,12,90,0,0,0,x,0,0,0",
            "negative ddmm.mmmm",
        ),
        (
            "1797584403,A,0.500000,0.500000,5,0,0,0,0,x,0,0,0",
            "near 0/0 in decimal degrees: kept as degrees (no conversion)",
        ),
        (
            "1797584404,A,0030.0000,0130.0000,5,0,0,0,0,x,0,0,0",
            "AMBIGUOUS: ddmm.mmmm 0deg30' / 1deg30' is read as 30deg / 130deg by the camweb heuristic \
             (and v1, which keeps it until Phase 0 shows the real format)",
        ),
        (
            "1797584405,A,0,0,0,0,0,0,0,x,0,0,0",
            "fix flag with 0/0 position",
        ),
        ("1797584406,A,52.52,13.405,40,45", "exactly 6 fields"),
        ("1797584407,A,52.52,13.405,40", "5 fields"),
        (
            "  1797584408 , A , 52.52 , 13.405 , 40 , 45 ,0,0,0,x,0,0,0  ",
            "spaces around fields",
        ),
        (
            "1797584409,A,52.52,13.405,fast,north,0,0,0,x,0,0,0",
            "non-numeric speed/heading: camweb 0, v1 null",
        ),
        (
            "17975844x0,A,52.52,13.405,40,45,0,0,0,x,0,0,0",
            "bad timestamp: camweb t=0, v1 rejects",
        ),
        (
            "1797584410,A,1e1,13.405,40,45,0,0,0,x,0,0,0",
            "exponent notation: camweb accepts, v1 rejects",
        ),
        (
            "1797584411,A,95.0000,13.405,40,45,0,0,0,x,0,0,0",
            "95 > 90 is treated as ddmm: 0deg95' = 1.5833",
        ),
        ("1797584412,A,52.52,,40,45,0,0,0,x,0,0,0", "empty longitude"),
        (
            "1797584413,a,52.52,13.405,40,45,0,0,0,x,0,0,0",
            "lowercase status",
        ),
        (
            "1797584414,A,9100.0000,13.405,40,45,0,0,0,x,0,0,0",
            "ddmm 91deg: camweb keeps 91.0, v1 rejects as out of range",
        ),
        ("", "empty line"),
        (
            "1797584415,A,12.971600,77.594600,27012,1000,0.01,-0.02,1.00,NO20261217-101500-000101F.mp4,0,0,0",
            "A800S shape: column 5 heading 270.12 deg (0.01 deg), column 6 1000 cm/s = 36 km/h",
        ),
        (
            "1780722632,A,12.972100,77.595100,10980,2618,1.31,2.05,2.60,NO20260606-102649-070189B.mp4,0,0,0",
            "columns 5-6 from a line of the owner's A800S (13 Dec drive; position not the real one): 109.8 deg, 2618 cm/s = 94.248 km/h",
        ),
        (
            "1780722633,A,12.972100,77.595100,35999,0,0.00,0.00,0.00,x,0,0,0",
            "parked, heading at the top of its range (359.99 deg)",
        ),
    ];
    let cases: Vec<Value> = lines
        .iter()
        .map(|(l, note)| json!({"line": l, "note": note, "v1": v1_gps(l), "camweb_today": camweb_gps(l)}))
        .collect();
    json!({
        "description": "GPS log lines (/mnt/mmc/GPSData*.txt). Stock line format per camweb gps.go: \
                        \"%lld,%c,%f,%f,%d,%d,%.2f,%.2f,%.2f,%s,0,0,0\" after a \"$V0n\" header. \
                        'camweb_today' is Go camweb parseGPSFile() for that single line (no downsampling). \
                        'v1' is the contract for the core parser. Compare floats with an absolute tolerance \
                        of 1e-9. Column 5 is the heading in 0.01 degrees and column 6 the speed in cm/s \
                        (docs/API.md Q8): v1 'heading' is degrees (column 5 / 100) and 'speed' km/h \
                        (column 6 x 36 / 1000); 'camweb_today' keeps the raw columns under the Go names. \
                        The meaning of columns 7-9 (aux) is not yet confirmed.",
        "float_tolerance": 1e-9,
        "cases": cases,
    })
}
