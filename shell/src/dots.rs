//! Two dots: the camera display's design system and every screen of it, as pure functions from
//! what is true to widgets (Claude Design boards `Dots-*`, notes `Dots-Notes`, 19 Dec 2026).
//!
//! One dot per camera, kept in the clock in the top-left corner of every screen, answers "is it
//! recording?": filled red while recording, filled amber while recording lowered for heat, a
//! white ring when not recording. The top dot is the front camera, the bottom one the rear.
//!
//! The grammar, for any screen (other screens, such as Performance, should use it too):
//! - [`band`]: the 72-pixel top band with the clock and the dots, a title and values on the right;
//!   black (`rule`) on black screens, see-through over the live picture.
//! - [`keys`]: the 120-pixel row of key words at the bottom, each column the key under it;
//!   [`columns`] is the full-height variant for menus ("three choices and a way back").
//! - Events are banners under the band, over whatever screen shows: [`saved`] (white), [`heat`]
//!   (amber). States that stop the camera's work take the whole screen: [`hazard`] (tape).
//! - [`run`] places one line of text by its CSS box (left or right edge and top), so layouts
//!   copy the board's numbers.
//!
//! Ten colours, all three-digit hex so they sit exactly on the ARGB4444 overlay's 16 levels; one
//! typeface (Google Sans Flex instances pre-rendered by build.rs); square corners, the dots are the only
//! round shapes; flat fills, no gradients; see-through bands are one black at 10 of 15.
//!
//! Geometry is the board's 896×512 screen at 1:1.

use crate::assets::{Font, Icon};
use crate::gfx::{H, Rect, Rgba, W};
use crate::i18n::{self, places, tr};
use crate::text;
use crate::widget::{Kind, Widget};

/// `#000` ground.
pub const GROUND: Rgba = Rgba::hex(0x000000);
/// `#fff` words, done.
pub const WORDS: Rgba = Rgba::hex(0xffffff);
/// `#bbb` lines of text.
pub const LINES: Rgba = Rgba::hex(0xbbbbbb);
/// `#999` quiet text.
pub const QUIET: Rgba = Rgba::hex(0x999999);
/// `#666` night digits, tape on video.
pub const NIGHT: Rgba = Rgba::hex(0x666666);
/// `#333` rules, tape.
pub const RULE: Rgba = Rgba::hex(0x333333);
/// `#e44` recording.
pub const REC: Rgba = Rgba::hex(0xee4444);
/// `#fdb` heat.
pub const HEAT: Rgba = Rgba::hex(0xffddbb);
/// `#420` words on heat.
pub const ON_HEAT: Rgba = Rgba::hex(0x442200);
/// `#fc0` hazard.
pub const HAZARD: Rgba = Rgba::hex(0xffcc00);
/// The see-through black of bands over the live picture: 10 of 15.
pub const SEE: Rgba = Rgba(0, 0, 0, 170);

/// Height of the top band.
pub const BAND_H: i32 = 72;
/// Top of the key row (120 pixels high).
pub const KEYS_Y: i32 = 392;
/// Width of one key column.
pub const COL_W: i32 = W / 4;
/// Left and right margin.
pub const MARGIN: i32 = 32;

/// The rear picture in the corner of Live view (design `Dots-DriveLive`: right 24, bottom 24),
/// inside its 2-pixel frame. The video layer must put the rear camera here (CONTRACTS.md).
pub const REAR_INSET: Rect = Rect::new(586, 326, 284, 160);
/// The rear picture while stopped, above the key row (`Dots-StoppedLive`: bottom 188).
pub const REAR_INSET_STOPPED: Rect = Rect::new(586, 162, 284, 160);

/// One camera's dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cam {
    /// Recording at full quality: filled red.
    Recording,
    /// Still recording, bitrate or resolution down until it cools: filled amber.
    Lowered,
    /// Not recording (paused for heat, unplugged, a card fault): a white ring.
    Off,
}

/// Both dots, front then rear.
pub type Cams = [Cam; 2];

// ------------------------------------------------------------------ text

/// Baseline of a line of `font` whose CSS line box (line-height 1) starts at `top`.
pub fn baseline(font: Font, top: f32) -> i32 {
    let d = font.data();
    (top + (d.px + d.ascent + d.descent) / 2.0).round() as i32
}

/// Width of `s` in `font` as CSS measures it (letter spacing after every character included).
pub fn width(font: Font, s: &str) -> i32 {
    text::measure(font, s)
}

/// Fractional width (layouts that chain several runs, as the browser does).
pub fn width_f(font: Font, s: &str) -> f32 {
    let d = font.face();
    let mut x = 0.0;
    let mut prev = None;
    for ch in s.chars() {
        if let Some(p) = prev {
            x += d.kern(p, ch);
        }
        if let Some(g) = d.glyph(ch).or_else(|| d.glyph('?')) {
            x += g.adv + d.track(ch);
        }
        prev = Some(ch);
    }
    x
}

/// One line of text with its pen at `x` and its line box (line-height 1) at `top`.
pub fn run(out: &mut Vec<Widget>, font: Font, x: f32, top: f32, s: &str, color: Rgba) {
    if s.is_empty() {
        return;
    }
    let b = baseline(font, top);
    run_at(out, font, x, b, s, color);
}

/// One line of text with its pen at `x` and its baseline at `base`.
pub fn run_at(out: &mut Vec<Widget>, font: Font, x: f32, base: i32, s: &str, color: Rgba) {
    let d = font.data();
    let x = x.round() as i32;
    let w = width(font, s);
    // Hindi and Persian reach further than the Latin ascent and descent.
    let (up, down) = text::ink(font, s);
    let asc = (d.ascent.ceil() as i32 + 2).max(up);
    let desc = ((-d.descent).ceil() as i32 + 2).max(down);
    out.push(Widget::new(
        Rect::new(x - 8, base - asc, w + 16, asc + desc),
        Kind::Run {
            font,
            color,
            text: s.to_string(),
            x,
            baseline: base,
        },
    ));
}

/// One line of text whose CSS box ends at `right` (trailing letter spacing included).
pub fn run_right(out: &mut Vec<Widget>, font: Font, right: f32, top: f32, s: &str, color: Rgba) {
    run(out, font, right - width_f(font, s), top, s, color);
}

/// The first of `fonts` (a place's styles, the wanted one first) that can draw all of `s` within
/// `room`. When none can, `s` shortened with an ellipsis: names and other data only, every fixed
/// text fits in every language (`i18n` tests).
pub fn fitted(fonts: &[Font], s: &str, room: i32) -> (Font, String) {
    let able = |f: &&Font| text::covers(**f, s);
    match fonts.iter().filter(able).find(|f| width(**f, s) <= room) {
        Some(f) => (*f, s.to_string()),
        None => {
            let f = fonts.iter().rfind(able).unwrap_or(&fonts[0]);
            (*f, fit(*f, s, room))
        }
    }
}

/// One line of text in the first of `fonts` it fits, on the baseline of the first, in a place
/// `room` wide from `x`: at its left edge, or at its right edge in Persian. Returns the width.
pub fn run_in(
    out: &mut Vec<Widget>,
    fonts: &[Font],
    x: f32,
    room: i32,
    top: f32,
    s: &str,
    color: Rgba,
) -> i32 {
    let (f, s) = fitted(fonts, s, room);
    let w = width(f, &s);
    let x = if i18n::rtl() {
        x + (room - w) as f32
    } else {
        x
    };
    if !s.is_empty() {
        run_at(out, f, x, baseline(fonts[0], top), &s, color);
    }
    w
}

