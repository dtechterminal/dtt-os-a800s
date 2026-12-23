//! Live view is published by the feed threads, before the engine queue (the restructure's
//! S05). It used to be published by the engine after the queue, so every engine stall
//! reached the viewer, and an engine that fell behind made the queue drop the front's live
//! stream first (CAMERA-ISSUES R20: the live picture lagged "exactly like the clip").
//!
//! Both tests run real feed threads (`start_media_feeds`) on the simulation's H.265 streams,
//! delivered in real time. Own test binary, one test at a time: the queue and feed counters
//! are process-wide.

mod common;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::{probe, tempdir, wait_for, wait_until};
use dtt_core::media::Camera;
use recorderd::engine::Input;
use recorderd::hal::{AccessUnit, StreamId, StreamInfo, VideoSource};
use recorderd::ledger::{FEEDS, FeedState};
use recorderd::live::{LiveHub, LiveMsg, LiveMuxer, LiveSub};
use recorderd::pipeline::{QUEUE_DROPS, slot};
use recorderd::runner::{QUEUED_BYTES, dequeued, queue, start_media_feeds};

const FPS: u64 = 30;
/// The simulation's streams have a key frame every second.
const GOP: u64 = 30;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The presentation time the simulation gives frame `n`.
fn pts(n: u64) -> u64 {
    (n as f64 * 1e6 / FPS as f64) as u64
}

/// A simulated stream delivered like an encoder's: each access unit when its time comes.
/// Before frame `hold_at` it waits for `go`, like an encoder that stopped for a while. `out`
/// gets the moment each access unit was handed to the feed. With a `viewer` (how many access
/// units it has got) frame `n` is not handed out before the viewer has the `n` before it;
/// `missed` gets the first that did not reach it by itself.
struct Paced {
    inner: Box<dyn VideoSource>,
    t0: Instant,
    n: u64,
    hold_at: Option<u64>,
    go: Arc<AtomicBool>,
    out: Arc<Mutex<Vec<Instant>>>,
    viewer: Option<Arc<AtomicU64>>,
    missed: Arc<Mutex<Option<u64>>>,
}

impl Paced {
    fn new(inner: Box<dyn VideoSource>, t0: Instant) -> Self {
        Self {
            inner,
            t0,
            n: 0,
            hold_at: None,
            go: Arc::default(),
            out: Arc::default(),
            viewer: None,
            missed: Arc::default(),
        }
    }
}

