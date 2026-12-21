//! Clip thumbnails, encoded off the card writer.
//!
//! A clip's thumbnail is one hardware JPEG taken when its main file opens. Until S08 the
//! card writer made it: the encode was a task in the writer's queue, under the lock the JPEG
//! encoder shares with the phone's still requests, and the encoder itself waits up to 1.5 s
//! for a picture. Every fragment queued behind that task waited with it, at every clip
//! change, which is when the queue is longest.
//!
//! Now the `thumb` thread (nice 10) encodes and hands the bytes to the engine
//! ([`Thumbs::take`]), and the engine queues an ordinary write for the card writer under
//! the name the clip set has by then. The helper does not write the file itself: a protect
//! may have moved the set to `Event` meanwhile, or a delete removed it, and a write by the
//! path the helper was given would race the writer's ordered renames and deletes. It could
//! leave a thumbnail under the old name, or bring back one of a set that is gone. Through
//! the engine the write takes its place in the queue like any other.
//!
//! The engine takes the results with every input, and once more before it waits for the
//! card writer at a barrier ([`crate::engine::Engine::writer_barrier`]), never after the
//! wait: a barrier's caller goes on to read, move or delete files on the card itself, and
//! a thumbnail's write queued behind the barrier would run beside that.
//!
//! With the card work in line (simulations) there is no thread: the encode runs where it
//! is asked for, as it did, and its result is taken the same way.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use dtt_core::media::Camera;
use serde_json::{Value, json};

use crate::hal::{JpegEncoder, JpegSize};

/// One encoded thumbnail, for the engine to queue for the card.
#[derive(Debug)]
pub struct Thumb {
    /// Index of the clip set it belongs to.
    pub set: u32,
    /// Camera.
    pub camera: Camera,
    /// The JPEG.
    pub jpeg: Vec<u8>,
}

#[derive(Debug, Default)]
struct Stats {
    asked: AtomicU64,
    encoded: AtomicU64,
    failed: AtomicU64,
    /// Encoded for a stop that has passed, or for a clip set that is gone.
    dropped: AtomicU64,
    /// Asked and not yet finished (thread mode).
    pending: AtomicU64,
    /// The longest encode with its wait for the encoder's lock, microseconds.
    slowest_us: AtomicU64,
}

enum Mode {
    /// Encode where asked (card work in line).
    Inline,
    /// The `thumb` thread.
    Thread(mpsc::Sender<(u64, u32, Camera)>),
    /// The thread could not be started: no thumbnails, rather than an encode on the engine.
    Off,
}

/// The thumbnail helper: asks go in, encoded JPEGs come out.
pub struct Thumbs {
    jpeg: Arc<Mutex<Box<dyn JpegEncoder>>>,
    mode: Mode,
    done_tx: mpsc::Sender<(u64, Thumb)>,
    done: mpsc::Receiver<(u64, Thumb)>,
    /// Raised by [`Thumbs::forget`]: results of earlier asks are dropped.
    epoch: u64,
    stats: Arc<Stats>,
}

