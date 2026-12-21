//! Acceleration and deceleration tests (API.md §17.3): arming, start and end detection,
//! interpolated timing, distance, rollout and MFDD. Pure: fed GPS points (and, for the
//! accelerometer trigger, trigger instants already in GPS time).
//!
//! | Test | Waits for | Starts | Ends |
//! |---|---|---|---|
//! | standing accel (start 0) | still: speed < 0.3 m/s for 0.3 s | first movement (speed > 0.5 m/s), the launch instant extrapolated back to 0 m/s; with rollout, when 1 ft has been travelled | speed crosses the end speed upward |
//! | distance (standing, `end_distance_m`) | as standing accel | as standing accel | the distance since the start reaches `end_distance_m`, interpolated within the segment |
//! | rolling accel | speed 3 km/h below the start speed | speed crosses the start speed upward | speed crosses the end speed upward |
//! | decel, `trigger: speed` | speed 2 km/h above the start speed | speed crosses the start speed downward | speed crosses the end speed downward; at an end speed of 0, speed < 0.3 m/s, the stop extrapolated to 0 m/s |
//! | decel, `trigger: accel` | as above | the accelerometer trigger | as above |
//!
//! Aborts: a standing run that stops again for 1 s, a rolling run that falls 3 km/h below its
//! start, a deceleration that speeds up 5 km/h above its start speed, a gap of more than 3 s
//! between valid fixes, or 120 s without an end. An aborted run is not saved.

use dtt_core::performance::{KMH, ROLLOUT_M, RunLive, TestSetup, kind};

use crate::kin::{self, Pt, Quality};

/// Below this the car is standing (GPS speed noise at rest is a few cm/s with a fix).
pub const STILL_MPS: f64 = 0.3;
/// Above this a standing car has launched.
pub const LAUNCH_MPS: f64 = 0.5;
/// At or below this a fix is standing still for the launch extrapolation (GPS speed jitter at
/// rest is a few cm/s).
const STILL_V_MPS: f64 = 0.1;
/// How long the car must stand before a standing start is armed.
pub const STILL_S: f64 = 0.3;
/// Gap between valid fixes that aborts a running test.
pub const ABORT_GAP_S: f64 = 3.0;
/// A test that has not ended after this is dropped.
pub const TIMEOUT_S: f64 = 120.0;
/// Seconds of trace kept before the start (for the saved trace).
pub const PRE_S: f64 = 2.0;

/// Where a test is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Armed but the start condition is not met: `stop`, `slow_down`, `speed_up`, `gps`,
    /// `accel_axis`.
    Waiting(&'static str),
    /// Ready: starts on the next start condition.
    Armed,
    /// Timing.
    Running,
}

/// A finished test.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// GPS time the test started (after rollout, if on).
    pub t_start: f64,
    /// GPS time it ended.
    pub t_end: f64,
    /// Standing starts: the extrapolated launch instant.
    pub t_launch: Option<f64>,
    /// `t_end - t_start`.
    pub time_s: f64,
    /// Distance from start to end.
    pub distance_m: f64,
    /// Speed at the start.
    pub start_speed_mps: f64,
    /// Decel: ECE R13 MFDD, when the run reached 0.1·v0.
    pub mfdd_mps2: Option<f64>,
    /// Decel with `trigger: accel`: distance scaled to the nominal start speed.
    pub corrected_distance_m: Option<f64>,
    /// Peak longitudinal g during the test (max for accel, min for decel).
    pub peak_g: Option<f64>,
    /// Data quality between start and end.
    pub quality: Quality,
    /// The trace used (from up to [`PRE_S`] before the start to the end, plus the virtual
    /// launch and stop points).
    pub trace: Vec<Pt>,
}

