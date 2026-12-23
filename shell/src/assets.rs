//! Glyphs and icons pre-rendered by `build.rs` (PLAN §7 rule 4).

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
    /// Offset of the coded bitmap in [`BLOB`].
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

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

impl Font {
    /// The font tables.
    pub fn data(self) -> &'static FontData {
        &FONT_DATA[self as usize]
    }
}

impl FontData {
    /// The glyph for `ch`, if this style has it.
    pub fn glyph(&self, ch: char) -> Option<&'static Glyph> {
        self.glyphs
            .binary_search_by(|g| g.ch.cmp(&ch))
            .ok()
            .map(|i| &self.glyphs[i])
    }

    /// Letter spacing after `ch`: none after a shaped word.
    pub fn track(&self, ch: char) -> f32 {
        if crate::i18n::is_word(ch) {
            0.0
        } else {
            self.track
        }
    }

    /// Kerning between two characters.
    pub fn kern(&self, a: char, b: char) -> f32 {
        let (Ok(a), Ok(b)) = (u8::try_from(a), u8::try_from(b)) else {
            let (Ok(a), Ok(b)) = (u16::try_from(a as u32), u16::try_from(b as u32)) else {
                return 0.0;
            };
            return self
                .far_kerns
                .binary_search_by(|k| (k.a, k.b).cmp(&(a, b)))
                .map_or(0.0, |i| f32::from(self.far_kerns[i].k) / 64.0);
        };
        self.kerns
            .binary_search_by(|k| (k.a, k.b).cmp(&(a, b)))
            .map_or(0.0, |i| f32::from(self.kerns[i].k) / 64.0)
    }
}

impl Glyph {
    /// The run-length coded coverage bitmap ([`crate::gfx::Canvas::blit_rle`]).
    pub fn rle(&self) -> &'static [u8] {
        &BLOB[self.off as usize..(self.off + self.len) as usize]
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
