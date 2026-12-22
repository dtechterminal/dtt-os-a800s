//! Drivers that feed the engine.
//!
//! - [`run_merged`]: the simulation. Sources are read in timestamp order in one thread, so a
//!   run is deterministic and can go faster than real time; socket commands are served between
//!   inputs. With `speed` set it paces itself against the wall clock. It publishes live view
//!   as the feed threads do, right before the engine gets the access unit.
//! - [`run_threads`]: the camera. One thread per source pushes into a bounded queue (the
//!   encoder's ring buffer is the real back-pressure; a full queue drops the access unit and
//!   counts it, GOP-aligned: [`crate::pipeline`]), a ticker adds one tick per second, and the engine thread consumes. Socket
//!   commands use the same queue. The camera starts the video and audio feeds with
//!   [`start_media_feeds`] right after the bring-up, before the engine opens, so the encoders
//!   are drained from their first frame: the queue holds up to [`QUEUE_BYTES`] of media
//!   meanwhile (CAMERA-ISSUES R12: without it the VENC dropped the first 11–19 s).
//!
//! Every thread started here has a name (at most 15 characters, the kernel's limit), so
//! `/proc/<pid>/task/*/comm` and the per-thread CPU table ([`crate::sampler`]) tell them
//! apart: `venc-front-main`, `venc-front-low`, `venc-rear-main`, `venc-rear-low`, `audio-in`,
//! `gps-in`, `motion-in`, `pmu-in` and `tick`. The media feeds count what they take and what
//! becomes of it ([`crate::ledger::FEEDS`]).
//!
//! Live view is published here, not by the engine: the feed of each camera's live stream
//! converts the access unit and hands it to the hub before it offers it to the queue
//! ([`crate::live::LiveFeed`]). A viewer gets it at the feed's wake-up, whatever the engine is
//! doing, and also when the queue then drops it.
//!
//! A feed thread ends only when its source ends (the simulation; a stop) or the queue is
//! gone. An error of its source does not end it: the error is counted, the engine is told
//! (it reports it in its pipeline line; a feed thread prints nothing), and the source is
//! called again after [`RETRY_MS`]. Before, the first failed `MI_VENC_GetStream` ended the
//! thread without a word and the stream delivered nothing more until the reboot, with the
//! engine restarting its channel every 5 s for nothing.
//!
//! With `engine_batch_ms` ([`crate::tune`]; README "Engine in batches") the engine of
//! [`run_threads`] does not wake for each input: it takes what the queue holds, then sleeps
//! that long. Who cannot wait sends with [`send_now`], which rings [`crate::bell`]. With
//! `mic_idle` the audio feed leaves the microphone unread while sound recording is off.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use dtt_core::media::Camera;
use serde_json::json;

use crate::bell::{self, Bell};
use crate::engine::{Engine, Input, Shared};
use crate::hal::sim::SimClock;
use crate::hal::{
    AudioSource, Clock, GpsPort, MotionSensor, Pmu, StreamId, StreamKind, VideoSource,
};
use crate::ledger::{FEEDS, FeedProbe, FeedState, SENSOR_FEEDS};
use crate::live::{LiveFeed, LiveHub};
use crate::pipeline::{
    AUDIO_SLOT, FEED_ERROR_CHARS, GPS_SLOT, GopGate, MOTION_SLOT, PMU_SLOT, QUEUE_DROPS, SLOTS,
    Verdict, slot,
};
use crate::tune::TUNE;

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
        Input::Command(..) | Input::FeedError { .. } => 0,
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
    // Live view, published as on the camera: by whoever feeds the stream, before the engine.
    let infos: Vec<_> = src.video.iter().map(|v| v.info()).collect();
    let streams: Vec<StreamId> = infos.iter().map(|i| i.stream).collect();
    let mut live: Vec<LiveFeed> = infos
        .iter()
        .filter_map(|i| LiveFeed::for_stream(&engine.live, i, &streams))
        .collect();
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
        if let Input::Video(au) = &input
            && let Some(l) = live.iter_mut().find(|l| l.stream() == au.stream)
        {
            l.publish(au);
        }
        engine.handle(input);
    }
    for (at, f) in hooks {
        clock.advance_to(at);
        f(engine);
    }
    Ok(())
}

/// Access units dropped because the engine queue was full (all streams; per stream and GOP:
/// [`crate::pipeline::QUEUE_DROPS`]).
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Queue depth of the engine (inputs): about 30 s of four video streams plus audio, so the
/// byte limit is what bounds it.
pub const QUEUE: usize = 4096;

