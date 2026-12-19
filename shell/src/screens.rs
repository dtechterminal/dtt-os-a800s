//! Layouts of every screen as widget lists. Pure functions of what they are given, so the
//! simulator and the tests see exactly what the camera draws.
//!
//! Geometry is the design canvas (448×256 board, `design/canvas/Cam*.dc.html`) at 2×.

use crate::assets::{Font, Icon};
use crate::gfx::{Rect, Rgba, W};
use crate::text;
use crate::widget::{Align, Kind, Widget};

/// Background behind menus (design `#121318`).
pub const BG: Rgba = Rgba::hex(0x121318);
/// Pill background on video (solid, PLAN §7 rule 3).
pub const PILL: Rgba = Rgba::hex(0x121318);
/// Tiles and rows.
pub const SURFACE: Rgba = Rgba::hex(0x292a2f);
/// Text on surfaces.
pub const ON_SURFACE: Rgba = Rgba::hex(0xe4e1e9);
/// Secondary text.
pub const MUTED_TEXT: Rgba = Rgba::hex(0xc6c5d0);
/// White.
pub const WHITE: Rgba = Rgba::hex(0xffffff);
/// Selection (indigo fallback, UI-1).
pub const PRIMARY: Rgba = Rgba::hex(0xbac3ff);
/// Text on selection.
pub const ON_PRIMARY: Rgba = Rgba::hex(0x08218a);
/// Recording red (fixed, UI-1).
pub const RED: Rgba = Rgba::hex(0xe5484d);
/// Heat amber container (fixed, UI-1).
pub const AMBER: Rgba = Rgba::hex(0xffdcbd);
/// Text on amber.
pub const ON_AMBER: Rgba = Rgba::hex(0x4a2800);
/// Inactive dot.
pub const GREY: Rgba = Rgba::hex(0x8f9099);

/// Banner and message tone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Something stopped working (not recording).
    Red,
    /// Warning (heat, slow card).
    Amber,
    /// Information.
    Neutral,
}

impl Tone {
    fn colors(self) -> (Rgba, Rgba) {
        match self {
            Tone::Red => (RED, WHITE),
            Tone::Amber => (AMBER, ON_AMBER),
            Tone::Neutral => (PILL, WHITE),
        }
    }
}

/// One line banner under the status row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Banner {
    /// Tone.
    pub tone: Tone,
    /// Icon.
    pub icon: Icon,
    /// Text.
    pub text: String,
}

/// A soft-key label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Soft {
    /// Icon.
    pub icon: Icon,
    /// Label.
    pub label: String,
}

/// Shorthand.
pub fn soft(icon: Icon, label: &str) -> Option<Soft> {
    Some(Soft {
        icon,
        label: label.to_string(),
    })
}

/// Soft-key row height and top.
const KEY_Y: i32 = 456;
const KEY_H: i32 = 44;

/// Labels for the four keys under the screen.
pub fn softkeys(keys: &[Option<Soft>; 4], bg: Rgba, out: &mut Vec<Widget>) {
    let col = W / 4;
    for (i, k) in keys.iter().enumerate() {
        let Some(k) = k else { continue };
        let tw = text::measure(Font::M22, &k.label);
        let w = 16 + 24 + 8 + tw + 18;
        let x = i as i32 * col + (col - w) / 2;
        let r = Rect::new(x, KEY_Y, w, KEY_H);
        out.push(Widget::new(
            r,
            Kind::Fill {
                color: bg,
                radius: KEY_H / 2,
            },
        ));
        out.push(Widget::new(
            Rect::new(x + 16, KEY_Y, 24, KEY_H),
            Kind::Icon {
                icon: k.icon,
                size: 24,
                color: WHITE,
            },
        ));
        out.push(Widget::new(
            Rect::new(x + 48, KEY_Y, tw + 2, KEY_H),
            Kind::Text {
                font: Font::M22,
                color: WHITE,
                text: k.label.clone(),
                align: Align::Left,
            },
        ));
    }
}

/// Content of a status pill.
#[derive(Clone, Debug)]
pub struct PillSpec {
    /// Leading dot.
    pub dot: Option<Rgba>,
    /// Leading icon.
    pub icon: Option<Icon>,
    /// Text (may be empty for icon-only pills).
    pub text: String,
    /// Background.
    pub bg: Rgba,
    /// Foreground.
    pub fg: Rgba,
}

const PILL_H: i32 = 40;
const PILL_PAD: i32 = 14;

