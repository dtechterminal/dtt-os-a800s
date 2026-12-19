//! Box writer: init segments and fragments.

use crate::h265::{ParamSets, SpsInfo};
use crate::hal::{AudioCodec, AudioConfig};

use super::{FLAGS_NON_SYNC, FLAGS_SYNC, VIDEO_TIMESCALE};

/// Plain box.
pub fn bx(typ: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let n = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(n);
    out.extend_from_slice(&(n as u32).to_be_bytes());
    out.extend_from_slice(typ);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

/// Full box (version and flags).
pub fn fbx(typ: &[u8; 4], version: u8, flags: u32, parts: &[&[u8]]) -> Vec<u8> {
    let vf = ((u32::from(version) << 24) | (flags & 0x00ff_ffff)).to_be_bytes();
    let mut all: Vec<&[u8]> = Vec::with_capacity(parts.len() + 1);
    all.push(&vf);
    all.extend_from_slice(parts);
    bx(typ, &all)
}

fn be16(v: u16) -> [u8; 2] {
    v.to_be_bytes()
}
fn be32(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}
fn be64(v: u64) -> [u8; 8] {
    v.to_be_bytes()
}

fn matrix() -> Vec<u8> {
    [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000]
        .iter()
        .flat_map(|v| v.to_be_bytes())
        .collect()
}

/// Which H.265 sample entry to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HevcEntry {
    /// `hvc1`: parameter sets only in `hvcC`, stripped from samples. Plays on Android
    /// (MediaExtractor), Apple and browsers. The default.
    #[default]
    Hvc1,
    /// `hev1`: parameter sets also kept in-band in key-frame samples.
    Hev1,
}

/// One track of an init segment.
#[derive(Debug, Clone)]
pub enum TrackSpec {
    /// H.265 video.
    Video {
        /// Parameter sets.
        ps: ParamSets,
        /// Parsed SPS.
        sps: SpsInfo,
        /// Sample entry.
        entry: HevcEntry,
    },
    /// Audio.
    Audio(AudioConfig),
}

impl TrackSpec {
    /// Media timescale.
    pub fn timescale(&self) -> u32 {
        match self {
            Self::Video { .. } => VIDEO_TIMESCALE,
            Self::Audio(a) => a.sample_rate,
        }
    }
}

fn hvcc(ps: &ParamSets, sps: &SpsInfo) -> Vec<u8> {
    let mut b = vec![1u8];
    b.extend_from_slice(&sps.ptl);
    b.extend_from_slice(&[0xf0, 0x00]); // min_spatial_segmentation_idc = 0
    b.push(0xfc); // parallelismType = 0
    b.push(0xfc | (sps.chroma_format & 3));
    b.push(0xf8 | (sps.bit_depth_luma.wrapping_sub(8) & 7));
    b.push(0xf8 | (sps.bit_depth_chroma.wrapping_sub(8) & 7));
    b.extend_from_slice(&[0, 0]); // avgFrameRate unknown
    // constantFrameRate 0, numTemporalLayers 1, temporalIdNested 1, lengthSizeMinusOne 3
    b.push((1 << 3) | (1 << 2) | 3);
    b.push(3);
    for (t, n) in [(32u8, &ps.vps), (33, &ps.sps), (34, &ps.pps)] {
        b.push(0x80 | t); // array_completeness = 1
        b.extend_from_slice(&be16(1));
        b.extend_from_slice(&be16(n.len() as u16));
        b.extend_from_slice(n);
    }
    bx(b"hvcC", &[&b])
}

/// MPEG-4 descriptor with a one-byte length (every descriptor here is under 128 bytes).
fn desc(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut d = vec![tag, body.len() as u8];
    d.extend_from_slice(body);
    d
}

fn esds(asc: &[u8]) -> Vec<u8> {
    let mut dcd = vec![0x40, 0x15, 0, 0, 0]; // AAC, audio stream, bufferSizeDB 0
    dcd.extend_from_slice(&be32(0)); // maxBitrate
    dcd.extend_from_slice(&be32(0)); // avgBitrate
    dcd.extend_from_slice(&desc(0x05, asc));
    let mut es = vec![0, 0, 0]; // ES_ID 0, flags 0
    es.extend_from_slice(&desc(0x04, &dcd));
    es.extend_from_slice(&desc(0x06, &[0x02]));
    fbx(b"esds", 0, 0, &[&desc(0x03, &es)])
}

