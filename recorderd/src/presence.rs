//! Rear camera presence (CAMERA-ISSUES R19): whether an analog camera is on the rear input.
//!
//! With no camera on the cable the TP9950 still hands VIF a uniform dark frame at 25 fps, so
//! arriving frames say nothing about the camera. Stock cardv asks the decoder instead (found in
//! its disassembly and the vendor `tp9950_MIPI.ko`, offline): `vifDetectTask` calls
//! `MI_SNR_GetAnadecSrcAttr(pad 1, plane 0, ..)` every 300 ms and reads the first word. The
//! driver's `pCus_BT656_GetSrcAttr` fills it from TP9950 register 0x01: **2** (connected) when
//! the video-loss bit 7 is clear and both lock bits 6 and 5 are set, **1** (disconnected) when
//! bit 7 is set or the locks are not there after three reads 40 ms apart, **0** when the I2C read
//! fails. cardv takes a 2 once five more reads 100 ms apart agree, and anything else at once.
//! Right after the bring-up the decoder has not locked yet: every car boot (rear connected)
//! logged 1 at that moment, as the bench did with no camera.
//!
//! recorderd polls the same word every [`POLL_EVERY`] on a thread of its own ([`spawn_poller`])
//! and the engine debounces it here:
//!
//! - **Connected** after [`PresenceConfig::connect_after_us`] of status 2.
//! - **Not connected** after [`PresenceConfig::disconnect_after_us`] of anything else, and not
//!   before [`PresenceConfig::first_decision_us`] of polling (the decoder's first lock).
//! - A guard against a status that never says 2 (not seen, but the car test is the only proof):
//!   a rear stream above [`PresenceConfig::picture_bytes_per_s`] is a picture, and a picture
//!   counts as connected whatever the status says. The no-camera frame encodes to about
//!   2.3 kB/s (bench run28: 39,684 bytes in 17.5 s of H.265).
//!
//! What the engine does with it: rear frames are recorded only while [`Presence::records`];
//! the rear clip closes when the camera goes, a new one starts when it comes back
//! (`Engine::rear_changed`). The pipeline is never touched (D18): VIF, DIVP and the encoder keep
//! running, so a camera plugged in is seen at once and the screen's preview chain stays as
//! built.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::Duration;

use crate::engine::Input;
use crate::hal::Clock;
use crate::runner::send_rear_read;

/// The decoder word for "connected" (cardv and the tp9950 driver).
pub const STATUS_CONNECTED: u32 = 2;

/// How often the poller asks the decoder.
pub const POLL_EVERY: Duration = Duration::from_millis(500);

/// The same prompt is not repeated within this time.
pub const PROMPT_EVERY_US: u64 = 60_000_000;

/// The decoder's status word, read once ([`spawn_poller`]).
pub trait RearSignal: Send {
    /// `MI_SNR_GetAnadecSrcAttr`'s first word (0 not ready, 1 no signal, 2 connected), or
    /// `None` when the call failed or the rear is not up (no observation).
    fn status(&mut self) -> Option<u32>;
}

/// Says voice prompts (`voice/catalog.toml` ids). Must not block: the engine calls it.
pub trait Prompter: Send {
    /// Plays the clip `id`.
    fn say(&mut self, id: &str);
}

/// Where the rear camera stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rear {
    /// No decision yet.
    Unknown,
    /// A camera on the cable.
    Connected,
    /// Nothing on the cable: nothing to record.
    NotConnected,
}

impl Rear {
    /// The name in the activity log and stderr.
    pub fn name(self) -> &'static str {
        match self {
            Rear::Unknown => "unknown",
            Rear::Connected => "connected",
            Rear::NotConnected => "not_connected",
        }
    }
}

/// Debounce times and the picture guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenceConfig {
    /// Status 2 held this long: connected (cardv: five reads over 0.5 s).
    pub connect_after_us: u64,
    /// Anything else held this long: not connected (a loose plug on a bumpy road is not a
    /// new clip set every time).
    pub disconnect_after_us: u64,
    /// No "not connected" before this much polling: the decoder's first lock after the
    /// bring-up.
    pub first_decision_us: u64,
    /// A rear stream above this (bytes per second) is a picture: connected whatever the
    /// status says. `u64::MAX` turns the guard off.
    pub picture_bytes_per_s: u64,
}

