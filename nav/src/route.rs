//! Routes on the pack's road graph.
//!
//! The search is A* over *edges*: a state is the directed edge just driven, so the cost of a
//! turn and the turn restrictions (which name the edge before and the edge after a junction)
//! apply exactly. Costs are whole milliseconds, so two searches agree to the unit. The
//! heuristic is the straight distance to the goal at a speed no road is driven at, which never
//! overestimates.
//!
//! Memory is one hash-map entry and one heap entry per edge reached; [`Opts::max_settled`]
//! caps it, and a search that hits the cap says so instead of returning a worse route.

use crate::format::{Error, eflag};
use crate::geo::{self, Pt};
use crate::hash::IdMap;
use crate::reader::{Edge, Pack, Source};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// No road is routed faster than this, km/h (the heuristic's speed).
pub const VMAX_KMH: f64 = 130.0;

/// How to search.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opts {
    /// Keep off toll roads where a way round exists.
    pub avoid_tolls: bool,
    /// Give up after this many edges are settled.
    pub max_settled: usize,
    /// Use the distance heuristic (`false`: plain Dijkstra order, for checks).
    pub heuristic: bool,
    /// How hard the search leans towards the goal. 1.0 finds the fastest route. Above it
    /// the search is smaller and the route may be slower, never by more than this factor
    /// (measured: far less, see docs/NAVIGATION.md); for searches on the camera.
    pub weight: f64,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            avoid_tolls: false,
            max_settled: usize::MAX,
            heuristic: true,
            weight: 1.0,
        }
    }
}

/// A point on an edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OnEdge {
    /// The edge.
    pub edge: u32,
    /// How far along it, 0 at its source to 1 at its target.
    pub frac: f64,
}

/// A route: edges in driving order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Route {
    /// Edge numbers; the first is the one the start lies on, the last holds the goal.
    pub edges: Vec<u32>,
    /// Where on the first edge the route starts.
    pub start_frac: f64,
    /// Where on the last edge it ends.
    pub end_frac: f64,
    /// Driving time, milliseconds.
    pub ms: u32,
}

/// Why there is no route.
#[derive(Clone, Debug, PartialEq)]
pub enum Fail {
    /// No way from the start to the goal.
    NoWay,
    /// The search grew past [`Opts::max_settled`].
    TooFar,
    /// The pack could not be read.
    Pack(Error),
}

impl From<Error> for Fail {
    fn from(e: Error) -> Fail {
        Fail::Pack(e)
    }
}

/// What a search cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStats {
    /// Edges settled.
    pub settled: usize,
    /// Edges reached (map entries).
    pub reached: usize,
}

/// Milliseconds to drive an edge.
pub fn edge_ms(e: &Edge) -> u32 {
    (u64::from(e.len_dm) * 360 / u64::from(e.speed_kmh).clamp(1, VMAX_KMH as u64))
        .clamp(1, u64::from(u32::MAX / 4)) as u32
}

/// Milliseconds for a part of an edge.
pub fn part_ms(e: &Edge, frac: f64) -> u32 {
    (f64::from(edge_ms(e)) * frac.clamp(0.0, 1.0)).round() as u32
}

/// Whether `f` is `e` driven back (the other direction of the same piece of road).
pub fn is_twin(e: &Edge, f: &Edge) -> bool {
    f.dst == e.src
        && f.src == e.dst
        && f.shape == e.shape
        && f.len_dm == e.len_dm
        && f.name == e.name
}

/// The cost of going from edge `e` into edge `f` at their junction, on top of driving `f`:
/// the turn, and entering what is only for those who must. `angle` is the change of direction
/// in degrees, positive to the right.
pub fn turn_ms(e: &Edge, f: &Edge, angle: f64, o: &Opts) -> u32 {
    let mut ms = 0;
    let a = angle.abs();
    if a > 150.0 {
        ms += 12_000;
    } else if a > 45.0 {
        // Turning across the junction costs more than a bend; left and right alike (the
        // side of the road differs by country).
        ms += 4_000;
    }
    if f.has(eflag::RESTRICTED) && !e.has(eflag::RESTRICTED) {
        ms += RESTRICTED_MS;
    }
    if f.has(eflag::FERRY) && !e.has(eflag::FERRY) {
        ms += 600_000;
    }
    if o.avoid_tolls && f.has(eflag::TOLL) && !e.has(eflag::TOLL) {
        ms += 1_800_000;
    }
    ms
}

