//! CPU drawing: the scene buffer, solid fills, anti-aliased rounded rectangles and mask blits.
//!
//! The scene is premultiplied RGBA8888 (tiny-skia's layout, so menu screens can draw on the same
//! buffer). It is converted to the frame buffer's format only for the damaged rectangles
//! ([`PixelFormat::convert`]). There are no gradients or blurs here on purpose (PLAN §7 rule 3).

/// Panel width in pixels.
pub const W: i32 = 896;
/// Panel height in pixels.
pub const H: i32 = 512;

/// An integer rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    /// Left.
    pub x: i32,
    /// Top.
    pub y: i32,
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
}

impl Rect {
    /// A rectangle.
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    /// The whole panel.
    pub const fn screen() -> Rect {
        Rect::new(0, 0, W, H)
    }
    /// Right edge (exclusive).
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    /// Bottom edge (exclusive).
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    /// True if the rectangle covers no pixel.
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    /// Pixel count.
    pub fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            self.w as i64 * self.h as i64
        }
    }
    /// Intersection (may be empty).
    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        Rect::new(x, y, (r - x).max(0), (b - y).max(0))
    }
    /// Bounding box of both.
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        let r = self.right().max(o.right());
        let b = self.bottom().max(o.bottom());
        Rect::new(x, y, r - x, b - y)
    }
    /// True if they share a pixel.
    pub fn overlaps(&self, o: &Rect) -> bool {
        !self.intersect(o).is_empty()
    }
    /// Grown by `d` on every side.
    pub fn inset(&self, d: i32) -> Rect {
        Rect::new(self.x + d, self.y + d, self.w - 2 * d, self.h - 2 * d)
    }
}

/// A colour with straight (not premultiplied) alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    /// Opaque colour from `0xRRGGBB`.
    pub const fn hex(v: u32) -> Rgba {
        Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
    }
    /// Fully transparent.
    pub const CLEAR: Rgba = Rgba(0, 0, 0, 0);
    fn premul(self, cov: u32) -> [u32; 4] {
        // cov in 0..=255
        let a = self.3 as u32 * cov / 255;
        [
            self.0 as u32 * a / 255,
            self.1 as u32 * a / 255,
            self.2 as u32 * a / 255,
            a,
        ]
    }
}

/// The scene buffer.
pub struct Canvas {
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
    /// Premultiplied RGBA8888, row-major, no padding.
    pub px: Vec<u8>,
    clip: Rect,
}

#[inline]
fn over(dst: &mut [u8], s: [u32; 4]) {
    if s[3] == 0 {
        return;
    }
    if s[3] == 255 {
        dst[0] = s[0] as u8;
        dst[1] = s[1] as u8;
        dst[2] = s[2] as u8;
        dst[3] = 255;
        return;
    }
    let inv = 255 - s[3];
    for i in 0..4 {
        dst[i] = (s[i] + (dst[i] as u32 * inv + 127) / 255).min(255) as u8;
    }
}

