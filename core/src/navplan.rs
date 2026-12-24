//! The phone's side of navigation (docs/NAVIGATION.md "Who does what"): what a map pack file
//! is, finding a place in it by name, and the route from where the camera is to a place, as
//! the bytes the camera takes (`PUT /api/v1/nav/route`). All on the phone, from the pack file
//! alone: nothing here talks to anyone.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

use dtt_nav::format::{Header, Name, kind};
use dtt_nav::geo::{self, Pt};
use dtt_nav::reader::{FileSource, Pack};
use dtt_nav::{guide, matcher, route, search, session};

/// Edges a search on the phone may settle: about 150 MB of search state at the very most,
/// and more than any pack under the camera's cap holds.
pub const MAX_SETTLED: usize = 4_000_000;
/// Points of a route's line handed to the app's map.
pub const MAX_LINE_POINTS: usize = 4000;

/// What a pack file says about itself.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PackInfo {
    /// The id (32 hex).
    pub id: String,
    /// The region.
    pub name: String,
    /// Whose data it is.
    pub credit: String,
    /// The file's length.
    pub bytes: u64,
    /// When it was built, seconds since 1970.
    pub built: u64,
    /// The date of the map data, when the pack says.
    pub data: Option<u64>,
    /// South-west corner, degrees.
    pub south: f64,
    /// See `south`.
    pub west: f64,
    /// North-east corner.
    pub north: f64,
    /// See `north`.
    pub east: f64,
}

/// A place found by name.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FoundPlace {
    /// `city`, `town`, `village`, `suburb`, `hamlet`, `street` or `point`.
    pub kind: String,
    /// Degrees.
    pub lat: f64,
    /// Degrees.
    pub lon: f64,
    /// Its name, in the local script, with the Latin one in brackets where the pack has both.
    pub name: String,
    /// The town or village it is in or near; empty for towns themselves.
    pub place: String,
}

/// One manoeuvre of a route.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RouteStep {
    /// Metres from the start.
    pub at_m: f64,
    /// `depart`, `left`, `slight_right`, `roundabout`, `arrive`, ... (`dtt_nav::session::turn_name`).
    pub turn: String,
    /// The roundabout's exit, else 0.
    pub exit: u32,
    /// The road taken; may be empty.
    pub road: String,
}

/// A route ready to send.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PlannedRoute {
    /// What the camera takes (`PUT /api/v1/nav/route`).
    pub bytes: Vec<u8>,
    /// The pack it runs on.
    pub pack: String,
    /// Its length.
    pub meters: f64,
    /// Its driving time.
    pub seconds: u32,
    /// Its line for the app's map: latitude, longitude, latitude, ... (thinned).
    pub line: Vec<f64>,
    /// The manoeuvres.
    pub steps: Vec<RouteStep>,
    /// How far the nearest road is from where the route was asked to start, metres.
    pub start_off_m: f64,
    /// The same for its end: a destination in a field ends on the road beside it.
    pub end_off_m: f64,
}

/// How planning a route ended.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Planned {
    /// A route.
    Route {
        /// It.
        route: PlannedRoute,
    },
    /// No road within 3 km of the start.
    NoRoadAtStart,
    /// No road within 3 km of the destination.
    NoRoadAtEnd,
    /// The map has no way between the two.
    NoWay,
    /// The search grew past what the phone gives it.
    TooFar,
}

/// A pack file open for searching and routing.
pub struct PackFile {
    pack: Mutex<Pack<FileSource>>,
    info: PackInfo,
    search: OnceLock<Vec<u8>>,
}

fn info_of(h: &Header) -> PackInfo {
    PackInfo {
        id: h.id_hex(),
        name: h
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect(),
        credit: h
            .credit
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect(),
        bytes: h.file_len,
        built: h.built_unix,
        data: (h.data_unix != 0).then_some(h.data_unix),
        south: h.min.lat(),
        west: h.min.lon(),
        north: h.max.lat(),
        east: h.max.lon(),
    }
}

/// What the file at `path` is, from its checked header; an error says why it is no pack.
pub fn pack_info(path: &Path) -> Result<PackInfo, String> {
    let mut src = FileSource::open(path).map_err(|e| e.to_string())?;
    dtt_nav::reader::header_of(&mut src)
        .map(|h| info_of(&h))
        .map_err(|e| e.to_string())
}

fn shown(stored: &str) -> String {
    let n = Name::parse(stored);
    let clean = |s: &str| -> String { s.chars().filter(|c| !c.is_control()).take(120).collect() };
    match (n.local, n.latin, n.reference) {
        ("", "", r) => clean(r),
        (l, "", _) => clean(l),
        ("", la, _) => clean(la),
        (l, la, _) => format!("{} ({})", clean(l), clean(la)),
    }
}

