//! Lap timing (API.md §17.5): a start/finish line through a point, perpendicular to a heading;
//! crossings interpolated between fixes; best lap; a running delta to the reference lap at the
//! same distance into the lap.
//!
//! Geometry is a local tangent plane around the line's point (metres east and north), which
//! is accurate to well under a centimetre over a circuit's few kilometres.

use dtt_core::performance::{Lap, LapLine, LapLive};

use crate::kin::{self, Pt};

/// Mean Earth radius (IUGG), m.
pub const EARTH_R: f64 = 6_371_008.8;
/// Crossings closer than this to the previous one are ignored (GPS jitter at the line).
pub const MIN_LAP_S: f64 = 10.0;
/// A segment longer than this (time) between fixes is not used for a crossing.
pub const MAX_SEGMENT_S: f64 = 2.0;
/// Default line width.
pub const DEFAULT_WIDTH_M: f64 = 30.0;

/// A position with its time and speed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LapPt {
    /// The speed point (time, speed, validity, satellites, HDOP).
    pub pt: Pt,
    /// Degrees.
    pub lat: f64,
    /// Degrees.
    pub lon: f64,
}

/// Plane coordinates around an origin.
#[derive(Debug, Clone, Copy)]
pub struct Proj {
    lat0: f64,
    lon0: f64,
    kx: f64,
    ky: f64,
}

impl Proj {
    /// Around `lat0`, `lon0`.
    pub fn new(lat0: f64, lon0: f64) -> Proj {
        let ky = EARTH_R * std::f64::consts::PI / 180.0;
        Proj {
            lat0,
            lon0,
            kx: ky * lat0.to_radians().cos(),
            ky,
        }
    }

    /// Metres east and north of the origin.
    pub fn xy(&self, lat: f64, lon: f64) -> (f64, f64) {
        let mut dlon = lon - self.lon0;
        if dlon > 180.0 {
            dlon -= 360.0;
        } else if dlon < -180.0 {
            dlon += 360.0;
        }
        (dlon * self.kx, (lat - self.lat0) * self.ky)
    }

    /// Back to degrees.
    pub fn latlon(&self, x: f64, y: f64) -> (f64, f64) {
        (self.lat0 + y / self.ky, self.lon0 + x / self.kx)
    }
}

/// Where `a → b` crosses `line` in the direction of its heading: the fraction along the
/// segment.
pub fn line_crossing(line: &LapLine, proj: &Proj, a: (f64, f64), b: (f64, f64)) -> Option<f64> {
    let h = line.heading_deg.to_radians();
    let u = (h.sin(), h.cos()); // direction of travel
    let w = (h.cos(), -h.sin()); // along the line
    let sa = a.0 * u.0 + a.1 * u.1;
    let sb = b.0 * u.0 + b.1 * u.1;
    if !(sa < 0.0 && sb >= 0.0) {
        return None;
    }
    let f = -sa / (sb - sa);
    let x = (a.0 + f * (b.0 - a.0), a.1 + f * (b.1 - a.1));
    let lateral = x.0 * w.0 + x.1 * w.1;
    let _ = proj;
    (lateral.abs() <= line.width_m / 2.0).then_some(f)
}

/// The reference a running delta is measured against: (distance into the lap, time into the
/// lap), increasing in distance.
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    /// Lap time.
    pub time_s: f64,
    /// `session_best` or `result`.
    pub source: &'static str,
    /// Distance → time table.
    pub table: Vec<(f64, f64)>,
}

impl Reference {
    /// Time into the reference lap at `d` metres (clamped to its ends).
    pub fn time_at(&self, d: f64) -> Option<f64> {
        let t = &self.table;
        let first = t.first()?;
        if d <= first.0 {
            return Some(first.1);
        }
        let i = t.partition_point(|p| p.0 < d);
        if i >= t.len() {
            return t.last().map(|p| p.1);
        }
        let (a, b) = (t[i - 1], t[i]);
        if b.0 <= a.0 {
            return Some(b.1);
        }
        Some(a.1 + (b.1 - a.1) * (d - a.0) / (b.0 - a.0))
    }
}

/// `off`, `waiting`, `timing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LapState {
    /// Before the first crossing.
    Waiting,
    /// In a lap.
    Timing,
}

