//! Which camera is ahead, and what to say when. Pure: fixes in, announcements out, on a
//! monotonic clock the caller supplies (never GPS or wall time, so an unset clock changes
//! nothing).
//!
//! **Ahead.** A camera within [`SEARCH_M`] is *ahead* on a fix when all of these hold:
//! - it is in front: along-track distance > 0, and the bearing from the car is within
//!   [`AHEAD_HALF_ANGLE_DEG`] of the course over ground (or, within [`NEAR_M`], any angle:
//!   a roadside camera's bearing swings wide just before it is passed);
//! - it is close to the line of travel: cross-track at most [`LATERAL_BASE_M`] plus
//!   [`LATERAL_SLOPE`] × distance (the slope covers course noise and gentle bends; this is
//!   what rejects a parallel road once it is within a few hundred metres);
//! - the distance is falling: over the last second or more it closed at least
//!   [`CLOSING_RATIO`] of the ground speed;
//! - if the camera has a bearing, it watches the car's direction of travel within
//!   [`FACING_HALF_ANGLE_DEG`]. A bidirectional one watches its bearing and the opposite: the
//!   bearing then says which road it stands on, so a camera on a side road stays quiet;
//! - if the camera has a bearing, it lies where a road from the car would reach it at that
//!   bearing ([`off_road_m`]): this tells a parallel road from a bend.
//!
//! A camera has to be ahead on [`DEBOUNCE_FIXES`] fixes in a row before it is announced, and
//! stays the target until it fails [`DROP_AFTER_MISSES`] fixes in a row, so one jittery fix
//! neither starts nor stops an alert.
//!
//! **Announcements** go to the nearest camera ahead only. Cameras within [`MERGE_M`] of it
//! (the same camera from two layers, a camera pair at a junction) share its callouts.
//! - Early warning at [`warn_distance_m`]: "Speed camera ahead, in N metres[, speed limit
//!   X]", N to the nearest 50 m, at most 1000. None when the warning distance is under 250 m
//!   (a slow approach: the callouts are enough). When the sentence would still be playing
//!   [`EARLY_MARGIN_S`] before the 200 m mark, it is said earlier instead; skipped only when
//!   that would be beyond 1 km.
//! - Callouts at 200, 100 and 10 m. Each fires when the predicted distance at the moment the
//!   speaker starts (distance minus speed × (half a fix interval + [`AUDIO_LATENCY_S`])) has
//!   reached it, and only if the car is not already well inside it (a camera first seen at
//!   120 m gets "100 metres", not "200 metres").
//! - Nothing is said below [`MIN_SPEED_MPS`] (10 km/h): a car crawling or parked stays quiet,
//!   and a callout that was due while slow is said when the car speeds up again only if it
//!   still makes sense.
//!
//! **Too fast** ([`Engine::set_overspeed`]). From the warning distance (at least
//! [`OVER_FROM_M`]) until the camera is passed, a car over the camera's limit by more than the
//! tolerance is [`Target::over`]. It is said once per pass: with the 200 or 100 m callout, or
//! on its own when the next callout leaves room for it.
//!
//! **Passing.** A camera that was ahead is *passed* when it is [`PASS_BEHIND_M`] behind the
//! car, when it is behind the car (along-track < 0) and more than 15 m away, or when its
//! distance has grown [`PASS_GROW_M`] past the closest approach on two fixes running. Its
//! callouts reset, and it is ignored until the car is [`REARM_M`] away from it, or has
//! turned round (course changed more than [`UTURN_DEG`]) and has it ahead again. That is the
//! debounce for a flyover or a parallel road: one pass, one set of callouts.

use std::collections::HashMap;

use dtt_core::speedcams::{Camera, Kind};

use crate::geo::{along_cross, angle_diff, dist_bearing, norm360, turn};
use crate::index::{Index, Near};

/// No alerts below this ground speed (10 km/h).
pub const MIN_SPEED_MPS: f64 = 10.0 / 3.6;
/// Below this the course over ground is noise: no geometry at all.
pub const COURSE_MIN_SPEED_MPS: f64 = 2.0;
/// Search radius around the car.
pub const SEARCH_M: f64 = 1500.0;
pub const AHEAD_HALF_ANGLE_DEG: f64 = 30.0;
pub const NEAR_M: f64 = 60.0;
pub const LATERAL_BASE_M: f64 = 30.0;
/// sin 5°.
pub const LATERAL_SLOPE: f64 = 0.087;
/// With a bearing: how far off the road through the camera the car may be, metres…
pub const ROAD_BASE_M: f64 = 28.0;
/// … plus this times the distance (sin 1.1°, what is left of the course's noise)…
pub const ROAD_SLOPE: f64 = 0.02;
/// … smoothed over the last fixes: the share of the newest one.
pub const ROAD_NEWEST: f64 = 0.35;
pub const CLOSING_RATIO: f64 = 0.5;
/// The closing test compares with the distance at least this long ago (any fix rate).
pub const CLOSING_WINDOW_S: f64 = 0.9;
pub const FACING_HALF_ANGLE_DEG: f64 = 45.0;
pub const DEBOUNCE_FIXES: u8 = 2;
pub const DROP_AFTER_MISSES: u8 = 3;
pub const MERGE_M: f64 = 60.0;
pub const PASS_BEHIND_M: f64 = 50.0;
pub const PASS_GROW_M: f64 = 15.0;
pub const REARM_M: f64 = 300.0;
pub const UTURN_DEG: f64 = 135.0;
/// From `audioplay` to sound out of the speaker (estimate; to measure on the camera).
pub const AUDIO_LATENCY_S: f64 = 0.4;
/// Driver reaction time in the early-warning distance.
pub const REACTION_S: f64 = 1.5;
/// Gentle braking in the early-warning distance, m/s².
pub const DECEL_MPS2: f64 = 1.2;
/// Target speed when the camera's limit is unknown.
pub const DEFAULT_TARGET_KMH: f64 = 60.0;
/// The early warning comes at least this much travel time before the camera.
pub const MIN_WARN_S: f64 = 10.0;
/// Length of an early-warning sentence, seconds, when the daemon has not said how long its
/// sentences are ([`Engine::set_speech_len`]): it must end before the 200 m mark.
pub const EARLY_SPEECH_S: f64 = 4.5;
/// The early warning ends at least this long before the 200 m callout is due: when the
/// warning distance is too close to 200 m for that, the warning comes earlier.
pub const EARLY_MARGIN_S: f64 = 1.0;
/// The too-fast state starts at the warning distance, or here if that is nearer.
pub const OVER_FROM_M: f64 = 200.0;
/// It starts after this many fixes over the limit and the tolerance…
pub const OVER_FIXES: u8 = 2;
/// … and ends this far below them, km/h.
pub const OVER_HYSTERESIS_KMH: f64 = 2.0;
/// Lose everything after this long without a valid fix.
pub const STALE_S: f64 = 10.0;

