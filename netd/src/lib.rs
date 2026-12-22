//! `netd`: the DTT OS network daemon for the 70mai A800S (PLAN §5, §6, §11 S1–S3).
//!
//! - [`hostapd`]: the camera hotspot (5 GHz channels 36–48, 2.4 GHz fallback, fixed BSSID,
//!   CCMP only, WPA3-SAE/PMF only when supported, never open).
//! - [`passphrase`]: the per-camera passphrase (CONTRACTS format) and rotation.
//! - [`supplicant`]: home Wi-Fi as a client; in concurrent mode the hotspot follows its
//!   channel ([`scan`], README "Concurrent home Wi-Fi").
//! - [`mdns`]: `dashcam.local` on home Wi-Fi only.
//! - [`firewall`]: the S1 ruleset as `iptables-restore` input, applied only with netfilter.
//! - [`ipc`]: the local socket camweb talks to (contract in README.md).
//! - `stopgap` (feature `stopgap`, on by default): the Phase 1 stopgap for the stock firmware
//!   with the 350d autorun. The camera image's binary is built without it.
//!
//! All system access goes through [`sys::Sys`]; [`fake::FakeSys`] is the test double.
//! The only `unsafe` code is `kill(2)` in [`sys::RealSys::terminate`] and the SIGTERM handler
//! in the binary.

#![deny(unsafe_code)]

pub mod caps;
pub mod daemon;
pub mod dhcp;
pub mod fake;
pub mod firewall;
pub mod hostapd;
pub mod identity;
pub mod ipc;
pub mod mdns;
pub mod passphrase;
pub mod scan;
pub mod state;
#[cfg(feature = "stopgap")]
pub mod stopgap;
pub mod supplicant;
pub mod sys;
