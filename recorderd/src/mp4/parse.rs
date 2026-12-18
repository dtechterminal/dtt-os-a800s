//! Box reader: the structure checks of the recovery pass, durations, and the tests.

use std::io::{self, Read, Seek, SeekFrom};

use crate::h265;

/// A box header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxHeader {
    /// Four-character type.
    pub typ: [u8; 4],
    /// Total size including the header.
    pub size: u64,
    /// Header length (8, or 16 with a 64-bit size).
    pub header: u64,
}

/// Parses a box header at the start of `b`. `None` if `b` is too short or the size is invalid
/// (smaller than the header; size 0, "to end of file", is never written here and is refused).
pub fn header(b: &[u8]) -> Option<BoxHeader> {
    let size32 = u32::from_be_bytes(b.get(0..4)?.try_into().ok()?);
    let typ: [u8; 4] = b.get(4..8)?.try_into().ok()?;
    let (size, header) = match size32 {
        0 => return None,
        1 => (u64::from_be_bytes(b.get(8..16)?.try_into().ok()?), 16),
        n => (u64::from(n), 8),
    };
    (size >= header).then_some(BoxHeader { typ, size, header })
}

/// Iterates over the boxes contained in `b` (a box payload). Stops at the first malformed one.
pub fn children(b: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let h = header(b.get(pos..)?)?;
        let end = pos.checked_add(usize::try_from(h.size).ok()?)?;
        let body = b.get(pos + h.header as usize..end)?;
        pos = end;
        Some((h.typ, body))
    })
}

fn child<'a>(b: &'a [u8], typ: &[u8; 4]) -> Option<&'a [u8]> {
    children(b).find(|(t, _)| t == typ).map(|(_, body)| body)
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// One track of an init segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    /// Track id.
    pub id: u32,
    /// Media timescale.
    pub timescale: u32,
    /// Handler (`vide`, `soun`).
    pub handler: [u8; 4],
    /// Sample entry type (`hvc1`, `hev1`, `mp4a`, `sowt`, …).
    pub entry: [u8; 4],
}

