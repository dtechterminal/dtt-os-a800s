//! Glyphs and icons pre-rendered by `build.rs` (PLAN §7 rule 4). English's are here as they are
//! drawn; another language's come from its pack ([`crate::pack`]), through [`Font::face`].

use std::rc::Rc;

use crate::pack::{Pack, Packed};

/// One pre-rendered glyph: an 8-bit coverage bitmap, run-length coded (`build.rs`
/// `rle_encode`), placed relative to the pen position on the baseline.
#[derive(Debug)]
pub struct Glyph {
    /// The character.
    pub ch: char,
    /// Horizontal advance in pixels.
    pub adv: f32,
    /// Bitmap left edge relative to the pen.
    pub x0: i16,
    /// Bitmap top edge relative to the baseline (negative is above).
    pub y0: i16,
    /// Bitmap width.
    pub w: u16,
    /// Bitmap height.
    pub h: u16,
    /// Offset of the coded bitmap in [`BLOB`], or in its [`Pack`] from [`IN_PACK`] on.
    pub off: u32,
    /// Length of the coded bitmap in bytes.
    pub len: u32,
}

/// A kerning pair between two Latin-1 characters.
#[derive(Debug)]
pub struct Kern {
    /// Left character.
    pub a: u8,
    /// Right character.
    pub b: u8,
    /// Adjustment in 1/64 pixels (usually negative).
    pub k: i16,
}

/// A kerning pair with a letter outside Latin-1.
#[derive(Debug)]
pub struct FarKern {
    /// Left character.
    pub a: u16,
    /// Right character.
    pub b: u16,
    /// Adjustment in 1/64 pixels (usually negative).
    pub k: i16,
}

/// One text style: a font file at one pixel size.
#[derive(Debug)]
pub struct FontData {
    /// Em size in pixels.
    pub px: f32,
    /// Ascent in pixels (positive).
    pub ascent: f32,
    /// Descent in pixels (negative).
    pub descent: f32,
    /// Letter spacing in pixels, added after every character (CSS `letter-spacing`).
    pub track: f32,
    /// Glyphs sorted by character.
    pub glyphs: &'static [Glyph],
    /// Kerning pairs, sorted by `(a, b)`.
    pub kerns: &'static [Kern],
    /// Kerning pairs with other letters, as the translations have them, sorted by `(a, b)`.
    pub far_kerns: &'static [FarKern],
}

/// One icon bitmap.
#[derive(Debug)]
pub struct IconBitmap {
    /// Index of the icon in [`Icon`] order.
    pub icon: usize,
    /// Width and height.
    pub size: u32,
    /// Offset in [`BLOB`].
    pub off: usize,
}

/// [`Glyph::off`] of a bitmap that is in the language's pack.
pub const IN_PACK: u32 = 1 << 31;

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

impl Font {
    /// The font tables, with what is the same in every language.
    pub fn data(self) -> &'static FontData {
        &FONT_DATA[self as usize]
    }

    /// The style with the glyphs of the language in use.
    pub fn face(self) -> Face {
        Face {
            font: self,
            data: self.data(),
            pack: crate::i18n::pack(),
        }
    }
}

/// A text style in the language in use.
pub struct Face {
    font: Font,
    data: &'static FontData,
    pack: Option<Rc<Pack>>,
}

impl Face {
    /// The glyph for `ch`, if this style has it.
    pub fn glyph(&self, ch: char) -> Option<&Glyph> {
        let own = self.data.glyph(ch);
        own.or_else(|| self.pack.as_ref()?.glyph(self.font, ch))
    }

    /// Kerning between two characters.
    pub fn kern(&self, a: char, b: char) -> f32 {
        let own = self.data.kern(a, b);
        own.or_else(|| self.pack.as_ref()?.kern(self.font, a, b))
            .map_or(0.0, |k| f32::from(k) / 64.0)
    }

    /// Letter spacing after `ch`: none after a shaped word.
    pub fn track(&self, ch: char) -> f32 {
        if crate::i18n::is_word(ch) {
            0.0
        } else {
            self.data.track
        }
    }

    /// The run-length coded coverage bitmap of `g`, a glyph of this face
    /// ([`crate::gfx::Canvas::blit_rle`]).
    pub fn rle(&self, g: &Glyph) -> &[u8] {
        let (from, len) = ((g.off & !IN_PACK) as usize, g.len as usize);
        match &self.pack {
            Some(p) if g.off & IN_PACK != 0 => &p.bits()[from..from + len],
            _ => &BLOB[from..from + len],
        }
    }
}

/// The adjustment for the pair `a`, `b` in `kerns`, sorted by pair.
pub fn far_kern(kerns: &[FarKern], a: char, b: char) -> Option<i16> {
    let (a, b) = (u16::try_from(a as u32).ok()?, u16::try_from(b as u32).ok()?);
    let i = kerns.binary_search_by(|k| (k.a, k.b).cmp(&(a, b))).ok()?;
    Some(kerns[i].k)
}

/// The glyph for `ch` in `glyphs`, sorted by character.
pub fn find(glyphs: &[Glyph], ch: char) -> Option<&Glyph> {
    let i = glyphs.binary_search_by(|g| g.ch.cmp(&ch)).ok()?;
    Some(&glyphs[i])
}

impl FontData {
    /// The glyph for `ch`, if this style has it in every language.
    pub fn glyph(&self, ch: char) -> Option<&'static Glyph> {
        find(self.glyphs, ch)
    }

    /// Kerning between two characters in 1/64 pixels, if there is any in every language.
    fn kern(&self, a: char, b: char) -> Option<i16> {
        let (Ok(x), Ok(y)) = (u8::try_from(a), u8::try_from(b)) else {
            return far_kern(self.far_kerns, a, b);
        };
        let i = self.kerns.binary_search_by(|k| (k.a, k.b).cmp(&(x, y)));
        Some(self.kerns[i.ok()?].k)
    }
}

impl Icon {
    /// The bitmap of this icon at `size` pixels, or the nearest smaller size that exists.
    pub fn bitmap(self, size: u32) -> Option<(u32, &'static [u8])> {
        ICON_DATA
            .iter()
            .filter(|b| b.icon == self as usize && b.size <= size)
            .max_by_key(|b| b.size)
            .map(|b| (b.size, &BLOB[b.off..b.off + (b.size * b.size) as usize]))
    }
}

/// Size of all pre-rendered bitmaps, in bytes.
pub fn blob_len() -> usize {
    BLOB.len()
}