impl Default for PresenceConfig {
    fn default() -> Self {
        Self {
            connect_after_us: 1_000_000,
            disconnect_after_us: 2_000_000,
            first_decision_us: 5_000_000,
            picture_bytes_per_s: 16_000,
        }
    }
}

/// A decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// Before.
    pub from: Rear,
    /// Now.
    pub to: Rear,
    /// The status word of the deciding sample.
    pub status: u32,
    /// The rear main stream since the sample before, bytes per second.
    pub bytes_per_s: u64,
    /// Connected by the picture guard, not by the status.
    pub by_picture: bool,
}

/// The debouncer. Fed by the engine: [`Presence::note_bytes`] for every rear main access unit,
/// [`Presence::sample`] for every status read.
#[derive(Debug, Clone)]
pub struct Presence {
    cfg: PresenceConfig,
    state: Rear,
    /// First status read.
    first_us: Option<u64>,
    /// The current run of observations: connected or not, since when.
    run: Option<(bool, u64)>,
    bytes: u64,
    last_sample_us: Option<u64>,
    /// When each prompt last played.
    prompted: [Option<u64>; 2],
}

impl Default for Presence {
    fn default() -> Self {
        Self::new(PresenceConfig::default())
    }
}

impl Presence {
    /// Unknown, nothing polled yet.
    pub fn new(cfg: PresenceConfig) -> Self {
        Self {
            cfg,
            state: Rear::Unknown,
            first_us: None,
            run: None,
            bytes: 0,
            last_sample_us: None,
            prompted: [None; 2],
        }
    }

    /// The configuration.
    pub fn config(&self) -> PresenceConfig {
        self.cfg
    }

    /// The decision.
    pub fn state(&self) -> Rear {
        self.state
    }

    /// Rear frames go to clips: connected, or no status has come at all (no poller: the
    /// simulation, a run without the decoder call). While the first decision is pending they
    /// do not: before its lock the decoder sends only its no-signal frame.
    pub fn records(&self) -> bool {
        match self.state {
            Rear::Connected => true,
            Rear::NotConnected => false,
            Rear::Unknown => self.first_us.is_none(),
        }
    }

    /// Nothing is on the cable, and the last read gives no reason to expect a camera soon:
    /// neither its status nor the picture guard has begun to speak for one.
    pub fn absent(&self) -> bool {
        self.state == Rear::NotConnected && !matches!(self.run, Some((true, _)))
    }

    /// Counts a rear main access unit, or the bytes of several (for the picture guard).
    pub fn note_bytes(&mut self, n: usize) {
        self.bytes = self.bytes.saturating_add(n as u64);
    }

    /// One status read at `now_us` (`None`: the call failed). Returns the decision when it
    /// changes.
    pub fn sample(&mut self, now_us: u64, status: Option<u32>) -> Option<Change> {
        let bytes_per_s = match self.last_sample_us {
            Some(t) if now_us > t => self.bytes.saturating_mul(1_000_000) / (now_us - t),
            _ => 0,
        };
        self.last_sample_us = Some(now_us);
        self.bytes = 0;
        // A failed read breaks the run: a decision needs reads in a row.
        let Some(status) = status else {
            self.run = None;
            return None;
        };
        let first = *self.first_us.get_or_insert(now_us);
        let picture = bytes_per_s >= self.cfg.picture_bytes_per_s;
        let connected = status == STATUS_CONNECTED || picture;
        let since = match self.run {
            Some((c, t)) if c == connected => t,
            _ => {
                self.run = Some((connected, now_us));
                now_us
            }
        };
        let held = now_us.saturating_sub(since);
        let to = if connected {
            (self.state != Rear::Connected && held >= self.cfg.connect_after_us)
                .then_some(Rear::Connected)
        } else {
            (self.state != Rear::NotConnected
                && held >= self.cfg.disconnect_after_us
                && now_us.saturating_sub(first) >= self.cfg.first_decision_us)
                .then_some(Rear::NotConnected)
        }?;
        let from = std::mem::replace(&mut self.state, to);
        Some(Change {
            from,
            to,
            status,
            bytes_per_s,
            by_picture: connected && status != STATUS_CONNECTED,
        })
    }