/// Cost of entering a road that is only for those who live or have business there.
pub const RESTRICTED_MS: u32 = 300_000;

/// Extra cost of turning back at a dead end, the only place a U-turn is allowed.
pub const DEAD_END_TURN_MS: u32 = 30_000;

fn heuristic_ms(from: Pt, goal: Pt) -> u32 {
    (geo::dist_m(from, goal) * 0.999 * 3600.0 / VMAX_KMH) as u32
}

/// The edges that may follow `e_id`, each with the cost of the turn into it. Applies turn
/// restrictions and forbids turning back except at a dead end.
pub fn successors<S: Source>(
    pack: &mut Pack<S>,
    e_id: u32,
    e: &Edge,
    o: &Opts,
    out: &mut Vec<(u32, Edge, u32)>,
) -> Result<(), Error> {
    out.clear();
    let (at, range) = pack.node(e.dst)?;
    let from = pack.node(e.src)?.0;
    let mut restr = Vec::new();
    if e.has(eflag::HAS_RESTR) {
        pack.restrictions(e_id, &mut restr)?;
    }
    let only = restr.iter().any(|r| r.1);
    let b_in = geo::bearing_deg(from, at);
    let degree = range.len();
    for f_id in range {
        let f = pack.edge(f_id)?;
        let allowed = if only {
            restr.iter().any(|r| r.1 && r.0 == f_id)
        } else {
            !restr.iter().any(|r| r.0 == f_id)
        };
        if !allowed {
            continue;
        }
        if is_twin(e, &f) {
            if degree == 1 {
                out.push((f_id, f, DEAD_END_TURN_MS));
            }
            continue;
        }
        let to = pack.node(f.dst)?.0;
        let angle = geo::angle_diff(b_in, geo::bearing_deg(at, to));
        out.push((f_id, f, turn_ms(e, &f, angle, o)));
    }
    Ok(())
}