/// Width of a status pill.
pub fn pill_width(p: &PillSpec) -> i32 {
    let mut w = 2 * PILL_PAD;
    if p.dot.is_some() {
        w += 16 + 10;
    }
    if p.icon.is_some() {
        w += 24;
        if !p.text.is_empty() {
            w += 8;
        }
    }
    w + text::measure(Font::M22, &p.text)
}

/// Adds a status pill with its left edge at `x`; returns its width.
pub fn pill(x: i32, y: i32, p: &PillSpec, out: &mut Vec<Widget>) -> i32 {
    let w = pill_width(p);
    out.push(Widget::new(
        Rect::new(x, y, w, PILL_H),
        Kind::Fill {
            color: p.bg,
            radius: 12,
        },
    ));
    let mut cx = x + PILL_PAD;
    if let Some(d) = p.dot {
        out.push(Widget::new(
            Rect::new(cx, y + (PILL_H - 16) / 2, 16, 16),
            Kind::Dot { color: d },
        ));
        cx += 26;
    }
    if let Some(i) = p.icon {
        out.push(Widget::new(
            Rect::new(cx, y, 24, PILL_H),
            Kind::Icon {
                icon: i,
                size: 24,
                color: p.fg,
            },
        ));
        cx += 32;
    }
    if !p.text.is_empty() {
        let tw = text::measure(Font::M22, &p.text);
        out.push(Widget::new(
            Rect::new(cx, y, tw + 2, PILL_H),
            Kind::Text {
                font: Font::M22,
                color: p.fg,
                text: p.text.clone(),
                align: Align::Left,
            },
        ));
    }
    w
}

/// Adds a banner centred under the status row.
pub fn banner(b: &Banner, out: &mut Vec<Widget>) {
    banner_at(b, 68, out);
}

/// A banner whose top edge is at `y` (a toast under a standing fault banner uses 128).
pub fn banner_at(b: &Banner, y: i32, out: &mut Vec<Widget>) {
    let (bg, fg) = b.tone.colors();
    let t = text::fit(Font::B26, &b.text, W - 32 - 80);
    let tw = text::measure(Font::B26, &t);
    let w = 24 + 32 + 12 + tw + 28;
    let x = (W - w) / 2;
    let h = 52;
    out.push(Widget::new(
        Rect::new(x, y, w, h),
        Kind::Fill {
            color: bg,
            radius: 20,
        },
    ));
    out.push(Widget::new(
        Rect::new(x + 24, y, 32, h),
        Kind::Icon {
            icon: b.icon,
            size: 32,
            color: fg,
        },
    ));
    out.push(Widget::new(
        Rect::new(x + 68, y, tw + 2, h),
        Kind::Text {
            font: Font::B26,
            color: fg,
            text: t,
            align: Align::Left,
        },
    ));
}

/// Rear picture-in-picture window on the video layer (contract with recorderd, CONTRACTS.md).
pub const REAR_PIP: Rect = Rect::new(624, 296, 256, 144);
/// Speed box.
const SPEED: Rect = Rect::new(16, 356, 0, 84);

