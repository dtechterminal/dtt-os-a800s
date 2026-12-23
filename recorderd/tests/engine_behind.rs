//! CAMERA-ISSUES R13: an engine that falls behind (its queue full, access units dropped) must
//! not take that for streams that stopped. On the camera, a 15 s stall at a clip change left
//! the queue holding stale ticks; processing them reported every stream lost and restarted
//! both cameras. The feed threads record what each stream delivered, queued or dropped, and
//! the liveness check counts that. Own test binary: the record is process-wide.

mod common;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::tempdir;
use recorderd::hal::{AccessUnit, StreamId, StreamInfo, VideoSource};
use recorderd::runner::{SimOptions, arrived_us, queue, run_merged, start_media_feeds};

/// Rear access units up to 50 s that reach the feed (and are dropped there: nobody reads
/// its queue), like a camera whose engine thread is stuck.
struct Delivered {
    n: u64,
    done: Arc<AtomicBool>,
}

impl VideoSource for Delivered {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: StreamId::REAR_MAIN,
            fps: 30.0,
            width: 640,
            height: 360,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.n > 1500 {
            self.done.store(true, Ordering::SeqCst);
            return Ok(None);
        }
        self.n += 1;
        Ok(Some(AccessUnit {
            stream: StreamId::REAR_MAIN,
            pts_us: self.n * 33_333,
            key: false,
            data: vec![0; 64].into(),
        }))
    }
}

#[test]
fn frames_waiting_behind_a_stuck_engine_are_not_a_lost_stream() {
    let done = Arc::new(AtomicBool::new(false));
    let (ftx, _frx) = queue();
    start_media_feeds(
        vec![Box::new(Delivered {
            n: 0,
            done: done.clone(),
        })],
        None,
        &ftx,
        None,
    );
    let t0 = Instant::now();
    while !done.load(Ordering::SeqCst) {
        assert!(t0.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(arrived_us(StreamId::REAR_MAIN), 1501 * 33_333);
    assert_eq!(arrived_us(StreamId::FRONT_MAIN), 0);

    // The engine sees no rear frames from 20 s to 32 s, as when they wait in a full queue.
    let dir = tempdir("engine-behind");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(40);
    spec.rear_gaps = vec![(20_000_000, 32_000_000)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    engine.shutdown();

    // Not a fault, no restart.
    assert_eq!(engine.counters.faults, 0);
    assert_eq!(engine.counters.restarts, 0);
    assert!(env.encoder.restarts.lock().unwrap().is_empty());
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(!log.contains(r#""state":"lost""#), "{log}");
}
