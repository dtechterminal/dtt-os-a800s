use super::*;
use crate::dots::{self, Cam};
use crate::gfx::PixelFormat;
use crate::gfx::Rgba;
use crate::model::DrivingKeys;
use crate::sim::{Sim, Step};
use crate::widget::Kind;

const T: Now = Now {
    mono_ms: 1000,
    unix_s: 1_797_643_900,
};

/// Every line of text on the screen.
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

/// The colour of the event banner's field, if one shows.
fn banner(s: &Sim) -> Option<Rgba> {
    let r = Rect::new(0, dots::BANNER_Y, W, dots::BANNER_H);
    s.shell.build().0.iter().find_map(|w| match w.kind {
        Kind::Fill { color, .. } if w.rect == r => Some(color),
        _ => None,
    })
}

fn sent(s: &Sim, cmd: &str) -> bool {
    s.fakes.borrow().commands.iter().any(|c| c == cmd)
}

fn press(s: &mut Sim, k: Key) {
    let t = s.t;
    s.run(&[(t, Step::Key(k, 100))], |_, _| {});
}

fn status(s: &mut Sim, v: Value) {
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell.on_status(&v, now);
}

fn recording(s: &mut Sim, rear: &str, speed: f64) {
    status(
        s,
        json!({
            "recording": {"state": "recording", "mode": "normal", "audio": true, "since": "2026-12-18T08:30:00Z"},
            "cameras": {"front": {"state": "ok", "resolution": "2160p"}, "rear": {"state": rear, "resolution": "1080p"}},
            "sd": {"state": "ok", "total_bytes": 128_000_000_000u64, "free_bytes": 48_640_000_000u64},
            "gps": {"fix": "3d", "speed_mps": speed},
            "thermal": {"step": 0, "step_name": "normal", "battery_c": 41.0, "actions": []}
        }),
    );
    s.advance(s.t + 1000);
}

/// The system clock holds UTC; the zone file makes every time on the screen local, at once
/// (CONTRACTS "Camera clock"; the car test of 20 Dec showed 14:28 at 19:58 in India).
#[test]
fn the_screen_shows_local_time_from_the_zone_file() {
    let st = crate::shell::Settings::default();
    let mut s = Sim::new(PixelFormat::Argb4444, st);
    s.shell.on_timer(Now {
        mono_ms: 2000,
        unix_s: 1_797_643_901,
    });
    assert_eq!(s.shell.clock.as_deref(), Some("01:31"));
    s.shell.set_utc_offset(Some(19_800));
    assert_eq!(s.shell.clock.as_deref(), Some("07:01"));
    s.shell.on_timer(Now {
        mono_ms: 3000,
        unix_s: 1_797_643_901 + 60,
    });
    assert_eq!(
        s.shell.clock.as_deref(),
        Some("07:02"),
        "ticks every minute"
    );
    assert_eq!(s.shell.local_s(1_797_643_901), 1_797_643_901 + 19_800);
    s.shell.set_utc_offset(None);
    assert_eq!(s.shell.clock.as_deref(), Some("01:32"), "no zone file: UTC");
    assert_eq!(crate::device::parse_zone("19800\n"), Some(19_800));
    assert_eq!(crate::device::parse_zone("-12600"), Some(-12_600));
    assert_eq!(crate::device::parse_zone("60000"), None);
    assert_eq!(crate::device::parse_zone("5:30"), None);
    // Dates too: 23:00 UTC on 17 Dec is 18 Dec in India.
    s.shell.set_utc_offset(Some(19_800));
    s.shell.on_timer(Now {
        mono_ms: 4000,
        unix_s: 1_797_548_400,
    });
    assert_eq!(s.shell.clock.as_deref(), Some("04:30"));
    assert_eq!(views::date(s.shell.local_s(1_797_548_400)), "18 DEC");
    // The SAVED banner too.
    let now = Now {
        mono_ms: 4500,
        unix_s: 1_797_548_400,
    };
    s.shell.on_event(&json!({"kind": "gsensor"}), now);
    assert!(has(&s, "04:30 · an impact"), "{:?}", texts(&s));
}

/// The sections stockbridge publishes on the camera in Phase 1 (stockbridge tests and the
/// camera, 19 Dec 2026): what is not known is left out, never shown as a default.
#[test]
fn phase1_sections_from_stockbridge() {
    let st = Settings {
        driving_view: DrivingView::Clock,
        ..Settings::default()
    };
    let mut s = Sim::new(PixelFormat::Argb4444, st);
    s.shell.on_status(
        &json!({
            "recording": {"state": "recording", "since": "2026-12-19T01:30:32Z", "mode": "normal"},
            "cameras": {"front": {"state": "ok", "resolution": "2160p", "fps": 30}, "rear": {"state": "absent"}},
            "sd": {"state": "ok", "total_bytes": 128_145_489_920u64, "free_bytes": 29_407_051_776u64},
            "gps": {"fix": "2d", "speed_mps": 0.0, "lat": 12.9, "lon": 77.7},
            "thermal": {"step": 0, "step_name": "normal", "battery_c": 46.0, "soc_c": 81.0, "actions": []},
            "power": {"source": "usb", "acc": false, "battery": {"mv": 4070, "charging": false, "pct": 81}},
            "wifi": {"mode": "home", "hotspot": {"ssid": "DTT-A800S-7F2C", "state": "down"},
                     "home": {"configured": true, "connected": true, "ssid": "home-wifi", "ip": "192.168.1.50"}}
        }),
        T,
    );
    // Clock and speed are sampled once a second.
    s.shell.on_timer(Now {
        mono_ms: 2000,
        unix_s: 1_797_643_901,
    });
    assert_eq!(s.shell.clock.as_deref(), Some("01:31"));
    assert_eq!(s.shell.shown_speed, Some(0.0));
    assert_eq!(clock_text(1_000), None, "an unset clock shows no time");
    // Stopped: card and heat in the band, the trip since recording started.
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert!(has(&s, "77%"), "{:?}", texts(&s));
    assert!(has(&s, "46°"));
    assert!(has(&s, "1 min · 0 saved"), "{:?}", texts(&s));
    // The dots: front recording, rear not.
    assert_eq!(s.shell.cams(), [Cam::Recording, Cam::Off]);
    // The menu says what is true; the microphone is not known in Phase 1, so not shown.
    s.shell.cam_settings = Value::Null;
    let root = s.shell.menu(Menu::Root);
    let lines = |i: usize| match &root.cols[i].as_ref().unwrap().0.body {
        dots::Body::Lines(l) => l.clone(),
        b => panic!("{b:?}"),
    };
    assert_eq!(lines(0), ["Front 2160p", "Rear not connected"]);
    assert_eq!(lines(1), ["Pair a phone", "Home Wi-Fi"]);
    assert_eq!(lines(2), ["Card 77%", "Heat 46°", "GPS fix"]);
    // Facts pages.
    s.shell.push(Screen::Info(Info::Power));
    assert!(has(&s, "Power from USB."));
    assert!(has(&s, "Battery 81 %, 4.07 V"));
    assert!(!has(&s, "arked"), "parking is not known in Phase 1");
    assert!(has(&s, "Heat normal · 46° camera · 81° chip"));
    s.shell.set_top(Screen::Info(Info::Card));
    assert!(has(&s, "77% full · 29.4 GB free of 128.1 GB"));
    s.shell.set_top(Screen::Wifi {
        show_password: false,
    });
    assert!(has(&s, "DTT-A800S-7F2C"));
    assert!(has(&s, "On home Wi-Fi home-wifi, connected"));
    assert!(has(&s, "Address 192.168.1.50"));
    assert!(has(&s, "Password hidden"));
}

#[test]
fn moving_every_key_saves_and_stopping_brings_the_keys() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 13.9);
    assert_eq!(s.shell.mode(), Mode::Moving);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRear);
    assert!(has(&s, "50"), "speed in Live view: {:?}", texts(&s));
    assert!(!has(&s, "MENU"), "no key words while moving");
    press(&mut s, Key::K4);
    assert!(sent(&s, "Recorderd mark"));
    assert!(has(&s, "SAVED"));
    assert!(has(&s, " · the current clip"));
    // A banner over Live view: the picture, the band and the speed stay.
    assert_eq!(banner(&s), Some(dots::WORDS), "the white banner");
    assert_eq!(s.shell.build().1, Rgba::CLEAR);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRear);
    assert!(has(&s, "50"), "the speed stays: {:?}", texts(&s));
    // The recorder's own report of the same mark is not a second one.
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell.on_event(&json!({"kind": "moment_marked"}), now);
    assert_eq!(s.shell.saved.len(), 1);
    s.advance(s.t + 2_100);
    assert!(!has(&s, "SAVED"), "2 s, then back");
    assert_eq!(banner(&s), None);
    // A second key while the banner shows saves again (every key saves while moving).
    press(&mut s, Key::K1);
    assert_eq!(s.shell.saved.len(), 2);
    assert_eq!(banner(&s), Some(dots::WORDS));
    s.advance(s.t + 2_100);
    // Standing still for 3 s: stopped, with the live picture and the keys.
    status(&mut s, json!({"gps": {"fix": "3d", "speed_mps": 0.3}}));
    s.advance(s.t + 2_000);
    assert_eq!(s.shell.mode(), Mode::Moving);
    s.advance(s.t + 2_000);
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    for w in ["PHOTO", "SAVE", "MIC", "MENU"] {
        assert!(has(&s, w), "{w}: {:?}", texts(&s));
    }
    // No rear frame until the rear inset is checked in the car (`Shell::inset_shown`).
    assert!(!has(&s, "REAR"), "{:?}", texts(&s));
    // Without the live picture: the trip with the saved moment.
    s.shell.settings.driving_view = DrivingView::Clock;
    s.shell.render();
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    for w in ["THIS TRIP", "2 saved", "SAVED "] {
        assert!(has(&s, w), "{w}: {:?}", texts(&s));
    }
    s.shell.settings.driving_view = DrivingView::Live;
    press(&mut s, Key::K1);
    assert!(sent(&s, "Recorderd photo"));
    assert!(has(&s, "taking"));
    press(&mut s, Key::K4);
    assert_eq!(*s.shell.screen(), Screen::Menu(Menu::Root));
    // Moving again closes the menu.
    status(&mut s, json!({"gps": {"fix": "3d", "speed_mps": 12.0}}));
    s.advance(s.t + 1_000);
    assert_eq!(*s.shell.screen(), Screen::Home);
}

