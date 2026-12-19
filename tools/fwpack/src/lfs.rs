//! The MISC partition's littlefs image (`misc.es` in the stock SD update): one root directory of
//! small files that U-Boot's `bootlogo` reads (`config.ini` `[LOGO]` names the JPEGs).
//!
//! Only the shape the stock image has is supported, read and written: littlefs disk version
//! 2.0, 128 KiB blocks, the whole directory in the superblock pair (blocks 0 and 1), and every
//! file either inline or in a single data block (a one-block CTZ list holds only data). Layout
//! from littlefs SPEC.md and the stock 2.2.31ww `misc.es` (11 blocks, 9 files).

use std::collections::BTreeMap;

/// Block size of the stock image.
pub const BLOCK: usize = 0x20000;
/// Disk version the stock image records (2.0), written unchanged.
pub const VERSION: u32 = 0x0002_0000;
/// Commits end on this boundary, as in the stock image (its commits end at 0x400).
const PROG: usize = 0x400;
const NAME_MAX: u32 = 255;
const FILE_MAX: u32 = 0x7fff_ffff;
const ATTR_MAX: u32 = 0x3fe;

const T_REG: u32 = 0x001;
const T_DIR: u32 = 0x002;
const T_SUPERBLOCK: u32 = 0x0ff;
const T_INLINE: u32 = 0x201;
const T_CTZ: u32 = 0x202;
const T_CREATE: u32 = 0x401;
const T_DELETE: u32 = 0x4ff;

fn mktag(t: u32, id: u32, len: u32) -> u32 {
    (t << 20) | (id << 10) | len
}

/// littlefs's CRC-32: the reflected 0x04C11DB7 polynomial from 0xFFFFFFFF, without the final
/// inversion the common CRC-32 applies.
fn crc(seed: u32, data: &[u8]) -> u32 {
    let mut c = seed;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
    }
    c
}

fn le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

#[derive(Clone, Debug, Default)]
struct Entry {
    name: Option<(u32, Vec<u8>)>,
    data: Option<Data>,
}

#[derive(Clone, Debug)]
enum Data {
    Inline(Vec<u8>),
    Ctz { head: u32, size: u32 },
}

/// One metadata block: its revision and the entries after replaying every valid commit.
fn fetch(b: &[u8]) -> Option<(u32, Vec<Entry>)> {
    let rev = le(b, 0);
    let mut good: Vec<Entry> = Vec::new();
    let mut work = good.clone();
    let mut off = 4;
    let mut ptag: u32 = 0xffff_ffff;
    let mut c = crc(0xffff_ffff, &b[..4]);
    let mut any = false;
    while off + 4 <= b.len() {
        let raw = u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
        let tag = raw ^ ptag;
        if tag >> 31 != 0 {
            break;
        }
        let t = (tag >> 20) & 0x7ff;
        let id = ((tag >> 10) & 0x3ff) as usize;
        let len = tag & 0x3ff;
        let dlen = if len == 0x3ff { 0 } else { len as usize };
        if off + 4 + dlen > b.len() {
            break;
        }
        let data = &b[off + 4..off + 4 + dlen];
        if t & 0x700 == 0x500 {
            // CRC: covers everything since the last CRC, up to and including this tag.
            c = crc(c, &b[off..off + 4]);
            if dlen < 4 || le(data, 0) != c {
                break;
            }
            good = work.clone();
            any = true;
            off += 4 + dlen;
            ptag = tag ^ ((t & 1) << 31);
            c = 0xffff_ffff;
            continue;
        }
        c = crc(c, &b[off..off + 4 + dlen]);
        let grow = |w: &mut Vec<Entry>, id: usize| {
            if w.len() <= id {
                w.resize(id + 1, Entry::default());
            }
        };
        match t {
            T_CREATE => {
                let at = id.min(work.len());
                work.insert(at, Entry::default());
            }
            T_DELETE => {
                if id < work.len() {
                    work.remove(id);
                }
            }
            T_REG | T_DIR | T_SUPERBLOCK => {
                grow(&mut work, id);
                work[id].name = Some((t, data.to_vec()));
            }
            T_INLINE => {
                grow(&mut work, id);
                work[id].data = Some(Data::Inline(data.to_vec()));
            }
            T_CTZ if dlen == 8 => {
                grow(&mut work, id);
                work[id].data = Some(Data::Ctz {
                    head: le(data, 0),
                    size: le(data, 4),
                });
            }
            0x600..=0x6ff => return None, // a directory tail: more than one block, unsupported
            _ => {}                       // user attributes (timestamps), move state
        }
        off += 4 + dlen;
        ptag = tag;
    }
    any.then_some((rev, good))
}