/// Tracks of a `moov` payload.
pub fn parse_moov(moov: &[u8]) -> Option<Vec<TrackInfo>> {
    let mut out = Vec::new();
    for (t, trak) in children(moov) {
        if &t != b"trak" {
            continue;
        }
        let tkhd = child(trak, b"tkhd")?;
        let id = if tkhd.first()? == &1 {
            be32(tkhd, 20)?
        } else {
            be32(tkhd, 12)?
        };
        let mdia = child(trak, b"mdia")?;
        let mdhd = child(mdia, b"mdhd")?;
        let timescale = if mdhd.first()? == &1 {
            be32(mdhd, 20)?
        } else {
            be32(mdhd, 12)?
        };
        let handler: [u8; 4] = child(mdia, b"hdlr")?.get(8..12)?.try_into().ok()?;
        let stsd = child(child(child(mdia, b"minf")?, b"stbl")?, b"stsd")?;
        let entry: [u8; 4] = stsd.get(12..16)?.try_into().ok()?;
        if timescale == 0 {
            return None;
        }
        out.push(TrackInfo {
            id,
            timescale,
            handler,
            entry,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// One sample described by a `trun`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleInfo {
    /// Duration.
    pub duration: u32,
    /// Size.
    pub size: u32,
    /// Flags.
    pub flags: u32,
}

/// One `traf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrafInfo {
    /// Track id.
    pub track_id: u32,
    /// `tfdt` decode time.
    pub base_decode_time: u64,
    /// Offset of the first sample from the start of the `moof`.
    pub data_offset: u64,
    /// Samples.
    pub samples: Vec<SampleInfo>,
}

impl TrafInfo {
    /// Sum of sample durations.
    pub fn duration(&self) -> u64 {
        self.samples.iter().map(|s| u64::from(s.duration)).sum()
    }

    /// Sum of sample sizes.
    pub fn data_len(&self) -> u64 {
        self.samples.iter().map(|s| u64::from(s.size)).sum()
    }
}

/// A parsed `moof` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoofInfo {
    /// `mfhd` sequence number.
    pub seq: u32,
    /// Track fragments.
    pub trafs: Vec<TrafInfo>,
}

/// Parses a `moof` payload. Only the layouts recorderd writes and common ones are accepted:
/// `default-base-is-moof` (or no base offset), `tfdt` present, `trun` with a data offset.
pub fn parse_moof(moof: &[u8]) -> Option<MoofInfo> {
    let seq = be32(child(moof, b"mfhd")?, 4)?;
    let mut trafs = Vec::new();
    for (t, traf) in children(moof) {
        if &t != b"traf" {
            continue;
        }
        let tfhd = child(traf, b"tfhd")?;
        let flags = be32(tfhd, 0)? & 0x00ff_ffff;
        let track_id = be32(tfhd, 4)?;
        if flags & 0x01 != 0 {
            return None; // explicit base data offset: not ours
        }
        let mut at = 8;
        if flags & 0x02 != 0 {
            at += 4;
        }
        let mut def_dur = 0;
        let mut def_size = 0;
        let mut def_flags = 0;
        if flags & 0x08 != 0 {
            def_dur = be32(tfhd, at)?;
            at += 4;
        }
        if flags & 0x10 != 0 {
            def_size = be32(tfhd, at)?;
            at += 4;
        }
        if flags & 0x20 != 0 {
            def_flags = be32(tfhd, at)?;
        }
        let tfdt = child(traf, b"tfdt")?;
        let base_decode_time = if tfdt.first()? == &1 {
            be64(tfdt, 4)?
        } else {
            u64::from(be32(tfdt, 4)?)
        };
        let trun = child(traf, b"trun")?;
        let tflags = be32(trun, 0)? & 0x00ff_ffff;
        let count = be32(trun, 4)?;
        if tflags & 0x01 == 0 {
            return None;
        }
        let data_offset = u64::from(be32(trun, 8)?);
        let mut at = 12;
        let mut first_flags = None;
        if tflags & 0x04 != 0 {
            first_flags = Some(be32(trun, at)?);
            at += 4;
        }
        let per = [0x100, 0x200, 0x400, 0x800]
            .iter()
            .filter(|f| tflags & **f != 0)
            .count();
        // Refuse counts that cannot fit (guards the allocation below).
        if (count as usize).checked_mul(per * 4)? > trun.len() && per > 0 {
            return None;
        }
        let mut samples = Vec::with_capacity(if per > 0 { count as usize } else { 0 });
        let mut i = 0;
        while i < count {
            let mut s = SampleInfo {
                duration: def_dur,
                size: def_size,
                flags: if i == 0 {
                    first_flags.unwrap_or(def_flags)
                } else {
                    def_flags
                },
            };
            if tflags & 0x100 != 0 {
                s.duration = be32(trun, at)?;
                at += 4;
            }
            if tflags & 0x200 != 0 {
                s.size = be32(trun, at)?;
                at += 4;
            }
            if tflags & 0x400 != 0 {
                s.flags = be32(trun, at)?;
                at += 4;
            }
            if tflags & 0x800 != 0 {
                at += 4;
            }
            if per == 0 {
                // Uniform run (PCM): keep it as one aggregate entry.
                samples.push(SampleInfo {
                    duration: s.duration.checked_mul(count)?,
                    size: s.size.checked_mul(count)?,
                    flags: s.flags,
                });
                break;
            }
            samples.push(s);
            i += 1;
        }
        trafs.push(TrafInfo {
            track_id,
            base_decode_time,
            data_offset,
            samples,
        });
    }
    Some(MoofInfo { seq, trafs })
}

/// One complete fragment in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentSpan {
    /// Offset of the `moof`.
    pub offset: u64,
    /// Length of `moof` + `mdat`.
    pub len: u64,
    /// Parsed `moof`.
    pub moof: MoofInfo,
}

/// The playable structure of a (possibly truncated) fMP4 file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// File length.
    pub file_len: u64,
    /// Length of `ftyp` + `moov`, or 0 when the init segment is incomplete.
    pub init_len: u64,
    /// Tracks.
    pub tracks: Vec<TrackInfo>,
    /// Complete, checked fragments in file order.
    pub fragments: Vec<FragmentSpan>,
    /// End of the last good fragment (or of the init segment): the length to keep.
    pub valid_len: u64,
    /// Why scanning stopped before the end, if it did.
    pub problem: Option<String>,
}

impl Layout {
    /// Duration of the longest track, in seconds.
    pub fn duration_s(&self) -> f64 {
        self.tracks
            .iter()
            .map(|t| {
                let d: u64 = self
                    .fragments
                    .iter()
                    .flat_map(|f| &f.moof.trafs)
                    .filter(|tr| tr.track_id == t.id)
                    .map(TrafInfo::duration)
                    .sum();
                d as f64 / f64::from(t.timescale)
            })
            .fold(0.0, f64::max)
    }

