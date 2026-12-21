//! Dropping access units without breaking reference chains, and the counters that make drops
//! and stalls visible (status `pipeline`, the "dropped …" log line). Where every access unit
//! went, drops included, is the frame ledger's ([`crate::ledger`]).
//!
//! Media can be dropped at two places, both GOP-aligned by [`GopGate`]:
//! - **queue**: a feed thread finds the engine queue over its byte budget or full
//!   ([`crate::runner`]); the engine thread itself is behind.
//! - **writer**: the engine finds the card writer's queue over its budget ([`crate::writer`]);
//!   the card is behind. Live view still gets these access units: they are dropped from the
//!   files only.
//!
//! The rule (no B-frames, so decode order is presentation order): a GOP is kept as a
//! *prefix*. Once an access unit of a stream is dropped, every later one is dropped until the
//! next key frame that fits. A key frame is never dropped while later frames of its GOP are
//! kept: dropping it drops the whole GOP. So a file or a live viewer only ever gets frames whose
//! references it also got (CAMERA-ISSUES R20: per-AU drops left 239 "Could not find ref"
//! errors in a rear clip and froze Android Auto's live picture).
//!
//! Low-resolution streams are dropped first: their budget is half the main streams'.

use std::sync::atomic::{AtomicU64, Ordering};

use dtt_core::media::Camera;
use serde_json::{Value, json};

use crate::hal::{StreamId, StreamKind};

/// What the gate decided for one access unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Pass it on.
    Keep,
    /// Drop it. `new_gop`: the first drop of a GOP (or a dropped key frame, a whole GOP).
    Drop {
        /// This drop starts a dropped GOP.
        new_gop: bool,
    },
}

/// Per-stream GOP-aligned dropping (see the module docs).
#[derive(Debug, Default, Clone)]
pub struct GopGate {
    dropping: bool,
}

impl GopGate {
    /// Decides for one access unit. `room`: whether the queue can take it now.
    pub fn admit(&mut self, key: bool, room: bool) -> Verdict {
        if key {
            if room {
                self.dropping = false;
                Verdict::Keep
            } else {
                // The whole GOP this key frame starts is lost.
                self.dropping = true;
                Verdict::Drop { new_gop: true }
            }
        } else if self.dropping {
            Verdict::Drop { new_gop: false }
        } else if room {
            Verdict::Keep
        } else {
            self.dropping = true;
            Verdict::Drop { new_gop: true }
        }
    }

    /// Dropping until the next key frame.
    pub fn dropping(&self) -> bool {
        self.dropping
    }
}

/// Counter slots: front main, front low, rear main, rear low, audio.
pub const SLOTS: usize = 5;
/// Slot of the audio track.
pub const AUDIO_SLOT: usize = 4;

/// Counter slot of a video stream.
pub fn slot(s: StreamId) -> usize {
    match (s.camera, s.kind) {
        (Camera::Front, StreamKind::Main) => 0,
        (Camera::Front, StreamKind::Low) => 1,
        (Camera::Rear, StreamKind::Main) => 2,
        (Camera::Rear, StreamKind::Low) => 3,
    }
}

/// The video streams in slot order.
pub const VIDEO_STREAMS: [StreamId; AUDIO_SLOT] = [
    StreamId::FRONT_MAIN,
    StreamId::FRONT_LOW,
    StreamId::REAR_MAIN,
    StreamId::REAR_LOW,
];

/// Name of a counter slot as logs and status use it.
pub fn slot_name(i: usize) -> &'static str {
    ["front-main", "front-low", "rear-main", "rear-low", "audio"][i.min(SLOTS - 1)]
}

/// Feed slots: the counter slots, then the feeds that are not media (GPS, G-sensor, PMU).
/// Every feed thread has one; its source's errors are counted under it
/// ([`crate::ledger::feed_failures`]).
pub const FEED_SLOTS: usize = SLOTS + 3;
/// Feed slot of the GPS feed.
pub const GPS_SLOT: usize = SLOTS;
/// Feed slot of the G-sensor feed.
pub const MOTION_SLOT: usize = SLOTS + 1;
/// Feed slot of the PMU feed.
pub const PMU_SLOT: usize = SLOTS + 2;

/// Name of a feed slot as logs and status use it: a counter slot's ([`slot_name`]), then
/// `gps`, `motion` and `pmu`.
pub fn feed_slot_name(i: usize) -> &'static str {
    if i < SLOTS {
        slot_name(i)
    } else {
        ["gps", "motion", "pmu"][(i - SLOTS).min(FEED_SLOTS - SLOTS - 1)]
    }
}

