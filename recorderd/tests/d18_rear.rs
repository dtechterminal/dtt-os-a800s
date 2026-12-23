//! D18: the rear camera never turns off on its own. Heat and parking lower bitrate and frame
//! rate on both channels; rear signal loss is a fault that is reported and recovered from;
//! only a whole-camera stop stops the rear, and then the front stops too.
//!
//! In reverse: while the front gives no frames, the rear leads its clip set and syncs its
//! file on its own count (S08: the front's fragments lead the syncs only while it records).
//! It does not wait for the front's silence to be called a fault: a quarter of a second
//! after the front's last frame the rear's file is synced, protected or not.
//!
//! These run on the merged runner (simulated time). That the rear's feed thread itself
//! outlives a channel whose reads fail, and delivers again after the restart, is checked on
//! the camera's path in `d18_rear_feed.rs` (a test binary of its own: the feed counters are
//! process-wide).

mod common;

use std::sync::{Arc, Mutex};

use common::{CardEvent, StepLog, mp4s, probe, tempdir};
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

/// What a run with the front sensor silent from 12 s to 30 s left behind.
struct FrontLost {
    /// The card writer's steps, the stop's own left out, with marks at 11, 17, 29 and 37 s.
    log: StepLog,
    /// `pipeline.writer.bursts` before the stop.
    counted: Value,
    /// Faults the engine called.
    faults: u64,
}

impl FrontLost {
    fn mark(&self, t: u64) -> usize {
        self.log
            .events
            .iter()
            .position(|e| *e == CardEvent::Mark(t))
            .unwrap()
    }
}

