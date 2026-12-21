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
    // What every status poll gets, then the same with the instruments' tables.
    let status = engine.command(Command::Status { detail: false });
    let detailed = engine.command(Command::Status { detail: true });
    let moments = engine.command(Command::Moments);
    let key = engine.device_public_key();
    engine.shutdown();
    let after = engine.ledger_status(true);
    let p = &status["status"]["pipeline"];
    let full = &detailed["status"]["pipeline"];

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

    // The card's time is split: the `write` of each fragment (the slow card's 400 ms are
    // there) and each `fdatasync`, each with its count, mean, longest and quantile bounds.
    let w = &p["writer"];
    assert!(w["write"]["n"].as_u64().unwrap() > 0, "{w}");
    assert!(w["sync"]["n"].as_u64().unwrap() > 0, "{w}");
    assert!(w["write"]["max_ms"].as_f64().unwrap() >= 100.0, "{w}");
    assert!(w["write"]["p95_le_ms"].as_f64().unwrap() > 0.0, "{w}");
    // The histograms' buckets and the slowest op of each kind come with the detail only.
    assert!(
        w["write"].get("le_ms").is_none() && w.get("slowest_by_kind").is_none(),
        "{w}"
    );
    let w = &full["writer"];
    let buckets = w["write"]["le_ms"].as_object().unwrap();
    assert_eq!(
        buckets.values().map(|v| v.as_u64().unwrap()).sum::<u64>(),
        w["write"]["n"].as_u64().unwrap(),
        "{w}"
    );
    let kind = |k: &str| w["slowest_by_kind"][k]["in"].as_str().unwrap_or_default();
    assert!(kind("write").starts_with("write "), "{w}");
    assert!(kind("sync").starts_with("sync "), "{w}");
    assert!(kind("create").starts_with("create "), "{w}");
    assert!(
        w["slowest_by_kind"]["write"]["ms"].as_f64().unwrap() >= 100.0,
        "{w}"
    );

    // The frame ledger, while recording: every access unit of every stream is written, on
    // its way to the card, not recorded, or dropped. Returns what was dropped in all.
    let balance = |l: &serde_json::Value| -> u64 {
        let mut dropped_all = 0;
        let streams = l["streams"].as_object().unwrap();
        assert_eq!(streams.len(), 3, "{l}");
        for (name, s) in streams {
            let u = |k: &str| s[k].as_u64().unwrap();
            assert!(u("fed") > 0, "{name}: {s}");
            assert_eq!(
                u("fed"),
                u("written") + u("in_flight") + u("not_recorded") + u("dropped"),
                "{name}: {s}"
            );
            assert_eq!(s["unaccounted"], 0, "{name}: {s}");
            dropped_all += u("dropped");
        }
        dropped_all
    };
    let ledger = &p["ledger"];
    let lost = balance(ledger);
    assert!(lost > 0, "{ledger}");
    assert_eq!(ledger["lost"].as_u64().unwrap(), lost, "{ledger}");
    assert_eq!(ledger["ok"], false, "{ledger}");
    assert!(ledger["lost_lines"].as_u64().unwrap() > 0, "{ledger}");
    assert!(
        ledger["last_line"]
            .as_str()
            .unwrap_or_default()
            .starts_with("recorderd: frames "),
        "{ledger}"
    );
    // The poll's form is the equation alone: the tables come with the detail.
    assert!(
        ledger["streams"]["front_main"].get("dropped_by").is_none()
            && p.get("threads").is_none()
            && p.get("feeds").is_none()
            && p.get("preflight").is_none(),
        "{p}"
    );
    // With the detail every term has its reasons, and they add up to it: the writer's GOP
    // gate is the per-stream drop counter, and nothing else dropped here.
    let ledger = &full["ledger"];
    assert_eq!(balance(ledger), lost, "{ledger}");
    for (name, s) in ledger["streams"].as_object().unwrap() {
        let sum = |k: &str| -> u64 {
            s[k].as_object()
                .unwrap()
                .values()
                .map(|v| v.as_u64().unwrap())
                .sum()
        };
        assert_eq!(sum("dropped_by"), s["dropped"].as_u64().unwrap(), "{s}");
        assert_eq!(
            sum("not_recorded_by"),
            s["not_recorded"].as_u64().unwrap(),
            "{s}"
        );
        assert_eq!(sum("in_flight_at"), s["in_flight"].as_u64().unwrap(), "{s}");
        assert_eq!(s["dropped_by"]["writer"], d[name]["writer_aus"], "{s}");
        assert_eq!(s["dropped_by"]["queue"], d[name]["queue_aus"], "{s}");
        assert_eq!(s["lost"], s["dropped"], "{name}: {s}");
        // What the writer's gate dropped shows as gaps in the files' presentation times.
        assert_eq!(
            s["file_pts"]["gaps"].as_u64().unwrap() > 0,
            s["dropped"].as_u64().unwrap() > 0,
            "{name}: {s}"
        );
    }
    for k in ["feeds", "threads", "preflight"] {
        assert!(full.get(k).is_some(), "{k}: {full}");
    }
    // After the stop nothing is on its way any more, and the last line says so.
    for (name, s) in after["streams"].as_object().unwrap() {
        assert_eq!(s["in_flight"], 0, "{name}: {s}");
    }
    assert_eq!(balance(&after), after["lost"].as_u64().unwrap(), "{after}");
    let last = after["last_line"].as_str().unwrap_or_default();
    assert!(last.contains("at stop"), "{last}");
    assert!(
        last.contains("front-low") && last.contains(" fed = "),
        "{last}"
    );

    // Every file: a complete reference chain and an error-free decode.
    let files = mp4s(&sd);
    assert!(files.len() >= 6, "{files:?}");
    let mut gaps = 0;
    let mut in_files = std::collections::BTreeMap::<&str, u64>::new();
    for f in &files {
        let c = gop_chain(f, 30, 30).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert!(c.samples > 0, "{}", f.display());
        gaps += c.gaps;
        let pr = probe(f);
        assert_eq!(pr.video_frames, c.samples, "{}", f.display());
        let path = f.to_string_lossy();
        let stream = if path.contains("/.s_Front/") {
            "front_low"
        } else if path.contains("/Front/") {
            "front_main"
        } else {
            "rear_main"
        };
        *in_files.entry(stream).or_default() += c.samples;
    }
    assert!(gaps > 0, "some files must have dropped GOPs");
    // What the ledger calls written is what the files hold, frame for frame.
    for (name, s) in after["streams"].as_object().unwrap() {
        assert_eq!(
            s["written"].as_u64().unwrap(),
            in_files[name.as_str()],
            "{name}: {s}"
        );
    }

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
