//! From OpenStreetMap tags to what the pack holds: which ways are roads a car may use, how
//! fast, which areas and names are drawn, which relations forbid a turn.

use crate::pbf::{Member, Pbf, Sink, Tags, Want};
use dtt_nav::build::{Area, Input, Line, Place, Restriction, Road};
use dtt_nav::format::{Name, kind};
use dtt_nav::geo::Pt;
use std::collections::HashMap;
use std::io;

/// A box in micro-degrees: west, south, east, north.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BBox {
    /// West.
    pub w: i32,
    /// South.
    pub s: i32,
    /// East.
    pub e: i32,
    /// North.
    pub n: i32,
}

impl BBox {
    /// Parses `W,S,E,N` in degrees.
    pub fn parse(s: &str) -> Option<BBox> {
        let v: Vec<f64> = s
            .split(',')
            .map(|x| x.trim().parse().ok())
            .collect::<Option<_>>()?;
        (v.len() == 4 && v[0] < v[2] && v[1] < v[3]).then(|| BBox {
            w: (v[0] * 1e6) as i32,
            s: (v[1] * 1e6) as i32,
            e: (v[2] * 1e6) as i32,
            n: (v[3] * 1e6) as i32,
        })
    }
    fn has(&self, p: Pt) -> bool {
        p.x >= self.w && p.x <= self.e && p.y >= self.s && p.y <= self.n
    }
}

/// Build options.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Keep only what touches this box.
    pub bbox: Option<BBox>,
    /// Full detail only inside these boxes; elsewhere only roads of `base_class` and up.
    pub detail: Vec<BBox>,
    /// The least important road class kept outside the detail boxes.
    pub base_class: u8,
}

/// Whether text needs no other script than Latin (with accents) to show.
pub fn is_latin(s: &str) -> bool {
    s.chars().all(|c| {
        (c as u32) < 0x250
            || (0x1e00..0x1f00).contains(&(c as u32))
            || (0x2000..0x2070).contains(&(c as u32))
    })
}

fn stored_name(t: &Tags, with_ref: bool) -> String {
    let name = t.get("name").unwrap_or("");
    let latin = if is_latin(name) {
        ""
    } else {
        t.get("name:en")
            .or(t.get("int_name"))
            .filter(|s| is_latin(s))
            .unwrap_or("")
    };
    let r = if with_ref {
        t.get("ref")
            .and_then(|r| r.split(';').next())
            .unwrap_or("")
            .trim()
    } else {
        ""
    };
    Name::join(name, latin, r)
}

/// `maxspeed` in km/h: `Some(0)` for "no limit", `None` when the tag says nothing usable.
pub fn parse_maxspeed(v: &str) -> Option<u8> {
    let v = v.trim();
    if v == "none" {
        return Some(0);
    }
    if v == "walk" {
        return Some(7);
    }
    if let Some((_, zone)) = v.split_once(':') {
        return match zone {
            "urban" => Some(50),
            "rural" => Some(90),
            "living_street" => Some(10),
            "motorway" => Some(0),
            z if z.starts_with("zone") => z[4..].trim_start_matches(':').parse().ok(),
            _ => None,
        };
    }
    let (num, mph) = match v.strip_suffix("mph") {
        Some(n) => (n.trim(), true),
        None => (v.strip_suffix("km/h").unwrap_or(v).trim(), false),
    };
    let n: f64 = num.parse().ok()?;
    let kmh = if mph { n * 1.609_344 } else { n };
    (1.0..=255.0).contains(&kmh).then(|| kmh.round() as u8)
}

