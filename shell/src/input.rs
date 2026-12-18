//! Key gestures from raw press/release events: short press, long press, and the long hold
//! used by S10 (*Forget all* after 10 s, PLAN §11).

use crate::model::Key;

/// Long press threshold.
pub const LONG_MS: u64 = 800;
/// A hold starts reporting progress after this many whole seconds.
pub const HOLD_REPORT_S: u32 = 3;
/// S10 hold length.
pub const HOLD_MS: u64 = 10_000;

/// A recognised gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// Released before [`LONG_MS`].
    Short(Key),
    /// Held for [`LONG_MS`] (fired once, while still held).
    Long(Key),
    /// Still held after this many whole seconds (from [`HOLD_REPORT_S`] up to 9).
    Holding(Key, u32),
    /// Held for [`HOLD_MS`].
    Hold10(Key),
    /// Released after a long press or a hold (lets screens clear hold feedback).
    Released(Key),
}

#[derive(Clone, Copy, Debug)]
struct Down {
    key: Key,
    at: u64,
    long: bool,
    reported_s: u32,
    hold10: bool,
}

/// Recognises gestures on one key at a time; other keys pressed meanwhile are ignored.
#[derive(Debug, Default)]
pub struct Gestures {
    down: Option<Down>,
}

impl Gestures {
    /// Feeds a press (`pressed`) or release.
    pub fn key(&mut self, key: Key, pressed: bool, now: u64) -> Vec<Gesture> {
        let mut out = self.tick(now);
        match (pressed, self.down) {
            (true, None) => {
                self.down = Some(Down {
                    key,
                    at: now,
                    long: false,
                    reported_s: 0,
                    hold10: false,
                });
            }
            (false, Some(d)) if d.key == key => {
                self.down = None;
                out.push(if d.long {
                    Gesture::Released(key)
                } else {
                    Gesture::Short(key)
                });
            }
            _ => {}
        }
        out
    }

    /// Advances timers; call at [`Gestures::next_deadline`].
    pub fn tick(&mut self, now: u64) -> Vec<Gesture> {
        let mut out = Vec::new();
        let Some(d) = self.down.as_mut() else {
            return out;
        };
        let held = now.saturating_sub(d.at);
        if !d.long && held >= LONG_MS {
            d.long = true;
            out.push(Gesture::Long(d.key));
        }
        let s = (held / 1000) as u32;
        if s >= HOLD_REPORT_S && s > d.reported_s && held < HOLD_MS {
            d.reported_s = s;
            out.push(Gesture::Holding(d.key, s));
        }
        if !d.hold10 && held >= HOLD_MS {
            d.hold10 = true;
            out.push(Gesture::Hold10(d.key));
        }
        out
    }

    /// When the next timer fires, if a key is held.
    pub fn next_deadline(&self) -> Option<u64> {
        let d = self.down?;
        if d.hold10 {
            return None;
        }
        if !d.long {
            return Some(d.at + LONG_MS);
        }
        let next_s = (d.reported_s.max(HOLD_REPORT_S - 1) + 1) as u64 * 1000;
        Some(d.at + next_s.min(HOLD_MS))
    }

    /// The key being held, if any.
    pub fn held(&self) -> Option<Key> {
        self.down.map(|d| d.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(g: &mut Gestures, until: u64) -> Vec<Gesture> {
        let mut out = Vec::new();
        while let Some(t) = g.next_deadline() {
            if t > until {
                break;
            }
            out.extend(g.tick(t));
        }
        out
    }

    #[test]
    fn short_press() {
        let mut g = Gestures::default();
        assert!(g.key(Key::K1, true, 0).is_empty());
        assert_eq!(g.key(Key::K1, false, 200), vec![Gesture::Short(Key::K1)]);
    }

    #[test]
    fn long_press_then_release() {
        let mut g = Gestures::default();
        g.key(Key::K2, true, 1000);
        assert_eq!(run(&mut g, 2000), vec![Gesture::Long(Key::K2)]);
        assert_eq!(
            g.key(Key::K2, false, 2000),
            vec![Gesture::Released(Key::K2)]
        );
    }

    #[test]
    fn ten_second_hold_reports_progress() {
        let mut g = Gestures::default();
        g.key(Key::K3, true, 0);
        let ev = run(&mut g, 12_000);
        assert_eq!(ev[0], Gesture::Long(Key::K3));
        let holding: Vec<u32> = ev
            .iter()
            .filter_map(|e| {
                if let Gesture::Holding(_, s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(holding, vec![3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(*ev.last().unwrap(), Gesture::Hold10(Key::K3));
        assert_eq!(g.next_deadline(), None);
        assert_eq!(
            g.key(Key::K3, false, 12_500),
            vec![Gesture::Released(Key::K3)]
        );
    }

    #[test]
    fn early_release_has_no_hold10() {
        let mut g = Gestures::default();
        g.key(Key::K3, true, 0);
        let mut ev = run(&mut g, 9_500);
        ev.extend(g.key(Key::K3, false, 9_500));
        assert!(!ev.contains(&Gesture::Hold10(Key::K3)));
    }

    #[test]
    fn second_key_ignored_while_holding() {
        let mut g = Gestures::default();
        g.key(Key::K1, true, 0);
        assert!(g.key(Key::K2, true, 100).is_empty());
        assert!(g.key(Key::K2, false, 150).is_empty());
        assert_eq!(g.key(Key::K1, false, 300), vec![Gesture::Short(Key::K1)]);
    }
}
