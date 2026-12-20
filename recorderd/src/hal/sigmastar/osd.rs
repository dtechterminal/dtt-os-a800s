//! The burned-in overlay, drawn on the CPU into ARGB4444 bitmaps for MI_RGN.
//!
//! Glyphs (Google Sans Flex) and the DTT lockup are rasterised at build time (`build.rs`);
//! here they are only composited. The look follows the Dots "Clean" render: a rounded black
//! card at the bottom left with the speed (big numerals, unit beside), a thin divider, then
//! the time over the date and, when on, the GPS position. The logo is a second card at the
//! bottom right. The render is drawn for 1080p; the 4K front uses the same layout at twice
//! the size ([`Scale`]).
//!
//! Background ([`Background`]): `Translucent` is black at 10/15 alpha (Dots), `Solid` is
//! opaque, `None` drops the card and gives the text a thin dark outline instead.
//!
//! The stamp's speed sits right-aligned in a cell with room for three digits, so the stamp
//! keeps its width at any speed. It changes with every GPS fix; [`StampPainter`] then redraws
//! only that cell, the rest only when the time, date or position changes (once a second).
//!
//! The performance card ([`PerfPainter`], [`crate::perfcard`]) is a third card, at the top
//! left, in the same look. Its speed, timer and delta change at the GNSS rate; only their
//! cells are redrawn then ([`PerfPainter::paint`]), the rest only when the state changes.

use crate::hal::{Background, BurnIn, DateStyle, OverlayFrame};
use crate::perfcard::{Card, CardKind, Tone};
use crate::timefmt::unix_to_local;

/// A pre-rendered glyph (8-bit coverage in [`BLOB`]).
#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    /// Character.
    pub ch: char,
    /// Bitmap width.
    pub w: u32,
    /// Bitmap height.
    pub h: u32,
    /// Left bearing from the pen.
    pub left: i32,
    /// Top from the baseline (negative = above).
    pub top: i32,
    /// Advance.
    pub advance: u32,
    /// Offset into [`BLOB`].
    pub off: usize,
}

/// A face at one size.
#[derive(Debug)]
pub struct Face {
    /// Pixel size.
    pub px: u32,
    /// Ascent (pixels above the baseline).
    pub ascent: i32,
    /// Descent (negative).
    pub descent: i32,
    /// Widest digit advance (tabular figures, so numbers do not jitter).
    pub digit_advance: u32,
    /// Glyphs.
    pub glyphs: &'static [Glyph],
}

/// The DTT mark at one size.
#[derive(Debug)]
pub struct Mark {
    /// Square size.
    pub size: u32,
    /// Offset into [`BLOB`].
    pub off: usize,
}

include!(concat!(env!("OUT_DIR"), "/osd.rs"));

/// An ARGB4444 bitmap (what MI_RGN takes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    /// Width (a multiple of 16).
    pub w: u32,
    /// Height (even).
    pub h: u32,
    /// Pixels, row by row.
    pub px: Vec<u16>,
}

/// Output size of the stream the overlay goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    /// 1080p (rear, and the design's own size).
    Fhd,
    /// 2160p (front): twice the size.
    Uhd,
}

impl Scale {
    fn k(self) -> u32 {
        match self {
            Self::Fhd => 1,
            Self::Uhd => 2,
        }
    }
    fn speed(self) -> &'static Face {
        match self {
            Self::Fhd => &SPEED_1080,
            Self::Uhd => &SPEED_4K,
        }
    }
    fn time(self) -> &'static Face {
        match self {
            Self::Fhd => &TIME_1080,
            Self::Uhd => &TIME_4K,
        }
    }
    fn small(self) -> &'static Face {
        match self {
            Self::Fhd => &SMALL_1080,
            Self::Uhd => &SMALL_4K,
        }
    }
    fn word(self) -> (&'static Face, &'static Face) {
        match self {
            Self::Fhd => (&WORD_BOLD_1080, &WORD_REG_1080),
            Self::Uhd => (&WORD_BOLD_4K, &WORD_REG_4K),
        }
    }
    fn mark(self) -> &'static Mark {
        match self {
            Self::Fhd => &MARK_1080,
            Self::Uhd => &MARK_4K,
        }
    }
    /// Distance of the cards from the frame edges (Dots: 56 px left, 52 px bottom at 1080p).
    pub fn margin(self) -> (u32, u32) {
        (56 * self.k(), 52 * self.k())
    }
}

const WHITE: [u8; 3] = [0xf9, 0xfa, 0xfa];
const GREY: [u8; 3] = [0xc4, 0xc8, 0xd0];
const BLUE: [u8; 3] = [0x47, 0x97, 0xff];
// The Performance state colours (API.md §17.4), as the shell's Timing screens have them.
const AMBER: [u8; 3] = [0xff, 0xbb, 0x22];
const GREEN: [u8; 3] = [0x33, 0xdd, 0x99];
const STATE_BLUE: [u8; 3] = [0x66, 0xaa, 0xff];
const RED: [u8; 3] = [0xee, 0x44, 0x44];

fn tone(t: Tone) -> [u8; 3] {
    match t {
        Tone::White => WHITE,
        Tone::Grey => GREY,
        Tone::Amber => AMBER,
        Tone::Green => GREEN,
        Tone::Blue => STATE_BLUE,
        Tone::Red => RED,
    }
}

/// Straight-alpha RGBA canvas, composited "over".
struct Canvas {
    w: u32,
    h: u32,
    px: Vec<[u8; 4]>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            px: vec![[0; 4]; (w * h) as usize],
        }
    }

    fn over(&mut self, x: i32, y: i32, rgb: [u8; 3], a: u8) {
        if a == 0 || x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let d = &mut self.px[(y as u32 * self.w + x as u32) as usize];
        let sa = u32::from(a);
        let da = u32::from(d[3]);
        let oa = sa + da * (255 - sa) / 255;
        if oa == 0 {
            return;
        }
        for i in 0..3 {
            let c = (u32::from(rgb[i]) * sa + u32::from(d[i]) * da * (255 - sa) / 255) / oa;
            d[i] = c as u8;
        }
        d[3] = oa as u8;
    }

    /// A rounded rectangle of black at alpha `a`, anti-aliased corners.
    fn card(&mut self, a: u8, r: u32) {
        let (w, h, r) = (self.w as f32, self.h as f32, r as f32);
        for y in 0..self.h {
            for x in 0..self.w {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let cx = fx.clamp(r, w - r);
                let cy = fy.clamp(r, h - r);
                let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                self.over(x as i32, y as i32, [0, 0, 0], (cov * f32::from(a)) as u8);
            }
        }
    }

    fn into_argb4444(self) -> Bitmap {
        let px = self
            .px
            .iter()
            .map(|p| {
                let q = |v: u8| (u16::from(v) * 15 + 127) / 255;
                (q(p[3]) << 12) | (q(p[0]) << 8) | (q(p[1]) << 4) | q(p[2])
            })
            .collect();
        Bitmap {
            w: self.w,
            h: self.h,
            px,
        }
    }
}

/// A coverage layer (text before compositing, so the `None` style can outline it).
struct Layer {
    w: u32,
    h: u32,
    a: Vec<u8>,
    rgb: Vec<[u8; 3]>,
}