/// Most characters of a source's error text a feed passes on.
pub const FEED_ERROR_CHARS: usize = 120;

/// The feed-error part of the pipeline report:
/// `feed errors: 3 rear-main (MI_VENC_GetStream failed: 0xa0022008), 1 gps`; `None` when no
/// feed met a failure. `delta`: the failures of the period per feed slot; `last`: the newest
/// error text the engine has from each feed (a failed release has none: the feed got its
/// access unit).
pub fn feed_errors_text(
    delta: &[u64; FEED_SLOTS],
    last: &[Option<String>; FEED_SLOTS],
) -> Option<String> {
    let parts: Vec<String> = delta
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| match &last[i] {
            Some(e) => format!("{n} {} ({e})", feed_slot_name(i)),
            None => format!("{n} {}", feed_slot_name(i)),
        })
        .collect();
    (!parts.is_empty()).then(|| format!("feed errors: {}", parts.join(", ")))
}

/// Dropped access units and GOPs per slot.
#[derive(Debug, Default)]
pub struct DropCounters {
    aus: [AtomicU64; SLOTS],
    gops: [AtomicU64; SLOTS],
}

impl DropCounters {
    /// New, all zero.
    pub const fn new() -> Self {
        Self {
            aus: [const { AtomicU64::new(0) }; SLOTS],
            gops: [const { AtomicU64::new(0) }; SLOTS],
        }
    }

