//! Speed-camera list (docs/CONTRACTS.md "Speed cameras", API.md §18): the list a paired phone
//! pushes (`PUT /api/v1/speedcams`), how camweb checks it, and the compact file the camera
//! keeps for `speedcamd`.
//!
//! The phone sends gzipped JSON:
//!
//! ```text
//! {"format":"dtt-speedcams","v":1,"version":"<string>","fetched_at":"<RFC 3339>",
//!  "sources":[{"name","licence","attribution","updated"}],
//!  "cameras":[{"id","lat","lon","type","limit_kmh","bearing_deg","bidirectional","layer"}]}
//! ```
//!
//! [`parse_json`] reads the (already gunzipped) document as a stream, so a 50,000-camera
//! list never sits in memory as text or as a JSON tree: every camera is checked and packed
//! into 12 bytes as it is read. Unknown fields are ignored (v1 changes are additive).
//!
//! The camera stores the checked list as one file ([`encode_store`]):
//!
//! ```text
//! "DTTSCAM1"                  8 bytes
//! header length               u32 LE, at most 64 KiB
//! header                      JSON: the GET summary {"version","count","fetched_at","sources"}
//! count                       u32 LE
//! records                     count × 12 bytes ([`Camera::encode`]), sorted by grid cell
//! id offsets                  (count + 1) × u32 LE into the id bytes, the first 0
//! id bytes                    the ids, UTF-8, back to back
//! ```
//!
//! Records are sorted by their 0.01° grid cell ([`cell_key`]), so a reader finds every camera
//! near a point with a binary search per cell and never needs the ids (speedcamd reads one
//! only to log a camera it passed).

use std::collections::BTreeMap;
use std::io::{self, Read};

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

/// `format` of the phone's document.
pub const FORMAT: &str = "dtt-speedcams";
/// `v` of the phone's document.
pub const LIST_VERSION: u32 = 1;
/// The gzipped body (`PUT /api/v1/speedcams`).
pub const MAX_GZIP_BYTES: usize = 2 << 20;
/// The document once gunzipped: about 140 bytes a camera at the most cameras allowed (7 MB),
/// with room to spare. More is refused as too large (a gzip bomb stops here).
pub const MAX_JSON_BYTES: u64 = 16 << 20;
/// Cameras in one list (default pending owner, speedcam/README.md "Defaults pending owner"):
/// 20 bytes each in speedcamd's memory (1.0 MB), 12 plus the id on `/data`; 40 times the
/// 1,244 cameras netbus.in lists for India today.
pub const MAX_CAMERAS: usize = 50_000;
/// Bytes of one camera id.
pub const MAX_ID_BYTES: usize = 64;
/// Entries of `sources`.
pub const MAX_SOURCES: usize = 16;
/// Characters of `version`.
pub const MAX_VERSION_CHARS: usize = 64;
/// Characters of each `sources` string.
pub const MAX_TEXT_CHARS: usize = 256;
/// Any one JSON string token while reading (guards memory: serde buffers a whole string).
const MAX_TOKEN_BYTES: usize = 4096;
/// The stored file's magic.
pub const STORE_MAGIC: &[u8; 8] = b"DTTSCAM1";
/// Largest stored header.
pub const MAX_HEADER_BYTES: usize = 64 << 10;
/// Grid cell, degrees (0.01° is about 1.1 km of latitude).
pub const CELL_DEG: f64 = 0.01;
/// One record.
pub const RECORD_BYTES: usize = 12;
/// Highest speed limit accepted, km/h.
pub const MAX_LIMIT_KMH: u64 = 250;

/// Distances of the early warning, metres: "Speed camera ahead, in N metres" (50 m steps).
pub const EARLY_DISTANCES_M: [u32; 16] = [
    250, 300, 350, 400, 450, 500, 550, 600, 650, 700, 750, 800, 850, 900, 950, 1000,
];
/// Limits with a spoken "Speed limit N" clip, km/h (every 5 from 20 to 120).
pub const SPOKEN_LIMITS_KMH: [u32; 21] = [
    20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90, 95, 100, 105, 110, 115, 120,
];
/// The fixed callouts, metres: "Camera in N metres".
pub const CALLOUTS_M: [u32; 3] = [200, 100, 10];

/// Every clip a speed-camera voice pack must have (`PUT /api/v1/speedcams/voice`; the format
/// is [`crate::voicepack`], checked with [`crate::voicepack::parse_with`]). The ids and their
/// English lines are in `voice/speedcam/catalog.toml` (voicegen's tests keep the two equal).
pub const VOICE_CLIPS: &[&str] = &[
    "sc_ahead_speed",
    "sc_ahead_red_light",
    "sc_ahead_average",
    "sc_ahead_mobile",
    "sc_ahead_other",
    "sc_in_250",
    "sc_in_300",
    "sc_in_350",
    "sc_in_400",
    "sc_in_450",
    "sc_in_500",
    "sc_in_550",
    "sc_in_600",
    "sc_in_650",
    "sc_in_700",
    "sc_in_750",
    "sc_in_800",
    "sc_in_850",
    "sc_in_900",
    "sc_in_950",
    "sc_in_1000",
    "sc_limit_20",
    "sc_limit_25",
    "sc_limit_30",
    "sc_limit_35",
    "sc_limit_40",
    "sc_limit_45",
    "sc_limit_50",
    "sc_limit_55",
    "sc_limit_60",
    "sc_limit_65",
    "sc_limit_70",
    "sc_limit_75",
    "sc_limit_80",
    "sc_limit_85",
    "sc_limit_90",
    "sc_limit_95",
    "sc_limit_100",
    "sc_limit_105",
    "sc_limit_110",
    "sc_limit_115",
    "sc_limit_120",
    "sc_at_200",
    "sc_at_100",
    "sc_at_10",
];

