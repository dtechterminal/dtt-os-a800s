//! SquashFS 4.0 with XZ, read and written in pure Rust (no `unsquashfs` or
//! `mksquashfs`, so the same code runs in the browser). Layout from the
//! squashfs-tools 4.x sources' format description and the kernel's
//! `fs/squashfs`; checked against squashfs-tools 4.7.5 by the tests.
//!
//! **Read**: the subset the stock `customer.es` uses (and every image
//! `mksquashfs` makes from a plain tree): directories, regular files and
//! symbolic links, basic and extended inodes, data blocks, sparse blocks and
//! fragments, XZ or stored blocks. Device nodes, FIFOs and sockets are refused.
//! Owners and xattrs are not read: the vendor image is all-root without xattrs.
//!
//! **Write**: what `mksquashfs TREE OUT -comp xz -b 131072 -noappend -all-root
//! -no-xattrs -mkfs-time 0` makes of the same tree, entry for entry (type, name,
//! permissions, mtime, content, link target; owner 0:0): 128 KiB blocks, files
//! smaller than a block in fragments, the tail of a larger file in its own
//! block (mksquashfs's default, "tailends are not packed"), each block and
//! metadata block stored uncompressed when XZ does not make it smaller. The XZ
//! streams are what squashfs-tools' xz wrapper writes and the kernel's
//! `squashfs_xz` reads: one LZMA2 filter, preset 6 with a 128 KiB dictionary
//! (the block size: the kernel allocates a dictionary of exactly the block size
//! when the image carries no compressor options, so a larger one fails to
//! decode), CRC32 check. Not written: the NFS export table and duplicate
//! detection, which the kernel does not need. The output is deterministic: the
//! same tree gives the same bytes on every machine.

use crate::tree::{Kind, Node, Tree};
use std::collections::HashMap;
use std::io::{Read, Write};

pub const MAGIC: u32 = 0x7371_7368;
pub const BLOCK_SIZE: usize = 0x20000;
const BLOCK_LOG: u16 = 17;
const META: usize = 8192;
const COMP_XZ: u16 = 4;
const NO_XATTRS: u16 = 0x0200;
const META_RAW: u16 = 0x8000;
const DATA_RAW: u32 = 1 << 24;
const NONE: u64 = u64::MAX;
const NO_FRAG: u32 = u32::MAX;

const T_DIR: u16 = 1;
const T_FILE: u16 = 2;
const T_LINK: u16 = 3;
const T_LDIR: u16 = 8;
const T_LFILE: u16 = 9;
const T_LLINK: u16 = 10;

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn u64le(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

/// XZ as squashfs-tools writes it (see the module comment).
pub fn xz_compress(data: &[u8]) -> Vec<u8> {
    let mut o = lzma_rust2::XzOptions::with_preset(6);
    o.lzma_options.dict_size = BLOCK_SIZE as u32;
    o.set_check_sum_type(lzma_rust2::CheckType::Crc32);
    let mut w = lzma_rust2::XzWriter::new(Vec::with_capacity(data.len() / 2 + 64), o)
        .expect("valid XZ options");
    w.write_all(data).expect("writing to memory");
    w.finish().expect("writing to memory")
}

/// Decodes one XZ stream of at most `max` bytes.
pub fn xz_decompress(data: &[u8], max: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(max.min(BLOCK_SIZE));
    lzma_rust2::XzReader::new(data, false)
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("xz: {e}"))?;
    if out.len() > max {
        return Err(format!("xz block decodes to more than {max} bytes"));
    }
    Ok(out)
}

/// The superblock fields this module uses.
#[derive(Debug, Clone)]
pub struct Super {
    pub inodes: u32,
    pub mkfs_time: u32,
    pub block_size: usize,
    pub frags: u32,
    pub flags: u16,
    pub root: u64,
    pub bytes_used: u64,
    pub inode_table: u64,
    pub dir_table: u64,
    pub frag_table: u64,
}

