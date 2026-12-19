//! Kinematics on a GPS speed trace: speed is taken as linear between fixes (Doppler speed from
//! RMC, not differentiated positions), so crossings are interpolated and distance is the exact
//! integral of that piecewise-linear profile. Also the data-quality rules (API.md §17.4).

/// One point of the trace.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pt {
    /// GPS time, seconds.
    pub t: f64,
    /// Speed, m/s.
    pub v: f64,
    /// The fix was valid.
    pub valid: bool,
    /// Satellites in use.
    pub sats: Option<u32>,
    /// HDOP.
    pub hdop: Option<f64>,
}

impl Pt {
    /// A valid point (tests and synthetic traces).
    pub fn new(t: f64, v: f64) -> Pt {
        Pt {
            t,
            v,
            valid: true,
            sats: Some(12),
            hdop: Some(0.8),
        }
    }
}

/// Time at which speed crosses `level` between `a` and `b` (rising if `up`), if it does.
/// A segment that touches the level at `b` counts; one that starts on it does not.
pub fn crossing(a: &Pt, b: &Pt, level: f64, up: bool) -> Option<f64> {
    let hit = if up {
        a.v < level && b.v >= level
    } else {
        a.v > level && b.v <= level
    };
    if !hit || b.t <= a.t {
        return None;
    }
    let f = (level - a.v) / (b.v - a.v);
    Some(a.t + f.clamp(0.0, 1.0) * (b.t - a.t))
}

/// Speed at `t` (clamped to the trace ends).
pub fn speed_at(pts: &[Pt], t: f64) -> f64 {
    match pts.iter().position(|p| p.t >= t) {
        None => pts.last().map_or(0.0, |p| p.v),
        Some(0) => pts[0].v,
        Some(i) => {
            let (a, b) = (&pts[i - 1], &pts[i]);
            a.v + (b.v - a.v) * (t - a.t) / (b.t - a.t)
        }
    }
}

/// Distance travelled between `t0` and `t1` (t0 ≤ t1), inside the trace.
pub fn distance(pts: &[Pt], t0: f64, t1: f64) -> f64 {
    let mut d = 0.0;
    for w in pts.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let lo = a.t.max(t0);
        let hi = b.t.min(t1);
        if hi <= lo {
            continue;
        }
        let va = a.v + (b.v - a.v) * (lo - a.t) / (b.t - a.t);
        let vb = a.v + (b.v - a.v) * (hi - a.t) / (b.t - a.t);
        d += (va + vb) / 2.0 * (hi - lo);
    }
    d
}

/// Time at which the distance travelled since `t0` reaches `dist`, solving the quadratic
/// inside the segment where it happens.
pub fn time_at_distance(pts: &[Pt], t0: f64, dist: f64) -> Option<f64> {
    let mut acc = 0.0;
    for w in pts.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if b.t <= t0 {
            continue;
        }
        let lo = a.t.max(t0);
        let dt = b.t - a.t;
        let slope = (b.v - a.v) / dt;
        let v_lo = a.v + slope * (lo - a.t);
        let seg = (v_lo + b.v) / 2.0 * (b.t - lo);
        if acc + seg >= dist {
            let need = dist - acc;
            // need = v_lo·x + slope·x²/2, x in [0, b.t - lo].
            let x = if slope.abs() < 1e-9 {
                if v_lo <= 0.0 {
                    return None;
                }
                need / v_lo
            } else {
                let disc = v_lo * v_lo + 2.0 * slope * need;
                (-v_lo + disc.max(0.0).sqrt()) / slope
            };
            return Some(lo + x.clamp(0.0, b.t - lo));
        }
        acc += seg;
    }
    None
}

/// Data quality of a stretch of trace (API.md §17.4).
#[derive(Debug, Clone, PartialEq)]
pub struct Quality {
    /// `good`, `fair` or `poor`.
    pub level: &'static str,
    /// Reasons it is not `good`.
    pub notes: Vec<&'static str>,
    /// Mean fix rate.
    pub rate_hz: f64,
    /// Longest gap between two valid fixes.
    pub max_gap_s: f64,
    /// Fewest satellites.
    pub min_sats: Option<u32>,
    /// Highest HDOP.
    pub max_hdop: Option<f64>,
}

