//! H.265 bitstream helpers: Annex-B splitting, NAL classification, SPS fields for `hvcC`, the
//! RFC 6381 codec string, and the sample check the recovery pass uses.

use std::fmt::Write as _;
use std::ops::Range;

/// NAL unit types used here (ITU-T H.265 Table 7-1).
pub mod nal {
    /// First IRAP type (BLA_W_LP).
    pub const IRAP_FIRST: u8 = 16;
    /// Last IRAP type (CRA_NUT is 21; 22–23 are reserved IRAP).
    pub const IRAP_LAST: u8 = 23;
    /// VPS.
    pub const VPS: u8 = 32;
    /// SPS.
    pub const SPS: u8 = 33;
    /// PPS.
    pub const PPS: u8 = 34;
    /// Access unit delimiter.
    pub const AUD: u8 = 35;
}

/// NAL type of a NAL unit (start code removed), `None` if shorter than its header.
pub fn nal_type(n: &[u8]) -> Option<u8> {
    (n.len() >= 2).then(|| (n[0] >> 1) & 0x3f)
}

/// True for an IRAP NAL.
pub fn is_irap(n: &[u8]) -> bool {
    nal_type(n).is_some_and(|t| (nal::IRAP_FIRST..=nal::IRAP_LAST).contains(&t))
}

/// True for a VCL NAL (a slice).
pub fn is_vcl(n: &[u8]) -> bool {
    nal_type(n).is_some_and(|t| t < 32)
}

/// True for a NAL type that starts a decodable picture (BLA, IDR, CRA: 16–21) or is a VPS,
/// which the encoder puts in front of one.
pub fn is_key_type(t: u8) -> bool {
    (nal::IRAP_FIRST..=21).contains(&t) || t == nal::VPS
}

/// A valid NAL header: forbidden bit 0, `nuh_layer_id` 0 (single layer), and
/// `nuh_temporal_id_plus1` not 0. Zero-filled data fails this, which is what the recovery pass
/// relies on to spot a fragment whose data never reached the card.
pub fn valid_header(n: &[u8]) -> bool {
    n.len() >= 2 && n[0] & 0x80 == 0 && (n[0] & 1) == 0 && (n[1] >> 3) == 0 && (n[1] & 7) != 0
}

/// The first start code (`00 00 01`) at or after `from`: the position of its first zero.
///
/// Every encoded byte of the recording goes through here, so it looks at eight bytes at a time
/// and only reads single bytes where one of them is zero (about one group in 32 of coded video).
pub fn find_start_code(b: &[u8], from: usize) -> Option<usize> {
    // Not zero if a byte of the word is zero (exact for "none is", which is what is asked).
    let zero = |w: [u8; 4]| {
        let w = u32::from_ne_bytes(w);
        w.wrapping_sub(0x0101_0101) & !w & 0x8080_8080
    };
    let mut i = from;
    loop {
        // A start code that begins in these eight bytes has a zero in them.
        while let Some(&[a, b, c, d, e, f, g, h]) = b.get(i..).and_then(<[u8]>::first_chunk) {
            if zero([a, b, c, d]) | zero([e, f, g, h]) != 0 {
                break;
            }
            i += 8;
        }
        for _ in 0..8 {
            match b.get(i..i + 3) {
                Some([0, 0, 1]) => return Some(i),
                Some(_) => i += 1,
                None => return None,
            }
        }
    }
}

/// Where the NAL units of an Annex-B byte stream lie, start codes and the zero bytes before
/// the next one left out. Reads every byte ([`find_start_code`]).
pub fn nal_ranges(b: &[u8]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let Some(first) = find_start_code(b, 0) else {
        return out;
    };
    let mut start = first + 3;
    while let Some(i) = find_start_code(b, start) {
        let mut end = i;
        while end > start && b[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            out.push(start..end);
        }
        start = i + 3;
    }
    if start < b.len() {
        out.push(start..b.len());
    }
    out
}

/// Splits an Annex-B byte stream into NAL units (start codes and trailing zero bytes removed).
pub fn split_annex_b(b: &[u8]) -> Vec<&[u8]> {
    nal_ranges(b).into_iter().map(|r| &b[r]).collect()
}

/// VPS, SPS and PPS of a stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamSets {
    /// VPS NAL.
    pub vps: Vec<u8>,
    /// SPS NAL.
    pub sps: Vec<u8>,
    /// PPS NAL.
    pub pps: Vec<u8>,
}

impl ParamSets {
    /// Collects the parameter sets of one access unit; `None` unless all three are present.
    pub fn from_nals<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Option<Self> {
        let mut ps = Self::default();
        for n in nals {
            match nal_type(n) {
                Some(nal::VPS) => ps.vps = n.to_vec(),
                Some(nal::SPS) => ps.sps = n.to_vec(),
                Some(nal::PPS) => ps.pps = n.to_vec(),
                _ => {}
            }
        }
        (!ps.vps.is_empty() && !ps.sps.is_empty() && !ps.pps.is_empty()).then_some(ps)
    }
}

/// Removes emulation-prevention bytes (`00 00 03` → `00 00`).
pub fn remove_epb(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut zeros = 0;
    for &c in b {
        if zeros >= 2 && c == 3 {
            zeros = 0;
            continue;
        }
        out.push(c);
        zeros = if c == 0 { zeros + 1 } else { 0 };
    }
    out
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.b.get(self.pos >> 3)?;
            v = (v << 1) | u32::from((byte >> (7 - (self.pos & 7))) & 1);
            self.pos += 1;
        }
        Some(v)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        Some(((1u64 << zeros) - 1 + u64::from(self.u(zeros)?)) as u32)
    }
}

