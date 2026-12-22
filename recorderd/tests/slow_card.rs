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
//! the card; the marked and impacted sets are protected with valid Incident manifests. The
//! card is slow in the recording's time and not in the test host's ([`HeldCard`]), so what is
//! dropped does not depend on how fast the host is.
//!
//! The card writer's queue carries card work only (S08): a JPEG encoder that takes 1.5 s
//! for a clip's thumbnail, or a still request that holds the encoder, delays no fragment.
//! The thumbnail is encoded on its own thread and only its bytes are queued for the card.
//!
//! And the thumbnail's write never runs beside the engine's own work on the card: a
//! barrier leaves the card writer with nothing to do, also when a thumbnail has just been
//! encoded, so Not an event moves the whole clip set; and a whole-camera stop writes none.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::{gop_chain, mp4s, probe, tempdir};
use dtt_core::media::Camera;
use recorderd::engine::{Command, Engine};
use recorderd::hal::{CardStep, JpegEncoder, JpegSize};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

/// The picture the slow encoder gives.
const PICTURE: [u8; 6] = [0xff, 0xd8, 0xff, 0xe0, 0xff, 0xd9];

/// Longest wait for something that happens at once unless the product is at fault.
const AT_MOST: Duration = Duration::from_secs(30);

/// An encoder that takes `ms` for a picture, as the camera's does while it waits for one
/// (it gives up after 1.5 s), and does not end before the test lets it.
struct SlowJpeg {
    ms: u64,
    /// The threads the encodes ran on, in order of their beginnings.
    began: Arc<Mutex<Vec<String>>>,
    /// How many of them may end.
    may_end: Arc<AtomicU64>,
}

