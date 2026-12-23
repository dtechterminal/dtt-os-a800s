//! CAMERA-ISSUES R20 with R19: a rear that is not recorded (no camera on the cable, or the
//! first presence decision pending) still reaches the engine (its picture guard counts the
//! bytes), but uses none of the queue's budget, never makes another stream drop, and what the
//! queue cannot take of it is not counted as a drop. Own test binary: the queue state is
//! process-wide.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use recorderd::engine::Input;
use recorderd::hal::{AccessUnit, StreamId, StreamInfo, VideoSource};
use recorderd::ledger::{FEEDS, Row, Skip};
use recorderd::pipeline::{QUEUE_DROPS, slot};
use recorderd::runner::{QUEUED_BYTES, dequeued, queue, set_rear_recorded, start_media_feeds};

/// `n` frames of `size` bytes, as fast as the feed takes them; `done` once all are offered.
struct Burst {
    stream: StreamId,
    size: usize,
    n: u64,
    left: u64,
    done: Arc<AtomicBool>,
}

impl VideoSource for Burst {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: self.stream,
            fps: 25.0,
            width: 640,
            height: 360,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.left == 0 {
            self.done.store(true, Ordering::SeqCst);
            return Ok(None);
        }
        self.left -= 1;
        self.n += 1;
        Ok(Some(AccessUnit {
            stream: self.stream,
            pts_us: self.n * 40_000,
            key: self.n % 25 == 1,
            data: vec![0; self.size].into(),
        }))
    }
}

fn wait(flag: &AtomicBool) {
    let t0 = Instant::now();
    while !flag.load(Ordering::SeqCst) {
        assert!(t0.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_rear_that_is_not_recorded_uses_no_budget_and_drops_uncounted() {
    set_rear_recorded(false);
    let (tx, rx) = queue();
    // Nobody reads yet (a stalled engine). The rear sends more than the channel holds.
    let rear_done = Arc::new(AtomicBool::new(false));
    start_media_feeds(
        vec![Box::new(Burst {
            stream: StreamId::REAR_MAIN,
            size: 1000,
            n: 0,
            left: 5000,
            done: rear_done.clone(),
        })],
        None,
        &tx,
        None,
    );
    wait(&rear_done);
    assert_eq!(QUEUED_BYTES.load(Ordering::Relaxed), 0, "no budget used");
    assert_eq!(QUEUE_DROPS.snapshot()[slot(StreamId::REAR_MAIN)], (0, 0));

    // The front still gets its whole budget: 100 × 100 kB fit in 16 MB, none dropped.
    let front_done = Arc::new(AtomicBool::new(false));
    start_media_feeds(
        vec![Box::new(Burst {
            stream: StreamId::FRONT_MAIN,
            size: 100_000,
            n: 0,
            left: 100,
            done: front_done.clone(),
        })],
        None,
        &tx,
        None,
    );
    wait(&front_done);
    drop(tx);
    let front = QUEUE_DROPS.snapshot()[slot(StreamId::FRONT_MAIN)];
    let (mut rear_seen, mut front_seen) = (0, 0);
    while let Ok(i) = rx.recv_timeout(Duration::from_secs(2)) {
        dequeued(&i);
        if let Input::Video(a) = i {
            if a.stream == StreamId::REAR_MAIN {
                rear_seen += 1;
            } else {
                front_seen += 1;
            }
        }
    }
    // The rear filled the channel's free slots (the rest went uncounted); the front lost only
    // what the full channel could not take, counted.
    assert!(rear_seen > 0);
    assert_eq!(front_seen + front.0, 100);
    // Accounting is exact: nothing is left counted once the queue is drained.
    assert_eq!(QUEUED_BYTES.load(Ordering::Relaxed), 0);
    assert_eq!(QUEUE_DROPS.snapshot()[slot(StreamId::REAR_MAIN)], (0, 0));
    // The frame ledger explains every rear frame without a loss: what the channel could not
    // take was discarded as not recorded, the rest reached the engine (which skips it for
    // the same reason). Its times are not judged for gaps.
    let rear = FEEDS[slot(StreamId::REAR_MAIN)].snapshot();
    assert_eq!(rear.fed, 5000);
    assert_eq!(rear.unrecorded, 5000 - rear_seen);
    assert_eq!((rear.pts.steps, rear.pts.gaps), (0, 0), "{rear:?}");
    let mut skipped = [0; Skip::N];
    skipped[Skip::RearNotRecorded as usize] = rear_seen;
    let row = Row {
        fed: rear.fed,
        unrecorded: rear.unrecorded,
        received: rear_seen,
        skipped,
        ..Row::default()
    };
    assert_eq!(
        (row.unaccounted(), row.lost(), row.in_flight()),
        (0, 0, 0),
        "{row:?}"
    );
    assert_eq!(row.not_recorded(), 5000, "{row:?}");
    let front_fed = FEEDS[slot(StreamId::FRONT_MAIN)].snapshot();
    assert_eq!(front_fed.fed, 100);
    assert_eq!(front_fed.unrecorded, 0);
    set_rear_recorded(true);
}
