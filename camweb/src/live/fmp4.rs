//! Minimal fragmented-MP4 writer for a single live video track, used to feed
//! Media Source Extensions in the browser (works on plain-HTTP origins,
//! unlike WebCodecs).

use super::h26x::{Codec, VideoInfo, is_dropped_from_sample, parse_h264_sps, parse_h265_sps};

pub const FMP4_TIMESCALE: u32 = 90000;

/// The codec configuration NAL units.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParamSets {
    pub vps: Option<Vec<u8>>,
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
}

impl ParamSets {
    pub fn complete(&self, codec: Codec) -> bool {
        match codec {
            Codec::H265 => self.vps.is_some() && self.sps.is_some() && self.pps.is_some(),
            Codec::H264 => self.sps.is_some() && self.pps.is_some(),
        }
    }

    /// Byte equality of all three sets (a missing set equals an empty one,
    /// as in the Go version).
    pub fn same(&self, o: &ParamSets) -> bool {
        fn b(v: &Option<Vec<u8>>) -> &[u8] {
            v.as_deref().unwrap_or(&[])
        }
        b(&self.vps) == b(&o.vps) && b(&self.sps) == b(&o.sps) && b(&self.pps) == b(&o.pps)
    }
}

fn bx(typ: &[u8; 4], payload: &[&[u8]]) -> Vec<u8> {
    let n = 8 + payload.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(n);
    out.extend_from_slice(&(n as u32).to_be_bytes());
    out.extend_from_slice(typ);
    for p in payload {
        out.extend_from_slice(p);
    }
    out
}

fn fullbox(typ: &[u8; 4], version: u8, flags: u32, payload: &[&[u8]]) -> Vec<u8> {
    let h = [
        version,
        (flags >> 16) as u8,
        (flags >> 8) as u8,
        flags as u8,
    ];
    let mut all: Vec<&[u8]> = Vec::with_capacity(payload.len() + 1);
    all.push(&h);
    all.extend_from_slice(payload);
    bx(typ, &all)
}

fn u16b(v: u16) -> [u8; 2] {
    v.to_be_bytes()
}
fn u32b(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}
fn u64b(v: u64) -> [u8; 8] {
    v.to_be_bytes()
}

fn unity_matrix() -> Vec<u8> {
    [0x00010000u32, 0, 0, 0, 0x00010000, 0, 0, 0, 0x40000000]
        .iter()
        .flat_map(|v| v.to_be_bytes())
        .collect()
}

fn avcc(ps: &ParamSets) -> Vec<u8> {
    let s = ps.sps.as_deref().unwrap_or(&[]);
    let pps = ps.pps.as_deref().unwrap_or(&[]);
    let mut b = vec![1, s[1], s[2], s[3], 0xff, 0xe1];
    b.extend_from_slice(&u16b(s.len() as u16));
    b.extend_from_slice(s);
    b.push(1);
    b.extend_from_slice(&u16b(pps.len() as u16));
    b.extend_from_slice(pps);
    bx(b"avcC", &[&b])
}

fn hvcc(ps: &ParamSets, vi: &VideoInfo) -> Vec<u8> {
    let mut b = vec![1u8];
    b.extend_from_slice(&vi.ptl); // 12 bytes: space/tier/profile, compat, constraints, level
    b.extend_from_slice(&[0xf0, 0x00]); // min_spatial_segmentation_idc
    b.push(0xfc); // parallelismType
    b.push(0xfc | (vi.chroma_format & 3) as u8);
    b.push(0xf8 | (vi.bit_depth_y.wrapping_sub(8) & 7) as u8);
    b.push(0xf8 | (vi.bit_depth_c.wrapping_sub(8) & 7) as u8);
    b.extend_from_slice(&[0, 0]); // avgFrameRate
    b.push((1 << 3) | (1 << 2) | 3); // constFrameRate 0, numTemporalLayers=1, nested, lengthSize=4
    b.push(3); // arrays
    for (t, nal) in [(32u8, &ps.vps), (33, &ps.sps), (34, &ps.pps)] {
        let nal = nal.as_deref().unwrap_or(&[]);
        b.push(0x80 | t);
        b.extend_from_slice(&u16b(1));
        b.extend_from_slice(&u16b(nal.len() as u16));
        b.extend_from_slice(nal);
    }
    bx(b"hvcC", &[&b])
}

/// Parses the SPS of a complete parameter set.
pub fn video_info_for(codec: Codec, ps: &ParamSets) -> Result<VideoInfo, &'static str> {
    if !ps.complete(codec) {
        return Err("incomplete parameter sets");
    }
    let sps = ps.sps.as_deref().unwrap_or(&[]);
    match codec {
        Codec::H265 => parse_h265_sps(sps),
        Codec::H264 => parse_h264_sps(sps),
    }
}

