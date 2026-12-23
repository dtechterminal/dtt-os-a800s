//! Retained widgets and the compositor that redraws only what changed (PLAN §7 rule 2).
//!
//! A screen describes itself as a list of [`Widget`]s. The compositor compares it with the
//! previous list: only rectangles of widgets that appeared, disappeared or changed are damaged.
//! Overlay screens (driving) redraw just the damaged rectangles, clipped, with our own blitter.
//! Menu screens use tiny-skia shapes and are redrawn whole when anything changed, but only the
//! damaged rectangles are sent to the frame buffer.

use std::collections::HashMap;

use crate::assets::{Font, Icon};
use crate::gfx::{Canvas, Rect, Rgba};
use crate::text;

/// Horizontal text alignment inside a widget's rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    /// Left edge.
    Left,
    /// Centred.
    Center,
    /// Right edge.
    Right,
}

/// What a widget draws.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Solid rounded rectangle (pills, banners): our blitter.
    Fill {
        /// Colour.
        color: Rgba,
        /// Corner radius.
        radius: i32,
    },
    /// Rounded outline (the rear picture-in-picture frame).
    Frame {
        /// Colour.
        color: Rgba,
        /// Line width.
        width: i32,
        /// Corner radius.
        radius: i32,
    },
    /// Filled circle (the REC dot), centred in the rectangle.
    Dot {
        /// Colour.
        color: Rgba,
    },
    /// One line of text, vertically centred on its capital height.
    Text {
        /// Style.
        font: Font,
        /// Colour.
        color: Rgba,
        /// Content.
        text: String,
        /// Alignment.
        align: Align,
    },
    /// Text with an explicit baseline (multi-line blocks).
    TextAt {
        /// Style.
        font: Font,
        /// Colour.
        color: Rgba,
        /// Content.
        text: String,
        /// Baseline y.
        baseline: i32,
        /// Alignment.
        align: Align,
    },
    /// Icon centred in the rectangle.
    Icon {
        /// Icon.
        icon: Icon,
        /// Pixel size.
        size: u32,
        /// Colour.
        color: Rgba,
    },
    /// QR code (black on white with its quiet zone), as large as fits with whole-pixel modules.
    Qr {
        /// Payload.
        payload: String,
    },
    /// One line of text with an explicit pen position and baseline; the widget's rectangle only
    /// bounds the ink (Two dots layouts, `dots::run`).
    Run {
        /// Style.
        font: Font,
        /// Colour.
        color: Rgba,
        /// Content.
        text: String,
        /// Pen x.
        x: i32,
        /// Baseline y.
        baseline: i32,
    },
    /// Hazard tape: diagonal stripes of `a` and `b`, `stripe` pixels each, at 135° (CSS
    /// `repeating-linear-gradient(135deg, a 0 s, b s 2s)` over the whole screen), clipped to the
    /// widget's rectangle.
    Hazard {
        /// First stripe.
        a: Rgba,
        /// Second stripe.
        b: Rgba,
        /// Stripe width.
        stripe: i32,
    },
    /// QR code in a white square with square corners and a `quiet` margin, modules as large as
    /// fit in whole pixels (Two dots pages).
    QrSquare {
        /// Payload.
        payload: String,
        /// Quiet margin inside the square.
        quiet: i32,
    },
    /// The owner's start picture ([`crate::startpic`], [`Compositor::set_picture`]), full
    /// screen, by its checksum.
    Picture(u32),
    /// The map set with [`Compositor::set_map`] (the map), top-left at the rectangle's.
    /// `stamp` changes when the picture does, so the compositor redraws it.
    Map {
        /// Which picture.
        stamp: u64,
    },
    /// Rounded rectangle drawn by tiny-skia (menu screens only).
    Shape {
        /// Colour.
        color: Rgba,
        /// Corner radius.
        radius: i32,
    },
}

/// A positioned drawing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Widget {
    /// Bounds; everything the widget draws stays inside.
    pub rect: Rect,
    /// Content.
    pub kind: Kind,
}

impl Widget {
    /// Shorthand constructor.
    pub fn new(rect: Rect, kind: Kind) -> Widget {
        Widget { rect, kind }
    }
}

/// Redraw counters (simulation measurements).
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Frames that changed at least one pixel.
    pub frames: u64,
    /// Compositions that found nothing to do.
    pub skipped: u64,
    /// Pixels sent to the frame buffer.
    pub pixels: u64,
    /// Full-screen frames.
    pub full_frames: u64,
}

