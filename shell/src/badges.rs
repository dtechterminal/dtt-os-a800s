//! The badge over the driving views, from speedcamd's feed (speedcam/README.md): the speed
//! camera ahead (`dots::speedcam_badge`), the same in red with the limit as a road sign while the
//! car is too fast for it, or, with no camera ahead, the rest reminder.

use crate::assets::Font;
use crate::dots::{self, BADGE_H, GROUND, REC, WORDS, baseline, rect, run_at, width};
use crate::gfx::Rect;
use crate::i18n::{places, tr};
use crate::model::{SpeedUnit, Speedcam};
use crate::widget::{Kind, Widget};

/// What the badge says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    /// A camera this many metres ahead.
    Camera(u32),
    /// The same, and the car is over its limit (in the display's unit).
    TooFast { distance_m: u32, limit: u32 },
    /// The rest reminder.
    Rest,
}

const SIGN: i32 = 80;

/// The rest reminder's words, in the style they fit in.
fn rest() -> (Font, String) {
    let p = places::BADGE_REST;
    dots::fitted(p.fonts, tr("TAKE A BREAK"), p.room)
}

impl Badge {
    /// The badge for speedcamd's section, if any. A camera goes before the rest reminder.
    pub fn of(s: &Speedcam, unit: SpeedUnit) -> Option<Badge> {
        match s.alert.as_ref().filter(|_| s.enabled) {
            Some(a) => Some(match a.limit_kmh.filter(|_| a.over) {
                Some(kmh) => Badge::TooFast {
                    distance_m: a.distance_m,
                    limit: match unit {
                        SpeedUnit::Kmh => kmh,
                        SpeedUnit::Mph => (f64::from(kmh) / 1.609_344).round() as u32,
                    },
                },
                None => Badge::Camera(a.distance_m),
            }),
            None => s.rest_min.map(|_| Badge::Rest),
        }
    }

    pub fn w(self) -> i32 {
        match self {
            Badge::Camera(d) => dots::speedcam_badge_w(d),
            Badge::TooFast { distance_m, .. } => dots::speedcam_badge_w(distance_m) + SIGN + 8,
            Badge::Rest => {
                let (font, s) = rest();
                32 + width(font, &s) + 32
            }
        }
    }

    /// Draws it with its left edge at `x`, top at `y` ([`BADGE_H`] high).
    pub fn draw(self, out: &mut Vec<Widget>, x: i32, y: i32) {
        let text = |out: &mut Vec<Widget>, x: i32, s: &str| {
            let base = baseline(Font::Key50, (y + (BADGE_H - 50) / 2) as f32);
            run_at(out, Font::Key50, x as f32, base, s, GROUND);
        };
        match self {
            Badge::Camera(d) => dots::speedcam_badge(out, x, y, d),
            Badge::TooFast { distance_m, limit } => {
                let camera = dots::speedcam_badge_w(distance_m);
                rect(out, Rect::new(x, y, self.w(), BADGE_H), REC);
                dots::speedcam_badge_on(out, x, y, distance_m, REC, WORDS);
                let sign = Rect::new(x + camera, y + (BADGE_H - SIGN) / 2, SIGN, SIGN);
                out.push(Widget::new(sign, Kind::Dot { color: WORDS }));
                let n = limit.to_string();
                text(out, sign.x + (SIGN - width(Font::Key50, &n)) / 2, &n);
            }
            Badge::Rest => {
                rect(out, Rect::new(x, y, self.w(), BADGE_H), WORDS);
                let (font, s) = rest();
                let base = baseline(Font::Key50, (y + (BADGE_H - 50) / 2) as f32);
                run_at(out, font, (x + 32) as f32, base, &s, GROUND);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SpeedcamAlert;

    fn section(over: bool, limit: Option<u32>, rest_min: Option<u32>) -> Speedcam {
        Speedcam {
            enabled: true,
            alert: Some(SpeedcamAlert {
                distance_m: 200,
                kind: "speed_fixed".into(),
                limit_kmh: limit,
                over,
            }),
            rest_min,
        }
    }

    #[test]
    fn what_shows() {
        let of = |s: &Speedcam| Badge::of(s, SpeedUnit::Kmh);
        let fast = section(true, Some(48), None);
        let too_fast = |limit| Badge::TooFast {
            distance_m: 200,
            limit,
        };
        assert_eq!(of(&fast), Some(too_fast(48)));
        // 30 mph.
        assert_eq!(Badge::of(&fast, SpeedUnit::Mph), Some(too_fast(30)));
        assert_eq!(
            of(&section(false, Some(60), Some(90))),
            Some(Badge::Camera(200)),
            "the camera before the rest reminder"
        );
        let rest = Speedcam {
            enabled: false,
            alert: None,
            rest_min: Some(120),
        };
        assert_eq!(of(&rest), Some(Badge::Rest), "also with the alerts off");
        assert_eq!(of(&Speedcam::default()), None);
    }

    /// The widest one fits left of the rear picture (x 586 on) in Live view, and a three-digit
    /// limit fits its sign.
    #[test]
    fn they_fit() {
        let fast = Badge::TooFast {
            distance_m: 950,
            limit: 130,
        };
        for b in [fast, Badge::Camera(950), Badge::Rest] {
            assert!(dots::MARGIN + b.w() <= 586, "{b:?}: {}", b.w());
        }
        assert!(width(Font::Key50, "130") <= SIGN - 12);
    }
}
