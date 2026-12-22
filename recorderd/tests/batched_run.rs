//! A run on the camera's path (`run_threads`: real feed threads, the queue, the engine, the
//! card writer, in real time) with `engine_batch_ms=100` and `mic_idle=1`: every frame is
//! recorded, the engine wakes some ten times a second and not for each input, a rear camera
//! that is plugged in is recorded although its frames stayed in the feed until then, and the
//! microphone is not read while sound recording is off. One test, and a test binary of
//! its own: the switches, the feeds and the queue are process-wide.

mod common;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant};

use common::{StopAtEnd, Wall, gop_chain, mp4s, probe, tempdir, wait_for, wait_until};
use recorderd::engine::{Command, Input};
use recorderd::hal::{
    AccessUnit, AudioConfig, AudioFrame, AudioSource, Clock, MotionSample, MotionSensor, StreamId,
    StreamInfo, VideoSource,
};
use recorderd::ledger::{FEEDS, FeedState};
use recorderd::pipeline::{AUDIO_SLOT, slot};
use recorderd::presence::{PresenceConfig, RearSignal, spawn_poller};
use recorderd::runner::{QUEUED_BYTES, Sources, queue, run_threads, send_now, set_capture_clock};
use recorderd::tune::TUNE;
use serde_json::{Value, json};

const SOON: Duration = Duration::from_secs(20);
/// Seconds of media there are; the run ends when the test has seen what it wants.
const SECONDS: u64 = 60;

/// A simulated stream delivered like an encoder's, until the test ends it.
struct Paced {
    inner: Box<dyn VideoSource>,
    t0: Instant,
    over: Arc<AtomicBool>,
}

impl VideoSource for Paced {
    fn info(&self) -> StreamInfo {
        self.inner.info()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.over.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let Some(au) = self.inner.next_au()? else {
            return Ok(None);
        };
        wait_until(self.t0, au.pts_us);
        Ok(Some(au))
    }
}

/// A microphone in real time that keeps what nobody reads: read again it has old frames, and
/// leaves them out when it is told that it was not read.
struct Mic {
    inner: Box<dyn AudioSource>,
    t0: Instant,
    over: Arc<AtomicBool>,
    resumed: Arc<AtomicU64>,
    from_us: u64,
}

impl AudioSource for Mic {
    fn config(&self) -> AudioConfig {
        self.inner.config()
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        while !self.over.load(Ordering::SeqCst) {
            let Some(f) = self.inner.next_frame()? else {
                return Ok(None);
            };
            if f.pts_us >= self.from_us {
                wait_until(self.t0, f.pts_us);
                return Ok(Some(f));
            }
        }
        Ok(None)
    }

    fn resumed(&mut self) {
        self.from_us = self.t0.elapsed().as_micros() as u64;
        self.resumed.fetch_add(1, Ordering::SeqCst);
    }
}

/// A G-sensor at rest, 100 readings a second.
struct Still(Instant, Arc<AtomicBool>);

impl MotionSensor for Still {
    fn next_sample(&mut self) -> io::Result<Option<MotionSample>> {
        std::thread::sleep(Duration::from_millis(10));
        Ok((!self.1.load(Ordering::SeqCst)).then(|| MotionSample {
            mono_us: self.0.elapsed().as_micros() as u64,
            accel_g: [0.0, 0.0, 1.0],
            gyro_dps: None,
        }))
    }
}

/// The rear camera's plug, as the decoder sees it.
struct Plug(Arc<AtomicBool>);

impl RearSignal for Plug {
    fn status(&mut self) -> Option<u32> {
        Some(if self.0.load(Ordering::SeqCst) { 2 } else { 1 })
    }
}

fn ask(tx: &SyncSender<Input>, c: Command) -> Value {
    let (rtx, rrx) = mpsc::channel();
    assert!(send_now(tx, Input::Command(c, rtx)));
    rrx.recv_timeout(SOON).expect("an answer")
}

fn sound(tx: &SyncSender<Input>, on: bool) {
    let values = json!({"audio": on}).as_object().unwrap().clone();
    let r = ask(tx, Command::SettingsPatch { values, by: None });
    assert_eq!(r["ok"], true, "{r}");
}

/// Whether the audio feed takes frames: `n` more within [`SOON`], or none for half a second
/// once it says that it is idle.
fn reads(n: u64) {
    let c = &FEEDS[AUDIO_SLOT];
    let from = c.flow().1;
    wait_for("the microphone is not read", SOON, || {
        c.flow().1 >= from + n
    });
    assert_eq!(c.snapshot().state, FeedState::Running);
}

fn rests() {
    let c = &FEEDS[AUDIO_SLOT];
    wait_for("the microphone is still read", SOON, || {
        c.snapshot().state == FeedState::Idle
    });
    let from = c.flow().1;
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(c.flow().1, from, "read while idle");
}

