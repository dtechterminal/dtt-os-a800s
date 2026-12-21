//! `pipeline.feeds.<stream>.read` says how a stream's source reads its encoder's ring from
//! the moment the feed starts.
//!
//! A feed used to publish what its source knows of its ring only with an access unit or an
//! error. Until then status had the counters' zeroes, which read `"mode": "direct"`,
//! `"cached": false` and a ring of 0 bytes: for every stream before its first frame, and for
//! good for one that delivers nothing (the rear source exists while the rear camera has no
//! channel, D18). In a boot that reads cached that is what a source that fell back looks like,
//! and a check over every stream (RECORDERD-VALIDATION V26) fails on it.
//!
//! Own test binary: the feed counters are process-wide.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use recorderd::hal::{AccessUnit, RingRead, RingStat, StreamId, StreamInfo, VideoSource};
use recorderd::ledger::{FEEDS, FeedState};
use recorderd::pipeline::slot;
use recorderd::runner::{queue, start_media_feeds};

/// A source that delivers nothing until it is told to end, as a channel without a picture
/// does, and says of its ring what `ring` holds (`None`: the simulation, which has none).
struct Silent {
    stream: StreamId,
    ring: Option<RingStat>,
    end: Arc<AtomicBool>,
}

impl VideoSource for Silent {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: self.stream,
            fps: 25.0,
            width: 1920,
            height: 1080,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        while !self.end.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(None)
    }

    fn ring(&self) -> Option<RingStat> {
        self.ring
    }
}

#[test]
fn a_feed_says_how_its_source_reads_before_the_first_access_unit() {
    let end = Arc::new(AtomicBool::new(false));
    let silent = |stream, ring| -> Box<dyn VideoSource> {
        Box::new(Silent {
            stream,
            ring,
            end: end.clone(),
        })
    };
    let asked = |read, cached, capacity_bytes| {
        Some(RingStat {
            capacity_bytes,
            read,
            cached,
            ..RingStat::default()
        })
    };
    let (tx, rx) = queue();
    start_media_feeds(
        vec![
            // Reads cached, and compares: the mapping is there.
            silent(
                StreamId::FRONT_MAIN,
                asked(RingRead::Verify, true, 4_147_200),
            ),
            // Told to read cached, but its library has not the functions for it.
            silent(StreamId::FRONT_LOW, asked(RingRead::Cached, false, 115_200)),
            // The rear camera's source while it has no channel.
            silent(
                StreamId::REAR_MAIN,
                asked(RingRead::Cached, true, 1_036_800),
            ),
            // A source without a ring.
            silent(StreamId::REAR_LOW, None),
        ],
        None,
        &tx,
        None,
    );
    // Said when the feeds were started: no access unit has come, and none will.
    for (stream, mode, cached, capacity) in [
        (StreamId::FRONT_MAIN, "verify", true, 4_147_200u64),
        (StreamId::FRONT_LOW, "cached", false, 115_200),
        (StreamId::REAR_MAIN, "cached", true, 1_036_800),
        (StreamId::REAR_LOW, "direct", false, 0),
    ] {
        let snap = FEEDS[slot(stream)].snapshot();
        assert_eq!(
            (snap.state, snap.fed, snap.errors),
            (FeedState::Running, 0, 0),
            "{stream:?}"
        );
        let json = snap.json();
        assert_eq!(json["read"]["mode"], mode, "{stream:?}: {json}");
        assert_eq!(json["read"]["cached"], cached, "{stream:?}: {json}");
        assert_eq!(
            json["ring"]["capacity_bytes"], capacity,
            "{stream:?}: {json}"
        );
        // `verify_ms` goes with the mode, so it is there from the start as well.
        assert_eq!(
            json["read"].get("verify_ms").is_some(),
            mode == "verify",
            "{stream:?}: {json}"
        );
    }
    // The sources end; nothing went into the queue.
    end.store(true, Ordering::SeqCst);
    let t0 = Instant::now();
    while FEEDS[..4]
        .iter()
        .any(|f| f.snapshot().state != FeedState::Ended)
    {
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "the feeds did not end"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(tx);
    assert!(rx.try_iter().next().is_none());
    assert_eq!(FEEDS[slot(StreamId::REAR_MAIN)].snapshot().fed, 0);
}
