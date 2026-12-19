//! The DTT OS clip watermark: the bitmaps the stock recorder (`cardv`) burns into every clip
//! next to the date, one per resolution (`shell-sim --watermarks DIR`, simulator only).
//!
//! cardv opens them as `/bootconfig/bin/70mai*.bmp`. The vendor image links those names into
//! `/run/dtt/watermark/` (tools/fwpack), which `/usr/sbin/dtt-watermark` points at
//! `/usr/share/dtt/watermark/dtt` or `.../off` before every cardv start (the camweb setting
//! `watermark`). Same sizes and formats as the stock bitmaps: uncompressed Windows BMP,
//! 4 bits per pixel with the standard 16-colour palette (index 0, the background, is not
//! drawn; the logo is index 15, white), except the 720p one, 16 bits per pixel (0x0000 and
//! 0x7fff). The `Mirr` versions are mirrored left to right, as the stock ones are. Only the two
//! colours the stock bitmaps use are used, so no anti-aliasing: the logo is thresholded.

use crate::assets::{Font, Icon};
use crate::gfx::{Canvas, Rgba};
use crate::text;

/// One bitmap cardv opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// File name in `/bootconfig/bin`.
    pub name: &'static str,
    /// Width.
    pub w: usize,
    /// Height.
    pub h: usize,
    /// Bits per pixel (4 or 16).
    pub bpp: u16,
    /// Mirrored left to right.
    pub mirror: bool,
}

/// Every bitmap, at the stock sizes.
pub const MARKS: [Mark; 7] = [
    mark("70mai4K.bmp", 352, 92, 4, false),
    mark("70mai2K.bmp", 264, 72, 4, false),
    mark("70mai1080P.bmp", 176, 48, 4, false),
    mark("70mai1080PMirr.bmp", 176, 48, 4, true),
    mark("70mai720P.bmp", 120, 32, 16, false),
    mark("70mai360P.bmp", 72, 20, 4, false),
    mark("70mai360PMirr.bmp", 72, 20, 4, true),
];

const fn mark(name: &'static str, w: usize, h: usize, bpp: u16, mirror: bool) -> Mark {
    Mark {
        name,
        w,
        h,
        bpp,
        mirror,
    }
}

/// A coverage image (0.0–1.0 per pixel).
struct Cov {
    w: usize,
    h: usize,
    px: Vec<f32>,
}

impl Cov {
    /// The canvas's alpha, cropped to its ink.
    fn from_canvas(c: &Canvas) -> Cov {
        let (w, h) = (c.w as usize, c.h as usize);
        let a = |x: usize, y: usize| c.pixel(x as i32, y as i32)[3];
        let xs: Vec<usize> = (0..w).filter(|&x| (0..h).any(|y| a(x, y) > 0)).collect();
        let ys: Vec<usize> = (0..h).filter(|&y| (0..w).any(|x| a(x, y) > 0)).collect();
        let (x0, x1) = (xs[0], xs[xs.len() - 1] + 1);
        let (y0, y1) = (ys[0], ys[ys.len() - 1] + 1);
        let mut px = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            for x in x0..x1 {
                px.push(a(x, y) as f32 / 255.0);
            }
        }
        Cov {
            w: x1 - x0,
            h: y1 - y0,
            px,
        }
    }

    /// Area-averaged scale to `dw`×`dh`.
    fn scaled(&self, dw: usize, dh: usize) -> Cov {
        let (sx, sy) = (self.w as f32 / dw as f32, self.h as f32 / dh as f32);
        let mut px = vec![0.0; dw * dh];
        for (dy, row) in px.chunks_mut(dw).enumerate() {
            let (fy0, fy1) = (dy as f32 * sy, (dy + 1) as f32 * sy);
            for (dx, out) in row.iter_mut().enumerate() {
                let (fx0, fx1) = (dx as f32 * sx, (dx + 1) as f32 * sx);
                let mut sum = 0.0;
                for y in fy0.floor() as usize..(fy1.ceil() as usize).min(self.h) {
                    let wy = (fy1.min(y as f32 + 1.0) - fy0.max(y as f32)).max(0.0);
                    for x in fx0.floor() as usize..(fx1.ceil() as usize).min(self.w) {
                        let wx = (fx1.min(x as f32 + 1.0) - fx0.max(x as f32)).max(0.0);
                        sum += self.px[y * self.w + x] * wx * wy;
                    }
                }
                *out = sum / (sx * sy);
            }
        }
        Cov { w: dw, h: dh, px }
    }
}

