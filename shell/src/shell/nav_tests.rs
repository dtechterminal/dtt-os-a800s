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

/// The menu's way in: Device › More › More › Map.
#[test]
fn compass_opens_from_the_menu() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    gps(&mut s, 0.0, 0.0);
    key(&mut s, Key::K1, 100);
    for k in [Key::K4, Key::K3, Key::K3, Key::K3, Key::K3] {
        key(&mut s, k, 100);
    }
    assert_eq!(*s.shell.screen(), Screen::Nav(crate::navui::View::Compass));
    key(&mut s, Key::K4, 100);
    assert_eq!(*s.shell.screen(), Screen::Home, "the menus under it closed");
}