pub fn superblock(img: &[u8]) -> Result<Super, String> {
    if img.len() < 96 || u32le(img, 0) != MAGIC {
        return Err("not a squashfs image".into());
    }
    let (major, minor) = (u16le(img, 28), u16le(img, 30));
    if (major, minor) != (4, 0) {
        return Err(format!("squashfs {major}.{minor}, expected 4.0"));
    }
    if u16le(img, 20) != COMP_XZ {
        return Err(format!(
            "squashfs compression {}, expected xz (4)",
            u16le(img, 20)
        ));
    }
    let block_size = u32le(img, 12) as usize;
    if !block_size.is_power_of_two()
        || !(4096..=1 << 20).contains(&block_size)
        || 1usize << u16le(img, 22) != block_size
    {
        return Err(format!("squashfs block size {block_size:#x}"));
    }
    let s = Super {
        inodes: u32le(img, 4),
        mkfs_time: u32le(img, 8),
        block_size,
        frags: u32le(img, 16),
        flags: u16le(img, 24),
        root: u64le(img, 32),
        bytes_used: u64le(img, 40),
        inode_table: u64le(img, 64),
        dir_table: u64le(img, 72),
        frag_table: u64le(img, 80),
    };
    if s.bytes_used > img.len() as u64 {
        return Err("squashfs image is cut short".into());
    }
    Ok(s)
}

/// Reads metadata blocks on demand (cached by their position).
struct Meta<'a> {
    img: &'a [u8],
    cache: HashMap<u64, (Vec<u8>, u64)>,
}

impl<'a> Meta<'a> {
    fn block(&mut self, at: u64) -> Result<&(Vec<u8>, u64), String> {
        if !self.cache.contains_key(&at) {
            let a = at as usize;
            let h = self
                .img
                .get(a..a + 2)
                .map(|b| u16le(b, 0))
                .ok_or("metadata past the end")?;
            let n = (h & 0x7fff) as usize;
            let raw = self
                .img
                .get(a + 2..a + 2 + n)
                .ok_or("metadata past the end")?;
            let data = if h & META_RAW != 0 {
                raw.to_vec()
            } else {
                xz_decompress(raw, META)?
            };
            self.cache.insert(at, (data, at + 2 + n as u64));
        }
        Ok(&self.cache[&at])
    }

    /// `n` bytes from metadata block `at`, offset `off`, crossing blocks as needed.
    /// Returns them and the position after them.
    fn read(
        &mut self,
        mut at: u64,
        mut off: usize,
        n: usize,
    ) -> Result<(Vec<u8>, u64, usize), String> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let (data, next) = self.block(at)?;
            if off > data.len() {
                return Err("metadata offset past its block".into());
            }
            let take = (n - out.len()).min(data.len() - off);
            out.extend_from_slice(&data[off..off + take]);
            off += take;
            if out.len() < n {
                if data.is_empty() {
                    return Err("empty metadata block".into());
                }
                at = *next;
                off = 0;
            }
        }
        Ok((out, at, off))
    }
}

struct Inode {
    kind: u16,
    mode: u32,
    mtime: u32,
    // dir
    dir_block: u32,
    dir_offset: u16,
    dir_size: u32,
    // file
    start: u64,
    size: u64,
    frag: u32,
    frag_offset: u32,
    blocks: Vec<u32>,
    // link
    target: Vec<u8>,
}