/// One lap session.
#[derive(Debug, Clone)]
pub struct LapTimer {
    line: LapLine,
    proj: Proj,
    state: LapState,
    prev: Option<(LapPt, (f64, f64))>,
    /// Crossing time and the distance counter at it.
    lap_start: Option<f64>,
    last_cross: Option<f64>,
    lap_dist: f64,
    cur_table: Vec<(f64, f64)>,
    cur_pts: Vec<Pt>,
    cur_max: f64,
    cur_min: f64,
    laps: Vec<Lap>,
    best: Option<(usize, Vec<(f64, f64)>)>,
    explicit_ref: Option<Reference>,
    /// GPS time (ms) → RFC 3339, for `started_at`.
    fmt: fn(f64) -> String,
}

impl LapTimer {
    /// A session on `line`, waiting for the first crossing.
    pub fn new(line: LapLine, fmt: fn(f64) -> String) -> LapTimer {
        LapTimer {
            proj: Proj::new(line.lat, line.lon),
            line,
            state: LapState::Waiting,
            prev: None,
            lap_start: None,
            last_cross: None,
            lap_dist: 0.0,
            cur_table: Vec::new(),
            cur_pts: Vec::new(),
            cur_max: 0.0,
            cur_min: f64::INFINITY,
            laps: Vec::new(),
            best: None,
            explicit_ref: None,
            fmt,
        }
    }

    /// The line.
    pub fn line(&self) -> &LapLine {
        &self.line
    }

    /// State.
    pub fn state(&self) -> LapState {
        self.state
    }

    /// Completed laps.
    pub fn laps(&self) -> &[Lap] {
        &self.laps
    }

    /// GPS time of the latest line crossing.
    pub fn last_cross(&self) -> Option<f64> {
        self.last_cross
    }

    /// Best lap time.
    pub fn best_s(&self) -> Option<f64> {
        self.best.as_ref().map(|(i, _)| self.laps[*i].time_s)
    }

    /// Uses a lap of a saved session as the reference (`None`: the session's best).
    pub fn set_reference(&mut self, r: Option<Reference>) {
        self.explicit_ref = r;
    }

    /// The reference in effect.
    pub fn reference(&self) -> Option<Reference> {
        if let Some(r) = &self.explicit_ref {
            return Some(r.clone());
        }
        self.best.as_ref().map(|(i, t)| Reference {
            time_s: self.laps[*i].time_s,
            source: "session_best",
            table: t.clone(),
        })
    }

    /// The distance → time table of the best lap (saved with the session, for later use as a
    /// reference).
    pub fn best_table(&self) -> Option<&[(f64, f64)]> {
        self.best.as_ref().map(|(_, t)| t.as_slice())
    }

    /// Live values.
    pub fn live(&self) -> LapLive {
        let now = self.prev.as_ref().map(|p| p.0.pt.t);
        match (self.state, self.lap_start, now) {
            (LapState::Timing, Some(t0), Some(now)) => {
                let elapsed = now - t0;
                let delta = self
                    .reference()
                    .and_then(|r| r.time_at(self.lap_dist))
                    .map(|rt| elapsed - rt);
                LapLive {
                    lap: self.laps.len() as u32 + 1,
                    elapsed_s: elapsed,
                    distance_m: self.lap_dist,
                    delta_s: delta,
                }
            }
            _ => LapLive::default(),
        }
    }