/// The fastest route from any of `starts` to any of `goals`.
///
/// A start is an edge the car is on and the point on it; the route leaves along that edge.
/// A goal is a point on an edge. For a place rather than a moving car, give both directions
/// of the road as starts, and both as goals.
pub fn route<S: Source>(
    pack: &mut Pack<S>,
    starts: &[OnEdge],
    goals: &[OnEdge],
    o: &Opts,
) -> Result<(Route, SearchStats), Fail> {
    let mut stats = SearchStats::default();
    if starts.is_empty() || goals.is_empty() {
        return Err(Fail::NoWay);
    }
    // The heuristic: every route that does not start on a goal edge enters one through its
    // first node, so the straight distance to the nearest of those never overestimates.
    let mut goal_pts = Vec::with_capacity(goals.len());
    // A goal on a restricted road costs its entry fee to every route from outside; the
    // heuristic must know, or the search floods five minutes' drive around the start first.
    let mut fee = RESTRICTED_MS;
    for g in goals {
        let e = pack.edge(g.edge)?;
        goal_pts.push(pack.node(e.src)?.0);
        if !e.has(eflag::RESTRICTED) {
            fee = 0;
        }
    }
    let h = |pack: &mut Pack<S>, e: &Edge| -> Result<u32, Error> {
        if !o.heuristic {
            return Ok(0);
        }
        let at = pack.node(e.dst)?.0;
        let h = goal_pts
            .iter()
            .map(|g| heuristic_ms(at, *g))
            .min()
            .unwrap_or(0);
        let weighted = (f64::from(h) * o.weight.clamp(1.0, 8.0)) as u32;
        Ok(weighted.saturating_add(if e.has(eflag::RESTRICTED) { 0 } else { fee }))
    };
    let goal_of: IdMap<u32, f64> = goals.iter().map(|g| (g.edge, g.frac)).collect();

    // best: edge -> (cost to its end, the edge before it or u32::MAX at a start, its start frac)
    let mut best: IdMap<u32, (u32, u32)> = IdMap::default();
    let mut heap: BinaryHeap<(Reverse<u32>, Reverse<u32>, u32)> = BinaryHeap::new();
    // (total, last edge before the goal edge or MAX when start and goal share an edge, goal, start)
    let mut found: Option<(u32, u32, u32, u32)> = None;
    let mut start_frac: IdMap<u32, f64> = IdMap::default();
    for s in starts {
        let e = pack.edge(s.edge)?;
        // Start and goal on the same edge, goal ahead: drive straight there.
        if let Some(gf) = goal_of.get(&s.edge)
            && *gf >= s.frac
        {
            let t = part_ms(&e, *gf) - part_ms(&e, s.frac).min(part_ms(&e, *gf));
            if found.is_none_or(|f| t < f.0) {
                found = Some((t, u32::MAX, s.edge, s.edge));
            }
        }
        let g = edge_ms(&e) - part_ms(&e, s.frac).min(edge_ms(&e));
        if best.get(&s.edge).is_none_or(|b| g < b.0) {
            best.insert(s.edge, (g, u32::MAX));
            start_frac.insert(s.edge, s.frac);
            heap.push((Reverse(g.saturating_add(h(pack, &e)?)), Reverse(g), s.edge));
        }
    }
    let mut succ = Vec::new();
    while let Some((Reverse(fkey), Reverse(g), e_id)) = heap.pop() {
        if found.is_some_and(|f| fkey >= f.0) {
            break;
        }
        if best.get(&e_id).is_none_or(|b| b.0 != g) {
            continue; // an older, worse entry
        }
        stats.settled += 1;
        if stats.settled > o.max_settled {
            return Err(Fail::TooFar);
        }
        let e = pack.edge(e_id)?;
        successors(pack, e_id, &e, o, &mut succ)?;
        for (f_id, f, turn) in &succ {
            // Sums saturate: a file with absurd lengths must not wrap a cost round to a good one.
            let at_start = g.saturating_add(*turn);
            if let Some(gf) = goal_of.get(f_id) {
                let total = at_start.saturating_add(part_ms(f, *gf));
                if found.is_none_or(|x| total < x.0) {
                    found = Some((total, e_id, *f_id, 0));
                }
            }
            let ng = at_start.saturating_add(edge_ms(f));
            if best.get(f_id).is_none_or(|b| ng < b.0) {
                best.insert(*f_id, (ng, e_id));
                heap.push((Reverse(ng.saturating_add(h(pack, f)?)), Reverse(ng), *f_id));
            }
        }
    }
    stats.reached = best.len();
    let Some((total, before, goal, same)) = found else {
        return Err(Fail::NoWay);
    };
    let mut edges = vec![goal];
    let first;
    if before == u32::MAX {
        first = same;
    } else {
        let mut at = before;
        loop {
            edges.push(at);
            let prev = best[&at].1;
            if prev == u32::MAX {
                break;
            }
            at = prev;
        }
        first = at;
        edges.reverse();
    }
    Ok((
        Route {
            start_frac: start_frac.get(&first).copied().unwrap_or(0.0),
            end_frac: goal_of[&goal],
            edges,
            ms: total,
        },
        stats,
    ))
}