fn sample_entry(spec: &TrackSpec) -> Vec<u8> {
    match spec {
        TrackSpec::Video { ps, sps, entry } => {
            let typ = match entry {
                HevcEntry::Hvc1 => b"hvc1",
                HevcEntry::Hev1 => b"hev1",
            };
            bx(
                typ,
                &[
                    &[0u8; 6],
                    &be16(1), // data_reference_index
                    &[0u8; 16],
                    &be16(sps.width as u16),
                    &be16(sps.height as u16),
                    &be32(0x0048_0000),
                    &be32(0x0048_0000),
                    &be32(0),
                    &be16(1), // frame_count
                    &[0u8; 32],
                    &be16(0x0018),
                    &be16(0xffff),
                    &hvcc(ps, sps),
                ],
            )
        }
        TrackSpec::Audio(a) => {
            let head = |typ: &[u8; 4], tail: &[u8]| {
                bx(
                    typ,
                    &[
                        &[0u8; 6],
                        &be16(1),
                        &[0u8; 8],
                        &be16(a.channels),
                        &be16(16),
                        &be16(0),
                        &be16(0),
                        &be32(a.sample_rate << 16),
                        tail,
                    ],
                )
            };
            match &a.codec {
                AudioCodec::Aac { asc } => head(b"mp4a", &esds(asc)),
                AudioCodec::PcmS16le => head(b"sowt", &[]),
            }
        }
    }
}

fn trak(id: u32, spec: &TrackSpec) -> Vec<u8> {
    let (w, h, volume, handler, name): (u32, u32, u16, &[u8; 4], &[u8]) = match spec {
        TrackSpec::Video { sps, .. } => (sps.width, sps.height, 0, b"vide", b"Video\0"),
        TrackSpec::Audio(_) => (0, 0, 0x0100, b"soun", b"Audio\0"),
    };
    let tkhd = fbx(
        b"tkhd",
        0,
        3, // enabled, in movie
        &[
            &be32(0),
            &be32(0),
            &be32(id),
            &be32(0),
            &be32(0), // duration: fragmented
            &[0u8; 8],
            &be16(0),
            &be16(0),
            &be16(volume),
            &be16(0),
            &matrix(),
            &be32(w << 16),
            &be32(h << 16),
        ],
    );
    let mdhd = fbx(
        b"mdhd",
        0,
        0,
        &[
            &be32(0),
            &be32(0),
            &be32(spec.timescale()),
            &be32(0),
            &be16(0x55c4), // und
            &be16(0),
        ],
    );
    let hdlr = fbx(b"hdlr", 0, 0, &[&be32(0), handler, &[0u8; 12], name]);
    let xmhd = match spec {
        TrackSpec::Video { .. } => fbx(b"vmhd", 0, 1, &[&[0u8; 8]]),
        TrackSpec::Audio(_) => fbx(b"smhd", 0, 0, &[&[0u8; 4]]),
    };
    let stbl = bx(
        b"stbl",
        &[
            &fbx(b"stsd", 0, 0, &[&be32(1), &sample_entry(spec)]),
            &fbx(b"stts", 0, 0, &[&be32(0)]),
            &fbx(b"stsc", 0, 0, &[&be32(0)]),
            &fbx(b"stsz", 0, 0, &[&be32(0), &be32(0)]),
            &fbx(b"stco", 0, 0, &[&be32(0)]),
        ],
    );
    let dinf = bx(
        b"dinf",
        &[&fbx(b"dref", 0, 0, &[&be32(1), &fbx(b"url ", 0, 1, &[])])],
    );
    let minf = bx(b"minf", &[&xmhd, &dinf, &stbl]);
    bx(b"trak", &[&tkhd, &bx(b"mdia", &[&mdhd, &hdlr, &minf])])
}

/// The `ftyp` box every recorderd clip starts with (28 bytes). Recovery uses it to tell
/// recorderd's clips from other files in the same folders (stock cardv clips start with an
/// `isom` `ftyp`).
pub fn ftyp() -> Vec<u8> {
    bx(b"ftyp", &[b"iso5", &be32(512), b"iso5iso6mp41"])
}

/// `ftyp` + `moov` for the tracks, with track ids 1, 2, … in order.
pub fn init_segment(tracks: &[TrackSpec]) -> Vec<u8> {
    let ftyp = ftyp();
    let mvhd = fbx(
        b"mvhd",
        0,
        0,
        &[
            &be32(0),
            &be32(0),
            &be32(1000),
            &be32(0),
            &be32(0x0001_0000),
            &be16(0x0100),
            &[0u8; 10],
            &matrix(),
            &[0u8; 24],
            &be32(tracks.len() as u32 + 1),
        ],
    );
    let mut moov: Vec<Vec<u8>> = vec![mvhd];
    let mut trex = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        let id = i as u32 + 1;
        moov.push(trak(id, t));
        trex.push(fbx(
            b"trex",
            0,
            0,
            &[&be32(id), &be32(1), &be32(0), &be32(0), &be32(0)],
        ));
    }
    let trex_refs: Vec<&[u8]> = trex.iter().map(Vec::as_slice).collect();
    moov.push(bx(b"mvex", &trex_refs));
    let refs: Vec<&[u8]> = moov.iter().map(Vec::as_slice).collect();
    let mut out = ftyp;
    out.extend_from_slice(&bx(b"moov", &refs));
    out
}