/// Distance at which the early warning is due: reaction time at the current speed, plus a
/// gentle stop from the current speed down to the limit (60 km/h when unknown), and at least
/// [`MIN_WARN_S`] of travel.
pub fn warn_distance_m(speed_mps: f64, limit_kmh: Option<u8>) -> f64 {
    let target = limit_kmh.map_or(DEFAULT_TARGET_KMH, f64::from) / 3.6;
    let brake = if speed_mps > target {
        (speed_mps * speed_mps - target * target) / (2.0 * DECEL_MPS2)
    } else {
        0.0
    };
    (speed_mps * REACTION_S + brake).max(speed_mps * MIN_WARN_S)
}

/// The spoken distance of an early warning at `eff_m` (to the nearest 50 m, at most 1000),
/// or `None` below 250 m.
pub fn spoken_distance(eff_m: f64) -> Option<u32> {
    let n = ((eff_m / 50.0).round() * 50.0).min(1000.0);
    (n >= 250.0).then_some(n as u32)
}

/// How far the camera is off the road the car is on, metres, as far as the bearings tell: a road
/// that leaves the car at `course` and reaches the camera at `road` turns from one to the other,
/// so the camera is seen at a bearing (`to_cam`) between the two. What is outside that range is
/// a sideways offset: on a parallel road (`road` = `course`), all of it.
pub fn off_road_m(dist_m: f64, course: f64, to_cam: f64, road: f64) -> f64 {
    let (seen, end) = (turn(to_cam, course), turn(road, course));
    let outside = (seen - end.max(0.0)).max(end.min(0.0) - seen).max(0.0);
    dist_m * outside.min(90.0).to_radians().sin()
}

/// One fix, as the daemon gives it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fix {
    /// Monotonic seconds.
    pub t: f64,
    /// RMC `A` with a position.
    pub valid: bool,
    pub lat: f64,
    pub lon: f64,
    pub speed_mps: f64,
    pub course_deg: Option<f64>,
}

/// What is said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callout {
    /// "… ahead, in N metres".
    Early { distance_m: u32 },
    /// "Camera in N metres": 200, 100 or 10.
    At(u32),
    /// "You are over the limit", on its own.
    Over,
}

const EARLY: u8 = 1;
const AT200: u8 = 2;
const AT100: u8 = 4;
const AT10: u8 = 8;
/// "You are over the limit" was said.
const OVER: u8 = 16;

/// One announcement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Announcement {
    pub cam: u32,
    pub callout: Callout,
    pub kind: Kind,
    pub limit_kmh: Option<u8>,
    /// A callout followed by "You are over the limit".
    pub over: bool,
}

/// The camera on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub cam: u32,
    pub distance_m: f64,
    pub kind: Kind,
    pub limit_kmh: Option<u8>,
    /// Too fast for its limit.
    pub over: bool,
}

/// A camera passed (for the log).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Passed {
    pub cam: u32,
    pub closest_m: f64,
    pub announced: bool,
}

/// What one fix produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Update {
    pub announce: Option<Announcement>,
    pub target: Option<Target>,
    pub passed: Vec<Passed>,
}

#[derive(Debug, Clone, Default)]
struct CamState {
    /// (t, distance) of recent fixes, oldest first.
    hist: Vec<(f64, f64)>,
    /// Smoothed [`off_road_m`].
    off_road: Option<f64>,
    streak: u8,
    misses: u8,
    /// Callouts said or skipped in this pass.
    done: u8,
    /// Something was said in this pass.
    said: bool,
    min_d: f64,
    growing: u8,
    engaged: bool,
    /// Course when it was passed; `Some` while it is ignored.
    passed_course: Option<f64>,
    last_seen: f64,
}

/// How long an announcement takes to say, seconds (from the voice pack's clips, or the chime).
#[derive(Clone)]
pub struct SpeechLen(pub std::sync::Arc<dyn Fn(&Announcement) -> f64 + Send + Sync>);

impl std::fmt::Debug for SpeechLen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SpeechLen")
    }
}

/// The state across fixes.
#[derive(Debug, Default)]
pub struct Engine {
    speech_len: Option<SpeechLen>,
    cams: HashMap<u32, CamState>,
    course: Option<f64>,
    last_pos: Option<(f64, f64)>,
    last_valid_t: Option<f64>,
    last_t: Option<f64>,
    /// Smoothed fix interval, seconds.
    interval: f64,
    target: Option<u32>,
    near: Vec<Near>,
    /// `speedcam_overspeed_tolerance`, km/h; `None`: no overspeed warnings.
    tolerance_kmh: Option<f64>,
    /// Fixes in a row over the target's limit and the tolerance.
    over_fixes: u8,
    over: bool,
    /// The map's limit where the car is ([`Engine::set_road_limit`]).
    road_limit: Option<u8>,
}

