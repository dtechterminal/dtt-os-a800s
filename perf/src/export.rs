//! Result export: CSV (one row per fix) and VBO (the documented text format of GPS data
//! loggers, which common lap and performance analysis tools read).
//!
//! VBO, as documented by its publisher: CRLF lines; a `File created on DD/MM/YYYY @ HH:MM:SS`
//! line; sections in square brackets separated by blank lines; `[header]` names the channels,
//! `[column names]` the columns and `[data]` holds space-separated rows. Latitude and longitude
//! are in minutes (degrees × 60), latitude positive north and **longitude positive west**; time
//! is UTC `HHMMSS.SS`; velocity km/h; heading degrees; height m; vertical velocity m/s.

use std::fmt::Write as _;

use dtt_core::performance::ResultDetail;

use crate::engine::{Row, trace};

/// The export file name for a result.
pub fn file_name(id: &str, format: &str) -> String {
    format!("performance-{id}.{format}")
}

/// CSV with a header row. `t_s` and `distance_m` count from the result's start.
pub fn csv(rows: &[Row], t0: f64) -> String {
    let tr = trace(rows, t0, usize::MAX);
    let mut s = String::with_capacity(rows.len() * 110 + 160);
    s.push_str("time_utc,t_s,distance_m,speed_kmh,speed_mph,speed_mps,lat,lon,heading_deg,alt_m,satellites,hdop,g_long,valid\r\n");
    let o = |v: Option<f64>, dp: usize| v.map_or(String::new(), |x| format!("{x:.dp$}"));
    for (r, p) in rows.iter().zip(&tr) {
        let _ = write!(
            s,
            "{},{:.3},{:.2},{:.2},{:.2},{:.3},{},{},{},{},{},{},{},{}\r\n",
            crate::engine::fmt_time(r.t),
            p.t_s,
            p.distance_m,
            r.speed_mps * 3.6,
            r.speed_mps / 0.44704,
            r.speed_mps,
            o(r.lat, 8),
            o(r.lon, 8),
            o(r.heading_deg, 2),
            o(r.alt_m, 1),
            r.sats.map_or(String::new(), |n| n.to_string()),
            o(r.hdop, 1),
            o(r.g_long, 3),
            u8::from(r.valid)
        );
    }
    s
}

fn date_parts(t: f64) -> (String, String) {
    let s = dtt_core::time::format_rfc3339(t.floor() as i64);
    (
        format!("{}/{}/{}", &s[8..10], &s[5..7], &s[0..4]),
        s[11..19].to_string(),
    )
}