/// `s` shortened with an ellipsis so it fits `max_w` in `font`.
pub fn fit(font: Font, s: &str, max_w: i32) -> String {
    text::fit(font, s, max_w)
}

/// Untrusted text (a phone's name) made safe for `font`: characters it cannot draw become `?`,
/// no control or direction-override characters, at most `max` characters.
pub fn sanitize(font: Font, s: &str, max: usize) -> String {
    let d = font.face();
    let out: String = s
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if d.glyph(c).is_some() && !i18n::is_word(c) {
                c
            } else {
                '?'
            }
        })
        .take(max)
        .collect();
    let t = out.trim().to_string();
    if t.is_empty() { "?".to_string() } else { t }
}

// ------------------------------------------------------------------ shapes

/// A solid rectangle (square corners; `SEE` for see-through bands).
pub fn rect(out: &mut Vec<Widget>, r: Rect, color: Rgba) {
    out.push(Widget::new(r, Kind::Fill { color, radius: 0 }));
}

/// A rectangle outline `width` pixels wide, inside `r`.
pub fn outline(out: &mut Vec<Widget>, r: Rect, width: i32, color: Rgba) {
    out.push(Widget::new(
        r,
        Kind::Frame {
            color,
            width,
            radius: 0,
        },
    ));
}

/// One camera dot of diameter `d` at (`x`, `y`); a ring of `ring` pixels when not recording.
pub fn dot(out: &mut Vec<Widget>, x: i32, y: i32, d: i32, ring: i32, cam: Cam) {
    let r = Rect::new(x, y, d, d);
    match cam {
        Cam::Recording => out.push(Widget::new(r, Kind::Dot { color: REC })),
        Cam::Lowered => out.push(Widget::new(r, Kind::Dot { color: HEAT })),
        Cam::Off => out.push(Widget::new(
            r,
            Kind::Frame {
                color: WORDS,
                width: ring,
                radius: d / 2,
            },
        )),
    }
}

/// The small clock with the dots between hours and minutes (`HH` `MM` in Clock52, 8-pixel gaps,
/// 12-pixel dots 10 apart), the group's line box at `top`. Returns the group's width. Without a
/// clock (never set) only the dots show.
pub fn clock_group(
    out: &mut Vec<Widget>,
    x: f32,
    top: f32,
    clock: Option<(&str, &str)>,
    cams: Cams,
    digits: Rgba,
) -> f32 {
    let dot_top = (top + 9.0).round() as i32;
    match clock {
        Some((hh, mm)) => {
            run(out, Font::Clock52, x, top, hh, digits);
            let dx = x + width_f(Font::Clock52, hh) + 8.0;
            dot(out, dx.round() as i32, dot_top, 12, 3, cams[0]);
            dot(out, dx.round() as i32, dot_top + 22, 12, 3, cams[1]);
            let mx = dx + 12.0 + 8.0;
            run(out, Font::Clock52, mx, top, mm, digits);
            mx + width_f(Font::Clock52, mm) - x
        }
        None => {
            dot(out, x.round() as i32, dot_top, 12, 3, cams[0]);
            dot(out, x.round() as i32, dot_top + 22, 12, 3, cams[1]);
            12.0
        }
    }
}

/// What the top band shows on the right.
#[derive(Clone, Debug, PartialEq)]
pub enum Right {
    /// Nothing.
    None,
    /// A crumb-sized label in capitals (Caps22): `CLOSES IN 2:00`.
    Big(String, Rgba),
    /// A small label in capitals (Caps20): `HEAT STEPS FROM 70° · OFF AT 85°`.
    Small(String, Rgba),
    /// Several small labels 24 apart (`CARD 62%`, `HEAT 41°`), over the live picture.
    Smalls(Vec<String>, Rgba),
    /// Label and value pairs (`CARD` `62%`), 28 apart, on black.
    Stats(Vec<(String, String)>),
    /// The speed beside the clock in Live view (`47` `KM/H`).
    Speed(String, String),
}

/// The top band's ground.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandGround {
    /// On a black screen: nothing drawn, a 2-pixel rule under it.
    Ruled,
    /// On a black screen without the rule (Clock and Speed views).
    Plain,
    /// Over the live picture: see-through black.
    See,
    /// Solid black on a coloured signal (SAVED, HOT).
    Black,
}

/// The top band.
#[derive(Clone, Debug, PartialEq)]
pub struct Band {
    /// `HH`, `MM`; `None` while the clock is not set.
    pub clock: Option<(String, String)>,
    /// Both dots.
    pub cams: Cams,
    /// Ground.
    pub ground: BandGround,
    /// Title after the clock (Caps22): a crumb (`MENU › CAMERA`, quiet) or a state (`READY`).
    pub title: Option<(String, Rgba)>,
    /// Right side.
    pub right: Right,
}

impl Band {
    /// A band with only the clock and the dots.
    pub fn new(clock: &Option<(String, String)>, cams: Cams, ground: BandGround) -> Band {
        Band {
            clock: clock.clone(),
            cams,
            ground,
            title: None,
            right: Right::None,
        }
    }

    /// With a crumb in quiet capitals.
    pub fn crumb(mut self, s: &str) -> Band {
        self.title = Some((s.to_string(), QUIET));
        self
    }

    /// With something on the right.
    pub fn right(mut self, r: Right) -> Band {
        self.right = r;
        self
    }
}

/// Draws the top band.
pub fn band(out: &mut Vec<Widget>, b: &Band) {
    let ruled = b.ground == BandGround::Ruled;
    match b.ground {
        BandGround::See => rect(out, Rect::new(0, 0, W, BAND_H), SEE),
        BandGround::Black => rect(out, Rect::new(0, 0, W, BAND_H), GROUND),
        BandGround::Ruled => rect(out, Rect::new(0, BAND_H - 2, W, 2), RULE),
        BandGround::Plain => {}
    }
    // Content height: 72, less the rule.
    let inner = if ruled { 70.0 } else { 72.0 };
    let mid = |h: f32| (inner - h) / 2.0;
    let digits = match b.ground {
        BandGround::See => WORDS,
        _ => QUIET,
    };
    let clock = b.clock.as_ref().map(|(h, m)| (h.as_str(), m.as_str()));
    let cw = clock_group(out, MARGIN as f32, mid(52.0), clock, b.cams, digits);
    let right_edge = (W - MARGIN) as f32;
    let mut title_room = right_edge - (MARGIN as f32 + cw + 28.0);
    match &b.right {
        Right::None => {}
        Right::Big(s, c) => {
            run_right(out, Font::Caps22, right_edge, mid(22.0), s, *c);
            title_room -= width_f(Font::Caps22, s) + 28.0;
        }
        Right::Small(s, c) => {
            run_right(out, Font::Caps20, right_edge, mid(20.0), s, *c);
            title_room -= width_f(Font::Caps20, s) + 28.0;
        }
        Right::Smalls(v, c) => {
            let mut x = right_edge;
            for (i, s) in v.iter().enumerate().rev() {
                run_right(out, Font::Caps20, x, mid(20.0), s, *c);
                x -= width_f(Font::Caps20, s) + if i > 0 { 24.0 } else { 0.0 };
            }
            title_room -= right_edge - x + 28.0;
        }
        Right::Stats(v) => {
            // Each pair is baseline-aligned on its 40-pixel value; the pairs are centred.
            let base = baseline(Font::Num40, mid(40.0));
            let mut x = right_edge;
            for (i, (label, value)) in v.iter().enumerate().rev() {
                let mut pair = [(Font::Num40, value, WORDS), (Font::Caps20, label, QUIET)];
                if i18n::rtl() {
                    pair.reverse();
                }
                for (n, (font, s, c)) in pair.into_iter().enumerate() {
                    x -= width_f(font, s) + if n > 0 { 10.0 } else { 0.0 };
                    run_at(out, font, x, base, s, c);
                }
                if i > 0 {
                    x -= 28.0;
                }
            }
            title_room -= right_edge - x + 28.0;
        }
        Right::Speed(num, unit) => {
            let base = baseline(Font::Clock52, mid(52.0));
            let uw = width_f(Font::Caps20, unit);
            run_at(out, Font::Caps20, right_edge - uw, base, unit, WORDS);
            let nx = right_edge - uw - 10.0 - width_f(Font::Clock52, num);
            run_at(out, Font::Clock52, nx, base, num, WORDS);
        }
    }
    if let Some((t, c)) = &b.title {
        let x = MARGIN as f32 + cw + 28.0;
        let (f, t) = fitted(places::TITLE.fonts, t, title_room as i32);
        run_at(out, f, x, baseline(Font::Caps22, mid(22.0)), &t, *c);
    }
}