/// A way back onto a route the car has left: the cheapest path from `start` to any later edge
/// of `route` (from index `from_index` on), counting what is left of the route after joining.
/// The search is local: it stops after `o.max_settled` edges, and then [`Fail::TooFar`] means
/// "too far from the route", not "no way". The result is a whole route to the old goal.
pub fn rejoin<S: Source>(
    pack: &mut Pack<S>,
    start: OnEdge,
    old: &Route,
    from_index: usize,
    o: &Opts,
) -> Result<(Route, SearchStats), Fail> {
    let mut stats = SearchStats::default();
    if old.edges.is_empty() || from_index >= old.edges.len() {
        return Err(Fail::NoWay);
    }
    // Cost from the *end* of route edge i to the goal, turns included.
    let n = old.edges.len();
    let mut togo = vec![0u32; n];
    let mut succ = Vec::new();
    let last = pack.edge(old.edges[n - 1])?;
    for i in (from_index..n - 1).rev() {
        let e = pack.edge(old.edges[i])?;
        successors(pack, old.edges[i], &e, o, &mut succ)?;
        let turn = succ
            .iter()
            .find(|s| s.0 == old.edges[i + 1])
            .map_or(0, |s| s.2);
        togo[i] = turn.saturating_add(if i + 1 == n - 1 {
            part_ms(&last, old.end_frac)
        } else {
            edge_ms(&pack.edge(old.edges[i + 1])?).saturating_add(togo[i + 1])
        });
    }
    let on_route: IdMap<u32, usize> = old.edges[from_index..]
        .iter()
        .enumerate()
        .map(|(k, e)| (*e, from_index + k))
        .collect();

    let mut best: IdMap<u32, (u32, u32)> = IdMap::default();
    let mut heap: BinaryHeap<(Reverse<u32>, u32)> = BinaryHeap::new();
    let mut found: Option<(u32, u32, usize)> = None; // total, joining edge, its route index
    let e0 = pack.edge(start.edge)?;
    let g0 = edge_ms(&e0) - part_ms(&e0, start.frac).min(edge_ms(&e0));
    best.insert(start.edge, (g0, u32::MAX));
    heap.push((Reverse(g0), start.edge));
    while let Some((Reverse(g), e_id)) = heap.pop() {
        if found.is_some_and(|f| g >= f.0) {
            break;
        }
        if best.get(&e_id).is_none_or(|b| b.0 != g) {
            continue;
        }
        stats.settled += 1;
        if let Some(&i) = on_route.get(&e_id) {
            // The end of a route edge: the rest is known. (The goal edge itself ends early.)
            let total = if i == n - 1 {
                let e = pack.edge(e_id)?;
                if e_id == start.edge && best[&e_id].1 == u32::MAX {
                    // The car is on the goal's own edge. Past the goal there is no way back
                    // from here that this search finds (it would have to come round to the
                    // edge it started on): the caller routes afresh.
                    if start.frac > old.end_frac {
                        return Err(Fail::NoWay);
                    }
                    part_ms(&e, old.end_frac) - part_ms(&e, start.frac)
                } else {
                    g.saturating_sub(edge_ms(&e))
                        .saturating_add(part_ms(&e, old.end_frac))
                }
            } else {
                g.saturating_add(togo[i])
            };
            if found.is_none_or(|f| total < f.0) {
                found = Some((total, e_id, i));
            }
            // Past this point the old route is at least as good as anything through here.
            continue;
        }
        if stats.settled > o.max_settled {
            break;
        }
        let e = pack.edge(e_id)?;
        successors(pack, e_id, &e, o, &mut succ)?;
        for (f_id, f, turn) in &succ {
            let ng = g.saturating_add(*turn).saturating_add(edge_ms(f));
            if best.get(f_id).is_none_or(|b| ng < b.0) {
                best.insert(*f_id, (ng, e_id));
                heap.push((Reverse(ng), *f_id));
            }
        }
    }
    stats.reached = best.len();
    let Some((total, join, i)) = found else {
        return Err(if stats.settled > o.max_settled {
            Fail::TooFar
        } else {
            Fail::NoWay
        });
    };
    let mut edges = vec![join];
    let mut at = join;
    while best[&at].1 != u32::MAX {
        at = best[&at].1;
        edges.push(at);
    }
    edges.reverse();
    edges.extend_from_slice(&old.edges[i + 1..]);
    Ok((
        Route {
            edges,
            start_frac: start.frac,
            end_frac: old.end_frac,
            ms: total,
        },
        stats,
    ))
}