    /// Feeds a fix; returns a lap when one completes.
    pub fn on_point(&mut self, p: LapPt) -> Option<Lap> {
        let xy = self.proj.xy(p.lat, p.lon);
        let (a, axy) = self.prev.replace((p, xy))?;
        if p.pt.t <= a.pt.t {
            self.prev = Some((a, axy));
            return None;
        }
        let dt = p.pt.t - a.pt.t;
        let usable = p.pt.valid && a.pt.valid && dt <= MAX_SEGMENT_S;
        let cross = if usable {
            line_crossing(&self.line, &self.proj, axy, xy)
        } else {
            None
        }
        .filter(|f| {
            let tc = a.pt.t + f * dt;
            self.last_cross.is_none_or(|l| tc - l >= MIN_LAP_S)
        });
        let seg_d = |t_from: f64, t_to: f64| kin::distance(&[a.pt, p.pt], t_from, t_to);
        let mut done = None;
        match cross {
            Some(f) => {
                let tc = a.pt.t + f * dt;
                let vc = a.pt.v + f * (p.pt.v - a.pt.v);
                if self.state == LapState::Timing {
                    self.lap_dist += seg_d(a.pt.t, tc);
                    self.cur_table
                        .push((self.lap_dist, tc - self.lap_start.unwrap_or(tc)));
                    self.cur_pts.push(Pt {
                        t: tc,
                        v: vc,
                        ..p.pt
                    });
                    done = Some(self.close_lap(tc));
                }
                self.state = LapState::Timing;
                self.last_cross = Some(tc);
                self.lap_start = Some(tc);
                self.lap_dist = seg_d(tc, p.pt.t);
                self.cur_table = vec![(0.0, 0.0), (self.lap_dist, p.pt.t - tc)];
                self.cur_pts = vec![
                    Pt {
                        t: tc,
                        v: vc,
                        ..p.pt
                    },
                    p.pt,
                ];
                self.cur_max = vc.max(p.pt.v);
                self.cur_min = vc.min(p.pt.v);
            }
            None if self.state == LapState::Timing => {
                self.lap_dist += seg_d(a.pt.t, p.pt.t);
                let t0 = self.lap_start.unwrap_or(p.pt.t);
                self.cur_table.push((self.lap_dist, p.pt.t - t0));
                self.cur_pts.push(p.pt);
                self.cur_max = self.cur_max.max(p.pt.v);
                self.cur_min = self.cur_min.min(p.pt.v);
            }
            None => {}
        }
        done
    }