    /// Counts a drop the gate decided.
    pub fn count(&self, slot: usize, v: Verdict) {
        if let Verdict::Drop { new_gop } = v {
            self.aus[slot].fetch_add(1, Ordering::Relaxed);
            if new_gop {
                self.gops[slot].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// `(aus, gops)` per slot.
    pub fn snapshot(&self) -> [(u64, u64); SLOTS] {
        std::array::from_fn(|i| {
            (
                self.aus[i].load(Ordering::Relaxed),
                self.gops[i].load(Ordering::Relaxed),
            )
        })
    }
}

/// `(aus, gops)` per slot, as [`DropCounters::snapshot`] gives them.
pub type DropSnapshot = [(u64, u64); SLOTS];

/// Drops at the engine queue (feed threads; process-wide, like the queue).
pub static QUEUE_DROPS: DropCounters = DropCounters::new();

/// The slowest operation of a period: `(milliseconds, what)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Slowest {
    /// Duration, milliseconds.
    pub ms: f64,
    /// What it was (`tick/status`, `video/close_writer`, `write rear-main`, …).
    pub what: String,
}

impl Slowest {
    /// Keeps the longer of the two.
    pub fn note(&mut self, ms: f64, what: &str) {
        if ms > self.ms {
            self.ms = ms;
            self.what = what.to_owned();
        }
    }

    /// JSON for status.
    pub fn json(&self) -> Value {
        json!({"ms": (self.ms * 10.0).round() / 10.0, "in": self.what})
    }
}

/// What the plan allows one step of the engine, milliseconds ([`StepTimes::over_20_ms`]).
pub const STEP_BUDGET_MS: f64 = 20.0;

/// One named step of the engine: how often it ran and how long it took.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StepTimes {
    /// Times it ran.
    pub n: u64,
    /// All of them together, milliseconds.
    pub total_ms: f64,
    /// The longest, milliseconds.
    pub max_ms: f64,
    /// How many took 5 ms or more.
    pub over_5_ms: u64,
    /// How many took [`STEP_BUDGET_MS`] or more.
    pub over_20_ms: u64,
}

/// The engine's named steps since the start (`pipeline.engine.steps`, with the detail).
/// [`Slowest`] names one step, the one in the slowest input; this keeps every step's own
/// longest run, so a step can be held to a budget whatever else took longer.
#[derive(Debug, Default)]
pub struct Steps(Vec<(&'static str, StepTimes)>);

impl Steps {
    /// One run of the step `name`. There are about ten names, so the list is searched.
    pub fn note(&mut self, name: &'static str, ms: f64) {
        let i = match self.0.iter().position(|(n, _)| *n == name) {
            Some(i) => i,
            None => {
                self.0.push((name, StepTimes::default()));
                self.0.len() - 1
            }
        };
        let s = &mut self.0[i].1;
        s.n += 1;
        s.total_ms += ms;
        s.max_ms = s.max_ms.max(ms);
        s.over_5_ms += u64::from(ms >= 5.0);
        s.over_20_ms += u64::from(ms >= STEP_BUDGET_MS);
    }

    /// A step's times (all zero if it never ran).
    pub fn get(&self, name: &str) -> StepTimes {
        self.0
            .iter()
            .find(|(n, _)| *n == name)
            .map_or_else(StepTimes::default, |(_, s)| *s)
    }

    /// JSON for status: per step `n`, `mean_ms`, `max_ms`, `over_5_ms` and `over_20_ms`
    /// (a space in a step's name is `_` here).
    pub fn json(&self) -> Value {
        let round = |ms: f64| (ms * 1000.0).round() / 1000.0;
        let steps: serde_json::Map<String, Value> = self
            .0
            .iter()
            .map(|(name, s)| {
                let v = json!({
                    "n": s.n,
                    "mean_ms": round(s.total_ms / s.n.max(1) as f64),
                    "max_ms": round(s.max_ms),
                    "over_5_ms": s.over_5_ms,
                    "over_20_ms": s.over_20_ms,
                });
                (name.replace(' ', "_"), v)
            })
            .collect();
        Value::Object(steps)
    }
}

/// Frames a closed clip got against what its duration implies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameCount {
    /// Video samples written.
    pub written: u64,
    /// Samples the clip's span holds at its usual frame interval.
    pub expected: u64,
    /// Gaps longer than 2.5 frame intervals.
    pub gaps: u64,
    /// Longest gap, milliseconds.
    pub longest_gap_ms: u64,
}

impl FrameCount {
    /// From the presentation times' intervals (µs) of a file. The usual interval is the
    /// median, so a heat step's lower frame rate is not taken for missing frames.
    pub fn from_intervals(intervals: &[u32]) -> Self {
        let written = intervals.len() as u64 + 1;
        if intervals.is_empty() {
            return Self {
                written,
                expected: written,
                ..Self::default()
            };
        }
        let mut sorted = intervals.to_vec();
        sorted.sort_unstable();
        let median = u64::from(sorted[sorted.len() / 2].max(1));
        let span: u64 = intervals.iter().map(|&d| u64::from(d)).sum();
        let expected = ((span as f64 / median as f64).round() as u64 + 1).max(written);
        let long: Vec<u64> = intervals
            .iter()
            .map(|&d| u64::from(d))
            .filter(|&d| d * 2 > median * 5)
            .collect();
        Self {
            written,
            expected,
            gaps: long.len() as u64,
            longest_gap_ms: long.iter().max().map_or(0, |d| d / 1000),
        }
    }

    /// Frames missing.
    pub fn missing(&self) -> u64 {
        self.expected.saturating_sub(self.written)
    }

    /// JSON for status.
    pub fn json(&self) -> Value {
        json!({"written": self.written, "expected": self.expected, "gaps": self.gaps,
               "longest_gap_ms": self.longest_gap_ms})
    }
}

/// Drop counters as status JSON: per slot `{queue_aus, queue_gops, writer_aus, writer_gops}`.
pub fn drops_json(queue: &[(u64, u64); SLOTS], writer: &[(u64, u64); SLOTS]) -> Value {
    let mut m = serde_json::Map::new();
    for i in 0..SLOTS {
        let (q, w) = (queue[i], writer[i]);
        m.insert(
            slot_name(i).replace('-', "_"),
            json!({"queue_aus": q.0, "queue_gops": q.1, "writer_aus": w.0, "writer_gops": w.1}),
        );
    }
    Value::Object(m)
}

/// The text of the drop report: `dropped 120 rear-main AUs (4 GOPs) at the queue, …`; `None`
/// when nothing was dropped.
pub fn drops_text(
    queue_delta: &[(u64, u64); SLOTS],
    writer_delta: &[(u64, u64); SLOTS],
) -> Option<String> {
    let mut parts = Vec::new();
    for (site, d) in [("queue", queue_delta), ("card writer", writer_delta)] {
        for (i, &(aus, gops)) in d.iter().enumerate() {
            if aus == 0 {
                continue;
            }
            let unit = if i == AUDIO_SLOT { "frames" } else { "AUs" };
            let g = if i == AUDIO_SLOT {
                String::new()
            } else {
                format!(" ({gops} GOP{})", if gops == 1 { "" } else { "s" })
            };
            parts.push(format!("{aus} {} {unit}{g} at the {site}", slot_name(i)));
        }
    }
    (!parts.is_empty()).then(|| format!("dropped {}", parts.join(", ")))
}

/// `a - b` per slot.
pub fn delta(a: &[(u64, u64); SLOTS], b: &[(u64, u64); SLOTS]) -> [(u64, u64); SLOTS] {
    std::array::from_fn(|i| (a[i].0.saturating_sub(b[i].0), a[i].1.saturating_sub(b[i].1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_step_keeps_its_own_times() {
        let mut s = Steps::default();
        for ms in [0.2, 4.999, 5.0, 31.5] {
            s.note("fragment", ms);
        }
        s.note("activity log", 20.0);
        let f = s.get("fragment");
        assert_eq!((f.n, f.max_ms, f.over_5_ms, f.over_20_ms), (4, 31.5, 2, 1));
        assert!((f.total_ms - 41.699).abs() < 1e-9);
        assert_eq!(s.get("cut"), StepTimes::default());
        let j = s.json();
        assert_eq!(
            j["fragment"],
            json!({"n": 4, "mean_ms": 10.425, "max_ms": 31.5, "over_5_ms": 2, "over_20_ms": 1})
        );
        assert_eq!(j["activity_log"]["over_20_ms"], 1);
        assert_eq!(j.as_object().unwrap().len(), 2);
    }

    #[test]
    fn a_gop_is_kept_as_a_prefix() {
        let mut g = GopGate::default();
        // GOP 1: key + 2 kept, then no room: the rest of the GOP goes even with room again.
        let room = [true, true, true, false, true, true];
        let got: Vec<Verdict> = room
            .iter()
            .enumerate()
            .map(|(i, &r)| g.admit(i == 0, r))
            .collect();
        assert_eq!(&got[..3], &[Verdict::Keep; 3]);
        assert_eq!(got[3], Verdict::Drop { new_gop: true });
        assert_eq!(&got[4..], &[Verdict::Drop { new_gop: false }; 2]);
        // A key frame without room: its whole GOP goes, counted as a new GOP.
        assert_eq!(g.admit(true, false), Verdict::Drop { new_gop: true });
        assert_eq!(g.admit(false, true), Verdict::Drop { new_gop: false });
        // The next key frame with room starts again.
        assert_eq!(g.admit(true, true), Verdict::Keep);
        assert_eq!(g.admit(false, true), Verdict::Keep);
    }

    #[test]
    fn video_streams_are_in_slot_order() {
        for (i, s) in VIDEO_STREAMS.iter().enumerate() {
            assert_eq!(slot(*s), i);
            assert_eq!(slot_name(i), s.name());
        }
    }

    #[test]
    fn feed_slots_have_names_and_their_errors_a_report() {
        let names: Vec<&str> = (0..FEED_SLOTS).map(feed_slot_name).collect();
        assert_eq!(
            names,
            [
                "front-main",
                "front-low",
                "rear-main",
                "rear-low",
                "audio",
                "gps",
                "motion",
                "pmu"
            ]
        );
        assert_eq!(feed_slot_name(GPS_SLOT), "gps");
        assert_eq!(feed_slot_name(MOTION_SLOT), "motion");
        assert_eq!(feed_slot_name(PMU_SLOT), "pmu");
        let mut delta = [0; FEED_SLOTS];
        let mut last: [Option<String>; FEED_SLOTS] = Default::default();
        assert!(feed_errors_text(&delta, &last).is_none());
        // A text without a failure in the period says nothing.
        last[2] = Some("MI_VENC_GetStream failed: 0xa0022008".into());
        assert!(feed_errors_text(&delta, &last).is_none());
        delta[2] = 3;
        delta[GPS_SLOT] = 1;
        assert_eq!(
            feed_errors_text(&delta, &last).unwrap(),
            "feed errors: 3 rear-main (MI_VENC_GetStream failed: 0xa0022008), 1 gps"
        );
    }

    #[test]
    fn frame_counts_find_the_gaps() {
        // 25 fps, 10 frames, then a 1 s hole, then 5 frames.
        let mut iv = vec![40_000u32; 9];
        iv.push(1_000_000);
        iv.extend([40_000; 4]);
        let c = FrameCount::from_intervals(&iv);
        assert_eq!(c.written, 15);
        assert_eq!(c.expected, 15 + 24);
        assert_eq!(c.missing(), 24);
        assert_eq!((c.gaps, c.longest_gap_ms), (1, 1000));
        // Complete: nothing missing.
        let c = FrameCount::from_intervals(&[33_333; 59]);
        assert_eq!((c.written, c.missing(), c.gaps), (60, 0, 0));
    }

    #[test]
    fn the_report_names_streams_and_gops() {
        let mut q = [(0, 0); SLOTS];
        q[2] = (120, 4);
        let mut w = [(0, 0); SLOTS];
        w[1] = (30, 1);
        assert_eq!(
            drops_text(&q, &w).unwrap(),
            "dropped 120 rear-main AUs (4 GOPs) at the queue, 30 front-low AUs (1 GOP) at the card writer"
        );
        assert!(drops_text(&[(0, 0); SLOTS], &[(0, 0); SLOTS]).is_none());
    }
}
