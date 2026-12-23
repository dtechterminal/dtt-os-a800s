//! From a route to what the driver is told: the line to draw and the list of manoeuvres.

use crate::format::{Error, eflag};
use crate::geo::{self, Pt};
use crate::reader::{Pack, Source};
use crate::route::{self, Opts, Route, is_twin};

/// A manoeuvre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// The start of the route.
    Depart,
    /// Bear left.
    SlightLeft,
    /// Turn left.
    Left,
    /// Sharp left.
    SharpLeft,
    /// Bear right.
    SlightRight,
    /// Turn right.
    Right,
    /// Sharp right.
    SharpRight,
    /// Turn round.
    UTurn,
    /// Keep left where the road forks.
    KeepLeft,
    /// Keep right where the road forks.
    KeepRight,
    /// Enter the roundabout and take this exit (0: the route ends on the roundabout).
    Roundabout(u8),
    /// The goal.
    Arrive,
}

/// One manoeuvre of a route.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// Distance from the start of the route, metres.
    pub at_m: f64,
    /// What to do.
    pub turn: Turn,
    /// Where.
    pub pt: Pt,
    /// The stored name ([`crate::format::Name`]) of the road taken; may be empty.
    pub name: String,
}

/// A route made ready to follow.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// The route's line.
    pub line: Vec<Pt>,
    /// Distance from the start to each point of `line`, metres.
    pub cum: Vec<f64>,
    /// Distance from the start to the beginning of each route edge.
    pub edge_start: Vec<f64>,
    /// Manoeuvres in order; the first is [`Turn::Depart`], the last [`Turn::Arrive`].
    pub steps: Vec<Step>,
    /// Length, metres.
    pub length_m: f64,
    /// Driving time, milliseconds.
    pub ms: u32,
}

/// How far from a junction a road's direction is taken, metres: far enough to see past the
/// rounding of a corner, near enough to be the direction the driver sees.
const SIGHT_M: f64 = 20.0;

fn along(line: &[Pt], d: f64) -> Pt {
    let mut run = 0.0;
    for w in line.windows(2) {
        let l = geo::dist_m(w[0], w[1]);
        if run + l >= d && l > 0.0 {
            return geo::lerp(w[0], w[1], (d - run) / l);
        }
        run += l;
    }
    *line.last().unwrap_or(&Pt::default())
}

/// Direction in which a line leaves its first point.
pub fn bearing_out(line: &[Pt]) -> f64 {
    geo::bearing_deg(line[0], along(line, SIGHT_M))
}

/// Direction in which a line reaches its last point.
pub fn bearing_in(line: &[Pt]) -> f64 {
    let rev: Vec<Pt> = line.iter().rev().copied().collect();
    geo::bearing_deg(along(&rev, SIGHT_M), rev[0])
}

/// The manoeuvre for a change of direction of `a` degrees (positive right) into the road
/// taken. `others` are the other roads one could take: the angle each leaves at, and whether
/// it is a lesser road than the one taken. `same_road`: the road keeps its name and class.
/// `None`: nothing to say, the road goes on.
pub fn classify(a: f64, others: &[(f64, bool)], same_road: bool) -> Option<Turn> {
    if others.is_empty() {
        return None; // nowhere else to go
    }
    let mag = a.abs();
    let left = a < 0.0;
    if mag < 25.0 {
        // Straight on. Worth a word only at a fork: another road leaves almost as straight,
        // and it is not just a side road off the road being followed.
        let fork = others
            .iter()
            .filter(|o| o.0.abs() < 45.0 && (o.0 - a).abs() < 40.0 && !(same_road && o.1))
            .min_by(|x, y| (x.0 - a).abs().total_cmp(&(y.0 - a).abs()));
        return fork.map(|o| {
            if a < o.0 {
                Turn::KeepLeft
            } else {
                Turn::KeepRight
            }
        });
    }
    if mag < 50.0 {
        // The road bends and nothing goes straighter: still the same road.
        if same_road && !others.iter().any(|o| o.0.abs() < mag + 15.0) {
            return None;
        }
        return Some(if left {
            Turn::SlightLeft
        } else {
            Turn::SlightRight
        });
    }
    if mag < 135.0 {
        return Some(if left { Turn::Left } else { Turn::Right });
    }
    Some(if left {
        Turn::SharpLeft
    } else {
        Turn::SharpRight
    })
}

