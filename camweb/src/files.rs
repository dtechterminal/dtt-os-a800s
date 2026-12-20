//! Recordings on the SD card: the folder summary, media kinds and the MP4 duration reader.
//! Names and paths are parsed by `dtt_core::media` (see `v1::files`).

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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

/// Reads a clip's duration without loading the file: `mvhd` in `moov`, or for a fragmented
/// MP4 whose `mvhd` says 0 (recorderd's clips, which ffprobe reads as 60 s) the span of its
/// fragments, from the first `moof`'s `tfdt` to the end of the last `moof`'s samples.
pub fn mp4_duration(name: &Path) -> Result<f64, String> {
    let f = File::open(name).map_err(|e| e.to_string())?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let size = i64::try_from(size).map_err(|e| e.to_string())?;
    let (moov, msize) = find_box(&f, 0, size, b"moov")?;
    let end = moov.checked_add(msize).ok_or("bad box size")?;
    let (mvhd, _) = find_box(&f, moov, end, b"mvhd")?;
    let mut hdr = [0u8; 32];
    f.read_exact_at(&mut hdr, mvhd as u64)
        .map_err(|e| e.to_string())?;
    let (ts, dur) = if hdr[0] == 1 {
        let ts = u32::from_be_bytes(hdr[20..24].try_into().unwrap_or_default());
        let dur = u64::from_be_bytes(hdr[24..32].try_into().unwrap_or_default());
        (ts, dur as f64)
    } else {
        let ts = u32::from_be_bytes(hdr[12..16].try_into().unwrap_or_default());
        let dur = u32::from_be_bytes(hdr[16..20].try_into().unwrap_or_default());
        (ts, f64::from(dur))
    };
    if ts == 0 {
        return Err("zero timescale".into());
    }
    if dur == 0.0 {
        return fragmented_duration(&f, size, moov, end);
    }
    Ok(dur / f64::from(ts))
}

/// Lengths of closed recordings by path, keyed on size and modification time.
type DurationCache = HashMap<PathBuf, (u64, i128, f64)>;
static DURATIONS: Mutex<Option<DurationCache>> = Mutex::new(None);
/// Entries kept at most (a 128 GB card holds about 2,000 clip sets).
const MAX_CACHED: usize = 8192;
/// A file modified this recently may still grow: its length is not kept.
const SETTLED: std::time::Duration = std::time::Duration::from_secs(10);

fn duration_key(path: &Path) -> Option<(u64, i128, bool)> {
    let md = std::fs::metadata(path).ok()?;
    let m = md.modified().ok()?;
    let ns = m
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128);
    let settled = m.elapsed().is_ok_and(|age| age >= SETTLED);
    Some((md.len(), ns, settled))
}

/// The length of a recording when it is already known: `Some` from the cache (closed files
/// only), `None` when it would have to be read.
///
/// A fragmented clip's length takes a read per fragment header (recorderd writes 0.5 s
/// fragments: about 240 reads for a 60 s clip, each far apart on the card), so a listing of
/// 200 recorderd clips would read the card some 48,000 times while it records. Closed files
/// never change, so each is read once per camweb run.
pub fn cached_duration(path: &Path) -> Option<f64> {
    let (len, ns, _) = duration_key(path)?;
    let g = DURATIONS.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref()?
        .get(path)
        .filter(|(l, m, _)| *l == len && *m == ns)
        .map(|(_, _, d)| *d)
}

/// [`mp4_duration`] through the cache of closed files ([`cached_duration`]).
pub fn mp4_duration_cached(path: &Path) -> Option<f64> {
    if let Some(d) = cached_duration(path) {
        return Some(d);
    }
    let key = duration_key(path)?;
    let d = mp4_duration(path).ok()?;
    if key.2 {
        let mut g = DURATIONS.lock().unwrap_or_else(|e| e.into_inner());
        let map = g.get_or_insert_with(HashMap::new);
        if map.len() >= MAX_CACHED {
            map.clear();
        }
        map.insert(path.to_path_buf(), (key.0, key.1, d));
    }
    Some(d)
}

