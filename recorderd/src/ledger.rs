//! The frame ledger: where every access unit an encoder delivered went, per stream and boot,
//! and the feed-side counters it starts from (status `pipeline.ledger`; with `detail` its
//! reasons and `pipeline.feeds`; the `recorderd: frames ok …` / `recorderd: frames LOST: …`
//! log line).
//!
//! An access unit is counted at each stage it passes:
//!
//! ```text
//! encoder ring -> feed thread -> engine queue -> engine -> fragment being collected
//!              -> card writer queue -> card
//! ```
//!
//! - **fed**: taken from the source by the feed thread ([`crate::runner`]). The simulation's
//!   merged runner has no feed threads: there every access unit the engine gets counts as fed.
//! - **in flight**: in the engine queue (or the feed's hands), in a fragment not yet cut, or
//!   in the card writer's queue. The two queues are the difference of the counters at their
//!   ends: a channel cannot lose anything by itself.
//! - **not recorded**, by design, never a loss: recording is off or there is no card
//!   (`not_recording`), no rear camera is on the cable (`rear_not_recorded`), or the stream
//!   has no file yet and starts at its next key frame (`no_file`: the start, a resume, a rear
//!   camera that came back).
//! - **dropped**, each a loss with a name: the GOP gates at the engine queue (`queue`) and at
//!   the writer budget (`writer`), a parameter-set change that closed the file
//!   (`params_rotate`), a stream fault until the stream joins the next clip set (`fault`), and
//!   card errors (`write_error`).
//! - **written**: in a fragment whose `write` returned.
//!
//! `unaccounted = fed - written - in flight - not recorded - dropped` must be 0. It checks the
//! two places that decide over an access unit: the engine (everything it received is in a
//! clip or skipped for a counted reason) and the clip (everything it took is pending, handed
//! to the writer or counted lost). Anything else is an access unit no counter explains.
//!
//! No encoder-side count exists to compare `fed` with (`MI_VENC_GetStream`'s frame number is
//! tracked by [`SeqTrack`], and reported as unknown if the encoder never advances it). What
//! the encoder itself left out shows as a step in the presentation times instead:
//! [`PtsSteps`] watches them at the feed and again on what goes into the files, across clip
//! seams.
//!
//! The feed-side counters are process-wide, like the queue ([`FEEDS`]); only atomics, so a
//! feed thread never takes a lock for them.
//!
//! A feed also counts the errors of its source, which never end it ([`crate::runner`]):
//! status `pipeline.feed_errors` has them per feed thread ([`feed_failures`]), the sensor
//! feeds included ([`SENSOR_FEEDS`]). They are not part of the equation: a read that failed
//! took no access unit, and what the encoder left out meanwhile shows as a step in the
//! presentation times.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use serde_json::{Value, json};

use crate::hal::{Clock, RingRead, RingStat};
use crate::nalus::LayoutStat;
use crate::pipeline::{AUDIO_SLOT, FEED_SLOTS, SLOTS, feed_slot_name, slot_name};

/// A ledger line at most this often (and one at the stop).
pub const LEDGER_EVERY_US: u64 = 30_000_000;

/// Most buckets a [`Hist`] has.
pub const HIST_BUCKETS: usize = 12;

/// Capture-latency buckets: upper bounds in µs (5 ms to 500 ms), then everything above.
pub const CAPTURE_US: &[u64] = &[5_000, 10_000, 20_000, 50_000, 100_000, 200_000, 500_000];

/// Card-operation buckets: upper bounds in µs (1 ms to 2 s), then everything above.
pub const CARD_US: &[u64] = &[
    1_000, 2_000, 5_000, 10_000, 20_000, 50_000, 100_000, 200_000, 500_000, 1_000_000, 2_000_000,
];

/// Durations counted in fixed buckets without a lock: one thread adds, any thread reads.
#[derive(Debug)]
pub struct Hist {
    bounds: &'static [u64],
    counts: [AtomicU64; HIST_BUCKETS],
    sum_us: AtomicU64,
    min_us: AtomicU64,
    max_us: AtomicU64,
}

impl Hist {
    /// Empty, with `bounds` (upper bounds in µs, ascending, at most [`HIST_BUCKETS`] - 1).
    pub const fn new(bounds: &'static [u64]) -> Self {
        assert!(bounds.len() < HIST_BUCKETS);
        Self {
            bounds,
            counts: [const { AtomicU64::new(0) }; HIST_BUCKETS],
            sum_us: AtomicU64::new(0),
            min_us: AtomicU64::new(u64::MAX),
            max_us: AtomicU64::new(0),
        }
    }

    /// Counts one duration.
    pub fn add(&self, us: u64) {
        let i = self
            .bounds
            .iter()
            .position(|&b| us <= b)
            .unwrap_or(self.bounds.len());
        self.counts[i].fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(us, Ordering::Relaxed);
        self.min_us.fetch_min(us, Ordering::Relaxed);
        self.max_us.fetch_max(us, Ordering::Relaxed);
    }

    /// The counts now.
    pub fn snapshot(&self) -> HistSnap {
        let counts: Vec<u64> = self.counts[..=self.bounds.len()]
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .collect();
        HistSnap {
            bounds: self.bounds,
            n: counts.iter().sum(),
            counts,
            sum_us: self.sum_us.load(Ordering::Relaxed),
            min_us: self.min_us.load(Ordering::Relaxed),
            max_us: self.max_us.load(Ordering::Relaxed),
        }
    }
}

/// A [`Hist`] read at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistSnap {
    bounds: &'static [u64],
    /// One count per bound, then the count above the last bound.
    pub counts: Vec<u64>,
    /// Durations counted.
    pub n: u64,
    /// Their sum, µs.
    pub sum_us: u64,
    /// The shortest, µs (`u64::MAX` with none).
    pub min_us: u64,
    /// The longest, µs.
    pub max_us: u64,
}

impl HistSnap {
    /// The upper bound (µs) of the bucket the `q` quantile falls in; the longest duration
    /// seen where that is the bucket above the last bound, or smaller than the bound. 0 with
    /// nothing counted.
    pub fn quantile_le_us(&self, q: f64) -> u64 {
        if self.n == 0 {
            return 0;
        }
        let rank = ((q * self.n as f64).ceil() as u64).clamp(1, self.n);
        let mut seen = 0;
        for (i, &c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                return self
                    .bounds
                    .get(i)
                    .map_or(self.max_us, |&b| b.min(self.max_us));
            }
        }
        self.max_us
    }

    /// JSON for status: count, mean, shortest, longest and the bounds the 95 % and 99 %
    /// quantiles stay under. With `buckets` also the count per bucket (`le_ms`: at most that
    /// many milliseconds; `over`: above the last bound).
    pub fn json(&self, buckets: bool) -> Value {
        let ms = |us: u64| (us as f64 / 100.0).round() / 10.0;
        let mut v = json!({
            "n": self.n,
            "mean_ms": self.sum_us.checked_div(self.n).map_or(0.0, ms),
            "min_ms": if self.n == 0 { 0.0 } else { ms(self.min_us) },
            "max_ms": ms(self.max_us),
            "p95_le_ms": ms(self.quantile_le_us(0.95)),
            "p99_le_ms": ms(self.quantile_le_us(0.99)),
        });
        if buckets {
            let mut le = serde_json::Map::new();
            for (i, &c) in self.counts.iter().enumerate() {
                let k = self
                    .bounds
                    .get(i)
                    .map_or_else(|| "over".to_owned(), |b| (b / 1000).to_string());
                le.insert(k, json!(c));
            }
            v["le_ms"] = Value::Object(le);
        }
        v
    }
}

/// Gaps in the frame numbers an encoder gives its access units (`MI_VENC_GetStream`'s
/// sequence number). Wraps at 2^32 like the counter it follows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeqTrack {
    last: Option<u32>,
    seen: u64,
    advanced: bool,
    /// Times the number jumped ahead.
    pub gaps: u64,
    /// Frames those jumps left out.
    pub missing: u64,
    /// Times the number went back (the channel was restarted).
    pub resets: u64,
}

impl SeqTrack {
    /// Frames to see before a number that never moved is called unknown.
    pub const SETTLE: u64 = 30;