/// recorderd names the moment in its reply, sends `moment_marked` once the 30 s after it are
/// written, and `clip_saved` when its last clip closes: one key is one banner and one save.
#[test]
fn a_mark_in_a_recorderd_boot_is_saved_once() {
    let st = Settings {
        driving_view: DrivingView::Off,
        ..Settings::default()
    };
    let mut s = Sim::new(PixelFormat::Argb4444, st);
    recording(&mut s, "ok", 20.0);
    s.fakes.borrow_mut().next_moment = Some(7);
    press(&mut s, Key::K2);
    s.advance(s.t + 5_000);
    press(&mut s, Key::K3);
    assert_eq!(s.shell.saved.len(), 2);
    s.advance(s.t + 26_000);
    assert!(!s.panel.borrow().on);
    for (id, clips) in [
        (7, json!(["Event/EV20261218-090012-000502"])),
        (
            8,
            json!([
                "Event/EV20261218-090012-000502",
                "Event/EV20261218-090312-000503"
            ]),
        ),
    ] {
        event(
            &mut s,
            json!({"kind": "moment_marked", "moment_id": id, "clip_ids": clips}),
        );
        assert!(!s.panel.borrow().on, "no banner for the key's own mark");
        s.advance(s.t + 5_000);
    }
    s.advance(s.t + 100_000);
    event(
        &mut s,
        json!({"kind": "clip_saved", "category": "Event",
                "clip_id": "Event/EV20261218-090312-000503"}),
    );
    assert!(!s.panel.borrow().on, "nor for its clip");
    assert_eq!(s.shell.saved.len(), 2);
    assert!(s.shell.pending_marks.is_empty());
    // A mark from the app, and an event clip of nobody's here, are new.
    event(
        &mut s,
        json!({"kind": "moment_marked", "moment_id": 9, "clip_ids": []}),
    );
    assert!(s.panel.borrow().on);
    assert_eq!(s.shell.saved.len(), 3);
    s.advance(s.t + 100_000);
    event(
        &mut s,
        json!({"kind": "clip_saved", "category": "Event",
                "clip_id": "Event/EV20261218-091012-000509"}),
    );
    assert_eq!(s.shell.saved.len(), 4);
}

/// A mark from the app soon after a key's is told apart by its id.
#[test]
fn an_app_mark_beside_a_key_mark_shows() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 20.0);
    s.fakes.borrow_mut().next_moment = Some(7);
    press(&mut s, Key::K2);
    event(
        &mut s,
        json!({"kind": "moment_marked", "moment_id": 6, "clip_ids": []}),
    );
    assert_eq!(s.shell.saved.len(), 2);
}

/// A feed line or the supervisor's reply handled just before the timer, in the pass that
/// crosses a second, does not take that second's tick away.
#[test]
fn a_status_in_the_same_pass_does_not_eat_the_second() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    let at = |ms: u64| Now {
        mono_ms: ms,
        unix_s: 1_797_643_900 + (ms / 1000) as i64,
    };
    s.shell.on_timer(at(5_900));
    s.shell
        .on_status(&json!({"gps": {"fix": "3d", "speed_mps": 13.9}}), at(6_002));
    s.shell.on_timer(at(6_002));
    assert_eq!(s.shell.shown_speed, Some(13.9));
    // Still once a second.
    s.shell
        .on_status(&json!({"gps": {"fix": "3d", "speed_mps": 14.9}}), at(6_500));
    s.shell.on_timer(at(6_500));
    assert_eq!(s.shell.shown_speed, Some(13.9));
}

/// Key events read after the loop waited for a slow reply: the hold is timed by when the key
/// moved, not by when the loop read it.
#[test]
fn a_slow_loop_does_not_turn_a_tap_into_a_hold() {
    let at = |s: &Sim, ms: u64| Now {
        mono_ms: s.t + ms,
        unix_s: 1_797_643_900,
    };
    // Moving, a 150 ms tap whose release is read 1.2 s after the press: the moment is saved.
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 20.0);
    s.shell.on_key_at(Key::K2, true, s.t, at(&s, 0));
    s.shell.on_key_at(Key::K2, false, s.t + 150, at(&s, 1_200));
    assert!(sent(&s, "Recorderd mark"));
    // A power tap read 3.3 s late: the panel goes off, not the camera.
    s.advance(s.t + 5_000);
    s.shell.on_key_at(Key::Power, true, s.t, at(&s, 0));
    s.shell
        .on_key_at(Key::Power, false, s.t + 150, at(&s, 3_300));
    assert!(!sent(&s, "Powerd shutdown"));
    assert!(!s.panel.borrow().on);
    // An event from after `now` counts as now: a hold stays a hold.
    s.advance(s.t + 5_000);
    press(&mut s, Key::Power);
    assert!(s.panel.borrow().on);
    s.shell.on_key_at(Key::Power, true, s.t + 9_000, at(&s, 0));
    s.shell
        .on_key_at(Key::Power, false, s.t + 9_100, at(&s, 1_000));
    assert!(s.panel.borrow().on);
}

/// The loop waited through the third second of a real hold: the next report switches off, once.
#[test]
fn a_power_hold_counts_when_the_third_second_was_missed() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    let offs = |s: &Sim| {
        s.fakes
            .borrow()
            .commands
            .iter()
            .filter(|c| *c == "Powerd shutdown")
            .count()
    };
    for hold in 1..=2 {
        let t0 = s.t;
        let at = |ms: u64| Now {
            mono_ms: t0 + ms,
            unix_s: 1_797_643_900,
        };
        s.shell.on_key(Key::Power, true, at(0));
        s.shell.on_timer(at(2_900));
        s.shell.on_timer(at(4_100));
        assert_eq!(offs(&s), hold);
        s.shell.on_timer(at(5_100));
        s.shell.on_key(Key::Power, false, at(5_200));
        assert_eq!(offs(&s), hold, "once per hold");
        s.t += 6_000;
    }
}

