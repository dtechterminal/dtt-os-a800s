//! Indexed canvas formats for the burn-in's busy regions (stamps and performance card): the
//! cards are painted ARGB4444 as ever and written into an I8 or I4 region through a palette,
//! a half or a quarter of the bytes per pixel. Stock cardv draws its stamps as I4 regions
//! through the canvas (its MI trace: format 3, stride = width / 2, a 16-colour palette given
//! to `MI_RGN_Init`); the overlay budget (README "Burn-in") is mostly bytes handed to
//! MI_RGN, so this is the lever when ARGB4444 does not fit.
//!
//! One palette serves both ([`MI_RGN_Init`](super::rgn) takes one for every region): its first
//! 16 entries are I4's, the rest add the anti-aliasing steps I8 can afford
//! ([`osd::palette_seeds`]). A pixel takes the nearest entry by its premultiplied colour, so
//! everything transparent is entry 0, through a table of all 65536 ARGB4444 values made once
//! per format. I4's 16 colours keep the solid colours exact and give white and grey text one
//! step of edge; coloured text gets hard edges.

use std::sync::OnceLock;

use super::osd;
use super::types::{RgnColor, RgnPalette, rgn_pixfmt};

/// How a busy region's canvas holds its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// 16 bit, as painted (the default).
    #[default]
    Argb4444,
    /// One byte a pixel.
    I8,
    /// Two pixels a byte; `hi_first`: the left pixel in the high nibble.
    I4 { hi_first: bool },
}

impl std::str::FromStr for Format {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "argb4444" => Ok(Self::Argb4444),
            "i8" => Ok(Self::I8),
            "i4" => Ok(Self::I4 { hi_first: false }),
            "i4hi" => Ok(Self::I4 { hi_first: true }),
            _ => Err(format!("--osd-format: argb4444, i8, i4 or i4hi, not {s:?}")),
        }
    }
}

impl Format {
    /// `MI_RGN_PixelFormat_e`.
    pub fn pixfmt(self) -> u32 {
        match self {
            Self::Argb4444 => rgn_pixfmt::ARGB4444,
            Self::I8 => rgn_pixfmt::I8,
            Self::I4 { .. } => rgn_pixfmt::I4,
        }
    }

    /// Bytes of a row of `w` pixels.
    pub fn row_bytes(self, w: u32) -> u32 {
        match self {
            Self::Argb4444 => w * 2,
            Self::I8 => w,
            Self::I4 { .. } => w.div_ceil(2),
        }
    }

    /// Pixels a byte boundary falls on: rectangles are widened to it.
    pub fn align(self) -> u32 {
        match self {
            Self::I4 { .. } => 2,
            _ => 1,
        }
    }

    /// Writes `px` (ARGB4444, starting at an [`Format::align`]ed column) into `out`
    /// ([`Format::row_bytes`] of `px.len()`).
    pub fn encode(self, px: &[u16], out: &mut [u8]) {
        match self {
            Self::Argb4444 => {
                for (o, p) in out.as_chunks_mut::<2>().0.iter_mut().zip(px) {
                    o.copy_from_slice(&p.to_ne_bytes());
                }
            }
            Self::I8 => {
                let t = table(self);
                for (o, p) in out.iter_mut().zip(px) {
                    *o = t[usize::from(*p)];
                }
            }
            Self::I4 { hi_first } => {
                let t = table(self);
                for (o, pair) in out.iter_mut().zip(px.chunks(2)) {
                    let a = t[usize::from(pair[0])];
                    let b = pair.get(1).map_or(0, |p| t[usize::from(*p)]);
                    *o = if hi_first { a << 4 | b } else { b << 4 | a };
                }
            }
        }
    }

    /// The ARGB4444 value each index stands for (tests, and what the camera should show).
    pub fn decode(self, i: u8) -> u16 {
        seeds()[usize::from(i)]
    }
}

/// The palette's colours as ARGB4444, I4's first.
fn seeds() -> &'static [u16] {
    static S: OnceLock<Vec<u16>> = OnceLock::new();
    S.get_or_init(|| {
        let mut v = osd::palette_seeds();
        v.truncate(256);
        v
    })
}

