//! Navigation screens (docs/NAVIGATION.md): compass, map and guidance.
//!
//! As `perf`: its own module with a model, pure view functions and a key table; `shell.rs`
//! only routes keys and feeds to it. The compass needs no map: the heading is the GPS course
//! over ground (the camera has no magnetometer), so it is only known while the car moves;
//! stopped, the last course stays on the screen in a quieter colour. The map is a picture
//! drawn by [`crate::mapview`] in its own thread; this module decides when a new one is worth
//! drawing and lays the names, the scale and the keys over it.

use crate::assets::Font;
use crate::dots::{self, Band, BandGround, Cams, Keys, KeysGround, Right};
use crate::gfx::{H, Rect, Rgba, W};
use crate::i18n::{self, places, tr, trf, tx};
use crate::mapview::{self, Engine, MAP_H, MAP_W, Outcome, Request};
use crate::model::Key;
use crate::widget::{Compositor, Kind, Picture, Widget};
use dtt_nav::geo::{self, Pt};
use dtt_nav::render::{self, Placed, Theme, View as MapView};
use std::rc::Rc;

/// Below this speed the GPS course is noise: the heading is held.
pub const COURSE_MIN_MPS: f64 = 1.5;

/// Which navigation screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// The map around the car.
    Map,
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
    /// One step closer (`true`) or wider.
    Zoom(bool),
    /// Zoom by speed again.
    AutoZoom,
    /// Heading up ↔ north up.
    ToggleNorth,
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
    /// The position, with a fix.
    pub pos: Option<Pt>,
    /// Ground speed.
    pub speed_mps: Option<f64>,
}

