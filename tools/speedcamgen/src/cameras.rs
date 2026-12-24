//! OpenStreetMap's cameras as the camera wants them: where, what kind, which limit, and the
//! course of the traffic each one watches.
//!
//! The course, best source first:
//! 1. an enforcement relation: from its `from` node to its `to` node (or the device), laid along
//!    the road there;
//! 2. the camera's `direction`: `forward`/`backward` along its road; degrees or a compass point
//!    are where the lens looks, and it looks at the traffic, so the course is the opposite.
//!    Checked on LU, EE, SI and FI (23 Dec 2026) against the cameras that also have a relation or
//!    stand on a one-way road: opposite for 224 of 227. A one-way road overrules it;
//! 3. the road alone: a one-way road gives the course; a two-way road only its line, and the
//!    camera is then taken to watch both ways;
//! 4. none (at a crossing, or no road near): both ways, no bearing.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::limit::kmh;
use crate::osm::{Data, Pos, Relation, Tags};
use crate::road::{Road, Roads, along, angle, bearing, distance, opposite};

/// Nodes closer than this give no direction.
const MIN_BASE_M: f64 = 5.0;
/// A relation without a device belongs to a camera this near its end.
const NOT_A_MEMBER_M: f64 = 100.0;
/// Courses closer than this are one.
const SAME_COURSE_DEG: f64 = 45.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    SpeedFixed,
    SpeedAverage,
    RedLight,
}

/// One entry of a country file: the fields of netbus.in's records, which the app reads already.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Record {
    /// `n<node>` or `r<relation>`; `-2`, `-3` for more directions of the same camera.
    pub id: String,
    pub lat: f64,
    pub lon: f64,
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_limit_kmh: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearing: Option<f64>,
    pub bidirectional: bool,
}

/// What is known of one camera before its directions are decided.
#[derive(Debug, Clone)]
struct Camera {
    pos: Pos,
    tags: Tags,
    kinds: BTreeSet<Kind>,
    /// From relations: the course (`None`: the relation has none) and its limit.
    watched: Vec<(Option<f64>, Option<u8>)>,
}

impl Camera {
    fn new(pos: Pos, tags: &Tags) -> Camera {
        Camera {
            pos,
            tags: tags.clone(),
            kinds: BTreeSet::new(),
            watched: Vec::new(),
        }
    }
}

fn kinds(t: &Tags) -> BTreeSet<Kind> {
    ["enforcement", "speed_camera"]
        .iter()
        .filter_map(|k| t.get(*k))
        .flat_map(|v| v.split(';'))
        .filter_map(|v| match v.trim() {
            "maxspeed" => Some(Kind::SpeedFixed),
            "average_speed" => Some(Kind::SpeedAverage),
            "traffic_signals" => Some(Kind::RedLight),
            _ => None,
        })
        .collect()
}

fn gone(t: &Tags) -> bool {
    ["disused", "abandoned", "removed", "demolished"]
        .iter()
        .any(|k| t.get(*k).is_some_and(|v| v == "yes"))
}