impl VideoSource for Paced {
    fn info(&self) -> StreamInfo {
        self.inner.info()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.hold_at == Some(self.n) {
            while !self.go.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        if let Some(v) = &self.viewer
            && self.missed.lock().unwrap().is_none()
            && !reached(v, self.n)
        {
            *self.missed.lock().unwrap() = Some(self.n);
        }
        let Some(au) = self.inner.next_au()? else {
            return Ok(None);
        };
        self.n += 1;
        wait_until(self.t0, au.pts_us);
        self.out.lock().unwrap().push(Instant::now());
        Ok(Some(au))
    }
}

/// Waits until `viewer` has got `n` access units. False if it has not after 5 s: far more than
/// a busy test host needs.
fn reached(viewer: &AtomicU64, n: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while viewer.load(Ordering::SeqCst) < n {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// What loads the queue, as in `feed_gop.rs`: 48 kB frames every 500 µs on the front main
/// stream (96 MB/s, so a 250 ms engine stall fills the 16 MB queue). Not a live stream: its
/// bytes are never parsed.
struct Load {
    n: u64,
    frames: u64,
    t0: Instant,
}

impl VideoSource for Load {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: StreamId::FRONT_MAIN,
            fps: 30.0,
            width: 640,
            height: 360,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.n >= self.frames {
            return Ok(None);
        }
        wait_until(self.t0, self.n * 500);
        let au = AccessUnit {
            stream: StreamId::FRONT_MAIN,
            pts_us: self.n * 33_333,
            key: self.n.is_multiple_of(GOP),
            data: vec![0u8; 48 << 10].into(),
        };
        self.n += 1;
        Ok(Some(au))
    }
}

/// One access unit a viewer got: its time, whether it is a key frame, and when it came.
type Seen = (u64, bool, Instant);

/// A viewer: reads its subscription until the stream ends. Also how many access units it has
/// so far.
fn watch(mut sub: LiveSub) -> (JoinHandle<Vec<Seen>>, Arc<AtomicU64>) {
    let count: Arc<AtomicU64> = Arc::default();
    let n = count.clone();
    let thread = std::thread::spawn(move || {
        let mut got = Vec::new();
        loop {
            match sub.recv_timeout(Duration::from_secs(10)) {
                Ok(LiveMsg::Au(a)) => {
                    got.push((a.pts_us, a.key, Instant::now()));
                    n.fetch_add(1, Ordering::SeqCst);
                }
                Ok(LiveMsg::Init(..)) => {}
                Ok(LiveMsg::End(_)) | Err(_) => return got,
            }
        }
    });
    (thread, count)
}

/// The simulation's video sources (640×360 front, 320×180 front low, 640×360 rear) and a hub.
/// The engine is not run here: only its streams and its hub are used.
fn sources(seconds: u64, tag: &str) -> (Vec<Box<dyn VideoSource>>, Arc<LiveHub>) {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(seconds), &sd, &data).unwrap();
    let hub = env.engine.live.clone();
    let video = env.sources.video;
    drop(env.engine);
    let _ = std::fs::remove_dir_all(&dir);
    (video, hub)
}

fn wait_ended(streams: &[StreamId]) {
    wait_for("the feeds ended", Duration::from_secs(30), || {
        streams
            .iter()
            .all(|s| FEEDS[slot(*s)].snapshot().state == FeedState::Ended)
    });
}

/// The `feed_gop.rs` set-up: an engine that stalls 250 ms of every 300 ms, and a front main
/// stream that fills the queue meanwhile, so the queue drops GOPs of the front low stream
/// (first) and of the rear. A live viewer of each camera still gets every access unit, in
/// order, as the feed takes it: each one before the source hands out the next, and a stall
/// does not end before both viewers have got the seven frames that 250 ms bring. Live view
/// that went through the engine or the queue would get none of them.
///
/// (There were limits in time here, 50 ms from the source to the viewer and two frame periods
/// between two arrivals. A busy test host stops a thread for longer: one access unit was
/// 69 ms late. The time is judged by the median now.)
#[test]
fn a_stalled_engine_and_a_full_queue_do_not_reach_a_live_viewer() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    const SECONDS: u64 = 5;
    const FRAMES: u64 = SECONDS * FPS;
    let (video, hub) = sources(SECONDS, "live-from-feed");
    let drops_before = QUEUE_DROPS.snapshot();
    // Both viewers are there before the first frame: they must get all of them.
    let (front, front_got) = watch(hub.subscribe(Camera::Front).unwrap());
    let (rear, rear_got) = watch(hub.subscribe(Camera::Rear).unwrap());
    let viewers = [front_got.clone(), rear_got.clone()];

    let t0 = Instant::now() + Duration::from_millis(50);
    let mut feeds: Vec<Box<dyn VideoSource>> = vec![Box::new(Load {
        n: 0,
        frames: SECONDS * 2000,
        t0,
    })];
    let mut handed_out = Vec::new();
    for v in video {
        let stream = v.info().stream;
        if stream != StreamId::FRONT_MAIN {
            let mut src = Paced::new(v, t0);
            src.viewer = Some(match stream.camera {
                Camera::Front => front_got.clone(),
                Camera::Rear => rear_got.clone(),
            });
            handed_out.push((stream.camera, src.out.clone(), src.missed.clone()));
            feeds.push(Box::new(src));
        }
    }
    assert_eq!(feeds.len(), 3);
    let (tx, rx) = queue();
    start_media_feeds(feeds, None, &tx, Some(&hub));
    drop(tx);

