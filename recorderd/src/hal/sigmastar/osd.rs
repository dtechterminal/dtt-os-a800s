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

use super::palette::Format;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        over_px(
            &mut self.px[(y as u32 * self.w + x as u32) as usize],
            rgb,
            a,
        );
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
        Bitmap {
            w: self.w,
            h: self.h,
            px: self.px.iter().map(|p| argb4444(*p)).collect(),
        }
    }
}

/// `rgb` at alpha `a` composited over the straight-alpha pixel `d`.
fn over_px(d: &mut [u8; 4], rgb: [u8; 3], a: u8) {
    if a == 0 {
        return;
    }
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

/// A straight-alpha RGBA pixel in ARGB4444.
fn argb4444(p: [u8; 4]) -> u16 {
    let q = |v: u8| (u16::from(v) * 15 + 127) / 255;
    (q(p[3]) << 12) | (q(p[0]) << 8) | (q(p[1]) << 4) | q(p[2])
}

/// A text pixel of coverage `a` in `rgb` over a flat card of black at alpha `bg`, as
/// [`flat_argb4444`] draws it.
fn flat_px(a: u8, rgb: [u8; 3], bg: u8) -> u16 {
    let q = |v: u32| ((v * 15 + 127) / 255) as u16;
    let da = u32::from(bg);
    if a == 0 {
        return q(da) << 12;
    }
    let sa = u32::from(a);
    let oa = sa + da * (255 - sa) / 255;
    let ch = |v: u8| q(u32::from(v) * sa / oa);
    (q(oa) << 12) | (ch(rgb[0]) << 8) | (ch(rgb[1]) << 4) | ch(rgb[2])
}

/// A text pixel of the outline style: coverage `a` in `rgb` over its outline `o` (the
/// coverage dilated), as [`finish`] draws it.
fn outline_px(a: u8, o: u8, rgb: [u8; 3]) -> u16 {
    let mut d = [0u8; 4];
    over_px(&mut d, [0, 0, 0], (u32::from(o) * 200 / 255) as u8);
    over_px(&mut d, rgb, a);
    argb4444(d)
}

/// The pixels the indexed canvas formats ([`super::palette`]) get palette entries for, most
/// needed first: the 16 of I4 (transparent, the two card backgrounds, every text colour solid,
/// the half-covered edge of white and grey text on each card, the outline style's outline and
/// its edges), then for I8 the edges of every colour at 12 coverages on each background and
/// the outline's alpha ramp. Built with the functions that draw the cards, so a pixel of a
/// card finds its own value.
pub fn palette_seeds() -> Vec<u16> {
    let mut v = vec![0, flat_px(0, WHITE, 170), flat_px(0, WHITE, 255)];
    let colours = [WHITE, GREY, AMBER, GREEN, STATE_BLUE, RED];
    v.extend(colours.iter().map(|c| flat_px(255, *c, 255)));
    for c in [WHITE, GREY] {
        v.extend([flat_px(128, c, 170), flat_px(128, c, 255)]);
    }
    v.extend([
        outline_px(0, 255, WHITE),
        outline_px(0, 128, WHITE),
        outline_px(128, 255, WHITE),
    ]);
    for c in colours {
        for k in 1..=12u32 {
            let a = (k * 255 / 13) as u8;
            v.extend([
                flat_px(a, c, 170),
                flat_px(a, c, 255),
                outline_px(a, 255, c),
            ]);
        }
    }
    v.extend((1..15u32).map(|k| outline_px(0, (k * 255 / 15) as u8, WHITE)));
    let mut seen = std::collections::HashSet::new();
    v.retain(|p| seen.insert(*p));
    v
}

/// The card alpha of a style's flat part (`None`: no card).
fn card_alpha(bg: Background) -> Option<u8> {
    match bg {
        Background::Solid => Some(255),
        Background::Translucent => Some(170),
        Background::None => None,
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
    // build.rs writes each face's glyphs in character order.
    let i = face.glyphs.binary_search_by_key(&ch, |g| g.ch).ok()?;
    Some(&face.glyphs[i])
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
    let px = layer
        .a
        .iter()
        .zip(&layer.rgb)
        .map(|(a, rgb)| flat_px(*a, *rgb, bg))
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
fn stamp_lines(t: &StampText) -> Vec<(&str, FaceSel, [u8; 3])> {
    let mut lines = Vec::new();
    if let Some((time, date)) = &t.td {
        lines.push((time.as_str(), FaceSel::Time, WHITE));
        lines.push((date.as_str(), FaceSel::Small, GREY));
    }
    if let Some(p) = &t.pos {
        lines.push((p.as_str(), FaceSel::Small, GREY));
    }
    lines
}

/// The width of the speed's numerals: room for three digits, or more for a longer text.
fn num_width(t: &StampText, scale: Scale) -> i32 {
    let sf = scale.speed();
    t.speed.as_ref().map_or(0, |(n, _)| {
        text_width(sf, "888").max(text_width(sf, n)) as i32
    })
}

/// Where everything of a stamp goes.
#[derive(Debug, Clone, PartialEq)]
struct StampGeom {
    w: u32,
    h: u32,
    k: i32,
    /// Width of the speed's numerals ([`num_width`]).
    num_w: i32,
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
    let lines = stamp_lines(t);
    let line_h = |f: &Face| f.ascent - f.descent;
    let col_h: i32 = lines.iter().map(|(_, f, _)| line_h(f.of(scale))).sum();
    let col_w = lines
        .iter()
        .map(|(s, f, _)| text_width(f.of(scale), s) as i32)
        .max()
        .unwrap_or(0);
    let speed_cap = sf.ascent * 72 / 100;
    // Room for three digits (299 km/h, 186 mph); a longer text widens it.
    let num_w = num_width(t, scale);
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
        num_w,
        speed,
        divider,
        col_x: x,
        col_y: (h as i32 - col_h) / 2,
    }
}

/// The stamp's items: the speed and its unit, the divider, the lines.
fn stamp_scene(t: &StampText, g: &StampGeom, scale: Scale) -> Scene {
    let mut items = Vec::new();
    if let (Some((n, u)), Some((cell, unit_x))) = (&t.speed, g.speed) {
        items.push(Item::Text {
            text: n.clone(),
            face: FaceSel::Speed,
            x: cell.right - text_width(scale.speed(), n) as i32,
            base: cell.base,
            rgb: WHITE,
        });
        items.push(Item::Text {
            text: (*u).to_owned(),
            face: FaceSel::Small,
            x: unit_x,
            base: cell.base,
            rgb: GREY,
        });
    }
    if let Some(x) = g.divider {
        let (top, bot) = (g.h as i32 * 25 / 100, g.h as i32 * 75 / 100);
        items.push(Item::Bar {
            x,
            y: top,
            w: 2 * g.k,
            h: bot - top,
            rgb: GREY,
            a: 90,
        });
    }
    let mut y = g.col_y;
    for (s, face, rgb) in stamp_lines(t) {
        let f = face.of(scale);
        items.push(Item::Text {
            text: s.to_owned(),
            face,
            x: g.col_x,
            base: y + f.ascent,
            rgb,
        });
        y += f.ascent - f.descent;
    }
    Scene::new(g.w, g.h, scale, t.bg, items)
}

/// The stamp card for `f`, or `None` when no stamp element is on.
pub fn stamp(f: &OverlayFrame, scale: Scale) -> Option<Bitmap> {
    let t = stamp_text(f)?;
    let g = stamp_geom(&t, scale);
    Some(stamp_scene(&t, &g, scale).full())
}

/// The stamp's bitmap, kept between frames. The speed changes with every GPS fix, the time
/// once a second, the position with the car: each redraws only the characters that changed
/// ([`retext`]). The whole stamp is drawn only when its layout changes (settings, the date,
/// a line of another length).
/// What the stamp's lines are made from: settings, local time, position, scale.
type StampKey = (BurnIn, Option<i64>, Option<(f64, f64)>, Scale);

#[derive(Debug, Default)]
pub struct StampPainter {
    /// What the lines were made from: they are formatted again only when it changes.
    key: Option<StampKey>,
    text: Option<StampText>,
    geom: Option<StampGeom>,
    scene: Option<Scene>,
    bm: Option<Bitmap>,
    glyphs: Glyphs,
    /// What the last [`StampPainter::paint`] changed.
    dirty: Dirty,
}

impl StampPainter {
    /// Brings the bitmap ([`StampPainter::bitmap`]) up to `f` and says what was drawn; `None`
    /// (and nothing kept) when no stamp element is on.
    pub fn paint(&mut self, f: &OverlayFrame, scale: Scale) -> Option<Painted> {
        self.dirty.clear();
        let key = (f.burnin, f.local_s, f.position, scale);
        let same_lines = self.key == Some(key);
        // With the same lines only the speed can change: it is swapped in place, the lines
        // neither formatted nor compared again (the case of every fix between two seconds).
        let (t, old) = match self.text.take() {
            Some(mut t) if same_lines => {
                let was = std::mem::replace(
                    &mut t.speed,
                    f.burnin.speed.then(|| speed(f.speed_mps, f.burnin.mph)),
                );
                let old = StampText {
                    bg: t.bg,
                    speed: was,
                    td: None,
                    pos: None,
                };
                (t, Some(old))
            }
            old => match stamp_text(f) {
                Some(t) => (t, old),
                None => {
                    self.reset();
                    return None;
                }
            },
        };
        // The layout changes only with the lines or a speed wider than three digits.
        let keep = same_lines
            && self
                .geom
                .as_ref()
                .is_some_and(|g| g.num_w == num_width(&t, scale));
        let g = match &self.geom {
            Some(g) if keep => g.clone(),
            _ => stamp_geom(&t, scale),
        };
        let Self {
            geom,
            scene,
            bm,
            glyphs,
            dirty,
            ..
        } = self;
        let painted = match (scene.as_mut(), bm.as_mut(), old.as_ref()) {
            (Some(sc), Some(bm), Some(old)) if geom.as_ref() == Some(&g) && sc.bg == t.bg => {
                let mut n = 0;
                if let (Some((was, _)), Some((now, _)), Some((cell, _))) =
                    (&old.speed, &t.speed, g.speed)
                    && was != now
                {
                    retext(sc, 0, now, Some(cell.right), WHITE, glyphs, bm, dirty);
                    n += 1;
                }
                let first =
                    if t.speed.is_some() { 2 } else { 0 } + usize::from(g.divider.is_some());
                let lines = if same_lines {
                    Vec::new()
                } else {
                    stamp_lines(old).into_iter().zip(stamp_lines(&t)).collect()
                };
                for (j, ((was, _, _), (now, _, rgb))) in lines.into_iter().enumerate() {
                    if was != now {
                        retext(sc, first + j, now, None, rgb, glyphs, bm, dirty);
                        n += 1;
                    }
                }
                if n == 0 {
                    Painted::Nothing
                } else {
                    Painted::Cells(n)
                }
            }
            _ => {
                let sc = stamp_scene(&t, &g, scale);
                let full = sc.full();
                dirty.push(Rect::all(full.w, full.h), None);
                *bm = Some(full);
                *scene = Some(sc);
                Painted::Full
            }
        };
        self.key = Some(key);
        self.text = Some(t);
        self.geom = Some(g);
        Some(painted)
    }

    /// The bitmap last painted.
    pub fn bitmap(&self) -> Option<&Bitmap> {
        self.bm.as_ref()
    }

    /// Pixels composed for partial redraws since the last reset ([`Glyphs`]).
    pub fn composed(&self) -> u64 {
        self.glyphs.composed
    }

    /// The parts of the bitmap the last [`StampPainter::paint`] changed (the whole bitmap
    /// after a full draw, nothing when nothing changed).
    pub fn dirty(&self) -> &[Rect] {
        &self.dirty.rects
    }

    /// The bitmap, the last paint's rectangles and their sprites' indices ([`ForCanvas`]).
    pub fn for_canvas(&mut self, f: Format) -> ForCanvas<'_> {
        for_canvas(&mut self.glyphs, &self.dirty, self.bm.as_ref(), f)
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

// ------------------------------------------------------------------ scenes

/// Which face of a [`Scale`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FaceSel {
    Speed,
    Time,
    Small,
}

impl FaceSel {
    fn of(self, scale: Scale) -> &'static Face {
        match self {
            Self::Speed => scale.speed(),
            Self::Time => scale.time(),
            Self::Small => scale.small(),
        }
    }
}

/// One thing a card draws, in drawing order: where two cover a pixel, the one covering more
/// wins (the first on a tie), as [`Layer::put`] has it.
#[derive(Debug, Clone, PartialEq)]
enum Item {
    /// Text with its first character's pen at `x` and its baseline at `base`.
    Text {
        text: String,
        face: FaceSel,
        x: i32,
        base: i32,
        rgb: [u8; 3],
    },
    /// A filled rectangle at coverage `a` (the stamp's divider).
    Bar {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        rgb: [u8; 3],
        a: u8,
    },
}

/// What a card draws: placed items over its background. The whole card is drawn from it,
/// and any part of the card's flat inside can be drawn again from it alone ([`compose`]).
#[derive(Debug, Clone, PartialEq)]
struct Scene {
    w: u32,
    h: u32,
    scale: Scale,
    bg: Background,
    radius: u32,
    outline: i32,
    items: Vec<Item>,
    /// Where each item's ink lies ([`item_ext`]).
    ext: Vec<Ext>,
}

impl Scene {
    fn new(w: u32, h: u32, scale: Scale, bg: Background, items: Vec<Item>) -> Self {
        let k = scale.k();
        let mut s = Self {
            w,
            h,
            scale,
            bg,
            radius: 16 * k,
            outline: k as i32 + 1,
            items,
            ext: Vec::new(),
        };
        let r = s.r();
        s.ext = s.items.iter().map(|it| item_ext(it, scale, r)).collect();
        s
    }

    /// The whole card.
    fn full(&self) -> Bitmap {
        let mut layer = Layer::new(self.w, self.h);
        for it in &self.items {
            match it {
                Item::Text {
                    text,
                    face,
                    x,
                    base,
                    rgb,
                } => {
                    draw(&mut layer, face.of(self.scale), text, *x, *base, *rgb);
                }
                Item::Bar { x, y, w, h, rgb, a } => {
                    for yy in *y..y + h {
                        for xx in *x..x + w {
                            layer.put(xx, yy, *rgb, *a);
                        }
                    }
                }
            }
        }
        finish(layer, self.bg, self.radius, self.outline)
    }

    /// How far the style's outline reaches past the ink (0 with a card).
    fn r(&self) -> i32 {
        if self.bg == Background::None {
            self.outline
        } else {
            0
        }
    }
}

/// A character's coverage and, for the outline style, its outline (`r` pixels around the
/// ink), placed relative to its pen and baseline.
#[derive(Debug, Default)]
struct Maps {
    x0: i32,
    y0: i32,
    w: i32,
    h: i32,
    a: Vec<u8>,
    o: Vec<u8>,
}

/// Where the ink of `ch` drawn at `pen` lies, `r` pixels around it, as (x0, y0 from the
/// baseline, x1, y1); `None` for a character without ink.
fn ink_box(face: &Face, ch: char, pen: i32, r: i32) -> Option<(i32, i32, i32, i32)> {
    let g = glyph(face, ch).filter(|g| g.w > 0)?;
    let adv = advance(face, ch) as i32;
    let extra = if ch.is_ascii_digit() {
        (adv - g.advance as i32) / 2
    } else {
        0
    };
    let x = pen + extra + g.left;
    Some((x - r, g.top - r, x + g.w as i32 + r, g.top + g.h as i32 + r))
}

fn glyph_maps(face: &Face, ch: char, r: i32) -> Maps {
    let (Some(g), Some((x0, y0, _, _))) = (glyph(face, ch), ink_box(face, ch, 0, r)) else {
        return Maps::default();
    };
    let (w, h) = (g.w as i32 + 2 * r, g.h as i32 + 2 * r);
    let mut layer = Layer::new(w as u32, h as u32);
    let data = &BLOB[g.off..g.off + (g.w * g.h) as usize];
    layer.coverage(r, r, g.w, g.h, data, WHITE);
    let o = if r > 0 { layer.dilated(r) } else { Vec::new() };
    Maps {
        x0,
        y0,
        w,
        h,
        a: layer.a,
        o,
    }
}

/// Where an item's ink lies with the outline, card coordinates (x0, y0, x1, y1; empty when
/// x0 ≥ x1).
type Ext = (i32, i32, i32, i32);

fn item_ext(it: &Item, scale: Scale, r: i32) -> Ext {
    match it {
        Item::Text {
            text,
            face,
            x,
            base,
            ..
        } => {
            let f = face.of(scale);
            let mut e = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            let mut pen = *x;
            for ch in text.chars() {
                if let Some((x0, y0, x1, y1)) = ink_box(f, ch, pen, r) {
                    e = (
                        e.0.min(x0),
                        e.1.min(base + y0),
                        e.2.max(x1),
                        e.3.max(base + y1),
                    );
                }
                pen += advance(f, ch) as i32;
            }
            e
        }
        Item::Bar { x, y, w, h, .. } => (x - r, y - r, x + w + r, y + h + r),
    }
}

fn meets(e: Ext, rc: Rect) -> bool {
    e.0 < (rc.x + rc.w) as i32
        && e.2 > rc.x as i32
        && e.1 < (rc.y + rc.h) as i32
        && e.3 > rc.y as i32
}

/// Sprite key: scale, face, character, colour, style, and the rectangle relative to the
/// character's pen and baseline.
type SpriteKey = (
    Scale,
    FaceSel,
    char,
    [u8; 3],
    Background,
    i32,
    i32,
    u32,
    u32,
);

/// FNV-1a for the glyph tables: their keys are a few small numbers of our own, so SipHash's
/// protection against chosen keys buys nothing, and every redrawn character looks one up.
#[derive(Debug, Default, Clone, Copy)]
struct Fnv(u64);

impl std::hash::Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for b in bytes {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }
}

