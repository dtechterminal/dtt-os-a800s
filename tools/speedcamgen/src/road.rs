//! The road a camera belongs to: its direction there, whether it is one-way, and its limit.

use std::collections::HashMap;

use crate::osm::{Pos, Tags, Way};

const M_PER_DEG: f64 = 111_195.0;
/// A camera beside the road is at most this far from its line (as far as the query looks).
const BESIDE_M: f64 = 25.0;
/// Another road this much further away could as well be the camera's.
const AS_NEAR_M: f64 = 8.0;
/// Two roads whose lines differ by less run the same way.
const SAME_AXIS_DEG: f64 = 30.0;

pub fn offset(a: Pos, b: Pos) -> (f64, f64) {
    let east = (b.lon - a.lon) * ((a.lat + b.lat) / 2.0).to_radians().cos();
    (east * M_PER_DEG, (b.lat - a.lat) * M_PER_DEG)
}

pub fn distance(a: Pos, b: Pos) -> f64 {
    let (e, n) = offset(a, b);
    e.hypot(n)
}

pub fn bearing(a: Pos, b: Pos) -> f64 {
    let (e, n) = offset(a, b);
    e.atan2(n).to_degrees().rem_euclid(360.0)
}

/// 0-180.
pub fn angle(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

pub fn opposite(b: f64) -> f64 {
    (b + 180.0).rem_euclid(360.0)
}

/// The way along the road (`axis` or its opposite) nearer to `course`.
pub fn along(axis: f64, course: f64) -> f64 {
    if angle(axis, course) <= 90.0 {
        axis
    } else {
        opposite(axis)
    }
}

/// 1: one-way along the line, -1: against it, 0: both ways.
fn oneway(t: &Tags) -> i8 {
    match t.get("oneway").map(String::as_str) {
        Some("yes" | "true" | "1") => 1,
        Some("-1" | "reverse") => -1,
        Some(_) => 0,
        None => {
            let is = |k: &str, v: &str| t.get(k).is_some_and(|x| x == v);
            i8::from(is("junction", "roundabout") || is("highway", "motorway"))
        }
    }
}

/// The road at a camera.
#[derive(Debug, Clone, PartialEq)]
pub struct Road {
    /// Its direction there, along the line as drawn; for a one-way road, the way it is driven.
    pub axis: f64,
    pub oneway: bool,
    /// The other carriageway is as near: the camera may watch either.
    pub other_side: bool,
    /// The camera is a point of the road's line.
    pub on_it: bool,
    pub limit: Limits,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Limits {
    /// Driving along `axis`.
    pub forward: Option<u8>,
    pub backward: Option<u8>,
}

struct Near<'a> {
    way: &'a Way,
    dist: f64,
    axis: f64,
}

/// The ways by ~110 m cells of their shape, so a camera looks only at the ones around it.
pub struct Roads<'a> {
    ways: &'a [Way],
    cells: HashMap<(i32, i32), Vec<u32>>,
}

fn cell(lat: f64, lon: f64) -> (i32, i32) {
    ((lat * 1000.0).floor() as i32, (lon * 1000.0).floor() as i32)
}

impl<'a> Roads<'a> {
    pub fn new(ways: &'a [Way]) -> Roads<'a> {
        let mut cells: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        for (i, w) in ways.iter().enumerate() {
            for s in w.shape.windows(2) {
                // Every cell the segment's box touches, and the ring around it.
                let (a, b) = (cell(s[0].lat, s[0].lon), cell(s[1].lat, s[1].lon));
                for r in a.0.min(b.0) - 1..=a.0.max(b.0) + 1 {
                    for c in a.1.min(b.1) - 1..=a.1.max(b.1) + 1 {
                        let v = cells.entry((r, c)).or_default();
                        if v.last() != Some(&(i as u32)) {
                            v.push(i as u32);
                        }
                    }
                }
            }
        }
        Roads { ways, cells }
    }

    fn near(&self, p: Pos) -> Vec<Near<'a>> {
        let Some(ids) = self.cells.get(&cell(p.lat, p.lon)) else {
            return Vec::new();
        };
        let mut out: Vec<Near> = ids
            .iter()
            .filter_map(|&i| {
                let way = &self.ways[i as usize];
                let (dist, axis) = nearest(&way.shape, p)?;
                (dist <= BESIDE_M).then_some(Near { way, dist, axis })
            })
            .collect();
        out.sort_by(|a, b| a.dist.total_cmp(&b.dist));
        out
    }

    /// The road the camera at `p` is on, or stands beside; `None` when there is none, or when
    /// it could be one of several (a crossing).
    pub fn at(&self, p: Pos) -> Option<Road> {
        let near = self.near(p);
        let first = near.first()?;
        let on_it = first.dist < 0.5;
        let within = if on_it { 0.5 } else { first.dist + AS_NEAR_M };
        let axis_of = |n: &Near| match oneway(&n.way.tags) {
            -1 => opposite(n.axis),
            _ => n.axis,
        };
        let (axis, one) = (axis_of(first), oneway(&first.way.tags) != 0);
        let mut other_side = false;
        for n in near[1..].iter().filter(|n| n.dist <= within) {
            let a = angle(axis_of(n), axis);
            if a.min(180.0 - a) > SAME_AXIS_DEG {
                return None;
            }
            other_side |= one && oneway(&n.way.tags) != 0 && a > 90.0;
        }
        let limit = |k: &str| first.way.tags.get(k).and_then(|v| crate::limit::kmh(v));
        let both = limit("maxspeed");
        let (mut f, mut b) = (
            limit("maxspeed:forward").or(both),
            limit("maxspeed:backward").or(both),
        );
        if oneway(&first.way.tags) == -1 {
            std::mem::swap(&mut f, &mut b);
        }
        Some(Road {
            axis,
            oneway: one,
            other_side,
            on_it,
            limit: Limits {
                forward: f,
                backward: b,
            },
        })
    }
}

/// Distance from `p` to a line, and the line's direction there. At a point of the line, the mean
/// of the directions to and from it.
fn nearest(shape: &[Pos], p: Pos) -> Option<(f64, f64)> {
    if let Some(i) = shape.iter().position(|s| distance(*s, p) < 0.5) {
        let a = shape[i.saturating_sub(1)];
        let b = shape[(i + 1).min(shape.len() - 1)];
        return (distance(a, b) > 0.1).then(|| (0.0, bearing(a, b)));
    }
    shape
        .windows(2)
        .filter(|s| distance(s[0], s[1]) > 0.1)
        .map(|s| {
            let ((ex, ny), (px, py)) = (offset(s[0], s[1]), offset(s[0], p));
            let t = ((px * ex + py * ny) / (ex * ex + ny * ny)).clamp(0.0, 1.0);
            ((px - t * ex).hypot(py - t * ny), bearing(s[0], s[1]))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
}
