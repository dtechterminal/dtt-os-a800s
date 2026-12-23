//! Following a planned route: where the car is along it, when it has left it, and when to
//! speak.

use crate::geo::{self, Pt};
use crate::guide::{Plan, Step};

/// The car may be this far from the route's line and still be on it, metres.
pub const ON_ROUTE_M: f64 = 40.0;
/// Fixes in a row away from the route before it counts as left.
pub const OFF_FIXES: u8 = 3;
/// Within this of the goal the route is done, metres.
pub const ARRIVE_M: f64 = 25.0;

/// Where the car is relative to the route.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Where {
    /// On the route.
    On {
        /// Distance driven from the start, metres.
        at_m: f64,
        /// The point on the line.
        pt: Pt,
        /// Direction of the route there.
        bearing: f64,
    },
    /// Away from it, but not for long enough to say so.
    Unsure,
    /// Off the route.
    Off,
    /// At the goal.
    Arrived,
}

/// Progress along a plan.
#[derive(Clone, Debug, Default)]
pub struct Follow {
    at_m: f64,
    seg: usize,
    off: u8,
    arrived: bool,
}

impl Follow {
    /// At the start.
    pub fn new() -> Follow {
        Follow::default()
    }

    /// Distance driven along the route at the last fix that was on it.
    pub fn at_m(&self) -> f64 {
        self.at_m
    }

    /// The index of the route edge the car is on.
    pub fn edge_index(&self, plan: &Plan) -> usize {
        plan.edge_start
            .partition_point(|s| *s <= self.at_m)
            .saturating_sub(1)
    }

    /// Takes a fix. `course` is the direction of travel, if the car moves.
    pub fn update(&mut self, plan: &Plan, p: Pt, course: Option<f64>, speed_mps: f64) -> Where {
        if self.arrived || plan.line.len() < 2 {
            return Where::Arrived;
        }
        // Look from a little behind to as far ahead as the car can have come, and more
        // after fixes were missed (a tunnel).
        let back = self.at_m - 60.0;
        let ahead = self.at_m + 250.0 + speed_mps * 12.0 + f64::from(self.off) * 300.0;
        let mut i = self.seg;
        while i > 0 && plan.cum[i] > back {
            i -= 1;
        }
        let mut best: Option<(f64, f64, usize, f64, Pt)> = None;
        while i + 1 < plan.line.len() && plan.cum[i] <= ahead {
            let (a, b) = (plan.line[i], plan.line[i + 1]);
            let (d, t) = geo::project(p, a, b);
            let bearing = geo::bearing_deg(a, b);
            let facing = course.is_none_or(|c| geo::angle_diff(c, bearing).abs() < 100.0);
            // Prefer the place nearest to where the car was: a route that passes the same
            // spot twice must not jump.
            let at = plan.cum[i] + t * (plan.cum[i + 1] - plan.cum[i]);
            let score = d + (at - self.at_m).abs() * 0.02;
            if facing && d <= ON_ROUTE_M && best.is_none_or(|x| score < x.0) {
                best = Some((score, at, i, bearing, geo::lerp(a, b, t)));
            }
            i += 1;
        }
        match best {
            Some((_, at, seg, bearing, pt)) => {
                self.at_m = at;
                self.seg = seg;
                self.off = 0;
                if plan.length_m - at <= ARRIVE_M {
                    self.arrived = true;
                    return Where::Arrived;
                }
                Where::On {
                    at_m: at,
                    pt,
                    bearing,
                }
            }
            None => {
                self.off = self.off.saturating_add(1);
                if self.off >= OFF_FIXES {
                    Where::Off
                } else {
                    Where::Unsure
                }
            }
        }
    }
}

/// When a manoeuvre is spoken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    /// Well ahead: "in 500 metres, turn left".
    Far,
    /// At the turn: "turn left".
    Now,
}

/// Something to say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prompt {
    /// Index of the step in the plan.
    pub step: usize,
    /// Early or at the turn.
    pub phase: Phase,
    /// Distance to the manoeuvre, metres.
    pub dist_m: f64,
}

/// Decides when each manoeuvre is spoken, once per phase.
#[derive(Clone, Debug, Default)]
pub struct Speaker {
    said: Option<(usize, Phase)>,
}

/// The distance at which a manoeuvre is first announced, by speed.
pub fn far_m(speed_mps: f64) -> f64 {
    let kmh = speed_mps * 3.6;
    if kmh > 85.0 {
        1000.0
    } else if kmh > 55.0 {
        500.0
    } else {
        250.0
    }
}

/// The distance at which "now" is said: about five seconds ahead, never under 35 m.
pub fn now_m(speed_mps: f64) -> f64 {
    (speed_mps * 5.0).clamp(35.0, 250.0)
}

/// The next manoeuvre ahead of `at_m`: its index and the distance to it.
pub fn next_step(plan: &Plan, at_m: f64) -> Option<(usize, &Step, f64)> {
    let i = plan
        .steps
        .iter()
        .position(|s| s.at_m > at_m - 5.0 && s.at_m > 0.0)?;
    Some((i, &plan.steps[i], (plan.steps[i].at_m - at_m).max(0.0)))
}

impl Speaker {
    /// Nothing said yet.
    pub fn new() -> Speaker {
        Speaker::default()
    }

    /// What to say at this point of the route, if anything.
    pub fn update(&mut self, plan: &Plan, at_m: f64, speed_mps: f64) -> Option<Prompt> {
        let (i, step, dist) = next_step(plan, at_m)?;
        let phase = if dist <= now_m(speed_mps) {
            Phase::Now
        } else if dist <= far_m(speed_mps) {
            // Not worth saying early when the turn before it was only just made.
            let since = at_m - plan.steps[i - 1].at_m;
            if dist < now_m(speed_mps) * 2.0 || (since < 30.0 && dist < 120.0) {
                return None;
            }
            Phase::Far
        } else {
            return None;
        };
        if self.said.is_some_and(|s| s.0 == i && s.1 >= phase) {
            return None;
        }
        let _ = step;
        self.said = Some((i, phase));
        Some(Prompt {
            step: i,
            phase,
            dist_m: dist,
        })
    }
}
