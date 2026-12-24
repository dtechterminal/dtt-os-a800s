//! Spoken speed-camera alerts for DTT OS on the 70mai A800S (speedcam/README.md,
//! docs/CONTRACTS.md "Speed cameras").
//!
//! Pure, host-testable parts:
//! - [`geo`]: distances and bearings near the car.
//! - [`index`]: the 0.01° grid over the stored list.
//! - [`engine`]: which camera is ahead, and what to say when.
//! - [`rest`]: the rest reminder's driving clock.
//! - [`speech`]: clip sequences, PCM WAVs for the stock recorder, the chime without a voice pack.
//!
//! - [`sim`]: bench test tracks (`--sim-track`).
//!
//! Camera side (Linux): [`player`] (the recorder's speaker: cardv's FIFO or recorderd's audio
//! socket), [`feed`] (the socket the screen reads), [`guide`] (turn-by-turn guidance along the
//! route the phone sent) and [`daemon`] (speedcamd).

pub mod daemon;
pub mod engine;
pub mod feed;
pub mod geo;
pub mod guide;
pub mod index;
pub mod player;
pub mod rest;
pub mod sim;
pub mod speech;
