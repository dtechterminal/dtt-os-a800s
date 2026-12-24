//! The `DTTMAP01` pack file.
//!
//! ```text
//! header   magic "DTTMAP01", version, lengths, box, id, dates, section table, name, credit,
//!          CRC-32 of the header
//! sections map tiles (three levels), graph nodes, edges, shapes, names, restrictions, cells,
//!          search index, each padded to a page
//! page CRC one CRC-32 per 8 KiB page of everything before it
//! ```
//!
//! All integers are little-endian. A reader checks the header's CRC when it opens the file and
//! every page's CRC when it first reads it ([`crate::reader`]); nothing else is trusted.

use crate::crc::crc32;
use crate::geo::Pt;
use crate::varint::Cur;

/// File magic.
pub const MAGIC: &[u8; 8] = b"DTTMAP01";
/// Format version this code writes and reads.
pub const VERSION: u32 = 1;
/// Page size for reads and page checksums.
pub const PAGE: usize = 8192;
/// File name ending.
pub const EXT: &str = "dttmap";
/// The credit every screen that shows the map must carry (ODbL).
pub const CREDIT: &str = "© OpenStreetMap contributors";

/// Map tile levels: (tile size as a power of two in micro-degrees, coordinate shift).
/// Every level has 4096 units across a tile.
pub const LEVELS: [(u32, u32); 3] = [(14, 2), (17, 5), (20, 8)];
/// Units across a tile.
pub const TILE_UNITS: i32 = 4096;
/// Added to coordinates so tile numbers are never negative.
pub const BIAS_X: i64 = 180_000_000;
/// Added to latitudes.
pub const BIAS_Y: i64 = 90_000_000;

/// Cell size of the position-to-edge index, as a power of two in micro-degrees (about 900 m).
pub const CELL_SHIFT: u32 = 13;

/// Section ids.
pub mod sec {
    /// Tile directory and blocks of level 0 (streets).
    pub const TILES0: u32 = 1;
    /// Level 1 (town).
    pub const TILES1: u32 = 2;
    /// Level 2 (country).
    pub const TILES2: u32 = 3;
    /// Graph nodes, 12 bytes each.
    pub const NODES: u32 = 10;
    /// Directed edges, 24 bytes each.
    pub const EDGES: u32 = 11;
    /// Edge shapes.
    pub const SHAPES: u32 = 12;
    /// Road names.
    pub const NAMES: u32 = 13;
    /// Turn restrictions, 12 bytes each.
    pub const RESTR: u32 = 14;
    /// Position-to-edge cells.
    pub const CELLS: u32 = 15;
    /// Search index (phone only).
    pub const SEARCH: u32 = 20;
    /// Page checksums.
    pub const PAGECRC: u32 = 30;
}

/// Bytes of a node record.
pub const NODE_LEN: u64 = 12;
/// Bytes of an edge record.
pub const EDGE_LEN: u64 = 24;
/// Bytes of a restriction record.
pub const RESTR_LEN: u64 = 12;
/// "No shape": the edge is a straight line.
pub const NO_SHAPE: u32 = u32::MAX;