/// Builds ftyp+moov for one video track.
pub fn init_segment(codec: Codec, ps: &ParamSets, vi: &VideoInfo) -> Vec<u8> {
    let um = unity_matrix();
    let ftyp = bx(b"ftyp", &[b"iso5", &u32b(512), b"iso5iso6mp41"]);

    let mvhd = fullbox(
        b"mvhd",
        0,
        0,
        &[
            &u32b(0),
            &u32b(0),
            &u32b(1000),
            &u32b(0),
            &u32b(0x00010000),
            &u16b(0x0100),
            &[0u8; 10],
            &um,
            &[0u8; 24],
            &u32b(2),
        ],
    );

    let tkhd = fullbox(
        b"tkhd",
        0,
        3,
        &[
            &u32b(0),
            &u32b(0),
            &u32b(1),
            &u32b(0),
            &u32b(0),
            &[0u8; 8],
            &u16b(0),
            &u16b(0),
            &u16b(0),
            &u16b(0),
            &um,
            &u32b((vi.width as u32) << 16),
            &u32b((vi.height as u32) << 16),
        ],
    );

    let mdhd = fullbox(
        b"mdhd",
        0,
        0,
        &[
            &u32b(0),
            &u32b(0),
            &u32b(FMP4_TIMESCALE),
            &u32b(0),
            &u16b(0x55c4),
            &u16b(0),
        ],
    );
    let hdlr = fullbox(
        b"hdlr",
        0,
        0,
        &[&u32b(0), b"vide", &[0u8; 12], b"VideoHandler\x00"],
    );

    let (entry, cfg) = match codec {
        Codec::H265 => (b"hvc1", hvcc(ps, vi)),
        Codec::H264 => (b"avc1", avcc(ps)),
    };
    let sample_entry = bx(
        entry,
        &[
            &[0u8; 6],
            &u16b(1), // reserved, data_reference_index
            &u16b(0),
            &u16b(0),
            &[0u8; 12],
            &u16b(vi.width as u16),
            &u16b(vi.height as u16),
            &u32b(0x00480000),
            &u32b(0x00480000),
            &u32b(0),
            &u16b(1),
            &[0u8; 32],
            &u16b(0x0018),
            &u16b(0xffff),
            &cfg,
        ],
    );

    let stbl = bx(
        b"stbl",
        &[
            &fullbox(b"stsd", 0, 0, &[&u32b(1), &sample_entry]),
            &fullbox(b"stts", 0, 0, &[&u32b(0)]),
            &fullbox(b"stsc", 0, 0, &[&u32b(0)]),
            &fullbox(b"stsz", 0, 0, &[&u32b(0), &u32b(0)]),
            &fullbox(b"stco", 0, 0, &[&u32b(0)]),
        ],
    );
    let minf = bx(
        b"minf",
        &[
            &fullbox(b"vmhd", 0, 1, &[&[0u8; 8]]),
            &bx(
                b"dinf",
                &[&fullbox(
                    b"dref",
                    0,
                    0,
                    &[&u32b(1), &fullbox(b"url ", 0, 1, &[])],
                )],
            ),
            &stbl,
        ],
    );
    let trak = bx(b"trak", &[&tkhd, &bx(b"mdia", &[&mdhd, &hdlr, &minf])]);
    let mvex = bx(
        b"mvex",
        &[&fullbox(
            b"trex",
            0,
            0,
            &[&u32b(1), &u32b(1), &u32b(0), &u32b(0), &u32b(0)],
        )],
    );
    let mut out = ftyp;
    out.extend_from_slice(&bx(b"moov", &[&mvhd, &trak, &mvex]));
    out
}

/// Builds moof+mdat for one access unit. NALs must not contain start codes.
pub fn fragment(
    seq: u32,
    decode_time: u64,
    duration: u32,
    key: bool,
    codec: Codec,
    nals: &[Vec<u8>],
) -> Vec<u8> {
    let mut mdat_payload = Vec::new();
    for n in nals {
        if is_dropped_from_sample(codec, n) {
            continue;
        }
        mdat_payload.extend_from_slice(&u32b(n.len() as u32));
        mdat_payload.extend_from_slice(n);
    }
    // non-sync, depends on others / sync sample
    let flags: u32 = if key { 0x02000000 } else { 0x01010000 };
    let build = |data_offset: u32| -> Vec<u8> {
        let trun = fullbox(
            b"trun",
            0,
            0x000701,
            &[
                &u32b(1),
                &u32b(data_offset),
                &u32b(duration),
                &u32b(mdat_payload.len() as u32),
                &u32b(flags),
            ],
        );
        let traf = bx(
            b"traf",
            &[
                &fullbox(b"tfhd", 0, 0x020000, &[&u32b(1)]),
                &fullbox(b"tfdt", 1, 0, &[&u64b(decode_time)]),
                &trun,
            ],
        );
        bx(b"moof", &[&fullbox(b"mfhd", 0, 0, &[&u32b(seq)]), &traf])
    };
    // Two passes: the moof size is needed for trun's data offset.
    let first = build(0);
    let mut moof = build(first.len() as u32 + 8);
    moof.extend_from_slice(&bx(b"mdat", &[&mdat_payload]));
    moof
}
