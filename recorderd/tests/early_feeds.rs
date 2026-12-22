//! The camera starts the media feeds right after the bring-up, before the engine opens
//! (CAMERA-ISSUES R12): everything the encoders produce meanwhile waits in the queue, up to
//! `QUEUE_BYTES`, and only what goes past that is dropped and counted.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use recorderd::engine::Input;
use recorderd::hal::{AccessUnit, StreamId, StreamInfo, VideoSource};
use recorderd::runner::{DROPPED, QUEUE_BYTES, QUEUED_BYTES, queue, start_media_feeds};

const AU: usize = 1 << 20;

struct Burst {
    left: u32,
    done: Arc<AtomicBool>,
}

impl VideoSource for Burst {
    fn info(&self) -> StreamInfo {
        StreamInfo {
            stream: StreamId::FRONT_MAIN,
            fps: 30.0,
            width: 3840,
            height: 2160,
        }
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        if self.left == 0 {
            self.done.store(true, Ordering::SeqCst);
            return Ok(None);
        }
        self.left -= 1;
        Ok(Some(AccessUnit {
            stream: StreamId::FRONT_MAIN,
            pts_us: u64::from(100 - self.left) * 33_333,
            key: false,
            data: vec![0; AU].into(),
        }))
    }
}

#[test]
fn media_waits_in_the_queue_until_the_engine_runs() {
    let (tx, rx) = queue();
    let done = Arc::new(AtomicBool::new(false));
    start_media_feeds(
        vec![Box::new(Burst {
            left: 100,
            done: done.clone(),
        })],
        None,
        &tx,
        None,
    );
    let t0 = Instant::now();
    while !done.load(Ordering::SeqCst) {
        assert!(t0.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    let kept = (QUEUE_BYTES / AU as u64) as usize;
    let mut got = 0;
    while let Ok(Input::Video(au)) = rx.try_recv() {
        assert_eq!(au.data.len(), AU);
        got += 1;
    }
    assert_eq!(got, kept);
    assert_eq!(DROPPED.load(Ordering::Relaxed), (100 - kept) as u64);
    assert_eq!(QUEUED_BYTES.load(Ordering::Relaxed), (kept * AU) as u64);
}
