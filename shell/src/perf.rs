//! Performance screens (API.md §17) in the Dots style: black screen, big numerals, heavy
//! headlines, the four key labels along the bottom. The data comes from `perfd`'s feed
//! (`subscribe live`: the `performance` section, `sample` lines, `performance_result` events);
//! commands go to perfd's socket ([`crate::shell::Service::Perfd`]).
//!
//! Everything Performance-specific is here: the model, the views, the key handling (pure: it
//! returns [`Effect`]s for the controller to carry out) and the layouts. [`style`] is the one
//! place for fonts and colours: the Two dots styles and palette.
//!
//! Redraw policy (PLAN §7 rule 2, with the owner's real-time speed, 20 Dec 2026): on the Live,
//! Test and Laps views the speed, the running test (timer, distance) and the lap (clock,
//! delta) follow every live sample, at the GNSS rate (10 Hz), and only their widgets are
//! redrawn ([`Model::on_sample`]); maximum, average and the GPS rate stay once a second
//! ([`Model::second`]). State changes and results show at once.

use serde::Deserialize;
use serde_json::Value;

use crate::assets::Font;
use crate::dots;
use crate::gfx::{Rect, Rgba, W};
use crate::i18n::{self, Lang, Place, places, tr, trf, trn, tx};
use crate::model::{Key, SpeedUnit};
use crate::text;
use crate::widget::{Align, Kind, Widget};

/// Fonts and colours of the Performance screens (the only place they are chosen).
pub mod style {
    use super::{Font, Rgba, dots};

    // Colours: the Two dots palette (`crate::dots`), plus the three state colours of API.md
    // §17.4, snapped to three-digit hex so they sit exactly on ARGB4444.

    /// Screen background.
    pub const BG: Rgba = dots::GROUND;
    /// Main text and numerals.
    pub const TEXT: Rgba = dots::WORDS;
    /// Secondary text (labels, units, the clock).
    pub const MUTED: Rgba = dots::QUIET;
    /// Hairlines between the top bar, columns and the body.
    pub const LINE: Rgba = dots::RULE;
    /// An unlit state light.
    pub const OFF: Rgba = dots::RULE;
    /// Clock dots and errors.
    pub const RED: Rgba = dots::REC;
    /// Waiting for the start condition.
    pub const AMBER: Rgba = Rgba::hex(0xffbb22);
    /// Armed, ahead of the reference.
    pub const GREEN: Rgba = Rgba::hex(0x33dd99);
    /// Timing.
    pub const BLUE: Rgba = Rgba::hex(0x66aaff);

    // Fonts: Two dots styles (Google Sans Flex instances, build.rs).

    /// Big numerals (speed, times): 104 px, 700, wdth 80, tabular.
    pub const NUMERAL: Font = Font::Perf104;
    /// Heavy headlines (READY, STOP): the Dots signal words.
    pub const HEADLINE: Font = Font::Head84;
    /// Column headlines and secondary numbers.
    pub const TITLE: Font = Font::Lead46;
    /// Top bar clock: the Dots band clock.
    pub const CLOCK: Font = Font::Clock52;
    /// Key labels, top bar title, small headings: the Dots capitals.
    pub const LABEL: Font = Font::Caps22;
    /// Body lines.
    pub const BODY: Font = Font::Line28;
    /// Small print.
    pub const SMALL: Font = Font::Line24;
}

/// `performance.test` (the fields the screens use).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Test {
    /// `accel` or `decel`.
    pub kind: String,
    /// Preset id.
    pub preset: Option<String>,
    /// m/s.
    pub start_speed_mps: f64,
    /// m/s.
    pub end_speed_mps: f64,
    /// `kmh` or `mph`.
    pub unit: Option<String>,
}

impl Test {
    /// `0–100 km/h`.
    pub fn label(&self) -> String {
        let (f, u) = if self.unit.as_deref() == Some("mph") {
            (0.44704, tr("mph"))
        } else {
            (1.0 / 3.6, tr("km/h"))
        };
        format!(
            "{}–{} {u}",
            (self.start_speed_mps / f).round() as i64,
            (self.end_speed_mps / f).round() as i64
        )
    }
}

/// `performance.gps`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct GpsInfo {
    /// Measured fix rate.
    pub rate_hz: Option<f64>,
    /// `none`/`2d`/`3d`.
    pub fix: Option<String>,
    /// Satellites in use.
    pub satellites: Option<u32>,
    /// `good`/`fair`/`poor`/`none`.
    pub quality: Option<String>,
}

/// `performance.lap`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct LapInfo {
    /// `off`/`waiting`/`timing`.
    pub state: Option<String>,
    /// The line (present when set).
    pub line: Option<Value>,
    /// Completed laps.
    pub laps: Option<u32>,
    /// Last lap.
    pub last_lap_s: Option<f64>,
    /// Best lap.
    pub best_lap_s: Option<f64>,
}

/// The `performance` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Section {
    /// `unavailable`, `inactive`, `idle`, `waiting`, `armed`, `running`, `done`.
    pub state: Option<String>,
    /// While waiting.
    pub waiting_for: Option<String>,
    /// The current test.
    pub test: Option<Test>,
    /// GPS.
    pub gps: Option<GpsInfo>,
    /// Lap timing.
    pub lap: Option<LapInfo>,
}

