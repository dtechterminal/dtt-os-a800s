//! Reads a pack through a small page cache.
//!
//! The file is read with plain positioned reads, one 8 KiB page at a time, and every page is
//! checked against the pack's page checksums before any byte of it is used. It is never
//! memory-mapped: a card pulled out under a mapping kills the process, while a failed read is
//! an error the screen can show. The cache holds a fixed number of pages, so memory is bounded
//! whatever the size of the pack.

use crate::crc::crc32;
use crate::format::{
    self, EDGE_LEN, Error, Header, NO_SHAPE, NODE_LEN, PAGE, RESTR_LEN, eflag, sec,
};
use crate::geo::Pt;
use crate::hash::IdMap;
use crate::tile::{Tile, TileId};
use crate::varint::Cur;

/// Where a pack's bytes come from.
pub trait Source {
    /// Total length.
    fn len(&self) -> u64;
    /// Whether it is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Fills `buf` from `off`.
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()>;
}

impl Source for Vec<u8> {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let s = usize::try_from(off)
            .ok()
            .and_then(|o| self.get(o..o.checked_add(buf.len())?))
            .ok_or(std::io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(s);
        Ok(())
    }
}

impl Source for Box<dyn Source + Send> {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        (**self).read_at(off, buf)
    }
}

/// A file on disk.
pub struct FileSource {
    f: std::fs::File,
    len: u64,
}

impl FileSource {
    /// Opens `path` for reading.
    pub fn open(path: &std::path::Path) -> std::io::Result<FileSource> {
        let f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        Ok(FileSource { f, len })
    }
}

impl Source for FileSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        self.f.seek(SeekFrom::Start(off))?;
        self.f.read_exact(buf)
    }
}

/// A pack file on the camera's card: opened for each read and closed again.
///
/// Nothing of ours may stay open on the card. An open file makes the unmount before a format
/// fail, so a map on the screen or a route being driven would stop the owner formatting the
/// card. Only pages that are not in the cache are read, so the extra open is rare.
///
/// A file that is not the one first opened is an error. It is known by length and time, not by
/// inode: vfat makes inode numbers up, and a file nobody holds open can come back with another.
#[derive(Clone)]
pub struct CardSource {
    path: std::path::PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl CardSource {
    /// Looks at `path`; it must be readable.
    pub fn open(path: &std::path::Path) -> std::io::Result<CardSource> {
        let m = std::fs::File::open(path)?.metadata()?;
        Ok(CardSource {
            path: path.to_path_buf(),
            len: m.len(),
            modified: m.modified().ok(),
        })
    }

    fn same(&self, m: &std::fs::Metadata) -> std::io::Result<()> {
        if m.len() == self.len && m.modified().ok() == self.modified {
            Ok(())
        } else {
            Err(std::io::Error::other("the map file changed"))
        }
    }

    /// Whether the file is still there and still the same one.
    pub fn check(&self) -> std::io::Result<()> {
        self.same(&std::fs::metadata(&self.path)?)
    }
}

impl Source for CardSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt as _;
        let f = std::fs::File::open(&self.path)?;
        self.same(&f.metadata()?)?;
        f.read_exact_at(buf, off)
    }
}

/// A directed edge of the road graph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edge {
    /// Junction it leaves.
    pub src: u32,
    /// Junction it reaches.
    pub dst: u32,
    /// Length in tenths of a metre.
    pub len_dm: u32,
    /// Offset of its shape, or [`NO_SHAPE`].
    pub shape: u32,
    /// Offset of its name.
    pub name: u32,
    /// Speed a car makes, km/h.
    pub speed_kmh: u8,
    /// Posted limit, km/h, 0 unknown.
    pub limit_kmh: u8,
    /// Road class.
    pub class: u8,
    /// [`eflag`] bits.
    pub flags: u8,
}

