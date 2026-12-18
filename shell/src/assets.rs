//! Glyphs and icons pre-rendered by `build.rs` (PLAN §7 rule 4).

/// One pre-rendered glyph: an 8-bit coverage bitmap placed relative to the pen position on the
/// baseline.
#[derive(Debug)]
pub struct Glyph {
    /// The character.
    pub ch: char,
    /// Horizontal advance in pixels.
    pub adv: f32,
    /// Bitmap left edge relative to the pen.
    pub x0: i32,
    /// Bitmap top edge relative to the baseline (negative is above).
    pub y0: i32,
    /// Bitmap width.
    pub w: u32,
    /// Bitmap height.
    pub h: u32,
    /// Offset of the bitmap in [`BLOB`].
    pub off: usize,
}

/// A kerning pair (pixels, usually negative).
#[derive(Debug)]
pub struct Kern {
    /// Left character.
    pub a: char,
    /// Right character.
    pub b: char,
    /// Adjustment in pixels.
    pub k: f32,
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
    /// Glyphs sorted by character.
    pub glyphs: &'static [Glyph],
    /// Kerning pairs.
    pub kerns: &'static [Kern],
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

    /// Kerning between two characters.
    pub fn kern(&self, a: char, b: char) -> f32 {
        if self.kerns.is_empty() {
            return 0.0;
        }
        self.kerns
            .iter()
            .find(|k| k.a == a && k.b == b)
            .map_or(0.0, |k| k.k)
    }
}

impl Glyph {
    /// The coverage bitmap (`w * h` bytes).
    pub fn bitmap(&self) -> &'static [u8] {
        &BLOB[self.off..self.off + (self.w * self.h) as usize]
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
