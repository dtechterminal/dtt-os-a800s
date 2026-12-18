//! DTT OS updater (PLAN §5, D4, D5). See `updater/README.md`.
//!
//! What it does, in order:
//! 1. reads a `dtt-update-package-v1` file ([`package`]): manifest, signature, payloads;
//! 2. checks the Ed25519 release signature ([`keys`]) before it parses anything else;
//! 3. checks product, hardware, the anti-rollback counter and every payload hash ([`install`]);
//! 4. decodes zstd payloads and zstd deltas with a pure-Rust decoder ([`delta`]);
//! 5. installs: a `service` component into `/pkg` and restarts that service, or the
//!    `slot` image into the inactive A/B slot, then arms a trial boot by changing only
//!    the U-Boot environment ([`slots`], [`env`]; D4);
//! 6. after a trial boot, confirms the slot when the services are healthy, or lets
//!    U-Boot fall back to the old slot.
//!
//! It never writes IPL, IPL_CUST, UBOOT, CIS or KEY_CUST: [`guard`] refuses them by
//! name and by offset, every flash backend calls it, and the only type that can be
//! written ([`guard::WritablePartition`]) can only be made by it.
//!
//! All flash, environment, state and service access is behind traits, with
//! file-backed implementations used by the tests (no real MTD on the host).

pub mod control;
pub mod delta;
pub mod env;
pub mod error;
pub mod flash;
pub mod guard;
pub mod install;
pub mod keys;
pub mod layout;
pub mod manifest;
pub mod package;
pub mod protect;
pub mod slots;
pub mod state;

pub use error::{Code, UpdateError};

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

/// Decodes lowercase or uppercase hex into exactly `N` bytes.
pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, pair) in s.as_bytes().chunks(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out[i] = (hi * 16 + lo) as u8;
    }
    Some(out)
}

/// True for exactly 64 lowercase hex characters (a SHA-256 in the manifest).
pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
