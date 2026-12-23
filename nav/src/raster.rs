//! A small software rasteriser for the map: flat polygons and anti-aliased thick lines on an
//! opaque RGBA8888 buffer. No allocation per primitive beyond the polygon's edge list, no
//! gradients, no curves: the work is proportional to the pixels covered.

/// An opaque colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// From `0xRRGGBB`.
    pub const fn hex(v: u32) -> Rgb {
        Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
}

/// The picture being drawn: `w × h` pixels of R, G, B, 255.
pub struct Canvas<'a> {
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
    /// `w * h * 4` bytes.
    pub px: &'a mut [u8],
    edges: Vec<PolyEdge>,
    xs: Vec<f32>,
}

#[derive(Clone, Copy)]
struct PolyEdge {
    y0: i32,
    y1: i32,
    x: f32,
    dx: f32,
}

impl<'a> Canvas<'a> {
    /// Wraps a buffer of `w * h * 4` bytes.
    pub fn new(w: i32, h: i32, px: &'a mut [u8]) -> Canvas<'a> {
        assert_eq!(px.len(), (w * h * 4) as usize);
        Canvas {
            w,
            h,
            px,
            edges: Vec::new(),
            xs: Vec::new(),
        }
    }

    /// Fills everything.
    pub fn clear(&mut self, c: Rgb) {
        for p in self.px.as_chunks_mut::<4>().0 {
            p.copy_from_slice(&[c.0, c.1, c.2, 255]);
        }
    }

    #[inline]
    fn span(&mut self, y: i32, x0: i32, x1: i32, c: Rgb) {
        // x0..x1 exclusive, already inside the canvas.
        let row = (y * self.w) as usize * 4;
        for p in self.px[row + x0 as usize * 4..row + x1 as usize * 4]
            .as_chunks_mut::<4>()
            .0
        {
            p[0] = c.0;
            p[1] = c.1;
            p[2] = c.2;
        }
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, c: Rgb, a: u32) {
        // a in 0..=256
        let i = ((y * self.w + x) * 4) as usize;
        let p = &mut self.px[i..i + 3];
        p[0] = ((u32::from(p[0]) * (256 - a) + u32::from(c.0) * a) >> 8) as u8;
        p[1] = ((u32::from(p[1]) * (256 - a) + u32::from(c.1) * a) >> 8) as u8;
        p[2] = ((u32::from(p[2]) * (256 - a) + u32::from(c.2) * a) >> 8) as u8;
    }

    /// Fills a polygon (even-odd), sampling at pixel centres. Not anti-aliased: map areas are
    /// large and flat, and their edges mostly lie under roads or shores.
    pub fn polygon(&mut self, pts: &[[f32; 2]], c: Rgb) {
        if pts.len() < 3 {
            return;
        }
        self.edges.clear();
        let (mut top, mut bottom) = (i32::MAX, i32::MIN);
        for i in 0..pts.len() {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            let (a, b) = if a[1] <= b[1] { (a, b) } else { (b, a) };
            // Rows whose centre y + 0.5 lies in [a.y, b.y).
            let y0 = (a[1] - 0.5).ceil().max(0.0) as i32;
            let y1 = ((b[1] - 0.5).ceil() as i32).min(self.h);
            if y0 >= y1 {
                continue;
            }
            let dx = (b[0] - a[0]) / (b[1] - a[1]);
            self.edges.push(PolyEdge {
                y0,
                y1,
                x: a[0] + (y0 as f32 + 0.5 - a[1]) * dx,
                dx,
            });
            top = top.min(y0);
            bottom = bottom.max(y1);
        }
        if self.edges.is_empty() {
            return;
        }
        self.edges.sort_unstable_by_key(|e| e.y0);
        let mut edges = std::mem::take(&mut self.edges);
        let mut xs = std::mem::take(&mut self.xs);
        let mut next = 0;
        let mut active: Vec<usize> = Vec::new();
        for y in top..bottom {
            while next < edges.len() && edges[next].y0 <= y {
                active.push(next);
                next += 1;
            }
            active.retain(|&i| edges[i].y1 > y);
            xs.clear();
            for &i in &active {
                xs.push(edges[i].x);
                edges[i].x += edges[i].dx;
            }
            xs.sort_unstable_by(f32::total_cmp);
            for pair in xs.as_chunks::<2>().0.iter() {
                let x0 = ((pair[0] - 0.5).ceil().max(0.0)) as i32;
                let x1 = ((pair[1] - 0.5).ceil() as i32).min(self.w);
                if x0 < x1 {
                    self.span(y, x0, x1, c);
                }
            }
        }
        edges.clear();
        self.edges = edges;
        self.xs = xs;
    }

    /// A line of half-width `r` pixels with round ends, anti-aliased by distance to its
    /// centre line.
    pub fn line(&mut self, a: [f32; 2], b: [f32; 2], r: f32, c: Rgb) {
        let pad = r + 1.0;
        let (minx, maxx) = (a[0].min(b[0]) - pad, a[0].max(b[0]) + pad);
        let (miny, maxy) = (a[1].min(b[1]) - pad, a[1].max(b[1]) + pad);
        if maxx < 0.0 || maxy < 0.0 || minx >= self.w as f32 || miny >= self.h as f32 {
            return;
        }
        let y0 = miny.floor().max(0.0) as i32;
        let y1 = (maxy.ceil() as i32).min(self.h - 1);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l2 = dx * dx + dy * dy;
        let inv_l2 = if l2 > 0.0 { 1.0 / l2 } else { 0.0 };
        let len = l2.sqrt();
        // On a row, the band around the centre line is this wide either side of the line's x.
        // (A level line has no such band: its rows are scanned across the whole box.)
        let steep = dy.abs() > 0.01;
        let half_span = if steep {
            pad * len / dy.abs() + 1.0
        } else {
            0.0
        };
        let inner = (r - 0.5).max(0.0);
        let (inner2, outer2) = (inner * inner, (r + 0.5) * (r + 0.5));
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            let (mut xa, mut xb) = (minx, maxx);
            if steep {
                let t = ((py - a[1]) / dy).clamp(0.0, 1.0);
                let xc = a[0] + t * dx;
                xa = xa.max(xc - half_span);
                xb = xb.min(xc + half_span);
            }
            let x0 = xa.floor().max(0.0) as i32;
            let x1 = (xb.ceil() as i32).min(self.w - 1);
            for x in x0..=x1 {
                let px = x as f32 + 0.5;
                let t = (((px - a[0]) * dx + (py - a[1]) * dy) * inv_l2).clamp(0.0, 1.0);
                let ex = px - (a[0] + t * dx);
                let ey = py - (a[1] + t * dy);
                let d2 = ex * ex + ey * ey;
                if d2 >= outer2 {
                    continue;
                }
                if d2 <= inner2 {
                    let i = ((y * self.w + x) * 4) as usize;
                    self.px[i] = c.0;
                    self.px[i + 1] = c.1;
                    self.px[i + 2] = c.2;
                } else {
                    let cov = r + 0.5 - d2.sqrt();
                    self.blend(x, y, c, (cov * 256.0) as u32);
                }
            }
        }
    }

