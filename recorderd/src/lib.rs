//! `recorderd`: the DTT OS recorder (PLAN §5, Phase 2), everything above the media hardware.
//!
//! - [`hal`]: the hardware traits, the simulation backend and (feature `sigmastar`) the
//!   SigmaStar MI backend.
//! - [`nalus`]: an access unit's NAL units, found without a scan and shared by the clip and
//!   live view.
//! - [`mp4`], [`clip`], [`recovery`]: append-only fragmented MP4 clips and the boot-time
//!   repair that makes them power-safe.
//! - [`storage`]: folders, the clip index, loop deletion, write latency.
//! - [`cardspace`]: the owner's shares of the card for event and parking clips.
//! - [`gsensor`], [`gps`], [`incident`], [`activity`]: events, the GPS log, Incident hashing
//!   and signing, the S11 hash-chained activity log.
//! - [`perfcard`]: the performance card burned into the front video, from perfd's feed.
//! - [`policy`]: heat-step encoder rates under D18 (the rear camera never turns off on its own).
//! - [`engine`], [`runner`]: the recorder state machine and what drives it; [`writer`]: the
//!   card writer thread; [`thumb`]: the thumbnail helper thread; [`pipeline`]: GOP-aligned
//!   dropping and the stall telemetry.
//! - [`ledger`], [`sampler`], [`preflight`]: the pipeline's instruments: where every access
//!   unit went, per-thread CPU, and what the system under recorderd is set to.
//! - [`presence`]: whether a rear camera is on the cable (CAMERA-ISSUES R19).
//! - [`labrestart`]: forced restarts of a camera's chain, for bench runs.
//! - [`tune`]: the switches of the CPU work (`run --tune`, `lab_tune`).
//! - [`bell`]: what wakes the engine between two batches (`engine_batch_ms`).
//! - [`live`], [`ipc`]: live view and the local socket camweb uses.
//! - `crypto` (feature `encryption`): the S7 prototype.
//! - [`abcrops`]: side-by-side crops for the picture A/B harness (Mac side).

#![deny(unsafe_op_in_unsafe_fn)]

pub mod abcrops;
pub mod activity;
pub mod bell;
pub mod cardspace;
pub mod clip;
#[cfg(feature = "encryption")]
pub mod crypto;
pub mod engine;
pub mod gps;
pub mod gsensor;
pub mod h265;
pub mod hal;
pub mod identity;
pub mod incident;
pub mod ipc;
pub mod labrestart;
pub mod ledger;
pub mod live;
pub mod mp4;
pub mod nalus;
pub mod perfcard;
pub mod pipeline;
pub mod policy;
pub mod powerd;
pub mod preflight;
pub mod presence;
pub mod recovery;
pub mod runner;
pub mod sampler;
pub mod settings;
pub mod simulation;
pub mod speaker;
pub mod stage;
pub mod storage;
pub mod sys;
pub mod thumb;
pub mod timefmt;
pub mod tune;
pub mod writer;
