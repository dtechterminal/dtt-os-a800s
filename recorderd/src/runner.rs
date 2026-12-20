//! Drivers that feed the engine.
//!
//! - [`run_merged`]: the simulation. Sources are read in timestamp order in one thread, so a
//!   run is deterministic and can go faster than real time; socket commands are served between
//!   inputs. With `speed` set it paces itself against the wall clock.
//! - [`run_threads`]: the camera. One thread per source pushes into a bounded queue (the
//!   encoder's ring buffer is the real back-pressure; a full queue drops the access unit and
//!   counts it), a ticker adds one tick per second, and the engine thread consumes. Socket
//!   commands use the same queue. The camera starts the video and audio feeds with
//!   [`start_media_feeds`] right after the bring-up, before the engine opens, so the encoders
//!   are drained from their first frame: the queue holds up to [`QUEUE_BYTES`] of media
//!   meanwhile (CAMERA-ISSUES R12: without it the VENC dropped the first 11–19 s).

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use dtt_core::media::Camera;

use crate::engine::{Engine, Input};
use crate::hal::sim::SimClock;
use crate::hal::{
    AudioSource, Clock, GpsPort, MotionSensor, Pmu, StreamId, StreamKind, VideoSource,
};

/// The sources of one run.
#[derive(Default)]
pub struct Sources {
    /// Video streams.
    pub video: Vec<Box<dyn VideoSource>>,
    /// Microphone.
    pub audio: Option<Box<dyn AudioSource>>,
    /// GPS.
    pub gps: Option<Box<dyn GpsPort>>,
    /// G-sensor.
    pub motion: Option<Box<dyn MotionSensor>>,
    /// PMU.
    pub pmu: Option<Box<dyn Pmu>>,
}

/// A test hook run when simulated time reaches `at_us`.
pub type Hook = (u64, Box<dyn FnOnce(&mut Engine)>);

/// Simulation options.
#[derive(Default)]
pub struct SimOptions {
    /// Real-time factor (`Some(1.0)` = real time); `None` = as fast as possible.
    pub speed: Option<f64>,
    /// Hooks, any order.
    pub hooks: Vec<Hook>,
    /// Stop at this time.
    pub end_us: Option<u64>,
}

fn time_of(i: &Input) -> u64 {
    match i {
        Input::Video(a) => a.pts_us,
        Input::Audio(f) => f.pts_us,
        Input::Motion(m) => m.mono_us,
        Input::Gps(t, _) | Input::Pmu(t, _) | Input::Tick(t) | Input::Heat(t, _) => *t,
        Input::RearSignal(t, _) => *t,
        Input::Command(..) => 0,
    }
}

/// Runs the simulation to the end of its sources.
pub fn run_merged(
    engine: &mut Engine,
    clock: &SimClock,
    mut src: Sources,
    commands: &Receiver<Input>,
    mut opts: SimOptions,
) -> io::Result<()> {
    let nv = src.video.len();
    // Slots: video 0..nv, then audio, gps, motion, pmu.
    let mut slots: Vec<Option<Input>> = (0..nv + 4).map(|_| None).collect();
    let mut done = vec![false; nv + 4];
    opts.hooks.sort_by_key(|h| h.0);
    let mut hooks: std::collections::VecDeque<Hook> = opts.hooks.into_iter().collect();
    let mut next_tick = 1_000_000u64;
    let wall0 = Instant::now();
    loop {
        for k in 0..slots.len() {
            if slots[k].is_some() || done[k] {
                continue;
            }
            let item = if k < nv {
                src.video[k].next_au()?.map(Input::Video)
            } else {
                match k - nv {
                    0 => match &mut src.audio {
                        Some(a) => a.next_frame()?.map(Input::Audio),
                        None => None,
                    },
                    1 => match &mut src.gps {
                        Some(g) => g.next_line()?.map(|(t, l)| Input::Gps(t, l)),
                        None => None,
                    },
                    2 => match &mut src.motion {
                        Some(m) => m.next_sample()?.map(Input::Motion),
                        None => None,
                    },
                    _ => match &mut src.pmu {
                        Some(p) => p.next_event()?.map(|(t, e)| Input::Pmu(t, e)),
                        None => None,
                    },
                }
            };
            match item {
                Some(i) => slots[k] = Some(i),
                None => done[k] = true,
            }
        }
        let next = slots
            .iter()
            .enumerate()
            .filter_map(|(k, s)| s.as_ref().map(|i| (time_of(i), k)))
            .min();
        let Some((t, k)) = next else { break };
        if opts.end_us.is_some_and(|e| t >= e) {
            break;
        }
        let input = if next_tick <= t {
            let tt = next_tick;
            next_tick += 1_000_000;
            Input::Tick(tt)
        } else {
            slots[k].take().expect("slot")
        };
        let t = time_of(&input);
        while hooks.front().is_some_and(|h| h.0 <= t) {
            let (at, f) = hooks.pop_front().expect("hook");
            clock.advance_to(at);
            f(engine);
        }
        if let Some(speed) = opts.speed {
            let target = wall0 + Duration::from_secs_f64(t as f64 / 1e6 / speed);
            loop {
                let now = Instant::now();
                if now >= target {
                    break;
                }
                match commands.recv_timeout(target - now) {
                    Ok(c) => engine.handle(c),
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => {
                        std::thread::sleep(target - now);
                        break;
                    }
                }
            }
        }
        while let Ok(c) = commands.try_recv() {
            engine.handle(c);
        }
        clock.advance_to(t);
        engine.handle(input);
    }
    for (at, f) in hooks {
        clock.advance_to(at);
        f(engine);
    }
    Ok(())
}