    // An engine that stalls 250 ms out of every 300 ms, and longer on a host too busy to
    // bring the viewers what comes in 250 ms.
    const IN_A_STALL: u64 = 7;
    let mut low_received = 0;
    let mut stalls = 0;
    let mut next_stall = Instant::now();
    loop {
        if Instant::now() >= next_stall {
            let before = viewers.each_ref().map(|v| v.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_millis(250));
            for (v, had) in viewers.iter().zip(before) {
                assert!(
                    reached(v, (had + IN_A_STALL).min(FRAMES)),
                    "the viewers waited for the engine: {had} access units before the stall, {} in it",
                    v.load(Ordering::SeqCst) - had
                );
            }
            stalls += 1;
            next_stall = Instant::now() + Duration::from_millis(50);
        }
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(input) => {
                dequeued(&input);
                if let Input::Video(a) = input {
                    low_received += u64::from(a.stream == StreamId::FRONT_LOW);
                }
            }
            Err(_) => break,
        }
    }
    assert_eq!(QUEUED_BYTES.load(Ordering::Relaxed), 0);
    wait_ended(&[
        StreamId::FRONT_MAIN,
        StreamId::FRONT_LOW,
        StreamId::REAR_MAIN,
    ]);
    hub.end_all("unavailable");

    // The queue dropped whole GOPs of the low-resolution stream, the front's live stream.
    let drops = QUEUE_DROPS.snapshot();
    let low = slot(StreamId::FRONT_LOW);
    let (dropped, gops) = (
        drops[low].0 - drops_before[low].0,
        drops[low].1 - drops_before[low].1,
    );
    assert!(dropped > 0 && gops > 0, "the queue must drop: {drops:?}");
    assert_eq!(low_received + dropped, FRAMES);

    let ms = |from: Instant, to: Instant| to.saturating_duration_since(from).as_secs_f64() * 1000.0;
    for (camera, viewer) in [(Camera::Front, front), (Camera::Rear, rear)] {
        let name = camera.api_name();
        let got = viewer.join().unwrap();
        // Every access unit, in order, key frames where the stream has them.
        assert_eq!(got.len() as u64, FRAMES, "{name}");
        for (n, (t, key, _)) in got.iter().enumerate() {
            let n = n as u64;
            assert_eq!((*t, *key), (pts(n), n.is_multiple_of(GOP)), "{name} {n}");
        }
        // As the feed takes it: the next frame was not handed out before.
        let (_, out, missed) = handed_out.iter().find(|h| h.0 == camera).unwrap();
        assert_eq!(*missed.lock().unwrap(), None, "{name}: not there by itself");
        let out = out.lock().unwrap();
        assert_eq!(out.len(), got.len(), "{name}");
        let mut delays: Vec<f64> = got
            .iter()
            .zip(out.iter())
            .map(|(g, o)| ms(*o, g.2))
            .collect();
        delays.sort_by(f64::total_cmp);
        let (median, delay) = (delays[delays.len() / 2], delays[delays.len() - 1]);
        let gap = got
            .windows(2)
            .map(|w| ms(w[0].2, w[1].2))
            .fold(0.0, f64::max);
        let source_gap = out.windows(2).map(|w| ms(w[0], w[1])).fold(0.0, f64::max);
        eprintln!(
            "{name}: {FRAMES} access units; longest from the source to the viewer {delay:.2} ms, median {median:.2} ms; longest arrival gap {gap:.1} ms (the source's own longest gap {source_gap:.1} ms)"
        );
        assert!(
            median < 500.0 / FPS as f64,
            "{name}: a viewer got its access units {median:.1} ms late"
        );
    }

    // About one stall every 300 ms of the 5 s; fewer when the host made them longer.
    assert!(stalls >= 5, "{stalls} stalls");

    // What the feeds counted: every access unit converted and published, nobody dropped.
    let st = hub.status();
    for (camera, stream) in [("front", "front_low"), ("rear", "rear_main")] {
        let c = &st[camera];
        assert_eq!(c["stream"], stream, "{st}");
        assert_eq!(c["access_units"], FRAMES, "{st}");
        assert_eq!(c["published"], FRAMES, "{st}");
        assert_eq!(
            (&c["slow_viewers"], &c["waited"]),
            (&0.into(), &0.into()),
            "{st}"
        );
    }
}