/// Everything the driving overlay shows.
#[derive(Clone, Debug, Default)]
pub struct Driving {
    /// REC pill text, dot colour and background.
    pub rec: Option<PillSpec>,
    /// Resolution pill text (`4K · 1080p`).
    pub resolution: Option<String>,
    /// Microphone on (S12 indicator); `None` when unknown.
    pub mic: Option<bool>,
    /// GPS has a fix.
    pub gps: bool,
    /// Phones are on the hotspot.
    pub wifi: bool,
    /// Temperature pill (°C) and whether it is a warning.
    pub temp: Option<(i32, bool)>,
    /// Speed text (`--` without a fix) and unit; `None` hides the box.
    pub speed: Option<(String, &'static str)>,
    /// Draw the rear frame.
    pub rear_frame: bool,
    /// Banner.
    pub banner: Option<Banner>,
    /// Minimal view (UI-4): no status pills except REC.
    pub minimal: bool,
    /// Camera clock `HH:MM`; `None` when the clock is not set.
    pub clock: Option<String>,
    /// A toast shown under `banner` when the banner is a standing fault (so a fault that does
    /// not go away, such as no rear camera, never hides the feedback of a key press).
    pub toast: Option<Banner>,
}

/// The driving overlay (transparent background, video below).
pub fn driving(d: &Driving, keys: Option<&[Option<Soft>; 4]>) -> Vec<Widget> {
    let mut out = Vec::new();
    let y = 16;
    let mut x = 16;
    if let Some(rec) = &d.rec {
        x += pill(x, y, rec, &mut out) + 12;
    }
    if !d.minimal
        && let Some(res) = &d.resolution
    {
        let p = PillSpec {
            dot: None,
            icon: None,
            text: res.clone(),
            bg: PILL,
            fg: WHITE,
        };
        x += pill(x, y, &p, &mut out) + 12;
    }
    // S12: the microphone indicator shows in every driving view.
    if let Some(on) = d.mic {
        let p = PillSpec {
            dot: None,
            icon: Some(if on { Icon::Mic } else { Icon::MicOff }),
            text: String::new(),
            bg: PILL,
            fg: if on { WHITE } else { GREY },
        };
        pill(x, y, &p, &mut out);
    }
    if !d.minimal {
        // Right side, right to left: clock, temperature, Wi-Fi, GPS.
        let mut rx = W - 16;
        let mut right = Vec::new();
        if let Some(c) = &d.clock {
            right.push(PillSpec {
                dot: None,
                icon: None,
                text: c.clone(),
                bg: PILL,
                fg: WHITE,
            });
        }
        if let Some((t, warn)) = d.temp {
            right.push(PillSpec {
                dot: None,
                icon: None,
                text: format!("{t}°"),
                bg: if warn { AMBER } else { PILL },
                fg: if warn { ON_AMBER } else { WHITE },
            });
        }
        if d.wifi {
            right.push(PillSpec {
                dot: None,
                icon: Some(Icon::Wifi),
                text: String::new(),
                bg: PILL,
                fg: WHITE,
            });
        }
        if d.gps {
            right.push(PillSpec {
                dot: None,
                icon: Some(Icon::LocationOn),
                text: "GPS".into(),
                bg: PILL,
                fg: WHITE,
            });
        }
        for p in right {
            rx -= pill_width(&p);
            pill(rx, y, &p, &mut out);
            rx -= 12;
        }
    }
    if let Some(b) = &d.banner {
        banner(b, &mut out);
    }
    if let Some(t) = &d.toast {
        banner_at(t, 128, &mut out);
    }
    if let Some((num, unit)) = &d.speed {
        let numw = text::measure(Font::B64, "188");
        let unitw = text::measure(Font::M22, unit);
        let w = 20 + numw + 10 + unitw + 22;
        let r = Rect::new(SPEED.x, SPEED.y, w, SPEED.h);
        let base = r.y + (r.h + text::cap_height(Font::B64)) / 2;
        out.push(Widget::new(
            r,
            Kind::Fill {
                color: PILL,
                radius: 20,
            },
        ));
        out.push(Widget::new(
            Rect::new(r.x + 20, r.y, numw, r.h),
            Kind::TextAt {
                font: Font::B64,
                color: WHITE,
                text: num.clone(),
                baseline: base,
                align: Align::Right,
            },
        ));
        out.push(Widget::new(
            Rect::new(r.x + 30 + numw, r.y, unitw + 2, r.h),
            Kind::TextAt {
                font: Font::M22,
                color: WHITE,
                text: unit.to_string(),
                baseline: base,
                align: Align::Left,
            },
        ));
    }
    if d.rear_frame {
        out.push(Widget::new(
            REAR_PIP,
            Kind::Frame {
                color: WHITE,
                width: 4,
                radius: 12,
            },
        ));
    }
    if let Some(k) = keys {
        softkeys(k, PILL, &mut out);
    }
    out
}

/// One tile of the main menu.
pub struct Tile {
    /// Icon (56 px).
    pub icon: Icon,
    /// Label.
    pub label: &'static str,
}

/// Main menu: 4×2 tiles (`CamMenu`).
pub fn menu(tiles: &[Tile], sel: usize) -> Vec<Widget> {
    let mut out = Vec::new();
    let (tw, th, gap) = (198, 198, 16);
    for (i, t) in tiles.iter().enumerate() {
        let col = (i % 4) as i32;
        let row = (i / 4) as i32;
        let r = Rect::new(28 + col * (tw + gap), 24 + row * (th + gap), tw, th);
        let selected = i == sel;
        let (bg, fg, rad) = if selected {
            (PRIMARY, ON_PRIMARY, 68)
        } else {
            (SURFACE, ON_SURFACE, 20)
        };
        out.push(Widget::new(
            r,
            Kind::Shape {
                color: bg,
                radius: rad,
            },
        ));
        out.push(Widget::new(
            Rect::new(r.x, r.y + 40, r.w, 64),
            Kind::Icon {
                icon: t.icon,
                size: 56,
                color: fg,
            },
        ));
        out.push(Widget::new(
            Rect::new(r.x + 8, r.y + 118, r.w - 16, 36),
            Kind::Text {
                font: Font::M22,
                color: fg,
                text: t.label.to_string(),
                align: Align::Center,
            },
        ));
    }
    softkeys(
        &[
            soft(Icon::ChevronLeft, "Left"),
            soft(Icon::ChevronRight, "Right"),
            soft(Icon::Check, "OK"),
            soft(Icon::ArrowBack, "Back"),
        ],
        SURFACE,
        &mut out,
    );
    out
}

/// One list row.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Label.
    pub label: String,
    /// Value on the right.
    pub value: String,
}

