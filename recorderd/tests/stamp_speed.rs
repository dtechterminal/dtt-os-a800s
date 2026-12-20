//! The stamp's speed follows every GPS fix, not only the once-a-second overlay frame: the
//! engine hands the backend a new speed when the text the stamp shows changes, and nothing for
//! a fix that reads the same (the backend then redraws only the speed's cell).

mod common;

use common::tempdir;
use recorderd::engine::{Command, Engine, Input};
use serde_json::json;

fn nmea(body: &str) -> String {
    let s = body.bytes().fold(0u8, |a, b| a ^ b);
    format!("${body}*{s:02X}")
}

/// A valid RMC at `knots` (the fix's time does not matter here).
fn rmc(knots: f64) -> String {
    nmea(&format!(
        "GPRMC,090000.00,A,5231.2000,N,01324.3000,E,{knots:.3},90.0,181226,,,A"
    ))
}

fn patch(engine: &mut Engine, v: serde_json::Value) {
    let values = v.as_object().unwrap().clone();
    let r = engine.command(Command::SettingsPatch { values, by: None });
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn a_new_speed_posts_and_the_same_text_does_not() {
    let dir = tempdir("stamp-speed");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(4), &sd, &data).unwrap();
    let mut engine = env.engine;
    let speeds = env.encoder.speeds.clone();
    let mut t = 1_000_000;
    let mut fix = |e: &mut Engine, line: String| {
        t += 100_000;
        e.handle(Input::Gps(t, line));
    };
    // Speed off (the default): nothing is posted.
    fix(&mut engine, rmc(10.0));
    fix(&mut engine, rmc(20.0));
    assert!(speeds.lock().unwrap().is_empty());

    patch(&mut engine, json!({"burnin_speed": true}));
    let kn = |kmh: f64| kmh / 1.852;
    for (kmh, posts) in [
        // The first fix with the speed on, then the same text (40.2 and 39.6 read 40).
        (40.0, 1),
        (40.2, 1),
        (39.6, 1),
        // 41 km/h: a new text.
        (41.0, 2),
        (41.4, 2),
        (42.0, 3),
    ] {
        fix(&mut engine, rmc(kn(kmh)));
        assert_eq!(speeds.lock().unwrap().len(), posts, "{kmh} km/h");
    }
    // The posted value is the fix's speed in m/s.
    let last = speeds.lock().unwrap().last().copied().flatten().unwrap();
    assert!((last * 3.6 - 42.0).abs() < 0.01, "{last}");
    // Other sentences of the same fix post nothing.
    fix(
        &mut engine,
        nmea("GPGSA,A,3,01,02,03,04,05,06,07,08,09,,,,1.5,0.9,1.2"),
    );
    assert_eq!(speeds.lock().unwrap().len(), 3);
    // Losing the fix shows "--" at once (one post, without a speed).
    fix(&mut engine, nmea("GPRMC,090001.00,V,,,,,,,181226,,,N"));
    assert_eq!(speeds.lock().unwrap().last().copied(), Some(None));
    assert_eq!(speeds.lock().unwrap().len(), 4);
    // In mph the text changes at other speeds: 42 km/h is 26 mph, 42.5 still 26.
    patch(&mut engine, json!({"burnin_speed_unit": "mph"}));
    fix(&mut engine, rmc(kn(42.0)));
    fix(&mut engine, rmc(kn(42.5)));
    assert_eq!(speeds.lock().unwrap().len(), 5);
    engine.shutdown();
}