// ------------------------------------------------------------------ keys

/// How a key word looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// White word, white bar.
    Active,
    /// The way back on black: quiet word, `#666` bar.
    Quiet,
    /// The way back over the live picture: `#bbb` word and bar.
    Back,
    /// Nothing to do now: quiet word, no bar.
    Off,
}

/// One key: a word in capitals and a small line under it.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    /// Word.
    pub word: String,
    /// Line under it.
    pub sub: Option<String>,
    /// Look.
    pub tone: Tone,
}

/// An active key.
pub fn key(word: &str, sub: Option<&str>) -> Option<Key> {
    Some(Key {
        word: word.to_string(),
        sub: sub.map(str::to_string),
        tone: Tone::Active,
    })
}

/// A key with a given look.
pub fn key_tone(word: &str, sub: Option<&str>, tone: Tone) -> Option<Key> {
    Some(Key {
        word: word.to_string(),
        sub: sub.map(str::to_string),
        tone,
    })
}

/// The four keys under the screen.
pub type Keys = [Option<Key>; 4];

/// The key row's ground.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeysGround {
    /// On black: a rule above and between the columns.
    Black,
    /// Over the live picture (on a see-through band drawn by the screen): no rules.
    Video,
}

fn bar_colors(tone: Tone, on_video: bool) -> (Rgba, Rgba, Option<Rgba>) {
    // (word, sub, bar)
    match tone {
        Tone::Active => (WORDS, if on_video { WORDS } else { QUIET }, Some(WORDS)),
        Tone::Quiet => (QUIET, QUIET, Some(NIGHT)),
        Tone::Back => (LINES, LINES, Some(LINES)),
        Tone::Off => (QUIET, QUIET, None),
    }
}

/// The 120-pixel key row at the bottom.
pub fn keys(out: &mut Vec<Widget>, k: &Keys, ground: KeysGround) {
    let on_video = ground == KeysGround::Video;
    let top = if on_video { KEYS_Y } else { KEYS_Y + 2 };
    if !on_video {
        rect(out, Rect::new(0, KEYS_Y, W, 2), RULE);
        for i in 1..4 {
            rect(
                out,
                Rect::new(i * COL_W, KEYS_Y + 2, 2, H - KEYS_Y - 2),
                RULE,
            );
        }
    }
    for (i, key) in k.iter().enumerate() {
        let Some(key) = key else { continue };
        let x = i as i32 * COL_W + 26;
        let (wc, sc, bar) = bar_colors(key.tone, on_video);
        let (kx, room) = (x as f32, COL_W - 48);
        let word = places::KEY.fonts;
        run_in(out, word, kx, room, (top + 14) as f32, &key.word, wc);
        if let Some(s) = &key.sub {
            let sub = places::SUB.fonts;
            run_in(out, sub, kx, room, (top + 14 + 56) as f32, s, sc);
        }
        if let Some(c) = bar {
            rect(out, Rect::new(x, H - 6, COL_W - 50, 6), c);
        }
    }
}

/// What a menu column holds under its word.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// Nothing.
    None,
    /// Lines of text (Line23, line-height 1.15, 10 apart).
    Lines(Vec<String>),
    /// One large value (Value72): the setting's current value.
    Value(String),
    /// The choices of a setting that cycles, as lines; the one in force (the index) is brighter.
    Options(Vec<String>, usize),
}

/// One menu column: the key under it.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    /// Word.
    pub word: String,
    /// Under the word.
    pub body: Body,
    /// Look: `Active`, `Quiet` (the way back) or `Off`.
    pub tone: Tone,
    /// The choice in force: white column, black words, and this label at the bottom (`IN USE`).
    pub chosen: Option<String>,
    /// A quiet label at the bottom of a column that is not chosen (`OFF`).
    pub status: Option<String>,
}

/// A column with lines.
pub fn column(word: &str, lines: &[&str]) -> Option<Column> {
    Some(Column {
        word: word.to_string(),
        body: if lines.is_empty() {
            Body::None
        } else {
            Body::Lines(lines.iter().map(|s| s.to_string()).collect())
        },
        tone: Tone::Active,
        chosen: None,
        status: None,
    })
}

/// The way back (`BACK`, `CLOSE`, `CANCEL`).
pub fn back(word: &str) -> Option<Column> {
    Some(Column {
        word: word.to_string(),
        body: Body::None,
        tone: Tone::Quiet,
        chosen: None,
        status: None,
    })
}

/// The font a column's value is drawn in, and the text: Value72 when it fits `max_w` (and has
/// every glyph), else Lead40, else Line23 shortened with an ellipsis.
pub fn value_fit(v: &str, max_w: i32) -> (Font, String) {
    fitted(places::VALUE.fonts, v, max_w)
}

/// The lines a column's text takes: one, or more when it is too long for the column.
pub(crate) fn column_lines(s: &str) -> Vec<String> {
    let f = places::LINE.fonts[0];
    if width(f, s) <= places::LINE.room {
        return vec![s.to_string()];
    }
    let mut lines = text::wrap(f, s, places::LINE.room);
    // A number stays with its unit.
    for i in 1..lines.len() {
        if let Some((head, n)) = lines[i - 1].rsplit_once(' ')
            && n.ends_with(|c: char| c.is_ascii_digit())
        {
            let moved = (head.to_string(), format!("{n} {}", lines[i]));
            if width(f, &moved.1) <= places::LINE.room {
                (lines[i - 1], lines[i]) = moved;
            }
        }
    }
    // A dot between two facts is not needed where the line breaks.
    let trim = |l: String| {
        l.trim_start_matches("· ")
            .trim_end_matches(" ·")
            .to_string()
    };
    lines.into_iter().map(trim).collect()
}