impl Canvas {
    /// A transparent canvas.
    pub fn new(w: i32, h: i32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; (w * h * 4) as usize],
            clip: Rect::new(0, 0, w, h),
        }
    }

    /// Restricts drawing to `r` (intersected with the canvas).
    pub fn set_clip(&mut self, r: Rect) {
        self.clip = r.intersect(&Rect::new(0, 0, self.w, self.h));
    }

    /// Removes the clip.
    pub fn reset_clip(&mut self) {
        self.clip = Rect::new(0, 0, self.w, self.h);
    }

    /// The current clip.
    pub fn clip(&self) -> Rect {
        self.clip
    }

    /// Sets every pixel of `r` to `c` (no blending).
    pub fn clear(&mut self, r: Rect, c: Rgba) {
        let r = r.intersect(&self.clip);
        if r.is_empty() {
            return;
        }
        let p = c.premul(255);
        let px = [p[0] as u8, p[1] as u8, p[2] as u8, p[3] as u8];
        for y in r.y..r.bottom() {
            let row = ((y * self.w + r.x) * 4) as usize;
            for d in self.px[row..row + (r.w * 4) as usize]
                .as_chunks_mut::<4>()
                .0
            {
                d.copy_from_slice(&px);
            }
        }
    }

    /// Copies an opaque `w`×`h` RGBA picture (alpha 255 throughout) to (`x`, `y`), inside the
    /// clip. The map picture: no blending, one `memcpy` a row.
    pub fn blit_opaque(&mut self, x: i32, y: i32, w: i32, h: i32, src: &[u8]) {
        if src.len() < (w * h * 4) as usize {
            return;
        }
        let r = Rect::new(x, y, w, h).intersect(&self.clip);
        for yy in r.y..r.bottom() {
            let d = ((yy * self.w + r.x) * 4) as usize;
            let s = (((yy - y) * w + (r.x - x)) * 4) as usize;
            let n = (r.w * 4) as usize;
            self.px[d..d + n].copy_from_slice(&src[s..s + n]);
        }
    }

    /// Source-over fill of `r`.
    pub fn fill_rect(&mut self, r: Rect, c: Rgba) {
        if c.3 == 255 {
            return self.clear(r, c);
        }
        let r = r.intersect(&self.clip);
        let s = c.premul(255);
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                let i = ((y * self.w + x) * 4) as usize;
                over(&mut self.px[i..i + 4], s);
            }
        }
    }

    /// Coverage (0..=255) of the pixel at (`x`, `y`) by a rounded rectangle.
    fn rr_cov(r: &Rect, rad: f32, x: i32, y: i32) -> u32 {
        let cx = x as f32 + 0.5;
        let cy = y as f32 + 0.5;
        let l = r.x as f32 + rad;
        let t = r.y as f32 + rad;
        let rt = r.right() as f32 - rad;
        let b = r.bottom() as f32 - rad;
        let dx = (l - cx).max(cx - rt).max(0.0);
        let dy = (t - cy).max(cy - b).max(0.0);
        if dx == 0.0 && dy == 0.0 {
            return 255;
        }
        let d = (dx * dx + dy * dy).sqrt();
        ((rad - d + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u32
    }

    /// Anti-aliased, solid rounded rectangle (radius clamped to half the shorter side).
    pub fn fill_round_rect(&mut self, r: Rect, radius: i32, c: Rgba) {
        let rad = radius.min(r.w / 2).min(r.h / 2).max(0);
        if rad == 0 {
            return self.fill_rect(r, c);
        }
        let area = r.intersect(&self.clip);
        if area.is_empty() {
            return;
        }
        // Rows clear of the corners are plain spans.
        let core = Rect::new(r.x, r.y + rad, r.w, r.h - 2 * rad);
        self.fill_rect(core, c);
        let radf = rad as f32;
        for y in area.y..area.bottom() {
            if y >= core.y && y < core.bottom() {
                continue;
            }
            for x in area.x..area.right() {
                let cov = Self::rr_cov(&r, radf, x, y);
                if cov > 0 {
                    let i = ((y * self.w + x) * 4) as usize;
                    over(&mut self.px[i..i + 4], c.premul(cov));
                }
            }
        }
    }

    /// Anti-aliased rounded-rectangle outline `width` pixels wide, drawn inside `r`.
    pub fn stroke_round_rect(&mut self, r: Rect, radius: i32, width: i32, c: Rgba) {
        let inner = r.inset(width);
        let ro = radius as f32;
        let ri = (radius - width).max(0) as f32;
        let area = r.intersect(&self.clip);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                // Skip the interior quickly.
                if x >= inner.x + radius
                    && x < inner.right() - radius
                    && y >= inner.y
                    && y < inner.bottom()
                {
                    continue;
                }
                let co = Self::rr_cov(&r, ro, x, y);
                let ci = if inner.is_empty() {
                    0
                } else {
                    Self::rr_cov(&inner, ri, x, y)
                };
                let cov = co.saturating_sub(ci);
                if cov > 0 {
                    let i = ((y * self.w + x) * 4) as usize;
                    over(&mut self.px[i..i + 4], c.premul(cov));
                }
            }
        }
    }

    /// Anti-aliased filled circle.
    pub fn fill_circle(&mut self, cx: i32, cy: i32, radius: i32, c: Rgba) {
        let r = Rect::new(cx - radius, cy - radius, 2 * radius, 2 * radius);
        self.fill_round_rect(r, radius, c);
    }

    /// Blends an 8-bit coverage mask (`w`×`h`) tinted with `c`, top-left at (`x`, `y`).
    pub fn blit_mask(&mut self, x: i32, y: i32, w: u32, h: u32, mask: &[u8], c: Rgba) {
        let dst = Rect::new(x, y, w as i32, h as i32).intersect(&self.clip);
        for yy in dst.y..dst.bottom() {
            let my = (yy - y) as usize;
            for xx in dst.x..dst.right() {
                let cov = mask[my * w as usize + (xx - x) as usize] as u32;
                if cov > 0 {
                    let i = ((yy * self.w + xx) * 4) as usize;
                    over(&mut self.px[i..i + 4], c.premul(cov));
                }
            }
        }
    }

    /// Blends a run-length coded 4-bit coverage mask (`w`×`h`, `build.rs` `rle_encode`) tinted
    /// with `c`, top-left at (`x`, `y`). Solid runs of an opaque colour are plain stores.
    pub fn blit_rle(&mut self, x: i32, y: i32, w: u32, h: u32, rle: &[u8], c: Rgba) {
        let clip = self.clip.intersect(&Rect::new(x, y, w as i32, h as i32));
        if clip.is_empty() {
            return;
        }
        let solid = c.premul(255);
        let mut i = 0;
        for yy in y..y + h as i32 {
            if yy >= clip.bottom() {
                return;
            }
            let draw = yy >= clip.y;
            let row = (yy * self.w) as usize;
            let mut xx = x;
            let end = x + w as i32;
            while xx < end && i < rle.len() {
                let op = rle[i];
                i += 1;
                match op {
                    0x00..=0x3f => xx += op as i32 + 1,
                    0x40..=0x7f => {
                        let n = (op - 0x3f) as i32;
                        if draw {
                            for px in xx.max(clip.x)..(xx + n).min(clip.right()) {
                                let k = (row + px as usize) * 4;
                                over(&mut self.px[k..k + 4], solid);
                            }
                        }
                        xx += n;
                    }
                    _ => {
                        let n = (op - 0x7f) as usize;
                        if draw {
                            for j in 0..n {
                                let px = xx + j as i32;
                                if px >= clip.x && px < clip.right() {
                                    let k = (row + px as usize) * 4;
                                    let v = rle[i + j / 2] >> (4 - 4 * (j % 2)) & 15;
                                    over(&mut self.px[k..k + 4], c.premul(v as u32 * 17));
                                }
                            }
                        }
                        i += n.div_ceil(2);
                        xx += n as i32;
                    }
                }
            }
        }
    }

    /// Fills `r` with hazard tape: stripes of `a` and `b`, each `stripe` wide, running at 135°
    /// across `frame` as CSS `repeating-linear-gradient(135deg, a 0 s, b s 2s)` lays them out on
    /// an element covering `frame`. Stripe edges are anti-aliased over one pixel.
    pub fn fill_stripes(&mut self, r: Rect, frame: Rect, stripe: i32, a: Rgba, b: Rgba) {
        let area = r.intersect(&self.clip);
        if area.is_empty() || stripe <= 0 {
            return;
        }
        let s = std::f32::consts::FRAC_1_SQRT_2;
        // The gradient line runs through the frame's centre, from corner to corner.
        let len = (frame.w as f32 + frame.h as f32) * s;
        let cx = frame.x as f32 + frame.w as f32 / 2.0;
        let cy = frame.y as f32 + frame.h as f32 / 2.0;
        let period = 2.0 * stripe as f32;
        let pa = a.premul(255);
        let pb = b.premul(255);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let t = ((x as f32 + 0.5 - cx) + (y as f32 + 0.5 - cy)) * s + len / 2.0;
                let f = t.rem_euclid(period);
                // Distance into stripe a (positive) or b (negative), in pixels.
                let d = if f < stripe as f32 {
                    (f).min(stripe as f32 - f)
                } else {
                    -((f - stripe as f32).min(period - f))
                };
                let cov_a = (d + 0.5).clamp(0.0, 1.0);
                let px = [0, 1, 2, 3]
                    .map(|k| (pa[k] as f32 * cov_a + pb[k] as f32 * (1.0 - cov_a) + 0.5) as u8);
                let i = ((y * self.w + x) * 4) as usize;
                self.px[i..i + 4].copy_from_slice(&px);
            }
        }
    }

    /// The premultiplied pixel at (`x`, `y`).
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * self.w + x) * 4) as usize;
        [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
    }

    /// The buffer as a tiny-skia pixmap (menu screens only, PLAN §7 rule 4).
    pub fn pixmap(&mut self) -> tiny_skia::PixmapMut<'_> {
        tiny_skia::PixmapMut::from_bytes(&mut self.px, self.w as u32, self.h as u32)
            .expect("canvas size")
    }
}

