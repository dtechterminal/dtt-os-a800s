//! CAMERA-ISSUES R20 regression: marks and protects while recording on a slow card. On the
//! camera (drive of 20 Dec 2026) the engine thread did every card write, fsync, rename and
//! journal line itself; when the card was slow the queue filled and access units were dropped
//! one by one, so clips (and Android Auto's live view) got P-frames whose references were gone:
//! 239 "Could not find ref with POC" errors in one rear clip.
//!
//! Here the card writer runs on its thread, the card is slow in two windows, and the writer
//! budget is small, so the engine must drop. Every file written must still decode without a
//! single error (ffprobe) and hold a complete reference chain (test-side GOP check); drops are
//! whole GOPs, low-resolution streams first, counted and reported; the engine never waits on
//! the card; the marked and impacted sets are protected with valid Incident manifests.

mod common;

use std::sync::atomic::Ordering;

use common::{gop_chain, mp4s, probe, tempdir};
use recorderd::engine::{Command, Engine};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};

#[test]
fn marks_and_protects_on_a_slow_card_drop_whole_gops_and_never_stall_the_engine() {
    let dir = tempdir("slow-card");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(75);
    spec.writer_thread = true;
    spec.writer_bytes = 1 << 20;
    // An impact inside the first slow window: a gsensor protect of the open set.
    spec.impacts = vec![(48_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let latency = env.storage.latency_ms.clone();
    let slow = |at: u64, ms: u64| -> Hook {
        let l = latency.clone();
        (
            at,
            Box::new(move |_: &mut Engine| l.store(ms, Ordering::Relaxed)),
        )
    };
    let mark = |at: u64| -> Hook {
        (
            at,
            Box::new(|e: &mut Engine| {
                let r = e.command(Command::Mark {
                    at: None,
                    pre_s: 5,
                    post_s: 10,
                    by: Some("owner".into()),
                });
                assert_eq!(r["ok"], true, "{r}");
            }),
        )
    };
    let hooks: Vec<Hook> = vec![
        slow(15_000_000, 400),
        mark(20_000_000),
        mark(24_000_000),
        slow(30_000_000, 0),
        slow(42_000_000, 400),
        slow(54_000_000, 0),
        // Covers the next set from its start (protected from byte 0).
        mark(58_000_000),
    ];
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            hooks,
            speed: Some(12.0),
            ..Default::default()
        },
    )
    .unwrap();
    let status = engine.command(Command::Status);
    let moments = engine.command(Command::Moments);
    let key = engine.device_public_key();
    engine.shutdown();
    let p = &status["status"]["pipeline"];

    // Drops happened, at the writer, whole GOPs, low-resolution first.
    let d = &p["dropped"];
    let n = |s: &str, k: &str| d[s][k].as_u64().unwrap();
    let (main, low) = (n("front_main", "writer_aus"), n("front_low", "writer_aus"));
    assert!(low > 0, "{p}");
    assert!(n("front_low", "writer_gops") > 0, "{p}");
    assert!(low >= main, "low-resolution streams go first: {p}");
    assert!(p["dropped_aus"].as_u64().unwrap() >= low + main);
    assert_eq!(p["writer"]["thread"], true);
    assert!(p["writer"]["max_bytes"].as_u64().unwrap() > 0);
    // The report line names streams and GOPs.
    let report = p["last_report"].as_str().unwrap_or_default();
    assert!(
        report.contains("front-low AUs (") && report.contains("at the card writer"),
        "{report}"
    );
    // The engine never waited on the card: each slow write took 400 ms on the writer, so one
    // input that waited for one would take that long. (Alone this runs well under 100 ms; the
    // margin is for a loaded test host.)
    let worst = p["engine"]["slowest"]["ms"].as_f64().unwrap();
    assert!(worst < 250.0, "engine stalled {worst} ms: {p}");
    assert!(
        p["writer"]["slowest"]["ms"].as_f64().unwrap() >= 100.0,
        "{p}"
    );

    // Every file: a complete reference chain and an error-free decode.
    let files = mp4s(&sd);
    assert!(files.len() >= 6, "{files:?}");
    let mut gaps = 0;
    for f in &files {
        let c = gop_chain(f, 30, 30).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert!(c.samples > 0, "{}", f.display());
        gaps += c.gaps;
        let pr = probe(f);
        assert_eq!(pr.video_frames, c.samples, "{}", f.display());
    }
    assert!(gaps > 0, "some files must have dropped GOPs");

    // The marked and impacted sets are protected, the moments saved, the manifests valid.
    for m in moments["items"].as_array().unwrap() {
        assert_eq!(m["state"], "saved", "{moments}");
    }
    let event: Vec<_> = files
        .iter()
        .filter(|f| f.to_string_lossy().contains("/Event/"))
        .collect();
    assert!(event.len() >= 6, "{event:?}");
    let manifests: Vec<_> = walk(&sd)
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(".manifest.json"))
        .collect();
    assert!(manifests.len() >= 4, "{manifests:?}");
    for m in &manifests {
        let hdir = m.parent().unwrap();
        let cam = hdir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches(".h_")
            .to_owned();
        let clip = m
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_end_matches(".manifest.json")
            .to_owned();
        let media = hdir.parent().unwrap().join(cam).join(&clip);
        let v = dtt_core::incident::verify(
            &std::fs::read(m).unwrap(),
            &std::fs::read(m.with_extension("sig")).unwrap(),
            &key,
            &std::fs::read(&media).unwrap(),
        );
        assert!(v.is_valid(), "{}: {v:?}", media.display());
    }
    assert!(
        !walk(&sd)
            .iter()
            .any(|p| p.to_string_lossy().ends_with(".partial")),
        "no journals left"
    );
    // A clean stop after the writer drained.
    assert!(data.join(recorderd::recovery::CLEAN_MARK).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}