    /// One access unit's number.
    pub fn note(&mut self, seq: u32) {
        self.seen += 1;
        let Some(last) = self.last.replace(seq) else {
            return;
        };
        match seq.wrapping_sub(last) {
            0 => {}
            1 => self.advanced = true,
            d if d < 0x8000_0000 => {
                self.advanced = true;
                self.gaps += 1;
                self.missing += u64::from(d - 1);
            }
            _ => {
                self.advanced = true;
                self.resets += 1;
            }
        }
    }

    /// Whether the encoder numbers its frames: `Some(true)` once the number has moved,
    /// `Some(false)` when it never did over [`SeqTrack::SETTLE`] frames (the counts then mean
    /// nothing: reported as unknown), `None` before that.
    pub fn known(&self) -> Option<bool> {
        if self.advanced {
            Some(true)
        } else if self.seen >= Self::SETTLE {
            Some(false)
        } else {
            None
        }
    }
}

/// What [`PtsSteps`] counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StepCounts {
    /// Steps between two presentation times.
    pub steps: u64,
    /// Steps longer than 1.5 usual ones: frames are missing between the two.
    pub gaps: u64,
    /// Frames those gaps leave out, at the usual step.
    pub missing: u64,
    /// Gaps between the last frame of one clip and the first of the next.
    pub seam_gaps: u64,
    /// Times the presentation time did not advance.
    pub back: u64,
    /// Times the usual step changed (a new frame rate: a heat step, parking).
    pub rate_changes: u64,
    /// The longest step, µs.
    pub max_us: u64,
}

impl StepCounts {
    /// JSON for status.
    pub fn json(&self) -> Value {
        json!({
            "steps": self.steps, "gaps": self.gaps, "missing": self.missing,
            "seam_gaps": self.seam_gaps, "back": self.back,
            "rate_changes": self.rate_changes,
            "max_ms": (self.max_us as f64 / 100.0).round() / 10.0,
        })
    }
}

/// Steps in a row that differ from the usual one in the same way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Run {
    us: u64,
    n: u32,
    gaps: u64,
    missing: u64,
    seam: u64,
}

/// Continuity of a stream's presentation times: a step longer than 1.5 usual ones is a gap,
/// and counts the frames it leaves out.
///
/// The usual step is learned (seeded with the nominal frame rate where one is known), so a
/// heat step's lower frame rate is not taken for missing frames: [`PtsSteps::RATE_RUN`] equal
/// steps in a row are a new rate, and what they would have counted as gaps is discarded. A
/// rate MI_SYS makes by leaving out frames unevenly (20 of 30) does read as gaps: the
/// ledger does not judge gaps while the frame rate is lowered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PtsSteps {
    last: Option<u64>,
    usual_us: u64,
    run: Run,
    /// The counts so far (a run still open is not in them).
    pub counts: StepCounts,
}

impl PtsSteps {
    /// Equal unusual steps in a row that make a new frame rate.
    pub const RATE_RUN: u32 = 8;

    /// A tracker that expects `fps` frames a second until the stream shows otherwise (0: learn
    /// from the first step).
    pub fn new(fps: f64) -> Self {
        Self {
            usual_us: if fps > 0.0 {
                (1_000_000.0 / fps) as u64
            } else {
                0
            },
            ..Self::default()
        }
    }

    /// The usual step, µs (0 before it is known).
    pub fn usual_us(&self) -> u64 {
        self.usual_us
    }

    /// The next presentation time. `seam`: the frame is the first of a new clip.
    pub fn note(&mut self, pts_us: u64, seam: bool) {
        let Some(last) = self.last.replace(pts_us) else {
            return;
        };
        if pts_us <= last {
            self.counts.back += 1;
            return;
        }
        let d = pts_us - last;
        self.counts.steps += 1;
        self.counts.max_us = self.counts.max_us.max(d);
        let u = self.usual_us;
        if u == 0 {
            self.usual_us = d;
            return;
        }
        if 5 * d >= 3 * u && 2 * d <= 3 * u {
            // A usual step (0.6 to 1.5 of it, so that twice the frame rate is not one): a
            // run that ended here was gaps, not a new rate.
            self.commit();
            self.usual_us = (7 * u + d) / 8;
            return;
        }
        let same_run = self.run.n > 0 && 4 * d >= 3 * self.run.us && 4 * d <= 5 * self.run.us;
        if !same_run {
            self.commit();
            self.run.us = d;
        }
        self.run.n += 1;
        if 2 * d > 3 * u {
            self.run.gaps += 1;
            self.run.missing += ((d + u / 2) / u).saturating_sub(1).max(1);
            self.run.seam += u64::from(seam);
        }
        if self.run.n >= Self::RATE_RUN {
            self.usual_us = self.run.us;
            self.run = Run::default();
            self.counts.rate_changes += 1;
        }
    }

    /// The stream pauses by design (recording stopped, no rear camera): the next frame
    /// follows no other.
    pub fn reset(&mut self) {
        self.commit();
        self.last = None;
    }

    fn commit(&mut self) {
        self.counts.gaps += self.run.gaps;
        self.counts.missing += self.run.missing;
        self.counts.seam_gaps += self.run.seam;
        self.run = Run::default();
    }
}

/// How a feed thread stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FeedState {
    /// No feed was started for this slot.
    None = 0,
    /// Reading its source.
    Running = 1,
    /// The source ended (simulation only).
    Ended = 2,
    /// The source's last call returned an error: the feed waits and calls again
    /// ([`crate::runner::RETRY_MS`]). `Running` again with the next access unit.
    Retrying = 3,
    /// The engine queue is gone.
    Closed = 4,
    /// The source is left unread on purpose: the microphone while sound recording is off
    /// (`mic_idle`). `Running` again with the next frame.
    Idle = 5,
}

impl FeedState {
    /// The word status uses.
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Running => "running",
            Self::Ended => "ended",
            Self::Retrying => "retrying",
            Self::Closed => "closed",
            Self::Idle => "idle",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Running,
            2 => Self::Ended,
            3 => Self::Retrying,
            4 => Self::Closed,
            5 => Self::Idle,
            _ => Self::None,
        }
    }
}

/// What one feed thread counts (front main, front low, rear main, rear low, audio).
#[derive(Debug)]
pub struct FeedCounters {
    state: AtomicU8,
    fed: AtomicU64,
    bytes: AtomicU64,
    unrecorded: AtomicU64,
    kept: AtomicU64,
    errors: AtomicU64,
    ring_bytes: AtomicU64,
    ring_frames: AtomicU64,
    ring_capacity: AtomicU64,
    get_errors: AtomicU64,
    release_errors: AtomicU64,
    reopens: AtomicU64,
    duplicates: AtomicU64,
    empty_wakes: AtomicU64,
    copied_bytes: AtomicU64,
    copy_ns: AtomicU64,
    scan_ns: AtomicU64,
    /// [`RingRead`]: 0 direct, 1 cached, 2 verify.
    read: AtomicU8,
    read_cached: AtomicU8,
    cached_bytes: AtomicU64,
    fallbacks: AtomicU64,
    inv_ns: AtomicU64,
    inv_max_ns: AtomicU64,
    maps: AtomicU64,
    mapped_bytes: AtomicU64,
    verify_ns: AtomicU64,
    mismatches: AtomicU64,
    /// [`LayoutStat::words`].
    layout: [AtomicU64; LayoutStat::WORDS],
    /// 0 too early to say, 1 the number never moves, 2 it moves.
    seq_known: AtomicU8,
    seq_gaps: AtomicU64,
    seq_missing: AtomicU64,
    seq_resets: AtomicU64,
    pts_steps: AtomicU64,
    pts_gaps: AtomicU64,
    pts_missing: AtomicU64,
    pts_back: AtomicU64,
    pts_rate_changes: AtomicU64,
    pts_max_us: AtomicU64,
    capture: Hist,
    capture_odd: AtomicU64,
}