/// Media bytes the queue holds before access units are dropped: about 5 s of every stream at
/// 4K30 (front main 14.7 Mb/s, low, rear, audio), covering the engine's start-up. Main streams
/// and audio may fill all of it, low-resolution streams half ([`crate::pipeline`]).
pub const QUEUE_BYTES: u64 = 16 << 20;

/// Media bytes in the queue now.
pub static QUEUED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Media inputs in the queue now.
pub static QUEUED_INPUTS: AtomicU64 = AtomicU64::new(0);
/// Most media bytes the queue held at once.
pub static MAX_QUEUED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Most media bytes the queue held since the last pipeline report (the engine swaps it).
pub static PERIOD_MAX_QUEUED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Newest PTS (µs) each video stream delivered to its feed, whether queued or dropped: front
/// main, front low, rear main, rear low. The engine's liveness check reads it so an engine that
/// fell behind (a full queue) is not mistaken for a stream that stopped (CAMERA-ISSUES R13:
/// the backlog's stale ticks reported every stream lost and restarted the cameras).
static ARRIVED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Newest PTS (µs) `s` delivered to its feed thread (0 if none yet, and always in the
/// simulation, which has no feed threads).
pub fn arrived_us(s: StreamId) -> u64 {
    ARRIVED[crate::pipeline::slot(s)].load(Ordering::Relaxed)
}

/// Whether rear frames are recorded now ([`crate::presence::Presence::records`], set by the
/// engine). A rear that is not recorded (no camera on the cable, or the first decision pending)
/// still reaches the engine (its picture guard counts the bytes, live view shows it), but
/// outside the queue's budget and the GOP gate: it never makes another stream drop, and what
/// the channel cannot take is not counted as a drop. With `engine_batch_ms` the frames of a cable
/// without a camera stay in the feed ([`rear_stays`]).
static REAR_RECORDED: AtomicBool = AtomicBool::new(true);

/// Sets whether rear frames are recorded (the engine, at every presence sample).
pub fn set_rear_recorded(on: bool) {
    REAR_RECORDED.store(on, Ordering::Relaxed);
}

/// Whether the engine waits for a rear frame though none is recorded: a rear stream has a
/// fault, and only a frame that reaches the engine ends it (set by the engine).
static REAR_AWAITED: AtomicBool = AtomicBool::new(false);

/// Sets whether the engine waits for rear frames that it will not record.
pub fn set_rear_awaited(on: bool) {
    REAR_AWAITED.store(on, Ordering::Relaxed);
}

/// Time (µs) of the newest read of the rear decoder that went to the engine (0: none).
static REAR_READ_US: AtomicU64 = AtomicU64::new(0);

/// Time (µs) of the newest read the engine has judged, while it finds no camera on the cable;
/// 0 while it finds one, or may be about to ([`crate::presence::Presence::absent`]).
static REAR_ABSENT_US: AtomicU64 = AtomicU64::new(0);

/// Sets up to which read there is no rear camera (the engine, at every presence sample).
pub fn set_rear_absent(read_us: Option<u64>) {
    REAR_ABSENT_US.store(read_us.unwrap_or(0), Ordering::Release);
}

/// Sends one read of the rear decoder, at once ([`send_now`]). From before it is in the queue
/// until the engine has judged it the feeds keep no rear frame ([`rear_stays`]).
pub fn send_rear_read(tx: &SyncSender<Input>, at_us: u64, status: Option<u32>) -> bool {
    REAR_READ_US.store(at_us, Ordering::Release);
    send_now(tx, Input::RearSignal(at_us, status))
}

/// `engine_batch_ms`: whether a rear frame that is not recorded stays in its feed, which counts
/// it ([`crate::ledger::FeedCounters::kept`]) and, for the picture guard, its bytes.
///
/// Only if the engine would do no more than that when it came to the frame: it has judged
/// every read there is, and there is no camera. An engine that is behind (its start, a slow
/// card) knows less than the queue holds: a read that waits there may be the one from which
/// the frame is recorded, so the frame goes behind it, as without the switch.
fn rear_stays() -> bool {
    if batch_ms() == 0 || REAR_AWAITED.load(Ordering::Relaxed) {
        return false;
    }
    let read = REAR_READ_US.load(Ordering::Acquire);
    let absent = REAR_ABSENT_US.load(Ordering::Acquire);
    absent != 0 && absent >= read
}

/// Bytes of the rear main stream the feed kept, since [`take_rear_kept_bytes`].
static REAR_KEPT_BYTES: AtomicU64 = AtomicU64::new(0);

/// The bytes of the rear main stream that the feed kept since the last call: the engine adds
/// them to those it received before it judges a presence sample.
pub fn take_rear_kept_bytes() -> u64 {
    REAR_KEPT_BYTES.swap(0, Ordering::Relaxed)
}

/// Media in the queue that wakes the engine before its batch is over. Its queue holds
/// [`QUEUE_BYTES`], and a batch of 100 ms is about 0.6 MiB.
pub const RING_BYTES: u64 = 4 << 20;

/// The bell could not be made or waited for: the engine wakes for each input again, for good.
static NO_BATCHES: AtomicBool = AtomicBool::new(false);

/// How long the engine may let inputs collect now, ms (0: it wakes for each).
fn batch_ms() -> u32 {
    if NO_BATCHES.load(Ordering::Relaxed) {
        0
    } else {
        TUNE.engine_batch_ms()
    }
}

/// Access units a video feed takes one by one before it leaves any in the ring: some ten
/// seconds, until the engine is open and the start is over.
const FEED_SETTLED: u64 = 300;

/// `feed_batch_ms`: how long a video feed that has taken `taken` access units since its start
/// or its last error may leave the next in the encoder's ring. Not at all while somebody
/// watches the stream live.
fn feed_batch(ms: u32, taken: u64, watched: bool) -> Duration {
    if watched || taken < FEED_SETTLED {
        return Duration::ZERO;
    }
    Duration::from_millis(ms.into())
}

/// Sends an input the engine must see now and not at the end of its batch: whatever somebody
/// waits for, and what changes whether frames are kept. False when the queue is gone. Blocks
/// while the queue is full, as `send`. Without a queue nobody is rung for: the bell belongs to
/// the process and may be another engine's by then.
pub fn send_now(tx: &SyncSender<Input>, input: Input) -> bool {
    // In this order: the engine clears the bell first and then empties the queue.
    let sent = tx.send(input).is_ok();
    if sent {
        bell::ring_engine();
    }
    sent
}

/// Per rear stream (main, low), in queue order: whether each queued access unit was outside
/// the budget, so [`dequeued`] undoes exactly what [`offer`] counted. One feed thread pushes
/// per stream; the consumer pops.
static REAR_UNBUDGETED: [Mutex<VecDeque<bool>>; 2] = [const { Mutex::new(VecDeque::new()) }; 2];

fn rear_fifo(i: &Input) -> Option<&'static Mutex<VecDeque<bool>>> {
    match i {
        Input::Video(a) if a.stream.camera == Camera::Rear => {
            Some(&REAR_UNBUDGETED[usize::from(a.stream.kind == StreamKind::Low)])
        }
        _ => None,
    }
}

