//! `format_sd` (the app's "Format card"): on the camera's own card it formats the whole card
//! (FAT32, volume `DTTOS`) on a thread while live view goes on, then records again on the empty
//! card from clip 1. Nothing that is not recorderd's survives. Meanwhile the card is
//! `formatting` and what needs it is `sd_busy`. A failed format leaves the card as it was and
//! recording resumes, with the error shown. On a folder of a card (a lab run) only
//! recorderd's folders are cleared, as before.

mod common;

use std::path::{Path, PathBuf};

use common::tempdir;
use dtt_core::events::EventKind;
use recorderd::engine::{Command, Engine, Push};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

fn files(d: &Path) -> Vec<PathBuf> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p);
            }
        }
    }
    let mut v = Vec::new();
    walk(d, &mut v);
    v.sort();
    v
}

fn front_clips(sd: &Path) -> Vec<String> {
    files(&sd.join("Normal/Front"))
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn status(e: &mut Engine) -> Value {
    e.command(Command::Status { detail: false })["status"].clone()
}

fn format(e: &mut Engine) -> Value {
    e.command(Command::Action {
        name: "format_sd".into(),
        by: Some("owner".into()),
    })
}

/// The owner's other files on the card: stock firmware, a folder of their own.
fn put_foreign(sd: &Path) -> [PathBuf; 2] {
    let a = sd.join("FW_DR2800.bin.keep");
    let b = sd.join("phase0/notes.txt");
    std::fs::create_dir_all(b.parent().unwrap()).unwrap();
    std::fs::write(&a, b"firmware").unwrap();
    std::fs::write(&b, b"notes").unwrap();
    [a, b]
}

/// 130 s of recording; `format_sd` at 70 s; the format's end handled at 72 s.
fn run(
    tag: &str,
    whole_card: bool,
    fail: Option<&str>,
) -> (PathBuf, recorderd::simulation::SimEnv) {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    std::fs::create_dir_all(&sd).unwrap();
    let env = recorderd::simulation::build(&common::spec(130), &sd, &data).unwrap();
    env.storage
        .whole_card
        .store(whole_card, std::sync::atomic::Ordering::Relaxed);
    *env.storage.format_error.lock().unwrap() = fail.map(str::to_owned);
    (sd, env)
}

#[test]
fn the_whole_card_is_formatted_as_dttos_and_recording_goes_on_from_clip_one() {
    let (sd, env) = run("format-whole", true, None);
    let foreign = put_foreign(&sd);
    let storage = env.storage.clone();
    let mut engine = env.engine;
    let hooks: Vec<Hook> = vec![
        (
            70_000_000,
            Box::new(|e: &mut Engine| {
                let r = format(e);
                assert_eq!(r["ok"], true, "{r}");
                assert_eq!(r["formatting"], true, "{r}");
                // While it runs: the card is `formatting`, a mark or a photo waits for it,
                // and asking again changes nothing.
                assert_eq!(status(e)["sd"]["state"], "formatting");
                let m = e.command(Command::Mark {
                    at: None,
                    pre_s: 5,
                    post_s: 10,
                    by: None,
                });
                assert_eq!(m["error"]["code"], "sd_busy", "{m}");
                let p = e.command(Command::Action {
                    name: "photo".into(),
                    by: None,
                });
                assert_eq!(p["error"]["code"], "sd_busy", "{p}");
                assert_eq!(format(e)["formatting"], true);
            }),
        ),
        (
            72_000_000,
            Box::new(|e: &mut Engine| {
                e.format_barrier();
                let st = status(e);
                // The card is `ok` again. A run on the card writer's thread may show `slow`
                // instead, and only such a run: its write times are real time and its clock
                // is not, and the share of time the card was busy is taken over at least
                // 1 s of that clock, so the first sync burst after the format can read as a
                // busy card. With the card work inline the times are the simulation's own
                // and the state is exact.
                let sd = st["sd"]["state"].as_str().unwrap_or("");
                let on_a_thread = recorderd::simulation::writer_thread_from_env();
                assert!(sd == "ok" || (on_a_thread && sd == "slow"), "{st}");
                assert_eq!(st["recording"]["state"], "recording", "{st}");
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

    assert_eq!(*storage.formats.lock().unwrap(), vec!["DTTOS".to_owned()]);
    for f in &foreign {
        assert!(!f.exists(), "{} survived the format", f.display());
    }
    // Only what was recorded after the format: one clip from 09:01:12 (a clip runs 60 s from
    // its own start), numbered from 1 again.
    let clips = front_clips(&sd);
    assert_eq!(clips, vec!["NO20261218-090112-000001F.mp4".to_owned()]);
}

#[test]
fn a_failed_format_leaves_the_card_and_recording_resumes_with_the_error_shown() {
    let (sd, env) = run("format-fails", true, Some("mkdosfs: exit status 1"));
    let foreign = put_foreign(&sd);
    let storage = env.storage.clone();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let hooks: Vec<Hook> = vec![
        (
            70_000_000,
            Box::new(|e: &mut Engine| assert_eq!(format(e)["ok"], true)),
        ),
        (
            72_000_000,
            Box::new(|e: &mut Engine| {
                e.format_barrier();
                assert_eq!(status(e)["recording"]["state"], "recording");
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

    assert!(storage.formats.lock().unwrap().is_empty());
    for f in &foreign {
        assert!(f.exists(), "{} went though the format failed", f.display());
    }
    let errors: Vec<String> = events
        .try_iter()
        .filter_map(|p| match p {
            Push::Event(EventKind::RecordingError { message }) => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        errors
            .iter()
            .any(|m| m == "Formatting the card failed: mkdosfs: exit status 1"),
        "{errors:?}"
    );
    // The clips from before are still there, and recording went on after them.
    let clips = front_clips(&sd);
    assert!(clips.iter().any(|c| c.contains("-090000-")), "{clips:?}");
    assert!(clips.len() >= 3, "{clips:?}");
}

#[test]
fn a_folder_on_a_card_only_loses_recorderds_folders() {
    let (sd, env) = run("format-folder", false, None);
    let foreign = put_foreign(&sd);
    let storage = env.storage.clone();
    let mut engine = env.engine;
    let hooks: Vec<Hook> = vec![(
        70_000_000,
        Box::new(|e: &mut Engine| {
            let r = format(e);
            assert_eq!(r["ok"], true, "{r}");
            assert!(r.get("formatting").is_none(), "{r}");
            assert_eq!(status(e)["recording"]["state"], "recording");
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

    assert!(storage.formats.lock().unwrap().is_empty());
    for f in &foreign {
        assert!(f.exists(), "{} went in a folder clear", f.display());
    }
    let clips = front_clips(&sd);
    assert!(clips.iter().all(|c| !c.contains("-0900")), "{clips:?}");
}

/// A card put in, or taken out, between the engine's first look and the start of the card
/// watcher is reported by nobody: the engine looks once more after five seconds.
#[test]
fn a_card_change_that_nobody_reported_is_found_after_the_start() {
    use recorderd::engine::Input;
    use recorderd::hal::PmuEvent;
    use std::sync::atomic::Ordering;
    let state = |e: &mut Engine| status(e)["sd"]["state"].clone();
    for put_in in [true, false] {
        let dir = tempdir("card-unseen");
        let env =
            recorderd::simulation::build(&common::spec(1), &dir.join("sd"), &dir.join("data"))
                .unwrap();
        let present = env.storage.present.clone();
        let mut e = env.engine;
        if put_in {
            present.store(false, Ordering::Relaxed);
            e.handle(Input::Pmu(1, PmuEvent::SdRemoved));
            assert_eq!(state(&mut e), "missing");
        }
        present.store(put_in, Ordering::Relaxed);
        for s in 1..=5 {
            e.handle(Input::Tick(s * 1_000_000));
        }
        assert_eq!(state(&mut e) == "missing", put_in, "not yet");
        e.handle(Input::Tick(6_000_000));
        assert_eq!(state(&mut e) == "missing", !put_in);
        // Once: from then on the watcher reports.
        present.store(!put_in, Ordering::Relaxed);
        e.handle(Input::Tick(20_000_000));
        assert_eq!(state(&mut e) == "missing", !put_in);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
