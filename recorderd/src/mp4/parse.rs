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

/// Reads `len` bytes at `off`, fewer at the end of the file. A read that fails is tried once
/// more: what is cut off or given up for it does not come back.
fn read_at<R: Read + Seek>(r: &mut R, off: u64, len: usize) -> io::Result<Vec<u8>> {
    r.seek(SeekFrom::Start(off))?;
    let mut b = vec![0u8; len];
    let mut got = 0;
    while got < len {
        let n = r.read(&mut b[got..]).or_else(|_| r.read(&mut b[got..]))?;
        if n == 0 {
            break;
        }
        got += n;
    }
    b.truncate(got);
    Ok(b)
}

/// Upper bound for an `mdat`. A fragment ends at the first picture past a second: about 10 MB
/// at 80 Mbit/s. More is not a clip of recorderd's, and it is read into memory whole.
const MAX_MDAT: u64 = 32 << 20;

/// Upper bound for the boxes that describe the media (`ftyp`, `moov`, `moof`), read whole too.
const MAX_HEAD: u64 = 1 << 20;

/// How many fragments at the end of a file a power cut can have left unsynced, with room: a
/// file is synced every fourth fragment at the latest, and a fragment is a second or more.
pub const TAIL: usize = 8;

/// Scans a file: init segment, then `moof`+`mdat` pairs, checking each fragment fully (sizes,
/// data offsets inside the `mdat`, increasing sequence numbers and, for H.265 tracks, every
/// sample's NAL-length chain and NAL headers). Stops at the first problem.
///
/// A read error in the last [`TAIL`] fragments is such a problem: a cut leaves a file longer
/// than its clusters. One earlier in the file is returned as an error: everything after it was
/// synced long ago, and cutting there would cost good video.
pub fn scan<R: Read + Seek>(r: &mut R) -> io::Result<Layout> {
    scan_last(r, usize::MAX)
}

/// [`scan`] that reads the media of the last [`TAIL`] fragments only; of the others the box
/// headers and the `moof`. A cut cannot have damaged those, and they are nearly all the bytes.
pub fn scan_tail<R: Read + Seek>(r: &mut R) -> io::Result<Layout> {
    scan_last(r, TAIL)
}

fn scan_last<R: Read + Seek>(r: &mut R, last: usize) -> io::Result<Layout> {
    let mut l = Layout {
        file_len: r.seek(SeekFrom::End(0))?,
        init_len: 0,
        tracks: Vec::new(),
        fragments: Vec::new(),
        valid_len: 0,
        problem: None,
    };
    // Where each fragment's media is: offset and length of the `mdat` payload.
    let mut media = Vec::new();
    match walk(r, &mut l, &mut media) {
        Ok(why) => l.problem = why.map(str::to_owned),
        Err(e) => {
            // How many fragments are behind the error cannot be read: judged by their size.
            let longest = l.fragments.iter().map(|f| f.len).max().unwrap_or(0);
            if l.file_len - l.valid_len > longest * TAIL as u64 {
                return Err(e);
            }
            l.problem = Some(e.to_string());
        }
    }
    let n = l.fragments.len();
    for i in n.saturating_sub(last)..n {
        let why = match media_problem(r, &l.tracks, &l.fragments[i], media[i]) {
            Ok(None) => continue,
            Ok(Some(why)) => why.to_owned(),
            Err(e) if i + TAIL >= n => e.to_string(),
            Err(e) => return Err(e),
        };
        l.valid_len = l.fragments[i].offset;
        l.fragments.truncate(i);
        l.problem = Some(why);
        break;
    }
    Ok(l)
}