impl Layer {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            a: vec![0; (w * h) as usize],
            rgb: vec![[0; 3]; (w * h) as usize],
        }
    }

    fn put(&mut self, x: i32, y: i32, rgb: [u8; 3], a: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let i = (y as u32 * self.w + x as u32) as usize;
        if a > self.a[i] {
            self.a[i] = a;
            self.rgb[i] = rgb;
        }
    }

    fn coverage(&mut self, x0: i32, y0: i32, w: u32, h: u32, data: &[u8], rgb: [u8; 3]) {
        // Only the part of the glyph inside the layer (cells are drawn clipped).
        let (xa, xb) = ((-x0).max(0), (self.w as i32 - x0).min(w as i32));
        let (ya, yb) = ((-y0).max(0), (self.h as i32 - y0).min(h as i32));
        for y in ya..yb {
            for x in xa..xb {
                let a = data[(y as u32 * w + x as u32) as usize];
                self.put(x0 + x, y0 + y, rgb, a);
            }
        }
    }

    /// The layer dilated by `r` pixels (the outline of the `None` style).
    fn dilated(&self, r: i32) -> Vec<u8> {
        let mut out = vec![0u8; self.a.len()];
        for y in 0..self.h as i32 {
            for x in 0..self.w as i32 {
                let mut m = 0u8;
                for dy in -r..=r {
                    for dx in -r..=r {
                        if dx * dx + dy * dy > r * r + r {
                            continue;
                        }
                        let (sx, sy) = (x + dx, y + dy);
                        if sx >= 0 && sy >= 0 && sx < self.w as i32 && sy < self.h as i32 {
                            m = m.max(self.a[(sy as u32 * self.w + sx as u32) as usize]);
                        }
                    }
                }
                out[(y as u32 * self.w + x as u32) as usize] = m;
            }
        }
        out
    }
}

fn glyph(face: &Face, ch: char) -> Option<&'static Glyph> {
    face.glyphs.iter().find(|g| g.ch == ch)
}

/// Advance of `ch`; digits use the widest digit (tabular).
fn advance(face: &Face, ch: char) -> u32 {
    if ch.is_ascii_digit() && face.digit_advance > 0 {
        face.digit_advance
    } else {
        glyph(face, ch).map_or(face.px / 3, |g| g.advance)
    }
}

fn text_width(face: &Face, s: &str) -> u32 {
    s.chars().map(|c| advance(face, c)).sum()
}

/// Draws `s` with its baseline at `y`, starting at `x`; returns the end x.
fn draw(layer: &mut Layer, face: &Face, s: &str, x: i32, y: i32, rgb: [u8; 3]) -> i32 {
    let mut pen = x;
    for ch in s.chars() {
        let adv = advance(face, ch) as i32;
        if let Some(g) = glyph(face, ch)
            && g.w > 0
        {
            // Centre digits in their tabular cell.
            let extra = if ch.is_ascii_digit() {
                (adv - g.advance as i32) / 2
            } else {
                0
            };
            let data = &BLOB[g.off..g.off + (g.w * g.h) as usize];
            layer.coverage(pen + extra + g.left, y + g.top, g.w, g.h, data, rgb);
        }
        pen += adv;
    }
    pen
}

/// Composites `layer` over a card in `style` and returns the bitmap. `radius` 0: a flat
/// inner cell of a card (the same pixels the card has away from its corners).
fn finish(layer: Layer, bg: Background, radius: u32, outline: i32) -> Bitmap {
    match bg {
        Background::Solid if radius == 0 => return flat_argb4444(&layer, 255),
        Background::Translucent if radius == 0 => return flat_argb4444(&layer, 170),
        _ => {}
    }
    let mut c = Canvas::new(layer.w, layer.h);
    match bg {
        Background::Solid => c.card(255, radius),
        Background::Translucent => c.card(170, radius),
        Background::None => {
            let d = layer.dilated(outline);
            for (i, a) in d.iter().enumerate() {
                let (x, y) = ((i as u32 % layer.w) as i32, (i as u32 / layer.w) as i32);
                c.over(x, y, [0, 0, 0], (u32::from(*a) * 200 / 255) as u8);
            }
        }
    }
    for (i, (a, rgb)) in layer.a.iter().zip(&layer.rgb).enumerate() {
        let (x, y) = ((i as u32 % layer.w) as i32, (i as u32 / layer.w) as i32);
        c.over(x, y, *rgb, *a);
    }
    c.into_argb4444()
}