/// Rows visible at once.
pub const LIST_ROWS: usize = 5;

/// A titled list (settings pages, paired phones).
pub fn list(title: &str, rows: &[Row], sel: usize, keys: &[Option<Soft>; 4]) -> Vec<Widget> {
    let mut out = Vec::new();
    out.push(Widget::new(
        Rect::new(40, 20, W - 80, 52),
        Kind::Text {
            font: Font::B36,
            color: WHITE,
            text: text::fit(Font::B36, title, W - 160),
            align: Align::Left,
        },
    ));
    if rows.len() > LIST_ROWS {
        out.push(Widget::new(
            Rect::new(W - 200, 20, 160, 52),
            Kind::Text {
                font: Font::M22,
                color: MUTED_TEXT,
                text: format!("{} of {}", sel + 1, rows.len()),
                align: Align::Right,
            },
        ));
    }
    let first = sel
        .saturating_sub(LIST_ROWS - 1)
        .min(rows.len().saturating_sub(LIST_ROWS));
    for (i, row) in rows.iter().enumerate().skip(first).take(LIST_ROWS) {
        let y = 88 + (i - first) as i32 * 68;
        let r = Rect::new(28, y, W - 56, 60);
        let selected = i == sel;
        let (bg, fg) = if selected {
            (PRIMARY, ON_PRIMARY)
        } else {
            (SURFACE, ON_SURFACE)
        };
        out.push(Widget::new(
            r,
            Kind::Shape {
                color: bg,
                radius: 18,
            },
        ));
        let vw = if row.value.is_empty() {
            0
        } else {
            text::measure(Font::B26, &row.value).min(r.w / 2)
        };
        let lw = r.w - 48 - vw - 24;
        out.push(Widget::new(
            Rect::new(r.x + 24, y, lw, 60),
            Kind::Text {
                font: Font::M28,
                color: fg,
                text: text::fit(Font::M28, &row.label, lw),
                align: Align::Left,
            },
        ));
        if vw > 0 {
            out.push(Widget::new(
                Rect::new(r.right() - 24 - vw, y, vw, 60),
                Kind::Text {
                    font: Font::B26,
                    color: fg,
                    text: text::fit(Font::B26, &row.value, vw),
                    align: Align::Right,
                },
            ));
        }
    }
    softkeys(keys, SURFACE, &mut out);
    out
}

/// Full-screen message: alerts, results, confirmations (`CamOverheat`).
pub fn message(
    icon: Icon,
    tone: Tone,
    title: &str,
    body: &str,
    keys: &[Option<Soft>; 4],
) -> Vec<Widget> {
    let mut out = Vec::new();
    let icon_color = match tone {
        Tone::Red => RED,
        Tone::Amber => AMBER,
        Tone::Neutral => PRIMARY,
    };
    out.push(Widget::new(
        Rect::new((W - 120) / 2, 28, 120, 120),
        Kind::Icon {
            icon,
            size: 96,
            color: icon_color,
        },
    ));
    let t = text::fit(Font::B48, title, W - 80);
    out.push(Widget::new(
        Rect::new(40, 150, W - 80, 64),
        Kind::TextAt {
            font: Font::B48,
            color: WHITE,
            text: t,
            baseline: 200,
            align: Align::Center,
        },
    ));
    for (i, line) in text::wrap(Font::M28, body, 760)
        .into_iter()
        .take(4)
        .enumerate()
    {
        let base = 256 + i as i32 * 40;
        out.push(Widget::new(
            Rect::new(40, base - 32, W - 80, 42),
            Kind::TextAt {
                font: Font::M28,
                color: ON_SURFACE,
                text: line,
                baseline: base,
                align: Align::Center,
            },
        ));
    }
    softkeys(keys, SURFACE, &mut out);
    out
}

fn mmss(s: u32) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

