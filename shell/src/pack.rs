//! A language pack: the texts and glyphs of one language other than English, which the phone
//! sends (docs/CONTRACTS.md "Language packs"). The firmware has English only: the image is a
//! ramfs, so every byte of the binary is memory, and one camera uses one language.
//!
//! build.rs writes the packs (`<code>.dttlang`, numbers little endian): `DTTLNG01`, the
//! language's code in four bytes, [`STYLES`], the sizes of the three parts, a CRC-32 of all of
//! the file but itself, then one zlib stream with the parts:
//! - the texts (`crate::i18n`);
//! - for each style in `Font` order how many glyphs and kerning pairs it has more, the glyphs
//!   (character, advance, place and size, length of the bitmap) and the pairs;
//! - all their bitmaps.
//!
//! The shell is root and the file comes from a phone, so nothing in it is taken on trust: every
//! size has a limit, and every glyph is checked to stay inside its bitmap before it is used.

use std::io::Read;
use std::ops::Range;

use crate::assets::{FONT_DATA, FarKern, Font, Glyph, IN_PACK, STYLES, far_kern, find};
use crate::i18n::{Lang, Table};

/// Bytes before the zlib stream.
const HEADER: usize = 32;
/// The most a pack file may have (Hindi's, the largest, has about 175,000 bytes).
pub const MAX_FILE: usize = 384 * 1024;
/// The most its parts may have, inflated: texts, tables, bitmaps.
const MAX_PARTS: [usize; 3] = [96 * 1024, 128 * 1024, 1024 * 1024];
/// The most pixels a glyph is wide or high, or away from its place.
const MAX_GLYPH: i32 = 1024;
/// Bytes of a glyph in the tables.
const GLYPH: usize = 16;

/// What the first bytes of a pack say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The language.
    pub lang: Lang,
    /// Its checksum, which names it.
    pub id: u32,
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

/// Checks and unpacks a whole file, or says what is wrong with it.
pub fn open(file: &[u8]) -> Result<(Header, Table, Pack), &'static str> {
    let (header, sizes) = header(file)?;
    let mut z = flate2::bufread::ZlibDecoder::new(&file[HEADER..]);
    let mut part = |n: usize| {
        let mut v = vec![0; n];
        z.read_exact(&mut v).map(|()| v).map_err(|_| "stream")
    };
    let (texts, tables, bits) = (part(sizes[0])?, part(sizes[1])?, part(sizes[2])?);
    // The end of the stream, where its checksum is.
    if !matches!(z.read(&mut [0]), Ok(0)) {
        return Err("stream");
    }
    let texts = Table::load(&texts).ok_or("texts")?;
    Ok((header, texts, Pack::load(&tables, bits).ok_or("glyphs")?))
}

fn header(file: &[u8]) -> Result<(Header, [usize; 3]), &'static str> {
    if file.len() < HEADER || file.len() > MAX_FILE {
        return Err("length");
    }
    let number =
        |at: usize| u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]);
    if &file[..8] != b"DTTLNG01" {
        return Err("header");
    }
    let id = number(HEADER - 4);
    let mut crc = flate2::Crc::new();
    crc.update(&file[..HEADER - 4]);
    crc.update(&file[HEADER..]);
    if crc.sum() != id {
        return Err("checksum");
    }
    let code = std::str::from_utf8(&file[8..12]).unwrap_or_default();
    let lang = Lang::from_code(code.trim_end_matches('\0')).filter(|l| *l != Lang::En);
    let lang = lang.ok_or("language")?;
    if number(12) != STYLES {
        return Err("version");
    }
    let sizes = [16, 20, 24].map(|at| number(at) as usize);
    if sizes.iter().zip(MAX_PARTS).any(|(n, max)| *n > max) {
        return Err("size");
    }
    Ok((Header { lang, id }, sizes))
}

