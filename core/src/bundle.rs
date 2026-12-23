//! Diagnostics bundles (docs/DIAGNOSTICS.md): a plain ZIP archive, so a maintainer can open
//! one with any unzip tool, Android writes one with `java.util.zip`, and GitHub accepts it as
//! an attachment. Feature `bundle` (camweb writes the camera's; `tools/diagbundle` reads both).
//!
//! Only what these bundles need: deflated or stored entries, sizes in the local headers (no
//! data descriptors, so `ZipInputStream` reads them in one pass), no ZIP64, no encryption.
//! The reader caps every entry and the whole archive, so a hostile file cannot fill memory.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;

/// The camera bundle's format id (`manifest.json` `format`).
pub const CAMERA_FORMAT: &str = "dtt-diag-camera-v1";
/// The app report's format id (`report.json` `format`).
pub const REPORT_FORMAT: &str = "dtt-diag-report-v1";

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;

/// One file of an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Path inside the archive, `/`-separated.
    pub name: String,
    /// The uncompressed bytes.
    pub data: Vec<u8>,
}

struct Central {
    name: String,
    crc: u32,
    csize: u32,
    usize: u32,
    offset: u32,
    method: u16,
    time: u16,
    date: u16,
}

/// Builds an archive in memory.
pub struct ZipWriter {
    out: Vec<u8>,
    entries: Vec<Central>,
    time: u16,
    date: u16,
}

/// MS-DOS time and date of a Unix time (UTC; before 1980: 1980-01-01).
fn dos_time(unix: i64) -> (u16, u16) {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    if !(1980..=2107).contains(&y) {
        return (0, (1 << 5) | 1);
    }
    let time = ((secs / 3600) << 11) | (((secs % 3600) / 60) << 5) | ((secs % 60) / 2);
    let date = ((y - 1980) << 9) | (m << 5) | d;
    (time as u16, date as u16)
}

impl ZipWriter {
    /// A new archive whose entries carry `unix_time` as their modified time.
    pub fn new(unix_time: i64) -> ZipWriter {
        let (time, date) = dos_time(unix_time);
        ZipWriter {
            out: Vec::new(),
            entries: Vec::new(),
            time,
            date,
        }
    }

    /// Adds a file, deflated (stored when that is not smaller).
    pub fn add(&mut self, name: &str, data: &[u8]) {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(6));
        let deflated = enc.write_all(data).and_then(|_| enc.finish()).ok();
        let (method, body): (u16, &[u8]) = match &deflated {
            Some(d) if d.len() < data.len() => (8, d),
            _ => (0, data),
        };
        let offset = self.out.len() as u32;
        let o = &mut self.out;
        o.extend_from_slice(&LOCAL.to_le_bytes());
        o.extend_from_slice(&20u16.to_le_bytes()); // version needed
        o.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 names
        o.extend_from_slice(&method.to_le_bytes());
        o.extend_from_slice(&self.time.to_le_bytes());
        o.extend_from_slice(&self.date.to_le_bytes());
        o.extend_from_slice(&crc.sum().to_le_bytes());
        o.extend_from_slice(&(body.len() as u32).to_le_bytes());
        o.extend_from_slice(&(data.len() as u32).to_le_bytes());
        o.extend_from_slice(&(name.len() as u16).to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        o.extend_from_slice(name.as_bytes());
        o.extend_from_slice(body);
        self.entries.push(Central {
            name: name.to_owned(),
            crc: crc.sum(),
            csize: body.len() as u32,
            usize: data.len() as u32,
            offset,
            method,
            time: self.time,
            date: self.date,
        });
    }

    /// Bytes written so far (compressed entries; the directory comes at the end).
    pub fn len(&self) -> usize {
        self.out.len()
    }