    /// The prompt for a change, if one is due: `rear_lost` when a connected camera goes,
    /// `rear_back` when it comes back; nothing for the first decision after the start (a
    /// camera that was never there is not news), and the same prompt at most once in
    /// [`PROMPT_EVERY_US`].
    pub fn prompt(&mut self, c: &Change, now_us: u64) -> Option<&'static str> {
        let (slot, id) = match (c.from, c.to) {
            (Rear::Connected, Rear::NotConnected) => (0, "rear_lost"),
            (Rear::NotConnected, Rear::Connected) => (1, "rear_back"),
            _ => return None,
        };
        if self.prompted[slot].is_some_and(|t| now_us.saturating_sub(t) < PROMPT_EVERY_US) {
            return None;
        }
        self.prompted[slot] = Some(now_us);
        Some(id)
    }
}

/// Polls `signal` every [`POLL_EVERY`] and sends each read to the engine queue as
/// [`Input::RearSignal`], until `stop` is set or the queue closes. A light thread: one I2C
/// register read in the sensor driver per poll.
pub fn spawn_poller(
    mut signal: Box<dyn RearSignal>,
    tx: SyncSender<Input>,
    clock: Arc<dyn Clock>,
    stop: &'static AtomicBool,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("rear-presence".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let status = signal.status();
                // At once: a camera that is back is recorded from this read on.
                if !send_rear_read(&tx, clock.mono_us(), status) {
                    return;
                }
                std::thread::sleep(POLL_EVERY);
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;

    /// Feeds `status` every 500 ms from `from_ms` to `to_ms` (exclusive) with `bytes_per_s`
    /// of rear stream, and returns the changes with their times.
    fn feed(
        p: &mut Presence,
        from_ms: u64,
        to_ms: u64,
        status: Option<u32>,
        bytes_per_s: u64,
    ) -> Vec<(u64, Change)> {
        let mut out = Vec::new();
        let mut t = from_ms;
        while t < to_ms {
            p.note_bytes((bytes_per_s / 2) as usize);
            if let Some(c) = p.sample(t * 1000, status) {
                out.push((t, c));
            }
            t += 500;
        }
        out
    }

    const DARK: u64 = 2_300;
    const PICTURE: u64 = 300_000;

    #[test]
    fn records_until_the_first_status_then_waits_for_a_decision() {
        let mut p = Presence::default();
        assert!(p.records(), "no poller: the rear records as before");
        // A failed call is no observation.
        assert_eq!(p.sample(0, None), None);
        assert!(p.records());
        assert_eq!(p.sample(500_000, Some(1)), None);
        assert!(
            !p.records(),
            "deciding: the no-signal frame is not recorded"
        );
        assert_eq!(p.state(), Rear::Unknown);
    }

    #[test]
    fn a_camera_at_boot_is_connected_after_its_lock_and_one_second() {
        let mut p = Presence::default();
        // Not locked for the first 1.5 s (status 1, the boot-time read of every car boot).
        assert!(feed(&mut p, 0, 1500, Some(1), DARK).is_empty());
        let ch = feed(&mut p, 1500, 4000, Some(2), PICTURE);
        assert_eq!(ch.len(), 1, "{ch:?}");
        assert_eq!(ch[0].0, 2500, "1 s of status 2");
        assert_eq!(ch[0].1.from, Rear::Unknown);
        assert_eq!(ch[0].1.to, Rear::Connected);
        assert!(!ch[0].1.by_picture);
        assert!(p.records());
        // No prompt for the first decision.
        assert_eq!(p.prompt(&ch[0].1, 2_500_000), None);
    }

    #[test]
    fn no_camera_at_boot_is_not_connected_after_five_seconds_without_a_prompt() {
        let mut p = Presence::default();
        let ch = feed(&mut p, 0, 10_000, Some(1), DARK);
        assert_eq!(ch.len(), 1, "{ch:?}");
        assert_eq!(ch[0].0, 5000);
        assert_eq!(ch[0].1.to, Rear::NotConnected);
        assert!(!p.records());
        assert_eq!(p.prompt(&ch[0].1, 5 * S), None);
        // Status 0 (the decoder did not answer) is not a camera either.
        let mut p = Presence::default();
        assert_eq!(feed(&mut p, 0, 10_000, Some(0), 0).len(), 1);
        assert_eq!(p.state(), Rear::NotConnected);
    }

    #[test]
    fn unplugged_after_two_seconds_and_back_after_one_with_prompts() {
        let mut p = Presence::default();
        feed(&mut p, 0, 3000, Some(2), PICTURE);
        assert_eq!(p.state(), Rear::Connected);
        // A one-second glitch changes nothing.
        assert!(feed(&mut p, 3000, 4000, Some(1), DARK).is_empty());
        assert!(feed(&mut p, 4000, 6000, Some(2), PICTURE).is_empty());
        // Unplugged at 6 s: not connected at 8 s.
        let ch = feed(&mut p, 6000, 20_000, Some(1), DARK);
        assert_eq!(ch.len(), 1, "{ch:?}");
        assert_eq!(ch[0].0, 8000);
        assert_eq!(
            (ch[0].1.from, ch[0].1.to, ch[0].1.status),
            (Rear::Connected, Rear::NotConnected, 1)
        );
        assert_eq!(p.prompt(&ch[0].1, 8 * S), Some("rear_lost"));
        // Plugged in at 20 s: connected at 21 s.
        let ch = feed(&mut p, 20_000, 30_000, Some(2), PICTURE);
        assert_eq!(ch.len(), 1, "{ch:?}");
        assert_eq!(ch[0].0, 21_000);
        assert_eq!(p.prompt(&ch[0].1, 21 * S), Some("rear_back"));
    }

    #[test]
    fn a_flapping_plug_prompts_each_way_at_most_once_a_minute() {
        let mut p = Presence::default();
        feed(&mut p, 0, 3000, Some(2), PICTURE);
        let mut said = Vec::new();
        let mut t = 3000;
        // Seven cycles of 5 s unplugged, 5 s plugged in.
        for _ in 0..7 {
            for (at, c) in feed(&mut p, t, t + 5000, Some(1), DARK)
                .into_iter()
                .chain(feed(&mut p, t + 5000, t + 10_000, Some(2), PICTURE))
            {
                if let Some(id) = p.prompt(&c, at * 1000) {
                    said.push((at, id));
                }
            }
            t += 10_000;
        }
        assert_eq!(p.state(), Rear::Connected);
        assert_eq!(
            said,
            [
                (5000, "rear_lost"),
                (9000, "rear_back"),
                (65_000, "rear_lost"),
                (69_000, "rear_back")
            ]
        );
    }

    #[test]
    fn a_picture_keeps_the_rear_connected_whatever_the_status() {
        // The status never says 2 (the case the car test has to rule out): the picture
        // guard records the rear anyway.
        let mut p = Presence::default();
        let ch = feed(&mut p, 0, 3000, Some(1), PICTURE);
        assert_eq!(ch.len(), 1);
        assert_eq!(ch[0].1.to, Rear::Connected);
        assert!(ch[0].1.by_picture);
        assert!(feed(&mut p, 3000, 30_000, Some(1), PICTURE).is_empty());
        // Unplugged: the stream drops to the dark frame's rate.
        let ch = feed(&mut p, 30_000, 40_000, Some(1), DARK);
        assert_eq!(ch.len(), 1);
        assert_eq!(ch[0].1.to, Rear::NotConnected);
        // With the guard off the status alone decides.
        let mut p = Presence::new(PresenceConfig {
            picture_bytes_per_s: u64::MAX,
            ..PresenceConfig::default()
        });
        feed(&mut p, 0, 10_000, Some(1), PICTURE);
        assert_eq!(p.state(), Rear::NotConnected);
    }

    #[test]
    fn failed_reads_decide_nothing_and_break_the_run() {
        let mut p = Presence::default();
        feed(&mut p, 0, 3000, Some(2), PICTURE);
        // A rear restart: calls fail for 10 s. Still connected.
        assert!(feed(&mut p, 3000, 13_000, None, 0).is_empty());
        assert_eq!(p.state(), Rear::Connected);
        // One "no signal" between failures never adds up to two seconds.
        for k in 0..10u64 {
            let t = 13_000 + k * 1000;
            assert!(feed(&mut p, t, t + 500, Some(1), DARK).is_empty());
            assert!(feed(&mut p, t + 500, t + 1000, None, 0).is_empty());
        }
        assert_eq!(p.state(), Rear::Connected);
    }
}