impl Pack {
    fn load(tables: &[u8], bits: Vec<u8>) -> Option<Pack> {
        // Sizes first, so the lists take no more memory than they need.
        let mut p = Pack {
            glyphs: Vec::with_capacity(tables.len() / GLYPH),
            kerns: Vec::new(),
            fonts: Vec::with_capacity(FONT_DATA.len()),
            bits,
        };
        let mut r = Reader(tables);
        let mut off = 0;
        for _ in FONT_DATA {
            let (glyphs, kerns) = (r.u16()?, r.u16()?);
            let (g, k) = (p.glyphs.len(), p.kerns.len());
            for _ in 0..glyphs {
                let ch = char::from_u32(r.u16()?.into())?;
                let adv = f32::from_le_bytes(r.take()?);
                let (x0, y0) = (r.u16()? as i16, r.u16()? as i16);
                let (w, h, len) = (r.u16()?, r.u16()?, u32::from(r.u16()?));
                let from = off as usize;
                off += len;
                let small = |n: i32| (-MAX_GLYPH..=MAX_GLYPH).contains(&n);
                let ok = !ch.is_control()
                    && (0.0..=MAX_GLYPH as f32).contains(&adv)
                    && [x0.into(), y0.into(), w.into(), h.into()]
                        .into_iter()
                        .all(small)
                    && fills(p.bits.get(from..off as usize)?, w.into(), h.into());
                if !ok || p.glyphs[g..].last().is_some_and(|l| l.ch >= ch) {
                    return None;
                }
                #[rustfmt::skip]
                p.glyphs.push(Glyph { ch, adv, x0, y0, w, h, off: from as u32 | IN_PACK, len });
            }
            for _ in 0..kerns {
                let (a, b, k) = (r.u16()?, r.u16()?, r.u16()? as i16);
                p.kerns.push(FarKern { a, b, k });
            }
            if !p.kerns[k..].is_sorted_by_key(|k| (k.a, k.b)) {
                return None;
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

/// Whether `rle` is `h` rows of exactly `w` pixels, as `Canvas::blit_rle` reads them.
fn fills(rle: &[u8], w: usize, h: usize) -> bool {
    let mut i = 0;
    for _ in 0..if w == 0 { 0 } else { h } {
        let mut x = 0;
        while x < w {
            let Some(op) = rle.get(i) else { return false };
            let n = usize::from(op & if *op < 0x80 { 0x3f } else { 0x7f }) + 1;
            i += 1 + if *op < 0x80 { 0 } else { n.div_ceil(2) };
            x += n;
        }
        if x > w {
            return false;
        }
    }
    i == rle.len()
}

/// Numbers from the front of a slice.
pub(crate) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (n, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*n)
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    pub fn slice(&mut self, n: usize) -> Option<&'a [u8]> {
        let (s, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(s)
    }
}

/// A pack made of these parts, checksum and all.
#[cfg(test)]
pub fn build(code: &str, styles: u32, parts: [&[u8]; 3]) -> Vec<u8> {
    use std::io::Write as _;
    let mut f = b"DTTLNG01".to_vec();
    f.extend(code.as_bytes());
    f.resize(12, 0);
    f.extend(styles.to_le_bytes());
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for p in parts {
        f.extend((p.len() as u32).to_le_bytes());
        z.write_all(p).unwrap();
    }
    f.extend([0; 4]);
    f.extend(z.finish().unwrap());
    seal(&mut f);
    f
}

/// Puts the right checksum on a file.
#[cfg(test)]
fn seal(f: &mut [u8]) {
    let mut crc = flate2::Crc::new();
    crc.update(&f[..HEADER - 4]);
    crc.update(&f[HEADER..]);
    f[HEADER - 4..HEADER].copy_from_slice(&crc.sum().to_le_bytes());
}

/// The three parts of a good pack.
#[cfg(test)]
pub fn parts(file: &[u8]) -> [Vec<u8>; 3] {
    let (_, sizes) = header(file).unwrap();
    let mut z = flate2::bufread::ZlibDecoder::new(&file[HEADER..]);
    sizes.map(|n| {
        let mut v = vec![0; n];
        z.read_exact(&mut v).unwrap();
        v
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::PACKS;

    fn why(file: &[u8]) -> &'static str {
        open(file).err().unwrap_or("good")
    }

    #[test]
    fn a_damaged_pack_is_refused() {
        for (p, l) in PACKS.iter().zip(&Lang::ALL[1..]) {
            let (h, ..) = open(p).unwrap();
            assert_eq!(h.lang, *l);
            assert!(p.len() * 3 / 2 < MAX_FILE, "{l:?}: {} bytes", p.len());
            for (n, max) in parts(p).iter().zip(MAX_PARTS) {
                assert!(n.len() * 5 / 4 < max, "{l:?}: {} of {max}", n.len());
            }
        }
        let good = PACKS[1];
        for n in [0, 1, HEADER, good.len() / 2, good.len() - 1] {
            assert_ne!(why(&good[..n]), "good", "{n} bytes");
        }
        for at in (0..good.len()).step_by(97) {
            let mut bad = good.to_vec();
            bad[at] ^= 0x10;
            assert_ne!(why(&bad), "good", "byte {at}");
        }
        assert_eq!(why(&vec![0; MAX_FILE + 1]), "length");
    }

    /// Files whose checksum is right and whose contents are not.
    #[test]
    fn a_hostile_pack_is_refused() {
        let p = parts(PACKS[1]);
        let [t, g, b] = [&p[0][..], &p[1][..], &p[2][..]];
        assert_eq!(why(&build("es", STYLES, [t, g, b])), "good");
        assert_eq!(why(&build("en", STYLES, [t, g, b])), "language");
        assert_eq!(why(&build("../", STYLES, [t, g, b])), "language");
        assert_eq!(why(&build("es", STYLES ^ 1, [t, g, b])), "version");
        assert_eq!(why(&build("es", STYLES, [&t[1..], g, b])), "texts");
        assert_eq!(why(&build("es", STYLES, [t, &g[1..], b])), "glyphs");
        assert_eq!(why(&build("es", STYLES, [t, g, &b[1..]])), "glyphs");
        assert_eq!(why(&build("es", STYLES, [t, &[], &[]])), "glyphs");
        // Sizes that are not the stream's, small and large.
        for (at, n, want) in [
            (16, 1u32, "stream"),
            (24, 1 << 19, "stream"),
            (24, u32::MAX, "size"),
        ] {
            let mut f = PACKS[1].to_vec();
            f[at..at + 4].copy_from_slice(&n.to_le_bytes());
            seal(&mut f);
            assert_eq!(why(&f), want, "size at {at}");
        }
    }

    /// Any byte of the inflated parts wrong: refused, or drawn without leaving a bitmap.
    #[test]
    fn whatever_a_pack_says_it_is_drawn_within_its_bitmaps() {
        use crate::gfx::{Canvas, H, Rgba, W};
        let good = parts(PACKS[1]);
        let mut canvas = Canvas::new(W, H);
        let mut taken = 0;
        let mut seed = 7u32;
        for n in 0..600 {
            let mut p = good.clone();
            let part = &mut p[n % 3];
            for _ in 0..3 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (seed >> 8) as usize % part.len();
                part[at] = seed as u8;
            }
            let Ok((_, _, pack)) = open(&build("es", STYLES, [&p[0], &p[1], &p[2]])) else {
                continue;
            };
            taken += 1;
            for g in &pack.glyphs {
                let from = (g.off & !IN_PACK) as usize;
                let rle = &pack.bits[from..from + g.len as usize];
                let (w, h) = (g.w.into(), g.h.into());
                canvas.blit_rle(W - 9, H - 9, w, h, rle, Rgba(255, 255, 255, 255));
                canvas.blit_rle(-9, -9, w, h, rle, Rgba(255, 255, 255, 255));
            }
        }
        assert!(taken > 20, "{taken} files still opened");
    }
}