/// [`finish`] for a flat inner cell: the layer over black at alpha `bg`, straight to
/// ARGB4444 with the same integer arithmetic as [`Canvas::over`] and
/// [`Canvas::into_argb4444`] (so the pixels are the ones a whole card has there), without the
/// RGBA canvas: the fast cells are redrawn at the sample rate.
fn flat_argb4444(layer: &Layer, bg: u8) -> Bitmap {
    let q = |v: u32| ((v * 15 + 127) / 255) as u16;
    let da = u32::from(bg);
    let empty = q(da) << 12;
    let px = layer
        .a
        .iter()
        .zip(&layer.rgb)
        .map(|(a, rgb)| {
            if *a == 0 {
                return empty;
            }
            let sa = u32::from(*a);
            let oa = sa + da * (255 - sa) / 255;
            let ch = |v: u8| q(u32::from(v) * sa / oa);
            (q(oa) << 12) | (ch(rgb[0]) << 8) | (ch(rgb[1]) << 4) | ch(rgb[2])
        })
        .collect();
    Bitmap {
        w: layer.w,
        h: layer.h,
        px,
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

/// The time and date lines for local Unix seconds `t`.
pub fn time_date(t: i64, b: &BurnIn) -> (String, String) {
    let l = unix_to_local(t);
    let time = if b.time_12h {
        let h = match l.hour % 12 {
            0 => 12,
            h => h,
        };
        let ampm = if l.hour < 12 { "AM" } else { "PM" };
        format!("{h}:{:02}:{:02} {ampm}", l.minute, l.second)
    } else {
        format!("{:02}:{:02}:{:02}", l.hour, l.minute, l.second)
    };
    let date = match b.date {
        DateStyle::Ymd => format!("{:04}-{:02}-{:02}", l.year, l.month, l.day),
        DateStyle::Dmy => format!("{:02}/{:02}/{:04}", l.day, l.month, l.year),
        DateStyle::Mdy => format!("{:02}/{:02}/{:04}", l.month, l.day, l.year),
        DateStyle::Text => format!(
            "{} {} {} {}",
            DAYS[t.div_euclid(86_400).rem_euclid(7) as usize],
            l.day,
            MONTHS[usize::from(l.month.clamp(1, 12)) - 1],
            l.year
        ),
    };
    (time, date)
}

/// The position line: `52.52000 N  13.40500 E`.
pub fn position(lat: f64, lon: f64) -> String {
    format!(
        "{:.5} {}  {:.5} {}",
        lat.abs(),
        if lat < 0.0 { 'S' } else { 'N' },
        lon.abs(),
        if lon < 0.0 { 'W' } else { 'E' }
    )
}

/// Speed text and unit (the number as [`crate::hal::BurnIn::speed_text`] has it).
pub fn speed(mps: Option<f64>, mph: bool) -> (String, &'static str) {
    let unit = if mph { "mph" } else { "km/h" };
    match mps {
        Some(v) => (crate::perfcard::speed_text(v, mph), unit),
        None => ("--".into(), unit),
    }
}

fn round_up(v: u32, to: u32) -> u32 {
    v.div_ceil(to) * to
}

/// What the stamp says: its texts and style.
#[derive(Debug, Clone, PartialEq)]
struct StampText {
    bg: Background,
    /// Speed number and unit.
    speed: Option<(String, &'static str)>,
    /// Time and date.
    td: Option<(String, String)>,
    /// Position line.
    pos: Option<String>,
}

/// The stamp's texts for `f`, or `None` when no stamp element is on.
fn stamp_text(f: &OverlayFrame) -> Option<StampText> {
    let b = &f.burnin;
    let speed = b.speed.then(|| speed(f.speed_mps, b.mph));
    let td = if b.datetime {
        Some(match f.local_s {
            Some(t) => time_date(t, b),
            None => ("--:--:--".to_owned(), "Clock not set".to_owned()),
        })
    } else {
        None
    };
    let pos = if b.gps {
        Some(match f.position {
            Some((la, lo)) => position(la, lo),
            None => "No GPS fix".to_owned(),
        })
    } else {
        None
    };
    if speed.is_none() && td.is_none() && pos.is_none() {
        return None;
    }
    Some(StampText {
        bg: b.background,
        speed,
        td,
        pos,
    })
}

/// The stamp's column lines: (text, face, colour).
fn stamp_lines(t: &StampText, scale: Scale) -> Vec<(&str, &'static Face, [u8; 3])> {
    let mut lines = Vec::new();
    if let Some((time, date)) = &t.td {
        lines.push((time.as_str(), scale.time(), WHITE));
        lines.push((date.as_str(), scale.small(), GREY));
    }
    if let Some(p) = &t.pos {
        lines.push((p.as_str(), scale.small(), GREY));
    }
    lines
}

/// Where everything of a stamp goes.
#[derive(Debug, Clone, PartialEq)]
struct StampGeom {
    w: u32,
    h: u32,
    k: i32,
    /// The speed's cell (the number right-aligned in room for `888`, so the stamp keeps its
    /// width at any speed) and the x of its unit.
    speed: Option<(Cell, i32)>,
    /// Left edge of the divider.
    divider: Option<i32>,
    /// Left edge and top of the column.
    col_x: i32,
    col_y: i32,
}

fn stamp_geom(t: &StampText, scale: Scale) -> StampGeom {
    let k = scale.k() as i32;
    let (sf, mf) = (scale.speed(), scale.small());
    let (pad_x, pad_y, gap) = (32 * k, 22 * k, 12 * k);
    let lines = stamp_lines(t, scale);
    let line_h = |f: &Face| f.ascent - f.descent;
    let col_h: i32 = lines.iter().map(|(_, f, _)| line_h(f)).sum();
    let col_w = lines
        .iter()
        .map(|(s, f, _)| text_width(f, s) as i32)
        .max()
        .unwrap_or(0);
    let speed_cap = sf.ascent * 72 / 100;
    // Room for three digits (299 km/h, 186 mph); a longer text widens it.
    let num_w = t.speed.as_ref().map_or(0, |(n, _)| {
        text_width(sf, "888").max(text_width(sf, n)) as i32
    });
    let speed_w = t
        .speed
        .as_ref()
        .map_or(0, |(_, u)| num_w + gap + text_width(mf, u) as i32);
    let divider = t.speed.is_some() && !lines.is_empty();
    let inner_h = col_h.max(if t.speed.is_some() { speed_cap } else { 0 });
    let w = pad_x * 2 + speed_w + col_w + if divider { 2 * 28 * k + 2 * k } else { 0 };
    let h = inner_h + pad_y * 2;
    let (w, h) = (round_up(w as u32, 16), round_up(h as u32, 2));
    let speed = t.speed.as_ref().map(|_| {
        // Numerals' cap height centred in the card.
        let base = (h as i32 + speed_cap) / 2;
        // The cell reaches past the ink by the `None` style's outline and a pixel.
        let m = k + 2;
        let (mut top, mut bottom) = digit_extent(sf);
        if let Some(g) = glyph(sf, '-').filter(|g| g.w > 0) {
            top = top.min(g.top);
            bottom = bottom.max(g.top + g.h as i32);
        }
        let cell = Cell {
            x: pad_x - m,
            y: base + top - m,
            w: num_w + 2 * m,
            h: bottom - top + 2 * m,
            right: pad_x + num_w,
            base,
        };
        (cell, pad_x + num_w + gap)
    });
    let mut x = pad_x + speed_w;
    let divider = divider.then(|| {
        x += 28 * k;
        let d = x;
        x += 2 * k + 28 * k;
        d
    });
    StampGeom {
        w,
        h,
        k,
        speed,
        divider,
        col_x: x,
        col_y: (h as i32 - col_h) / 2,
    }
}

/// The whole stamp.
fn stamp_full(t: &StampText, g: &StampGeom, scale: Scale) -> Bitmap {
    let k = g.k;
    let mut layer = Layer::new(g.w, g.h);
    if let (Some((n, u)), Some((cell, unit_x))) = (&t.speed, g.speed) {
        draw_right(&mut layer, scale.speed(), n, cell.right, cell.base, WHITE);
        draw(&mut layer, scale.small(), u, unit_x, cell.base, GREY);
    }
    if let Some(x) = g.divider {
        let (top, bot) = (g.h as i32 * 25 / 100, g.h as i32 * 75 / 100);
        for yy in top..bot {
            for dx in 0..2 * k {
                layer.put(x + dx, yy, GREY, 90);
            }
        }
    }
    let mut y = g.col_y;
    for (s, f, rgb) in stamp_lines(t, scale) {
        draw(&mut layer, f, s, g.col_x, y + f.ascent, rgb);
        y += f.ascent - f.descent;
    }
    finish(layer, t.bg, 16 * scale.k(), k + 1)
}

/// The stamp card for `f`, or `None` when no stamp element is on.
pub fn stamp(f: &OverlayFrame, scale: Scale) -> Option<Bitmap> {
    let t = stamp_text(f)?;
    let g = stamp_geom(&t, scale);
    Some(stamp_full(&t, &g, scale))
}

/// The stamp's bitmap, kept between frames: a new speed redraws only its cell (or the
/// characters in it that changed), anything else the whole stamp. The speed changes with every
/// GPS fix, the rest once a second.
#[derive(Debug, Default)]
pub struct StampPainter {
    text: Option<StampText>,
    scale: Option<Scale>,
    geom: Option<StampGeom>,
    bm: Option<Bitmap>,
    /// What the last [`StampPainter::paint`] changed.
    dirty: Vec<Rect>,
}

impl StampPainter {
    /// Brings the bitmap ([`StampPainter::bitmap`]) up to `f` and says what was drawn; `None`
    /// (and nothing kept) when no stamp element is on.
    pub fn paint(&mut self, f: &OverlayFrame, scale: Scale) -> Option<Painted> {
        let Some(t) = stamp_text(f) else {
            self.reset();
            return None;
        };
        self.dirty.clear();
        // Everything but the speed's number.
        let slow = |t: &StampText| StampText {
            speed: t.speed.as_ref().map(|(_, u)| (String::new(), *u)),
            ..t.clone()
        };
        let g = stamp_geom(&t, scale);
        let painted = match (&self.text, &self.geom, &mut self.bm) {
            (Some(old), Some(og), Some(bm))
                if self.scale == Some(scale) && *og == g && slow(old) == slow(&t) =>
            {
                match (&old.speed, &t.speed, g.speed) {
                    (Some((was, _)), Some((now, _)), Some((cell, _))) if was != now => {
                        let face = scale.speed();
                        let part = changed_part(cell, face, was, now, t.bg);
                        let mut layer = Layer::new(part.w as u32, part.h as u32);
                        draw_right(
                            &mut layer,
                            face,
                            now,
                            cell.right - part.x,
                            cell.base - part.y,
                            WHITE,
                        );
                        let px = finish(layer, t.bg, 0, g.k + 1);
                        blit(bm, &px, part.x, part.y);
                        self.dirty
                            .extend(Rect::clipped(part.x, part.y, part.w, part.h, bm.w, bm.h));
                        Painted::Cells(1)
                    }
                    _ => Painted::Nothing,
                }
            }
            _ => {
                let bm = stamp_full(&t, &g, scale);
                self.dirty.push(Rect::all(bm.w, bm.h));
                self.bm = Some(bm);
                self.geom = Some(g);
                self.scale = Some(scale);
                Painted::Full
            }
        };
        self.text = Some(t);
        Some(painted)
    }

    /// The bitmap last painted.
    pub fn bitmap(&self) -> Option<&Bitmap> {
        self.bm.as_ref()
    }

    /// The parts of the bitmap the last [`StampPainter::paint`] changed (the whole bitmap
    /// after a full draw, nothing when nothing changed).
    pub fn dirty(&self) -> &[Rect] {
        &self.dirty
    }

    /// Forgets everything (the next frame is drawn whole).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The logo card (mark + "DTT" + "OS"), or `None` when the logo is off.
pub fn logo(b: &BurnIn, scale: Scale) -> Option<Bitmap> {
    if !b.logo {
        return None;
    }
    let k = scale.k() as i32;
    let (bold, reg) = scale.word();
    let mark = scale.mark();
    let (pad, gap) = (16 * k, 12 * k);
    let word_w = text_width(bold, "DTT") as i32 + 6 * k + text_width(reg, "OS") as i32;
    let w = round_up((pad * 2 + mark.size as i32 + gap + word_w) as u32, 16);
    let h = round_up((pad * 2 + mark.size as i32) as u32, 2);
    let mut layer = Layer::new(w, h);
    let data = &BLOB[mark.off..mark.off + (mark.size * mark.size) as usize];
    layer.coverage(pad, pad, mark.size, mark.size, data, WHITE);
    let cap = bold.ascent * 72 / 100;
    let base = (h as i32 + cap) / 2;
    let x = pad + mark.size as i32 + gap;
    let end = draw(&mut layer, bold, "DTT", x, base, WHITE);
    draw(&mut layer, reg, "OS", end + 6 * k, base, BLUE);
    Some(finish(layer, b.background, 14 * scale.k(), k + 1))
}

// ------------------------------------------------------------------ performance card

/// How far the digits of `face` reach above (negative) and below the baseline.
fn digit_extent(face: &Face) -> (i32, i32) {
    let mut top = 0;
    let mut bottom = 0;
    for g in face.glyphs.iter().filter(|g| g.ch.is_ascii_digit()) {
        top = top.min(g.top);
        bottom = bottom.max(g.top + g.h as i32);
    }
    (top, bottom)
}

/// A rectangle redrawn on its own: right-aligned text with its baseline at `base`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    /// Right edge of the text.
    right: i32,
    /// Baseline.
    base: i32,
}

/// Where everything of a card goes.
#[derive(Debug, Clone, PartialEq)]
struct PerfGeom {
    w: u32,
    h: u32,
    k: i32,
    pad_x: i32,
    head_base: i32,
    main_base: i32,
    speed: Cell,
    unit_x: i32,
    timer: Cell,
    timer_unit_x: i32,
    delta: Option<Cell>,
    row_base: Vec<i32>,
    rows_w: i32,
}

/// The timer's widest text in this layout (fixed, so the card does not jitter).
fn timer_template(c: &Card) -> &'static str {
    if c.kind == CardKind::Laps || c.timer.contains(':') {
        "8:88.88"
    } else {
        "88.88"
    }
}

fn perf_geom(c: &Card, scale: Scale) -> PerfGeom {
    let k = scale.k() as i32;
    let (sf, tf, mf) = (scale.speed(), scale.time(), scale.small());
    let (pad_x, pad_y, gap, col_gap) = (28 * k, 18 * k, 12 * k, 40 * k);
    // Cells reach this far past their text: the `None` style's outline and a pixel.
    let m = k + 2;
    let line = mf.ascent - mf.descent;
    let head_base = pad_y + mf.ascent;
    let (dtop, dbot) = digit_extent(sf);
    let main_base = pad_y + line + 10 * k - dtop;
    let cell = |x: i32, w: i32, face: &Face| {
        let (t, b) = digit_extent(face);
        let (t, b) = (t.min(dtop), b.max(dbot));
        Cell {
            x: x - m,
            y: main_base + t - m,
            w: w + 2 * m,
            h: b - t + 2 * m,
            right: x + w,
            base: main_base,
        }
    };
    let speed_w = text_width(sf, "888") as i32;
    let speed = cell(pad_x, speed_w, sf);
    let unit_x = pad_x + speed_w + gap;
    let unit_w = text_width(mf, "km/h").max(text_width(mf, "mph")) as i32;
    let timer_x = unit_x + unit_w + col_gap;
    let timer_w = text_width(sf, timer_template(c)) as i32;
    let timer = cell(timer_x, timer_w, sf);
    let timer_unit_x = timer_x + timer_w + gap;
    let mut end = timer_unit_x + text_width(mf, c.timer_unit) as i32;
    let delta = c.delta.as_ref().map(|_| {
        let x = end + col_gap;
        let w = text_width(tf, "\u{2212}88.88") as i32;
        end = x + w;
        cell(x, w, tf)
    });
    let head_w = text_width(mf, &c.title) as i32 + 3 * gap + text_width(mf, &c.state) as i32;
    let rows_top = speed.y + speed.h + 6 * k;
    let row_base: Vec<i32> = (0..c.rows.len() as i32)
        .map(|i| rows_top + mf.ascent + i * line)
        .collect();
    let rows_w = c
        .rows
        .iter()
        .map(|(l, v)| text_width(mf, l) as i32 + 3 * gap + text_width(mf, v) as i32)
        .max()
        .unwrap_or(0);
    let w = pad_x * 2 + (end - pad_x).max(head_w).max(rows_w);
    let h = row_base
        .last()
        .map_or(speed.y + speed.h, |b| b - mf.descent)
        + pad_y;
    PerfGeom {
        w: round_up(w as u32, 16),
        h: round_up(h as u32, 2),
        k,
        pad_x,
        head_base,
        main_base,
        speed,
        unit_x,
        timer,
        timer_unit_x,
        delta,
        row_base,
        rows_w,
    }
}

/// Draws `s` right-aligned at `right`.
fn draw_right(layer: &mut Layer, face: &Face, s: &str, right: i32, base: i32, rgb: [u8; 3]) {
    let x = right - text_width(face, s) as i32;
    draw(layer, face, s, x, base, rgb);
}

/// The fast cells' texts: speed, timer, delta (with its colour).
type Fast = (String, String, Option<(String, Tone)>);

fn fast(c: &Card) -> Fast {
    (c.speed.clone(), c.timer.clone(), c.delta.clone())
}

/// What decides the layout and the slow parts: the card without its fast texts.
fn slow_key(c: &Card, bg: Background, scale: Scale) -> (Card, Background, Scale, &'static str) {
    let mut k = c.clone();
    k.speed.clear();
    k.timer.clear();
    k.delta = k.delta.map(|_| (String::new(), Tone::Grey));
    (k, bg, scale, timer_template(c))
}

/// Which fast cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fastcell {
    Speed,
    Timer,
    Delta,
}

fn draw_fast(layer: &mut Layer, c: &Card, g: &PerfGeom, scale: Scale, which: Fastcell) {
    match which {
        Fastcell::Speed => draw_right(
            layer,
            scale.speed(),
            &c.speed,
            g.speed.right,
            g.speed.base,
            WHITE,
        ),
        Fastcell::Timer => draw_right(
            layer,
            scale.speed(),
            &c.timer,
            g.timer.right,
            g.timer.base,
            tone(c.timer_tone),
        ),
        Fastcell::Delta => {
            if let (Some(cell), Some((d, t))) = (g.delta, &c.delta) {
                draw_right(layer, scale.time(), d, cell.right, cell.base, tone(*t));
            }
        }
    }
}

/// The whole card.
fn perf_full(c: &Card, g: &PerfGeom, bg: Background, scale: Scale) -> Bitmap {
    let mf = scale.small();
    let mut layer = Layer::new(g.w, g.h);
    let right = g.w as i32 - g.pad_x;
    draw(&mut layer, mf, &c.title, g.pad_x, g.head_base, GREY);
    draw_right(
        &mut layer,
        mf,
        &c.state,
        right,
        g.head_base,
        tone(c.state_tone),
    );
    draw(&mut layer, mf, c.unit, g.unit_x, g.main_base, GREY);
    draw(
        &mut layer,
        mf,
        c.timer_unit,
        g.timer_unit_x,
        g.main_base,
        GREY,
    );
    // Row values line up under the timer.
    let vr = g.timer.right.max(g.pad_x + g.rows_w);
    for ((l, v), base) in c.rows.iter().zip(&g.row_base) {
        draw(&mut layer, mf, l, g.pad_x, *base, GREY);
        draw_right(&mut layer, mf, v, vr, *base, WHITE);
    }
    for f in [Fastcell::Speed, Fastcell::Timer, Fastcell::Delta] {
        draw_fast(&mut layer, c, g, scale, f);
    }
    finish(layer, bg, 16 * scale.k(), g.k + 1)
}

/// The columns `new` drawn right-aligned at `right` changes over `old`: from the left of the
/// first changed character's ink or advance to the right of the last one's (old or new
/// glyph), card coordinates. `None` when the two do not line up character for character
/// (another length or advance), so the whole cell is redrawn.
fn changed_span(face: &Face, old: &str, new: &str, right: i32) -> Option<(i32, i32)> {
    if old.chars().count() != new.chars().count() {
        return None;
    }
    let mut pen = right - text_width(face, new) as i32;
    if pen != right - text_width(face, old) as i32 {
        return None;
    }
    let ink = |ch: char, pen: i32, adv: i32| {
        let (mut a, mut b) = (pen, pen + adv);
        if let Some(g) = glyph(face, ch).filter(|g| g.w > 0) {
            let extra = if ch.is_ascii_digit() {
                (adv - g.advance as i32) / 2
            } else {
                0
            };
            a = a.min(pen + extra + g.left);
            b = b.max(pen + extra + g.left + g.w as i32);
        }
        (a, b)
    };
    let mut span: Option<(i32, i32)> = None;
    for (o, n) in old.chars().zip(new.chars()) {
        let adv = advance(face, n) as i32;
        if adv != advance(face, o) as i32 {
            return None;
        }
        if o != n {
            let (a0, b0) = ink(o, pen, adv);
            let (a1, b1) = ink(n, pen, adv);
            let (a, b) = (a0.min(a1), b0.max(b1));
            span = Some(span.map_or((a, b), |(x, y)| (x.min(a), y.max(b))));
        }
        pen += adv;
    }
    span
}

/// The part of `cell` to redraw when its right-aligned text goes from `was` to `now`: only the
/// characters that changed when the two line up ([`changed_span`]; tabular digits, so usually
/// the last one or two at 10 Hz), else the whole cell. Always the whole cell with the outline
/// style, whose outline reaches past a character.
fn changed_part(cell: Cell, face: &Face, was: &str, now: &str, bg: Background) -> Cell {
    if bg == Background::None {
        return cell;
    }
    match changed_span(face, was, now, cell.right) {
        Some((a, b)) => {
            let x0 = (a - 1).max(cell.x);
            let x1 = (b + 1).min(cell.x + cell.w);
            if x1 <= x0 {
                return cell;
            }
            Cell {
                x: x0,
                w: x1 - x0,
                ..cell
            }
        }
        None => cell,
    }
}

/// One fast cell on its own, as the full card has it there.
fn perf_cell(
    c: &Card,
    g: &PerfGeom,
    cell: Cell,
    which: Fastcell,
    bg: Background,
    scale: Scale,
) -> Bitmap {
    let mut layer = Layer::new(cell.w as u32, cell.h as u32);
    // Shift the card's coordinates into the cell (or the part of it being redrawn).
    let mut gc = g.clone();
    let sh = |c: &mut Cell| {
        c.right -= cell.x;
        c.base -= cell.y;
    };
    sh(&mut gc.speed);
    sh(&mut gc.timer);
    if let Some(d) = gc.delta.as_mut() {
        sh(d);
    }
    draw_fast(&mut layer, c, &gc, scale, which);
    finish(layer, bg, 0, g.k + 1)
}

/// Copies `src` into `dst` at (`x`, `y`).
fn blit(dst: &mut Bitmap, src: &Bitmap, x: i32, y: i32) {
    for row in 0..src.h as i32 {
        let dy = y + row;
        if dy < 0 || dy >= dst.h as i32 {
            continue;
        }
        let x0 = x.max(0);
        let x1 = (x + src.w as i32).min(dst.w as i32);
        if x1 <= x0 {
            continue;
        }
        let s = (row as u32 * src.w + (x0 - x) as u32) as usize;
        let d = (dy as u32 * dst.w + x0 as u32) as usize;
        let n = (x1 - x0) as usize;
        dst.px[d..d + n].copy_from_slice(&src.px[s..s + n]);
    }
}

/// What one [`PerfPainter::paint`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Painted {
    /// Nothing changed.
    Nothing,
    /// The whole card (a new state or layout).
    Full,
    /// This many fast cells.
    Cells(u8),
}