#[test]
fn a_run_in_batches_records_every_frame_and_leaves_the_microphone_alone() {
    let dir = tempdir("batched-run");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(SECONDS);
    spec.writer_thread = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    engine.set_rear_presence(PresenceConfig {
        connect_after_us: 500_000,
        disconnect_after_us: 500_000,
        first_decision_us: 500_000,
        picture_bytes_per_s: u64::MAX,
    });
    TUNE.set("engine_batch_ms=100").unwrap();

    static STOP: AtomicBool = AtomicBool::new(false);
    let t0 = Instant::now();
    let clock: Arc<dyn Clock> = Arc::new(Wall(t0));
    set_capture_clock(clock.clone());
    let over = Arc::new(AtomicBool::new(false));
    let resumed = Arc::new(AtomicU64::new(0));
    let sources = Sources {
        video: env
            .sources
            .video
            .into_iter()
            .map(|inner| {
                let over = over.clone();
                Box::new(Paced { inner, t0, over }) as Box<dyn VideoSource>
            })
            .collect(),
        audio: Some(Box::new(Mic {
            inner: env.sources.audio.expect("a microphone"),
            t0,
            over: over.clone(),
            resumed: resumed.clone(),
            from_us: 0,
        })),
        motion: Some(Box::new(Still(t0, over.clone()))),
        ..Sources::default()
    };
    let (tx, rx) = queue();
    // The first presence sample comes before the first frames, as on the camera.
    let plugged = Arc::new(AtomicBool::new(false));
    spawn_poller(
        Box::new(Plug(plugged.clone())),
        tx.clone(),
        clock.clone(),
        &STOP,
    )
    .unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let driver = {
        let (tx, stop, over) = (tx.clone(), stop.clone(), over.clone());
        let shared = engine.shared.clone();
        std::thread::spawn(move || {
            let _stop = StopAtEnd(stop);
            // Sound on: read, with the switch or without.
            reads(5);
            // Off without the switch: read all the same, as ever.
            sound(&tx, false);
            reads(5);
            // The switch alone ends the reading, and starts it again.
            TUNE.set("mic_idle=1").unwrap();
            rests();
            TUNE.set("mic_idle=0").unwrap();
            reads(5);
            TUNE.set("mic_idle=1").unwrap();
            // And the setting, twice.
            for _ in 0..2 {
                rests();
                sound(&tx, true);
                reads(5);
                sound(&tx, false);
            }
            rests();
            // A rear camera is plugged in, taken out and plugged in again: recorded each time.
            let written = || {
                // Each question wakes the engine: a few, not one every 10 ms.
                std::thread::sleep(Duration::from_millis(200));
                let st = ask(&tx, Command::Status { detail: false });
                st["status"]["pipeline"]["ledger"]["streams"]["rear_main"]["written"]
                    .as_u64()
                    .unwrap()
            };
            let absent = || shared.rear_absent.load(Ordering::Relaxed);
            let kept = || FEEDS[slot(StreamId::REAR_MAIN)].kept_frames();
            for _ in 0..2 {
                wait_for("no rear camera", SOON, absent);
                let before = kept();
                wait_for("the feed keeps its frames", SOON, || kept() >= before + 30);
                let before = written();
                plugged.store(true, Ordering::SeqCst);
                wait_for("a recorded rear", SOON, || written() >= before + 30);
                plugged.store(false, Ordering::SeqCst);
            }
            // The microphone's feed ends when it is read again.
            over.store(true, Ordering::SeqCst);
            sound(&tx, true);
            wait_for("the feeds did not end", SOON, || {
                FEEDS
                    .iter()
                    .all(|f| !matches!(f.snapshot().state, FeedState::Running | FeedState::Idle))
                    && QUEUED_BYTES.load(Ordering::Relaxed) == 0
            });
            // The engine finishes the input it took last before it sees the flag.
            std::thread::sleep(Duration::from_millis(200));
        })
    };
    run_threads(&mut engine, clock, sources, tx, rx, &stop);
    let ran = t0.elapsed();
    STOP.store(true, Ordering::Relaxed);
    driver.join().unwrap();
    engine.shutdown();
    let p = engine.pipeline_detail();

    // The engine: ten passes a second at most and one per ring, for hundreds of inputs.
    let e = &p["tune"]["counters"]["engine"];
    let n = |k: &str| e[k].as_u64().unwrap();
    assert_eq!(e["given_up"], false, "{e}");
    assert!(
        n("passes") <= ran.as_millis() as u64 / 100 + n("rings") + 1,
        "{e} in {ran:?}"
    );
    assert!(n("inputs") > 5 * n("passes"), "{e}");

    // Every frame of the front is in a file; of the rear every one from the key frame on
    // after it was plugged in, until it was taken out. Nothing dropped, nothing unexplained, no
    // gap at a feed or in a file.
    let l = &p["ledger"];
    assert_eq!((&l["ok"], &l["lost"]), (&json!(true), &json!(0)), "{l}");
    let mut written = 0;
    for s in ["front_main", "front_low", "rear_main"] {
        let row = &l["streams"][s];
        assert_eq!(row["unaccounted"], 0, "{s}: {row}");
        assert_eq!(row["file_pts"]["gaps"], 0, "{s}: {row}");
        assert_eq!(p["feeds"][s]["pts"]["gaps"], 0, "{s}: {p}");
        written += row["written"].as_u64().unwrap();
    }
    let kept = &l["streams"]["rear_main"]["not_recorded_by"]["kept_in_feed"];
    assert!(kept.as_u64().unwrap() > 0, "{l}");
    assert_eq!(l["streams"]["front_main"]["not_recorded"], 0, "{l}");
    let mut in_files = 0;
    for f in mp4s(&sd) {
        let c = gop_chain(&f, 30, 30).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert_eq!((c.gaps, probe(&f).video_frames), (0, c.samples));
        in_files += c.samples;
    }
    assert_eq!(in_files, written);

    // The microphone: told each time that it had not been read, and no pause taken for a gap.
    let audio = FEEDS[AUDIO_SLOT].snapshot();
    assert_eq!((audio.pts.gaps, audio.pts.back), (0, 0), "{audio:?}");
    let mic = &p["tune"]["counters"]["mic"];
    assert_eq!(
        mic,
        &json!({"paused": false, "pauses": 4, "kept_read": false})
    );
    assert_eq!(resumed.load(Ordering::SeqCst), 4);
    TUNE.set("engine_batch_ms=0,mic_idle=0").unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