/// Frame buffer pixel formats the GOP overlay accepts (`fbdev.ini`, research §Display).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    /// 32 bits, bytes B, G, R, A in memory (little-endian ARGB).
    Argb8888,
    /// 16 bits, 4 per channel.
    Argb4444,
    /// 16 bits, 1-bit alpha.
    Argb1555,
}

impl PixelFormat {
    /// Bytes per pixel.
    pub fn bpp(self) -> usize {
        match self {
            PixelFormat::Argb8888 => 4,
            _ => 2,
        }
    }

    /// Converts `r` of the scene into `dst` (a frame buffer with `stride` bytes per row),
    /// un-premultiplying alpha. The overlay's blend mode is to confirm in Phase 0; straight alpha
    /// is what the stock FlyThings UI writes.
    pub fn convert(self, scene: &Canvas, r: Rect, dst: &mut [u8], stride: usize) {
        let r = r.intersect(&Rect::new(0, 0, scene.w, scene.h));
        let bpp = self.bpp();
        // Most of the screen is flat: a pixel like the one before it is not worked out again.
        let mut last = [0; 4];
        let mut out = self.pack(last);
        for y in r.y..r.bottom() {
            let src = ((y * scene.w + r.x) * 4) as usize;
            let d0 = y as usize * stride + r.x as usize * bpp;
            let row = &mut dst[d0..d0 + r.w as usize * bpp];
            for (s, d) in scene.px[src..src + (r.w * 4) as usize]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(row.chunks_exact_mut(bpp))
            {
                if u32::from_ne_bytes(*s) != u32::from_ne_bytes(last) {
                    last = *s;
                    out = self.pack(last);
                }
                // Byte by byte: a slice copy of this length is a call to memcpy per pixel in
                // the size-optimised camera build.
                d[0] = out[0];
                d[1] = out[1];
                if let [_, _, d2, d3] = d {
                    *d2 = out[2];
                    *d3 = out[3];
                }
            }
        }
    }