/// Running test inside a sample.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct RunLive {
    /// s.
    pub elapsed_s: f64,
    /// m.
    pub distance_m: f64,
}

/// Lap session inside a sample.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct LapLive {
    /// Current lap.
    pub lap: u32,
    /// Seconds into it.
    pub elapsed_s: f64,
    /// Delta to the reference (negative = ahead).
    pub delta_s: Option<f64>,
}

/// A live sample (API.md §17.2).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Sample {
    /// Valid fix.
    pub valid: bool,
    /// m/s.
    pub speed_mps: f64,
    /// Satellites.
    pub satellites: Option<u32>,
    /// Fix rate.
    pub rate_hz: f64,
    /// Since the last reset.
    pub max_speed_mps: f64,
    /// Since the last reset.
    pub avg_speed_mps: f64,
    /// A running test.
    pub run: Option<RunLive>,
    /// A lap session.
    pub lap: Option<LapLive>,
}

/// A saved result (`performance_result` event, or an item of perfd's `results`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ResultInfo {
    /// Result id (`YYYYMMDD-HHMMSS-a`).
    #[serde(alias = "result_id")]
    pub id: String,
    /// `accel`/`decel`/`lap`.
    #[serde(alias = "result_kind")]
    pub kind: String,
    /// Test time or best lap.
    pub time_s: Option<f64>,
    /// Distance (stopping distance for decel).
    pub distance_m: Option<f64>,
    /// `good`/`fair`/`poor`.
    pub quality: String,
    /// The setup (tests).
    pub test: Option<Test>,
    /// Laps (sessions).
    pub laps: Option<u32>,
}

/// What the Performance screens know.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    /// The section, while perfd's feed is up.
    pub section: Option<Section>,
    /// The newest sample.
    pub sample: Option<Sample>,
    /// The sample on screen: its fast fields ([`Model::on_sample`]) follow every sample, the
    /// rest is taken once a second.
    pub shown: Option<Sample>,
    /// The newest result this session.
    pub result: Option<ResultInfo>,
}

impl Model {
    /// Section updates from a feed (`snapshot`/`state` data); true when something changed.
    pub fn merge(&mut self, data: &Value) -> bool {
        let Some(v) = data.get("performance") else {
            return false;
        };
        let s: Option<Section> = serde_json::from_value(v.clone()).ok();
        let changed = s != self.section;
        if s.is_some() {
            self.section = s;
        }
        changed
    }

    /// perfd's feed closed: nothing shown may stay.
    pub fn forget(&mut self) {
        self.section = None;
        self.sample = None;
        self.shown = None;
    }

    /// A `sample` line. The fast fields (validity, speed, the running test and the lap) go on
    /// screen at once; true when they changed (the controller then redraws a fast view).
    pub fn on_sample(&mut self, v: &Value) -> bool {
        let Ok(s) = serde_json::from_value::<Sample>(v.clone()) else {
            return false;
        };
        let changed = match &mut self.shown {
            Some(sh) => {
                let fast = |x: &Sample| (x.valid, x.speed_mps, x.run.clone(), x.lap.clone());
                let before = fast(sh);
                sh.valid = s.valid;
                sh.speed_mps = s.speed_mps;
                sh.run = s.run.clone();
                sh.lap = s.lap.clone();
                before != fast(sh)
            }
            None => {
                self.shown = Some(s.clone());
                true
            }
        };
        self.sample = Some(s);
        changed
    }

    /// An event; true when it is a Performance result.
    pub fn on_event(&mut self, ev: &Value) -> bool {
        if ev["kind"] != "performance_result" {
            return false;
        }
        // The event's own `kind` is the event kind; the result's is `result_kind`.
        let mut v = ev.clone();
        if let Some(o) = v.as_object_mut() {
            o.remove("kind");
        }
        self.result = serde_json::from_value(v).ok();
        true
    }

    /// Once a second: the shown sample; true when it changed.
    pub fn second(&mut self) -> bool {
        if self.shown != self.sample {
            self.shown = self.sample.clone();
            return true;
        }
        false
    }

    fn state(&self) -> &str {
        self.section
            .as_ref()
            .and_then(|s| s.state.as_deref())
            .unwrap_or("unavailable")
    }

    /// A test is armed, waiting to start or timing, or a lap session is open: the Performance
    /// screens stay through the driving rules (the car moving, the screen-off timer). A test
    /// that has its result (`done`, waiting for the car to stop) is not counted here: the
    /// controller keeps a result for a while of its own (`PERF_RESULT_KEEP_MS`).
    pub fn active(&self) -> bool {
        let test = matches!(self.state(), "waiting" | "armed" | "running");
        let laps = self
            .section
            .as_ref()
            .and_then(|s| s.lap.as_ref())
            .and_then(|l| l.state.as_deref())
            .is_some_and(|s| s != "off");
        test || laps
    }

    /// The test has its result and waits for the car to stop before it arms again.
    pub fn done(&self) -> bool {
        self.state() == "done"
    }

    /// A test is set up in perfd (armed, waiting, timing or done): leaving the Test view
    /// cancels it.
    pub fn test_armed(&self) -> bool {
        armed(self.state())
    }
}

