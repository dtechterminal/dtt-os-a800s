//! The owner's card holds stock cardv clips under the same names and folders as recorderd's
//! (CAMERA-ISSUES R12). Recovery never touches them; the loop deletes them only from `Normal`,
//! oldest first, as cardv does; nothing that is not recorderd's own goes from Event, Photo,
//! Parking or Lapse, and recorderd's own Event clips stay too. Start-up recovery scans only the
//! clips that can have been open at a cut.

mod common;

use std::collections::HashSet;
use std::path::Path;

use common::tempdir;
use recorderd::hal::sim::SimStorage;
use recorderd::recovery::{self, CleanMark, Scope};
use recorderd::runner::{SimOptions, queue, run_merged};
use recorderd::storage::make_room;

/// The head of a stock cardv clip: `isom` `ftyp`, `free`, then `mdat` (the `moov` is last).
fn stock_clip() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&[0, 0, 0, 0x1c]);
    b.extend_from_slice(b"ftypisom");
    b.extend_from_slice(&[0, 0, 2, 0]);
    b.extend_from_slice(b"isomiso2mp41");
    b.extend_from_slice(&[0, 0, 0, 16]);
    b.extend_from_slice(b"free");
    b.extend_from_slice(&[0; 8]);
    b.extend_from_slice(&[0, 0, 0, 40]);
    b.extend_from_slice(b"mdat");
    b.extend_from_slice(&[0x5a; 32]);
    b
}

/// A stock photo (JPEG markers only).
fn stock_jpeg() -> Vec<u8> {
    vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xd9]
}

