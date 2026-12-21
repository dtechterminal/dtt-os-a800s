//! GPS + accelerometer fusion for speed (perf/README.md "Fusion").
//!
//! A two-state Kalman filter, `x = [v, b]` (speed m/s, longitudinal accelerometer bias m/s²):
//! - predict at every accelerometer sample: `v += (a − b)·dt`, `b` a slow random walk;
//! - update at every valid GPS fix with its Doppler speed. A fix describes an epoch that is
//!   already in the past when it arrives, so the filter keeps ~3 s of history, rewinds to the
//!   fix's epoch, applies it and replays the samples after it.
//!
//! Output: speed and longitudinal and lateral acceleration at the accelerometer's sample rate
//! (32 Hz as the stock driver configures the MC3413; the rate is whatever the chip delivers,
//! never resampled to look finer). What it does not improve, with no gyro: position and
//! heading between fixes (still interpolated), the vehicle axis (assumed fixed once learned;
//! a moved camera must be learned again), and road grade, which leaks gravity into the
//! longitudinal axis (the bias state absorbs it only slowly).

use std::collections::VecDeque;

use crate::kin;

/// One fused sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FusedPt {
    /// GPS time, seconds.
    pub t: f64,
    /// Speed, m/s.
    pub v: f64,
    /// Longitudinal acceleration, g (forward positive, bias removed).
    pub g_long: f64,
    /// Lateral acceleration, g (left positive).
    pub g_lat: f64,
}

#[derive(Debug, Clone, Copy)]
struct Step {
    t: f64,
    a: f64,
    g_lat: f64,
    v: f64,
    b: f64,
    p: [[f64; 2]; 2],
}

/// Accelerometer noise density, (m/s²)²·s (MC3413 at 32 Hz, plus vibration: generous).
const Q_A: f64 = 0.25;
/// Bias random walk, (m/s²)²/s.
const Q_B: f64 = 1e-4;
/// History kept for late fixes, seconds.
const HISTORY_S: f64 = 3.0;
/// A gap in the samples longer than this restarts the filter.
const MAX_DT: f64 = 0.5;

/// The filter.
#[derive(Debug, Clone, Default)]
pub struct Fusion {
    hist: VecDeque<Step>,
    started: bool,
    /// GPS updates applied.
    pub updates: u64,
}

impl Fusion {
    /// A new filter.
    pub fn new() -> Fusion {
        Fusion::default()
    }

    /// True once a GPS speed has anchored the filter and samples run.
    pub fn ready(&self) -> bool {
        self.started && self.hist.len() > 1
    }

    fn last(&self) -> Option<&Step> {
        self.hist.back()
    }

    fn predict(prev: &Step, t: f64, a: f64, g_lat: f64) -> Step {
        let dt = (t - prev.t).max(0.0);
        // Integrate with the previous sample's acceleration (it held over the interval).
        let v = (prev.v + (prev.a - prev.b) * dt).max(0.0);
        let p = prev.p;
        // F = [[1, −dt], [0, 1]]
        let p00 = p[0][0] - dt * (p[1][0] + p[0][1]) + dt * dt * p[1][1] + Q_A * dt;
        let p01 = p[0][1] - dt * p[1][1];
        let p11 = p[1][1] + Q_B * dt;
        Step {
            t,
            a,
            g_lat,
            v,
            b: prev.b,
            p: [[p00, p01], [p01, p11]],
        }
    }

    /// An accelerometer sample at GPS time `t` in the vehicle frame (g). Returns the fused
    /// sample once the filter runs.
    pub fn on_accel(&mut self, t: f64, g_long: f64, g_lat: f64) -> Option<FusedPt> {
        let a = g_long * dtt_core::performance::G;
        match self.last().copied() {
            Some(prev) if t > prev.t && t - prev.t <= MAX_DT => {
                let s = Fusion::predict(&prev, t, a, g_lat);
                self.hist.push_back(s);
            }
            Some(prev) if t <= prev.t => return None,
            _ => {
                // First sample or a gap: wait for a GPS speed to anchor.
                self.hist.clear();
                self.started = false;
                self.hist.push_back(Step {
                    t,
                    a,
                    g_lat,
                    v: 0.0,
                    b: 0.0,
                    p: [[100.0, 0.0], [0.0, 1.0]],
                });
                return None;
            }
        }
        while self.hist.front().is_some_and(|f| t - f.t > HISTORY_S) {
            self.hist.pop_front();
        }
        let s = self.hist.back()?;
        self.started.then(|| FusedPt {
            t: s.t,
            v: s.v,
            g_long: (s.a - s.b) / dtt_core::performance::G,
            g_lat: s.g_lat,
        })
    }