/// What the pairing screen shows.
#[derive(Clone, Debug, Default)]
pub struct PairView {
    /// QR payload.
    pub qr: Option<String>,
    /// 6-digit code.
    pub code: Option<String>,
    /// Full SSID.
    pub ssid: String,
    /// Seconds left on the code.
    pub expires_in_s: Option<u32>,
    /// Failed attempts left.
    pub attempts_left: Option<u32>,
    /// Hotspot passphrase, when camweb gave it.
    pub passphrase: Option<String>,
    /// Show the code and passphrase instead of the QR code.
    pub show_code: bool,
}

/// Groups a 6-digit code as `482 913`.
pub fn group_code(c: &str) -> String {
    if c.len() == 6 && c.is_ascii() {
        format!("{} {}", &c[..3], &c[3..])
    } else {
        c.to_string()
    }
}

fn info_pills(v: &PairView, centred: Option<i32>, x: i32, y: i32, out: &mut Vec<Widget>) {
    let mut pills = vec![PillSpec {
        dot: None,
        icon: Some(Icon::Wifi),
        text: v.ssid.clone(),
        bg: SURFACE,
        fg: ON_SURFACE,
    }];
    if let Some(s) = v.expires_in_s {
        pills.push(PillSpec {
            dot: None,
            icon: Some(Icon::Timer),
            text: mmss(s),
            bg: SURFACE,
            fg: ON_SURFACE,
        });
    }
    match centred {
        Some(cy) => {
            let total: i32 =
                pills.iter().map(pill_width).sum::<i32>() + 12 * (pills.len() as i32 - 1);
            let mut px = (W - total) / 2;
            for p in &pills {
                px += pill(px, cy, p, out) + 12;
            }
        }
        None => {
            for (i, p) in pills.iter().enumerate() {
                pill(x, y + i as i32 * 56, p, out);
            }
        }
    }
}

/// Pairing (UI-12): QR code, or on request the code and passphrase.
pub fn pairing(v: &PairView) -> Vec<Widget> {
    let mut out = Vec::new();
    if v.show_code || v.qr.is_none() {
        out.push(Widget::new(
            Rect::new(40, 40, W - 80, 60),
            Kind::TextAt {
                font: Font::M28,
                color: ON_SURFACE,
                text: "Pair a phone: enter this code in the app".into(),
                baseline: 76,
                align: Align::Center,
            },
        ));
        let code = v
            .code
            .as_deref()
            .map(group_code)
            .unwrap_or_else(|| "– – –".into());
        out.push(Widget::new(
            Rect::new(40, 100, W - 80, 130),
            Kind::TextAt {
                font: Font::B104,
                color: WHITE,
                text: code,
                baseline: 200,
                align: Align::Center,
            },
        ));
        info_pills(v, Some(226), 0, 0, &mut out);
        out.push(Widget::new(
            Rect::new(40, 290, W - 80, 36),
            Kind::TextAt {
                font: Font::M22,
                color: MUTED_TEXT,
                text: "Wi-Fi passphrase".into(),
                baseline: 318,
                align: Align::Center,
            },
        ));
        let pass = v
            .passphrase
            .clone()
            .unwrap_or_else(|| "Not available".into());
        out.push(Widget::new(
            Rect::new(40, 330, W - 80, 56),
            Kind::TextAt {
                font: Font::B36,
                color: WHITE,
                text: text::fit(Font::B36, &pass, W - 80),
                baseline: 372,
                align: Align::Center,
            },
        ));
        if let Some(a) = v.attempts_left {
            out.push(Widget::new(
                Rect::new(40, 392, W - 80, 40),
                Kind::TextAt {
                    font: Font::M22,
                    color: MUTED_TEXT,
                    text: attempts(a),
                    baseline: 424,
                    align: Align::Center,
                },
            ));
        }
        let first = if v.qr.is_some() {
            soft(Icon::QrCode2, "QR code")
        } else {
            None
        };
        softkeys(
            &[first, None, None, soft(Icon::Close, "Cancel")],
            SURFACE,
            &mut out,
        );
    } else {
        out.push(Widget::new(
            Rect::new(40, 24, 404, 404),
            Kind::Qr {
                payload: v.qr.clone().unwrap_or_default(),
            },
        ));
        let x = 480;
        out.push(Widget::new(
            Rect::new(x, 40, W - x - 24, 56),
            Kind::TextAt {
                font: Font::B36,
                color: WHITE,
                text: "Pair a phone".into(),
                baseline: 84,
                align: Align::Left,
            },
        ));
        for (i, line) in text::wrap(
            Font::M28,
            "Scan this code in the DTT app, then approve the phone here.",
            W - x - 32,
        )
        .into_iter()
        .take(3)
        .enumerate()
        {
            let base = 136 + i as i32 * 38;
            out.push(Widget::new(
                Rect::new(x, base - 30, W - x - 24, 40),
                Kind::TextAt {
                    font: Font::M28,
                    color: ON_SURFACE,
                    text: line,
                    baseline: base,
                    align: Align::Left,
                },
            ));
        }
        info_pills(v, None, x, 260, &mut out);
        if let Some(a) = v.attempts_left {
            out.push(Widget::new(
                Rect::new(x, 372, W - x - 24, 40),
                Kind::Text {
                    font: Font::M22,
                    color: MUTED_TEXT,
                    text: attempts(a),
                    align: Align::Left,
                },
            ));
        }
        softkeys(
            &[
                soft(Icon::Dialpad, "Code"),
                None,
                None,
                soft(Icon::Close, "Cancel"),
            ],
            SURFACE,
            &mut out,
        );
    }
    out
}