#[test]
fn the_chosen_view_while_moving() {
    for (view, video, bg) in [
        (DrivingView::Speed, VideoLayout::Off, dots::GROUND),
        (DrivingView::Clock, VideoLayout::Off, dots::GROUND),
        (DrivingView::Live, VideoLayout::Front, Rgba::CLEAR),
    ] {
        let st = Settings {
            driving_view: view,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        recording(&mut s, "absent", 20.0);
        assert_eq!(s.fakes.borrow().video, video, "{view:?}");
        assert_eq!(s.shell.build().1, bg, "{view:?}");
        if view != DrivingView::Live {
            assert!(has(&s, "REAR CAMERA NOT RECORDING"), "{view:?}");
        }
    }
    // Off: the panel is off, and a key still saves the moment.
    let st = Settings {
        driving_view: DrivingView::Off,
        ..Settings::default()
    };
    let mut s = Sim::new(PixelFormat::Argb4444, st);
    recording(&mut s, "ok", 20.0);
    assert!(!s.panel.borrow().on);
    press(&mut s, Key::K2);
    assert!(sent(&s, "Recorderd mark"));
    assert!(s.panel.borrow().on, "the SAVED field shows");
    s.advance(s.t + 2_100);
    assert!(!s.panel.borrow().on);
}

fn badge(s: &Sim) -> bool {
    s.shell.build().0.iter().any(|w| {
        matches!(
            w.kind,
            Kind::Icon {
                icon: crate::assets::Icon::SpeedCamera,
                ..
            }
        )
    })
}

/// speedcamd's feed: the badge (icon and distance) while a camera is ahead, in every driving
/// view; it takes the note's place in Clock and Speed; gone with the alert or the feed.
#[test]
fn speed_camera_ahead_badge() {
    for view in [DrivingView::Live, DrivingView::Clock, DrivingView::Speed] {
        let st = Settings {
            driving_view: view,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        recording(&mut s, "absent", 20.0);
        assert!(!badge(&s));
        let alert = json!({"speedcam": {"enabled": true, "cameras": 3, "voice": "pack",
            "gps": "fix", "alert": {"distance_m": 350, "type": "speed_fixed", "limit_kmh": 60}}});
        status(&mut s, alert.clone());
        assert!(badge(&s), "{view:?}");
        assert!(has(&s, "350"), "{view:?}: {:?}", texts(&s));
        if view != DrivingView::Live {
            assert!(!has(&s, "REAR CAMERA NOT RECORDING"), "{view:?}");
        }
        status(
            &mut s,
            json!({"speedcam": {"enabled": true, "alert": null}}),
        );
        assert!(!badge(&s));
        if view != DrivingView::Live {
            assert!(
                has(&s, "REAR CAMERA NOT RECORDING"),
                "{view:?}: the note is back"
            );
        }
        // Alerts turned off, or the feed gone: nothing.
        status(&mut s, alert.clone());
        s.shell.forget("speedcam");
        assert!(!badge(&s));
        status(
            &mut s,
            json!({"speedcam": {"enabled": false, "alert": {"distance_m": 200}}}),
        );
        assert!(!badge(&s));
    }
    // 1 km reads "1 KM".
    let mut out = Vec::new();
    dots::speedcam_badge(&mut out, 0, 0, 1000);
    let t: Vec<String> = out
        .iter()
        .filter_map(|w| match &w.kind {
            Kind::Run { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t, ["1", "KM"]);
}

#[test]
fn heat_is_a_banner_and_never_pauses_a_camera() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    status(
        &mut s,
        json!({"thermal": {"step": 3, "step_name": "critical", "battery_c": 82.0,
                "actions": ["screen_dim", "live_off", "downloads_paused", "fps_reduced"]}}),
    );
    assert_eq!(banner(&s), Some(dots::HEAT));
    assert_ne!(
        s.shell.build().1,
        dots::HEAT,
        "a banner, not the whole screen"
    );
    assert!(has(&s, "HOT 82°"));
    assert!(
        has(
            &s,
            "So far: screen dimmed · live view off · frame rate lowered."
        ),
        "{:?}",
        texts(&s)
    );
    assert!(has(&s, "Frame rate lowered. Recording goes on."));
    for t in texts(&s) {
        assert!(
            !t.to_lowercase().contains("rear") && !t.contains("PAUSE"),
            "{t}"
        );
    }
    assert_eq!(s.shell.cams(), [Cam::Lowered, Cam::Lowered]);
    assert!(s.panel.borrow().dim);
    s.advance(s.t + 4_100);
    assert_eq!(banner(&s), None, "4 s, then gone");
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off, "live view off");
}

/// The owner's drive of 20 Dec 2026: an event (an impact, a heat step) took the whole display,
/// the live picture and Performance included. Now it is a banner under the band: the screen
/// under it keeps its picture, its readings and its keys.
#[test]
fn events_are_banners_over_the_screen() {
    use crate::perf::View;
    // A launch the G-sensor takes for an impact, during a 0–100 run.
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    // Menu › Device › More › Timing › 0–100 km/h.
    for k in [Key::K4, Key::K3, Key::K3, Key::K2, Key::K1, Key::K1] {
        press(&mut s, k);
        s.advance(s.t + 400);
    }
    assert_eq!(*s.shell.screen(), Screen::Performance(View::Test));
    status(
        &mut s,
        json!({"performance": {"state": "running", "test": {"kind": "accel",
            "preset": "0_100_kmh", "start_speed_mps": 0.0, "end_speed_mps": 27.7778,
            "unit": "kmh"}, "gps": {"rate_hz": 10.0, "fix": "3d", "quality": "good"},
            "lap": {"state": "off"}}, "gps": {"fix": "3d", "speed_mps": 12.0}}),
    );
    s.advance(s.t + 3_000);
    assert_eq!(s.shell.mode(), Mode::Moving);
    let before = texts(&s);
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell.on_event(&json!({"kind": "gsensor"}), now);
    assert_eq!(*s.shell.screen(), Screen::Performance(View::Test));
    assert_eq!(banner(&s), Some(dots::WORDS));
    assert!(has(&s, "SAVED") && has(&s, " · an impact"));
    for t in &before {
        assert!(has(&s, t), "{t:?} still drawn under the banner");
    }
    assert_eq!(s.shell.build().1, crate::perf::style::BG);
    // A key goes to the screen under the banner (CANCEL), and clears the banner.
    press(&mut s, Key::K1);
    assert!(sent(&s, "Perfd cancel"));
    assert_eq!(banner(&s), None);
    // Live view, moving: a heat step is a banner over the picture; the video stays on.
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 13.0);
    assert_eq!(s.shell.mode(), Mode::Moving);
    let video = s.fakes.borrow().video;
    assert_ne!(video, VideoLayout::Off);
    status(
        &mut s,
        json!({"thermal": {"step": 1, "step_name": "warm", "battery_c": 71.0,
                "actions": ["screen_dim"]}}),
    );
    assert_eq!(banner(&s), Some(dots::HEAT));
    assert!(has(&s, "HOT 71°") && has(&s, "So far: screen dimmed."));
    assert_eq!(s.fakes.borrow().video, video, "the picture stays");
    assert_eq!(s.shell.build().1, Rgba::CLEAR);
    s.advance(s.t + 4_100);
    assert_eq!(banner(&s), None);
    // Not recording takes the whole screen; an event does not show over it.
    status(&mut s, json!({"sd": {"state": "missing"}}));
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell.on_event(&json!({"kind": "gsensor"}), now);
    assert!(has(&s, "NOT RECORDING"), "{:?}", texts(&s));
    assert_eq!(banner(&s), None);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
}

#[test]
fn not_recording_until_a_key_and_again_for_a_new_reason() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    status(&mut s, json!({"sd": {"state": "error"}}));
    assert!(has(&s, "NOT RECORDING"));
    assert!(has(&s, "Card error"));
    press(&mut s, Key::K2);
    assert!(!has(&s, "NOT RECORDING"));
    assert!(!sent(&s, "Recorderd mark"), "the key only dismisses");
    status(&mut s, json!({"sd": {"state": "error"}}));
    assert!(!has(&s, "NOT RECORDING"), "the same reason stays dismissed");
    status(&mut s, json!({"sd": {"state": "missing"}}));
    assert!(has(&s, "No card"));
}

/// A recorderd boot with the card pulled: recorderd keeps `recording` and the cameras `ok`,
/// and only its `sd` section (with a latency that has a fraction) says that nothing is saved.
#[test]
fn a_pulled_card_in_a_recorderd_boot_is_a_hazard() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 13.0);
    assert_eq!(s.shell.cams(), [Cam::Recording, Cam::Recording]);
    status(
        &mut s,
        json!({"sd": {"state": "missing", "protected_bytes": 0, "write_latency_ms": 12.3,
                "loop_ok": true}}),
    );
    assert!(
        has(&s, "NOT RECORDING") && has(&s, "No card"),
        "{:?}",
        texts(&s)
    );
    press(&mut s, Key::K1);
    assert!(!has(&s, "No card"), "until a key");
    assert_eq!(s.shell.cams(), [Cam::Off, Cam::Off], "rings, not red dots");
    // Back in: the hazard's reason is gone, the dots are red again.
    status(
        &mut s,
        json!({"sd": {"state": "ok", "total_bytes": 128_000_000_000u64,
                "free_bytes": 48_640_000_000u64, "write_latency_ms": 12.3}}),
    );
    assert_eq!(s.shell.cams(), [Cam::Recording, Cam::Recording]);
    s.shell.push(Screen::Info(Info::Card));
    assert!(has(&s, "Writes take 12 ms"), "{:?}", texts(&s));
}

fn event(s: &mut Sim, v: Value) {
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell.on_event(&v, now);
}

const PARKED: &str =
    r#"{"power": {"source": "acc", "acc": false, "parking": true, "battery": {"mv": 4000}}}"#;

/// The power key puts out NOT RECORDING, the panel stays dark for the same fault and lights for
/// a new one; an event with nothing to show does not light it.
#[test]
fn not_recording_obeys_the_power_key_until_a_new_fault() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    status(&mut s, json!({"sd": {"state": "missing"}}));
    assert!(has(&s, "No card"));
    press(&mut s, Key::Power);
    assert!(!s.panel.borrow().on, "dark after the power key");
    status(&mut s, json!({"sd": {"state": "missing"}}));
    s.advance(s.t + 5_000);
    assert!(!s.panel.borrow().on, "the same fault");
    event(
        &mut s,
        json!({"kind": "storage", "level": "warning", "reason": "slow_writes"}),
    );
    event(&mut s, json!({"kind": "heat", "step": 1}));
    assert!(!s.panel.borrow().on, "nothing to show");
    status(&mut s, json!({"sd": {"state": "error"}}));
    assert!(s.panel.borrow().on, "a new fault lights the panel");
    assert!(has(&s, "Card error"));
    press(&mut s, Key::Power);
    status(&mut s, json!({"sd": {"state": "ok"}}));
    assert!(!s.panel.borrow().on);
    // The panel off, recording: the card goes.
    status(&mut s, json!({"sd": {"state": "missing"}}));
    assert!(s.panel.borrow().on && has(&s, "No card"));
}

/// The power key closes NOT RECORDING and does not only hide it: moving with the panel dark,
/// the first key saves the moment, and the panel stays dark.
#[test]
fn a_key_saves_the_moment_after_the_power_key_closed_the_hazard() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 20.0);
    status(&mut s, json!({"sd": {"state": "error"}}));
    assert_eq!(s.shell.mode(), Mode::Moving);
    // A banner waits under the hazard: the power key does not light the panel for it.
    status(&mut s, json!({"thermal": {"step": 1}}));
    assert!(s.shell.signal.is_some() && has(&s, "Card error"));
    press(&mut s, Key::Power);
    assert!(!s.panel.borrow().on);
    assert!(!sent(&s, "Recorderd mark"));
    press(&mut s, Key::K2);
    assert!(sent(&s, "Recorderd mark"), "the first key");
}

/// recorderd reports `slow` while a card error still stands: when the slowness ends, the fault
/// the driver closed is not a new one.
#[test]
fn a_slow_spell_does_not_bring_a_closed_card_error_back() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 13.0);
    status(&mut s, json!({"sd": {"state": "error"}}));
    press(&mut s, Key::K2);
    for state in ["slow", "error", "slow", "error"] {
        status(&mut s, json!({"sd": {"state": state}}));
        assert!(!has(&s, "Card error"), "{state}");
    }
    status(&mut s, json!({"sd": {"state": "ok"}}));
    status(&mut s, json!({"sd": {"state": "error"}}));
    assert!(has(&s, "Card error"), "after a good card it is new");
    // A missing card is a fault of its own, whatever came before.
    status(&mut s, json!({"sd": {"state": "slow"}}));
    status(&mut s, json!({"sd": {"state": "missing"}}));
    assert!(has(&s, "No card"));
}