/// The Performance screens.
#[derive(Clone, Debug, PartialEq)]
pub enum View {
    /// Live, maximum and average speed.
    Live,
    /// Pick a test (three presets and Back, one per key).
    Pick,
    /// The armed or running test and its result.
    Test,
    /// Lap timing.
    Laps,
    /// Saved results, newest first.
    History {
        /// Items from perfd's `results`.
        items: Vec<ResultInfo>,
        /// Selected row.
        sel: usize,
    },
}

/// What a key asks the controller to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// A command to perfd; on success, `ok` is shown as a short note (if any).
    Send {
        /// Command line.
        cmd: String,
        /// Note on success.
        ok: Option<&'static str>,
    },
    /// Open a view on top.
    Push(View),
    /// Replace the current view.
    Replace(View),
    /// Load the history (perfd `results`) and open it.
    History,
    /// Close the current view.
    Pop,
}

/// A preset offered on the camera: id, headline, unit, what it measures.
pub type PresetChoice = (&'static str, &'static str, &'static str, &'static str);

/// The three test presets offered on the camera, in the display unit first.
pub fn presets(unit: SpeedUnit) -> [PresetChoice; 3] {
    match unit {
        SpeedUnit::Kmh => [
            ("0_100_kmh", "0–100", tx("km/h"), tx("Acceleration")),
            ("100_0_kmh", "100–0", tx("km/h"), tx("Braking")),
            ("0_60_mph", "0–60", tx("mph"), tx("Acceleration")),
        ],
        SpeedUnit::Mph => [
            ("0_60_mph", "0–60", tx("mph"), tx("Acceleration")),
            ("60_0_mph", "60–0", tx("mph"), tx("Braking")),
            ("0_100_kmh", "0–100", tx("km/h"), tx("Acceleration")),
        ],
    }
}

/// Short text for a perfd error code.
pub fn error_text(code: &str) -> &'static str {
    match code {
        "no_fix" => tx("No GPS fix yet"),
        "no_heading" => tx("Drive a little first"),
        "no_line" => tx("Set the start line first"),
        "no_session" => tx("No lap session"),
        "busy" => tx("Stop the lap session first"),
        "heat" => tx("Too hot for tests"),
        _ => tx("Performance not available"),
    }
}

fn armed(state: &str) -> bool {
    matches!(state, "waiting" | "armed" | "running" | "done")
}

/// Key handling for `view` (short presses; `long` is a press held past the long-press time).
pub fn on_key(view: &View, key: Key, long: bool, m: &Model, unit: SpeedUnit) -> Vec<Effect> {
    let send = |cmd: &str, ok: Option<&'static str>| Effect::Send {
        cmd: cmd.into(),
        ok,
    };
    match (view, key) {
        (View::Live, Key::K1) => vec![Effect::Push(View::Pick)],
        (View::Live, Key::K2) => vec![Effect::Push(View::Laps)],
        (View::Live, Key::K3) if long => {
            vec![send("speed reset", Some(tx("Max and average reset")))]
        }
        (View::Live, Key::K3) => vec![Effect::History],
        (View::Pick, Key::K1 | Key::K2 | Key::K3) => {
            let i = match key {
                Key::K1 => 0,
                Key::K2 => 1,
                _ => 2,
            };
            let id = presets(unit)[i].0;
            vec![
                send(&format!("arm {{\"preset\":\"{id}\"}}"), None),
                Effect::Replace(View::Test),
            ]
        }
        (View::Test, Key::K1) if armed(m.state()) => vec![send("cancel", None)],
        (View::Test, Key::K1) => vec![send("arm", None)],
        (View::Test, Key::K2) => vec![send("cancel", None), Effect::Replace(View::Pick)],
        // Leaving the test screen disarms it, so nothing locks clips unseen.
        (View::Test, Key::K4) => vec![send("cancel", None), Effect::Pop],
        (View::Laps, Key::K1) => vec![send("line set", Some(tx("Start line set")))],
        (View::Laps, Key::K2) => {
            let on = m
                .section
                .as_ref()
                .and_then(|s| s.lap.as_ref())
                .and_then(|l| l.state.as_deref())
                .is_some_and(|s| s != "off");
            if on {
                vec![send("lap stop", Some(tx("Session saved")))]
            } else {
                vec![send("lap start", None)]
            }
        }
        (View::History { items, sel }, Key::K1 | Key::K2) if !items.is_empty() => {
            let n = items.len();
            let sel = if key == Key::K1 {
                (sel + n - 1) % n
            } else {
                (sel + 1) % n
            };
            vec![Effect::Replace(View::History {
                items: items.clone(),
                sel,
            })]
        }
        (_, Key::K4) => vec![Effect::Pop],
        _ => Vec::new(),
    }
}

// ------------------------------------------------------------------ layout

const TOP_H: i32 = 72;
const BODY_TOP: i32 = TOP_H + 2;
const KEYS_Y: i32 = 440;
const COL: i32 = W / 4;
const PAD: i32 = 32;

/// One line at the style's place ([`style`]'s font first, smaller ones where a translation is
/// too long), at the right edge instead of the left in Persian.
fn text_in(out: &mut Vec<Widget>, r: Rect, p: Place, color: Rgba, s: &str, align: Align) {
    let (font, s) = dots::fitted(p.fonts, s, r.w);
    let align = match align {
        Align::Left if i18n::rtl() => Align::Right,
        a => a,
    };
    text_w(out, r, font, color, &s, align);
}

