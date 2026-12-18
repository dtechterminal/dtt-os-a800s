//! Legacy U-Boot image header (`mkimage`), what `bootm` checks before it jumps.

use dtt_updater::env::crc32;

pub const MAGIC: u32 = 0x2705_1956;
pub const HEADER: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub size: u32,
    pub load: u32,
    pub entry: u32,
    pub os: u8,
    pub arch: u8,
    pub kind: u8,
    pub comp: u8,
    pub name: String,
}

fn be(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// Magic, header CRC and data CRC, as `bootm` verifies them.
pub fn check(img: &[u8]) -> Result<Header, String> {
    if img.len() < HEADER {
        return Err("shorter than a uImage header".into());
    }
    if be(img, 0) != MAGIC {
        return Err(format!("bad magic {:#010x}", be(img, 0)));
    }
    let mut h = img[..HEADER].to_vec();
    h[4..8].fill(0);
    if crc32(&h) != be(img, 4) {
        return Err("bad header CRC".into());
    }
    let size = be(img, 12) as usize;
    let data = img
        .get(HEADER..HEADER + size)
        .ok_or("data runs past what was loaded")?;
    if crc32(data) != be(img, 24) {
        return Err("bad data CRC".into());
    }
    Ok(Header {
        size: size as u32,
        load: be(img, 16),
        entry: be(img, 20),
        os: img[28],
        arch: img[29],
        kind: img[30],
        comp: img[31],
        name: String::from_utf8_lossy(&img[32..64])
            .trim_end_matches('\0')
            .to_string(),
    })
}