impl Model {
    /// A GPS report: `fix`, speed and course as the `gps` section gives them. Returns whether
    /// anything the screens show changed.
    pub fn on_gps(
        &mut self,
        fix: bool,
        pos: Option<Pt>,
        speed_mps: Option<f64>,
        course_deg: Option<f64>,
    ) -> bool {
        let before = *self;
        self.fix = fix;
        self.pos = pos.filter(|_| fix);
        self.speed_mps = speed_mps.filter(|_| fix);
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

/// The heading in words, eight points: the English text, for [`tr`].
pub fn words(heading: f64) -> &'static str {
    const W8: [&str; 8] = [
        tx("NORTH"),
        tx("NORTH EAST"),
        tx("EAST"),
        tx("SOUTH EAST"),
        tx("SOUTH"),
        tx("SOUTH WEST"),
        tx("WEST"),
        tx("NORTH WEST"),
    ];
    W8[(((heading.rem_euclid(360.0) + 22.5) / 45.0) as usize) % 8]
}

/// What a key does on a navigation screen.
pub fn on_key(view: View, key: Key, long: bool) -> Vec<Effect> {
    match (view, key, long) {
        (_, Key::K4, _) => vec![Effect::Close],
        (View::Map, Key::K1, _) => vec![Effect::Show(View::Compass)],
        (View::Compass, Key::K1, _) => vec![Effect::Show(View::Map)],
        (View::Map, Key::K2, false) => vec![Effect::Zoom(false)],
        (View::Map, Key::K3, false) => vec![Effect::Zoom(true)],
        (View::Map, Key::K2, true) => vec![Effect::ToggleNorth],
        (View::Map, Key::K3, true) => vec![Effect::AutoZoom],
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
    /// Night colours.
    pub night: bool,
    /// Show the key labels (stopped, or *Buttons while driving* shown).
    pub keys: bool,
    /// Distances in miles and feet.
    pub miles: bool,
}

/// The widgets of a navigation screen and its background.
pub fn widgets(view: View, m: &Model, map: &MapUi, cx: &Ctx) -> (Vec<Widget>, Rgba) {
    match view {
        View::Compass => (compass(m, cx), dots::GROUND),
        View::Map => (map_view(m, map, cx), dots::GROUND),
    }
}

// ---------------------------------------------------------------- the map

/// The least time between two map pictures, milliseconds: once a second, twice when fast.
fn frame_gap_ms(speed_mps: f64) -> u64 {
    if speed_mps * 3.6 > 60.0 { 500 } else { 1000 }
}

/// The map shown and what it took to get it.
struct Shown {
    view: MapView,
    theme: Theme,
    labels: Vec<Placed>,
    outcome: Outcome,
    credit: String,
    stamp: u64,
}

/// The map screen's state: the picture on the screen, the one being drawn, zoom and direction.
#[derive(Default)]
pub struct MapUi {
    engine: Option<Engine>,
    shown: Option<Shown>,
    picture: Option<Rc<Picture>>,
    spare: Option<Vec<u8>>,
    asked: Option<(MapView, Theme, u64)>,
    seq: u64,
    /// The zoom chosen by key (an index into [`render::ZOOMS`]); `None` follows the speed.
    pub zoom: Option<usize>,
    auto_mpp: Option<f64>,
    /// North up rather than heading up.
    pub north_up: bool,
    /// Frames shown since the start (measurements).
    pub frames: u64,
    /// Guidance, while a route is driven.
    pub guide: Option<Guide>,
    asked_route: u64,
}

/// What the guidance feed says (the `nav` status section, docs/NAVIGATION.md).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guide {
    /// `on`, `off` (looking for a way back) or `arrived`.
    pub state: String,
    /// The next manoeuvre (`dtt_nav::session::turn_name`).
    pub turn: String,
    /// The roundabout exit, when the manoeuvre is one.
    pub exit: u8,
    /// Distance to the manoeuvre.
    pub dist_m: f64,
    /// The road it leads into.
    pub road: String,
    /// Distance left.
    pub left_m: f64,
    /// Time left.
    pub left_s: u32,
    /// The route's number; a new route has a new one.
    pub route: u64,
}

/// A distance as the driver reads it: "250 M", "1.2 KM", "0.3 MI".
pub fn distance_text(m: f64, miles: bool) -> String {
    if miles {
        let mi = m / 1609.344;
        if mi < 0.1 {
            // Feet, in round fifties.
            let ft = ((m * 3.28084 / 50.0).round() as i64 * 50).max(50);
            trf("{0} FT", &[&ft])
        } else {
            trf("{0} MI", &[&i18n::dec(mi, usize::from(mi < 10.0))])
        }
    } else if m < 1000.0 {
        let step = if m < 100.0 { 10.0 } else { 50.0 };
        trf("{0} M", &[&(((m / step).round() * step).max(step) as i64)])
    } else {
        let km = m / 1000.0;
        trf("{0} KM", &[&i18n::dec(km, usize::from(km < 10.0))])
    }
}

/// The words for a manoeuvre.
pub fn turn_words(turn: &str, exit: u8) -> String {
    match turn {
        "left" => tr("TURN LEFT").into(),
        "right" => tr("TURN RIGHT").into(),
        "slight_left" => tr("BEAR LEFT").into(),
        "slight_right" => tr("BEAR RIGHT").into(),
        "sharp_left" => tr("SHARP LEFT").into(),
        "sharp_right" => tr("SHARP RIGHT").into(),
        "keep_left" => tr("KEEP LEFT").into(),
        "keep_right" => tr("KEEP RIGHT").into(),
        "uturn" => tr("TURN ROUND").into(),
        "roundabout" if (1..=99).contains(&exit) => trf("ROUNDABOUT · EXIT {0}", &[&exit]),
        "roundabout" => tr("ROUNDABOUT").into(),
        "arrive" => tr("DESTINATION").into(),
        _ => tr("FOLLOW THE ROAD").into(),
    }
}

/// The guidance panel over the map's top left corner, and what is left bottom centre.
fn guide_panel(out: &mut Vec<Widget>, g: &Guide, miles: bool, bottom: i32) {
    let top = dots::BAND_H + 10;
    let (fonts, head, line) = match g.state.as_str() {
        "on" => (
            places::NAV_DIST.fonts,
            distance_text(g.dist_m, miles),
            turn_words(&g.turn, g.exit),
        ),
        "off" => (
            places::NAV_STATE.fonts,
            tr("OFF ROUTE").to_string(),
            tr("LOOKING FOR A WAY BACK").to_string(),
        ),
        "arrived" => (
            places::NAV_STATE.fonts,
            tr("ARRIVED").to_string(),
            String::new(),
        ),
        // The follower gave up: the card or the pack is gone, or a part of it is damaged.
        "lost" => (
            places::NAV_STATE.fonts,
            tr("MAP NOT READABLE").to_string(),
            String::new(),
        ),
        _ => return,
    };
    let room = places::NAV_TURN.room;
    let (hf, head) = dots::fitted(fonts, &head, room);
    let (lf, line) = dots::fitted(places::NAV_TURN.fonts, &line, room);
    // The road's name is the map's: shown when the font can write it, shortened to the panel.
    let road = if g.state == "on" && mapview::label_size(&g.road, 0).is_some() {
        dots::fit(mapview::LABEL_FONT, &g.road, room)
    } else {
        String::new()
    };
    let w = (dots::width(hf, &head))
        .max(dots::width(lf, &line))
        .max(dots::width(mapview::LABEL_FONT, &road))
        + 32;
    let h = 62 + if line.is_empty() { 0 } else { 30 } + if road.is_empty() { 0 } else { 30 };
    out.push(Widget::new(
        Rect::new(10, top, w, h),
        Kind::Fill {
            color: dots::SEE,
            radius: 10,
        },
    ));
    dots::run_at(
        out,
        hf,
        26.0,
        dots::baseline(fonts[0], (top + 8) as f32),
        &head,
        dots::WORDS,
    );
    // Under the descenders of the largest script (Persian).
    let mut y = top + 64;
    if !line.is_empty() {
        dots::run(out, lf, 26.0, y as f32, &line, dots::HAZARD);
        y += 30;
    }
    if !road.is_empty() {
        dots::run(
            out,
            mapview::LABEL_FONT,
            26.0,
            (y - 2) as f32,
            &road,
            dots::WORDS,
        );
    }
    if g.state != "arrived" {
        let mins = g.left_s.div_ceil(60).min(99 * 60);
        let dist = distance_text(g.left_m, miles);
        let left = if mins >= 60 {
            trf(
                "{0} · {1} H {2} MIN",
                &[&dist, &(mins / 60), &format!("{:02}", mins % 60)],
            )
        } else {
            trf("{0} · {1} MIN", &[&dist, &mins])
        };
        let (f, left) = dots::fitted(places::NAV_LEFT.fonts, &left, places::NAV_LEFT.room);
        let lw = dots::width(f, &left) + 24;
        out.push(Widget::new(
            Rect::new((W - lw) / 2, bottom - 40, lw, 32),
            Kind::Fill {
                color: dots::SEE,
                radius: 8,
            },
        ));
        dots::run(
            out,
            f,
            ((W - lw) / 2 + 12) as f32,
            (bottom - 34) as f32,
            &left,
            dots::WORDS,
        );
    }
}

impl MapUi {
    /// Gives the screen its map drawer; without one the map view says there is no map.
    pub fn set_engine(&mut self, e: Engine) {
        self.engine = Some(e);
    }

