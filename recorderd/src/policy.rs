//! Encoder policy per heat step (docs/research/picture-quality.md §5) under D18: **the rear
//! camera never turns off on its own.** Heat lowers bitrate and frame rate on both channels;
//! every step and parking mode keep both cameras recording. Only a whole-camera stop (hardware
//! thermal cut-off, power loss, the owner stopping recording) stops the rear, and then the
//! front stops too.
//!
//! The types make "rear off" unrepresentable: [`Targets`] always has a rate for both cameras,
//! with a frame rate of at least [`MIN_FPS`] and a non-zero bitrate (checked by the tests).
//! Rear channel loss is handled by the engine as a fault (restart, report), never as a state.

/// Lowest frame rate any step may set.
pub const MIN_FPS: u32 = 15;

/// Rate of one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// VBR bitrate cap (bit/s).
    pub max_bitrate_bps: u32,
    /// Encoded frames per second.
    pub fps: u32,
}

/// Targets for both channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Targets {
    /// Front main stream.
    pub front: Rate,
    /// Rear main stream. Always present (D18).
    pub rear: Rate,
}

/// Targets for heat `step` (0–3, from powerd) and parking mode. Proposed numbers from the
/// research table, to be calibrated in Phase 0/2.
pub fn targets(step: u8, parking: bool) -> Targets {
    let r = |mbps: f64, fps: u32| Rate {
        max_bitrate_bps: (mbps * 1e6) as u32,
        fps,
    };
    let mut t = match step {
        0 => Targets {
            front: r(45.0, 30),
            rear: r(8.0, 30),
        },
        1 => Targets {
            front: r(40.0, 30),
            rear: r(6.0, 30),
        },
        2 => Targets {
            front: r(30.0, 30),
            rear: r(6.0, 15),
        },
        _ => Targets {
            front: r(30.0, 15),
            rear: r(4.0, 15),
        },
    };
    if parking {
        // Parking: both channels keep recording at their lowest rates (D18).
        t.front = Rate {
            max_bitrate_bps: t.front.max_bitrate_bps.min(8_000_000),
            fps: MIN_FPS,
        };
        t.rear = Rate {
            max_bitrate_bps: t.rear.max_bitrate_bps.min(4_000_000),
            fps: MIN_FPS,
        };
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rear_is_never_off_at_any_step_or_in_parking() {
        for step in 0..=7u8 {
            for parking in [false, true] {
                let t = targets(step, parking);
                for rate in [t.front, t.rear] {
                    assert!(rate.fps >= MIN_FPS, "step {step} parking {parking}: {t:?}");
                    assert!(
                        rate.max_bitrate_bps >= 1_000_000,
                        "step {step} parking {parking}: {t:?}"
                    );
                }
            }
        }
        // Heat lowers rates; it never raises them.
        for step in 1..=3u8 {
            let (a, b) = (targets(step - 1, false), targets(step, false));
            assert!(
                b.front.max_bitrate_bps <= a.front.max_bitrate_bps && b.front.fps <= a.front.fps
            );
            assert!(b.rear.max_bitrate_bps <= a.rear.max_bitrate_bps && b.rear.fps <= a.rear.fps);
        }
    }
}
