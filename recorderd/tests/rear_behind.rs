//! `engine_batch_ms` and an engine that is behind its queue (its start, a slow card): what it
//! last said about the rear camera is then older than the frames that arrive, so the feed may
//! not keep them by it. Each case runs without the switch and with it, frame by frame and not in
//! real time, and has to put the same rear frames on the card. One test, and a test binary of
//! its own: the switch and the feeds are process-wide.

mod common;

use std::io;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use common::{gop_chain, mp4s, probe, tempdir};
use recorderd::engine::Engine;
use recorderd::hal::{AccessUnit, StreamId, StreamInfo, VideoSource};
use recorderd::ledger::FEEDS;
use recorderd::pipeline::slot;
use recorderd::presence::PresenceConfig;
use recorderd::runner::{dequeued, queue, send_rear_read, start_media_feeds};
use recorderd::tune::TUNE;

const SOON: Duration = Duration::from_secs(20);
/// How often the decoder is read, ms.
const READ_MS: u64 = 500;
const END_MS: u64 = 10_000;

/// A stream that delivers what the test sends it, and says each time that it is asked for the
/// next access unit: the feed is through with the one before.
struct Told {
    info: StreamInfo,
    frames: Receiver<AccessUnit>,
    asked: Sender<()>,
}

impl VideoSource for Told {
    fn info(&self) -> StreamInfo {
        self.info.clone()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        let _ = self.asked.send(());
        Ok(self.frames.recv().ok())
    }
}

/// The test's side of a [`Told`], with the access units still to come.
struct Camera {
    units: std::iter::Peekable<std::vec::IntoIter<AccessUnit>>,
    to: Sender<AccessUnit>,
    asked: Receiver<()>,
}

impl Camera {
    fn new(mut inner: Box<dyn VideoSource>) -> (Self, Box<dyn VideoSource>) {
        let mut units = Vec::new();
        while let Some(au) = inner.next_au().unwrap() {
            units.push(au);
        }
        let (to, frames) = mpsc::channel();
        let (asks, asked) = mpsc::channel();
        let told = Told {
            info: inner.info(),
            frames,
            asked: asks,
        };
        let camera = Self {
            units: units.into_iter().peekable(),
            to,
            asked,
        };
        (camera, Box::new(told))
    }

    /// The access units up to `ms`, each through the feed before the next.
    fn deliver(&mut self, ms: u64, picture: impl Fn(u64) -> bool) {
        while let Some(mut au) = self.units.next_if(|au| au.pts_us < ms * 1000) {
            if !picture(au.pts_us / 1000) {
                // The decoder's no-signal frame.
                au.data = vec![0; 50].into();
            }
            self.to.send(au).unwrap();
            self.asked.recv_timeout(SOON).expect("the feed is through");
        }
    }
}

struct Case {
    tag: &'static str,
    /// What the decoder says at a time (ms), and whether the frames show a picture.
    status: fn(u64) -> u32,
    picture: fn(u64) -> bool,
    guard: u64,
    /// The engine takes nothing from the queue in this time, but for the first read in it.
    behind: std::ops::Range<u64>,
    /// Frames the feed keeps with the switch.
    keeps: bool,
}

/// The rear's samples in the files of a run, and how many frames stayed in the feed.
fn run(c: &Case, batch_ms: u32) -> (u64, u64) {
    TUNE.set(&format!("engine_batch_ms={batch_ms}")).unwrap();
    let dir = tempdir(c.tag);
    let sd = dir.join("sd");
    let mut spec = common::spec(END_MS / 1000);
    spec.front_low = None;
    let env = recorderd::simulation::build(&spec, &sd, &dir.join("data")).unwrap();
    let mut engine = env.engine;
    engine.set_rear_presence(PresenceConfig {
        connect_after_us: 1_000_000,
        disconnect_after_us: 2_000_000,
        first_decision_us: 2_000_000,
        picture_bytes_per_s: c.guard,
    });
    let (tx, rx) = queue();
    let (mut cameras, mut sources) = (Vec::new(), Vec::new());
    for v in env.sources.video {
        let (camera, source) = Camera::new(v);
        cameras.push(camera);
        sources.push(source);
    }
    start_media_feeds(sources, None, &tx, None);
    for camera in &cameras {
        camera.asked.recv_timeout(SOON).expect("the feed runs");
    }
    let kept = || FEEDS[slot(StreamId::REAR_MAIN)].kept_frames();
    let before = kept();
    let take = |e: &mut Engine, n: usize| {
        for i in rx.try_iter().take(n) {
            dequeued(&i);
            e.handle(i);
        }
    };
    for ms in (0..END_MS).step_by(READ_MS as usize) {
        assert!(send_rear_read(&tx, ms * 1000 + 1, Some((c.status)(ms))));
        if !c.behind.contains(&ms) || ms == c.behind.start {
            take(&mut engine, usize::MAX);
        }
        for camera in &mut cameras {
            camera.deliver(ms + READ_MS, c.picture);
        }
        if !c.behind.contains(&ms) {
            take(&mut engine, usize::MAX);
        }
    }
    let kept = kept() - before;
    engine.shutdown();
    let row = engine.ledger_status(true)["streams"]["rear_main"].clone();
    assert_eq!(row["dropped"], 0, "{}, {batch_ms} ms: {row}", c.tag);
    let samples = rear_samples(&sd, &format!("{}, {batch_ms} ms", c.tag));
    assert_eq!(row["written"], samples, "{}: {row}", c.tag);
    let _ = std::fs::remove_dir_all(&dir);
    (samples, kept)
}

/// Every rear clip is whole: no frame missing, none without its reference, all decoded.
fn rear_samples(sd: &Path, what: &str) -> u64 {
    let mut n = 0;
    for f in mp4s(&sd.join("Normal/Back")) {
        let c = gop_chain(&f, 30, 30).unwrap_or_else(|e| panic!("{what}: {}: {e}", f.display()));
        assert_eq!((c.gaps, probe(&f).video_frames), (0, c.samples), "{what}");
        n += c.samples;
    }
    n
}

#[test]
fn a_rear_camera_loses_no_frame_to_an_engine_that_is_behind() {
    for c in [
        // The camera is on the cable, and the engine opens late: it has taken the first read
        // and not decided yet.
        Case {
            tag: "rear-behind-start",
            status: |_| 2,
            picture: |_| true,
            guard: u64::MAX,
            behind: 0..4000,
            keeps: false,
        },
        // Plugged in at 4.5 s while the engine is behind. It finds the camera at 5.5 s, and the
        // newest read says for a moment that there is none.
        Case {
            tag: "rear-behind-plug",
            status: |ms| match ms {
                0..4500 | 6500..7500 => 1,
                _ => 2,
            },
            picture: |ms| ms >= 4500,
            guard: u64::MAX,
            behind: 4000..7500,
            keeps: true,
        },
        // The same with a decoder that never says so: the picture guard has to find it.
        Case {
            tag: "rear-behind-picture",
            status: |_| 1,
            picture: |ms| ms >= 4500,
            guard: 4000,
            behind: 4000..7500,
            keeps: true,
        },
    ] {
        let (today, none) = run(&c, 0);
        assert_eq!(none, 0, "{}: kept without the switch", c.tag);
        assert!(today >= 60, "{}: {today} rear frames recorded", c.tag);
        let (batched, kept) = run(&c, 100);
        assert_eq!(batched, today, "{}: rear frames recorded", c.tag);
        assert_eq!(kept > 0, c.keeps, "{}: {kept} kept", c.tag);
    }
    TUNE.set("engine_batch_ms=0").unwrap();
}