type Map<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<Fnv>>;

/// What redrawing parts of cards needs again and again: every character's maps (made once,
/// so no glyph is ever outlined twice), per colour and card coverage to pixel, and the
/// finished pixels of characters that stand alone (a new digit is then a copy).
#[derive(Debug, Default)]
pub struct Glyphs {
    maps: Map<(Scale, FaceSel, char, i32), Maps>,
    flat: Map<([u8; 3], u8), [u16; 256]>,
    sprites: Map<SpriteKey, Vec<u16>>,
    /// Palette indices of sprites (I4's or I8's), for the indexed canvases ([`for_canvas`]).
    indices: Map<(SpriteKey, bool), Vec<u8>>,
    /// Pixels composed so far (sprite copies not counted): the painting work, which the
    /// overlay budget test holds down.
    composed: u64,
}

impl Glyphs {
    /// Sprites kept at most (about 20 KB each at 4K): far more than the digits of every face
    /// and colour in use.
    const SPRITES: usize = 400;

    fn maps(&mut self, scale: Scale, face: FaceSel, ch: char, r: i32) -> &Maps {
        self.maps
            .entry((scale, face, ch, r))
            .or_insert_with(|| glyph_maps(face.of(scale), ch, r))
    }

    fn flat(&mut self, rgb: [u8; 3], bg: u8) -> &[u16; 256] {
        self.flat.entry((rgb, bg)).or_insert_with(|| {
            let mut t = [0u16; 256];
            for (a, v) in t.iter_mut().enumerate() {
                *v = flat_px(a as u8, rgb, bg);
            }
            t
        })
    }
}