    /// A GPS speed `v` (m/s, standard deviation `sigma`) for the epoch at GPS time `t`.
    pub fn on_gps(&mut self, t: f64, v: f64, sigma: f64) {
        // The last sample at or before the epoch.
        let Some(i) = self.hist.iter().rposition(|s| s.t <= t) else {
            return;
        };
        let base = self.hist[i];
        let mut s = Fusion::predict(&base, t, base.a, base.g_lat);
        if !self.started {
            // Anchor: take the GPS speed, keep the bias.
            s.v = v;
            s.p = [[sigma * sigma, 0.0], [0.0, 0.25]];
            self.started = true;
        } else {
            let r = sigma * sigma;
            let y = v - s.v;
            let k_den = s.p[0][0] + r;
            let k0 = s.p[0][0] / k_den;
            let k1 = s.p[1][0] / k_den;
            s.v = (s.v + k0 * y).max(0.0);
            s.b += k1 * y;
            let p = s.p;
            s.p = [
                [(1.0 - k0) * p[0][0], (1.0 - k0) * p[0][1]],
                [p[1][0] - k1 * p[0][0], p[1][1] - k1 * p[0][1]],
            ];
        }
        self.updates += 1;
        // Replay the samples after the epoch from the corrected state.
        let after: Vec<Step> = self.hist.iter().skip(i + 1).copied().collect();
        self.hist.truncate(i + 1);
        let mut prev = s;
        // The epoch state itself stands in for sample i (same acceleration).
        prev.a = base.a;
        prev.g_lat = base.g_lat;
        for old in after {
            let n = Fusion::predict(&prev, old.t, old.a, old.g_lat);
            self.hist.push_back(n);
            prev = n;
        }
        if self.hist.back().is_some_and(|l| l.t < t) {
            // No sample after the epoch yet: the epoch state is the newest.
            self.hist.push_back(s);
        }
    }

    /// The fused speed at time `t` within the history (interpolated between samples).
    pub fn speed_at(&self, t: f64) -> Option<f64> {
        let i = self.hist.iter().position(|s| s.t >= t)?;
        let b = self.hist[i];
        if i == 0 {
            return (b.t == t).then_some(b.v);
        }
        let a = self.hist[i - 1];
        Some(a.v + (b.v - a.v) * (t - a.t) / (b.t - a.t))
    }
}

/// Speed points of a fused trace (for [`kin`]'s crossing and distance helpers).
pub fn pts(f: &[FusedPt]) -> Vec<kin::Pt> {
    f.iter().map(|p| kin::Pt::new(p.t, p.v)).collect()
}