fn kind_name(k: u8) -> &'static str {
    match k {
        kind::CITY => "city",
        kind::TOWN => "town",
        kind::VILLAGE => "village",
        kind::SUBURB => "suburb",
        kind::HAMLET => "hamlet",
        kind::STREET => "street",
        _ => "point",
    }
}

fn valid(lat: f64, lon: f64) -> bool {
    lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0
}

impl PackFile {
    /// Opens the pack at `path` (header and page checksums; the rest is checked as it is read).
    pub fn open(path: &Path) -> Result<PackFile, String> {
        let src = FileSource::open(path).map_err(|e| e.to_string())?;
        // 4 MiB of pages: a search across a country reads most of the graph once.
        let pack = Pack::open(src, 512).map_err(|e| e.to_string())?;
        Ok(PackFile {
            info: info_of(&pack.header),
            pack: Mutex::new(pack),
            search: OnceLock::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Pack<FileSource>> {
        self.pack.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the pack says about itself.
    pub fn info(&self) -> PackInfo {
        self.info.clone()
    }

    /// The place is inside the pack's box.
    pub fn contains(&self, lat: f64, lon: f64) -> bool {
        let i = &self.info;
        (i.south..=i.north).contains(&lat) && (i.west..=i.east).contains(&lon)
    }

    /// Places, streets and points whose names answer `query`, best first; with `near`
    /// (latitude, longitude) nearer ones first among equals. The first call reads the pack's
    /// search section into memory.
    pub fn search(&self, query: &str, near: Option<(f64, f64)>, max: u32) -> Vec<FoundPlace> {
        let section = self
            .search
            .get_or_init(|| self.lock().search_section().unwrap_or_default());
        let near = near
            .filter(|(la, lo)| valid(*la, *lo))
            .map(|(la, lo)| Pt::from_deg(la, lo));
        search::search(section, query, near, max.min(100) as usize)
            .into_iter()
            .map(|f| FoundPlace {
                kind: kind_name(f.kind).into(),
                lat: f.pos.lat(),
                lon: f.pos.lon(),
                name: shown(&f.name),
                place: shown(&f.place),
            })
            .collect()
    }

    /// The fastest route from `from` to `to` (latitude, longitude). `course`: the direction
    /// the car drives in, degrees, when it moves: the route then leaves the way it faces.
    pub fn plan(
        &self,
        from: (f64, f64),
        course: Option<f64>,
        to: (f64, f64),
        avoid_tolls: bool,
    ) -> Result<Planned, String> {
        if !valid(from.0, from.1) || !valid(to.0, to.1) {
            return Err("a position out of range".into());
        }
        let (a, b) = (Pt::from_deg(from.0, from.1), Pt::from_deg(to.0, to.1));
        let mut pack = self.lock();
        let err = |e: dtt_nav::format::Error| e.to_string();
        let mut starts = matcher::snap(&mut pack, a).map_err(err)?;
        if let Some(c) = course.filter(|c| c.is_finite()) {
            let ahead = |h: &matcher::Hit| {
                ((h.bearing - c + 540.0).rem_euclid(360.0) - 180.0).abs() <= 90.0
            };
            if starts.iter().any(ahead) {
                starts.retain(ahead);
            }
        }
        let goals = matcher::snap(&mut pack, b).map_err(err)?;
        if starts.is_empty() {
            return Ok(Planned::NoRoadAtStart);
        }
        if goals.is_empty() {
            return Ok(Planned::NoRoadAtEnd);
        }
        let off = |hits: &[matcher::Hit]| hits.iter().map(|h| h.dist_m).fold(f64::MAX, f64::min);
        let (start_off_m, end_off_m) = (off(&starts), off(&goals));
        let on = |hits: &[matcher::Hit]| hits.iter().map(|h| h.on()).collect::<Vec<_>>();
        let opts = route::Opts {
            avoid_tolls,
            max_settled: MAX_SETTLED,
            ..route::Opts::default()
        };
        let r = match route::route(&mut pack, &on(&starts), &on(&goals), &opts) {
            Ok((r, _)) => r,
            Err(route::Fail::NoWay) => return Ok(Planned::NoWay),
            Err(route::Fail::TooFar) => return Ok(Planned::TooFar),
            Err(route::Fail::Pack(e)) => return Err(e.to_string()),
        };
        if r.edges.len() > session::MAX_EDGES {
            return Ok(Planned::TooFar);
        }
        let plan = guide::plan(&mut pack, &r, &opts).map_err(err)?;
        let every = plan.line.len().div_ceil(MAX_LINE_POINTS).max(1);
        let mut line = Vec::with_capacity(plan.line.len() / every * 2 + 4);
        for (i, p) in plan.line.iter().enumerate() {
            if i % every == 0 || i + 1 == plan.line.len() {
                line.push(p.lat());
                line.push(p.lon());
            }
        }
        let steps = plan
            .steps
            .iter()
            .map(|s| RouteStep {
                at_m: s.at_m,
                turn: session::turn_name(s.turn).into(),
                exit: match s.turn {
                    guide::Turn::Roundabout(e) => u32::from(e),
                    _ => 0,
                },
                road: shown(&s.name),
            })
            .collect();
        Ok(Planned::Route {
            route: PlannedRoute {
                bytes: session::encode(&pack.header.id, &r),
                pack: pack.header.id_hex(),
                meters: plan.length_m,
                seconds: r.ms.div_ceil(1000),
                line,
                steps,
                start_off_m,
                end_off_m,
            },
        })
    }
}

/// Metres between two places (for "how far is the destination from the map's road").
pub fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    geo::dist_m(Pt::from_deg(a.0, a.1), Pt::from_deg(b.0, b.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_nav::fixture;

    fn town() -> (std::path::PathBuf, PackFile) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("dtt-navplan-{}-{n}.dttmap", std::process::id()));
        std::fs::write(&path, fixture::town_pack()).unwrap();
        let f = PackFile::open(&path).unwrap();
        (path, f)
    }

    fn deg(p: Pt) -> (f64, f64) {
        (p.lat(), p.lon())
    }

    #[test]
    fn a_route_across_the_town_is_what_the_camera_takes() {
        let (path, f) = town();
        let info = pack_info(&path).unwrap();
        assert_eq!(info, f.info());
        assert_eq!(info.id.len(), 32);
        assert!(f.contains(info.south + 0.001, info.west + 0.001) && !f.contains(0.0, 0.0));
        let (a, b) = (
            deg(fixture::at(50.0, 200.0)),
            deg(fixture::at(2000.0, 608.0)),
        );
        let Planned::Route { route: r } = f.plan(a, None, b, false).unwrap() else {
            panic!("no route")
        };
        let (pack_id, decoded) = session::decode(&r.bytes).expect("the camera's format");
        assert_eq!(dtt_core_hex(&pack_id), r.pack);
        assert!(
            decoded.edges.len() > 3 && r.meters > 1500.0 && r.seconds > 60,
            "{r:?}"
        );
        assert_eq!(r.steps.first().unwrap().turn, "depart");
        assert_eq!(r.steps.last().unwrap().turn, "arrive");
        assert!(r.line.len() >= 4 && r.line.len() % 2 == 0);
        assert!(
            distance_m((r.line[0], r.line[1]), a) < 60.0,
            "{}",
            r.start_off_m
        );
        let n = r.line.len();
        assert!(
            distance_m((r.line[n - 2], r.line[n - 1]), b) < 60.0,
            "{}",
            r.end_off_m
        );
        // Out at sea: no road; nonsense: an error, not a panic.
        assert_eq!(
            f.plan((10.0, 10.0), None, b, false).unwrap(),
            Planned::NoRoadAtStart
        );
        assert_eq!(
            f.plan(a, None, (10.0, 10.0), false).unwrap(),
            Planned::NoRoadAtEnd
        );
        assert!(f.plan((f64::NAN, 0.0), None, b, false).is_err());
        assert!(f.plan(a, Some(f64::NAN), (91.0, 0.0), false).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_moving_car_leaves_the_way_it_faces() {
        let (path, f) = town();
        let (a, b) = (
            deg(fixture::at(300.0, 200.0)),
            deg(fixture::at(2000.0, 608.0)),
        );
        let first = |course| match f.plan(a, Some(course), b, false).unwrap() {
            Planned::Route { route } => (route.line[0..4].to_vec(), route.meters),
            p => panic!("{p:?}"),
        };
        let (east, east_m) = first(90.0);
        let (west, west_m) = first(270.0);
        assert!(east[3] > east[1] && west[3] < west[1], "{east:?} {west:?}");
        assert!(west_m > east_m);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn places_are_found_by_name() {
        let (path, f) = town();
        assert!(f.search("zzzz", None, 10).is_empty());
        let all = f.search("a", None, 100);
        let some = f.search("e", None, 100);
        let found = if all.is_empty() { some } else { all };
        assert!(!found.is_empty(), "the town has names");
        for p in &found {
            assert!(f.contains(p.lat, p.lon) && !p.name.is_empty(), "{p:?}");
            assert!(
                [
                    "city", "town", "village", "suburb", "hamlet", "street", "point"
                ]
                .contains(&p.kind.as_str())
            );
        }
        assert!(f.search("a", Some((f64::NAN, 0.0)), 5).len() <= 5);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn what_is_not_a_pack_is_refused() {
        let path = std::env::temp_dir().join(format!("dtt-navplan-{}-bad", std::process::id()));
        std::fs::write(&path, b"DTTMAP01 and then nothing").unwrap();
        assert!(pack_info(&path).is_err() && PackFile::open(&path).is_err());
        assert!(pack_info(Path::new("/nonexistent/x.dttmap")).is_err());
        let _ = std::fs::remove_file(path);
    }

    fn dtt_core_hex(b: &[u8]) -> String {
        crate::encoding::hex(b)
    }
}
