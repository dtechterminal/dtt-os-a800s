//! Which clips a marked moment protects (API.md §9.1): those of its own time and no others,
//! wherever the time lies. A time far ahead (milliseconds sent for seconds) is refused, one a
//! little ahead protects nothing before it comes, and one no clip is of is `not_found`.

mod common;

use std::path::{Path, PathBuf};

use common::{mp4s, tempdir};
use recorderd::engine::{Command, Engine, Input};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

/// The simulation's start: 2026-12-18T09:00:00Z.
const T0: i64 = 1_797_584_400;

fn mark(at: i64) -> Command {
    Command::Mark {
        at: Some(at),
        pre_s: 10,
        post_s: 20,
        by: Some("owner".into()),
    }
}

/// The reply to `c` as the socket gets it: at once, or when the card has answered.
fn ask(e: &mut Engine, c: Command) -> Value {
    let (tx, rx) = std::sync::mpsc::channel();
    e.handle(Input::Command(c, tx));
    e.writer_barrier();
    rx.try_recv().expect("one reply")
}

/// The names of the front clips in `folder`.
fn front(sd: &Path, folder: &str) -> Vec<String> {
    mp4s(&sd.join(folder).join("Front"))
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn run(sd: &Path, data: &Path, seconds: u64, start: i64, hooks: Vec<Hook>) -> Engine {
    let mut spec = common::spec(seconds);
    spec.start_utc_s = start;
    if seconds > 300 {
        // Long runs are about the clip sets, not the streams.
        spec.front_low = None;
        spec.rear = None;
    }
    let env = recorderd::simulation::build(&spec, sd, data).unwrap();
    let mut engine = env.engine;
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
    engine
}

fn moments(e: &mut Engine) -> Vec<Value> {
    e.command(Command::Moments)["items"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn a_moment_to_come_protects_its_own_clip_and_one_far_ahead_is_refused() {
    let dir = tempdir("mark-ahead");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let hooks: Vec<Hook> = vec![(
        10_000_000,
        Box::new(|e: &mut Engine| {
            for at in [
                (T0 + 10) * 1000,
                T0 + 10 + 301,
                i64::MAX,
                i64::MAX / 1_000_000,
            ] {
                let r = ask(e, mark(at));
                assert_eq!(r["error"]["code"], "invalid_value", "{at}: {r}");
            }
            for at in [T0 - 100, 0, i64::MIN, i64::MIN / 1_000_000] {
                let r = ask(e, mark(at));
                assert_eq!(r["error"]["code"], "not_found", "{at}: {r}");
            }
            assert!(moments(e).is_empty());
            // 09:02:10 to 09:02:40.
            assert_eq!(e.command(mark(T0 + 140))["ok"], true);
        }),
    )];
    let mut engine = run(&sd, &data, 200, T0, hooks);
    let m = moments(&mut engine);
    engine.shutdown();
    let clip = "EV20261218-090200-000003";
    assert_eq!(m.len(), 1, "{m:?}");
    assert_eq!(m[0]["state"], "saved");
    assert_eq!(
        m[0]["clip_ids"],
        serde_json::json!([format!("Event/{clip}")])
    );
    assert_eq!(front(&sd, "Event"), [format!("{clip}F.mp4")]);
    assert_eq!(front(&sd, "Normal").len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The files under `d`.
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

/// The start of an earlier drive, 09:00 to 09:02:30: clips 1 (60 s), 2 (60 s) and 3 (30 s).
/// The recorder starts again at 09:20.
#[test]
fn a_clip_from_before_this_start_is_found_on_the_card() {
    let dir = tempdir("mark-old");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    run(&sd, &data, 150, T0, vec![]).shutdown();
    assert_eq!(front(&sd, "Normal").len(), 3);
    let hooks: Vec<Hook> = vec![(
        5_000_000,
        Box::new(|e: &mut Engine| {
            // After the last clip ended, and between the drives: no clip, though a clip that
            // starts at 09:02:00 could be longer.
            for at in [T0 + 165, T0 + 600] {
                let r = ask(e, mark(at));
                assert_eq!(r["error"]["code"], "not_found", "{at}: {r}");
            }
            assert!(moments(e).is_empty());
            // 09:01:20 to 09:01:50, in clip 2; then 09:01:55 to 09:02:25, in 2 and 3.
            assert_eq!(ask(e, mark(T0 + 90))["ok"], true);
            assert_eq!(moments(e)[0]["state"], "saved");
            assert_eq!(ask(e, mark(T0 + 125))["ok"], true);
        }),
    )];
    let mut engine = run(&sd, &data, 20, T0 + 1200, hooks);
    let m = moments(&mut engine);
    let key = engine.device_public_key();
    engine.shutdown();
    let (two, three) = (
        "Event/EV20261218-090100-000002",
        "Event/EV20261218-090200-000003",
    );
    // Newest first.
    assert_eq!(m[0]["clip_ids"], serde_json::json!([two, three]));
    assert_eq!(m[1]["clip_ids"], serde_json::json!([two]));
    assert_eq!(front(&sd, "Event").len(), 2);
    // Clip 1 and the one of now stay in the loop, and nothing of clip 2 does.
    let mut files = Vec::new();
    walk(&sd, &mut files);
    let of = |cat: &str, stem: &str| {
        files
            .iter()
            .filter(|p| {
                let p = p.to_string_lossy();
                p.contains(&format!("/{cat}/")) && p.contains(stem)
            })
            .count()
    };
    assert_eq!(front(&sd, "Normal").len(), 2);
    for stem in ["-000002", "-000003"] {
        assert_eq!(of("Normal", stem), 0, "{files:?}");
        // Two clips, the low-resolution one, two thumbnails, two manifests, two signatures.
        assert_eq!(of("Event", stem), 9, "{files:?}");
    }
    // Each has its manifest, one record per fragment, and it says when the clip was made.
    for name in ["EV20261218-090100-000002", "EV20261218-090200-000003"] {
        for (folder, letter) in [("Front", "F"), ("Back", "B")] {
            let clip = format!("{name}{letter}.mp4");
            let media = std::fs::read(sd.join(format!("Event/{folder}/{clip}"))).unwrap();
            let m = sd.join(format!("Event/.h_{folder}/{clip}.manifest.json"));
            let json = std::fs::read(&m).unwrap();
            let sig = std::fs::read(m.with_extension("sig")).unwrap();
            let v = dtt_core::incident::verify(&json, &sig, &key, &media);
            assert!(v.is_valid(), "{clip}: {v:?}");
            let j: Value = serde_json::from_slice(&json).unwrap();
            assert_eq!(j["reason"], "marked");
            assert!(j["fragments"].as_array().unwrap().len() >= 30, "{clip}");
            assert!(
                j["started_at"]
                    .as_str()
                    .unwrap()
                    .starts_with("2026-12-18T09:0"),
                "{j}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Clips of this drive that are not in memory any more (it keeps the last six).
#[test]
fn a_clip_of_minutes_ago_is_found_on_the_card() {
    let dir = tempdir("mark-earlier");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let hooks: Vec<Hook> = vec![(
        425_000_000,
        Box::new(|e: &mut Engine| {
            // Clip 1; then the end of clip 2, on the card, and the start of 3, in memory.
            assert_eq!(ask(e, mark(T0 + 30))["ok"], true);
            assert_eq!(ask(e, mark(T0 + 118))["ok"], true);
        }),
    )];
    let mut engine = run(&sd, &data, 435, T0, hooks);
    let m = moments(&mut engine);
    engine.shutdown();
    let id = |n: u32| format!("Event/EV20261218-090{}00-00000{n}", n - 1);
    assert_eq!(m[1]["clip_ids"], serde_json::json!([id(1)]));
    assert_eq!(m[0]["clip_ids"], serde_json::json!([id(2), id(3)]));
    assert_eq!(front(&sd, "Event").len(), 3);
    assert_eq!(front(&sd, "Normal").len(), 5);
    let manifests = std::fs::read_dir(sd.join("Event/.h_Front")).unwrap();
    assert_eq!(manifests.count(), 6);
    let _ = std::fs::remove_dir_all(&dir);
}
