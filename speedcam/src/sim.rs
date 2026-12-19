//! Bench test tracks for `speedcamd run --sim-track FILE|bench` (speedcam/README.md "Bench
//! test"): the whole announce pipeline (engine, speech, the recorder's speaker, the screen's
//! feed) without a GPS fix, for a camera sitting on a desk. Lab only: never in a service.
//!
//! A track is text, one item per line (`#` starts a comment):
//!
//! ```text
//! camera LAT LON TYPE LIMIT_KMH|- BEARING_DEG|- [bidirectional]
//! fix T_S LAT LON SPEED_KMH COURSE_DEG|-
//! $GNRMC,…                      NMEA as recorded (perfd gps --log, the mux's lines)
//! ```
//!
//! `fix` lines are played at `T_S` seconds after the start. NMEA lines go through the same
//! assembler as the mux's, one fix per epoch, timed by the receiver's own clock (0.5 s apart
//! when it has none). `camera` lines replace the stored list for the run (all types alerted);
//! without any, the list in `/data/speedcams` is used, for a recorded drive past real cameras.

use dtt_core::speedcams::{Camera, Kind, Layer, cell_key, cell_of};

use crate::geo::travel;

/// One fix of a track, `t` seconds from its start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackFix {
    pub t: f64,
    pub valid: bool,
    pub lat: f64,
    pub lon: f64,
    pub speed_mps: f64,
    pub course_deg: Option<f64>,
}

/// A parsed track.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    /// In cell order (as the index wants).
    pub cameras: Vec<Camera>,
    pub fixes: Vec<TrackFix>,
}

impl Track {
    /// Seconds from the first fix to the last.
    pub fn duration_s(&self) -> f64 {
        match (self.fixes.first(), self.fixes.last()) {
            (Some(a), Some(b)) => b.t - a.t,
            _ => 0.0,
        }
    }
}

fn num(s: Option<&str>, what: &str, line: usize) -> Result<f64, String> {
    s.and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("line {line}: {what} missing or not a number"))
}

fn opt_num(s: Option<&str>, what: &str, line: usize) -> Result<Option<f64>, String> {
    match s {
        Some("-") => Ok(None),
        v => num(v, what, line).map(Some),
    }
}

/// Parses a track (see the module docs).
pub fn parse(text: &str) -> Result<Track, String> {
    let mut t = Track::default();
    let mut asm = perf::nmea::Assembler::default();
    // NMEA timing: (first receiver time ms, last track time).
    let mut nmea_t0: Option<i64> = None;
    let mut last_t = -0.5;
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('$') {
            if let Some(f) = asm.push(line) {
                let t0 = *nmea_t0.get_or_insert(f.t_ms);
                let mut ts = (f.t_ms - t0) as f64 / 1000.0;
                if !(ts > last_t && ts - last_t < 60.0) {
                    ts = last_t + 0.5;
                }
                last_t = ts;
                t.fixes.push(TrackFix {
                    t: ts,
                    valid: f.valid && f.lat.is_some() && f.lon.is_some(),
                    lat: f.lat.unwrap_or(f64::NAN),
                    lon: f.lon.unwrap_or(f64::NAN),
                    speed_mps: f.speed_mps,
                    course_deg: f.heading_deg,
                });
            }
            continue;
        }
        let mut w = line.split_whitespace();
        match w.next() {
            Some("camera") => {
                let lat = num(w.next(), "latitude", n)?;
                let lon = num(w.next(), "longitude", n)?;
                let kind = w
                    .next()
                    .and_then(Kind::parse)
                    .ok_or_else(|| format!("line {n}: type missing or unknown"))?;
                let limit = opt_num(w.next(), "limit", n)?;
                let bearing = opt_num(w.next(), "bearing", n)?;
                let bidirectional = match w.next() {
                    None => false,
                    Some("bidirectional") => true,
                    Some(o) => return Err(format!("line {n}: unexpected {o:?}")),
                };
                if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                    return Err(format!("line {n}: position out of range"));
                }
                if limit.is_some_and(|l| !(1.0..=250.0).contains(&l))
                    || bearing.is_some_and(|b| !(0.0..=360.0).contains(&b))
                {
                    return Err(format!("line {n}: limit or bearing out of range"));
                }
                t.cameras.push(Camera {
                    lat_e7: (lat * 1e7).round() as i32,
                    lon_e7: (lon * 1e7).round() as i32,
                    kind,
                    limit_kmh: limit.map(|l| l as u8),
                    bearing_ddeg: bearing.map(|b| ((b * 10.0).round() as u16) % 3600),
                    bidirectional,
                    layer: Layer::Govt,
                });
            }
            Some("fix") => {
                let ts = num(w.next(), "time", n)?;
                let lat = num(w.next(), "latitude", n)?;
                let lon = num(w.next(), "longitude", n)?;
                let kmh = num(w.next(), "speed", n)?;
                let course = opt_num(w.next(), "course", n)?;
                if ts <= last_t {
                    return Err(format!("line {n}: time does not increase"));
                }
                last_t = ts;
                t.fixes.push(TrackFix {
                    t: ts,
                    valid: true,
                    lat,
                    lon,
                    speed_mps: kmh / 3.6,
                    course_deg: course,
                });
            }
            Some(o) => return Err(format!("line {n}: unknown item {o:?}")),
            None => {}
        }
    }
    if t.fixes.is_empty() {
        return Err("no fixes in the track".into());
    }
    if t.fixes.len() > 100_000 || t.cameras.len() > 1000 {
        return Err("track too long for a bench test".into());
    }
    t.cameras.sort_by_key(|c| {
        let (r, col) = cell_of(c.lat_e7, c.lon_e7);
        cell_key(r, col)
    });
    Ok(t)
}