fn attempts(a: u32) -> String {
    if a == 1 {
        "1 attempt left".into()
    } else {
        format!("{a} attempts left")
    }
}

/// Approval prompt (UI-12): "Pair <client_name>?" with the check code.
pub fn approval(client_name: &str, check_code: &str) -> Vec<Widget> {
    let mut out = Vec::new();
    out.push(Widget::new(
        Rect::new((W - 120) / 2, 16, 120, 120),
        Kind::Icon {
            icon: Icon::Smartphone,
            size: 96,
            color: PRIMARY,
        },
    ));
    let name = text::sanitize(client_name, 32);
    let title = text::fit(Font::B48, &format!("Pair “{name}”?"), W - 80);
    out.push(Widget::new(
        Rect::new(40, 136, W - 80, 64),
        Kind::TextAt {
            font: Font::B48,
            color: WHITE,
            text: title,
            baseline: 186,
            align: Align::Center,
        },
    ));
    out.push(Widget::new(
        Rect::new(40, 206, W - 80, 40),
        Kind::TextAt {
            font: Font::M28,
            color: ON_SURFACE,
            text: "Approve only if the phone shows this check code:".into(),
            baseline: 238,
            align: Align::Center,
        },
    ));
    let code = text::sanitize(check_code, 12);
    let cw = text::measure(Font::B80, &code).max(200) + 64;
    let r = Rect::new((W - cw) / 2, 268, cw, 120);
    out.push(Widget::new(
        r,
        Kind::Fill {
            color: SURFACE,
            radius: 24,
        },
    ));
    out.push(Widget::new(
        r,
        Kind::Text {
            font: Font::B80,
            color: WHITE,
            text: code,
            align: Align::Center,
        },
    ));
    softkeys(
        &[
            soft(Icon::Close, "Deny"),
            None,
            None,
            soft(Icon::Check, "Approve"),
        ],
        SURFACE,
        &mut out,
    );
    out
}

/// Browser sign-in code.
pub fn login(code: Option<&str>, expires_in_s: Option<u32>) -> Vec<Widget> {
    let mut out = Vec::new();
    out.push(Widget::new(
        Rect::new(40, 40, W - 80, 60),
        Kind::TextAt {
            font: Font::B36,
            color: WHITE,
            text: "Sign in a browser".into(),
            baseline: 84,
            align: Align::Center,
        },
    ));
    let code = code.map(group_code).unwrap_or_else(|| "– – –".into());
    out.push(Widget::new(
        Rect::new(40, 100, W - 80, 130),
        Kind::TextAt {
            font: Font::B104,
            color: WHITE,
            text: code,
            baseline: 210,
            align: Align::Center,
        },
    ));
    for (i, line) in text::wrap(
        Font::M28,
        "Open http://192.168.1.1:8080 on the camera's Wi-Fi and enter this code.",
        760,
    )
    .into_iter()
    .enumerate()
    {
        let base = 276 + i as i32 * 38;
        out.push(Widget::new(
            Rect::new(40, base - 30, W - 80, 40),
            Kind::TextAt {
                font: Font::M28,
                color: ON_SURFACE,
                text: line,
                baseline: base,
                align: Align::Center,
            },
        ));
    }
    if let Some(s) = expires_in_s {
        let p = PillSpec {
            dot: None,
            icon: Some(Icon::Timer),
            text: mmss(s),
            bg: SURFACE,
            fg: ON_SURFACE,
        };
        pill((W - pill_width(&p)) / 2, 360, &p, &mut out);
    }
    softkeys(
        &[None, None, None, soft(Icon::Close, "Cancel")],
        SURFACE,
        &mut out,
    );
    out
}