/// Builds the plan of a route.
pub fn plan<S: Source>(pack: &mut Pack<S>, r: &Route, o: &Opts) -> Result<Plan, Error> {
    let mut p = Plan {
        ms: r.ms,
        ..Plan::default()
    };
    let n = r.edges.len();
    if n == 0 {
        return Ok(p);
    }
    let mut shape = Vec::new();
    let mut next_shape = Vec::new();
    let mut alt_shape = Vec::new();
    let mut succ = Vec::new();
    let mut others = Vec::new();
    let mut rb_step: Option<usize> = None;
    let mut rb_count = 0u8;
    let mut run = 0.0;
    let push = |p: &mut Plan, run: &mut f64, pts: &[Pt]| {
        for q in pts {
            if let Some(last) = p.line.last() {
                if last == q {
                    continue;
                }
                *run += geo::dist_m(*last, *q);
            }
            p.line.push(*q);
            p.cum.push(*run);
        }
    };
    let mut e = pack.edge(r.edges[0])?;
    pack.shape(&e, &mut shape)?;
    for i in 0..n {
        p.edge_start.push(run);
        let from = if i == 0 { r.start_frac } else { 0.0 };
        let to = if i == n - 1 { r.end_frac } else { 1.0 };
        let part = route::cut(&shape, from, to);
        push(&mut p, &mut run, &part);
        if p.line.len() > crate::format::MAX_LINE_POINTS {
            return Err(Error::Corrupt("route line"));
        }
        if i == 0 {
            p.steps.push(Step {
                at_m: 0.0,
                turn: Turn::Depart,
                pt: p.line[0],
                name: pack.name(&e)?,
            });
        }
        if i == n - 1 {
            break;
        }
        let (e_id, f_id) = (r.edges[i], r.edges[i + 1]);
        let f = pack.edge(f_id)?;
        next_shape.clear();
        pack.shape(&f, &mut next_shape)?;
        let at = *p.line.last().unwrap();
        let (e_rb, f_rb) = (e.has(eflag::ROUNDABOUT), f.has(eflag::ROUNDABOUT));
        let mut step = None;
        if e_rb || f_rb || !is_twin(&e, &f) {
            route::successors(pack, e_id, &e, o, &mut succ)?;
        }
        if e_rb {
            let exits = succ.iter().filter(|s| !s.1.has(eflag::ROUNDABOUT)).count();
            if f_rb {
                rb_count = rb_count.saturating_add(exits.min(200) as u8);
            } else {
                rb_count = rb_count.saturating_add(1);
                let name = pack.name(&f)?;
                match rb_step.take() {
                    Some(k) => {
                        p.steps[k].turn = Turn::Roundabout(rb_count);
                        p.steps[k].name = name;
                    }
                    None => step = Some((Turn::Roundabout(rb_count), name)),
                }
                rb_count = 0;
            }
        } else if f_rb {
            rb_step = Some(p.steps.len());
            rb_count = 0;
            step = Some((Turn::Roundabout(0), String::new()));
        } else if is_twin(&e, &f) {
            step = Some((Turn::UTurn, pack.name(&f)?));
        } else if succ.len() > 1 {
            let b_in = bearing_in(&shape);
            let a = geo::angle_diff(b_in, bearing_out(&next_shape));
            others.clear();
            for s in succ.iter().filter(|s| s.0 != f_id) {
                alt_shape.clear();
                pack.shape(&s.1, &mut alt_shape)?;
                let lesser = s.1.class > f.class || (s.1.has(eflag::LINK) && !f.has(eflag::LINK));
                others.push((geo::angle_diff(b_in, bearing_out(&alt_shape)), lesser));
            }
            let same_road =
                e.name == f.name && e.class == f.class && e.has(eflag::LINK) == f.has(eflag::LINK);
            if let Some(t) = classify(a, &others, same_road) {
                step = Some((t, pack.name(&f)?));
            }
        }
        if let Some((turn, name)) = step {
            p.steps.push(Step {
                at_m: run,
                turn,
                pt: at,
                name,
            });
        }
        e = f;
        std::mem::swap(&mut shape, &mut next_shape);
    }
    p.length_m = run;
    p.steps.push(Step {
        at_m: run,
        turn: Turn::Arrive,
        pt: *p.line.last().unwrap(),
        name: String::new(),
    });
    Ok(p)
}