#[test]
fn a_card_fault_does_not_keep_a_parked_camera_lit() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    status(&mut s, json!({"sd": {"state": "missing"}}));
    status(&mut s, serde_json::from_str(PARKED).unwrap());
    assert_eq!(s.shell.mode(), Mode::Parked);
    s.advance(s.t + 29_000);
    assert!(s.panel.borrow().on && has(&s, "No card"));
    s.advance(s.t + 2_000);
    assert!(!s.panel.borrow().on, "dark 30 s after parking");
    // A key shows it again, for 30 s.
    press(&mut s, Key::K2);
    assert!(s.panel.borrow().on && has(&s, "No card"));
    s.advance(s.t + 31_000);
    assert!(!s.panel.borrow().on);
}

#[test]
fn parked_has_guard_and_menu() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    status(
        &mut s,
        json!({"power": {"source": "battery", "acc": false, "parking": true, "battery": {"mv": 4000}}}),
    );
    assert_eq!(s.shell.mode(), Mode::Parked);
    assert!(has(&s, "PARKED"));
    assert!(has(&s, "Parking guard: on · off after 24 h"));
    press(&mut s, Key::K3);
    assert!(sent(&s, "Powerd set parking.enabled false"));
    assert!(has(&s, "Parking guard: off"));
    s.advance(s.t + 31_000);
    assert!(!s.panel.borrow().on, "dark again after 30 s");
    // Dark: recorderd feeds the display a few frames a second; a key brings the full rate back
    // (any other layout, `off` included, is recorderd's full rate).
    assert_eq!(s.fakes.borrow().video, VideoLayout::Sleep);
    assert!(sent(&s, "Recorderd video sleep"));
    press(&mut s, Key::K2);
    assert!(s.panel.borrow().on);
    assert_ne!(s.fakes.borrow().video, VideoLayout::Sleep);
}

/// Camera › More › On the video: the logo key switches camweb's watermark and the speed key
/// cycles the two camweb stamps, both taken by cardv at its next start (R4: never a restart);
/// there is no TIME column (no backend), and without camweb the columns say so and do nothing.
#[test]
fn on_the_video_logo_and_speed() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    for k in [Key::K4, Key::K1, Key::K3] {
        press(&mut s, k);
    }
    assert!(*s.shell.screen() == Screen::Menu(Menu::CameraMore));
    press(&mut s, Key::K2);
    assert!(*s.shell.screen() == Screen::Menu(Menu::OnVideo));
    let cols = s.shell.menu(Menu::OnVideo).cols;
    let words: Vec<_> = cols
        .iter()
        .map(|c| c.as_ref().map(|c| c.0.word.clone()))
        .collect();
    assert_eq!(
        words,
        [
            Some("LOGO".into()),
            Some("SPEED".into()),
            None,
            Some("BACK".into())
        ]
    );
    let logo = &cols[0].as_ref().expect("logo").0;
    assert_eq!(logo.chosen.as_deref(), Some("ON"));
    let speed = &cols[1].as_ref().expect("speed").0;
    assert!(matches!(&speed.body, dots::Body::Options(_, 1)), "Speed");
    // Speed → Speed + place → Place → Off.
    for (speed, place) in [("ON", "ON"), ("OFF", "ON"), ("OFF", "OFF")] {
        press(&mut s, Key::K2);
        let f = s.fakes.borrow();
        assert_eq!(
            (f.cam["SpeedStamp"].as_str(), f.cam["GpsStamp"].as_str()),
            (Some(speed), Some(place))
        );
    }
    let speed = &s.shell.menu(Menu::OnVideo).cols[1]
        .clone()
        .expect("speed")
        .0;
    assert_eq!(speed.status.as_deref(), Some("OFF"));
    // cardv takes the stamps and the logo at its next start (R4): the band says so.
    assert!(has(&s, "AT NEXT START"));
    // The logo: one press, stored for the next start; no recorder restart anywhere.
    press(&mut s, Key::K1);
    assert!(!s.fakes.borrow().watermark);
    assert!(sent(&s, "Camweb watermark off"));
    assert!(*s.shell.screen() == Screen::Menu(Menu::OnVideo));
    assert!(
        !s.fakes
            .borrow()
            .commands
            .iter()
            .any(|c| c.contains("restart")),
        "nothing restarts cardv"
    );
    let logo = &s.shell.menu(Menu::OnVideo).cols[0].clone().expect("logo").0;
    assert_eq!(
        (logo.chosen.as_deref(), logo.status.as_deref()),
        (None, Some("OFF"))
    );
    // Without camweb.
    s.fakes.borrow_mut().down.push(Service::Camweb);
    press(&mut s, Key::K4);
    press(&mut s, Key::K2);
    let cols = s.shell.menu(Menu::OnVideo).cols;
    for c in cols.iter().take(2) {
        let (c, a) = c.as_ref().expect("column");
        assert_eq!(c.body, dots::Body::Lines(vec!["Not available".into()]));
        assert_eq!(*a, Act::None);
    }
}

fn run(script: &str) -> Sim {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.run(&crate::sim::parse_script(script).unwrap(), |_, _| {});
    s
}

const READY: &str = r#"{"sd": {"state": "ok"}, "cameras": {"front": {"state": "ok"}, "rear": {"state": "absent"}}, "recording": {"state": "recording", "mode": "normal"}}"#;

#[test]
fn boot_screen_stays_until_recording_then_the_start_check() {
    let s = run("at 0 boot\nat 1000 status {\"sd\": {\"state\": \"ok\"}}");
    assert!(s.shell.booting(), "not ready yet");
    let mut s = run(&format!(
        "at 0 boot\nat 1000 status {READY}\nat 1000 status {{\"wifi\": {{\"mode\": \"hotspot\"}}}}"
    ));
    s.advance(2_000);
    assert!(s.shell.booting(), "shown at least BOOT_MIN_MS");
    s.advance(3_100);
    assert!(!s.shell.booting());
    assert_eq!(s.shell.mode(), Mode::Start);
    assert!(has(&s, "READY"));
    assert!(has(&s, "While moving, any key saves the moment."));
    s.advance(13_200);
    assert_eq!(
        s.shell.mode(),
        Mode::Stopped,
        "the start check ends by itself"
    );
}

#[test]
fn boot_screen_waits_for_wifi_only_so_long() {
    let mut s = run(&format!("at 0 boot\nat 1000 status {READY}"));
    s.advance(11_000);
    assert!(s.shell.booting());
    s.advance(14_100);
    assert!(!s.shell.booting());
}

#[test]
fn boot_screen_gives_up_without_status() {
    let mut s = run("at 0 boot");
    s.advance(29_000);
    assert!(s.shell.booting());
    s.advance(31_000);
    assert!(!s.shell.booting());
    assert!(s.shell.log.iter().any(|l| l.contains("(not ready)")));
}

#[test]
fn a_key_skips_the_boot_screen_and_the_start_check_and_does_nothing_else() {
    let mut s = run("at 0 boot\nat 500 key k4");
    assert!(!s.shell.booting());
    assert_eq!(s.shell.mode(), Mode::Start);
    press(&mut s, Key::K4);
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert_eq!(*s.shell.screen(), Screen::Home, "Menu key not acted on");
}

/// The owner's start picture takes the boot screen's place and nothing else: the same times,
/// the same keys, and it is not kept in memory afterwards.
#[test]
fn a_start_picture_stands_in_for_the_boot_screen() {
    let mut s = run(&format!(
        "at 0 boot picture\nat 1000 status {READY}\nat 1000 status {{\"wifi\": {{\"mode\": \"hotspot\"}}}}"
    ));
    assert!(s.shell.comp.picture().is_some());
    assert_eq!(s.shell.build().0.len(), 1, "the picture alone");
    let frames = s.shell.stats().frames;
    s.advance(2_000);
    assert!(s.shell.booting());
    assert_eq!(s.shell.stats().frames, frames, "drawn once");
    s.advance(3_100);
    assert!(!s.shell.booting(), "as long as the boot screen, no longer");
    assert!(s.shell.comp.picture().is_none(), "its memory is free again");
    assert!(has(&s, "READY"));
    // A slow start says what it waits for.
    let mut s = run("at 0 boot picture");
    s.advance(7_000);
    assert!(!has(&s, "Checking the memory card"));
    s.advance(8_500);
    assert!(has(&s, "Checking the memory card"));
    s.advance(31_000);
    assert!(!s.shell.booting());
}

#[test]
fn an_impact_without_a_clip_is_not_called_saved() {
    let mut s = run("at 0 status {}");
    let now = s.shell.now;
    s.shell
        .on_event(&json!({"kind": "gsensor", "clip_ids": []}), now);
    assert!(has(&s, "NOT SAVED") && has(&s, "No space left for event clips."));
    s.shell.on_event(
        &json!({"kind": "gsensor", "clip_ids": ["Event/EV20261217-101642-000201"]}),
        now,
    );
    assert!(has(&s, "SAVED"));
}

