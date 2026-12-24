//! The rest reminder (`speedcam_rest_reminder`): after 90, 120 or 180 minutes of driving, "take
//! a break". Pure: when the car moved, on the caller's monotonic clock.
//!
//! Only fixes at driving speed count. A gap of up to [`PAUSE_S`] between two of them (a traffic
//! light, a tunnel, a jam) is driving too; a longer one is not; one of [`REST_S`] is a break and
//! starts the count again, whether the car stood in the open or under a roof without GPS. After
//! the first reminder it comes again every [`REPEAT_S`] of driving.
//!
//! The count lives in memory: a camera that is switched off starts again from zero.

use crate::engine::MIN_SPEED_MPS;

/// Standing (or no fix) this long still counts as driving.
pub const PAUSE_S: f64 = 120.0;
/// Standing (or no fix) this long is a break.
pub const REST_S: f64 = 15.0 * 60.0;
/// Driving time between reminders after the first.
pub const REPEAT_S: f64 = 30.0 * 60.0;
/// How long the screen shows the reminder.
pub const SHOW_S: f64 = 60.0;

#[derive(Debug, Default, Clone)]
pub struct Rest {
    /// Driving time that is due a reminder, seconds; `None`: off.
    after_s: Option<f64>,
    driven_s: f64,
    /// The last fix at driving speed.
    moved_at: Option<f64>,
    /// The fix before was at driving speed: one alone may be a GPS jump of a parked car.
    moving: bool,
    /// `driven_s` at the last reminder.
    said_at: Option<f64>,
    show_until: f64,
}

impl Rest {
    /// The setting, minutes (0: off). Keeps the time driven so far.
    pub fn set(&mut self, minutes: u16) {
        let after = (minutes > 0).then(|| f64::from(minutes) * 60.0);
        if after != self.after_s {
            self.after_s = after;
            self.said_at = None;
            self.show_until = 0.0;
        }
        if after.is_none() {
            *self = Rest::default();
        }
    }

    pub fn on(&self) -> bool {
        self.after_s.is_some()
    }

    /// One fix; true when the reminder is due now. `quiet`: a camera is ahead or something is
    /// being said, so it waits.
    pub fn fix(&mut self, t: f64, valid: bool, speed_mps: f64, quiet: bool) -> bool {
        let Some(after) = self.after_s else {
            return false;
        };
        if !(valid && speed_mps >= MIN_SPEED_MPS) {
            self.moving = false;
            return false;
        }
        let was = std::mem::replace(&mut self.moving, true);
        if !was {
            return false;
        }
        let gap = self.moved_at.map_or(0.0, |m| t - m);
        self.moved_at = Some(t);
        if gap >= REST_S {
            self.driven_s = 0.0;
            self.said_at = None;
            self.show_until = 0.0;
        } else if gap <= PAUSE_S {
            self.driven_s += gap;
        }
        let due = self.said_at.map_or(after, |s| s + REPEAT_S);
        if self.driven_s < due || quiet {
            return false;
        }
        self.said_at = Some(self.driven_s);
        self.show_until = t + SHOW_S;
        true
    }

    /// Minutes driven, while the screen should show the reminder.
    pub fn shown(&self, t: f64) -> Option<u32> {
        (t < self.show_until).then_some((self.driven_s / 60.0) as u32)
    }

    /// When the screen stops showing it.
    pub fn next_tick(&self, t: f64) -> Option<f64> {
        (t < self.show_until).then_some(self.show_until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixes at 2 Hz for `minutes` at `kmh`; the minutes (since `t`) a reminder came at.
    fn go(r: &mut Rest, t: &mut f64, minutes: f64, kmh: f64, valid: bool) -> Vec<f64> {
        let t0 = *t;
        let mut out = vec![];
        while *t < t0 + minutes * 60.0 {
            *t += 0.5;
            if r.fix(*t, valid, kmh / 3.6, false) {
                out.push(((*t - t0) / 60.0).round());
            }
        }
        out
    }

    fn after(minutes: u16) -> (Rest, f64) {
        let mut r = Rest::default();
        r.set(minutes);
        (r, 1000.0)
    }

    #[test]
    fn off_never_reminds() {
        let (mut r, mut t) = after(0);
        assert!(!r.on());
        assert!(go(&mut r, &mut t, 300.0, 80.0, true).is_empty());
    }

    #[test]
    fn after_the_time_then_every_half_hour() {
        let (mut r, mut t) = after(90);
        assert_eq!(go(&mut r, &mut t, 160.0, 80.0, true), [90.0, 120.0, 150.0]);
    }

    #[test]
    fn the_screen_shows_it_for_a_minute() {
        let (mut r, mut t) = after(90);
        while !r.fix(t, true, 20.0, false) {
            t += 0.5;
        }
        assert_eq!(r.shown(t), Some(90));
        assert_eq!(r.next_tick(t), Some(t + SHOW_S));
        assert_eq!(r.shown(t + SHOW_S), None);
    }

    #[test]
    fn short_stops_do_not_reset_and_long_ones_do() {
        // Lights (1 min) count as driving; a 10-minute stop does not, but keeps the count.
        let (mut r, mut t) = after(90);
        assert!(go(&mut r, &mut t, 40.0, 60.0, true).is_empty());
        go(&mut r, &mut t, 1.0, 0.0, true);
        assert!(go(&mut r, &mut t, 39.0, 60.0, true).is_empty());
        go(&mut r, &mut t, 10.0, 0.0, true);
        assert_eq!(go(&mut r, &mut t, 20.0, 60.0, true), [10.0]);
        // 15 minutes: from zero again.
        go(&mut r, &mut t, 15.0, 0.0, true);
        assert!(go(&mut r, &mut t, 89.0, 60.0, true).is_empty());
        assert_eq!(go(&mut r, &mut t, 2.0, 60.0, true), [1.0]);
    }

    #[test]
    fn a_garage_without_gps_is_a_break_and_a_tunnel_is_not() {
        let (mut r, mut t) = after(90);
        go(&mut r, &mut t, 80.0, 60.0, true);
        go(&mut r, &mut t, 1.5, 0.0, false);
        assert_eq!(go(&mut r, &mut t, 10.0, 60.0, true).len(), 1);
        go(&mut r, &mut t, 20.0, 0.0, false);
        assert!(go(&mut r, &mut t, 80.0, 60.0, true).is_empty());
    }

    #[test]
    fn a_parked_car_with_a_jumping_gps_does_not_drive() {
        let (mut r, mut t) = after(90);
        for i in 0..200_000 {
            t += 0.5;
            let kmh = if i % 40 == 0 { 30.0 } else { 0.0 };
            assert!(!r.fix(t, true, kmh / 3.6, false));
        }
        assert!(r.driven_s < 1.0);
    }

    #[test]
    fn it_waits_for_a_camera_alert_and_starts_over_with_a_new_setting() {
        let (mut r, mut t) = after(90);
        go(&mut r, &mut t, 89.9, 60.0, true);
        for _ in 0..60 {
            t += 0.5;
            assert!(!r.fix(t, true, 20.0, true));
        }
        t += 0.5;
        assert!(r.fix(t, true, 20.0, false));
        // 120 set at 90: due at 120.
        r.set(120);
        assert_eq!(go(&mut r, &mut t, 40.0, 60.0, true), [30.0]);
    }
}
