//! Loop recording and the card: oldest-first deletion that never touches Event clips or open
//! files and keeps the 64 MB floor; a card holding only protected clips stops recording with
//! `loop_ok: false`; a slow card shows in `write_latency_ms`, `sd.state` and an event.
//!
//! The pass itself lists names and sizes no file (1,400 clip sets, freed bytes from the
//! card's free space). Beyond what the recording needs the loop works toward a reserve of
//! 5 % of the card, one clip set a pass; a card whose protected clips keep it short of the
//! reserve neither stops nor warns, and is not listed again until the next clip set. The
//! protected clips are sized after a change and otherwise once a minute.

mod common;

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use common::{mp4s, probe, tempdir};
use dtt_core::events::EventKind;
use recorderd::engine::{Command, Engine, Push};
use recorderd::hal::sim::SimStorage;
use recorderd::hal::{Space, Storage};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use recorderd::storage::{FLOOR_BYTES, files_sized_here, make_room, reserve_of, scan_names};
use serde_json::Value;

const MIB: u64 = 1 << 20;

/// A card that counts how often it is asked for its space (one `statvfs` on the camera).
struct Counting {
    card: SimStorage,
    asked: AtomicU64,
}

impl Storage for Counting {
    fn root(&self) -> &Path {
        self.card.root()
    }

    fn space(&self) -> io::Result<Space> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        self.card.space()
    }

    fn mounted(&self) -> bool {
        true
    }
}

/// A file of `bytes` that takes no room on the host (the simulated card counts lengths).
fn sparse(path: &Path, head: &[u8], bytes: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, head).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_len(bytes.max(head.len() as u64)).unwrap();
}

/// The base name of old clip set `index` in `folder` with type `code`, a minute apart.
fn old_base(code: &str, index: u32) -> String {
    format!(
        "{code}20261201-{:02}{:02}00-{index:06}",
        index / 60,
        index % 60
    )
}

/// One clip set as another recorder left it (the start-up check leaves it alone; from
/// `Normal` the loop may delete it, from `Event` nothing may): front and rear clip, the
/// low-resolution companion and a thumbnail, `bytes` in all.
fn old_set(sd: &Path, folder: &str, code: &str, index: u32, bytes: u64) -> String {
    // The head of a stock clip: `isom` `ftyp`, then `mdat`.
    let mut head = vec![0, 0, 0, 0x1c];
    head.extend_from_slice(b"ftypisom");
    head.extend_from_slice(&[0, 0, 2, 0]);
    head.extend_from_slice(b"isomiso2mp41");
    head.extend_from_slice(&[0, 0, 0, 16]);
    head.extend_from_slice(b"mdat");
    head.extend_from_slice(&[0x5a; 8]);
    let base = old_base(code, index);
    let dir = sd.join(folder);
    let (rear, low, thumb) = (bytes / 4, 4096, 10);
    sparse(
        &dir.join(format!("Front/{base}F.mp4")),
        &head,
        bytes - rear - low - thumb,
    );
    sparse(&dir.join(format!("Back/{base}B.mp4")), &head, rear);
    sparse(&dir.join(format!(".s_Front/{base}F.mp4")), &head, low);
    sparse(
        &dir.join(format!(".t_Front/{base}F.jpg")),
        &[0xff, 0xd8, 0xff, 0xd9],
        thumb,
    );
    format!("{folder}/{base}")
}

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