impl FeedCounters {
    /// New, all zero.
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            fed: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            unrecorded: AtomicU64::new(0),
            kept: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            ring_bytes: AtomicU64::new(0),
            ring_frames: AtomicU64::new(0),
            ring_capacity: AtomicU64::new(0),
            get_errors: AtomicU64::new(0),
            release_errors: AtomicU64::new(0),
            reopens: AtomicU64::new(0),
            duplicates: AtomicU64::new(0),
            empty_wakes: AtomicU64::new(0),
            copied_bytes: AtomicU64::new(0),
            copy_ns: AtomicU64::new(0),
            scan_ns: AtomicU64::new(0),
            read: AtomicU8::new(0),
            read_cached: AtomicU8::new(0),
            cached_bytes: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
            inv_ns: AtomicU64::new(0),
            inv_max_ns: AtomicU64::new(0),
            maps: AtomicU64::new(0),
            mapped_bytes: AtomicU64::new(0),
            verify_ns: AtomicU64::new(0),
            mismatches: AtomicU64::new(0),
            layout: [const { AtomicU64::new(0) }; LayoutStat::WORDS],
            seq_known: AtomicU8::new(0),
            seq_gaps: AtomicU64::new(0),
            seq_missing: AtomicU64::new(0),
            seq_resets: AtomicU64::new(0),
            pts_steps: AtomicU64::new(0),
            pts_gaps: AtomicU64::new(0),
            pts_missing: AtomicU64::new(0),
            pts_back: AtomicU64::new(0),
            pts_rate_changes: AtomicU64::new(0),
            pts_max_us: AtomicU64::new(0),
            capture: Hist::new(CAPTURE_US),
            capture_odd: AtomicU64::new(0),
        }
    }

    /// A frame of a rear camera that is not recorded found the queue full: discarded, and
    /// never a drop ([`crate::runner`]).
    pub fn unrecorded(&self) {
        self.unrecorded.fetch_add(1, Ordering::Relaxed);
    }

    /// A frame of a rear camera that is not recorded stayed in the feed (`engine_batch_ms`,
    /// [`crate::runner`]): counted here in place of by the engine.
    pub fn kept(&self) {
        self.kept.fetch_add(1, Ordering::Relaxed);
    }

    /// Frames counted with [`FeedCounters::kept`].
    pub fn kept_frames(&self) -> u64 {
        self.kept.load(Ordering::Relaxed)
    }

    /// `(unrecorded, fed)` for the ledger, read in that order. A reader that takes the queue's
    /// drop count first and `fed` last never sees more dropped, discarded and received than
    /// fed: every access unit is counted as fed before anything else happens to it.
    pub fn flow(&self) -> (u64, u64) {
        let unrecorded = self.unrecorded.load(Ordering::Relaxed);
        (unrecorded, self.fed.load(Ordering::Relaxed))
    }

    /// Whether a feed was started for this slot.
    pub fn started(&self) -> bool {
        self.state.load(Ordering::Relaxed) != FeedState::None as u8
    }

    /// Failures this feed met and went on from: the errors its source returned (each call
    /// repeated after [`crate::runner::RETRY_MS`]) and the failed `MI_VENC_ReleaseStream`
    /// calls, whose access units were delivered all the same.
    pub fn failures(&self) -> u64 {
        self.errors.load(Ordering::Relaxed) + self.release_errors.load(Ordering::Relaxed)
    }

    /// Frames the encoder left out before the feed ([`FeedSnap::encoder_missing`]).
    pub fn encoder_missing(&self) -> u64 {
        let pts = self.pts_missing.load(Ordering::Relaxed);
        if self.seq_known.load(Ordering::Relaxed) == 2 {
            pts.max(self.seq_missing.load(Ordering::Relaxed))
        } else {
            pts
        }
    }

    /// The counters now.
    pub fn snapshot(&self) -> FeedSnap {
        let r = |a: &AtomicU64| a.load(Ordering::Relaxed);
        FeedSnap {
            unrecorded: r(&self.unrecorded),
            state: FeedState::from_u8(self.state.load(Ordering::Relaxed)),
            fed: r(&self.fed),
            bytes: r(&self.bytes),
            errors: r(&self.errors),
            ring_bytes: r(&self.ring_bytes),
            ring_frames: r(&self.ring_frames),
            ring_capacity: r(&self.ring_capacity),
            get_errors: r(&self.get_errors),
            release_errors: r(&self.release_errors),
            reopens: r(&self.reopens),
            duplicates: r(&self.duplicates),
            empty_wakes: r(&self.empty_wakes),
            copied_bytes: r(&self.copied_bytes),
            copy_ns: r(&self.copy_ns),
            scan_ns: r(&self.scan_ns),
            read: match self.read.load(Ordering::Relaxed) {
                1 => RingRead::Cached,
                2 => RingRead::Verify,
                _ => RingRead::Direct,
            },
            read_cached: self.read_cached.load(Ordering::Relaxed) != 0,
            cached_bytes: r(&self.cached_bytes),
            fallbacks: r(&self.fallbacks),
            inv_ns: r(&self.inv_ns),
            inv_max_ns: r(&self.inv_max_ns),
            maps: r(&self.maps),
            mapped_bytes: r(&self.mapped_bytes),
            verify_ns: r(&self.verify_ns),
            mismatches: r(&self.mismatches),
            layout: LayoutStat::from_words(std::array::from_fn(|i| r(&self.layout[i]))),
            seq_known: match self.seq_known.load(Ordering::Relaxed) {
                0 => None,
                v => Some(v == 2),
            },
            seq_gaps: r(&self.seq_gaps),
            seq_missing: r(&self.seq_missing),
            seq_resets: r(&self.seq_resets),
            pts: StepCounts {
                steps: r(&self.pts_steps),
                gaps: r(&self.pts_gaps),
                missing: r(&self.pts_missing),
                seam_gaps: 0,
                back: r(&self.pts_back),
                rate_changes: r(&self.pts_rate_changes),
                max_us: r(&self.pts_max_us),
            },
            capture: self.capture.snapshot(),
            capture_odd: r(&self.capture_odd),
        }
    }
}

impl Default for FeedCounters {
    fn default() -> Self {
        Self::new()
    }
}

/// The feed threads' counters, by [`crate::pipeline::slot`] (process-wide, like the queue).
pub static FEEDS: [FeedCounters; SLOTS] = [const { FeedCounters::new() }; SLOTS];

/// What a feed that is not media counts (GPS, G-sensor, PMU): whether it was started, and
/// the errors its source returned. Such a feed drops nothing, so it has no more to count.
#[derive(Debug)]
pub struct SensorFeed {
    started: AtomicBool,
    errors: AtomicU64,
}

impl SensorFeed {
    /// New: not started, no errors.
    pub const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
            errors: AtomicU64::new(0),
        }
    }

    /// The feed thread starts.
    pub fn start(&self) {
        self.started.store(true, Ordering::Relaxed);
    }

    /// The source returned an error; the feed will call it again.
    pub fn error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    /// Errors so far.
    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

impl Default for SensorFeed {
    fn default() -> Self {
        Self::new()
    }
}

/// The counters of the feeds that are not media, by feed slot less [`SLOTS`]
/// ([`crate::pipeline::GPS_SLOT`] and on; process-wide, like [`FEEDS`]).
pub static SENSOR_FEEDS: [SensorFeed; FEED_SLOTS - SLOTS] =
    [const { SensorFeed::new() }; FEED_SLOTS - SLOTS];

/// Per feed slot, the failures its feed met and went on from ([`FeedCounters::failures`];
/// a sensor feed: its source's errors). `None`: no feed was started for the slot.
pub fn feed_failures() -> [Option<u64>; FEED_SLOTS] {
    std::array::from_fn(|i| match FEEDS.get(i) {
        Some(f) => f.started().then(|| f.failures()),
        None => {
            let f = &SENSOR_FEEDS[i - SLOTS];
            f.started.load(Ordering::Relaxed).then(|| f.errors())
        }
    })
}

/// `pipeline.feed_errors`: [`feed_failures`] by name, for every feed that was started.
pub fn feed_errors_json(failures: &[Option<u64>; FEED_SLOTS]) -> Value {
    let mut m = serde_json::Map::new();
    for (i, f) in failures.iter().enumerate() {
        if let Some(n) = f {
            m.insert(feed_slot_name(i).replace('-', "_"), json!(n));
        }
    }
    Value::Object(m)
}