/// Payload bytes of a media input (0 for the rest).
fn media_bytes(i: &Input) -> u64 {
    match i {
        Input::Video(a) => a.data.len() as u64,
        Input::Audio(f) => f.data.len() as u64,
        _ => 0,
    }
}

/// What the queue lets one media input take: `(bytes, inputs)`. Low-resolution streams get
/// half, so they are dropped first.
fn budget(i: &Input) -> (u64, u64) {
    match i {
        Input::Video(a) if a.stream.kind == StreamKind::Low => (QUEUE_BYTES / 2, QUEUE as u64 / 2),
        _ => (QUEUE_BYTES, QUEUE as u64 - 64),
    }
}

/// Accounts for one input the consumer took from the queue. Every consumer of a queue fed by
/// [`start_media_feeds`] calls it once per input.
pub fn dequeued(input: &Input) {
    if let Some(f) = rear_fifo(input)
        && f.lock().expect("rear fifo").pop_front() == Some(true)
    {
        return;
    }
    if matches!(input, Input::Video(_) | Input::Audio(_)) {
        QUEUED_BYTES.fetch_sub(media_bytes(input), Ordering::Relaxed);
        QUEUED_INPUTS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Offers one media input to the queue through its stream's gate. False when the queue is
/// gone. What does not go into the queue is counted for the ledger: dropped by the gate
/// ([`QUEUE_DROPS`]), or discarded as a frame of a rear camera that is not recorded.
fn offer(tx: &SyncSender<Input>, gate: &mut GopGate, input: Input) -> bool {
    let (key, slot) = match &input {
        Input::Video(a) => {
            ARRIVED[slot(a.stream)].fetch_max(a.pts_us, Ordering::Relaxed);
            (a.key, slot(a.stream))
        }
        // Audio frames stand alone: each is its own "GOP".
        _ => (true, AUDIO_SLOT),
    };
    let counters = &FEEDS[slot];
    let fifo = rear_fifo(&input);
    if let Some(f) = fifo
        && !REAR_RECORDED.load(Ordering::Relaxed)
    {
        if rear_stays() {
            // The engine would only count it, and wake for it.
            if slot == crate::pipeline::slot(StreamId::REAR_MAIN) {
                REAR_KEPT_BYTES.fetch_add(media_bytes(&input), Ordering::Relaxed);
            }
            counters.kept();
            return true;
        }
        // Not recorded: outside the budget and the gate, never a counted drop.
        f.lock().expect("rear fifo").push_back(true);
        return match tx.try_send(input) {
            Ok(()) => true,
            Err(e) => {
                f.lock().expect("rear fifo").pop_back();
                let full = matches!(e, TrySendError::Full(_));
                if full {
                    counters.unrecorded();
                }
                full
            }
        };
    }
    let n = media_bytes(&input);
    let (max_bytes, max_inputs) = budget(&input);
    // Counted before the send so the engine's subtraction never runs ahead.
    let bytes = QUEUED_BYTES.fetch_add(n, Ordering::Relaxed) + n;
    let inputs = QUEUED_INPUTS.fetch_add(1, Ordering::Relaxed) + 1;
    let room = bytes <= max_bytes && inputs <= max_inputs;
    let undo = || {
        QUEUED_BYTES.fetch_sub(n, Ordering::Relaxed);
        QUEUED_INPUTS.fetch_sub(1, Ordering::Relaxed);
    };
    let v = gate.admit(key, room);
    if v != Verdict::Keep {
        undo();
        DROPPED.fetch_add(1, Ordering::Relaxed);
        QUEUE_DROPS.count(slot, v);
        return true;
    }
    MAX_QUEUED_BYTES.fetch_max(bytes, Ordering::Relaxed);
    PERIOD_MAX_QUEUED_BYTES.fetch_max(bytes, Ordering::Relaxed);
    if let Some(f) = fifo {
        f.lock().expect("rear fifo").push_back(false);
    }
    let unpush = || {
        if let Some(f) = fifo {
            f.lock().expect("rear fifo").pop_back();
        }
    };
    match tx.try_send(input) {
        Ok(()) => {
            // Once, as the queue grows past the mark.
            if bytes > RING_BYTES && bytes - n <= RING_BYTES {
                bell::ring_engine();
            }
            true
        }
        Err(TrySendError::Full(_)) => {
            // The channel itself is full (commands count too): the rest of the GOP goes.
            unpush();
            undo();
            let v = gate.admit(key, false);
            DROPPED.fetch_add(1, Ordering::Relaxed);
            QUEUE_DROPS.count(slot, v);
            true
        }
        Err(TrySendError::Disconnected(_)) => {
            unpush();
            undo();
            false
        }
    }
}

/// The thread name of a video stream's feed (`venc-front-main`, …).
pub fn feed_name(s: StreamId) -> &'static str {
    [
        "venc-front-main",
        "venc-front-low",
        "venc-rear-main",
        "venc-rear-low",
    ][slot(s)]
}

/// The audio feed's thread name.
pub const AUDIO_FEED: &str = "audio-in";
/// The GPS feed's thread name.
pub const GPS_FEED: &str = "gps-in";
/// The G-sensor feed's thread name.
pub const MOTION_FEED: &str = "motion-in";
/// The PMU feed's thread name.
pub const PMU_FEED: &str = "pmu-in";
/// The name of the thread that sends the once-a-second tick and samples the threads' CPU.
pub const TICK_THREAD: &str = "tick";

/// The clock the encoders stamp with ([`set_capture_clock`]).
static CAPTURE_CLOCK: OnceLock<Arc<dyn Clock>> = OnceLock::new();

/// Gives the feeds the clock the encoders' presentation times are on (the one the backend
/// synced MI_SYS to), so they measure the capture latency: the clock's now minus the access
/// unit's time. Set once, before [`start_media_feeds`]; without it the latency is not
/// measured (the simulation, tests).
pub fn set_capture_clock(clock: Arc<dyn Clock>) {
    let _ = CAPTURE_CLOCK.set(clock);
}

/// Spawns a named thread; as `std::thread::spawn`, it panics if the system refuses one.
fn spawn_named(name: &'static str, body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(body)
        .expect("thread");
}

/// How long a feed waits after an error of its source before it calls the source again: an
/// error that stays makes at most 20 calls a second, so a feed thread never spins on one
/// (at a raised priority it would starve the engine and the card writer).
pub const RETRY_MS: u64 = 50;

/// How often a feed tells the engine about its source's errors (the first one at once): the
/// text for the pipeline line, and how a feed whose source only fails finds out that the
/// queue is gone. The counters hold every error.
const NOTICE_EVERY: Duration = Duration::from_secs(1);

/// What a feed does about its source's errors.
struct Retry {
    /// The feed slot ([`crate::pipeline::FEED_SLOTS`]).
    feed: usize,
    noticed: Option<Instant>,
}

impl Retry {
    fn new(feed: usize) -> Self {
        Self {
            feed,
            noticed: None,
        }
    }

    /// The source returned `e` (the caller has counted it): tells the engine, at most every
    /// [`NOTICE_EVERY`], then waits [`RETRY_MS`]. False when the queue is gone. The notice
    /// never waits for room: a full queue loses the text, not the count.
    fn failed(&mut self, tx: &SyncSender<Input>, e: &io::Error) -> bool {
        if self.noticed.is_none_or(|t| t.elapsed() >= NOTICE_EVERY) {
            self.noticed = Some(Instant::now());
            let notice = Input::FeedError {
                feed: self.feed,
                error: e.to_string().chars().take(FEED_ERROR_CHARS).collect(),
            };
            if let Err(TrySendError::Disconnected(_)) = tx.try_send(notice) {
                return false;
            }
        }
        std::thread::sleep(Duration::from_millis(RETRY_MS));
        true
    }
}

/// A feed of inputs that are never dropped (GPS, G-sensor, PMU): blocks on the queue. The
/// thread leaves when the source ends or the queue is gone; an error of the source is
/// counted under `slot` (a feed slot) and the source called again ([`Retry`]). `now`: which
/// inputs do not wait for the engine's batch ([`send_now`]).
fn feed<T: Send + 'static>(
    name: &'static str,
    slot: usize,
    tx: SyncSender<Input>,
    mut next: impl FnMut() -> io::Result<Option<T>> + Send + 'static,
    wrap: impl Fn(T) -> Input + Send + 'static,
    now: impl Fn(&T) -> bool + Send + 'static,
) {
    spawn_named(name, move || {
        let counters = &SENSOR_FEEDS[slot - SLOTS];
        counters.start();
        let mut retry = Retry::new(slot);
        loop {
            match next() {
                Ok(Some(item)) => {
                    let sent = if now(&item) {
                        send_now(&tx, wrap(item))
                    } else {
                        tx.send(wrap(item)).is_ok()
                    };
                    if !sent {
                        return;
                    }
                }
                Ok(None) => return,
                Err(e) => {
                    counters.error();
                    if !retry.failed(&tx, &e) {
                        return;
                    }
                }
            }
        }
    });
}