fn read_inode(m: &mut Meta, s: &Super, r: u64) -> Result<Inode, String> {
    let at = s.inode_table + (r >> 16);
    let off = (r & 0xffff) as usize;
    let (h, at, off) = m.read(at, off, 16)?;
    let kind = u16le(&h, 0);
    let mut i = Inode {
        kind,
        mode: u32::from(u16le(&h, 2)) & 0o7777,
        mtime: u32le(&h, 8),
        dir_block: 0,
        dir_offset: 0,
        dir_size: 0,
        start: 0,
        size: 0,
        frag: NO_FRAG,
        frag_offset: 0,
        blocks: Vec::new(),
        target: Vec::new(),
    };
    let nblocks = |size: u64, frag: u32| -> Result<usize, String> {
        let bs = s.block_size as u64;
        let n = if frag == NO_FRAG {
            size.div_ceil(bs)
        } else {
            size / bs
        };
        usize::try_from(n)
            .ok()
            .filter(|&n| n <= 1 << 20)
            .ok_or_else(|| format!("file of {size} bytes"))
    };
    match kind {
        T_DIR => {
            let (b, ..) = m.read(at, off, 16)?;
            i.dir_block = u32le(&b, 0);
            i.dir_size = u32::from(u16le(&b, 8));
            i.dir_offset = u16le(&b, 10);
        }
        T_LDIR => {
            let (b, ..) = m.read(at, off, 24)?;
            i.dir_size = u32le(&b, 4);
            i.dir_block = u32le(&b, 8);
            i.dir_offset = u16le(&b, 18);
        }
        T_FILE => {
            let (b, at, off) = m.read(at, off, 16)?;
            i.start = u64::from(u32le(&b, 0));
            i.frag = u32le(&b, 4);
            i.frag_offset = u32le(&b, 8);
            i.size = u64::from(u32le(&b, 12));
            let n = nblocks(i.size, i.frag)?;
            let (b, ..) = m.read(at, off, n * 4)?;
            i.blocks = (0..n).map(|k| u32le(&b, k * 4)).collect();
        }
        T_LFILE => {
            let (b, at, off) = m.read(at, off, 40)?;
            i.start = u64le(&b, 0);
            i.size = u64le(&b, 8);
            i.frag = u32le(&b, 28);
            i.frag_offset = u32le(&b, 32);
            let n = nblocks(i.size, i.frag)?;
            let (b, ..) = m.read(at, off, n * 4)?;
            i.blocks = (0..n).map(|k| u32le(&b, k * 4)).collect();
        }
        T_LINK | T_LLINK => {
            let (b, at, off) = m.read(at, off, 8)?;
            let n = u32le(&b, 4) as usize;
            if n > 4096 {
                return Err(format!("link target of {n} bytes"));
            }
            i.target = m.read(at, off, n)?.0;
        }
        4..=7 | 11..=14 => {
            return Err(format!(
                "inode type {kind} (device, FIFO or socket): not supported"
            ));
        }
        _ => return Err(format!("unknown inode type {kind}")),
    }
    Ok(i)
}

fn data_block(img: &[u8], at: u64, entry: u32, want: usize) -> Result<Vec<u8>, String> {
    let n = (entry & 0x00ff_ffff) as usize;
    if n == 0 {
        return Ok(vec![0; want]); // sparse
    }
    let a = at as usize;
    let raw = img.get(a..a + n).ok_or("data block past the end")?;
    let d = if entry & DATA_RAW != 0 {
        raw.to_vec()
    } else {
        xz_decompress(raw, BLOCK_SIZE.max(want))?
    };
    if d.len() < want {
        return Err(format!("data block of {} bytes, expected {want}", d.len()));
    }
    Ok(d)
}