fn text_w(out: &mut Vec<Widget>, r: Rect, font: Font, color: Rgba, s: &str, align: Align) {
    // The widget must hold all the ink (it is what a redraw clears): accents and tails may reach
    // out of a line made for capitals. Grown evenly, the baseline stays.
    let (up, down) = text::ink(font, s);
    let base = (r.h + text::cap_height(font)) / 2;
    let d = (up - base).max(base + down - r.h).max(0);
    let r = Rect::new(r.x, r.y - d, r.w, r.h + 2 * d);
    out.push(Widget::new(
        r,
        Kind::Text {
            font,
            color,
            text: s.to_string(),
            align,
        },
    ));
}

fn fill(out: &mut Vec<Widget>, r: Rect, color: Rgba) {
    out.push(Widget::new(r, Kind::Fill { color, radius: 0 }));
}

fn speed_text(mps: f64, unit: SpeedUnit) -> String {
    let v = match unit {
        SpeedUnit::Kmh => mps * 3.6,
        SpeedUnit::Mph => mps / 0.44704,
    };
    format!("{}", v.round() as i64)
}

fn unit_text(unit: SpeedUnit) -> &'static str {
    match unit {
        SpeedUnit::Kmh => tr("KM/H"),
        SpeedUnit::Mph => tr("MPH"),
    }
}

/// `1:31.42` for a lap, `6.17` for a test time.
pub fn time_text(s: f64) -> String {
    if s >= 60.0 {
        let m = (s / 60.0).floor();
        format!("{}:{:05.2}", m as i64, s - m * 60.0)
    } else {
        format!("{s:.2}")
    }
}

/// A result on the result screen: tenths (owner default, 19 Dec 2026). The running timer and
/// the lap clock show tenths too since they follow every live sample (owner, 20 Dec 2026:
/// real-time speed); the API and exports keep the full value.
pub fn result_text(s: f64) -> String {
    if s >= 60.0 {
        let m = (s / 60.0).floor();
        format!("{}:{:04.1}", m as i64, s - m * 60.0)
    } else {
        format!("{s:.1}")
    }
}

/// Lap clock while timing, in tenths (it follows every live sample).
fn lap_clock(s: f64) -> String {
    let ds = (s.max(0.0) * 10.0).floor() as i64;
    format!("{}:{:02}.{}", ds / 600, ds / 10 % 60, ds % 10)
}

/// A running test's timer, in tenths like the result (it follows every live sample).
fn run_clock(s: f64) -> String {
    let ds = (s.max(0.0) * 10.0).floor() as i64;
    if ds >= 600 {
        format!("{}:{:02}.{}", ds / 600, ds / 10 % 60, ds % 10)
    } else {
        format!("{}.{}", ds / 10, ds % 10)
    }
}

/// The four state lights: GPS quality, waiting, armed, timing (API.md §17.4 colours).
fn lights(m: &Model) -> [Rgba; 4] {
    let gps = match m
        .section
        .as_ref()
        .and_then(|s| s.gps.as_ref())
        .and_then(|g| g.quality.as_deref())
    {
        Some("good") => style::GREEN,
        Some("fair") => style::AMBER,
        Some("poor") | Some("none") => style::RED,
        _ => style::OFF,
    };
    let st = m.state();
    let lap = m
        .section
        .as_ref()
        .and_then(|s| s.lap.as_ref())
        .and_then(|l| l.state.as_deref())
        .unwrap_or("off");
    let on = |b: bool, c: Rgba| if b { c } else { style::OFF };
    [
        gps,
        on(st == "waiting" || lap == "waiting", style::AMBER),
        on(st == "armed", style::GREEN),
        if st == "done" {
            style::TEXT
        } else {
            on(st == "running" || lap == "timing", style::BLUE)
        },
    ]
}

/// The top bar: clock (red dots), title or a note, the four state lights, a hairline.
fn top_bar(out: &mut Vec<Widget>, clock: Option<&str>, title: &str, note: Option<&str>, m: &Model) {
    let mut x = PAD;
    if let Some(c) = clock
        && let Some((h, mi)) = c.split_once(':')
    {
        let hw = text::measure(style::CLOCK, h);
        text_w(
            out,
            Rect::new(x, 0, hw + 2, TOP_H),
            style::CLOCK,
            style::MUTED,
            h,
            Align::Left,
        );
        // The Dots band's clock: two 12-pixel dots, 10 apart, 8 from the digits.
        x += hw + 8;
        for y in [19, 41] {
            out.push(Widget::new(
                Rect::new(x, y, 12, 12),
                Kind::Dot { color: style::RED },
            ));
        }
        x += 20;
        let mw = text::measure(style::CLOCK, mi);
        text_w(
            out,
            Rect::new(x, 0, mw + 2, TOP_H),
            style::CLOCK,
            style::MUTED,
            mi,
            Align::Left,
        );
        x += mw + 28;
    }
    let (t, c) = match note {
        Some(n) => (n, style::AMBER),
        None => (title, style::MUTED),
    };
    let lights_x = W - PAD - 4 * 30 + 10;
    let (font, t) = dots::fitted(places::PERF_TITLE.fonts, t, lights_x - x - 16);
    let r = Rect::new(x, 0, lights_x - x - 16, TOP_H);
    text_w(out, r, font, c, &t, Align::Left);
    for (i, col) in lights(m).iter().enumerate() {
        out.push(Widget::new(
            Rect::new(lights_x + i as i32 * 30, 26, 20, 20),
            Kind::Dot { color: *col },
        ));
    }
    fill(out, Rect::new(0, TOP_H, W, 2), style::LINE);
}