/// [`FeedCounters`] read at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedSnap {
    /// The thread's state.
    pub state: FeedState,
    /// Access units (audio: frames) taken from the source.
    pub fed: u64,
    /// Their payload bytes.
    pub bytes: u64,
    /// Frames of a rear camera that is not recorded, discarded at a full queue.
    pub unrecorded: u64,
    /// Errors the source returned; the feed called again after each.
    pub errors: u64,
    /// Most bytes the encoder's ring held when the feed looked (`MI_VENC_Query`).
    pub ring_bytes: u64,
    /// Most frames it held.
    pub ring_frames: u64,
    /// The ring's size, bytes (0 if the source does not say).
    pub ring_capacity: u64,
    /// Failed `MI_VENC_GetStream` calls.
    pub get_errors: u64,
    /// Failed `MI_VENC_ReleaseStream` calls.
    pub release_errors: u64,
    /// Times the source got a new descriptor after losing one (a channel restart, an MI
    /// error).
    pub reopens: u64,
    /// Access units the source left out because the encoder handed the one before out again.
    pub duplicates: u64,
    /// Wake-ups of the source that brought no frame.
    pub empty_wakes: u64,
    /// Bytes the source copied out of the encoder's ring.
    pub copied_bytes: u64,
    /// Time that copy took, ns.
    pub copy_ns: u64,
    /// Time spent finding the NAL units and writing their lengths, ns.
    pub scan_ns: u64,
    /// How the source was asked to copy.
    pub read: RingRead,
    /// Whether it copies through the cached mapping now.
    pub read_cached: bool,
    /// Of the copied bytes, those that came through the cached mapping.
    pub cached_bytes: u64,
    /// Packs copied the direct way because a mapping or a call to drop cache lines failed.
    pub fallbacks: u64,
    /// Time in the calls that drop cache lines, ns (not in `copy_ns`).
    pub inv_ns: u64,
    /// The longest of those calls, ns.
    pub inv_max_ns: u64,
    /// Cached mappings made.
    pub maps: u64,
    /// Bytes of the ring mapped cached now.
    pub mapped_bytes: u64,
    /// [`RingRead::Verify`]: time spent comparing, ns (not in `copy_ns`).
    pub verify_ns: u64,
    /// Packs whose cached bytes were not the direct ones, where the two were compared: two
    /// lines of every pack, or every byte with [`RingRead::Verify`].
    pub mismatches: u64,
    /// Where the NAL units came from, and what the checks found.
    pub layout: LayoutStat,
    /// Whether the encoder numbers its frames ([`SeqTrack::known`]).
    pub seq_known: Option<bool>,
    /// Jumps in the frame numbers.
    pub seq_gaps: u64,
    /// Frames those jumps left out.
    pub seq_missing: u64,
    /// Times the frame number went back.
    pub seq_resets: u64,
    /// Continuity of the presentation times as the feed got them.
    pub pts: StepCounts,
    /// Capture latency: the feed's clock minus the presentation time. It holds the
    /// sensor-to-encoder delay too, so only its spread above the shortest says how late the
    /// feed picked a frame up.
    pub capture: HistSnap,
    /// Latencies not counted: negative, or 10 s and more (a clock that is not the encoder's).
    pub capture_odd: u64,
}

impl FeedSnap {
    /// Frames the encoder left out before the feed, as far as the feed can tell: by the frame
    /// numbers where the encoder gives them, and by the presentation times otherwise.
    pub fn encoder_missing(&self) -> u64 {
        if self.seq_known == Some(true) {
            self.seq_missing.max(self.pts.missing)
        } else {
            self.pts.missing
        }
    }

    /// JSON for status (`pipeline.feeds.<stream>`).
    pub fn json(&self) -> Value {
        let seq = match self.seq_known {
            Some(true) => json!({"gaps": self.seq_gaps, "missing": self.seq_missing,
                                 "resets": self.seq_resets}),
            Some(false) => json!("unknown"),
            None => Value::Null,
        };
        let mut read = json!({
            "copied_bytes": self.copied_bytes,
            "copy_ms": self.copy_ns / 1_000_000,
            "scan_ms": self.scan_ns / 1_000_000,
            // MB/s of the copy alone: low (tens) means the ring is read as uncached memory.
            "copy_mb_s": if self.copy_ns == 0 { 0.0 } else {
                (self.copied_bytes as f64 * 1000.0 / self.copy_ns as f64 * 10.0).round() / 10.0
            },
            // What was asked for, and whether the cached mapping is what is read now.
            "mode": self.read.name(),
            "cached": self.read_cached,
            "cached_bytes": self.cached_bytes,
            "fallbacks": self.fallbacks,
            "inv_ms": self.inv_ns / 1_000_000,
            "inv_max_us": self.inv_max_ns / 1000,
            "maps": self.maps,
            "mapped_bytes": self.mapped_bytes,
            // Packs whose cached bytes were not the direct ones, where they were compared.
            "mismatches": self.mismatches,
        });
        if self.read == RingRead::Verify {
            read["verify_ms"] = json!(self.verify_ns / 1_000_000);
        }
        json!({
            "state": self.state.name(),
            "fed": self.fed,
            "bytes": self.bytes,
            "errors": self.errors,
            "ring": {"max_bytes": self.ring_bytes, "max_frames": self.ring_frames,
                     "capacity_bytes": self.ring_capacity},
            "mi_errors": {"get_stream": self.get_errors, "release_stream": self.release_errors},
            "reopens": self.reopens,
            "duplicates": self.duplicates,
            "empty_wakes": self.empty_wakes,
            "read": read,
            "layout": self.layout.json(),
            "seq": seq,
            "pts": self.pts.json(),
            "capture_ms": if self.capture.n == 0 { Value::Null } else { self.capture.json(true) },
            "capture_odd": self.capture_odd,
        })
    }
}

/// `pipeline.feeds`: every slot a feed was started for.
pub fn feeds_json() -> Value {
    let mut m = serde_json::Map::new();
    for (i, f) in FEEDS.iter().enumerate() {
        let s = f.snapshot();
        if s.state != FeedState::None {
            m.insert(slot_name(i).replace('-', "_"), s.json());
        }
    }
    Value::Object(m)
}

/// A feed thread's own view of its stream: the trackers that need state between two access
/// units, published into [`FEEDS`] after each.
pub struct FeedProbe {
    slot: usize,
    c: &'static FeedCounters,
    clock: Option<Arc<dyn Clock>>,
    seq: SeqTrack,
    pts: PtsSteps,
    /// The source's last call failed ([`FeedState::Retrying`]).
    retrying: bool,
    /// The source is not being read ([`FeedState::Idle`]).
    idle: bool,
}

impl FeedProbe {
    /// The probe of `slot`. `fps`: the stream's nominal frame rate (0 if unknown). `clock`:
    /// the clock the encoder stamps with, for the capture latency (none: not measured).
    pub fn new(slot: usize, fps: f64, clock: Option<Arc<dyn Clock>>) -> Self {
        let c = &FEEDS[slot.min(SLOTS - 1)];
        c.state.store(FeedState::Running as u8, Ordering::Relaxed);
        Self {
            slot,
            c,
            clock,
            seq: SeqTrack::default(),
            pts: PtsSteps::new(fps),
            retrying: false,
            idle: false,
        }
    }

