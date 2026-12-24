//! The navigation screens in the shell (docs/NAVIGATION.md).

use super::*;
use crate::gfx::PixelFormat;
use crate::sim::{Sim, Step};
use crate::widget::Kind;
use serde_json::json;

fn texts(s: &Sim) -> Vec<String> {
    s.shell
        .build()
        .0
        .iter()
        .filter_map(|w| match &w.kind {
            Kind::Run { text, .. } | Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn has(s: &Sim, needle: &str) -> bool {
    texts(s).iter().any(|t| t.contains(needle))
}

fn gps(s: &mut Sim, speed: f64, heading: f64) {
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell.on_status(
        &json!({
            "recording": {"state": "recording", "mode": "normal", "audio": true, "since": "2026-12-18T08:30:00Z"},
            "cameras": {"front": {"state": "ok", "resolution": "2160p"}, "rear": {"state": "ok", "resolution": "1080p"}},
            "sd": {"state": "ok", "total_bytes": 128_000_000_000u64, "free_bytes": 48_640_000_000u64},
            "gps": {"fix": "3d", "lat": 47.141, "lon": 9.5209, "speed_mps": speed, "heading_deg": heading},
        }),
        now,
    );
    s.advance(s.t + 1000);
}

fn key(s: &mut Sim, k: Key, hold_ms: u64) {
    let t = s.t;
    s.run(&[(t, Step::Key(k, hold_ms))], |_, _| {});
    s.advance(s.t + 200);
}

/// Hold MENU on the stopped screen: the compass. It shows the course only once the car moves,
/// stays up while driving (every other menu closes then), holds the heading at a stop, and
/// BACK returns to the driving screen. The video layer is off under it; recording is not touched.
#[test]
fn compass_opens_by_hold_stays_while_moving_and_holds_the_heading() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    gps(&mut s, 0.0, 0.0);
    key(&mut s, Key::K1, 100); // the start check
    assert!(has(&s, "hold: map"), "{:?}", texts(&s));
    key(&mut s, Key::K4, 900);
    assert_eq!(*s.shell.screen(), Screen::Nav(crate::navui::View::Map));
    key(&mut s, Key::K1, 100);
    assert_eq!(*s.shell.screen(), Screen::Nav(crate::navui::View::Compass));
    assert!(has(&s, "DRIVE"), "no heading at rest: {:?}", texts(&s));
    assert_eq!(s.shell.video(), Some(VideoLayout::Off));

    gps(&mut s, 13.1, 47.3);
    gps(&mut s, 13.1, 47.3);
    assert_eq!(*s.shell.screen(), Screen::Nav(crate::navui::View::Compass));
    assert!(has(&s, "47°") && has(&s, "NORTH EAST"), "{:?}", texts(&s));
    assert!(has(&s, "47 KM/H"), "{:?}", texts(&s));

    gps(&mut s, 0.0, 200.0);
    assert!(has(&s, "47°") && has(&s, "LAST HEADING"), "{:?}", texts(&s));

    key(&mut s, Key::K4, 100);
    assert_eq!(*s.shell.screen(), Screen::Home);
    let cmds = s.fakes.borrow().commands.clone();
    assert!(
        !cmds
            .iter()
            .any(|c| c.starts_with("mark") || c.starts_with("photo")),
        "navigation keys never reach the recorder: {cmds:?}"
    );
}

fn at(s: &mut Sim, p: dtt_nav::geo::Pt, speed: f64, heading: f64) {
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell.on_status(
        &json!({
            "recording": {"state": "recording", "mode": "normal", "audio": true, "since": "2026-12-18T08:30:00Z"},
            "cameras": {"front": {"state": "ok", "resolution": "2160p"}, "rear": {"state": "ok", "resolution": "1080p"}},
            "sd": {"state": "ok", "total_bytes": 128_000_000_000u64, "free_bytes": 48_640_000_000u64},
            "gps": {"fix": "3d", "lat": p.lat(), "lon": p.lon(), "speed_mps": speed, "heading_deg": heading},
        }),
        now,
    );
    s.advance(s.t + 1000);
}

fn town_sim() -> Sim {
    use crate::mapview::{Engine, RouteAt, town_navd};
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.shell.set_map_engine(Engine::inline(
        town_navd(&dtt_nav::fixture::town_pack()),
        RouteAt::None,
    ));
    s
}

fn picture(s: &Sim) -> Option<u64> {
    s.shell.build().0.iter().find_map(|w| match w.kind {
        Kind::Map { stamp } => Some(stamp),
        _ => None,
    })
}

/// The map: a picture under the band with the town's names, the scale and the credit; keys
/// while stopped; the whole panel while driving, redrawn as the car moves, at most once a
/// second; freed when the screen is left.
#[test]
fn the_map_shows_follows_the_car_and_is_freed() {
    use dtt_nav::fixture::junction;
    let mut s = town_sim();
    at(&mut s, junction(2, 2), 0.0, 0.0);
    key(&mut s, Key::K1, 100);
    key(&mut s, Key::K4, 900);
    s.advance(s.t + 100);
    assert_eq!(*s.shell.screen(), Screen::Nav(crate::navui::View::Map));
    let first = picture(&s).expect("a map picture");
    assert!(has(&s, "Testby") && has(&s, "B Street"), "{:?}", texts(&s));
    assert!(
        has(&s, "© OpenStreetMap contributors"),
        "the credit: {:?}",
        texts(&s)
    );
    assert!(
        has(&s, "100 M"),
        "the scale at 1.2 m a pixel: {:?}",
        texts(&s)
    );
    assert!(has(&s, "OUT") && has(&s, "VIEW"), "keys while stopped");
    assert_eq!(s.shell.video(), Some(VideoLayout::Off), "the map is opaque");
    // The panel really carries the map: road white and park green in the frame buffer.
    let panel = s.panel.borrow();
    let px = |x: usize, y: usize| {
        let i = (y * 896 + x) * 2;
        u16::from_le_bytes([panel.fb[i], panel.fb[i + 1]])
    };
    let colours: std::collections::HashSet<u16> =
        (0..896 * 440).map(|i| px(i % 896, 72 + i / 896)).collect();
    assert!(colours.contains(&0xffff), "white roads");
    assert!(colours.contains(&0xfeed), "the day ground #eeeedd");
    drop(panel);

    // Standing still: no new picture, however many fixes come.
    let frames = s.shell.map.frames;
    for _ in 0..5 {
        at(&mut s, junction(2, 2), 0.0, 0.0);
    }
    assert_eq!(s.shell.map.frames, frames);
    assert_eq!(picture(&s), Some(first));

    // Driving east along B Street: the screen stays, the keys go, pictures follow.
    for i in 1..=6 {
        let p = dtt_nav::fixture::at(400.0 + f64::from(i) * 12.0, 400.0);
        at(&mut s, p, 12.0, 90.0);
    }
    assert_eq!(*s.shell.screen(), Screen::Nav(crate::navui::View::Map));
    assert!(!has(&s, "OUT"), "no key labels while moving");
    let n = s.shell.map.frames - frames;
    assert!((4..=7).contains(&n), "about one picture a second: {n}");
    assert_ne!(picture(&s), Some(first));
    assert!(s.shell.map.has_picture());

    // Zoom out twice, north up, auto again.
    assert_eq!(s.shell.map.mpp(), 2.0, "43 km/h: the town scale");
    key(&mut s, Key::K2, 100);
    key(&mut s, Key::K2, 100);
    assert_eq!(s.shell.map.mpp(), 8.0);
    key(&mut s, Key::K2, 900);
    assert!(s.shell.map.north_up && has(&s, "NORTH UP"));
    key(&mut s, Key::K3, 900);
    assert_eq!(s.shell.map.zoom, None);

    // The compass and back; then out: the picture and the pack are let go.
    key(&mut s, Key::K1, 100);
    assert!(!s.shell.map.has_picture(), "freed under the compass");
    key(&mut s, Key::K1, 100);
    s.advance(s.t + 100);
    assert!(picture(&s).is_some());
    key(&mut s, Key::K4, 100);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert!(!s.shell.map.has_picture());
    let cmds = s.fakes.borrow().commands.clone();
    assert!(
        !cmds
            .iter()
            .any(|c| c.starts_with("mark") || c.starts_with("photo")),
        "navigation keys never reach the recorder: {cmds:?}"
    );
}

/// Without the add-on nothing of navigation shows, and removing it closes its screens.
#[test]
fn no_navigation_without_the_add_on() {
    let mut s = town_sim();
    at(&mut s, dtt_nav::fixture::junction(2, 2), 0.0, 0.0);
    key(&mut s, Key::K1, 100);
    s.shell.set_navigation(false);
    s.advance(s.t + 100);
    assert!(has(&s, "MENU") && !has(&s, "hold: map"), "{:?}", texts(&s));
    key(&mut s, Key::K4, 900);
    assert_eq!(*s.shell.screen(), Screen::Home);
    s.shell.set_navigation(true);
    s.advance(s.t + 100);
    assert!(has(&s, "hold: map"));
    key(&mut s, Key::K4, 900);
    s.advance(s.t + 100);
    assert!(picture(&s).is_some());
    s.shell.set_navigation(false);
    s.advance(s.t + 100);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert!(!s.shell.map.has_picture());
}

/// Outside every pack the screen says so, and finds the map again on the way back.
#[test]
fn the_map_says_when_there_is_none_here() {
    let mut s = town_sim();
    at(&mut s, dtt_nav::geo::Pt::from_deg(10.0, 10.0), 0.0, 0.0);
    key(&mut s, Key::K1, 100);
    key(&mut s, Key::K4, 900);
    s.advance(s.t + 100);
    assert!(has(&s, "NO MAP HERE"), "{:?}", texts(&s));
    assert!(picture(&s).is_none());
    at(&mut s, dtt_nav::fixture::junction(1, 1), 0.0, 0.0);
    at(&mut s, dtt_nav::fixture::junction(1, 1), 0.0, 0.0);
    assert!(picture(&s).is_some(), "{:?}", texts(&s));
    // No fix: the last picture stays (the car may be in a tunnel).
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX,
    };
    s.shell.on_status(&json!({"gps": {"fix": "none"}}), now);
    s.advance(s.t + 1000);
    assert!(picture(&s).is_some());
}

/// Guidance: the `nav` section puts the next manoeuvre, the road and what is left over the
/// map, and the route's line into the picture; without the section they are gone.
#[test]
fn guidance_shows_over_the_map() {
    use crate::mapview::{Engine, RouteAt, town_navd, town_route};
    let pack = dtt_nav::fixture::town_pack();
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.shell.set_map_engine(Engine::inline(
        town_navd(&pack),
        RouteAt::Bytes(town_route(pack)),
    ));
    at(&mut s, dtt_nav::fixture::at(60.0, 200.0), 0.0, 90.0);
    key(&mut s, Key::K1, 100);
    key(&mut s, Key::K4, 900);
    s.advance(s.t + 100);
    let blue = |s: &Sim| {
        // The route's colour #3377ff as ARGB4444.
        let panel = s.panel.borrow();
        (0..896 * 440)
            .filter(|i| {
                let k = (72 * 896 + i) * 2;
                u16::from_le_bytes([panel.fb[k], panel.fb[k + 1]]) == 0xf37f
            })
            .count()
    };
    assert_eq!(blue(&s), 0);
    assert!(!has(&s, "TURN LEFT"));
    let now = Now {
        mono_ms: s.t,
        ..Now::default()
    };
    s.shell.on_status(
        &json!({"nav": {"state": "on", "route": 1, "turn": "left", "exit": 0, "dist_m": 138.0,
            "road": "Þjóðvegur\u{1f}Thjodvegur\u{1e}R9", "left_m": 2140.0, "left_s": 245}}),
        now,
    );
    s.advance(s.t + 1000);
    assert!(has(&s, "150 M") && has(&s, "TURN LEFT"), "{:?}", texts(&s));
    assert!(
        has(&s, "Þjóðvegur"),
        "the name in its own letters, which the font has"
    );
    assert!(has(&s, "2.1 KM · 5 MIN"), "{:?}", texts(&s));
    assert!(
        blue(&s) > 300,
        "the route's line is in the picture: {}",
        blue(&s)
    );

    // A roundabout, a name the font cannot write (its Latin form is shown), off the route.
    let feed = |s: &mut Sim, v: serde_json::Value| {
        let now = Now {
            mono_ms: s.t,
            ..Now::default()
        };
        s.shell.on_status(&json!({ "nav": v }), now);
        s.advance(s.t + 200);
    };
    feed(
        &mut s,
        json!({"state": "on", "route": 1, "turn": "roundabout", "exit": 2, "dist_m": 1240.0,
        "road": "Восточная\u{1f}Vostochnaya", "left_m": 61_000.0, "left_s": 3900}),
    );
    assert!(
        has(&s, "1.2 KM") && has(&s, "ROUNDABOUT · EXIT 2") && has(&s, "Vostochnaya"),
        "{:?}",
        texts(&s)
    );
    assert!(has(&s, "61 KM · 1 H 05 MIN"), "{:?}", texts(&s));
    feed(
        &mut s,
        json!({"state": "off", "route": 1, "left_m": 61_000.0, "left_s": 3900}),
    );
    assert!(has(&s, "OFF ROUTE") && !has(&s, "ROUNDABOUT · EXIT 2"));
    feed(&mut s, json!({"state": "arrived", "route": 1}));
    assert!(has(&s, "ARRIVED"));
    // The route is over: the line and the words go.
    feed(&mut s, serde_json::Value::Null);
    s.advance(s.t + 1000);
    assert!(!has(&s, "ARRIVED"));
    assert_eq!(blue(&s), 0);
}

/// The map, compass and guidance screens in every language: every character has a glyph,
/// nothing is shortened, off the screen or over another text. Once without a map of the place
/// (the messages), once on the made-up town with a route.
#[test]
fn every_navigation_screen_in_every_language() {
    use crate::mapview::{Engine, RouteAt, town_navd, town_route};
    let town = |s: &mut Sim| {
        let pack = dtt_nav::fixture::town_pack();
        s.shell.set_map_engine(Engine::inline(
            town_navd(&pack),
            RouteAt::Bytes(town_route(pack)),
        ));
    };
    let bad: Vec<String> = std::thread::scope(|t| {
        let runs: Vec<_> = Lang::ALL
            .into_iter()
            .map(|l| {
                t.spawn(move || {
                    let mut bad = super::language_tests::check_with(
                        l,
                        include_str!("../../sim/nav.script"),
                        town,
                    );
                    bad.extend(super::language_tests::check_with(
                        l,
                        include_str!("../../sim/guide.script"),
                        town,
                    ));
                    bad
                })
            })
            .collect();
        runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
    });
    assert!(bad.is_empty(), "{}\n{} faults", bad.join("\n"), bad.len());
}
