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

use crate::hal::{Background, BurnIn, DateStyle, OverlayFrame};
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
        for y in 0..h {
            for x in 0..w {
                let a = data[(y * w + x) as usize];
                self.put(x0 + x as i32, y0 + y as i32, rgb, a);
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

/// Composites `layer` over a card in `style` and returns the bitmap.
fn finish(layer: Layer, bg: Background, radius: u32, outline: i32) -> Bitmap {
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

/// Speed text and unit.
pub fn speed(mps: Option<f64>, mph: bool) -> (String, &'static str) {
    let unit = if mph { "mph" } else { "km/h" };
    match mps {
        Some(v) => {
            let n = if mph { v * 2.236_936 } else { v * 3.6 };
            (format!("{}", n.round().max(0.0) as u32), unit)
        }
        None => ("--".into(), unit),
    }
}

fn round_up(v: u32, to: u32) -> u32 {
    v.div_ceil(to) * to
}

/// The stamp card for `f`, or `None` when no stamp element is on.
pub fn stamp(f: &OverlayFrame, scale: Scale) -> Option<Bitmap> {
    let b = &f.burnin;
    let k = scale.k() as i32;
    let (sf, tf, mf) = (scale.speed(), scale.time(), scale.small());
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
    let (pad_x, pad_y, gap) = (32 * k, 22 * k, 12 * k);
    // Column lines: (text, face, colour).
    let mut lines: Vec<(String, &Face, [u8; 3])> = Vec::new();
    if let Some((t, d)) = &td {
        lines.push((t.clone(), tf, WHITE));
        lines.push((d.clone(), mf, GREY));
    }
    if let Some(p) = &pos {
        lines.push((p.clone(), mf, GREY));
    }
    let line_h = |f: &Face| f.ascent - f.descent;
    let col_h: i32 = lines.iter().map(|(_, f, _)| line_h(f)).sum();
    let col_w = lines
        .iter()
        .map(|(s, f, _)| text_width(f, s) as i32)
        .max()
        .unwrap_or(0);
    let speed_cap = sf.ascent * 72 / 100;
    let speed_w = speed.as_ref().map_or(0, |(n, u)| {
        text_width(sf, n) as i32 + gap + text_width(mf, u) as i32
    });
    let divider = speed.is_some() && !lines.is_empty();
    let inner_h = col_h.max(if speed.is_some() { speed_cap } else { 0 });
    let w = pad_x * 2 + speed_w + col_w + if divider { 2 * 28 * k + 2 * k } else { 0 };
    let h = inner_h + pad_y * 2;
    let (w, h) = (round_up(w as u32, 16), round_up(h as u32, 2));
    let mut layer = Layer::new(w, h);
    let mut x = pad_x;
    if let Some((n, u)) = &speed {
        // Numerals' cap height centred in the card.
        let base = (h as i32 + speed_cap) / 2;
        let end = draw(&mut layer, sf, n, x, base, WHITE);
        draw(&mut layer, mf, u, end + gap, base, GREY);
        x += speed_w;
    }
    if divider {
        x += 28 * k;
        let (top, bot) = (h as i32 * 25 / 100, h as i32 * 75 / 100);
        for yy in top..bot {
            for dx in 0..2 * k {
                layer.put(x + dx, yy, GREY, 90);
            }
        }
        x += 2 * k + 28 * k;
    }
    let mut y = (h as i32 - col_h) / 2;
    for (s, f, rgb) in &lines {
        let lh = line_h(f);
        draw(&mut layer, f, s, x, y + f.ascent, *rgb);
        y += lh;
    }
    Some(finish(layer, b.background, 16 * scale.k(), k + 1))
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
