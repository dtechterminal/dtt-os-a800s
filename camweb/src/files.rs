//! Recordings on the SD card: the folder summary, media kinds, and the MP4 reader (length and
//! fragment index).
//! Names and paths are parsed by `dtt_core::media` (see `v1::files`).

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;

use dtt_core::media::{ClipFragment, ClipIndex};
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
/// Most boxes in a row looked at for one: a damaged file can be made of millions of tiny ones.
const MAX_BOXES: usize = 4 * MAX_FRAGMENTS;
/// Most fragments in an index (over an hour of recorderd's half-second ones).
const MAX_FRAGMENTS: usize = 8192;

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
pub fn clip_length(f: &File, go: impl FnMut() -> bool) -> io::Result<f64> {
    length_of(&mut window(f, f.metadata()?.len(), go))
}

/// Where the fragments of the first `size` bytes of an open recorderd clip are, by its video
/// track. As [`clip_length`] it reads only the head of each fragment, one read for each, asks
/// `go` before every read and says by the kind of its error whether the file is to blame: it
/// is not fragmented, or damaged.
pub fn clip_index(f: &File, size: u64, go: impl FnMut() -> bool) -> io::Result<ClipIndex> {
    index_of(&mut window(f, size, go))
}

/// True when an error of [`clip_length`] or [`clip_index`] is about what the file holds.
pub fn is_bad_file(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
    )
}

fn window(
    f: &File,
    size: u64,
    mut go: impl FnMut() -> bool,
) -> Window<impl FnMut(u64, &mut [u8]) -> io::Result<()>> {
    Window::new(size, move |off, buf: &mut [u8]| {
        if !go() {
            return Err(io::Error::other("stopped"));
        }
        f.read_exact_at(buf, off)
    })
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
        for _ in 0..MAX_BOXES {
            if off.checked_add(8).is_none_or(|e| e > end) {
                break;
            }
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

/// A track of a fragmented MP4: its timescale and the `trex` defaults of its samples.
#[derive(Clone, Copy, Default)]
struct FragTrack {
    timescale: u32,
    default_duration: u32,
    default_flags: u32,
}

/// Track id → timescale (`mdhd`) and sample defaults (`mvex`/`trex`).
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
                    ..FragTrack::default()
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
                tr.default_flags = be32(trex, 20).unwrap_or(0);
            }
        }
    }
    tracks
}

/// Id of the track an index is about: the first video track, else the first track.
fn index_track(moov: &[u8], tracks: &HashMap<u32, FragTrack>) -> Option<u32> {
    let mut first = None;
    for (t, trak) in children(moov) {
        let id = (&t == b"trak")
            .then(|| child(trak, b"tkhd"))
            .flatten()
            .and_then(|h| be32(h, if h.first()? == &1 { 20 } else { 12 }))
            .filter(|id| tracks.contains_key(id));
        let Some(id) = id else { continue };
        let handler = child(trak, b"mdia").and_then(|m| child(m, b"hdlr"));
        if handler.and_then(|h| h.get(8..12)) == Some(b"vide") {
            return Some(id);
        }
        first.get_or_insert(id);
    }
    first
}

/// `sample_is_non_sync_sample` in a sample's flags.
const NON_SYNC: u32 = 0x0001_0000;

/// One track's part of a `moof`.
struct Span {
    id: u32,
    /// `tfdt`.
    start: Option<u64>,
    /// Sum of its sample durations.
    duration: u64,
    /// From its start to its first key frame.
    key: Option<u64>,
}