/// One test, from arming to its outcome.
#[derive(Debug, Clone)]
pub struct Run {
    setup: TestSetup,
    phase: Phase,
    pts: Vec<Pt>,
    still_since: Option<f64>,
    below_since: Option<f64>,
    /// Running: the start instant (standing starts: last still fix until the launch is
    /// computed).
    t_start: Option<f64>,
    trigger_at: Option<f64>,
    peak_g: Option<f64>,
    axis_ready: bool,
}

impl Run {
    /// Arms `setup` (already validated). `axis_ready` says whether the accelerometer trigger
    /// can work.
    pub fn new(setup: TestSetup, axis_ready: bool) -> Run {
        let mut r = Run {
            setup,
            phase: Phase::Waiting("gps"),
            pts: Vec::new(),
            still_since: None,
            below_since: None,
            t_start: None,
            trigger_at: None,
            peak_g: None,
            axis_ready,
        };
        r.phase = r.waiting_phase(None);
        r
    }

    /// The setup.
    pub fn setup(&self) -> &TestSetup {
        &self.setup
    }

    /// Current phase.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The accelerometer's forward axis became known (or was lost).
    pub fn set_axis_ready(&mut self, ready: bool) {
        self.axis_ready = ready;
        if self.phase != Phase::Running {
            let last = self.pts.last().copied();
            self.phase = self.waiting_phase(last.as_ref());
        }
    }

    /// The fixes stopped coming: a test that is not running waits for GPS again. A running one
    /// is left alone; the gap ends it when the fixes return.
    pub fn gps_lost(&mut self) {
        if self.phase != Phase::Running {
            self.still_since = None;
            self.phase = Phase::Waiting("gps");
        }
    }

    fn standing(&self) -> bool {
        self.setup.kind == kind::ACCEL && self.setup.start_speed_mps <= 0.0
    }

    fn decel(&self) -> bool {
        self.setup.kind == kind::DECEL
    }

    fn accel_trigger(&self) -> bool {
        self.decel() && self.setup.trigger() == "accel"
    }

    /// The phase before the start, given the latest point.
    fn waiting_phase(&self, p: Option<&Pt>) -> Phase {
        let Some(p) = p.filter(|p| p.valid) else {
            return Phase::Waiting("gps");
        };
        if self.accel_trigger() && !self.axis_ready {
            return Phase::Waiting("accel_axis");
        }
        let s0 = self.setup.start_speed_mps;
        if self.standing() {
            return match self.still_since {
                Some(t) if p.t - t >= STILL_S - 1e-9 => Phase::Armed,
                // Creeping below the launch speed keeps it armed.
                _ if self.phase == Phase::Armed && p.v <= LAUNCH_MPS => Phase::Armed,
                _ => Phase::Waiting("stop"),
            };
        }
        // Arm with a margin past the start speed; once armed, stay armed up to it.
        let armed = self.phase == Phase::Armed;
        if self.decel() {
            if p.v > s0 + 2.0 * KMH || (armed && p.v > s0) {
                Phase::Armed
            } else {
                Phase::Waiting("speed_up")
            }
        } else if p.v < s0 - 3.0 * KMH || (armed && p.v < s0) {
            Phase::Armed
        } else {
            Phase::Waiting("slow_down")
        }
    }

    /// The accelerometer passed the deceleration threshold at GPS time `t`.
    pub fn on_decel_trigger(&mut self, t: f64) {
        if self.accel_trigger() && self.phase == Phase::Armed {
            self.trigger_at = Some(t);
            self.t_start = Some(t);
            self.phase = Phase::Running;
            self.peak_g = None;
        }
    }

    /// Live values while running, at GPS time `now`.
    pub fn live(&self) -> Option<RunLive> {
        if self.phase != Phase::Running {
            return None;
        }
        let t0 = self.t_start?;
        let now = self.pts.last()?.t;
        Some(RunLive {
            elapsed_s: (now - t0).max(0.0),
            distance_m: kin::distance(&self.pts, t0, now),
        })
    }