/// The boxes of a file, without the media: fills in `l` and `media` as far as they are good
/// and returns why it stopped before the end of the file.
fn walk<R: Read + Seek>(
    r: &mut R,
    l: &mut Layout,
    media: &mut Vec<(u64, u64)>,
) -> io::Result<Option<&'static str>> {
    let file_len = l.file_len;
    // Init segment: ftyp then moov.
    let mut pos = 0u64;
    for want in [b"ftyp", b"moov"] {
        let h = match header(&read_at(r, pos, 16)?) {
            Some(h) if &h.typ == want => h,
            _ => return Ok(Some("incomplete init segment")),
        };
        if h.size > MAX_HEAD || pos + h.size > file_len {
            return Ok(Some("incomplete init segment"));
        }
        if &h.typ == b"moov" {
            let body = read_at(r, pos + h.header, (h.size - h.header) as usize)?;
            match parse_moov(&body) {
                Some(t) => l.tracks = t,
                None => return Ok(Some("unreadable moov")),
            }
        }
        pos += h.size;
    }
    l.init_len = pos;
    l.valid_len = pos;
    let mut last_seq = 0u32;
    while pos < file_len {
        let Some(mh) = header(&read_at(r, pos, 16)?) else {
            return Ok(Some("bad box header"));
        };
        if &mh.typ != b"moof" {
            return Ok(Some("expected moof"));
        }
        if mh.size > MAX_HEAD || pos + mh.size > file_len {
            return Ok(Some("truncated moof"));
        }
        let moof_body = read_at(r, pos + mh.header, (mh.size - mh.header) as usize)?;
        let Some(moof) = parse_moof(&moof_body) else {
            return Ok(Some("unreadable moof"));
        };
        if moof.seq <= last_seq {
            return Ok(Some("sequence number does not increase"));
        }
        let dpos = pos + mh.size;
        let Some(dh) = header(&read_at(r, dpos, 16)?) else {
            return Ok(Some("missing mdat"));
        };
        if &dh.typ != b"mdat" {
            return Ok(Some("expected mdat"));
        }
        if dh.size > MAX_MDAT || dpos + dh.size > file_len {
            return Ok(Some("truncated mdat"));
        }
        let payload_start = mh.size + dh.header; // relative to the moof
        for t in &moof.trafs {
            if !l.tracks.iter().any(|x| x.id == t.track_id) {
                return Ok(Some("unknown track"));
            }
            let Some(start) = t.data_offset.checked_sub(payload_start) else {
                return Ok(Some("data offset outside mdat"));
            };
            if start + t.data_len() > dh.size - dh.header {
                return Ok(Some("samples outside mdat"));
            }
        }
        last_seq = moof.seq;
        let len = mh.size + dh.size;
        l.fragments.push(FragmentSpan {
            offset: pos,
            len,
            moof,
        });
        media.push((dpos + dh.header, dh.size - dh.header));
        pos += len;
        l.valid_len = pos;
    }
    Ok(None)
}

/// What is wrong with the media of one fragment, whose sizes [`walk`] has checked: `at` is
/// the offset and the length of its `mdat` payload.
fn media_problem<R: Read + Seek>(
    r: &mut R,
    tracks: &[TrackInfo],
    f: &FragmentSpan,
    at: (u64, u64),
) -> io::Result<Option<&'static str>> {
    let mdat = read_at(r, at.0, at.1 as usize)?;
    for t in &f.moof.trafs {
        let h265 = |x: &TrackInfo| {
            x.id == t.track_id && &x.handler == b"vide" && matches!(&x.entry, b"hvc1" | b"hev1")
        };
        if !tracks.iter().any(h265) {
            continue;
        }
        let mut off = (f.offset + t.data_offset - at.0) as usize;
        for s in &t.samples {
            let e = off + s.size as usize;
            if !mdat.get(off..e).is_some_and(h265::valid_sample) {
                return Ok(Some("invalid video sample"));
            }
            off = e;
        }
    }
    Ok(None)
}