/// A way's road facts, or `None` if it is not a road the map shows.
pub fn road(t: &Tags) -> Option<Road> {
    let (class, link) = match t.get("highway") {
        Some(h) => {
            let (base, link) = match h.strip_suffix("_link") {
                Some(b) => (b, true),
                None => (h, false),
            };
            let c = match base {
                "motorway" => kind::MOTORWAY,
                "trunk" => kind::TRUNK,
                "primary" => kind::PRIMARY,
                "secondary" => kind::SECONDARY,
                "tertiary" => kind::TERTIARY,
                "unclassified" | "road" => kind::UNCLASSIFIED,
                "residential" => kind::RESIDENTIAL,
                "living_street" => kind::LIVING,
                "service" => kind::SERVICE,
                "track" => kind::TRACK,
                "pedestrian" => kind::PEDESTRIAN,
                _ => return None,
            };
            (c, link)
        }
        None if t.is("route", "ferry") => (kind::FERRY, false),
        None => return None,
    };
    if t.is("area", "yes") {
        return None;
    }
    // The most specific access tag decides.
    let access = ["motorcar", "motor_vehicle", "vehicle", "access"]
        .iter()
        .find_map(|k| t.get(k));
    let mut routable = class != kind::PEDESTRIAN;
    let mut restricted =
        class == kind::TRACK || t.is("service", "driveway") || t.is("service", "parking_aisle");
    match access {
        Some("no" | "agricultural" | "forestry" | "emergency" | "military") => routable = false,
        Some("private" | "destination" | "customers" | "delivery" | "permit" | "residents") => {
            restricted = true
        }
        Some("yes" | "permissive" | "designated") if class != kind::TRACK => restricted = false,
        _ => {}
    }
    if class == kind::FERRY && (t.is("motor_vehicle", "no") || t.is("motorcar", "no")) {
        routable = false;
    }
    let roundabout = matches!(t.get("junction"), Some("roundabout" | "circular"));
    let oneway = match t.get("oneway") {
        Some("yes" | "1" | "true") => 1,
        Some("-1" | "reverse") => -1,
        Some("no" | "0" | "false") => 0,
        _ if class == kind::MOTORWAY || roundabout => 1,
        _ => 0,
    };
    let limit = t.get("maxspeed").and_then(parse_maxspeed);
    let default = match class {
        kind::MOTORWAY => 110,
        kind::TRUNK => 90,
        kind::PRIMARY => 70,
        kind::SECONDARY => 60,
        kind::TERTIARY => 50,
        kind::UNCLASSIFIED => 40,
        kind::RESIDENTIAL => 30,
        kind::LIVING => 10,
        kind::SERVICE => 15,
        kind::TRACK => 10,
        kind::FERRY => 15,
        _ => 5,
    };
    let default = if link {
        (default * 6 / 10).max(30)
    } else {
        default
    };
    let speed = match limit {
        // A limit caps the class speed; a little under it is what a car averages.
        Some(l) if l > 0 => ((u32::from(l) * 9 / 10) as u8)
            .min(default.max(l / 2))
            .max(5),
        _ => default,
    };
    Some(Road {
        class,
        name: stored_name(t, true),
        oneway,
        roundabout,
        link,
        toll: t.is("toll", "yes"),
        tunnel: t.get("tunnel").is_some_and(|v| v != "no"),
        bridge: t.get("bridge").is_some_and(|v| v != "no"),
        speed_kmh: speed,
        limit_kmh: limit.unwrap_or(0),
        restricted,
        routable,
        ..Road::default()
    })
}

/// The area kind of a closed way or multipolygon.
pub fn area_kind(t: &Tags) -> Option<u8> {
    match (
        t.get("natural"),
        t.get("landuse"),
        t.get("leisure"),
        t.get("waterway"),
    ) {
        (Some("water"), _, _, _)
        | (_, Some("reservoir" | "basin"), _, _)
        | (_, _, _, Some("riverbank" | "dock")) => Some(kind::WATER),
        (Some("wood"), _, _, _) | (_, Some("forest"), _, _) => Some(kind::FOREST),
        (
            _,
            Some("grass" | "meadow" | "recreation_ground" | "village_green" | "cemetery"),
            _,
            _,
        )
        | (_, _, Some("park" | "garden" | "pitch" | "golf_course"), _) => Some(kind::PARK),
        (_, Some("residential" | "commercial" | "industrial" | "retail"), _, _) => {
            Some(kind::BUILTUP)
        }
        _ => None,
    }
}