fn encode(
    jpeg: &Mutex<Box<dyn JpegEncoder>>,
    stats: &Stats,
    done: &mpsc::Sender<(u64, Thumb)>,
    (epoch, set, camera): (u64, u32, Camera),
) {
    let t = Instant::now();
    let r = jpeg.lock().expect("jpeg").encode(camera, JpegSize::Thumb);
    stats
        .slowest_us
        .fetch_max(t.elapsed().as_micros() as u64, Ordering::Relaxed);
    match r {
        Ok(jpeg) => {
            stats.encoded.fetch_add(1, Ordering::Relaxed);
            let _ = done.send((epoch, Thumb { set, camera, jpeg }));
        }
        // No picture (a rear camera without a signal, the encoder's deadline): the clip has
        // no thumbnail, as before.
        Err(_) => {
            stats.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Thumbs {
    /// The helper for an engine whose card work runs on the writer thread (`threaded`), or
    /// in line.
    pub fn start(jpeg: Arc<Mutex<Box<dyn JpegEncoder>>>, threaded: bool) -> Self {
        let (done_tx, done) = mpsc::channel();
        let stats: Arc<Stats> = Arc::default();
        let mode = if threaded {
            let (tx, rx) = mpsc::channel::<(u64, u32, Camera)>();
            let (jpeg, stats, done_tx) = (jpeg.clone(), stats.clone(), done_tx.clone());
            let spawned = std::thread::Builder::new()
                .name("thumb".into())
                .spawn(move || {
                    crate::sys::set_thread_nice(10);
                    while let Ok(ask) = rx.recv() {
                        encode(&jpeg, &stats, &done_tx, ask);
                        // After the result is sent: nothing pending means every result
                        // can be taken.
                        stats.pending.fetch_sub(1, Ordering::Relaxed);
                    }
                });
            match spawned {
                Ok(_) => Mode::Thread(tx),
                Err(e) => {
                    eprintln!("recorderd: thumbnail thread: {e}; clips get no thumbnails");
                    Mode::Off
                }
            }
        } else {
            Mode::Inline
        };
        Self {
            jpeg,
            mode,
            done_tx,
            done,
            epoch: 0,
            stats,
        }
    }

    /// Asks for the thumbnail of `camera`'s clip in set `set`: the camera's picture now.
    /// Never waits for the encoder on the helper thread's behalf.
    pub fn ask(&mut self, set: u32, camera: Camera) {
        self.stats.asked.fetch_add(1, Ordering::Relaxed);
        let ask = (self.epoch, set, camera);
        match &self.mode {
            Mode::Inline => encode(&self.jpeg, &self.stats, &self.done_tx, ask),
            Mode::Thread(tx) => {
                self.stats.pending.fetch_add(1, Ordering::Relaxed);
                if tx.send(ask).is_err() {
                    self.stats.pending.fetch_sub(1, Ordering::Relaxed);
                    self.stats.failed.fetch_add(1, Ordering::Relaxed);
                }
            }
            Mode::Off => {
                self.stats.failed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The next encoded thumbnail, if one has come. Those asked for before the last
    /// [`Thumbs::forget`] are dropped here.
    pub fn take(&mut self) -> Option<Thumb> {
        while let Ok((epoch, thumb)) = self.done.try_recv() {
            if epoch == self.epoch {
                return Some(thumb);
            }
            self.dropped();
        }
        None
    }

    /// A thumbnail that was taken has no clip to belong to any more.
    pub fn dropped(&self) {
        self.stats.dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Drops what was asked for so far when it is taken, whether it is still being encoded
    /// or waits encoded (a whole-camera stop: nothing new goes to the card after it).
    pub fn forget(&mut self) {
        self.epoch += 1;
    }

    /// Waits until the helper has finished everything asked of it, at most `limit`. True if
    /// it has: every result can then be taken.
    pub fn wait_idle(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while self.stats.pending.load(Ordering::Relaxed) > 0 {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// For status (`pipeline.thumbs`, with the detail): thumbnails `asked` for, `encoded`,
    /// `failed` (no picture), `dropped` (encoded for a clip that was gone by then, or for a
    /// stop that had passed), `pending` on the helper, and the longest encode with its wait
    /// for the encoder (`slowest_encode_ms`).
    pub fn status(&self) -> Value {
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let s = &self.stats;
        json!({
            "thread": matches!(self.mode, Mode::Thread(_)),
            "asked": n(&s.asked),
            "encoded": n(&s.encoded),
            "failed": n(&s.failed),
            "dropped": n(&s.dropped),
            "pending": n(&s.pending),
            "slowest_encode_ms": n(&s.slowest_us) as f64 / 1000.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// An encoder that takes `ms` and answers with the camera's name.
    struct Slow(u64);

    impl JpegEncoder for Slow {
        fn encode(&mut self, camera: Camera, size: JpegSize) -> io::Result<Vec<u8>> {
            assert_eq!(size, JpegSize::Thumb);
            std::thread::sleep(Duration::from_millis(self.0));
            if camera == Camera::Rear {
                return Err(io::Error::new(io::ErrorKind::NotConnected, "no signal"));
            }
            Ok(camera.api_name().as_bytes().to_vec())
        }
    }

    fn jpeg(ms: u64) -> Arc<Mutex<Box<dyn JpegEncoder>>> {
        Arc::new(Mutex::new(Box::new(Slow(ms))))
    }

    #[test]
    fn the_helper_thread_encodes_and_the_asker_never_waits() {
        let mut t = Thumbs::start(jpeg(300), true);
        let asked = Instant::now();
        t.ask(7, Camera::Front);
        t.ask(7, Camera::Rear);
        assert!(asked.elapsed() < Duration::from_millis(250));
        assert!(t.take().is_none(), "still encoding");
        assert!(t.wait_idle(Duration::from_secs(5)));
        let got = t.take().expect("the front's");
        assert_eq!((got.set, got.camera), (7, Camera::Front));
        assert_eq!(got.jpeg, b"front");
        // The rear had no picture: no thumbnail, counted.
        assert!(t.take().is_none());
        let st = t.status();
        assert_eq!(st["thread"], true);
        assert_eq!((&st["asked"], &st["encoded"]), (&2.into(), &1.into()));
        assert_eq!((&st["failed"], &st["pending"]), (&1.into(), &0.into()));
        assert!(st["slowest_encode_ms"].as_f64().unwrap() >= 300.0, "{st}");
    }

    #[test]
    fn a_still_request_holding_the_encoder_holds_only_the_helper() {
        let j = jpeg(0);
        let mut t = Thumbs::start(j.clone(), true);
        let held = j.lock().unwrap();
        t.ask(1, Camera::Front);
        assert!(!t.wait_idle(Duration::from_millis(60)), "it waits its turn");
        assert!(t.take().is_none());
        drop(held);
        assert!(t.wait_idle(Duration::from_secs(5)));
        assert!(t.take().is_some());
    }

    #[test]
    fn what_was_asked_before_a_stop_is_dropped() {
        let mut t = Thumbs::start(jpeg(0), true);
        t.ask(1, Camera::Front);
        t.forget();
        t.ask(2, Camera::Front);
        assert!(t.wait_idle(Duration::from_secs(5)));
        assert_eq!(t.take().map(|x| x.set), Some(2));
        assert!(t.take().is_none());
        assert_eq!(t.status()["dropped"], 1);
    }

    #[test]
    fn in_line_the_result_is_there_at_once() {
        let mut t = Thumbs::start(jpeg(0), false);
        t.ask(3, Camera::Front);
        assert!(t.wait_idle(Duration::ZERO));
        assert_eq!(
            t.take().map(|x| (x.set, x.jpeg)),
            Some((3, b"front".to_vec()))
        );
        assert_eq!(t.status()["thread"], false);
    }
}
