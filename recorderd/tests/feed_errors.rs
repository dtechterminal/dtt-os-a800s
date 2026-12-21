//! Feed threads never end on an error of their source. Before, the first failed
//! `MI_VENC_GetStream` ended the stream's feed thread without a word: the stream delivered
//! nothing more until the reboot, and the engine restarted its channel every 5 s for nothing.
//! Now an error is counted, reported in the engine's pipeline line and the source called
//! again 50 ms later.
//!
//! - A stream whose source fails every few calls still delivers every frame; the errors are
//!   counted per stream (`pipeline.feed_errors`) and the ledger still explains every frame.
//!   The same for the microphone and for a sensor feed.
//! - A source that only fails is called at most 20 times a second, and its feed thread ends
//!   when the queue is gone.
//!
//! Own test binary: the feed and queue counters are process-wide. The tests here run one
//! after the other (a lock) and each has feed slots of its own.

mod common;

use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{StopAtEnd, Wall, gop_chain, mp4s, probe, tempdir, wait_for, wait_until};
use recorderd::engine::Input;
use recorderd::hal::{
    AccessUnit, AudioConfig, AudioFrame, AudioSource, Clock, MotionSample, MotionSensor, Pmu,
    PmuEvent, StreamId, StreamInfo, VideoSource,
};
use recorderd::ledger::{FEEDS, FeedState};
use recorderd::pipeline::slot;
use recorderd::runner::{
    QUEUED_BYTES, RETRY_MS, Sources, queue, run_threads, set_capture_clock, start_media_feeds,
};

const SECONDS: u64 = 6;
const FRAMES: u64 = SECONDS * 30;
/// What a failed `MI_VENC_GetStream` reads like on the camera.
const GET_STREAM: &str = "MI_VENC_GetStream failed: 0xa0022008";

/// One test at a time: they share the process-wide counters.
static SERIAL: Mutex<()> = Mutex::new(());

/// Counts the calls of a source and fails every `every`-th one (0: none).
struct Faults {
    every: u32,
    calls: u32,
    errors: Arc<AtomicU64>,
}

impl Faults {
    fn new(every: u32) -> (Self, Arc<AtomicU64>) {
        let errors = Arc::new(AtomicU64::new(0));
        let f = Self {
            every,
            calls: 0,
            errors: errors.clone(),
        };
        (f, errors)
    }

    /// Whether this call fails.
    fn fails(&mut self) -> bool {
        self.calls += 1;
        let fails = self.every > 0 && self.calls.is_multiple_of(self.every);
        if fails {
            self.errors.fetch_add(1, Ordering::SeqCst);
        }
        fails
    }
}

/// Notes once that a source has ended.
struct Ending {
    running: Arc<AtomicUsize>,
    ended: bool,
}

impl Ending {
    fn new(running: &Arc<AtomicUsize>) -> Self {
        running.fetch_add(1, Ordering::SeqCst);
        Self {
            running: running.clone(),
            ended: false,
        }
    }

    fn end(&mut self) {
        if !std::mem::replace(&mut self.ended, true) {
            self.running.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// A simulated stream delivered like an encoder's, each access unit when its time comes,
/// whose read fails now and then the way a failed `MI_VENC_GetStream` does: no frame is
/// taken, and the next call gets it.
struct FlakyVideo {
    inner: Box<dyn VideoSource>,
    t0: Instant,
    faults: Faults,
    ending: Ending,
}

impl VideoSource for FlakyVideo {
    fn info(&self) -> StreamInfo {
        self.inner.info()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.faults.fails() {
            return Err(io::Error::other(GET_STREAM));
        }
        let Some(au) = self.inner.next_au()? else {
            self.ending.end();
            return Ok(None);
        };
        wait_until(self.t0, au.pts_us);
        Ok(Some(au))
    }
}

/// The microphone, in real time, failing now and then too.
struct FlakyAudio {
    inner: Box<dyn AudioSource>,
    t0: Instant,
    faults: Faults,
    ending: Ending,
}

impl AudioSource for FlakyAudio {
    fn config(&self) -> AudioConfig {
        self.inner.config()
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        if self.faults.fails() {
            return Err(io::Error::other("MI_AI frame layout not recognised"));
        }
        let Some(f) = self.inner.next_frame()? else {
            self.ending.end();
            return Ok(None);
        };
        wait_until(self.t0, f.pts_us);
        Ok(Some(f))
    }
}

/// A G-sensor at rest, 10 samples a second, whose bus fails now and then.
struct FlakyMotion {
    t0: Instant,
    n: u64,
    delivered: Arc<AtomicU64>,
    faults: Faults,
    ending: Ending,
}

impl MotionSensor for FlakyMotion {
    fn next_sample(&mut self) -> io::Result<Option<MotionSample>> {
        if self.faults.fails() {
            return Err(io::Error::other("i2c read failed"));
        }
        let mono_us = self.n * 100_000;
        if mono_us >= SECONDS * 1_000_000 {
            self.ending.end();
            return Ok(None);
        }
        self.n += 1;
        wait_until(self.t0, mono_us);
        self.delivered.fetch_add(1, Ordering::SeqCst);
        Ok(Some(MotionSample {
            mono_us,
            accel_g: [0.0, 0.0, 1.0],
            gyro_dps: None,
        }))
    }
}

/// A PMU whose every read fails; says when it is dropped (its feed thread has ended).
struct DeadPmu {
    calls: Arc<AtomicU64>,
    dropped: Arc<AtomicBool>,
}

impl Pmu for DeadPmu {
    fn next_event(&mut self) -> io::Result<Option<(u64, PmuEvent)>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::other("ip6303 read failed"))
    }
}

impl Drop for DeadPmu {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

/// The camera's path (`run_threads`: real feed threads, the queue, the engine, the card
/// writer) with sources that fail every few calls: the front main stream every 7th, the
/// front low stream every 50th, the microphone every 10th, the G-sensor every 4th, and a PMU
/// that only fails. The rear never fails.
#[test]
fn feeds_whose_sources_fail_now_and_then_keep_delivering() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir("feed-errors");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(SECONDS);
    spec.writer_thread = true;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;