    /// A run of lines.
    pub fn polyline(&mut self, pts: &[[f32; 2]], r: f32, c: Rgb) {
        for w in pts.windows(2) {
            self.line(w[0], w[1], r, c);
        }
    }

    /// A filled circle.
    pub fn disc(&mut self, at: [f32; 2], r: f32, c: Rgb) {
        self.line(at, at, r, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(px: &[u8], c: Rgb) -> usize {
        px.as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] == c.0 && p[1] == c.1 && p[2] == c.2)
            .count()
    }

    #[test]
    fn polygon_area_and_bounds() {
        let mut px = vec![0u8; 100 * 80 * 4];
        let mut c = Canvas::new(100, 80, &mut px);
        c.clear(Rgb(0, 0, 0));
        let red = Rgb(255, 0, 0);
        c.polygon(
            &[[10.0, 10.0], [50.0, 10.0], [50.0, 40.0], [10.0, 40.0]],
            red,
        );
        assert_eq!(count(c.px, red), 40 * 30);
        // Partly outside, and concave.
        c.clear(Rgb(0, 0, 0));
        c.polygon(
            &[
                [-20.0, -20.0],
                [200.0, -20.0],
                [200.0, 200.0],
                [-20.0, 200.0],
            ],
            red,
        );
        assert_eq!(count(c.px, red), 100 * 80);
        c.clear(Rgb(0, 0, 0));
        // A "U": the notch stays empty.
        c.polygon(
            &[
                [10.0, 10.0],
                [30.0, 10.0],
                [30.0, 50.0],
                [50.0, 50.0],
                [50.0, 10.0],
                [70.0, 10.0],
                [70.0, 70.0],
                [10.0, 70.0],
            ],
            red,
        );
        assert_eq!(count(c.px, red), 60 * 60 - 20 * 40);
        assert!(
            px.as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 0 || p[3] == 255)
        );
    }

    #[test]
    fn line_covers_its_width_in_every_direction() {
        for (a, b) in [
            ([20.0f32, 50.0f32], [180.0f32, 50.0f32]),
            ([100.0, 10.0], [100.0, 90.0]),
            ([20.0, 20.0], [180.0, 80.0]),
            ([180.0, 15.0], [30.0, 85.0]),
            ([60.0, 10.0], [70.0, 95.0]),
        ] {
            let mut px = vec![0u8; 200 * 100 * 4];
            let mut c = Canvas::new(200, 100, &mut px);
            c.clear(Rgb(0, 0, 0));
            c.line(a, b, 3.0, Rgb(255, 255, 255));
            // Coverage sums to about the capsule's area: 2r·len + πr².
            let sum: f64 = px
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| f64::from(p[0]) / 255.0)
                .sum();
            let len = f64::from(((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt());
            let want = 6.0 * len + std::f64::consts::PI * 9.0;
            assert!(
                (sum - want).abs() < want * 0.03,
                "{a:?}-{b:?}: {sum} vs {want}"
            );
        }
    }

    #[test]
    fn lines_off_the_canvas_are_safe() {
        let mut px = vec![0u8; 50 * 50 * 4];
        let mut c = Canvas::new(50, 50, &mut px);
        c.line([-100.0, -100.0], [200.0, 300.0], 5.0, Rgb(1, 2, 3));
        c.line([-10.0, 20.0], [-5.0, 30.0], 2.0, Rgb(1, 2, 3));
        c.line([1e9, 1e9], [-1e9, -1e9], 2.0, Rgb(1, 2, 3));
        c.line([f32::NAN, 0.0], [10.0, 10.0], 2.0, Rgb(1, 2, 3));
        c.polygon(&[[f32::NAN, 0.0], [10.0, 10.0], [0.0, 30.0]], Rgb(1, 2, 3));
        c.disc([25.0, 25.0], 4.0, Rgb(9, 9, 9));
        assert_eq!(c.px[(25 * 50 + 25) * 4], 9);
    }
}
