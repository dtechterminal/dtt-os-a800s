//! Loop recording and the card: oldest-first deletion that never touches Event clips or open
//! files and keeps the 64 MB floor; a card holding only protected clips stops recording with
//! `loop_ok: false`; a slow card shows in `write_latency_ms`, `sd.state` and an event.

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::{mp4s, probe, tempdir};
use dtt_core::events::EventKind;
use recorderd::engine::{Engine, Push};
use recorderd::hal::Storage;
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use recorderd::storage::FLOOR_BYTES;
use serde_json::Value;

/// Status once the card writer has caught up (with the writer thread on, loop passes and
/// latency samples arrive as its results).
fn status(e: &mut Engine) -> Value {
    e.writer_barrier();
    serde_json::to_value(e.status()).unwrap()
}

/// Bytes of one 60 s clip set at the test media's bit rate.
fn set_bytes() -> u64 {
    let dir = tempdir("loop-cal");
    let env = recorderd::simulation::build(&common::spec(61), &dir.join("sd"), &dir.join("data"))
        .unwrap();
    let mut engine = env.engine;
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    engine.shutdown();
    let set = recorderd::storage::scan(&dir.join("sd"))
        .into_iter()
        .next()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    set.bytes
}

#[test]
fn loop_deletes_oldest_normal_and_keeps_events() {
    let per_set = set_bytes();
    let dir = tempdir("loop");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(420);
    spec.capacity = FLOOR_BYTES + per_set * 4;
    spec.impacts = vec![(70_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let storage = env.storage.clone();
    let min_free: Arc<Mutex<u64>> = Arc::new(Mutex::new(u64::MAX));
    let mut hooks: Vec<Hook> = Vec::new();
    for t in (5..420).step_by(5) {
        let (storage, min_free) = (storage.clone(), min_free.clone());
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| {
                let free = storage.space().unwrap().free_bytes;
                let mut m = min_free.lock().unwrap();
                *m = (*m).min(free);
                let st = status(e);
                assert_eq!(st["recording"]["state"], "recording", "at {t} s: {st}");
                assert_eq!(st["sd"]["loop_ok"], true, "at {t} s");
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

    assert!(engine.counters.loop_deleted >= 2, "{:?}", engine.counters);
    assert!(
        *min_free.lock().unwrap() >= FLOOR_BYTES,
        "free space never went below the 64 MB floor"
    );
    let sets = recorderd::storage::scan(&sd);
    let ids: Vec<String> = sets.iter().map(|s| s.id()).collect();
    // The impact set survived; the first Normal set (older than it) was deleted first.
    assert!(
        ids.contains(&"Event/EV20261218-090100-000002".to_owned()),
        "{ids:?}"
    );
    assert!(!ids.iter().any(|i| i.ends_with("-000001")), "{ids:?}");
    // The newest sets are there.
    assert!(ids.iter().any(|i| i.ends_with("-000007")), "{ids:?}");
    for f in mp4s(&sd) {
        probe(&f);
    }
    // One activity entry per loop pass.
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(log.contains(r#""loop":true"#));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_protected_clips_left_stops_recording() {
    let dir = tempdir("loop-full");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    // A card already holding an Event clip and other data, with less than 64 MB free.
    let ev = sd.join("Event/Front/EV20261218-080000-000099F.mp4");
    std::fs::create_dir_all(ev.parent().unwrap()).unwrap();
    {
        // A real clip, so the boot recovery pass keeps it.
        let cal = tempdir("loop-full-src");
        let env =
            recorderd::simulation::build(&common::spec(3), &cal.join("sd"), &cal.join("data"))
                .unwrap();
        let mut e = env.engine;
        let (_tx, rx) = queue();
        run_merged(&mut e, &env.clock, env.sources, &rx, SimOptions::default()).unwrap();
        e.shutdown();
        std::fs::copy(
            cal.join("sd/Normal/Front/NO20261218-090000-000001F.mp4"),
            &ev,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&cal);
    }
    let ev_bytes = std::fs::read(&ev).unwrap();
    let other = sd.join("Other/blob.bin");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, vec![0u8; 8 << 20]).unwrap();
    let mut spec = common::spec(20);
    spec.capacity = recorderd::storage::dir_bytes(&sd) + FLOOR_BYTES - (4 << 20);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    let st = status(&mut engine);
    engine.shutdown();

    assert_ne!(st["recording"]["state"], "recording", "{st}");
    assert_eq!(st["sd"]["loop_ok"], false, "{st}");
    assert_eq!(st["sd"]["state"], "full", "{st}");
    assert_eq!(
        std::fs::read(&ev).unwrap(),
        ev_bytes,
        "the Event clip is untouched"
    );
    assert!(other.exists());
    assert!(mp4s(&sd.join("Normal")).is_empty(), "nothing recorded");
    let low = events.try_iter().any(|p| matches!(p, Push::Event(EventKind::Storage { ref reason, .. }) if reason == "low_space"));
    assert!(low, "low_space event");
    // The stop is in the activity log with its reason (CAMERA-ISSUES R17: never silent).
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    let stops: Vec<&str> = log
        .lines()
        .filter(|l| l.contains(r#""kind":"stop""#))
        .collect();
    assert!(
        stops
            .first()
            .is_some_and(|l| l.contains(r#""reason":"sd_full""#)),
        "{stops:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn slow_card_is_reported() {
    let dir = tempdir("slow");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(16), &sd, &data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let latency = env.storage.latency_ms.clone();
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (l1, l2) = (latency.clone(), latency.clone());
    let (s1, s2) = (seen.clone(), seen.clone());
    let hooks: Vec<Hook> = vec![
        (
            5_000_000,
            Box::new(move |e: &mut Engine| s1.lock().unwrap().push(status(e))),
        ),
        (
            8_000_000,
            Box::new(move |_e: &mut Engine| l1.store(250, Ordering::Relaxed)),
        ),
        (
            11_000_000,
            Box::new(move |e: &mut Engine| {
                // The writes queued during the slow patch are done slowly (a writer thread
                // runs behind the unpaced simulation).
                e.writer_barrier();
                l2.store(0, Ordering::Relaxed);
                s2.lock().unwrap().push(status(e));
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
    engine.shutdown();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0]["sd"]["state"], "ok", "{}", seen[0]);
    assert!(seen[0]["sd"]["write_latency_ms"].as_f64().unwrap() < 200.0);
    assert_eq!(seen[1]["sd"]["state"], "slow", "{}", seen[1]);
    assert!(
        seen[1]["sd"]["write_latency_ms"].as_f64().unwrap() >= 250.0,
        "{}",
        seen[1]
    );
    assert!(
        engine.shared.sd_slow.load(Ordering::Relaxed)
            || engine.shared.write_latency_us.load(Ordering::Relaxed) > 0
    );
    let slow = events.try_iter().any(|p| matches!(p, Push::Event(EventKind::Storage { ref reason, .. }) if reason == "slow_writes"));
    assert!(slow, "slow_writes event");
    // Recording carried on through the slow patch.
    assert_eq!(engine.counters.write_errors, 0);
    for f in mp4s(&sd) {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