    /// A map picture is held (it is freed when the map leaves the screen).
    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    /// Whether a frame is being drawn (the loop then looks again soon).
    pub fn pending(&self) -> bool {
        self.engine.as_ref().is_some_and(Engine::pending)
    }

    /// The scale in force, metres per pixel.
    pub fn mpp(&self) -> f64 {
        match self.zoom {
            Some(i) => render::ZOOMS[i.min(render::ZOOMS.len() - 1)],
            None => self.auto_mpp.unwrap_or(render::ZOOMS[1]),
        }
    }

    /// A zoom key: one step from the scale in force.
    pub fn step_zoom(&mut self, closer: bool) {
        let cur = self.mpp();
        let i = render::ZOOMS
            .iter()
            .position(|z| *z >= cur - 1e-9)
            .unwrap_or(render::ZOOMS.len() - 1);
        self.zoom = Some(if closer {
            i.saturating_sub(1)
        } else {
            (i + 1).min(render::ZOOMS.len() - 1)
        });
    }

    /// The map left the screen: free the pictures and the pack.
    pub fn close(&mut self, comp: &mut Compositor) {
        comp.set_map(None);
        self.picture = None;
        self.spare = None;
        self.shown = None;
        self.asked = None;
        if let Some(e) = &mut self.engine {
            e.release();
        }
    }

    fn wanted(&mut self, m: &Model, night: bool) -> Option<(MapView, Theme)> {
        let pos = m.pos?;
        let speed = m.speed_mps.unwrap_or(0.0);
        self.auto_mpp = Some(render::auto_zoom(speed, self.auto_mpp));
        let up = if self.north_up {
            0.0
        } else {
            m.heading_deg.unwrap_or(0.0)
        };
        // Heading up, the car sits low so more of the road ahead shows.
        let anchor = if self.north_up {
            [MAP_W as f32 / 2.0, MAP_H as f32 / 2.0]
        } else {
            [MAP_W as f32 / 2.0, MAP_H as f32 * 0.62]
        };
        let view = MapView {
            center: pos,
            m_per_px: self.mpp(),
            up_deg: up,
            w: MAP_W,
            h: MAP_H,
            anchor,
        };
        Some((view, if night { Theme::Night } else { Theme::Day }))
    }