/// The test camera of the built-in bench track (Bengaluru, northbound traffic, 60 km/h).
pub const BENCH_CAMERA: (f64, f64) = (12.95, 77.60);

/// The built-in bench track (`--sim-track bench`, also `speedcam/bench/approach.track`): one
/// approach, north, to a fixed speed camera with a 60 km/h limit. 100 km/h from 1,100 m out,
/// so the early warning comes at about 350 m (300 m with the chime); from 300 m the car slows
/// at 1.2 m/s² to 60 km/h, passes the 200, 100 and 10 m marks and the camera, and stops at
/// 120 m past it. 51 s, one fix every 0.5 s. Every callout once, nothing repeated.
pub fn bench_track() -> String {
    const START_M: f64 = 1100.0;
    const SLOW_FROM_M: f64 = 300.0;
    const END_PAST_M: f64 = 120.0;
    const V0: f64 = 100.0 / 3.6;
    const V1: f64 = 60.0 / 3.6;
    const DECEL: f64 = 1.2;
    const DT: f64 = 0.5;
    let (clat, clon) = BENCH_CAMERA;
    let mut out = String::from(
        "# speedcamd bench track (speedcam/README.md \"Bench test\"), made by sim::bench_track.\n\
         # One approach north to a fixed camera (limit 60 km/h): 100 km/h from 1,100 m, slowing\n\
         # from 300 m at 1.2 m/s2 to 60 km/h, through the 200, 100 and 10 m marks, to 120 m past.\n\
         # camera LAT LON TYPE LIMIT_KMH BEARING_DEG\n",
    );
    out += &format!("camera {clat:.7} {clon:.7} speed_fixed 60 0\n");
    out += "# fix T_S LAT LON SPEED_KMH COURSE_DEG\n";
    // Distance left to the camera (negative once past) and speed, stepped at DT.
    let (mut d, mut v, mut t) = (START_M, V0, 0.0f64);
    loop {
        let (lat, lon) = travel(clat, clon, 180.0, d);
        out += &format!("fix {t:.1} {lat:.7} {lon:.7} {:.1} 0\n", v * 3.6);
        if d <= -END_PAST_M {
            break;
        }
        let v_next = if d <= SLOW_FROM_M {
            (v - DECEL * DT).max(V1)
        } else {
            v
        };
        d -= (v + v_next) * 0.5 * DT;
        v = v_next;
        t += DT;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Callout, Engine, Fix, SpeechLen};
    use crate::geo::dist_bearing;
    use crate::index::Index;

    /// The checked-in file is what the binary plays for `bench`. Regenerate with
    /// `SPEEDCAM_WRITE_BENCH=1 cargo test -p speedcam --lib sim`.
    #[test]
    fn the_checked_in_bench_track_is_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/bench/approach.track");
        if std::env::var_os("SPEEDCAM_WRITE_BENCH").is_some() {
            std::fs::write(path, bench_track()).unwrap();
        }
        let file = std::fs::read_to_string(path).unwrap_or_default();
        assert_eq!(
            file,
            bench_track(),
            "regenerate speedcam/bench/approach.track"
        );
    }

    /// The engine over the bench track, as speedcamd plays it: early warning, 200, 100 and
    /// 10 m, once each, in under a minute; with the English pack's sentence lengths and with
    /// the chime.
    #[test]
    fn the_bench_track_crosses_every_mark_once() {
        let tr = parse(&bench_track()).unwrap();
        assert_eq!(tr.cameras.len(), 1);
        assert!(
            (50.0..=60.0).contains(&tr.duration_s()),
            "{}",
            tr.duration_s()
        );
        let pack = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../voice/packs/speedcam-en.dttvoice"
        ))
        .unwrap();
        let times = crate::speech::Voice::parse(pack).unwrap().times();
        let pack_len = SpeechLen(std::sync::Arc::new(move |a| {
            times.seconds_of(&crate::speech::clips(a))
        }));
        let chime_len = SpeechLen(std::sync::Arc::new(|a| {
            crate::speech::seconds(&crate::speech::chime(a.callout))
        }));
        for (len, early) in [(pack_len, 350), (chime_len, 300)] {
            let idx = Index::new(tr.cameras.clone());
            let mut e = Engine::new();
            e.set_speech_len(Some(len));
            e.reset();
            let mut said = vec![];
            for f in &tr.fixes {
                let fix = Fix {
                    t: f.t,
                    valid: f.valid,
                    lat: f.lat,
                    lon: f.lon,
                    speed_mps: f.speed_mps,
                    course_deg: f.course_deg,
                };
                if let Some(a) = e.update(&idx, &fix, |_| true, 0.0).announce {
                    let (d, _) = dist_bearing(f.lat, f.lon, BENCH_CAMERA.0, BENCH_CAMERA.1);
                    said.push((f.t, d, a.callout));
                }
            }
            let calls: Vec<Callout> = said.iter().map(|s| s.2).collect();
            assert_eq!(
                calls,
                [
                    Callout::Early { distance_m: early },
                    Callout::At(200),
                    Callout::At(100),
                    Callout::At(10)
                ],
                "{said:?}"
            );
            // Roughly when the README says: early at 26-29 s, 10 m before 45 s.
            assert!((25.0..=30.0).contains(&said[0].0), "{said:?}");
            assert!(said[3].0 < 45.0, "{said:?}");
        }
    }

    #[test]
    fn nmea_and_errors() {
        let rmc = |hms: &str, lat: &str| {
            perf::nmea::sentence(&format!(
                "GNRMC,{hms}.00,A,{lat},N,07736.0000,E,54.0,0.0,201226,,,A"
            ))
        };
        let text = format!(
            "camera 12.95 77.60 red_light - 90 bidirectional\n{}\n{}\n{}\n",
            rmc("120000", "1256.0000"),
            rmc("120001", "1256.0100"),
            rmc("120002", "1256.0200"),
        );
        let t = parse(&text).unwrap();
        assert_eq!(t.cameras[0].kind, Kind::RedLight);
        assert!(t.cameras[0].bidirectional);
        assert_eq!(t.cameras[0].limit_kmh, None);
        // One fix per epoch; the assembler emits an epoch when the next one starts.
        assert!(!t.fixes.is_empty());
        assert_eq!(t.fixes[0].t, 0.0);
        if t.fixes.len() > 1 {
            assert!((t.fixes[1].t - 1.0).abs() < 1e-9, "{:?}", t.fixes);
        }
        assert!((t.fixes[0].speed_mps - 54.0 * 0.514_444).abs() < 0.01);
        for bad in [
            "",
            "camera 95 77 speed_fixed - -\nfix 0 1 1 1 -\n",
            "camera 12 77 tank - -\nfix 0 1 1 1 -\n",
            "fix 1 1 1 1 -\nfix 1 1 1 1 -\n",
            "teleport 1 2\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