/// The files of a littlefs image, by name.
pub fn read(img: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if img.len() < 2 * BLOCK || !img.len().is_multiple_of(BLOCK) {
        return Err(format!("littlefs image of {:#x} bytes", img.len()));
    }
    let a = fetch(&img[..BLOCK]);
    let b = fetch(&img[BLOCK..2 * BLOCK]);
    let (_, entries) = match (a, b) {
        // The newer revision wins (sequence comparison, as littlefs does).
        (Some(a), Some(b)) => {
            if (b.0.wrapping_sub(a.0) as i32) > 0 {
                b
            } else {
                a
            }
        }
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err("no valid littlefs metadata in blocks 0 and 1".into()),
    };
    let sb = entries.first().ok_or("no superblock entry")?;
    match (&sb.name, &sb.data) {
        (Some((T_SUPERBLOCK, n)), Some(Data::Inline(s))) if n == b"littlefs" && s.len() >= 24 => {
            let (ver, bs, count) = (le(s, 0), le(s, 4), le(s, 8));
            if ver >> 16 != 2 {
                return Err(format!("littlefs disk version {ver:#x}"));
            }
            if bs as usize != BLOCK {
                return Err(format!("littlefs block size {bs:#x}"));
            }
            if count as usize * BLOCK > img.len() {
                return Err(format!("superblock counts {count} blocks, image has fewer"));
            }
        }
        _ => return Err("entry 0 is not a littlefs superblock".into()),
    }
    let mut files = BTreeMap::new();
    for e in &entries[1..] {
        let Some((t, n)) = &e.name else { continue };
        let name = String::from_utf8(n.clone()).map_err(|_| "file name not UTF-8")?;
        if *t != T_REG {
            return Err(format!(
                "{name}: not a regular file (directories unsupported)"
            ));
        }
        let data = match &e.data {
            Some(Data::Inline(d)) => d.clone(),
            Some(Data::Ctz { head, size }) => {
                let (h, n) = (*head as usize, *size as usize);
                if h < 2 || n > BLOCK || (h + 1) * BLOCK > img.len() {
                    return Err(format!(
                        "{name}: block {h}, {n} bytes: unsupported or outside"
                    ));
                }
                img[h * BLOCK..h * BLOCK + n].to_vec()
            }
            None => Vec::new(),
        };
        files.insert(name, data);
    }
    Ok(files)
}

/// A littlefs image holding `files` (names sorted, as littlefs keeps them), each in its own
/// block after the superblock pair; the image is exactly as many blocks as it uses. Both
/// blocks of the pair get the full directory (revisions 1 and 2), as the stock image has.
pub fn build(files: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
    let count = 2 + files.len();
    let mut img = vec![0xffu8; count * BLOCK];
    for (i, (name, data)) in files.iter().enumerate() {
        if name.is_empty() || name.len() > NAME_MAX as usize || name.contains('/') {
            return Err(format!("bad file name {name:?}"));
        }
        if data.len() > BLOCK {
            return Err(format!("{name}: {} bytes, over one block", data.len()));
        }
        let b = 2 + i;
        img[b * BLOCK..b * BLOCK + data.len()].copy_from_slice(data);
    }
    let mut sb = Vec::new();
    for v in [
        VERSION,
        BLOCK as u32,
        count as u32,
        NAME_MAX,
        FILE_MAX,
        ATTR_MAX,
    ] {
        sb.extend_from_slice(&v.to_le_bytes());
    }
    let mut attrs: Vec<(u32, Vec<u8>)> = vec![
        (mktag(T_SUPERBLOCK, 0, 8), b"littlefs".to_vec()),
        (mktag(T_INLINE, 0, 24), sb),
    ];
    for (i, (name, data)) in files.iter().enumerate() {
        let id = 1 + i as u32;
        attrs.push((
            mktag(T_REG, id, name.len() as u32),
            name.as_bytes().to_vec(),
        ));
        let mut ctz = (2 + i as u32).to_le_bytes().to_vec();
        ctz.extend_from_slice(&(data.len() as u32).to_le_bytes());
        attrs.push((mktag(T_CTZ, id, 8), ctz));
    }
    for (pair, rev) in [(0usize, 1u32), (1, 2)] {
        let blk = &mut img[pair * BLOCK..(pair + 1) * BLOCK];
        let mut off = 0;
        let put = |blk: &mut [u8], off: &mut usize, b: &[u8]| {
            blk[*off..*off + b.len()].copy_from_slice(b);
            *off += b.len();
        };
        put(blk, &mut off, &rev.to_le_bytes());
        let mut ptag = 0xffff_ffffu32;
        for (tag, data) in &attrs {
            put(blk, &mut off, &(tag ^ ptag).to_be_bytes());
            put(blk, &mut off, data);
            ptag = *tag;
        }
        // CRC tag: its length runs to the commit's end on the PROG boundary (the CRC itself
        // and padding). The next word is erased (0xFF), so the reset bit is 0 and a reader
        // stops there.
        let after = off + 4;
        let end = (after + 4).next_multiple_of(PROG);
        let len = end - after;
        if len > 0x3fe {
            return Err("metadata commit padding over one CRC tag".into());
        }
        let tag = mktag(0x500, 0x3ff, len as u32);
        put(blk, &mut off, &(tag ^ ptag).to_be_bytes());
        let c = crc(0xffff_ffff, &blk[..off]);
        put(blk, &mut off, &c.to_le_bytes());
        if end > BLOCK {
            return Err("directory metadata over one block".into());
        }
    }
    Ok(img)
}