    /// Takes a finished picture and asks for the next when the car has moved enough to show.
    /// Returns whether the screen changed.
    pub fn tick(&mut self, m: &Model, night: bool, now_ms: u64, comp: &mut Compositor) -> bool {
        let Some(engine) = self.engine.as_mut() else {
            return false;
        };
        let mut changed = false;
        if let Some(f) = engine.poll() {
            self.frames += 1;
            let theme = self.asked.map_or(Theme::Day, |a| a.1);
            self.shown = Some(Shown {
                view: f.view,
                theme,
                // Placed here, not by the drawer: the letters of the language in use are
                // this thread's.
                labels: render::place_labels(
                    &f.labels,
                    f.view.w,
                    f.view.h,
                    10,
                    mapview::label_size,
                ),
                outcome: f.outcome,
                credit: f.credit,
                stamp: f.seq,
            });
            let new = Rc::new(Picture {
                w: f.view.w,
                h: f.view.h,
                px: f.px,
            });
            comp.set_map(Some(new.clone()));
            // The picture before this one becomes the buffer for the next.
            if let Some(old) = self.picture.replace(new)
                && let Ok(p) = Rc::try_unwrap(old)
            {
                self.spare = Some(p.px);
            }
            changed = true;
        }
        let Some((view, theme)) = self.wanted(m, night) else {
            return changed;
        };
        let route_seq = self.guide.as_ref().map_or(0, |g| g.route);
        let engine = self.engine.as_mut().unwrap();
        if engine.pending() {
            return changed;
        }
        let due = match self.asked {
            None => true,
            Some((last, last_theme, at)) => {
                let moved_px = geo::dist_m(last.center, view.center) / view.m_per_px;
                let turned = geo::angle_diff(last.up_deg, view.up_deg).abs();
                let look = last.m_per_px != view.m_per_px
                    || last_theme != theme
                    || self.asked_route != route_seq
                    || last.anchor != view.anchor;
                look || ((moved_px >= 1.5 || turned >= 1.5)
                    && now_ms.saturating_sub(at) >= frame_gap_ms(m.speed_mps.unwrap_or(0.0)))
            }
        };
        if due {
            self.seq += 1;
            let req = Request {
                seq: self.seq,
                view,
                theme,
                route_seq,
                car: Some((view.center, m.heading_deg.unwrap_or(0.0))),
                buf: self.spare.take().unwrap_or_default(),
            };
            match engine.request(req) {
                Ok(()) => {
                    self.asked = Some((view, theme, now_ms));
                    self.asked_route = route_seq;
                }
                Err(buf) => self.spare = Some(buf),
            }
        }
        changed
    }
}

/// A round length for the scale bar at most `max_px` wide: (pixels, label).
fn scale_bar(mpp: f64, max_px: f64, miles: bool) -> (i32, String) {
    let (unit_m, small_m) = if miles {
        (1609.344, 0.3048)
    } else {
        (1000.0, 1.0)
    };
    let max_m = mpp * max_px;
    // (metres, the number, in the small unit)
    let mut best = (0.0f64, 0i64, true);
    for exp in 0..7 {
        for lead in [1.0, 2.0, 5.0] {
            let n: f64 = lead * 10f64.powi(exp);
            // Small units up to 500, then the big one.
            for (m, small) in [(n * small_m, true), (n * unit_m, false)] {
                if (!small || n <= 500.0) && m <= max_m && m > best.0 {
                    best = (m, n as i64, small);
                }
            }
        }
    }
    let label = match (miles, best.2) {
        (false, true) => trf("{0} M", &[&best.1]),
        (false, false) => trf("{0} KM", &[&best.1]),
        (true, true) => trf("{0} FT", &[&best.1]),
        (true, false) => trf("{0} MI", &[&best.1]),
    };
    ((best.0 / mpp).round() as i32, label)
}

/// Text on the map: a one-pixel halo all round, then the text.
fn haloed(out: &mut Vec<Widget>, font: Font, x: i32, top: i32, s: &str, ink: Rgba, halo: Rgba) {
    for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
        dots::run(out, font, (x + dx) as f32, (top + dy) as f32, s, halo);
    }
    dots::run(out, font, x as f32, top as f32, s, ink);
}

