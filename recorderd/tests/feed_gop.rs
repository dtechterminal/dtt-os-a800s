//! CAMERA-ISSUES R20: when the engine stalls, the feed threads drop at the queue. They used to
//! drop single access units whenever the byte budget was full, so a clip got P-frames without
//! their references. Now each stream drops whole GOPs (a GOP is kept as a prefix), and the
//! low-resolution stream goes first. Own test binary: the queue counters are process-wide.

use std::io;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use recorderd::engine::Input;
use recorderd::hal::{AccessUnit, StreamId, StreamInfo, VideoSource};
use recorderd::ledger::{FEEDS, FeedState, Row, Skip};
use recorderd::pipeline::{QUEUE_DROPS, slot};
use recorderd::runner::{DROPPED, QUEUED_BYTES, dequeued, queue, start_media_feeds};

const GOP: u64 = 30;
const FRAMES: u64 = 2400;

/// IPPP frames with a key frame every [`GOP`], numbered in their first bytes, one every 500 µs.
struct Synthetic {
    stream: StreamId,
    size: usize,
    n: u64,
    t0: Instant,
}

impl VideoSource for Synthetic {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: self.stream,
            fps: 30.0,
            width: 640,
            height: 360,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.n >= FRAMES {
            return Ok(None);
        }
        let due = self.t0 + Duration::from_micros(self.n * 500);
        if let Some(w) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(w);
        }
        let mut data = vec![0u8; self.size];
        // Inverted: the number's own zeros would make a start code.
        data[..8].copy_from_slice(&(!self.n).to_be_bytes());
        let au = AccessUnit {
            stream: self.stream,
            pts_us: self.n * 33_333,
            key: self.n.is_multiple_of(GOP),
            data: data.into(),
        };
        self.n += 1;
        Ok(Some(au))
    }
}

#[test]
fn a_stalled_engine_makes_the_feeds_drop_whole_gops_low_resolution_first() {
    let (tx, rx) = queue();
    let t0 = Instant::now();
    let src = |stream, size| -> Box<dyn VideoSource> {
        Box::new(Synthetic {
            stream,
            size,
            n: 0,
            t0,
        })
    };
    start_media_feeds(
        vec![
            src(StreamId::FRONT_MAIN, 48 << 10),
            src(StreamId::FRONT_LOW, 12 << 10),
        ],
        None,
        &tx,
        None,
    );
    drop(tx);
    // The engine takes nothing until the stall has reached the main stream, however long this
    // machine needs to make frames for that...
    let t = Instant::now();
    while QUEUE_DROPS.snapshot()[slot(StreamId::FRONT_MAIN)].1 == 0 {
        assert!(
            t.elapsed() < Duration::from_secs(60),
            "the queue never filled"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // ... and then stalls 250 ms out of every 300 ms.
    let mut got: [Vec<(u64, bool)>; 2] = [Vec::new(), Vec::new()];
    let mut next_stall = Instant::now();
    loop {
        if Instant::now() >= next_stall {
            std::thread::sleep(Duration::from_millis(250));
            next_stall = Instant::now() + Duration::from_millis(50);
        }
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(input) => {
                dequeued(&input);
                if let Input::Video(a) = input {
                    let n = !u64::from_be_bytes(a.data.bytes()[..8].try_into().unwrap());
                    let i = usize::from(a.stream == StreamId::FRONT_LOW);
                    got[i].push((n, a.key));
                }
            }
            Err(_) => break,
        }
    }
    assert_eq!(QUEUED_BYTES.load(Ordering::Relaxed), 0);

    let drops = QUEUE_DROPS.snapshot();
    for (i, stream) in [StreamId::FRONT_MAIN, StreamId::FRONT_LOW]
        .iter()
        .enumerate()
    {
        let g = &got[i];
        // Every frame kept follows the previous one, or starts a later GOP.
        let mut prev: Option<u64> = None;
        for &(n, key) in g {
            assert_eq!(key, n.is_multiple_of(GOP));
            match prev {
                None => assert!(key, "{} starts at frame {n}", stream.name()),
                Some(p) if n != p + 1 => assert!(
                    key && n > p,
                    "{}: frame {n} after {p}: its references were dropped",
                    stream.name()
                ),
                _ => {}
            }
            prev = Some(n);
        }
        let (aus, gops) = drops[slot(*stream)];
        assert_eq!(aus, FRAMES - g.len() as u64, "{}", stream.name());
        assert!(gops > 0, "{}", stream.name());

        // The frame ledger's side of the same thing: the feed counted every frame it took,
        // and what it took is what the engine got plus what the queue's gate dropped.
        let feed = FEEDS[slot(*stream)].snapshot();
        assert_eq!(feed.state, FeedState::Ended, "{}", stream.name());
        assert_eq!(feed.fed, FRAMES, "{}", stream.name());
        assert_eq!(feed.unrecorded, 0, "{}", stream.name());
        let mut skipped = [0; Skip::N];
        skipped[Skip::NotRecording as usize] = g.len() as u64;
        let row = Row {
            fed: feed.fed,
            queue_drops: aus,
            unrecorded: feed.unrecorded,
            received: g.len() as u64,
            skipped,
            ..Row::default()
        };
        assert_eq!(row.in_flight(), 0, "{}: {row:?}", stream.name());
        assert_eq!(row.unaccounted(), 0, "{}: {row:?}", stream.name());
        assert_eq!(row.dropped(), aus, "{}: {row:?}", stream.name());
        assert_eq!(row.json(false)["dropped"], aus, "{}", stream.name());
        assert_eq!(
            row.json(true)["dropped_by"]["queue"],
            aus,
            "{}",
            stream.name()
        );
        // The source skipped nothing: its presentation times step evenly, whatever the queue
        // dropped after the feed. It gives no frame numbers and no clock to compare with.
        assert_eq!(feed.pts.steps, FRAMES - 1, "{}", stream.name());
        assert_eq!((feed.pts.gaps, feed.pts.missing), (0, 0), "{feed:?}");
        assert_eq!(feed.encoder_missing(), 0, "{feed:?}");
        assert_eq!(feed.seq_known, None, "{feed:?}");
        assert_eq!(feed.capture.n, 0, "{feed:?}");
    }
    // Slots no feed was started for stay out of status.
    let feeds = recorderd::ledger::feeds_json();
    // Sorted here: a workspace build turns on serde_json's `preserve_order` (a host tool's
    // feature), and the keys are then in the order they were added.
    let mut names: Vec<&String> = feeds.as_object().unwrap().keys().collect();
    names.sort();
    assert_eq!(names, ["front_low", "front_main"], "{feeds}");
    let (main, low) = (
        drops[slot(StreamId::FRONT_MAIN)],
        drops[slot(StreamId::FRONT_LOW)],
    );
    assert!(
        main.0 > 0,
        "the stall must reach the main stream too: {drops:?}"
    );
    assert!(low.0 > main.0, "low-resolution first: {drops:?}");
    assert_eq!(DROPPED.load(Ordering::Relaxed), main.0 + low.0);
}