    fn close_lap(&mut self, tc: f64) -> Lap {
        let t0 = self.lap_start.unwrap_or(tc);
        let q = kin::quality(&self.cur_pts, t0, tc);
        let lap = Lap {
            n: self.laps.len() as u32 + 1,
            time_s: tc - t0,
            distance_m: self.lap_dist,
            max_speed_mps: self.cur_max,
            min_speed_mps: if self.cur_min.is_finite() {
                self.cur_min
            } else {
                0.0
            },
            quality: q.level.into(),
            started_at: (self.fmt)(t0),
        };
        self.laps.push(lap.clone());
        let i = self.laps.len() - 1;
        if self.best_s().is_none_or(|b| lap.time_s < b) {
            self.best = Some((i, std::mem::take(&mut self.cur_table)));
        }
        lap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(t: f64) -> String {
        format!("{t:.3}")
    }

    /// A circle of radius `r` around (lat0, lon0), driven anticlockwise at `v` m/s, sampled
    /// every `dt`, starting due south of the centre (heading east).
    fn circle(r: f64, v: f64, dt: f64, secs: f64, lat0: f64, lon0: f64) -> Vec<LapPt> {
        let proj = Proj::new(lat0, lon0);
        let n = (secs / dt) as usize;
        (0..=n)
            .map(|i| {
                let t = i as f64 * dt;
                let ang = -std::f64::consts::FRAC_PI_2 + v * t / r;
                let (lat, lon) = proj.latlon(r * ang.cos(), r * ang.sin());
                LapPt {
                    pt: Pt::new(5000.0 + t, v),
                    lat,
                    lon,
                }
            })
            .collect()
    }

    fn line_at_start(lat0: f64, lon0: f64, r: f64) -> LapLine {
        let (lat, lon) = Proj::new(lat0, lon0).latlon(0.0, -r);
        LapLine {
            lat,
            lon,
            heading_deg: 90.0,
            width_m: 30.0,
        }
    }

    #[test]
    fn projection_round_trip() {
        let p = Proj::new(52.52, 13.405);
        let (x, y) = p.xy(52.521, 13.406);
        assert!((y - 111.195).abs() < 0.01, "{y}");
        let (lat, lon) = p.latlon(x, y);
        assert!((lat - 52.521).abs() < 1e-12 && (lon - 13.406).abs() < 1e-12);
    }

    #[test]
    fn crossing_direction_and_width() {
        let l = LapLine {
            lat: 0.0,
            lon: 0.0,
            heading_deg: 0.0,
            width_m: 20.0,
        };
        let p = Proj::new(0.0, 0.0);
        assert_eq!(line_crossing(&l, &p, (0.0, -1.0), (0.0, 3.0)), Some(0.25));
        assert!(
            line_crossing(&l, &p, (0.0, 3.0), (0.0, -1.0)).is_none(),
            "wrong way"
        );
        assert!(
            line_crossing(&l, &p, (11.0, -1.0), (11.0, 1.0)).is_none(),
            "outside"
        );
        assert!(line_crossing(&l, &p, (9.0, -1.0), (9.0, 1.0)).is_some());
    }

    #[test]
    fn laps_on_a_circle() {
        let (lat0, lon0, r, v) = (52.0, 13.0, 100.0, 20.0);
        let period = 2.0 * std::f64::consts::PI * r / v; // 31.416 s
        for dt in [0.1, 0.5] {
            // Start a bit before the line so the first crossing is seen.
            let mut pts = circle(r, v, dt, period * 3.5, lat0, lon0);
            pts.rotate_left(3);
            pts.truncate(pts.len() - 3);
            let mut t = LapTimer::new(line_at_start(lat0, lon0, r), fmt);
            let laps: Vec<Lap> = pts.iter().filter_map(|p| t.on_point(*p)).collect();
            assert!(laps.len() >= 2, "dt {dt}: {}", laps.len());
            for l in &laps {
                assert!((l.time_s - period).abs() < 0.01, "dt {dt}: {}", l.time_s);
                // Distance along chords: a little short of the arc at 2 Hz.
                assert!((l.distance_m - 2.0 * std::f64::consts::PI * r).abs() < 1.0);
            }
            let live = t.live();
            assert_eq!(live.lap as usize, laps.len() + 1);
            // Same speed every lap: the running delta stays near 0.
            assert!(live.delta_s.unwrap().abs() < 0.05, "{:?}", live.delta_s);
            assert!(t.best_s().is_some());
        }
    }

    /// Like [`circle`] with a speed that depends on time, starting 10 m before the line.
    fn circle_v(r: f64, dt: f64, secs: f64, v: impl Fn(f64) -> f64) -> Vec<LapPt> {
        let proj = Proj::new(52.0, 13.0);
        let mut ang = -std::f64::consts::FRAC_PI_2 - 10.0 / r;
        let n = (secs / dt) as usize;
        (0..=n)
            .map(|i| {
                let t = i as f64 * dt;
                if i > 0 {
                    ang += (v(t - dt) + v(t)) / 2.0 * dt / r;
                }
                let (lat, lon) = proj.latlon(r * ang.cos(), r * ang.sin());
                LapPt {
                    pt: Pt::new(5000.0 + t, v(t)),
                    lat,
                    lon,
                }
            })
            .collect()
    }

    #[test]
    fn slower_lap_shows_a_positive_delta() {
        let r = 100.0;
        // 20 m/s for the first lap (31.9 s incl. the approach), then 16 m/s.
        let pts = circle_v(r, 0.1, 50.0, |t| if t < 32.5 { 20.0 } else { 16.0 });
        let mut t = LapTimer::new(line_at_start(52.0, 13.0, r), fmt);
        let laps: Vec<Lap> = pts.iter().filter_map(|p| t.on_point(*p)).collect();
        assert_eq!(laps.len(), 1);
        let live = t.live();
        // 17.5 s into lap 2, ~16 s of it at 16 m/s instead of 20: about 3 s behind.
        let d = live.delta_s.unwrap();
        assert!((2.5..4.0).contains(&d), "{d}");
    }

    #[test]
    fn jitter_at_the_line_is_ignored() {
        let l = LapLine {
            lat: 0.0,
            lon: 0.0,
            heading_deg: 0.0,
            width_m: 20.0,
        };
        let mut t = LapTimer::new(l, fmt);
        let p = Proj::new(0.0, 0.0);
        let mk = |t: f64, y: f64| {
            let (lat, lon) = p.latlon(0.0, y);
            LapPt {
                pt: Pt::new(t, 10.0),
                lat,
                lon,
            }
        };
        for (i, y) in [-1.0, 1.0, -0.5, 0.5, 2.0].iter().enumerate() {
            assert!(t.on_point(mk(i as f64 * 0.1, *y)).is_none());
        }
        assert_eq!(t.state(), LapState::Timing);
        assert!(t.laps().is_empty());
    }

    #[test]
    fn reference_lookup() {
        let r = Reference {
            time_s: 10.0,
            source: "result",
            table: vec![(0.0, 0.0), (100.0, 5.0), (200.0, 10.0)],
        };
        assert_eq!(r.time_at(50.0), Some(2.5));
        assert_eq!(r.time_at(250.0), Some(10.0));
        assert_eq!(r.time_at(-1.0), Some(0.0));
    }
}