    /// A premultiplied scene pixel in this format; the 16-bit ones use the first two bytes.
    fn pack(self, px: [u8; 4]) -> [u8; 4] {
        let [cr, cg, cb, a] = unpremul(px);
        let v = match self {
            PixelFormat::Argb8888 => return [cb, cg, cr, a],
            PixelFormat::Argb4444 => (q4(a) << 12) | (q4(cr) << 8) | (q4(cg) << 4) | q4(cb),
            PixelFormat::Argb1555 => {
                (u16::from(a >= 128) << 15) | (q5(cr) << 10) | (q5(cg) << 5) | q5(cb)
            }
        };
        let [lo, hi] = v.to_le_bytes();
        [lo, hi, 0, 0]
    }

    /// Reads one frame-buffer pixel back as straight RGBA8888 (simulator and tests).
    pub fn read(self, src: &[u8]) -> [u8; 4] {
        match self {
            PixelFormat::Argb8888 => [src[2], src[1], src[0], src[3]],
            PixelFormat::Argb4444 => {
                let v = u16::from_le_bytes([src[0], src[1]]);
                let e = |n: u16| ((n & 0xf) * 17) as u8;
                [e(v >> 8), e(v >> 4), e(v), e(v >> 12)]
            }
            PixelFormat::Argb1555 => {
                let v = u16::from_le_bytes([src[0], src[1]]);
                let e = |n: u16| (((n & 0x1f) * 255 + 15) / 31) as u8;
                [
                    e(v >> 10),
                    e(v >> 5),
                    e(v),
                    if v & 0x8000 != 0 { 255 } else { 0 },
                ]
            }
        }
    }
}

