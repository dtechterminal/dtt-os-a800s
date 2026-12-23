//! A drive along a route, fix by fix: where the car is, what comes next, what to say, and a
//! new route when the driver leaves the old one. Pure: the caller brings the pack, the GPS
//! fixes and the speaker.
//!
//! Also the route as the phone sends it and the camera keeps it ([`encode`], [`decode`]).

use crate::crc::crc32;
use crate::follow::{Follow, Phase, Speaker, Where, next_step};
use crate::format::Error;
use crate::geo::Pt;
use crate::guide::{self, Plan, Turn};
use crate::matcher;
use crate::reader::{Pack, Source};
use crate::route::{self, Fail, OnEdge, Opts, Route};

/// Edges a search for the way back may settle: about 0.1 s of the camera's CPU.
pub const REJOIN_SETTLED: usize = 4000;
/// Edges a whole new route may settle on the camera: about 1 s of CPU and 3 MiB.
pub const REROUTE_SETTLED: usize = 50_000;
/// How hard the camera's own search leans towards the goal ([`Opts::weight`]).
pub const REROUTE_WEIGHT: f64 = 2.0;
/// Fixes between two attempts to find a way back.
pub const RETRY_FIXES: u32 = 5;

/// The distances there are clips for (`nav_in_<metres>`).
pub const IN_M: [u32; 18] = [
    50, 100, 150, 200, 250, 300, 400, 500, 600, 700, 800, 900, 1000, 1500, 2000, 3000, 5000, 10000,
];

/// The clip that names a manoeuvre; `None` for the start.
pub fn manoeuvre_clip(t: Turn) -> Option<String> {
    Some(
        match t {
            Turn::Depart => return None,
            Turn::SlightLeft => "nav_slight_left",
            Turn::Left => "nav_left",
            Turn::SharpLeft => "nav_sharp_left",
            Turn::SlightRight => "nav_slight_right",
            Turn::Right => "nav_right",
            Turn::SharpRight => "nav_sharp_right",
            Turn::UTurn => "nav_uturn",
            Turn::KeepLeft => "nav_keep_left",
            Turn::KeepRight => "nav_keep_right",
            Turn::Roundabout(n @ 1..=8) => return Some(format!("nav_roundabout_{n}")),
            Turn::Roundabout(_) => "nav_roundabout",
            Turn::Arrive => "nav_arriving",
        }
        .to_string(),
    )
}

/// The clip for the distance nearest to `dist_m`.
pub fn distance_clip(dist_m: f64) -> String {
    let d = IN_M
        .iter()
        .min_by(|a, b| {
            (f64::from(**a) - dist_m)
                .abs()
                .total_cmp(&(f64::from(**b) - dist_m).abs())
        })
        .unwrap();
    format!("nav_in_{d}")
}

/// The clips for a prompt, in the order they are said (voice/README.md "Joining"). `then` is
/// the manoeuvre that follows so closely that it is said in the same breath.
pub fn clips(turn: Turn, phase: Phase, dist_m: f64, then: Option<Turn>) -> Vec<String> {
    let mut out = Vec::new();
    match (turn, phase) {
        (Turn::Depart, _) => {}
        (Turn::Arrive, Phase::Now) => out.push("nav_arrive".to_string()),
        (t, Phase::Far) => {
            out.push(distance_clip(dist_m));
            out.extend(manoeuvre_clip(t));
        }
        (t, Phase::Now) => {
            out.extend(manoeuvre_clip(t));
            if let Some(n) = then.filter(|n| *n != Turn::Arrive).and_then(manoeuvre_clip) {
                out.push("nav_then".to_string());
                out.push(n);
            }
        }
    }
    out
}

/// A manoeuvre's name in the status section and the API.
pub fn turn_name(t: Turn) -> &'static str {
    match t {
        Turn::Depart => "depart",
        Turn::SlightLeft => "slight_left",
        Turn::Left => "left",
        Turn::SharpLeft => "sharp_left",
        Turn::SlightRight => "slight_right",
        Turn::Right => "right",
        Turn::SharpRight => "sharp_right",
        Turn::UTurn => "uturn",
        Turn::KeepLeft => "keep_left",
        Turn::KeepRight => "keep_right",
        Turn::Roundabout(_) => "roundabout",
        Turn::Arrive => "arrive",
    }
}

/// Where a drive stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// On the route.
    On,
    /// Off the route, looking for a way back.
    Off,
    /// At the goal.
    Arrived,
}

/// What comes next.
#[derive(Clone, Debug, PartialEq)]
pub struct Next {
    /// The manoeuvre.
    pub turn: Turn,
    /// Distance to it, metres.
    pub dist_m: f64,
    /// The stored name of the road it leads into.
    pub name: String,
}