/// A menu: four full-height columns under the band (`Dots-Menu`, `Dots-Setting`).
pub fn columns(out: &mut Vec<Widget>, b: &Band, cols: &[Option<Column>; 4]) {
    band(out, b);
    for (i, col) in cols.iter().enumerate() {
        let cx = i as i32 * COL_W;
        let chosen = col.as_ref().is_some_and(|c| c.chosen.is_some());
        let after_chosen = i > 0 && cols[i - 1].as_ref().is_some_and(|c| c.chosen.is_some());
        if chosen {
            // The chosen column is white, its own left rule included; black between two.
            rect(out, Rect::new(cx, BAND_H, COL_W, H - BAND_H), WORDS);
            if after_chosen {
                rect(out, Rect::new(cx, BAND_H, 2, H - BAND_H), GROUND);
            }
        } else if i > 0 {
            rect(out, Rect::new(cx, BAND_H, 2, H - BAND_H), RULE);
        }
        let Some(col) = col else { continue };
        let x = (cx + 26) as f32;
        let top = (BAND_H + 26) as f32;
        let (wc, bar) = if chosen {
            (GROUND, Some(GROUND))
        } else {
            let (w, _, b) = bar_colors(col.tone, false);
            (w, b)
        };
        let room = COL_W - 48;
        run_in(out, places::KEY.fonts, x, room, top, &col.word, wc);
        let body_top = top + 50.0 + 22.0;
        match &col.body {
            Body::None => {}
            Body::Value(v) => {
                // Value72 holds `2160p`; anything longer steps down so it never crosses into
                // the next column (car test, 20 Dec 2026), shortened as a last resort.
                let (font, v) = value_fit(v, room);
                let c = if chosen { GROUND } else { WORDS };
                run_in(out, &[font], x, room, body_top, &v, c);
            }
            Body::Lines(lines) | Body::Options(lines, _) => {
                // Line23 at line-height 1.15: the line box is 26.45 high; 10 between lines.
                let lh = 23.0 * 1.15;
                let half = (lh - 23.0) / 2.0;
                // The line in black (white column) or white (black column); plain lines are
                // led by their first line only in a white column.
                let lead = match &col.body {
                    Body::Options(_, i) => Some(*i),
                    _ => chosen.then_some(0),
                };
                let mut t = body_top + half;
                for (n, l) in lines.iter().enumerate() {
                    let c = match (chosen, lead == Some(n)) {
                        (true, true) => GROUND,
                        (true, false) => RULE,
                        (false, true) => WORDS,
                        (false, false) => LINES,
                    };
                    // The lines of one item are set solid, 10 pixels before the next item.
                    for l in column_lines(l) {
                        run_in(out, places::LINE.fonts, x, room, t, &l, c);
                        t += lh;
                    }
                    t += 10.0;
                }
            }
        }
        let label = match (&col.chosen, &col.status) {
            (Some(l), _) => Some((l, GROUND)),
            (None, Some(l)) => Some((l, QUIET)),
            (None, None) => None,
        };
        if let Some((l, c)) = label {
            let top = (H - 26 - 20) as f32;
            run_in(out, places::STATUS.fonts, x, room, top, l, c);
        }
        if let Some(c) = bar {
            rect(out, Rect::new(cx + 26, H - 6, COL_W - 50, 6), c);
        }
    }
}

// ------------------------------------------------------------------ tapes

/// A mark on a tape: left edge (pixels from the tape's left), width, colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// Left edge from the tape's left.
    pub x: i32,
    /// Width.
    pub w: i32,
    /// Colour.
    pub color: Rgba,
}

/// A time tape: a bar with marks (saved moments), and a taller marker that overhangs it by 8
/// pixels top and bottom (now, or the play position), `marker` = (left, width, colour).
pub fn tape(
    out: &mut Vec<Widget>,
    r: Rect,
    track: Rgba,
    marks: &[Mark],
    marker: Option<(i32, i32, Rgba)>,
) {
    rect(out, r, track);
    for m in marks {
        let x = m.x.clamp(0, r.w - m.w);
        rect(out, Rect::new(r.x + x, r.y, m.w, r.h), m.color);
    }
    if let Some((x, w, c)) = marker {
        rect(out, Rect::new(r.x + x, r.y - 8, w, r.h + 16), c);
    }
}

/// Where time `t` falls on a tape `w` wide running from `start` to `end` (seconds).
pub fn tape_x(t: i64, start: i64, end: i64, w: i32) -> i32 {
    if end <= start {
        return w;
    }
    (((t - start) as f64 / (end - start) as f64).clamp(0.0, 1.0) * w as f64).round() as i32
}

// ------------------------------------------------------------------ screens

/// Live view (`Dots-DriveLive`): the road on the video layer, the band over it with the speed,
/// and the frame of the rear picture in the corner when the video layer shows it there.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveView {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// Speed and unit (`47`, `KM/H`); `None` without a GPS fix.
    pub speed: Option<(String, String)>,
    /// The rear picture is in the corner (the video layer said so).
    pub rear: bool,
    /// The key row (`driving_keys` shown): on a see-through band as on the Stopped screen, and
    /// the rear picture above it (`REAR_INSET_STOPPED`) instead of in the low corner.
    pub keys: Option<Keys>,
}

/// The frame and label of the rear picture: the picture itself is on the video layer.
fn rear_frame(out: &mut Vec<Widget>, inset: Rect) {
    let f = inset.inset(-2);
    outline(out, f, 2, WORDS);
    rect(out, Rect::new(inset.x, inset.y, inset.w, 30), SEE);
    run(
        out,
        Font::Caps16,
        (inset.x + 12) as f32,
        (inset.y + 7) as f32,
        tr("REAR"),
        WORDS,
    );
}

/// Live view.
pub fn live_view(v: &LiveView) -> Vec<Widget> {
    let mut out = Vec::new();
    let right = match &v.speed {
        Some((n, u)) => Right::Speed(n.clone(), u.clone()),
        None => Right::None,
    };
    band(
        &mut out,
        &Band::new(&v.clock, v.cams, BandGround::See).right(right),
    );
    if v.rear {
        let inset = if v.keys.is_some() {
            REAR_INSET_STOPPED
        } else {
            REAR_INSET
        };
        rear_frame(&mut out, inset);
    }
    if let Some(k) = &v.keys {
        rect(&mut out, Rect::new(0, KEYS_Y, W, H - KEYS_Y), SEE);
        keys(&mut out, k, KeysGround::Video);
    }
    out
}

/// Top of the speed-camera badge when the key row shows on a driving view: 12 pixels above it.
pub const BADGE_OVER_KEYS_Y: i32 = KEYS_Y - 12 - BADGE_H;

/// How far the Clock and Speed views move up when the key row shows under them.
const RAISED_BY_KEYS: f32 = 24.0;

/// Speed view (`Dots-DriveSpeed`).
#[derive(Clone, Debug, PartialEq)]
pub struct SpeedView {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// Speed; `None` without a GPS fix (nothing is shown, never a made-up number).
    pub speed: Option<String>,
    /// `KM/H` or `MPH`.
    pub unit: String,
    /// A line under the speed when a camera is not recording or is lowered (as the Clock view).
    pub note: Option<(String, Rgba)>,
    /// The key row (`driving_keys` shown): the speed moves up 24 pixels and the note goes to
    /// the band's right, the only place left for it.
    pub keys: Option<Keys>,
}

