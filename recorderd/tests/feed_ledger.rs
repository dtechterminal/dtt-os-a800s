//! The frame ledger on the camera's path: the simulation's streams go through real feed
//! threads, the engine queue, the engine and the card-writer thread in real time, the way
//! `run_threads` runs them on the camera (the other simulations use the merged runner, which
//! has no feed threads). The feeds count what they take; the ledger must explain every access
//! unit, name what the encoder left out, and call written exactly what the files hold.
//!
//! The streams misbehave the ways an encoder can: the front main stream numbers its frames
//! and leaves one number out, the front low stream reports a frame number that never moves,
//! and the rear stream gives no ring at all and withholds one frame, so its presentation
//! times have a hole. Own test binary: the feed and queue counters are process-wide.
//!
//! A live viewer of each camera, subscribed at the engine's hub before the run, gets every
//! access unit the feed of that camera's live stream took: `run_threads` gives the feeds the
//! engine's hub, and they publish before the queue.

mod common;

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Wall, gop_chain, mp4s, probe, tempdir, wait_until};
use dtt_core::media::Camera;
use recorderd::hal::{
    AccessUnit, AudioConfig, AudioFrame, AudioSource, Clock, RingStat, StreamId, StreamInfo,
    VideoSource,
};
use recorderd::ledger::{FEEDS, FeedState};
use recorderd::live::LiveMsg;
use recorderd::runner::{QUEUED_BYTES, Sources, queue, run_threads, set_capture_clock};

const SECONDS: u64 = 6;
const FRAMES: u64 = SECONDS * 30;
/// The 4K channel's ring on the camera (3840 × 2160 / 2).
const RING: u32 = 4_147_200;
/// The frame number the front main stream leaves out, and the frame the rear withholds (the
/// last of a GOP, so the file still decodes).
const SKIPPED_NUMBER: u32 = 100;
const WITHHELD: u32 = 89;

#[derive(Clone, Copy, PartialEq)]
enum Quirk {
    /// Numbers its frames and leaves [`SKIPPED_NUMBER`] out; its ring holds up to 3 frames.
    Numbered,
    /// Has a ring, but its frame number never moves.
    Unnumbered,
    /// Has no ring to report, and withholds frame [`WITHHELD`].
    Withholds,
}

/// A simulated stream delivered like an encoder's: each access unit when its time comes.
struct Paced {
    inner: Box<dyn VideoSource>,
    t0: Instant,
    quirk: Quirk,
    n: u32,
    ring: Option<RingStat>,
    running: Arc<AtomicUsize>,
    ended: bool,
}

impl VideoSource for Paced {
    fn info(&self) -> StreamInfo {
        self.inner.info()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        loop {
            let Some(au) = self.inner.next_au()? else {
                if !std::mem::replace(&mut self.ended, true) {
                    self.running.fetch_sub(1, Ordering::SeqCst);
                }
                return Ok(None);
            };
            let n = self.n;
            self.n += 1;
            if self.quirk == Quirk::Withholds && n == WITHHELD {
                continue;
            }
            wait_until(self.t0, au.pts_us);
            let bytes = au.data.len() as u32;
            self.ring = match self.quirk {
                Quirk::Numbered => Some(RingStat {
                    seq: n + u32::from(n >= SKIPPED_NUMBER),
                    left_bytes: bytes * (1 + n % 3),
                    left_frames: 1 + n % 3,
                    capacity_bytes: RING,
                    ..RingStat::default()
                }),
                Quirk::Unnumbered => Some(RingStat {
                    left_bytes: bytes,
                    left_frames: 1,
                    capacity_bytes: RING / 16,
                    ..RingStat::default()
                }),
                Quirk::Withholds => None,
            };
            return Ok(Some(au));
        }
    }

    fn ring(&self) -> Option<RingStat> {
        self.ring
    }
}

/// The microphone, in real time too.
struct PacedAudio {
    inner: Box<dyn AudioSource>,
    t0: Instant,
    running: Arc<AtomicUsize>,
    ended: bool,
}

impl AudioSource for PacedAudio {
    fn config(&self) -> AudioConfig {
        self.inner.config()
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        let Some(f) = self.inner.next_frame()? else {
            if !std::mem::replace(&mut self.ended, true) {
                self.running.fetch_sub(1, Ordering::SeqCst);
            }
            return Ok(None);
        };
        wait_until(self.t0, f.pts_us);
        Ok(Some(f))
    }
}