impl Engine {
    pub fn new() -> Engine {
        Engine {
            interval: 0.5,
            ..Engine::default()
        }
    }

    /// Forgets everything (list reloaded, settings changed, GPS lost) but the speech lengths,
    /// the tolerance and the road's limit.
    pub fn reset(&mut self) {
        *self = Engine {
            speech_len: self.speech_len.take(),
            tolerance_kmh: self.tolerance_kmh,
            road_limit: self.road_limit,
            ..Engine::new()
        };
    }

    /// Warn when over a camera's limit by more than `tolerance_kmh`; `None`: never.
    pub fn set_overspeed(&mut self, tolerance_kmh: Option<f64>) {
        self.tolerance_kmh = tolerance_kmh;
    }

    /// The limit of the road the car is on, from the map, for a camera whose entry has no
    /// limit; `None` (the usual case): unknown, and such a camera has no too-fast warning.
    /// Only for the warning: it is never shown or spoken as the camera's limit.
    pub fn set_road_limit(&mut self, limit_kmh: Option<u8>) {
        self.road_limit = limit_kmh;
    }

    /// How long each sentence is, so an early warning is only said when it ends before the
    /// 200 m mark ([`EARLY_SPEECH_S`] for all without it).
    pub fn set_speech_len(&mut self, f: Option<SpeechLen>) {
        self.speech_len = f;
    }

    /// Cameras being tracked (tests, memory checks).
    pub fn tracked(&self) -> usize {
        self.cams.len()
    }

    /// One fix. `allowed`: which cameras may be announced (the type setting); `busy_s`: how
    /// much speech is still playing.
    pub fn update(
        &mut self,
        idx: &Index,
        fix: &Fix,
        allowed: impl Fn(&Camera) -> bool,
        busy_s: f64,
    ) -> Update {
        let mut out = Update::default();
        if !fix.valid || !fix.lat.is_finite() || !fix.lon.is_finite() {
            if self.last_valid_t.is_some_and(|t| fix.t - t > STALE_S) {
                self.reset();
            }
            return out;
        }
        if let Some(t0) = self.last_t {
            let dt = fix.t - t0;
            if dt > 0.0 && dt < 5.0 {
                self.interval = 0.7 * self.interval + 0.3 * dt;
            }
        }
        if self.last_valid_t.is_some_and(|t| fix.t - t > STALE_S) {
            self.reset();
        }
        self.last_t = Some(fix.t);
        self.last_valid_t = Some(fix.t);
        let v = fix.speed_mps.max(0.0);
        self.update_course(fix, v);

        let mut near = std::mem::take(&mut self.near);
        idx.near(fix.lat, fix.lon, SEARCH_M, &mut near);
        let moving = v >= COURSE_MIN_SPEED_MPS && self.course.is_some();
        let course = self.course.unwrap_or(0.0);

        for n in &near {
            let c = &idx.cameras[n.idx as usize];
            if !allowed(c) {
                continue;
            }
            let st = self.cams.entry(n.idx).or_insert_with(|| CamState {
                min_d: f64::INFINITY,
                ..CamState::default()
            });
            st.last_seen = fix.t;
            st.hist.push((fix.t, n.dist_m));
            // Keep one sample at least CLOSING_WINDOW_S old (the closing test's base) and the
            // ones since; bounded for a 25 Hz feed.
            while st.hist.len() >= 2 && fix.t - st.hist[1].0 >= CLOSING_WINDOW_S
                || st.hist.len() > 40
            {
                st.hist.remove(0);
            }
            let delta = angle_diff(n.bearing_deg, course);
            let (along, cross) = along_cross(n.dist_m, delta);

            // Passed and ignored: re-arm far away, or after a U-turn with it ahead again.
            if let Some(pc) = st.passed_course {
                if n.dist_m > REARM_M
                    || (moving && angle_diff(course, pc) > UTURN_DEG && along > 30.0)
                {
                    st.passed_course = None;
                    st.hist.clear();
                    st.hist.push((fix.t, n.dist_m));
                    st.min_d = f64::INFINITY;
                } else {
                    continue;
                }
            }

            st.min_d = st.min_d.min(n.dist_m);
            if st.engaged {
                let grew = n.dist_m > st.min_d + PASS_GROW_M;
                st.growing = if grew { st.growing + 1 } else { 0 };
                let behind = moving && along < 0.0 && n.dist_m > 15.0;
                if n.dist_m > st.min_d + PASS_BEHIND_M || behind || st.growing >= 2 {
                    out.passed.push(Passed {
                        cam: n.idx,
                        closest_m: st.min_d,
                        announced: st.said,
                    });
                    *st = CamState {
                        passed_course: Some(course),
                        last_seen: fix.t,
                        min_d: f64::INFINITY,
                        ..CamState::default()
                    };
                    continue;
                }
            }
            if !moving {
                continue;
            }

            let in_front = along > 0.0 && (delta <= AHEAD_HALF_ANGLE_DEG || n.dist_m < NEAR_M);
            // The course of the traffic it watches, the nearer one of a two-way camera.
            let road = c.bearing_deg().map(|b| {
                if c.bidirectional && angle_diff(b, course) > 90.0 {
                    norm360(b + 180.0)
                } else {
                    b
                }
            });
            let on_road = road.is_none_or(|b| {
                let now = off_road_m(n.dist_m, course, n.bearing_deg, b);
                let off = st.off_road.map_or(now, |o| o + ROAD_NEWEST * (now - o));
                st.off_road = Some(off);
                n.dist_m < NEAR_M || off <= ROAD_BASE_M + ROAD_SLOPE * n.dist_m
            });
            let on_line = cross <= LATERAL_BASE_M + LATERAL_SLOPE * n.dist_m && on_road;
            let facing = road.is_none_or(|b| angle_diff(b, course) <= FACING_HALF_ANGLE_DEG);
            let closing = st
                .hist
                .iter()
                .find(|(t, _)| fix.t - t >= CLOSING_WINDOW_S)
                .is_some_and(|&(t, d0)| (d0 - n.dist_m) / (fix.t - t) >= CLOSING_RATIO * v);
            // Inside NEAR_M the distance falls ever more slowly as the car draws level with a
            // roadside camera: keep a camera that was already ahead.
            let closing = closing || (st.engaged && n.dist_m < NEAR_M && along > 0.0);
            if in_front && on_line && facing && closing {
                st.streak = st.streak.saturating_add(1).min(10);
                st.misses = 0;
                if st.streak >= DEBOUNCE_FIXES {
                    st.engaged = true;
                }
            } else {
                st.misses = st.misses.saturating_add(1);
                if st.misses >= DROP_AFTER_MISSES {
                    st.streak = 0;
                }
            }
        }

        // Forget cameras out of range for a while.
        let t = fix.t;
        self.cams.retain(|_, s| {
            t - s.last_seen < 30.0 || (s.passed_course.is_some() && t - s.last_seen < 120.0)
        });

        // The nearest camera ahead.
        let target = near
            .iter()
            .filter(|n| {
                self.cams.get(&n.idx).is_some_and(|s| {
                    s.passed_course.is_none()
                        && s.engaged
                        && s.streak >= DEBOUNCE_FIXES
                        && s.misses < DROP_AFTER_MISSES
                })
            })
            .min_by(|a, b| a.dist_m.total_cmp(&b.dist_m))
            .copied();
        let next = target.map(|n| n.idx);
        if next != self.target || next.is_none() {
            // Another camera, maybe with another limit (a pair on one pole: again in a second).
            (self.over, self.over_fixes) = (false, 0);
        }
        self.target = next;
        if let Some(n) = target {
            let c = idx.cameras[n.idx as usize];
            self.update_over(n.dist_m, v, c.limit_kmh.or(self.road_limit));
            out.target = Some(Target {
                cam: n.idx,
                distance_m: n.dist_m,
                kind: c.kind,
                limit_kmh: c.limit_kmh,
                over: self.over,
            });
            if v >= MIN_SPEED_MPS {
                out.announce = self.callout(idx, &near, n, c, v, busy_s);
            }
        }
        self.near = near;
        out
    }