#[test]
fn boot_steps_follow_the_status() {
    use crate::screens::Step;
    let s = run("at 0 boot\nat 100 status {\"sd\": {\"state\": \"ok\"}}");
    let (steps, progress, caption, ready) = s.shell.boot_view();
    let st: Vec<Step> = steps.iter().map(|s| s.1).collect();
    assert_eq!(
        &st[..5],
        &[Step::Done, Step::Done, Step::Done, Step::Done, Step::Now]
    );
    assert_eq!(st[7], Step::Later);
    assert_eq!(caption, "Starting the camera");
    assert_eq!(progress, 0.5);
    assert!(!ready);
}

const MENUS: [Menu; 13] = [
    Menu::Root,
    Menu::Camera,
    Menu::Front,
    Menu::CameraMore,
    Menu::OnVideo,
    Menu::Parking,
    Menu::ParkingMore,
    Menu::Phone,
    Menu::PhoneMore,
    Menu::Device,
    Menu::Display,
    Menu::DeviceMore,
    Menu::DeviceTools,
];

#[test]
fn d18_no_rear_off_option_anywhere() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    s.shell.refresh_powerd_settings();
    s.shell.refresh_cam_settings();
    for m in MENUS {
        for (c, act) in s.shell.menu(m).cols.iter().flatten() {
            let body = match &c.body {
                dots::Body::Lines(l) | dots::Body::Options(l, _) => l.join(" "),
                dots::Body::Value(v) => v.clone(),
                dots::Body::None => String::new(),
            };
            let text = format!("{} {body}", c.word).to_lowercase();
            assert!(
                !(text.contains("rear") && text.contains("off")),
                "{m:?}: {text}"
            );
            // Nothing about the rear camera does anything but open a menu.
            if text.contains("rear") {
                assert!(matches!(act, Act::None | Act::Open(_)), "{m:?}: {text}");
            }
        }
    }
}

/// CAMERA-ISSUES R19: recorderd reports an unplugged rear camera as `absent` and a camera
/// plugged in again as `ok`; the rear dot, its text, the banner and the screen's layout follow
/// each change.
#[test]
fn rear_unplugged_and_plugged_in_again_follows_the_status() {
    let st = Settings {
        driving_view: DrivingView::Clock,
        ..Settings::default()
    };
    let mut s = Sim::new(PixelFormat::Argb4444, st);
    let live = |s: &mut Sim| {
        s.shell.settings.driving_view = DrivingView::Live;
        s.shell.render();
        let v = s.fakes.borrow().video;
        s.shell.settings.driving_view = DrivingView::Clock;
        v
    };
    recording(&mut s, "ok", 20.0);
    assert_eq!(s.shell.cams(), [Cam::Recording, Cam::Recording]);
    assert!(!has(&s, "REAR CAMERA NOT RECORDING"));
    let with_rear = live(&mut s);
    assert_ne!(with_rear, VideoLayout::Front);
    recording(&mut s, "absent", 20.0);
    assert_eq!(s.shell.cams(), [Cam::Recording, Cam::Off]);
    assert_eq!(s.shell.rear_text(), "not connected");
    assert!(has(&s, "REAR CAMERA NOT RECORDING"));
    assert_eq!(live(&mut s), VideoLayout::Front);
    recording(&mut s, "ok", 20.0);
    assert_eq!(s.shell.cams(), [Cam::Recording, Cam::Recording]);
    assert_eq!(s.shell.rear_text(), "1080p");
    assert!(!has(&s, "REAR CAMERA NOT RECORDING"));
    assert_eq!(live(&mut s), with_rear);
}

#[test]
fn d18_lost_rear_feed_is_a_fault() {
    for (state, expect) in [
        ("no_signal", "no signal"),
        ("absent", "not connected"),
        ("error", "error"),
    ] {
        let st = Settings {
            driving_view: DrivingView::Clock,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        recording(&mut s, state, 0.0);
        assert_eq!(
            s.shell.cams()[1],
            Cam::Off,
            "{state}: the rear dot is a ring"
        );
        assert!(s.shell.rear_text().contains(expect), "{state}");
        recording(&mut s, state, 20.0);
        assert!(has(&s, "REAR CAMERA NOT RECORDING"), "{state}");
        // Live view without a rear feed asks for no rear window.
        s.shell.settings.driving_view = DrivingView::Live;
        s.shell.render();
        assert_eq!(s.fakes.borrow().video, VideoLayout::Front, "{state}");
    }
}

#[test]
fn the_board_words_fit_their_columns() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    s.shell.refresh_powerd_settings();
    s.shell.refresh_cam_settings();
    for m in MENUS {
        for (c, _) in s.shell.menu(m).cols.iter().flatten() {
            // LANGUAGE is the one word that takes the smaller style.
            let (font, _) = dots::fitted(i18n::places::KEY.fonts, &c.word, dots::COL_W - 48);
            assert!(font == crate::assets::Font::Key50 || c.word == "LANGUAGE");
            let w = dots::width(font, &c.word);
            assert!(w <= dots::COL_W - 48, "{m:?} {}: {w}", c.word);
        }
    }
}

/// Menu › Camera in the car (20 Dec 2026): recorderd's status says `3840x2160` and
/// `1920x1080`, which ran across the next column in the value font. The screen shows `2160p`
/// and `1080p`, and any value too long for its column steps down to a smaller font.
#[test]
fn menu_values_stay_in_their_columns() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    status(
        &mut s,
        json!({
            "recording": {"state": "recording", "mode": "normal", "audio": true, "since": "2026-12-18T08:30:00Z"},
            "cameras": {"front": {"state": "ok", "resolution": "3840x2160", "fps": 30.0},
                        "rear": {"state": "ok", "resolution": "1920x1080", "fps": 30.0}},
            "sd": {"state": "ok", "total_bytes": 128_000_000_000u64, "free_bytes": 48_640_000_000u64},
            "gps": {"fix": "3d", "speed_mps": 0.0}
        }),
    );
    s.advance(s.t + 1000);
    s.shell.refresh_powerd_settings();
    s.shell.refresh_cam_settings();
    let cam = s.shell.menu(Menu::Camera);
    let values: Vec<String> = cam
        .cols
        .iter()
        .flatten()
        .filter_map(|(c, _)| match &c.body {
            dots::Body::Value(v) => Some(v.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(values, ["2160p", "1080p"]);
    let max = dots::COL_W - 48;
    for m in MENUS {
        for (c, _) in s.shell.menu(m).cols.iter().flatten() {
            if let dots::Body::Value(v) = &c.body {
                let (f, t) = dots::value_fit(v, max);
                assert!(dots::width(f, &t) <= max, "{m:?} {v}");
            }
        }
    }
    // Whatever comes: the long form steps down, never past the column.
    for v in [
        "2160p",
        "3840x2160",
        "1920x1080",
        "not connected",
        "a very long value indeed",
    ] {
        let (f, t) = dots::value_fit(v, max);
        assert!(dots::width(f, &t) <= max, "{v}: {f:?} {t}");
    }
    assert_eq!(
        dots::value_fit("2160p", max).0,
        crate::assets::Font::Value72
    );
    assert_eq!(s.shell.rear_text(), "1080p");
}

fn supervisor(s: &mut Sim, services: Value, uptime_s: Option<u64>) {
    let now = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX + (s.t / 1000) as i64,
    };
    s.shell
        .on_supervisor(&json!({"ok": true, "services": services}), uptime_s, now);
}

/// `dtt-supervisor ctl stop cardv REASON` (a bench test): a full-screen card instead of the
/// see-through live view, under which the panel showed the stale power-on logo; keys do
/// nothing but the power key; the card goes when cardv runs again.
#[test]
fn cardv_stopped_for_a_test_shows_test_running() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    assert_eq!(s.shell.build().1, Rgba::CLEAR, "Live view: see-through");
    supervisor(
        &mut s,
        json!([{"name": "cardv", "state": "running"}, {"name": "ui", "state": "running"}]),
        Some(700),
    );
    assert!(!has(&s, "TEST RUNNING"));
    supervisor(
        &mut s,
        json!([{"name": "cardv", "state": "stopped",
                "stop_request": {"since_s": 45, "reason": "recorderd bench run"}}]),
        Some(745),
    );
    assert!(has(&s, "TEST RUNNING"), "{:?}", texts(&s));
    assert!(has(&s, "Recording paused"));
    assert!(has(&s, "recorderd bench run · 45 s ago"), "{:?}", texts(&s));
    assert!(has(&s, "Camera up 12 min · it is not stuck"));
    assert_eq!(s.shell.build().1, dots::GROUND, "opaque");
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    // Keys do nothing on it (no recorder to save to).
    press(&mut s, Key::K4);
    assert!(!sent(&s, "Recorderd mark"));
    assert!(has(&s, "TEST RUNNING"));
    // The power key puts the panel out, and lights it again.
    press(&mut s, Key::Power);
    assert!(!s.panel.borrow().on);
    press(&mut s, Key::Power);
    assert!(s.panel.borrow().on && has(&s, "TEST RUNNING"));
    // The age counts on from the first sighting.
    s.advance(s.t + 120_000);
    supervisor(
        &mut s,
        json!([{"name": "cardv", "state": "stopped",
                "stop_request": {"since_s": 166, "reason": "recorderd bench run"}}]),
        Some(866),
    );
    assert!(has(&s, "· 2 min ago"), "{:?}", texts(&s));
    // Without a reason.
    supervisor(
        &mut s,
        json!([{"name": "cardv", "state": "stopping", "stop_request": {"since_s": 3, "reason": null}}]),
        None,
    );
    assert!(
        has(&s, "Recorder stopped for a test 3 s ago"),
        "{:?}",
        texts(&s)
    );
    assert!(has(&s, "The camera is not stuck"));
    // cardv back (a start, or the reboot's new shell): the card goes.
    supervisor(
        &mut s,
        json!([{"name": "cardv", "state": "running"}]),
        Some(900),
    );
    assert!(!has(&s, "TEST RUNNING"));
    assert_eq!(s.shell.build().1, Rgba::CLEAR);
}