/// Draws rectangle `rc` of `s` into `bm` again, exactly as [`Scene::full`] has it there. Only
/// for the card's flat inside (clear of its rounded corners), where every pixel depends only
/// on the items covering it.
fn compose(s: &Scene, rc: Rect, g: &mut Glyphs, bm: &mut Bitmap) {
    g.composed += u64::from(rc.w * rc.h);
    let r = s.r();
    let (w, h) = (rc.w as usize, rc.h as usize);
    let (rx, ry) = (rc.x as i32, rc.y as i32);
    let (rx1, ry1) = (rx + w as i32, ry + h as i32);
    let mut a = vec![0u8; w * h];
    let mut o = vec![0u8; if r > 0 { w * h } else { 0 }];
    // Colour per pixel, as an index into `cols`.
    let mut c = vec![0u8; w * h];
    let mut cols: Vec<[u8; 3]> = Vec::new();
    for (it, e) in s.items.iter().zip(&s.ext) {
        if !meets(*e, rc) {
            continue;
        }
        let rgb = match it {
            Item::Text { rgb, .. } | Item::Bar { rgb, .. } => *rgb,
        };
        let ci = match cols.iter().position(|x| *x == rgb) {
            Some(i) => i as u8,
            None => {
                cols.push(rgb);
                (cols.len() - 1) as u8
            }
        };
        match it {
            Item::Text {
                text,
                face,
                x,
                base,
                ..
            } => {
                let f = face.of(s.scale);
                let mut pen = *x;
                for ch in text.chars() {
                    let adv = advance(f, ch) as i32;
                    let m = g.maps(s.scale, *face, ch, r);
                    let (mx, my) = (pen + m.x0, base + m.y0);
                    pen += adv;
                    let (x0, x1) = (mx.max(rx), (mx + m.w).min(rx1));
                    let (y0, y1) = (my.max(ry), (my + m.h).min(ry1));
                    if x0 >= x1 || y0 >= y1 {
                        continue;
                    }
                    let n = (x1 - x0) as usize;
                    for y in y0..y1 {
                        let src = ((y - my) * m.w + (x0 - mx)) as usize;
                        let dst = (y - ry) as usize * w + (x0 - rx) as usize;
                        let ms = &m.a[src..src + n];
                        let (ad, cd) = (&mut a[dst..dst + n], &mut c[dst..dst + n]);
                        for ((av, cv), mv) in ad.iter_mut().zip(cd.iter_mut()).zip(ms) {
                            if *mv > *av {
                                *av = *mv;
                                *cv = ci;
                            }
                        }
                        if r > 0 {
                            let (os, od) = (&m.o[src..src + n], &mut o[dst..dst + n]);
                            for (ov, mv) in od.iter_mut().zip(os) {
                                *ov = (*ov).max(*mv);
                            }
                        }
                    }
                }
            }
            Item::Bar {
                x,
                y,
                w: bw,
                h: bh,
                a: ba,
                ..
            } => {
                for yy in (y - r).max(ry)..(y + bh + r).min(ry1) {
                    for xx in (x - r).max(rx)..(x + bw + r).min(rx1) {
                        let di = (yy - ry) as usize * w + (xx - rx) as usize;
                        let dx = (x - xx).max(xx - (x + bw - 1)).max(0);
                        let dy = (y - yy).max(yy - (y + bh - 1)).max(0);
                        if dx == 0 && dy == 0 && *ba > a[di] {
                            a[di] = *ba;
                            c[di] = ci;
                        }
                        if r > 0 && dx * dx + dy * dy <= r * r + r {
                            o[di] = o[di].max(*ba);
                        }
                    }
                }
            }
        }
    }
    let bw = bm.w as usize;
    match card_alpha(s.bg) {
        Some(bg) => {
            let luts: Vec<[u16; 256]> = cols.iter().map(|rgb| *g.flat(*rgb, bg)).collect();
            let empty = flat_px(0, WHITE, bg);
            for yy in 0..h {
                let row = (ry as usize + yy) * bw + rx as usize;
                let out = &mut bm.px[row..row + w];
                let (ar, cr) = (&a[yy * w..(yy + 1) * w], &c[yy * w..(yy + 1) * w]);
                for ((p, av), cv) in out.iter_mut().zip(ar).zip(cr) {
                    *p = match luts.get(usize::from(*cv)) {
                        Some(t) => t[usize::from(*av)],
                        None => empty,
                    };
                }
            }
        }
        None => {
            for yy in 0..h {
                let row = (ry as usize + yy) * bw + rx as usize;
                for xx in 0..w {
                    let i = yy * w + xx;
                    let rgb = cols.get(usize::from(c[i])).copied().unwrap_or(WHITE);
                    bm.px[row + xx] = if a[i] == 0 && o[i] == 0 {
                        0
                    } else {
                        outline_px(a[i], o[i], rgb)
                    };
                }
            }
        }
    }
}

