//! Settings changed while recording (car test, 20 Dec 2026): a picture change must not touch
//! an encoder or start a new clip set, and must never restart a camera; the temporal noise
//! filter waits for the next start; a bit-rate change still reaches the encoder.

mod common;

use common::tempdir;
use recorderd::engine::{Command, Engine, Input};
use recorderd::hal::{PmuEvent, StreamId};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::{Value, json};

fn patch(e: &mut Engine, v: Value) -> Value {
    let values = v.as_object().unwrap().clone();
    let r = e.command(Command::SettingsPatch { values, by: None });
    assert_eq!(r["ok"], true, "{r}");
    r
}

fn mp4s_in(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".mp4"))
        .collect();
    v.sort();
    v
}

#[test]
fn picture_changes_keep_the_clip_and_the_encoders() {
    let dir = tempdir("live-settings");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let spec = common::spec(50);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let encoder = env.encoder.clone();
    let mut engine = env.engine;
    // Engine::open: one tuning, then the heat policy's rates.
    let rates_at_open = encoder.rates.lock().unwrap().len();
    assert_eq!(encoder.tunes.lock().unwrap().len(), 1);

    let replies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let r2 = replies.clone();
    let hooks: Vec<Hook> = vec![
        (
            5_000_000,
            Box::new(|e: &mut Engine| {
                patch(e, json!({"contrast": 60}));
            }),
        ),
        (
            10_000_000,
            Box::new(|e: &mut Engine| {
                patch(e, json!({"ev_comp": 1, "ae_max_shutter_us": 20_000}));
            }),
        ),
        (
            15_000_000,
            Box::new(|e: &mut Engine| {
                patch(e, json!({"picture_preset": "night"}));
            }),
        ),
        (
            20_000_000,
            Box::new(move |e: &mut Engine| {
                r2.lock()
                    .unwrap()
                    .push(patch(e, json!({"denoise_temporal": 70})));
            }),
        ),
        (
            25_000_000,
            Box::new(|e: &mut Engine| {
                patch(e, json!({"picture_preset": "stock", "sharpness": 35}));
            }),
        ),
    ];
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            hooks,
            ..Default::default()
        },
    )
    .unwrap();

    // Each change reached the camera as a tuning; none touched an encoder's rate or restarted
    // a channel.
    assert_eq!(encoder.tunes.lock().unwrap().len(), 6);
    assert_eq!(encoder.rates.lock().unwrap().len(), rates_at_open);
    assert!(encoder.restarts.lock().unwrap().is_empty());
    // The noise filter is reported as applying at the next start.
    let r = &replies.lock().unwrap()[0];
    assert_eq!(r["applied"]["denoise_temporal"], "restart", "{r}");
    assert_eq!(r["applied"]["picture_preset"], "live", "{r}");

    // 50 s with 60 s clips: one set per camera, nothing split.
    engine.shutdown();
    assert_eq!(
        mp4s_in(&sd.join("Normal/Front")),
        ["NO20261218-090000-000001F.mp4"]
    );
    assert_eq!(
        mp4s_in(&sd.join("Normal/Back")),
        ["NO20261218-090000-000001B.mp4"]
    );
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(!log.contains(r#""kind":"fault""#), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_bit_rate_change_reaches_its_encoder_only() {
    let dir = tempdir("live-bitrate");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(1), &sd, &data).unwrap();
    let encoder = env.encoder.clone();
    let mut engine = env.engine;
    let before = encoder.rates.lock().unwrap().len();
    patch(&mut engine, json!({"contrast": 55}));
    assert_eq!(encoder.rates.lock().unwrap().len(), before);
    patch(&mut engine, json!({"rear_bitrate_mbps": 10}));
    let rates = encoder.rates.lock().unwrap().clone();
    assert!(rates.len() > before);
    assert!(
        rates[before..]
            .iter()
            .any(|(s, bps, _)| *s == StreamId::REAR_MAIN && *bps == 10_000_000),
        "{rates:?}"
    );
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the heat policy or parking keeps the rates down, a setting that writes an encoder's
/// rate control (the key-frame interval) must not leave the owner's bit rate there: the
/// lowered rates go out again after it. The same after a tuning that failed, whatever comes
/// next: the encoder control then writes everything again.
#[test]
fn a_setting_changed_while_hot_or_parked_keeps_the_lowered_rate() {
    let dir = tempdir("live-hot");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(1), &sd, &data).unwrap();
    let encoder = env.encoder.clone();
    let mut e = env.engine;
    // Rates for the front since the last call.
    let mut seen = 0;
    let mut front = || {
        let rates = encoder.rates.lock().unwrap();
        let new: Vec<u32> = rates[seen..]
            .iter()
            .filter(|(s, ..)| *s == StreamId::FRONT_MAIN)
            .map(|(_, bps, _)| *bps)
            .collect();
        seen = rates.len();
        new
    };
    e.handle(Input::Heat(1, 2));
    assert_eq!(front().last(), Some(&30_000_000));
    patch(&mut e, json!({"front_gop": 60}));
    assert_eq!(front(), [30_000_000]);
    *encoder.tune_fails.lock().unwrap() = Some(("sharpness".into(), "busy".into()));
    patch(&mut e, json!({"sharpness": 60}));
    front();
    patch(&mut e, json!({"sharpness": 55}));
    assert_eq!(front(), [30_000_000]);
    e.handle(Input::Heat(2, 0));
    e.handle(Input::Pmu(3, PmuEvent::ParkingStart));
    assert_eq!(front().last(), Some(&8_000_000));
    patch(&mut e, json!({"front_gop": 30}));
    assert_eq!(front(), [8_000_000]);
    // A setting of another kind writes no rate, and neither does one when it is cool.
    patch(&mut e, json!({"clip_length_s": 120}));
    e.handle(Input::Pmu(4, PmuEvent::ParkingEnd));
    assert_eq!(front().len(), 1);
    patch(&mut e, json!({"front_gop": 60}));
    assert!(front().is_empty());
    e.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