/// A feed of media: each input goes through [`offer`], and `next` counts what it took, and
/// the errors of its source, with the probe it is given. The thread leaves when the source
/// ends or the queue is gone; an error of the source is retried ([`Retry`]). The ledger
/// keeps how the feed stands.
fn media_feed(
    name: &'static str,
    tx: SyncSender<Input>,
    mut probe: FeedProbe,
    mut next: impl FnMut(&mut FeedProbe) -> io::Result<Option<Input>> + Send + 'static,
) {
    spawn_named(name, move || {
        let mut gate = GopGate::default();
        let mut retry = Retry::new(probe.slot());
        let state = loop {
            match next(&mut probe) {
                Ok(Some(input)) => {
                    if !offer(&tx, &mut gate, input) {
                        break FeedState::Closed;
                    }
                }
                Ok(None) => break FeedState::Ended,
                Err(e) => {
                    if !retry.failed(&tx, &e) {
                        break FeedState::Closed;
                    }
                }
            }
        };
        // The source and its live publisher go first (the publisher hands over what still
        // waited): a feed that says it ended has nothing more to give.
        drop(next);
        probe.ended(state);
    });
}

/// Whether sound is recorded, as the engine last said, and what an audio feed that waits for
/// it to be turned on sleeps on.
struct Sound {
    recorded: Mutex<bool>,
    changed: Condvar,
}

