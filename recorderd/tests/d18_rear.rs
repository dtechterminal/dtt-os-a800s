//! D18: the rear camera never turns off on its own. Heat and parking lower bitrate and frame
//! rate on both channels; rear signal loss is a fault that is reported and recovered from;
//! only a whole-camera stop stops the rear, and then the front stops too.
//!
//! These run on the merged runner (simulated time). That the rear's feed thread itself
//! outlives a channel whose reads fail, and delivers again after the restart, is checked on
//! the camera's path in `d18_rear_feed.rs` (a test binary of its own: the feed counters are
//! process-wide).

mod common;

use std::sync::{Arc, Mutex};

use common::{mp4s, probe, tempdir};
use dtt_core::events::EventKind;
use recorderd::engine::{Command, Engine, Push};
use recorderd::hal::{PmuEvent, StreamId};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

/// `(recording.state, cameras.front.state, cameras.rear.state)`.
type States = (String, String, String);

fn camera_states(e: &mut Engine) -> States {
    let st = serde_json::to_value(e.status()).unwrap();
    let s = |p: &str| {
        st.pointer(p)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    (
        s("/recording/state"),
        s("/cameras/front/state"),
        s("/cameras/rear/state"),
    )
}

fn files(sd: &std::path::Path, cam: &str) -> Vec<String> {
    mp4s(&sd.join("Normal").join(cam))
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// The rear stream delivers nothing from 20 s to 32 s. recorderd keeps the front recording,
/// closes the rear file (complete and playable), reports the fault, restarts the channel
/// every 5 s, reports `no_signal`, and rejoins with a new clip set when frames return.
#[test]
fn rear_signal_loss_is_a_fault_that_recovers() {
    let dir = tempdir("d18-gap");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(50);
    spec.rear_gaps = vec![(20_000_000, 32_000_000)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let seen: Arc<Mutex<Vec<(u64, States)>>> = Arc::default();
    let mut hooks: Vec<Hook> = Vec::new();
    for t in [10u64, 25, 30, 40, 48] {
        let seen = seen.clone();
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| {
                seen.lock().unwrap().push((t, camera_states(e)));
            }),
        ));
    }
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
    engine.shutdown();

    let seen = seen.lock().unwrap().clone();
    let at = |t: u64| seen.iter().find(|s| s.0 == t).cloned().unwrap().1;
    let st = |r: &str, f: &str, b: &str| -> States { (r.into(), f.into(), b.into()) };
    assert_eq!(at(10), st("recording", "ok", "ok"));
    // During the loss: still recording, front fine, rear reported as a fault state.
    assert_eq!(at(25), st("recording", "ok", "no_signal"));
    assert_eq!(at(30), st("recording", "ok", "no_signal"));
    // After: both back.
    assert_eq!(at(40), st("recording", "ok", "ok"));
    assert_eq!(at(48), st("recording", "ok", "ok"));

    // Reported as an error event, once.
    let errors: Vec<String> = events
        .try_iter()
        .filter_map(|p| match p {
            Push::Event(EventKind::RecordingError { message }) => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("rear"), "{}", errors[0]);
    assert_eq!(engine.counters.faults, 1);

    // Restarted while lost (at 22 s, 27 s, 32 s at most), never switched off.
    let restarts = env.encoder.restarts.lock().unwrap().clone();
    assert!(
        restarts.len() >= 2 && restarts.iter().all(|s| *s == StreamId::REAR_MAIN),
        "{restarts:?}"
    );

    // Activity log has the loss and the recovery.
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(
        log.contains(r#""kind":"fault""#)
            && log.contains(r#""state":"lost""#)
            && log.contains(r#""state":"recovered""#)
    );
    let key = engine.device_public_key();
    assert!(
        recorderd::activity::verify_file(&data.join("activity.jsonl"), Some(&key))
            .unwrap()
            .ok()
    );

    // Files: the front never stopped; the rear has a file before the loss and one after.
    let front = files(&sd, "Front");
    let rear = files(&sd, "Back");
    assert_eq!(front.len(), 2, "front: {front:?}");
    assert_eq!(rear.len(), 2, "rear: {rear:?}");
    // The rear file after the loss belongs to the second set, like the front's.
    assert_eq!(
        &front[1][..front[1].len() - 5],
        &rear[1][..rear[1].len() - 5]
    );
    let rear_before = probe(&sd.join("Normal/Back").join(&rear[0]));
    // Rear frames up to the loss (20 s at 30 fps), give or take the fragment in flight.
    assert!(
        (540..=600).contains(&rear_before.video_frames),
        "{}",
        rear_before.video_frames
    );
    for f in mp4s(&sd) {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every heat step and parking: each rate change sets both channels, the rear keeps a
/// non-zero bitrate and at least 15 fps, and rear files keep coming.
#[test]
fn heat_and_parking_lower_both_channels_never_rear_off() {
    let dir = tempdir("d18-heat");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(60);
    spec.pmu = vec![
        (40_000_000, PmuEvent::AccOff),
        (40_000_000, PmuEvent::ParkingStart),
    ];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let mut hooks: Vec<Hook> = Vec::new();
    for (t, step) in [(5u64, 1u8), (12, 2), (20, 3), (30, 3), (50, 0)] {
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| {
                let r = e.command(Command::Heat { step });
                assert_eq!(r["ok"], true, "{r}");
            }),
        ));
    }
    let states: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
    for t in [25u64, 45, 58] {
        let s = states.clone();
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| s.lock().unwrap().push(camera_states(e))),
        ));
    }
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
    engine.shutdown();

    for s in states.lock().unwrap().iter() {
        assert_eq!(
            s,
            &("recording".to_owned(), "ok".to_owned(), "ok".to_owned())
        );
    }
    let rates = env.encoder.rates.lock().unwrap().clone();
    let front: Vec<_> = rates
        .iter()
        .filter(|r| r.0 == StreamId::FRONT_MAIN)
        .collect();
    let rear: Vec<_> = rates
        .iter()
        .filter(|r| r.0 == StreamId::REAR_MAIN)
        .collect();
    // Start, steps 1, 2, 3, parking, step 0 (repeat of 3 is a no-op).
    assert_eq!(front.len(), 6, "{rates:?}");
    assert_eq!(
        front.len(),
        rear.len(),
        "every change sets both channels: {rates:?}"
    );
    for r in &rear {
        assert!(r.1 > 0 && r.2 >= 15, "rear kept on: {r:?}");
    }
    // Heat lowered the rear too.
    assert!(rear.iter().any(|r| r.1 < rear[0].1));
    assert!(rear.iter().any(|r| r.2 < rear[0].2));
    assert_eq!(engine.counters.faults, 0);
    // Parking clips have a rear file.
    let parked_rear = mp4s(&sd.join("Parking/Back"));
    assert!(!parked_rear.is_empty(), "rear recorded in parking");
    assert_eq!(mp4s(&sd.join("Parking/Front")).len(), parked_rear.len());
    for f in mp4s(&sd) {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The owner stopping recording stops the whole camera (front and rear); starting resumes
/// both. No socket command or setting turns the rear off alone.
#[test]
fn only_a_whole_camera_stop_stops_the_rear() {
    let dir = tempdir("d18-stop");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let spec = common::spec(30);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let states: Arc<Mutex<Vec<(u64, States)>>> = Arc::default();
    let mut hooks: Vec<Hook> = vec![
        (
            8_000_000,
            Box::new(|e: &mut Engine| {
                let r = e.command(Command::Action {
                    name: "record_stop".into(),
                    by: Some("owner".into()),
                });
                assert_eq!(r["ok"], true, "{r}");
            }),
        ),
        (
            16_000_000,
            Box::new(|e: &mut Engine| {
                let r = e.command(Command::Action {
                    name: "record_start".into(),
                    by: Some("owner".into()),
                });
                assert_eq!(r["ok"], true, "{r}");
            }),
        ),
    ];
    for t in [12u64, 24] {
        let s = states.clone();
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| s.lock().unwrap().push((t, camera_states(e)))),
        ));
    }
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

    // The only settings that name the rear camera are tuning ones (bit rate with a floor,
    // rate control, key-frame interval, mirror): none can switch it off, and a patch that
    // tries is refused.
    let schema = recorderd::settings::schema();
    let rear: Vec<&Value> = schema
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s.to_string().to_lowercase().contains("rear"))
        .collect();
    let ids: Vec<&str> = rear.iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "rear_bitrate_mbps",
            "rear_rate_control",
            "rear_gop",
            "rear_mirror"
        ],
        "{schema}"
    );
    assert!(rear[0]["min"].as_i64().unwrap() >= 2, "{schema}");
    let mut values = serde_json::Map::new();
    values.insert("rear_enabled".into(), Value::Bool(false));
    let r = engine.command(Command::SettingsPatch { values, by: None });
    assert_eq!(r["error"]["code"], "unknown_setting", "{r}");
    engine.shutdown();

    let states = states.lock().unwrap().clone();
    // While stopped nothing records and no fault is raised for the rear.
    assert_eq!(states[0].1.0, "stopped");
    assert_eq!(
        states[1].1,
        ("recording".to_owned(), "ok".to_owned(), "ok".to_owned())
    );
    assert_eq!(engine.counters.faults, 0);
    let front = files(&sd, "Front");
    let rear = files(&sd, "Back");
    assert_eq!(front.len(), 2, "{front:?}");
    assert_eq!(rear.len(), 2, "{rear:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