    /// True before the first entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The finished archive.
    pub fn finish(mut self) -> Vec<u8> {
        let start = self.out.len() as u32;
        for e in &self.entries {
            let o = &mut self.out;
            o.extend_from_slice(&CENTRAL.to_le_bytes());
            o.extend_from_slice(&0x031eu16.to_le_bytes()); // made by: Unix, 3.0
            o.extend_from_slice(&20u16.to_le_bytes());
            o.extend_from_slice(&0x0800u16.to_le_bytes());
            o.extend_from_slice(&e.method.to_le_bytes());
            o.extend_from_slice(&e.time.to_le_bytes());
            o.extend_from_slice(&e.date.to_le_bytes());
            o.extend_from_slice(&e.crc.to_le_bytes());
            o.extend_from_slice(&e.csize.to_le_bytes());
            o.extend_from_slice(&e.usize.to_le_bytes());
            o.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            o.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
            o.extend_from_slice(&(0o100644u32 << 16).to_le_bytes()); // external: -rw-r--r--
            o.extend_from_slice(&e.offset.to_le_bytes());
            o.extend_from_slice(e.name.as_bytes());
        }
        let size = self.out.len() as u32 - start;
        let n = self.entries.len() as u16;
        let o = &mut self.out;
        o.extend_from_slice(&END.to_le_bytes());
        o.extend_from_slice(&[0; 4]);
        o.extend_from_slice(&n.to_le_bytes());
        o.extend_from_slice(&n.to_le_bytes());
        o.extend_from_slice(&size.to_le_bytes());
        o.extend_from_slice(&start.to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        self.out
    }
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, String> {
    b.get(i..i + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| "truncated archive".to_owned())
}

fn u32_at(b: &[u8], i: usize) -> Result<u32, String> {
    b.get(i..i + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated archive".to_owned())
}

/// Reads every entry of an archive (directories skipped). Refuses an entry larger than
/// `max_entry` or a total above `max_total` uncompressed bytes, encrypted entries, methods
/// other than stored and deflate, and CRC mismatches.
pub fn read(bytes: &[u8], max_entry: usize, max_total: usize) -> Result<Vec<Entry>, String> {
    // The end record is in the last 64 KiB + 22 bytes (its comment is at most 64 KiB).
    let lo = bytes.len().saturating_sub(65_557);
    let eocd = (lo..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(bytes, i) == Ok(END))
        .ok_or("not a ZIP archive (no end record)")?;
    let count = usize::from(u16_at(bytes, eocd + 10)?);
    let mut p = u32_at(bytes, eocd + 16)? as usize;
    let mut out = Vec::with_capacity(count);
    let mut total = 0usize;
    for _ in 0..count {
        if u32_at(bytes, p)? != CENTRAL {
            return Err("bad central directory".into());
        }
        let flags = u16_at(bytes, p + 8)?;
        let method = u16_at(bytes, p + 10)?;
        let crc = u32_at(bytes, p + 16)?;
        let csize = u32_at(bytes, p + 20)? as usize;
        let usize_ = u32_at(bytes, p + 24)? as usize;
        let nlen = usize::from(u16_at(bytes, p + 28)?);
        let xlen = usize::from(u16_at(bytes, p + 30)?);
        let clen = usize::from(u16_at(bytes, p + 32)?);
        let off = u32_at(bytes, p + 42)? as usize;
        let name = bytes
            .get(p + 46..p + 46 + nlen)
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .ok_or("truncated name")?;
        p += 46 + nlen + xlen + clen;
        if name.ends_with('/') {
            continue;
        }
        if flags & 1 != 0 {
            return Err(format!("{name}: encrypted"));
        }
        if usize_ > max_entry {
            return Err(format!("{name}: {usize_} bytes, more than {max_entry}"));
        }
        total += usize_;
        if total > max_total {
            return Err(format!("more than {max_total} bytes uncompressed"));
        }
        if u32_at(bytes, off)? != LOCAL {
            return Err(format!("{name}: bad local header"));
        }
        let lnlen = usize::from(u16_at(bytes, off + 26)?);
        let lxlen = usize::from(u16_at(bytes, off + 28)?);
        let ds = off + 30 + lnlen + lxlen;
        let body = bytes
            .get(ds..ds + csize)
            .ok_or(format!("{name}: truncated"))?;
        let data = match method {
            0 => body.to_vec(),
            8 => {
                let mut v = Vec::with_capacity(usize_);
                DeflateDecoder::new(body)
                    .take(max_entry as u64 + 1)
                    .read_to_end(&mut v)
                    .map_err(|e| format!("{name}: {e}"))?;
                v
            }
            m => return Err(format!("{name}: compression method {m}")),
        };
        if data.len() != usize_ {
            return Err(format!("{name}: size differs"));
        }
        let mut c = flate2::Crc::new();
        c.update(&data);
        if c.sum() != crc {
            return Err(format!("{name}: CRC differs"));
        }
        out.push(Entry { name, data });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut z = ZipWriter::new(1_766_221_200); // 2025-12-20T09:00:00Z
        let log = "   12.345 netd: started\n".repeat(400);
        z.add("logs/current.log", log.as_bytes());
        z.add("manifest.json", br#"{"format":"dtt-diag-camera-v1"}"#);
        z.add("empty.txt", b"");
        let bytes = z.finish();
        assert!(bytes.len() < log.len() / 4, "deflated: {}", bytes.len());
        let e = read(&bytes, 1 << 20, 1 << 22).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].name, "logs/current.log");
        assert_eq!(e[0].data, log.as_bytes());
        assert_eq!(e[1].data, br#"{"format":"dtt-diag-camera-v1"}"#);
        assert!(e[2].data.is_empty());
    }

    #[test]
    fn limits_and_damage() {
        let mut z = ZipWriter::new(0);
        z.add("a", &[b'x'; 10_000]);
        let bytes = z.finish();
        assert!(
            read(&bytes, 9_999, 1 << 20)
                .unwrap_err()
                .contains("more than")
        );
        assert!(
            read(&bytes, 1 << 20, 9_999)
                .unwrap_err()
                .contains("more than")
        );
        let mut bad = bytes.clone();
        let body = 30 + 1; // local header + name
        bad[body + 2] ^= 0xff;
        assert!(read(&bad, 1 << 20, 1 << 20).is_err());
        assert!(read(b"not a zip", 10, 10).is_err());
    }

    #[test]
    fn dos_times() {
        // 2026-12-20 09:15:30 UTC.
        let (t, d) = dos_time(1_797_758_130);
        assert_eq!(t, (9 << 11) | (15 << 5) | 15);
        assert_eq!(d, ((2026 - 1980) << 9) | (12 << 5) | 20);
        assert_eq!(dos_time(0), (0, (1 << 5) | 1));
    }
}