/// A G6 switch boot whose recorderd drives the display (`run --display`, G2): Live view as in
/// a cardv boot, see-through over the front picture recorderd shows.
#[test]
fn switch_boot_with_a_display_shows_the_live_picture() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 13.9);
    supervisor(
        &mut s,
        json!([{"name": "recorderd", "state": "running"}, {"name": "ui", "state": "running"}]),
        Some(60),
    );
    assert_eq!(s.shell.mode(), Mode::Moving);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRear);
    assert_ne!(
        s.shell.build().1,
        dots::GROUND,
        "see-through over the picture"
    );
    assert!(!has(&s, "RECORDING · NO LIVE PICTURE"), "{:?}", texts(&s));
}

/// A G6 switch boot whose recorderd has no display (`video` answers `unsupported`): the
/// views stay opaque (Live view shows as the Clock view) and say that recording goes on;
/// never see-through onto the power-on logo.
#[test]
fn switch_boot_without_a_display_is_opaque_and_says_recording() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.fakes.borrow_mut().no_display = true;
    recording(&mut s, "ok", 13.9);
    assert_eq!(s.shell.mode(), Mode::Moving);
    supervisor(
        &mut s,
        json!([{"name": "recorderd", "state": "running"}, {"name": "ui", "state": "running"}]),
        Some(60),
    );
    assert_eq!(s.shell.build().1, dots::GROUND, "opaque while moving");
    assert!(has(&s, "RECORDING · NO LIVE PICTURE"), "{:?}", texts(&s));
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.fakes.borrow_mut().no_display = true;
    recording(&mut s, "ok", 0.0);
    supervisor(
        &mut s,
        json!([{"name": "recorderd", "state": "running"}]),
        Some(60),
    );
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert_eq!(s.shell.build().1, dots::GROUND, "opaque while stopped");
    assert!(has(&s, "RECORDING · NO LIVE PICTURE"), "{:?}", texts(&s));
    assert!(!has(&s, "TEST RUNNING"));
}

/// A switch boot whose display stalls while it shows the picture (car test boot 139,
/// CAMERA-ISSUES R18): recorderd then refuses a picture; at the next supervisor poll the shell
/// notices, goes opaque and asks for `off`, and the menu still opens and closes.
#[test]
fn switch_boot_display_stall_goes_opaque_and_the_menu_works() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    let services =
        json!([{"name": "recorderd", "state": "running"}, {"name": "ui", "state": "running"}]);
    supervisor(&mut s, services.clone(), Some(60));
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    assert_eq!(
        s.shell.build().1,
        Rgba::CLEAR,
        "see-through over the picture"
    );
    // The display stalls: recorderd answers `video …` with an error from now on.
    s.fakes.borrow_mut().no_display = true;
    supervisor(&mut s, services.clone(), Some(63));
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    assert_eq!(s.shell.build().1, dots::GROUND, "opaque");
    assert!(has(&s, "RECORDING · NO LIVE PICTURE"), "{:?}", texts(&s));
    // The menu opens and closes as ever.
    press(&mut s, Key::K4);
    assert_eq!(*s.shell.screen(), Screen::Menu(Menu::Root));
    press(&mut s, Key::K4);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    // Polls go on without asking again for a picture.
    let n = s.fakes.borrow().commands.len();
    supervisor(&mut s, services, Some(66));
    let fresh = s.fakes.borrow().commands[n..].to_vec();
    assert!(!fresh.iter().any(|c| c.contains("video")), "{fresh:?}");
}

/// A recorder switch boot: camweb answers with recorderd's settings, so the menus read and set
/// recorderd's ids (clip length in seconds, the burn-in switches), applied at once (no "at next
/// start"), never cardv's.
#[test]
fn menus_use_recorderds_ids_in_a_switch_boot() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.fakes.borrow_mut().cam = json!({"clip_length_s": 60, "front_mode": "2160p30", "audio": false,
        "burnin_speed": true, "burnin_gps": false, "burnin_logo": true, "burnin_performance": true});
    recording(&mut s, "ok", 0.0);
    for k in [Key::K4, Key::K1, Key::K3] {
        press(&mut s, k);
    }
    assert!(*s.shell.screen() == Screen::Menu(Menu::CameraMore));
    press(&mut s, Key::K1); // clip 1 → 2 min
    assert!(sent(&s, "Camweb setting clip_length_s 120"));
    assert_eq!(s.fakes.borrow().cam["clip_length_s"], 120);
    press(&mut s, Key::K2);
    assert!(*s.shell.screen() == Screen::Menu(Menu::OnVideo));
    let logo = &s.shell.menu(Menu::OnVideo).cols[0].clone().expect("logo").0;
    assert_eq!(logo.chosen.as_deref(), Some("ON"));
    press(&mut s, Key::K2); // Speed → Speed + place
    {
        let f = s.fakes.borrow();
        assert_eq!(
            (&f.cam["burnin_speed"], &f.cam["burnin_gps"]),
            (&json!(true), &json!(true))
        );
    }
    press(&mut s, Key::K1); // logo off
    assert_eq!(s.fakes.borrow().cam["burnin_logo"], false);
    // Timing: the performance card on the video, on by default.
    let timing = &s.shell.menu(Menu::OnVideo).cols[2]
        .clone()
        .expect("timing")
        .0;
    assert_eq!(timing.chosen.as_deref(), Some("ON"));
    press(&mut s, Key::K3);
    assert!(sent(&s, "Camweb setting burnin_performance OFF"));
    assert_eq!(s.fakes.borrow().cam["burnin_performance"], false);
    let timing = &s.shell.menu(Menu::OnVideo).cols[2]
        .clone()
        .expect("timing")
        .0;
    assert_eq!(timing.status.as_deref(), Some("OFF"));
    assert!(!sent(&s, "Camweb watermark off"), "not cardv's watermark");
    assert!(
        !has(&s, "AT NEXT START"),
        "recorderd applies the burn-in at once"
    );
    let cardv_ids = ["VideoClipTime", "SpeedStamp", "GpsStamp"];
    assert!(
        !s.fakes
            .borrow()
            .commands
            .iter()
            .any(|c| cardv_ids.iter().any(|id| c.contains(id))),
        "no cardv ids"
    );
}

/// The speed-camera badge's hazard field, if it shows.
fn badge_rect(s: &Sim) -> Option<Rect> {
    let w = s.shell.build().0;
    w.iter()
        .find(|w| {
            matches!(
                w.kind,
                Kind::Icon {
                    icon: crate::assets::Icon::SpeedCamera,
                    ..
                }
            )
        })
        .and_then(|icon| {
            w.iter()
                .filter(|f| {
                    let (r, i) = (f.rect, icon.rect);
                    matches!(f.kind, Kind::Fill { color, .. } if color == dots::HAZARD)
                        && r.x <= i.x
                        && r.y <= i.y
                        && r.x + r.w >= i.x + i.w
                        && r.y + r.h >= i.y + i.h
                })
                .map(|f| f.rect)
                .next()
        })
}

/// Nothing but the key row reaches into it (`dots::KEYS_Y` down): the key words are there,
/// every other run ends at its baseline above it (capitals and figures only: no descenders),
/// every fill and icon is wholly above it or wholly part of the row.
fn clear_of_keys(s: &Sim) {
    for w in s.shell.build().0 {
        match &w.kind {
            Kind::Run { text, baseline, .. } => {
                if text == "SAVE" || text == "this moment" {
                    assert!(w.rect.y >= dots::KEYS_Y, "{text} at {:?}", w.rect);
                } else {
                    assert!(
                        *baseline <= dots::KEYS_Y,
                        "{text} at {baseline} reaches the keys"
                    );
                }
            }
            _ => assert!(
                w.rect.y + w.rect.h <= dots::KEYS_Y || w.rect.y >= dots::KEYS_Y,
                "{:?} at {:?} straddles the key row",
                w.kind,
                w.rect
            ),
        }
    }
}