    let t0 = Instant::now();
    let clock: Arc<dyn Clock> = Arc::new(Wall(t0));
    set_capture_clock(clock.clone());
    let running = Arc::new(AtomicUsize::new(0));
    let mut sources = Sources::default();
    let mut video_errors = BTreeMap::new();
    for inner in env.sources.video {
        let stream = inner.info().stream;
        let every = match stream {
            s if s == StreamId::FRONT_MAIN => 7,
            s if s == StreamId::FRONT_LOW => 50,
            _ => 0,
        };
        let (faults, errors) = Faults::new(every);
        video_errors.insert(stream.name().replace('-', "_"), errors);
        sources.video.push(Box::new(FlakyVideo {
            inner,
            t0,
            faults,
            ending: Ending::new(&running),
        }));
    }
    assert_eq!(sources.video.len(), 3);
    let (faults, audio_errors) = Faults::new(10);
    sources.audio = Some(Box::new(FlakyAudio {
        inner: env.sources.audio.expect("the simulation has a microphone"),
        t0,
        faults,
        ending: Ending::new(&running),
    }));
    let (faults, motion_errors) = Faults::new(4);
    let motion_delivered = Arc::new(AtomicU64::new(0));
    sources.motion = Some(Box::new(FlakyMotion {
        t0,
        n: 0,
        delivered: motion_delivered.clone(),
        faults,
        ending: Ending::new(&running),
    }));
    let (pmu_calls, pmu_dropped) = (
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    sources.pmu = Some(Box::new(DeadPmu {
        calls: pmu_calls.clone(),
        dropped: pmu_dropped.clone(),
    }));

    // Stop once every source has ended, its feed thread has noted that, and the engine has
    // taken everything from the queue.
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (stop, running) = (stop.clone(), running.clone());
        std::thread::spawn(move || {
            // Also when the wait below gives up: the test then fails and does not hang.
            let _stop = StopAtEnd(stop);
            let feeding = || {
                running.load(Ordering::SeqCst) > 0
                    || [0, 1, 2, 4].iter().any(|&i| {
                        matches!(
                            FEEDS[i].snapshot().state,
                            FeedState::Running | FeedState::Retrying
                        )
                    })
            };
            wait_for(
                "the feeds did not end",
                Duration::from_secs(SECONDS + 30),
                || !feeding() && QUEUED_BYTES.load(Ordering::Relaxed) == 0,
            );
            // The engine finishes the input it took last before it sees the flag.
            std::thread::sleep(Duration::from_millis(100));
        })
    };
    let (tx, rx) = queue();
    run_threads(&mut engine, clock, sources, tx, rx, &stop);
    watcher.join().unwrap();
    // The queue is gone with `run_threads`: the PMU feed, whose source only fails, ends too.
    wait_for(
        "the PMU feed did not end with the queue",
        Duration::from_secs(5),
        || pmu_dropped.load(Ordering::SeqCst),
    );
    let ran = t0.elapsed();
    engine.shutdown();

