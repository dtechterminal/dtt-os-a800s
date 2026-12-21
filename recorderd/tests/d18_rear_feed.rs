//! D18 on the camera's path (`run_threads`: real feed threads, the queue, the engine, the card
//! writer, in real time): the rear channel dies, so every read of it fails; the engine
//! reports the fault and restarts the channel; and the rear delivers again through the same
//! feed thread and records into the next clip set.
//!
//! Before, the first failed read ended the rear's feed thread without a word. The engine
//! then restarted the channel every 5 s for nothing: no thread was left to read it, and the
//! rear recorded nothing more until the reboot.
//!
//! The other D18 tests are in `d18_rear.rs`, on the merged runner. This one has a test
//! binary of its own: the feed and queue counters are process-wide.

mod common;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{StopAtEnd, Wall, gop_chain, mp4s, probe, tempdir, wait_for, wait_until};
use dtt_core::events::EventKind;
use recorderd::engine::Push;
use recorderd::hal::{AccessUnit, Clock, StreamId, StreamInfo, VideoSource};
use recorderd::ledger::{FEEDS, FeedState};
use recorderd::runner::{QUEUED_BYTES, RETRY_MS, Sources, queue, run_threads, set_capture_clock};

const SECONDS: u64 = 14;
/// When the rear channel dies.
const DIES_AT: Duration = Duration::from_secs(3);
/// What a failed `MI_VENC_GetStream` reads like on the camera.
const GET_STREAM: &str = "MI_VENC_GetStream failed: 0xa0022008";

/// A simulated stream delivered like an encoder's: each access unit when its time comes.
struct Paced {
    inner: Box<dyn VideoSource>,
    t0: Instant,
    running: Arc<AtomicUsize>,
    ended: bool,
}

