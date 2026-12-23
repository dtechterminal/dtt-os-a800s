//! What is asked of OpenStreetMap, and reading the answer (Overpass API JSON).

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

/// Roads a camera beside them can belong to (no tracks, paths or service roads).
const ROADS: &str =
    "^(motorway|trunk|primary|secondary|tertiary|unclassified|residential|living_street)(_link)?$";

/// The query for one country: its speed cameras, the enforcement relations with their nodes, and
/// the roads each camera is on or beside (their shape gives the direction, their tags the limit).
pub fn query(country: &str) -> String {
    format!(
        r#"[out:json][timeout:180];
area["ISO3166-1"="{country}"][boundary=administrative]->.a;
node(area.a)[highway=speed_camera]->.n;
rel(area.a)[type=enforcement][enforcement~"maxspeed|average_speed|traffic_signals"]->.r;
node(r.r)->.m;
node(r.r:"device")->.e;
(.n;.e;)->.d;
(way(bn.d)[highway];way(around.d:25)[highway~"{ROADS}"];)->.w;
.a out ids;
(.n;.m;);out;
.r out;
.w out tags geom;
"#
    )
}

pub type Tags = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Pos {
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Deserialize)]
pub struct Member {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "ref")]
    pub id: u64,
    #[serde(default)]
    pub role: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Element {
    Node {
        id: u64,
        lat: f64,
        lon: f64,
        #[serde(default)]
        tags: Tags,
    },
    Way {
        #[serde(default)]
        tags: Tags,
        #[serde(default)]
        geometry: Vec<Option<Pos>>,
    },
    Relation {
        id: u64,
        #[serde(default)]
        tags: Tags,
        #[serde(default)]
        members: Vec<Member>,
    },
    Area {},
}

#[derive(Debug, Deserialize)]
struct Meta {
    timestamp_osm_base: String,
}

#[derive(Debug, Deserialize)]
struct Answer {
    osm3s: Meta,
    remark: Option<String>,
    elements: Vec<Element>,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub pos: Pos,
    pub tags: Tags,
}

#[derive(Debug)]
pub struct Way {
    pub tags: Tags,
    pub shape: Vec<Pos>,
}

#[derive(Debug)]
pub struct Relation {
    pub id: u64,
    pub tags: Tags,
    pub members: Vec<Member>,
}

/// One country's answer.
#[derive(Debug, Default)]
pub struct Data {
    /// The day the data is from, `YYYY-MM-DD`.
    pub date: String,
    pub nodes: HashMap<u64, Node>,
    pub ways: Vec<Way>,
    pub relations: Vec<Relation>,
}

/// Reads an answer. An incomplete one (Overpass answers 200 with a `remark` when it ran out of
/// time or memory) or one without the country's area is an error, never a short list.
pub fn read(json: &[u8]) -> Result<Data, String> {
    let a: Answer = serde_json::from_slice(json).map_err(|e| format!("not an answer: {e}"))?;
    if let Some(r) = a.remark {
        return Err(format!("incomplete: {r}"));
    }
    let date = a.osm3s.timestamp_osm_base.get(..10).unwrap_or_default();
    let digits = |r: std::ops::Range<usize>| {
        let part = date.as_bytes().get(r);
        part.is_some_and(|b| b.iter().all(u8::is_ascii_digit))
    };
    if !(digits(0..4) && digits(5..7) && digits(8..10)) {
        return Err("no date".into());
    }
    let mut d = Data {
        date: date.into(),
        ..Data::default()
    };
    let mut area = false;
    for e in a.elements {
        match e {
            Element::Area {} => area = true,
            Element::Node { id, lat, lon, tags } => {
                let pos = Pos { lat, lon };
                d.nodes.insert(id, Node { pos, tags });
            }
            Element::Way { tags, geometry } => d.ways.push(Way {
                tags,
                shape: geometry.into_iter().flatten().collect(),
            }),
            Element::Relation { id, tags, members } => {
                d.relations.push(Relation { id, tags, members });
            }
        }
    }
    if !area {
        return Err("the country's area is not there".into());
    }
    Ok(d)
}
