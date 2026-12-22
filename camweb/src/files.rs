//! Recordings on the SD card: the folder summary, media kinds and the MP4 duration reader.
//! Names and paths are parsed by `dtt_core::media` (see `v1::files`).

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;

use serde::Serialize;

use crate::httputil::path_ext;

/// Recording folders on the SD card (from libDCF / Config.cgi).
pub const CATEGORIES: [&str; 5] = ["Normal", "Event", "Parking", "Lapse", "Photo"];

pub fn valid_category(c: &str) -> bool {
    CATEGORIES.contains(&c)
}

/// API camera name to folder.
pub fn camera_dir(cam: &str) -> Option<&'static str> {
    match cam {
        "front" => Some("Front"),
        "rear" => Some("Back"),
        _ => None,
    }
}

pub fn media_kind(name: &str) -> &'static str {
    match path_ext(name).to_lowercase().as_str() {
        ".mp4" | ".ts" | ".mov" => "video",
        ".jpg" | ".jpeg" => "photo",
        _ => "",
    }
}

/// Largest `moov` read into memory (recorderd's is about 1 KB).
const MAX_MOOV: u64 = 1 << 20;
/// Largest `moof` read into memory (one fragment's sample table).
const MAX_MOOF: u64 = 1 << 20;
/// First read of a clip: recorderd's whole init segment (about 1 KB) is in it.
const FIRST_READ: usize = 4096;
/// Every later read: a fragment's `moof` (about 0.5 KB) with the `mdat` header behind it, so a
/// fragment costs one read.
const NEXT_READ: usize = 1024;

/// Reads a clip's duration without loading the file: `mvhd` in `moov`, or for a fragmented
/// MP4 whose `mvhd` says 0 (recorderd's clips, which ffprobe reads as 60 s) the span of its
/// fragments, from the first `moof`'s `tfdt` to the end of the last `moof`'s samples.
///
/// A recorderd clip has no shorter way: it is append-only, with no index and no length written
/// at its end or into `moov` (recorderd/src/clip.rs), and the last fragment is up to several MB
/// long, so finding it from the end would read more than walking the heads does. That is a
/// read per fragment (one a second), each far from the last on the card: requests do not wait
/// for it, see [`crate::lengths`].
pub fn mp4_duration(name: &Path) -> Result<f64, String> {
    File::open(name)
        .and_then(|f| clip_length(&f, || true))
        .map_err(|e| e.to_string())
}

/// [`mp4_duration`] of an open file. An error of kind `InvalidData` or `UnexpectedEof` is
/// about what the file holds and stays until it changes; any other is the card's, or `go`,
/// asked before each read, has said no.
pub fn clip_length(f: &File, mut go: impl FnMut() -> bool) -> io::Result<f64> {
    let size = f.metadata()?.len();
    length_of(&mut Window::new(size, |off, buf: &mut [u8]| {
        if !go() {
            return Err(io::Error::other("stopped"));
        }
        f.read_exact_at(buf, off)
    }))
}

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

/// The part of a file read last. Box headers next to each other come out of one read.
struct Window<R> {
    size: u64,
    read: R,
    at: u64,
    buf: Vec<u8>,
}

impl<R: FnMut(u64, &mut [u8]) -> io::Result<()>> Window<R> {
    fn new(size: u64, read: R) -> Self {
        Self {
            size,
            read,
            at: 0,
            buf: Vec::new(),
        }
    }

    /// `n` bytes at `off`, from the last read if they were in it.
    fn get(&mut self, off: u64, n: usize) -> io::Result<&[u8]> {
        let end = off
            .checked_add(n as u64)
            .ok_or_else(|| bad("bad box size"))?;
        if end > self.size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if off < self.at || end > self.at + self.buf.len() as u64 {
            let ahead = if self.buf.is_empty() {
                FIRST_READ
            } else {
                NEXT_READ
            };
            let len = (n.max(ahead) as u64).min(self.size - off) as usize;
            self.buf.resize(len, 0);
            self.at = off;
            if let Err(e) = (self.read)(off, &mut self.buf) {
                self.buf.clear();
                return Err(e);
            }
        }
        let from = (off - self.at) as usize;
        Ok(&self.buf[from..from + n])
    }