/// Whether nothing of `s` but character `k` of item `i` reaches into `rc` (its pixels then
/// depend on that character alone).
fn alone(s: &Scene, i: usize, k: usize, rc: Rect) -> bool {
    let r = s.r();
    for (j, (it, e)) in s.items.iter().zip(&s.ext).enumerate() {
        if !meets(*e, rc) {
            continue;
        }
        if j != i {
            return false;
        }
        let Item::Text {
            text,
            face,
            x,
            base,
            ..
        } = it
        else {
            return false;
        };
        let f = face.of(s.scale);
        let mut pen = *x;
        for (n, ch) in text.chars().enumerate() {
            if n != k
                && let Some((x0, y0, x1, y1)) = ink_box(f, ch, pen, r)
                && meets((x0, base + y0, x1, base + y1), rc)
            {
                return false;
            }
            pen += advance(f, ch) as i32;
        }
    }
    true
}

/// Changes text item `i` of `s` to `text` in `rgb` (right-aligned at `right`, else at its x)
/// and draws again into `bm` only what that changes, adding the rectangles to `dirty`: the
/// characters that differ when the two line up (tabular digits: usually the last one or two
/// at 10 Hz), else the span of both texts. A character that stands alone in its rectangle
/// (a digit) is copied from [`Glyphs`] after its first drawing.
#[allow(clippy::too_many_arguments)]
fn retext(
    s: &mut Scene,
    i: usize,
    text: &str,
    right: Option<i32>,
    rgb: [u8; 3],
    g: &mut Glyphs,
    bm: &mut Bitmap,
    dirty: &mut Dirty,
) {
    let (scale, r, bg) = (s.scale, s.r(), s.bg);
    let Item::Text {
        text: old,
        face,
        x,
        base,
        rgb: was,
    } = &mut s.items[i]
    else {
        return;
    };
    let (fs, f) = (*face, face.of(scale));
    let nx = right.map_or(*x, |rt| rt - text_width(f, text) as i32);
    if old == text && *x == nx && *was == rgb {
        return;
    }
    let base = *base;
    // Columns (with the advance) and rows (from the baseline) of a character's ink.
    let ink = |ch: char, pen: i32| -> (i32, i32, i32, i32) {
        let adv = advance(f, ch) as i32;
        match ink_box(f, ch, pen, 0) {
            Some((x0, y0, x1, y1)) => (x0.min(pen), y0, x1.max(pen + adv), y1),
            None => (pen, 0, pen + adv, 0),
        }
    };
    let lined_up = old.chars().count() == text.chars().count()
        && *x == nx
        && *was == rgb
        && old
            .chars()
            .zip(text.chars())
            .all(|(a, b)| advance(f, a) == advance(f, b));
    // (character index, its pen, columns and rows to draw); index None: a span of the item.
    let mut parts: Vec<(Option<usize>, i32, Ext)> = Vec::new();
    if lined_up {
        // Rows of every digit, so a digit's rectangle is the same whatever it replaces.
        let (dt, db) = digit_extent(f);
        let mut pen = *x;
        for (k, (a, b)) in old.chars().zip(text.chars()).enumerate() {
            if a != b {
                let (l0, t0, r0, b0) = ink(a, pen);
                let (l1, t1, r1, b1) = ink(b, pen);
                let bx = (
                    l0.min(l1),
                    t0.min(t1).min(dt),
                    r0.max(r1),
                    b0.max(b1).max(db),
                );
                parts.push((Some(k), pen, bx));
            }
            pen += advance(f, a) as i32;
        }
    } else {
        let mut span = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for (t, x0) in [(old.as_str(), *x), (text, nx)] {
            let mut pen = x0;
            for ch in t.chars() {
                let (l, t, rt, b) = ink(ch, pen);
                span = (span.0.min(l), span.1.min(t), span.2.max(rt), span.3.max(b));
                pen += advance(f, ch) as i32;
            }
        }
        if span.0 < span.2 {
            parts.push((None, nx, span));
        }
    }
    *old = text.to_owned();
    *x = nx;
    *was = rgb;
    s.ext[i] = item_ext(&s.items[i], scale, r);
    let chars: Vec<char> = text.chars().collect();
    for (k, pen, (l, t, rt, b)) in parts {
        let (x0, y0, w, h) = (l - r, base + t - r, rt - l + 2 * r, b - t + 2 * r);
        let Some(rc) = Rect::clipped(x0, y0, w, h, bm.w, bm.h) else {
            continue;
        };
        let whole = (rc.w as i32, rc.h as i32) == (w, h);
        let sprite = match k.filter(|k| whole && alone(s, i, *k, rc)) {
            Some(k) => {
                let key = (
                    scale,
                    fs,
                    chars[k],
                    rgb,
                    bg,
                    x0 - pen,
                    y0 - base,
                    rc.w,
                    rc.h,
                );
                let bw = bm.w as usize;
                let rows = (rc.y..rc.y + rc.h).map(|y| y as usize * bw + rc.x as usize);
                match g.sprites.get(&key) {
                    Some(px) => {
                        for (row, src) in rows.zip(px.chunks_exact(rc.w as usize)) {
                            bm.px[row..row + src.len()].copy_from_slice(src);
                        }
                    }
                    None => {
                        compose(s, rc, g, bm);
                        if g.sprites.len() >= Glyphs::SPRITES {
                            g.sprites.clear();
                            g.indices.clear();
                        }
                        let px = rows
                            .flat_map(|row| bm.px[row..row + rc.w as usize].iter().copied())
                            .collect();
                        g.sprites.insert(key, px);
                    }
                }
                Some(key)
            }
            None => {
                compose(s, rc, g, bm);
                None
            }
        };
        dirty.push(rc, sprite);
    }
}