const WHITE: Rgba = Rgba::hex(0xffffff);

/// The DTT mark at its pre-rendered size, cropped.
fn mark_cov() -> Cov {
    let (s, bm) = Icon::DttMark.bitmap(192).expect("the DTT mark is built in");
    let mut c = Canvas::new(s as i32, s as i32);
    c.blit_mask(0, 0, s, s, bm, WHITE);
    Cov::from_canvas(&c)
}

/// "DTT OS" as on the boot screen ("DTT" bold, "OS" regular), cropped to its ink.
fn text_cov() -> Cov {
    let gap = text::measure(Font::Gsb52, " ");
    let a = text::measure(Font::Gsb52, "DTT");
    let b = text::measure(Font::Gsr52, "OS");
    let mut c = Canvas::new(a + gap + b + 20, 80);
    text::draw(&mut c, Font::Gsb52, 10, 64, "DTT", WHITE);
    text::draw(&mut c, Font::Gsr52, 10 + a + gap, 64, "OS", WHITE);
    Cov::from_canvas(&c)
}

/// The logo for a `w`×`h` bitmap, top row first: the mark at full height less a margin, then
/// "DTT OS" half as tall, centred on it, from the left edge (cardv draws the bitmap above the
/// date, also from the left).
pub fn logo(w: usize, h: usize) -> Vec<bool> {
    let (mark, word) = (mark_cov(), text_cov());
    let margin = (h / 23).max(1);
    let mh = h - 2 * margin;
    let mw = (mh as f32 * mark.w as f32 / mark.h as f32).round() as usize;
    let th = ((mh as f32) * 0.5).round() as usize;
    let tw = (th as f32 * word.w as f32 / word.h as f32).round() as usize;
    let gap = (mh / 6).max(2);
    let mut out = vec![false; w * h];
    let mut put = |cov: &Cov, x0: usize, y0: usize| {
        for y in 0..cov.h {
            for x in 0..cov.w {
                if cov.px[y * cov.w + x] >= 0.5 && x0 + x < w && y0 + y < h {
                    out[(y0 + y) * w + x0 + x] = true;
                }
            }
        }
    };
    put(&mark.scaled(mw, mh), margin, margin);
    put(
        &word.scaled(tw, th),
        margin + mw + gap,
        margin + (mh - th) / 2,
    );
    out
}

/// Width the logo needs at height `h` (margins included).
pub fn logo_width(h: usize) -> usize {
    let (mark, word) = (mark_cov(), text_cov());
    let margin = (h / 23).max(1);
    let mh = h - 2 * margin;
    let mw = (mh as f32 * mark.w as f32 / mark.h as f32).round() as usize;
    let th = ((mh as f32) * 0.5).round() as usize;
    let tw = (th as f32 * word.w as f32 / word.h as f32).round() as usize;
    2 * margin + mw + (mh / 6).max(2) + tw
}

/// The standard 16-colour palette (blue, green, red, 0), as the stock bitmaps carry it.
const PALETTE: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0x00, 0x00, 0x80],
    [0x00, 0x80, 0x00],
    [0x00, 0x80, 0x80],
    [0x80, 0x00, 0x00],
    [0x80, 0x00, 0x80],
    [0x80, 0x80, 0x00],
    [0x80, 0x80, 0x80],
    [0xc0, 0xc0, 0xc0],
    [0x00, 0x00, 0xff],
    [0x00, 0xff, 0x00],
    [0x00, 0xff, 0xff],
    [0xff, 0x00, 0x00],
    [0xff, 0x00, 0xff],
    [0xff, 0xff, 0x00],
    [0xff, 0xff, 0xff],
];