/// One real recorderd front clip (5 s simulation, shut down cleanly).
fn own_clip() -> Vec<u8> {
    let dir = tempdir("own-clip");
    let env =
        recorderd::simulation::build(&common::spec(5), &dir.join("sd"), &dir.join("data")).unwrap();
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
    let front = set
        .files
        .iter()
        .find(|f| f.starts_with("Normal/Front/"))
        .unwrap();
    let b = std::fs::read(dir.join("sd").join(front)).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    b
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

const STOCK: [&str; 9] = [
    "Normal/Front/NO20240221-080000-000001F.mp4",
    "Normal/Back/NO20240221-080000-000001B.mp4",
    "Normal/Front/NO20240221-080100-000002F.mp4",
    "Event/Front/EV20240221-080200-000003F.mp4",
    "Event/Back/EV20240221-080200-000003B.mp4",
    "Parking/Front/PA20240221-080300-000004F.mp4",
    "Lapse/Front/TL20240221-080400-000005F.mp4",
    "Photo/Front/PH20240221-080500-000006F.jpg",
    "Normal/.s_Front/NO20240221-080100-000002F.mp4",
];

const OWN: [&str; 4] = [
    "Normal/Front/NO20261219-120000-000010F.mp4",
    "Event/Front/EV20261219-120100-000011F.mp4",
    "Parking/Front/PA20261219-120200-000012F.mp4",
    "Lapse/Front/TL20261219-120300-000013F.mp4",
];

#[test]
fn stock_clips_survive_recovery_and_leave_only_normal_through_the_loop() {
    let own = own_clip();
    let dir = tempdir("foreign");
    let sd = dir.join("sd");
    let original = |f: &str| {
        if STOCK.contains(&f) {
            if f.ends_with(".jpg") {
                stock_jpeg()
            } else {
                stock_clip()
            }
        } else {
            own.clone()
        }
    };
    for f in STOCK.iter().chain(OWN.iter()) {
        put(&sd, f, &original(f));
    }

    // Both recovery passes leave every file as it was.
    for scope in [Scope::All, Scope::OpenAtCut(None)] {
        let r = recovery::recover_card_scoped(&sd, &scope).unwrap();
        assert!(
            r.deleted.is_empty() && r.truncated.is_empty() && r.moved.is_empty(),
            "{r:?}"
        );
        for f in STOCK.iter().chain(OWN.iter()) {
            assert_eq!(
                std::fs::read(sd.join(f)).unwrap(),
                original(f),
                "{scope:?}: {f}"
            );
        }
    }

    // The loop, asked for more room than the card has, deletes all it may, oldest first.
    let storage = SimStorage::new(&sd, 1 << 20);
    let out = make_room(&storage, u64::MAX, false, &HashSet::new()).unwrap();
    assert!(out.exhausted);
    assert_eq!(
        out.deleted,
        [
            "Normal/NO20240221-080000-000001",
            "Normal/NO20240221-080100-000002",
            "Normal/NO20261219-120000-000010",
            "Parking/PA20261219-120200-000012",
            "Lapse/TL20261219-120300-000013",
        ]
    );
    let survivors: Vec<&str> = STOCK
        .iter()
        .chain(OWN.iter())
        .copied()
        .filter(|f| sd.join(f).exists())
        .collect();
    assert_eq!(
        survivors,
        [
            "Event/Front/EV20240221-080200-000003F.mp4",
            "Event/Back/EV20240221-080200-000003B.mp4",
            "Parking/Front/PA20240221-080300-000004F.mp4",
            "Lapse/Front/TL20240221-080400-000005F.mp4",
            "Photo/Front/PH20240221-080500-000006F.jpg",
            "Event/Front/EV20261219-120100-000011F.mp4",
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn start_up_recovery_scans_only_what_can_have_been_open() {
    let own = own_clip();
    let dir = tempdir("scope");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    std::fs::create_dir_all(&data).unwrap();
    // Three own sets, the oldest and the newest with a torn tail; a newer stock clip.
    let mut torn = own.clone();
    torn.extend_from_slice(&[0x11; 100]);
    let old = "Normal/Front/NO20261219-120000-000001F.mp4";
    let mid = "Normal/Front/NO20261219-120100-000002F.mp4";
    let new = "Normal/Front/NO20261219-120200-000003F.mp4";
    let stock = "Normal/Front/NO20261219-120300-000004F.mp4";
    let reset = || {
        put(&sd, old, &torn);
        put(&sd, mid, &own);
        put(&sd, new, &torn);
        put(&sd, stock, &stock_clip());
    };
    let len = |f: &str| std::fs::metadata(sd.join(f)).unwrap().len();

    // No clean-stop mark (a cut): the newest own set is scanned and cut back, nothing else.
    reset();
    let r = recovery::recover_at_start(&sd, &data).unwrap();
    assert_eq!(
        (r.scanned, r.skipped, r.truncated.len()),
        (1, 3, 1),
        "{r:?}"
    );
    assert_eq!(len(new), own.len() as u64);
    assert_eq!(len(old), torn.len() as u64);
    assert_eq!(std::fs::read(sd.join(stock)).unwrap(), stock_clip());

    // A clean-stop mark naming the newest set: nothing to scan.
    reset();
    recovery::write_clean_mark(&data, &sd).unwrap();
    assert_eq!(
        recovery::read_clean_mark(&data).unwrap().newest["Normal"],
        "NO20261219-120200-000003"
    );
    let r = recovery::recover_at_start(&sd, &data).unwrap();
    assert_eq!((r.scanned, r.skipped), (0, 4), "{r:?}");
    assert_eq!(len(new), torn.len() as u64);

    // A stale mark (recorderd ran again after it): the newest set is scanned.
    let stale = CleanMark {
        newest: [("Normal".to_owned(), "NO20261219-120100-000002".to_owned())].into(),
    };
    let r = recovery::recover_card_scoped(&sd, &Scope::OpenAtCut(Some(stale))).unwrap();
    assert_eq!((r.scanned, r.truncated.len()), (1, 1), "{r:?}");

    // The `recover` command still scans everything.
    reset();
    let r = recovery::recover_card(&sd).unwrap();
    assert_eq!(
        (r.scanned, r.foreign, r.truncated.len()),
        (4, 1, 2),
        "{r:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_clean_shutdown_leaves_the_mark() {
    let dir = tempdir("mark");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(5), &sd, &data).unwrap();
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
    let newest = recorderd::storage::scan(&sd).pop().unwrap();
    assert_eq!(
        recovery::read_clean_mark(&data).unwrap().newest["Normal"],
        newest.base
    );
    // The next start scans nothing.
    let r = recovery::recover_at_start(&sd, &data).unwrap();
    assert_eq!(r.scanned, 0, "{r:?}");
    assert!(r.skipped > 0);
    let _ = std::fs::remove_dir_all(&dir);
}