/// *Wi-Fi details* (API.md Q3): SSID and passphrase for browsers.
pub fn wifi_details(ssid: &str, passphrase: Option<&str>) -> Vec<Widget> {
    let mut out = Vec::new();
    out.push(Widget::new(
        Rect::new(40, 20, W - 80, 52),
        Kind::Text {
            font: Font::B36,
            color: WHITE,
            text: "Wi-Fi details".into(),
            align: Align::Left,
        },
    ));
    let mut y = 120;
    for (label, value) in [
        ("Network", ssid),
        ("Passphrase", passphrase.unwrap_or("Not available")),
    ] {
        out.push(Widget::new(
            Rect::new(40, y - 26, W - 80, 32),
            Kind::TextAt {
                font: Font::M22,
                color: MUTED_TEXT,
                text: label.into(),
                baseline: y,
                align: Align::Left,
            },
        ));
        out.push(Widget::new(
            Rect::new(40, y + 6, W - 80, 56),
            Kind::TextAt {
                font: Font::B48,
                color: WHITE,
                text: text::fit(Font::B48, value, W - 80),
                baseline: y + 52,
                align: Align::Left,
            },
        ));
        y += 120;
    }
    out.push(Widget::new(
        Rect::new(40, 350, W - 80, 40),
        Kind::TextAt {
            font: Font::M22,
            color: MUTED_TEXT,
            text: "Anyone who can see this screen can join the camera's Wi-Fi.".into(),
            baseline: 380,
            align: Align::Left,
        },
    ));
    softkeys(
        &[None, None, None, soft(Icon::ArrowBack, "Back")],
        SURFACE,
        &mut out,
    );
    out
}

// ------------------------------------------------------------------ boot screen

/// Behind the boot screen: black, as the panel is between the bootloader logo and the shell.
pub const BOOT_BG: Rgba = Rgba::hex(0x000000);
// The DTT OS boot bar colours (the M3 boot screen, `dtt-m3` logo entry 0).
const BOOT_BLUE: Rgba = Rgba::hex(0x4797ff);
const BOOT_WHITE: Rgba = Rgba::hex(0xf9fafa);
const BOOT_DIM: Rgba = Rgba::hex(0x4a4f56);
const BOOT_TEXT: Rgba = Rgba::hex(0x9fa3a8);
const BOOT_TRACK: Rgba = Rgba::hex(0x232426);

/// Where one boot step is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// Finished: white.
    Done,
    /// In progress: blue.
    Now,
    /// Not started: grey.
    Later,
}

/// The boot steps' icons: bootloader, kernel, system, memory card, camera, recording, Wi-Fi,
/// ready (the M3 boot bar's eight cells).
pub const BOOT_ICONS: [Icon; 8] = [
    Icon::RocketLaunch,
    Icon::Memory,
    Icon::PowerSettingsNew,
    Icon::SdCard,
    Icon::Videocam,
    Icon::RadioButtonChecked,
    Icon::Wifi,
    Icon::CheckCircle,
];

/// The power-on logo U-Boot shows from MISC (`os/board/a800s/misc/`): the boot screen at its
/// first step, so the shell's boot screen continues it without a jump.
pub fn boot_logo() -> Vec<Widget> {
    let mut steps = BOOT_ICONS.map(|i| (i, Step::Later));
    steps[0].1 = Step::Now;
    boot(&steps, 0.0, "Starting bootloader")
}

