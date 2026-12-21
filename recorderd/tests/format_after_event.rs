//! Format card after an Event, with the hasher still behind on its clips (restructure S04).
//!
//! On the camera the format unmounts the card, and not lazily: one file of the card still
//! open and it fails with `EBUSY`. The hasher reads Event clips back from the card and the
//! card writer appends their journals, so `format_sd` waits for both first. The simulated card
//! refuses the format while any file under it is open in this process, as `umount` does.
//! After the format nothing from before is on the card, and no journal line or manifest of a
//! clip from before comes late.
//!
//! In a binary of its own: `tests/format_sd.rs` judges the card's speed in its runs, and a
//! slowed hasher next to them would add to the host's load.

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

fn status(e: &mut Engine) -> Value {
    e.command(Command::Status { detail: false })["status"].clone()
}

fn format(e: &mut Engine) -> Value {
    e.command(Command::Action {
        name: "format_sd".into(),
        by: Some("owner".into()),
    })
}

#[test]
fn format_after_an_event_with_the_hasher_behind() {
    let dir = tempdir("format-event");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    std::fs::create_dir_all(&sd).unwrap();
    let mut spec = common::spec(130);
    // The impact protects the clips of 09:00:00 (to read back whole) and of 09:01:00 (open).
    spec.impacts = vec![(65_000_000, 3.0)];
    // Card I/O on the writer thread, and a hasher that is seconds behind at the format.
    spec.writer_thread = true;
    spec.writer_bytes = 1 << 30;
    spec.hasher.slow_bytes_per_s = Some(2 << 20);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    env.storage
        .whole_card
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let storage = env.storage.clone();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let sd2 = sd.clone();
    let hooks: Vec<Hook> = vec![
        (
            70_000_000,
            Box::new(move |e: &mut Engine| {
                // The Event is on the card and its hashing is not done.
                e.writer_barrier();
                assert!(
                    sd2.join("Event/.h_Front/EV20261218-090000-000001F.mp4.manifest.partial")
                        .exists(),
                    "{:?}",
                    files(&sd2)
                );
                assert!(
                    !sd2.join("Event/.h_Front/EV20261218-090000-000001F.mp4.manifest.json")
                        .exists(),
                    "the hasher was to be behind"
                );
                let r = format(e);
                assert_eq!(r["ok"], true, "{r}");
                assert_eq!(r["formatting"], true, "{r}");
            }),
        ),
        (
            72_000_000,
            Box::new(|e: &mut Engine| {
                e.format_barrier();
                let st = status(e);
                // Not `formatting` any more. (`slow` is the other value a simulation with the
                // writer thread may show: its write times are real time, its clock is not.)
                let sd = st["sd"]["state"].as_str().unwrap_or("").to_owned();
                assert!(sd == "ok" || sd == "slow", "{st}");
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

    // The format went through: nothing of the card was open when it was unmounted.
    let errors: Vec<String> = events
        .try_iter()
        .filter_map(|p| match p {
            Push::Event(EventKind::RecordingError { message }) => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(errors, Vec::<String>::new());
    assert_eq!(*storage.formats.lock().unwrap(), vec!["DTTOS".to_owned()]);
    // Nothing from before the format: no clip, no journal, no manifest of sets 1 and 2 as
    // they were numbered then. What is there was recorded after it, from clip 1 again.
    let all = files(&sd);
    let before: Vec<&PathBuf> = all
        .iter()
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.contains("-090000-") || n.contains("-090100-")
        })
        .collect();
    assert!(before.is_empty(), "{before:?}");
    assert!(
        all.iter()
            .any(|p| p.to_string_lossy().contains("-090112-000001F.mp4")),
        "{all:?}"
    );
    // A journal or manifest on the card belongs to a clip that is on the card.
    for p in &all {
        let n = p.file_name().unwrap().to_string_lossy().into_owned();
        let Some(clip) = n
            .strip_suffix(".manifest.partial")
            .or_else(|| n.strip_suffix(".manifest.json"))
            .or_else(|| n.strip_suffix(".manifest.sig"))
        else {
            continue;
        };
        let folder = p.parent().unwrap();
        let cam = folder
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches(".h_")
            .to_owned();
        let media = folder.parent().unwrap().join(cam).join(clip);
        assert!(media.exists(), "{} without its clip", p.display());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The clips of the Event are about to go: they are not read back to be signed first, which
/// at this hasher's pace would hold the engine for minutes.
#[test]
fn a_format_does_not_wait_for_the_clips_it_erases_to_be_hashed() {
    let dir = tempdir("format-slow-hash");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(75);
    spec.impacts = vec![(65_000_000, 3.0)];
    spec.writer_thread = true;
    spec.writer_bytes = 1 << 30;
    spec.hasher.slow_bytes_per_s = Some(512 << 10);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    env.storage
        .whole_card
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let storage = env.storage.clone();
    let mut engine = env.engine;
    let hooks: Vec<Hook> = vec![(
        70_000_000,
        Box::new(move |e: &mut Engine| {
            let t = std::time::Instant::now();
            let r = format(e);
            assert_eq!(r["ok"], true, "{r}");
            e.format_barrier();
            assert!(t.elapsed().as_secs() < 10, "{:?}", t.elapsed());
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
    assert_eq!(storage.formats.lock().unwrap().len(), 1);
    assert!(files(&sd.join("Event")).is_empty(), "{:?}", files(&sd));
    let _ = std::fs::remove_dir_all(&dir);
}