fn line_kind(t: &Tags) -> Option<u8> {
    if matches!(
        t.get("railway"),
        Some("rail" | "light_rail" | "narrow_gauge")
    ) && !t.get("tunnel").is_some_and(|v| v != "no")
    {
        return Some(kind::RAIL);
    }
    match t.get("waterway") {
        Some("river" | "canal") if !t.get("tunnel").is_some_and(|v| v != "no") => Some(kind::RIVER),
        Some("stream") => Some(kind::STREAM),
        _ => None,
    }
}

fn place_kind(t: &Tags) -> Option<u8> {
    Some(match t.get("place")? {
        "city" => kind::CITY,
        "town" => kind::TOWN,
        "village" => kind::VILLAGE,
        "suburb" | "quarter" | "neighbourhood" => kind::SUBURB,
        "hamlet" | "locality" | "isolated_dwelling" => kind::HAMLET,
        _ => return None,
    })
}

/// A named point worth finding by name.
fn is_poi(t: &Tags) -> bool {
    matches!(
        t.get("amenity"),
        Some(
            "fuel"
                | "charging_station"
                | "hospital"
                | "parking"
                | "police"
                | "pharmacy"
                | "restaurant"
                | "cafe"
                | "fast_food"
                | "bank"
                | "school"
                | "university"
                | "place_of_worship"
                | "cinema"
                | "bus_station"
        )
    ) || matches!(
        t.get("tourism"),
        Some("hotel" | "attraction" | "museum" | "viewpoint" | "guest_house")
    ) || matches!(t.get("shop"), Some("supermarket" | "mall" | "car_repair"))
        || matches!(t.get("railway"), Some("station"))
        || matches!(t.get("aeroway"), Some("aerodrome" | "terminal"))
}

struct Mp {
    kind: u8,
    name: String,
    outers: Vec<u64>,
}

#[derive(Default)]
struct Collect {
    pass: u8,
    restrictions: Vec<Restriction>,
    mps: Vec<Mp>,
    mp_way: HashMap<u64, Vec<u64>>,
    roads: Vec<Road>,
    areas: Vec<(u8, String, Vec<u64>)>,
    lines: Vec<(u8, String, Vec<u64>)>,
    coast: Vec<Vec<u64>>,
    poi_ways: Vec<(String, Vec<u64>)>,
    places: Vec<Place>,
    needed: Vec<u64>,
    coords: Vec<Pt>,
}

impl Sink for Collect {
    fn relation(&mut self, _id: u64, members: &[Member], t: &Tags) {
        match t.get("type") {
            Some("restriction") => {
                let Some(r) = t.get("restriction") else {
                    return;
                };
                let only = r.starts_with("only_");
                if !only && !r.starts_with("no_") {
                    return;
                }
                // Not for cars, or only at certain hours: left out rather than half applied.
                if t.get("except").is_some_and(|e| {
                    e.split(';')
                        .any(|x| matches!(x.trim(), "motorcar" | "motor_vehicle"))
                }) || t.get("restriction:conditional").is_some()
                {
                    return;
                }
                let one = |role: &str, kind: u8| {
                    let mut it = members.iter().filter(|m| m.role == role);
                    match (it.next(), it.next()) {
                        (Some(m), None) if m.kind == kind => Some(m.id),
                        _ => None,
                    }
                };
                if let (Some(from), Some(via), Some(to)) =
                    (one("from", 1), one("via", 0), one("to", 1))
                {
                    let turn = match r.split_once('_').map_or("", |x| x.1) {
                        "left_turn" => 1,
                        "right_turn" => 2,
                        "straight_on" => 3,
                        "u_turn" => 4,
                        _ => 0,
                    };
                    self.restrictions.push(Restriction {
                        from_way: from,
                        via_node: via,
                        to_way: to,
                        only,
                        turn,
                    });
                }
            }
            Some("multipolygon") => {
                if let Some(k) = area_kind(t) {
                    let outers: Vec<u64> = members
                        .iter()
                        .filter(|m| m.kind == 1 && m.role != "inner")
                        .map(|m| m.id)
                        .collect();
                    for w in &outers {
                        self.mp_way.entry(*w).or_default();
                    }
                    self.mps.push(Mp {
                        kind: k,
                        name: stored_name(t, false),
                        outers,
                    });
                }
            }
            _ => {}
        }
    }