/// Speed view.
pub fn speed_view(v: &SpeedView) -> Vec<Widget> {
    let mut out = Vec::new();
    let mut b = Band::new(&v.clock, v.cams, BandGround::Plain);
    if v.keys.is_some()
        && let Some((n, c)) = &v.note
    {
        b = b.right(Right::Small(n.clone(), *c));
    }
    band(&mut out, &b);
    if let Some(s) = &v.speed {
        // Centred group, baseline-aligned: the number (line box 400 at top 62), 28, the unit.
        let nw = width_f(Font::Speed400, s);
        let uw = width_f(Font::Caps34, &v.unit);
        let x = (W as f32 - (nw + 28.0 + uw)) / 2.0;
        let top = if v.keys.is_some() {
            62.0 - RAISED_BY_KEYS
        } else {
            62.0
        };
        let base = baseline(Font::Speed400, top);
        run_at(&mut out, Font::Speed400, x, base, s, WORDS);
        run_at(&mut out, Font::Caps34, x + nw + 28.0, base, &v.unit, QUIET);
    }
    match (&v.keys, &v.note) {
        (Some(k), _) => keys(&mut out, k, KeysGround::Black),
        (None, Some((n, c))) => note(&mut out, n, *c),
        (None, None) => {}
    }
    out
}

/// The centred note in capitals near the bottom of the Clock and Speed views.
fn note(out: &mut Vec<Widget>, s: &str, c: Rgba) {
    note_at(out, s, c, 426.0);
}

fn note_at(out: &mut Vec<Widget>, s: &str, c: Rgba, top: f32) {
    let (f, s) = fitted(places::NOTE.fonts, s, W - 2 * MARGIN);
    let x = (W as f32 - width_f(f, &s)) / 2.0;
    // CSS centres the box, whose width includes the trailing letter spacing.
    run_at(out, f, x, baseline(Font::Caps26, top), &s, c);
}

/// Clock view (`Dots-Moving`, `Dots-MovingNight`): the time with the two dots as its colon.
#[derive(Clone, Debug, PartialEq)]
pub struct ClockView {
    /// `HH`, `MM`; `None` while the clock is not set (only the dots show).
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// Night: digits `#666` instead of `#999`.
    pub night: bool,
    /// The note under the clock (`REAR CAMERA NOT RECORDING`), in hazard yellow when something
    /// stopped, heat amber when lowered.
    pub note: Option<(String, Rgba)>,
    /// The key row (`driving_keys` shown): the clock moves up 24 pixels and the note sits
    /// between it and the keys.
    pub keys: Option<Keys>,
}

/// Clock view.
pub fn clock_view(v: &ClockView) -> Vec<Widget> {
    let mut out = Vec::new();
    let digits = if v.night { NIGHT } else { QUIET };
    let top = if v.keys.is_some() {
        86.0 - RAISED_BY_KEYS
    } else {
        86.0
    };
    let dot_top = (top + (300.0 - 176.0) / 2.0) as i32;
    match &v.clock {
        Some((hh, mm)) => {
            let hw = width_f(Font::Clock300, hh);
            let mw = width_f(Font::Clock300, mm);
            let x = (W as f32 - (hw + 40.0 + 56.0 + 40.0 + mw)) / 2.0;
            run(&mut out, Font::Clock300, x, top, hh, digits);
            let dx = (x + hw + 40.0).round() as i32;
            dot(&mut out, dx, dot_top, 56, 7, v.cams[0]);
            dot(&mut out, dx, dot_top + 120, 56, 7, v.cams[1]);
            run(&mut out, Font::Clock300, x + hw + 136.0, top, mm, digits);
        }
        None => {
            let dx = (W - 56) / 2;
            dot(&mut out, dx, dot_top, 56, 7, v.cams[0]);
            dot(&mut out, dx, dot_top + 120, 56, 7, v.cams[1]);
        }
    }
    match (&v.keys, &v.note) {
        // Digits end 24 pixels higher (about y 316); the note's capitals at 343 to 362, 30
        // pixels above the key row.
        (Some(_), Some((n, c))) => note_at(&mut out, n, *c, 340.0),
        (None, Some((n, c))) => note(&mut out, n, *c),
        _ => {}
    }
    if let Some(k) = &v.keys {
        keys(&mut out, k, KeysGround::Black);
    }
    out
}

/// The speed-camera badge over the driving views (speedcamd's `speedcam.alert`): the camera
/// icon and the distance on hazard yellow, 96 pixels high on the key row's line. Not on a
/// board: the smallest thing that says "camera, this far" at a glance. Returns its width.
pub const BADGE_H: i32 = 96;

/// Width of the badge for `distance_m`.
pub fn speedcam_badge_w(distance_m: u32) -> i32 {
    let (n, u) = badge_text(distance_m);
    16 + 64 + 16 + width(Font::Perf104, &n) + 12 + width(Font::Caps34, u) + 24
}

fn badge_text(distance_m: u32) -> (String, &'static str) {
    if distance_m >= 1000 {
        ("1".into(), tr("KM"))
    } else {
        (distance_m.to_string(), tr("M"))
    }
}

/// The badge with its left edge at `x`, top at `y`.
pub fn speedcam_badge(out: &mut Vec<Widget>, x: i32, y: i32, distance_m: u32) {
    speedcam_badge_on(out, x, y, distance_m, HAZARD, GROUND);
}

/// [`speedcam_badge`] in other colours (`badges::Badge::TooFast`).
pub fn speedcam_badge_on(
    out: &mut Vec<Widget>,
    x: i32,
    y: i32,
    distance_m: u32,
    ground: Rgba,
    ink: Rgba,
) {
    let (n, u) = badge_text(distance_m);
    let w = speedcam_badge_w(distance_m);
    rect(out, Rect::new(x, y, w, BADGE_H), ground);
    out.push(Widget::new(
        Rect::new(x + 16, y + (BADGE_H - 64) / 2, 64, 64),
        Kind::Icon {
            icon: Icon::SpeedCamera,
            size: 64,
            color: ink,
        },
    ));
    let base = baseline(Font::Perf104, (y + (BADGE_H - 104) / 2) as f32);
    let nx = (x + 16 + 64 + 16) as f32;
    run_at(out, Font::Perf104, nx, base, &n, ink);
    run_at(
        out,
        Font::Caps34,
        nx + width_f(Font::Perf104, &n) + 12.0,
        base,
        u,
        ink,
    );
}

/// The trip, as the stopped and parked screens show it (`THIS TRIP` and the tape).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Trip {
    /// The line under `THIS TRIP` (`41 min · 1 saved`); `None` hides both.
    pub line: Option<String>,
    /// Start of the tape (`18:03`) and of the trip, Unix seconds (camera local time).
    pub start: Option<(String, i64)>,
    /// Now, Unix seconds.
    pub now: i64,
    /// Saved moments: Unix seconds.
    pub saved: Vec<i64>,
    /// The label over the last saved moment (`SAVED 18:42`).
    pub last_label: Option<String>,
}