/// The DTT OS boot screen: the mark, "DTT OS", a row of step icons, a progress line and what
/// is starting. The M3's boot frame (`dtt-os/bootlogo/CONTRACTS.md` "Frame geometry",
/// 320×240) scaled by 32/15 to the 512-line panel and centred on its 896 columns.
pub fn boot(steps: &[(Icon, Step)], progress: f32, status: &str) -> Vec<Widget> {
    let mut out = Vec::new();
    // Mark: ring centre (160, 63) on the M3, 0.92 px per unit; here (448, 134), 1.92 px.
    out.push(Widget::new(
        Rect::new(W / 2 - 96, 38, 192, 192),
        Kind::Icon {
            icon: Icon::DttMark,
            size: 192,
            color: BOOT_WHITE,
        },
    ));
    // "DTT" bold white, "OS" regular blue, centred as one line; M3 baseline 148, here 316.
    let gap = text::measure(Font::Gsb52, " ");
    let (a, b) = (
        text::measure(Font::Gsb52, "DTT"),
        text::measure(Font::Gsr52, "OS"),
    );
    let x = (W - (a + gap + b)) / 2;
    for (x, w, s, font, color) in [
        (x, a, "DTT", Font::Gsb52, BOOT_WHITE),
        (x + a + gap, b, "OS", Font::Gsr52, BOOT_BLUE),
    ] {
        out.push(Widget::new(
            Rect::new(x - 4, 262, w + 8, 68),
            Kind::TextAt {
                font,
                color,
                text: s.into(),
                baseline: 316,
                align: Align::Left,
            },
        ));
    }
    // Step icons: M3 cells 20 px apart centred on y 186; here 43 px apart on y 397.
    const PITCH: i32 = 43;
    let n = steps.len() as i32;
    let x0 = W / 2 - (n - 1) * PITCH / 2;
    for (i, (icon, step)) in steps.iter().enumerate() {
        let cx = x0 + i as i32 * PITCH;
        out.push(Widget::new(
            Rect::new(cx - 20, 377, 40, 40),
            Kind::Icon {
                icon: *icon,
                size: 32,
                color: match step {
                    Step::Done => BOOT_WHITE,
                    Step::Now => BOOT_BLUE,
                    Step::Later => BOOT_DIM,
                },
            },
        ));
    }
    // Progress line: M3 track x 80..239, y 196, 2 px; here 341 px wide at y 418, 4 px.
    let track = Rect::new(W / 2 - 170, 418, 341, 4);
    out.push(Widget::new(
        track,
        Kind::Shape {
            color: BOOT_TRACK,
            radius: 2,
        },
    ));
    let fill = (track.w as f32 * progress.clamp(0.0, 1.0)).round() as i32;
    if fill > 0 {
        out.push(Widget::new(
            Rect::new(track.x, track.y, fill.max(4), track.h),
            Kind::Shape {
                color: BOOT_WHITE,
                radius: 2,
            },
        ));
    }
    // Caption: M3 baseline 220, here 469.
    out.push(Widget::new(
        Rect::new(40, 440, W - 80, 40),
        Kind::TextAt {
            font: Font::M22,
            color: BOOT_TEXT,
            text: text::fit(Font::M22, status, W - 80),
            baseline: 469,
            align: Align::Center,
        },
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::H;

    fn inside(ws: &[Widget]) {
        let screen = Rect::new(0, 0, W, H);
        for w in ws {
            assert_eq!(
                w.rect.intersect(&screen),
                w.rect,
                "widget off screen: {w:?}"
            );
        }
    }

    #[test]
    fn layouts_stay_on_screen() {
        let d = Driving {
            rec: Some(PillSpec {
                dot: Some(RED),
                icon: None,
                text: "REC 00:01:23".into(),
                bg: PILL,
                fg: WHITE,
            }),
            resolution: Some("4K · 1080p".into()),
            mic: Some(true),
            gps: true,
            wifi: true,
            temp: Some((79, true)),
            speed: Some(("188".into(), "km/h")),
            rear_frame: true,
            banner: Some(Banner {
                tone: Tone::Amber,
                icon: Icon::DeviceThermostat,
                text: "x".repeat(200),
            }),
            minimal: false,
            clock: Some("23:59".into()),
            toast: Some(Banner {
                tone: Tone::Neutral,
                icon: Icon::Lock,
                text: "Marking this moment".into(),
            }),
        };
        inside(&driving(
            &d,
            Some(&[
                soft(Icon::PhotoCamera, "Photo"),
                soft(Icon::Lock, "Lock"),
                soft(Icon::Mic, "Mic"),
                soft(Icon::Apps, "Menu"),
            ]),
        ));
        let v = PairView {
            qr: Some("x".repeat(160)),
            code: Some("482913".into()),
            ssid: "DTT-A800S-7F2C".into(),
            expires_in_s: Some(107),
            attempts_left: Some(5),
            passphrase: Some("k7m2p-xq4rt-9hnwe-c3vja".into()),
            show_code: false,
        };
        inside(&pairing(&v));
        inside(&pairing(&PairView {
            show_code: true,
            ..v
        }));
        inside(&approval(&"W".repeat(80), "4F2A"));
        let steps = [(Icon::RocketLaunch, Step::Done); 8];
        inside(&boot(&steps, 1.0, &"Starting ".repeat(40)));
        inside(&message(
            Icon::Warning,
            Tone::Amber,
            &"Long ".repeat(40),
            &"word ".repeat(200),
            &[None, None, None, None],
        ));
    }

    #[test]
    fn rear_pip_does_not_cover_softkeys_or_speed() {
        assert!(REAR_PIP.bottom() <= KEY_Y);
        const { assert!(REAR_PIP.x > SPEED.x + 300) };
    }
}