    /// Feeds one GPS point with the longitudinal g at that instant, if known. Returns the
    /// outcome when the test ends; the run then re-arms itself.
    pub fn on_point(&mut self, p: Pt, g_long: Option<f64>) -> Option<Outcome> {
        if let Some(prev) = self.pts.last()
            && p.t <= prev.t
        {
            return None;
        }
        // Gap check on valid fixes.
        let last_valid = self.pts.iter().rev().find(|q| q.valid).map(|q| q.t);
        self.pts.push(p);
        self.trim();
        if self.phase == Phase::Running {
            if let Some(g) = g_long {
                self.peak_g = Some(match self.peak_g {
                    None => g,
                    Some(o) if self.decel() => o.min(g),
                    Some(o) => o.max(g),
                });
            }
            let gap = p.valid && last_valid.is_some_and(|lv| p.t - lv > ABORT_GAP_S);
            let timed_out = self.t_start.is_some_and(|t| p.t - t > TIMEOUT_S);
            if gap || timed_out {
                self.rearm(&p);
                return None;
            }
            return self.running(p);
        }
        if !p.valid {
            self.still_since = None;
            self.phase = Phase::Waiting("gps");
            return None;
        }
        // Still detection for standing starts.
        if p.v < STILL_MPS {
            self.still_since.get_or_insert(p.t);
        } else {
            self.still_since = None;
        }
        let prev = self.pts.len().checked_sub(2).map(|i| self.pts[i]);
        let was = self.phase;
        if was == Phase::Armed
            && let Some(a) = prev.filter(|a| a.valid)
        {
            let s0 = self.setup.start_speed_mps;
            let start = if self.standing() {
                // Until the launch is computed, the start is the last still point.
                (p.v > LAUNCH_MPS).then(|| {
                    self.pts
                        .iter()
                        .rev()
                        .find(|q| q.valid && q.v < STILL_MPS)
                        .map_or(a.t, |q| q.t)
                })
            } else if self.decel() {
                if self.accel_trigger() {
                    None
                } else {
                    kin::crossing(&a, &p, s0, false)
                }
            } else {
                kin::crossing(&a, &p, s0, true)
            };
            if let Some(t) = start {
                self.t_start = Some(t);
                self.phase = Phase::Running;
                self.peak_g = g_long;
                return self.running(p);
            }
        }
        self.phase = self.waiting_phase(Some(&p));
        None
    }

    fn rearm(&mut self, p: &Pt) {
        self.t_start = None;
        self.trigger_at = None;
        self.peak_g = None;
        self.still_since = (p.valid && p.v < STILL_MPS).then_some(p.t);
        self.phase = Phase::Waiting("gps");
        self.phase = self.waiting_phase(Some(p));
    }

    fn trim(&mut self) {
        // Keep PRE_S before the start (or 10 s while not running).
        let keep_from = match (self.phase, self.t_start) {
            (Phase::Running, Some(t)) => t - PRE_S - 1.0,
            _ => self.pts.last().map_or(0.0, |p| p.t) - 10.0,
        };
        let n = self.pts.iter().take_while(|q| q.t < keep_from).count();
        if n > 0 {
            self.pts.drain(..n);
        }
    }