/// Key labels along the bottom, one per key, with the Dots bar under each.
fn keys(out: &mut Vec<Widget>, labels: [&str; 4]) {
    for (i, l) in labels.iter().enumerate() {
        if l.is_empty() {
            continue;
        }
        let x = i as i32 * COL;
        let back = i == 3;
        let c = if back { style::MUTED } else { style::TEXT };
        let r = Rect::new(x + 24, KEYS_Y, COL - 48, 40);
        text_in(out, r, places::PERF_KEY, c, l, Align::Left);
        fill(out, Rect::new(x + 24, KEYS_Y + 48, COL - 48, 6), c);
    }
}

/// A big number with its unit to the right, centred on the screen.
fn big_number(out: &mut Vec<Widget>, y: i32, n: &str, unit: &str, color: Rgba) {
    let nw = text::measure(style::NUMERAL, n);
    let uw = if unit.is_empty() {
        0
    } else {
        text::measure(style::LABEL, unit) + 16
    };
    let x = (W - nw - uw) / 2;
    text_w(
        out,
        Rect::new(x, y, nw + 4, 120),
        style::NUMERAL,
        color,
        n,
        Align::Left,
    );
    if uw > 0 {
        text_w(
            out,
            Rect::new(x + nw + 16, y + 60, uw, 60),
            style::LABEL,
            style::MUTED,
            unit,
            Align::Left,
        );
    }
}

fn headline(out: &mut Vec<Widget>, y: i32, s: &str, color: Rgba) {
    let r = Rect::new(PAD, y, W - 2 * PAD, 96);
    text_in(out, r, places::PERF_HEADLINE, color, s, Align::Center);
}

fn line(out: &mut Vec<Widget>, y: i32, s: &str, color: Rgba) {
    let r = Rect::new(PAD, y, W - 2 * PAD, 40);
    text_in(out, r, places::PERF_LINE, color, s, Align::Center);
}

/// A label over a value, in one of three stat columns.
fn stat(out: &mut Vec<Widget>, i: i32, label: &str, value: &str) {
    let w = (W - 2 * PAD) / 3;
    let x = PAD + i * w;
    let r = Rect::new(x, 318, w, 30);
    text_in(
        out,
        r,
        places::PERF_STAT,
        style::MUTED,
        label,
        Align::Center,
    );
    text_w(
        out,
        Rect::new(x, 352, w, 56),
        style::TITLE,
        style::TEXT,
        value,
        Align::Center,
    );
}

fn quality_color(q: &str) -> Rgba {
    match q {
        "good" => style::TEXT,
        "fair" => style::AMBER,
        _ => style::RED,
    }
}

/// perfd's word for how good the GPS was, in the user's language.
fn quality_text(q: &str) -> String {
    match q {
        "good" => tr("good").into(),
        "fair" => tr("fair").into(),
        "poor" => tr("poor").into(),
        q => q.into(),
    }
}