/// Said over the limit near a camera (`speedcam_overspeed`): "Watch your speed."
pub const CLIP_OVER_LIMIT: &str = "sc_over_limit";
/// The rest reminder (`speedcam_rest_reminder`): "You have been driving for a long time. Please take a break."
pub const CLIP_REST: &str = "sc_rest";
/// Clips newer than the first packs: a pack may lack them, and speedcamd then plays a chime in
/// their place. (Making them required would refuse every pack made before them.)
pub const OPTIONAL_VOICE_CLIPS: &[&str] = &[CLIP_OVER_LIMIT, CLIP_REST];

/// Camera type (`type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    SpeedFixed = 0,
    RedLight = 1,
    AverageSpeed = 2,
    Mobile = 3,
    Other = 4,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::SpeedFixed,
        Kind::RedLight,
        Kind::AverageSpeed,
        Kind::Mobile,
        Kind::Other,
    ];

    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "speed_fixed" => Kind::SpeedFixed,
            "red_light" => Kind::RedLight,
            "average_speed" => Kind::AverageSpeed,
            "mobile" => Kind::Mobile,
            "other" => Kind::Other,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::SpeedFixed => "speed_fixed",
            Kind::RedLight => "red_light",
            Kind::AverageSpeed => "average_speed",
            Kind::Mobile => "mobile",
            Kind::Other => "other",
        }
    }

    /// The clip that opens the early warning.
    pub fn ahead_clip(self) -> &'static str {
        match self {
            Kind::SpeedFixed => "sc_ahead_speed",
            Kind::RedLight => "sc_ahead_red_light",
            Kind::AverageSpeed => "sc_ahead_average",
            Kind::Mobile => "sc_ahead_mobile",
            Kind::Other => "sc_ahead_other",
        }
    }

    fn from_bits(b: u8) -> Option<Kind> {
        Kind::ALL.get(b as usize).copied()
    }
}

/// Where a record came from (`layer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Govt = 0,
    Osm = 1,
}

impl Layer {
    pub fn parse(s: &str) -> Option<Layer> {
        match s {
            "govt" => Some(Layer::Govt),
            "osm" => Some(Layer::Osm),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Layer::Govt => "govt",
            Layer::Osm => "osm",
        }
    }
}

/// One camera, packed. Coordinates in 1e-7 degrees (about 1 cm), bearing in tenths of a degree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub lat_e7: i32,
    pub lon_e7: i32,
    pub kind: Kind,
    /// km/h, 1–250.
    pub limit_kmh: Option<u8>,
    /// Direction the camera enforces (the travel direction it watches), 0–3599 tenths.
    pub bearing_ddeg: Option<u16>,
    pub bidirectional: bool,
    pub layer: Layer,
}

const NO_BEARING: u16 = 0xffff;

impl Camera {
    pub fn lat(&self) -> f64 {
        self.lat_e7 as f64 * 1e-7
    }

    pub fn lon(&self) -> f64 {
        self.lon_e7 as f64 * 1e-7
    }

    pub fn bearing_deg(&self) -> Option<f64> {
        self.bearing_ddeg.map(|b| b as f64 / 10.0)
    }

    /// `lat i32, lon i32, bearing u16 (0xffff none), limit u8 (0 none), flags u8` (LE).
    /// Flags: bits 0–2 the kind, bit 3 bidirectional, bit 4 layer `osm`.
    pub fn encode(&self) -> [u8; RECORD_BYTES] {
        let mut r = [0u8; RECORD_BYTES];
        r[0..4].copy_from_slice(&self.lat_e7.to_le_bytes());
        r[4..8].copy_from_slice(&self.lon_e7.to_le_bytes());
        r[8..10].copy_from_slice(&self.bearing_ddeg.unwrap_or(NO_BEARING).to_le_bytes());
        r[10] = self.limit_kmh.unwrap_or(0);
        r[11] = self.kind as u8
            | if self.bidirectional { 8 } else { 0 }
            | if self.layer == Layer::Osm { 16 } else { 0 };
        r
    }

    pub fn decode(r: &[u8]) -> Option<Camera> {
        if r.len() != RECORD_BYTES {
            return None;
        }
        let lat_e7 = i32::from_le_bytes(r[0..4].try_into().ok()?);
        let lon_e7 = i32::from_le_bytes(r[4..8].try_into().ok()?);
        let b = u16::from_le_bytes(r[8..10].try_into().ok()?);
        let flags = r[11];
        if !(-900_000_000..=900_000_000).contains(&lat_e7)
            || !(-1_800_000_000..=1_800_000_000).contains(&lon_e7)
            || (b != NO_BEARING && b >= 3600)
            || r[10] as u64 > MAX_LIMIT_KMH
            || flags & !0x1f != 0
        {
            return None;
        }
        Some(Camera {
            lat_e7,
            lon_e7,
            kind: Kind::from_bits(flags & 7)?,
            limit_kmh: (r[10] != 0).then_some(r[10]),
            bearing_ddeg: (b != NO_BEARING).then_some(b),
            bidirectional: flags & 8 != 0,
            layer: if flags & 16 != 0 {
                Layer::Osm
            } else {
                Layer::Govt
            },
        })
    }
}

