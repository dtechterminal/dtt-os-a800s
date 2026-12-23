//! A synthetic burn-in load: what the overlay CPU budget (README "Burn-in", 2 % of one core
//! for every burn-in thread together) is held to. `hw-test --osd-load worst|idle` plays it
//! on the camera and measures the threads; the budget test in [`super::rgn`] plays it on
//! the host through a stand-in MI_RGN and counts the work.
//!
//! The script runs in [`STEP`]s, the GNSS rate of 10 Hz:
//!
//! - `worst`: every element of the stamp on, on both cameras; the speed sweeps 0–299 km/h and
//!   back, [`SWEEP_KMH`] a fix, so every fix changes it; a whole frame (clock, position)
//!   every 10th step, the position moving as at that speed; a lap session on the performance
//!   card, whose lap clock, delta and speed change with every sample.
//! - `idle`: the car parked, the stamp only: the clock once a second, nothing else.
//!
//! The speed goes to the burn-in as the engine sends it ([`crate::engine`]): a whole frame
//! once a second, between them only a speed that reads differently. The card comes from
//! perfd-style feed lines ([`Script::feed_line`]) through [`crate::perfcard::Tracker`], so on
//! the camera the `perf-feed` thread does its real work too.

use std::time::Duration;

use serde_json::{Value, json};

use crate::hal::{Background, BurnIn, DateStyle, OverlayFrame};

/// One fix.
pub const STEP: Duration = Duration::from_millis(100);
/// The worst case's speed change per fix.
pub const SWEEP_KMH: f64 = 3.0;

/// Which load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Load {
    /// Everything on and changing at the GNSS rate.
    Worst,
    /// The stamp only, parked.
    Idle,
}

impl std::str::FromStr for Load {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "worst" => Ok(Self::Worst),
            "idle" => Ok(Self::Idle),
            _ => Err(format!("--osd-load: worst or idle, not {s:?}")),
        }
    }
}

/// The load, step by step.
#[derive(Debug, Clone, Copy)]
pub struct Script {
    pub load: Load,
}

impl Script {
    /// The burn-in settings: every stamp element; the card only in the worst case.
    pub fn burnin(&self) -> BurnIn {
        BurnIn {
            logo: true,
            datetime: true,
            speed: true,
            gps: true,
            background: Background::Translucent,
            date: DateStyle::Text,
            time_12h: false,
            mph: false,
            performance: self.load == Load::Worst,
        }
    }

    /// Speed at step `k`, km/h: a triangle 0 → 299 → 0 in the worst case, 0 when idle.
    pub fn kmh(&self, k: u64) -> f64 {
        match self.load {
            Load::Idle => 0.0,
            Load::Worst => {
                let up = (299.0 / SWEEP_KMH).ceil() as u64;
                let i = k % (2 * up);
                let v = if i < up { i } else { 2 * up - i };
                (v as f64 * SWEEP_KMH).min(299.0)
            }
        }
    }

    /// Whether step `k` sends a whole frame (once a second) rather than only the speed.
    pub fn whole(k: u64) -> bool {
        k.is_multiple_of(10)
    }

    /// The frame at step `k`.
    pub fn frame(&self, k: u64) -> OverlayFrame {
        // 21 Dec 2026, 18:24:36 local, a second every 10 steps.
        let local_s = 1_797_877_476 + (k / 10) as i64;
        // Northward at the step's speed (a degree of latitude is 111 km).
        let north_deg = match self.load {
            Load::Idle => 0.0,
            Load::Worst => (0..k).map(|i| self.kmh(i)).sum::<f64>() / 36_000.0 / 111.0,
        };
        OverlayFrame {
            burnin: self.burnin(),
            local_s: Some(local_s),
            speed_mps: Some(self.kmh(k) / 3.6),
            position: Some((12.971_94 + north_deg, 77.593_69)),
        }
    }

    /// perfd's feed line at step `k`: the lap session's state first, then one sample a
    /// step (`None` when idle: no card).
    pub fn feed_line(&self, k: u64) -> Option<Value> {
        if self.load == Load::Idle {
            return None;
        }
        if k == 0 {
            return Some(json!({"type": "state", "data": {"performance": {
                "state": "idle",
                "lap": {"state": "timing", "last_lap_s": 91.42, "best_lap_s": 90.97}}}}));
        }
        let t = k as f64 * STEP.as_secs_f64();
        Some(json!({"type": "sample", "data": {
            "time": "2026-12-21T12:54:36.000Z", "valid": true,
            "speed_mps": self.kmh(k) / 3.6, "rate_hz": 10.0,
            "max_speed_mps": 0.0, "avg_speed_mps": 0.0,
            "trip_distance_m": 0.0, "trip_time_s": 0.0,
            "lap": {"lap": 3, "elapsed_s": 12.0 + t + 0.004, "distance_m": 300.0 + 40.0 * t,
                    "delta_s": 0.8 * (t / 7.0).sin()}}}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perfcard::Tracker;

    #[test]
    fn worst_changes_the_speed_with_every_fix() {
        let s = Script { load: Load::Worst };
        let texts: Vec<String> = (0..400)
            .map(|k| s.burnin().speed_text(s.frame(k).speed_mps))
            .collect();
        assert!(texts.windows(2).all(|w| w[0] != w[1]));
        assert_eq!(texts.iter().map(|t| t.len()).max(), Some(3));
        assert!(texts.iter().any(|t| t == "0") && texts.iter().any(|t| t == "297"));
        // The position moves every second.
        assert_ne!(s.frame(10).position, s.frame(20).position);
    }

    #[test]
    fn worst_shows_a_lap_card_that_changes_with_every_sample() {
        let s = Script { load: Load::Worst };
        let mut tr = Tracker::default();
        let mut last = None;
        for k in 0..50 {
            tr.on_line(&s.feed_line(k).expect("line"), k as f64 / 10.0);
            if k == 0 {
                continue;
            }
            let c = tr.card(k as f64 / 10.0, false).expect("a card");
            assert_eq!(c.title, "LAP 3");
            assert!(c.delta.is_some());
            assert_eq!(c.rows.len(), 2);
            let fast = (c.speed.clone(), c.timer.clone());
            assert_ne!(last.as_ref(), Some(&fast));
            last = Some(fast);
        }
    }

    #[test]
    fn idle_is_the_stamp_alone() {
        let s = Script { load: Load::Idle };
        assert!(!s.burnin().performance);
        assert!(s.feed_line(0).is_none());
        assert_eq!(s.frame(3).speed_mps, s.frame(4).speed_mps);
        assert_eq!(s.frame(0).position, s.frame(30).position);
        assert_ne!(s.frame(0).local_s, s.frame(10).local_s);
    }
}