/// The widgets of `view`. `note` is a short message for the top bar (errors, confirmations).
pub fn widgets(
    view: &View,
    m: &Model,
    unit: SpeedUnit,
    clock: Option<&str>,
    note: Option<&str>,
) -> Vec<Widget> {
    let mut out = Vec::new();
    let st = m.state();
    let sample = m.shown.as_ref().filter(|s| s.valid);
    let test = m.section.as_ref().and_then(|s| s.test.clone());
    match view {
        View::Live => {
            top_bar(&mut out, clock, tr("PERFORMANCE"), note, m);
            if st == "unavailable" {
                headline(&mut out, 150, tr("NOT AVAILABLE"), style::MUTED);
                line(
                    &mut out,
                    260,
                    tr("The Performance service is not running"),
                    style::MUTED,
                );
            } else {
                match sample {
                    Some(s) => big_number(
                        &mut out,
                        110,
                        &speed_text(s.speed_mps, unit),
                        unit_text(unit),
                        style::TEXT,
                    ),
                    None => {
                        big_number(&mut out, 110, "–", unit_text(unit), style::MUTED);
                        line(&mut out, 240, tr("Waiting for GPS"), style::AMBER);
                    }
                }
                let s = m.shown.as_ref();
                stat(
                    &mut out,
                    0,
                    tr("MAX"),
                    &s.map_or("–".into(), |s| speed_text(s.max_speed_mps, unit)),
                );
                stat(
                    &mut out,
                    1,
                    tr("AVERAGE"),
                    &s.map_or("–".into(), |s| speed_text(s.avg_speed_mps, unit)),
                );
                let gps = s.filter(|s| s.rate_hz > 0.0).map_or("–".into(), |s| {
                    format!(
                        "{} · {}",
                        trf("{0} Hz", &[&(s.rate_hz.round() as i64)]),
                        s.satellites.unwrap_or(0)
                    )
                });
                stat(&mut out, 2, tr("GPS · SATS"), &gps);
            }
            keys(
                &mut out,
                [tr("TEST"), tr("LAPS"), tr("HISTORY"), tr("BACK")],
            );
        }
        View::Pick => {
            top_bar(&mut out, clock, tr("PERFORMANCE · TEST"), note, m);
            let current = test.as_ref().and_then(|t| t.preset.clone());
            for (i, (id, head, u, kind)) in presets(unit).iter().enumerate() {
                let x = i as i32 * COL;
                let sel = current.as_deref() == Some(*id);
                let (bg, fg, sub) = if sel {
                    (style::TEXT, style::BG, style::BG)
                } else {
                    (style::BG, style::TEXT, style::MUTED)
                };
                if sel {
                    fill(
                        &mut out,
                        Rect::new(x, BODY_TOP, COL, KEYS_Y + 54 - BODY_TOP),
                        bg,
                    );
                }
                text_w(
                    &mut out,
                    Rect::new(x + 24, 110, COL - 48, 60),
                    style::TITLE,
                    fg,
                    head,
                    if i18n::rtl() {
                        Align::Right
                    } else {
                        Align::Left
                    },
                );
                for (y, s) in [(186, tr(u)), (226, tr(kind))] {
                    let r = Rect::new(x + 24, y, COL - 48, 34);
                    text_in(&mut out, r, places::PERF_CHOICE, sub, s, Align::Left);
                }
                if sel {
                    let r = Rect::new(x + 24, 390, COL - 48, 30);
                    text_in(
                        &mut out,
                        r,
                        places::PERF_KEY,
                        fg,
                        tr("LAST USED"),
                        Align::Left,
                    );
                }
                fill(&mut out, Rect::new(x + 24, KEYS_Y + 48, COL - 48, 6), fg);
            }
            let r = Rect::new(3 * COL + 24, 110, COL - 48, 60);
            text_in(
                &mut out,
                r,
                places::PERF_BACK,
                style::MUTED,
                tr("BACK"),
                Align::Left,
            );
            fill(
                &mut out,
                Rect::new(3 * COL + 24, KEYS_Y + 48, COL - 48, 6),
                style::MUTED,
            );
            for i in 1..4 {
                fill(
                    &mut out,
                    Rect::new(i * COL - 1, BODY_TOP, 2, KEYS_Y + 54 - BODY_TOP),
                    style::LINE,
                );
            }
        }
        View::Test => {
            let label = test.as_ref().map_or(tr("TEST").into(), Test::label);
            top_bar(&mut out, clock, &label.to_uppercase(), note, m);
            let t = test.clone().unwrap_or_default();
            let u = |mps: f64| {
                let u = match unit {
                    SpeedUnit::Kmh => tr("km/h"),
                    SpeedUnit::Mph => tr("mph"),
                };
                format!("{} {u}", speed_text(mps, unit))
            };
            let fresh = m.result.as_ref().filter(|r| r.kind != "lap");
            match st {
                "waiting" => {
                    let w = m
                        .section
                        .as_ref()
                        .and_then(|s| s.waiting_for.clone())
                        .unwrap_or_default();
                    let (h, l) = match w.as_str() {
                        "stop" => (tr("STOP"), tr("Come to a stop to arm").to_string()),
                        "slow_down" => (
                            tr("SLOW DOWN"),
                            trf("Get below {0}", &[&u(t.start_speed_mps)]),
                        ),
                        "speed_up" => (
                            tr("SPEED UP"),
                            trf("Get near {0}", &[&u(t.start_speed_mps)]),
                        ),
                        "accel_axis" => (
                            tr("CALIBRATE"),
                            tr("Stand still, then drive straight").into(),
                        ),
                        _ => (tr("NO GPS"), tr("Waiting for a fix").to_string()),
                    };
                    headline(&mut out, 130, h, style::AMBER);
                    line(&mut out, 250, &l, style::MUTED);
                }
                "armed" => {
                    headline(&mut out, 130, tr("READY"), style::GREEN);
                    let l = if t.kind == "decel" {
                        trf("Brake from {0}", &[&u(t.start_speed_mps)])
                    } else if t.start_speed_mps <= 0.0 {
                        tr("Launch when ready").to_string()
                    } else {
                        trf("Timing starts at {0}", &[&u(t.start_speed_mps)])
                    };
                    line(&mut out, 250, &l, style::MUTED);
                }
                "running" => {
                    let s = m.shown.as_ref();
                    big_number(
                        &mut out,
                        100,
                        &s.map_or("–".into(), |s| speed_text(s.speed_mps, unit)),
                        unit_text(unit),
                        style::BLUE,
                    );
                    let run = s.and_then(|s| s.run.clone()).unwrap_or_default();
                    line(
                        &mut out,
                        250,
                        &trf(
                            "TIMING · {0} s · {1} m",
                            &[&run_clock(run.elapsed_s), &(run.distance_m.round() as i64)],
                        ),
                        style::BLUE,
                    );
                }
                "done" if fresh.is_some() => {
                    let r = fresh.cloned().unwrap_or_default();
                    big_number(
                        &mut out,
                        100,
                        &r.time_s.map_or("–".into(), result_text),
                        tr("S"),
                        style::TEXT,
                    );
                    let mut parts = vec![label.clone()];
                    if let Some(d) = r.distance_m.filter(|_| r.kind == "decel") {
                        parts.push(trf("{0} m", &[&format!("{d:.1}")]));
                    }
                    parts.push(quality_text(&r.quality));
                    line(&mut out, 250, &parts.join(" · "), quality_color(&r.quality));
                    line(&mut out, 300, tr("Ready for the next run"), style::MUTED);
                }
                "unavailable" => {
                    headline(&mut out, 130, tr("NOT AVAILABLE"), style::MUTED);
                }
                _ => {
                    headline(&mut out, 130, tr("NOT ARMED"), style::MUTED);
                    line(&mut out, 250, tr("Press ARM to start"), style::MUTED);
                }
            }
            keys(
                &mut out,
                [
                    if armed(st) { tr("CANCEL") } else { tr("ARM") },
                    tr("TESTS"),
                    "",
                    tr("BACK"),
                ],
            );
        }
        View::Laps => {
            top_bar(&mut out, clock, tr("PERFORMANCE · LAPS"), note, m);
            let lap = m
                .section
                .as_ref()
                .and_then(|s| s.lap.clone())
                .unwrap_or_default();
            let lst = lap.state.as_deref().unwrap_or("off");
            match lst {
                "timing" => {
                    let live = m
                        .shown
                        .as_ref()
                        .and_then(|s| s.lap.clone())
                        .unwrap_or_default();
                    let r = Rect::new(PAD, 96, 200, 44);
                    let n = trf("LAP {0}", &[&live.lap.max(1)]);
                    text_in(&mut out, r, places::PERF_LAP, style::MUTED, &n, Align::Left);
                    big_number(&mut out, 120, &lap_clock(live.elapsed_s), "", style::BLUE);
                    if let Some(d) = live.delta_s {
                        let (s, c) = if d <= 0.0 {
                            (format!("−{:.2}", -d), style::GREEN)
                        } else {
                            (format!("+{d:.2}"), style::RED)
                        };
                        text_w(
                            &mut out,
                            Rect::new(W - PAD - 220, 96, 220, 44),
                            style::TITLE,
                            c,
                            &s,
                            Align::Right,
                        );
                    }
                    stat(
                        &mut out,
                        0,
                        tr("LAST"),
                        &lap.last_lap_s.map_or("–".into(), time_text),
                    );
                    stat(
                        &mut out,
                        1,
                        tr("BEST"),
                        &lap.best_lap_s.map_or("–".into(), time_text),
                    );
                    stat(&mut out, 2, tr("LAPS"), &lap.laps.unwrap_or(0).to_string());
                }
                "waiting" => {
                    headline(&mut out, 130, tr("TO THE LINE"), style::AMBER);
                    line(
                        &mut out,
                        250,
                        tr("Timing starts at the start line"),
                        style::MUTED,
                    );
                }
                _ if lap.line.is_some() => {
                    headline(&mut out, 130, tr("LINE SET"), style::TEXT);
                    line(
                        &mut out,
                        250,
                        tr("Press START, then cross the line"),
                        style::MUTED,
                    );
                }
                _ => {
                    headline(&mut out, 130, tr("NO LINE"), style::MUTED);
                    line(
                        &mut out,
                        250,
                        tr("Stop on the start line, facing the way you drive"),
                        style::MUTED,
                    );
                    line(&mut out, 290, tr("then press SET LINE"), style::MUTED);
                }
            }
            keys(
                &mut out,
                [
                    tr("SET LINE"),
                    if lst == "off" {
                        tr("START@lap")
                    } else {
                        tr("STOP@lap")
                    },
                    "",
                    tr("BACK"),
                ],
            );
        }
        View::History { items, sel } => {
            top_bar(&mut out, clock, tr("PERFORMANCE · HISTORY"), note, m);
            if items.is_empty() {
                headline(&mut out, 130, tr("NO RESULTS"), style::MUTED);
                line(
                    &mut out,
                    250,
                    tr("Saved tests and lap sessions show here"),
                    style::MUTED,
                );
            }
            let first = sel.saturating_sub(3);
            for (row, it) in items.iter().enumerate().skip(first).take(4) {
                let y = BODY_TOP + 12 + (row - first) as i32 * 88;
                let selected = row == *sel;
                let (fg, sub) = if selected {
                    fill(&mut out, Rect::new(0, y - 6, W, 84), style::TEXT);
                    (style::BG, style::BG)
                } else {
                    (style::TEXT, style::MUTED)
                };
                let time = it.time_s.map_or("–".into(), time_text);
                text_w(
                    &mut out,
                    Rect::new(PAD, y, 220, 72),
                    style::TITLE,
                    fg,
                    &if time.contains(':') {
                        time
                    } else {
                        trf("{0} s", &[&time])
                    },
                    Align::Left,
                );
                let what = match it.kind.as_str() {
                    "lap" => trn(
                        it.laps.unwrap_or(0),
                        "Best lap · {0} lap",
                        "Best lap · {0} laps",
                        &[],
                    ),
                    _ => it
                        .test
                        .as_ref()
                        .map_or_else(|| it.kind.clone(), Test::label),
                };
                let r = Rect::new(PAD + 240, y, 380, 72);
                text_in(&mut out, r, places::PERF_RESULT, fg, &what, Align::Left);
                let quality = if selected {
                    style::BG
                } else {
                    quality_color(&it.quality)
                };
                for (y, c, s) in [
                    (y + 6, sub, id_date(&it.id)),
                    (y + 38, quality, quality_text(&it.quality)),
                ] {
                    let r = Rect::new(W - PAD - 200, y, 200, 30);
                    text_in(&mut out, r, places::PERF_SMALL, c, &s, Align::Right);
                }
            }
            keys(&mut out, [tr("UP"), tr("DOWN"), "", tr("BACK")]);
        }
    }
    out
}