/// Grid cell (row, column) of a point in 1e-7 degrees: 0.01° cells.
pub fn cell_of(lat_e7: i32, lon_e7: i32) -> (i32, i32) {
    (lat_e7.div_euclid(100_000), lon_e7.div_euclid(100_000))
}

/// One number per cell, in the order records are stored.
pub fn cell_key(row: i32, col: i32) -> u32 {
    ((row + 9000) as u32) * 36_001 + (col + 18_000) as u32
}

/// One entry of `sources`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub name: String,
    pub licence: String,
    pub attribution: String,
    pub updated: String,
}

/// `GET /api/v1/speedcams`, and the stored file's header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub version: String,
    pub count: usize,
    pub fetched_at: String,
    pub sources: Vec<Source>,
}

/// A checked list: the summary, the cameras sorted by cell, and their ids.
#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub summary: Summary,
    pub cameras: Vec<Camera>,
    /// Id `i` is `ids[id_ends[i-1]..id_ends[i]]` (from 0 for the first).
    pub ids: Vec<u8>,
    pub id_ends: Vec<u32>,
}

impl List {
    pub fn id(&self, i: usize) -> &str {
        let start = if i == 0 {
            0
        } else {
            self.id_ends[i - 1] as usize
        };
        std::str::from_utf8(&self.ids[start..self.id_ends[i] as usize]).unwrap_or("")
    }
}

/// Why a list was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    /// 413 `too_large`.
    TooLarge(String),
    /// 400 `bad_speedcams` with `details.reason`.
    Bad(String),
}

impl ListError {
    pub fn reason(&self) -> &str {
        match self {
            ListError::TooLarge(r) | ListError::Bad(r) => r,
        }
    }
}

impl std::fmt::Display for ListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

/// Passes bytes through, refusing a document longer than [`MAX_JSON_BYTES`] or any string
/// token longer than [`MAX_TOKEN_BYTES`] (serde_json buffers a whole string before checking
/// it, so one huge string would otherwise take that much memory).
struct Guard<R> {
    inner: R,
    total: u64,
    in_string: bool,
    escape: bool,
    run: usize,
    tripped: Option<ListError>,
}

impl<R: Read> Read for Guard<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.total += n as u64;
        if self.total > MAX_JSON_BYTES {
            self.tripped = Some(ListError::TooLarge(format!(
                "more than {MAX_JSON_BYTES} bytes once unzipped"
            )));
            return Err(io::Error::other("too large"));
        }
        for &b in &buf[..n] {
            if self.in_string {
                self.run += 1;
                if self.escape {
                    self.escape = false;
                } else if b == b'\\' {
                    self.escape = true;
                } else if b == b'"' {
                    self.in_string = false;
                }
                if self.run > MAX_TOKEN_BYTES {
                    self.tripped = Some(ListError::Bad(format!(
                        "a string longer than {MAX_TOKEN_BYTES} bytes"
                    )));
                    return Err(io::Error::other("string too long"));
                }
            } else if b == b'"' {
                self.in_string = true;
                self.run = 0;
            }
        }
        Ok(n)
    }
}

#[derive(Deserialize)]
struct CamIn {
    id: String,
    lat: f64,
    lon: f64,
    #[serde(rename = "type")]
    kind: String,
    limit_kmh: Option<u64>,
    bearing_deg: Option<f64>,
    bidirectional: bool,
    layer: String,
}

#[derive(Default)]
struct Acc {
    format: Option<String>,
    v: Option<u32>,
    version: Option<String>,
    fetched_at: Option<String>,
    sources: Option<Vec<Source>>,
    cameras: Vec<Camera>,
    have_cameras: bool,
    ids: Vec<u8>,
    id_ends: Vec<u32>,
    /// A refusal found while reading (the serde error then only carries it out).
    err: Option<ListError>,
}

fn check_camera(i: usize, c: CamIn) -> Result<(Camera, String), ListError> {
    let bad = |m: String| ListError::Bad(format!("camera {i}: {m}"));
    if c.id.is_empty() || c.id.len() > MAX_ID_BYTES || c.id.chars().any(char::is_control) {
        return Err(bad(format!(
            "id must be 1-{MAX_ID_BYTES} bytes without control characters"
        )));
    }
    if !c.lat.is_finite() || !(-90.0..=90.0).contains(&c.lat) {
        return Err(bad("lat out of range".into()));
    }
    if !c.lon.is_finite() || !(-180.0..=180.0).contains(&c.lon) {
        return Err(bad("lon out of range".into()));
    }
    let kind = Kind::parse(&c.kind).ok_or_else(|| bad(format!("unknown type {:?}", c.kind)))?;
    let layer =
        Layer::parse(&c.layer).ok_or_else(|| bad(format!("unknown layer {:?}", c.layer)))?;
    let limit_kmh = match c.limit_kmh {
        None => None,
        Some(l) if (1..=MAX_LIMIT_KMH).contains(&l) => Some(l as u8),
        Some(_) => return Err(bad(format!("limit_kmh must be 1-{MAX_LIMIT_KMH}"))),
    };
    let bearing_ddeg = match c.bearing_deg {
        None => None,
        Some(b) if b.is_finite() && (0.0..=360.0).contains(&b) => {
            Some(((b * 10.0).round() as u32 % 3600) as u16)
        }
        Some(_) => return Err(bad("bearing_deg must be 0-360".into())),
    };
    Ok((
        Camera {
            lat_e7: (c.lat * 1e7).round() as i32,
            lon_e7: (c.lon * 1e7).round() as i32,
            kind,
            limit_kmh,
            bearing_ddeg,
            bidirectional: c.bidirectional,
            layer,
        },
        c.id,
    ))
}