#[test]
fn the_ledger_explains_every_frame_the_feed_threads_took() {
    let dir = tempdir("feed-ledger");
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
    for inner in env.sources.video {
        let quirk = match inner.info().stream {
            s if s == StreamId::FRONT_MAIN => Quirk::Numbered,
            s if s == StreamId::FRONT_LOW => Quirk::Unnumbered,
            _ => Quirk::Withholds,
        };
        running.fetch_add(1, Ordering::SeqCst);
        sources.video.push(Box::new(Paced {
            inner,
            t0,
            quirk,
            n: 0,
            ring: None,
            running: running.clone(),
            ended: false,
        }));
    }
    assert_eq!(sources.video.len(), 3);
    running.fetch_add(1, Ordering::SeqCst);
    sources.audio = Some(Box::new(PacedAudio {
        inner: env.sources.audio.expect("the simulation has a microphone"),
        t0,
        running: running.clone(),
        ended: false,
    }));

    // Stop once every source has ended, its feed thread has noted that, and the engine has
    // taken everything from the queue.
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (stop, running) = (stop.clone(), running.clone());
        std::thread::spawn(move || {
            let limit = Instant::now() + Duration::from_secs(SECONDS + 30);
            let feeding = || {
                running.load(Ordering::SeqCst) > 0
                    || FEEDS
                        .iter()
                        .any(|f| f.snapshot().state == FeedState::Running)
            };
            while feeding() || QUEUED_BYTES.load(Ordering::Relaxed) > 0 {
                assert!(Instant::now() < limit, "the feeds did not end");
                std::thread::sleep(Duration::from_millis(10));
            }
            // The engine finishes the input it took last before it sees the flag.
            std::thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::SeqCst);
        })
    };
    // Two live viewers, there before the first frame (their queues hold the whole run).
    let mut viewers = [Camera::Front, Camera::Rear].map(|c| engine.live.subscribe(c).unwrap());
    let (tx, rx) = queue();
    run_threads(&mut engine, clock, sources, tx, rx, &stop);
    watcher.join().unwrap();
    engine.shutdown();
    // What a status poll gets is the equation alone; the feeds' counters and the reasons
    // come with the detail.
    let brief = engine.pipeline_status();
    assert!(
        brief.get("feeds").is_none() && brief.get("threads").is_none(),
        "{brief}"
    );
    for (name, s) in brief["ledger"]["streams"].as_object().unwrap() {
        let u = |k: &str| s[k].as_u64().unwrap();
        assert_eq!(
            u("fed"),
            u("written") + u("in_flight") + u("not_recorded") + u("dropped"),
            "{name}: {s}"
        );
    }
    let p = engine.pipeline_detail();
    let (ledger, feeds) = (&p["ledger"], &p["feeds"]);
    assert_eq!(brief["ledger"]["last_line"], ledger["last_line"]);
    assert_eq!(ledger["from_feeds"], true, "{ledger}");

    // What the feeds took: every frame of the front streams, all but the withheld one of the
    // rear, each timed against the encoders' clock.
    let fed = |s: &str| feeds[s]["fed"].as_u64().unwrap();
    assert_eq!(fed("front_main"), FRAMES, "{feeds}");
    assert_eq!(fed("front_low"), FRAMES, "{feeds}");
    assert_eq!(fed("rear_main"), FRAMES - 1, "{feeds}");
    assert!(fed("audio") > 0, "{feeds}");
    for s in ["front_main", "front_low", "rear_main", "audio"] {
        let f = &feeds[s];
        assert_eq!(f["state"], "ended", "{s}: {f}");
        assert_eq!(f["errors"], 0, "{s}: {f}");
        assert_eq!(f["capture_ms"]["n"].as_u64().unwrap(), fed(s), "{s}: {f}");
        assert_eq!(f["capture_odd"], 0, "{s}: {f}");
    }
    // The ring's high-water marks against its size, where the source reports a ring.
    let ring = &feeds["front_main"]["ring"];
    assert_eq!(ring["capacity_bytes"], RING, "{ring}");
    assert_eq!(ring["max_frames"], 3, "{ring}");
    assert!(ring["max_bytes"].as_u64().unwrap() > 0, "{ring}");
    assert_eq!(feeds["front_low"]["ring"]["max_frames"], 1, "{feeds}");
    assert_eq!(feeds["rear_main"]["ring"]["capacity_bytes"], 0, "{feeds}");
    // Frame numbers: one left out; never moving, so unknown; none given at all.
    assert_eq!(
        feeds["front_main"]["seq"],
        serde_json::json!({"gaps": 1, "missing": 1, "resets": 0}),
        "{feeds}"
    );
    assert_eq!(feeds["front_low"]["seq"], "unknown", "{feeds}");
    assert!(feeds["rear_main"]["seq"].is_null(), "{feeds}");
    // Presentation times: only the rear has a hole, one frame wide.
    let pts = |s: &str, k: &str| feeds[s]["pts"][k].as_u64().unwrap();
    assert_eq!(
        (pts("front_main", "gaps"), pts("front_low", "gaps")),
        (0, 0)
    );
    assert_eq!(
        (pts("rear_main", "gaps"), pts("rear_main", "missing")),
        (1, 1),
        "{feeds}"
    );

    // Live view: each viewer got every access unit its camera's live stream delivered (the
    // front low stream; the rear main stream, without the frame the encoder withheld), then
    // the stop. The feeds published them, and counted as many as they took.
    let live = &p["live"];
    for (viewer, (camera, stream)) in viewers
        .iter_mut()
        .zip([("front", "front_low"), ("rear", "rear_main")])
    {
        let (mut inits, mut aus, mut end) = (0, 0, None);
        while let Ok(m) = viewer.try_recv() {
            match m {
                LiveMsg::Init(..) => inits += 1,
                LiveMsg::Au(_) => aus += 1,
                LiveMsg::End(code) => end = Some(code),
            }
        }
        assert_eq!((inits, aus), (1, fed(stream)), "{camera}");
        assert_eq!(end, Some("unavailable"), "{camera}");
        let c = &live[camera];
        assert_eq!(c["stream"], stream, "{live}");
        assert_eq!(c["access_units"], fed(stream), "{live}");
        assert_eq!(c["published"], fed(stream), "{live}");
        assert_eq!(
            (&c["slow_viewers"], &c["waited"]),
            (&0.into(), &0.into()),
            "{live}"
        );
    }

    // The ledger: every access unit is written, not recorded for a named reason, or dropped
    // for a named reason; after the stop none is on its way.
    let streams = ledger["streams"].as_object().unwrap();
    assert_eq!(streams.len(), 3, "{ledger}");
    let mut dropped_all = 0;
    for (name, s) in streams {
        let u = |k: &str| s[k].as_u64().unwrap();
        assert_eq!(u("fed"), fed(name), "{name}: {s}");
        assert_eq!(
            u("fed"),
            u("written") + u("not_recorded") + u("dropped"),
            "{name}: {s}"
        );
        assert_eq!(s["unaccounted"], 0, "{name}: {s}");
        assert_eq!(s["in_flight"], 0, "{name}: {s}");
        assert_eq!(
            s["dropped_by"]["queue"],
            p["dropped"][name.as_str()]["queue_aus"],
            "{name}: {s}"
        );
        assert!(u("written") > 0, "{name}: {s}");
        dropped_all += u("dropped");
    }
    let audio = &ledger["audio"];
    assert_eq!(audio["fed"].as_u64().unwrap(), fed("audio"), "{audio}");
    assert_eq!(
        audio["fed"].as_u64().unwrap(),
        audio["received"].as_u64().unwrap() + audio["queue_drops"].as_u64().unwrap(),
        "{audio}"
    );
    // The hole in the rear stream is in its file too, inside a clip and not at a seam. (A
    // test host so loaded that the queue dropped GOPs has more holes: only the balance and
    // the totals are checked then.)
    let exact = dropped_all == 0;
    assert!(
        streams["rear_main"]["file_pts"]["gaps"].as_u64().unwrap() >= 1,
        "{ledger}"
    );
    if exact {
        assert_eq!(streams["rear_main"]["file_pts"]["gaps"], 1, "{ledger}");
        assert_eq!(streams["rear_main"]["file_pts"]["seam_gaps"], 0, "{ledger}");
        assert_eq!(streams["front_main"]["file_pts"]["gaps"], 0, "{ledger}");
    }

    // The verdict: two frames the encoders left out (one by its number, one by its time),
    // besides anything a loaded test host made the queue drop.
    assert_eq!(ledger["ok"], false, "{ledger}");
    assert_eq!(
        ledger["lost"].as_u64().unwrap(),
        2 + dropped_all,
        "{ledger}"
    );
    assert_eq!(ledger["lost_lines"], 1, "{ledger}");
    let line = ledger["last_line"].as_str().unwrap_or_default();
    assert!(
        line.starts_with("recorderd: frames LOST: at stop, uptime "),
        "{line}"
    );
    assert!(
        line.contains(&format!("front-main {FRAMES} fed = ")),
        "{line}"
    );
    assert!(line.contains("[1 left out by the encoder, "), "{line}");
    if exact {
        assert!(
            line.contains("[1 left out by the encoder, 0 gaps in the files"),
            "{line}"
        );
        assert!(
            line.contains("[1 left out by the encoder, 1 gaps in the files, 0 at a clip seam]"),
            "{line}"
        );
    }
    assert!(
        line.ends_with(&format!("lost since the start {}", 2 + dropped_all)),
        "{line}"
    );

    // What the ledger calls written is what the files hold, and every file decodes.
    let mut in_files = BTreeMap::<&str, u64>::new();
    let mut gaps = 0;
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
        gaps += c.gaps;
    }
    for (name, s) in streams {
        assert_eq!(
            s["written"].as_u64().unwrap(),
            in_files[name.as_str()],
            "{name}: {s}"
        );
    }
    assert!(gaps >= 1, "the withheld frame is a gap in the rear file");
    let _ = std::fs::remove_dir_all(&dir);
}
