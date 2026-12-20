//! Performance mode for DTT OS on the 70mai A800S (docs/API.md §17, DECISIONS D20).
//!
//! Pure, host-testable parts:
//! - [`nmea`]: NMEA sentences and one [`nmea::Fix`] per epoch.
//! - [`mux`]: what the GPS mux passes to the stock recorder (2 Hz epochs) and the rate commands.
//! - [`kin`]: crossings, distance and rollout on a piecewise-linear speed trace; data quality.
//! - [`run`]: acceleration, deceleration and distance tests.
//! - [`grade`]: road grade of a test from GPS altitude.
//! - [`lap`]: start/finish line, lap timing, best lap and running delta.
//! - [`accel`]: MC3413 sample decoding, gravity calibration and forward-axis learning.
//! - [`engine`]: everything above combined into the state that perfd serves.
//! - [`store`] and [`export`]: results on the SD card, CSV and VBO export.
//! - [`clips`]: the clips a saved result overlaps, resolved against the card when it is read.
//!
//! Camera side (Linux): [`muxd`] (the UART/pty mux run by cardv-wrapper), [`daemon`]
//! (perfd), and [`sim`] (a synthetic drive behind a fake mux socket, for mock mode and tests).

pub mod accel;
pub mod clips;
pub mod daemon;
pub mod engine;
pub mod export;
pub mod fusion;
pub mod grade;
pub mod kin;
pub mod lap;
pub mod mux;
pub mod muxd;
pub mod nmea;
pub mod run;
pub mod sidecar;
pub mod sim;
pub mod store;
pub mod watch;