/// A word in the middle of the screen and a line under it (both already in the language).
fn map_message(out: &mut Vec<Widget>, head: &str, line: &str) {
    let room = places::NAV_WORD.room;
    let (f, head) = dots::fitted(places::NAV_WORD.fonts, head, room);
    let w = dots::width_f(f, &head);
    dots::run_at(
        out,
        f,
        (W as f32 - w) / 2.0,
        dots::baseline(places::NAV_WORD.fonts[0], 150.0),
        &head,
        dots::QUIET,
    );
    let (f, line) = dots::fitted(places::NAV_LINE.fonts, line, room);
    let w = dots::width_f(f, &line);
    dots::run(out, f, (W as f32 - w) / 2.0, 262.0, &line, dots::QUIET);
}

fn map_view(m: &Model, map: &MapUi, cx: &Ctx) -> Vec<Widget> {
    let mut out = Vec::new();
    let mut b = Band::new(cx.clock, cx.cams, BandGround::Ruled).crumb(if map.north_up {
        tr("MAP · NORTH UP")
    } else {
        tr("MAP")
    });
    if let Some((s, u)) = &cx.speed {
        b = b.right(Right::Big(format!("{s} {u}"), dots::WORDS));
    }
    dots::band(&mut out, &b);
    let top = dots::BAND_H;
    let bottom = if cx.keys { dots::KEYS_Y } else { H };
    match &map.shown {
        Some(s) if s.outcome == Outcome::Drawn => {
            out.push(Widget::new(
                Rect::new(0, top, MAP_W, MAP_H),
                Kind::Map { stamp: s.stamp },
            ));
            let night = s.theme == Theme::Night;
            let (ink, halo) = if night {
                (Rgba::hex(0xcccccc), Rgba::hex(0x000000))
            } else {
                (Rgba::hex(0x222222), Rgba::hex(0xffffff))
            };
            for l in &s.labels {
                if top + l.y + l.h > bottom - 34 {
                    continue;
                }
                haloed(
                    &mut out,
                    mapview::LABEL_FONT,
                    l.x + 2,
                    top + l.y,
                    &l.text,
                    ink,
                    halo,
                );
            }
            // Scale, bottom left; the credit (ODbL), bottom right.
            let (px, label) = scale_bar(s.view.m_per_px, 160.0, cx.miles);
            let y = bottom - 14;
            dots::rect(&mut out, Rect::new(15, y - 1, px + 2, 6), halo);
            dots::rect(&mut out, Rect::new(16, y, px, 4), ink);
            haloed(&mut out, Font::Caps20, 16, y - 26, &label, ink, halo);
            let cw = dots::width(mapview::LABEL_FONT, &s.credit);
            haloed(
                &mut out,
                mapview::LABEL_FONT,
                W - cw - 12,
                bottom - 32,
                &s.credit,
                ink,
                halo,
            );
        }
        Some(s) if s.outcome == Outcome::NoMap => map_message(
            &mut out,
            tr("NO MAP HERE"),
            tr("Send a map of this region from the app."),
        ),
        Some(_) => map_message(
            &mut out,
            tr("MAP NOT READABLE"),
            tr("Send the map again from the app."),
        ),
        None if map.engine.is_none() => map_message(
            &mut out,
            tr("NO MAP"),
            tr("Maps are not set up on this camera."),
        ),
        None if !m.fix || m.pos.is_none() => {
            map_message(&mut out, tr("NO GPS@map"), tr("Waiting for a GPS fix."))
        }
        None => map_message(&mut out, tr("MAP@loading"), tr("Loading.")),
    }
    if let Some(g) = &map.guide {
        guide_panel(&mut out, g, cx.miles, bottom);
    }
    if cx.keys {
        dots::rect(
            &mut out,
            Rect::new(0, dots::KEYS_Y, W, H - dots::KEYS_Y),
            dots::GROUND,
        );
        let zoom = if map.zoom.is_some() {
            tr("hold: auto")
        } else {
            tr("closer")
        };
        let turn = if map.north_up {
            tr("hold: car up")
        } else {
            tr("hold: north up")
        };
        let keys: Keys = [
            dots::key(tr("VIEW"), Some(tr("compass"))),
            dots::key(tr("OUT"), Some(turn)),
            dots::key(tr("IN"), Some(zoom)),
            dots::key_tone(tr("BACK"), Some(tr("live view")), dots::Tone::Back),
        ];
        dots::keys(&mut out, &keys, KeysGround::Black);
    }
    out
}