/// The rectangles a paint changed, each with the sprite it was copied from, if it was.
#[derive(Debug, Default)]
pub struct Dirty {
    rects: Vec<Rect>,
    sprites: Vec<Option<SpriteKey>>,
}

impl Dirty {
    fn clear(&mut self) {
        self.rects.clear();
        self.sprites.clear();
    }

    fn push(&mut self, r: Rect, sprite: Option<SpriteKey>) {
        self.rects.push(r);
        self.sprites.push(sprite);
    }
}

/// What a canvas needs from a painter: its bitmap, the rectangles the last paint changed, and
/// for each the palette indices of format `f` when it was copied from a sprite (`None` for the
/// others, and for ARGB4444). The indices of a sprite are made once per format and kept with
/// it, so an indexed canvas copies a repeated character instead of encoding it again.
pub type ForCanvas<'a> = (Option<&'a Bitmap>, &'a [Rect], Vec<Option<&'a [u8]>>);

fn for_canvas<'a>(
    g: &'a mut Glyphs,
    d: &'a Dirty,
    bm: Option<&'a Bitmap>,
    f: Format,
) -> ForCanvas<'a> {
    let (Some(b), false) = (bm, f == Format::Argb4444) else {
        return (bm, &d.rects, vec![None; d.rects.len()]);
    };
    let i4 = matches!(f, Format::I4 { .. });
    for (rc, k) in d.rects.iter().zip(&d.sprites) {
        let Some(k) = k else { continue };
        g.indices.entry((*k, i4)).or_insert_with(|| {
            let w = rc.w as usize;
            let mut out = vec![0u8; w * rc.h as usize];
            for (o, y) in out.chunks_exact_mut(w).zip(rc.y..rc.y + rc.h) {
                let at = (y * b.w + rc.x) as usize;
                f.indices(&b.px[at..at + w], o);
            }
            out
        });
    }
    let g = &*g;
    let rows = d
        .sprites
        .iter()
        .map(|k| k.and_then(|k| g.indices.get(&(k, i4))).map(Vec::as_slice))
        .collect();
    (bm, &d.rects, rows)
}

