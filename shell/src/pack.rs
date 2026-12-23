//! What a language other than English needs, kept deflated in the binary: the image is a ramfs, so
//! every byte of the binary is memory, and one camera uses one language. [`crate::i18n::set`]
//! inflates the chosen language's pack to the heap and drops the one before.
//!
//! build.rs writes the packs (`$OUT_DIR/<code>.glyphs`, numbers little endian): for each style in
//! `Font` order how many glyphs and kerning pairs it has more, the glyphs (character, advance,
//! place and size, length of the bitmap) and the pairs; then all their bitmaps.

use std::io::Read;
use std::ops::Range;

use crate::assets::{FONT_DATA, FarKern, Font, Glyph, IN_PACK, far_kern, find};

/// Two pieces of data deflated as one zlib stream, and their sizes.
#[derive(Clone, Copy, Debug)]
pub struct Packed {
    /// The stream.
    pub z: &'static [u8],
    /// Bytes of the tables, which come first.
    pub head: usize,
    /// Bytes of the rest.
    pub body: usize,
}

impl Packed {
    /// Both pieces, or `None` when the stream is damaged (zlib's checksum), short or long.
    pub fn inflate(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        let mut z = flate2::bufread::ZlibDecoder::new(self.z);
        let mut head = vec![0; self.head];
        let mut body = vec![0; self.body];
        z.read_exact(&mut head).ok()?;
        z.read_exact(&mut body).ok()?;
        // The end of the stream, where the checksum is.
        (z.read(&mut [0]).ok()? == 0).then_some((head, body))
    }
}

/// One language's glyphs and kerning beyond [`FONT_DATA`]'s.
#[derive(Debug)]
pub struct Pack {
    glyphs: Vec<Glyph>,
    kerns: Vec<FarKern>,
    /// Each style's part of the two, in `Font` order.
    fonts: Vec<(Range<usize>, Range<usize>)>,
    bits: Vec<u8>,
}

impl Pack {
    /// Inflates and checks a pack; `None` when anything in it is wrong.
    pub fn load(packed: &Packed) -> Option<Pack> {
        let (head, bits) = packed.inflate()?;
        // Sizes first, so the lists take no more memory than they need.
        let mut p = Pack {
            glyphs: Vec::with_capacity(head.len() / GLYPH),
            kerns: Vec::new(),
            fonts: Vec::with_capacity(FONT_DATA.len()),
            bits,
        };
        let mut r = Reader(&head);
        let mut off = 0;
        for _ in FONT_DATA {
            let (glyphs, kerns) = (r.u16()?, r.u16()?);
            let (g, k) = (p.glyphs.len(), p.kerns.len());
            for _ in 0..glyphs {
                let ch = char::from_u32(r.u16()?.into())?;
                let adv = f32::from_le_bytes(r.take()?);
                let (x0, y0) = (r.u16()? as i16, r.u16()? as i16);
                let (w, h, len) = (r.u16()?, r.u16()?, u32::from(r.u16()?));
                #[rustfmt::skip]
                p.glyphs.push(Glyph { ch, adv, x0, y0, w, h, off: off | IN_PACK, len });
                off += len;
            }
            for _ in 0..kerns {
                let (a, b, k) = (r.u16()?, r.u16()?, r.u16()? as i16);
                p.kerns.push(FarKern { a, b, k });
            }
            p.fonts.push((g..p.glyphs.len(), k..p.kerns.len()));
        }
        p.glyphs.shrink_to_fit();
        p.kerns.shrink_to_fit();
        (r.0.is_empty() && off as usize == p.bits.len()).then_some(p)
    }

    /// The glyph for `ch` in `font`.
    pub fn glyph(&self, font: Font, ch: char) -> Option<&Glyph> {
        find(&self.glyphs[self.fonts[font as usize].0.clone()], ch)
    }

    /// Kerning between two characters of `font` in 1/64 pixels.
    pub fn kern(&self, font: Font, a: char, b: char) -> Option<i16> {
        far_kern(&self.kerns[self.fonts[font as usize].1.clone()], a, b)
    }

    /// The bitmaps.
    pub fn bits(&self) -> &[u8] {
        &self.bits
    }
}

/// Bytes of a glyph in the tables.
const GLYPH: usize = 16;

/// Numbers from the front of a slice.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (n, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*n)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::PACKS;

    #[test]
    fn a_damaged_pack_is_refused() {
        let good = PACKS[0];
        assert!(Pack::load(&good).is_some());
        let part = |n| Packed {
            z: &good.z[..n],
            ..good
        };
        for n in [0, 1, good.z.len() / 2, good.z.len() - 1] {
            assert!(Pack::load(&part(n)).is_none(), "{n} bytes");
        }
        for at in (0..good.z.len()).step_by(good.z.len() / 40) {
            let mut z = good.z.to_vec();
            z[at] ^= 0x10;
            assert!(
                Pack::load(&Packed {
                    z: z.leak(),
                    ..good
                })
                .is_none(),
                "byte {at}"
            );
        }
        // Whole, but not what its sizes say.
        let (h, b) = (good.head, good.body);
        for (head, body) in [
            (h - 1, b),
            (h - 1, b + 1),
            (h + 1, b),
            (h, b - 1),
            (h, b + 1),
        ] {
            assert!(Pack::load(&Packed { head, body, ..good }).is_none());
        }
    }
}