/// The tracks in one `moof`.
fn moof_spans(moof: &[u8], tracks: &HashMap<u32, FragTrack>) -> Vec<Span> {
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
        // default duration (4), size (4) and flags (4).
        let mut at = 8;
        if flags & 0x01 != 0 {
            at += 8;
        }
        if flags & 0x02 != 0 {
            at += 4;
        }
        let track = tracks.get(&id).copied().unwrap_or_default();
        let mut default = track.default_duration;
        if flags & 0x08 != 0 {
            default = be32(tfhd, at).unwrap_or(default);
            at += 4;
        }
        if flags & 0x10 != 0 {
            at += 4;
        }
        let default_flags = (flags & 0x20 != 0)
            .then(|| be32(tfhd, at))
            .flatten()
            .unwrap_or(track.default_flags);
        let start = child(traf, b"tfdt").and_then(|d| match d.first()? {
            1 => be64(d, 4),
            _ => be32(d, 4).map(u64::from),
        });
        // Saturating: a damaged clip can say anything.
        let mut sum = 0u64;
        let mut key = None;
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
            let mut first_flags = default_flags;
            if flags & 0x004 != 0 {
                first_flags = be32(trun, at).unwrap_or(first_flags);
                at += 4;
            }
            let fields = |of: &[u32]| 4 * of.iter().filter(|f| flags & *f != 0).count();
            if flags & (0x100 | 0x400) == 0 {
                // Nothing here bounds the count, so it is not walked.
                if key.is_none() && count > 0 && first_flags & NON_SYNC == 0 {
                    key = Some(sum);
                } else if key.is_none() && count > 1 && default_flags & NON_SYNC == 0 {
                    key = Some(sum.saturating_add(default.into()));
                }
                sum = sum.saturating_add(u64::from(count) * u64::from(default));
                continue;
            }
            // A sample's flags come after its own duration and size.
            let (per, skip) = (
                fields(&[0x100, 0x200, 0x400, 0x800]),
                fields(&[0x100, 0x200]),
            );
            for i in 0..count as usize {
                let sample = at + i * per;
                let sample_flags = match flags & 0x400 {
                    0 if i == 0 => Some(first_flags),
                    0 => Some(default_flags),
                    _ => be32(trun, sample + skip),
                };
                let duration = match flags & 0x100 {
                    0 => Some(default),
                    _ => be32(trun, sample),
                };
                let (Some(f), Some(d)) = (sample_flags, duration) else {
                    break;
                };
                if key.is_none() && f & NON_SYNC == 0 {
                    key = Some(sum);
                }
                sum = sum.saturating_add(d.into());
            }
        }
        out.push(Span {
            id,
            start,
            duration: sum,
            key,
        });
    }
    out
}