/// Every camera of a country, sorted by id.
pub fn records(d: &Data) -> Vec<Record> {
    let roads = Roads::new(&d.ways);
    let mut cams: BTreeMap<String, Camera> = BTreeMap::new();
    for (id, n) in &d.nodes {
        if n.tags.get("highway").is_some_and(|v| v == "speed_camera") && !gone(&n.tags) {
            let mut c = Camera::new(n.pos, &n.tags);
            c.kinds = kinds(&n.tags);
            cams.insert(format!("n{id}"), c);
        }
    }
    // Relations with their device first: the others look for a camera that has none.
    let (with, without): (Vec<&Relation>, Vec<&Relation>) = d.relations.iter().partition(|r| {
        r.members
            .iter()
            .any(|m| m.role == "device" && m.kind == "node")
    });
    for r in with.into_iter().chain(without) {
        add_relation(d, r, &roads, &mut cams);
    }
    let mut out: Vec<Record> = cams
        .iter()
        .flat_map(|(id, c)| camera_records(id, c, roads.at(c.pos)))
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn add_relation(d: &Data, r: &Relation, roads: &Roads, cams: &mut BTreeMap<String, Camera>) {
    let kinds = kinds(&r.tags);
    if kinds.is_empty() || gone(&r.tags) {
        return;
    }
    let of = |role: &str| -> Vec<(u64, Pos)> {
        let nodes = r.members.iter().filter(|m| m.kind == "node");
        nodes
            .filter(|m| m.role == role)
            .filter_map(|m| Some((m.id, d.nodes.get(&m.id)?.pos)))
            .collect()
    };
    let (from, to, devices) = (of("from"), of("to"), of("device"));
    let places: Vec<(String, Pos, Option<&Tags>)> = if devices.is_empty() {
        // Where the measuring ends; for an average-speed section also where it starts.
        let mut ends: Vec<Pos> = to.iter().take(1).map(|t| t.1).collect();
        if ends.is_empty() || kinds.contains(&Kind::SpeedAverage) {
            ends.extend(from.iter().take(1).map(|f| f.1));
        }
        let named = ends.into_iter().enumerate();
        named
            .filter_map(|(i, p)| {
                let key = match i {
                    0 => format!("r{}", r.id),
                    _ => format!("r{}-start", r.id),
                };
                let near = cams
                    .iter()
                    .map(|(k, c)| (distance(c.pos, p), k, c))
                    .filter(|(m, ..)| *m <= NOT_A_MEMBER_M)
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                match near {
                    // A camera on the map that nobody added to the relation.
                    Some((_, k, c)) if c.watched.is_empty() => Some((k.clone(), c.pos, None)),
                    Some(_) => None,
                    None => Some((key, p, None)),
                }
            })
            .collect()
    } else {
        devices
            .into_iter()
            .map(|(id, p)| (format!("n{id}"), p, d.nodes.get(&id).map(|n| &n.tags)))
            .collect()
    };
    let limit = r.tags.get("maxspeed").and_then(|v| kmh(v));
    for (key, pos, tags) in places {
        if tags.is_some_and(gone) {
            continue;
        }
        let empty = Tags::new();
        let cam = cams
            .entry(key)
            .or_insert_with(|| Camera::new(pos, tags.unwrap_or(&empty)));
        cam.kinds.extend(&kinds);
        let road = roads.at(pos);
        let courses = relation_courses(pos, &from, &to, road.as_ref());
        if courses.is_empty() {
            cam.watched.push((None, limit));
        }
        cam.watched
            .extend(courses.into_iter().map(|c| (Some(c), limit)));
    }
}

/// The courses a relation gives for its device at `pos`: one per `from` node.
fn relation_courses(
    pos: Pos,
    from: &[(u64, Pos)],
    to: &[(u64, Pos)],
    road: Option<&Road>,
) -> Vec<f64> {
    let mut out: Vec<f64> = Vec::new();
    for (_, f) in from {
        // Without a `to`, the device is where it ends.
        let end = to.first().map_or(pos, |t| t.1);
        if distance(*f, end) < MIN_BASE_M {
            continue;
        }
        let chord = bearing(*f, end);
        let course = match road {
            // The road is better than the line between two nodes, on a long section above all.
            Some(r) if r.oneway && !r.other_side && angle(r.axis, chord) < 90.0 => r.axis,
            Some(r) if angle(along(r.axis, chord), chord) <= 60.0 => along(r.axis, chord),
            _ => chord,
        };
        if out.iter().all(|c| angle(*c, course) > SAME_COURSE_DEG) {
            out.push(course);
        }
    }
    out
}

/// The course a `direction` value gives; empty: it says nothing usable.
fn tag_courses(v: &str, road: Option<&Road>) -> Vec<f64> {
    const POINTS: [&str; 16] = [
        "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW",
        "NW", "NNW",
    ];
    let on = road.filter(|r| r.on_it);
    match (v.trim(), on) {
        ("both", Some(r)) => return vec![r.axis, opposite(r.axis)],
        ("forward", Some(r)) => return vec![r.axis],
        ("backward", Some(r)) => return vec![opposite(r.axis)],
        _ => {}
    }
    v.split(';')
        .filter_map(|p| {
            let p = p.trim().trim_end_matches('°');
            let looks = match p.parse::<f64>() {
                Ok(n) if (0.0..=360.0).contains(&n) => n,
                Ok(_) => return None,
                Err(_) => {
                    let i = POINTS.iter().position(|x| x.eq_ignore_ascii_case(p))?;
                    i as f64 * 22.5
                }
            };
            let course = opposite(looks);
            match road {
                None => Some(course),
                // It looks across its road: no use.
                Some(r) if angle(along(r.axis, course), course) > SAME_COURSE_DEG => None,
                Some(r) => Some(along(r.axis, course)),
            }
        })
        .collect()
}

fn camera_records(id: &str, c: &Camera, road: Option<Road>) -> Vec<Record> {
    let road = road.as_ref();
    let kind = *c.kinds.first().unwrap_or(&Kind::SpeedFixed);
    let tagged = c.tags.get("maxspeed").and_then(|v| kmh(v));
    let record = |n: usize, course: Option<f64>, both: bool, limit: Option<u8>| Record {
        id: if n == 0 {
            id.to_string()
        } else {
            format!("{id}-{}", n + 1)
        },
        lat: c.pos.lat,
        lon: c.pos.lon,
        kind,
        speed_limit_kmh: limit.or(tagged).or_else(|| road_limit(road, course, both)),
        bearing: course.map(|b| b.round().rem_euclid(360.0)),
        bidirectional: both,
    };

    let mut courses: Vec<(f64, Option<u8>)> = Vec::new();
    for (course, limit) in &c.watched {
        if let Some(b) = course
            && courses.iter().all(|(x, _)| angle(*x, *b) > SAME_COURSE_DEG)
        {
            courses.push((*b, *limit));
        }
    }
    let any_limit = c.watched.iter().find_map(|w| w.1);
    if courses.is_empty() {
        let tag = c.tags.get("camera:direction");
        for b in tag
            .or_else(|| c.tags.get("direction"))
            .map(|v| tag_courses(v, road))
            .unwrap_or_default()
        {
            // Along a one-way road there is one course, whichever way the lens looks.
            let b = match road {
                Some(r) if r.oneway && !r.other_side => r.axis,
                _ => b,
            };
            if courses.iter().all(|(x, _)| angle(*x, b) > SAME_COURSE_DEG) {
                courses.push((b, any_limit));
            }
        }
    }
    if courses.is_empty() {
        return vec![match road {
            Some(r) => record(0, Some(r.axis), !r.oneway || r.other_side, any_limit),
            None => record(0, None, true, any_limit),
        }];
    }
    // Two opposite courses with one limit are one two-way camera.
    let mut out = Vec::new();
    while !courses.is_empty() {
        let (b, limit) = courses.remove(0);
        let other = courses
            .iter()
            .position(|(x, l)| angle(*x, b) > 180.0 - SAME_COURSE_DEG && *l == limit);
        if let Some(i) = other {
            courses.remove(i);
        }
        out.push(record(out.len(), Some(b), other.is_some(), limit));
    }
    out
}

fn road_limit(road: Option<&Road>, course: Option<f64>, both: bool) -> Option<u8> {
    let r = road?;
    let (f, b) = (r.limit.forward, r.limit.backward);
    match course {
        _ if f == b => f,
        // Two limits and no telling which applies: none.
        Some(c) if !both => {
            if angle(c, r.axis) <= 90.0 {
                f
            } else {
                b
            }
        }
        _ => None,
    }
}
