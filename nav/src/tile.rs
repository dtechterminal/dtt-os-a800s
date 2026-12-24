//! Map tiles: what is drawn. One tile is a block of features in draw order, with coordinates
//! in tile units (0..4096 across) and a small table of names.
//!
//! ```text
//! varint strings, then each: varint length, UTF-8
//! varint features, then each:
//!   u8 kind, u8 flags, [varint name + 1 if flags has NAME]
//!   varint points, zigzag x, zigzag y, then zigzag deltas
//! ```

use crate::format::{self, Error, LEVELS, fflag, kind};
use crate::geo::Pt;
use crate::varint::{Cur, put, put_i};

/// Which tile: level and tile numbers (biased, never negative).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId {
    /// Level 0 (streets) to 2 (country).
    pub level: u8,
    /// Column.
    pub tx: u32,
    /// Row.
    pub ty: u32,
}

impl TileId {
    /// The tile holding `p` at `level`.
    pub fn of(level: u8, p: Pt) -> TileId {
        let k = LEVELS[level as usize].0;
        TileId {
            level,
            tx: ((i64::from(p.x) + format::BIAS_X) >> k) as u32,
            ty: ((i64::from(p.y) + format::BIAS_Y) >> k) as u32,
        }
    }

    /// The tile's south-west corner.
    pub fn origin(self) -> Pt {
        let k = LEVELS[self.level as usize].0;
        Pt {
            x: ((i64::from(self.tx) << k) - format::BIAS_X) as i32,
            y: ((i64::from(self.ty) << k) - format::BIAS_Y) as i32,
        }
    }

    /// Micro-degrees per tile unit.
    pub fn unit(self) -> i32 {
        1 << LEVELS[self.level as usize].1
    }

    /// The key in the level's directory: tiles sorted by row then column.
    pub fn key(self) -> u64 {
        (u64::from(self.ty) << 32) | u64::from(self.tx)
    }
}

/// Draw order of a feature kind: areas, water lines, rails, roads from minor to major, places.
pub fn rank(k: u8) -> u8 {
    match k {
        kind::SEA => 0,
        kind::LAND => 1,
        kind::BUILTUP => 2,
        kind::PARK => 3,
        kind::FOREST => 4,
        kind::WATER => 5,
        kind::STREAM => 8,
        kind::RIVER => 9,
        kind::RAIL => 12,
        kind::FERRY => 16,
        kind::TRACK => 17,
        kind::PEDESTRIAN => 18,
        kind::SERVICE => 19,
        kind::LIVING => 20,
        kind::RESIDENTIAL => 21,
        kind::UNCLASSIFIED => 22,
        kind::TERTIARY => 23,
        kind::SECONDARY => 24,
        kind::PRIMARY => 25,
        kind::TRUNK => 26,
        kind::MOTORWAY => 27,
        k if kind::is_place(k) => 40 + (kind::HAMLET - k),
        _ => 60,
    }
}

/// One feature of a decoded tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feature {
    /// What it is ([`kind`]).
    pub kind: u8,
    /// [`fflag`] bits.
    pub flags: u8,
    /// Name index + 1, or 0.
    pub name: u32,
    /// First point in [`Tile::pts`].
    pub start: u32,
    /// Number of points.
    pub len: u32,
}

/// A decoded tile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tile {
    /// Features in draw order.
    pub feats: Vec<Feature>,
    /// Points in tile units.
    pub pts: Vec<[i16; 2]>,
    names: Vec<u8>,
    name_at: Vec<(u32, u32)>,
}

impl Tile {
    /// Decodes a tile block. Anything impossible is `Corrupt`, never a panic.
    pub fn decode(b: &[u8]) -> Result<Tile, Error> {
        let bad = Error::Corrupt("tile");
        let mut c = Cur::new(b);
        let mut t = Tile::default();
        let ns = c.get().ok_or(bad.clone())? as usize;
        if ns > b.len() {
            return Err(bad);
        }
        for _ in 0..ns {
            let n = c.get().ok_or(bad.clone())? as usize;
            let s = c.bytes(n).ok_or(bad.clone())?;
            if std::str::from_utf8(s).is_err() {
                return Err(bad);
            }
            t.name_at.push((t.names.len() as u32, n as u32));
            t.names.extend_from_slice(s);
        }
        let nf = c.get().ok_or(bad.clone())? as usize;
        if nf > b.len() {
            return Err(bad);
        }
        t.feats.reserve(nf);
        for _ in 0..nf {
            let kind = c.u8().ok_or(bad.clone())?;
            let flags = c.u8().ok_or(bad.clone())?;
            let name = if flags & fflag::NAME != 0 {
                let n = c.get().ok_or(bad.clone())?;
                if n == 0 || n > ns as u64 {
                    return Err(bad);
                }
                n as u32
            } else {
                0
            };
            let np = c.get().ok_or(bad.clone())? as usize;
            if np == 0 || np > c.left() {
                return Err(bad);
            }
            let start = t.pts.len() as u32;
            let (mut x, mut y) = (0i64, 0i64);
            for _ in 0..np {
                x += c.get_i().ok_or(bad.clone())?;
                y += c.get_i().ok_or(bad.clone())?;
                if !(-64..=4160).contains(&x) || !(-64..=4160).contains(&y) {
                    return Err(bad);
                }
                t.pts.push([x as i16, y as i16]);
            }
            t.feats.push(Feature {
                kind,
                flags,
                name,
                start,
                len: np as u32,
            });
        }
        Ok(t)
    }