/// VBO text. Rows without a position are left out (the format has no "no fix" marker).
pub fn vbo(detail: &ResultDetail, rows: &[Row], created: f64) -> String {
    let (d, t) = date_parts(created);
    let mut s = String::new();
    let _ = write!(s, "File created on {d} @ {t}\r\n\r\n");
    s.push_str("[header]\r\nsatellites\r\ntime\r\nlatitude\r\nlongitude\r\nvelocity kmh\r\nheading\r\nheight\r\nvertical velocity m/s\r\n\r\n");
    let sm = &detail.summary;
    s.push_str("[comments]\r\n");
    let _ = write!(s, "DTT OS Performance result {}\r\n", sm.id);
    let _ = write!(s, "Kind: {}", sm.kind);
    if let Some(tst) = &sm.test {
        let _ = write!(s, " ({})", tst.label());
    }
    s.push_str("\r\n");
    if let Some(x) = sm.time_s {
        let _ = write!(s, "Time: {x:.2} s\r\n");
    }
    if let Some(x) = sm.distance_m {
        let _ = write!(s, "Distance: {x:.2} m\r\n");
    }
    if let Some(x) = sm.mfdd_mps2 {
        let _ = write!(s, "MFDD: {x:.2} m/s2\r\n");
    }
    let _ = write!(s, "Quality: {}\r\n", sm.quality);
    if let Some(l) = &detail.line {
        let _ = write!(
            s,
            "Start/finish line: {:.7} {:.7} heading {:.1} width {:.0} m\r\n",
            l.lat, l.lon, l.heading_deg, l.width_m
        );
    }
    for lap in &detail.laps_list {
        let _ = write!(s, "Lap {}: {:.2} s\r\n", lap.n, lap.time_s);
    }
    s.push_str("\r\n[column names]\r\nsats time lat long velocity heading height vert-vel\r\n\r\n[data]\r\n");
    let mut prev: Option<&Row> = None;
    for r in rows {
        let (Some(lat), Some(lon)) = (r.lat, r.lon) else {
            continue;
        };
        let secs = r.t.rem_euclid(86_400.0);
        let hh = (secs / 3600.0).floor();
        let mm = ((secs - hh * 3600.0) / 60.0).floor();
        let ss = secs - hh * 3600.0 - mm * 60.0;
        let vv = match (prev, r.alt_m) {
            (Some(p), Some(a)) if r.t > p.t => p.alt_m.map_or(0.0, |pa| (a - pa) / (r.t - p.t)),
            _ => 0.0,
        };
        let _ = write!(
            s,
            "{:03} {:02}{:02}{:05.2} {:+012.5} {:+012.5} {:07.3} {:06.2} {:+09.2} {:+07.2}\r\n",
            r.sats.unwrap_or(0).min(999),
            hh as u32,
            mm as u32,
            ss.min(59.99),
            lat * 60.0,
            -lon * 60.0,
            r.speed_mps * 3.6,
            r.heading_deg.unwrap_or(0.0),
            r.alt_m.unwrap_or(0.0),
            vv,
        );
        prev = Some(r);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_core::performance::ResultSummary;

    fn rows() -> Vec<Row> {
        vec![
            Row {
                t: 1_797_584_400.25,
                valid: true,
                lat: Some(51.5),
                lon: Some(-1.25),
                speed_mps: 10.0,
                heading_deg: Some(90.0),
                alt_m: Some(100.0),
                sats: Some(9),
                hdop: Some(0.8),
                g_long: Some(0.1),
            },
            Row {
                t: 1_797_584_400.35,
                valid: true,
                lat: Some(51.5),
                lon: Some(-1.2499),
                speed_mps: 11.0,
                heading_deg: Some(90.0),
                alt_m: Some(100.5),
                sats: Some(9),
                hdop: None,
                g_long: None,
            },
            Row {
                t: 1_797_584_400.45,
                ..Default::default()
            },
        ]
    }

    #[test]
    fn csv_rows() {
        let c = csv(&rows(), 1_797_584_400.25);
        let lines: Vec<&str> = c.split("\r\n").collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(
            lines[1],
            "2026-12-18T09:00:00.250Z,0.000,0.00,36.00,22.37,10.000,51.50000000,-1.25000000,90.00,100.0,9,0.8,0.100,1"
        );
        assert!(lines[2].starts_with("2026-12-18T09:00:00.350Z,0.100,1.05,39.60,"));
    }

    #[test]
    fn vbo_layout() {
        let d = ResultDetail {
            summary: ResultSummary {
                id: "20261218-090000-a".into(),
                kind: "accel".into(),
                time_s: Some(5.55),
                quality: "good".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let v = vbo(&d, &rows(), 1_797_584_405.0);
        assert!(v.starts_with(
            "File created on 18/12/2026 @ 09:00:05\r\n\r\n[header]\r\nsatellites\r\n"
        ));
        assert!(v.contains("Time: 5.55 s\r\n"));
        let data = v.split("[data]\r\n").nth(1).unwrap();
        let l: Vec<&str> = data.split("\r\n").filter(|l| !l.is_empty()).collect();
        assert_eq!(l.len(), 2, "the row without a position is left out");
        assert_eq!(
            l[0],
            "009 090000.25 +03090.00000 +00075.00000 036.000 090.00 +00100.00 +000.00"
        );
        assert!(l[1].ends_with("+00100.50 +005.00"), "{}", l[1]);
        assert!(!v.contains('\n') || v.matches('\n').count() == v.matches("\r\n").count());
    }
}