    /// The box at `off` of a run of boxes that ends at `end`: (type, header length, whole
    /// length). The length is as the file says it, 0 meaning up to `end`.
    fn header(&mut self, off: u64, end: u64) -> io::Result<([u8; 4], u64, u64)> {
        let h = self.get(off, 8)?;
        let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
        let typ = [h[4], h[5], h[6], h[7]];
        Ok(match size {
            0 => (typ, 8, end - off),
            1 => {
                let h = self.get(off, 16)?;
                let size = u64::from_be_bytes(h[8..16].try_into().unwrap_or_default());
                (typ, 16, size)
            }
            n => (typ, 8, u64::from(n)),
        })
    }

    /// The payload (offset, length) of the first box of type `typ` among the boxes in
    /// `start..end`.
    fn find(&mut self, start: u64, end: u64, typ: &[u8; 4]) -> io::Result<(u64, u64)> {
        let mut off = start;
        while off.checked_add(8).is_some_and(|e| e <= end) {
            let (t, hdr, len) = self.header(off, end)?;
            if len < hdr {
                return Err(bad("bad box size"));
            }
            if &t == typ {
                return Ok((off + hdr, len - hdr));
            }
            off = off.checked_add(len).ok_or_else(|| bad("bad box size"))?;
        }
        Err(bad(format!(
            "box {} not found",
            String::from_utf8_lossy(typ)
        )))
    }

    /// A whole payload of at most `max` bytes.
    fn payload(&mut self, (off, len): (u64, u64), max: u64) -> io::Result<&[u8]> {
        if len > max {
            return Err(bad("box too large"));
        }
        self.get(off, len as usize)
    }
}

fn length_of<R: FnMut(u64, &mut [u8]) -> io::Result<()>>(w: &mut Window<R>) -> io::Result<f64> {
    let (moov, msize) = w.find(0, w.size, b"moov")?;
    let end = moov.checked_add(msize).ok_or_else(|| bad("bad box size"))?;
    let (mvhd, _) = w.find(moov, end, b"mvhd")?;
    let hdr = w.get(mvhd, 32)?;
    let (ts, dur) = if hdr[0] == 1 {
        (be32(hdr, 20), be64(hdr, 24).map(|d| d as f64))
    } else {
        (be32(hdr, 12), be32(hdr, 16).map(f64::from))
    };
    let (ts, dur) = (ts.unwrap_or(0), dur.unwrap_or(0.0));
    if ts == 0 {
        return Err(bad("zero timescale"));
    }
    if dur == 0.0 {
        return fragmented_duration(w, (moov, msize));
    }
    Ok(dur / f64::from(ts))
}

/// The child boxes of `buf`: (type, payload). Stops at the first malformed box.
fn children(buf: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let size = u32::from_be_bytes(buf[off..off + 4].try_into().unwrap_or_default()) as usize;
        let typ: [u8; 4] = buf[off + 4..off + 8].try_into().unwrap_or_default();
        let (size, hdr) = match size {
            0 => (buf.len() - off, 8),
            1 if off + 16 <= buf.len() => (
                u64::from_be_bytes(buf[off + 8..off + 16].try_into().unwrap_or_default()) as usize,
                16,
            ),
            _ => (size, 8),
        };
        if size < hdr || off.checked_add(size).is_none_or(|e| e > buf.len()) {
            break;
        }
        out.push((typ, &buf[off + hdr..off + size]));
        off += size;
    }
    out
}

fn child<'a>(buf: &'a [u8], typ: &[u8; 4]) -> Option<&'a [u8]> {
    children(buf)
        .into_iter()
        .find(|(t, _)| t == typ)
        .map(|(_, b)| b)
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// A track of a fragmented MP4: its timescale and the `trex` default sample duration.
#[derive(Clone, Copy, Default)]
struct FragTrack {
    timescale: u32,
    default_duration: u32,
}