/// A rectangle of a bitmap, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// Left.
    pub x: u32,
    /// Top.
    pub y: u32,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

impl Rect {
    /// The whole of a `w`×`h` bitmap.
    pub fn all(w: u32, h: u32) -> Self {
        Rect { x: 0, y: 0, w, h }
    }

    /// `x, y, w, h` clipped to a `bw`×`bh` bitmap (`None` when nothing is left).
    fn clipped(x: i32, y: i32, w: i32, h: i32, bw: u32, bh: u32) -> Option<Self> {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(bw as i32), (y + h).min(bh as i32));
        (x1 > x0 && y1 > y0).then(|| Rect {
            x: x0 as u32,
            y: y0 as u32,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        })
    }
}

/// The performance card's bitmap, kept between frames: a new state draws it whole, a new
/// speed, timer or delta only its own cell.
#[derive(Debug, Default)]
pub struct PerfPainter {
    slow: Option<(Card, Background, Scale, &'static str)>,
    fast: Option<Fast>,
    geom: Option<PerfGeom>,
    bm: Option<Bitmap>,
    /// What the last [`PerfPainter::paint`] changed.
    dirty: Vec<Rect>,
}

impl PerfPainter {
    /// Brings the bitmap up to `c` and returns it with what was drawn.
    pub fn paint(&mut self, c: &Card, bg: Background, scale: Scale) -> (&Bitmap, Painted) {
        let slow = slow_key(c, bg, scale);
        let f = fast(c);
        let dirty = &mut self.dirty;
        dirty.clear();
        let painted = match (&self.geom, &mut self.bm) {
            (Some(g), Some(bm)) if self.slow.as_ref() == Some(&slow) => {
                if self.fast.as_ref() == Some(&f) {
                    Painted::Nothing
                } else {
                    let old = self.fast.as_ref();
                    // Only the characters that changed ([`changed_part`]).
                    let part_of = |cell: Cell, which: Fastcell| -> Cell {
                        let Some(o) = old else {
                            return cell;
                        };
                        let (face, was, now) = match which {
                            Fastcell::Speed => (scale.speed(), o.0.as_str(), f.0.as_str()),
                            Fastcell::Timer => (scale.speed(), o.1.as_str(), f.1.as_str()),
                            Fastcell::Delta => match (&o.2, &f.2) {
                                (Some((a, ta)), Some((b, tb))) if ta == tb => {
                                    (scale.time(), a.as_str(), b.as_str())
                                }
                                _ => return cell,
                            },
                        };
                        changed_part(cell, face, was, now, bg)
                    };
                    let mut n = 0;
                    let cells = [
                        (
                            Fastcell::Speed,
                            Some(g.speed),
                            old.is_none_or(|o| o.0 != f.0),
                        ),
                        (
                            Fastcell::Timer,
                            Some(g.timer),
                            old.is_none_or(|o| o.1 != f.1),
                        ),
                        (Fastcell::Delta, g.delta, old.is_none_or(|o| o.2 != f.2)),
                    ];
                    for (which, cell, changed) in cells {
                        if let (Some(cell), true) = (cell, changed) {
                            let cell = part_of(cell, which);
                            let part = perf_cell(c, g, cell, which, bg, scale);
                            blit(bm, &part, cell.x, cell.y);
                            dirty.extend(Rect::clipped(
                                cell.x,
                                cell.y,
                                part.w as i32,
                                part.h as i32,
                                bm.w,
                                bm.h,
                            ));
                            n += 1;
                        }
                    }
                    Painted::Cells(n)
                }
            }
            _ => {
                let g = perf_geom(c, scale);
                let bm = perf_full(c, &g, bg, scale);
                dirty.push(Rect::all(bm.w, bm.h));
                self.bm = Some(bm);
                self.geom = Some(g);
                self.slow = Some(slow);
                Painted::Full
            }
        };
        self.fast = Some(f);
        (self.bm.as_ref().expect("bitmap"), painted)
    }