/// What a map feature is. Roads 0–15 (also the graph's edge class), then lines, areas, places.
pub mod kind {
    /// Motorway.
    pub const MOTORWAY: u8 = 0;
    /// Trunk road.
    pub const TRUNK: u8 = 1;
    /// Primary road.
    pub const PRIMARY: u8 = 2;
    /// Secondary road.
    pub const SECONDARY: u8 = 3;
    /// Tertiary road.
    pub const TERTIARY: u8 = 4;
    /// Minor through road.
    pub const UNCLASSIFIED: u8 = 5;
    /// Residential street.
    pub const RESIDENTIAL: u8 = 6;
    /// Living street.
    pub const LIVING: u8 = 7;
    /// Service road, parking aisle.
    pub const SERVICE: u8 = 8;
    /// Track.
    pub const TRACK: u8 = 9;
    /// Pedestrian street (drawn, never routed).
    pub const PEDESTRIAN: u8 = 10;
    /// Ferry.
    pub const FERRY: u8 = 11;
    /// Last road kind.
    pub const ROAD_MAX: u8 = 15;
    /// Railway.
    pub const RAIL: u8 = 32;
    /// River or canal centre line.
    pub const RIVER: u8 = 40;
    /// Stream.
    pub const STREAM: u8 = 41;
    /// First area kind.
    pub const AREA_MIN: u8 = 64;
    /// Land inside a coastline (islands), drawn over [`SEA`].
    pub const LAND: u8 = 64;
    /// Open sea: the whole box of a pack whose coastlines all close.
    pub const SEA: u8 = 69;
    /// Built-up area.
    pub const BUILTUP: u8 = 65;
    /// Park, grass, pitch.
    pub const PARK: u8 = 66;
    /// Forest, wood.
    pub const FOREST: u8 = 67;
    /// Lake, river bank, basin.
    pub const WATER: u8 = 68;
    /// Last area kind.
    pub const AREA_MAX: u8 = 95;
    /// City.
    pub const CITY: u8 = 96;
    /// Town.
    pub const TOWN: u8 = 97;
    /// Village.
    pub const VILLAGE: u8 = 98;
    /// Suburb, quarter, neighbourhood.
    pub const SUBURB: u8 = 99;
    /// Hamlet, locality.
    pub const HAMLET: u8 = 100;
    /// A named point (fuel, parking, station…): search only.
    pub const POI: u8 = 110;
    /// A street, in the search index.
    pub const STREET: u8 = 111;

    /// A road.
    pub fn is_road(k: u8) -> bool {
        k <= ROAD_MAX
    }
    /// An area.
    pub fn is_area(k: u8) -> bool {
        (AREA_MIN..=AREA_MAX).contains(&k)
    }
    /// A place label.
    pub fn is_place(k: u8) -> bool {
        (CITY..=HAMLET).contains(&k)
    }
}

/// Feature flags in a tile.
pub mod fflag {
    /// A name follows.
    pub const NAME: u8 = 1;
    /// A road number follows.
    pub const REF: u8 = 2;
    /// Tunnel.
    pub const TUNNEL: u8 = 4;
    /// Bridge.
    pub const BRIDGE: u8 = 8;
    /// One-way in drawing order.
    pub const ONEWAY: u8 = 16;
    /// A slip road.
    pub const LINK: u8 = 32;
}

/// Edge flags in the graph.
pub mod eflag {
    /// Part of a roundabout.
    pub const ROUNDABOUT: u8 = 1;
    /// Slip road, ramp.
    pub const LINK: u8 = 2;
    /// Toll.
    pub const TOLL: u8 = 4;
    /// Tunnel (GPS may be lost).
    pub const TUNNEL: u8 = 8;
    /// The shape is stored from the edge's target to its source.
    pub const REVERSED: u8 = 16;
    /// Ferry.
    pub const FERRY: u8 = 32;
    /// Residents, destination or private: only to start or end a trip.
    pub const RESTRICTED: u8 = 64;
    /// Turn restrictions start at this edge.
    pub const HAS_RESTR: u8 = 128;
}

/// Limits a reader holds every pack to, so a damaged or hostile file costs bounded memory
/// and time. The builder's packs are far inside them.
/// A tile's bytes.
pub const MAX_TILE_BYTES: u64 = 1 << 20;
/// Edges leaving one junction.
pub const MAX_DEGREE: u32 = 64;
/// Points between the two ends of an edge.
pub const MAX_SHAPE_POINTS: i64 = 20_000;
/// Edges listed in one cell of the position index.
pub const MAX_CELL_EDGES: u64 = 20_000;
/// Points of a route's line (about 6,000 km at a point every 30 m).
pub const MAX_LINE_POINTS: usize = 200_000;

/// One section of the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Section {
    /// Id ([`sec`]).
    pub id: u32,
    /// Offset in the file.
    pub off: u64,
    /// Length in bytes.
    pub len: u64,
    /// CRC-32 of the section.
    pub crc: u32,
}

