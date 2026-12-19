//! Road grade of a test from GPS altitude (API.md §17.6 `elevation_change_m`, `slope_pct`).
//!
//! GPS altitude is noisier than position (a few metres at 1σ), so each end is the mean of the
//! fixes within [`WINDOW_S`] of it, and a test over less than [`MIN_DISTANCE_M`] gets no grade.
//! The figures say how level the stretch was; the app uses them to flag downhill runs and to
//! estimate a level-road time. Nothing here changes the measured time.

/// Fixes within this many seconds after the start and before the end are averaged.
pub const WINDOW_S: f64 = 0.5;
/// Shortest test that gets a grade.
pub const MIN_DISTANCE_M: f64 = 10.0;

/// The altitude change from `t0` to `t1` (positive = uphill) and the slope in percent over
/// `distance_m`, from `(t, alt_m)` fixes. `None` when either end has no altitude.
pub fn grade(
    fixes: impl Iterator<Item = (f64, Option<f64>)> + Clone,
    t0: f64,
    t1: f64,
    distance_m: f64,
) -> Option<(f64, f64)> {
    if distance_m < MIN_DISTANCE_M || t1 <= t0 {
        return None;
    }
    let mean = |from: f64, to: f64| {
        let (n, sum) = fixes
            .clone()
            .filter(|(t, _)| *t >= from - 1e-9 && *t <= to + 1e-9)
            .filter_map(|(_, a)| a.filter(|a| a.is_finite()))
            .fold((0u32, 0.0), |(n, s), a| (n + 1, s + a));
        (n > 0).then(|| sum / f64::from(n))
    };
    let w = WINDOW_S.min((t1 - t0) / 2.0);
    let a0 = mean(t0, t0 + w)?;
    let a1 = mean(t1 - w, t1)?;
    let dh = a1 - a0;
    Some((dh, dh / distance_m * 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grade_of_a_ramp() {
        // 10 Hz over 10 s, climbing 0.2 m per fix (2 m/s), 300 m covered.
        let fixes: Vec<(f64, Option<f64>)> = (0..=100)
            .map(|i| (f64::from(i) / 10.0, Some(100.0 + 0.2 * f64::from(i))))
            .collect();
        let (dh, pct) = grade(fixes.iter().copied(), 0.0, 10.0, 300.0).unwrap();
        // Means of the first and last 0.5 s (6 fixes each): 100.5 and 119.5.
        assert!((dh - 19.0).abs() < 1e-9, "{dh}");
        assert!((pct - 19.0 / 3.0).abs() < 1e-9, "{pct}");
    }

    #[test]
    fn no_grade_without_altitude_or_distance() {
        let none: Vec<(f64, Option<f64>)> = (0..10).map(|i| (f64::from(i), None)).collect();
        assert!(grade(none.iter().copied(), 0.0, 9.0, 100.0).is_none());
        let some: Vec<(f64, Option<f64>)> = (0..10).map(|i| (f64::from(i), Some(5.0))).collect();
        assert!(grade(some.iter().copied(), 0.0, 9.0, 5.0).is_none());
        let (dh, pct) = grade(some.iter().copied(), 0.0, 9.0, 100.0).unwrap();
        assert_eq!((dh, pct), (0.0, 0.0));
    }
}
