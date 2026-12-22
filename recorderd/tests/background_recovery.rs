//! Card recovery off the path to the first frame (README "Card recovery"): with
//! `background_recovery` the engine records at once and repairs on a thread what the last cut
//! left open, from a snapshot taken before its first clip, so it never touches this run's
//! files. A clean stop before the thread has finished repairs the snapshot itself before the
//! clean-stop mark goes down.

mod common;

use common::{probe, tempdir};
use recorderd::mp4::parse::scan_bytes;
use recorderd::runner::{SimOptions, queue, run_merged};

/// Records an Event clip and cuts power inside its last fragment (as power_cut.rs does).
/// Returns (the cut clip, its journal, the length recovery must keep, the device key).
fn cut_event_clip(
    sd: &std::path::Path,
    data: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, u64, [u8; 32]) {
    let mut spec = common::spec(200);
    spec.impacts = vec![(65_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, sd, data).unwrap();
    let mut engine = env.engine;
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            end_us: Some(95_500_000),
            ..Default::default()
        },
    )
    .unwrap();
    engine.hasher_barrier();
    let key = engine.device_public_key();
    drop(engine); // power cut
    let front = sd.join("Event/Front/EV20261218-090100-000002F.mp4");
    let journal = sd.join("Event/.h_Front/EV20261218-090100-000002F.mp4.manifest.partial");
    assert!(front.exists() && journal.exists());
    let full = std::fs::read(&front).unwrap();
    let l = scan_bytes(&full);
    let last = l.fragments.last().unwrap();
    std::fs::write(&front, &full[..(last.offset + last.len - 1000) as usize]).unwrap();
    (front, journal, last.offset, key)
}

fn manifest_ok(sd: &std::path::Path, key: &[u8; 32], media: &std::path::Path) {
    let base = "Event/.h_Front/EV20261218-090100-000002F.mp4.manifest";
    let mj = std::fs::read(sd.join(format!("{base}.json"))).unwrap();
    let sig = std::fs::read(sd.join(format!("{base}.sig"))).unwrap();
    let v = dtt_core::incident::verify(&mj, &sig, key, &std::fs::read(media).unwrap());
    assert!(v.is_valid(), "{v:?}");
}