/// The palette for `MI_RGN_Init` (unused entries transparent).
pub fn palette() -> RgnPalette {
    let mut pal = RgnPalette([RgnColor::default(); 256]);
    for (e, p) in pal.0.iter_mut().zip(seeds()) {
        let n = |s: u16| ((p >> s) & 15) as u8 * 17;
        *e = RgnColor {
            a: n(12),
            r: n(8),
            g: n(4),
            b: n(0),
        };
    }
    pal
}

/// Premultiplied components of an ARGB4444 pixel, alpha weighted up.
fn premul(p: u16) -> [i32; 4] {
    let a = i32::from((p >> 12) & 15);
    let c = |s: u16| i32::from((p >> s) & 15) * a;
    [a * 15 * 2, c(8), c(4), c(0)]
}

/// The nearest entry of the first `n` for every ARGB4444 value.
fn nearest(n: usize) -> Box<[u8]> {
    let pal: Vec<[i32; 4]> = seeds().iter().take(n).map(|p| premul(*p)).collect();
    (0..=u16::MAX)
        .map(|p| {
            let q = premul(p);
            let d = |e: &[i32; 4]| (0..4).map(|i| (q[i] - e[i]).pow(2)).sum::<i32>();
            (0..pal.len()).min_by_key(|i| d(&pal[*i])).unwrap_or(0) as u8
        })
        .collect()
}

/// The index of every ARGB4444 value in `f`.
fn table(f: Format) -> &'static [u8] {
    static I8: OnceLock<Box<[u8]>> = OnceLock::new();
    static I4: OnceLock<Box<[u8]>> = OnceLock::new();
    match f {
        Format::I4 { .. } => I4.get_or_init(|| nearest(16)),
        _ => I8.get_or_init(|| nearest(256)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i4_keeps_the_solid_colours_and_transparency_exact() {
        let s = seeds();
        assert!(s.len() > 150 && s.len() <= 256, "{}", s.len());
        let i4 = Format::I4 { hi_first: false };
        let mut out = [0u8; 1];
        for (i, p) in s.iter().take(16).enumerate() {
            i4.encode(&[*p, *p], &mut out);
            assert_eq!(out[0], (i as u8) << 4 | i as u8, "entry {i}");
        }
        // Anything without alpha is entry 0, whatever its colour.
        for p in [0x0000u16, 0x0fff, 0x0123] {
            i4.encode(&[p, p], &mut out);
            assert_eq!(out[0], 0);
        }
    }

    #[test]
    fn i8_finds_every_seed_and_rounds_the_rest_close() {
        let mut out = [0u8; 1];
        for (i, p) in seeds().iter().enumerate() {
            Format::I8.encode(&[*p], &mut out);
            assert_eq!(usize::from(out[0]), i);
        }
        // An arbitrary opaque grey lands near it.
        Format::I8.encode(&[0xf888], &mut out);
        let got = Format::I8.decode(out[0]);
        assert_eq!(got >> 12, 0xf);
        assert!(((got >> 8) & 15).abs_diff(8) <= 3, "{got:04x}");
    }

    #[test]
    fn i4_packs_two_pixels_a_byte_in_either_order() {
        let s = seeds();
        let px = [s[3], s[2], s[5]];
        let mut lo = [0u8; 2];
        Format::I4 { hi_first: false }.encode(&px, &mut lo);
        assert_eq!(lo, [2 << 4 | 3, 5]);
        let mut hi = [0u8; 2];
        Format::I4 { hi_first: true }.encode(&px, &mut hi);
        assert_eq!(hi, [3 << 4 | 2, 5 << 4]);
        assert_eq!(Format::I4 { hi_first: true }.row_bytes(3), 2);
    }

    #[test]
    fn the_palette_is_argb8888_of_the_seeds() {
        let p = palette();
        for (e, s) in p.0.iter().zip(seeds()) {
            let n = |sh: u16| ((s >> sh) & 15) as u8 * 17;
            assert_eq!([e.a, e.r, e.g, e.b], [n(12), n(8), n(4), n(0)]);
        }
        assert_eq!(p.0[0].a, 0, "entry 0 is transparent");
    }
}
