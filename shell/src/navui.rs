//! Navigation screens (docs/NAVIGATION.md): compass, map and guidance.
//!
//! As `perf`: its own module with a model, pure view functions and a key table; `shell.rs`
//! only routes keys and feeds to it. Stage 1 is the compass, which needs no map: the heading is
//! the GPS course over ground (the camera has no magnetometer), so it is only known while the
//! car moves; stopped, the last course stays on the screen in a quieter colour.

use crate::assets::Font;
use crate::dots::{self, Band, BandGround, Cams, Keys, KeysGround, Right};
use crate::gfx::{Rect, Rgba, W};
use crate::model::Key;
use crate::widget::Widget;

/// Below this speed the GPS course is noise: the heading is held.
pub const COURSE_MIN_MPS: f64 = 1.5;

/// Which navigation screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// Heading in degrees and words, speed.
    Compass,
}

/// What a key asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Show another navigation screen.
    Show(View),
    /// Leave navigation (back to the driving screen, the live view).
    Close,
}

/// The heading and where it came from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Model {
    /// Last course over ground taken while moving, degrees clockwise from north.
    pub heading_deg: Option<f64>,
    /// The heading is from the newest fix (the car is moving), not held from before.
    pub live: bool,
    /// A position fix is there.
    pub fix: bool,
}

impl Model {
    /// A GPS report: `fix`, speed and course as the `gps` section gives them. Returns whether
    /// anything the screens show changed.
    pub fn on_gps(&mut self, fix: bool, speed_mps: Option<f64>, course_deg: Option<f64>) -> bool {
        let before = *self;
        self.fix = fix;
        let moving = fix && speed_mps.is_some_and(|v| v >= COURSE_MIN_MPS);
        match course_deg.filter(|c| moving && c.is_finite()) {
            Some(c) => {
                self.heading_deg = Some(c.rem_euclid(360.0));
                self.live = true;
            }
            None => self.live = false,
        }
        *self != before
    }

    /// No GPS feed any more: nothing is known.
    pub fn forget(&mut self) {
        *self = Model::default();
    }
}

/// The heading in whole degrees, 0 to 359.
pub fn degrees(heading: f64) -> u32 {
    (heading.rem_euclid(360.0).round() as u32) % 360
}

/// The heading in words, eight points.
pub fn words(heading: f64) -> &'static str {
    const W8: [&str; 8] = [
        "NORTH",
        "NORTH EAST",
        "EAST",
        "SOUTH EAST",
        "SOUTH",
        "SOUTH WEST",
        "WEST",
        "NORTH WEST",
    ];
    W8[(((heading.rem_euclid(360.0) + 22.5) / 45.0) as usize) % 8]
}

/// What a key does on a navigation screen.
pub fn on_key(view: View, key: Key, _long: bool) -> Vec<Effect> {
    match (view, key) {
        (_, Key::K4) => vec![Effect::Close],
        _ => Vec::new(),
    }
}

/// What the screens need from the shell.
pub struct Ctx<'a> {
    /// Clock.
    pub clock: &'a Option<(String, String)>,
    /// Both dots.
    pub cams: Cams,
    /// Speed as text and its unit (`47`, `KM/H`); `None` without a fix.
    pub speed: Option<(String, String)>,
}

/// The widgets of a navigation screen and its background.
pub fn widgets(view: View, m: &Model, cx: &Ctx) -> (Vec<Widget>, Rgba) {
    match view {
        View::Compass => (compass(m, cx), dots::GROUND),
    }
}

/// Tape geometry: pixels per degree, top, and the heights of its parts.
const TAPE_PX_PER_DEG: f64 = 6.0;
const TAPE_Y: i32 = dots::BAND_H + 14;

fn tape_label(deg: i32) -> Option<&'static str> {
    Some(match deg {
        0 => "N",
        45 => "NE",
        90 => "E",
        135 => "SE",
        180 => "S",
        225 => "SW",
        270 => "W",
        315 => "NW",
        _ => return None,
    })
}