#[test]
fn the_cut_clip_is_repaired_while_recording() {
    let dir = tempdir("bg-recovery");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let (front, journal, keep, key) = cut_event_clip(&sd, &data);

    // Next boot: recording starts before any repair.
    let mut spec = common::spec(70);
    spec.background_recovery = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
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
    // The simulated minute can be over before the thread is, and a stop leaves the manifest
    // to the next start (below).
    engine.recovery_barrier();
    engine.shutdown();

    // The cut clip: cut back, its manifest completed and signed.
    assert!(!journal.exists(), "journal consumed");
    assert_eq!(std::fs::read(&front).unwrap().len() as u64, keep);
    probe(&front);
    manifest_ok(&sd, &key, &front);
    // This run's clips (indices after the snapshot) were recorded whole and left alone.
    for f in [
        "Normal/Front/NO20261218-090000-000003F.mp4",
        "Normal/Front/NO20261218-090100-000004F.mp4",
    ] {
        let p = sd.join(f);
        assert!(p.exists(), "{f}");
        let l = scan_bytes(&std::fs::read(&p).unwrap());
        assert!(l.is_clean(), "{f}: {:?}", l.problem);
        probe(&p);
    }
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(log.contains(r#""kind":"recover""#), "{log}");
    assert!(
        recorderd::activity::verify_file(&data.join("activity.jsonl"), Some(&key))
            .unwrap()
            .ok()
    );
    assert!(recorderd::recovery::read_clean_mark(&data).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clean stop right after the start, before the thread can have reported: the cut clip is
/// repaired before the clean-stop mark is written, so the mark can never hide it.
#[test]
fn a_stop_before_the_thread_reports_still_repairs() {
    let dir = tempdir("bg-recovery-stop");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let (front, _journal, keep, _key) = cut_event_clip(&sd, &data);
    let mut spec = common::spec(1);
    spec.background_recovery = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    engine.shutdown();
    assert_eq!(std::fs::read(&front).unwrap().len() as u64, keep);
    let mark = recorderd::recovery::read_clean_mark(&data).expect("mark written");
    assert!(
        mark.newest.values().any(|b| b.ends_with("000002")),
        "{mark:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clean stop with an Event clip still to be read back: the stop does not wait for that
/// (the supervisor kills a recorder that takes too long), and the next start signs the clip
/// from its journal.
#[test]
fn a_stop_leaves_the_reading_back_to_the_next_start() {
    let dir = tempdir("bg-stop-hashing");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(70);
    // The impact protects the first clip when it is closed already: all of it is read back.
    spec.impacts = vec![(62_000_000, 3.0)];
    spec.background_recovery = true;
    spec.writer_thread = true;
    spec.writer_bytes = 1 << 30;
    spec.hasher.slow_bytes_per_s = Some(64 << 10);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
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
    engine.writer_barrier();
    let t = std::time::Instant::now();
    engine.shutdown();
    let took = t.elapsed();
    let key = engine.device_public_key();
    drop(engine);
    assert!(took.as_secs_f64() < 5.0, "the stop took {took:?}");
    let dir_h = sd.join("Event/.h_Front");
    let first = "EV20261218-090000-000001F.mp4";
    let manifest = dir_h.join(format!("{first}.manifest.json"));
    assert!(dir_h.join(format!("{first}.manifest.partial")).exists());
    assert!(!manifest.exists(), "the hasher was to be behind");
    assert!(recorderd::recovery::read_clean_mark(&data).is_some());

    let mut spec = common::spec(5);
    spec.background_recovery = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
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
    // The thread works at its own pace: a stop before it is done would take over from it.
    for i in 0..100 {
        if manifest.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        engine.handle(recorderd::engine::Input::Tick(5_000_000 + i * 1_000_000));
    }
    engine.shutdown();
    let v = dtt_core::incident::verify(
        &std::fs::read(&manifest).unwrap(),
        &std::fs::read(manifest.with_extension("sig")).unwrap(),
        &key,
        &std::fs::read(sd.join("Event/Front").join(first)).unwrap(),
    );
    assert!(v.is_valid(), "{v:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clip that cannot be repaired (here: a file that cannot be opened for writing) does not
/// keep the manifests of the others from being completed. No clean-stop mark hides it.
#[test]
fn a_clip_that_cannot_be_repaired_does_not_hold_up_the_journals() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempdir("bg-recovery-error");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let (front, journal, keep, key) = cut_event_clip(&sd, &data);
    let bad = sd.join("Parking/Front/PA20261218-090500-000009F.mp4");
    std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
    std::fs::copy(&front, &bad).unwrap();
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o444)).unwrap();
    // Not for root, who may write it all the same.
    let refused = std::fs::File::options().write(true).open(&bad).is_err();

    let mut spec = common::spec(3);
    spec.background_recovery = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    // Until the thread's result is in the log.
    let mut log = String::new();
    for i in 1..200 {
        engine.handle(recorderd::engine::Input::Tick(i * 1_000));
        log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
        if log.contains("manifests_completed") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    engine.shutdown();
    assert!(!journal.exists(), "journal consumed");
    assert_eq!(std::fs::read(&front).unwrap().len() as u64, keep);
    manifest_ok(&sd, &key, &front);
    // What was done is in the log though the pass failed.
    assert!(
        log.lines().any(|l| l.contains(r#""kind":"recover""#)
            && l.contains("EV20261218-090100-000002F.mp4")
            && l.contains("manifests_completed")),
        "{log}"
    );
    assert_eq!(
        recorderd::recovery::read_clean_mark(&data).is_none(),
        refused
    );
    let _ = std::fs::remove_dir_all(&dir);
}