/// [`scan`] over bytes in memory.
pub fn scan_bytes(b: &[u8]) -> Layout {
    scan(&mut io::Cursor::new(b)).expect("reading from memory cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = (body.len() as u32 + 8).to_be_bytes().to_vec();
        b.extend_from_slice(typ);
        b.extend_from_slice(body);
        b
    }

    /// A clip of `n` fragments of one video sample of `len` bytes each.
    fn clip(n: u32, len: usize) -> Vec<u8> {
        let full = |typ: &[u8; 4], body: &[u32]| {
            let b: Vec<u8> = body.iter().flat_map(|v| v.to_be_bytes()).collect();
            boxed(typ, &b)
        };
        let hvc1 = u32::from_be_bytes(*b"hvc1");
        let vide = u32::from_be_bytes(*b"vide");
        let stsd = full(b"stsd", &[0, 1, 16, hvc1]);
        let minf = boxed(b"minf", &boxed(b"stbl", &stsd));
        let mdia = [
            full(b"mdhd", &[0, 0, 0, 90_000]),
            full(b"hdlr", &[0, 0, vide]),
            minf,
        ];
        let trak = [full(b"tkhd", &[0, 0, 0, 1]), boxed(b"mdia", &mdia.concat())];
        let mut out = boxed(b"ftyp", b"iso5");
        out.extend(boxed(b"moov", &boxed(b"trak", &trak.concat())));
        // One NAL unit: its length, a two-byte header (an IDR slice), its payload.
        let mut sample = (len as u32 - 4).to_be_bytes().to_vec();
        sample.extend_from_slice(&[0x26, 0x01]);
        sample.resize(len, 0x5a);
        for seq in 1..=n {
            let traf = |data: u32| {
                let traf = [
                    full(b"tfhd", &[0x02_0000, 1]),
                    full(b"tfdt", &[0, seq * 90_000]),
                    full(b"trun", &[0x301, 1, data, 90_000, len as u32]),
                ];
                [full(b"mfhd", &[0, seq]), boxed(b"traf", &traf.concat())].concat()
            };
            let moof = traf(0).len() as u32 + 8;
            out.extend(boxed(b"moof", &traf(moof + 8)));
            out.extend(boxed(b"mdat", &sample));
        }
        out
    }

    /// A file that counts what is read of it, and whose card does not give `bad`.
    struct Card {
        file: io::Cursor<Vec<u8>>,
        bad: std::ops::Range<u64>,
        /// Reads of `bad` that fail before it reads fine.
        fails: u32,
        read: u64,
    }

    impl Card {
        fn new(file: Vec<u8>, bad: std::ops::Range<u64>) -> Self {
            Self {
                file: io::Cursor::new(file),
                bad,
                fails: u32::MAX,
                read: 0,
            }
        }
    }

    impl Read for Card {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let pos = self.file.position();
            let mut len = b.len();
            if self.fails > 0 && pos < self.bad.end && pos + len as u64 > self.bad.start {
                if pos >= self.bad.start {
                    self.fails -= 1;
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                len = (self.bad.start - pos) as usize;
            }
            let n = self.file.read(&mut b[..len])?;
            self.read += n as u64;
            Ok(n)
        }
    }

    impl Seek for Card {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.file.seek(to)
        }
    }

    /// The start-up scan of a clean clip finds the same layout as the full one and reads the
    /// media of the last fragments only.
    #[test]
    fn the_tail_scan_reads_about_a_seventh_of_a_clip() {
        let file = clip(60, 50_000);
        let full = scan_bytes(&file);
        assert!(full.is_clean() && full.fragments.len() == 60, "{full:?}");
        let mut card = Card::new(file.clone(), 0..0);
        assert_eq!(scan_tail(&mut card).unwrap(), full);
        let share = file.len() as f64 / card.read as f64;
        assert!((6.5..8.0).contains(&share), "one part in {share}");
        // A fragment that reached the card as zeros is still found there.
        let mut zeros = file.clone();
        let at = full.fragments[55].offset as usize + full.fragments[55].len as usize;
        zeros[at - 40_000..at].fill(0);
        zeros[at - 50_000..at - 40_000].fill(0);
        let l = scan_tail(&mut Card::new(zeros, 0..0)).unwrap();
        assert_eq!(l.valid_len, full.fragments[55].offset);
        assert_eq!(l.fragments.len(), 55);
    }

    /// A read error near the end is the end of the file's clusters: the clip is good up to
    /// the fragment before. One further up is an error, and nothing says to cut there.
    #[test]
    fn a_read_error_ends_the_clip_in_its_tail_only() {
        let file = clip(60, 50_000);
        let end = file.len() as u64;
        let f = scan_bytes(&file).fragments;
        for scan in [scan::<Card>, scan_tail::<Card>] {
            for i in [52, 55, 59] {
                // From the middle of the media on, and from the fragment's first byte on.
                for from in [f[i].offset + 30_000, f[i].offset] {
                    let l = scan(&mut Card::new(file.clone(), from..end)).unwrap();
                    assert_eq!(l.valid_len, f[i].offset, "fragment {i}, from {from}");
                    assert!(l.problem.is_some() && !l.is_clean());
                }
            }
            // The boxes of a fragment in the middle.
            let bad = f[20].offset..f[20].offset + 512;
            assert!(scan(&mut Card::new(file.clone(), bad)).is_err());
            // The init segment.
            assert!(scan(&mut Card::new(file.clone(), 0..512)).is_err());
        }
        // Its media: the full scan says so, the start-up scan does not read it.
        let bad = f[20].offset + 30_000..f[20].offset + 30_512;
        assert!(scan(&mut Card::new(file.clone(), bad.clone())).is_err());
        assert!(
            scan_tail(&mut Card::new(file.clone(), bad))
                .unwrap()
                .is_clean()
        );
        // An error that has passed at the second try costs nothing.
        let mut once = Card::new(file.clone(), f[57].offset..end);
        once.fails = 1;
        assert!(scan(&mut once).unwrap().is_clean());
    }

    /// Boxes no recorder of ours writes are refused by their header: nothing of that size is
    /// allocated or read.
    #[test]
    fn a_box_larger_than_any_fragment_is_refused_unread() {
        struct Huge(Card, u64);
        impl Read for Huge {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                assert!(b.len() <= MAX_HEAD as usize, "a read of {} bytes", b.len());
                self.0.read(b)
            }
        }
        impl Seek for Huge {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                match to {
                    SeekFrom::End(_) => Ok(self.1),
                    to => self.0.seek(to),
                }
            }
        }
        let file = clip(2, 5_000);
        let l = scan_bytes(&file);
        for (box_at, size) in [
            // The second fragment's `mdat`, then its `moof`, then the `moov`.
            (file.len() - 5_008, 250 << 20),
            (l.fragments[1].offset as usize, 2 << 20),
            (12, 2 << 20),
        ] {
            let mut b = file.clone();
            b[box_at..box_at + 4].copy_from_slice(&u32::to_be_bytes(size));
            let got = scan(&mut Huge(Card::new(b, 0..0), 300 << 20)).unwrap();
            assert!(got.fragments.len() < 2 && got.problem.is_some(), "{got:?}");
        }
    }
}