/// One sample of a fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Duration in the track timescale.
    pub duration: u32,
    /// Size in bytes.
    pub size: u32,
    /// Sync sample.
    pub sync: bool,
}

/// How a track's samples are described in `trun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// One entry per sample (video, AAC).
    Samples(Vec<Sample>),
    /// PCM: `count` samples of `size` bytes and duration 1, described by `tfhd` defaults.
    Uniform {
        /// Sample count.
        count: u32,
        /// Bytes per sample (2 × channels).
        size: u32,
    },
}

/// One track's part of a fragment.
#[derive(Debug, Clone)]
pub struct TrackRun {
    /// Track id (1-based, as in the init segment).
    pub track_id: u32,
    /// Decode time of the first sample (`tfdt`).
    pub base_decode_time: u64,
    /// The samples.
    pub run: Run,
    /// The sample bytes, in order.
    pub data: Vec<u8>,
}

/// `moof` + `mdat` for the given tracks (one `traf` each, data in the same order).
pub fn fragment(seq: u32, tracks: &[TrackRun]) -> Vec<u8> {
    let build = |moof_len: u32| -> Vec<u8> {
        let mut trafs: Vec<Vec<u8>> = Vec::new();
        let mut data_off = moof_len + 8; // past the mdat header
        for t in tracks {
            let (tfhd, trun) = match &t.run {
                Run::Samples(samples) => {
                    let mut body = Vec::with_capacity(8 + samples.len() * 12);
                    body.extend_from_slice(&be32(samples.len() as u32));
                    body.extend_from_slice(&be32(data_off));
                    for s in samples {
                        body.extend_from_slice(&be32(s.duration));
                        body.extend_from_slice(&be32(s.size));
                        body.extend_from_slice(&be32(if s.sync {
                            FLAGS_SYNC
                        } else {
                            FLAGS_NON_SYNC
                        }));
                    }
                    (
                        fbx(b"tfhd", 0, 0x02_0000, &[&be32(t.track_id)]),
                        fbx(b"trun", 0, 0x00_0701, &[&body]),
                    )
                }
                Run::Uniform { count, size } => (
                    // default-base-is-moof | default duration | default size | default flags
                    fbx(
                        b"tfhd",
                        0,
                        0x02_0038,
                        &[&be32(t.track_id), &be32(1), &be32(*size), &be32(FLAGS_SYNC)],
                    ),
                    fbx(b"trun", 0, 0x00_0001, &[&be32(*count), &be32(data_off)]),
                ),
            };
            let tfdt = fbx(b"tfdt", 1, 0, &[&be64(t.base_decode_time)]);
            trafs.push(bx(b"traf", &[&tfhd, &tfdt, &trun]));
            data_off += t.data.len() as u32;
        }
        let mfhd = fbx(b"mfhd", 0, 0, &[&be32(seq)]);
        let mut parts: Vec<&[u8]> = vec![&mfhd];
        parts.extend(trafs.iter().map(Vec::as_slice));
        bx(b"moof", &parts)
    };
    // The moof length does not depend on the offsets it contains.
    let moof = build(build(0).len() as u32);
    let data_len: usize = tracks.iter().map(|t| t.data.len()).sum();
    let mut out = Vec::with_capacity(moof.len() + 8 + data_len);
    out.extend_from_slice(&moof);
    out.extend_from_slice(&be32((8 + data_len) as u32));
    out.extend_from_slice(b"mdat");
    for t in tracks {
        out.extend_from_slice(&t.data);
    }
    out
}

/// Converts one Annex-B access unit into an MP4 sample (4-byte lengths). AUDs are dropped;
/// parameter sets are dropped for `hvc1` and kept for `hev1`.
pub fn hevc_sample(nals: &[&[u8]], entry: HevcEntry) -> Vec<u8> {
    let mut out = Vec::with_capacity(nals.iter().map(|n| n.len() + 4).sum());
    for n in nals {
        let t = crate::h265::nal_type(n).unwrap_or(0xff);
        let drop = t == crate::h265::nal::AUD
            || (entry == HevcEntry::Hvc1 && (32..=34).contains(&t))
            || t == 0xff;
        if !drop {
            out.extend_from_slice(&be32(n.len() as u32));
            out.extend_from_slice(n);
        }
    }
    out
}