    /// The parts of the bitmap the last [`PerfPainter::paint`] changed (the whole bitmap
    /// after a full draw, nothing when nothing changed).
    pub fn dirty(&self) -> &[Rect] {
        &self.dirty
    }

    /// The bitmap last painted.
    pub fn bitmap(&self) -> Option<&Bitmap> {
        self.bm.as_ref()
    }

    /// Forgets everything (the next card is drawn whole).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn burnin() -> BurnIn {
        BurnIn {
            logo: true,
            datetime: true,
            speed: true,
            gps: true,
            background: Background::Translucent,
            date: DateStyle::Text,
            time_12h: false,
            mph: false,
            performance: true,
        }
    }

    fn card(speed: &str, timer: &str) -> Card {
        Card {
            kind: CardKind::Test,
            title: "0\u{2013}100 km/h".into(),
            state: "TIMING".into(),
            state_tone: Tone::Blue,
            speed: speed.into(),
            unit: "km/h",
            timer: timer.into(),
            timer_tone: Tone::Blue,
            timer_unit: "s",
            delta: None,
            rows: vec![("60 ft".into(), "2.13".into())],
        }
    }

    fn laps(delta: f64) -> Card {
        Card {
            kind: CardKind::Laps,
            title: "LAP 3".into(),
            state: "TIMING".into(),
            state_tone: Tone::Blue,
            speed: "123".into(),
            unit: "mph",
            timer: "1:23.45".into(),
            timer_tone: Tone::Blue,
            timer_unit: "",
            delta: Some(crate::perfcard::delta_text(delta)),
            rows: vec![
                ("LAST".into(), "1:31.42".into()),
                ("BEST".into(), "1:30.88".into()),
            ],
        }
    }