/// Track id → timescale (`mdhd`) and default duration (`mvex`/`trex`).
fn frag_tracks(moov: &[u8]) -> HashMap<u32, FragTrack> {
    let mut tracks = HashMap::new();
    for (t, trak) in children(moov) {
        if &t != b"trak" {
            continue;
        }
        let id = child(trak, b"tkhd").and_then(|h| match h.first()? {
            1 => be32(h, 20),
            _ => be32(h, 12),
        });
        let ts = child(trak, b"mdia")
            .and_then(|m| child(m, b"mdhd"))
            .and_then(|h| match h.first()? {
                1 => be32(h, 20),
                _ => be32(h, 12),
            });
        if let (Some(id), Some(ts)) = (id, ts) {
            tracks.insert(
                id,
                FragTrack {
                    timescale: ts,
                    default_duration: 0,
                },
            );
        }
    }
    if let Some(mvex) = child(moov, b"mvex") {
        for (t, trex) in children(mvex) {
            if &t == b"trex"
                && let (Some(id), Some(d)) = (be32(trex, 4), be32(trex, 12))
                && let Some(tr) = tracks.get_mut(&id)
            {
                tr.default_duration = d;
            }
        }
    }
    tracks
}

/// Per track in one `moof`: (track id, `tfdt`, sum of its sample durations).
fn moof_spans(moof: &[u8], tracks: &HashMap<u32, FragTrack>) -> Vec<(u32, u64, u64)> {
    let mut out = Vec::new();
    for (t, traf) in children(moof) {
        if &t != b"traf" {
            continue;
        }
        let Some(tfhd) = child(traf, b"tfhd") else {
            continue;
        };
        let (Some(flags), Some(id)) = (be32(tfhd, 0).map(|v| v & 0x00ff_ffff), be32(tfhd, 4))
        else {
            continue;
        };
        // Optional tfhd fields in order: base data offset (8), sample description (4),
        // default duration (4).
        let mut at = 8;
        if flags & 0x01 != 0 {
            at += 8;
        }
        if flags & 0x02 != 0 {
            at += 4;
        }
        let default = if flags & 0x08 != 0 {
            be32(tfhd, at)
        } else {
            None
        }
        .or_else(|| tracks.get(&id).map(|t| t.default_duration))
        .unwrap_or(0);
        let base = child(traf, b"tfdt")
            .and_then(|d| match d.first()? {
                1 => be64(d, 4),
                _ => be32(d, 4).map(u64::from),
            })
            .unwrap_or(0);
        let mut sum = 0u64;
        for (t, trun) in children(traf) {
            if &t != b"trun" {
                continue;
            }
            let (Some(flags), Some(count)) =
                (be32(trun, 0).map(|v| v & 0x00ff_ffff), be32(trun, 4))
            else {
                continue;
            };
            let mut at = 8;
            if flags & 0x001 != 0 {
                at += 4;
            }
            if flags & 0x004 != 0 {
                at += 4;
            }
            if flags & 0x100 == 0 {
                sum += u64::from(count) * u64::from(default);
                continue;
            }
            let per = 4 * [0x100, 0x200, 0x400, 0x800]
                .iter()
                .filter(|f| flags & *f != 0)
                .count();
            for i in 0..count as usize {
                match be32(trun, at + i * per) {
                    Some(d) => sum += u64::from(d),
                    None => break,
                }
            }
        }
        out.push((id, base, sum));
    }
    out
}

/// The duration of a fragmented MP4: the longest track's span from the first `moof`'s decode
/// time to the end of the last `moof`'s samples.
fn fragmented_duration<R: FnMut(u64, &mut [u8]) -> io::Result<()>>(
    w: &mut Window<R>,
    moov: (u64, u64),
) -> io::Result<f64> {
    let tracks = frag_tracks(w.payload(moov, MAX_MOOV)?);
    // The first and last moof among the top-level boxes after moov.
    let (mut first, mut last) = (None, None);
    let size = w.size;
    let mut off = moov.0 + moov.1;
    while off + 8 <= size {
        let (typ, hdr, len) = match w.header(off, size) {
            Ok(h) => h,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        };
        if len < hdr || len > size - off {
            break; // a torn tail: the fragments before it still count
        }
        if &typ == b"moof" {
            first.get_or_insert((off + hdr, len - hdr));
            last = Some((off + hdr, len - hdr));
        }
        off += len;
    }
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(0.0);
    };
    // The last one first: the walk ended there, so it is mostly still in the window.
    let ends = moof_spans(w.payload(last, MAX_MOOF)?, &tracks);
    let start: HashMap<u32, u64> = moof_spans(w.payload(first, MAX_MOOF)?, &tracks)
        .into_iter()
        .map(|(id, base, _)| (id, base))
        .collect();
    let mut best = 0.0f64;
    for (id, base, sum) in ends {
        let Some(t) = tracks.get(&id).filter(|t| t.timescale > 0) else {
            continue;
        };
        let span = (base + sum).saturating_sub(start.get(&id).copied().unwrap_or(0));
        best = best.max(span as f64 / f64::from(t.timescale));
    }
    Ok(best)
}

