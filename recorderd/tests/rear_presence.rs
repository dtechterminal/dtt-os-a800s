//! Rear camera presence (CAMERA-ISSUES R19, `crate::presence`): with no camera on the cable the
//! rear writes no clips and reports `absent`; unplugged, its clip closes and it comes back with
//! a new clip within about a second of the decoder's lock, while the front never stops.
//!
//! The decoder's status word is fed every 500 ms as the camera's poller does (hooks). The
//! simulated rear stream is a real picture, so the picture guard is off in these runs except
//! where a test is about it.

mod common;

use std::sync::{Arc, Mutex};

use common::{mp4s, probe, tempdir};
use dtt_core::events::EventKind;
use dtt_core::media::Camera;
use recorderd::engine::{Engine, Input, Push};
use recorderd::hal::StreamId;
use recorderd::presence::{PresenceConfig, Prompter, Rear};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

/// The guard off: the status alone decides.
fn status_only() -> PresenceConfig {
    PresenceConfig {
        picture_bytes_per_s: u64::MAX,
        ..PresenceConfig::default()
    }
}

/// Status reads every 500 ms from 0 to `end_s`: `status(t_ms)`.
fn signal(end_s: u64, status: impl Fn(u64) -> Option<u32> + 'static) -> Vec<Hook> {
    let status = Arc::new(status);
    (0..end_s * 2)
        .map(|k| {
            let t_ms = k * 500;
            let st = status.clone();
            (
                t_ms * 1000,
                Box::new(move |e: &mut Engine| e.handle(Input::RearSignal(t_ms * 1000, st(t_ms))))
                    as Box<dyn FnOnce(&mut Engine)>,
            )
        })
        .collect()
}

#[derive(Clone, Default)]
struct Said(Arc<Mutex<Vec<String>>>);

impl Prompter for Said {
    fn say(&mut self, id: &str) {
        self.0.lock().unwrap().push(id.to_owned());
    }
}