    fn running(&mut self, p: Pt) -> Option<Outcome> {
        let t0 = self.t_start?;
        let s0 = self.setup.start_speed_mps;
        let s1 = self.setup.end_speed_mps;
        let n = self.pts.len();
        let a = if n >= 2 { self.pts[n - 2] } else { p };
        if self.standing() {
            // Stopped again: abort.
            if p.v < STILL_MPS {
                self.below_since.get_or_insert(p.t);
                if self.below_since.is_some_and(|t| p.t - t >= 1.0) {
                    self.below_since = None;
                    self.rearm(&p);
                }
                return None;
            }
            self.below_since = None;
            let end = match self.setup.end_distance_m {
                Some(d) => {
                    let (launch, t_start) = self.launch(self.t_start.unwrap_or(p.t));
                    let mut prof = vec![launch];
                    prof.extend(self.pts.iter().filter(|q| q.t > launch.t));
                    kin::time_at_distance(&prof, t_start, d)?
                }
                None => kin::crossing(&a, &p, s1, true)?,
            };
            return Some(self.finish_accel_standing(end));
        }
        if !self.decel() {
            if p.v < s0 - 3.0 * KMH {
                self.rearm(&p);
                return None;
            }
            let end = kin::crossing(&a, &p, s1, true)?;
            return Some(self.finish(t0, end, None, None));
        }
        // Deceleration.
        let v_ref = if self.accel_trigger() {
            kin::speed_at(&self.pts, t0)
        } else {
            s0
        };
        if p.v > v_ref + 5.0 * KMH {
            self.rearm(&p);
            return None;
        }
        if s1 <= 0.0 {
            if p.v >= STILL_MPS || !p.valid {
                return None;
            }
            // The stop instant: extrapolate the last descending segment to 0 m/s. When this fix
            // already reads (almost) 0, the car stopped somewhere since the previous fix: use
            // the deceleration of the segment before to find where.
            let before = n.checked_sub(3).map(|i| self.pts[i]);
            let stop = match before {
                Some(b) if p.v < 0.05 && b.v > a.v && a.t > b.t => {
                    let decel = (b.v - a.v) / (a.t - b.t);
                    (a.t + a.v / decel).min(p.t)
                }
                _ if a.v > p.v && p.t > a.t => {
                    let decel = (a.v - p.v) / (p.t - a.t);
                    (p.t + p.v / decel).min(p.t + (p.t - a.t))
                }
                _ => p.t,
            };
            let virt = ((stop - p.t).abs() > 1e-9).then_some(Pt {
                t: stop,
                v: 0.0,
                ..p
            });
            return Some(self.finish(t0, stop, virt, None));
        }
        let end = kin::crossing(&a, &p, s1, false)?;
        Some(self.finish(t0, end, None, None))
    }

    /// The launch of a standing start (the first point above [`LAUNCH_MPS`] after the last
    /// still point `t_still`, extrapolated back to 0 m/s along the first moving segment) and
    /// the start of timing (after the first foot with rollout).
    fn launch(&self, t_still: f64) -> (Pt, f64) {
        let i = self
            .pts
            .iter()
            .position(|q| q.t > t_still && q.v > LAUNCH_MPS)
            .unwrap_or(0);
        let p1 = self.pts[i];
        let slope = match self.pts.get(i + 1) {
            Some(p2) if p2.v > p1.v && p2.t > p1.t => (p2.v - p1.v) / (p2.t - p1.t),
            _ if i > 0 && p1.t > self.pts[i - 1].t => {
                (p1.v - self.pts[i - 1].v) / (p1.t - self.pts[i - 1].t)
            }
            _ => 0.0,
        };
        // Not before the car was really still: the last point up to `t_still` at no more than
        // STILL_V_MPS. `t_still` itself may already be rolling (anything under the 0.3 m/s
        // "still" speed counts there): at 20 Hz, or a gentle launch at 10 Hz, clamping to it
        // started the clock one fix late.
        let floor = self
            .pts
            .iter()
            .rev()
            .find(|q| q.t <= t_still && q.v <= STILL_V_MPS)
            .map_or(t_still, |q| q.t);
        let t_launch = if slope > 0.0 {
            (p1.t - p1.v / slope).clamp(floor.min(t_still), p1.t)
        } else {
            t_still
        };
        let launch = Pt {
            t: t_launch,
            v: 0.0,
            ..p1
        };
        let t_start = if self.setup.rollout {
            let mut prof = vec![launch];
            prof.extend(self.pts.iter().filter(|q| q.t > t_launch));
            kin::time_at_distance(&prof, t_launch, ROLLOUT_M).unwrap_or(t_launch)
        } else {
            t_launch
        };
        (launch, t_start)
    }