    let n = |a: &Arc<AtomicU64>| a.load(Ordering::SeqCst);
    let (main_errors, low_errors) = (
        n(&video_errors["front_main"]),
        n(&video_errors["front_low"]),
    );
    let (audio_errors, motion_errors) = (n(&audio_errors), n(&motion_errors));
    let pmu_errors = n(&pmu_calls);
    // 180 frames with every 7th call failing: 30 errors (the last call, the end, is the
    // 211th); every 50th: 3.
    assert_eq!((main_errors, low_errors), (30, 3));
    assert!(audio_errors >= 5, "{audio_errors}");
    // 60 samples with every 4th call failing: 20 errors.
    assert_eq!((n(&motion_delivered), motion_errors), (60, 20));
    // A source that only fails: at most 20 calls a second, and it was called all along.
    let most = ran.as_millis() as u64 / RETRY_MS + 1;
    assert!(
        pmu_errors >= SECONDS * 4 && pmu_errors <= most,
        "{pmu_errors} PMU calls in {ran:?}"
    );

    // Every status has the count per feed; the texts and the feeds' tables come with the
    // detail.
    let brief = engine.pipeline_status();
    let errors = &brief["feed_errors"];
    assert_eq!(errors["front_main"], main_errors, "{errors}");
    assert_eq!(errors["front_low"], low_errors, "{errors}");
    assert_eq!(errors["rear_main"], 0, "{errors}");
    assert_eq!(errors["audio"], audio_errors, "{errors}");
    assert_eq!(errors["motion"], motion_errors, "{errors}");
    assert_eq!(errors["pmu"], pmu_errors, "{errors}");
    assert!(errors.get("gps").is_none(), "no GPS feed ran: {errors}");
    assert!(brief.get("feed_last_errors").is_none(), "{brief}");
    let p = engine.pipeline_detail();
    let (ledger, feeds, last) = (&p["ledger"], &p["feeds"], &p["feed_last_errors"]);
    assert_eq!(last["front_main"], GET_STREAM, "{last}");
    assert_eq!(last["front_low"], GET_STREAM, "{last}");
    assert_eq!(last["audio"], "MI_AI frame layout not recognised", "{last}");
    assert_eq!(last["motion"], "i2c read failed", "{last}");
    assert_eq!(last["pmu"], "ip6303 read failed", "{last}");
    assert!(last.get("rear_main").is_none(), "{last}");

    // The feeds: every frame taken in spite of the errors, each error counted, and every
    // thread there to the end of its source.
    let fed = |s: &str| feeds[s]["fed"].as_u64().unwrap();
    for (s, want) in [
        ("front_main", main_errors),
        ("front_low", low_errors),
        ("rear_main", 0),
        ("audio", audio_errors),
    ] {
        let f = &feeds[s];
        assert_eq!(f["state"], "ended", "{s}: {f}");
        assert_eq!(f["errors"], want, "{s}: {f}");
        if s != "audio" {
            assert_eq!(fed(s), FRAMES, "{s}: {f}");
            // The source's times have no hole: nothing was left out.
            assert_eq!(f["pts"]["gaps"], 0, "{s}: {f}");
        }
    }
    assert!(fed("audio") > 0, "{feeds}");

    // The ledger: every access unit is written or named, and written is what the files
    // hold. (A test host so loaded that the queue dropped GOPs has lost frames: only the
    // balance is checked then.)
    let streams = ledger["streams"].as_object().unwrap();
    assert_eq!(streams.len(), 3, "{ledger}");
    let mut dropped_all = 0;
    for (name, s) in streams {
        let u = |k: &str| s[k].as_u64().unwrap();
        assert_eq!(u("fed"), FRAMES, "{name}: {s}");
        assert_eq!(
            u("fed"),
            u("written") + u("not_recorded") + u("dropped"),
            "{name}: {s}"
        );
        assert_eq!(s["unaccounted"], 0, "{name}: {s}");
        assert_eq!(s["in_flight"], 0, "{name}: {s}");
        dropped_all += u("dropped");
    }
    assert_eq!(ledger["lost"].as_u64().unwrap(), dropped_all, "{ledger}");
    if dropped_all == 0 {
        assert_eq!(ledger["ok"], true, "{ledger}");
    }
    let mut in_files = BTreeMap::<&str, u64>::new();
    for f in mp4s(&sd) {
        let c = gop_chain(&f, 30, 30).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert_eq!(probe(&f).video_frames, c.samples, "{}", f.display());
        let path = f.to_string_lossy().into_owned();
        let stream = if path.contains("/.s_Front/") {
            "front_low"
        } else if path.contains("/Front/") {
            "front_main"
        } else {
            "rear_main"
        };
        *in_files.entry(stream).or_default() += c.samples;
    }
    for (name, s) in streams {
        assert_eq!(
            s["written"].as_u64().unwrap(),
            in_files[name.as_str()],
            "{name}: {s}"
        );
    }