    /// The counters this probe publishes into.
    pub fn counters(&self) -> &'static FeedCounters {
        self.c
    }

    /// What the source knows about its ring before its first read: how it copies out of it
    /// and the ring's size. The feed publishes it when it starts. Otherwise status would
    /// name the direct read, and no ring, for a stream until its first access unit or
    /// error, and for good for one that delivers nothing (a rear camera whose channel is
    /// not there): in a boot that reads cached that looks like a source that fell back.
    pub fn source(&self, ring: &RingStat) {
        self.ring(ring);
    }

    /// One access unit (or audio frame) the feed took. `ring`: what the source knows about
    /// the encoder's ring from this read. `judged`: whether a step in the presentation times
    /// may count as a gap (not for a rear camera that is not recorded: its frames are the
    /// decoder's no-signal picture).
    pub fn took(&mut self, pts_us: u64, bytes: usize, ring: Option<RingStat>, judged: bool) {
        let c = self.c;
        if std::mem::take(&mut self.retrying) | std::mem::take(&mut self.idle) {
            c.state.store(FeedState::Running as u8, Ordering::Relaxed);
        }
        c.fed.fetch_add(1, Ordering::Relaxed);
        c.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        if let Some(clock) = &self.clock {
            let now = clock.mono_us();
            if now >= pts_us && now - pts_us < 10_000_000 {
                c.capture.add(now - pts_us);
            } else {
                c.capture_odd.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(r) = ring {
            self.ring(&r);
            self.seq.note(r.seq);
            let known = match self.seq.known() {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            };
            c.seq_known.store(known, Ordering::Relaxed);
            c.seq_gaps.store(self.seq.gaps, Ordering::Relaxed);
            c.seq_missing.store(self.seq.missing, Ordering::Relaxed);
            c.seq_resets.store(self.seq.resets, Ordering::Relaxed);
        }
        if judged {
            self.pts.note(pts_us, false);
        } else {
            self.pts.reset();
        }
        let p = &self.pts.counts;
        c.pts_steps.store(p.steps, Ordering::Relaxed);
        c.pts_gaps.store(p.gaps, Ordering::Relaxed);
        c.pts_missing.store(p.missing, Ordering::Relaxed);
        c.pts_back.store(p.back, Ordering::Relaxed);
        c.pts_rate_changes.store(p.rate_changes, Ordering::Relaxed);
        c.pts_max_us.store(p.max_us, Ordering::Relaxed);
    }

    /// The source returned an error; the feed will call it again.
    pub fn error(&mut self, ring: Option<RingStat>) {
        self.c.errors.fetch_add(1, Ordering::Relaxed);
        if !std::mem::replace(&mut self.retrying, true) {
            self.c
                .state
                .store(FeedState::Retrying as u8, Ordering::Relaxed);
        }
        if let Some(r) = ring {
            self.ring(&r);
        }
    }

    /// The source is not read from here until its next frame, on purpose: that frame follows no
    /// other, so the pause is no gap.
    pub fn paused(&mut self) {
        self.pts.reset();
        self.idle = true;
        self.c.state.store(FeedState::Idle as u8, Ordering::Relaxed);
    }

    /// The thread leaves.
    pub fn ended(&self, state: FeedState) {
        self.c.state.store(state as u8, Ordering::Relaxed);
    }

    /// The slot.
    pub fn slot(&self) -> usize {
        self.slot
    }

    fn ring(&self, r: &RingStat) {
        let c = self.c;
        c.ring_bytes
            .fetch_max(u64::from(r.left_bytes), Ordering::Relaxed);
        c.ring_frames
            .fetch_max(u64::from(r.left_frames), Ordering::Relaxed);
        c.ring_capacity
            .store(u64::from(r.capacity_bytes), Ordering::Relaxed);
        c.get_errors
            .store(u64::from(r.get_errors), Ordering::Relaxed);
        c.release_errors
            .store(u64::from(r.release_errors), Ordering::Relaxed);
        c.reopens.store(u64::from(r.reopens), Ordering::Relaxed);
        c.duplicates
            .store(u64::from(r.duplicates), Ordering::Relaxed);
        c.empty_wakes
            .store(u64::from(r.empty_wakes), Ordering::Relaxed);
        c.copied_bytes.store(r.copied_bytes, Ordering::Relaxed);
        c.copy_ns.store(r.copy_ns, Ordering::Relaxed);
        c.scan_ns.store(r.scan_ns, Ordering::Relaxed);
        let read = match r.read {
            RingRead::Direct => 0,
            RingRead::Cached => 1,
            RingRead::Verify => 2,
        };
        c.read.store(read, Ordering::Relaxed);
        c.read_cached.store(u8::from(r.cached), Ordering::Relaxed);
        c.cached_bytes.store(r.cached_bytes, Ordering::Relaxed);
        c.fallbacks.store(u64::from(r.fallbacks), Ordering::Relaxed);
        c.inv_ns.store(r.inv_ns, Ordering::Relaxed);
        c.inv_max_ns.store(r.inv_max_ns, Ordering::Relaxed);
        c.maps.store(u64::from(r.maps), Ordering::Relaxed);
        c.mapped_bytes.store(r.mapped_bytes, Ordering::Relaxed);
        c.verify_ns.store(r.verify_ns, Ordering::Relaxed);
        c.mismatches
            .store(u64::from(r.mismatches), Ordering::Relaxed);
        for (a, v) in c.layout.iter().zip(r.layout.words()) {
            a.store(v, Ordering::Relaxed);
        }
    }
}

/// Why an access unit that reached the engine did not go into a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Skip {
    /// Recording is off or there is no card.
    NotRecording,
    /// No rear camera is on the cable (or that is not decided yet).
    RearNotRecorded,
    /// No clip set is open, or the stream has no file in it yet: it starts at its next key
    /// frame (the start, a resume, a rear camera that came back).
    #[default]
    NoFile,
    /// The GOP gate at the card writer's budget.
    WriterDrop,
    /// New parameter sets closed the file: this key frame and what follows until the stream
    /// joins the next clip set.
    ParamsRotate,
    /// After a stream fault, until the stream joins the next clip set.
    Fault,
    /// A card error: a file that did not open, a fragment that could not be queued.
    WriteError,
}

impl Skip {
    /// How many reasons there are.
    pub const N: usize = 7;

    /// All of them, in counter order.
    pub const ALL: [Skip; Self::N] = [
        Skip::NotRecording,
        Skip::RearNotRecorded,
        Skip::NoFile,
        Skip::WriterDrop,
        Skip::ParamsRotate,
        Skip::Fault,
        Skip::WriteError,
    ];

    /// The name status and the log use.
    pub fn name(self) -> &'static str {
        match self {
            Self::NotRecording => "not_recording",
            Self::RearNotRecorded => "rear_not_recorded",
            Self::NoFile => "no_file",
            Self::WriterDrop => "writer",
            Self::ParamsRotate => "params_rotate",
            Self::Fault => "fault",
            Self::WriteError => "write_error",
        }
    }

    /// Whether frames skipped for this are a loss (the stream was being recorded) and not a
    /// time with nothing to record.
    pub fn is_loss(self) -> bool {
        !matches!(
            self,
            Self::NotRecording | Self::RearNotRecorded | Self::NoFile
        )
    }
}

/// One stream's ledger at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Row {
    /// Taken from the source.
    pub fed: u64,
    /// Dropped by the GOP gate at the engine queue.
    pub queue_drops: u64,
    /// Frames of a rear camera that is not recorded, discarded at a full queue.
    pub unrecorded: u64,
    /// The same kept in the feed (`engine_batch_ms`): the engine never saw them.
    pub kept: u64,
    /// Taken from the queue by the engine.
    pub received: u64,
    /// Not put into a clip, by [`Skip`].
    pub skipped: [u64; Skip::N],
    /// Put into a clip's pending fragment.
    pub admitted: u64,
    /// In fragments not cut yet.
    pub pending: u64,
    /// In fragments handed to the card writer.
    pub submitted: u64,
    /// In fragments lost before the writer got them (a journal record that failed, a file
    /// given up with samples pending).
    pub clip_lost: u64,
    /// In fragments whose write returned.
    pub written: u64,
    /// In fragments whose write failed, or that were skipped after their file failed.
    pub write_failed: u64,
    /// Parameter-set changes seen (each closes the stream's file).
    pub params_changed: u64,
}

impl Row {
    /// What `skipped` holds for `why`.
    pub fn skipped(&self, why: Skip) -> u64 {
        self.skipped[why as usize]
    }

    /// In the engine queue, or in the feed thread's hands on the way there.
    pub fn in_queue(&self) -> u64 {
        self.fed
            .saturating_sub(self.queue_drops + self.unrecorded + self.kept + self.received)
    }

    /// In the card writer's queue.
    pub fn in_writer(&self) -> u64 {
        self.submitted
            .saturating_sub(self.written + self.write_failed)
    }

    /// On the way to the card: engine queue, pending fragment, writer queue.
    pub fn in_flight(&self) -> u64 {
        self.in_queue() + self.pending + self.in_writer()
    }

    /// Not recorded by design: nothing was being recorded for this stream then.
    pub fn not_recorded(&self) -> u64 {
        self.unrecorded
            + self.kept
            + Skip::ALL
                .iter()
                .filter(|s| !s.is_loss())
                .map(|&s| self.skipped(s))
                .sum::<u64>()
    }

    /// Dropped or failed while the stream was being recorded: the named losses.
    pub fn dropped(&self) -> u64 {
        self.queue_drops
            + self.clip_lost
            + self.write_failed
            + Skip::ALL
                .iter()
                .filter(|s| s.is_loss())
                .map(|&s| self.skipped(s))
                .sum::<u64>()
    }

    /// Access units no counter explains: `fed - written - in flight - not recorded -
    /// dropped`. Not 0: a path that loses frames without counting them, or counts twice.
    pub fn unaccounted(&self) -> i64 {
        self.fed as i64
            - (self.written + self.in_flight() + self.not_recorded() + self.dropped()) as i64
    }