/// Access units dropped because the engine queue was full.
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Queue depth of the engine (inputs): about 30 s of four video streams plus audio, so the
/// byte limit is what bounds it.
pub const QUEUE: usize = 4096;

/// Media bytes the queue holds before access units are dropped: about 5 s of every stream at
/// 4K30 (front main 14.7 Mb/s, low, rear, audio), covering the engine's start-up.
pub const QUEUE_BYTES: u64 = 16 << 20;

/// Media bytes in the queue now.
pub static QUEUED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Newest PTS (µs) each video stream delivered to its feed, whether queued or dropped: front
/// main, front low, rear main, rear low. The engine's liveness check reads it so an engine that
/// fell behind (a full queue) is not mistaken for a stream that stopped (CAMERA-ISSUES R13:
/// the backlog's stale ticks reported every stream lost and restarted the cameras).
static ARRIVED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn arrived_slot(s: StreamId) -> usize {
    match (s.camera, s.kind) {
        (Camera::Front, StreamKind::Main) => 0,
        (Camera::Front, StreamKind::Low) => 1,
        (Camera::Rear, StreamKind::Main) => 2,
        (Camera::Rear, StreamKind::Low) => 3,
    }
}

/// Newest PTS (µs) `s` delivered to its feed thread (0 if none yet, and always in the
/// simulation, which has no feed threads).
pub fn arrived_us(s: StreamId) -> u64 {
    ARRIVED[arrived_slot(s)].load(Ordering::Relaxed)
}

/// Payload bytes of a media input (0 for the rest).
fn media_bytes(i: &Input) -> u64 {
    match i {
        Input::Video(a) => a.data.len() as u64,
        Input::Audio(f) => f.data.len() as u64,
        _ => 0,
    }
}

fn feed<T: Send + 'static>(
    tx: SyncSender<Input>,
    mut next: impl FnMut() -> io::Result<Option<T>> + Send + 'static,
    wrap: impl Fn(T) -> Input + Send + 'static,
    droppable: bool,
) {
    std::thread::spawn(move || {
        while let Ok(Some(item)) = next() {
            let input = wrap(item);
            if droppable {
                if let Input::Video(a) = &input {
                    ARRIVED[arrived_slot(a.stream)].fetch_max(a.pts_us, Ordering::Relaxed);
                }
                let n = media_bytes(&input);
                // Counted before the send so the engine's subtraction never runs ahead.
                if QUEUED_BYTES.fetch_add(n, Ordering::Relaxed) + n > QUEUE_BYTES {
                    QUEUED_BYTES.fetch_sub(n, Ordering::Relaxed);
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                match tx.try_send(input) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        QUEUED_BYTES.fetch_sub(n, Ordering::Relaxed);
                        DROPPED.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(TrySendError::Disconnected(_)) => return,
                }
            } else if tx.send(input).is_err() {
                return;
            }
        }
    });
}

/// Starts the video and audio feeds into the engine queue. The camera calls this right after
/// the bring-up and the microphone start, before the engine opens; [`run_threads`] then gets
/// sources without them.
pub fn start_media_feeds(
    video: Vec<Box<dyn VideoSource>>,
    audio: Option<Box<dyn AudioSource>>,
    tx: &SyncSender<Input>,
) {
    for mut v in video {
        feed(tx.clone(), move || v.next_au(), Input::Video, true);
    }
    if let Some(mut a) = audio {
        feed(tx.clone(), move || a.next_frame(), Input::Audio, true);
    }
}

/// Runs the engine on the camera until the queue closes or `stop` is set (checked at least
/// every 200 ms). `tx`/`rx` is the engine queue (made with [`queue`]); the socket server sends
/// commands into `tx` too. The caller shuts the engine down afterwards.
pub fn run_threads(
    engine: &mut Engine,
    clock: Arc<dyn Clock>,
    src: Sources,
    tx: SyncSender<Input>,
    rx: Receiver<Input>,
    stop: &AtomicBool,
) {
    start_media_feeds(src.video, src.audio, &tx);
    if let Some(mut g) = src.gps {
        feed(
            tx.clone(),
            move || g.next_line(),
            |(t, l)| Input::Gps(t, l),
            false,
        );
    }
    if let Some(mut m) = src.motion {
        feed(tx.clone(), move || m.next_sample(), Input::Motion, false);
    }
    if let Some(mut p) = src.pmu {
        feed(
            tx.clone(),
            move || p.next_event(),
            |(t, e)| Input::Pmu(t, e),
            false,
        );
    }
    let ticker = tx.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if ticker.send(Input::Tick(clock.mono_us())).is_err() {
                return;
            }
        }
    });
    drop(tx);
    crate::sys::set_io_priority(crate::sys::IoPriority::Recording);
    while !stop.load(Ordering::SeqCst) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(input) => {
                QUEUED_BYTES.fetch_sub(media_bytes(&input), Ordering::Relaxed);
                engine.handle(input);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// The engine queue.
pub fn queue() -> (SyncSender<Input>, Receiver<Input>) {
    mpsc::sync_channel(QUEUE)
}