/// The compass tape: the horizon as a strip that slides under a fixed mark, a tick every 15°,
/// letters at the eight points. Only rectangles and short runs of text.
fn tape(out: &mut Vec<Widget>, heading: f64, color: Rgba) {
    let half = (W as f64 / 2.0 / TAPE_PX_PER_DEG).ceil() as i32 + 15;
    let centre = heading.round() as i32;
    let first = (centre - half).div_euclid(15) * 15;
    let mut d = first;
    while d <= centre + half {
        let x = W / 2 + ((f64::from(d) - heading) * TAPE_PX_PER_DEG).round() as i32;
        let deg = d.rem_euclid(360);
        if let Some(l) = tape_label(deg) {
            let c = if deg == 0 { dots::REC } else { color };
            let w = dots::width(Font::Lead46, l);
            if x - w / 2 >= 0 && x + w / 2 < W {
                dots::run(out, Font::Lead46, (x - w / 2) as f32, TAPE_Y as f32, l, c);
            }
            if (2..W - 2).contains(&x) {
                dots::rect(out, Rect::new(x - 2, TAPE_Y + 52, 4, 22), c);
            }
        } else if (1..W - 1).contains(&x) {
            dots::rect(out, Rect::new(x - 1, TAPE_Y + 60, 2, 14), dots::NIGHT);
        }
        d += 15;
    }
    dots::rect(out, Rect::new(0, TAPE_Y + 74, W, 2), dots::RULE);
    // The fixed mark under the tape: where the car points.
    dots::rect(out, Rect::new(W / 2 - 3, TAPE_Y + 76, 6, 8), dots::WORDS);
}

fn compass(m: &Model, cx: &Ctx) -> Vec<Widget> {
    let mut out = Vec::new();
    let mut b = Band::new(cx.clock, cx.cams, BandGround::Ruled).crumb("COMPASS");
    if let Some((s, u)) = &cx.speed {
        b = b.right(Right::Big(format!("{s} {u}"), dots::WORDS));
    }
    dots::band(&mut out, &b);
    match m.heading_deg {
        Some(h) => {
            let c = if m.live { dots::WORDS } else { dots::QUIET };
            tape(&mut out, h, c);
            let s = format!("{}°", degrees(h));
            let w = dots::width_f(Font::Head164, &s);
            dots::run(&mut out, Font::Head164, (W as f32 - w) / 2.0, 160.0, &s, c);
            let word = words(h);
            let w = dots::width_f(Font::Lead46, word);
            dots::run(&mut out, Font::Lead46, (W as f32 - w) / 2.0, 322.0, word, c);
            if !m.live {
                let note = if m.fix {
                    "LAST HEADING · DRIVE TO UPDATE"
                } else {
                    "LAST HEADING · NO GPS"
                };
                let w = dots::width_f(Font::Caps20, note);
                dots::run(
                    &mut out,
                    Font::Caps20,
                    (W as f32 - w) / 2.0,
                    366.0,
                    note,
                    dots::QUIET,
                );
            }
        }
        None => {
            let (head, line) = if m.fix {
                (
                    "DRIVE",
                    "The heading comes from GPS and shows once the car moves.",
                )
            } else {
                ("NO GPS", "Waiting for a GPS fix.")
            };
            let w = dots::width_f(Font::Head84, head);
            dots::run(
                &mut out,
                Font::Head84,
                (W as f32 - w) / 2.0,
                150.0,
                head,
                dots::QUIET,
            );
            let w = dots::width_f(Font::Line24, line);
            dots::run(
                &mut out,
                Font::Line24,
                (W as f32 - w) / 2.0,
                262.0,
                line,
                dots::QUIET,
            );
        }
    }
    let keys: Keys = [
        None,
        None,
        None,
        dots::key_tone("BACK", Some("live view"), dots::Tone::Back),
    ];
    dots::keys(&mut out, &keys, KeysGround::Black);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_degrees() {
        assert_eq!(words(0.0), "NORTH");
        assert_eq!(words(22.4), "NORTH");
        assert_eq!(words(22.6), "NORTH EAST");
        assert_eq!(words(359.0), "NORTH");
        assert_eq!(words(180.0), "SOUTH");
        assert_eq!(words(-90.0), "WEST");
        assert_eq!(degrees(359.6), 0);
        assert_eq!(degrees(47.4), 47);
    }

    #[test]
    fn heading_is_held_when_slow() {
        let mut m = Model::default();
        assert!(m.on_gps(true, Some(0.2), Some(123.0)));
        assert_eq!(m.heading_deg, None, "a course at walking pace is noise");
        assert!(m.on_gps(true, Some(12.0), Some(47.0)));
        assert_eq!((m.heading_deg, m.live), (Some(47.0), true));
        assert!(m.on_gps(true, Some(0.0), Some(300.0)));
        assert_eq!((m.heading_deg, m.live), (Some(47.0), false));
        assert!(!m.on_gps(true, Some(0.0), Some(10.0)), "nothing changed");
        m.forget();
        assert_eq!(m, Model::default());
    }

    #[test]
    fn tape_stays_on_the_screen() {
        for h in [0.0, 7.5, 90.0, 181.3, 359.9] {
            let mut out = Vec::new();
            tape(&mut out, h, dots::WORDS);
            for w in &out {
                assert!(w.rect.x >= 0 && w.rect.right() <= W, "{h}: {:?}", w.rect);
            }
        }
    }
}