struct CamerasSeed<'a>(&'a mut Acc);

impl<'de> DeserializeSeed<'de> for CamerasSeed<'_> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for CamerasSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list of cameras")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let acc = self.0;
        acc.have_cameras = true;
        loop {
            let i = acc.cameras.len();
            let c = match seq.next_element::<CamIn>() {
                Ok(Some(c)) => c,
                Ok(None) => return Ok(()),
                Err(e) => {
                    if acc.err.is_none() {
                        acc.err = Some(ListError::Bad(format!("camera {i}: {e}")));
                    }
                    return Err(e);
                }
            };
            if i >= MAX_CAMERAS {
                acc.err = Some(ListError::TooLarge(format!(
                    "more than {MAX_CAMERAS} cameras"
                )));
                return Err(de::Error::custom("too many cameras"));
            }
            match check_camera(i, c) {
                Ok((cam, id)) => {
                    acc.cameras.push(cam);
                    acc.ids.extend_from_slice(id.as_bytes());
                    acc.id_ends.push(acc.ids.len() as u32);
                }
                Err(e) => {
                    acc.err = Some(e);
                    return Err(de::Error::custom("bad camera"));
                }
            }
        }
    }
}

struct SourcesSeed;

impl<'de> DeserializeSeed<'de> for SourcesSeed {
    type Value = Result<Vec<Source>, ListError>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for SourcesSeed {
    type Value = Result<Vec<Source>, ListError>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list of sources")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while let Some(s) = seq.next_element::<Source>()? {
            if out.len() == MAX_SOURCES {
                return Ok(Err(ListError::Bad(format!(
                    "more than {MAX_SOURCES} sources"
                ))));
            }
            for (field, v) in [
                ("name", &s.name),
                ("licence", &s.licence),
                ("attribution", &s.attribution),
                ("updated", &s.updated),
            ] {
                if v.chars().count() > MAX_TEXT_CHARS || v.chars().any(char::is_control) {
                    return Ok(Err(ListError::Bad(format!(
                        "source {}: {field} must be at most {MAX_TEXT_CHARS} printable characters",
                        out.len()
                    ))));
                }
            }
            out.push(s);
        }
        Ok(Ok(out))
    }
}

struct TopSeed<'a>(&'a mut Acc);

impl<'de> DeserializeSeed<'de> for TopSeed<'_> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for TopSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a dtt-speedcams document")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let acc = self.0;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "format" => acc.format = Some(map.next_value()?),
                "v" => acc.v = Some(map.next_value()?),
                "version" => acc.version = Some(map.next_value()?),
                "fetched_at" => acc.fetched_at = Some(map.next_value()?),
                "sources" => match map.next_value_seed(SourcesSeed)? {
                    Ok(s) => acc.sources = Some(s),
                    Err(e) => {
                        acc.err = Some(e);
                        return Err(de::Error::custom("bad sources"));
                    }
                },
                "cameras" => map.next_value_seed(CamerasSeed(&mut *acc))?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// Reads and checks a gunzipped list (see the module comment). On success the cameras are
/// sorted by grid cell, ready for [`encode_store`].
pub fn parse_json<R: Read>(r: R) -> Result<List, ListError> {
    let mut guard = Guard {
        inner: r,
        total: 0,
        in_string: false,
        escape: false,
        run: 0,
        tripped: None,
    };
    let mut acc = Acc::default();
    let res = {
        let mut de = serde_json::Deserializer::from_reader(io::BufReader::new(&mut guard));
        TopSeed(&mut acc)
            .deserialize(&mut de)
            .and_then(|()| de.end())
    };
    if let Err(e) = res {
        return Err(guard
            .tripped
            .or(acc.err)
            .unwrap_or_else(|| ListError::Bad(format!("invalid JSON: {e}"))));
    }
    let bad = |m: &str| Err(ListError::Bad(m.to_string()));
    if acc.format.as_deref() != Some(FORMAT) {
        return bad("format must be \"dtt-speedcams\"");
    }
    if acc.v != Some(LIST_VERSION) {
        return bad("v must be 1");
    }
    let Some(version) = acc.version else {
        return bad("version missing");
    };
    if version.is_empty()
        || version.chars().count() > MAX_VERSION_CHARS
        || version.chars().any(char::is_control)
    {
        return bad("version must be 1-64 printable characters");
    }
    let Some(fetched_at) = acc.fetched_at else {
        return bad("fetched_at missing");
    };
    if crate::time::parse_rfc3339(&fetched_at).is_none() {
        return bad("fetched_at is not an RFC 3339 time");
    }
    let Some(sources) = acc.sources else {
        return bad("sources missing");
    };
    if !acc.have_cameras {
        return bad("cameras missing");
    }
    let n = acc.cameras.len();
    // Unique ids: sort indices by id bytes, compare neighbours.
    let id_of = |i: usize| -> &[u8] {
        let s = if i == 0 {
            0
        } else {
            acc.id_ends[i - 1] as usize
        };
        &acc.ids[s..acc.id_ends[i] as usize]
    };
    let mut order: Vec<u32> = (0..n as u32).collect();
    order.sort_unstable_by(|a, b| id_of(*a as usize).cmp(id_of(*b as usize)));
    if let Some(w) = order
        .windows(2)
        .find(|w| id_of(w[0] as usize) == id_of(w[1] as usize))
    {
        return Err(ListError::Bad(format!(
            "duplicate id {}",
            String::from_utf8_lossy(id_of(w[0] as usize))
        )));
    }
    // Sort by cell (stable, so a list's own order is kept within a cell).
    order.sort_by_key(|&i| {
        let c = &acc.cameras[i as usize];
        let (r, col) = cell_of(c.lat_e7, c.lon_e7);
        cell_key(r, col)
    });
    let mut cameras = Vec::with_capacity(n);
    let mut ids = Vec::with_capacity(acc.ids.len());
    let mut id_ends = Vec::with_capacity(n);
    for &i in &order {
        cameras.push(acc.cameras[i as usize]);
        ids.extend_from_slice(id_of(i as usize));
        id_ends.push(ids.len() as u32);
    }
    Ok(List {
        summary: Summary {
            version,
            count: n,
            fetched_at,
            sources,
        },
        cameras,
        ids,
        id_ends,
    })
}