/// What the `hvcC` box and the live metadata need from the SPS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpsInfo {
    /// Luma width after the conformance window.
    pub width: u32,
    /// Luma height after the conformance window.
    pub height: u32,
    /// The 12 bytes of `general_profile_tier_level` (profile space … level).
    pub ptl: [u8; 12],
    /// `chroma_format_idc`.
    pub chroma_format: u8,
    /// Luma bit depth.
    pub bit_depth_luma: u8,
    /// Chroma bit depth.
    pub bit_depth_chroma: u8,
    /// RFC 6381 codec string, e.g. `hvc1.1.6.L150.B0`.
    pub codec: String,
}

/// Parses an H.265 SPS NAL (with its 2-byte header).
pub fn parse_sps(sps: &[u8]) -> Option<SpsInfo> {
    if nal_type(sps)? != nal::SPS {
        return None;
    }
    let rb = remove_epb(&sps[2..]);
    let r = &mut Bits { b: &rb, pos: 0 };
    r.u(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = r.u(3)? as usize;
    r.u(1)?; // temporal_id_nesting
    let ptl: [u8; 12] = rb.get(1..13)?.try_into().ok()?;
    let space = r.u(2)?;
    let tier = r.u(1)?;
    let profile = r.u(5)?;
    let compat = r.u(32)?;
    let mut cons = [0u8; 6];
    for c in &mut cons {
        *c = r.u(8)? as u8;
    }
    let level = r.u(8)?;
    let mut sub = Vec::with_capacity(max_sub_layers_minus1);
    for _ in 0..max_sub_layers_minus1 {
        sub.push((r.u(1)? == 1, r.u(1)? == 1));
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.u(2)?;
        }
    }
    for (p, l) in sub {
        if p {
            r.pos += 88;
        }
        if l {
            r.pos += 8;
        }
    }
    r.ue()?; // sps_seq_parameter_set_id
    let chroma = r.ue()?;
    if chroma == 3 {
        r.u(1)?;
    }
    let mut w = r.ue()?;
    let mut h = r.ue()?;
    if r.u(1)? == 1 {
        let (sw, sh) = match chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let (left, right, top, bottom) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        w = w.checked_sub(sw * (left + right))?;
        h = h.checked_sub(sh * (top + bottom))?;
    }
    let bd_y = r.ue()? + 8;
    let bd_c = r.ue()? + 8;

    let mut codec = String::from("hvc1.");
    if space > 0 {
        codec.push(char::from(b"ABC"[space as usize - 1]));
    }
    let _ = write!(
        codec,
        "{profile}.{:X}.{}{level}",
        compat.reverse_bits(),
        if tier == 1 { 'H' } else { 'L' }
    );
    if let Some(last) = cons.iter().rposition(|&c| c != 0) {
        for c in &cons[..=last] {
            let _ = write!(codec, ".{c:X}");
        }
    }
    Some(SpsInfo {
        width: w,
        height: h,
        ptl,
        chroma_format: chroma as u8,
        bit_depth_luma: bd_y as u8,
        bit_depth_chroma: bd_c as u8,
        codec,
    })
}

/// Checks one MP4 video sample: a chain of 4-byte length-prefixed NAL units that fills the
/// sample exactly, each with a valid header, and at least one slice.
pub fn valid_sample(sample: &[u8]) -> bool {
    let mut i = 0usize;
    let mut slices = 0;
    while i < sample.len() {
        let Some(len) = sample.get(i..i + 4) else {
            return false;
        };
        let len = u32::from_be_bytes(len.try_into().expect("4 bytes")) as usize;
        let Some(n) = sample.get(i + 4..i + 4 + len) else {
            return false;
        };
        if len < 2 || !valid_header(n) {
            return false;
        }
        if is_vcl(n) {
            slices += 1;
        }
        i += 4 + len;
    }
    slices > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The search eight bytes at a time finds what reading every byte finds: streams of zeros,
    /// ones, twos and threes put start codes, near misses and runs of zeros at every offset of
    /// a group and across its ends.
    #[test]
    fn the_start_code_search_misses_nothing() {
        let plain = |b: &[u8], from: usize| {
            (from..b.len().saturating_sub(2)).find(|&i| b[i..i + 3] == [0, 0, 1])
        };
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for len in 0..1500usize {
            let sparse = len % 3;
            let b: Vec<u8> = (0..len % 97)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    match sparse {
                        0 => (x >> 40) as u8 & 1,
                        1 => (x >> 40) as u8 & 3,
                        _ => ((x >> 40) as u8) & ((x >> 48) as u8) & ((x >> 56) as u8),
                    }
                })
                .collect();
            for from in 0..b.len() + 2 {
                assert_eq!(find_start_code(&b, from), plain(&b, from), "{from} {b:?}");
            }
        }
        // High bytes on both sides of a word's borrow.
        let b = [0x80, 0xff, 0, 0, 1, 0x80, 1, 0x81];
        assert_eq!(find_start_code(&b, 0), Some(2));
        assert_eq!(find_start_code(&[0x80; 64], 0), None);
    }
}
