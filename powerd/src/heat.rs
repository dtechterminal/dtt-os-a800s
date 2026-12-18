//! Heat steps (API.md §5.2 `thermal`): thresholds, hysteresis, actions.
//!
//! Thresholds are proposals on the battery thermistor (NTC) that the stock firmware also uses
//! (research §Heat; `docs/research/picture-quality.md` §5), to calibrate from the Phase 0 curves.
//! The chip sensor (`TEMP_R`) is reported but does not drive steps until Phase 0 shows its
//! format and units.
//!
//! D18: the rear camera never turns off on its own, so no step produces `rear_off`. Heat is
//! handled by lowering bitrate and frame rate on both channels (recorderd keys its encoder
//! settings on `step`; `fps_reduced` asks for the lowest rates).

use serde::{Deserialize, Serialize};

/// Thresholds and timing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HeatConfig {
    /// NTC (°C) at which steps 1, 2 and 3 start.
    pub ntc_steps_c: [f64; 3],
    /// Chip (°C) at which steps 1, 2 and 3 start; `None` until Phase 0 confirms `TEMP_R`.
    pub soc_steps_c: Option<[f64; 3]>,
    /// A step is left only below its threshold minus this.
    pub hysteresis_c: f64,
    /// Consecutive samples above a threshold before the step rises.
    pub rise_samples: u32,
    /// Seconds below the lower threshold before the step falls.
    pub fall_s: u64,
    /// Software heat shutdown: NTC above this for more than `shutdown_samples` samples
    /// (the stock rule: above 84 for more than 10 checks, about 11 s).
    pub shutdown_c: f64,
    /// See `shutdown_c`.
    pub shutdown_samples: u32,
}

impl Default for HeatConfig {
    fn default() -> HeatConfig {
        HeatConfig {
            ntc_steps_c: [70.0, 76.0, 81.0],
            soc_steps_c: None,
            hysteresis_c: 3.0,
            rise_samples: 5,
            fall_s: 60,
            shutdown_c: 84.0,
            shutdown_samples: 10,
        }
    }
}

/// Step names, API.md §5.2.
pub const STEP_NAMES: [&str; 4] = ["normal", "warm", "hot", "critical"];

/// Every action name powerd may publish. D18: `rear_off` is not one of them.
pub const ACTIONS: [&str; 5] = [
    "screen_dim",
    "live_off",
    "downloads_paused",
    "fps_reduced",
    "shutdown_pending",
];

/// Actions for a step (cumulative). Step 2 matches `contracts/vectors/events.json`.
pub fn actions(step: u8, shutdown_pending: bool) -> Vec<&'static str> {
    let mut a = Vec::new();
    if step >= 1 {
        a.push("screen_dim");
    }
    if step >= 2 {
        a.push("live_off");
        a.push("downloads_paused");
    }
    if step >= 3 {
        a.push("fps_reduced");
    }
    if shutdown_pending {
        a.push("shutdown_pending");
    }
    a
}

/// The heat state machine. Feed it one sample per second.
#[derive(Clone, Debug)]
pub struct Heat {
    cfg: HeatConfig,
    step: u8,
    above: u32,
    below_since: Option<u64>,
    over_shutdown: u32,
    /// Last chip reading.
    pub soc_c: Option<f64>,
    /// Last NTC reading.
    pub ntc_c: Option<f64>,
}

fn level(v: Option<f64>, t: Option<&[f64; 3]>, offset: f64) -> u8 {
    match (v, t) {
        (Some(v), Some(t)) => t.iter().filter(|x| v >= **x - offset).count() as u8,
        _ => 0,
    }
}

impl Heat {
    /// Starts at step 0.
    pub fn new(cfg: HeatConfig) -> Heat {
        Heat {
            cfg,
            step: 0,
            above: 0,
            below_since: None,
            over_shutdown: 0,
            soc_c: None,
            ntc_c: None,
        }
    }

    /// Current step.
    pub fn step(&self) -> u8 {
        self.step
    }