/// The stored file for a checked list (sorted, as [`parse_json`] returns it).
pub fn encode_store(list: &List) -> Vec<u8> {
    let header = serde_json::to_vec(&list.summary).expect("summary serialises");
    let n = list.cameras.len();
    let mut out =
        Vec::with_capacity(16 + header.len() + n * (RECORD_BYTES + 4) + 4 + list.ids.len());
    out.extend_from_slice(STORE_MAGIC);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&(n as u32).to_le_bytes());
    for c in &list.cameras {
        out.extend_from_slice(&c.encode());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    for e in &list.id_ends {
        out.extend_from_slice(&e.to_le_bytes());
    }
    out.extend_from_slice(&list.ids);
    out
}

/// A stored file's header and records, without the ids.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    pub summary: Summary,
    pub cameras: Vec<Camera>,
    /// File offset of the id offsets table (for [`read_id`]).
    pub ids_at: u64,
}

fn read_u32<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn invalid(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

/// Reads only the summary of a stored file.
pub fn read_summary<R: Read>(r: &mut R) -> io::Result<Summary> {
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != STORE_MAGIC {
        return Err(invalid("not a speed-camera store"));
    }
    let hlen = read_u32(r)? as usize;
    if hlen > MAX_HEADER_BYTES {
        return Err(invalid("header too long"));
    }
    let mut h = vec![0u8; hlen];
    r.read_exact(&mut h)?;
    serde_json::from_slice(&h).map_err(|e| invalid(&format!("header: {e}")))
}

/// Reads the summary and every record of a stored file, checking each record and the cell
/// order. The ids stay on disk.
pub fn read_store<R: Read>(r: &mut R) -> io::Result<Stored> {
    let summary = read_summary(r)?;
    let n = read_u32(r)? as usize;
    if n > MAX_CAMERAS || n != summary.count {
        return Err(invalid("camera count out of range"));
    }
    let mut raw = vec![0u8; n * RECORD_BYTES];
    r.read_exact(&mut raw)?;
    let mut cameras = Vec::with_capacity(n);
    let mut last = 0u32;
    for rec in raw.as_chunks::<RECORD_BYTES>().0 {
        let c = Camera::decode(rec).ok_or_else(|| invalid("bad record"))?;
        let (row, col) = cell_of(c.lat_e7, c.lon_e7);
        let k = cell_key(row, col);
        if k < last {
            return Err(invalid("records not in cell order"));
        }
        last = k;
        cameras.push(c);
    }
    Ok(Stored {
        summary,
        cameras,
        ids_at: 0,
    })
}

/// Reads a stored file from a path, with `ids_at` filled in.
pub fn open_store(path: &std::path::Path) -> io::Result<(std::fs::File, Stored)> {
    let f = std::fs::File::open(path)?;
    let mut r = io::BufReader::new(&f);
    let mut st = read_store(&mut r)?;
    let mut magic_and_len = [0u8; 12];
    {
        use std::os::unix::fs::FileExt as _;
        f.read_exact_at(&mut magic_and_len, 0)?;
    }
    let hlen = u32::from_le_bytes(magic_and_len[8..12].try_into().unwrap()) as u64;
    st.ids_at = 12 + hlen + 4 + (st.cameras.len() * RECORD_BYTES) as u64;
    Ok((f, st))
}

/// Id of record `i` of a stored file opened with [`open_store`] (`st.cameras` may have been
/// moved out: the count comes from the summary).
pub fn read_id(f: &std::fs::File, st: &Stored, i: usize) -> io::Result<String> {
    use std::os::unix::fs::FileExt as _;
    if i >= st.summary.count {
        return Err(invalid("no such record"));
    }
    let mut b = [0u8; 8];
    f.read_exact_at(&mut b, st.ids_at + 4 * i as u64)?;
    let s = u32::from_le_bytes(b[0..4].try_into().unwrap());
    let e = u32::from_le_bytes(b[4..8].try_into().unwrap());
    if e < s || (e - s) as usize > MAX_ID_BYTES {
        return Err(invalid("bad id offsets"));
    }
    let mut id = vec![0u8; (e - s) as usize];
    let base = st.ids_at + 4 * (st.summary.count as u64 + 1);
    f.read_exact_at(&mut id, base + s as u64)?;
    String::from_utf8(id).map_err(|_| invalid("id not UTF-8"))
}

/// Files in the camera's speed-camera directory (`/data/speedcams`).
pub const STORE_FILE: &str = "speedcams.bin";
pub const VOICE_FILE: &str = "voice.dttvoice";
pub const SETTINGS_FILE: &str = "settings.json";

/// Setting ids in `GET /api/v1/settings` (group "Speed cameras", `apply: live`).
pub const SETTING_ALERTS: &str = "speedcam_alerts";
pub const SETTING_VOLUME: &str = "speedcam_volume";
pub const SETTING_TYPES: &str = "speedcam_types";
/// `ON`: with the speaker off, alerts are still spoken, at [`SPEAKER_OFF_VOLUME`] (owner,
/// 20 Dec 2026). Default `OFF`: with the speaker off they are on the screen only.
pub const SETTING_SPEAK_WHEN_OFF: &str = "speedcam_speak_when_speaker_off";
/// `ON` (default): too fast near a camera whose limit is known, the screen shows it and the
/// camera says so.
pub const SETTING_OVERSPEED: &str = "speedcam_overspeed";
/// How far over the limit counts ([`OVERSPEED_TOLERANCES`], km/h).
pub const SETTING_OVERSPEED_TOLERANCE: &str = "speedcam_overspeed_tolerance";
/// `OFF` (default) or minutes of driving ([`REST_MINUTES`]) until the rest reminder.
pub const SETTING_REST: &str = "speedcam_rest_reminder";
/// `speedcam_overspeed_tolerance` options, km/h.
pub const OVERSPEED_TOLERANCES: [u8; 5] = [0, 5, 10, 15, 20];
/// `speedcam_rest_reminder` options besides `OFF`, minutes.
pub const REST_MINUTES: [u16; 3] = [90, 120, 180];
/// The level of an alert spoken with the speaker off (`speedcam_speak_when_speaker_off`): the
/// quietest speaker step, the stock "Low" (speaker steps 0/40/70/100), never above
/// `speedcam_volume`.
pub const SPEAKER_OFF_VOLUME: u8 = 40;
/// `speedcam_volume` options: "0" (screen only) to "100" in steps of 10.
pub const VOLUME_STEPS: [u8; 11] = [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];

/// Which camera types are announced (`speedcam_types`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Types {
    /// Every type.
    #[default]
    All,
    /// Not `mobile` or `other`.
    NoMobile,
    /// `speed_fixed` and `average_speed` only.
    SpeedOnly,
}