/// `19 Dec 10:15` from a result id (`20261219-101500-a`, GPS time).
fn id_date(id: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let b = id.as_bytes();
    if b.len() < 13 || !id[..8].bytes().all(|c| c.is_ascii_digit()) {
        return id.to_string();
    }
    let m: usize = id[4..6].parse().unwrap_or(0);
    let d: u32 = id[6..8].parse().unwrap_or(0);
    let month = match i18n::lang() {
        Lang::En => MONTHS.get(m.wrapping_sub(1)).unwrap_or(&"?"),
        _ => i18n::month(m),
    };
    format!("{d} {month} {}:{}", &id[9..11], &id[11..13])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(state: &str) -> Model {
        let mut m = Model::default();
        m.merge(&json!({"performance": {"state": state, "test": {"kind": "accel", "preset": "0_100_kmh", "start_speed_mps": 0.0, "end_speed_mps": 27.7778, "unit": "kmh"}, "gps": {"quality": "good"}}}));
        m
    }

    #[test]
    fn keys_map_to_perfd_commands() {
        let m = model("idle");
        let e = on_key(&View::Pick, Key::K2, false, &m, SpeedUnit::Kmh);
        assert_eq!(
            e[0],
            Effect::Send {
                cmd: r#"arm {"preset":"100_0_kmh"}"#.into(),
                ok: None
            }
        );
        assert_eq!(e[1], Effect::Replace(View::Test));
        assert_eq!(
            on_key(&View::Test, Key::K1, false, &model("armed"), SpeedUnit::Kmh)[0],
            Effect::Send {
                cmd: "cancel".into(),
                ok: None
            }
        );
        assert_eq!(
            on_key(&View::Live, Key::K3, true, &m, SpeedUnit::Kmh)[0],
            Effect::Send {
                cmd: "speed reset".into(),
                ok: Some("Max and average reset")
            }
        );
        assert_eq!(
            on_key(&View::Live, Key::K3, false, &m, SpeedUnit::Kmh),
            vec![Effect::History]
        );
        // Back from a test disarms it.
        assert_eq!(
            on_key(&View::Test, Key::K4, false, &m, SpeedUnit::Kmh),
            vec![
                Effect::Send {
                    cmd: "cancel".into(),
                    ok: None
                },
                Effect::Pop
            ]
        );
        assert_eq!(presets(SpeedUnit::Mph)[0].0, "0_60_mph");
    }

    #[test]
    fn lights_follow_the_state() {
        let l = lights(&model("armed"));
        assert_eq!(l, [style::GREEN, style::OFF, style::GREEN, style::OFF]);
        let l = lights(&model("waiting"));
        assert_eq!(l[1], style::AMBER);
        assert_eq!(lights(&Model::default()), [style::OFF; 4]);
    }

    #[test]
    fn speed_follows_every_sample_and_the_rest_once_a_second() {
        let mut m = model("running");
        assert!(m.on_sample(&json!({"valid": true, "speed_mps": 12.0, "rate_hz": 10.0})));
        assert_eq!(
            m.shown.as_ref().unwrap().speed_mps,
            12.0,
            "the first sample shows"
        );
        assert!(!m.second());
        // The next sample: speed and timer at once, maximum and GPS rate at the second.
        assert!(
            m.on_sample(&json!({"valid": true, "speed_mps": 12.6, "rate_hz": 9.5,
            "max_speed_mps": 30.0, "run": {"elapsed_s": 3.42, "distance_m": 20.0}}))
        );
        let sh = m.shown.clone().unwrap();
        assert_eq!(sh.speed_mps, 12.6);
        assert_eq!(sh.run.unwrap().elapsed_s, 3.42);
        assert_eq!((sh.max_speed_mps, sh.rate_hz), (0.0, 10.0));
        assert!(
            !m.on_sample(&json!({"valid": true, "speed_mps": 12.6, "rate_hz": 9.0,
            "max_speed_mps": 31.0, "run": {"elapsed_s": 3.42, "distance_m": 20.0}})),
            "nothing fast changed"
        );
        assert!(m.second());
        assert_eq!(m.shown.as_ref().unwrap().max_speed_mps, 31.0);
        assert!(!m.second());
        assert!(m.on_event(&json!({"kind": "performance_result", "result_id": "20261219-101500-a", "result_kind": "accel", "time_s": 6.17, "quality": "good"})));
        assert_eq!(m.result.as_ref().unwrap().time_s, Some(6.17));
        m.forget();
        assert_eq!(m.state(), "unavailable");
    }

    #[test]
    fn texts() {
        assert_eq!(time_text(6.174), "6.17");
        assert_eq!(time_text(91.42), "1:31.42");
        assert_eq!(result_text(6.17), "6.2");
        assert_eq!(result_text(91.42), "1:31.4");
        assert_eq!(lap_clock(75.96), "1:15.9");
        assert_eq!(run_clock(3.46), "3.4");
        assert_eq!(run_clock(64.0), "1:04.0");
        assert_eq!(id_date("20261219-101500-a"), "19 Dec 10:15");
        assert_eq!(
            model("idle").section.unwrap().test.unwrap().label(),
            "0–100 km/h"
        );
    }
}