    /// Frames lost: the named losses and the unexplained ones.
    pub fn lost(&self) -> u64 {
        self.dropped() + self.unaccounted().unsigned_abs()
    }

    /// The named losses that are not zero, as `30 queue, 60 writer`.
    fn loss_text(&self) -> String {
        let mut parts = Vec::new();
        let mut add = |n: u64, what: &str| {
            if n > 0 {
                parts.push(format!("{n} {what}"));
            }
        };
        add(self.queue_drops, "queue");
        for s in Skip::ALL.iter().filter(|s| s.is_loss()) {
            add(self.skipped(*s), s.name());
        }
        add(self.clip_lost, "clip_lost");
        add(self.write_failed, "write_failed");
        parts.join(", ")
    }

    /// `a - b` for every counter that only grows; what is in flight is `a`'s.
    pub fn since(&self, b: &Row) -> Row {
        let d = |x: u64, y: u64| x.saturating_sub(y);
        Row {
            fed: d(self.fed, b.fed),
            queue_drops: d(self.queue_drops, b.queue_drops),
            unrecorded: d(self.unrecorded, b.unrecorded),
            kept: d(self.kept, b.kept),
            received: d(self.received, b.received),
            skipped: std::array::from_fn(|i| d(self.skipped[i], b.skipped[i])),
            admitted: d(self.admitted, b.admitted),
            pending: self.pending,
            submitted: d(self.submitted, b.submitted),
            clip_lost: d(self.clip_lost, b.clip_lost),
            written: d(self.written, b.written),
            write_failed: d(self.write_failed, b.write_failed),
            params_changed: d(self.params_changed, b.params_changed),
        }
    }

    /// JSON for status (`pipeline.ledger.streams.<stream>`): the equation's terms, and with
    /// `detail` where the access units are and why each one that is not in a file is not
    /// (`not_recorded_by`, `dropped_by`).
    pub fn json(&self, detail: bool) -> Value {
        let mut v = json!({
            "fed": self.fed,
            "written": self.written,
            "in_flight": self.in_flight(),
            "not_recorded": self.not_recorded(),
            "dropped": self.dropped(),
            "unaccounted": self.unaccounted(),
        });
        if !detail {
            return v;
        }
        let by = |loss: bool| -> serde_json::Map<String, Value> {
            Skip::ALL
                .iter()
                .filter(|s| s.is_loss() == loss)
                .map(|&s| (s.name().to_owned(), json!(self.skipped(s))))
                .collect()
        };
        let mut not_recorded = by(false);
        not_recorded.insert("queue_full".into(), json!(self.unrecorded));
        not_recorded.insert("kept_in_feed".into(), json!(self.kept));
        let mut dropped = by(true);
        dropped.insert("queue".into(), json!(self.queue_drops));
        dropped.insert("clip_lost".into(), json!(self.clip_lost));
        dropped.insert("write_failed".into(), json!(self.write_failed));
        for (k, d) in [
            ("received", json!(self.received)),
            ("admitted", json!(self.admitted)),
            (
                "in_flight_at",
                json!({"queue": self.in_queue(), "fragment": self.pending,
                       "writer": self.in_writer()}),
            ),
            ("not_recorded_by", Value::Object(not_recorded)),
            ("dropped_by", Value::Object(dropped)),
            ("lost", json!(self.lost())),
            ("params_changed", json!(self.params_changed)),
        ] {
            v[k] = d;
        }
        v
    }
}

/// What the continuity checks found for one stream since the last ledger line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gaps {
    /// Frames the encoder left out before the feed ([`FeedSnap::encoder_missing`]).
    pub encoder: u64,
    /// Gaps in the presentation times of what went into the files.
    pub file: u64,
    /// Those of them between two clips.
    pub seam: u64,
}

/// What a ledger line is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    /// Per video stream, by [`crate::pipeline::slot`]: the ledger since the start, and the
    /// row at the last line. `None`: the stream is not configured.
    pub streams: [Option<(Row, Row)>; AUDIO_SLOT],
    /// Per video stream: the continuity checks since the last line.
    pub gaps: [Gaps; AUDIO_SLOT],
    /// Whether those gaps can be judged: not while the frame rate was lowered (a heat step,
    /// parking) at any time since the last line.
    pub judge_gaps: bool,
    /// Audio frames fed, dropped at the queue, and received by the engine, since the start.
    pub audio: (u64, u64, u64),
    /// At the stop: nothing may be left in a fragment or in the writer's queue.
    pub at_stop: bool,
    /// Frames the lines before this one reported lost.
    pub lost_before: u64,
}

impl Period {
    /// Frames lost since the last line: named losses, unexplained frames, frames the encoder
    /// left out (where that can be judged), and at the stop what is still in a fragment or
    /// in the writer's queue.
    pub fn lost(&self) -> u64 {
        let mut n = 0;
        for (i, s) in self.streams.iter().enumerate() {
            let Some((now, then)) = s else { continue };
            n += now.since(then).dropped() + now.unaccounted().unsigned_abs();
            if self.at_stop {
                n += now.pending + now.in_writer();
            }
            if self.judge_gaps {
                n += self.gaps[i].encoder;
            }
        }
        n
    }

    /// Whether nothing was lost since the last line and no gap showed in the files.
    pub fn ok(&self) -> bool {
        self.lost() == 0 && !(self.judge_gaps && self.gaps.iter().any(|g| g.file > 0))
    }