/// The header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// Format version.
    pub version: u32,
    /// South-west corner.
    pub min: Pt,
    /// North-east corner.
    pub max: Pt,
    /// Identifies this build of the pack: a route made on one copy is only valid on the same.
    pub id: [u8; 16],
    /// When the pack was built, seconds since 1970.
    pub built_unix: u64,
    /// The date of the OpenStreetMap data, seconds since 1970 (0 if the extract did not say).
    pub data_unix: u64,
    /// Whole file length.
    pub file_len: u64,
    /// Sections.
    pub sections: Vec<Section>,
    /// Region name, as the app shows it.
    pub name: String,
    /// Credit line.
    pub credit: String,
}

/// Why a pack was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a pack.
    Magic,
    /// A newer or older format.
    Version(u32),
    /// A checksum did not match, or a structure is impossible.
    Corrupt(&'static str),
    /// The file could not be read.
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Magic => write!(f, "not a map pack"),
            Error::Version(v) => write!(f, "map pack version {v} is not supported"),
            Error::Corrupt(w) => write!(f, "map pack damaged: {w}"),
            Error::Io(e) => write!(f, "map pack unreadable: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Bytes to read to be sure of holding the fixed part of the header.
pub const HEADER_PROBE: usize = 16;

impl Header {
    /// The section with `id`.
    pub fn section(&self, id: u32) -> Option<Section> {
        self.sections.iter().copied().find(|s| s.id == id)
    }

    /// The id as hex.
    pub fn id_hex(&self) -> String {
        self.id.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Encodes the header (its own length and CRC included).
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&self.version.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // header length, patched below
        for v in [self.min.x, self.min.y, self.max.x, self.max.y] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&self.id);
        b.extend_from_slice(&self.built_unix.to_le_bytes());
        b.extend_from_slice(&self.data_unix.to_le_bytes());
        b.extend_from_slice(&self.file_len.to_le_bytes());
        b.extend_from_slice(&(self.sections.len() as u32).to_le_bytes());
        for s in &self.sections {
            b.extend_from_slice(&s.id.to_le_bytes());
            b.extend_from_slice(&s.off.to_le_bytes());
            b.extend_from_slice(&s.len.to_le_bytes());
            b.extend_from_slice(&s.crc.to_le_bytes());
        }
        for s in [&self.name, &self.credit] {
            b.extend_from_slice(&(s.len() as u32).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
        }
        let len = (b.len() + 4) as u32;
        b[12..16].copy_from_slice(&len.to_le_bytes());
        let c = crc32(&b);
        b.extend_from_slice(&c.to_le_bytes());
        b
    }

    /// The header's length, from the first [`HEADER_PROBE`] bytes of a file.
    pub fn probe(first: &[u8]) -> Result<usize, Error> {
        if first.len() < HEADER_PROBE || &first[..8] != MAGIC {
            return Err(Error::Magic);
        }
        let v = u32::from_le_bytes(first[8..12].try_into().unwrap());
        if v != VERSION {
            return Err(Error::Version(v));
        }
        let len = u32::from_le_bytes(first[12..16].try_into().unwrap()) as usize;
        if !(100..=65536).contains(&len) {
            return Err(Error::Corrupt("header length"));
        }
        Ok(len)
    }

    /// Decodes a whole header (`b` is exactly the header) and checks its CRC.
    pub fn decode(b: &[u8]) -> Result<Header, Error> {
        let len = Header::probe(b)?;
        if b.len() != len {
            return Err(Error::Corrupt("header length"));
        }
        let (body, tail) = b.split_at(len - 4);
        if crc32(body) != u32::from_le_bytes(tail.try_into().unwrap()) {
            return Err(Error::Corrupt("header checksum"));
        }
        let bad = Error::Corrupt("header");
        let mut c = Cur::new(body);
        c.bytes(16).ok_or(bad.clone())?;
        let mut h = Header {
            version: VERSION,
            ..Header::default()
        };
        let mut i = || c.i32().ok_or(Error::Corrupt("header"));
        h.min = Pt { x: i()?, y: i()? };
        h.max = Pt { x: i()?, y: i()? };
        h.id.copy_from_slice(c.bytes(16).ok_or(bad.clone())?);
        h.built_unix = c.u64().ok_or(bad.clone())?;
        h.data_unix = c.u64().ok_or(bad.clone())?;
        h.file_len = c.u64().ok_or(bad.clone())?;
        let n = c.u32().ok_or(bad.clone())?;
        if n > 64 {
            return Err(bad);
        }
        for _ in 0..n {
            let id = c.u32().ok_or(bad.clone())?;
            let off = c.u64().ok_or(bad.clone())?;
            let len = c.u64().ok_or(bad.clone())?;
            let crc = c.u32().ok_or(bad.clone())?;
            if off.checked_add(len).is_none_or(|e| e > h.file_len) {
                return Err(Error::Corrupt("section outside the file"));
            }
            h.sections.push(Section { id, off, len, crc });
        }
        let mut s = || -> Result<String, Error> {
            let n = c.u32().ok_or(Error::Corrupt("header"))? as usize;
            let b = c.bytes(n).ok_or(Error::Corrupt("header"))?;
            String::from_utf8(b.to_vec()).map_err(|_| Error::Corrupt("header text"))
        };
        h.name = s()?;
        h.credit = s()?;
        Ok(h)
    }
}

/// A name as the pack stores it: the local name, then optionally `\u{1f}` and a Latin-script
/// name, then optionally `\u{1e}` and the road number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Name<'a> {
    /// In the local script.
    pub local: &'a str,
    /// In Latin script, when the local one is not.
    pub latin: &'a str,
    /// Road number (`A13`, `NH 48`).
    pub reference: &'a str,
}

impl<'a> Name<'a> {
    /// Splits a stored name.
    pub fn parse(s: &'a str) -> Name<'a> {
        let (rest, reference) = s.split_once('\u{1e}').unwrap_or((s, ""));
        let (local, latin) = rest.split_once('\u{1f}').unwrap_or((rest, ""));
        Name {
            local,
            latin,
            reference,
        }
    }

    /// Joins the parts for storing.
    pub fn join(local: &str, latin: &str, reference: &str) -> String {
        let mut s = local.to_string();
        if !latin.is_empty() && latin != local {
            s.push('\u{1f}');
            s.push_str(latin);
        }
        if !reference.is_empty() {
            s.push('\u{1e}');
            s.push_str(reference);
        }
        s
    }

    /// The first of local name, Latin name and number that `can_show` accepts whole.
    pub fn pick(&self, can_show: impl Fn(char) -> bool) -> &'a str {
        for s in [self.local, self.latin, self.reference] {
            if !s.is_empty() && s.chars().all(&can_show) {
                return s;
            }
        }
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip_and_damage() {
        let h = Header {
            version: VERSION,
            min: Pt {
                x: 9_470_000,
                y: 47_040_000,
            },
            max: Pt {
                x: 9_640_000,
                y: 47_280_000,
            },
            id: [7; 16],
            built_unix: 1_798_000_000,
            data_unix: 1_797_900_000,
            file_len: 1 << 20,
            sections: vec![Section {
                id: sec::NODES,
                off: 8192,
                len: 1200,
                crc: 5,
            }],
            name: "Liechtenstein".into(),
            credit: CREDIT.into(),
        };
        let b = h.encode();
        assert_eq!(Header::probe(&b[..16]), Ok(b.len()));
        assert_eq!(Header::decode(&b), Ok(h.clone()));
        for i in 0..b.len() {
            let mut d = b.clone();
            d[i] ^= 0x10;
            assert!(Header::decode(&d).is_err(), "byte {i} changed unnoticed");
        }
        assert_eq!(Header::decode(b"not a pack at all, no"), Err(Error::Magic));
    }

    #[test]
    fn names() {
        let s = Name::join("ვაკე", "Vake", "S1");
        let n = Name::parse(&s);
        assert_eq!((n.local, n.latin, n.reference), ("ვაკე", "Vake", "S1"));
        assert_eq!(n.pick(|c| c.is_ascii()), "Vake");
        assert_eq!(n.pick(|_| true), "ვაკე");
        assert_eq!(
            Name::parse("Landstrasse").pick(|c| c.is_ascii()),
            "Landstrasse"
        );
        assert_eq!(
            Name::parse(&Name::join("東名", "", "E1")).pick(|c| c.is_ascii()),
            "E1"
        );
        assert_eq!(Name::join("Rue", "Rue", ""), "Rue");
    }
}