// ------------------------------------------------------------------ performance card

/// How far the digits of `face` reach above (negative) and below the baseline.
fn digit_extent(face: &Face) -> (i32, i32) {
    let mut top = 0;
    let mut bottom = 0;
    for g in ('0'..='9').filter_map(|c| glyph(face, c)) {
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

/// The card's items. The speed, the timer and (on a lap card) the delta come last, in that
/// order (the ones redrawn at the sample rate).
fn perf_scene(c: &Card, g: &PerfGeom, bg: Background, scale: Scale) -> Scene {
    let text = |text: &str, face: FaceSel, x: i32, base: i32, rgb: [u8; 3]| Item::Text {
        text: text.to_owned(),
        face,
        x,
        base,
        rgb,
    };
    let at = |s: &str, face: FaceSel, right: i32| right - text_width(face.of(scale), s) as i32;
    let right = g.w as i32 - g.pad_x;
    let mut items = vec![
        text(&c.title, FaceSel::Small, g.pad_x, g.head_base, GREY),
        text(
            &c.state,
            FaceSel::Small,
            at(&c.state, FaceSel::Small, right),
            g.head_base,
            tone(c.state_tone),
        ),
        text(c.unit, FaceSel::Small, g.unit_x, g.main_base, GREY),
        text(
            c.timer_unit,
            FaceSel::Small,
            g.timer_unit_x,
            g.main_base,
            GREY,
        ),
    ];
    // Row values line up under the timer.
    let vr = g.timer.right.max(g.pad_x + g.rows_w);
    for ((l, v), base) in c.rows.iter().zip(&g.row_base) {
        items.push(text(l, FaceSel::Small, g.pad_x, *base, GREY));
        items.push(text(
            v,
            FaceSel::Small,
            at(v, FaceSel::Small, vr),
            *base,
            WHITE,
        ));
    }
    items.push(text(
        &c.speed,
        FaceSel::Speed,
        at(&c.speed, FaceSel::Speed, g.speed.right),
        g.speed.base,
        WHITE,
    ));
    items.push(text(
        &c.timer,
        FaceSel::Speed,
        at(&c.timer, FaceSel::Speed, g.timer.right),
        g.timer.base,
        tone(c.timer_tone),
    ));
    if let (Some(cell), Some((d, t))) = (g.delta, &c.delta) {
        items.push(text(
            d,
            FaceSel::Time,
            at(d, FaceSel::Time, cell.right),
            cell.base,
            tone(*t),
        ));
    }
    Scene::new(g.w, g.h, scale, bg, items)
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
    scene: Option<Scene>,
    bm: Option<Bitmap>,
    glyphs: Glyphs,
    /// What the last [`PerfPainter::paint`] changed.
    dirty: Dirty,
}

impl PerfPainter {
    /// Brings the bitmap up to `c` and returns it with what was drawn.
    pub fn paint(&mut self, c: &Card, bg: Background, scale: Scale) -> (&Bitmap, Painted) {
        let slow = slow_key(c, bg, scale);
        let f = fast(c);
        let Self {
            slow: was,
            fast: old,
            geom,
            scene,
            bm,
            glyphs,
            dirty,
        } = self;
        dirty.clear();
        let painted = match (geom.as_ref(), scene.as_mut(), bm.as_mut()) {
            (Some(g), Some(sc), Some(bm)) if was.as_ref() == Some(&slow) => {
                // The fast items are the last two or three ([`perf_scene`]).
                let first = 4 + 2 * c.rows.len();
                let o = old.as_ref();
                let mut n = 0;
                if o.is_none_or(|o| o.0 != f.0) {
                    let right = Some(g.speed.right);
                    retext(sc, first, &c.speed, right, WHITE, glyphs, bm, dirty);
                    n += 1;
                }
                if o.is_none_or(|o| o.1 != f.1) {
                    let (right, rgb) = (Some(g.timer.right), tone(c.timer_tone));
                    retext(sc, first + 1, &c.timer, right, rgb, glyphs, bm, dirty);
                    n += 1;
                }
                if o.is_none_or(|o| o.2 != f.2)
                    && let (Some(cell), Some((d, t))) = (g.delta, &c.delta)
                {
                    retext(
                        sc,
                        first + 2,
                        d,
                        Some(cell.right),
                        tone(*t),
                        glyphs,
                        bm,
                        dirty,
                    );
                    n += 1;
                }
                if n == 0 {
                    Painted::Nothing
                } else {
                    Painted::Cells(n)
                }
            }
            _ => {
                let g = perf_geom(c, scale);
                let sc = perf_scene(c, &g, bg, scale);
                let full = sc.full();
                dirty.push(Rect::all(full.w, full.h), None);
                *bm = Some(full);
                *scene = Some(sc);
                *geom = Some(g);
                *was = Some(slow);
                Painted::Full
            }
        };
        *old = Some(f);
        (self.bm.as_ref().expect("bitmap"), painted)
    }

    /// The parts of the bitmap the last [`PerfPainter::paint`] changed (the whole bitmap
    /// after a full draw, nothing when nothing changed).
    pub fn dirty(&self) -> &[Rect] {
        &self.dirty.rects
    }

    /// The bitmap, the last paint's rectangles and their sprites' indices ([`ForCanvas`]).
    pub fn for_canvas(&mut self, f: Format) -> ForCanvas<'_> {
        for_canvas(&mut self.glyphs, &self.dirty, self.bm.as_ref(), f)
    }

    /// The bitmap last painted.
    pub fn bitmap(&self) -> Option<&Bitmap> {
        self.bm.as_ref()
    }

    /// Pixels composed for partial redraws since the last reset ([`Glyphs`]).
    pub fn composed(&self) -> u64 {
        self.glyphs.composed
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
                    assert!(dirty.len() >= usize::from(n), "{dirty:?}");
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

    /// A 10 Hz step redraws the changed digits, not the whole cell, in every style; a new
    /// length or a delta changing colour redraws the span of both texts.
    #[test]
    fn perf_redraws_only_changed_characters() {
        for bg in [Background::Translucent, Background::None] {
            let mut p = PerfPainter::default();
            p.paint(&card("72", "4.37"), bg, Scale::Uhd);
            let timer = p.geom.as_ref().expect("geom").timer;
            p.paint(&card("72", "4.38"), bg, Scale::Uhd);
            let d = p.dirty().to_vec();
            assert_eq!(d.len(), 1);
            assert!((d[0].w as i32) < timer.w / 3, "{d:?} of {timer:?}");
            assert!(d[0].x as i32 >= timer.x && (d[0].x + d[0].w) as i32 <= timer.x + timer.w);
            // A new length: both texts' span, within the cell.
            p.paint(&card("72", "10.38"), bg, Scale::Uhd);
            let d = p.dirty()[0];
            assert!(
                d.w as i32 > timer.w / 2 && d.w as i32 <= timer.w,
                "{d:?} of {timer:?}"
            );
        }
        // A delta that changes tone: the delta's span.
        let mut l = PerfPainter::default();
        l.paint(&laps(-0.42), Background::Translucent, Scale::Uhd);
        let dc = l.geom.as_ref().expect("geom").delta.expect("delta cell");
        l.paint(&laps(0.42), Background::Translucent, Scale::Uhd);
        let d = l.dirty()[0];
        assert!(
            d.w as i32 > dc.w / 2 && d.w as i32 <= dc.w,
            "{d:?} of {dc:?}"
        );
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
                        // Dirty rectangles inside the speed's cell, holding every change.
                        let cell = stamp_geom(&stamp_text(&fb).expect("text"), scale)
                            .speed
                            .expect("speed cell")
                            .0;
                        let dirty = p.dirty().to_vec();
                        assert!((1..=3).contains(&dirty.len()), "{label}: {dirty:?}");
                        for d in &dirty {
                            assert!(
                                d.x as i32 >= cell.x
                                    && d.y as i32 >= cell.y
                                    && (d.x + d.w) as i32 <= cell.x + cell.w
                                    && (d.y + d.h) as i32 <= cell.y + cell.h,
                                "{label}: {d:?} outside {cell:?}"
                            );
                        }
                        let inside = |px: u32, py: u32| {
                            dirty
                                .iter()
                                .any(|d| px >= d.x && px < d.x + d.w && py >= d.y && py < d.y + d.h)
                        };
                        for (i, (x, y)) in before.px.iter().zip(&inc.px).enumerate() {
                            if x != y {
                                let (px, py) = (i as u32 % inc.w, i as u32 / inc.w);
                                assert!(
                                    inside(px, py),
                                    "{label}: pixel {px},{py} changed outside {dirty:?}"
                                );
                            }
                        }
                        let area: u32 = dirty.iter().map(|d| d.w * d.h).sum();
                        assert!(area < inc.w * inc.h / 4, "{label}: {dirty:?}");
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
                let col_w = stamp_lines(&t)
                    .iter()
                    .map(|(s, f, _)| text_width(f.of(scale), s) as i32)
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

    /// A new second, date or position redraws only its line, pixel-identical to a whole
    /// draw; a new style or size draws the stamp whole; the same frame draws nothing.
    #[test]
    fn stamp_redraws_only_the_line_that_changed() {
        for bg in [Background::Translucent, Background::Solid, Background::None] {
            for scale in [Scale::Fhd, Scale::Uhd] {
                let mut p = StampPainter::default();
                let mut f = frame(Some(10.0));
                f.burnin.background = bg;
                assert_eq!(p.paint(&f, scale), Some(Painted::Full));
                assert_eq!(p.paint(&f, scale), Some(Painted::Nothing));
                for step in 0..6 {
                    let before = p.bitmap().expect("bitmap").clone();
                    match step {
                        // 21:24:36 → :37, then a minute and an hour later.
                        0 => f.local_s = f.local_s.map(|t| t + 1),
                        1 => f.local_s = f.local_s.map(|t| t + 23),
                        2 => f.local_s = f.local_s.map(|t| t + 3600),
                        // The car moved.
                        3 => f.position = Some((12.97195, 77.59371)),
                        4 => f.position = Some((12.98805, 77.60001)),
                        // Speed and second at once (a tick).
                        _ => {
                            f.local_s = f.local_s.map(|t| t + 1);
                            f.speed_mps = Some(11.0);
                        }
                    }
                    let what = p.paint(&f, scale);
                    let label = format!("{bg:?} {scale:?} step {step}");
                    assert_eq!(
                        what,
                        Some(Painted::Cells(if step == 5 { 2 } else { 1 })),
                        "{label}"
                    );
                    let inc = p.bitmap().expect("bitmap");
                    let full = stamp(&f, scale).expect("stamp");
                    assert!(inc.px == full.px, "{label}");
                    let area: u32 = p.dirty().iter().map(|r| r.w * r.h).sum();
                    assert!(area < inc.w * inc.h / 5, "{label}: {area}");
                    for (i, (x, y)) in before.px.iter().zip(&inc.px).enumerate() {
                        if x != y {
                            let (px, py) = (i as u32 % inc.w, i as u32 / inc.w);
                            assert!(
                                p.dirty().iter().any(|d| px >= d.x
                                    && px < d.x + d.w
                                    && py >= d.y
                                    && py < d.y + d.h),
                                "{label}: pixel {px},{py} outside {:?}",
                                p.dirty()
                            );
                        }
                    }
                }
                let mut g = f;
                g.burnin.background = match bg {
                    Background::Solid => Background::Translucent,
                    _ => Background::Solid,
                };
                assert_eq!(p.paint(&g, scale), Some(Painted::Full));
            }
        }
        let mut p = StampPainter::default();
        let mut f = frame(Some(10.0));
        p.paint(&f, Scale::Uhd);
        assert_eq!(p.paint(&f, Scale::Fhd), Some(Painted::Full));
        // Nothing on: no stamp, nothing kept.
        f.burnin.speed = false;
        f.burnin.datetime = false;
        f.burnin.gps = false;
        assert_eq!(p.paint(&f, Scale::Fhd), None);
        assert!(p.bitmap().is_none());
    }

    /// Copied digits ([`Glyphs`] sprites) give exactly what a whole draw gives, over a sweep
    /// that reuses every digit, in every style, on the stamp and on the card.
    #[test]
    fn copied_digits_match_a_full_draw() {
        for bg in [Background::Translucent, Background::Solid, Background::None] {
            for scale in [Scale::Fhd, Scale::Uhd] {
                let mut p = StampPainter::default();
                let mut q = PerfPainter::default();
                let mut f = OverlayFrame {
                    burnin: BurnIn {
                        background: bg,
                        ..burnin()
                    },
                    ..frame(None)
                };
                // 4K: 0, 17, 34 … 187 still repeats every tens digit and the ones 0 and 7.
                let step = if scale == Scale::Uhd { 17 } else { 3 };
                for kmh in (0..200).step_by(step) {
                    f.speed_mps = Some(f64::from(kmh) / 3.6);
                    f.local_s = f.local_s.map(|t| t + 1);
                    p.paint(&f, scale);
                    let full = stamp(&f, scale).expect("stamp");
                    assert!(
                        p.bitmap().expect("bitmap").px == full.px,
                        "{bg:?} {scale:?} {kmh}"
                    );
                    let c = card(&kmh.to_string(), &format!("{}.{:02}", kmh / 10, kmh % 100));
                    let inc = q.paint(&c, bg, scale).0.px.clone();
                    let full = PerfPainter::default().paint(&c, bg, scale).0.px.clone();
                    assert!(inc == full, "card {bg:?} {scale:?} {kmh}");
                }
            }
        }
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