    fn finish_accel_standing(&mut self, end: f64) -> Outcome {
        let (launch, t_start) = self.launch(self.t_start.unwrap_or(end));
        let t_launch = launch.t;
        let mut o = self.finish(t_start, end, Some(launch), Some(t_launch));
        o.t_launch = Some(t_launch);
        o
    }

    /// Builds the outcome from `t0` to `t1`. `virt` is a virtual point added to the trace (the
    /// launch at 0 m/s, or the extrapolated stop).
    fn finish(&mut self, t0: f64, t1: f64, virt: Option<Pt>, launch: Option<f64>) -> Outcome {
        // Up to and including the first point at or after the end (the end is interpolated
        // between it and the one before).
        let last = self
            .pts
            .iter()
            .position(|q| q.t >= t1 - 1e-9)
            .unwrap_or(self.pts.len().saturating_sub(1));
        let mut trace: Vec<Pt> = self.pts[..=last.min(self.pts.len().saturating_sub(1))]
            .iter()
            .filter(|q| q.t >= t0 - PRE_S)
            .copied()
            .collect();
        if let Some(v) = virt {
            // The launch lies between the last still point and the first moving one, the
            // stop after the last point: no real point is replaced.
            trace.push(v);
            trace.sort_by(|a, b| a.t.total_cmp(&b.t));
            trace.dedup_by(|a, b| (a.t - b.t).abs() < 1e-9);
        }
        // The profile used for integration starts at the launch for standing starts.
        let prof: Vec<Pt> = match launch {
            Some(l) => trace.iter().filter(|q| q.t >= l - 1e-9).copied().collect(),
            None => trace.clone(),
        };
        let distance = kin::distance(&prof, t0, t1);
        let v0 = kin::speed_at(&prof, t0);
        let quality = kin::quality(&self.pts, t0, t1.min(self.pts.last().map_or(t1, |p| p.t)));
        let (mfdd, corrected) = if self.decel() {
            let mfdd = mfdd(&prof, t0, v0);
            let corrected = (self.accel_trigger() && v0 > 0.0)
                .then(|| distance * (self.setup.start_speed_mps / v0).powi(2));
            (mfdd, corrected)
        } else {
            (None, None)
        };
        let out = Outcome {
            t_start: t0,
            t_end: t1,
            t_launch: launch,
            time_s: t1 - t0,
            distance_m: distance,
            start_speed_mps: v0,
            mfdd_mps2: mfdd,
            corrected_distance_m: corrected,
            peak_g: self.peak_g,
            quality,
            trace,
        };
        if let Some(p) = self.pts.last().copied() {
            self.rearm(&p);
        }
        out
    }
}

