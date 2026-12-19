//! Spoken speed-camera alerts for DTT OS on the 70mai A800S (speedcam/README.md,
//! docs/CONTRACTS.md "Speed cameras").
//!
//! Pure, host-testable parts:
//! - [`geo`]: distances and bearings near the car.
//! - [`index`]: the 0.01° grid over the stored list.
//! - [`engine`]: which camera is ahead, and what to say when.
//! - [`speech`]: clip sequences, PCM WAVs for the stock recorder, the chime without a voice pack.
//!
//! Camera side (Linux): [`player`] (the stock recorder's FIFO), [`feed`] (the socket the
//! screen reads) and [`daemon`] (speedcamd).

pub mod daemon;
pub mod engine;
pub mod feed;
pub mod geo;
pub mod index;
pub mod player;
pub mod speech;
