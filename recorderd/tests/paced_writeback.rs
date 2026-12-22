//! Paced write-back through the engine (README "Write-back paced by the card writer"). Who
//! paces the write-back changes when the card is asked to take a fragment's bytes and
//! nothing else: the same recording leaves the same files, the card writer takes the same
//! steps in the same order (so a power cut keeps the same bytes), and status names the
//! setting, so the two arms of a comparison on the camera can be told apart from their
//! status alone. The pacing rule itself, with fragments of several slices, is tested where
//! it lives (`writer.rs`); the simulation's fragments are far smaller than a slice.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use common::{CardEvent, StepLog, mp4s, tempdir};
use recorderd::runner::{SimOptions, queue, run_merged};
use recorderd::writer::{SLICE_BYTES, Writeback};
use serde_json::{Value, json};

/// One recording: its clips by name, the card writer's steps, and status at its end.
struct Run {
    files: BTreeMap<String, Vec<u8>>,
    log: StepLog,
    /// How many of the log's events were there before the stop. The stop closes the open
    /// clips in no fixed order (two runs of one setting differ there), so the order of the
    /// steps is compared up to it.
    before_stop: usize,
    brief: Value,
    detail: Value,
}

/// 70 s with an impact: a protected clip set with its journals and its bursts, the cut to
/// the next set, and a set of the loop's.
fn record(tag: &str, writeback: Writeback, writer_thread: bool) -> Run {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(70);
    spec.impacts = vec![(6_000_000, 3.0)];
    spec.writeback = writeback;
    spec.writer_thread = writer_thread;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let log: Arc<Mutex<StepLog>> = Arc::default();
    let l = log.clone();
    *env.storage.on_step.lock().unwrap() = Some(Box::new(move |step| l.lock().unwrap().step(step)));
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
    let before_stop = log.lock().unwrap().events.len();
    engine.shutdown();
    let (brief, detail) = (engine.pipeline_status(), engine.pipeline_detail());
    *env.storage.on_step.lock().unwrap() = None;
    let files = mp4s(&sd)
        .into_iter()
        .map(|p| {
            let rel = p.strip_prefix(&sd).unwrap().to_string_lossy().into_owned();
            (rel, std::fs::read(&p).unwrap())
        })
        .collect();
    let log = std::mem::take(&mut *log.lock().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
    Run {
        files,
        log,
        before_stop,
        brief,
        detail,
    }
}

/// The steps before the stop that say what the card holds for certain, journal steps left
/// out: the hasher has its own thread, so where its lines fall between two writes is not
/// fixed.
fn media_steps(run: &Run) -> Vec<CardEvent> {
    run.log.events[..run.before_stop]
        .iter()
        .copied()
        .filter(|e| !matches!(e, CardEvent::JournalCreated | CardEvent::JournalLines))
        .collect()
}

#[test]
fn the_same_recording_whoever_paces_the_write_back() {
    let paced = record("paced-writeback", Writeback::Paced, false);
    let kernel = record("kernel-writeback", Writeback::Kernel, false);
    let threaded = record("paced-writeback-thread", Writeback::Paced, true);

    // The same clips with the same bytes.
    assert_eq!(paced.files.len(), 6, "{:?}", paced.files.keys());
    for other in [&kernel, &threaded] {
        assert_eq!(
            paced.files.keys().collect::<Vec<_>>(),
            other.files.keys().collect::<Vec<_>>()
        );
        for (name, bytes) in &paced.files {
            assert!(other.files[name] == *bytes, "{name} differs");
        }
    }
    // The same writes and syncs in the same order: a power cut keeps what it kept.
    let steps = media_steps(&paced);
    assert!(steps.len() > 300, "{} steps", steps.len());
    assert!(steps == media_steps(&kernel), "the steps differ");

    // Status names the setting in its short form, the one every poll gets.
    for (run, mode) in [(&paced, "paced"), (&kernel, "kernel"), (&threaded, "paced")] {
        assert_eq!(
            run.brief["writer"]["writeback"],
            json!({"mode": mode}),
            "{}",
            run.brief["writer"]
        );
        assert!(run.brief["writer"].get("vm").is_none());
        // And what `sd.state: slow` is judged by, in every status: the share of the last
        // 10 s spent writing and the line it is slow above. Paced, that share is the card's
        // duty and the line is near all of the time; left to the kernel it is as it was.
        let busy = &run.brief["writer"]["busy"];
        let line = if mode == "paced" {
            recorderd::storage::PACED_BUSY_SLOW
        } else {
            recorderd::storage::BUSY_SLOW
        };
        assert_eq!(busy["slow_above"], line, "{busy}");
        assert!(busy["share"].as_f64().is_some_and(|s| s >= 0.0), "{busy}");
        assert!(busy["slow_reports"].is_u64(), "{busy}");
        assert_eq!(run.detail["writer"]["busy"]["slow_above"], line);
        let wb = &run.detail["writer"]["writeback"];
        assert_eq!(wb["mode"], mode, "{wb}");
        assert_eq!(wb["slice_bytes"], SLICE_BYTES, "{wb}");
        assert_eq!(wb["wait_errors"], 0, "{wb}");
        assert!(wb["slice"]["le_ms"].is_object(), "{wb}");
        assert!(wb["start"]["le_ms"].is_object(), "{wb}");
        assert!(wb["wait"]["le_ms"].is_object(), "{wb}");
        // How long media waited in the card writer's queue: with the instruments only.
        assert!(run.brief["writer"].get("backlog").is_none());
        let backlog = &run.detail["writer"]["backlog"];
        assert_eq!(
            backlog["over_ms"],
            recorderd::writer::BACKLOG_MS,
            "{backlog}"
        );
        assert_eq!(backlog["now"]["ms"], 0, "{backlog}");
        assert!(backlog["n"].is_u64() && backlog["longest"]["ms"].is_u64());
        // Beside it the kernel's dirty limits as they are now: all six by name, a number
        // each on Linux and `null` where there is no /proc/sys/vm to read.
        let vm = run.detail["writer"]["vm"].as_object().expect("writer.vm");
        let mut keys: Vec<&str> = vm.keys().map(String::as_str).collect();
        keys.sort_unstable(); // `preserve_order` in a workspace build, see feed_gop.rs
        assert_eq!(
            keys,
            [
                "dirty_background_bytes",
                "dirty_background_ratio",
                "dirty_bytes",
                "dirty_expire_centisecs",
                "dirty_ratio",
                "dirty_writeback_centisecs",
            ]
        );
        assert!(vm.values().all(|v| v.is_u64() || v.is_null()), "{vm:?}");
    }

    // Paced: the card was asked for whole pages, the waits were for the oldest range, and
    // never more than two slices were on their way. What status says is what the steps say.
    for run in [&paced, &threaded] {
        let p = &run.log.paced;
        assert_eq!(p.wrong, Vec::<String>::new());
        assert!(p.started > 0, "{p:?}");
        assert!(p.max_held <= 2 * SLICE_BYTES as u64, "{p:?}");
        assert_eq!(p.held, 0, "ranges left after the stop: {p:?}");
        let wb = &run.detail["writer"]["writeback"];
        assert_eq!(wb["max_held_bytes"], p.max_held, "{wb}");
        assert_eq!(wb["wait"]["n"], p.done, "{wb}");
        // Every request to the card to take a range was timed.
        assert_eq!(wb["start"]["n"], p.started, "{wb}");
        // One slice a fragment here: every fragment is smaller than a slice.
        assert_eq!(
            wb["slice"]["n"], run.detail["writer"]["writev"]["fragments"],
            "{wb}"
        );
    }
    // Kernel: the card writer starts and waits for nothing itself.
    let p = &kernel.log.paced;
    assert_eq!((p.started, p.done, p.max_held), (0, 0, 0), "{p:?}");
    let wb = &kernel.detail["writer"]["writeback"];
    assert_eq!(wb["max_held_bytes"], 0, "{wb}");
    assert_eq!(wb["wait"]["n"], 0, "{wb}");
    // One request a fragment, timed as well.
    assert_eq!(
        wb["start"]["n"], kernel.detail["writer"]["writev"]["fragments"],
        "{wb}"
    );
    assert_eq!(
        wb["slice"]["n"], kernel.detail["writer"]["writev"]["fragments"],
        "{wb}"
    );
}