impl Edge {
    /// Length in metres.
    pub fn len_m(&self) -> f64 {
        f64::from(self.len_dm) / 10.0
    }
    /// Seconds to drive it.
    pub fn secs(&self) -> f64 {
        self.len_m() * 3.6 / f64::from(self.speed_kmh.max(1))
    }
    /// Whether a flag is set.
    pub fn has(&self, f: u8) -> bool {
        self.flags & f != 0
    }
}

/// Counters of the page cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoStats {
    /// Pages read from the source.
    pub page_reads: u64,
    /// Requests answered from the cache.
    pub hits: u64,
}

/// An open pack.
pub struct Pack<S: Source> {
    src: S,
    /// The header.
    pub header: Header,
    page_crc: Vec<u8>,
    checked_pages: u64,
    /// One bit per page whose checksum has been found right since the pack was opened.
    verified: Vec<u64>,
    cache: IdMap<u64, (Box<[u8]>, u64)>,
    cap: usize,
    clock: u64,
    /// Cache counters.
    pub io: IoStats,
    s_nodes: format::Section,
    s_edges: format::Section,
    s_shapes: format::Section,
    s_names: format::Section,
    s_restr: format::Section,
    s_cells: format::Section,
    tile_dirs: [(format::Section, u64); 3],
    n_cells: u64,
}

fn io_err(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}

/// The header of a pack, checked (its CRC, and the file is as long as it says), without the
/// rest: enough to list a pack.
pub fn header_of<S: Source>(src: &mut S) -> Result<Header, Error> {
    let mut probe = [0u8; format::HEADER_PROBE];
    src.read_at(0, &mut probe).map_err(|_| Error::Magic)?;
    let len = Header::probe(&probe)?;
    let mut hb = vec![0u8; len];
    src.read_at(0, &mut hb).map_err(io_err)?;
    let header = Header::decode(&hb)?;
    if header.file_len != src.len() {
        return Err(Error::Corrupt("file length"));
    }
    Ok(header)
}

impl<S: Source> Pack<S> {
    /// Opens a pack: reads and checks the header and the page checksums. `cache_pages` pages
    /// of 8 KiB are kept in memory (at least 8).
    pub fn open(mut src: S, cache_pages: usize) -> Result<Pack<S>, Error> {
        let header = header_of(&mut src)?;
        let need = |id| header.section(id).ok_or(Error::Corrupt("section missing"));
        let pc = need(sec::PAGECRC)?;
        if pc.off % PAGE as u64 != 0 || pc.len != pc.off / PAGE as u64 * 4 {
            return Err(Error::Corrupt("page checksums"));
        }
        let mut page_crc = vec![0u8; pc.len as usize];
        src.read_at(pc.off, &mut page_crc).map_err(io_err)?;
        if crc32(&page_crc) != pc.crc {
            return Err(Error::Corrupt("page checksums"));
        }
        let s_nodes = need(sec::NODES)?;
        let s_edges = need(sec::EDGES)?;
        if s_nodes.len % NODE_LEN != 0 || s_nodes.len < NODE_LEN || s_edges.len % EDGE_LEN != 0 {
            return Err(Error::Corrupt("graph size"));
        }
        let s_restr = need(sec::RESTR)?;
        if s_restr.len % RESTR_LEN != 0 {
            return Err(Error::Corrupt("graph size"));
        }
        let mut p = Pack {
            src,
            page_crc,
            checked_pages: pc.off / PAGE as u64,
            verified: vec![0; (pc.off / PAGE as u64 / 64 + 1) as usize],
            cache: IdMap::default(),
            cap: cache_pages.max(8),
            clock: 0,
            io: IoStats::default(),
            s_nodes,
            s_edges,
            s_shapes: need(sec::SHAPES)?,
            s_names: need(sec::NAMES)?,
            s_restr,
            s_cells: need(sec::CELLS)?,
            tile_dirs: [
                (need(sec::TILES0)?, 0),
                (need(sec::TILES1)?, 0),
                (need(sec::TILES2)?, 0),
            ],
            n_cells: 0,
            header,
        };
        for i in 0..3 {
            let s = p.tile_dirs[i].0;
            let n = p.u64_at(s.off)?;
            if n.checked_mul(16)
                .and_then(|v| v.checked_add(8))
                .is_none_or(|v| v > s.len)
            {
                return Err(Error::Corrupt("tile directory"));
            }
            p.tile_dirs[i].1 = n;
        }
        let n = p.u64_at(p.s_cells.off)?;
        if n.checked_mul(12)
            .and_then(|v| v.checked_add(20))
            .is_none_or(|v| v > p.s_cells.len)
        {
            return Err(Error::Corrupt("cell directory"));
        }
        p.n_cells = n;
        Ok(p)
    }