#[test]
fn a_loop_pass_lists_names_and_sizes_no_file() {
    let dir = tempdir("loop-names");
    let sd = dir.join("sd");
    // 1,400 clip sets of four files and 1 MiB each, and 10 MiB free.
    let ids: Vec<String> = (1..=1400)
        .map(|i| old_set(&sd, "Normal", "NO", i, MIB))
        .collect();
    let capacity = 1410 * MIB;
    let card = Counting {
        card: SimStorage::new(&sd, capacity),
        asked: AtomicU64::new(0),
    };
    let asked = || card.asked.load(Ordering::Relaxed);
    assert_eq!(card.space().unwrap().free_bytes, 10 * MIB);
    let (sized, asked0) = (files_sized_here(), asked());

    // 13.5 MiB wanted: four sets go, the oldest first, with every file of theirs.
    let out = make_room(&card, 13 * MIB + MIB / 2, false, &HashSet::new()).unwrap();
    assert_eq!(out.deleted, ids[..4], "oldest first");
    assert!(out.listed && out.ok && !out.exhausted, "{out:?}");
    assert_eq!(
        (out.for_reserve, out.reserve_blocked),
        (0, false),
        "{out:?}"
    );
    // What it freed is what the card says, not a sum of file sizes: no file was sized, and
    // the card was asked once before and once after each set.
    assert_eq!((out.freed, out.free_bytes), (4 * MIB, 14 * MIB), "{out:?}");
    assert_eq!(files_sized_here(), sized, "the pass sized a file");
    assert_eq!(asked() - asked0, 5);
    let left = scan_names(&sd);
    assert_eq!(left.len(), 1396);
    assert_eq!(left[0].id(), ids[4]);
    for folder in ["Front", "Back", ".s_Front", ".t_Front"] {
        let n = std::fs::read_dir(sd.join("Normal").join(folder))
            .unwrap()
            .count();
        assert_eq!(n, 1396, "{folder}");
    }

    // Enough free: the card is asked for its space and not listed.
    let asked1 = asked();
    let out = make_room(&card, 13 * MIB, false, &HashSet::new()).unwrap();
    assert!(!out.listed && out.ok && out.deleted.is_empty(), "{out:?}");
    assert_eq!(asked() - asked1, 1);

    // Toward the reserve (5 % of the card, 70.5 MiB): one set a pass, however far it is.
    assert_eq!(out.reserve_bytes, reserve_of(capacity));
    assert_eq!(out.reserve_bytes, capacity / 20);
    for k in 0..3 {
        let out = make_room(&card, 13 * MIB, true, &HashSet::new()).unwrap();
        assert_eq!(out.deleted, ids[4 + k..5 + k], "{out:?}");
        assert_eq!((out.for_reserve, out.freed), (1, MIB), "{out:?}");
        assert!(out.ok && !out.exhausted && !out.reserve_blocked, "{out:?}");
    }
    // Short of `need` and of the reserve: what `need` takes, and one set more.
    let out = make_room(&card, 19 * MIB, true, &HashSet::new()).unwrap();
    assert_eq!(out.deleted, ids[7..10], "{out:?}");
    assert_eq!((out.for_reserve, out.free_bytes), (1, 20 * MIB), "{out:?}");
    assert_eq!(files_sized_here(), sized, "a pass sized a file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_reserve_of_a_quota_is_a_twentieth_of_the_quota() {
    let dir = tempdir("loop-quota");
    let sd = dir.join("sd");
    let ids: Vec<String> = (1..=6)
        .map(|i| old_set(&sd, "Normal", "NO", i, 100 * MIB))
        .collect();
    // A 64 GiB card, of which the recorder may use 800 MiB: 600 are taken.
    let card = SimStorage::new(&sd, 64 << 30).with_quota(800 * MIB);
    let space = card.space().unwrap();
    assert_eq!(
        (space.total_bytes, space.free_bytes),
        (800 * MIB, 200 * MIB)
    );
    // 5 % of the quota is 40 MiB, below what the recording needs here: nothing to do.
    let out = make_room(&card, 150 * MIB, true, &HashSet::new()).unwrap();
    assert_eq!(out.reserve_bytes, 40 * MIB);
    assert!(!out.listed && out.deleted.is_empty() && out.ok, "{out:?}");
    // With a quota of 6 GiB it is 307.2 MiB, and the loop works toward that.
    card.raise_quota(6 << 30);
    sparse(&sd.join("Other/blob.bin"), &[], (6 << 30) - 800 * MIB);
    let out = make_room(&card, 150 * MIB, true, &HashSet::new()).unwrap();
    assert_eq!(out.reserve_bytes, (6 << 30) / 20);
    assert_eq!(out.deleted, ids[..1], "{out:?}");
    assert_eq!((out.for_reserve, out.free_bytes), (1, 300 * MIB), "{out:?}");
    let out = make_room(&card, 150 * MIB, true, &HashSet::new()).unwrap();
    assert_eq!(out.deleted, ids[1..2], "{out:?}");
    // The reserve is reached: no listing.
    let out = make_room(&card, 150 * MIB, true, &HashSet::new()).unwrap();
    assert!(!out.listed && out.deleted.is_empty(), "{out:?}");
    assert!(out.free_bytes >= out.reserve_bytes, "{out:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a run saw of the loop at one moment.
#[derive(Debug, Clone)]
struct Seen {
    at_s: u64,
    state: String,
    loop_ok: bool,
    passes: u64,
    listings: u64,
    deleted: u64,
    for_reserve: u64,
    waits: bool,
    reserve_bytes: u64,
    free_bytes: u64,
}

/// Runs `seconds` of recording on a prepared card and looks at the loop every 5 s (at 3 s,
/// 8 s and so on: between the loop's passes, which come with each clip set and every 10 s).
fn run_and_watch(
    spec: &recorderd::simulation::SimSpec,
    sd: &Path,
    data: &Path,
) -> (Engine, Vec<Seen>, Vec<Push>) {
    let env = recorderd::simulation::build(spec, sd, data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let mut hooks: Vec<Hook> = Vec::new();
    for t in (3..spec.seconds).step_by(5) {
        let seen = seen.clone();
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| {
                let st = status(e);
                let l = &e.pipeline_status()["loop"];
                let n = |k: &str| l[k].as_u64().unwrap();
                seen.lock().unwrap().push(Seen {
                    at_s: t,
                    state: st["recording"]["state"].as_str().unwrap().to_owned(),
                    loop_ok: st["sd"]["loop_ok"] == true,
                    passes: n("passes"),
                    listings: n("listings"),
                    deleted: n("deleted"),
                    for_reserve: n("deleted_for_reserve"),
                    waits: l["reserve_waits"] == true,
                    reserve_bytes: n("reserve_bytes"),
                    free_bytes: n("free_bytes"),
                });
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
    (engine, seen, events.try_iter().collect())
}

fn low_space(events: &[Push]) -> bool {
    events.iter().any(
        |p| matches!(p, Push::Event(EventKind::Storage { reason, .. }) if reason == "low_space"),
    )
}

#[test]
fn the_loop_works_toward_the_reserve_one_clip_set_a_pass() {
    let per_set = set_bytes();
    let dir = tempdir("loop-reserve");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    // A 16 GiB card: the reserve is 819.2 MiB, far above what the recording needs
    // (64 MiB and 1.5 clip sets). Six old clip sets, and other data up to 3.5 old sets
    // short of the reserve: four passes each delete one set, the fifth finds it reached.
    let capacity: u64 = 16 << 30;
    let reserve = capacity / 20;
    let old = (16 * MIB).max(4 * per_set);
    let ids: Vec<String> = (1..=6)
        .map(|i| old_set(&sd, "Normal", "NO", i, old))
        .collect();
    let free0 = reserve - old * 7 / 2;
    assert!(
        free0 > FLOOR_BYTES + 4 * per_set,
        "never short of what the recording needs"
    );
    sparse(&sd.join("Other/blob.bin"), &[], capacity - free0 - 6 * old);
    let mut spec = common::spec(75);
    spec.capacity = capacity;
    let (engine, seen, events) = run_and_watch(&spec, &sd, &data);

    for (k, s) in seen.iter().enumerate() {
        assert_eq!(s.state, "recording", "{s:?}");
        assert!(s.loop_ok, "{s:?}");
        assert_eq!(s.reserve_bytes, reserve, "{s:?}");
        // Every pass short of the reserve deleted one set, and none more than one.
        assert_eq!(s.deleted, s.passes.min(4), "{s:?}");
        assert_eq!(
            s.for_reserve, s.deleted,
            "all of them for the reserve: {s:?}"
        );
        assert!(!s.waits, "{s:?}");
        if k > 0 {
            let p = &seen[k - 1];
            assert!(s.deleted - p.deleted <= s.passes - p.passes, "{p:?} {s:?}");
        }
    }
    // The first pass came with the first clip set; a pass every 10 s after it.
    assert_eq!((seen[0].at_s, seen[0].deleted), (3, 1), "{:?}", seen[0]);
    let last = seen.last().unwrap();
    assert!(last.passes >= 7, "{last:?}");
    assert_eq!(last.deleted, 4, "{last:?}");
    // Reached: the later passes read the card's space and list nothing.
    assert_eq!(last.listings, 4, "{last:?}");
    assert!(last.free_bytes >= reserve, "{last:?}");
    assert_eq!(engine.counters.loop_deleted_for_reserve, 4);
    assert!(!low_space(&events), "no low_space event for the reserve");
    let left: Vec<String> = scan_names(&sd).iter().map(|s| s.id()).collect();
    assert_eq!(left[..2], ids[4..], "the oldest four went: {left:?}");
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    let passes = log
        .lines()
        .filter(|l| l.contains(r#""loop":true"#) && l.contains(r#""for_reserve":1"#))
        .count();
    assert_eq!(passes, 4, "one activity entry per deleting pass");
    for f in mp4s(&sd.join("Normal")) {
        if f.to_string_lossy().contains("20261218") {
            probe(&f);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn protected_clips_short_of_the_reserve_neither_stop_nor_warn_nor_list_every_pass() {
    let per_set = set_bytes();
    let dir = tempdir("loop-reserve-full");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    // The same card, but what fills it is protected: Event clips and other data. Free
    // space is above what the recording needs and well below the reserve, and stays there.
    let capacity: u64 = 16 << 30;
    let reserve = capacity / 20;
    let old = (16 * MIB).max(4 * per_set);
    let events_on_card: Vec<String> = (1..=6)
        .map(|i| old_set(&sd, "Event", "EV", i, old))
        .collect();
    let free0 = reserve - old * 7 / 2;
    assert!(free0 > FLOOR_BYTES + 4 * per_set);
    sparse(&sd.join("Other/blob.bin"), &[], capacity - free0 - 6 * old);
    let mut spec = common::spec(58);
    spec.capacity = capacity;
    let (engine, seen, events) = run_and_watch(&spec, &sd, &data);

    for s in &seen {
        // Nothing to delete for the reserve is no reason to stop or to warn.
        assert_eq!(s.state, "recording", "{s:?}");
        assert!(s.loop_ok, "{s:?}");
        assert_eq!((s.deleted, s.for_reserve), (0, 0), "{s:?}");
        // The pass that came with the clip set listed the card and found nothing; the
        // passes every 10 s since then have not listed it again.
        assert_eq!(s.listings, 1, "{s:?}");
        assert!(s.waits, "{s:?}");
        assert!(
            s.free_bytes < reserve && s.free_bytes > FLOOR_BYTES,
            "{s:?}"
        );
    }
    let last = seen.last().unwrap();
    assert!(last.passes >= 5, "a pass every 10 s: {last:?}");
    assert_eq!(engine.counters.loop_listings, 1);
    assert!(!low_space(&events), "no low_space event");
    assert_eq!(engine.counters.write_errors, 0);
    let left: Vec<String> = scan_names(&sd).iter().map(|s| s.id()).collect();
    assert_eq!(left[..6], events_on_card[..], "{left:?}");
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(!log.contains(r#""kind":"delete""#), "{log}");
    assert!(!log.contains(r#""reason":"sd_full""#), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_next_clip_set_looks_toward_the_reserve_again() {
    let per_set = set_bytes();
    let dir = tempdir("loop-reserve-next");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let capacity: u64 = 16 << 30;
    let reserve = capacity / 20;
    let old = (16 * MIB).max(4 * per_set);
    for i in 1..=6 {
        old_set(&sd, "Event", "EV", i, old);
    }
    let free0 = reserve - old * 7 / 2;
    sparse(&sd.join("Other/blob.bin"), &[], capacity - free0 - 6 * old);
    // Three clip sets (0, 60 and 120 s). Once the second has started the loop looks again;
    // the first set, closed by then or by the third set's start, is the only thing on the
    // card the loop may delete, and it goes for the reserve. Recording goes on throughout.
    let mut spec = common::spec(128);
    spec.capacity = capacity;
    let (engine, seen, events) = run_and_watch(&spec, &sd, &data);

    let at = |t: u64| seen.iter().find(|s| s.at_s == t).unwrap();
    for s in &seen {
        assert_eq!(s.state, "recording", "{s:?}");
        assert!(s.loop_ok, "{s:?}");
        assert!(s.deleted <= 1 && s.for_reserve == s.deleted, "{s:?}");
    }
    // The first set: one listing, and none in the passes every 10 s after it.
    let first = at(58);
    assert_eq!((first.listings, first.deleted), (1, 0), "{first:?}");
    assert!(first.waits && first.passes >= 6, "{first:?}");
    // The second set: looked again within one pass of its start (the pass that comes with
    // a set is left out when the one every 10 s is still on its way to the card writer).
    assert_eq!(at(73).listings, 2, "{:?}", at(73));
    // Whether the first set went then or with the third set, the passes in between that
    // found nothing did not list the card again.
    assert_eq!(at(118).listings, at(88).listings, "{:?}", at(118));
    assert!(at(118).passes >= at(88).passes + 3, "{:?}", at(118));
    let last = at(123);
    assert_eq!((last.deleted, last.for_reserve), (1, 1), "{last:?}");
    assert!(
        last.listings <= 4 && last.passes >= 12,
        "a listing with each set and one after a deletion, not one with each pass: {last:?}"
    );
    assert!(!low_space(&events));
    assert_eq!(engine.counters.write_errors, 0);
    let left: Vec<String> = scan_names(&sd).iter().map(|s| s.id()).collect();
    assert!(
        !left.iter().any(|i| i.ends_with("-000007")),
        "the first set of this run went: {left:?}"
    );
    assert!(left.iter().any(|i| i.ends_with("-000008")), "{left:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn protected_clips_are_sized_after_a_change_and_once_a_minute() {
    let dir = tempdir("loop-protected");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(140), &sd, &data).unwrap();
    let mut engine = env.engine;
    let seen: Arc<Mutex<Vec<(u64, u64, u64)>>> = Arc::default();
    let mut hooks: Vec<Hook> = Vec::new();
    // A status every second, as the phone asks.
    for t in 1..140u64 {
        let seen = seen.clone();
        hooks.push((
            t * 1_000_000,
            Box::new(move |e: &mut Engine| {
                if t == 80 {
                    let r = e.command(Command::Mark {
                        at: None,
                        pre_s: 5,
                        post_s: 10,
                        by: None,
                    });
                    assert_eq!(r["ok"], true, "{r}");
                }
                let st = status(e);
                let bytes = st["sd"]["protected_bytes"].as_u64().unwrap();
                seen.lock()
                    .unwrap()
                    .push((t, e.counters.protected_scans, bytes));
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
    let at = |t: u64| *seen.iter().find(|s| s.0 == t).unwrap();
    // Nothing protected and nothing changed: sized at the first status, then once a minute
    // (before S08, with the card work in line, each of the 139 statuses sized them).
    assert_eq!((at(1).1, at(2).2), (1, 0));
    assert_eq!(at(59).1, 1, "{:?}", at(59));
    assert_eq!(at(79).1, 2, "{:?}", at(79));
    // A mark protects the clip set: sized at once, and it shows (with the writer thread,
    // by the next status).
    assert_eq!(at(80).1, 3, "{:?}", at(80));
    let marked = at(82);
    assert!(marked.2 > 0, "{marked:?}");
    // Nothing more until the protected set closes at 120 s: then its final size, at once,
    // and again when its manifests are signed.
    assert_eq!(at(119).1, 3, "{:?}", at(119));
    let closed = at(124);
    assert!(closed.1 > 3 && closed.2 > marked.2, "{closed:?}");
    let last = at(139);
    assert!(last.1 <= 10, "sized {} times for 139 statuses", last.1);
    // What the card holds, give or take a manifest the hasher (which runs in real time,
    // as this run's clock does not) signed after the last status.
    let on_card = recorderd::storage::protected_bytes(&recorderd::storage::scan(&sd));
    assert!(last.2.abs_diff(on_card) < 64 << 10, "{last:?} {on_card}");
    let _ = std::fs::remove_dir_all(&dir);
}
