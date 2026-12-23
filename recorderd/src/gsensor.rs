//! G-sensor event detection.
//!
//! Gravity is tracked with a slow low-pass filter; the event signal is the magnitude of the
//! acceleration minus that gravity estimate, so mounting angle and slopes do not matter. An
//! event starts when the signal exceeds the threshold of the current mode (driving or
//! parking), its peak is taken over the following `peak_window`, and a cooldown stops one
//! impact from producing several events.
//!
//! The thresholds are settings (`gsensor_sensitivity`, `gsensor_parking_sensitivity`). The
//! numbers behind the levels are first guesses until Phase 0/2 data from the real sensor
//! (SC7A20 or MC3413/MC3416 behind `comGsnr.ko`) and real drives are available.

use crate::hal::MotionSample;

/// Sensitivity level of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sensitivity {
    /// No events.
    Off,
    /// Least sensitive.
    Low,
    /// Default.
    Mid,
    /// Most sensitive.
    High,
}

impl Sensitivity {
    /// Setting value.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Mid => "mid",
            Self::High => "high",
        }
    }

    /// From a setting value.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => Self::Off,
            "low" => Self::Low,
            "mid" => Self::Mid,
            "high" => Self::High,
            _ => return None,
        })
    }

    /// Threshold in g (dynamic acceleration) while driving.
    pub fn driving_g(self) -> Option<f32> {
        match self {
            Self::Off => None,
            Self::Low => Some(2.0),
            Self::Mid => Some(1.5),
            Self::High => Some(1.0),
        }
    }

    /// Threshold in g while parked (a knock on a parked car is much weaker).
    pub fn parking_g(self) -> Option<f32> {
        match self {
            Self::Off => None,
            Self::Low => Some(0.8),
            Self::Mid => Some(0.5),
            Self::High => Some(0.3),
        }
    }
}

/// A detected impact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Impact {
    /// When the threshold was first exceeded.
    pub at_us: u64,
    /// Peak dynamic acceleration (g) within the peak window.
    pub g_peak: f32,
    /// Detected in parking mode.
    pub parking: bool,
}

/// The detector.
#[derive(Debug, Clone)]
pub struct Detector {
    gravity: Option<[f32; 3]>,
    last_us: Option<u64>,
    /// Active threshold (g); `None` = off.
    pub threshold_g: Option<f32>,
    /// Parking mode.
    pub parking: bool,
    open: Option<Impact>,
    cooldown_until: u64,
    /// Gravity low-pass time constant.
    pub gravity_tau_us: u64,
    /// Peak window after the trigger.
    pub peak_window_us: u64,
    /// No new event this long after one.
    pub cooldown_us: u64,
    /// Latest raw reading.
    pub last_g: [f32; 3],
    /// The reading with the largest dynamic part since [`Detector::take_log_sample`].
    log_peak: Option<([f32; 3], f32)>,
}

impl Detector {
    /// A detector with the given threshold.
    pub fn new(threshold_g: Option<f32>) -> Self {
        Self {
            gravity: None,
            last_us: None,
            threshold_g,
            parking: false,
            open: None,
            cooldown_until: 0,
            gravity_tau_us: 2_000_000,
            peak_window_us: 300_000,
            cooldown_us: 5_000_000,
            last_g: [0.0; 3],
            log_peak: None,
        }
    }

    /// The GPS log's a1–a3 for the second just ended: the reading with the largest dynamic
    /// acceleration since the last call (so a short impact between two log lines shows), or
    /// the latest reading.
    pub fn take_log_sample(&mut self) -> [f32; 3] {
        self.log_peak.take().map_or(self.last_g, |(a, _)| a)
    }

    /// Whether an impact has begun and its peak window is still open: one of the next readings
    /// reports it.
    pub fn in_impact(&self) -> bool {
        self.open.is_some()
    }

    /// Feeds one reading. Returns an impact once its peak window has passed.
    pub fn push(&mut self, s: &MotionSample) -> Option<Impact> {
        self.last_g = s.accel_g;
        let a = s.accel_g;
        let g = match self.gravity {
            None => {
                self.gravity = Some(a);
                self.last_us = Some(s.mono_us);
                return None;
            }
            Some(g) => g,
        };
        let dt = s.mono_us.saturating_sub(self.last_us.unwrap_or(s.mono_us)) as f32;
        self.last_us = Some(s.mono_us);
        let dynamic =
            ((a[0] - g[0]).powi(2) + (a[1] - g[1]).powi(2) + (a[2] - g[2]).powi(2)).sqrt();
        if self.log_peak.is_none_or(|(_, d)| dynamic > d) {
            self.log_peak = Some((a, dynamic));
        }
        let mut out = None;
        if let Some(open) = &mut self.open {
            if s.mono_us <= open.at_us + self.peak_window_us {
                open.g_peak = open.g_peak.max(dynamic);
            } else {
                out = self.open.take();
            }
        }
        let triggered = self.open.is_some();
        if !triggered
            && out.is_none()
            && s.mono_us >= self.cooldown_until
            && let Some(th) = self.threshold_g
            && dynamic >= th
        {
            self.open = Some(Impact {
                at_us: s.mono_us,
                g_peak: dynamic,
                parking: self.parking,
            });
            self.cooldown_until = s.mono_us + self.cooldown_us;
        }
        // Gravity follows slowly, and not during an impact.
        if self.open.is_none() {
            let k = (dt / self.gravity_tau_us as f32).clamp(0.0, 1.0);
            self.gravity = Some([
                g[0] + (a[0] - g[0]) * k,
                g[1] + (a[1] - g[1]) * k,
                g[2] + (a[2] - g[2]) * k,
            ]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t_ms: u64, z: f32, x: f32) -> MotionSample {
        MotionSample {
            mono_us: t_ms * 1000,
            accel_g: [x, 0.0, z],
            gyro_dps: None,
        }
    }

    #[test]
    fn detects_one_event_per_impact_with_peak() {
        let mut d = Detector::new(Sensitivity::Mid.driving_g());
        let mut events = Vec::new();
        for i in 0..1000u64 {
            // 100 Hz, gravity on z, an impact on x at 5.0 s lasting 50 ms peaking at 3 g.
            let x = match i {
                500 => 1.6,
                501 => 3.0,
                502..=504 => 2.0,
                _ => 0.02 * ((i % 7) as f32 - 3.0) / 3.0,
            };
            if let Some(e) = d.push(&s(i * 10, 1.0, x)) {
                events.push(e);
            }
        }
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].at_us, 5_000_000);
        assert!(
            (events[0].g_peak - 3.0).abs() < 0.05,
            "{}",
            events[0].g_peak
        );
    }

    #[test]
    fn slow_tilt_is_not_an_event_and_off_is_off() {
        let mut d = Detector::new(Sensitivity::High.driving_g());
        for i in 0..3000u64 {
            // Tilting 90° over 30 s.
            let a = (i as f32 / 3000.0) * std::f32::consts::FRAC_PI_2;
            assert!(d.push(&s(i * 10, a.cos(), a.sin())).is_none());
        }
        let mut off = Detector::new(Sensitivity::Off.driving_g());
        assert!(off.push(&s(0, 1.0, 0.0)).is_none());
        assert!(off.push(&s(10, 1.0, 5.0)).is_none());
        assert!(off.push(&s(500, 1.0, 0.0)).is_none());
    }
}