    fn way(&mut self, id: u64, refs: &[u64], t: &Tags) {
        if refs.len() < 2 {
            return;
        }
        let mut used = false;
        if let Some(v) = self.mp_way.get_mut(&id) {
            *v = refs.to_vec();
            used = true;
        }
        if let Some(mut r) = road(t) {
            r.way_id = id;
            r.node_ids = refs.to_vec();
            self.roads.push(r);
            used = true;
        } else if t.is("natural", "coastline") {
            self.coast.push(refs.to_vec());
            used = true;
        } else if let Some(k) = line_kind(t) {
            self.lines.push((k, stored_name(t, false), refs.to_vec()));
            used = true;
        } else if let Some(k) =
            area_kind(t).filter(|_| refs.first() == refs.last() && refs.len() >= 4)
        {
            self.areas.push((k, stored_name(t, false), refs.to_vec()));
            used = true;
        }
        if is_poi(t) && t.get("name").is_some() && !used {
            self.poi_ways.push((stored_name(t, false), refs.to_vec()));
            used = true;
        }
        if used {
            self.needed.extend_from_slice(refs);
        }
    }

    fn coord(&mut self, id: u64, lat: i32, lon: i32) {
        if self.pass == 3
            && let Ok(i) = self.needed.binary_search(&id)
        {
            self.coords[i] = Pt { x: lon, y: lat };
        }
    }

    fn node(&mut self, _id: u64, lat: i32, lon: i32, t: &Tags) {
        if t.get("name").is_none() {
            return;
        }
        let k = match place_kind(t) {
            Some(k) => k,
            None if is_poi(t) => kind::POI,
            None => return,
        };
        self.places.push(Place {
            kind: k,
            pos: Pt { x: lon, y: lat },
            name: stored_name(t, false),
        });
    }
}

/// Joins ways end to end into closed rings; ways that do not close are returned apart.
fn rings(ways: &[Vec<u64>]) -> (Vec<Vec<u64>>, usize) {
    let mut by_end: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, w) in ways.iter().enumerate() {
        if w.len() >= 2 {
            by_end.entry(w[0]).or_default().push(i);
            by_end.entry(w[w.len() - 1]).or_default().push(i);
        }
    }
    let mut used = vec![false; ways.len()];
    let mut out = Vec::new();
    let mut open = 0;
    for i in 0..ways.len() {
        if used[i] || ways[i].len() < 2 {
            continue;
        }
        used[i] = true;
        let mut ring = ways[i].clone();
        loop {
            if ring.first() == ring.last() && ring.len() >= 4 {
                out.push(ring);
                break;
            }
            let tail = *ring.last().unwrap();
            let next = by_end
                .get(&tail)
                .and_then(|v| v.iter().copied().find(|j| !used[*j]));
            match next {
                Some(j) => {
                    used[j] = true;
                    let w = &ways[j];
                    if w[0] == tail {
                        ring.extend_from_slice(&w[1..]);
                    } else {
                        ring.extend(w.iter().rev().skip(1));
                    }
                }
                None => {
                    open += 1;
                    break;
                }
            }
        }
    }
    (out, open)
}

/// What the reader noticed, for the build report.
#[derive(Clone, Debug, Default)]
pub struct Notes {
    /// Coastline pieces that do not close inside the extract (no sea is drawn then).
    pub open_coast: usize,
    /// Ways dropped for a node the extract does not hold.
    pub missing_nodes: usize,
}