/// `THIS TRIP`, its line and the trip tape (`Dots-Stopped`, `Dots-Parked`); the start and `NOW`
/// under the tape only when stopped (parked, the guard line is there).
fn trip_block(out: &mut Vec<Widget>, t: &Trip, ends: bool) {
    if let Some(l) = &t.line {
        let room = W - 2 * MARGIN;
        let label = places::LABEL.fonts;
        run_in(out, label, 32.0, room, 104.0, tr("THIS TRIP"), QUIET);
        run_in(out, places::TRIP.fonts, 32.0, room, 134.0, l, WORDS);
    }
    let Some((start_label, start)) = &t.start else {
        return;
    };
    let r = Rect::new(32, 236, 832, 48);
    let marks: Vec<Mark> = t
        .saved
        .iter()
        .map(|s| Mark {
            x: tape_x(*s, *start, t.now, r.w) - 7,
            w: 15,
            color: WORDS,
        })
        .collect();
    tape(out, r, RULE, &marks, Some((r.w - 6, 6, REC)));
    if let (Some(m), Some(label)) = (marks.last(), &t.last_label) {
        let tick = r.x + m.x.clamp(0, r.w - m.w) + 7;
        rect(out, Rect::new(tick, 220, 2, 16), WORDS);
        let w = width_f(Font::Caps20, label);
        let x = (tick as f32 - w / 2.0).clamp(32.0, 866.0 - w);
        run(out, Font::Caps20, x, 196.0, label, WORDS);
    }
    if ends {
        run(out, Font::Caps20, 32.0, 300.0, start_label, QUIET);
        run_right(out, Font::Caps20, 864.0, 300.0, tr("NOW"), QUIET);
    }
}

/// Stopped (`Dots-Stopped`; `Dots-StoppedLive` when the live picture stays).
#[derive(Clone, Debug, PartialEq)]
pub struct Stopped {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// Card fill (`62%`); `None` hides it.
    pub card: Option<String>,
    /// Heat (`41°`); `None` hides it.
    pub heat: Option<String>,
    /// Trip.
    pub trip: Trip,
    /// The live picture stays (Live view chosen): see-through bands, short tape, rear frame.
    pub live: bool,
    /// The rear picture is in its corner (the video layer said so).
    pub rear: bool,
    /// Keys: Photo · Save · Mic · Menu.
    pub keys: Keys,
    /// A line under the trip when the live picture is not shown (`RECORDING · NO LIVE PICTURE`).
    pub note: Option<(String, Rgba)>,
}

/// Stopped.
pub fn stopped(v: &Stopped) -> Vec<Widget> {
    let mut out = Vec::new();
    if v.live {
        let mut smalls = Vec::new();
        if let Some(c) = &v.card {
            smalls.push(format!("{} {c}", tr("CARD")));
        }
        if let Some(h) = &v.heat {
            smalls.push(format!("{} {h}", tr("HEAT")));
        }
        band(
            &mut out,
            &Band::new(&v.clock, v.cams, BandGround::See).right(Right::Smalls(smalls, WORDS)),
        );
        if v.rear {
            rear_frame(&mut out, REAR_INSET_STOPPED);
        }
        rect(&mut out, Rect::new(0, 340, W, 172), SEE);
        if let Some((_, start)) = &v.trip.start {
            let r = Rect::new(32, 358, 832, 20);
            let marks: Vec<Mark> = v
                .trip
                .saved
                .iter()
                .map(|s| Mark {
                    x: tape_x(*s, *start, v.trip.now, r.w) - 7,
                    w: 15,
                    color: WORDS,
                })
                .collect();
            tape(&mut out, r, NIGHT, &marks, Some((r.w - 6, 6, REC)));
        }
        keys(&mut out, &v.keys, KeysGround::Video);
    } else {
        let mut stats = Vec::new();
        if let Some(c) = &v.card {
            stats.push((tr("CARD").to_string(), c.clone()));
        }
        if let Some(h) = &v.heat {
            stats.push((tr("HEAT").to_string(), h.clone()));
        }
        band(
            &mut out,
            &Band::new(&v.clock, v.cams, BandGround::Ruled).right(Right::Stats(stats)),
        );
        trip_block(&mut out, &v.trip, true);
        if let Some((n, c)) = &v.note {
            let room = W - 2 * MARGIN;
            run_in(&mut out, places::LABEL.fonts, 32.0, room, 340.0, n, *c);
        }
        keys(&mut out, &v.keys, KeysGround::Black);
    }
    out
}

/// Parked (`Dots-Parked`).
#[derive(Clone, Debug, PartialEq)]
pub struct Parked {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// Right of the band (`GUARD ON IN 10 s`), when known.
    pub right: Option<String>,
    /// Trip.
    pub trip: Trip,
    /// The parking guard line (`Parking guard: on`), when known.
    pub guard_line: Option<String>,
    /// Keys: Review · – · Guard · Menu.
    pub keys: Keys,
}

/// Parked.
pub fn parked(v: &Parked) -> Vec<Widget> {
    let mut out = Vec::new();
    let mut b = Band::new(&v.clock, v.cams, BandGround::Ruled);
    b.title = Some((tr("PARKED").into(), QUIET));
    if let Some(r) = &v.right {
        b.right = Right::Big(r.clone(), WORDS);
    }
    band(&mut out, &b);
    trip_block(&mut out, &v.trip, false);
    if let Some(g) = &v.guard_line {
        let room = W - 2 * MARGIN;
        run_in(&mut out, places::GUARD.fonts, 32.0, room, 322.0, g, LINES);
    }
    keys(&mut out, &v.keys, KeysGround::Black);
    out
}

/// One row of the start check (`CARD`, `GPS`, `PARKING`).
#[derive(Clone, Debug, PartialEq)]
pub struct CheckRow {
    /// Label in capitals.
    pub label: String,
    /// Value.
    pub value: String,
}

/// Start check (`Dots-StartCheck`): shown once at start, until a key, the car moves, or a while.
#[derive(Clone, Debug, PartialEq)]
pub struct StartCheck {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// `READY`, or what is still missing.
    pub title: String,
    /// Date (`17 DEC`), when the clock is set.
    pub date: Option<String>,
    /// Front: right-hand text (`2160p · recording`).
    pub front: String,
    /// Rear: right-hand text.
    pub rear: String,
    /// Rows under the rule.
    pub rows: Vec<CheckRow>,
    /// The line at the bottom.
    pub footer: String,
}

