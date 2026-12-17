//! H.264 / H.265 bitstream helpers: Annex-B splitting, NAL classification and
//! SPS parsing (dimensions with cropping / conformance window, RFC 6381 codec
//! strings and the H.265 fields needed for hvcC).

use std::fmt::Write as _;

/// Video codec of a live track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

impl Codec {
    /// The identifier used in the live metadata (`format`) and in file names.
    pub fn as_str(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::H265 => "h265",
        }
    }
}

/// Splits an Annex-B byte stream into NAL units (start codes removed).
pub fn split_annex_b(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i] == 0 && b[i + 1] == 0 && b[i + 2] == 1 {
            if let Some(s) = start {
                let mut end = i;
                if end > s && b[end - 1] == 0 {
                    end -= 1;
                }
                if end > s {
                    out.push(&b[s..end]);
                }
            }
            i += 3;
            start = Some(i);
            continue;
        }
        i += 1;
    }
    if let Some(s) = start
        && s < b.len()
    {
        out.push(&b[s..]);
    }
    out
}

/// Strips emulation-prevention bytes (00 00 03 -> 00 00).
pub fn remove_epb(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut zeros = 0;
    for &c in b {
        if zeros >= 2 && c == 3 {
            zeros = 0;
            continue;
        }
        out.push(c);
        if c == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

/// Error returned when an SPS ends early.
pub const ERR_BITS: &str = "bitstream truncated";

struct BitReader<'a> {
    b: &'a [u8],
    pos: usize,
    err: bool,
}

impl BitReader<'_> {
    fn u(&mut self, n: u32) -> u32 {
        let mut v: u32 = 0;
        for _ in 0..n {
            if self.pos >> 3 >= self.b.len() {
                self.err = true;
                return 0;
            }
            let bit = (self.b[self.pos >> 3] >> (7 - (self.pos & 7))) & 1;
            v = (v << 1) | u32::from(bit);
            self.pos += 1;
        }
        v
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    fn ue(&mut self) -> u32 {
        let mut zeros: u32 = 0;
        while self.u(1) == 0 {
            if self.err || zeros > 31 {
                self.err = true;
                return 0;
            }
            zeros += 1;
        }
        if zeros == 0 {
            return 0;
        }
        // Same wrapping arithmetic as Go's uint32 expression (1<<32 == 0).
        1u32.checked_shl(zeros)
            .unwrap_or(0)
            .wrapping_sub(1)
            .wrapping_add(self.u(zeros))
    }

    fn se(&mut self) -> i32 {
        let v = self.ue();
        if v & 1 == 1 {
            (v.wrapping_add(1) / 2) as i32
        } else {
            ((v / 2) as i32).wrapping_neg()
        }
    }
}

/// H.264 NAL unit type, or -1 for an empty NAL.
pub fn h264_nal_type(n: &[u8]) -> i32 {
    match n.first() {
        Some(b) => i32::from(b & 0x1f),
        None => -1,
    }
}

/// H.265 NAL unit type, or -1 for a NAL shorter than its 2-byte header.
pub fn h265_nal_type(n: &[u8]) -> i32 {
    if n.len() < 2 {
        return -1;
    }
    i32::from(n[0] >> 1) & 0x3f
}

pub fn nal_type(codec: Codec, n: &[u8]) -> i32 {
    match codec {
        Codec::H265 => h265_nal_type(n),
        Codec::H264 => h264_nal_type(n),
    }
}

/// Reports whether the NAL is a VPS/SPS/PPS.
pub fn is_param_set(codec: Codec, n: &[u8]) -> bool {
    let t = nal_type(codec, n);
    match codec {
        Codec::H265 => t == 32 || t == 33 || t == 34,
        Codec::H264 => t == 7 || t == 8,
    }
}

/// Reports whether the NAL starts a random access point.
pub fn is_key_nal(codec: Codec, n: &[u8]) -> bool {
    let t = nal_type(codec, n);
    match codec {
        Codec::H265 => (16..=21).contains(&t),
        Codec::H264 => t == 5,
    }
}

/// NALs that are not carried in MP4 samples (parameter sets live in
/// avcC/hvcC; AUDs are redundant).
pub fn is_dropped_from_sample(codec: Codec, n: &[u8]) -> bool {
    let t = nal_type(codec, n);
    match codec {
        Codec::H265 => (32..=35).contains(&t),
        Codec::H264 => t == 7 || t == 8 || t == 9,
    }
}

/// What the muxer needs from the SPS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoInfo {
    /// RFC 6381 codec string: "avc1.xxxxxx" / "hvc1....".
    pub codec: String,
    pub width: i64,
    pub height: i64,
    /// H.265 only: the 12-byte general profile_tier_level.
    pub ptl: Vec<u8>,
    pub chroma_format: u32,
    pub bit_depth_y: u32,
    pub bit_depth_c: u32,
}

