//! A reader for OpenStreetMap `.osm.pbf` extracts: just enough protobuf for the file's own
//! messages (blob headers, header block, dense nodes, ways, relations). Blocks are
//! zlib-compressed; other compressions are refused with a clear message.

use flate2::read::ZlibDecoder;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("pbf: {what}"))
}

/// A protobuf message being read.
#[derive(Clone, Copy)]
pub struct Msg<'a> {
    b: &'a [u8],
    i: usize,
}

/// A field's value.
pub enum Val<'a> {
    /// Varint.
    Int(u64),
    /// Length-delimited bytes.
    Bytes(&'a [u8]),
    /// Fixed 32 or 64 bits (not used by OSM; skipped).
    Fixed,
}

impl<'a> Msg<'a> {
    /// Over `b`.
    pub fn new(b: &'a [u8]) -> Msg<'a> {
        Msg { b, i: 0 }
    }

    fn varint(&mut self) -> io::Result<u64> {
        let mut v = 0u64;
        let mut s = 0;
        loop {
            let x = *self.b.get(self.i).ok_or_else(|| bad("truncated"))?;
            self.i += 1;
            v |= u64::from(x & 0x7f) << s;
            if x & 0x80 == 0 {
                return Ok(v);
            }
            s += 7;
            if s > 63 {
                return Err(bad("varint"));
            }
        }
    }

    /// The next field: (number, value), or `None` at the end.
    pub fn next(&mut self) -> io::Result<Option<(u32, Val<'a>)>> {
        if self.i >= self.b.len() {
            return Ok(None);
        }
        let tag = self.varint()?;
        let field = (tag >> 3) as u32;
        let v = match tag & 7 {
            0 => Val::Int(self.varint()?),
            2 => {
                let n = self.varint()? as usize;
                let s = self
                    .b
                    .get(self.i..self.i.checked_add(n).ok_or_else(|| bad("length"))?)
                    .ok_or_else(|| bad("truncated"))?;
                self.i += n;
                Val::Bytes(s)
            }
            1 => {
                self.i += 8;
                Val::Fixed
            }
            5 => {
                self.i += 4;
                Val::Fixed
            }
            _ => return Err(bad("wire type")),
        };
        Ok(Some((field, v)))
    }
}

/// Packed varints.
pub fn packed(b: &[u8], out: &mut Vec<u64>) -> io::Result<()> {
    let mut m = Msg::new(b);
    while m.i < m.b.len() {
        out.push(m.varint()?);
    }
    Ok(())
}

fn zz(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// One element's tags as indexes into the block's strings.
pub struct Tags<'a> {
    strings: &'a [&'a [u8]],
    kv: &'a [(u32, u32)],
}

impl<'a> Tags<'a> {
    /// The value of `key`.
    pub fn get(&self, key: &str) -> Option<&'a str> {
        self.kv.iter().find_map(|(k, v)| {
            (self.strings.get(*k as usize).copied() == Some(key.as_bytes()))
                .then(|| {
                    self.strings
                        .get(*v as usize)
                        .and_then(|s| std::str::from_utf8(s).ok())
                })
                .flatten()
        })
    }
    /// `key` has exactly `value`.
    pub fn is(&self, key: &str, value: &str) -> bool {
        self.get(key) == Some(value)
    }
}

/// A relation member.
pub struct Member<'a> {
    /// 0 node, 1 way, 2 relation.
    pub kind: u8,
    /// Its id.
    pub id: u64,
    /// Its role.
    pub role: &'a str,
}

/// What to do with the elements of a block.
pub trait Sink {
    /// A node with tags (untagged nodes come through [`Sink::coord`] only).
    fn node(&mut self, _id: u64, _lat_udeg: i32, _lon_udeg: i32, _tags: &Tags) {}
    /// Every node's position.
    fn coord(&mut self, _id: u64, _lat_udeg: i32, _lon_udeg: i32) {}
    /// A way.
    fn way(&mut self, _id: u64, _refs: &[u64], _tags: &Tags) {}
    /// A relation.
    fn relation(&mut self, _id: u64, _members: &[Member], _tags: &Tags) {}
}