/// Start check.
pub fn start_check(v: &StartCheck) -> Vec<Widget> {
    let mut out = Vec::new();
    let mut b = Band::new(&v.clock, v.cams, BandGround::Ruled);
    b.title = Some((v.title.clone(), WORDS));
    if let Some(d) = &v.date {
        b.right = Right::Big(d.clone(), QUIET);
    }
    band(&mut out, &b);
    for (i, (word, value, cam)) in [
        (tr("FRONT"), &v.front, v.cams[0]),
        (tr("REAR"), &v.rear, v.cams[1]),
    ]
    .into_iter()
    .enumerate()
    {
        let y = 94 + 76 * i as i32;
        dot(&mut out, 32, y + 6, 52, 7, cam);
        let word = {
            let (f, s) = fitted(places::CHECK_CAMERA.fonts, word, places::CHECK_CAMERA.room);
            run_at(
                &mut out,
                f,
                108.0,
                baseline(Font::Key64, y as f32),
                &s,
                WORDS,
            );
            width(f, &s)
        };
        let room = 864 - 108 - word - 28;
        let (f, value) = fitted(places::CHECK_STATE.fonts, value, room);
        let base = baseline(Font::Line28, (y + 18) as f32);
        let x = 864.0 - width_f(f, &value);
        run_at(&mut out, f, x, base, &value, LINES);
    }
    rect(&mut out, Rect::new(32, 254, 832, 2), RULE);
    for (i, r) in v.rows.iter().take(3).enumerate() {
        let top = 278.0 + 36.0 * i as f32;
        // Baseline-aligned on the 26-pixel value.
        let base = baseline(Font::Line26, top);
        let (f, label) = fitted(places::CHECK_LABEL.fonts, &r.label, 144);
        let (vf, val) = fitted(places::CHECK_VALUE.fonts, &r.value, 832 - 152);
        let (lx, vx) = if i18n::rtl() {
            (864 - width(f, &label), 864 - 152 - width(vf, &val))
        } else {
            (32, 184)
        };
        run_at(&mut out, f, lx as f32, base, &label, QUIET);
        run_at(&mut out, vf, vx as f32, base, &val, WORDS);
    }
    rect(&mut out, Rect::new(0, 420, W, 2), RULE);
    let footer = places::CHECK_FOOTER.fonts;
    run_in(&mut out, footer, 32.0, 832, 448.0, &v.footer, WORDS);
    rect(&mut out, Rect::new(24, 506, 848, 6), WORDS);
    out
}

/// Top of the event banners: right under the top band, so the clock, the dots and the key row
/// stay in view.
pub const BANNER_Y: i32 = BAND_H;
/// Height of the event banners.
pub const BANNER_H: i32 = 88;

/// SAVED (`Dots-Saved`, as a banner): a white strip under the band for 2 s, over whatever
/// screen shows (the live picture keeps showing around it).
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    /// `18:44 · the current clip`.
    pub line: String,
    /// `Locked on the card. Recording goes on.`
    pub body: String,
}

/// The word, the line and the body of a banner on its field.
fn banner(out: &mut Vec<Widget>, field: Rgba, ink: Rgba, word: &str, line: &str, body: &str) {
    rect(out, Rect::new(0, BANNER_Y, W, BANNER_H), field);
    let top = BANNER_Y as f32;
    let (f, word) = fitted(places::BANNER_WORD.fonts, word, places::BANNER_WORD.room);
    let w = width_f(f, &word);
    let room = W - MARGIN - (MARGIN as f32 + w + 28.0) as i32;
    // The word first in reading order: on the right in Persian.
    let (wx, x) = if i18n::rtl() {
        ((W - MARGIN) as f32 - w, MARGIN as f32)
    } else {
        (MARGIN as f32, MARGIN as f32 + w + 28.0)
    };
    run_at(out, f, wx, baseline(Font::Key50, top + 20.0), &word, ink);
    let (lines, bodies) = (places::BANNER_LINE.fonts, places::BANNER_BODY.fonts);
    run_in(out, lines, x, room, top + 10.0, line, ink);
    run_in(out, bodies, x, room, top + 50.0, body, ink);
}

/// SAVED, drawn over the screen's widgets.
pub fn saved(out: &mut Vec<Widget>, v: &Saved) {
    banner(out, WORDS, GROUND, tr("SAVED"), &v.line, &v.body);
}

/// HOT (`Dots-Heat`, as a banner): an amber strip under the band for 4 s, over whatever screen
/// shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Heat {
    /// `HOT 79°`.
    pub word: String,
    /// What was lowered (`Rear camera lowered to 720p`).
    pub line: String,
    /// The steps taken so far, in capitals (`SCREEN · LIVE VIEW`), or the thresholds.
    pub steps: String,
}

/// HOT, drawn over the screen's widgets.
pub fn heat(out: &mut Vec<Widget>, v: &Heat) {
    banner(out, HEAT, ON_HEAT, &v.word, &v.line, &v.steps);
}

/// A hazard screen (`Dots-NotRecording`, `Dots-Overheat`): tape round a black panel.
#[derive(Clone, Debug, PartialEq)]
pub struct Hazard {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// The words (`NOT RECORDING`, `TOO HOT 85°`).
    pub word: String,
    /// Large for `TOO HOT 85°` (164 px, heat amber), else 130 px white.
    pub hot: bool,
    /// The reason in hazard yellow (`Card error`); for `hot`, the white sentence under it.
    pub reason: String,
    /// Two lines of body.
    pub body: Vec<String>,
}

/// A hazard screen.
pub fn hazard(v: &Hazard) -> Vec<Widget> {
    let mut out = Vec::new();
    out.push(Widget::new(
        Rect::screen(),
        Kind::Hazard {
            a: HAZARD,
            b: GROUND,
            stripe: 24,
        },
    ));
    let panel = Rect::new(30, 30, 836, 452);
    rect(&mut out, panel, GROUND);
    let clock = v.clock.as_ref().map(|(h, m)| (h.as_str(), m.as_str()));
    clock_group(&mut out, 52.0, 46.0, clock, v.cams, QUIET);
    let room = places::HAZARD_BODY.room;
    if v.hot {
        let (word, reason, body) = (places::HOT.fonts, places::HOT_REASON.fonts, 360.0);
        run_in(&mut out, word, 48.0, panel.w - 36, 122.0, &v.word, HEAT);
        run_in(&mut out, reason, 52.0, room, 302.0, &v.reason, WORDS);
        hazard_body(&mut out, room, body, &v.body);
    } else {
        let (word, reason, body) = (places::HAZARD.fonts, places::HAZARD_REASON.fonts, 352.0);
        run_in(&mut out, word, 48.0, panel.w - 36, 136.0, &v.word, WORDS);
        run_in(&mut out, reason, 52.0, room, 282.0, &v.reason, HAZARD);
        hazard_body(&mut out, room, body, &v.body);
    }
    out
}

fn hazard_body(out: &mut Vec<Widget>, room: i32, top: f32, lines: &[String]) {
    for (i, l) in lines.iter().take(2).enumerate() {
        let top = top + 40.0 * i as f32;
        run_in(out, places::HAZARD_BODY.fonts, 52.0, room, top, l, WORDS);
    }
}

/// What sits under the band on a page (`Dots-Pair`, `Dots-Share`, and the prompts built the same
/// way: approval, confirmations, results, Wi-Fi, sign-in).
#[derive(Clone, Debug, PartialEq)]
pub enum Lead {
    /// Nothing large.
    None,
    /// A large code (Code200, `482 913`).
    Code(String),
    /// A signal word in capitals (Head130: `PAIR?`, `REMOVE?`).
    Word(String),
    /// A QR code in its white square at the left (256 px, 20 px quiet zone), with a headline
    /// (Head84) to its right; the text lines then start at x 330.
    Qr {
        /// Payload.
        payload: String,
        /// Headline in capitals.
        headline: String,
    },
}

/// A page: band, a large lead, a line, quieter lines, and the key row.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// Band (ruled, with a crumb and maybe a countdown on the right).
    pub band: Band,
    /// The large thing.
    pub lead: Lead,
    /// The first line (Lead34 under a code, Lead30 beside a QR code, Lead40 under a word).
    pub line: Option<String>,
    /// Quieter lines (Line26, `#bbb`).
    pub body: Vec<String>,
    /// Keys.
    pub keys: Keys,
}

