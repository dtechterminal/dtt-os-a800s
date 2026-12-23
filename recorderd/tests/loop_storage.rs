//! Loop recording and the card: oldest-first deletion that never touches Event clips or open
//! files and keeps the 64 MB floor; a card holding only protected clips stops recording with
//! `loop_ok: false`; a slow card shows in `write_latency_ms`, `sd.state` and an event.
//!
//! The pass itself lists names and sizes no file (1,400 clip sets, freed bytes from the
//! card's free space), and reads a file's first bytes only for a `Parking` or `Lapse` set,
//! where ownership decides. Beyond what the recording needs the loop works toward a reserve
//! of 5 % of the card, one clip set a pass, and only while ten minutes of closed loop
//! footage stay behind: a card whose protected clips keep it short of the reserve neither
//! stops nor warns, keeps its last loop clip sets, says once that it is held short, and is
//! not listed again until the next clip set. The protected clips are sized after a change
//! and otherwise once a minute.

mod common;

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use common::{mp4s, probe, tempdir, tempdir_in_ram};
use dtt_core::events::EventKind;
use recorderd::engine::{Command, Engine, Input, Push};
use recorderd::hal::sim::SimStorage;
use recorderd::hal::{PmuEvent, Space, Storage};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use recorderd::storage::{
    FLOOR_BYTES, files_sized_here, heads_read_here, make_room, reserve_keeps, reserve_of,
    scan_names,
};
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
/// `Normal` the loop may delete it, from `Event` nothing may, and from `Parking` and `Lapse`
/// it may not either): front and rear clip, the low-resolution companion and a thumbnail,
/// `bytes` in all.
fn old_set(sd: &Path, folder: &str, code: &str, index: u32, bytes: u64) -> String {
    // The head of a stock clip: `isom` `ftyp`, then `mdat`.
    let mut head = vec![0, 0, 0, 0x1c];
    head.extend_from_slice(b"ftypisom");
    head.extend_from_slice(&[0, 0, 2, 0]);
    head.extend_from_slice(b"isomiso2mp41");
    head.extend_from_slice(&[0, 0, 0, 16]);
    head.extend_from_slice(b"mdat");
    head.extend_from_slice(&[0x5a; 8]);
    set_with_head(sd, folder, code, index, bytes, &head)
}

/// The same four files as recorderd's own: each clip starts with recorderd's `ftyp`, which
/// is all the loop reads of it. (No engine opens on these cards: they are not whole clips.)
fn own_set(sd: &Path, folder: &str, code: &str, index: u32, bytes: u64) -> String {
    let head = recorderd::mp4::write::ftyp();
    set_with_head(sd, folder, code, index, bytes, &head)
}