/// True until an engine says otherwise: a microphone nobody spoke about is read.
static SOUND: Sound = Sound {
    recorded: Mutex::new(true),
    changed: Condvar::new(),
};

/// The microphone stays read for the rest of the run ([`keep_mic_read`]).
static MIC_KEPT: AtomicBool = AtomicBool::new(false);
/// Pauses of the microphone ([`mic_pause`]), and whether one is under way.
static MIC_PAUSES: AtomicU64 = AtomicU64::new(0);
static MIC_PAUSED: AtomicBool = AtomicBool::new(false);

/// Sets whether sound is recorded (the engine: at its start and when the setting changes).
pub fn set_sound_recorded(on: bool) {
    *SOUND
        .recorded
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = on;
    SOUND.changed.notify_all();
}

/// Gives `mic_idle` up for the rest of the run: the microphone did not come back after a
/// pause. The caller says so in the log.
pub fn keep_mic_read() {
    MIC_KEPT.store(true, Ordering::Relaxed);
}

fn mic_idles() -> bool {
    TUNE.mic_idle() && !MIC_KEPT.load(Ordering::Relaxed)
}

/// `mic_idle`: returns when the microphone is to be read: at once while sound is recorded, or
/// without the switch. True if it was left unread meanwhile. At a stop it returns too, and the
/// source then ends the feed.
fn mic_pause(probe: &mut FeedProbe) -> bool {
    if !mic_idles() {
        return false;
    }
    let mut on = SOUND
        .recorded
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if *on {
        return false;
    }
    probe.paused();
    MIC_PAUSES.fetch_add(1, Ordering::Relaxed);
    MIC_PAUSED.store(true, Ordering::Relaxed);
    // Nobody notifies at a stop: looked at once a second.
    while !*on && mic_idles() && !crate::sys::STOP.load(Ordering::Relaxed) {
        on = SOUND
            .changed
            .wait_timeout(on, Duration::from_secs(1))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    MIC_PAUSED.store(false, Ordering::Relaxed);
    true
}

/// Starts the video and audio feeds into the engine queue. The camera calls this right after
/// the bring-up and the microphone start, before the engine opens; [`run_threads`] then gets
/// sources without them.
///
/// `live`: the hub the engine will be given ([`crate::engine::Config::live`]). The feed of
/// each camera's live stream publishes into it ([`crate::live::live_stream`], chosen among
/// the `video` of this call, so all video streams come in one call). `None`: no live view
/// from these feeds.
pub fn start_media_feeds(
    video: Vec<Box<dyn VideoSource>>,
    audio: Option<Box<dyn AudioSource>>,
    tx: &SyncSender<Input>,
    live: Option<&Arc<LiveHub>>,
) {
    let clock = || CAPTURE_CLOCK.get().cloned();
    let streams: Vec<StreamId> = video.iter().map(|v| v.info().stream).collect();
    for mut v in video {
        let info = v.info();
        let rear = info.stream.camera == Camera::Rear;
        let probe = FeedProbe::new(slot(info.stream), info.fps, clock());
        // How the source reads its ring is known now, and status says so from here on: not
        // only once the stream's first access unit has come, which a rear camera without a
        // channel never delivers.
        if let Some(ring) = v.ring() {
            probe.source(&ring);
        }
        let mut live = live.and_then(|hub| LiveFeed::for_stream(hub, &info, &streams));
        let mut taken = 0u64;
        media_feed(feed_name(info.stream), tx.clone(), probe, move |p| {
            let watched = live.as_ref().is_some_and(LiveFeed::watched);
            v.batch(feed_batch(TUNE.feed_batch_ms(), taken, watched));
            match v.next_au() {
                Ok(Some(au)) => {
                    taken += 1;
                    // A rear camera that is not recorded shows the decoder's no-signal
                    // picture: its times are not judged for gaps.
                    let judged = !rear || REAR_RECORDED.load(Ordering::Relaxed);
                    p.took(au.pts_us, au.data.len(), v.ring(), judged);
                    // Live view first: it does not wait for the queue, and gets the access
                    // unit also when the queue has no room for it. A rear that is not
                    // recorded is shown all the same.
                    if let Some(l) = &mut live {
                        l.publish(&au);
                    }
                    Ok(Some(Input::Video(au)))
                }
                Ok(None) => Ok(None),
                Err(e) => {
                    taken = 0;
                    p.error(v.ring());
                    // No next access unit may come soon to take along what waits.
                    if let Some(l) = &mut live {
                        l.flush();
                    }
                    Err(e)
                }
            }
        });
    }
    if let Some(mut a) = audio {
        let probe = FeedProbe::new(AUDIO_SLOT, 0.0, clock());
        // A change of `mic_idle` ends a pause at once. Under the lock, so that a feed about to
        // wait does not miss it.
        TUNE.on_change("mic", || {
            let _held = SOUND
                .recorded
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            SOUND.changed.notify_all();
        });
        TUNE.add_counters("mic", || {
            json!({
                "paused": MIC_PAUSED.load(Ordering::Relaxed),
                "pauses": MIC_PAUSES.load(Ordering::Relaxed),
                "kept_read": MIC_KEPT.load(Ordering::Relaxed),
            })
        });
        media_feed(AUDIO_FEED, tx.clone(), probe, move |p| {
            if mic_pause(p) {
                a.resumed();
            }
            match a.next_frame() {
                Ok(Some(f)) => {
                    p.took(f.pts_us, f.data.len(), None, true);
                    Ok(Some(Input::Audio(f)))
                }
                Ok(None) => Ok(None),
                Err(e) => {
                    p.error(None);
                    Err(e)
                }
            }
        });
    }
}

/// Starts the feeds that are not media: GPS, G-sensor and PMU. Nothing of theirs is dropped.
pub fn start_sensor_feeds(
    gps: Option<Box<dyn GpsPort>>,
    motion: Option<Box<dyn MotionSensor>>,
    pmu: Option<Box<dyn Pmu>>,
    tx: &SyncSender<Input>,
) {
    if let Some(mut g) = gps {
        feed(
            GPS_FEED,
            GPS_SLOT,
            tx.clone(),
            move || g.next_line(),
            |(t, l)| Input::Gps(t, l),
            // The sentence that sets the clock and the stamp's speed.
            |(_, l)| perf::nmea::kind(l) == Some("RMC"),
        );
    }
    if let Some(mut m) = motion {
        feed(
            MOTION_FEED,
            MOTION_SLOT,
            tx.clone(),
            move || m.next_sample(),
            Input::Motion,
            // An impact is reported 300 ms after it began, more than a batch, and once the
            // engine has seen it begin it takes every sample ([`Engine::takes_each_input`]).
            |_| false,
        );
    }
    if let Some(mut p) = pmu {
        feed(
            PMU_FEED,
            PMU_SLOT,
            tx.clone(),
            move || p.next_event(),
            |(t, e)| Input::Pmu(t, e),
            |_| true,
        );
    }
}

/// Starts the thread that sends one tick a second and samples the threads' CPU.
pub fn start_tick(tx: SyncSender<Input>, clock: Arc<dyn Clock>, shared: Arc<Shared>) {
    spawn_named(TICK_THREAD, move || {
        // Per-thread CPU every 10 s (status `pipeline.threads`); its cost is this thread's.
        let mut sampler = crate::sampler::Sampler::default();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if !send_now(&tx, Input::Tick(clock.mono_us())) {
                return;
            }
            if let Some(table) = sampler.second() {
                *shared.threads.lock().expect("threads") = Some(table);
            }
        }
    });
}