    /// Redrawing only the fast cells gives exactly the card a full draw gives.
    #[test]
    fn perf_cells_match_a_full_draw() {
        for bg in [Background::Translucent, Background::Solid, Background::None] {
            for scale in [Scale::Fhd, Scale::Uhd] {
                for (a, b) in [
                    (card("0", "0.00"), card("47", "3.42")),
                    (card("--", "9.99"), card("123", "88.88")),
                    (laps(-0.42), laps(0.07)),
                    // One or a few characters (the usual 10 Hz step), the same-tone delta.
                    (card("72", "4.37"), card("73", "4.38")),
                    (card("119", "9.99"), card("120", "9.90")),
                    (card("8", "1.11"), card("1", "1.17")),
                    (laps(-0.42), laps(-0.47)),
                    (
                        Card {
                            timer: "1:23.45".into(),
                            ..laps(0.10)
                        },
                        Card {
                            timer: "1:23.55".into(),
                            ..laps(0.11)
                        },
                    ),
                ] {
                    let mut p = PerfPainter::default();
                    let (before, what) = p.paint(&a, bg, scale);
                    assert_eq!(what, Painted::Full);
                    let before = before.clone();
                    assert_eq!(p.dirty(), [Rect::all(before.w, before.h)]);
                    let (inc, what) = p.paint(&b, bg, scale);
                    assert!(matches!(what, Painted::Cells(1..=3)), "{what:?}");
                    let inc = inc.clone();
                    let full = PerfPainter::default().paint(&b, bg, scale).0.clone();
                    assert_eq!((inc.w, inc.h), (full.w, full.h));
                    let diff = inc.px.iter().zip(&full.px).filter(|(x, y)| x != y).count();
                    assert_eq!(diff, 0, "{bg:?} {scale:?} {}", b.timer);
                    // Every changed pixel lies in a dirty rectangle (what the canvas copies).
                    let Painted::Cells(n) = what else {
                        unreachable!()
                    };
                    let dirty = p.dirty().to_vec();
                    assert_eq!(dirty.len(), usize::from(n));
                    for (i, (x, y)) in before.px.iter().zip(&inc.px).enumerate() {
                        if x != y {
                            let (px, py) = (i as u32 % inc.w, i as u32 / inc.w);
                            assert!(
                                dirty.iter().any(|r| px >= r.x
                                    && px < r.x + r.w
                                    && py >= r.y
                                    && py < r.y + r.h),
                                "{bg:?} {scale:?}: pixel {px},{py} changed outside {dirty:?}"
                            );
                        }
                    }
                    let area: u32 = dirty.iter().map(|r| r.w * r.h).sum();
                    assert!(area < inc.w * inc.h / 2, "{area} of {}", inc.w * inc.h);
                    assert_eq!(p.paint(&b, bg, scale).1, Painted::Nothing);
                    assert!(p.dirty().is_empty());
                }
            }
        }
    }