    fn update_course(&mut self, fix: &Fix, v: f64) {
        let measured = match fix.course_deg {
            Some(c) if c.is_finite() && v >= COURSE_MIN_SPEED_MPS => Some(c),
            _ => {
                // No course from the receiver: from the track, once it has moved 8 m.
                match self.last_pos {
                    Some((la, lo)) => {
                        let (d, b) = dist_bearing(la, lo, fix.lat, fix.lon);
                        (d >= 8.0 && v >= COURSE_MIN_SPEED_MPS).then_some(b)
                    }
                    None => None,
                }
            }
        };
        if self
            .last_pos
            .is_none_or(|(la, lo)| dist_bearing(la, lo, fix.lat, fix.lon).0 >= 8.0)
        {
            self.last_pos = Some((fix.lat, fix.lon));
        }
        if let Some(m) = measured {
            self.course = Some(match self.course {
                // Light smoothing, but follow a real turn at once.
                Some(c) if angle_diff(c, m) < 45.0 => {
                    let d = ((m - c + 540.0).rem_euclid(360.0)) - 180.0;
                    norm360(c + 0.6 * d)
                }
                _ => m,
            });
        } else if v < COURSE_MIN_SPEED_MPS {
            // Standing: the old course is kept for when the car moves off.
        }
    }

    fn update_over(&mut self, dist_m: f64, v: f64, limit_kmh: Option<u8>) {
        let (Some(tolerance), Some(limit)) = (self.tolerance_kmh, limit_kmh) else {
            self.over = false;
            return;
        };
        let from = warn_distance_m(v, limit_kmh).max(OVER_FROM_M);
        let over_kmh = v * 3.6 - f64::from(limit) - tolerance;
        if dist_m > from || over_kmh <= -OVER_HYSTERESIS_KMH {
            (self.over, self.over_fixes) = (false, 0);
        } else if over_kmh > 0.0 {
            self.over_fixes = self.over_fixes.saturating_add(1);
            self.over |= self.over_fixes >= OVER_FIXES;
        } else {
            self.over_fixes = 0;
        }
    }

    /// Whether "You are over the limit" can be said on its own now: the speaker is free and it
    /// ends before the next callout is due.
    fn room_for_over(&self, a: &Announcement, eff: f64, v: f64, busy_s: f64) -> bool {
        let len = self.speech_len.as_ref().map_or(2.0, |f| (f.0)(a));
        let next = [200.0, 100.0, 10.0].into_iter().find(|m| eff > *m);
        busy_s <= 0.0 && next.is_some_and(|m| eff - m >= v * (len + 0.3))
    }