/// An opaque RGBA picture a [`Kind::Map`] widget shows.
#[derive(Debug, Default)]
pub struct Picture {
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
    /// `w * h * 4` bytes, alpha 255.
    pub px: Vec<u8>,
}

/// Damage tracking and drawing.
#[derive(Default)]
pub struct Compositor {
    prev: Vec<Widget>,
    prev_bg: Option<Rgba>,
    qr: Option<(String, qrcodegen::QrCode)>,
    picture: Option<crate::startpic::StartPicture>,
    map: Option<std::rc::Rc<Picture>>,
    /// Counters.
    pub stats: Stats,
}

/// Joins rectangles that overlap or nearly touch, where that does not add much area.
pub(crate) fn merge(mut rects: Vec<Rect>) -> Vec<Rect> {
    rects.retain(|r| !r.is_empty());
    let mut changed = true;
    while changed {
        changed = false;
        'outer: for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                let a = rects[i];
                let b = rects[j];
                let u = a.union(&b);
                if a.inset(-8).overlaps(&b) && u.area() <= (a.area() + b.area()) * 3 / 2 {
                    rects[i] = u;
                    rects.swap_remove(j);
                    changed = true;
                    break 'outer;
                }
            }
        }
    }
    rects
}

impl Compositor {
    /// The picture [`Kind::Picture`] draws; `None` frees it.
    pub fn set_picture(&mut self, p: Option<crate::startpic::StartPicture>) {
        self.picture = p;
    }

    /// Its checksum.
    pub fn picture(&self) -> Option<u32> {
        self.picture.as_ref().map(|p| p.crc)
    }

    /// The map [`Kind::Map`] widgets draw (`None` frees it).
    pub fn set_map(&mut self, p: Option<std::rc::Rc<Picture>>) {
        self.map = p;
    }

    /// Forgets the previous frame, so the next composition redraws everything.
    pub fn invalidate(&mut self) {
        self.prev.clear();
        self.prev_bg = None;
    }

    /// Draws `widgets` over background `bg` and returns the damaged rectangles (empty if nothing
    /// changed). `full` selects whole-scene redraws (screens with tiny-skia shapes).
    pub fn compose(
        &mut self,
        c: &mut Canvas,
        bg: Rgba,
        widgets: Vec<Widget>,
        full: bool,
    ) -> Vec<Rect> {
        let screen = Rect::new(0, 0, c.w, c.h);
        let damage = if self.prev_bg != Some(bg) {
            vec![screen]
        } else {
            let mut count: HashMap<&Widget, i32> = HashMap::new();
            for w in &self.prev {
                *count.entry(w).or_default() += 1;
            }
            let mut added = Vec::new();
            for w in &widgets {
                match count.get_mut(w) {
                    Some(n) if *n > 0 => *n -= 1,
                    _ => added.push(w.rect),
                }
            }
            let mut rects: Vec<Rect> = added;
            for (w, n) in count {
                if n > 0 {
                    rects.push(w.rect);
                }
            }
            merge(rects.into_iter().map(|r| r.intersect(&screen)).collect())
        };
        if damage.is_empty() {
            self.stats.skipped += 1;
            self.prev = widgets;
            return damage;
        }
        if full || damage.contains(&screen) {
            c.reset_clip();
            c.clear(screen, bg);
            for w in &widgets {
                self.draw(c, w);
            }
        } else {
            for r in &damage {
                c.set_clip(*r);
                c.clear(*r, bg);
                for w in widgets.iter().filter(|w| w.rect.overlaps(r)) {
                    self.draw(c, w);
                }
            }
            c.reset_clip();
        }
        self.stats.frames += 1;
        if damage.contains(&screen) {
            self.stats.full_frames += 1;
        }
        self.stats.pixels += damage.iter().map(|r| r.area() as u64).sum::<u64>();
        self.prev = widgets;
        self.prev_bg = Some(bg);
        damage
    }