/// What the batches did, for `counters.engine` of [`crate::tune`].
static PASSES: AtomicU64 = AtomicU64::new(0);
static PASS_INPUTS: AtomicU64 = AtomicU64::new(0);
static PASS_MAX_INPUTS: AtomicU64 = AtomicU64::new(0);

/// Runs the engine on the camera until the queue closes or `stop` is set (checked at least
/// every 200 ms, and before every input). `tx`/`rx` is the engine queue (made with [`queue`]);
/// the socket server sends commands into `tx` too. The caller shuts the engine down
/// afterwards.
pub fn run_threads(
    engine: &mut Engine,
    clock: Arc<dyn Clock>,
    src: Sources,
    tx: SyncSender<Input>,
    rx: Receiver<Input>,
    stop: &AtomicBool,
) {
    start_media_feeds(src.video, src.audio, &tx, Some(&engine.live));
    // The media comes through feed threads: the ledger starts from their counters.
    engine.ledger_from_feeds();
    start_sensor_feeds(src.gps, src.motion, src.pmu, &tx);
    start_tick(tx, clock, engine.shared.clone());
    crate::sys::set_io_priority(crate::sys::IoPriority::Recording);
    TUNE.on_change("engine", bell::ring_engine);
    TUNE.add_counters("engine", || {
        json!({
            "passes": PASSES.load(Ordering::Relaxed),
            "inputs": PASS_INPUTS.load(Ordering::Relaxed),
            "max_inputs": PASS_MAX_INPUTS.load(Ordering::Relaxed),
            "rings": bell::rings(),
            "given_up": NO_BATCHES.load(Ordering::Relaxed),
        })
    });
    run_engine(engine, &rx, stop, bell::engine(), || {
        Duration::from_millis(u64::from(batch_ms()))
    });
}