/// Quality of the fixes in `[t0, t1]`, including the last valid fix before `t0` (the crossing
/// was interpolated from it).
///
/// - `good`: rate ≥ 8 Hz, no gap over 0.25 s, every fix valid, ≥ 6 satellites, HDOP ≤ 2.
/// - `fair`: rate ≥ 1.8 Hz (the chip's default 2 Hz), no gap over 0.6 s, every fix valid,
///   ≥ 5 satellites, HDOP ≤ 4.
/// - `poor`: anything else, including an invalid fix inside the test.
pub fn quality(pts: &[Pt], t0: f64, t1: f64) -> Quality {
    let start = pts.iter().rposition(|p| p.t <= t0 && p.valid).unwrap_or(0);
    let end = pts
        .iter()
        .position(|p| p.t >= t1)
        .unwrap_or(pts.len().saturating_sub(1));
    let span = &pts[start..=end.max(start).min(pts.len().saturating_sub(1))];
    let invalid = span.iter().any(|p| !p.valid);
    let valid: Vec<&Pt> = span.iter().filter(|p| p.valid).collect();
    let max_gap = valid
        .windows(2)
        .map(|w| w[1].t - w[0].t)
        .fold(0.0f64, f64::max);
    let rate = if valid.len() >= 2 {
        (valid.len() - 1) as f64 / (valid[valid.len() - 1].t - valid[0].t).max(1e-6)
    } else {
        0.0
    };
    let min_sats = span.iter().filter_map(|p| p.sats).min();
    let max_hdop = span
        .iter()
        .filter_map(|p| p.hdop)
        .fold(None, |m: Option<f64>, h| Some(m.map_or(h, |m| m.max(h))));
    let mut notes = Vec::new();
    let mut level = 2; // 2 good, 1 fair, 0 poor
    let mut grade = |ok_good: bool, ok_fair: bool, note: &'static str, notes: &mut Vec<_>| {
        if !ok_good {
            notes.push(note);
            level = level.min(if ok_fair { 1 } else { 0 });
        }
    };
    grade(rate >= 8.0, rate >= 1.8, "low_rate", &mut notes);
    grade(max_gap <= 0.25, max_gap <= 0.6, "gap", &mut notes);
    grade(!invalid, false, "invalid_fix", &mut notes);
    if let Some(s) = min_sats {
        grade(s >= 6, s >= 5, "few_satellites", &mut notes);
    }
    if let Some(h) = max_hdop {
        grade(h <= 2.0, h <= 4.0, "high_hdop", &mut notes);
    }
    Quality {
        level: ["poor", "fair", "good"][level],
        notes,
        rate_hz: rate,
        max_gap_s: max_gap,
        min_sats,
        max_hdop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Constant acceleration `a` from rest at t=0, sampled every `dt`.
    fn ramp(a: f64, dt: f64, n: usize) -> Vec<Pt> {
        (0..n)
            .map(|i| Pt::new(i as f64 * dt, a * i as f64 * dt))
            .collect()
    }

    #[test]
    fn crossings_interpolate() {
        let a = Pt::new(1.0, 10.0);
        let b = Pt::new(1.1, 12.0);
        assert!((crossing(&a, &b, 11.0, true).unwrap() - 1.05).abs() < 1e-12);
        assert!(crossing(&a, &b, 11.0, false).is_none());
        assert!(
            crossing(&b, &a, 11.0, false).is_none(),
            "time goes backwards"
        );
        assert!(
            crossing(&a, &b, 10.0, true).is_none(),
            "starts on the level"
        );
        assert!(crossing(&a, &b, 12.0, true).is_some(), "ends on the level");
    }

    #[test]
    fn distance_is_exact_for_linear_speed() {
        let p = ramp(4.0, 0.1, 51); // 0..5 s
        // ½·a·t² between 1 s and 3.05 s.
        let want = 0.5 * 4.0 * (3.05f64.powi(2) - 1.0);
        assert!((distance(&p, 1.0, 3.05) - want).abs() < 1e-9);
        assert!(distance(&p, 3.0, 3.0).abs() < 1e-12);
    }

    #[test]
    fn rollout_time_from_rest() {
        let p = ramp(4.0, 0.1, 20);
        // ½·4·t² = 0.3048 → t = 0.390 s.
        let t = time_at_distance(&p, 0.0, 0.3048).unwrap();
        assert!((t - (0.3048f64 / 2.0).sqrt()).abs() < 1e-9, "{t}");
        assert!(time_at_distance(&p, 0.0, 1e6).is_none());
    }

    #[test]
    fn speed_lookup() {
        let p = ramp(4.0, 0.1, 11);
        assert!((speed_at(&p, 0.55) - 2.2).abs() < 1e-12);
        assert_eq!(speed_at(&p, -1.0), 0.0);
        assert!((speed_at(&p, 9.0) - 4.0).abs() < 1e-12);
    }

    #[test]
    fn quality_levels() {
        let ten: Vec<Pt> = ramp(4.0, 0.1, 60);
        assert_eq!(quality(&ten, 0.5, 5.0).level, "good");
        let two: Vec<Pt> = ramp(4.0, 0.5, 12);
        let q = quality(&two, 0.5, 5.0);
        assert_eq!(
            (q.level, q.notes.clone()),
            ("fair", vec!["low_rate", "gap"])
        );
        let mut gap = ten.clone();
        gap.retain(|p| !(2.0..2.95).contains(&p.t));
        let q = quality(&gap, 0.5, 5.0);
        assert_eq!(q.level, "poor");
        assert!(q.max_gap_s > 0.9);
        let mut bad = ten.clone();
        bad[20].valid = false;
        assert_eq!(quality(&bad, 0.5, 5.0).notes, vec!["invalid_fix"]);
        let mut few = ten;
        few[30].sats = Some(4);
        assert_eq!(quality(&few, 0.5, 5.0).level, "poor");
    }
}