fn rear_state(e: &mut Engine) -> String {
    let st = serde_json::to_value(e.status()).unwrap();
    st.pointer("/cameras/rear/state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn names(dir: &std::path::Path) -> Vec<String> {
    mp4s(dir)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// The set part of a clip name (without the camera letter and extension).
fn set_of(name: &str) -> &str {
    &name[..name.len() - 5]
}

/// (second, `cameras.rear.state`, rear stills refused, presence) at a sample time.
type Seen = (u64, String, bool, Rear);

struct Run {
    sd: std::path::PathBuf,
    data: std::path::PathBuf,
    dir: std::path::PathBuf,
    engine: Engine,
    events: Vec<Push>,
    seen: Vec<Seen>,
    said: Vec<String>,
}

/// Runs `seconds` of simulation with `hooks`, sampling (rear state, stills refused, presence)
/// at `at_s`.
fn run(tag: &str, seconds: u64, cfg: PresenceConfig, mut hooks: Vec<Hook>, at_s: &[u64]) -> Run {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let spec = common::spec(seconds);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    engine.set_rear_presence(cfg);
    let said = Said::default();
    engine.set_prompter(Box::new(said.clone()));
    let events = engine.bus.subscribe();
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    for &t in at_s {
        let seen = seen.clone();
        hooks.push((
            t * 1_000_000 + 250_000,
            Box::new(move |e: &mut Engine| {
                let st = rear_state(e);
                let refused = e
                    .shared
                    .rear_absent
                    .load(std::sync::atomic::Ordering::Relaxed);
                let p = e.rear_presence();
                seen.lock().unwrap().push((t, st, refused, p));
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
    let said = said.0.lock().unwrap().clone();
    Run {
        sd,
        data,
        dir,
        engine,
        events: events.try_iter().collect(),
        seen,
        said,
    }
}

/// The camera unplugged at 20 s and plugged in again at 40 s (with a one-second glitch at
/// 10 s): the rear clip closes at 22 s, nothing rear is written while unplugged, the status
/// says `absent` and the stills are refused, and a new clip set starts about a second after
/// the camera is back. The front records throughout; no fault, no restart.
#[test]
fn unplugged_rear_closes_its_clip_and_comes_back_with_a_new_set() {
    let hooks = signal(60, |t| match t {
        10_000..11_000 => Some(1),
        20_000..40_000 => Some(1),
        _ => Some(2),
    });
    let r = run(
        "presence-unplug",
        60,
        status_only(),
        hooks,
        &[5, 12, 25, 35, 45, 55],
    );
    let at = |t: u64| r.seen.iter().find(|s| s.0 == t).cloned().unwrap();
    assert_eq!(at(5).1, "ok");
    assert_eq!(at(12).1, "ok", "a one-second glitch is not an unplug");
    for t in [25, 35] {
        assert_eq!(at(t).1, "absent", "{t} s");
        assert!(at(t).2, "rear stills refused at {t} s");
        assert_eq!(at(t).3, Rear::NotConnected);
    }
    for t in [45, 55] {
        assert_eq!(at(t).1, "ok", "{t} s");
        assert!(!at(t).2);
    }
    assert_eq!(r.said, ["rear_lost", "rear_back"]);

    // State pushes carried the change both ways; no error event, no fault, no restart.
    let rear_states: Vec<String> = r
        .events
        .iter()
        .filter_map(|p| match p {
            Push::State(s) => s
                .cameras
                .as_ref()
                .and_then(|c| c.rear.as_ref())
                .and_then(|c| c.state.clone()),
            _ => None,
        })
        .collect();
    let absent = rear_states.iter().position(|s| s == "absent");
    assert!(absent.is_some(), "{rear_states:?}");
    assert!(
        rear_states[absent.unwrap()..].iter().any(|s| s == "ok"),
        "{rear_states:?}"
    );
    assert!(
        !r.events
            .iter()
            .any(|p| matches!(p, Push::Event(EventKind::RecordingError { .. }))),
        "an unplugged camera is not a recording error"
    );
    assert_eq!(r.engine.counters.faults, 0);
    assert_eq!(r.engine.counters.restarts, 0);

    // Activity log: connected (first decision), not connected, connected.
    let log = std::fs::read_to_string(r.data.join("activity.jsonl")).unwrap();
    let states: Vec<&str> = log
        .lines()
        .filter(|l| l.contains(r#""kind":"camera""#))
        .map(|l| {
            if l.contains(r#""state":"not_connected""#) {
                "not_connected"
            } else {
                "connected"
            }
        })
        .collect();
    assert_eq!(states, ["connected", "not_connected", "connected"]);
    let key = r.engine.device_public_key();
    assert!(
        recorderd::activity::verify_file(&r.data.join("activity.jsonl"), Some(&key))
            .unwrap()
            .ok()
    );

    // Files: front in two sets (the reconnect started the second), rear one file per set.
    let front = names(&r.sd.join("Normal/Front"));
    let rear = names(&r.sd.join("Normal/Back"));
    assert_eq!(front.len(), 2, "{front:?}");
    assert_eq!(rear.len(), 2, "{rear:?}");
    assert_eq!(set_of(&front[0]), set_of(&rear[0]));
    assert_eq!(set_of(&front[1]), set_of(&rear[1]));
    // Rear frames from the decision at 1 s to the unplug decision at 22 s (30 fps), give or
    // take a key frame interval and the fragment in flight.
    let before = probe(&r.sd.join("Normal/Back").join(&rear[0]));
    assert!(
        (540..=650).contains(&before.video_frames),
        "{}",
        before.video_frames
    );
    // After: from about 41 s to the end (60 s).
    let after = probe(&r.sd.join("Normal/Back").join(&rear[1]));
    assert!(
        (480..=580).contains(&after.video_frames),
        "{}",
        after.video_frames
    );
    let front_total: u64 = front
        .iter()
        .map(|f| probe(&r.sd.join("Normal/Front").join(f)).video_frames)
        .sum();
    assert!(
        front_total >= 1750,
        "the front never stopped: {front_total}"
    );
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// No rear camera from the boot on (the bench): no rear clip at all, `absent` after the first
/// decision (5 s of polling), no prompt (a camera that was never there is not news), and the
/// front records as usual. Live view of the rear is published all the same, as before (the
/// decoder's picture; camweb refuses rear live view by the status): a viewer that joins while
/// the rear is absent has the cached GOP at once.
#[test]
fn no_rear_camera_writes_no_rear_clip() {
    let mut hooks = signal(30, |_| Some(1));
    // At 20.41 s frames 0 to 612 are published: 13 since the key frame 600, and the init.
    let joined: Arc<Mutex<Vec<usize>>> = Arc::default();
    let at_join = joined.clone();
    hooks.push((
        20_410_000,
        Box::new(move |e: &mut Engine| {
            let mut viewer = e.live.subscribe(Camera::Rear).unwrap();
            let mut n = 0;
            while viewer.try_recv().is_ok() {
                n += 1;
            }
            at_join.lock().unwrap().push(n);
        }),
    ));
    let r = run("presence-none", 30, status_only(), hooks, &[3, 8, 20]);
    assert_eq!(*joined.lock().unwrap(), [14]);
    let live = r.engine.pipeline_detail()["live"]["rear"].clone();
    assert_eq!(live["stream"], "rear_main", "{live}");
    assert_eq!(live["published"], 900, "30 s at 30 fps: {live}");
    let at = |t: u64| r.seen.iter().find(|s| s.0 == t).cloned().unwrap();
    assert_eq!(at(3).3, Rear::Unknown, "deciding");
    assert_eq!(at(8).1, "absent");
    assert_eq!(at(20).1, "absent");
    assert!(r.said.is_empty(), "{:?}", r.said);
    assert!(names(&r.sd.join("Normal/Back")).is_empty());
    assert_eq!(names(&r.sd.join("Normal/Front")).len(), 1);
    assert_eq!(r.engine.counters.faults, 0);
    let log = std::fs::read_to_string(r.data.join("activity.jsonl")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|l| l.contains(r#""kind":"camera""#) && l.contains("not_connected"))
            .count(),
        1
    );
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// A camera plugged in after a boot without one: the rear joins the open clip set at its next
/// key frame (it has no file there yet), so the front is not split.
#[test]
fn a_camera_plugged_in_later_joins_the_open_set() {
    let r = run(
        "presence-late",
        40,
        status_only(),
        signal(40, |t| if t < 15_000 { Some(1) } else { Some(2) }),
        &[10, 20],
    );
    assert_eq!(r.seen[0].1, "absent");
    assert_eq!(r.seen[1].1, "ok");
    assert_eq!(r.said, ["rear_back"]);
    let front = names(&r.sd.join("Normal/Front"));
    let rear = names(&r.sd.join("Normal/Back"));
    assert_eq!(front.len(), 1, "{front:?}");
    assert_eq!(rear.len(), 1, "{rear:?}");
    assert_eq!(set_of(&front[0]), set_of(&rear[0]));
    // From about 16 s to 40 s.
    let frames = probe(&r.sd.join("Normal/Back").join(&rear[0])).video_frames;
    assert!((660..=750).contains(&frames), "{frames}");
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// The guard: a decoder that never says 2 while the rear stream carries a picture (the case
/// the car test has to rule out) still records the rear.
#[test]
fn a_rear_picture_is_recorded_whatever_the_status() {
    let r = run(
        "presence-guard",
        20,
        PresenceConfig {
            // The simulation's small rear stream; the camera's default is 16 kB/s.
            picture_bytes_per_s: 1_000,
            ..PresenceConfig::default()
        },
        signal(20, |_| Some(1)),
        &[5, 15],
    );
    assert_eq!(r.seen[0].3, Rear::Connected);
    assert_eq!(r.seen[1].1, "ok");
    assert_eq!(names(&r.sd.join("Normal/Back")).len(), 1);
    let log = std::fs::read_to_string(r.data.join("activity.jsonl")).unwrap();
    assert!(log.contains(r#""by_picture":true"#));
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// Without any status read (no poller: the simulation's default, a backend without the call)
/// the rear records exactly as before.
#[test]
fn without_status_reads_the_rear_records_as_before() {
    let r = run("presence-off", 20, status_only(), Vec::new(), &[5]);
    assert_eq!(r.seen[0].1, "ok");
    assert_eq!(r.seen[0].3, Rear::Unknown);
    assert_eq!(names(&r.sd.join("Normal/Back")).len(), 1);
    for f in mp4s(&r.sd) {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// Rear stills (the app's picture, the socket's `still` op) are refused while no rear camera
/// is on the cable: camweb answers 503 `camera_unavailable`. The front's are not.
#[test]
fn rear_stills_are_refused_while_unplugged() {
    use recorderd::hal::JpegSize;
    use std::sync::atomic::Ordering;
    let dir = tempdir("presence-still");
    let env =
        recorderd::simulation::build(&common::spec(5), &dir.join("sd"), &dir.join("data")).unwrap();
    let engine = env.engine;
    let stills =
        recorderd::ipc::StillCache::new(engine.jpeg(), engine.clock(), engine.shared.clone());
    let rear = dtt_core::media::Camera::Rear;
    let front = dtt_core::media::Camera::Front;
    assert!(stills.get(rear, JpegSize::Small).is_ok());
    engine.shared.rear_absent.store(true, Ordering::Relaxed);
    let e = stills.get(rear, JpegSize::Small).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotConnected);
    assert!(stills.get(front, JpegSize::Small).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// With the card writer thread on (CAMERA-ISSUES R20), presence gating sits before the
/// writer's budget: an unplugged rear's frames use none of it and do not count as drops. The
/// budget here is 1 byte, so every frame reaching the budget of an open clip is dropped.
#[test]
fn an_unplugged_rear_is_not_counted_as_writer_drops() {
    let dir = tempdir("presence-budget");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(30);
    spec.writer_thread = true;
    spec.writer_bytes = 1;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    engine.set_rear_presence(status_only());
    let mut hooks = signal(30, |t| match t {
        10_000..25_000 => Some(1),
        _ => Some(2),
    });
    let seen: Arc<Mutex<Vec<(u64, u64, u64)>>> = Arc::default();
    for t in [8, 14, 24] {
        let seen = seen.clone();
        hooks.push((
            t * 1_000_000 + 250_000,
            Box::new(move |e: &mut Engine| {
                let p = &e.pipeline_status()["dropped"];
                let aus = |s: &str| p[s]["writer_aus"].as_u64().unwrap();
                seen.lock()
                    .unwrap()
                    .push((t, aus("rear_main"), aus("front_main")));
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
    let (rear8, rear14, rear24) = (seen[0].1, seen[1].1, seen[2].1);
    assert!(rear8 > 0, "a connected rear is budgeted: {seen:?}");
    // Unplugged at 10 s, decided about 2 s later: nothing more counted from then on.
    assert_eq!(rear24, rear14, "{seen:?}");
    assert!(
        seen[2].2 > seen[1].2,
        "the front is still budgeted: {seen:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the engine sees with `engine_batch_ms`: none of the frames of a rear that is not
/// recorded, and as the first one after the camera is back the key frame its new file
/// begins with. The time without a camera is no gap in the files, though no skipped frame
/// said so.
#[test]
fn a_rear_that_is_back_with_a_key_frame_follows_no_other_frame() {
    let dir = tempdir("rear-key");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(20), &sd, &data).unwrap();
    let mut e = env.engine;
    e.set_rear_presence(status_only());
    let mut rear = Vec::new();
    let mut front = Vec::new();
    for mut v in env.sources.video {
        let stream = v.info().stream;
        while let Some(au) = v.next_au().unwrap() {
            match stream {
                s if s == StreamId::REAR_MAIN => rear.push(au),
                s if s == StreamId::FRONT_MAIN => front.push(au),
                _ => {}
            }
        }
    }
    // The poller's reads from 0 to 5 s say 2, to 10 s 1, then 2 again.
    let (mut rear, mut next) = (rear.into_iter().peekable(), 0);
    for f in front {
        let t = f.pts_us;
        while next <= t {
            let on = !(5_000_000..10_000_000).contains(&next);
            e.handle(Input::RearSignal(next, Some(if on { 2 } else { 1 })));
            next += 500_000;
        }
        let begins = f.key;
        e.handle(Input::Video(f));
        while let Some(r) = rear.next_if(|r| r.pts_us <= t) {
            let rejoins = r.key && begins;
            let recorded = e.rear_presence() == Rear::Connected
                && (rejoins || e.ledger_status(true)["streams"]["rear_main"]["in_flight"] != 0);
            if recorded {
                e.handle(Input::Video(r));
            }
        }
    }
    let row = e.ledger_status(true)["streams"]["rear_main"].clone();
    e.shutdown();
    assert_eq!(mp4s(&sd.join("Normal/Back")).len(), 2, "{row}");
    assert_eq!(row["not_recorded"], 0, "every frame it was given: {row}");
    assert_eq!(row["file_pts"]["gaps"], 0, "{row}");
    let _ = std::fs::remove_dir_all(&dir);
}