    fn draw(&mut self, c: &mut Canvas, w: &Widget) {
        let r = w.rect;
        match &w.kind {
            Kind::Fill { color, radius } => c.fill_round_rect(r, *radius, *color),
            Kind::Frame {
                color,
                width,
                radius,
            } => c.stroke_round_rect(r, *radius, *width, *color),
            Kind::Dot { color } => {
                let rad = r.w.min(r.h) / 2;
                c.fill_circle(r.x + r.w / 2, r.y + r.h / 2, rad, *color)
            }
            Kind::Text {
                font,
                color,
                text: s,
                align,
            } => {
                let baseline = r.y + (r.h + text::cap_height(*font)) / 2;
                draw_aligned(c, *font, r, baseline, s, *color, *align);
            }
            Kind::TextAt {
                font,
                color,
                text: s,
                baseline,
                align,
            } => {
                draw_aligned(c, *font, r, *baseline, s, *color, *align);
            }
            Kind::Icon { icon, size, color } => {
                if let Some((s, bm)) = icon.bitmap(*size) {
                    let x = r.x + (r.w - s as i32) / 2;
                    let y = r.y + (r.h - s as i32) / 2;
                    c.blit_mask(x, y, s, s, bm, *color);
                }
            }
            Kind::Qr { payload } => self.draw_qr(c, r, payload),
            Kind::Run {
                font,
                color,
                text: s,
                x,
                baseline,
            } => {
                text::draw(c, *font, *x, *baseline, s, *color);
            }
            Kind::Hazard { a, b, stripe } => c.fill_stripes(r, Rect::screen(), *stripe, *a, *b),
            Kind::QrSquare { payload, quiet } => self.draw_qr_square(c, r, payload, *quiet),
            Kind::Picture(crc) => {
                if let Some(p) = self.picture.as_ref().filter(|p| p.crc == *crc) {
                    p.draw(c);
                }
            }
            Kind::Map { .. } => {
                if let Some(p) = &self.map {
                    c.blit_opaque(r.x, r.y, p.w, p.h, &p.px);
                }
            }
            Kind::Shape { color, radius } => {
                let clip = c.clip();
                let mut pm = c.pixmap();
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(color.0, color.1, color.2, color.3);
                paint.anti_alias = true;
                let rr = tiny_skia::Rect::from_xywh(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
                if let Some(path) = rr.and_then(|rr| round_rect_path(rr, *radius as f32)) {
                    // Shapes are only used on whole-screen redraws, so the clip is the screen.
                    debug_assert_eq!(clip, Rect::new(0, 0, pm.width() as i32, pm.height() as i32));
                    pm.fill_path(
                        &path,
                        &paint,
                        tiny_skia::FillRule::Winding,
                        tiny_skia::Transform::identity(),
                        None,
                    );
                }
            }
        }
    }

    fn encode_qr(&mut self, payload: &str) {
        if self.qr.as_ref().is_none_or(|(p, _)| p != payload) {
            let code = qrcodegen::QrCode::encode_text(payload, qrcodegen::QrCodeEcc::Medium)
                .or_else(|_| qrcodegen::QrCode::encode_text(payload, qrcodegen::QrCodeEcc::Low));
            self.qr = code.ok().map(|q| (payload.to_string(), q));
        }
    }

    fn draw_qr_square(&mut self, c: &mut Canvas, r: Rect, payload: &str, quiet: i32) {
        self.encode_qr(payload);
        c.fill_rect(r, Rgba::hex(0xffffff));
        let Some((_, q)) = &self.qr else { return };
        let n = q.size();
        let inner = r.inset(quiet);
        let scale = (inner.w.min(inner.h) / n).max(1);
        Self::modules(c, q, inner, scale);
    }

    fn draw_qr(&mut self, c: &mut Canvas, r: Rect, payload: &str) {
        self.encode_qr(payload);
        c.fill_round_rect(r, 12, Rgba::hex(0xffffff));
        let Some((_, q)) = &self.qr else { return };
        let n = q.size();
        let quiet = 4;
        let scale = (r.w.min(r.h) / (n + 2 * quiet)).max(1);
        Self::modules(c, q, r, scale);
    }

    /// Dark modules of `q` at `scale` pixels each, centred in `r`.
    fn modules(c: &mut Canvas, q: &qrcodegen::QrCode, r: Rect, scale: i32) {
        let n = q.size();
        let total = scale * n;
        let ox = r.x + (r.w - total) / 2;
        let oy = r.y + (r.h - total) / 2;
        let black = Rgba::hex(0x000000);
        for y in 0..n {
            let mut x = 0;
            while x < n {
                if q.get_module(x, y) {
                    let start = x;
                    while x < n && q.get_module(x, y) {
                        x += 1;
                    }
                    c.clear(
                        Rect::new(
                            ox + start * scale,
                            oy + y * scale,
                            (x - start) * scale,
                            scale,
                        ),
                        black,
                    );
                } else {
                    x += 1;
                }
            }
        }
    }
}

fn draw_aligned(
    c: &mut Canvas,
    font: Font,
    r: Rect,
    baseline: i32,
    s: &str,
    color: Rgba,
    align: Align,
) {
    let w = text::measure(font, s);
    let x = match align {
        Align::Left => r.x,
        Align::Center => r.x + (r.w - w) / 2,
        Align::Right => r.right() - w,
    };
    text::draw(c, font, x, baseline, s, color);
}

fn round_rect_path(r: tiny_skia::Rect, rad: f32) -> Option<tiny_skia::Path> {
    let rad = rad.min(r.width() / 2.0).min(r.height() / 2.0);
    // Cubic approximation of a quarter circle.
    let k = rad * 0.552_284_8;
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(l + rad, t);
    pb.line_to(rt - rad, t);
    pb.cubic_to(rt - rad + k, t, rt, t + rad - k, rt, t + rad);
    pb.line_to(rt, b - rad);
    pb.cubic_to(rt, b - rad + k, rt - rad + k, b, rt - rad, b);
    pb.line_to(l + rad, b);
    pb.cubic_to(l + rad - k, b, l, b - rad + k, l, b - rad);
    pb.line_to(l, t + rad);
    pb.cubic_to(l, t + rad - k, l + rad - k, t, l + rad, t);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pill(x: i32, text: &str) -> Vec<Widget> {
        let r = Rect::new(x, 10, 100, 40);
        vec![
            Widget::new(
                r,
                Kind::Fill {
                    color: Rgba::hex(0x121318),
                    radius: 12,
                },
            ),
            Widget::new(
                r,
                Kind::Text {
                    font: Font::M22,
                    color: Rgba::hex(0xffffff),
                    text: text.into(),
                    align: Align::Center,
                },
            ),
        ]
    }

    #[test]
    fn only_changed_widgets_are_damaged() {
        let mut c = Canvas::new(896, 512);
        let mut comp = Compositor::default();
        let mut a = pill(0, "REC 00:00:01");
        a.extend(pill(300, "4K"));
        let d = comp.compose(&mut c, Rgba::CLEAR, a.clone(), false);
        assert_eq!(d, vec![Rect::new(0, 0, 896, 512)], "first frame is full");
        assert!(
            comp.compose(&mut c, Rgba::CLEAR, a.clone(), false)
                .is_empty(),
            "no change, no damage"
        );
        let mut b = pill(0, "REC 00:00:02");
        b.extend(pill(300, "4K"));
        let d = comp.compose(&mut c, Rgba::CLEAR, b, false);
        assert_eq!(d, vec![Rect::new(0, 10, 100, 40)]);
        assert_eq!(comp.stats.frames, 2);
        assert_eq!(comp.stats.skipped, 1);
    }

    #[test]
    fn partial_redraw_matches_full_redraw() {
        let mut a = pill(0, "REC 00:00:01");
        a.extend(pill(60, "overlap"));
        let mut b = pill(0, "REC 00:00:02");
        b.extend(pill(60, "overlap"));
        let mut c1 = Canvas::new(300, 100);
        let mut k1 = Compositor::default();
        k1.compose(&mut c1, Rgba::CLEAR, a, false);
        k1.compose(&mut c1, Rgba::CLEAR, b.clone(), false);
        let mut c2 = Canvas::new(300, 100);
        Compositor::default().compose(&mut c2, Rgba::CLEAR, b, false);
        assert!(c1.px == c2.px, "incremental frame equals a fresh frame");
    }

    #[test]
    fn qr_draws_dark_modules() {
        let mut c = Canvas::new(400, 400);
        let w = vec![Widget::new(
            Rect::new(0, 0, 400, 400),
            Kind::Qr {
                payload: "DTT1:test".into(),
            },
        )];
        Compositor::default().compose(&mut c, Rgba::hex(0x121318), w, true);
        let dark =
            c.px.as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[0] == 0 && p[3] == 255)
                .count();
        assert!(dark > 1000, "{dark}");
    }
}