impl JpegEncoder for SlowJpeg {
    fn encode(&mut self, _camera: Camera, _size: JpegSize) -> std::io::Result<Vec<u8>> {
        let nth = {
            let mut b = self.began.lock().unwrap();
            b.push(std::thread::current().name().unwrap_or("?").to_owned());
            b.len() as u64
        };
        std::thread::sleep(Duration::from_millis(self.ms));
        let end = Instant::now() + AT_MOST;
        while self.may_end.load(Ordering::SeqCst) < nth {
            if Instant::now() >= end {
                return Err(std::io::Error::other("the test never let the encode end"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(PICTURE.to_vec())
    }
}

/// Waits for `what`, at most [`AT_MOST`].
fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + AT_MOST;
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// While the encoder is busy, and cannot end before this returns: the card writer does
/// everything it was given and is idle, and every front frame it was given is on the card.
/// An encode in the card writer's queue, or one the engine waits for, would still be there
/// when the barrier returns, or never let the test come here. (Not judged by the longest
/// write, sync or input: those are the test host's disk. One `fdatasync` took 800 ms on a
/// busy one, where the test allowed 500 ms.)
///
/// Returns the thumbnail helper's counters.
fn card_writer_is_free(e: &mut Engine, at_least: u64) -> Value {
    e.writer_barrier();
    let st = e.command(Command::Status { detail: true });
    let p = &st["status"]["pipeline"];
    assert!(p["thumbs"]["pending"].as_u64().unwrap() >= 1, "{p}");
    assert_eq!(p["writer"]["bytes"], 0, "{p}");
    let front = &p["ledger"]["streams"]["front_main"];
    assert!(front["written"].as_u64().unwrap() >= at_least, "{p}");
    assert_eq!(front["dropped"], 0, "{p}");
    p["thumbs"].clone()
}

/// The thumbnails on the card, by path.
fn thumbnails(sd: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = walk(sd)
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("/.t_"))
        .collect();
    v.sort();
    v
}

#[test]
fn a_thumbnail_encoder_that_takes_1500_ms_delays_no_fragment() {
    let dir = tempdir("slow-thumb");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(14);
    spec.writer_thread = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let began: Arc<Mutex<Vec<String>>> = Arc::default();
    let may_end: Arc<AtomicU64> = Arc::default();
    *engine.jpeg().lock().unwrap() = Box::new(SlowJpeg {
        ms: 1500,
        began: began.clone(),
        may_end: may_end.clone(),
    });
    // The front clip's thumbnail is being encoded for the first 4 s of the recording, the
    // rear's until 9 s.
    let front: Hook = {
        let (began, may_end) = (began.clone(), may_end.clone());
        (
            4_000_000,
            Box::new(move |e: &mut Engine| {
                wait_for("no encode", || began.lock().unwrap().len() == 1);
                let t = card_writer_is_free(e, 60);
                assert_eq!(
                    (&t["thread"], &t["asked"], &t["encoded"]),
                    (&Value::from(true), &Value::from(2), &Value::from(0)),
                    "{t}"
                );
                may_end.store(1, Ordering::SeqCst);
            }),
        )
    };
    let rear: Hook = {
        let (began, may_end, card) = (began.clone(), may_end.clone(), sd.clone());
        (
            9_000_000,
            Box::new(move |e: &mut Engine| {
                wait_for("no second encode", || began.lock().unwrap().len() == 2);
                let t = card_writer_is_free(e, 180);
                assert_eq!(t["encoded"], 1, "{t}");
                // The first picture went to the card meanwhile.
                assert_eq!(thumbnails(&card).len(), 1);
                may_end.store(2, Ordering::SeqCst);
            }),
        )
    };
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            hooks: vec![front, rear],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(engine.thumb_barrier(AT_MOST), "still encoding");
    engine.writer_barrier();
    let detailed = engine.command(Command::Status { detail: true });
    engine.shutdown();
    let p = &detailed["status"]["pipeline"];

    // The encodes ran on the helper, and what the card writer did for a thumbnail is timed
    // under its own name. (Before S08 it was the encode, with every fragment of that time
    // queued behind it.)
    assert_eq!(*began.lock().unwrap(), ["thumb", "thumb"]);
    let w = &p["writer"];
    assert_eq!(w["slowest_by_kind"]["thumbnail"]["in"], "thumbnail", "{w}");
    assert_eq!(p["dropped_aus"], 0, "{p}");
    // Both thumbnails came, each under its clip's name, and the helper's time shows.
    let after = engine.pipeline_detail();
    assert_eq!(after["thumbs"]["encoded"], 2, "{after}");
    assert_eq!(after["thumbs"]["dropped"], 0, "{after}");
    assert!(
        after["thumbs"]["slowest_encode_ms"].as_f64().unwrap() >= 1500.0,
        "{after}"
    );
    let thumbs = thumbnails(&sd);
    let names: Vec<String> = thumbs
        .iter()
        .map(|p| p.strip_prefix(&sd).unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "Normal/.t_Back/NO20261218-090000-000001B.jpg",
            "Normal/.t_Front/NO20261218-090000-000001F.jpg",
        ]
    );
    for t in &thumbs {
        assert_eq!(std::fs::read(t).unwrap(), PICTURE, "{}", t.display());
    }
    for f in mp4s(&sd) {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_still_request_that_holds_the_encoder_delays_no_fragment() {
    let dir = tempdir("held-thumb");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(10);
    spec.writer_thread = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    // A still request has the encoder (the phone's stills share its lock) from the start until
    // 1.2 s after the look at the card writer, 3 s into the recording.
    let jpeg = engine.jpeg();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (looked_tx, looked_rx) = std::sync::mpsc::channel();
    let still = std::thread::spawn(move || {
        let _encoder = jpeg.lock().unwrap();
        held_tx.send(()).unwrap();
        let looked = looked_rx.recv_timeout(AT_MOST).is_ok();
        std::thread::sleep(Duration::from_millis(1200));
        looked
    });
    held_rx.recv().unwrap();
    let look: Hook = (
        3_000_000,
        Box::new(move |e: &mut Engine| {
            let t = card_writer_is_free(e, 30);
            assert_eq!(t["encoded"], 0, "{t}");
            looked_tx.send(()).unwrap();
        }),
    );
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            hooks: vec![look],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(still.join().unwrap(), "the recording waited for the still");
    assert!(engine.thumb_barrier(AT_MOST), "still encoding");
    engine.writer_barrier();
    let detailed = engine.command(Command::Status { detail: true });
    engine.shutdown();
    let p = &detailed["status"]["pipeline"];

    let w = &p["writer"];
    assert_eq!(w["slowest_by_kind"]["thumbnail"]["in"], "thumbnail", "{w}");
    assert_eq!(p["dropped_aus"], 0, "{p}");
    // The helper waited for the encoder instead, and the thumbnails came after it.
    assert!(
        p["thumbs"]["slowest_encode_ms"].as_f64().unwrap() >= 1200.0,
        "{p}"
    );
    assert_eq!(p["thumbs"]["encoded"], 2, "{p}");
    assert_eq!(thumbnails(&sd).len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The size of the picture the gated encoder gives: large enough that writing it takes
/// the card writer a moment, so a write that only began when a barrier returned is not yet
/// whole when the test looks.
const BIG_PICTURE: usize = 4 << 20;

/// An encoder that gives no picture until the test opens its gate: the thumbnail helper
/// waits in it, and the test decides when the thumbnails are encoded.
struct GatedJpeg {
    open: Arc<AtomicBool>,
}

impl JpegEncoder for GatedJpeg {
    fn encode(&mut self, _camera: Camera, _size: JpegSize) -> std::io::Result<Vec<u8>> {
        let end = Instant::now() + Duration::from_secs(30);
        while !self.open.load(Ordering::SeqCst) {
            if Instant::now() >= end {
                return Err(std::io::Error::other("the gate never opened"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(vec![0xd8; BIG_PICTURE])
    }
}

/// A run on the card writer's thread whose two thumbnails (front and rear) are encoded
/// only when the gate opens, with an impact at 2 s if `event`: the clip set is in `Event`
/// from then on. `at_5_s` is called 5 s in, with the gate still shut.
fn gated_run(
    tag: &str,
    event: bool,
    at_5_s: impl FnOnce(&mut Engine, &std::path::Path, &dyn Fn(&mut Engine)) + 'static,
) -> (std::path::PathBuf, Engine) {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(8);
    spec.writer_thread = true;
    if event {
        spec.impacts = vec![(2_000_000, 3.0)];
    }
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let open: Arc<AtomicBool> = Arc::default();
    *engine.jpeg().lock().unwrap() = Box::new(GatedJpeg { open: open.clone() });
    let card = sd.clone();
    let hooks: Vec<Hook> = vec![(
        5_000_000,
        Box::new(move |e: &mut Engine| {
            // Opens the gate and waits until the helper has encoded both thumbnails. No
            // input is handled meanwhile, so they wait for the engine to take them.
            let encode = move |e: &mut Engine| {
                open.store(true, Ordering::SeqCst);
                let end = Instant::now() + Duration::from_secs(20);
                loop {
                    let t = e.pipeline_detail()["thumbs"].clone();
                    if t["encoded"] == 2 && t["pending"] == 0 {
                        break;
                    }
                    assert!(Instant::now() < end, "thumbnails not encoded: {t}");
                    std::thread::sleep(Duration::from_millis(2));
                }
            };
            at_5_s(e, &card, &encode);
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
    (dir, engine)
}

/// The thumbnails under `sd` as `(path relative to the card, length)`.
fn thumbnail_sizes(sd: &std::path::Path) -> Vec<(String, u64)> {
    thumbnails(sd)
        .iter()
        .map(|p| {
            (
                p.strip_prefix(sd).unwrap().to_string_lossy().into_owned(),
                std::fs::metadata(p).unwrap().len(),
            )
        })
        .collect()
}

/// A barrier is what the engine waits for before it reads, moves or deletes files on the
/// card itself. When it returns, the card writer has nothing left to do: the thumbnails
/// that were encoded before it are on the card, whole, and none is queued behind it.
/// (As S08 first had it, the barrier's caller took the encoded thumbnails after the wait
/// and queued their writes then: they ran beside whatever the caller did next.)
#[test]
fn a_barrier_leaves_the_card_writer_idle_though_a_thumbnail_was_just_encoded() {
    let seen: Arc<Mutex<Vec<(String, u64)>>> = Arc::default();
    let s = seen.clone();
    let (dir, engine) = gated_run("barrier-thumb", true, move |e, sd, encode| {
        assert_eq!(thumbnails(sd).len(), 0, "the gate is shut");
        encode(e);
        e.writer_barrier();
        // At once, before the engine does anything else.
        *s.lock().unwrap() = thumbnail_sizes(sd);
        assert_eq!(e.counters.thumbnails, 2);
    });
    let whole = BIG_PICTURE as u64;
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (
                "Event/.t_Back/EV20261218-090000-000001B.jpg".to_owned(),
                whole
            ),
            (
                "Event/.t_Front/EV20261218-090000-000001F.jpg".to_owned(),
                whole
            ),
        ],
        "on the card when the barrier returned"
    );
    assert_eq!(engine.pipeline_detail()["thumbs"]["dropped"], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Not an event with the thumbnails of the set just encoded: they are written under the
/// `Event` name before the engine looks at the card, and move to `Normal` with the clips.
/// Nothing stays behind in `Event`. (A thumbnail written there after the engine had
/// listed the set stayed behind alone, and listed as a protected clip set of one picture.)
#[test]
fn not_an_event_moves_a_thumbnail_that_was_just_encoded_with_its_clip_set() {
    let (dir, engine) = gated_run("not-event-thumb", true, |e, sd, encode| {
        encode(e);
        let r = e.command(Command::NotEvent {
            ids: vec!["Event/EV20261218-090000-000001".into()],
            by: None,
        });
        assert_eq!(
            r["moved"]["Event/EV20261218-090000-000001"], "Normal/NO20261218-090000-000001",
            "{r}"
        );
        // Whatever the card writer still had to do is done before the card is looked at.
        e.writer_barrier();
        let left: Vec<_> = walk(&sd.join("Event"));
        assert_eq!(left, Vec::<std::path::PathBuf>::new(), "left in Event");
    });
    let sd = dir.join("sd");
    let whole = BIG_PICTURE as u64;
    assert_eq!(
        thumbnail_sizes(&sd),
        [
            (
                "Normal/.t_Back/NO20261218-090000-000001B.jpg".to_owned(),
                whole
            ),
            (
                "Normal/.t_Front/NO20261218-090000-000001F.jpg".to_owned(),
                whole
            ),
        ]
    );
    let sets = recorderd::storage::scan(&sd);
    assert!(
        sets.iter().all(|s| s.id().starts_with("Normal/")),
        "{sets:?}"
    );
    assert_eq!(engine.counters.write_errors, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A whole-camera stop (the power is going) writes no thumbnail, not even one that was
/// encoded before it: the card writer's time is the clips'. (The stop used to forget the
/// thumbnails only after its barriers, each of which had queued what was encoded by then.)
#[test]
fn a_whole_camera_stop_writes_no_thumbnail() {
    let (dir, engine) = gated_run("stop-thumb", false, |e, sd, encode| {
        encode(e);
        let r = e.command(Command::PrepareShutdown {
            reason: "power_loss".into(),
        });
        assert_eq!(r["closed"], true, "{r}");
        e.writer_barrier();
        assert_eq!(thumbnails(sd).len(), 0, "written by the stop");
        assert_eq!(e.counters.thumbnails, 0);
        assert_eq!(e.pipeline_detail()["thumbs"]["dropped"], 2);
    });
    let sd = dir.join("sd");
    assert_eq!(thumbnails(&sd).len(), 0, "written after the stop");
    assert_eq!(engine.pipeline_detail()["thumbs"]["encoded"], 2);
    // The clips themselves are whole.
    let clips = mp4s(&sd);
    assert!(clips.len() >= 3, "{clips:?}");
    for f in clips {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// How long the slow card holds one fragment's write, in the recording's time: several
/// seconds of video queue behind it, more than the budget of the test takes.
const HOLD_US: u64 = 4_800_000;

/// How long a held write waits for a recording clock that stands still. An engine input that
/// waits for the card never lets the clock go on, however long this is.
const CLOCK_STOPPED: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Held {
    /// The recording's time.
    now_us: u64,
    /// The card writer is held in a write until then.
    until_us: Option<u64>,
    /// The clock stood still under a held write: an engine input waited for the card.
    engine_waited: bool,
}

/// A card that is slow in the recording's time. While `slow_ms` is set, each fragment's write
/// ends [`HOLD_US`] of the recording after it began (and takes `slow_ms` of real time on the
/// card writer, for the instruments). While it is not, the card keeps up, whatever the test
/// host's own `fdatasync` takes: before every frame the recording waits, outside the engine,
/// until the card writer has written what is queued or is held.
///
/// The test used to run at twelve times real time against 400 ms of real time per write.
/// Then the host's own disk was too slow a card all the time (on a Mac a mean of 40 ms per
/// write and 25 ms per `fdatasync`, where three streams left 28 ms for a fragment), and in
/// some runs the low-resolution stream found no room at any key frame of the second clip
/// set: all of its frames there were dropped, rightly, and that set had no
/// low-resolution file.
#[derive(Default)]
struct HeldCard {
    state: Mutex<Held>,
    moved: Condvar,
}

impl HeldCard {
    /// On the card writer: a fragment was written, and the slow card is not done with it.
    fn hold(&self) {
        let mut s = self.state.lock().unwrap();
        let until = s.now_us + HOLD_US;
        s.until_us = Some(until);
        while s.now_us < until && !s.engine_waited {
            let before = s.now_us;
            let (next, wait) = self.moved.wait_timeout(s, CLOCK_STOPPED).unwrap();
            s = next;
            s.engine_waited |= wait.timed_out() && s.now_us == before;
        }
        s.until_us = None;
    }

    /// Between two engine inputs: the recording's time is `at_us` now.
    fn advance(&self, e: &Engine, at_us: u64) {
        self.settle(e);
        self.state.lock().unwrap().now_us = at_us;
        self.moved.notify_all();
        self.settle(e);
    }

    /// Waits until no media is queued, or the card writer is held in a write.
    fn settle(&self, e: &Engine) {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            {
                let s = self.state.lock().unwrap();
                if s.until_us.is_some_and(|t| t > s.now_us) {
                    return;
                }
            }
            let w = e.pipeline_status()["writer"].take();
            if w["bytes"] == 0 {
                return;
            }
            assert!(Instant::now() < end, "the card writer is stuck: {w}");
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    fn engine_waited(&self) -> bool {
        self.state.lock().unwrap().engine_waited
    }
}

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
    let card: Arc<HeldCard> = Arc::default();
    let (c, slow_ms) = (card.clone(), latency.clone());
    *env.storage.on_step.lock().unwrap() = Some(Box::new(move |step: &CardStep<'_>| {
        if matches!(step, CardStep::Written { .. }) && slow_ms.load(Ordering::Relaxed) > 0 {
            c.hold();
        }
    }));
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
    // A status poll, as the shell and the phone make them: also while a write is held.
    let poll = |at: u64, into: &Arc<Mutex<Value>>| -> Hook {
        let into = into.clone();
        (
            at,
            Box::new(move |e: &mut Engine| {
                let mut st = e.command(Command::Status { detail: false });
                *into.lock().unwrap() = st["status"]["pipeline"].take();
            }),
        )
    };
    let (before, during): (Arc<Mutex<Value>>, Arc<Mutex<Value>>) = Default::default();
    // The recording's time goes on frame by frame.
    let mut hooks: Vec<Hook> = (0..75 * 30)
        .map(|i| -> Hook {
            let (at, c) = (i * 1_000_000 / 30, card.clone());
            (at, Box::new(move |e: &mut Engine| c.advance(e, at)))
        })
        .collect();
    hooks.extend([
        poll(15_000_000, &before),
        slow(15_000_000, 400),
        mark(20_000_000),
        mark(24_000_000),
        slow(30_000_000, 0),
        slow(42_000_000, 400),
        poll(52_000_000, &during),
        slow(54_000_000, 0),
        // Covers the next set from its start (protected from byte 0).
        mark(58_000_000),
    ]);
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
    // Only the slow card made it drop.
    let before = before.lock().unwrap();
    assert_eq!(before["dropped_aus"], 0, "{before}");
    // The report line of the second slow window names streams and GOPs.
    let during = during.lock().unwrap();
    let report = during["last_report"].as_str().unwrap_or_default();
    assert!(
        report.contains("front-low AUs (") && report.contains("at the card writer"),
        "{report}"
    );
    // The engine never waited on the card: a held write goes on only between two inputs, so
    // an input that waited for one would have stood there until the write gave up.
    // (Not judged by the longest input: with stderr in a file on the disk that is being
    // synced, the engine's own log lines took up to 470 ms on the test host.)
    assert!(!card.engine_waited(), "the engine waited for the card: {p}");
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
    let mut names: Vec<_> = files
        .iter()
        .map(|f| f.strip_prefix(&sd).unwrap().to_string_lossy())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "Event/.s_Front/EV20261218-090000-000001F.mp4",
            "Event/.s_Front/EV20261218-090100-000002F.mp4",
            "Event/Back/EV20261218-090000-000001B.mp4",
            "Event/Back/EV20261218-090100-000002B.mp4",
            "Event/Front/EV20261218-090000-000001F.mp4",
            "Event/Front/EV20261218-090100-000002F.mp4",
        ]
    );
    let mut gaps = 0;
    let mut in_files = std::collections::BTreeMap::<&str, u64>::new();
    for f in &files {
        let c = gop_chain(f, 30, 30).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert!(c.samples > 0, "{}", f.display());
        gaps += c.gaps;
        // The second set began after the card had caught up: all of its 15 s are there.
        if f.to_string_lossy().contains("-000002") {
            assert_eq!((c.samples, c.gaps), (15 * 30, 0), "{}", f.display());
        }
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