    /// The log line, without the `recorderd: ` in front: `frames ok uptime 150-180 s: …` or
    /// `frames LOST: uptime 150-180 s: …`. `span`: what it covers (`uptime 150-180 s`, `at
    /// stop, uptime 1795-1801 s`). Per stream the totals since the start, as the equation
    /// they must satisfy, then this period's losses by name. `None` when no stream has fed
    /// anything yet.
    pub fn line(&self, span: &str) -> Option<String> {
        if self.streams.iter().flatten().all(|(now, _)| now.fed == 0) {
            return None;
        }
        let mut parts = Vec::new();
        for (i, s) in self.streams.iter().enumerate() {
            let Some((now, then)) = s else { continue };
            let mut p = format!("{} {} fed = {} written", slot_name(i), now.fed, now.written);
            for (n, what) in [
                (now.in_flight(), "in flight"),
                (now.not_recorded(), "not recorded"),
                (now.dropped(), "dropped"),
            ] {
                if n > 0 {
                    p.push_str(&format!(" + {n} {what}"));
                }
            }
            let mut losses = now.since(then).loss_text();
            let u = now.unaccounted();
            if u != 0 {
                if !losses.is_empty() {
                    losses.push_str(", ");
                }
                losses.push_str(&format!("{u} unaccounted"));
            }
            if !losses.is_empty() {
                p.push_str(&format!(" (now: {losses})"));
            }
            if self.at_stop && now.pending + now.in_writer() > 0 {
                p.push_str(&format!(
                    " ({} never reached the card)",
                    now.pending + now.in_writer()
                ));
            }
            let g = self.gaps[i];
            if g.encoder > 0 || g.file > 0 {
                p.push_str(&format!(
                    " [{} left out by the encoder, {} gaps in the files, {} at a clip seam{}]",
                    g.encoder,
                    g.file,
                    g.seam,
                    if self.judge_gaps {
                        ""
                    } else {
                        "; frame rate lowered, not judged"
                    }
                ));
            }
            parts.push(p);
        }
        let (fed, dropped, received) = self.audio;
        if fed > 0 || received > 0 {
            parts.push(format!("audio {fed} fed, {dropped} dropped"));
        }
        Some(format!(
            "frames {} {span}: {}; lost since the start {}",
            if self.ok() { "ok" } else { "LOST:" },
            parts.join("; "),
            self.lost_before + self.lost()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `pipeline.feeds.<stream>.read`: the copy's counters as before, and how the source
    /// reads the ring. The whole comparison's time only where it was asked for.
    #[test]
    fn a_feed_publishes_how_its_source_reads_the_ring() {
        let c: &'static FeedCounters = Box::leak(Box::default());
        let mut probe = FeedProbe {
            slot: 0,
            c,
            clock: None,
            seq: SeqTrack::default(),
            pts: PtsSteps::new(30.0),
            retrying: false,
            idle: false,
        };
        // A source that says nothing about its ring (the simulation): the direct read.
        probe.took(1000, 100, None, true);
        let read = c.snapshot().json()["read"].clone();
        assert_eq!(
            (&read["mode"], &read["cached"], &read["fallbacks"]),
            (&json!("direct"), &json!(false), &json!(0))
        );
        assert!(read.get("verify_ms").is_none(), "{read}");
        let ring = RingStat {
            copied_bytes: 6_000_000,
            copy_ns: 20_000_000,
            scan_ns: 1_500_000,
            read: RingRead::Cached,
            cached: true,
            cached_bytes: 5_900_000,
            fallbacks: 2,
            inv_ns: 7_400_000,
            inv_max_ns: 912_345,
            maps: 31,
            mapped_bytes: 4_149_248,
            layout: LayoutStat {
                trusted: 900,
                checked: 67,
                scanned: 67,
                ..LayoutStat::default()
            },
            ..RingStat::default()
        };
        probe.took(34_333, 100, Some(ring), true);
        assert_eq!(
            c.snapshot().json()["layout"],
            json!({
                "mode": "trust", "trusted": 900, "checked": 67, "fallbacks": 0,
                "mismatches": 0, "scanning": false, "scanned": 67, "rebuilt": 0,
            })
        );
        assert_eq!(
            c.snapshot().json()["read"],
            json!({
                "copied_bytes": 6_000_000, "copy_ms": 20, "scan_ms": 1, "copy_mb_s": 300.0,
                "mode": "cached", "cached": true, "cached_bytes": 5_900_000, "fallbacks": 2,
                "inv_ms": 7, "inv_max_us": 912, "maps": 31, "mapped_bytes": 4_149_248,
                "mismatches": 0,
            })
        );
        // A source that gave the cached read up, as an error's ring says it; and `verify`.
        let ring = RingStat {
            read: RingRead::Verify,
            cached: false,
            fallbacks: 8,
            mapped_bytes: 0,
            verify_ns: 3_000_000,
            mismatches: 4,
            ..ring
        };
        probe.error(Some(ring));
        let read = c.snapshot().json()["read"].clone();
        assert_eq!(
            (
                &read["mode"],
                &read["cached"],
                &read["fallbacks"],
                &read["mapped_bytes"]
            ),
            (&json!("verify"), &json!(false), &json!(8), &json!(0))
        );
        assert_eq!(
            (&read["verify_ms"], &read["mismatches"]),
            (&json!(3), &json!(4))
        );
    }

    /// The microphone left unread (`mic_idle`): the state says so until the next frame, and
    /// the pause is neither a gap nor a new frame rate.
    #[test]
    fn a_pause_of_the_source_is_no_gap() {
        let c: &'static FeedCounters = Box::leak(Box::default());
        let mut probe = FeedProbe {
            slot: 0,
            c,
            clock: None,
            seq: SeqTrack::default(),
            pts: PtsSteps::new(0.0),
            retrying: false,
            idle: false,
        };
        let mut t = 0;
        for _ in 0..3 {
            for _ in 0..20 {
                t += 64_000;
                probe.took(t, 2048, None, true);
            }
            // (This probe did not come from `new`, which says `Running` at first.)
            assert_ne!(c.snapshot().state, FeedState::Idle);
            probe.paused();
            assert_eq!(c.snapshot().json()["state"], "idle");
            t += 60_000_000;
        }
        probe.took(t, 2048, None, true);
        assert_eq!(c.snapshot().state, FeedState::Running);
        let s = c.snapshot();
        assert_eq!((s.fed, s.pts.gaps, s.pts.missing), (61, 0, 0), "{s:?}");
        assert_eq!((s.pts.back, s.pts.rate_changes), (0, 0), "{s:?}");
    }

    /// A feed publishes what its source says of itself when it starts
    /// ([`FeedProbe::source`]): status names the read that was asked for, whether the
    /// mapping is there and the ring's size before the stream's first access unit, and for
    /// a stream that never delivers one. (It said `direct` and `false` until then, in a
    /// boot that read cached.)
    #[test]
    fn a_feed_publishes_its_source_s_read_before_the_first_access_unit() {
        let c: &'static FeedCounters = Box::leak(Box::default());
        let probe = FeedProbe {
            slot: 0,
            c,
            clock: None,
            seq: SeqTrack::default(),
            pts: PtsSteps::new(25.0),
            retrying: false,
            idle: false,
        };
        probe.source(&RingStat {
            capacity_bytes: 4_147_200,
            read: RingRead::Verify,
            cached: true,
            ..RingStat::default()
        });
        let s = c.snapshot().json();
        assert_eq!(
            (&s["fed"], &s["errors"], &s["ring"]["capacity_bytes"]),
            (&json!(0), &json!(0), &json!(4_147_200))
        );
        assert_eq!(
            s["read"],
            json!({
                "copied_bytes": 0, "copy_ms": 0, "scan_ms": 0, "copy_mb_s": 0.0,
                "mode": "verify", "cached": true, "cached_bytes": 0, "fallbacks": 0,
                "inv_ms": 0, "inv_max_us": 0, "maps": 0, "mapped_bytes": 0,
                "mismatches": 0, "verify_ms": 0,
            })
        );
        // Nothing was read: the frame numbers are not judged yet, and no step was seen.
        assert_eq!((&s["seq"], &s["pts"]["steps"]), (&Value::Null, &json!(0)));
        // A source told to read cached whose library has not the three functions.
        probe.source(&RingStat {
            read: RingRead::Cached,
            cached: false,
            ..RingStat::default()
        });
        let read = c.snapshot().json()["read"].clone();
        assert_eq!(
            (&read["mode"], &read["cached"]),
            (&json!("cached"), &json!(false))
        );
    }

    #[test]
    fn sequence_gaps_wrap_and_a_number_that_never_moves_is_unknown() {
        let mut s = SeqTrack::default();
        for n in [7u32, 8, 9, 12, 13] {
            s.note(n);
        }
        assert_eq!((s.gaps, s.missing, s.resets), (1, 2, 0));
        assert_eq!(s.known(), Some(true));
        // Across the wrap: 0xffff_fffe, 0xffff_ffff, 0, 1 are consecutive; 3 skips one.
        let mut w = SeqTrack::default();
        for n in [0xffff_fffeu32, 0xffff_ffff, 0, 1, 3] {
            w.note(n);
        }
        assert_eq!((w.gaps, w.missing, w.resets), (1, 1, 0));
        // A channel restart starts the numbers again: a reset, not 4 billion missing frames.
        w.note(0);
        assert_eq!((w.gaps, w.missing, w.resets), (1, 1, 1));
        // The camera's encoder may leave the number at 0: unknown, never "no gaps".
        let mut z = SeqTrack::default();
        for _ in 0..SeqTrack::SETTLE - 1 {
            z.note(0);
        }
        assert_eq!(z.known(), None);
        z.note(0);
        assert_eq!(z.known(), Some(false));
        assert_eq!((z.gaps, z.missing), (0, 0));
    }

    #[test]
    fn pts_steps_count_missing_frames_and_follow_a_new_frame_rate() {
        fn step(p: &mut PtsSteps, t: &mut u64, us: u64, seam: bool) {
            *t += us;
            p.note(*t, seam);
        }
        let mut p = PtsSteps::new(30.0);
        let mut t = 0u64;
        p.note(0, false);
        for _ in 0..10 {
            step(&mut p, &mut t, 33_333, false);
        }
        assert_eq!(p.counts.gaps, 0);
        // One frame left out, then three at a clip seam.
        step(&mut p, &mut t, 66_666, false);
        step(&mut p, &mut t, 33_333, false);
        step(&mut p, &mut t, 133_332, true);
        step(&mut p, &mut t, 33_333, false);
        assert_eq!(
            (p.counts.gaps, p.counts.missing, p.counts.seam_gaps),
            (2, 4, 1)
        );
        assert_eq!(p.counts.max_us, 133_332);
        // A heat step halves the frame rate: eight equal long steps are a new rate, no gaps.
        for _ in 0..20 {
            step(&mut p, &mut t, 66_666, false);
        }
        assert_eq!((p.counts.gaps, p.counts.rate_changes), (2, 1));
        assert_eq!(p.usual_us(), 66_666);
        // And back up.
        for _ in 0..20 {
            step(&mut p, &mut t, 33_333, false);
        }
        assert_eq!((p.counts.gaps, p.counts.rate_changes), (2, 2));
        // A time that does not advance is counted, not taken for a step.
        p.note(t, false);
        assert_eq!(p.counts.back, 1);
        // After a pause by design the next frame follows no other.
        p.reset();
        t += 5_000_000;
        p.note(t, false);
        step(&mut p, &mut t, 33_333, false);
        assert_eq!(p.counts.gaps, 2);
    }

    #[test]
    fn pts_steps_learn_the_rate_when_none_is_given() {
        let mut p = PtsSteps::new(0.0);
        for n in 0..40u64 {
            p.note(n * 40_000, false);
        }
        assert_eq!((p.usual_us(), p.counts.gaps), (40_000, 0));
        p.note(40 * 40_000 + 80_000, false);
        p.note(40 * 40_000 + 120_000, false);
        assert_eq!((p.counts.gaps, p.counts.missing), (1, 2));
    }

    #[test]
    fn histograms_give_the_bound_a_quantile_stays_under() {
        let h = Hist::new(CAPTURE_US);
        for _ in 0..98 {
            h.add(4_000);
        }
        h.add(18_000);
        h.add(730_000);
        let s = h.snapshot();
        assert_eq!((s.n, s.min_us, s.max_us), (100, 4_000, 730_000));
        assert_eq!(s.quantile_le_us(0.95), 5_000);
        assert_eq!(s.quantile_le_us(0.99), 20_000);
        assert_eq!(s.quantile_le_us(1.0), 730_000);
        let j = s.json(true);
        assert_eq!(j["le_ms"]["5"], 98);
        assert_eq!(j["le_ms"]["20"], 1);
        assert_eq!(j["le_ms"]["over"], 1);
        assert_eq!(j["p99_le_ms"], 20.0);
        // Without the buckets: the same figures, nothing else.
        let brief = s.json(false);
        assert!(brief.get("le_ms").is_none());
        assert_eq!(
            (&brief["n"], &brief["max_ms"]),
            (&json!(100), &json!(730.0))
        );
        assert_eq!(brief["p95_le_ms"], j["p95_le_ms"]);
        assert_eq!(Hist::new(CARD_US).snapshot().quantile_le_us(0.95), 0);
    }

    fn row() -> Row {
        // 1000 fed: 30 dropped at the queue, 2 in the queue; of the 968 the engine got, 12
        // came before the first file, 60 went at the writer budget and 896 into clips, of
        // which 25 wait in a fragment, 31 in the writer's queue and 840 are written.
        let mut skipped = [0; Skip::N];
        skipped[Skip::NoFile as usize] = 12;
        skipped[Skip::WriterDrop as usize] = 60;
        Row {
            fed: 1000,
            queue_drops: 30,
            received: 968,
            skipped,
            admitted: 896,
            pending: 25,
            submitted: 871,
            written: 840,
            ..Row::default()
        }
    }

    #[test]
    fn the_ledger_balances_with_queue_and_writer_drops() {
        let r = row();
        assert_eq!((r.in_queue(), r.in_writer()), (2, 31));
        assert_eq!(r.in_flight(), 58);
        assert_eq!((r.not_recorded(), r.dropped()), (12, 90));
        assert_eq!(r.unaccounted(), 0);
        assert_eq!(r.lost(), 90);
        assert_eq!(
            r.fed,
            r.written + r.in_flight() + r.not_recorded() + r.dropped()
        );
        // A frame that vanished between the engine and its clip shows as unaccounted.
        let mut bad = r;
        bad.admitted -= 1;
        bad.submitted -= 1;
        assert_eq!(bad.unaccounted(), 1);
        assert_eq!(bad.lost(), 91);
        // One counted twice shows too.
        let mut twice = r;
        twice.written += 1;
        twice.submitted += 1;
        assert_eq!(twice.unaccounted(), -1);
        // A rear camera that is not recorded loses nothing, whatever the queue did.
        let mut rear = Row {
            fed: 500,
            unrecorded: 20,
            received: 480,
            ..Row::default()
        };
        rear.skipped[Skip::RearNotRecorded as usize] = 480;
        assert_eq!(
            (rear.unaccounted(), rear.lost(), rear.not_recorded()),
            (0, 0, 500)
        );
        let j = r.json(true);
        assert_eq!(j["dropped_by"]["queue"], 30);
        assert_eq!(j["dropped_by"]["writer"], 60);
        assert_eq!(j["not_recorded_by"]["no_file"], 12);
        assert_eq!(j["in_flight_at"]["writer"], 31);
        // The short form is the equation's terms alone; the long form holds them too.
        let brief = r.json(false);
        assert_eq!(brief.as_object().unwrap().len(), 6);
        for k in [
            "fed",
            "written",
            "in_flight",
            "not_recorded",
            "dropped",
            "unaccounted",
        ] {
            assert_eq!(brief[k], j[k], "{k}");
        }
        assert_eq!(
            brief["fed"].as_u64().unwrap(),
            ["written", "in_flight", "not_recorded", "dropped"]
                .iter()
                .map(|k| brief[*k].as_u64().unwrap())
                .sum::<u64>()
        );
    }

    fn period(now: Row, then: Row) -> Period {
        let mut streams = [None; AUDIO_SLOT];
        streams[0] = Some((now, then));
        Period {
            streams,
            gaps: [Gaps::default(); AUDIO_SLOT],
            judge_gaps: true,
            audio: (1400, 0, 1400),
            at_stop: false,
            lost_before: 0,
        }
    }

    #[test]
    fn the_line_says_ok_or_lost_for_its_own_period() {
        // Nothing lost: only the start-up frames were not recorded.
        let mut clean = Row {
            fed: 900,
            received: 900,
            admitted: 888,
            pending: 28,
            submitted: 860,
            written: 860,
            ..Row::default()
        };
        clean.skipped[Skip::NoFile as usize] = 12;
        let p = period(clean, Row::default());
        assert!(p.ok());
        assert_eq!(
            p.line("uptime 0-30 s").unwrap(),
            "frames ok uptime 0-30 s: front-main 900 fed = 860 written + 28 in flight + 12 not recorded; audio 1400 fed, 0 dropped; lost since the start 0"
        );
        // Drops in this period.
        let p = period(row(), clean);
        assert!(!p.ok());
        assert_eq!(p.lost(), 90);
        let l = p.line("uptime 30-60 s").unwrap();
        assert!(
            l.starts_with("frames LOST: uptime 30-60 s: front-main 1000 fed = 840 written"),
            "{l}"
        );
        assert!(l.contains("(now: 30 queue, 60 writer)"), "{l}");
        assert!(l.ends_with("lost since the start 90"), "{l}");
        // The next period loses nothing: ok again, the total stays.
        let mut p = period(row(), row());
        p.lost_before = 90;
        assert!(p.ok());
        let l = p.line("uptime 60-90 s").unwrap();
        assert!(
            l.starts_with("frames ok uptime 60-90 s: ") && l.ends_with("start 90"),
            "{l}"
        );
        // Frames the encoder left out, or a gap in the files, are a loss too, unless the
        // frame rate was lowered meanwhile.
        let mut p = period(clean, clean);
        p.gaps[0] = Gaps {
            encoder: 2,
            file: 1,
            seam: 1,
        };
        assert!(!p.ok());
        assert!(
            p.line("x")
                .unwrap()
                .contains("[2 left out by the encoder, 1 gaps in the files, 1 at a clip seam]")
        );
        p.judge_gaps = false;
        assert!(p.ok());
        assert!(p.line("x").unwrap().contains("not judged"));
        // At the stop nothing may be left on the way to the card.
        let mut p = period(clean, clean);
        p.at_stop = true;
        assert!(!p.ok());
        assert!(
            p.line("at stop")
                .unwrap()
                .contains("(28 never reached the card)")
        );
        // Nothing fed yet: no line.
        assert_eq!(period(Row::default(), Row::default()).line("x"), None);
    }

    #[test]
    fn skip_reasons_are_losses_or_not() {
        let losses: Vec<&str> = Skip::ALL
            .iter()
            .filter(|s| s.is_loss())
            .map(|s| s.name())
            .collect();
        assert_eq!(losses, ["writer", "params_rotate", "fault", "write_error"]);
        for (i, s) in Skip::ALL.iter().enumerate() {
            assert_eq!(*s as usize, i);
        }
    }
}