    // The engine's pipeline line names the feeds that met errors, how many and the newest
    // one's text. The run is shorter than a report period, so the first report, at the
    // next tick past it, has them all. (Recording is off: the tick restarts nothing. A
    // host so slow that the run took a period has its errors over two lines: only that
    // they are reported is checked then.)
    let one_line = brief["last_report"].is_null();
    engine.handle(Input::Tick(11_000_000));
    let brief = engine.pipeline_status();
    let line = brief["last_report"].as_str().expect("a pipeline line");
    assert!(line.starts_with("recorderd: pipeline uptime "), "{line}");
    let at = line.find("; feed errors: ").expect(line);
    let part = &line[at..];
    assert!(!part.contains("rear-main"), "{line}");
    if one_line {
        for want in [
            format!("{main_errors} front-main ({GET_STREAM})"),
            format!("{low_errors} front-low ({GET_STREAM})"),
            format!("{audio_errors} audio (MI_AI frame layout not recognised)"),
            format!("{motion_errors} motion (i2c read failed)"),
            format!("{pmu_errors} pmu (ip6303 read failed)"),
        ] {
            assert!(part.contains(&want), "{want}: {line}");
        }
    }
    // Nothing new since: the next period reports no feed errors.
    engine.handle(Input::Tick(22_000_000));
    let brief = engine.pipeline_status();
    let next = brief["last_report"].as_str().unwrap_or_default();
    assert!(next == line || !next.contains("feed errors"), "{next}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A video source that only fails; keeps when it was called and says when it is dropped.
struct DeadVideo {
    calls: Arc<Mutex<Vec<Instant>>>,
    dropped: Arc<AtomicBool>,
}

impl VideoSource for DeadVideo {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: StreamId::REAR_LOW,
            fps: 30.0,
            width: 640,
            height: 360,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        self.calls.lock().unwrap().push(Instant::now());
        Err(io::Error::other(GET_STREAM))
    }
}

impl Drop for DeadVideo {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

/// A channel whose `MI_VENC_GetStream` fails every time: the feed calls its source again
/// every 50 ms, no faster, tells the engine once a second, and ends when the queue is gone.
#[test]
fn a_source_that_only_fails_is_retried_20_times_a_second_until_the_queue_is_gone() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let slot = slot(StreamId::REAR_LOW);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let dropped = Arc::new(AtomicBool::new(false));
    let (tx, rx) = queue();
    let t0 = Instant::now();
    start_media_feeds(
        vec![Box::new(DeadVideo {
            calls: calls.clone(),
            dropped: dropped.clone(),
        })],
        None,
        &tx,
        None,
    );
    wait_for("1.3 s of retries", Duration::from_secs(10), || {
        t0.elapsed() >= Duration::from_millis(1300)
    });
    let ran = t0.elapsed();
    let seen = calls.lock().unwrap().clone();
    // Never two calls closer than the wait, so never more than 20 retries in a second; and
    // the feed did keep calling (a loaded host makes the waits longer, never shorter).
    for w in seen.windows(2) {
        let gap = w[1] - w[0];
        assert!(gap >= Duration::from_millis(RETRY_MS), "{gap:?}");
    }
    let in_first_second = seen
        .iter()
        .filter(|t| **t - seen[0] < Duration::from_secs(1))
        .count();
    assert!(
        (6..=21).contains(&in_first_second),
        "{in_first_second} calls in the first second"
    );
    let most = ran.as_millis() as usize / RETRY_MS as usize + 1;
    assert!(seen.len() <= most, "{} calls in {ran:?}", seen.len());
    let snap = FEEDS[slot].snapshot();
    assert_eq!(snap.state, FeedState::Retrying);
    assert_eq!(snap.fed, 0);
    assert!(snap.errors >= seen.len() as u64 - 1, "{snap:?}");
    // The engine is told at once and then once a second: the text of the error, never a
    // flood of them.
    let notices: Vec<Input> = rx.try_iter().collect();
    assert!(
        notices.len() >= 2 && notices.len() as u64 <= ran.as_secs() + 2,
        "{} notices in {ran:?}",
        notices.len()
    );
    for n in &notices {
        match n {
            Input::FeedError { feed, error } => {
                assert_eq!((*feed, error.as_str()), (slot, GET_STREAM));
            }
            _ => panic!("the queue got something that is not a feed's error"),
        }
    }
    // The queue goes: the thread ends (it finds out at its next notice) and lets go of
    // its source.
    drop(rx);
    wait_for(
        "the feed did not end with the queue",
        Duration::from_secs(5),
        || dropped.load(Ordering::SeqCst),
    );
    let snap = FEEDS[slot].snapshot();
    assert_eq!(snap.state, FeedState::Closed);
    assert_eq!(snap.errors, calls.lock().unwrap().len() as u64);
    drop(tx);
}