/// Largest `moov` read into memory (recorderd's is about 1 KB).
const MAX_MOOV: i64 = 1 << 20;
/// Largest `moof` read into memory (one fragment's sample table).
const MAX_MOOF: i64 = 1 << 20;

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
fn frag_tracks(moov: &[u8]) -> std::collections::HashMap<u32, FragTrack> {
    let mut tracks = std::collections::HashMap::new();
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
fn moof_spans(
    moof: &[u8],
    tracks: &std::collections::HashMap<u32, FragTrack>,
) -> Vec<(u32, u64, u64)> {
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
fn fragmented_duration(f: &File, size: i64, moov: i64, moov_end: i64) -> Result<f64, String> {
    let read = |off: i64, len: i64, max: i64| -> Result<Vec<u8>, String> {
        if len > max || off < 0 || len < 0 {
            return Err("box too large".into());
        }
        let mut b = vec![0u8; len as usize];
        f.read_exact_at(&mut b, off as u64)
            .map_err(|e| e.to_string())?;
        Ok(b)
    };
    let tracks = frag_tracks(&read(moov, moov_end - moov, MAX_MOOV)?);
    // The first and last moof among the top-level boxes after moov.
    let (mut first, mut last) = (None, None);
    let mut off = moov_end;
    let mut h = [0u8; 16];
    while off + 8 <= size {
        f.read_exact_at(&mut h[..8], off as u64)
            .map_err(|e| e.to_string())?;
        let (len, hdr) = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            0 => (size - off, 8),
            1 => {
                f.read_exact_at(&mut h[8..16], off as u64 + 8)
                    .map_err(|e| e.to_string())?;
                (
                    u64::from_be_bytes(h[8..16].try_into().unwrap_or_default()) as i64,
                    16,
                )
            }
            n => (i64::from(n), 8),
        };
        if len < hdr || off + len > size {
            break; // a torn tail: the fragments before it still count
        }
        if &h[4..8] == b"moof" {
            first.get_or_insert((off + hdr, len - hdr));
            last = Some((off + hdr, len - hdr));
        }
        off += len;
    }
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(0.0);
    };
    let start: std::collections::HashMap<u32, u64> =
        moof_spans(&read(first.0, first.1, MAX_MOOF)?, &tracks)
            .into_iter()
            .map(|(id, base, _)| (id, base))
            .collect();
    let mut best = 0.0f64;
    for (id, base, sum) in moof_spans(&read(last.0, last.1, MAX_MOOF)?, &tracks) {
        let Some(t) = tracks.get(&id).filter(|t| t.timescale > 0) else {
            continue;
        };
        let span = (base + sum).saturating_sub(start.get(&id).copied().unwrap_or(0));
        best = best.max(span as f64 / f64::from(t.timescale));
    }
    Ok(best)
}

/// Scans sibling boxes in [start, end) and returns the payload offset and
/// payload size of the first box of type `typ` (32- and 64-bit sizes).
pub fn find_box(f: &File, start: i64, end: i64, typ: &[u8; 4]) -> Result<(i64, i64), String> {
    let mut h = [0u8; 16];
    let mut off = start;
    while off.checked_add(8).is_some_and(|e| e <= end) {
        if off < 0 {
            return Err("negative offset".into());
        }
        f.read_exact_at(&mut h[..8], off as u64)
            .map_err(|e| e.to_string())?;
        let mut size = i64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let mut hdr = 8i64;
        match size {
            1 => {
                f.read_exact_at(&mut h[8..16], off as u64 + 8)
                    .map_err(|e| e.to_string())?;
                size = u64::from_be_bytes(h[8..16].try_into().unwrap_or_default()) as i64;
                hdr = 16;
            }
            0 => size = end - off,
            _ => {}
        }
        if size < hdr {
            return Err("bad box size".into());
        }
        if &h[4..8] == typ {
            return Ok((off + hdr, size - hdr));
        }
        off = off.checked_add(size).ok_or("bad box size")?;
    }
    Err(format!("box {} not found", String::from_utf8_lossy(typ)))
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