    /// A 10 Hz step redraws the changed digits, not the whole cell; the outline style, a new
    /// length or a new delta tone redraw the cell.
    #[test]
    fn perf_redraws_only_changed_characters() {
        let bg = Background::Translucent;
        let mut p = PerfPainter::default();
        p.paint(&card("72", "4.37"), bg, Scale::Uhd);
        let timer = p.geom.as_ref().expect("geom").timer;
        p.paint(&card("72", "4.38"), bg, Scale::Uhd);
        let d = p.dirty().to_vec();
        assert_eq!(d.len(), 1);
        assert!((d[0].w as i32) < timer.w / 3, "{d:?} of {timer:?}");
        assert!(d[0].x as i32 >= timer.x && (d[0].x + d[0].w) as i32 <= timer.x + timer.w);
        // A new length: the whole cell.
        p.paint(&card("72", "10.38"), bg, Scale::Uhd);
        assert_eq!(p.dirty()[0].w as i32, timer.w);
        // The outline style: whole cells.
        let mut q = PerfPainter::default();
        q.paint(&card("72", "4.37"), Background::None, Scale::Uhd);
        q.paint(&card("72", "4.38"), Background::None, Scale::Uhd);
        let tq = q.geom.as_ref().expect("geom").timer;
        assert_eq!(q.dirty()[0].w as i32, tq.w);
        // A delta that changes tone: the whole delta cell.
        let mut l = PerfPainter::default();
        l.paint(&laps(-0.42), bg, Scale::Uhd);
        let dc = l.geom.as_ref().expect("geom").delta.expect("delta cell");
        l.paint(&laps(0.42), bg, Scale::Uhd);
        assert_eq!(l.dirty()[0].w as i32, dc.w);
    }

    #[test]
    fn perf_card_layout() {
        let mut p = PerfPainter::default();
        let c = card("47", "3.42");
        let bm = p.paint(&c, Background::Translucent, Scale::Uhd).0.clone();
        assert_eq!(bm.w % 16, 0);
        assert_eq!(bm.h % 2, 0);
        assert_eq!(bm.px.len(), (bm.w * bm.h) as usize);
        // A state change redraws the whole card; the size stays while the layout does.
        let mut done = c.clone();
        done.state = "GOOD".into();
        done.state_tone = Tone::White;
        let (bm2, what) = p.paint(&done, Background::Translucent, Scale::Uhd);
        assert_eq!(what, Painted::Full);
        assert_eq!((bm2.w, bm2.h), (bm.w, bm.h));
        // Speed and timer cells sit inside the card, clear of its rounded corners.
        let g = perf_geom(&c, Scale::Uhd);
        for cell in [g.speed, g.timer] {
            assert!(cell.x >= 16 * 2 && cell.y >= 16 * 2, "{cell:?}");
            assert!(cell.x + cell.w <= g.w as i32 && cell.y + cell.h <= g.h as i32);
        }
        assert!(
            g.speed.x + g.speed.w < g.unit_x,
            "speed cell clear of its unit"
        );
        // The 4K card is about twice the 1080p one, and a lap card has a delta cell.
        let small = perf_geom(&c, Scale::Fhd);
        assert!(g.w > small.w * 3 / 2 && g.h > small.h * 3 / 2);
        assert!(perf_geom(&laps(0.1), Scale::Fhd).delta.is_some());
        // Every character the card uses is built in.
        for (face, s) in [
            (Scale::Uhd.small(), "0\u{2013}100 km/h 1/4 mile TO THE LINE"),
            (Scale::Uhd.speed(), "0123456789.:-"),
            (Scale::Uhd.time(), "+\u{2212}0.42"),
        ] {
            for ch in s.chars().filter(|c| *c != ' ') {
                assert!(glyph(face, ch).is_some_and(|g| g.w > 0), "{ch:?}");
            }
        }
    }

    #[test]
    fn formats() {
        // 2026-12-13 21:24:36 (a Sunday), already local.
        let t = 1_797_197_076;
        let mut b = burnin();
        assert_eq!(
            time_date(t, &b),
            ("21:24:36".into(), "Sun 13 Dec 2026".into())
        );
        b.time_12h = true;
        b.date = DateStyle::Dmy;
        assert_eq!(time_date(t, &b), ("9:24:36 PM".into(), "13/12/2026".into()));
        assert_eq!(position(52.52, -13.405), "52.52000 N  13.40500 W");
        assert_eq!(speed(Some(8.611), false), ("31".into(), "km/h"));
        assert_eq!(speed(None, true), ("--".into(), "mph"));
    }

    fn frame(speed_mps: Option<f64>) -> OverlayFrame {
        OverlayFrame {
            burnin: burnin(),
            local_s: Some(1_797_197_076),
            speed_mps,
            position: Some((12.97194, 77.59369)),
        }
    }

    /// A new speed redraws only the stamp's speed cell, and the result is exactly the stamp a
    /// whole redraw gives.
    #[test]
    fn stamp_speed_cell_matches_a_full_draw() {
        for bg in [Background::Translucent, Background::Solid, Background::None] {
            for scale in [Scale::Fhd, Scale::Uhd] {
                for mph in [false, true] {
                    // Speeds in the unit shown.
                    let kmh = |v: f64| {
                        Some(if mph {
                            v * dtt_core::performance::MPH
                        } else {
                            v / 3.6
                        })
                    };
                    for (a, b) in [
                        (kmh(72.0), kmh(73.0)),
                        (kmh(8.0), kmh(1.0)),
                        (kmh(9.0), kmh(10.0)),
                        (kmh(99.0), kmh(100.0)),
                        (kmh(120.0), kmh(119.0)),
                        (kmh(0.0), kmh(299.0)),
                        (None, kmh(47.0)),
                        (kmh(47.0), None),
                    ] {
                        let fa = OverlayFrame {
                            burnin: BurnIn {
                                background: bg,
                                mph,
                                ..burnin()
                            },
                            ..frame(a)
                        };
                        let fb = OverlayFrame { speed_mps: b, ..fa };
                        let mut p = StampPainter::default();
                        assert_eq!(p.paint(&fa, scale), Some(Painted::Full));
                        let before = p.bitmap().expect("bitmap").clone();
                        assert_eq!(p.dirty(), [Rect::all(before.w, before.h)]);
                        let what = p.paint(&fb, scale);
                        let label = format!("{bg:?} {scale:?} mph {mph} {a:?} → {b:?}");
                        assert_eq!(what, Some(Painted::Cells(1)), "{label}");
                        let inc = p.bitmap().expect("bitmap").clone();
                        let full = stamp(&fb, scale).expect("stamp");
                        assert_eq!((inc.w, inc.h), (full.w, full.h), "{label}");
                        let diff = inc.px.iter().zip(&full.px).filter(|(x, y)| x != y).count();
                        assert_eq!(diff, 0, "{label}");
                        // One dirty rectangle, inside the speed's cell, holding every change.
                        let cell = stamp_geom(&stamp_text(&fb).expect("text"), scale)
                            .speed
                            .expect("speed cell")
                            .0;
                        let dirty = p.dirty().to_vec();
                        assert_eq!(dirty.len(), 1, "{label}");
                        let d = dirty[0];
                        assert!(
                            d.x as i32 >= cell.x
                                && d.y as i32 >= cell.y
                                && (d.x + d.w) as i32 <= cell.x + cell.w
                                && (d.y + d.h) as i32 <= cell.y + cell.h,
                            "{label}: {d:?} outside {cell:?}"
                        );
                        for (i, (x, y)) in before.px.iter().zip(&inc.px).enumerate() {
                            if x != y {
                                let (px, py) = (i as u32 % inc.w, i as u32 / inc.w);
                                assert!(
                                    px >= d.x && px < d.x + d.w && py >= d.y && py < d.y + d.h,
                                    "{label}: pixel {px},{py} changed outside {d:?}"
                                );
                            }
                        }
                        assert!(d.w * d.h < inc.w * inc.h / 4, "{label}: {d:?}");
                        assert_eq!(p.paint(&fb, scale), Some(Painted::Nothing));
                        assert!(p.dirty().is_empty());
                    }
                }
            }
        }
    }