    /// True once the NTC has been above the shutdown limit long enough.
    pub fn shutdown_due(&self) -> bool {
        self.over_shutdown > self.cfg.shutdown_samples
    }

    /// One sample at `now_s`. A failed read is `None` and keeps the last value. Returns the
    /// new step if it changed.
    pub fn sample(&mut self, now_s: u64, ntc: Option<f64>, soc: Option<f64>) -> Option<u8> {
        if ntc.is_some() {
            self.ntc_c = ntc;
        }
        if soc.is_some() {
            self.soc_c = soc;
        }
        match ntc {
            Some(v) if v > self.cfg.shutdown_c => self.over_shutdown += 1,
            Some(_) => self.over_shutdown = 0,
            None => {}
        }
        let soc_t = self.cfg.soc_steps_c.as_ref();
        let up =
            level(self.ntc_c, Some(&self.cfg.ntc_steps_c), 0.0).max(level(self.soc_c, soc_t, 0.0));
        let down = level(
            self.ntc_c,
            Some(&self.cfg.ntc_steps_c),
            self.cfg.hysteresis_c,
        )
        .max(level(self.soc_c, soc_t, self.cfg.hysteresis_c));
        let prev = self.step;
        if up > self.step {
            self.below_since = None;
            self.above += 1;
            if self.above >= self.cfg.rise_samples {
                self.step = up;
                self.above = 0;
            }
        } else {
            self.above = 0;
            if down < self.step {
                let since = *self.below_since.get_or_insert(now_s);
                if now_s.saturating_sub(since) >= self.cfg.fall_s {
                    self.step = down;
                    self.below_since = None;
                }
            } else {
                self.below_since = None;
            }
        }
        (self.step != prev).then_some(self.step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(h: &mut Heat, t0: u64, secs: u64, ntc: f64) -> Vec<u8> {
        (t0..t0 + secs)
            .filter_map(|t| h.sample(t, Some(ntc), None))
            .collect()
    }

    #[test]
    fn rises_after_confirmation_and_can_jump() {
        let mut h = Heat::new(HeatConfig::default());
        assert!(run(&mut h, 0, 4, 77.0).is_empty());
        assert_eq!(run(&mut h, 4, 1, 77.0), vec![2]);
    }

    #[test]
    fn falls_only_after_hysteresis_and_dwell() {
        let mut h = Heat::new(HeatConfig::default());
        run(&mut h, 0, 10, 72.0);
        assert_eq!(h.step(), 1);
        assert!(
            run(&mut h, 10, 120, 68.0).is_empty(),
            "68 is inside the 3 °C band"
        );
        assert!(run(&mut h, 130, 59, 66.0).is_empty());
        assert_eq!(run(&mut h, 189, 2, 66.0), vec![0]);
    }

    #[test]
    fn shutdown_matches_stock_rule() {
        let mut h = Heat::new(HeatConfig::default());
        run(&mut h, 0, 10, 85.0);
        assert!(!h.shutdown_due(), "10 checks above 84 is not yet enough");
        run(&mut h, 10, 1, 85.0);
        assert!(h.shutdown_due());
        run(&mut h, 11, 1, 84.0);
        assert!(!h.shutdown_due());
    }

    #[test]
    fn step_two_actions_match_contract_vector() {
        assert_eq!(
            actions(2, false),
            vec!["screen_dim", "live_off", "downloads_paused"]
        );
    }

    #[test]
    fn d18_no_step_turns_the_rear_camera_off() {
        for step in 0..=3 {
            for sd in [false, true] {
                assert!(!actions(step, sd).contains(&"rear_off"), "step {step}");
            }
        }
        assert!(!ACTIONS.contains(&"rear_off"));
    }

    #[test]
    fn failed_reads_keep_the_step() {
        let mut h = Heat::new(HeatConfig::default());
        run(&mut h, 0, 10, 79.0);
        for t in 10..200 {
            assert_eq!(h.sample(t, None, None), None);
        }
        assert_eq!(h.step(), 2);
    }
}