/// Reads an extract into the builder's input.
pub fn read(pbf: &mut Pbf, opt: &Options) -> io::Result<(Input, Notes)> {
    let mut c = Collect {
        pass: 1,
        ..Collect::default()
    };
    pbf.pass(
        Want {
            nodes: false,
            ways: false,
            relations: true,
        },
        &mut c,
    )?;
    c.pass = 2;
    pbf.pass(
        Want {
            nodes: false,
            ways: true,
            relations: false,
        },
        &mut c,
    )?;
    c.needed.sort_unstable();
    c.needed.dedup();
    c.coords = vec![
        Pt {
            x: i32::MIN,
            y: i32::MIN
        };
        c.needed.len()
    ];
    c.pass = 3;
    pbf.pass(
        Want {
            nodes: true,
            ways: false,
            relations: false,
        },
        &mut c,
    )?;

    let mut notes = Notes::default();
    let needed = std::mem::take(&mut c.needed);
    let coords = std::mem::take(&mut c.coords);
    let mut missing = 0usize;
    let mut resolve = |ids: &[u64]| -> Option<Vec<Pt>> {
        let mut v = Vec::with_capacity(ids.len());
        for id in ids {
            let p = needed
                .binary_search(id)
                .ok()
                .map(|i| coords[i])
                .filter(|p| p.x != i32::MIN);
            match p {
                Some(p) => v.push(p),
                None => {
                    missing += 1;
                    return None;
                }
            }
        }
        Some(v)
    };
    let in_box = |pts: &[Pt]| opt.bbox.is_none_or(|b| pts.iter().any(|p| b.has(*p)));
    let in_detail = |pts: &[Pt]| {
        opt.detail.is_empty() || pts.iter().any(|p| opt.detail.iter().any(|b| b.has(*p)))
    };

    let mut inp = Input {
        min_component: 40,
        data_unix: pbf.data_unix,
        ..Input::default()
    };
    for mut r in std::mem::take(&mut c.roads) {
        // A way cut by the extract's edge keeps the part whose nodes are there.
        let Some(pts) = resolve(&r.node_ids) else {
            continue;
        };
        if !in_box(&pts) || !(r.class <= opt.base_class || in_detail(&pts)) {
            continue;
        }
        r.pts = pts;
        inp.roads.push(r);
    }
    for (k, name, ids) in std::mem::take(&mut c.lines) {
        if let Some(pts) = resolve(&ids).filter(|p| in_box(p) && in_detail(p)) {
            inp.lines.push(Line { kind: k, pts, name });
        }
    }
    for (k, name, ids) in std::mem::take(&mut c.areas) {
        if let Some(ring) = resolve(&ids).filter(|p| in_box(p) && in_detail(p)) {
            inp.areas.push(Area {
                kind: k,
                ring,
                name,
            });
        }
    }
    for mp in std::mem::take(&mut c.mps) {
        let ways: Vec<Vec<u64>> = mp
            .outers
            .iter()
            .filter_map(|w| c.mp_way.get(w).cloned())
            .filter(|w| !w.is_empty())
            .collect();
        for ids in rings(&ways).0 {
            if let Some(ring) = resolve(&ids).filter(|p| in_box(p) && in_detail(p)) {
                inp.areas.push(Area {
                    kind: mp.kind,
                    ring,
                    name: mp.name.clone(),
                });
            }
        }
    }
    // The sea: only when every coastline closes inside the extract (islands). A mainland
    // coast cut by the extract's edge would need the edge to close it; then no sea is drawn.
    let (coast, open) = rings(&c.coast);
    notes.open_coast = open;
    if open == 0 && !coast.is_empty() {
        let lands: Vec<Vec<Pt>> = coast.iter().filter_map(|ids| resolve(ids)).collect();
        let all: Vec<Pt> = lands
            .iter()
            .flatten()
            .copied()
            .chain(inp.roads.iter().flat_map(|r| r.pts.iter().copied()))
            .collect();
        let (w, e) = (
            all.iter().map(|p| p.x).min().unwrap(),
            all.iter().map(|p| p.x).max().unwrap(),
        );
        let (s, n) = (
            all.iter().map(|p| p.y).min().unwrap(),
            all.iter().map(|p| p.y).max().unwrap(),
        );
        let m = 50_000;
        inp.areas.push(Area {
            kind: kind::SEA,
            ring: vec![
                Pt { x: w - m, y: s - m },
                Pt { x: e + m, y: s - m },
                Pt { x: e + m, y: n + m },
                Pt { x: w - m, y: n + m },
            ],
            name: String::new(),
        });
        for ring in lands {
            inp.areas.push(Area {
                kind: kind::LAND,
                ring,
                name: String::new(),
            });
        }
    }
    for (name, ids) in std::mem::take(&mut c.poi_ways) {
        if let Some(pts) = resolve(&ids).filter(|p| in_box(p)) {
            let n = pts.len() as i64;
            let pos = Pt {
                x: (pts.iter().map(|p| i64::from(p.x)).sum::<i64>() / n) as i32,
                y: (pts.iter().map(|p| i64::from(p.y)).sum::<i64>() / n) as i32,
            };
            inp.places.push(Place {
                kind: kind::POI,
                pos,
                name,
            });
        }
    }
    inp.places.extend(
        std::mem::take(&mut c.places)
            .into_iter()
            .filter(|p| in_box(&[p.pos])),
    );
    inp.restrictions = std::mem::take(&mut c.restrictions);
    notes.missing_nodes = missing;
    Ok((inp, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pbf::testfile;
    use dtt_nav::reader::Pack;

    #[test]
    fn maxspeed_values() {
        assert_eq!(parse_maxspeed("50"), Some(50));
        assert_eq!(parse_maxspeed("30 mph"), Some(48));
        assert_eq!(parse_maxspeed("80 km/h"), Some(80));
        assert_eq!(parse_maxspeed("none"), Some(0));
        assert_eq!(parse_maxspeed("DE:urban"), Some(50));
        assert_eq!(parse_maxspeed("DE:zone30"), Some(30));
        assert_eq!(parse_maxspeed("signals"), None);
        assert_eq!(parse_maxspeed("999"), None);
    }

    #[test]
    fn scripts() {
        assert!(is_latin("Städtle – Ġużè"));
        assert!(!is_latin("თბილისი"));
        assert!(!is_latin("東名高速"));
    }

    #[test]
    fn rings_join_ways_end_to_end() {
        let (r, open) = rings(&[
            vec![1, 2, 3],
            vec![5, 4, 3],
            vec![5, 6, 1],
            vec![10, 11, 12],
        ]);
        assert_eq!(r, vec![vec![1, 2, 3, 4, 5, 6, 1]]);
        assert_eq!(open, 1);
    }

    /// A made-up village as an extract: read, built, opened. Two streets meet at node 2; a
    /// one-way street; a footpath (not a road); a private drive; a no-right-turn; a lake as a
    /// multipolygon of two ways; a name in Georgian with an English one; a street cut by the
    /// extract's edge (node 99 is missing).
    #[test]
    fn an_extract_becomes_a_pack() {
        let n = |i: u64, east: f64, north: f64| -> testfile::Node<'static> {
            (i, 64.9 + north / 111_195.0, -18.0 + east / 47_200.0, &[])
        };
        let nodes = [
            n(1, 0.0, 0.0),
            n(2, 300.0, 0.0),
            n(3, 600.0, 0.0),
            n(4, 300.0, 300.0),
            n(5, 300.0, -300.0),
            n(6, 900.0, 0.0),
            n(7, 600.0, 300.0),
            n(20, 1000.0, 1000.0),
            n(21, 1200.0, 1000.0),
            n(22, 1200.0, 1200.0),
            n(23, 1000.0, 1200.0),
            (
                50,
                64.9005,
                -17.999,
                &[
                    ("place", "village"),
                    ("name", "სოფელი"),
                    ("name:en", "Sopeli"),
                ],
            ),
            (
                51,
                64.9003,
                -17.998,
                &[("amenity", "fuel"), ("name", "Fuel One")],
            ),
            (52, 64.9004, -17.997, &[("amenity", "bench")]),
        ];
        let ways: [testfile::Way; 9] = [
            (
                100,
                &[1, 2, 3],
                &[
                    ("highway", "secondary"),
                    ("name", "Main Street"),
                    ("ref", "S1;E60"),
                    ("maxspeed", "50"),
                ],
            ),
            (
                101,
                &[2, 4],
                &[
                    ("highway", "residential"),
                    ("name", "North Street"),
                    ("oneway", "yes"),
                ],
            ),
            (
                102,
                &[2, 5],
                &[("highway", "residential"), ("name", "South Street")],
            ),
            (103, &[3, 6], &[("highway", "footway")]),
            (
                104,
                &[3, 7],
                &[("highway", "service"), ("access", "private")],
            ),
            (
                105,
                &[6, 99],
                &[("highway", "residential"), ("name", "Cut Street")],
            ),
            (106, &[20, 21, 22], &[]),
            (107, &[22, 23, 20], &[]),
            (
                108,
                &[4, 7],
                &[("highway", "tertiary"), ("junction", "roundabout")],
            ),
        ];
        let rels: [testfile::Rel; 3] = [
            (
                200,
                &[(1, 100, "from"), (0, 2, "via"), (1, 102, "to")],
                &[("type", "restriction"), ("restriction", "no_right_turn")],
            ),
            (
                201,
                &[(1, 106, "outer"), (1, 107, "outer")],
                &[
                    ("type", "multipolygon"),
                    ("natural", "water"),
                    ("name", "Lake"),
                ],
            ),
            (
                202,
                &[(1, 100, "from"), (0, 2, "via"), (1, 101, "to")],
                &[
                    ("type", "restriction"),
                    ("restriction", "no_left_turn"),
                    ("except", "bus;motorcar"),
                ],
            ),
        ];
        let dir = std::env::temp_dir().join(format!("dtt-navpack-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("village.osm.pbf");
        std::fs::write(&path, testfile::write(&nodes, &ways, &rels, 1_797_000_000)).unwrap();
        let mut pbf = Pbf::open(&path).unwrap();
        assert_eq!(pbf.data_unix, 1_797_000_000);
        let (mut inp, notes) = read(
            &mut pbf,
            &Options {
                base_class: kind::TERTIARY,
                ..Options::default()
            },
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(notes.missing_nodes, 1, "Cut Street reaches outside");
        let names: Vec<&str> = inp.roads.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Main Street\u{1e}S1",
                "North Street",
                "South Street",
                "",
                ""
            ]
        );
        let main = &inp.roads[0];
        assert_eq!(
            (main.class, main.limit_kmh, main.speed_kmh, main.oneway),
            (kind::SECONDARY, 50, 45, 0)
        );
        assert_eq!(inp.roads[1].oneway, 1);
        assert!(
            inp.roads[3].restricted && inp.roads[3].routable,
            "a private drive: only to end a trip"
        );
        assert!(inp.roads[4].roundabout && inp.roads[4].oneway == 1);
        assert_eq!(
            inp.restrictions.len(),
            1,
            "the one that excepts cars is left out"
        );
        assert_eq!(inp.areas.len(), 1);
        assert_eq!(
            (inp.areas[0].kind, inp.areas[0].ring.len()),
            (kind::WATER, 5)
        );
        let place = inp.places.iter().find(|p| p.kind == kind::VILLAGE).unwrap();
        assert_eq!(place.name, "სოფელი\u{1f}Sopeli");
        assert_eq!(inp.places.iter().filter(|p| p.kind == kind::POI).count(), 1);

        inp.name = "Village".into();
        inp.min_component = 0;
        let (file, stats) = dtt_nav::build::write(&inp);
        let mut p = Pack::open(file, 16).unwrap();
        p.verify().unwrap();
        // Junctions 1, 2, 3, 4, 5, 7; Main Street both ways in two pieces, North one way,
        // South both ways, the drive both ways, the roundabout piece one way.
        assert_eq!((stats.nodes, stats.edges, stats.restrictions), (6, 10, 1));
        assert_eq!(
            stats.search, 5,
            "the village, three streets, the fuel station"
        );
    }
}