fn set_with_head(
    sd: &Path,
    folder: &str,
    code: &str,
    index: u32,
    bytes: u64,
    head: &[u8],
) -> String {
    let base = old_base(code, index);
    let dir = sd.join(folder);
    let (rear, low, thumb) = (bytes / 4, 4096, 10);
    sparse(
        &dir.join(format!("Front/{base}F.mp4")),
        head,
        bytes - rear - low - thumb,
    );
    sparse(&dir.join(format!("Back/{base}B.mp4")), head, rear);
    sparse(&dir.join(format!(".s_Front/{base}F.mp4")), head, low);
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
    let begun = mp4s(&sd.join("Normal/Front"));
    if recorderd::simulation::writer_thread_from_env() {
        // The first clip set may be begun while the card writer still reads the card.
        assert!(begun.len() <= 1, "{begun:?}");
    } else {
        assert!(begun.is_empty(), "nothing recorded: {begun:?}");
    }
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
    // The slow card is the test's 250 ms a write, never the host's disk.
    let dir = tempdir_in_ram("slow");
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
    assert!(
        seen[0]["sd"]["write_latency_ms"].as_f64().unwrap() < 200.0,
        "{}",
        seen[0]
    );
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
    // Counted where a run can read it afterwards, beside the share and the line it is
    // judged against.
    let busy = &engine.pipeline_status()["writer"]["busy"];
    assert!(
        busy["slow_reports"].as_u64().is_some_and(|n| n >= 1),
        "{busy}"
    );
    assert_eq!(
        busy["slow_above"],
        recorderd::storage::busy_slow(common::spec(1).writeback),
        "{busy}"
    );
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
    // Older than everything in the loop folder: three stock `Parking` sets and a stock
    // `Lapse` set (never the loop's to delete), two `Parking` sets of recorderd's own
    // (the loop's), two `Event` sets. Then 1,400 clip sets in `Normal`. Four files and
    // 1 MiB each, and 10 MiB free.
    for i in 1..=3 {
        old_set(&sd, "Parking", "PA", i, MIB);
    }
    let own_parking: Vec<String> = (4..=5)
        .map(|i| own_set(&sd, "Parking", "PA", i, MIB))
        .collect();
    old_set(&sd, "Lapse", "TL", 6, MIB);
    for i in 7..=8 {
        own_set(&sd, "Event", "EV", i, MIB);
    }
    let ids: Vec<String> = (11..=1410)
        .map(|i| old_set(&sd, "Normal", "NO", i, MIB))
        .collect();
    let capacity = 1418 * MIB;
    let card = Counting {
        card: SimStorage::new(&sd, capacity),
        asked: AtomicU64::new(0),
    };
    let asked = || card.asked.load(Ordering::Relaxed);
    assert_eq!(card.space().unwrap().free_bytes, 10 * MIB);
    let (sized, heads, asked0) = (files_sized_here(), heads_read_here(), asked());

    // 13.5 MiB wanted: four sets go, the oldest the loop may delete first, with every file
    // of theirs: recorderd's own two in `Parking`, then two from `Normal`.
    let out = make_room(&card, 13 * MIB + MIB / 2, None, &HashSet::new()).unwrap();
    let gone: Vec<String> = own_parking.iter().chain(&ids[..2]).cloned().collect();
    assert_eq!(out.deleted, gone, "oldest first");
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
    // A file was opened only where ownership decides: one clip of each stock `Parking`
    // and `Lapse` set (the first that is not recorderd's settles it), all three clips of
    // each of recorderd's own. None of the 1,400 sets in `Normal`.
    assert_eq!(heads_read_here() - heads, 3 + 2 * 3 + 1);
    let left = scan_names(&sd);
    assert_eq!(left.len(), 1404);
    let left_normal: Vec<String> = left
        .iter()
        .filter(|s| s.id().starts_with("Normal/"))
        .map(|s| s.id())
        .collect();
    assert_eq!(left_normal[0], ids[2]);
    for folder in ["Front", "Back", ".s_Front", ".t_Front"] {
        let n = std::fs::read_dir(sd.join("Normal").join(folder))
            .unwrap()
            .count();
        assert_eq!(n, 1398, "{folder}");
    }
    // The stock `Parking` and `Lapse` sets and the `Event` sets are all there.
    for (kept, n) in [("Parking/PA", 3), ("Lapse/TL", 1), ("Event/EV", 2)] {
        let there = left.iter().filter(|s| s.id().starts_with(kept)).count();
        assert_eq!(there, n, "{kept}");
    }

    // Enough free: the card is asked for its space and not listed, and no file is opened.
    let (asked1, heads1) = (asked(), heads_read_here());
    let out = make_room(&card, 13 * MIB, None, &HashSet::new()).unwrap();
    assert!(!out.listed && out.ok && out.deleted.is_empty(), "{out:?}");
    assert_eq!(asked() - asked1, 1);
    assert_eq!(heads_read_here(), heads1);

    // Toward the reserve (5 % of the card, 70.9 MiB): one set a pass, however far it is.
    // 1,398 closed sets are far more than the ten it leaves, and they are counted by name:
    // the only files opened are those of the four stock sets older than the set that goes.
    assert_eq!(out.reserve_bytes, reserve_of(capacity));
    assert_eq!(out.reserve_bytes, capacity / 20);
    for k in 0..3 {
        let heads = heads_read_here();
        let out = make_room(&card, 13 * MIB, Some(10), &HashSet::new()).unwrap();
        assert_eq!(out.deleted, ids[2 + k..3 + k], "{out:?}");
        assert_eq!((out.for_reserve, out.freed), (1, MIB), "{out:?}");
        assert!(out.ok && !out.exhausted && !out.reserve_blocked, "{out:?}");
        assert_eq!(heads_read_here() - heads, 4, "pass {k}");
    }
    // Short of `need` and of the reserve: what `need` takes, and one set more.
    let out = make_room(&card, 19 * MIB, Some(10), &HashSet::new()).unwrap();
    assert_eq!(out.deleted, ids[5..8], "{out:?}");
    assert_eq!((out.for_reserve, out.free_bytes), (1, 20 * MIB), "{out:?}");
    assert_eq!(files_sized_here(), sized, "a pass sized a file");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The reserve never takes the loop's last clip sets: a deletion for it must leave `keep`
/// closed loop sets on the card. What the recording needs is not held by that.
#[test]
fn a_deletion_for_the_reserve_leaves_the_newest_loop_sets() {
    let dir = tempdir("loop-keep");
    let sd = dir.join("sd");
    // A 4 GiB card (reserve 204.8 MiB) filled by other data: 12 clip sets of 1 MiB in
    // `Normal`, and 100 MiB free.
    let ids: Vec<String> = (1..=12)
        .map(|i| old_set(&sd, "Normal", "NO", i, MIB))
        .collect();
    let capacity: u64 = 4 << 30;
    sparse(&sd.join("Other/blob.bin"), &[], capacity - 112 * MIB);
    let card = SimStorage::new(&sd, capacity);
    assert_eq!(card.space().unwrap().free_bytes, 100 * MIB);
    let none = HashSet::new();
    let (sized, heads) = (files_sized_here(), heads_read_here());

    // Twelve closed sets, ten to leave: the oldest goes, and the next pass may delete again.
    let out = make_room(&card, 50 * MIB, Some(10), &none).unwrap();
    assert_eq!(out.deleted, ids[..1], "{out:?}");
    assert_eq!(
        (out.for_reserve, out.reserve_blocked),
        (1, false),
        "{out:?}"
    );
    // Eleven: one more goes, and the pass says that this was the last for now.
    let out = make_room(&card, 50 * MIB, Some(10), &none).unwrap();
    assert_eq!(out.deleted, ids[1..2], "{out:?}");
    assert_eq!((out.for_reserve, out.reserve_blocked), (1, true), "{out:?}");
    assert_eq!(out.loop_sets, 10, "{out:?}");
    // Ten: nothing goes, however short of the reserve the card is. It is no shortage:
    // `need` is free.
    for _ in 0..3 {
        let out = make_room(&card, 50 * MIB, Some(10), &none).unwrap();
        assert!(out.listed && out.deleted.is_empty(), "{out:?}");
        assert!(out.reserve_blocked && out.ok && !out.exhausted, "{out:?}");
        assert_eq!((out.for_reserve, out.loop_sets), (0, 10), "{out:?}");
        assert_eq!(out.free_bytes, 102 * MIB, "{out:?}");
    }
    assert_eq!(scan_names(&sd).len(), 10);
    // A set with a file open is not closed footage: with the newest set being written,
    // nine are closed and eleven would have to be for one to go. (At eleven on the card:)
    let newest = own_set(&sd, "Normal", "NO", 13, MIB);
    let open: HashSet<String> = [format!("Normal/Front/{}F.mp4", old_base("NO", 13))].into();
    let out = make_room(&card, 50 * MIB, Some(10), &open).unwrap();
    assert!(out.deleted.is_empty() && out.reserve_blocked, "{out:?}");
    assert_eq!(out.loop_sets, 10, "{out:?}");
    // Closed, it counts, and the oldest goes for it.
    let out = make_room(&card, 50 * MIB, Some(10), &none).unwrap();
    assert_eq!(out.deleted, ids[2..3], "{out:?}");
    assert!(out.reserve_blocked, "{out:?}");
    // All of this by name: no file sized, none opened (every set is in `Normal`).
    assert_eq!(files_sized_here(), sized);
    assert_eq!(heads_read_here(), heads);

    // What the recording needs is not held back by the sets the reserve leaves: 3.5 MiB
    // more than is free takes the four oldest, and leaves six.
    let free = card.space().unwrap().free_bytes;
    let out = make_room(&card, free + 3 * MIB + MIB / 2, Some(10), &none).unwrap();
    assert_eq!(out.deleted, ids[3..7], "{out:?}");
    assert!(out.ok && out.for_reserve == 0, "{out:?}");
    assert!(out.reserve_blocked && out.loop_sets == 6, "{out:?}");
    let left: Vec<String> = scan_names(&sd).iter().map(|s| s.id()).collect();
    assert_eq!(left[..5], ids[7..], "{left:?}");
    assert_eq!(left[5], newest);

    // The count is in clip sets of the length in use: ten minutes of them.
    assert_eq!(
        [60u64, 120, 180].map(|s| reserve_keeps(s * 1_000_000)),
        [10, 5, 4]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Closed loop sets are recorderd's own in `Parking` and `Lapse` too, and another
/// recorder's there are not: those the loop may not delete, so they are no footage it
/// could lose. Their headers are read only when the sets in `Normal` are too few to
/// decide, the newest first.
#[test]
fn the_sets_the_reserve_leaves_are_counted_among_those_the_loop_may_delete() {
    let dir = tempdir("loop-keep-own");
    let sd = dir.join("sd");
    // Oldest: five stock `Parking` sets. Then eight sets in `Normal`. Newest: three
    // `Parking` sets of recorderd's own (the car was parked last).
    for i in 1..=5 {
        old_set(&sd, "Parking", "PA", i, MIB);
    }
    let normal: Vec<String> = (6..=13)
        .map(|i| old_set(&sd, "Normal", "NO", i, MIB))
        .collect();
    for i in 14..=16 {
        own_set(&sd, "Parking", "PA", i, MIB);
    }
    let capacity: u64 = 4 << 30;
    sparse(&sd.join("Other/blob.bin"), &[], capacity - 116 * MIB);
    let card = SimStorage::new(&sd, capacity);
    assert_eq!(card.space().unwrap().free_bytes, 100 * MIB);
    let none = HashSet::new();

    // Sixteen loop sets by name, eleven the loop may delete: the oldest of those goes,
    // and ten are left, so that was the last.
    let heads = heads_read_here();
    let out = make_room(&card, 50 * MIB, Some(10), &none).unwrap();
    assert_eq!(out.deleted, normal[..1], "{out:?}");
    assert!(out.reserve_blocked && out.loop_sets == 10, "{out:?}");
    // Opened: one clip of each stock set to pass it over (5), then, the seven behind it in
    // `Normal` being too few to decide, the three clips of each of recorderd's own three.
    assert_eq!(heads_read_here() - heads, 5 + 3 * 3);
    // Ten: the stock sets do not make up for the eleventh.
    let out = make_room(&card, 50 * MIB, Some(10), &none).unwrap();
    assert!(out.deleted.is_empty() && out.reserve_blocked, "{out:?}");
    assert_eq!(out.loop_sets, 10, "{out:?}");
    // With eleven sets in `Normal` behind the one that goes, no header says anything the
    // names do not.
    for i in 17..=21 {
        old_set(&sd, "Normal", "NO", i, MIB);
    }
    let heads = heads_read_here();
    let out = make_room(&card, 50 * MIB, Some(10), &none).unwrap();
    assert_eq!(out.deleted, normal[1..2], "{out:?}");
    assert!(!out.reserve_blocked, "{out:?}");
    assert_eq!(heads_read_here() - heads, 5, "the stock sets older than it");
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
    let out = make_room(&card, 150 * MIB, Some(2), &HashSet::new()).unwrap();
    assert_eq!(out.reserve_bytes, 40 * MIB);
    assert!(!out.listed && out.deleted.is_empty() && out.ok, "{out:?}");
    // With a quota of 6 GiB it is 307.2 MiB, and the loop works toward that.
    card.raise_quota(6 << 30);
    sparse(&sd.join("Other/blob.bin"), &[], (6 << 30) - 800 * MIB);
    let out = make_room(&card, 150 * MIB, Some(2), &HashSet::new()).unwrap();
    assert_eq!(out.reserve_bytes, (6 << 30) / 20);
    assert_eq!(out.deleted, ids[..1], "{out:?}");
    assert_eq!((out.for_reserve, out.free_bytes), (1, 300 * MIB), "{out:?}");
    let out = make_room(&card, 150 * MIB, Some(2), &HashSet::new()).unwrap();
    assert_eq!(out.deleted, ids[1..2], "{out:?}");
    // The reserve is reached: no listing.
    let out = make_room(&card, 150 * MIB, Some(2), &HashSet::new()).unwrap();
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
    held: bool,
    loop_sets: u64,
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
                    held: l["reserve_held"] == true,
                    loop_sets: n("loop_sets"),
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

/// The activity entries that say the card is held short of its reserve.
fn held_entries(data: &Path) -> Vec<Value> {
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    log.lines()
        .filter(|l| l.contains(r#""kind":"loop""#))
        .map(|l| serde_json::from_str(l.split_once(' ').unwrap().1).unwrap())
        .collect()
}

#[test]
fn the_loop_works_toward_the_reserve_one_clip_set_a_pass() {
    let per_set = set_bytes();
    let dir = tempdir("loop-reserve");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    // A 16 GiB card: the reserve is 819.2 MiB, far above what the recording needs
    // (64 MiB and 1.5 clip sets). Sixteen old clip sets, so the ten the reserve leaves
    // are never in question, and other data up to 3.5 old sets short of the reserve: four
    // passes each delete one set, the fifth finds it reached.
    let capacity: u64 = 16 << 30;
    let reserve = capacity / 20;
    let old = (16 * MIB).max(4 * per_set);
    let ids: Vec<String> = (1..=16)
        .map(|i| old_set(&sd, "Normal", "NO", i, old))
        .collect();
    let free0 = reserve - old * 7 / 2;
    assert!(
        free0 > FLOOR_BYTES + 4 * per_set,
        "never short of what the recording needs"
    );
    sparse(&sd.join("Other/blob.bin"), &[], capacity - free0 - 16 * old);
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
        assert!(!s.waits && !s.held, "{s:?}");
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
    assert_eq!(left[..12], ids[4..], "the oldest four went: {left:?}");
    assert_eq!(held_entries(&data), Vec::<Value>::new());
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
        // Status says the card is held short of its reserve, with no loop set on it.
        assert!(s.held && s.loop_sets == 0, "{s:?}");
        assert!(
            s.free_bytes < reserve && s.free_bytes > FLOOR_BYTES,
            "{s:?}"
        );
    }
    let last = seen.last().unwrap();
    assert!(last.passes >= 5, "a pass every 10 s: {last:?}");
    assert_eq!(engine.counters.loop_listings, 1);
    assert!(!low_space(&events), "no low_space event");
    // It is written down, once.
    let held = held_entries(&data);
    assert_eq!(held.len(), 1, "{held:?}");
    let d = &held[0]["data"];
    assert_eq!(
        (&d["reserve"], &d["loop_sets"]),
        (&"held".into(), &0.into())
    );
    assert_eq!(
        (&d["keep_sets"], &d["reserve_bytes"]),
        (&10.into(), &reserve.into())
    );
    assert_eq!(engine.counters.write_errors, 0);
    let left: Vec<String> = scan_names(&sd).iter().map(|s| s.id()).collect();
    assert_eq!(left[..6], events_on_card[..], "{left:?}");
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(!log.contains(r#""kind":"delete""#), "{log}");
    assert!(!log.contains(r#""reason":"sd_full""#), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The card of the test above: nothing on it is the loop's but what this run records.
/// Until the review of S08 the reserve took each clip set of the run as soon as it had
/// closed and the next had started: the loop held one closed set, and a start after a
/// power cut deleted the minutes before the cut. Now the reserve leaves ten closed loop
/// sets, so on this card it takes none.
#[test]
fn the_reserve_does_not_take_the_clip_sets_a_full_card_has_just_recorded() {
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
    // Three clip sets (0, 60 and 120 s). With each the loop looks toward the reserve
    // again, finds one or two closed sets where ten must stay, and deletes nothing.
    let mut spec = common::spec(128);
    spec.capacity = capacity;
    let (engine, seen, events) = run_and_watch(&spec, &sd, &data);

    let at = |t: u64| seen.iter().find(|s| s.at_s == t).unwrap();
    for s in &seen {
        assert_eq!(s.state, "recording", "{s:?}");
        assert!(s.loop_ok && s.held, "{s:?}");
        assert_eq!((s.deleted, s.for_reserve), (0, 0), "{s:?}");
        assert!(s.loop_sets <= 2, "{s:?}");
    }
    // The first set: one listing, and none in the passes every 10 s after it.
    let first = at(58);
    assert_eq!((first.listings, first.loop_sets), (1, 0), "{first:?}");
    assert!(first.waits && first.passes >= 6, "{first:?}");
    // The second set: looked again within one pass of its start (the pass that comes with
    // a set is left out when the one every 10 s is still on its way to the card writer),
    // and not again in the passes after that.
    assert_eq!(at(73).listings, 2, "{:?}", at(73));
    assert_eq!(at(118).listings, 2, "{:?}", at(118));
    assert!(at(118).passes >= at(73).passes + 4, "{:?}", at(118));
    let last = at(123);
    assert!(
        last.listings <= 3 && last.passes >= 12,
        "a listing with each set, not one with each pass: {last:?}"
    );
    assert!(!low_space(&events));
    assert_eq!(engine.counters.write_errors, 0);
    assert_eq!(engine.counters.loop_deleted, 0);
    // Every clip set of this run is on the card, the first included.
    let left: Vec<String> = scan_names(&sd).iter().map(|s| s.id()).collect();
    for index in ["-000007", "-000008", "-000009"] {
        assert!(left.iter().any(|i| i.ends_with(index)), "{index}: {left:?}");
    }
    // Held short of the reserve: said once for the card, not with every clip set.
    assert_eq!(held_entries(&data).len(), 1);
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(!log.contains(r#""kind":"delete""#), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A card whose other files leave less than the reserve free, with twelve old loop clip
/// sets: the reserve takes them down to ten and holds there. From then on a set goes only
/// when one of this run's has closed behind it, so ten minutes of closed footage are on
/// the card at every moment, the newest always among them.
#[test]
fn a_card_held_short_of_its_reserve_keeps_ten_closed_loop_sets() {
    let per_set = set_bytes();
    let dir = tempdir("loop-reserve-held");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let capacity: u64 = 32 << 30;
    let reserve = capacity / 20;
    let old = (16 * MIB).max(4 * per_set);
    let ids: Vec<String> = (1..=12)
        .map(|i| old_set(&sd, "Normal", "NO", i, old))
        .collect();
    // Four old sets short of the reserve, and only three can go in this run: it is never
    // reached. Never short of what the recording needs either.
    let free0 = reserve - 4 * old;
    assert!(free0 > FLOOR_BYTES + 4 * per_set);
    sparse(&sd.join("Other/blob.bin"), &[], capacity - free0 - 12 * old);
    let mut spec = common::spec(128);
    spec.capacity = capacity;
    let (engine, seen, events) = run_and_watch(&spec, &sd, &data);

    let at = |t: u64| seen.iter().find(|s| s.at_s == t).unwrap();
    for s in &seen {
        assert_eq!(s.state, "recording", "{s:?}");
        assert!(s.loop_ok, "{s:?}");
        assert_eq!(s.for_reserve, s.deleted, "{s:?}");
        assert!(s.free_bytes < reserve, "{s:?}");
    }
    // Twelve closed sets: the pass with the first clip set takes one, the next pass one
    // more, and says that ten are left.
    assert_eq!((at(3).deleted, at(3).held), (1, false), "{:?}", at(3));
    let held = at(13);
    assert_eq!((held.deleted, held.loop_sets), (2, 10), "{held:?}");
    assert!(held.held && held.waits, "{held:?}");
    // Ten: nothing more goes while the first set of this run is being written, and the
    // card is not listed for it.
    let first = at(58);
    assert_eq!((first.deleted, first.listings), (2, 2), "{first:?}");
    assert!(first.held && first.passes >= 6, "{first:?}");
    // One more can go once this run's first set has closed behind the ten (with the
    // third set, or a pass after the second's start when the pass that comes with a set
    // was left out). Never more than that.
    let last = at(123);
    assert!((2..=3).contains(&last.deleted), "{last:?}");
    assert!(last.held && last.listings <= 5, "{last:?}");
    assert_eq!(engine.counters.loop_deleted, last.deleted);
    // On the card: the old sets but the oldest two or three, and all of this run's.
    let left: Vec<String> = scan_names(&sd).iter().map(|s| s.id()).collect();
    let gone = last.deleted as usize;
    assert_eq!(left[..12 - gone], ids[gone..], "{left:?}");
    for index in ["-000013", "-000014", "-000015"] {
        assert!(left.iter().any(|i| i.ends_with(index)), "{index}: {left:?}");
    }
    assert!(!low_space(&events));
    assert_eq!(engine.counters.write_errors, 0);
    // Said once, when the ten were reached.
    let entries = held_entries(&data);
    assert_eq!(entries.len(), 1, "{entries:?}");
    let d = &entries[0]["data"];
    assert_eq!((&d["loop_sets"], &d["keep_sets"]), (&10.into(), &10.into()));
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

/// The engine never asks the card for its space itself: on FAT, `statvfs` waits for the
/// lock a loop deletion holds, and the first one after a mount counts the whole FAT (the
/// first clip set start after a boot took 1.07 to 1.2 s on the camera, 22 Dec). The loop
/// passes and reads queued on the card writer give it; status replies and clip set starts
/// use the last reading less what was written since.
#[test]
fn only_the_card_writer_reads_the_cards_space() {
    let dir = tempdir("loop-space-reads");
    let mut spec = common::spec(125);
    spec.writer_thread = true;
    let env = recorderd::simulation::build(&spec, &dir.join("sd"), &dir.join("data")).unwrap();
    let card = env.storage.clone();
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
    let st = status(&mut engine);
    let lp = engine.pipeline_status()["loop"].clone();
    engine.shutdown();
    // How many passes the card writer finishes depends on how far it falls behind the
    // simulated clock; at least the first does.
    assert!(lp["passes"].as_u64().unwrap() >= 1, "{lp}");
    let readers = card.space_readers.lock().unwrap().clone();
    assert!(!readers.is_empty(), "{readers:?}");
    assert!(
        readers.iter().all(|t| t == "card-writer"),
        "the card's space read off the card writer: {readers:?}"
    );
    // What status says is free is the card's free space, less at most what the estimate
    // counted for the time since the reading.
    let free = card.space().unwrap().free_bytes;
    let said = st["sd"]["free_bytes"].as_u64().unwrap();
    assert!(
        said.abs_diff(free) < FLOOR_BYTES,
        "said {said}, card {free}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The simulated card of [`on_a_full_card`], for its hooks.
struct Card {
    sd: std::path::PathBuf,
    /// In the slot.
    present: Arc<AtomicBool>,
    /// A format takes the whole card.
    whole: Arc<AtomicBool>,
}

/// A run of 40 s on a card full of what the loop may not delete: one protected clip set of
/// 200 MiB, and less than the 64 MB floor beside it.
fn on_a_full_card(tag: &str, hooks: impl FnOnce(&Card) -> Vec<Hook>) -> (Engine, Card, Vec<Push>) {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    old_set(&sd, "Event", "EV", 99, 200 * MIB);
    let mut spec = common::spec(40);
    spec.capacity = 200 * MIB + FLOOR_BYTES - 4 * MIB;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let card = Card {
        sd,
        present: env.storage.present.clone(),
        whole: env.storage.whole_card.clone(),
    };
    let hooks = hooks(&card);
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
    (engine, card, events.try_iter().collect())
}

fn action(e: &mut Engine, name: &str) -> Value {
    e.command(Command::Action {
        name: name.into(),
        by: Some("owner".into()),
    })
}

fn assert_full(e: &mut Engine) {
    let st = status(e);
    assert_eq!(st["sd"]["state"], "full", "{st}");
    assert_ne!(st["recording"]["state"], "recording", "{st}");
}

fn assert_recording(e: &mut Engine) {
    let st = status(e);
    assert_eq!(st["recording"]["state"], "recording", "{st}");
    // Real write times on a simulated clock may read as a slow card (see format_sd.rs).
    assert_ne!(st["sd"]["state"], "full", "{st}");
    assert_ne!(st["sd"]["state"], "error", "{st}");
}

/// Front clips on the card that this run began after its first seconds (it starts at 09:00:00).
/// With the card writer on its thread the first clip set is begun while the full card is still
/// being read.
fn new_front(sd: &Path) -> usize {
    mp4s(&sd.join("Normal/Front"))
        .iter()
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            name.starts_with("NO20261218-") && !name.contains("-09000")
        })
        .count()
}

const FULL_SET: &str = "Event/EV20261201-013900-000099";

/// A recording that a full card stopped goes on once the owner has made room: by deleting a
/// protected clip, or with Not an event (the loop may then delete that clip).
#[test]
fn a_full_card_records_again_when_the_owner_makes_room() {
    let delete: Hook = (
        10_000_000,
        Box::new(|e: &mut Engine| {
            assert_full(e);
            let r = e.command(Command::Delete {
                paths: vec![],
                ids: vec![FULL_SET.into()],
                include_protected: true,
                by: None,
            });
            assert_eq!(r["deleted"][0], FULL_SET, "{r}");
        }),
    );
    let not_event: Hook = (
        10_000_000,
        Box::new(|e: &mut Engine| {
            assert_full(e);
            let r = e.command(Command::NotEvent {
                ids: vec![FULL_SET.into()],
                by: None,
            });
            assert!(r["moved"][FULL_SET].is_string(), "{r}");
        }),
    );
    for (tag, hook) in [("full-delete", delete), ("full-not-event", not_event)] {
        let later: Hook = (15_000_000, Box::new(assert_recording));
        let (mut engine, card, _) = on_a_full_card(tag, |_| vec![hook, later]);
        assert_recording(&mut engine);
        engine.shutdown();
        assert_eq!(new_front(&card.sd), 1, "{tag}");
        let _ = std::fs::remove_dir_all(card.sd.parent().unwrap());
    }
}

/// The owner's own stop holds: room on the card does not undo it. And a delete that leaves
/// the card full does not start a recording that would stop at once.
#[test]
fn room_on_the_card_does_not_undo_the_owners_stop() {
    let hooks = |_: &Card| -> Vec<Hook> {
        vec![(
            10_000_000,
            Box::new(|e: &mut Engine| {
                assert_full(e);
                assert_eq!(action(e, "record_stop")["ok"], true);
                let r = e.command(Command::Delete {
                    paths: vec![],
                    ids: vec![FULL_SET.into()],
                    include_protected: true,
                    by: None,
                });
                assert_eq!(r["deleted"][0], FULL_SET, "{r}");
            }),
        )]
    };
    let (mut engine, card, _) = on_a_full_card("full-owner-stop", hooks);
    assert_ne!(status(&mut engine)["recording"]["state"], "recording");
    engine.shutdown();
    assert_eq!(new_front(&card.sd), 0);

    let hooks = |_: &Card| -> Vec<Hook> {
        vec![(
            10_000_000,
            Box::new(|e: &mut Engine| {
                // The thumbnail alone: 10 bytes.
                let r = e.command(Command::Delete {
                    paths: vec!["Event/Back/EV20261201-013900-000099B.mp4".into()],
                    ids: vec![],
                    include_protected: false,
                    by: None,
                });
                assert_eq!(r["deleted"].as_array().unwrap().len(), 0, "{r}");
            }),
        )]
    };
    let (mut engine, card, events) = on_a_full_card("full-still", hooks);
    assert_full(&mut engine);
    engine.shutdown();
    assert_eq!(new_front(&card.sd), 0);
    let stops = events
        .iter()
        .filter(|p| matches!(p, Push::Event(EventKind::RecordingError { .. })))
        .count();
    assert_eq!(stops, 1, "stopped once, not again and again");
}

/// The owner's stop holds also when the card filled up just before it: the loop pass that says
/// so is still on its way, and comes with the stop's own wait for the card writer.
#[test]
fn a_loop_pass_that_comes_with_the_owners_stop_does_not_undo_it() {
    let dir = tempdir("stop-and-full");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    old_set(&sd, "Event", "EV", 99, 200 * MIB);
    let mut spec = common::spec(40);
    spec.writer_thread = true;
    spec.capacity = 1024 * MIB;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let step = env.storage.on_step.clone();
    let other = sd.join("Other/blob.bin");
    let blob = other.clone();
    // The card writer stands still from 15 s until `hold` is dropped.
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let hooks: Vec<Hook> = vec![
        (
            15_000_000,
            Box::new(move |e: &mut Engine| {
                assert_recording(e);
                sparse(&blob, &[], 1024 * MIB);
                *step.lock().unwrap() = Some(Box::new(move |_| {
                    let _ = held.recv();
                }));
            }),
        ),
        // The pass of the 10 s in between is queued by now.
        (
            27_000_000,
            Box::new(move |e: &mut Engine| {
                let go = std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    drop(hold);
                });
                assert_eq!(action(e, "record_stop")["ok"], true);
                go.join().unwrap();
                std::fs::remove_file(&other).unwrap();
                let r = e.command(Command::Delete {
                    paths: vec![],
                    ids: vec![FULL_SET.into()],
                    include_protected: true,
                    by: None,
                });
                assert_eq!(r["deleted"][0], FULL_SET, "{r}");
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
    let st = status(&mut engine);
    engine.shutdown();
    assert_ne!(st["recording"]["state"], "recording", "{st}");
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(
        log.contains(r#""reason":"sd_full""#),
        "the pass came with the stop"
    );
    assert!(!log.contains(r#""reason":"sd_room""#), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Formatting the full card, or putting an empty one in, as the screen suggests: recording
/// goes on without a reboot. The whole card and a lab folder both.
#[test]
fn a_full_card_records_again_after_a_format_or_with_a_new_card() {
    for whole in [true, false] {
        let hooks = |c: &Card| -> Vec<Hook> {
            let switch = c.whole.clone();
            vec![
                (
                    10_000_000,
                    Box::new(move |e: &mut Engine| {
                        assert_full(e);
                        switch.store(whole, Ordering::Relaxed);
                        assert_eq!(action(e, "format_sd")["ok"], true);
                    }),
                ),
                (
                    12_000_000,
                    Box::new(|e: &mut Engine| {
                        e.format_barrier();
                        assert_recording(e);
                    }),
                ),
            ]
        };
        let (mut engine, card, _) = on_a_full_card("full-format", hooks);
        assert_recording(&mut engine);
        engine.shutdown();
        assert_eq!(new_front(&card.sd), 1, "whole card: {whole}");
    }

    let hooks = |c: &Card| -> Vec<Hook> {
        let (out, back, sd) = (c.present.clone(), c.present.clone(), c.sd.clone());
        vec![
            (
                10_000_000,
                Box::new(move |e: &mut Engine| {
                    assert_full(e);
                    out.store(false, Ordering::Relaxed);
                    e.handle(Input::Pmu(10_000_000, PmuEvent::SdRemoved));
                    assert_eq!(status(e)["sd"]["state"], "missing");
                    // Another card, empty.
                    std::fs::remove_dir_all(&sd).unwrap();
                    std::fs::create_dir_all(&sd).unwrap();
                }),
            ),
            (
                15_000_000,
                Box::new(move |e: &mut Engine| {
                    back.store(true, Ordering::Relaxed);
                    e.handle(Input::Pmu(15_000_000, PmuEvent::SdInserted));
                    assert_recording(e);
                }),
            ),
        ]
    };
    let (mut engine, card, _) = on_a_full_card("full-new-card", hooks);
    assert_recording(&mut engine);
    engine.shutdown();
    assert_eq!(new_front(&card.sd), 1);
}

/// An empty card put in for one with a few clips: the numbers start again at 1, and the first
/// clip set is written though the old card had one of that number.
#[test]
fn an_empty_card_put_in_while_recording_is_written_at_once() {
    let dir = tempdir("swap-card");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(40), &sd, &data).unwrap();
    let mut engine = env.engine;
    let present = env.storage.present.clone();
    let root = sd.clone();
    let hooks: Vec<Hook> = vec![(
        15_000_000,
        Box::new(move |e: &mut Engine| {
            present.store(false, Ordering::Relaxed);
            e.handle(Input::Pmu(15_000_000, PmuEvent::SdRemoved));
            e.writer_barrier();
            std::fs::remove_dir_all(&root).unwrap();
            std::fs::create_dir_all(&root).unwrap();
            present.store(true, Ordering::Relaxed);
            e.handle(Input::Pmu(15_000_000, PmuEvent::SdInserted));
        }),
    )];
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
    let clips = mp4s(&sd.join("Normal/Front"));
    assert_eq!(clips.len(), 1, "{clips:?}");
    assert!(clips[0].to_string_lossy().ends_with("-000001F.mp4"));
    let _ = std::fs::remove_dir_all(&dir);
}