/// Which element kinds a pass wants; blocks without them are skipped after decompression.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Want {
    /// Nodes.
    pub nodes: bool,
    /// Ways.
    pub ways: bool,
    /// Relations.
    pub relations: bool,
}

/// An extract on disk.
pub struct Pbf {
    f: File,
    /// (offset of the blob, its length, is a data block) for every blob.
    blobs: Vec<(u64, u32, bool)>,
    /// The data's date (`osmosis_replication_timestamp`), 0 if the extract does not say.
    pub data_unix: u64,
    /// What a previous pass found in each data blob: bit 0 nodes, 1 ways, 2 relations.
    seen: Vec<u8>,
}

impl Pbf {
    /// Opens an extract and lists its blobs.
    pub fn open(path: &std::path::Path) -> io::Result<Pbf> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut blobs = Vec::new();
        let mut at = 0u64;
        while at < len {
            let mut l = [0u8; 4];
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut l)?;
            let hl = u32::from_be_bytes(l) as usize;
            if hl > 64 * 1024 {
                return Err(bad("not an .osm.pbf file"));
            }
            let mut hb = vec![0u8; hl];
            f.read_exact(&mut hb)?;
            let mut m = Msg::new(&hb);
            let (mut data, mut size) = (false, 0u32);
            while let Some((n, v)) = m.next()? {
                match (n, v) {
                    (1, Val::Bytes(t)) => data = t == b"OSMData",
                    (3, Val::Int(s)) => size = s as u32,
                    _ => {}
                }
            }
            blobs.push((at + 4 + hl as u64, size, data));
            at += 4 + hl as u64 + u64::from(size);
        }
        let seen = vec![7; blobs.len()];
        let mut p = Pbf {
            f,
            blobs,
            data_unix: 0,
            seen,
        };
        if let Some(&(off, size, false)) = p.blobs.first() {
            let b = p.blob(off, size)?;
            let mut m = Msg::new(&b);
            while let Some((n, v)) = m.next()? {
                match (n, v) {
                    (32, Val::Int(t)) => p.data_unix = t,
                    (4, Val::Bytes(feat)) if feat != b"OsmSchema-V0.6" && feat != b"DenseNodes" => {
                        return Err(bad(&format!(
                            "needs feature {}",
                            String::from_utf8_lossy(feat)
                        )));
                    }
                    _ => {}
                }
            }
        }
        Ok(p)
    }

    fn blob(&mut self, off: u64, size: u32) -> io::Result<Vec<u8>> {
        let mut raw = vec![0u8; size as usize];
        self.f.seek(SeekFrom::Start(off))?;
        self.f.read_exact(&mut raw)?;
        let mut m = Msg::new(&raw);
        let mut out = Vec::new();
        while let Some((n, v)) = m.next()? {
            match (n, v) {
                (1, Val::Bytes(b)) => out = b.to_vec(),
                (2, Val::Int(n)) => out.reserve(n as usize),
                (3, Val::Bytes(z)) => {
                    ZlibDecoder::new(z).read_to_end(&mut out)?;
                }
                (4..=7, Val::Bytes(_)) => {
                    return Err(bad("only zlib-compressed extracts are read"));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Runs `sink` over every element of the wanted kinds.
    pub fn pass(&mut self, want: Want, sink: &mut dyn Sink) -> io::Result<()> {
        let mask = u8::from(want.nodes) | u8::from(want.ways) << 1 | u8::from(want.relations) << 2;
        for i in 0..self.blobs.len() {
            let (off, size, data) = self.blobs[i];
            if !data || self.seen[i] & mask == 0 {
                continue;
            }
            let b = self.blob(off, size)?;
            self.seen[i] = block(&b, want, sink)?;
        }
        Ok(())
    }
}

/// Decodes one primitive block; returns which kinds it holds.
fn block(b: &[u8], want: Want, sink: &mut dyn Sink) -> io::Result<u8> {
    let mut strings: Vec<&[u8]> = Vec::new();
    let mut groups: Vec<&[u8]> = Vec::new();
    let (mut gran, mut lat_off, mut lon_off) = (100i64, 0i64, 0i64);
    let mut m = Msg::new(b);
    while let Some((n, v)) = m.next()? {
        match (n, v) {
            (1, Val::Bytes(st)) => {
                let mut s = Msg::new(st);
                while let Some((1, Val::Bytes(x))) = s.next()? {
                    strings.push(x);
                }
            }
            (2, Val::Bytes(g)) => groups.push(g),
            (17, Val::Int(g)) => gran = g as i64,
            (19, Val::Int(o)) => lat_off = o as i64,
            (20, Val::Int(o)) => lon_off = o as i64,
            _ => {}
        }
    }
    let udeg = |off: i64, v: i64| ((off + gran * v) / 1000) as i32;
    let mut held = 0u8;
    let mut kv: Vec<(u32, u32)> = Vec::new();
    let (mut a, mut c, mut d, mut e) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for g in groups {
        let mut m = Msg::new(g);
        while let Some((n, v)) = m.next()? {
            let Val::Bytes(body) = v else { continue };
            match n {
                // Dense nodes.
                2 => {
                    held |= 1;
                    if !want.nodes {
                        continue;
                    }
                    a.clear();
                    c.clear();
                    d.clear();
                    e.clear();
                    let mut dm = Msg::new(body);
                    while let Some((n, v)) = dm.next()? {
                        if let Val::Bytes(p) = v {
                            match n {
                                1 => packed(p, &mut a)?,
                                8 => packed(p, &mut c)?,
                                9 => packed(p, &mut d)?,
                                10 => packed(p, &mut e)?,
                                _ => {}
                            }
                        }
                    }
                    if a.len() != c.len() || a.len() != d.len() {
                        return Err(bad("dense nodes"));
                    }
                    let (mut id, mut lat, mut lon) = (0i64, 0i64, 0i64);
                    let mut k = 0usize;
                    for i in 0..a.len() {
                        id += zz(a[i]);
                        lat += zz(c[i]);
                        lon += zz(d[i]);
                        kv.clear();
                        while k < e.len() && e[k] != 0 {
                            if k + 1 >= e.len() {
                                return Err(bad("dense tags"));
                            }
                            kv.push((e[k] as u32, e[k + 1] as u32));
                            k += 2;
                        }
                        k += 1;
                        let (la, lo) = (udeg(lat_off, lat), udeg(lon_off, lon));
                        sink.coord(id as u64, la, lo);
                        if !kv.is_empty() {
                            sink.node(
                                id as u64,
                                la,
                                lo,
                                &Tags {
                                    strings: &strings,
                                    kv: &kv,
                                },
                            );
                        }
                    }
                }
                // Plain nodes (rare).
                1 => {
                    held |= 1;
                    if !want.nodes {
                        continue;
                    }
                    let mut nm = Msg::new(body);
                    let (mut id, mut lat, mut lon) = (0i64, 0i64, 0i64);
                    a.clear();
                    c.clear();
                    while let Some((n, v)) = nm.next()? {
                        match (n, v) {
                            (1, Val::Int(x)) => id = zz(x),
                            (8, Val::Int(x)) => lat = zz(x),
                            (9, Val::Int(x)) => lon = zz(x),
                            (2, Val::Bytes(p)) => packed(p, &mut a)?,
                            (3, Val::Bytes(p)) => packed(p, &mut c)?,
                            _ => {}
                        }
                    }
                    kv.clear();
                    kv.extend(a.iter().zip(&c).map(|(k, v)| (*k as u32, *v as u32)));
                    let (la, lo) = (udeg(lat_off, lat), udeg(lon_off, lon));
                    sink.coord(id as u64, la, lo);
                    if !kv.is_empty() {
                        sink.node(
                            id as u64,
                            la,
                            lo,
                            &Tags {
                                strings: &strings,
                                kv: &kv,
                            },
                        );
                    }
                }
                3 => {
                    held |= 2;
                    if !want.ways {
                        continue;
                    }
                    let mut wm = Msg::new(body);
                    let mut id = 0u64;
                    a.clear();
                    c.clear();
                    d.clear();
                    while let Some((n, v)) = wm.next()? {
                        match (n, v) {
                            (1, Val::Int(x)) => id = x,
                            (2, Val::Bytes(p)) => packed(p, &mut a)?,
                            (3, Val::Bytes(p)) => packed(p, &mut c)?,
                            (8, Val::Bytes(p)) => packed(p, &mut d)?,
                            _ => {}
                        }
                    }
                    kv.clear();
                    kv.extend(a.iter().zip(&c).map(|(k, v)| (*k as u32, *v as u32)));
                    let mut r = 0i64;
                    for x in d.iter_mut() {
                        r += zz(*x);
                        *x = r as u64;
                    }
                    sink.way(
                        id,
                        &d,
                        &Tags {
                            strings: &strings,
                            kv: &kv,
                        },
                    );
                }
                4 => {
                    held |= 4;
                    if !want.relations {
                        continue;
                    }
                    let mut rm = Msg::new(body);
                    let mut id = 0u64;
                    a.clear();
                    c.clear();
                    d.clear();
                    e.clear();
                    let mut types = Vec::new();
                    while let Some((n, v)) = rm.next()? {
                        match (n, v) {
                            (1, Val::Int(x)) => id = x,
                            (2, Val::Bytes(p)) => packed(p, &mut a)?,
                            (3, Val::Bytes(p)) => packed(p, &mut c)?,
                            (8, Val::Bytes(p)) => packed(p, &mut d)?,
                            (9, Val::Bytes(p)) => packed(p, &mut e)?,
                            (10, Val::Bytes(p)) => packed(p, &mut types)?,
                            _ => {}
                        }
                    }
                    if d.len() != e.len() || d.len() != types.len() {
                        return Err(bad("relation members"));
                    }
                    kv.clear();
                    kv.extend(a.iter().zip(&c).map(|(k, v)| (*k as u32, *v as u32)));
                    let mut mid = 0i64;
                    let members: Vec<Member> = (0..d.len())
                        .map(|i| {
                            mid += zz(e[i]);
                            Member {
                                kind: types[i] as u8,
                                id: mid as u64,
                                role: strings
                                    .get(d[i] as usize)
                                    .and_then(|s| std::str::from_utf8(s).ok())
                                    .unwrap_or(""),
                            }
                        })
                        .collect();
                    sink.relation(
                        id,
                        &members,
                        &Tags {
                            strings: &strings,
                            kv: &kv,
                        },
                    );
                }
                _ => {}
            }
        }
    }
    Ok(held)
}

/// Writes a small extract, for tests: the same messages the reader reads.
#[cfg(test)]
pub mod testfile {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn zz(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)) as u64
    }
    fn int(out: &mut Vec<u8>, field: u32, v: u64) {
        varint(out, u64::from(field) << 3);
        varint(out, v);
    }
    fn bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
        varint(out, u64::from(field) << 3 | 2);
        varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }
    fn pack(vals: impl Iterator<Item = u64>) -> Vec<u8> {
        let mut b = Vec::new();
        vals.for_each(|v| varint(&mut b, v));
        b
    }

    /// A node: id, latitude, longitude in degrees, tags.
    pub type Node<'a> = (u64, f64, f64, &'a [(&'a str, &'a str)]);
    /// A way: id, node ids, tags.
    pub type Way<'a> = (u64, &'a [u64], &'a [(&'a str, &'a str)]);
    /// A relation: id, members (kind, id, role), tags.
    pub type Rel<'a> = (u64, &'a [(u8, u64, &'a str)], &'a [(&'a str, &'a str)]);

    fn blob(kind: &str, body: &[u8]) -> Vec<u8> {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(body).unwrap();
        let z = z.finish().unwrap();
        let mut blob = Vec::new();
        int(&mut blob, 2, body.len() as u64);
        bytes(&mut blob, 3, &z);
        let mut head = Vec::new();
        bytes(&mut head, 1, kind.as_bytes());
        int(&mut head, 3, blob.len() as u64);
        let mut out = (head.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&head);
        out.extend_from_slice(&blob);
        out
    }

    /// The bytes of an extract with these elements, one block per kind, dated `data_unix`.
    pub fn write(nodes: &[Node], ways: &[Way], rels: &[Rel], data_unix: u64) -> Vec<u8> {
        let mut head = Vec::new();
        bytes(&mut head, 4, b"OsmSchema-V0.6");
        bytes(&mut head, 4, b"DenseNodes");
        int(&mut head, 32, data_unix);
        let mut file = blob("OSMHeader", &head);
        let mut strings: Vec<String> = vec![String::new()];
        let mut sid = |s: &str| -> u64 {
            match strings.iter().position(|x| x == s) {
                Some(i) => i as u64,
                None => {
                    strings.push(s.to_string());
                    strings.len() as u64 - 1
                }
            }
        };
        let mut groups: Vec<Vec<u8>> = Vec::new();
        if !nodes.is_empty() {
            let (mut pid, mut plat, mut plon) = (0i64, 0i64, 0i64);
            let (mut ids, mut lats, mut lons, mut kv) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for (id, lat, lon, tags) in nodes {
                let (la, lo) = ((lat * 1e7).round() as i64, (lon * 1e7).round() as i64);
                ids.push(zz(*id as i64 - pid));
                lats.push(zz(la - plat));
                lons.push(zz(lo - plon));
                (pid, plat, plon) = (*id as i64, la, lo);
                for (k, v) in *tags {
                    kv.push(sid(k));
                    kv.push(sid(v));
                }
                kv.push(0);
            }
            let mut dense = Vec::new();
            bytes(&mut dense, 1, &pack(ids.into_iter()));
            bytes(&mut dense, 8, &pack(lats.into_iter()));
            bytes(&mut dense, 9, &pack(lons.into_iter()));
            bytes(&mut dense, 10, &pack(kv.into_iter()));
            let mut g = Vec::new();
            bytes(&mut g, 2, &dense);
            groups.push(g);
        }
        if !ways.is_empty() {
            let mut g = Vec::new();
            for (id, refs, tags) in ways {
                let mut w = Vec::new();
                int(&mut w, 1, *id);
                bytes(
                    &mut w,
                    2,
                    &pack(
                        tags.iter()
                            .map(|t| sid(t.0))
                            .collect::<Vec<_>>()
                            .into_iter(),
                    ),
                );
                bytes(
                    &mut w,
                    3,
                    &pack(
                        tags.iter()
                            .map(|t| sid(t.1))
                            .collect::<Vec<_>>()
                            .into_iter(),
                    ),
                );
                let mut prev = 0i64;
                let d: Vec<u64> = refs
                    .iter()
                    .map(|r| {
                        let v = zz(*r as i64 - prev);
                        prev = *r as i64;
                        v
                    })
                    .collect();
                bytes(&mut w, 8, &pack(d.into_iter()));
                bytes(&mut g, 3, &w);
            }
            groups.push(g);
        }
        if !rels.is_empty() {
            let mut g = Vec::new();
            for (id, members, tags) in rels {
                let mut r = Vec::new();
                int(&mut r, 1, *id);
                bytes(
                    &mut r,
                    2,
                    &pack(
                        tags.iter()
                            .map(|t| sid(t.0))
                            .collect::<Vec<_>>()
                            .into_iter(),
                    ),
                );
                bytes(
                    &mut r,
                    3,
                    &pack(
                        tags.iter()
                            .map(|t| sid(t.1))
                            .collect::<Vec<_>>()
                            .into_iter(),
                    ),
                );
                bytes(
                    &mut r,
                    8,
                    &pack(
                        members
                            .iter()
                            .map(|m| sid(m.2))
                            .collect::<Vec<_>>()
                            .into_iter(),
                    ),
                );
                let mut prev = 0i64;
                let d: Vec<u64> = members
                    .iter()
                    .map(|m| {
                        let v = zz(m.1 as i64 - prev);
                        prev = m.1 as i64;
                        v
                    })
                    .collect();
                bytes(&mut r, 9, &pack(d.into_iter()));
                bytes(&mut r, 10, &pack(members.iter().map(|m| u64::from(m.0))));
                bytes(&mut g, 4, &r);
            }
            groups.push(g);
        }
        // One block per group, each with the whole string table (simple, and it makes the
        // reader's "skip blocks without what I want" path run).
        let mut st = Vec::new();
        for s in &strings {
            bytes(&mut st, 1, s.as_bytes());
        }
        for g in groups {
            let mut block = Vec::new();
            bytes(&mut block, 1, &st);
            bytes(&mut block, 2, &g);
            file.extend_from_slice(&blob("OSMData", &block));
        }
        file
    }
}