/// `m` as a BMP file showing `on` (top row first; mirrored here when `m.mirror`).
pub fn bmp(m: &Mark, on: &[bool]) -> Vec<u8> {
    assert_eq!(on.len(), m.w * m.h);
    let row = (m.w * m.bpp as usize).div_ceil(32) * 4;
    let pal = if m.bpp == 4 { 64 } else { 0 };
    let off = 54 + pal;
    let size = off + row * m.h;
    let mut b = Vec::with_capacity(size);
    let u16le = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_le_bytes());
    let u32le = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    b.extend_from_slice(b"BM");
    u32le(&mut b, size as u32);
    u32le(&mut b, 0);
    u32le(&mut b, off as u32);
    u32le(&mut b, 40);
    u32le(&mut b, m.w as u32);
    u32le(&mut b, m.h as u32);
    u16le(&mut b, 1);
    u16le(&mut b, m.bpp);
    u32le(&mut b, 0); // no compression
    u32le(&mut b, (row * m.h) as u32);
    u32le(&mut b, 2834); // 72 dpi
    u32le(&mut b, 2834);
    u32le(&mut b, 0);
    u32le(&mut b, 0);
    if m.bpp == 4 {
        for c in PALETTE {
            b.extend_from_slice(&c);
            b.push(0);
        }
    }
    let at = |x: usize, y: usize| {
        let x = if m.mirror { m.w - 1 - x } else { x };
        on[y * m.w + x]
    };
    // Bottom-up rows, each padded to 4 bytes.
    for y in (0..m.h).rev() {
        let start = b.len();
        if m.bpp == 4 {
            for x in (0..m.w).step_by(2) {
                let hi = if at(x, y) { 15 } else { 0 };
                let lo = if x + 1 < m.w && at(x + 1, y) { 15 } else { 0 };
                b.push(hi << 4 | lo);
            }
        } else {
            for x in 0..m.w {
                u16le(&mut b, if at(x, y) { 0x7fff } else { 0 });
            }
        }
        b.resize(start + row, 0);
    }
    debug_assert_eq!(b.len(), size);
    b
}

/// Writes `DIR/dtt/<name>` (the logo) and `DIR/off/<name>` (blank) for every bitmap.
pub fn write_all(dir: &std::path::Path) -> std::io::Result<()> {
    for (set, show) in [("dtt", true), ("off", false)] {
        let d = dir.join(set);
        std::fs::create_dir_all(&d)?;
        for m in &MARKS {
            let on = if show {
                logo(m.w, m.h)
            } else {
                vec![false; m.w * m.h]
            };
            std::fs::write(d.join(m.name), bmp(m, &on))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_fits_every_bitmap_and_has_ink() {
        for m in &MARKS {
            assert!(
                logo_width(m.h) <= m.w,
                "{}: {} > {}",
                m.name,
                logo_width(m.h),
                m.w
            );
            let on = logo(m.w, m.h);
            let n = on.iter().filter(|&&v| v).count();
            assert!(n > m.w * m.h / 20, "{}: {n} pixels", m.name);
        }
    }

    #[test]
    fn bitmaps_have_the_stock_layout() {
        for m in &MARKS {
            let b = bmp(m, &logo(m.w, m.h));
            let u32le = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
            assert_eq!(&b[..2], b"BM");
            assert_eq!(u32le(2) as usize, b.len());
            assert_eq!(u32le(10), if m.bpp == 4 { 118 } else { 54 });
            assert_eq!((u32le(18), u32le(22)), (m.w as u32, m.h as u32));
            assert_eq!(u16::from_le_bytes([b[28], b[29]]), m.bpp);
            assert_eq!(u32le(30), 0);
            if m.bpp == 4 {
                // Only the background and white, as in the stock bitmaps.
                assert!(
                    b[118..]
                        .iter()
                        .all(|&x| matches!(x >> 4, 0 | 15) && matches!(x & 15, 0 | 15))
                );
            }
        }
        // Stock sizes: 4K 16,310 bytes; 720p 7,736 (two padding bytes after the pixels).
        assert_eq!(bmp(&MARKS[0], &vec![false; 352 * 92]).len(), 16_310);
        assert_eq!(bmp(&MARKS[4], &vec![false; 120 * 32]).len(), 7_734);
    }

    #[test]
    fn mirrored_bitmaps_are_flipped() {
        let (a, m) = (&MARKS[2], &MARKS[3]);
        let on = logo(a.w, a.h);
        let (ba, bm) = (bmp(a, &on), bmp(m, &on));
        let row = (a.w * 4).div_ceil(32) * 4;
        let px = |b: &[u8], x: usize, y: usize| {
            let v = b[118 + y * row + x / 2];
            if x.is_multiple_of(2) { v >> 4 } else { v & 15 }
        };
        for y in 0..a.h {
            for x in 0..a.w {
                assert_eq!(px(&ba, x, y), px(&bm, a.w - 1 - x, y));
            }
        }
    }
}