#[derive(Serialize, Debug)]
pub struct FolderSummary {
    pub category: &'static str,
    pub camera: &'static str,
    pub count: u64,
    pub bytes: u64,
}

/// Count and size of every category/camera folder, sorted by category then
/// camera.
pub fn summarize_media(sd: &Path) -> Vec<FolderSummary> {
    let mut out = Vec::new();
    for c in CATEGORIES {
        for (cam, dir) in [("front", "Front"), ("rear", "Back")] {
            let mut fs = FolderSummary {
                category: c,
                camera: cam,
                count: 0,
                bytes: 0,
            };
            if let Ok(entries) = std::fs::read_dir(sd.join(c).join(dir)) {
                for e in entries.filter_map(Result::ok) {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if e.file_type().is_ok_and(|t| t.is_dir())
                        || media_kind(&name).is_empty()
                        || name.starts_with('.')
                    {
                        continue;
                    }
                    fs.count += 1;
                    if let Ok(md) = e.metadata() {
                        fs.bytes += md.len();
                    }
                }
            }
            out.push(fs);
        }
    }
    out.sort_by(|a, b| a.category.cmp(b.category).then(a.camera.cmp(b.camera)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use recorderd::hal::{AudioCodec, AudioConfig};
    use recorderd::mp4::write::{Run, TrackRun, TrackSpec, fragment, init_segment};

    /// A clip laid out by recorderd's own writer: a second of 8 kHz PCM a fragment.
    fn clip(fragments: u32) -> Vec<u8> {
        let mut b = init_segment(&[TrackSpec::Audio(AudioConfig {
            codec: AudioCodec::PcmS16le,
            sample_rate: 8000,
            channels: 1,
        })]);
        for i in 0..fragments {
            b.extend_from_slice(&fragment(
                i + 1,
                &[TrackRun {
                    track_id: 1,
                    base_decode_time: u64::from(i) * 8000,
                    run: Run::Uniform {
                        count: 8000,
                        size: 2,
                    },
                    data: vec![0; 16_000],
                }],
            ));
        }
        b
    }

    #[test]
    fn a_fragment_costs_one_read() {
        let b = clip(60);
        let mut reads = 0;
        let d = length_of(&mut Window::new(b.len() as u64, |off, buf: &mut [u8]| {
            reads += 1;
            let off = off as usize;
            buf.copy_from_slice(&b[off..off + buf.len()]);
            Ok(())
        }))
        .unwrap();
        assert_eq!(d, 60.0);
        // The start of the file, a read a fragment (the walk before this one took two), and the
        // first `moof` once more.
        assert!(reads <= 62, "{reads} reads");
    }

    #[test]
    fn a_card_error_is_told_from_a_file_without_a_length() {
        let b = clip(3);
        let e = length_of(&mut Window::new(b.len() as u64, |off, buf: &mut [u8]| {
            if off > 0 {
                return Err(io::Error::other("card"));
            }
            buf.copy_from_slice(&b[..buf.len()]);
            Ok(())
        }))
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Other);
        let junk = [0xffu8; 64];
        let e = length_of(&mut Window::new(64, |off, buf: &mut [u8]| {
            let off = off as usize;
            buf.copy_from_slice(&junk[off..off + buf.len()]);
            Ok(())
        }))
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }
}