fn read_file(
    img: &[u8],
    m: &mut Meta,
    s: &Super,
    i: &Inode,
    frags: &mut HashMap<u32, Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let size = usize::try_from(i.size).map_err(|_| "file too large")?;
    let mut out = Vec::with_capacity(size);
    let mut at = i.start;
    for &b in &i.blocks {
        let want = (size - out.len()).min(s.block_size);
        let d = data_block(img, at, b, want)?;
        out.extend_from_slice(&d[..want]);
        at += u64::from(b & 0x00ff_ffff);
    }
    if i.frag != NO_FRAG {
        if i.frag >= s.frags {
            return Err(format!("fragment {} of {}", i.frag, s.frags));
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = frags.entry(i.frag) {
            let k = i.frag as usize;
            let lookup = s.frag_table as usize + (k / 512) * 8;
            let blk = img
                .get(lookup..lookup + 8)
                .map(|b| u64le(b, 0))
                .ok_or("fragment table past the end")?;
            let (e, ..) = m.read(blk, (k % 512) * 16, 16)?;
            slot.insert(data_block(img, u64le(&e, 0), u32le(&e, 8), 0)?);
        }
        let f = &frags[&i.frag];
        let tail = size - out.len();
        let o = i.frag_offset as usize;
        out.extend_from_slice(f.get(o..o + tail).ok_or("fragment too short")?);
    }
    if out.len() != size {
        return Err("file blocks do not add up to its size".into());
    }
    Ok(out)
}

/// Reads every directory, file and link of a squashfs image into a tree.
pub fn read(img: &[u8]) -> Result<Tree, String> {
    let s = superblock(img)?;
    let mut m = Meta {
        img,
        cache: HashMap::new(),
    };
    let mut frags = HashMap::new();
    let root = read_inode(&mut m, &s, s.root)?;
    if root.kind != T_DIR && root.kind != T_LDIR {
        return Err("the root is not a directory".into());
    }
    let mut tree = Tree {
        root_mode: root.mode,
        root_mtime: root.mtime,
        nodes: Default::default(),
    };
    let mut todo = vec![(String::new(), root)];
    let mut seen = 0usize;
    while let Some((path, dir)) = todo.pop() {
        let len = (dir.dir_size as usize).saturating_sub(3);
        if len == 0 {
            continue;
        }
        let (b, ..) = m.read(
            s.dir_table + u64::from(dir.dir_block),
            dir.dir_offset as usize,
            len,
        )?;
        let mut p = 0;
        while p < b.len() {
            let h = b.get(p..p + 12).ok_or("directory header cut short")?;
            let (count, start) = (u32le(h, 0) as usize + 1, u32le(h, 4));
            p += 12;
            for _ in 0..count {
                let e = b.get(p..p + 8).ok_or("directory entry cut short")?;
                let off = u16le(e, 0);
                let nlen = u16le(e, 6) as usize + 1;
                let name = b
                    .get(p + 8..p + 8 + nlen)
                    .ok_or("directory entry cut short")?;
                p += 8 + nlen;
                let name = std::str::from_utf8(name).map_err(|_| "file name not UTF-8")?;
                if name.is_empty() || name.contains('/') || name == "." || name == ".." {
                    return Err(format!("bad file name {name:?}"));
                }
                seen += 1;
                if seen > 1 << 20 {
                    return Err("too many entries".into());
                }
                let child = if path.is_empty() {
                    name.to_string()
                } else {
                    format!("{path}/{name}")
                };
                let r = (u64::from(start) << 16) | u64::from(off);
                let i = read_inode(&mut m, &s, r)?;
                let node = |kind| Node {
                    kind,
                    mode: i.mode,
                    mtime: i.mtime,
                };
                match i.kind {
                    T_DIR | T_LDIR => {
                        tree.nodes.insert(child.clone(), node(Kind::Dir));
                        todo.push((child, i));
                    }
                    T_FILE | T_LFILE => {
                        let d = read_file(img, &mut m, &s, &i, &mut frags)?;
                        tree.nodes.insert(child, node(Kind::File(d)));
                    }
                    _ => {
                        let t = String::from_utf8(i.target.clone())
                            .map_err(|_| "link target not UTF-8")?;
                        tree.nodes.insert(child, node(Kind::Symlink(t)));
                    }
                }
            }
        }
    }
    Ok(tree)
}

/// Accumulates a metadata table: 8 KiB blocks, each compressed when that helps.
#[derive(Default)]
struct MetaWriter {
    out: Vec<u8>,
    cur: Vec<u8>,
}

impl MetaWriter {
    /// (offset of the current block in `out`, offset in the block): where the next byte goes.
    fn pos(&self) -> (u32, u16) {
        (self.out.len() as u32, self.cur.len() as u16)
    }
    fn put(&mut self, mut b: &[u8]) {
        while !b.is_empty() {
            let take = b.len().min(META - self.cur.len());
            self.cur.extend_from_slice(&b[..take]);
            b = &b[take..];
            if self.cur.len() == META {
                self.flush();
            }
        }
    }
    fn flush(&mut self) {
        if self.cur.is_empty() {
            return;
        }
        let c = xz_compress(&self.cur);
        if c.len() < self.cur.len() {
            self.out.extend_from_slice(&(c.len() as u16).to_le_bytes());
            self.out.extend_from_slice(&c);
        } else {
            self.out
                .extend_from_slice(&(self.cur.len() as u16 | META_RAW).to_le_bytes());
            self.out.extend_from_slice(&self.cur);
        }
        self.cur.clear();
    }
    fn finish(mut self) -> Vec<u8> {
        self.flush();
        self.out
    }
}

/// A block as squashfs stores it: XZ when smaller, else the bytes as they are.
fn pack_block(d: &[u8]) -> (Vec<u8>, u32) {
    let c = xz_compress(d);
    if c.len() < d.len() {
        let n = c.len() as u32;
        (c, n)
    } else {
        (d.to_vec(), d.len() as u32 | DATA_RAW)
    }
}

struct FileLoc {
    start: u64,
    blocks: Vec<u32>,
    frag: u32,
    frag_offset: u32,
}

/// Writes `tree` as a squashfs image (see the module comment). `progress`
/// gets (file bytes done, file bytes in all) as data blocks are compressed.
pub fn write(tree: &Tree, progress: &mut dyn FnMut(u64, u64)) -> Result<Vec<u8>, String> {
    // Children by directory, names sorted byte-wise (BTreeMap order is not that:
    // "a/b" vs "a-b"), as squashfs requires for its directory lookups.
    let mut kids: HashMap<&str, Vec<&str>> = HashMap::new();
    kids.insert("", Vec::new());
    for (k, n) in &tree.nodes {
        let parent = k.rsplit_once('/').map_or("", |(p, _)| p);
        if !tree.is_dir(parent) {
            return Err(format!("{k}: parent is not a directory"));
        }
        kids.entry(parent).or_default().push(k.as_str());
        if n.kind == Kind::Dir {
            kids.entry(k.as_str()).or_default();
        }
        if n.mode > 0o7777 {
            return Err(format!("{k}: mode {:o}", n.mode));
        }
    }
    let name = |p: &str| p.rsplit_once('/').map_or(p, |(_, n)| n).to_string();
    for v in kids.values_mut() {
        v.sort_by_key(|p| name(p).into_bytes());
    }

    // Inode numbers: a directory's entries in order, each subdirectory's own
    // entries before it, the root last.
    let mut num: HashMap<&str, u32> = HashMap::new();
    fn number<'a>(
        d: &'a str,
        kids: &HashMap<&str, Vec<&'a str>>,
        tree: &Tree,
        num: &mut HashMap<&'a str, u32>,
    ) {
        for &c in &kids[d] {
            if tree.is_dir(c) {
                number(c, kids, tree, num);
            } else {
                let n = num.len() as u32 + 1;
                num.insert(c, n);
            }
        }
        let n = num.len() as u32 + 1;
        num.insert(d, n);
    }
    number("", &kids, tree, &mut num);
    let inodes = num.len() as u32;

    // Data: every file's blocks after the superblock; small files into fragments.
    let total: u64 = tree
        .nodes
        .values()
        .map(|n| match &n.kind {
            Kind::File(d) => d.len() as u64,
            _ => 0,
        })
        .sum();
    let mut done = 0u64;
    let mut img = vec![0u8; 96];
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut frag_entries: Vec<(u64, u32)> = Vec::new();
    let mut locs: HashMap<&str, FileLoc> = HashMap::new();
    let flush_frag = |img: &mut Vec<u8>, buf: &mut Vec<u8>, entries: &mut Vec<(u64, u32)>| {
        if buf.is_empty() {
            return;
        }
        let (b, e) = pack_block(buf);
        entries.push((img.len() as u64, e));
        img.extend_from_slice(&b);
        buf.clear();
    };
    let mut order: Vec<&str> = Vec::new();
    fn walk<'a>(
        d: &'a str,
        kids: &HashMap<&str, Vec<&'a str>>,
        tree: &Tree,
        out: &mut Vec<&'a str>,
    ) {
        for &c in &kids[d] {
            if tree.is_dir(c) {
                walk(c, kids, tree, out);
            } else {
                out.push(c);
            }
        }
    }
    walk("", &kids, tree, &mut order);
    for &p in &order {
        let Kind::File(d) = &tree.nodes[p].kind else {
            continue;
        };
        let mut loc = FileLoc {
            start: img.len() as u64,
            blocks: Vec::new(),
            frag: NO_FRAG,
            frag_offset: 0,
        };
        if d.len() >= BLOCK_SIZE {
            for chunk in d.chunks(BLOCK_SIZE) {
                let (b, e) = pack_block(chunk);
                img.extend_from_slice(&b);
                loc.blocks.push(e);
                done += chunk.len() as u64;
                progress(done, total);
            }
        } else if !d.is_empty() {
            if frag_buf.len() + d.len() > BLOCK_SIZE {
                flush_frag(&mut img, &mut frag_buf, &mut frag_entries);
            }
            loc.frag = frag_entries.len() as u32;
            loc.frag_offset = frag_buf.len() as u32;
            frag_buf.extend_from_slice(d);
            done += d.len() as u64;
            progress(done, total);
        }
        locs.insert(p, loc);
    }
    flush_frag(&mut img, &mut frag_buf, &mut frag_entries);
    progress(total, total);

    // Inodes and directories, deepest first.
    let mut it = MetaWriter::default();
    let mut dt = MetaWriter::default();
    struct Ctx<'a, 'b> {
        tree: &'a Tree,
        kids: &'b HashMap<&'a str, Vec<&'a str>>,
        num: &'b HashMap<&'a str, u32>,
        locs: &'b HashMap<&'a str, FileLoc>,
        inodes: u32,
    }
    fn header(b: &mut Vec<u8>, kind: u16, mode: u32, mtime: u32, n: u32) {
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend_from_slice(&(mode as u16).to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes()); // uid index: id table entry 0 = root
        b.extend_from_slice(&0u16.to_le_bytes()); // gid index
        b.extend_from_slice(&mtime.to_le_bytes());
        b.extend_from_slice(&n.to_le_bytes());
    }
    /// Writes the inodes under `d` and `d`'s own; returns its inode reference.
    fn emit(
        c: &Ctx,
        d: &str,
        parent: u32,
        it: &mut MetaWriter,
        dt: &mut MetaWriter,
    ) -> Result<u64, String> {
        // (name, basic type, inode block, offset in block, inode number)
        let mut ents: Vec<(Vec<u8>, u16, u32, u16, u32)> = Vec::new();
        let dnum = c.num[d];
        let mut subdirs = 0u32;
        for &k in &c.kids[d] {
            let n = &c.tree.nodes[k];
            let nm = k.rsplit_once('/').map_or(k, |(_, x)| x).as_bytes().to_vec();
            if nm.len() > 256 {
                return Err(format!("{k}: name longer than 256 bytes"));
            }
            let knum = c.num[k];
            let (kind, r) = match &n.kind {
                Kind::Dir => {
                    subdirs += 1;
                    (T_DIR, emit(c, k, dnum, it, dt)?)
                }
                Kind::File(data) => {
                    let l = &c.locs[k];
                    let (blk, off) = it.pos();
                    let mut b = Vec::new();
                    let size = data.len() as u64;
                    if l.start <= u64::from(u32::MAX) && size <= u64::from(u32::MAX) {
                        header(&mut b, T_FILE, n.mode, n.mtime, knum);
                        b.extend_from_slice(&(l.start as u32).to_le_bytes());
                        b.extend_from_slice(&l.frag.to_le_bytes());
                        b.extend_from_slice(&l.frag_offset.to_le_bytes());
                        b.extend_from_slice(&(size as u32).to_le_bytes());
                    } else {
                        header(&mut b, T_LFILE, n.mode, n.mtime, knum);
                        b.extend_from_slice(&l.start.to_le_bytes());
                        b.extend_from_slice(&size.to_le_bytes());
                        b.extend_from_slice(&0u64.to_le_bytes()); // sparse bytes
                        b.extend_from_slice(&1u32.to_le_bytes()); // links
                        b.extend_from_slice(&l.frag.to_le_bytes());
                        b.extend_from_slice(&l.frag_offset.to_le_bytes());
                        b.extend_from_slice(&u32::MAX.to_le_bytes()); // no xattr
                    }
                    for e in &l.blocks {
                        b.extend_from_slice(&e.to_le_bytes());
                    }
                    it.put(&b);
                    (T_FILE, (u64::from(blk) << 16) | u64::from(off))
                }
                Kind::Symlink(t) => {
                    let (blk, off) = it.pos();
                    let mut b = Vec::new();
                    header(&mut b, T_LINK, n.mode, n.mtime, knum);
                    b.extend_from_slice(&1u32.to_le_bytes());
                    b.extend_from_slice(&(t.len() as u32).to_le_bytes());
                    b.extend_from_slice(t.as_bytes());
                    it.put(&b);
                    (T_LINK, (u64::from(blk) << 16) | u64::from(off))
                }
            };
            ents.push((nm, kind, (r >> 16) as u32, (r & 0xffff) as u16, knum));
        }

        // The listing: runs of at most 256 entries whose inodes share a metadata block
        // and whose numbers are within ±32767 of the run's first.
        let (dblk, doff) = dt.pos();
        let mut listing = Vec::new();
        let mut i = 0;
        while i < ents.len() {
            let (blk, base) = (ents[i].2, ents[i].4);
            let mut j = i;
            while j < ents.len()
                && j - i < 256
                && ents[j].2 == blk
                && (i64::from(ents[j].4) - i64::from(base)).abs() <= 32767
            {
                j += 1;
            }
            listing.extend_from_slice(&((j - i - 1) as u32).to_le_bytes());
            listing.extend_from_slice(&blk.to_le_bytes());
            listing.extend_from_slice(&base.to_le_bytes());
            for e in &ents[i..j] {
                listing.extend_from_slice(&e.3.to_le_bytes());
                listing
                    .extend_from_slice(&((i64::from(e.4) - i64::from(base)) as i16).to_le_bytes());
                listing.extend_from_slice(&e.1.to_le_bytes());
                listing.extend_from_slice(&((e.0.len() - 1) as u16).to_le_bytes());
                listing.extend_from_slice(&e.0);
            }
            i = j;
        }
        dt.put(&listing);
        let size = listing.len() as u32 + 3;

        let (mode, mtime) = if d.is_empty() {
            (c.tree.root_mode, c.tree.root_mtime)
        } else {
            let n = &c.tree.nodes[d];
            (n.mode, n.mtime)
        };
        let parent = if d.is_empty() { c.inodes + 1 } else { parent };
        let (blk, off) = it.pos();
        let mut b = Vec::new();
        if size <= 0xffff {
            header(&mut b, T_DIR, mode, mtime, dnum);
            b.extend_from_slice(&dblk.to_le_bytes());
            b.extend_from_slice(&(2 + subdirs).to_le_bytes());
            b.extend_from_slice(&(size as u16).to_le_bytes());
            b.extend_from_slice(&doff.to_le_bytes());
            b.extend_from_slice(&parent.to_le_bytes());
        } else {
            header(&mut b, T_LDIR, mode, mtime, dnum);
            b.extend_from_slice(&(2 + subdirs).to_le_bytes());
            b.extend_from_slice(&size.to_le_bytes());
            b.extend_from_slice(&dblk.to_le_bytes());
            b.extend_from_slice(&parent.to_le_bytes());
            b.extend_from_slice(&0u16.to_le_bytes()); // no index
            b.extend_from_slice(&doff.to_le_bytes());
            b.extend_from_slice(&u32::MAX.to_le_bytes()); // no xattr
        }
        it.put(&b);
        Ok((u64::from(blk) << 16) | u64::from(off))
    }
    let ctx = Ctx {
        tree,
        kids: &kids,
        num: &num,
        locs: &locs,
        inodes,
    };
    let root = emit(&ctx, "", 0, &mut it, &mut dt)?;

    let inode_table = img.len() as u64;
    img.extend_from_slice(&it.finish());
    let dir_table = img.len() as u64;
    img.extend_from_slice(&dt.finish());

    // A table of fixed-size entries: metadata blocks, then their positions.
    let table = |img: &mut Vec<u8>, entries: &[u8]| -> u64 {
        let mut starts = Vec::new();
        for chunk in entries.chunks(META) {
            starts.push(img.len() as u64);
            let mut w = MetaWriter::default();
            w.put(chunk);
            img.extend_from_slice(&w.finish());
        }
        let at = img.len() as u64;
        for s in starts {
            img.extend_from_slice(&s.to_le_bytes());
        }
        at
    };
    let frag_table = if frag_entries.is_empty() {
        NONE
    } else {
        let mut e = Vec::new();
        for (start, size) in &frag_entries {
            e.extend_from_slice(&start.to_le_bytes());
            e.extend_from_slice(&size.to_le_bytes());
            e.extend_from_slice(&0u32.to_le_bytes());
        }
        table(&mut img, &e)
    };
    let id_table = table(&mut img, &0u32.to_le_bytes());
    let bytes_used = img.len() as u64;
    img.resize(img.len().next_multiple_of(4096), 0);

    let mut sb = Vec::with_capacity(96);
    for v in [
        MAGIC,
        inodes,
        0,
        BLOCK_SIZE as u32,
        frag_entries.len() as u32,
    ] {
        sb.extend_from_slice(&v.to_le_bytes());
    }
    for v in [COMP_XZ, BLOCK_LOG, NO_XATTRS, 1, 4, 0] {
        sb.extend_from_slice(&v.to_le_bytes());
    }
    for v in [
        root,
        bytes_used,
        id_table,
        NONE,
        inode_table,
        dir_table,
        frag_table,
        NONE,
    ] {
        sb.extend_from_slice(&v.to_le_bytes());
    }
    img[..96].copy_from_slice(&sb);
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tree {
        let mut t = Tree {
            root_mode: 0o775,
            root_mtime: 1_770_000_000,
            nodes: Default::default(),
        };
        t.put_file("a/small", b"hello".to_vec(), 0o644).unwrap();
        t.put_file("a/empty", Vec::new(), 0o600).unwrap();
        // incompressible, a full block and a tail: data blocks stored raw
        let mut x = 0x1234_5678u32;
        let noise: Vec<u8> = (0..BLOCK_SIZE + 999)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        t.put_file("a/b/noise", noise, 0o4755).unwrap();
        t.put_file("zeros", vec![0; 3 * BLOCK_SIZE + 5], 0o644)
            .unwrap();
        t.put(
            "a/link",
            Node {
                kind: Kind::Symlink("small".into()),
                mode: 0o777,
                mtime: 5,
            },
        )
        .unwrap();
        t.mkdir_all("emptydir").unwrap();
        for i in 0..300 {
            t.put_file(&format!("many/f{i:03}"), vec![i as u8; i], 0o644)
                .unwrap();
        }
        // names that sort differently byte-wise and path-wise
        t.put_file("a-b", b"1".to_vec(), 0o644).unwrap();
        t.put_file("a.b", b"2".to_vec(), 0o644).unwrap();
        t
    }

    #[test]
    fn round_trip() {
        let t = sample();
        let img = write(&t, &mut |_, _| {}).unwrap();
        assert_eq!(img.len() % 4096, 0);
        let back = read(&img).unwrap();
        assert_eq!(back, t);
        let s = superblock(&img).unwrap();
        assert_eq!(s.inodes as usize, t.nodes.len() + 1);
        assert_eq!(s.mkfs_time, 0);
    }

    #[test]
    fn deterministic() {
        let t = sample();
        assert_eq!(
            write(&t, &mut |_, _| {}).unwrap(),
            write(&t, &mut |_, _| {}).unwrap()
        );
    }

    #[test]
    fn xz_stream_is_what_the_kernel_reads() {
        let c = xz_compress(&[7u8; 1000]);
        // stream header: magic, flags 00 01 (CRC32)
        assert_eq!(&c[..6], b"\xfd7zXZ\0");
        assert_eq!(&c[6..8], &[0, 1]);
        // block header: one filter, LZMA2 (0x21) with a dictionary byte of at most 128 KiB
        let hdr = &c[12..];
        assert_eq!(hdr[1] & 0x03, 0, "one filter");
        let fid = hdr[2];
        assert_eq!(fid, 0x21, "LZMA2 only, no BCJ");
        let dict = hdr[4];
        let size = (2u64 | u64::from(dict & 1)) << (dict / 2 + 11);
        assert!(size <= BLOCK_SIZE as u64, "dictionary {size}");
        assert_eq!(xz_decompress(&c, 1000).unwrap(), vec![7u8; 1000]);
        assert!(xz_decompress(&c, 999).is_err());
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        let t = sample();
        let mut img = write(&t, &mut |_, _| {}).unwrap();
        assert!(read(&img[..50]).is_err());
        img[20] = 1; // gzip
        assert!(read(&img).is_err());
    }
}