    /// True when the whole file is init + complete fragments.
    pub fn is_clean(&self) -> bool {
        self.init_len > 0 && self.valid_len == self.file_len
    }
}

fn read_at<R: Read + Seek>(r: &mut R, off: u64, len: usize) -> io::Result<Vec<u8>> {
    r.seek(SeekFrom::Start(off))?;
    let mut b = vec![0u8; len];
    let mut got = 0;
    while got < len {
        let n = r.read(&mut b[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    b.truncate(got);
    Ok(b)
}

/// Upper bound for one box read into memory (a fragment of the 4K stream is a few MB).
const MAX_BOX: u64 = 256 << 20;

/// Scans a file: init segment, then `moof`+`mdat` pairs, checking each fragment fully (sizes,
/// data offsets inside the `mdat`, increasing sequence numbers and, for H.265 tracks, every
/// sample's NAL-length chain and NAL headers). Stops at the first problem.
pub fn scan<R: Read + Seek>(r: &mut R) -> io::Result<Layout> {
    let file_len = r.seek(SeekFrom::End(0))?;
    let mut l = Layout {
        file_len,
        init_len: 0,
        tracks: Vec::new(),
        fragments: Vec::new(),
        valid_len: 0,
        problem: None,
    };
    let stop = |mut l: Layout, why: &str| {
        l.problem = Some(why.to_owned());
        Ok(l)
    };
    // Init segment: ftyp then moov.
    let mut pos = 0u64;
    for want in [b"ftyp", b"moov"] {
        let h = match header(&read_at(r, pos, 16)?) {
            Some(h) if &h.typ == want => h,
            _ => return stop(l, "incomplete init segment"),
        };
        if pos + h.size > file_len || h.size > MAX_BOX {
            return stop(l, "incomplete init segment");
        }
        if &h.typ == b"moov" {
            let body = read_at(r, pos + h.header, (h.size - h.header) as usize)?;
            match parse_moov(&body) {
                Some(t) => l.tracks = t,
                None => return stop(l, "unreadable moov"),
            }
        }
        pos += h.size;
    }
    l.init_len = pos;
    l.valid_len = pos;
    let mut last_seq = 0u32;
    while pos < file_len {
        let Some(mh) = header(&read_at(r, pos, 16)?) else {
            return stop(l, "bad box header");
        };
        if &mh.typ != b"moof" {
            return stop(l, "expected moof");
        }
        if pos + mh.size > file_len || mh.size > MAX_BOX {
            return stop(l, "truncated moof");
        }
        let moof_body = read_at(r, pos + mh.header, (mh.size - mh.header) as usize)?;
        let Some(moof) = parse_moof(&moof_body) else {
            return stop(l, "unreadable moof");
        };
        if moof.seq <= last_seq {
            return stop(l, "sequence number does not increase");
        }
        let dpos = pos + mh.size;
        let Some(dh) = header(&read_at(r, dpos, 16)?) else {
            return stop(l, "missing mdat");
        };
        if &dh.typ != b"mdat" {
            return stop(l, "expected mdat");
        }
        if dpos + dh.size > file_len || dh.size > MAX_BOX {
            return stop(l, "truncated mdat");
        }
        let mdat = read_at(r, dpos + dh.header, (dh.size - dh.header) as usize)?;
        let payload_start = mh.size + dh.header; // relative to the moof
        for t in &moof.trafs {
            let Some(track) = l.tracks.iter().find(|x| x.id == t.track_id) else {
                return stop(l, "unknown track");
            };
            let Some(start) = t.data_offset.checked_sub(payload_start) else {
                return stop(l, "data offset outside mdat");
            };
            let end = start + t.data_len();
            if end > mdat.len() as u64 {
                return stop(l, "samples outside mdat");
            }
            if &track.handler == b"vide" && matches!(&track.entry, b"hvc1" | b"hev1") {
                let mut off = start as usize;
                for s in &t.samples {
                    let e = off + s.size as usize;
                    if !h265::valid_sample(&mdat[off..e]) {
                        return stop(l, "invalid video sample");
                    }
                    off = e;
                }
            }
        }
        last_seq = moof.seq;
        let len = mh.size + dh.size;
        l.fragments.push(FragmentSpan {
            offset: pos,
            len,
            moof,
        });
        pos += len;
        l.valid_len = pos;
    }
    Ok(l)
}

/// [`scan`] over bytes in memory.
pub fn scan_bytes(b: &[u8]) -> Layout {
    scan(&mut io::Cursor::new(b)).expect("reading from memory cannot fail")
}