    /// Gives the source back.
    pub fn into_source(self) -> S {
        self.src
    }

    fn page(&mut self, n: u64) -> Result<&[u8], Error> {
        self.clock += 1;
        let clock = self.clock;
        if let Some(e) = self.cache.get_mut(&n) {
            e.1 = clock;
            self.io.hits += 1;
        } else {
            if self.cache.len() >= self.cap {
                // Evict the page used longest ago.
                if let Some(old) = self.cache.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| *k) {
                    self.cache.remove(&old);
                }
            }
            let off = n * PAGE as u64;
            let len = (self.src.len().saturating_sub(off)).min(PAGE as u64) as usize;
            if len == 0 {
                return Err(Error::Corrupt("read past the end"));
            }
            let mut b = vec![0u8; len].into_boxed_slice();
            self.src.read_at(off, &mut b).map_err(io_err)?;
            self.io.page_reads += 1;
            let seen = self
                .verified
                .get((n / 64) as usize)
                .is_some_and(|w| w >> (n % 64) & 1 == 1);
            if n >= 1 && n < self.checked_pages && !seen {
                let want = u32::from_le_bytes(
                    self.page_crc[n as usize * 4..n as usize * 4 + 4]
                        .try_into()
                        .unwrap(),
                );
                if crc32(&b) != want {
                    return Err(Error::Corrupt("page checksum"));
                }
                if let Some(w) = self.verified.get_mut((n / 64) as usize) {
                    *w |= 1 << (n % 64);
                }
            }
            self.cache.insert(n, (b, clock));
        }
        Ok(&self.cache[&n].0)
    }

    /// Copies `buf.len()` bytes from `off`.
    pub fn read(&mut self, mut off: u64, buf: &mut [u8]) -> Result<(), Error> {
        let mut done = 0;
        while done < buf.len() {
            let at = (off % PAGE as u64) as usize;
            let p = self.page(off / PAGE as u64)?;
            let n = (p.len().saturating_sub(at)).min(buf.len() - done);
            if n == 0 {
                return Err(Error::Corrupt("read past the end"));
            }
            buf[done..done + n].copy_from_slice(&p[at..at + n]);
            done += n;
            off += n as u64;
        }
        Ok(())
    }

    fn u32_at(&mut self, off: u64) -> Result<u32, Error> {
        let mut b = [0u8; 4];
        self.read(off, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn u64_at(&mut self, off: u64) -> Result<u64, Error> {
        let mut b = [0u8; 8];
        self.read(off, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    /// Reads every section and compares its CRC: the whole-file check done once after a pack
    /// arrives. Returns the number of bytes checked.
    pub fn verify(&mut self) -> Result<u64, Error> {
        let mut total = 0;
        let mut buf = vec![0u8; 64 * 1024];
        for s in self.header.sections.clone() {
            let mut crc = 0;
            let mut off = s.off;
            let end = s.off + s.len;
            while off < end {
                let n = ((end - off) as usize).min(buf.len());
                self.src.read_at(off, &mut buf[..n]).map_err(io_err)?;
                crc = crate::crc::update(crc, &buf[..n]);
                off += n as u64;
            }
            if crc != s.crc {
                return Err(Error::Corrupt("section checksum"));
            }
            total += s.len;
        }
        Ok(total)
    }

    // ------------------------------------------------------------ tiles

    /// The tile `id`, or `None` where the pack has nothing.
    pub fn tile(&mut self, id: TileId) -> Result<Option<Tile>, Error> {
        let Some(&(s, n)) = self.tile_dirs.get(id.level as usize) else {
            return Ok(None);
        };
        let key = id.key();
        let (mut lo, mut hi) = (0u64, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let k = self.u64_at(s.off + 8 + mid * 16)?;
            if k < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo >= n || self.u64_at(s.off + 8 + lo * 16)? != key {
            return Ok(None);
        }
        let off = u64::from(self.u32_at(s.off + 8 + lo * 16 + 8)?);
        let len = u64::from(self.u32_at(s.off + 8 + lo * 16 + 12)?);
        if off.checked_add(len).is_none_or(|e| e > s.len) || len > format::MAX_TILE_BYTES {
            return Err(Error::Corrupt("tile outside its section"));
        }
        let mut b = vec![0u8; len as usize];
        self.read(s.off + off, &mut b)?;
        Tile::decode(&b).map(Some)
    }

    /// Number of tiles at a level.
    pub fn tile_count(&self, level: u8) -> u64 {
        self.tile_dirs.get(level as usize).map_or(0, |d| d.1)
    }

    // ------------------------------------------------------------ graph

    /// Number of junctions.
    pub fn node_count(&self) -> u32 {
        (self.s_nodes.len / NODE_LEN - 1) as u32
    }

    /// Number of directed edges.
    pub fn edge_count(&self) -> u32 {
        (self.s_edges.len / EDGE_LEN) as u32
    }

    /// A junction: its position and the range of edges leaving it.
    pub fn node(&mut self, i: u32) -> Result<(Pt, std::ops::Range<u32>), Error> {
        if i >= self.node_count() {
            return Err(Error::Corrupt("node number"));
        }
        let mut b = [0u8; 24];
        self.read(self.s_nodes.off + u64::from(i) * NODE_LEN, &mut b)?;
        let g = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let (first, next) = (g(8), g(20));
        // No junction has more ways out than this; a file that says so would make every
        // search step as long as the file.
        if first > next || next > self.edge_count() || next - first > format::MAX_DEGREE {
            return Err(Error::Corrupt("node edges"));
        }
        Ok((
            Pt {
                y: g(0) as i32,
                x: g(4) as i32,
            },
            first..next,
        ))
    }

    /// An edge.
    pub fn edge(&mut self, e: u32) -> Result<Edge, Error> {
        if e >= self.edge_count() {
            return Err(Error::Corrupt("edge number"));
        }
        let mut b = [0u8; 24];
        self.read(self.s_edges.off + u64::from(e) * EDGE_LEN, &mut b)?;
        let g = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let ed = Edge {
            src: g(0),
            dst: g(4),
            len_dm: g(8),
            shape: g(12),
            name: g(16),
            speed_kmh: b[20],
            limit_kmh: b[21],
            class: b[22],
            flags: b[23],
        };
        let n = self.node_count();
        if ed.src >= n || ed.dst >= n {
            return Err(Error::Corrupt("edge ends"));
        }
        Ok(ed)
    }

    /// The edge's line from its source to its target, appended to `out`.
    pub fn shape(&mut self, ed: &Edge, out: &mut Vec<Pt>) -> Result<(), Error> {
        let a = self.node(ed.src)?.0;
        let b = self.node(ed.dst)?.0;
        let start = out.len();
        out.push(a);
        if ed.shape != NO_SHAPE {
            // Stored from the pair's first junction: our target if the edge is the reverse one.
            let origin = if ed.has(eflag::REVERSED) { b } else { a };
            let off = u64::from(ed.shape);
            if off >= self.s_shapes.len {
                return Err(Error::Corrupt("shape offset"));
            }
            let mut buf = [0u8; 64];
            let mut have = 0usize;
            let mut pos = 0usize;
            let mut at = self.s_shapes.off + off;
            let end = self.s_shapes.off + self.s_shapes.len;
            let mut next = |p: &mut Self| -> Result<i64, Error> {
                if have - pos < 10 && at < end {
                    buf.copy_within(pos..have, 0);
                    have -= pos;
                    pos = 0;
                    let n = ((end - at) as usize).min(buf.len() - have);
                    p.read(at, &mut buf[have..have + n])?;
                    have += n;
                    at += n as u64;
                }
                let mut c = Cur::new(&buf[pos..have]);
                let v = c.get().ok_or(Error::Corrupt("shape"))?;
                pos += c.i;
                Ok(v as i64)
            };
            let n = next(self)?;
            if n > format::MAX_SHAPE_POINTS {
                return Err(Error::Corrupt("shape length"));
            }
            let (mut x, mut y) = (i64::from(origin.x), i64::from(origin.y));
            let unzig = |v: i64| ((v as u64) >> 1) as i64 ^ -(v & 1);
            for _ in 0..n {
                x += unzig(next(self)?);
                y += unzig(next(self)?);
                if x.abs() > 180_000_000 || y.abs() > 90_000_000 {
                    return Err(Error::Corrupt("shape point"));
                }
                out.push(Pt {
                    x: x as i32,
                    y: y as i32,
                });
            }
            if ed.has(eflag::REVERSED) {
                out[start + 1..].reverse();
            }
        }
        out.push(b);
        Ok(())
    }

    /// The edge's stored name ([`format::Name`]); empty if it has none.
    pub fn name(&mut self, ed: &Edge) -> Result<String, Error> {
        if ed.name == 0 {
            return Ok(String::new());
        }
        let off = u64::from(ed.name);
        if off >= self.s_names.len {
            return Err(Error::Corrupt("name offset"));
        }
        let mut head = [0u8; 4];
        let n = ((self.s_names.len - off) as usize).min(4);
        self.read(self.s_names.off + off, &mut head[..n])?;
        let mut c = Cur::new(&head[..n]);
        let len = c.get().ok_or(Error::Corrupt("name"))?;
        if len > 1024 || off + c.i as u64 + len > self.s_names.len {
            return Err(Error::Corrupt("name length"));
        }
        let mut b = vec![0u8; len as usize];
        self.read(self.s_names.off + off + c.i as u64, &mut b)?;
        String::from_utf8(b).map_err(|_| Error::Corrupt("name text"))
    }

    /// Turn restrictions that start at edge `from`: (edge after the junction, `only`).
    pub fn restrictions(&mut self, from: u32, out: &mut Vec<(u32, bool)>) -> Result<(), Error> {
        out.clear();
        let n = self.s_restr.len / RESTR_LEN;
        let (mut lo, mut hi) = (0u64, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.u32_at(self.s_restr.off + mid * RESTR_LEN)? < from {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        while lo < n {
            let mut b = [0u8; 12];
            self.read(self.s_restr.off + lo * RESTR_LEN, &mut b)?;
            if u32::from_le_bytes(b[0..4].try_into().unwrap()) != from {
                break;
            }
            out.push((
                u32::from_le_bytes(b[4..8].try_into().unwrap()),
                u32::from_le_bytes(b[8..12].try_into().unwrap()) != 0,
            ));
            lo += 1;
        }
        Ok(())
    }

    /// Number of restriction records.
    pub fn restriction_count(&self) -> u64 {
        self.s_restr.len / RESTR_LEN
    }

    /// The edges passing through the cell that holds `p` shifted by (`dx`, `dy`) cells,
    /// appended to `out`.
    pub fn cell_edges(&mut self, p: Pt, dx: i64, dy: i64, out: &mut Vec<u32>) -> Result<(), Error> {
        let cx = ((i64::from(p.x) + format::BIAS_X) >> format::CELL_SHIFT) + dx;
        let cy = ((i64::from(p.y) + format::BIAS_Y) >> format::CELL_SHIFT) + dy;
        if cx < 0 || cy < 0 {
            return Ok(());
        }
        let key = ((cy as u64) << 32) | cx as u64;
        let base = self.s_cells.off + 8;
        let (mut lo, mut hi) = (0u64, self.n_cells);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.u64_at(base + mid * 12)? < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo >= self.n_cells || self.u64_at(base + lo * 12)? != key {
            return Ok(());
        }
        let a = u64::from(self.u32_at(base + lo * 12 + 8)?);
        let b = u64::from(self.u32_at(base + (lo + 1) * 12 + 8)?);
        let list = base + (self.n_cells + 1) * 12;
        if a > b
            || list + b * 4 > self.s_cells.off + self.s_cells.len
            || b - a > format::MAX_CELL_EDGES
        {
            return Err(Error::Corrupt("cell list"));
        }
        let mut buf = vec![0u8; ((b - a) * 4) as usize];
        self.read(list + a * 4, &mut buf)?;
        let n = self.edge_count();
        for c in buf.as_chunks::<4>().0.iter() {
            let e = u32::from_le_bytes(*c);
            if e >= n {
                return Err(Error::Corrupt("cell edge"));
            }
            out.push(e);
        }
        Ok(())
    }

    /// Reads every tile, junction, edge, line and cell list once, so a pack that passes can
    /// not fail later on a limit. For the builder and the phone: on a country this reads the
    /// whole file. Returns the largest of each: (tile bytes, ways out of a junction, points
    /// of a line, edges of a cell).
    pub fn walk(&mut self) -> Result<[u64; 4], Error> {
        let mut most = [0u64; 4];
        for (s, n) in self.tile_dirs {
            for i in 0..n {
                let off = u64::from(self.u32_at(s.off + 8 + i * 16 + 8)?);
                let len = u64::from(self.u32_at(s.off + 8 + i * 16 + 12)?);
                if off.checked_add(len).is_none_or(|e| e > s.len) || len > format::MAX_TILE_BYTES {
                    return Err(Error::Corrupt("tile outside its section"));
                }
                let mut b = vec![0u8; len as usize];
                self.read(s.off + off, &mut b)?;
                Tile::decode(&b)?;
                most[0] = most[0].max(len);
            }
        }
        let mut line = Vec::new();
        for i in 0..self.node_count() {
            let (_, out) = self.node(i)?;
            most[1] = most[1].max(u64::from(out.end - out.start));
            for e in out {
                let ed = self.edge(e)?;
                if ed.src != i {
                    return Err(Error::Corrupt("edge ends"));
                }
                line.clear();
                self.shape(&ed, &mut line)?;
                most[2] = most[2].max(line.len() as u64);
                self.name(&ed)?;
            }
        }
        let base = self.s_cells.off + 8;
        let mut last = u64::from(self.u32_at(base + 8)?);
        for i in 1..=self.n_cells {
            let b = u64::from(self.u32_at(base + i * 12 + 8)?);
            if b < last || b - last > format::MAX_CELL_EDGES {
                return Err(Error::Corrupt("cell list"));
            }
            most[3] = most[3].max(b - last);
            last = b;
        }
        Ok(most)
    }

    /// The whole search section (phone only: it can be large).
    pub fn search_section(&mut self) -> Result<Vec<u8>, Error> {
        let s = self
            .header
            .section(sec::SEARCH)
            .ok_or(Error::Corrupt("section missing"))?;
        let mut b = vec![0u8; s.len as usize];
        self.src.read_at(s.off, &mut b).map_err(io_err)?;
        if crc32(&b) != s.crc {
            return Err(Error::Corrupt("section checksum"));
        }
        Ok(b)
    }
}