impl Types {
    pub const OPTIONS: [(Types, &'static str, &'static str); 3] = [
        (Types::All, "ALL", "All cameras"),
        (Types::NoMobile, "NO_MOBILE", "Fixed cameras only"),
        (Types::SpeedOnly, "SPEED_ONLY", "Speed cameras only"),
    ];

    pub fn parse(s: &str) -> Option<Types> {
        Types::OPTIONS.iter().find(|o| o.1 == s).map(|o| o.0)
    }

    pub fn name(self) -> &'static str {
        Types::OPTIONS
            .iter()
            .find(|o| o.0 == self)
            .map(|o| o.1)
            .unwrap()
    }

    pub fn allows(self, k: Kind) -> bool {
        match self {
            Types::All => true,
            Types::NoMobile => !matches!(k, Kind::Mobile | Kind::Other),
            Types::SpeedOnly => matches!(k, Kind::SpeedFixed | Kind::AverageSpeed),
        }
    }
}

/// `settings.json` in the speed-camera directory: written by camweb, read by speedcamd.
/// A missing or unreadable file means the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub alerts: bool,
    /// 0–100.
    pub volume: u8,
    pub types: Types,
    /// `speedcam_speak_when_speaker_off`: with the speaker off, speak at
    /// [`SPEAKER_OFF_VOLUME`] instead of showing the alert on the screen only.
    pub speak_when_speaker_off: bool,
    /// `speedcam_overspeed`.
    pub overspeed: bool,
    /// `speedcam_overspeed_tolerance`, km/h.
    pub overspeed_tolerance: u8,
    /// `speedcam_rest_reminder`, minutes; 0 is off.
    pub rest_min: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            alerts: true,
            volume: 70,
            types: Types::All,
            speak_when_speaker_off: false,
            overspeed: true,
            overspeed_tolerance: 5,
            rest_min: 0,
        }
    }
}

impl Settings {
    /// Parses the file; anything unreadable gives the defaults, out-of-range volumes are clamped.
    pub fn from_json(b: &[u8]) -> Settings {
        let mut s: Settings = serde_json::from_slice(b).unwrap_or_default();
        s.volume = s.volume.min(100);
        s.overspeed_tolerance = s.overspeed_tolerance.min(50);
        if s.rest_min != 0 && !REST_MINUTES.contains(&s.rest_min) {
            s.rest_min = 0;
        }
        s
    }
}