/// The answer to a fix.
#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    /// Where the drive stands.
    pub state: State,
    /// The next manoeuvre, while on the route.
    pub next: Option<Next>,
    /// Distance left, metres.
    pub left_m: f64,
    /// Time left, seconds.
    pub left_s: u32,
    /// Clips to say now, in order; empty most of the time.
    pub say: Vec<String>,
    /// The car on the route's line and the route's direction there.
    pub on: Option<(Pt, f64)>,
    /// The route changed with this fix (draw the new line).
    pub rerouted: bool,
}

/// A drive.
pub struct Navigator {
    route: Route,
    plan: Plan,
    follow: Follow,
    speaker: Speaker,
    state: State,
    off_fixes: u32,
    last_edge: Option<u32>,
    /// How many times the route was replaced.
    pub reroutes: u32,
    opts: Opts,
}

impl Navigator {
    /// Starts a drive along `route`. Fails if the route does not fit the pack.
    pub fn start<S: Source>(
        pack: &mut Pack<S>,
        route: Route,
        opts: Opts,
    ) -> Result<Navigator, String> {
        route::check(pack, &route, &opts)?;
        let plan = guide::plan(pack, &route, &opts).map_err(|e| e.to_string())?;
        Ok(Navigator {
            route,
            plan,
            follow: Follow::new(),
            speaker: Speaker::new(),
            state: State::On,
            off_fixes: 0,
            last_edge: None,
            reroutes: 0,
            opts,
        })
    }

    /// The route being driven.
    pub fn route(&self) -> &Route {
        &self.route
    }

    /// Its line and manoeuvres.
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// The route edge the car was on at the last fix that was on the route.
    pub fn edge(&self) -> u32 {
        let i = self.follow.edge_index(&self.plan);
        self.route.edges[i.min(self.route.edges.len() - 1)]
    }

    fn tick(&self, state: State, at_m: f64) -> Tick {
        let left_m = (self.plan.length_m - at_m).max(0.0);
        let share = if self.plan.length_m > 0.0 {
            left_m / self.plan.length_m
        } else {
            0.0
        };
        Tick {
            state,
            next: None,
            left_m,
            left_s: (f64::from(self.plan.ms) * share / 1000.0).round() as u32,
            say: Vec::new(),
            on: None,
            rerouted: false,
        }
    }

    /// A new route from where the car is: back onto the old one if that is near, else a
    /// whole new one within what the camera can afford.
    fn reroute<S: Source>(
        &mut self,
        pack: &mut Pack<S>,
        p: Pt,
        course: Option<f64>,
    ) -> Result<bool, Error> {
        let Some(hit) = matcher::locate(pack, p, course, self.last_edge)? else {
            return Ok(false);
        };
        self.last_edge = Some(hit.edge);
        let from = self.follow.edge_index(&self.plan);
        let near = Opts {
            max_settled: REJOIN_SETTLED,
            ..self.opts
        };
        let found = match route::rejoin(pack, hit.on(), &self.route, from, &near) {
            Ok((r, _)) => Some(r),
            Err(Fail::Pack(e)) => return Err(e),
            Err(_) => {
                let far = Opts {
                    max_settled: REROUTE_SETTLED,
                    weight: REROUTE_WEIGHT,
                    ..self.opts
                };
                let goal = OnEdge {
                    edge: *self.route.edges.last().unwrap(),
                    frac: self.route.end_frac,
                };
                match route::route(pack, &[hit.on()], &[goal], &far) {
                    Ok((r, _)) => Some(r),
                    Err(Fail::Pack(e)) => return Err(e),
                    Err(_) => None,
                }
            }
        };
        let Some(r) = found else {
            return Ok(false);
        };
        self.plan = guide::plan(pack, &r, &self.opts)?;
        self.route = r;
        self.follow = Follow::new();
        self.speaker = Speaker::new();
        self.reroutes += 1;
        Ok(true)
    }