/// A viewer that joins in the middle of a GOP starts at once from the cached GOP: with the
/// stream stopped after frame 44, it has the parameter sets, the key frame 30 and the 14
/// frames after it without anything more being published. When the stream goes on, the
/// viewer goes on with frame 45, and what it got plays.
#[test]
fn a_viewer_joining_mid_gop_starts_from_the_cached_gop() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    const SECONDS: u64 = 3;
    const HELD_AT: u64 = 45;
    let (video, hub) = sources(SECONDS, "live-cached-gop");
    let low = video
        .into_iter()
        .find(|v| v.info().stream == StreamId::FRONT_LOW)
        .unwrap();
    let go = Arc::new(AtomicBool::new(false));
    let mut src = Paced::new(low, Instant::now());
    src.hold_at = Some(HELD_AT);
    src.go = go.clone();
    // Nobody reads the queue during the test: 3 s of this stream fit in it.
    let (tx, rx) = queue();
    start_media_feeds(vec![Box::new(src)], None, &tx, Some(&hub));
    drop(tx);
    wait_for("45 access units published", Duration::from_secs(20), || {
        hub.status()["front"]["published"] == HELD_AT
    });

    let mut sub = hub.subscribe(Camera::Front).unwrap();
    let mut msgs = Vec::new();
    while let Ok(m) = sub.try_recv() {
        msgs.push(m);
    }
    // Still nothing more: the stream is stopped, so all of it came from the cache.
    std::thread::sleep(Duration::from_millis(100));
    assert!(sub.try_recv().is_err());
    assert!(matches!(msgs[0], LiveMsg::Init(..)), "{:?}", msgs[0]);
    let cached: Vec<(u64, bool)> = msgs[1..]
        .iter()
        .map(|m| match m {
            LiveMsg::Au(a) => (a.pts_us, a.key),
            m => panic!("{m:?}"),
        })
        .collect();
    let want: Vec<(u64, bool)> = (GOP..HELD_AT).map(|n| (pts(n), n == GOP)).collect();
    assert_eq!(cached, want);

    // The stream goes on: the viewer continues where the cache ended.
    go.store(true, Ordering::SeqCst);
    wait_ended(&[StreamId::FRONT_LOW]);
    while let Ok(m) = sub.try_recv() {
        msgs.push(m);
    }
    let frames = SECONDS * FPS;
    let seen: Vec<u64> = msgs
        .iter()
        .filter_map(|m| match m {
            LiveMsg::Au(a) => Some(a.pts_us),
            _ => None,
        })
        .collect();
    assert_eq!(seen, (GOP..frames).map(pts).collect::<Vec<_>>());

    // As a viewer's fMP4 it plays, from the cached key frame on.
    let mut mux = LiveMuxer::default();
    let mut out = Vec::new();
    let mut kinds = Vec::new();
    for m in &msgs {
        for (kind, payload) in mux.frames(m) {
            kinds.push(kind);
            if kind != 1 {
                out.extend_from_slice(&payload);
            }
        }
    }
    assert_eq!(
        kinds[..3],
        [1, 2, 5],
        "meta, init, then the cached key frame"
    );
    let dir = tempdir("live-cached-gop-out");
    let file = dir.join("live.mp4");
    std::fs::write(&file, &out).unwrap();
    let p = probe(&file);
    assert_eq!(p.codecs, ["hevc"]);
    assert_eq!(p.video_frames, frames - GOP);
    let _ = std::fs::remove_dir_all(&dir);

    // Leave the process-wide queue counters as they were.
    while let Ok(input) = rx.try_recv() {
        dequeued(&input);
    }
    assert_eq!(QUEUED_BYTES.load(Ordering::Relaxed), 0);
}