/// Counts per type, for logs and tests.
pub fn count_by_kind(cameras: &[Camera]) -> BTreeMap<&'static str, usize> {
    let mut m = BTreeMap::new();
    for c in cameras {
        *m.entry(c.kind.name()).or_insert(0) += 1;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn doc(cams: &str) -> String {
        format!(
            r#"{{"format":"dtt-speedcams","v":1,"version":"2026-12-20.1","fetched_at":"2026-12-20T06:00:00Z",
               "sources":[{{"name":"netbus","licence":"x","attribution":"netbus.in","updated":"2026-12-19"}}],
               "cameras":[{cams}],"future":{{"x":[1,2]}}}}"#
        )
    }

    const A: &str = r#"{"id":"g1","lat":12.9716,"lon":77.5946,"type":"speed_fixed","limit_kmh":60,"bearing_deg":90.0,"bidirectional":false,"layer":"govt"}"#;
    const B: &str = r#"{"id":"o2","lat":28.6139,"lon":77.209,"type":"red_light","limit_kmh":null,"bearing_deg":null,"bidirectional":true,"layer":"osm","extra":1}"#;
    const C: &str = r#"{"id":"o3","lat":12.9800,"lon":77.5946,"type":"mobile","bidirectional":false,"layer":"osm"}"#;

    fn parse(s: &str) -> Result<List, ListError> {
        parse_json(s.as_bytes())
    }

    #[test]
    fn parses_sorts_and_round_trips_through_the_store() {
        let l = parse(&doc(&[B, A, C].join(","))).unwrap();
        assert_eq!(l.summary.count, 3);
        assert_eq!(l.summary.version, "2026-12-20.1");
        assert_eq!(l.summary.sources[0].attribution, "netbus.in");
        // Bangalore (two cells) before Delhi.
        assert_eq!(l.id(0), "g1");
        assert_eq!(l.id(1), "o3");
        assert_eq!(l.id(2), "o2");
        let a = l.cameras[0];
        assert_eq!(a.kind, Kind::SpeedFixed);
        assert_eq!(a.limit_kmh, Some(60));
        assert_eq!(a.bearing_deg(), Some(90.0));
        assert!((a.lat() - 12.9716).abs() < 1e-7);
        assert_eq!(l.cameras[2].limit_kmh, None);
        assert!(l.cameras[2].bidirectional);
        assert_eq!(l.cameras[2].layer, Layer::Osm);

        let bytes = encode_store(&l);
        let st = read_store(&mut bytes.as_slice()).unwrap();
        assert_eq!(st.summary, l.summary);
        assert_eq!(st.cameras, l.cameras);
        assert_eq!(read_summary(&mut bytes.as_slice()).unwrap(), l.summary);

        let dir = std::env::temp_dir().join(format!("dtt-sc-core-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.bin");
        std::fs::write(&p, &bytes).unwrap();
        let (f, st) = open_store(&p).unwrap();
        assert_eq!(read_id(&f, &st, 0).unwrap(), "g1");
        assert_eq!(read_id(&f, &st, 2).unwrap(), "o2");
        assert!(read_id(&f, &st, 3).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_list_is_fine() {
        let l = parse(&doc("")).unwrap();
        assert_eq!(l.summary.count, 0);
        let st = read_store(&mut encode_store(&l).as_slice()).unwrap();
        assert!(st.cameras.is_empty());
    }

    fn reason(s: &str) -> String {
        parse(s).unwrap_err().reason().to_string()
    }

    #[test]
    fn every_bad_field_is_refused() {
        let cam = |f: &str, v: &str| {
            let mut m: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(A).unwrap();
            m.insert(f.into(), serde_json::from_str(v).unwrap());
            doc(&serde_json::Value::Object(m).to_string())
        };
        assert!(reason(&cam("lat", "91")).contains("lat out of range"));
        assert!(reason(&cam("lat", "-90.0001")).contains("lat out of range"));
        assert!(reason(&cam("lon", "180.5")).contains("lon out of range"));
        assert!(reason(&cam("type", "\"laser\"")).contains("unknown type"));
        assert!(reason(&cam("layer", "\"x\"")).contains("unknown layer"));
        assert!(reason(&cam("limit_kmh", "0")).contains("limit_kmh"));
        assert!(reason(&cam("limit_kmh", "251")).contains("limit_kmh"));
        assert!(reason(&cam("limit_kmh", "60.5")).starts_with("camera 0:"));
        assert!(reason(&cam("bearing_deg", "360.1")).contains("bearing_deg"));
        assert!(reason(&cam("bearing_deg", "-1")).contains("bearing_deg"));
        assert!(reason(&cam("id", "\"\"")).contains("id must be"));
        assert!(reason(&cam("id", &format!("\"{}\"", "x".repeat(65)))).contains("id must be"));
        assert!(reason(&cam("lat", "\"12\"")).starts_with("camera 0:"));
        assert!(reason(&doc(&A.replace("12.9716", "1e400"))).starts_with("camera 0:"));
        assert_eq!(
            reason(&doc(&[A, C, A].join(","))),
            "duplicate id g1".to_string()
        );
        // bearing 360 is 0.
        let l = parse(&cam("bearing_deg", "360")).unwrap();
        assert_eq!(l.cameras[0].bearing_ddeg, Some(0));
    }

    #[test]
    fn document_level_checks() {
        let d = doc(A);
        assert!(reason(&d.replace("dtt-speedcams", "x")).contains("format"));
        assert!(reason(&d.replace("\"v\":1", "\"v\":2")).contains("v must be 1"));
        assert!(reason(&d.replace("2026-12-20T06:00:00Z", "yesterday")).contains("RFC 3339"));
        assert!(reason(&d.replace("\"version\":\"2026-12-20.1\",", "")).contains("version"));
        assert!(reason(&d.replace("\"2026-12-20.1\"", "\"\"")).contains("version"));
        assert!(reason("[1,2]").contains("invalid JSON"));
        assert!(reason(&format!("{d} trailing")).contains("invalid JSON"));
        assert!(reason(&d[..d.len() - 5]).starts_with(""));
        let no_cams = r#"{"format":"dtt-speedcams","v":1,"version":"a","fetched_at":"2026-12-20T06:00:00Z","sources":[]}"#;
        assert_eq!(reason(no_cams), "cameras missing");
        let many = (0..17)
            .map(|_| r#"{"name":"a","licence":"b","attribution":"c","updated":"d"}"#)
            .collect::<Vec<_>>()
            .join(",");
        let s = d.replace(
            r#"[{"name":"netbus","licence":"x","attribution":"netbus.in","updated":"2026-12-19"}]"#,
            &format!("[{many}]"),
        );
        assert_eq!(reason(&s), "more than 16 sources");
    }

    #[test]
    fn size_guards() {
        let huge = format!("\"{}\"", "y".repeat(MAX_TOKEN_BYTES + 10));
        let d = doc(A).replace("\"2026-12-19\"", &huge);
        assert!(reason(&d).contains("string longer"));
        // A long document of whitespace trips the total limit without allocating it.
        struct Spaces(u64);
        impl Read for Spaces {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    return Ok(0);
                }
                let n = b.len().min(self.0 as usize);
                b[..n].fill(b' ');
                self.0 -= n as u64;
                Ok(n)
            }
        }
        let e = parse_json(Spaces(MAX_JSON_BYTES + 10)).unwrap_err();
        assert!(matches!(e, ListError::TooLarge(_)), "{e:?}");
    }

    #[test]
    fn too_many_cameras() {
        let mut s = String::from(
            r#"{"format":"dtt-speedcams","v":1,"version":"a","fetched_at":"2026-12-20T06:00:00Z","sources":[],"cameras":["#,
        );
        for i in 0..=MAX_CAMERAS {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                r#"{{"id":"{i}","lat":20,"lon":78,"type":"other","bidirectional":true,"layer":"osm"}}"#
            ));
        }
        s.push_str("]}");
        let e = parse(&s).unwrap_err();
        assert!(matches!(e, ListError::TooLarge(_)), "{e:?}");
    }

    #[test]
    fn settings_defaults_and_filters() {
        assert_eq!(Settings::from_json(b"garbage"), Settings::default());
        let s = Settings::from_json(br#"{"alerts":false,"volume":250,"types":"SPEED_ONLY"}"#);
        assert!(!s.alerts);
        assert_eq!(s.volume, 100);
        assert_eq!(s.types, Types::SpeedOnly);
        assert_eq!(Settings::from_json(br#"{"volume":30}"#).types, Types::All);
        // A file from before the setting: off (screen only with the speaker off).
        assert!(
            !Settings::from_json(br#"{"alerts":true,"volume":70,"types":"ALL"}"#)
                .speak_when_speaker_off
        );
        assert!(Settings::from_json(br#"{"speak_when_speaker_off":true}"#).speak_when_speaker_off);
        assert!(Types::SpeedOnly.allows(Kind::AverageSpeed));
        assert!(!Types::SpeedOnly.allows(Kind::RedLight));
        assert!(Types::NoMobile.allows(Kind::RedLight));
        assert!(!Types::NoMobile.allows(Kind::Mobile));
        assert_eq!(Types::parse("NO_MOBILE"), Some(Types::NoMobile));
        assert_eq!(
            serde_json::to_string(&Settings::default()).unwrap(),
            r#"{"alerts":true,"volume":70,"types":"ALL","speak_when_speaker_off":false,"overspeed":true,"overspeed_tolerance":5,"rest_min":0}"#
        );
        // A file from before the overspeed warning and the rest reminder: their defaults.
        let old = Settings::from_json(br#"{"alerts":true,"volume":70,"types":"ALL"}"#);
        assert_eq!(old, Settings::default());
        let s = Settings::from_json(br#"{"rest_min":7,"overspeed_tolerance":200}"#);
        assert_eq!((s.rest_min, s.overspeed_tolerance), (0, 50));
        assert_eq!(Settings::from_json(br#"{"rest_min":120}"#).rest_min, 120);
    }

    #[test]
    fn records_and_cells() {
        let c = Camera {
            lat_e7: -123_456_789,
            lon_e7: 1_799_999_999,
            kind: Kind::Other,
            limit_kmh: Some(250),
            bearing_ddeg: Some(3599),
            bidirectional: true,
            layer: Layer::Osm,
        };
        assert_eq!(Camera::decode(&c.encode()), Some(c));
        let mut bad = c.encode();
        bad[11] = 7;
        assert_eq!(Camera::decode(&bad), None);
        assert_eq!(cell_of(-1, 1), (-1, 0));
        assert!(cell_key(-9000, -18000) < cell_key(-9000, -17999));
        assert!(cell_key(-9000, 18000) < cell_key(-8999, -18000));
        // Out-of-order records are refused.
        let l = parse(&doc(&[A, B].join(","))).unwrap();
        let mut bytes = encode_store(&l);
        let hlen = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let r0 = 12 + hlen + 4;
        let (a, b) = bytes[r0..r0 + 24].split_at_mut(12);
        a.swap_with_slice(b);
        assert!(read_store(&mut bytes.as_slice()).is_err());
    }

    #[test]
    fn voice_clip_ids_cover_every_phrase() {
        for k in Kind::ALL {
            assert!(VOICE_CLIPS.contains(&k.ahead_clip()));
        }
        for d in EARLY_DISTANCES_M {
            assert!(VOICE_CLIPS.contains(&format!("sc_in_{d}").as_str()));
        }
        for l in SPOKEN_LIMITS_KMH {
            assert!(VOICE_CLIPS.contains(&format!("sc_limit_{l}").as_str()));
        }
        for c in CALLOUTS_M {
            assert!(VOICE_CLIPS.contains(&format!("sc_at_{c}").as_str()));
        }
        assert_eq!(
            VOICE_CLIPS.len(),
            Kind::ALL.len() + EARLY_DISTANCES_M.len() + SPOKEN_LIMITS_KMH.len() + 3
        );
        assert!(VOICE_CLIPS.len() + OPTIONAL_VOICE_CLIPS.len() <= crate::voicepack::MAX_CLIPS);
        assert!(!OPTIONAL_VOICE_CLIPS.iter().any(|c| VOICE_CLIPS.contains(c)));
    }
}