impl Paced {
    fn next(&mut self) -> io::Result<Option<AccessUnit>> {
        let au = self.inner.next_au()?;
        if au.is_none() && !std::mem::replace(&mut self.ended, true) {
            self.running.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(au)
    }
}

impl VideoSource for Paced {
    fn info(&self) -> StreamInfo {
        self.inner.info()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        let Some(au) = self.next()? else {
            return Ok(None);
        };
        wait_until(self.t0, au.pts_us);
        Ok(Some(au))
    }
}

/// How the rear channel stands.
#[derive(Clone, Copy, PartialEq)]
enum Channel {
    /// Encoding.
    Up,
    /// Dead: every read fails.
    Dead,
    /// Restarted: nothing until its first key frame.
    Restarted,
}

/// What the rear source saw.
#[derive(Default)]
struct Seen {
    /// Reads that failed.
    errors: AtomicU64,
    /// When the first one failed, and when the source found the channel restarted (ms after
    /// the start; 0: not yet).
    dead_ms: AtomicU64,
    restarted_ms: AtomicU64,
    /// Access units delivered after the restart.
    after: AtomicU64,
}

/// The rear stream on a channel that dies at [`DIES_AT`] and stays dead until the engine
/// restarts it (the encoder control's log says when). A dead channel encodes nothing, and a
/// restarted one begins with a key frame: the frames between do not exist.
struct DyingRear {
    paced: Paced,
    channel: Channel,
    restarts: Arc<Mutex<Vec<StreamId>>>,
    seen: Arc<Seen>,
}

impl VideoSource for DyingRear {
    fn info(&self) -> StreamInfo {
        self.paced.info()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        let t0 = self.paced.t0;
        let ms = || t0.elapsed().as_millis() as u64;
        loop {
            match self.channel {
                Channel::Up => {
                    if self.seen.restarted_ms.load(Ordering::SeqCst) == 0 && t0.elapsed() >= DIES_AT
                    {
                        self.channel = Channel::Dead;
                        continue;
                    }
                    let au = self.paced.next_au()?;
                    if au.is_some() && self.seen.restarted_ms.load(Ordering::SeqCst) != 0 {
                        self.seen.after.fetch_add(1, Ordering::SeqCst);
                    }
                    return Ok(au);
                }
                Channel::Dead => {
                    let restarted = self.restarts.lock().unwrap().contains(&StreamId::REAR_MAIN);
                    if restarted {
                        self.seen.restarted_ms.store(ms().max(1), Ordering::SeqCst);
                        self.channel = Channel::Restarted;
                        continue;
                    }
                    if self.seen.errors.fetch_add(1, Ordering::SeqCst) == 0 {
                        self.seen.dead_ms.store(ms().max(1), Ordering::SeqCst);
                    }
                    return Err(io::Error::other(GET_STREAM));
                }
                Channel::Restarted => {
                    let now_us = t0.elapsed().as_micros() as u64;
                    let Some(au) = self.paced.next()? else {
                        return Ok(None);
                    };
                    if au.pts_us < now_us || !au.key {
                        continue;
                    }
                    self.channel = Channel::Up;
                    wait_until(t0, au.pts_us);
                    self.seen.after.fetch_add(1, Ordering::SeqCst);
                    return Ok(Some(au));
                }
            }
        }
    }
}

#[test]
fn a_rear_channel_that_died_delivers_again_after_the_restart() {
    let dir = tempdir("d18-rear-feed");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(SECONDS);
    spec.writer_thread = true;
    spec.audio = recorderd::simulation::SimAudio::None;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();

    let t0 = Instant::now();
    let clock: Arc<dyn Clock> = Arc::new(Wall(t0));
    set_capture_clock(clock.clone());
    let running = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Seen::default());
    let mut sources = Sources::default();
    for inner in env.sources.video {
        let rear = inner.info().stream == StreamId::REAR_MAIN;
        running.fetch_add(1, Ordering::SeqCst);
        let paced = Paced {
            inner,
            t0,
            running: running.clone(),
            ended: false,
        };
        sources.video.push(if rear {
            Box::new(DyingRear {
                paced,
                channel: Channel::Up,
                restarts: env.encoder.restarts.clone(),
                seen: seen.clone(),
            })
        } else {
            Box::new(paced)
        });
    }
    assert_eq!(sources.video.len(), 3);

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
                    || FEEDS.iter().any(|f| {
                        matches!(f.snapshot().state, FeedState::Running | FeedState::Retrying)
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
    // Both cameras are fine at the end.
    let st = serde_json::to_value(engine.status()).unwrap();
    assert_eq!(st["recording"]["state"], "recording", "{st}");
    assert_eq!(st["cameras"]["front"]["state"], "ok", "{st}");
    assert_eq!(st["cameras"]["rear"]["state"], "ok", "{st}");
    engine.shutdown();

    // The source: dead from 3 s on, read at most 20 times a second meanwhile, restarted by
    // the engine once it had seen no rear frame for 2 s, and delivering again after that.
    let n = |a: &AtomicU64| a.load(Ordering::SeqCst);
    let (errors, dead_ms, restarted_ms) =
        (n(&seen.errors), n(&seen.dead_ms), n(&seen.restarted_ms));
    assert!(dead_ms >= 3000, "{dead_ms}");
    assert!(
        restarted_ms >= 4900,
        "dead {dead_ms}, restarted {restarted_ms}"
    );
    assert!(
        errors >= 10 && errors <= (restarted_ms - dead_ms) / RETRY_MS + 1,
        "{errors} failed reads between {dead_ms} and {restarted_ms} ms"
    );
    // At least 5 s of rear frames after the restart (it came at about 5 s of 14).
    let after = n(&seen.after);
    assert!(after >= 150, "{after} rear frames after the restart");

    // The engine: one fault, reported once, and restarts of the rear channel only.
    assert_eq!(engine.counters.faults, 1);
    let restarts = env.encoder.restarts.lock().unwrap().clone();
    assert!(
        !restarts.is_empty() && restarts.iter().all(|s| *s == StreamId::REAR_MAIN),
        "{restarts:?}"
    );
    let reported: Vec<String> = events
        .try_iter()
        .filter_map(|p| match p {
            Push::Event(EventKind::RecordingError { message }) => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].contains("rear"), "{}", reported[0]);
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(
        log.contains(r#""state":"lost""#) && log.contains(r#""state":"recovered""#),
        "{log}"
    );

    // The rear's feed thread was there to the end of its source, counted every failed read,
    // and took the frames from before the fault and from after the restart.
    let brief = engine.pipeline_status();
    assert_eq!(brief["feed_errors"]["rear_main"], errors, "{brief}");
    assert_eq!(brief["feed_errors"]["front_main"], 0, "{brief}");
    let p = engine.pipeline_detail();
    let rear = &p["feeds"]["rear_main"];
    assert_eq!(rear["state"], "ended", "{rear}");
    assert_eq!(rear["errors"], errors, "{rear}");
    let fed = rear["fed"].as_u64().unwrap();
    assert!(fed >= 80 + after, "{fed} fed, {after} after the restart");
    assert_eq!(p["feed_last_errors"]["rear_main"], GET_STREAM, "{p}");
    // The pipeline line of the period the fault was in names the stream and the error.
    let line = brief["last_report"].as_str().expect("a pipeline line");
    assert!(
        line.contains(&format!("feed errors: {errors} rear-main ({GET_STREAM})")),
        "{line}"
    );
    // The ledger explains every rear frame the feed took: written, or the fault's.
    let l = &p["ledger"]["streams"]["rear_main"];
    let u = |k: &str| l[k].as_u64().unwrap();
    assert_eq!(u("fed"), fed, "{l}");
    assert_eq!(
        u("fed"),
        u("written") + u("not_recorded") + u("dropped"),
        "{l}"
    );
    assert_eq!(l["unaccounted"], 0, "{l}");
    // What the dead channel did not encode is a hole in the rear's times at the feed.
    assert!(rear["pts"]["gaps"].as_u64().unwrap() >= 1, "{rear}");

    // The files: the front never stopped; the rear has a file from before the fault and one
    // from after the restart, in the clip set the front began then. All of them decode.
    let names = |cam: &str| -> Vec<String> {
        mp4s(&sd.join("Normal").join(cam))
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };
    let (front, back) = (names("Front"), names("Back"));
    assert_eq!(front.len(), 2, "front: {front:?}");
    assert_eq!(back.len(), 2, "rear: {back:?}");
    assert_eq!(
        &front[1][..front[1].len() - 5],
        &back[1][..back[1].len() - 5]
    );
    let frames = |cam: &str, name: &str| {
        let f = sd.join("Normal").join(cam).join(name);
        let c = gop_chain(&f, 30, 30).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert_eq!(probe(&f).video_frames, c.samples, "{}", f.display());
        c.samples
    };
    // About 3 s before the fault, and what the rear's second file holds is frames that
    // came after the restart.
    let before = frames("Back", &back[0]);
    assert!((80..=100).contains(&before), "{before}");
    let again = frames("Back", &back[1]);
    assert!(again >= 120 && again <= after, "{again} of {after}");
    assert_eq!(u("written"), before + again, "{l}");
    for f in mp4s(&sd) {
        probe(&f);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
