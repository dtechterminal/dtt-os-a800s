//! `engine_batch_ms` with a rear that is not recorded: its frames stay in the feed, counted for
//! the ledger and for the picture guard, and reach the engine again as soon as a read of the
//! decoder may end that, or it waits for one because a rear stream has a fault. One test, and a
//! test binary of its own: the switch and the feeds' counters are process-wide.

mod common;

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use common::{tempdir, wait_for};
use recorderd::engine::Input;
use recorderd::hal::{AccessUnit, StreamId, StreamInfo, VideoSource};
use recorderd::ledger::FEEDS;
use recorderd::pipeline::slot;
use recorderd::presence::{PresenceConfig, Rear};
use recorderd::runner::{QUEUED_BYTES, dequeued, queue, start_media_feeds};
use recorderd::tune::TUNE;

const S: u64 = 1_000_000;
const SOON: Duration = Duration::from_secs(20);

/// A stream that delivers the frames the test sends it (their times, µs).
struct Told {
    stream: StreamId,
    frames: Receiver<u64>,
}

impl VideoSource for Told {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: self.stream,
            fps: 25.0,
            width: 640,
            height: 360,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        Ok(self.frames.recv().ok().map(|pts_us| AccessUnit {
            stream: self.stream,
            pts_us,
            key: false,
            data: vec![0; 1000].into(),
        }))
    }
}

/// Sends `n` frames from `from_us` on, 40 ms apart, and waits until the feed is through.
fn feed(to: &Sender<u64>, stream: StreamId, from_us: u64, n: u64) {
    let c = &FEEDS[slot(stream)];
    let before = c.flow().1;
    for i in 0..n {
        to.send(from_us + i * 40_000).unwrap();
    }
    // `fed` counts a frame before it is offered: one more is asked for by then.
    wait_for("the feed", SOON, || c.flow().1 == before + n);
    std::thread::sleep(Duration::from_millis(50));
}

#[test]
fn a_rear_that_is_not_recorded_stays_in_the_feed_until_the_engine_needs_it() {
    let dir = tempdir("rear-kept");
    let env =
        recorderd::simulation::build(&common::spec(2), &dir.join("sd"), &dir.join("data")).unwrap();
    let mut engine = env.engine;
    engine.set_rear_presence(PresenceConfig {
        picture_bytes_per_s: 16_000,
        disconnect_after_us: S,
        first_decision_us: S,
        ..PresenceConfig::default()
    });
    engine.ledger_from_feeds();
    let (tx, rx) = queue();
    let (main, main_rx) = mpsc::channel();
    let (low, low_rx) = mpsc::channel();
    let source = |stream, frames| Box::new(Told { stream, frames }) as Box<dyn VideoSource>;
    start_media_feeds(
        vec![
            source(StreamId::REAR_MAIN, main_rx),
            source(StreamId::REAR_LOW, low_rx),
        ],
        None,
        &tx,
        None,
    );
    let kept = |s| FEEDS[slot(s)].kept_frames();
    let queued = || rx.try_iter().inspect(dequeued).collect::<Vec<Input>>();

    // Not decided yet: the frames reach the engine, with the switch too.
    TUNE.set("engine_batch_ms=100").unwrap();
    engine.handle(Input::RearSignal(S / 2, Some(1)));
    assert!(engine.rear_presence() == Rear::Unknown);
    feed(&main, StreamId::REAR_MAIN, S, 5);
    assert_eq!(queued().len(), 5);

    // No camera on the cable. Without the switch as ever.
    TUNE.set("engine_batch_ms=0").unwrap();
    engine.handle(Input::RearSignal(3 * S / 2, Some(1)));
    assert!(engine.rear_presence() == Rear::NotConnected);
    feed(&main, StreamId::REAR_MAIN, 3 * S / 2, 5);
    assert_eq!(queued().len(), 5);
    assert_eq!(kept(StreamId::REAR_MAIN), 0);

    // With it they stay, of either stream; the ledger has them as not recorded.
    TUNE.set("engine_batch_ms=100").unwrap();
    feed(&main, StreamId::REAR_MAIN, 2 * S, 5);
    feed(&low, StreamId::REAR_LOW, 2 * S, 5);
    assert!(queued().is_empty());
    assert_eq!(
        (kept(StreamId::REAR_MAIN), kept(StreamId::REAR_LOW)),
        (5, 5)
    );

    // The rear falls silent, a fault: only a frame that reaches the engine ends it, so the
    // next one does, and with it the feed keeps the rest again.
    engine.handle(Input::Tick(3 * S));
    engine.handle(Input::Tick(8 * S));
    assert!(engine.counters.faults >= 1, "{:?}", engine.counters);
    feed(&main, StreamId::REAR_MAIN, 9 * S, 1);
    let mut got = queued();
    assert_eq!(got.len(), 1);
    engine.handle(got.remove(0));
    let log = std::fs::read_to_string(dir.join("data/activity.jsonl")).unwrap();
    assert!(log.contains(r#""state":"recovered""#), "{log}");
    feed(&main, StreamId::REAR_MAIN, 9 * S + 40_000, 1);
    assert!(queued().is_empty());

    // A picture whatever the decoder says: the guard judges by the bytes the feed counted
    // (25 kB a second, main stream only). From the first read that finds it on they are sent,
    // before the decision.
    let mut t = 10 * S;
    engine.handle(Input::RearSignal(t, Some(1)));
    feed(&main, StreamId::REAR_MAIN, t, 25);
    assert!(queued().is_empty());
    t += S;
    engine.handle(Input::RearSignal(t, Some(1)));
    assert!(engine.rear_presence() == Rear::NotConnected);
    feed(&main, StreamId::REAR_MAIN, t, 25);
    let sent = queued();
    assert_eq!(sent.len(), 25);
    for i in sent {
        engine.handle(i);
    }
    t += S;
    engine.handle(Input::RearSignal(t, Some(1)));
    assert!(engine.rear_presence() == Rear::Connected);
    // From here on they are recorded: the queue's again, and its budget's.
    feed(&main, StreamId::REAR_MAIN, t, 3);
    assert_eq!(
        QUEUED_BYTES.load(std::sync::atomic::Ordering::Relaxed),
        3000
    );
    for i in queued() {
        engine.handle(i);
    }
    let l = engine.ledger_status(true);
    let row = &l["streams"]["rear_main"];
    assert_eq!(row["unaccounted"], 0, "{l}");
    assert_eq!(row["dropped"], 0, "{l}");
    assert_eq!(
        row["not_recorded_by"]["kept_in_feed"],
        kept(StreamId::REAR_MAIN),
        "{l}"
    );
    TUNE.set("engine_batch_ms=0").unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