/// Tape geometry: pixels per degree, top, and the heights of its parts.
const TAPE_PX_PER_DEG: f64 = 6.0;
const TAPE_Y: i32 = dots::BAND_H + 14;

fn tape_label(deg: i32) -> Option<&'static str> {
    Some(match deg {
        0 => tr("N@compass"),
        45 => tr("NE@compass"),
        90 => tr("E@compass"),
        135 => tr("SE@compass"),
        180 => tr("S@compass"),
        225 => tr("SW@compass"),
        270 => tr("W@compass"),
        315 => tr("NW@compass"),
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
            let (f, l) = dots::fitted(places::NAV_POINT.fonts, l, places::NAV_POINT.room);
            let w = dots::width(f, &l);
            if x - w / 2 >= 0 && x + w / 2 < W {
                let base = dots::baseline(places::NAV_POINT.fonts[0], TAPE_Y as f32);
                dots::run_at(out, f, (x - w / 2) as f32, base, &l, c);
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
    let mut b = Band::new(cx.clock, cx.cams, BandGround::Ruled).crumb(tr("COMPASS"));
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
            let (f, word) = dots::fitted(
                places::NAV_HEADING.fonts,
                tr(words(h)),
                places::NAV_HEADING.room,
            );
            let w = dots::width_f(f, &word);
            dots::run(&mut out, f, (W as f32 - w) / 2.0, 322.0, &word, c);
            if !m.live {
                let note = if m.fix {
                    tr("LAST HEADING · DRIVE TO UPDATE")
                } else {
                    tr("LAST HEADING · NO GPS")
                };
                let (f, note) = dots::fitted(places::NAV_NOTE.fonts, note, places::NAV_NOTE.room);
                let w = dots::width_f(f, &note);
                dots::run(&mut out, f, (W as f32 - w) / 2.0, 366.0, &note, dots::QUIET);
            }
        }
        None if m.fix => map_message(
            &mut out,
            tr("DRIVE"),
            tr("The heading comes from GPS and shows once the car moves."),
        ),
        None => map_message(&mut out, tr("NO GPS@map"), tr("Waiting for a GPS fix.")),
    }
    let keys: Keys = [
        dots::key(tr("VIEW"), Some(tr("map"))),
        None,
        None,
        dots::key_tone(tr("BACK"), Some(tr("live view")), dots::Tone::Back),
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
        assert!(m.on_gps(true, None, Some(0.2), Some(123.0)));
        assert_eq!(m.heading_deg, None, "a course at walking pace is noise");
        assert!(m.on_gps(true, None, Some(12.0), Some(47.0)));
        assert_eq!((m.heading_deg, m.live), (Some(47.0), true));
        assert!(m.on_gps(true, None, Some(0.0), Some(300.0)));
        assert_eq!((m.heading_deg, m.live), (Some(47.0), false));
        assert!(
            !m.on_gps(true, None, Some(0.0), Some(10.0)),
            "nothing changed"
        );
        m.forget();
        assert_eq!(m, Model::default());
    }

    #[test]
    fn scale_bars_are_round() {
        assert_eq!(scale_bar(2.0, 160.0, false), (100, "200 M".into()));
        assert_eq!(scale_bar(8.0, 160.0, false), (125, "1 KM".into()));
        assert_eq!(scale_bar(1.2, 160.0, false), (83, "100 M".into()));
        assert_eq!(scale_bar(64.0, 160.0, false), (156, "10 KM".into()));
        let (px, label) = scale_bar(2.0, 160.0, true);
        assert_eq!(label, "500 FT");
        assert!((px - 76).abs() <= 1);
        assert_eq!(scale_bar(16.0, 160.0, true).1, "1 MI");
    }

    #[test]
    fn zoom_keys_step_from_the_scale_in_force() {
        let mut m = MapUi::default();
        assert_eq!(m.mpp(), 2.0);
        m.step_zoom(false);
        assert_eq!(m.mpp(), 4.0);
        m.step_zoom(true);
        m.step_zoom(true);
        m.step_zoom(true);
        assert_eq!(m.mpp(), 1.2, "stops at the closest");
        for _ in 0..20 {
            m.step_zoom(false);
        }
        assert_eq!(m.mpp(), 512.0);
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