    /// The stamp keeps its size and layout from 0 to 299 km/h (and the same speeds in mph)
    /// and without a fix, so every new speed is a cell redraw, never a whole one.
    #[test]
    fn stamp_layout_is_width_stable_at_any_speed() {
        for scale in [Scale::Fhd, Scale::Uhd] {
            for mph in [false, true] {
                let at = |mps: Option<f64>| OverlayFrame {
                    burnin: BurnIn { mph, ..burnin() },
                    ..frame(mps)
                };
                let geom = |mps| stamp_geom(&stamp_text(&at(mps)).expect("text"), scale);
                let g0 = geom(None);
                let mut p = StampPainter::default();
                assert_eq!(p.paint(&at(None), scale), Some(Painted::Full));
                let mut shown = std::collections::BTreeSet::new();
                for kmh in 0..=299 {
                    let mps = Some(f64::from(kmh) / 3.6);
                    assert_eq!(geom(mps), g0, "{scale:?} mph {mph} {kmh} km/h");
                    let what = p.paint(&at(mps), scale);
                    assert!(
                        matches!(what, Some(Painted::Cells(1) | Painted::Nothing)),
                        "{scale:?} mph {mph} {kmh} km/h: {what:?}"
                    );
                    shown.insert(speed(mps, mph).0);
                }
                let bm = p.bitmap().expect("bitmap");
                assert_eq!((bm.w, bm.h), (g0.w, g0.h));
                // Every whole number in the unit was drawn: 0–299 km/h, 0–186 mph.
                assert_eq!(shown.len(), if mph { 187 } else { 300 });
                // The same width as the stamp with three digits had before the fixed cell.
                let (sf, mf) = (scale.speed(), scale.small());
                let k = scale.k() as i32;
                let t = stamp_text(&at(Some(200.0 / 3.6))).expect("text");
                let col_w = stamp_lines(&t, scale)
                    .iter()
                    .map(|(s, f, _)| text_width(f, s) as i32)
                    .max()
                    .unwrap_or(0);
                let unit = if mph { "mph" } else { "km/h" };
                let three = 2 * 32 * k
                    + text_width(sf, &speed(Some(200.0 / 3.6), mph).0) as i32
                    + 12 * k
                    + text_width(mf, unit) as i32
                    + col_w
                    + 2 * 28 * k
                    + 2 * k;
                assert_eq!(g0.w, round_up(three as u32, 16), "{scale:?} mph {mph}");
            }
        }
    }

    /// A new second, date or position draws the stamp whole; the same frame draws nothing.
    #[test]
    fn stamp_redraws_whole_for_its_other_lines() {
        let mut p = StampPainter::default();
        let f = frame(Some(10.0));
        assert_eq!(p.paint(&f, Scale::Uhd), Some(Painted::Full));
        assert_eq!(p.paint(&f, Scale::Uhd), Some(Painted::Nothing));
        let mut g = f;
        g.local_s = Some(1_797_197_077);
        assert_eq!(p.paint(&g, Scale::Uhd), Some(Painted::Full));
        g.position = Some((12.97195, 77.59369));
        assert_eq!(p.paint(&g, Scale::Uhd), Some(Painted::Full));
        g.burnin.background = Background::Solid;
        assert_eq!(p.paint(&g, Scale::Uhd), Some(Painted::Full));
        assert_eq!(p.paint(&g, Scale::Fhd), Some(Painted::Full));
        // Nothing on: no stamp, nothing kept.
        g.burnin.speed = false;
        g.burnin.datetime = false;
        g.burnin.gps = false;
        assert_eq!(p.paint(&g, Scale::Fhd), None);
        assert!(p.bitmap().is_none());
    }

    /// The stamp and the performance card show the same number for the same GPS speed.
    #[test]
    fn stamp_speed_rounds_as_the_card() {
        for mph in [false, true] {
            for i in 0..=3000 {
                let mps = f64::from(i) * 0.0277;
                assert_eq!(
                    speed(Some(mps), mph).0,
                    crate::perfcard::speed_text(mps, mph),
                    "{mps} m/s"
                );
            }
        }
    }

    #[test]
    fn stamp_sizes_follow_elements() {
        let mut f = OverlayFrame {
            burnin: burnin(),
            local_s: Some(1_797_197_076),
            speed_mps: Some(8.6),
            position: Some((52.52, 13.405)),
        };
        let full = stamp(&f, Scale::Uhd).unwrap();
        assert_eq!(full.w % 16, 0);
        assert_eq!(full.h % 2, 0);
        assert_eq!(full.px.len(), (full.w * full.h) as usize);
        let small = stamp(&f, Scale::Fhd).unwrap();
        assert!(small.w < full.w && small.h < full.h);
        f.burnin.speed = false;
        f.burnin.gps = false;
        let dt = stamp(&f, Scale::Uhd).unwrap();
        assert!(dt.w < full.w);
        f.burnin.datetime = false;
        assert!(stamp(&f, Scale::Uhd).is_none());
        assert!(logo(&f.burnin, Scale::Uhd).is_some());
        f.burnin.logo = false;
        assert!(logo(&f.burnin, Scale::Uhd).is_none());
    }

    #[test]
    fn backgrounds_differ_in_alpha() {
        let f = OverlayFrame {
            burnin: burnin(),
            local_s: Some(1_797_197_076),
            speed_mps: None,
            position: None,
        };
        let alpha_at = |bg| {
            let mut f = f;
            f.burnin.background = bg;
            let b = stamp(&f, Scale::Fhd).unwrap();
            // A pixel inside the card, away from text and corners.
            b.px[(b.w * 4 + b.w / 2) as usize] >> 12
        };
        assert_eq!(alpha_at(Background::Solid), 15);
        assert_eq!(alpha_at(Background::Translucent), 10);
        assert_eq!(alpha_at(Background::None), 0);
    }

    /// Writes the overlay samples as PAM images (convert with ffmpeg) when
    /// `OSD_SAMPLES=dir` is set: a visual check against the Dots render.
    #[test]
    fn samples() {
        let Ok(dir) = std::env::var("OSD_SAMPLES") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        for bg in [Background::Translucent, Background::Solid, Background::None] {
            let mut f = OverlayFrame {
                burnin: burnin(),
                local_s: Some(1_797_197_076),
                speed_mps: Some(8.6),
                position: Some((12.97194, 77.59369)),
            };
            f.burnin.background = bg;
            for (name, bm) in [
                ("stamp", stamp(&f, Scale::Fhd).unwrap()),
                ("logo", logo(&f.burnin, Scale::Fhd).unwrap()),
                (
                    "perf-test",
                    PerfPainter::default()
                        .paint(&card("87", "4.37"), bg, Scale::Fhd)
                        .0
                        .clone(),
                ),
                (
                    "perf-laps",
                    PerfPainter::default()
                        .paint(&laps(-0.42), bg, Scale::Fhd)
                        .0
                        .clone(),
                ),
            ] {
                let mut out = format!(
                    "P7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n",
                    bm.w, bm.h
                )
                .into_bytes();
                for p in &bm.px {
                    let e = |v: u16| ((v & 15) * 17) as u8;
                    out.extend([e(p >> 8), e(p >> 4), e(*p), e(p >> 12)]);
                }
                std::fs::write(dir.join(format!("{name}-{bg:?}.pam")), out).unwrap();
            }
        }
    }
}