/// `driving_keys: shown` (the app's "Buttons while driving"): the key row on every driving
/// view, each key SAVE because every key saves while moving; the rear picture and the badge
/// above it; Stopped is unchanged.
#[test]
fn driving_keys_shown_while_moving() {
    for view in [DrivingView::Live, DrivingView::Clock, DrivingView::Speed] {
        let st = Settings {
            driving_view: view,
            driving_keys: DrivingKeys::Shown,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        recording(&mut s, "ok", 20.0);
        assert_eq!(s.shell.mode(), Mode::Moving);
        let saves = texts(&s).iter().filter(|t| *t == "SAVE").count();
        assert_eq!(saves, 4, "{view:?}: {:?}", texts(&s));
        assert!(!has(&s, "MENU") && !has(&s, "PHOTO"), "{view:?}");
        clear_of_keys(&s);
        if view == DrivingView::Live {
            // The rear picture goes above the key row, as when stopped.
            assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
            const { assert!(dots::REAR_INSET_STOPPED.y + dots::REAR_INSET_STOPPED.h <= dots::KEYS_Y) };
            // The see-through band behind the keys.
            assert!(
                s.shell
                    .build()
                    .0
                    .iter()
                    .any(|w| w.rect == Rect::new(0, dots::KEYS_Y, W, H - dots::KEYS_Y))
            );
        } else {
            assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
        }
        // A camera ahead: in Live view the badge goes above the keys, left of the rear
        // picture; in Clock and Speed it takes the key row's place.
        status(
            &mut s,
            json!({"speedcam": {"enabled": true, "cameras": 1, "voice": "pack", "gps": "fix",
                "alert": {"distance_m": 350, "type": "speed_fixed", "limit_kmh": 60}}}),
        );
        let b = badge_rect(&s).expect("badge");
        if view == DrivingView::Live {
            assert_eq!(b.y, dots::BADGE_OVER_KEYS_Y, "{view:?}");
            assert!(b.y + b.h < dots::KEYS_Y);
            assert!(b.x + b.w < dots::REAR_INSET_STOPPED.x);
            assert_eq!(texts(&s).iter().filter(|t| *t == "SAVE").count(), 4);
            clear_of_keys(&s);
        } else {
            assert!(!has(&s, "SAVE"), "{view:?}: {:?}", texts(&s));
            assert!(b.y > dots::KEYS_Y, "{view:?}: {b:?}");
        }
        // Every key still saves the moment.
        press(&mut s, Key::K1);
        assert!(sent(&s, "Recorderd mark"), "{view:?}");
    }
    // The note moves above the keys: Clock under the clock, Speed into the band.
    for view in [DrivingView::Clock, DrivingView::Speed] {
        let st = Settings {
            driving_view: view,
            driving_keys: DrivingKeys::Shown,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        recording(&mut s, "absent", 20.0);
        assert!(has(&s, "REAR CAMERA NOT RECORDING"), "{view:?}");
        clear_of_keys(&s);
    }
    // Stopped: Photo · Save · Mic · Menu as ever.
    let st = Settings {
        driving_keys: DrivingKeys::Shown,
        ..Settings::default()
    };
    let mut s = Sim::new(PixelFormat::Argb4444, st);
    recording(&mut s, "ok", 0.0);
    s.advance(s.t + 11_000);
    assert_eq!(s.shell.mode(), Mode::Stopped);
    for w in ["PHOTO", "SAVE", "MIC", "MENU"] {
        assert!(has(&s, w), "{w}");
    }
}

/// The shell socket (`remote.rs`): camweb reads and changes the display settings; the shell
/// validates, writes `/data/shell.json` and redraws at once.
#[test]
fn shell_socket_settings() {
    let dir = std::env::temp_dir().join(format!("shell-socket-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("shell.json");
    let _ = std::fs::remove_file(&file);
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.shell.settings_path = Some(file.clone());
    recording(&mut s, "ok", 20.0);
    let t = Now {
        mono_ms: s.t,
        unix_s: crate::sim::T0_UNIX,
    };
    assert_eq!(
        s.shell.on_ctl("settings", t),
        json!({"ok": true, "values": {"driving_view": "live", "driving_keys": "hidden", "language": "en"}})
    );
    assert!(!has(&s, "SAVE"));
    assert_eq!(
        s.shell.on_ctl("setting driving_keys shown", t),
        json!({"ok": true})
    );
    // On screen at once, and in the file.
    assert_eq!(texts(&s).iter().filter(|t| *t == "SAVE").count(), 4);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    assert_eq!(Settings::load(&file).driving_keys, DrivingKeys::Shown);
    assert_eq!(
        s.shell.on_ctl("setting driving_view clock", t),
        json!({"ok": true})
    );
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    let saved = Settings::load(&file);
    assert_eq!(
        (saved.driving_view, saved.driving_keys),
        (DrivingView::Clock, DrivingKeys::Shown)
    );
    // Errors change nothing.
    for (line, code) in [
        ("setting driving_keys maybe", "invalid_value"),
        ("setting driving_view full", "invalid_value"),
        ("setting driving_view Live", "invalid_value"),
        ("setting keymap []", "unknown_setting"),
        ("setting driving_keys", "unknown_command"),
        ("reboot", "unknown_command"),
    ] {
        let r = s.shell.on_ctl(line, t);
        assert_eq!(
            (r["ok"].clone(), r["error"].clone()),
            (json!(false), json!(code)),
            "{line}"
        );
    }
    assert_eq!(Settings::load(&file), s.shell.settings);
    assert_eq!(s.shell.settings.driving_view, DrivingView::Clock);
    // A setting that cannot be saved is not applied.
    s.shell.settings_path = Some(dir.join("missing").join("shell.json"));
    let r = s.shell.on_ctl("setting driving_keys hidden", t);
    assert_eq!(r["error"], "internal");
    assert_eq!(s.shell.settings.driving_keys, DrivingKeys::Shown);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Holds `k` past the long-press time and lets it go.
fn hold(s: &mut Sim, k: Key) {
    let t = s.t;
    s.run(&[(t, Step::Key(k, 1_000))], |_, _| {});
    s.advance(s.t + 100);
}

fn video_requests(s: &Sim, layout: &str) -> usize {
    let cmd = format!("Recorderd video {layout}");
    s.fakes
        .borrow()
        .commands
        .iter()
        .filter(|c| **c == cmd)
        .count()
}

/// The rear camera in one press from the Stopped screen (hold PHOTO): full screen, any key back
/// to the front; the car moving closes it (the driving view takes over); no rear signal, no
/// viewer and a note why.
#[test]
fn the_rear_viewer_in_one_hold() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert!(has(&s, "hold: rear"), "{:?}", texts(&s));
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Rear);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Rear);
    assert!(has(&s, "REAR"), "{:?}", texts(&s));
    assert_eq!(
        s.shell.build().1,
        Rgba::CLEAR,
        "see-through over the rear picture"
    );
    assert!(!sent(&s, "Recorderd photo"), "a hold takes no photo");
    // Any key goes back to the front, and does nothing else.
    press(&mut s, Key::K3);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    assert!(!sent(&s, "Recorderd mic off"));
    // From the trip board (another driving view) too: the video layer only for the viewer.
    s.shell.settings.driving_view = DrivingView::Clock;
    s.shell.render();
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    hold(&mut s, Key::K1);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Rear);
    press(&mut s, Key::K1);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    assert!(!sent(&s, "Recorderd photo"));
    s.shell.settings.driving_view = DrivingView::Live;
    // Moving closes it: the driving view, and keys save the moment again.
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Rear);
    status(&mut s, json!({"gps": {"fix": "3d", "speed_mps": 13.9}}));
    s.advance(s.t + 1_000);
    assert_eq!(s.shell.mode(), Mode::Moving);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRear);
    // While moving a hold opens nothing.
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Home);
    // Stopped without a rear signal: a note under PHOTO, no video request.
    status(&mut s, json!({"gps": {"fix": "3d", "speed_mps": 0.0}}));
    s.advance(s.t + 4_000);
    recording(&mut s, "absent", 0.0);
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert!(!has(&s, "hold: rear"));
    let before = video_requests(&s, "rear");
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert!(has(&s, "no rear signal"), "{:?}", texts(&s));
    assert_eq!(video_requests(&s, "rear"), before);
    // The rear lost while the viewer shows: back to the front, with the note.
    recording(&mut s, "ok", 0.0);
    s.advance(s.t + 3_000);
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Rear);
    recording(&mut s, "absent", 0.0);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert!(has(&s, "no rear signal"), "{:?}", texts(&s));
}

/// A switch boot whose recorderd shows the rear (`run --display-rear`): the viewer asks for
/// `rear`; when recorderd refuses it for a while (the rear camera restarting answers
/// `unavailable`), at the viewer or at a supervisor poll, the viewer closes to the front with
/// "no picture", and the front picture stays: never "no picture for the rest of the boot".
/// The rear is offered again afterwards.
#[test]
fn a_rear_refused_for_a_while_keeps_the_front_picture() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    let services = json!([{"name": "recorderd", "state": "running"}]);
    supervisor(&mut s, services.clone(), Some(60));
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Rear);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Rear);
    // The rear restarts while the viewer shows: the next poll's `video rear` is refused.
    s.fakes.borrow_mut().unavailable = vec!["rear"];
    supervisor(&mut s, services.clone(), Some(63));
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    assert!(!s.shell.no_picture());
    assert_eq!(s.shell.build().1, Rgba::CLEAR);
    assert!(has(&s, "no picture"), "{:?}", texts(&s));
    // Asked for while refused: the same, at once.
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert!(!s.shell.no_picture());
    // Back: offered and shown again.
    s.fakes.borrow_mut().unavailable.clear();
    s.advance(s.t + 4_000);
    assert!(has(&s, "hold: rear"), "{:?}", texts(&s));
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Rear);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Rear);
    // A stall refuses the front too: then, and only then, no picture for the boot.
    s.fakes.borrow_mut().no_display = true;
    supervisor(&mut s, services, Some(66));
    assert!(s.shell.no_picture());
    assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
}