/// ECE R13 mean fully developed deceleration: `(vb² − ve²) / (2·(se − sb))` with
/// vb = 0.8·v0, ve = 0.1·v0 and sb, se the distances from the start to those speeds.
pub fn mfdd(prof: &[Pt], t0: f64, v0: f64) -> Option<f64> {
    if v0 <= 0.0 {
        return None;
    }
    let (vb, ve) = (0.8 * v0, 0.1 * v0);
    let first_down = |level: f64| {
        prof.windows(2)
            .filter(|w| w[1].t > t0)
            .find_map(|w| kin::crossing(&w[0], &w[1], level, false))
            .filter(|t| *t >= t0)
    };
    let tb = first_down(vb)?;
    let te = first_down(ve)?;
    let sb = kin::distance(prof, t0, tb);
    let se = kin::distance(prof, t0, te);
    (se > sb).then(|| (vb * vb - ve * ve) / (2.0 * (se - sb)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_core::performance::{preset_setup, trigger};

    /// A synthetic drive: piecewise-constant acceleration segments `(duration_s, accel)`,
    /// starting at speed `v` at t=0, sampled every `dt`. Speeds clamp at 0.
    fn drive(v: f64, dt: f64, segs: &[(f64, f64)]) -> Vec<Pt> {
        let mut out = vec![Pt::new(1000.0, v)];
        let mut t = 0.0;
        let mut v = v;
        for &(dur, a) in segs {
            let n = (dur / dt).round() as usize;
            for _ in 0..n {
                t += dt;
                v = (v + a * dt).max(0.0);
                out.push(Pt::new(1000.0 + t, v));
            }
        }
        out
    }

    fn run_all(r: &mut Run, pts: &[Pt]) -> Vec<Outcome> {
        pts.iter().filter_map(|p| r.on_point(*p, None)).collect()
    }

    #[test]
    fn zero_to_hundred_at_25_20_10_and_2hz() {
        // Stand 2 s, then 5 m/s² (0–100 km/h in 5.556 s) or a gentle 2 m/s², then cruise. At
        // 20 Hz, and gently at 10 Hz, the first rolling fix is under the 0.3 m/s "still" speed.
        for (a, dt) in [(5.0, 0.04), (5.0, 0.05), (5.0, 0.1), (5.0, 0.5), (2.0, 0.1)] {
            let want = 100.0 * KMH / a;
            let pts = drive(0.0, dt, &[(2.0, 0.0), (16.0, a), (2.0, 0.0)]);
            let mut r = Run::new(preset_setup("0_100_kmh").unwrap(), false);
            assert_eq!(r.phase(), Phase::Waiting("gps"));
            let out = run_all(&mut r, &pts);
            assert_eq!(out.len(), 1, "dt {dt}");
            let o = &out[0];
            // The launch is at t=2 s exactly (extrapolation of a linear ramp).
            assert!(
                (o.t_launch.unwrap() - 1002.0).abs() < 1e-6,
                "{:?}",
                o.t_launch
            );
            assert!((o.time_s - want).abs() < 1e-6, "dt {dt}: {}", o.time_s);
            let d = 0.5 * a * want * want;
            assert!((o.distance_m - d).abs() < 1e-6, "{} vs {d}", o.distance_m);
            assert_eq!(o.quality.level, if dt <= 0.1 { "good" } else { "fair" });
            assert_eq!(r.phase(), Phase::Waiting("stop"), "re-armed, car is moving");
        }
    }

    #[test]
    fn rollout_takes_off_the_first_foot() {
        let a = 5.0;
        let pts = drive(0.0, 0.1, &[(1.0, 0.0), (8.0, a)]);
        let mut s = preset_setup("0_60_mph").unwrap();
        s.rollout = true;
        let o = run_all(&mut Run::new(s.clone(), false), &pts).remove(0);
        let t_roll = (2.0 * ROLLOUT_M / a).sqrt();
        let want = s.end_speed_mps / a - t_roll;
        assert!((o.time_s - want).abs() < 1e-6, "{} vs {want}", o.time_s);
        let d = 0.5 * a * (s.end_speed_mps / a).powi(2) - ROLLOUT_M;
        assert!((o.distance_m - d).abs() < 1e-6);
    }

    #[test]
    fn quarter_mile_ends_at_the_distance() {
        // Stand 1 s, then 4 m/s² for long enough to cover the quarter mile.
        let a = 4.0;
        let quarter = dtt_core::performance::MILE_M / 4.0;
        for (dt, rollout) in [(0.1, false), (0.1, true), (0.5, false)] {
            let pts = drive(0.0, dt, &[(1.0, 0.0), (20.0, a)]);
            let mut s = preset_setup("0_100_kmh").unwrap();
            s.end_speed_mps = 0.0;
            s.end_distance_m = Some(quarter);
            s.rollout = rollout;
            s.validate().unwrap();
            let o = run_all(&mut Run::new(s, false), &pts).remove(0);
            // From rest: d = a t²/2 counted from the launch (plus the foot with rollout).
            let extra = if rollout { ROLLOUT_M } else { 0.0 };
            let t_end = (2.0 * (quarter + extra) / a).sqrt();
            let t_roll = if rollout {
                (2.0 * ROLLOUT_M / a).sqrt()
            } else {
                0.0
            };
            let want = t_end - t_roll;
            assert!(
                (o.time_s - want).abs() < 1e-6,
                "dt {dt}: {} vs {want}",
                o.time_s
            );
            assert!((o.distance_m - quarter).abs() < 1e-6, "{}", o.distance_m);
            let trap = kin::speed_at(&o.trace, o.t_end);
            assert!((trap - a * t_end).abs() < 1e-6, "trap {trap}");
        }
    }

    #[test]
    fn standing_start_waits_for_the_car_to_stop() {
        let pts = drive(10.0, 0.1, &[(3.0, -5.0), (1.0, 0.0), (3.0, 4.0)]);
        let mut r = Run::new(preset_setup("0_100_kmh").unwrap(), false);
        let mut phases = vec![];
        for p in &pts {
            r.on_point(*p, None);
            if phases.last() != Some(&r.phase()) {
                phases.push(r.phase());
            }
        }
        assert_eq!(
            phases,
            [Phase::Waiting("stop"), Phase::Armed, Phase::Running]
        );
        assert!(r.live().unwrap().elapsed_s > 2.5);
    }

    #[test]
    fn standing_run_that_stops_again_is_dropped() {
        let pts = drive(0.0, 0.1, &[(1.0, 0.0), (1.0, 3.0), (1.0, -3.0), (2.0, 0.0)]);
        let mut r = Run::new(preset_setup("0_100_kmh").unwrap(), false);
        assert!(run_all(&mut r, &pts).is_empty());
        assert_eq!(r.phase(), Phase::Armed);
    }

    #[test]
    fn rolling_eighty_to_one_twenty() {
        let setup = TestSetup {
            kind: "accel".into(),
            preset: Some("custom".into()),
            start_speed_mps: 80.0 * KMH,
            end_speed_mps: 120.0 * KMH,
            rollout: false,
            trigger: None,
            accel_trigger_g: None,
            unit: Some("kmh".into()),
            end_distance_m: None,
        };
        // Start above 80: must slow down first.
        let pts = drive(90.0 * KMH, 0.1, &[(3.0, -2.0), (10.0, 2.5)]);
        let mut r = Run::new(setup, false);
        r.on_point(pts[0], None);
        assert_eq!(r.phase(), Phase::Waiting("slow_down"));
        let o = run_all(&mut r, &pts[1..]).remove(0);
        let want = 40.0 * KMH / 2.5;
        assert!((o.time_s - want).abs() < 1e-6, "{}", o.time_s);
        assert!((o.start_speed_mps - 80.0 * KMH).abs() < 1e-9);
    }

    #[test]
    fn braking_hundred_to_zero_with_mfdd() {
        // Cruise above 100, then brake at 9 m/s².
        let d = 9.0;
        let pts = drive(
            105.0 * KMH,
            0.1,
            &[(1.0, 0.0), (1.0, -2.0), (5.0, -d), (1.0, 0.0)],
        );
        let mut r = Run::new(preset_setup("100_0_kmh").unwrap(), false);
        let o = run_all(&mut r, &pts).remove(0);
        let v0 = 100.0 * KMH;
        // The start falls in the −2 m/s² segment, the rest at −9.
        assert!((o.start_speed_mps - v0).abs() < 1e-9);
        let mfdd = o.mfdd_mps2.unwrap();
        assert!((mfdd - d).abs() < 0.05, "{mfdd}");
        // Stopping distance: the stretch at −2 from 100 km/h to the segment change, then −9.
        let v_change = 105.0 * KMH - 2.0 * 1.0;
        let t_a = (v_change - v0).abs() / 2.0; // time at −2 before the change… start is in it
        let s_a = (v0 * v0 - v_change * v_change) / (2.0 * 2.0);
        let s_b = v_change * v_change / (2.0 * d);
        assert!(t_a < 1.0);
        assert!(
            (o.distance_m - (s_a + s_b)).abs() < 0.05,
            "{} vs {}",
            o.distance_m,
            s_a + s_b
        );
        assert!(o.time_s > 0.0);
    }

    #[test]
    fn braking_at_two_hz_is_fair_and_close() {
        let d = 8.0;
        let pts = drive(110.0 * KMH, 0.5, &[(2.0, 0.0), (5.0, -d), (1.0, 0.0)]);
        let o = run_all(
            &mut Run::new(preset_setup("100_0_kmh").unwrap(), false),
            &pts,
        )
        .remove(0);
        let v0 = 100.0 * KMH;
        assert!(
            (o.distance_m - v0 * v0 / (2.0 * d)).abs() < 0.5,
            "{}",
            o.distance_m
        );
        assert!((o.time_s - v0 / d).abs() < 0.05, "{}", o.time_s);
        assert_eq!(o.quality.level, "fair");
    }

    #[test]
    fn accel_trigger_waits_for_the_axis_and_corrects_distance() {
        let mut s = preset_setup("100_0_kmh").unwrap();
        s.trigger = Some(trigger::ACCEL.into());
        let pts = drive(110.0 * KMH, 0.1, &[(1.0, 0.0), (6.0, -9.0), (1.0, 0.0)]);
        let mut r = Run::new(s.clone(), false);
        r.on_point(pts[0], None);
        assert_eq!(r.phase(), Phase::Waiting("accel_axis"));
        r.set_axis_ready(true);
        assert_eq!(r.phase(), Phase::Armed);
        let mut out = vec![];
        for p in &pts[1..] {
            if (p.t - 1001.0).abs() < 1e-6 {
                r.on_decel_trigger(1001.0);
            }
            out.extend(r.on_point(*p, Some(-0.9)));
        }
        let o = out.remove(0);
        let v0 = 110.0 * KMH;
        assert!((o.start_speed_mps - v0).abs() < 1e-6);
        let d = v0 * v0 / 18.0;
        assert!((o.distance_m - d).abs() < 0.05);
        let c = o.corrected_distance_m.unwrap();
        assert!((c - d * (100.0f64 / 110.0).powi(2)).abs() < 0.05);
        assert_eq!(o.peak_g, Some(-0.9));
    }

    #[test]
    fn dropout_mid_run_marks_poor_and_long_gap_aborts() {
        let a = 4.0;
        let mut pts = drive(0.0, 0.1, &[(1.0, 0.0), (9.0, a)]);
        for p in pts.iter_mut() {
            if (3.0..3.4).contains(&(p.t - 1000.0)) {
                p.valid = false;
            }
        }
        let o = run_all(
            &mut Run::new(preset_setup("0_100_kmh").unwrap(), false),
            &pts,
        )
        .remove(0);
        assert_eq!(o.quality.level, "poor");
        assert!(o.quality.notes.contains(&"invalid_fix"));
        assert!((o.time_s - 100.0 * KMH / a).abs() < 1e-6);
        let mut gap = drive(0.0, 0.1, &[(1.0, 0.0), (9.0, a)]);
        gap.retain(|p| !(3.0..6.5).contains(&(p.t - 1000.0)));
        assert!(
            run_all(
                &mut Run::new(preset_setup("0_100_kmh").unwrap(), false),
                &gap
            )
            .is_empty()
        );
    }

    #[test]
    fn braking_that_speeds_up_again_aborts() {
        let pts = drive(
            105.0 * KMH,
            0.1,
            &[(1.0, 0.0), (1.0, -4.0), (3.0, 4.0), (5.0, -9.0)],
        );
        let mut r = Run::new(preset_setup("100_0_kmh").unwrap(), false);
        let out = run_all(&mut r, &pts);
        // The first attempt aborts (speeds up past 105 km/h); the second completes.
        assert_eq!(out.len(), 1);
        assert!(out[0].t_start > 1004.0);
    }
}