    fn callout(
        &mut self,
        idx: &Index,
        near: &[Near],
        n: Near,
        c: Camera,
        v: f64,
        busy_s: f64,
    ) -> Option<Announcement> {
        let d = n.dist_m;
        let eff = d - v * (self.interval * 0.5 + AUDIO_LATENCY_S);
        let st = self.cams.get(&n.idx)?;
        let mut done = st.done;
        let mut say = None;
        let mut over = false;
        // Fixed callouts, nearest first: the smallest one due wins, larger ones are skipped.
        for (bit, at, min_left) in [(AT10, 10u32, -5.0), (AT100, 100, 60.0), (AT200, 200, 140.0)] {
            if eff <= at as f64 {
                if done & bit == 0 {
                    // Larger thresholds and the early warning are no longer worth saying.
                    let busy_ok = if at == 10 {
                        busy_s <= 0.3
                    } else {
                        busy_s <= 1.5
                    };
                    if d > min_left && busy_ok {
                        say = Some(Callout::At(at));
                        over = self.over && at >= 100 && done & OVER == 0;
                    }
                }
                let larger = match at {
                    10 => AT10 | AT100 | AT200 | EARLY,
                    100 => AT100 | AT200 | EARLY,
                    _ => AT200 | EARLY,
                };
                done |= larger;
                break;
            }
        }
        if say.is_none() && done & EARLY == 0 {
            let warn = warn_distance_m(v, c.limit_kmh);
            if warn < 250.0 {
                // Slow approach: the fixed callouts are enough.
                done |= EARLY;
            } else {
                // Due at the warning distance, or earlier when the sentence (said at this
                // distance) would not end EARLY_MARGIN_S before the 200 m mark.
                let early = spoken_distance(eff).map(|n_m| Callout::Early { distance_m: n_m });
                let len = early.map_or(EARLY_SPEECH_S, |early| {
                    self.speech_len.as_ref().map_or(EARLY_SPEECH_S, |f| {
                        (f.0)(&Announcement {
                            cam: n.idx,
                            callout: early,
                            kind: c.kind,
                            limit_kmh: c.limit_kmh,
                            over: false,
                        })
                    })
                });
                let due = warn.max(200.0 + v * (len + EARLY_MARGIN_S)).min(1000.0);
                if eff <= due {
                    if let Some(early) = early
                        && eff - 200.0 >= v * len
                        && busy_s <= 1.0
                    {
                        say = Some(early);
                    }
                    done |= EARLY;
                }
            }
        }
        if say.is_none() && self.over && done & (OVER | EARLY) == EARLY {
            let a = Announcement {
                cam: n.idx,
                callout: Callout::Over,
                kind: c.kind,
                limit_kmh: c.limit_kmh,
                over: true,
            };
            if self.room_for_over(&a, eff, v, busy_s) {
                say = Some(Callout::Over);
                over = true;
            }
        }
        if over {
            done |= OVER;
        }
        // Share with cameras next to the target.
        let tc = (c.lat(), c.lon());
        for m in near {
            let o = idx.cameras[m.idx as usize];
            if m.idx != n.idx
                && dist_bearing(tc.0, tc.1, o.lat(), o.lon()).0 <= MERGE_M
                && let Some(s) = self.cams.get_mut(&m.idx)
            {
                s.done |= done;
                s.said |= say.is_some();
            }
        }
        let st = self.cams.get_mut(&n.idx)?;
        st.done = done;
        if say.is_some() {
            st.said = true;
        }
        say.map(|callout| Announcement {
            cam: n.idx,
            callout,
            kind: c.kind,
            limit_kmh: c.limit_kmh,
            over,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::travel;
    use dtt_core::speedcams::Layer;

    const LAT: f64 = 12.95;
    const LON: f64 = 77.60;

    fn cam_at(lat: f64, lon: f64, bearing: Option<f64>, bidi: bool, limit: Option<u8>) -> Camera {
        Camera {
            lat_e7: (lat * 1e7).round() as i32,
            lon_e7: (lon * 1e7).round() as i32,
            kind: Kind::SpeedFixed,
            limit_kmh: limit,
            bearing_ddeg: bearing.map(|b| (b * 10.0) as u16),
            bidirectional: bidi,
            layer: Layer::Govt,
        }
    }

    fn index(mut v: Vec<Camera>) -> Index {
        v.sort_by_key(|c| {
            let (r, col) = dtt_core::speedcams::cell_of(c.lat_e7, c.lon_e7);
            dtt_core::speedcams::cell_key(r, col)
        });
        Index::new(v)
    }

    /// A straight drive north from 2 km south of (LAT, LON) to 1 km past it.
    struct Drive {
        lat: f64,
        lon: f64,
        course: f64,
        t: f64,
    }

    impl Drive {
        fn south_of(d: f64) -> Drive {
            let (lat, lon) = travel(LAT, LON, 180.0, d);
            Drive {
                lat,
                lon,
                course: 0.0,
                t: 0.0,
            }
        }

        /// Advances `dt` at `v` and returns the fix (with optional position noise).
        fn step(&mut self, v: f64, dt: f64, noise: (f64, f64)) -> Fix {
            let (lat, lon) = travel(self.lat, self.lon, self.course, v * dt);
            self.lat = lat;
            self.lon = lon;
            self.t += dt;
            let (nlat, nlon) = travel(lat, lon, 90.0, noise.0);
            let (nlat, nlon) = travel(nlat, nlon, 0.0, noise.1);
            Fix {
                t: self.t,
                valid: true,
                lat: nlat,
                lon: nlon,
                speed_mps: v,
                course_deg: Some(norm360(self.course + noise.0 * 0.5)),
            }
        }
    }

    /// Runs a drive; returns (distance to the camera when said, what was said).
    fn run(
        idx: &Index,
        drive: &mut Drive,
        v: f64,
        seconds: f64,
        dt: f64,
        noise: impl Fn(usize) -> (f64, f64),
    ) -> Vec<(f64, Callout)> {
        let mut e = Engine::new();
        let mut said = Vec::new();
        let steps = (seconds / dt) as usize;
        for i in 0..steps {
            let f = drive.step(v, dt, noise(i));
            let u = e.update(idx, &f, |_| true, 0.0);
            if let Some(a) = u.announce {
                let c = idx.cameras[a.cam as usize];
                let d = dist_bearing(drive.lat, drive.lon, c.lat(), c.lon()).0;
                said.push((d, a.callout));
            }
        }
        said
    }

    fn callouts(s: &[(f64, Callout)]) -> Vec<Callout> {
        s.iter().map(|x| x.1).collect()
    }

    #[test]
    fn warn_distance_formula() {
        // 100 km/h, limit 60: 1.5 s + (27.8² − 16.7²)/2.4 = 41.7 + 205.8 = 247 m; 10 s = 278 m.
        let d = warn_distance_m(100.0 / 3.6, Some(60));
        assert!((d - 277.8).abs() < 0.1, "{d}");
        // 120 km/h, limit 40: 50 + (33.3² − 11.1²)/2.4 = 50 + 411.5 = 461.5.
        let d = warn_distance_m(120.0 / 3.6, Some(40));
        assert!((d - 461.4).abs() < 0.5, "{d}");
        // No limit: 60 km/h target.
        assert_eq!(warn_distance_m(30.0, None), warn_distance_m(30.0, Some(60)));
        // Already at the limit: 10 s of travel.
        assert!((warn_distance_m(50.0 / 3.6, Some(60)) - 138.9).abs() < 0.1);
        assert_eq!(spoken_distance(468.0), Some(450));
        assert_eq!(spoken_distance(426.0), Some(450));
        assert_eq!(spoken_distance(249.0), Some(250));
        assert_eq!(spoken_distance(224.0), None);
        assert_eq!(spoken_distance(1800.0), Some(1000));
    }

    #[test]
    fn straight_approach_says_everything_once() {
        let idx = index(vec![cam_at(LAT, LON, Some(0.0), false, Some(40))]);
        let mut d = Drive::south_of(2000.0);
        let s = run(&idx, &mut d, 120.0 / 3.6, 90.0, 0.5, |_| (0.0, 0.0));
        assert_eq!(
            callouts(&s),
            vec![
                Callout::Early { distance_m: 450 },
                Callout::At(200),
                Callout::At(100),
                Callout::At(10)
            ],
            "{s:?}"
        );
        // Early ~ the formula's 461 m minus the lead; callouts said just before their marks.
        assert!((420.0..=480.0).contains(&s[0].0), "{s:?}");
        for (d, c) in &s[1..] {
            let Callout::At(m) = c else { unreachable!() };
            let m = *m as f64;
            assert!(*d <= m + 30.0 && *d >= m - 5.0, "{c:?} at {d}");
        }
    }

    #[test]
    fn a_long_sentence_comes_earlier_and_never_into_the_200_m_mark() {
        // 120 km/h, limit 40: due at ~450 m. 4.5 s of speech ends at 450 − 150 = 300 m: said
        // there. 8 s (+ 1 s margin) needs 200 + 33.3 × 9 = 500 m: said at 500 instead, and
        // ends at 500 − 267 > 200 m. 30 s would need over 1 km: only the callouts.
        let idx = index(vec![cam_at(LAT, LON, Some(0.0), false, Some(40))]);
        for (len, first) in [
            (8.0, Some(Callout::Early { distance_m: 500 })),
            (30.0, None),
        ] {
            let mut e = Engine::new();
            e.set_speech_len(Some(SpeechLen(std::sync::Arc::new(move |_| len))));
            e.reset();
            let mut d = Drive::south_of(2000.0);
            let mut said = vec![];
            for _ in 0..180 {
                let f = d.step(120.0 / 3.6, 0.5, (0.0, 0.0));
                if let Some(a) = e.update(&idx, &f, |_| true, 0.0).announce {
                    let c = idx.cameras[a.cam as usize];
                    said.push((a.callout, dist_bearing(f.lat, f.lon, c.lat(), c.lon()).0));
                }
            }
            let calls: Vec<Callout> = said.iter().map(|s| s.0).collect();
            let mut want: Vec<Callout> = first.into_iter().collect();
            want.extend([Callout::At(200), Callout::At(100), Callout::At(10)]);
            assert_eq!(calls, want, "{len}: {said:?}");
            if first.is_some() {
                // Ends before the 200 m mark with the margin.
                assert!(said[0].1 - 120.0 / 3.6 * len >= 200.0, "{said:?}");
            }
        }
    }

    /// The common highway case: 100 km/h towards a 60 km/h camera with the shipped English
    /// pack's sentence length (about 4.1 s). The warning distance (278 m) is too close to the
    /// 200 m mark for the sentence, so the warning comes earlier instead of not at all.
    #[test]
    fn highway_speed_gets_its_early_warning() {
        let idx = index(vec![cam_at(LAT, LON, Some(0.0), false, Some(60))]);
        let mut e = Engine::new();
        e.set_speech_len(Some(SpeechLen(std::sync::Arc::new(|_| 4.1))));
        e.reset();
        let mut d = Drive::south_of(2000.0);
        let mut said = vec![];
        for _ in 0..160 {
            let f = d.step(100.0 / 3.6, 0.5, (0.0, 0.0));
            if let Some(a) = e.update(&idx, &f, |_| true, 0.0).announce {
                said.push(a.callout);
            }
        }
        assert_eq!(
            said,
            [
                Callout::Early { distance_m: 350 },
                Callout::At(200),
                Callout::At(100),
                Callout::At(10)
            ]
        );
    }

    #[test]
    fn fast_fix_rates_behave_like_slow_ones() {
        // 10 Hz and 25 Hz (the mux's high-rate profile): the closing test still has a base
        // sample 0.9 s back.
        let idx = index(vec![cam_at(LAT, LON, Some(0.0), false, Some(40))]);
        for dt in [0.1, 0.04] {
            let mut d = Drive::south_of(2000.0);
            let s = run(&idx, &mut d, 120.0 / 3.6, 90.0, dt, |_| (0.0, 0.0));
            assert_eq!(
                callouts(&s),
                vec![
                    Callout::Early { distance_m: 450 },
                    Callout::At(200),
                    Callout::At(100),
                    Callout::At(10)
                ],
                "{dt}: {s:?}"
            );
        }
    }

    #[test]
    fn slow_approach_has_no_early_warning_and_crawling_is_silent() {
        let idx = index(vec![cam_at(LAT, LON, None, true, Some(60))]);
        let mut d = Drive::south_of(1500.0);
        let s = run(&idx, &mut d, 50.0 / 3.6, 140.0, 1.0, |_| (0.0, 0.0));
        assert_eq!(
            callouts(&s),
            vec![Callout::At(200), Callout::At(100), Callout::At(10)],
            "{s:?}"
        );
        let mut d = Drive::south_of(1000.0);
        let s = run(&idx, &mut d, 8.0 / 3.6, 600.0, 1.0, |_| (0.0, 0.0));
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn camera_facing_the_other_way_is_silent() {
        let idx = index(vec![cam_at(LAT, LON, Some(180.0), false, None)]);
        let mut d = Drive::south_of(2000.0);
        let s = run(&idx, &mut d, 25.0, 100.0, 0.5, |_| (0.0, 0.0));
        assert!(s.is_empty(), "{s:?}");
        // The same camera bidirectional is announced (90 km/h, no limit: the warning point,
        // 250 m, is too close to the 200 m callout for a 4.5 s sentence, so it comes at
        // 200 + 25 × 5.5 = 337 m: "in 350 metres").
        let idx = index(vec![cam_at(LAT, LON, Some(180.0), true, None)]);
        let mut d = Drive::south_of(2000.0);
        let s = run(&idx, &mut d, 25.0, 100.0, 0.5, |_| (0.0, 0.0));
        assert_eq!(
            callouts(&s),
            vec![
                Callout::Early { distance_m: 350 },
                Callout::At(200),
                Callout::At(100),
                Callout::At(10)
            ],
            "{s:?}"
        );
    }

    #[test]
    fn parallel_road_is_not_announced_near() {
        // A camera on a road 80 m to the east, no bearing.
        let (lat, lon) = travel(LAT, LON, 90.0, 80.0);
        let idx = index(vec![cam_at(lat, lon, None, true, None)]);
        let mut d = Drive::south_of(2000.0);
        let s = run(&idx, &mut d, 25.0, 100.0, 0.5, |_| (0.0, 0.0));
        assert!(
            !s.iter().any(|x| matches!(x.1, Callout::At(_))),
            "no 200/100/10 for a road 80 m off: {s:?}"
        );
        // 150 m off: nothing at all.
        let (lat, lon) = travel(LAT, LON, 90.0, 150.0);
        let idx = index(vec![cam_at(lat, lon, None, true, None)]);
        let mut d = Drive::south_of(2000.0);
        let s = run(&idx, &mut d, 25.0, 100.0, 0.5, |_| (0.0, 0.0));
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn roadside_camera_and_gps_jitter() {
        // 12 m to the side of the road; ±4 m of position noise, a few degrees of course noise.
        let (lat, lon) = travel(LAT, LON, 90.0, 12.0);
        let idx = index(vec![cam_at(lat, lon, None, true, Some(80))]);
        let mut d = Drive::south_of(2000.0);
        let noise = |i: usize| {
            let a = ((i * 7919) % 17) as f64 / 17.0 - 0.5;
            let b = ((i * 104_729) % 13) as f64 / 13.0 - 0.5;
            (a * 8.0, b * 8.0)
        };
        let s = run(&idx, &mut d, 25.0, 100.0, 0.5, noise);
        let c = callouts(&s);
        assert!(
            c.contains(&Callout::At(200)) && c.contains(&Callout::At(100)),
            "{s:?}"
        );
        // Each at most once.
        for k in [Callout::At(200), Callout::At(100), Callout::At(10)] {
            assert!(c.iter().filter(|x| **x == k).count() <= 1, "{s:?}");
        }
        assert!(
            c.iter()
                .filter(|x| matches!(x, Callout::Early { .. }))
                .count()
                <= 1
        );
    }

    #[test]
    fn void_fix_and_no_fix_are_silent() {
        let idx = index(vec![cam_at(LAT, LON, None, true, None)]);
        let mut e = Engine::new();
        let mut d = Drive::south_of(300.0);
        for _ in 0..40 {
            let mut f = d.step(25.0, 0.5, (0.0, 0.0));
            f.valid = false;
            let u = e.update(&idx, &f, |_| true, 0.0);
            assert_eq!(u, Update::default());
        }
        // A long gap forgets the state.
        let mut d = Drive::south_of(800.0);
        for _ in 0..10 {
            e.update(&idx, &d.step(25.0, 0.5, (0.0, 0.0)), |_| true, 0.0);
        }
        assert!(e.tracked() > 0);
        d.t += 20.0;
        let f = Fix {
            valid: false,
            ..d.step(25.0, 0.5, (0.0, 0.0))
        };
        e.update(&idx, &f, |_| true, 0.0);
        assert_eq!(e.tracked(), 0);
    }

    #[test]
    fn passing_resets_and_a_u_turn_rearms() {
        let idx = index(vec![cam_at(LAT, LON, None, true, None)]);
        let mut e = Engine::new();
        let mut d = Drive::south_of(700.0);
        let mut said = Vec::new();
        let mut passed = 0;
        // North past the camera to 150 m beyond it, U-turn, back south past it again.
        for i in 0..200 {
            if i == 68 {
                d.course = 180.0;
            }
            let u = e.update(&idx, &d.step(25.0, 0.5, (0.0, 0.0)), |_| true, 0.0);
            passed += u.passed.len();
            if let Some(a) = u.announce {
                said.push(a.callout);
            }
        }
        assert_eq!(passed, 2, "{said:?}");
        let fixed = said.iter().filter(|c| matches!(c, Callout::At(_))).count();
        // First pass: 200, 100, 10. After the U-turn 150 m past it: 100 and 10.
        assert_eq!(fixed, 5, "{said:?}");
    }

    #[test]
    fn stopped_at_a_light_near_the_camera_does_not_repeat() {
        let idx = index(vec![cam_at(LAT, LON, None, true, None)]);
        let mut e = Engine::new();
        let mut d = Drive::south_of(600.0);
        let mut said = Vec::new();
        for i in 0..400 {
            // Drive to 80 m before the camera, stand for 100 s (with jitter), drive on.
            let v = if (36..236).contains(&i) { 0.0 } else { 14.0 };
            let noise = if v == 0.0 {
                (((i % 5) as f64 - 2.0) * 2.0, ((i % 3) as f64 - 1.0) * 2.0)
            } else {
                (0.0, 0.0)
            };
            let mut f = d.step(v, 0.5, noise);
            if v == 0.0 {
                f.course_deg = Some(((i * 37) % 360) as f64);
            }
            if let Some(a) = e.update(&idx, &f, |_| true, 0.0).announce {
                said.push(a.callout);
            }
        }
        assert_eq!(
            said,
            vec![Callout::At(200), Callout::At(100), Callout::At(10)],
            "{said:?}"
        );
    }

    #[test]
    fn nearest_only_and_duplicates_merge() {
        // Two records of one camera 15 m apart, and a second camera 500 m further.
        let (lat2, lon2) = travel(LAT, LON, 0.0, 15.0);
        let (lat3, lon3) = travel(LAT, LON, 0.0, 500.0);
        let idx = index(vec![
            cam_at(LAT, LON, None, true, None),
            cam_at(lat2, lon2, None, true, None),
            cam_at(lat3, lon3, None, true, None),
        ]);
        let mut d = Drive::south_of(1500.0);
        let s = run(&idx, &mut d, 25.0, 100.0, 0.5, |_| (0.0, 0.0));
        let fixed: Vec<_> = callouts(&s)
            .into_iter()
            .filter(|c| matches!(c, Callout::At(_)))
            .collect();
        assert_eq!(fixed.len(), 6, "two cameras, three callouts each: {s:?}");
    }

    #[test]
    fn busy_speaker_skips_a_late_ten_metre_callout() {
        let idx = index(vec![cam_at(LAT, LON, None, true, None)]);
        let mut e = Engine::new();
        let mut d = Drive::south_of(400.0);
        let mut said = Vec::new();
        for _ in 0..40 {
            let f = d.step(25.0, 0.5, (0.0, 0.0));
            let dist = dist_bearing(f.lat, f.lon, LAT, LON).0;
            let busy = if dist < 40.0 { 2.0 } else { 0.0 };
            if let Some(a) = e.update(&idx, &f, |_| true, busy).announce {
                said.push(a.callout);
            }
        }
        assert_eq!(
            said,
            vec![
                Callout::Early { distance_m: 350 },
                Callout::At(200),
                Callout::At(100)
            ],
            "{said:?}"
        );
    }

    #[test]
    fn type_filter() {
        let idx = index(vec![cam_at(LAT, LON, None, true, None)]);
        let mut e = Engine::new();
        let mut d = Drive::south_of(1500.0);
        for _ in 0..200 {
            let u = e.update(&idx, &d.step(25.0, 0.5, (0.0, 0.0)), |_| false, 0.0);
            assert!(u.announce.is_none() && u.target.is_none());
        }
    }

    #[test]
    fn course_from_the_track_when_the_receiver_gives_none() {
        let idx = index(vec![cam_at(LAT, LON, None, true, None)]);
        let mut e = Engine::new();
        let mut d = Drive::south_of(1500.0);
        let mut n = 0;
        for _ in 0..200 {
            let mut f = d.step(25.0, 0.5, (0.0, 0.0));
            f.course_deg = None;
            if e.update(&idx, &f, |_| true, 0.0).announce.is_some() {
                n += 1;
            }
        }
        // Early warning and the three callouts.
        assert_eq!(n, 4);
    }

    #[test]
    fn two_hundred_thousand_cameras_track_few() {
        let mut v = Vec::new();
        for i in 0..200_000u32 {
            v.push(cam_at(
                8.0 + (i % 1000) as f64 * 0.029,
                68.0 + (i / 1000) as f64 * 0.145,
                None,
                true,
                None,
            ));
        }
        let idx = index(v);
        let mut e = Engine::new();
        let mut d = Drive {
            lat: 20.0,
            lon: 78.0,
            course: 0.0,
            t: 0.0,
        };
        for _ in 0..2000 {
            e.update(&idx, &d.step(30.0, 0.5, (0.0, 0.0)), |_| true, 0.0);
        }
        assert!(e.tracked() < 50, "{}", e.tracked());
    }
}