    /// A feature's points.
    pub fn points(&self, f: &Feature) -> &[[i16; 2]] {
        &self.pts[f.start as usize..(f.start + f.len) as usize]
    }

    /// A feature's stored name (see [`format::Name`]), or `""`.
    pub fn name(&self, f: &Feature) -> &str {
        match f
            .name
            .checked_sub(1)
            .and_then(|i| self.name_at.get(i as usize))
        {
            Some(&(o, n)) => {
                std::str::from_utf8(&self.names[o as usize..(o + n) as usize]).unwrap_or("")
            }
            None => "",
        }
    }

    /// Bytes this tile holds in memory (for the cache's budget).
    pub fn weight(&self) -> usize {
        self.feats.len() * std::mem::size_of::<Feature>()
            + self.pts.len() * 4
            + self.names.len()
            + self.name_at.len() * 8
            + 64
    }
}

/// A feature waiting to be encoded: rank, kind, flags, name + 1, points.
type Pending = (u8, u8, u8, u32, Vec<[i32; 2]>);

/// Collects a tile's features and encodes them.
#[derive(Default)]
pub struct TileWriter {
    names: Vec<String>,
    name_ix: std::collections::HashMap<String, u32>,
    feats: Vec<Pending>,
}

impl TileWriter {
    /// Adds a feature with points in tile units.
    pub fn add(&mut self, kind: u8, flags: u8, name: &str, pts: Vec<[i32; 2]>) {
        if pts.is_empty() {
            return;
        }
        let (flags, name) = if name.is_empty() {
            (flags & !fflag::NAME, 0)
        } else {
            let n = match self.name_ix.get(name) {
                Some(&i) => i,
                None => {
                    self.names.push(name.to_string());
                    self.name_ix
                        .insert(name.to_string(), self.names.len() as u32);
                    self.names.len() as u32
                }
            };
            (flags | fflag::NAME, n)
        };
        self.feats.push((rank(kind), kind, flags, name, pts));
    }

    /// Number of features.
    pub fn len(&self) -> usize {
        self.feats.len()
    }

    /// No features.
    pub fn is_empty(&self) -> bool {
        self.feats.is_empty()
    }

    /// The tile block.
    pub fn encode(mut self) -> Vec<u8> {
        self.feats.sort_by_key(|f| f.0);
        let mut b = Vec::new();
        put(&mut b, self.names.len() as u64);
        for s in &self.names {
            put(&mut b, s.len() as u64);
            b.extend_from_slice(s.as_bytes());
        }
        put(&mut b, self.feats.len() as u64);
        for (_, kind, flags, name, pts) in &self.feats {
            b.push(*kind);
            b.push(*flags);
            if flags & fflag::NAME != 0 {
                put(&mut b, u64::from(*name));
            }
            put(&mut b, pts.len() as u64);
            let (mut x, mut y) = (0i64, 0i64);
            for p in pts {
                put_i(&mut b, i64::from(p[0]) - x);
                put_i(&mut b, i64::from(p[1]) - y);
                x = i64::from(p[0]);
                y = i64::from(p[1]);
            }
        }
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_in_draw_order() {
        let mut w = TileWriter::default();
        w.add(kind::MOTORWAY, 0, "A13", vec![[0, 0], [4096, 4096]]);
        w.add(kind::WATER, 0, "", vec![[10, 10], [500, 10], [500, 500]]);
        w.add(
            kind::RESIDENTIAL,
            fflag::ONEWAY,
            "Städtle",
            vec![[5, 9], [100, 2000], [90, 2100]],
        );
        w.add(kind::TOWN, 0, "Vaduz", vec![[2000, 2000]]);
        let b = w.encode();
        let t = Tile::decode(&b).unwrap();
        let kinds: Vec<u8> = t.feats.iter().map(|f| f.kind).collect();
        assert_eq!(
            kinds,
            [kind::WATER, kind::RESIDENTIAL, kind::MOTORWAY, kind::TOWN]
        );
        assert_eq!(t.name(&t.feats[1]), "Städtle");
        assert_eq!(t.name(&t.feats[0]), "");
        assert_eq!(t.points(&t.feats[1]), [[5, 9], [100, 2000], [90, 2100]]);
        assert_eq!(t.feats[1].flags, fflag::ONEWAY | fflag::NAME);
    }

    #[test]
    fn damage_never_panics() {
        let mut w = TileWriter::default();
        w.add(
            kind::PRIMARY,
            0,
            "Landstrasse",
            vec![[0, 0], [300, 300], [4096, 20]],
        );
        w.add(kind::FOREST, 0, "", vec![[10, 10], [500, 10], [500, 500]]);
        let b = w.encode();
        for i in 0..b.len() {
            for bit in 0..8 {
                let mut d = b.clone();
                d[i] ^= 1 << bit;
                let _ = Tile::decode(&d);
            }
            let _ = Tile::decode(&b[..i]);
        }
    }

    #[test]
    fn tile_ids() {
        let p = Pt::from_deg(47.141, 9.5209);
        let t = TileId::of(0, p);
        let o = t.origin();
        assert!(o.x <= p.x && p.x < o.x + (1 << 14));
        assert!(o.y <= p.y && p.y < o.y + (1 << 14));
        assert_eq!(t.unit(), 4);
        let s = TileId::of(2, Pt::from_deg(-33.9, -70.6));
        assert!(s.origin().x <= -70_600_000 && s.origin().y <= -33_900_000);
    }
}