fn index_of<R: FnMut(u64, &mut [u8]) -> io::Result<()>>(
    w: &mut Window<R>,
) -> io::Result<ClipIndex> {
    let (moov, msize) = w.find(0, w.size, b"moov")?;
    let mut off = moov.checked_add(msize).ok_or_else(|| bad("bad box size"))?;
    let (tracks, track_id) = {
        let moov = w.payload((moov, msize), MAX_MOOV)?;
        let tracks = frag_tracks(moov);
        let id = index_track(moov, &tracks).ok_or_else(|| bad("no track"))?;
        (tracks, id)
    };
    let timescale = tracks.get(&track_id).map_or(0, |t| t.timescale);
    if timescale == 0 {
        return Err(bad("zero timescale"));
    }
    let size = w.size;
    let mut fragments: Vec<ClipFragment> = Vec::new();
    // The fragment being read, and whether all of its `mdat` is in the file.
    let mut open: Option<(ClipFragment, bool)> = None;
    let mut boxes = 0;
    while off.checked_add(8).is_some_and(|e| e <= size) {
        let (typ, hdr, len) = match w.header(off, size) {
            Ok(h) => h,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        };
        if len < hdr || len > size - off {
            break; // cut off: the fragments before it still count
        }
        boxes += 1;
        if boxes > MAX_BOXES || fragments.len() >= MAX_FRAGMENTS {
            return Err(bad("too many boxes"));
        }
        match &typ {
            b"moof" => {
                match open.take() {
                    Some((_, false)) => break, // a `moof` that lost its `mdat`
                    Some((mut f, true)) => {
                        f.size = off - f.offset;
                        fragments.push(f);
                    }
                    None => {}
                }
                let span = moof_spans(w.payload((off + hdr, len - hdr), MAX_MOOF)?, &tracks)
                    .into_iter()
                    .find(|s| s.id == track_id);
                // Without the video track it starts and ends where the one before it ended.
                let before = fragments
                    .last()
                    .map_or(0, |f| f.start.saturating_add(f.duration));
                open = Some((
                    ClipFragment {
                        offset: off,
                        size: len,
                        start: span.as_ref().and_then(|s| s.start).unwrap_or(before),
                        duration: span.as_ref().map_or(0, |s| s.duration),
                        key: span.and_then(|s| s.key),
                    },
                    false,
                ));
            }
            b"mdat" => {
                if let Some((f, whole)) = &mut open {
                    f.size = off + len - f.offset;
                    *whole = true;
                }
            }
            _ => {}
        }
        off += len;
    }
    if let Some((f, true)) = open {
        fragments.push(f);
    }
    let init_size = fragments
        .first()
        .ok_or_else(|| bad("not fragmented"))?
        .offset;
    Ok(ClipIndex {
        size,
        etag: None,
        init_size,
        track_id,
        timescale,
        fragments,
    })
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
        .map(|s| (s.id, s.start.unwrap_or(0)))
        .collect();
    let mut best = 0.0f64;
    for s in ends {
        let Some(t) = tracks.get(&s.id).filter(|t| t.timescale > 0) else {
            continue;
        };
        let end = s.start.unwrap_or(0).saturating_add(s.duration);
        let span = end.saturating_sub(start.get(&s.id).copied().unwrap_or(0));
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
    /// The low-resolution copies.
    pub low_bytes: u64,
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
                low_bytes: 0,
            };
            if let Ok(entries) = std::fs::read_dir(sd.join(c).join(format!(".s_{dir}"))) {
                fs.low_bytes = entries
                    .filter_map(Result::ok)
                    .filter_map(|e| e.metadata().ok())
                    .filter(|m| m.is_file())
                    .map(|m| m.len())
                    .sum();
            }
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
    use recorderd::h265::{ParamSets, SpsInfo};
    use recorderd::hal::{AudioCodec, AudioConfig};
    use recorderd::mp4::write::{Run, Sample, TrackRun, TrackSpec, fragment, init_segment};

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

    /// A 4K clip as recorderd writes it, its sound first: 15 pictures a fragment, a key frame in
    /// every other one, starting at `t0`.
    fn video(fragments: u32, t0: u64) -> Vec<u8> {
        video_with(fragments, t0, |i, n| n == 0 && i % 2 == 0)
    }

    /// As [`video`], picture `n` of fragment `i` being a key frame where `sync(i, n)` says so.
    fn video_with(fragments: u32, t0: u64, sync: impl Fn(u32, u32) -> bool) -> Vec<u8> {
        let mut b = init_segment(&[
            TrackSpec::Audio(AudioConfig {
                codec: AudioCodec::PcmS16le,
                sample_rate: 8000,
                channels: 1,
            }),
            TrackSpec::Video {
                ps: ParamSets {
                    vps: vec![0x40, 1],
                    sps: vec![0x42, 1],
                    pps: vec![0x44, 1],
                },
                sps: SpsInfo {
                    width: 3840,
                    height: 2160,
                    ptl: [0; 12],
                    chroma_format: 1,
                    bit_depth_luma: 8,
                    bit_depth_chroma: 8,
                    codec: String::new(),
                },
                entry: Default::default(),
            },
        ]);
        for i in 0..fragments {
            let samples = (0..15)
                .map(|n| Sample {
                    duration: 3000,
                    size: 400,
                    sync: sync(i, n),
                })
                .collect();
            b.extend_from_slice(&fragment(
                i + 1,
                &[
                    TrackRun {
                        track_id: 1,
                        base_decode_time: u64::from(i) * 4000,
                        run: Run::Uniform {
                            count: 4000,
                            size: 2,
                        },
                        data: vec![0; 8000],
                    },
                    TrackRun {
                        track_id: 2,
                        base_decode_time: t0 + u64::from(i) * 45_000,
                        run: Run::Samples(samples),
                        data: vec![0; 6000],
                    },
                ],
            ));
        }
        b
    }

    /// The index of `b`, and how many reads it took.
    fn index(b: &[u8]) -> (io::Result<ClipIndex>, usize) {
        let mut reads = 0;
        let ix = index_of(&mut Window::new(b.len() as u64, |off, buf: &mut [u8]| {
            reads += 1;
            let off = off as usize;
            buf.copy_from_slice(&b[off..off + buf.len()]);
            Ok(())
        }));
        (ix, reads)
    }

    #[test]
    fn an_index_is_about_the_video_and_costs_a_read_a_fragment() {
        // Decode times past 32 bits.
        let t0 = 1 << 33;
        let b = video(120, t0);
        let (ix, reads) = index(&b);
        let ix = ix.unwrap();
        assert!(reads <= 121, "{reads} reads");
        assert_eq!((ix.track_id, ix.timescale), (2, 90_000));
        assert_eq!((ix.size, ix.fragments.len()), (b.len() as u64, 120));
        let mut at = ix.init_size;
        for (i, f) in ix.fragments.iter().enumerate() {
            assert_eq!(f.offset, at);
            assert_eq!(&b[at as usize + 4..at as usize + 8], b"moof");
            assert_eq!((f.start, f.duration), (t0 + i as u64 * 45_000, 45_000));
            assert_eq!(f.key, (i % 2 == 0).then_some(0));
            at += f.size;
        }
        assert_eq!(at, ix.size);
    }

    /// recorderd cuts by time: one picture more in a fragment, and from there on no fragment
    /// begins with a key frame (owner's camera, 22 Dec 2026).
    #[test]
    fn an_index_finds_a_key_frame_anywhere_in_a_fragment() {
        let b = video_with(6, 0, |i, n| (i * 15 + n) % 30 == if i < 2 { 0 } else { 29 });
        let keys: Vec<_> = index(&b)
            .0
            .unwrap()
            .fragments
            .iter()
            .map(|f| f.key)
            .collect();
        assert_eq!(
            keys,
            [Some(0), None, None, Some(42_000), None, Some(42_000)]
        );
    }

    #[test]
    fn an_index_leaves_a_cut_tail_out() {
        let b = video(4, 0);
        let whole = index(&b).0.unwrap().fragments;
        for len in 0..b.len() {
            let n = whole
                .iter()
                .filter(|f| f.offset + f.size <= len as u64)
                .count();
            match index(&b[..len]).0 {
                Ok(ix) => assert_eq!(ix.fragments, whole[..n], "{len}"),
                Err(e) => {
                    assert_eq!(n, 0, "{len}: {e}");
                    assert!(is_bad_file(&e), "{len}: {e}");
                }
            }
        }
        // More data after the last fragment belongs to none, before the next `moof` to the one
        // it follows.
        let free = [&12u32.to_be_bytes()[..], b"free", &[0; 4]].concat();
        let third = whole[2].offset as usize;
        let c = [&b[..third], &free, &b[third..], &free].concat();
        let ix = index(&c).0.unwrap();
        assert_eq!(ix.fragments[1].size, whole[1].size + 12);
        assert_eq!(ix.fragments[2].offset, whole[2].offset + 12);
        assert_eq!(ix.fragments[3].size, whole[3].size);
    }

    #[test]
    fn a_damaged_clip_ends_an_index_and_a_length() {
        let b = video(6, 0);
        let heads: Vec<usize> = index(&b)
            .0
            .unwrap()
            .fragments
            .iter()
            .map(|f| f.offset as usize)
            .chain([0])
            .collect();
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..20_000 {
            let mut c = b.clone();
            for _ in 0..3 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let at = heads[x as usize % heads.len()] + (x >> 8) as usize % 700;
                c[at] = [0, 1, 0xff, (x >> 40) as u8][(x >> 32) as usize % 4];
            }
            let (ix, reads) = index(&c);
            assert!(reads < 100, "{reads} reads");
            if let Ok(ix) = ix {
                assert!(ix.fragments.iter().all(|f| f.offset + f.size <= ix.size));
            }
            let _ = length_of(&mut Window::new(c.len() as u64, |off, buf: &mut [u8]| {
                let off = off as usize;
                buf.copy_from_slice(&c[off..off + buf.len()]);
                Ok(())
            }));
        }
        // Tiny boxes without end, before and after `moov`.
        let tiny = [&8u32.to_be_bytes()[..], b"free"]
            .concat()
            .repeat(2 * MAX_BOXES);
        for c in [tiny.clone(), [&b[..], &tiny].concat()] {
            let (ix, reads) = index(&c);
            assert!(is_bad_file(&ix.unwrap_err()));
            assert!(reads < 1000, "{reads} reads");
        }
    }

    #[test]
    fn a_clip_without_fragments_has_no_index() {
        // Only the init segment so far, and a file of the stock recorder's kind.
        for b in [video(0, 0), crate::lengths::tests::mp4(60)] {
            assert!(is_bad_file(&index(&b).0.unwrap_err()));
        }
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