/// A page.
pub fn page(v: &Page) -> Vec<Widget> {
    let mut out = Vec::new();
    band(&mut out, &v.band);
    let (line_place, line_top, x, body_top, step) = match &v.lead {
        Lead::None => (places::PAGE_LINE, 104.0, 32.0, 160.0, 36.0),
        Lead::Code(c) => {
            run(&mut out, Font::Code200, 28.0, 92.0, c, WORDS);
            (places::CODE_LINE, 288.0, 32.0, 336.0, 36.0)
        }
        Lead::Word(w) => {
            let word = places::PAGE_WORD.fonts;
            run_in(&mut out, word, 26.0, W - 2 * MARGIN, 92.0, w, WORDS);
            (places::PAGE_LINE, 236.0, 32.0, 292.0, 36.0)
        }
        Lead::Qr { payload, headline } => {
            out.push(Widget::new(
                Rect::new(32, 100, 256, 256),
                Kind::QrSquare {
                    payload: payload.clone(),
                    quiet: 20,
                },
            ));
            let (word, room) = (places::QR_WORD.fonts, W - 328 - MARGIN);
            run_in(&mut out, word, 328.0, room, 102.0, headline, WORDS);
            (places::QR_LINE, 202.0, 330.0, 256.0, 36.0)
        }
    };
    let room = W - x as i32 - MARGIN;
    if let Some(l) = &v.line {
        run_in(&mut out, line_place.fonts, x, room, line_top, l, WORDS);
    }
    for (i, l) in v.body.iter().enumerate() {
        let top = body_top + step * i as f32;
        if top + 26.0 > KEYS_Y as f32 - 8.0 {
            break;
        }
        run_in(&mut out, places::PAGE_BODY.fonts, x, room, top, l, LINES);
    }
    keys(&mut out, &v.keys, KeysGround::Black);
    out
}

/// Review (`Dots-Review`): a saved clip playing on the video layer, its tape, and the keys.
#[derive(Clone, Debug, PartialEq)]
pub struct Review {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// What the clip is (`SAVED 18:42 · 47 km/h`).
    pub title: String,
    /// The clip on its tape (left, width) and the play position, pixels on the 832-pixel tape.
    pub clip: (i32, i32),
    /// Play position on the tape.
    pub pos: i32,
    /// Keys: Earlier · Later · Share · Back.
    pub keys: Keys,
}

/// Review.
pub fn review(v: &Review) -> Vec<Widget> {
    let mut out = Vec::new();
    band(
        &mut out,
        &Band::new(&v.clock, v.cams, BandGround::See).right(Right::Small(v.title.clone(), WORDS)),
    );
    rect(&mut out, Rect::new(0, 340, W, 172), SEE);
    tape(
        &mut out,
        Rect::new(32, 358, 832, 20),
        NIGHT,
        &[Mark {
            x: v.clip.0,
            w: v.clip.1,
            color: WORDS,
        }],
        Some((v.pos, 4, WORDS)),
    );
    keys(&mut out, &v.keys, KeysGround::Video);
    out
}

/// Aim (`Dots-Aim`): guide lines over the live picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Aim {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// The tilt (`LEFT SIDE 2° LOW`), when something measures it.
    pub tilt: Option<String>,
    /// Keys: Front · Rear · – · Done.
    pub keys: Keys,
}

/// Aim.
pub fn aim(v: &Aim) -> Vec<Widget> {
    let mut out = Vec::new();
    // Each guide is a white line with a black one beside it, readable on sky and on road.
    for y in [196, 268] {
        rect(&mut out, Rect::new(0, y, W, 2), WORDS);
        rect(&mut out, Rect::new(0, y + 2, W, 2), GROUND);
    }
    rect(&mut out, Rect::new(446, BAND_H, 2, 268), WORDS);
    rect(&mut out, Rect::new(448, BAND_H, 2, 268), GROUND);
    let mut b = Band::new(&v.clock, v.cams, BandGround::See);
    if let Some(t) = &v.tilt {
        b.right = Right::Small(t.clone(), HEAT);
    }
    band(&mut out, &b);
    rect(&mut out, Rect::new(0, 340, W, 172), SEE);
    let horizon = tr("KEEP THE HORIZON BETWEEN THE LINES");
    let label = places::LABEL.fonts;
    run_in(&mut out, label, 32.0, W - 2 * MARGIN, 356.0, horizon, WORDS);
    keys(&mut out, &v.keys, KeysGround::Video);
    out
}

/// The rear viewer (no board: the Live view's band and the Stopped screen's key row on a
/// see-through ground, everything else the rear picture).
#[derive(Clone, Debug, PartialEq)]
pub struct RearView {
    /// Clock.
    pub clock: Option<(String, String)>,
    /// Dots.
    pub cams: Cams,
    /// Keys: Front (any key goes back).
    pub keys: Keys,
}

/// The rear viewer.
pub fn rear_view(v: &RearView) -> Vec<Widget> {
    let mut out = Vec::new();
    let mut b = Band::new(&v.clock, v.cams, BandGround::See);
    b.title = Some((tr("REAR").into(), WORDS));
    band(&mut out, &b);
    rect(&mut out, Rect::new(0, KEYS_Y, W, H - KEYS_Y), SEE);
    keys(&mut out, &v.keys, KeysGround::Video);
    out
}

/// Nothing (the Off view): the panel stays dark until a signal or a key.
pub fn off() -> Vec<Widget> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baselines_match_the_boards() {
        // Browser baselines from the Dots boards in Google Sans Flex (WebKit), to the pixel.
        assert_eq!(baseline(Font::Caps20, 104.0), 121); // THIS TRIP, 120.80
        assert_eq!(baseline(Font::Lead46, 134.0), 173); // trip line, 172.63
        assert_eq!(baseline(Font::Key50, 408.0), 450); // PHOTO, 450.00
        assert_eq!(baseline(Font::Clock52, 9.0), 53); // band clock, 52.67
        assert_eq!(baseline(Font::Head244, 86.0), 291); // SAVED, 290.95
        assert_eq!(baseline(Font::Clock300, 86.0), 338); // clock view, 338.00
    }

    #[test]
    fn widths_match_the_boards() {
        for (f, s, browser) in [
            (Font::Key50, "PHOTO", 129.82),
            (Font::Caps20, "CARD", 61.08),
            (Font::Num40, "62%", 63.65),
            (Font::Clock52, "18", 50.57),
            (Font::Sub20, "this moment", 117.01),
        ] {
            let w = width_f(f, s);
            assert!((w - browser).abs() < 0.5, "{f:?} {s}: {w} vs {browser}");
        }
    }

    #[test]
    fn tape_positions() {
        assert_eq!(tape_x(0, 0, 100, 832), 0);
        assert_eq!(tape_x(100, 0, 100, 832), 832);
        assert_eq!(tape_x(50, 0, 100, 832), 416);
        assert_eq!(tape_x(5, 10, 10, 832), 832);
    }

    #[test]
    fn untrusted_names_are_sanitized_per_style() {
        assert_eq!(sanitize(Font::Line23, "Pixel\u{202e}8\n", 32), "Pixel?8");
        assert_eq!(sanitize(Font::Line23, "Café", 32), "Café");
        assert_eq!(sanitize(Font::Lead46, "Café", 32), "Caf?");
        assert_eq!(sanitize(Font::Line23, "   ", 32), "?");
    }
}