/// MISC files by name.
pub type Files = BTreeMap<String, Vec<u8>>;

/// The MISC image an update writes (`dtt-fwpack misc`, D19): the stock image's MISC files
/// (`stock_misc`, the stock `misc.es`) with each of `replace` put in place of the stock file of
/// that name. Every name must already be a stock MISC file. The result is checked as
/// `pack --misc` checks it (littlefs, `config.ini` and the JPEG logo it names) and read back.
/// Returns the image and its files.
pub fn replace(stock_misc: &[u8], replace: &Files) -> Result<(Vec<u8>, Files), String> {
    let mut files = read(stock_misc).map_err(|e| format!("stock MISC: {e}"))?;
    if replace.is_empty() {
        return Err("no MISC file to replace".into());
    }
    for (name, data) in replace {
        if !files.contains_key(name) {
            return Err(format!(
                "{name} is not a stock MISC file ({})",
                files.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        files.insert(name.clone(), data.clone());
    }
    let img = build(&files)?;
    crate::image::check_misc(&img)?;
    if read(&img)? != files {
        return Err("MISC image does not read back identically".into());
    }
    Ok((img, files))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> BTreeMap<String, Vec<u8>> {
        let mut f = BTreeMap::new();
        f.insert(
            "config.ini".into(),
            b"[LOGO]\nm_sLogoFile0 = boot0_480x854.jpg\n".to_vec(),
        );
        f.insert("boot0_480x854.jpg".into(), vec![0xd8; 13_570]);
        f.insert("updating.jpg".into(), vec![7; BLOCK]);
        f.insert("empty".into(), Vec::new());
        f
    }

    #[test]
    fn crc_is_littlefs_crc() {
        // littlefs's lfs_crc(0xffffffff, …) is the common CRC-32 without its final inversion.
        assert_eq!(crc(0xffff_ffff, b"123456789"), !0xCBF4_3926);
    }

    #[test]
    fn round_trip() {
        let f = files();
        let img = build(&f).unwrap();
        assert_eq!(img.len(), (2 + f.len()) * BLOCK);
        assert_eq!(read(&img).unwrap(), f);
    }

    #[test]
    fn either_metadata_block_is_enough() {
        let f = files();
        let mut img = build(&f).unwrap();
        img[BLOCK + 40] ^= 0xff; // break block 1 (the newer one)
        assert_eq!(read(&img).unwrap(), f);
        let mut img = build(&f).unwrap();
        img[40] ^= 0xff;
        assert_eq!(read(&img).unwrap(), f);
        img[BLOCK + 40] ^= 0xff;
        assert!(read(&img).is_err());
    }

    #[test]
    fn refuses_what_it_cannot_write() {
        let mut f = files();
        f.insert("big".into(), vec![0; BLOCK + 1]);
        assert!(build(&f).is_err());
        let mut f = files();
        f.insert("a/b".into(), vec![1]);
        assert!(build(&f).is_err());
    }
}