/// 45 s with the front sensor delivering nothing from 12 s to 30 s; with `impact_us`, an
/// impact then, which protects the clip set. Checks what holds either way: recording goes
/// on, the rear is never reported lost, the front's bursts sync the rear's file before the
/// loss and after it, the front writes nothing while it is lost, and every file plays.
fn front_lost(tag: &str, impact_us: Option<u64>) -> FrontLost {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(45);
    spec.front_gaps = vec![(12_000_000, 30_000_000)];
    spec.impacts = impact_us.map(|t| (t, 3.0)).into_iter().collect();
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let log: Arc<Mutex<StepLog>> = Arc::default();
    let l = log.clone();
    *env.storage.on_step.lock().unwrap() = Some(Box::new(move |step| l.lock().unwrap().step(step)));
    let mut engine = env.engine;
    let states: Arc<Mutex<Vec<(u64, States)>>> = Arc::default();
    let mut hooks: Vec<Hook> = Vec::new();
    for t in [11u64, 17, 29, 37] {
        let (log, states) = (log.clone(), states.clone());
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| {
                // Everything queued so far is on the card before the mark.
                e.writer_barrier();
                log.lock().unwrap().events.push(CardEvent::Mark(t));
                states.lock().unwrap().push((t, camera_states(e)));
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
    engine.writer_barrier();
    // Silent from 12 s: the fault is called at 14 s, and until frames come at 30 s the front
    // is restarted every 5 s. Both of its streams are silent, and a restart is the whole
    // front: one each time, not one per stream.
    let restarts = env.encoder.restarts.lock().unwrap().clone();
    assert!(
        (3..=4).contains(&restarts.len())
            && restarts
                .iter()
                .all(|s| s.camera == dtt_core::media::Camera::Front),
        "{restarts:?}"
    );
    let counted = engine.pipeline_status()["writer"]["bursts"].clone();
    // The stop's own flushes and closes are not part of what is checked here.
    let recorded = log.lock().unwrap().events.len();
    engine.shutdown();
    *env.storage.on_step.lock().unwrap() = None;
    let mut log = std::mem::take(&mut *log.lock().unwrap());
    log.events.truncate(recorded);
    let run = FrontLost {
        log,
        counted,
        faults: engine.counters.faults,
    };
    let (before, lost, back) = (
        &run.log.events[..run.mark(11)],
        &run.log.events[run.mark(17)..run.mark(29)],
        &run.log.events[run.mark(37)..],
    );

    // Recording went on throughout, and the rear was never reported lost.
    for (t, s) in states.lock().unwrap().iter() {
        assert_eq!((s.0.as_str(), s.2.as_str()), ("recording", "ok"), "{t} s");
    }
    // Before the loss and after it: the front's bursts sync the rear's file.
    for part in [before, back] {
        let bursts = StepLog::bursts(part);
        assert!(bursts.len() >= 3, "{bursts:?}");
        assert!(bursts.iter().all(|b| b.starts_with("FB")), "{bursts:?}");
        assert_eq!(StepLog::own_syncs(part, 'B'), Vec::<usize>::new());
    }
    // While it is lost (the fault is called 2 s into the silence) the front writes nothing.
    assert!(
        !lost.contains(&CardEvent::Written('F')) && !lost.contains(&CardEvent::Synced('F')),
        "{lost:?}"
    );
    // One fault, the front's; every file plays.
    assert_eq!(run.faults, 2, "front main and front low");
    for f in mp4s(&sd) {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&dir);
    run
}

/// How many fragments of the rear were written between the front's last fragment before
/// it fell silent and the first sync the rear made for itself (not in a burst of the
/// front's): what the rear had on the card and not synced, or was still to cut, when it
/// stopped waiting for the front.
fn rear_fragments_until_its_own_sync(run: &FrontLost) -> usize {
    let gone = &run.log.events[run.mark(11)..run.mark(17)];
    let own = *StepLog::own_syncs(gone, 'B')
        .first()
        .expect("a sync of the rear's own");
    let silent = gone[..own]
        .iter()
        .rposition(|e| *e == CardEvent::Written('F'))
        .expect("the front's last fragment before the loss");
    gone[silent..own]
        .iter()
        .filter(|e| **e == CardEvent::Written('B'))
        .count()
}

/// Until the loss the front's fragments lead the syncs of the clip set; while it is lost
/// the rear syncs every second fragment of its own; when it is back the front leads again.
/// The rear does not wait for the fault to be called: a quarter of a second into the
/// front's silence its file is synced, with never more than three fragments written and
/// unsynced (two that waited for the front's next burst, and one cut meanwhile). Before
/// the review of S08 it waited out its count and the grace: four.
#[test]
fn the_rear_syncs_on_its_own_count_while_the_front_is_lost() {
    let run = front_lost("d18-front-lost", None);
    let lost = &run.log.events[run.mark(17)..run.mark(29)];
    let own = StepLog::own_syncs(lost, 'B');
    assert!(own.len() >= 5, "{lost:?}");
    for pair in own.windows(2) {
        let written = lost[pair[0]..pair[1]]
            .iter()
            .filter(|e| **e == CardEvent::Written('B'))
            .count();
        assert_eq!(written, 2, "{lost:?}");
        assert_eq!(lost[pair[1] - 1], CardEvent::Written('B'), "{lost:?}");
    }
    // The silence before the fault: synced at once, one sync the engine asked for.
    assert_eq!(run.counted["leader_silent"], 1, "{}", run.counted);
    // Its fragment that ended as the front fell silent, and no second one after it: with
    // the grace it was three.
    assert_eq!(rear_fragments_until_its_own_sync(&run), 2);
    let most = run.log.most_unsynced('B');
    assert!(
        most < 2 + recorderd::clip::LED_GRACE,
        "{most} fragments of the rear written and not synced"
    );
    assert!(run.log.most_unsynced('F') <= 2);
    assert!(run.counted["n"].as_u64().unwrap() >= 15, "{}", run.counted);
}

/// The same with the clip set protected by an impact at 9 s, the case a rear Event clip is
/// for: the front goes silent with the impact and the power may follow. The rear's file is
/// synced a quarter of a second into the silence, and then with every fragment of its own.
/// It never has more than two fragments written and unsynced (one that waited for the
/// front's next burst, one cut meanwhile); before the review of S08 it had three, where it
/// had one before the bursts.
#[test]
fn a_protected_rear_clip_is_synced_at_once_when_the_front_falls_silent() {
    let run = front_lost("d18-front-lost-event", Some(9_000_000));
    // Protected before the loss: a burst with every fragment of the front.
    let before = &run.log.events[..run.mark(11)];
    assert!(before.contains(&CardEvent::JournalCreated), "{before:?}");
    // The silence: synced at once.
    assert_eq!(run.counted["leader_silent"], 1, "{}", run.counted);
    assert_eq!(rear_fragments_until_its_own_sync(&run), 2);
    let most = run.log.most_unsynced('B');
    assert!(
        most <= 2,
        "{most} fragments of the protected rear written and not synced"
    );
    // On its own count from there: every fragment, first alone and then, once the fault
    // is called, as the stream that leads.
    let gone = &run.log.events[run.mark(11)..run.mark(29)];
    let own = StepLog::own_syncs(gone, 'B');
    assert!(own.len() >= 12, "{gone:?}");
    for pair in own[1..].windows(2) {
        let written = gone[pair[0]..pair[1]]
            .iter()
            .filter(|e| **e == CardEvent::Written('B'))
            .count();
        assert_eq!(written, 1, "{gone:?}");
    }
}