/// The driving time of a route as its edges and turns add up: what [`route`] must report.
/// `Err` names the first thing that makes the route impossible.
pub fn check<S: Source>(pack: &mut Pack<S>, r: &Route, o: &Opts) -> Result<u32, String> {
    let pe = |e: Error| e.to_string();
    if r.edges.is_empty() {
        return Err("empty".into());
    }
    let first = pack.edge(r.edges[0]).map_err(pe)?;
    if r.edges.len() == 1 {
        if r.end_frac < r.start_frac {
            return Err("ends before it starts on its only edge".into());
        }
        return Ok(part_ms(&first, r.end_frac) - part_ms(&first, r.start_frac));
    }
    let mut ms = edge_ms(&first) - part_ms(&first, r.start_frac);
    let mut succ = Vec::new();
    for i in 0..r.edges.len() - 1 {
        let (a, b) = (r.edges[i], r.edges[i + 1]);
        let e = pack.edge(a).map_err(pe)?;
        let f = pack.edge(b).map_err(pe)?;
        if e.dst != f.src {
            return Err(format!("edge {a} does not lead to edge {b}"));
        }
        successors(pack, a, &e, o, &mut succ).map_err(pe)?;
        let Some(s) = succ.iter().find(|s| s.0 == b) else {
            return Err(format!("the turn from edge {a} into {b} is not allowed"));
        };
        ms = ms
            .saturating_add(s.2)
            .saturating_add(if i + 1 == r.edges.len() - 1 {
                part_ms(&f, r.end_frac)
            } else {
                edge_ms(&f)
            });
    }
    Ok(ms)
}

/// The line of a route, start to goal, and its length in metres.
pub fn line<S: Source>(pack: &mut Pack<S>, r: &Route) -> Result<(Vec<Pt>, f64), Error> {
    let mut pts: Vec<Pt> = Vec::new();
    let mut shape = Vec::new();
    for (i, e_id) in r.edges.iter().enumerate() {
        let e = pack.edge(*e_id)?;
        shape.clear();
        pack.shape(&e, &mut shape)?;
        let from = if i == 0 { r.start_frac } else { 0.0 };
        let to = if i == r.edges.len() - 1 {
            r.end_frac
        } else {
            1.0
        };
        let part = cut(&shape, from, to);
        let skip = usize::from(pts.last() == part.first());
        pts.extend_from_slice(&part[skip..]);
        if pts.len() > crate::format::MAX_LINE_POINTS {
            return Err(Error::Corrupt("route line"));
        }
    }
    let len = geo::length_m(&pts);
    Ok((pts, len))
}

/// The part of a line between two fractions of its length.
pub fn cut(line: &[Pt], from: f64, to: f64) -> Vec<Pt> {
    let total = geo::length_m(line);
    if line.len() < 2 || total <= 0.0 {
        return line.to_vec();
    }
    let (a, b) = (from.clamp(0.0, 1.0) * total, to.clamp(0.0, 1.0) * total);
    let mut out = Vec::new();
    let mut run = 0.0;
    for w in line.windows(2) {
        let d = geo::dist_m(w[0], w[1]);
        let (s, e) = (run, run + d);
        run = e;
        if e < a || s > b || d <= 0.0 {
            continue;
        }
        let p0 = if s < a {
            geo::lerp(w[0], w[1], (a - s) / d)
        } else {
            w[0]
        };
        let p1 = if e > b {
            geo::lerp(w[0], w[1], (b - s) / d)
        } else {
            w[1]
        };
        if out.last() != Some(&p0) {
            out.push(p0);
        }
        if out.last() != Some(&p1) {
            out.push(p1);
        }
    }
    if out.is_empty() {
        out.push(geo::lerp(line[0], line[1], 0.0));
    }
    out
}