/// Extracts dimensions and the RFC 6381 codec string from an H.264 SPS.
pub fn parse_h264_sps(sps: &[u8]) -> Result<VideoInfo, &'static str> {
    if sps.len() < 4 {
        return Err(ERR_BITS);
    }
    let rb = remove_epb(&sps[1..]);
    let r = &mut BitReader {
        b: &rb,
        pos: 0,
        err: false,
    };
    let profile = r.u(8);
    let constraint = r.u(8);
    let level = r.u(8);
    r.ue(); // sps id
    let mut chroma: u32 = 1;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma = r.ue();
        if chroma == 3 {
            r.u(1);
        }
        r.ue(); // bit depth luma
        r.ue(); // bit depth chroma
        r.u(1);
        if r.u(1) == 1 {
            // seq_scaling_matrix_present
            let n = if chroma == 3 { 12 } else { 8 };
            for i in 0..n {
                if r.u(1) == 1 {
                    let size = if i >= 6 { 64 } else { 16 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            let delta = r.se();
                            next = last.wrapping_add(delta).wrapping_add(256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    r.ue(); // log2_max_frame_num
    match r.ue() {
        0 => {
            r.ue();
        }
        1 => {
            r.u(1);
            r.se();
            r.se();
            let n = r.ue();
            let mut i = 0;
            while i < n && !r.err {
                r.se();
                i += 1;
            }
        }
        _ => {}
    }
    r.ue(); // max_num_ref_frames
    r.u(1);
    let w_mbs = r.ue().wrapping_add(1);
    let h_map = r.ue().wrapping_add(1);
    let frame_mbs_only = r.u(1);
    if frame_mbs_only == 0 {
        r.u(1);
    }
    r.u(1);
    let (mut cl, mut cr, mut ct, mut cb) = (0u32, 0u32, 0u32, 0u32);
    if r.u(1) == 1 {
        cl = r.ue();
        cr = r.ue();
        ct = r.ue();
        cb = r.ue();
    }
    if r.err {
        return Err(ERR_BITS);
    }
    let (mut crop_x, mut crop_y) = (1u32, 2 - frame_mbs_only);
    if chroma == 1 || chroma == 2 {
        crop_x = 2;
    }
    if chroma == 1 {
        crop_y *= 2;
    }
    if chroma == 0 {
        crop_x = 1;
        crop_y = 2 - frame_mbs_only;
    }
    let w = w_mbs
        .wrapping_mul(16)
        .wrapping_sub(cl.wrapping_add(cr).wrapping_mul(crop_x));
    let h = (2 - frame_mbs_only)
        .wrapping_mul(h_map)
        .wrapping_mul(16)
        .wrapping_sub(ct.wrapping_add(cb).wrapping_mul(crop_y));
    Ok(VideoInfo {
        codec: format!("avc1.{profile:02x}{constraint:02x}{level:02x}"),
        width: i64::from(w),
        height: i64::from(h),
        ..VideoInfo::default()
    })
}

/// Extracts dimensions, profile/tier/level and the codec string from an
/// H.265 SPS.
pub fn parse_h265_sps(sps: &[u8]) -> Result<VideoInfo, &'static str> {
    if sps.len() < 16 {
        return Err(ERR_BITS);
    }
    let rb = remove_epb(&sps[2..]);
    if rb.len() < 13 {
        return Err(ERR_BITS);
    }
    let r = &mut BitReader {
        b: &rb,
        pos: 0,
        err: false,
    };
    r.u(4); // vps id
    let max_sub = r.u(3) as usize;
    r.u(1);
    let ptl_start = r.pos / 8; // byte aligned: 8 bits consumed
    let space = r.u(2);
    let tier = r.u(1);
    let profile = r.u(5);
    let compat = r.u(32);
    let mut cons = [0u8; 6];
    for c in &mut cons {
        *c = r.u(8) as u8;
    }
    let level = r.u(8);
    let ptl = rb[ptl_start..ptl_start + 12].to_vec();
    let mut sub_profile = vec![false; max_sub];
    let mut sub_level = vec![false; max_sub];
    for i in 0..max_sub {
        sub_profile[i] = r.u(1) == 1;
        sub_level[i] = r.u(1) == 1;
    }
    if max_sub > 0 {
        for _ in max_sub..8 {
            r.u(2);
        }
    }
    for i in 0..max_sub {
        if sub_profile[i] {
            r.skip(88);
        }
        if sub_level[i] {
            r.skip(8);
        }
    }
    r.ue(); // sps id
    let chroma = r.ue();
    if chroma == 3 {
        r.u(1);
    }
    let mut w = r.ue();
    let mut h = r.ue();
    if r.u(1) == 1 {
        // conformance window
        let (mut sub_w, mut sub_h) = (1u32, 1u32);
        if chroma == 1 || chroma == 2 {
            sub_w = 2;
        }
        if chroma == 1 {
            sub_h = 2;
        }
        let (l, rr, t, b) = (r.ue(), r.ue(), r.ue(), r.ue());
        w = w.wrapping_sub(sub_w.wrapping_mul(l.wrapping_add(rr)));
        h = h.wrapping_sub(sub_h.wrapping_mul(t.wrapping_add(b)));
    }
    let bd_y = r.ue().wrapping_add(8);
    let bd_c = r.ue().wrapping_add(8);
    if r.err {
        return Err(ERR_BITS);
    }

    let mut sb = String::from("hvc1.");
    if space > 0 {
        sb.push(char::from(b"ABC"[space as usize - 1]));
    }
    let _ = write!(sb, "{profile}.");
    let _ = write!(sb, "{:X}.", compat.reverse_bits());
    sb.push(if tier == 1 { 'H' } else { 'L' });
    let _ = write!(sb, "{level}");
    if let Some(last) = cons.iter().rposition(|&c| c != 0) {
        for c in &cons[..=last] {
            let _ = write!(sb, ".{c:X}");
        }
    }
    Ok(VideoInfo {
        codec: sb,
        width: i64::from(w),
        height: i64::from(h),
        ptl,
        chroma_format: chroma,
        bit_depth_y: bd_y,
        bit_depth_c: bd_c,
    })
}