/// The engine's loop on the camera, until the queue is gone or `stop` is set: with `batch` 0 it
/// takes each input as it comes, otherwise one pass ([`take_batch`]) per `batch` at most,
/// unless the bell rings. `batch` is asked before every pass. ([`run_threads`] passes what the
/// switch says; the tests a batch so long that whoever is not answered at once is not answered.)
///
/// Without a bell, or with one that cannot be waited for, batches are given up for good: said
/// once in the log, and each input is taken as it comes.
pub fn run_engine(
    engine: &mut Engine,
    rx: &Receiver<Input>,
    stop: &AtomicBool,
    bell: io::Result<&Bell>,
    batch: impl Fn() -> Duration,
) {
    let mut bell = bell;
    while !stop.load(Ordering::SeqCst) {
        let limit = batch();
        if !limit.is_zero() && !engine.takes_each_input() && !NO_BATCHES.load(Ordering::Relaxed) {
            let pass = match &bell {
                Ok(bell) => take_batch(engine, rx, stop, bell, limit),
                Err(e) => Err(io::Error::new(e.kind(), format!("no bell: {e}"))),
            };
            match pass {
                Ok(true) => continue,
                Ok(false) => return,
                Err(e) => {
                    eprintln!(
                        "recorderd: engine_batch_ms: {e}; the engine wakes for each input again"
                    );
                    NO_BATCHES.store(true, Ordering::Relaxed);
                    bell = Err(e);
                }
            }
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(input) => {
                dequeued(&input);
                engine.handle(input);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// One pass of the engine with `engine_batch_ms`: takes everything the queue holds, then
/// waits for the bell, at most `limit`. False when the queue is gone. An error: the bell
/// cannot be waited for.
///
/// Who needs the engine sends first and rings then ([`send_now`]); a stop is set before its
/// ring too. So no wake-up is lost on the way to the wait ([`Bell::pass`] says why). What is
/// sent without a ring waits for the end of the batch, `limit` at most.
fn take_batch(
    engine: &mut Engine,
    rx: &Receiver<Input>,
    stop: &AtomicBool,
    bell: &Bell,
    limit: Duration,
) -> io::Result<bool> {
    let mut taken = 0u64;
    let mut gone = false;
    let waited = bell.pass(limit, || {
        while !stop.load(Ordering::SeqCst) {
            match rx.try_recv() {
                Ok(input) => {
                    dequeued(&input);
                    engine.handle(input);
                    taken += 1;
                }
                Err(e) => {
                    gone = e == TryRecvError::Disconnected;
                    // Not while the engine takes each input as it comes.
                    return !gone && !engine.takes_each_input();
                }
            }
        }
        false
    });
    PASSES.fetch_add(1, Ordering::Relaxed);
    PASS_INPUTS.fetch_add(taken, Ordering::Relaxed);
    PASS_MAX_INPUTS.fetch_max(taken, Ordering::Relaxed);
    waited.map(|()| !gone)
}

/// The engine queue. Its bell is made here, before anybody can send into it; without one
/// ([`run_threads`] says so) the engine wakes for each input.
pub fn queue() -> (SyncSender<Input>, Receiver<Input>) {
    let _ = bell::engine();
    mpsc::sync_channel(QUEUE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feed_leaves_frames_lying_once_settled_and_while_nobody_watches() {
        let ms = Duration::from_millis;
        assert_eq!(feed_batch(0, FEED_SETTLED, false), Duration::ZERO);
        assert_eq!(feed_batch(100, FEED_SETTLED - 1, false), Duration::ZERO);
        assert_eq!(feed_batch(100, FEED_SETTLED, false), ms(100));
        assert_eq!(feed_batch(100, FEED_SETTLED, true), Duration::ZERO);
    }

    #[test]
    fn thread_names_fit_the_kernel_limit_and_differ() {
        let mut names: Vec<&str> = [
            StreamId::FRONT_MAIN,
            StreamId::FRONT_LOW,
            StreamId::REAR_MAIN,
            StreamId::REAR_LOW,
        ]
        .into_iter()
        .map(feed_name)
        .collect();
        assert_eq!(
            names,
            [
                "venc-front-main",
                "venc-front-low",
                "venc-rear-main",
                "venc-rear-low"
            ]
        );
        names.extend([AUDIO_FEED, GPS_FEED, MOTION_FEED, PMU_FEED, TICK_THREAD]);
        for n in &names {
            // TASK_COMM_LEN is 16 with the terminator: a longer name is cut by the kernel.
            assert!(n.len() <= 15, "{n}");
        }
        let unique: std::collections::HashSet<&&str> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
    }
}