fn unpremul(p: [u8; 4]) -> [u8; 4] {
    let a = p[3] as u32;
    match a {
        0 => [0, 0, 0, 0],
        255 => p,
        _ => {
            let f = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
            [f(p[0]), f(p[1]), f(p[2]), p[3]]
        }
    }
}

fn q4(v: u8) -> u16 {
    ((v as u16 * 15 + 127) / 255) & 0xf
}

fn q5(v: u8) -> u16 {
    ((v as u16 * 31 + 127) / 255) & 0x1f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_ops() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
        assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
        assert!(a.intersect(&Rect::new(20, 20, 1, 1)).is_empty());
    }

    #[test]
    fn round_rect_is_solid_inside_and_clear_outside_corner() {
        let mut c = Canvas::new(40, 40);
        c.fill_round_rect(Rect::new(0, 0, 40, 40), 10, Rgba::hex(0x121318));
        assert_eq!(c.pixel(20, 20), [0x12, 0x13, 0x18, 255]);
        assert_eq!(c.pixel(0, 0)[3], 0);
        let edge = c.pixel(3, 2)[3];
        assert!(edge > 0 && edge < 255, "anti-aliased corner, got {edge}");
    }

    #[test]
    fn clip_limits_drawing() {
        let mut c = Canvas::new(10, 10);
        c.set_clip(Rect::new(0, 0, 5, 10));
        c.fill_rect(Rect::new(0, 0, 10, 10), Rgba::hex(0xffffff));
        assert_eq!(c.pixel(4, 0)[3], 255);
        assert_eq!(c.pixel(5, 0)[3], 0);
    }

    #[test]
    fn formats_round_trip() {
        let mut c = Canvas::new(2, 1);
        c.clear(Rect::new(0, 0, 1, 1), Rgba::hex(0xe5484d));
        for f in [
            PixelFormat::Argb8888,
            PixelFormat::Argb4444,
            PixelFormat::Argb1555,
        ] {
            let mut buf = vec![0u8; 2 * f.bpp()];
            f.convert(&c, Rect::new(0, 0, 2, 1), &mut buf, 2 * f.bpp());
            let p = f.read(&buf[..f.bpp()]);
            assert!(
                (p[0] as i32 - 0xe5).abs() <= 9 && p[3] == 255,
                "{f:?} {p:?}"
            );
            assert_eq!(
                f.read(&buf[f.bpp()..])[3],
                0,
                "{f:?} transparent stays transparent"
            );
        }
        // Every pixel its own colour, however the one before it looked: runs, and runs across
        // the end of a row.
        let mut c = Canvas::new(5, 2);
        let colours = [
            0xffffff, 0xffffff, 0xe5484d, 0xe5484d, 0x112233, 0x112233, 0x112233, 0xffffff, 0, 0,
        ];
        for (i, rgb) in colours.iter().enumerate() {
            c.clear(Rect::new(i as i32 % 5, i as i32 / 5, 1, 1), Rgba::hex(*rgb));
        }
        for f in [
            PixelFormat::Argb8888,
            PixelFormat::Argb4444,
            PixelFormat::Argb1555,
        ] {
            let b = f.bpp();
            let mut whole = vec![0u8; 12 * b];
            f.convert(&c, Rect::new(0, 0, 5, 2), &mut whole, 6 * b);
            for (i, rgb) in colours.iter().enumerate() {
                let at = (i / 5 * 6 + i % 5) * b;
                let p = f.read(&whole[at..at + b]);
                for (k, v) in p[..3].iter().enumerate() {
                    let want = (rgb >> (16 - 8 * k)) as u8;
                    assert!(
                        v.abs_diff(want) <= 9,
                        "{f:?} pixel {i}: {p:?}, not {rgb:06x}"
                    );
                }
            }
            assert!(whole[5 * b..6 * b].iter().all(|v| *v == 0), "past the row");
        }
        let mut c = Canvas::new(2, 1);
        c.clear(Rect::new(0, 0, 1, 1), Rgba::hex(0xe5484d));
        let mut buf = [0u8; 2];
        PixelFormat::Argb4444.convert(&c, Rect::new(0, 0, 1, 1), &mut buf, 4);
        assert_eq!(u16::from_le_bytes(buf), 0xfd45);
    }
}