/// A switch boot whose recorderd cannot show the rear yet (`video rear` answers `unsupported`,
/// recorderd's own error format): the viewer closes with "not available yet", the front
/// picture stays, and it is never "no picture for the rest of the boot"; the rear is not asked
/// for again. The same for the inset layouts: the front alone.
#[test]
fn a_recorder_without_the_rear_keeps_the_front_picture() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.fakes.borrow_mut().unsupported = vec!["rear"];
    recording(&mut s, "ok", 0.0);
    supervisor(
        &mut s,
        json!([{"name": "recorderd", "state": "running"}]),
        Some(60),
    );
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    hold(&mut s, Key::K1);
    assert_eq!(*s.shell.screen(), Screen::Home);
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    assert!(has(&s, "not available yet"), "{:?}", texts(&s));
    assert!(!s.shell.no_picture());
    assert_eq!(s.shell.build().1, Rgba::CLEAR, "still see-through");
    assert!(!has(&s, "NO LIVE PICTURE"));
    assert_eq!(video_requests(&s, "rear"), 1);
    // Asked again: the note, no second request; the hint is gone.
    s.advance(s.t + 5_000);
    assert!(!has(&s, "hold: rear"), "{:?}", texts(&s));
    hold(&mut s, Key::K1);
    assert!(has(&s, "not available yet"));
    assert_eq!(video_requests(&s, "rear"), 1);
    // Aim offers no REAR key then.
    s.shell.push(Screen::Aim { rear: false });
    s.shell.render();
    assert!(!has(&s, "REAR"), "{:?}", texts(&s));

    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    s.fakes.borrow_mut().unsupported = vec!["front+rear", "front+rear-high"];
    recording(&mut s, "ok", 13.9);
    supervisor(
        &mut s,
        json!([{"name": "recorderd", "state": "running"}]),
        Some(60),
    );
    assert_eq!(s.fakes.borrow().video, VideoLayout::Front);
    assert!(!s.shell.no_picture());
    assert_eq!(s.shell.build().1, Rgba::CLEAR);
    let high = video_requests(&s, "front+rear-high");
    status(&mut s, json!({"gps": {"fix": "3d", "speed_mps": 0.0}}));
    s.advance(s.t + 4_000);
    assert_eq!(s.shell.mode(), Mode::Stopped);
    assert_eq!(s.fakes.borrow().video, VideoLayout::Front);
    assert_eq!(
        video_requests(&s, "front+rear-high"),
        high,
        "not asked again"
    );

    // The supervisor polls ask again for the picture shown (the display-stall check): an inset
    // refused there as `unsupported` falls back to the front as well, never "no picture".
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    recording(&mut s, "ok", 0.0);
    let services = json!([{"name": "recorderd", "state": "running"}]);
    supervisor(&mut s, services.clone(), Some(60));
    assert_eq!(s.fakes.borrow().video, VideoLayout::FrontRearHigh);
    s.fakes.borrow_mut().unsupported = vec!["front+rear", "front+rear-high"];
    supervisor(&mut s, services.clone(), Some(63));
    assert_eq!(s.fakes.borrow().video, VideoLayout::Front);
    assert!(!s.shell.no_picture());
    assert_eq!(s.shell.build().1, Rgba::CLEAR);
    supervisor(&mut s, services, Some(66));
    assert_eq!(s.fakes.borrow().video, VideoLayout::Front);
    assert!(!s.shell.no_picture());
}

/// The menu to *Paired phones* and its ALL key: the page that asks.
fn ask_forget_all(s: &mut Sim) {
    for k in [Key::K4, Key::K2, Key::K3, Key::K1, Key::K3] {
        press(s, k);
    }
    assert!(
        matches!(s.shell.screen(), Screen::Confirm(Confirm::ForgetAll)),
        "{:?}",
        texts(s)
    );
}

fn netd_runs(s: &mut Sim) {
    status(
        s,
        json!({"wifi": {"mode": "hotspot", "hotspot": {"ssid": "DTT-A800S-7F2C", "state": "up"}}}),
    );
}

/// The screen says that the Wi-Fi password changed only when camweb says so.
#[test]
fn forget_all_says_whether_the_wifi_password_changed() {
    let sim = || Sim::new(PixelFormat::Argb4444, Settings::default());
    let mut s = sim();
    netd_runs(&mut s);
    ask_forget_all(&mut s);
    assert!(has(&s, "The Wi-Fi password changes"), "{:?}", texts(&s));
    press(&mut s, Key::K4);
    assert!(has(&s, "The Wi-Fi password changed."), "{:?}", texts(&s));
    assert!(has(&s, "Pair each phone again."));

    let mut s = sim();
    netd_runs(&mut s);
    s.fakes.borrow_mut().rotates = false;
    ask_forget_all(&mut s);
    press(&mut s, Key::K4);
    assert!(sent(&s, "Camweb forget-all"));
    assert!(has(&s, "The Wi-Fi password did not change."));
    assert!(has(&s, "do Forget all again"));
    assert!(!has(&s, "password changed"), "{:?}", texts(&s));

    // The way to do it again is there with no phone left.
    press(&mut s, Key::K4);
    s.shell.stack.clear();
    s.fakes.borrow_mut().rotates = true;
    ask_forget_all(&mut s);
    press(&mut s, Key::K4);
    assert!(has(&s, "The Wi-Fi password changed."), "{:?}", texts(&s));
}

/// No answer at all: nothing is promised.
#[test]
fn forget_all_without_an_answer_does_not_say_it_is_done() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    netd_runs(&mut s);
    ask_forget_all(&mut s);
    s.fakes.borrow_mut().down.push(Service::Camweb);
    press(&mut s, Key::K4);
    assert!(has(&s, "Forget all did not finish."), "{:?}", texts(&s));
    assert!(has(&s, "The Wi-Fi password may not have changed."));
}

/// A slow answer: the screen says to wait, and a key pressed meanwhile does not close the page
/// with the answer, whichever way *Forget all* was asked for. A press after it does.
#[test]
fn keys_pressed_while_forget_all_waits_do_not_close_its_answer() {
    use crate::sim::FakeCtl;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// camweb takes 6 s; `shown` is what the panel showed meanwhile.
    struct Slow {
        fakes: FakeCtl,
        clock: Rc<Cell<u64>>,
        panel: Rc<RefCell<crate::sim::Panel>>,
        shown: Rc<RefCell<Vec<u8>>>,
    }
    impl Ctl for Slow {
        fn send(&mut self, to: Service, cmd: &str) -> io::Result<Value> {
            if cmd == "forget-all" {
                *self.shown.borrow_mut() = self.panel.borrow().fb.clone();
                self.clock.set(self.clock.get() + 6_000);
            }
            self.fakes.send(to, cmd)
        }
    }

    for hold in [false, true] {
        let st = Settings {
            forget_all_hold: true,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        netd_runs(&mut s);
        s.fakes.borrow_mut().rotates = false;
        if !hold {
            ask_forget_all(&mut s);
        }
        let clock = Rc::new(Cell::new(0));
        let shown = Rc::new(RefCell::new(Vec::new()));
        s.shell.ctl = Box::new(Slow {
            fakes: FakeCtl(s.fakes.clone()),
            clock: clock.clone(),
            panel: s.panel.clone(),
            shown: shown.clone(),
        });
        let c = clock.clone();
        s.shell.set_clock(move || c.get());
        let at = |ms: u64| Now {
            mono_ms: ms,
            unix_s: crate::sim::T0_UNIX + (ms / 1000) as i64,
        };
        let t = s.t + if hold { 10_000 } else { 100 };
        clock.set(t);
        if hold {
            s.shell.on_key(Key::K3, true, at(s.t));
            s.shell.on_timer(at(t));
            s.shell.on_key_at(Key::K3, false, t + 500, at(t + 6_010));
        } else {
            s.shell.on_key(Key::K4, true, at(s.t));
            s.shell.on_key(Key::K4, false, at(t));
        }
        assert!(sent(&s, "Camweb forget-all"));

        // Pressed during the wait, read after it; the last one is let go after the answer.
        let late = at(t + 6_020);
        for (key, down, up) in [
            (Key::K4, 1_000, 1_100),
            (Key::Power, 2_000, 2_100),
            (Key::K4, 5_900, 6_015),
        ] {
            s.shell.on_key_at(key, true, t + down, late);
            s.shell.on_key_at(key, false, t + up, late);
        }
        s.shell.on_timer(late);
        assert!(s.panel.borrow().on);
        assert!(
            has(&s, "The Wi-Fi password did not change."),
            "{:?}",
            texts(&s)
        );
        // The answer has been read.
        s.shell.on_key_at(Key::K4, true, t + 7_000, at(t + 7_000));
        s.shell.on_key_at(Key::K4, false, t + 7_100, at(t + 7_100));
        assert!(!matches!(s.shell.screen(), Screen::Message { .. }));
        assert!(!s.shell.stack.contains(&Screen::Wait));

        // While it waited the panel showed the page that says so.
        s.shell.push(Screen::Wait);
        s.shell.on_timer(at(t));
        assert!(has(&s, "PLEASE WAIT"), "{:?}", texts(&s));
        assert!(*shown.borrow() == s.panel.borrow().fb, "the wait page");
    }
}

/// Without netd nobody can change the password: the page that asks does not promise it.
#[test]
fn forget_all_promises_a_new_password_only_with_netd() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    netd_runs(&mut s);
    s.shell.forget("wifi");
    ask_forget_all(&mut s);
    assert!(has(&s, "Its password may not change"), "{:?}", texts(&s));
    assert!(!has(&s, "The Wi-Fi password changes"));

    // The hold (S10) says the same.
    s.shell.stack.clear();
    s.shell.hold_s = Some(3);
    assert!(has(&s, "Its password may not change"), "{:?}", texts(&s));
    netd_runs(&mut s);
    assert!(has(&s, "The Wi-Fi password changes"), "{:?}", texts(&s));
}

/// A password shown before is not shown again after it changed, here or from the app.
#[test]
fn the_wifi_page_shows_the_password_of_now() {
    let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
    netd_runs(&mut s);
    s.shell.push(Screen::Wifi {
        show_password: false,
    });
    press(&mut s, Key::K1);
    let old = s.fakes.borrow().passphrase.clone();
    assert!(has(&s, &old), "{:?}", texts(&s));
    press(&mut s, Key::K1);
    let new = "m9sdb-t2kfr-pc6xy-h4w8n";
    s.fakes.borrow_mut().passphrase = new.into();
    press(&mut s, Key::K1);
    assert!(has(&s, new), "{:?}", texts(&s));
    assert!(!has(&s, &old));
}