    /// Takes a GPS fix. `course` is the direction of travel when the car moves.
    pub fn fix<S: Source>(
        &mut self,
        pack: &mut Pack<S>,
        p: Pt,
        course: Option<f64>,
        speed_mps: f64,
    ) -> Result<Tick, Error> {
        if self.state == State::Arrived {
            return Ok(self.tick(State::Arrived, self.plan.length_m));
        }
        let mut rerouted = false;
        let mut w = self.follow.update(&self.plan, p, course, speed_mps);
        if w == Where::Off {
            // The first time, and then every few fixes: a search costs CPU.
            if self.off_fixes.is_multiple_of(RETRY_FIXES) && self.reroute(pack, p, course)? {
                rerouted = true;
                w = self.follow.update(&self.plan, p, course, speed_mps);
            }
            self.off_fixes += 1;
        }
        let mut t = match w {
            Where::Arrived => {
                self.state = State::Arrived;
                let mut t = self.tick(State::Arrived, self.plan.length_m);
                t.say = clips(Turn::Arrive, Phase::Now, 0.0, None);
                t
            }
            Where::On { at_m, pt, bearing } => {
                self.state = State::On;
                self.off_fixes = 0;
                let mut t = self.tick(State::On, at_m);
                t.on = Some((pt, bearing));
                if let Some((i, s, dist)) = next_step(&self.plan, at_m) {
                    t.next = Some(Next {
                        turn: s.turn,
                        dist_m: dist,
                        name: s.name.clone(),
                    });
                    if let Some(pr) = self.speaker.update(&self.plan, at_m, speed_mps) {
                        let then = self
                            .plan
                            .steps
                            .get(i + 1)
                            .filter(|n| n.at_m - s.at_m < 150.0)
                            .map(|n| n.turn);
                        t.say = clips(s.turn, pr.phase, pr.dist_m, then);
                    }
                }
                t
            }
            Where::Unsure | Where::Off => {
                if w == Where::Off {
                    self.state = State::Off;
                }
                self.tick(self.state, self.follow.at_m())
            }
        };
        if rerouted {
            t.rerouted = true;
            t.say.insert(0, "nav_rerouted".to_string());
            // "Route recalculated" stands alone; the next prompt comes with the next fix.
            t.say.truncate(1);
        }
        Ok(t)
    }
}

const MAGIC: &[u8; 8] = b"DTTRTE01";
/// The longest route the camera takes, in edges (about 1,000 km of country roads; 200 KiB).
pub const MAX_EDGES: usize = 50_000;

/// A route as bytes: what the phone sends (`PUT /api/v1/nav/route`) and the camera keeps.
/// It names the pack by id, so a route is never driven on another map.
pub fn encode(pack_id: &[u8; 16], r: &Route) -> Vec<u8> {
    let mut b = Vec::with_capacity(44 + r.edges.len() * 4);
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(pack_id);
    b.extend_from_slice(&(r.start_frac as f32).to_le_bytes());
    b.extend_from_slice(&(r.end_frac as f32).to_le_bytes());
    b.extend_from_slice(&r.ms.to_le_bytes());
    b.extend_from_slice(&(r.edges.len() as u32).to_le_bytes());
    for e in &r.edges {
        b.extend_from_slice(&e.to_le_bytes());
    }
    let c = crc32(&b);
    b.extend_from_slice(&c.to_le_bytes());
    b
}

/// Reads [`encode`]'s bytes: the pack's id and the route. `None` for anything else.
pub fn decode(b: &[u8]) -> Option<([u8; 16], Route)> {
    if b.len() < 44 || &b[..8] != MAGIC {
        return None;
    }
    let (body, crc) = b.split_at(b.len() - 4);
    if crc32(body) != u32::from_le_bytes(crc.try_into().ok()?) {
        return None;
    }
    let u = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
    let n = u(36) as usize;
    if n == 0 || n > MAX_EDGES || body.len() != 40 + n * 4 {
        return None;
    }
    let (sf, ef) = (
        f32::from_le_bytes(body[24..28].try_into().unwrap()),
        f32::from_le_bytes(body[28..32].try_into().unwrap()),
    );
    if !(0.0..=1.0).contains(&sf) || !(0.0..=1.0).contains(&ef) {
        return None;
    }
    Some((
        body[8..24].try_into().ok()?,
        Route {
            edges: (0..n).map(|i| u(40 + i * 4)).collect(),
            start_frac: f64::from(sf),
            end_frac: f64::from(ef),
            ms: u(32),
        },
    ))
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The `nav` status section for a tick (docs/NAVIGATION.md "The `nav` section"): what the
/// screen shows. `route` numbers the route; give a new number whenever [`Tick::rerouted`].
/// `road` is the stored name, local script first ([`crate::format::Name`]).
pub fn section_json(t: &Tick, route: u64) -> String {
    let state = match t.state {
        State::On => "on",
        State::Off => "off",
        State::Arrived => "arrived",
    };
    let mut s = format!("{{\"state\":\"{state}\",\"route\":{route}");
    if let Some(n) = &t.next {
        let exit = match n.turn {
            Turn::Roundabout(e) => e,
            _ => 0,
        };
        s.push_str(&format!(
            ",\"turn\":\"{}\",\"exit\":{exit},\"dist_m\":{:.0},\"road\":",
            turn_name(n.turn),
            n.dist_m
        ));
        json_str(&n.name, &mut s);
    }
    s.push_str(&format!(
        ",\"left_m\":{:.0},\"left_s\":{}}}",
        t.left_m, t.left_s
    ));
    s
}