/// Times of a test re-measured on the fused trace: `(t_start, t_end, distance_m)`. `None` when
/// the trace does not cover the test densely (then the GPS timing stands).
///
/// - Start: a rolling start is the crossing of `v0` nearest the GPS start; a standing start is
///   where the fused speed leaves standstill (0.15 m/s), extrapolated back to 0 with the
///   measured acceleration; with rollout, the time after the first foot.
/// - End: the crossing of `v1` nearest the GPS end (a stop: leaving 0.15 m/s, extrapolated).
///
/// Crossings are interpolated between the samples on either side.
pub fn refine(
    f: &[FusedPt],
    v0: f64,
    v1: f64,
    decel: bool,
    rollout_m: Option<f64>,
    gps_start: f64,
    gps_end: f64,
) -> Option<(f64, f64, f64)> {
    let cover = |t: f64| {
        let i = f.iter().position(|p| p.t >= t)?;
        (i > 0 && f[i].t - f[i - 1].t <= 0.1).then_some(())
    };
    // Dense samples from just before the start to the end (the result is made at the first
    // fix after the end, so little lies beyond it).
    cover(gps_start - 0.3)?;
    cover(gps_end)?;
    let p = pts(f);
    let near = |level: f64, up: bool, t: f64| {
        p.windows(2)
            .filter_map(|w| kin::crossing(&w[0], &w[1], level, up))
            .min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs()))
            .filter(|c| (c - t).abs() <= 1.0)
    };
    let from_still = |up: bool, t: f64| -> Option<f64> {
        let c = near(0.15, up, t)?;
        // The sample that moves: after the crossing for a launch, before it for a stop (the
        // one after it may already stand, with no deceleration left to extrapolate).
        let i = f.iter().position(|q| q.t >= c)?;
        let i = if up { i } else { i.saturating_sub(1) };
        let a = (f[i].g_long * dtt_core::performance::G).abs().max(0.5);
        Some(if up { c - 0.15 / a } else { c + 0.15 / a })
    };
    let mut t0 = if !decel && v0 <= 0.0 {
        from_still(true, gps_start)?
    } else {
        near(v0, !decel, gps_start)?
    };
    if let (Some(r), false) = (rollout_m, decel) {
        t0 = kin::time_at_distance(&p, t0, r)?;
    }
    let t1 = if decel && v1 <= 0.0 {
        from_still(false, gps_end)?
    } else {
        near(v1, !decel, gps_end)?
    };
    (t1 > t0).then(|| (t0, t1, kin::distance(&p, t0, t1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_core::performance::G;

    /// Truth: standstill 1 s, then 5 m/s² with 0.4 s "gear shifts" at 0 m/s² every 2.5 s.
    fn accel_at(t: f64) -> f64 {
        if t < 1.0 || ((t - 1.0) % 2.5) > 2.1 {
            0.0
        } else {
            5.0
        }
    }

    fn truth(dt: f64, until: f64) -> Vec<(f64, f64, f64)> {
        let mut v = 0.0;
        let mut out = vec![];
        let mut t = 0.0;
        while t <= until + 1e-9 {
            out.push((t, v, accel_at(t)));
            v += accel_at(t) * dt;
            t += dt;
        }
        out
    }

    /// Deterministic noise in [-1, 1].
    fn noise(i: usize) -> f64 {
        let x = (i as f64 * 12.9898).sin() * 43_758.545_3;
        (x - x.floor()) * 2.0 - 1.0
    }

    #[test]
    fn fused_crossing_beats_two_hz_gps() {
        let tr = truth(0.0005, 12.0);
        let v_at = |t: f64| {
            let i = ((t / 0.0005).round() as usize).min(tr.len() - 1);
            tr[i].1
        };
        // A level crossed just before a gear shift that falls between two 2 Hz fixes
        // (5.5 s and 6.0 s): straight-line interpolation of the fixes misses it badly.
        let target = v_at(5.58);
        let true_t = tr.iter().find(|s| s.1 >= target).unwrap().0;
        let mut f = Fusion::new();
        let mut fused = vec![];
        let bias = 0.3; // m/s² chip offset
        let mut next_gps = 0.0;
        let mut gps = vec![];
        for k in 0..(12.0 * 32.0) as usize {
            let t = k as f64 / 32.0;
            // GPS at 2 Hz, applied 0.15 s late (arrival delay) at its epoch.
            while next_gps + 0.15 <= t {
                f.on_gps(next_gps, v_at(next_gps), 0.1);
                gps.push(kin::Pt::new(next_gps, v_at(next_gps)));
                next_gps += 0.5;
            }
            let a = accel_at(t) + bias + 0.2 * noise(k);
            if let Some(p) = f.on_accel(t, a / G, 0.0) {
                fused.push(p);
            }
        }
        let fused_t = pts(&fused)
            .windows(2)
            .find_map(|w| kin::crossing(&w[0], &w[1], target, true))
            .unwrap();
        let gps_t = gps
            .windows(2)
            .find_map(|w| kin::crossing(&w[0], &w[1], target, true))
            .unwrap();
        let fe = (fused_t - true_t).abs();
        let ge = (gps_t - true_t).abs();
        assert!(fe < 0.03, "fused error {fe:.3} s");
        assert!(fe < ge, "fused {fe:.3} s vs 2 Hz GPS {ge:.3} s");
        // The bias was learned.
        assert!(f.updates > 20);
        // Refine finds the standing start and the end.
        let (t0, t1, d) = refine(&fused, 0.0, target, false, None, 1.0, gps_t).unwrap();
        assert!((t0 - 1.0).abs() < 0.08, "start {t0}");
        assert!((t1 - true_t).abs() < 0.03, "end {t1} vs {true_t}");
        assert!(d > 0.0);
    }

    #[test]
    fn late_fix_rewinds_and_gaps_restart() {
        let mut f = Fusion::new();
        assert!(f.on_accel(0.0, 0.0, 0.0).is_none());
        for k in 1..10 {
            f.on_accel(k as f64 * 0.03125, 0.0, 0.0);
        }
        assert!(!f.ready());
        f.on_gps(0.1, 10.0, 0.1);
        assert!(f.ready());
        let p = f.on_accel(0.3125, 0.0, 0.0).unwrap();
        assert!((p.v - 10.0).abs() < 1e-9);
        assert!((f.speed_at(0.2).unwrap() - 10.0).abs() < 1e-9);
        // A 1 s gap restarts.
        assert!(f.on_accel(1.5, 0.0, 0.0).is_none());
        assert!(!f.ready());
    }
}
