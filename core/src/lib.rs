//! `dtt-core`: the shared protocol core of DTT OS for the 70mai A800S (docs/API.md, API v1).
//!
//! Used on the camera by camweb (server side) and by the Android app (client side, through the
//! UniFFI bindings). Everything protocol-shaped lives here once:
//!
//! - [`auth`]: canonical request strings, `DTT1-HMAC-SHA256` signing, the camera's
//!   [`auth::Verifier`] (check order, window, replay cache) and the phone's
//!   [`auth::ClientSigner`] (camera-time offset, epoch, retry-once rule).
//! - [`pairing`]: SPAKE2 sides A and B, the HKDF key schedule, key confirmation, the check
//!   code, the sealed bundle and the camera's pairing-window state machine with the button
//!   approval.
//! - [`pairing_qr`]: the pairing QR code payload (UI-12).
//! - [`clock`]: the camera clock convention (UTC system clock, the zone file, GPS steps).
//! - [`mains`]: the mains frequency by country (the camera's anti-flicker).
//! - [`media`]: categories, camera folders, clip names, media paths and GPS-log lines.
//! - [`events`]: event-socket messages, state sections, event kinds, the server's replay ring
//!   and the client's resume cursor.
//! - [`performance`]: Performance mode types (API.md §17): test setups, presets, live samples,
//!   saved results.
//! - [`telemetry`]: the per-clip telemetry sidecar (GPS and accelerometer at the GPS rate),
//!   its writer and parser, and SubRip subtitles from it.
//! - [`speedcams`]: the speed-camera list a phone pushes, its checks and the stored file.
//! - [`incident`]: incident manifests, device-key signing and verification.
//! - [`redact`]: the redaction rules of diagnostics reports (docs/DIAGNOSTICS.md), shared by
//!   the camera and the app.
//! - `bundle` (feature `bundle`): diagnostics bundles as ZIP archives.
//! - `client` (feature `client`): a blocking API client that can bind every socket to one
//!   Android `Network`.
//! - feature `uniffi`: Kotlin bindings.
//!
//! The only `unsafe` code of this crate is the `android_setsocknetwork` call in the client's
//! socket connector (Android builds only). UniFFI's generated scaffolding is the other
//! exception, behind the `uniffi` feature.

#![deny(unsafe_code)]

pub mod auth;
pub mod clock;
pub mod encoding;
pub mod events;
pub mod incident;
pub mod mains;
pub mod media;
pub mod pairing;
pub mod pairing_qr;
pub mod performance;
pub mod redact;
pub mod speedcams;
pub mod telemetry;
pub mod time;
pub mod voicepack;

#[cfg(feature = "bundle")]
pub mod bundle;

#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "client")]
pub mod navplan;

#[cfg(feature = "uniffi")]
pub mod ffi;
#[cfg(feature = "uniffi")]
pub mod nav_ffi;

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();
