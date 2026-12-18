//! `dtt-update-manifest-v1` (refines the shape in API.md §11).
//!
//! ```json
//! {"format": "dtt-update-manifest-v1", "product": "dtt-os-a800s", "hardware": ["A800S-1"],
//!  "version": "1.2.0", "counter": 42, "min_counter": 40,
//!  "created_at": "2026-12-18T12:00:00Z", "release_key_id": "<16 hex>",
//!  "restart": "reboot",
//!  "components": [
//!    {"name": "slot", "scope": "reboot", "size_bytes": 4194304, "sha256": "<64 hex>",
//!     "payload_size_bytes": 81234, "payload_sha256": "<64 hex>",
//!     "compression": "zstd", "delta": {"from_sha256": "<64 hex>", "algo": "zstd-patch"}}]}
//! ```
//!
//! - `size_bytes`/`sha256` describe the installed content; `payload_*` the bytes in
//!   the package (compressed, or a delta).
//! - `counter` is the release's anti-rollback counter; `min_counter` the floor the
//!   camera adopts once this release is confirmed (see `install`).
//! - Unknown fields are rejected: a new field means a new format version.

use serde::{Deserialize, Serialize};

use crate::error::{Code, Result, err};
use crate::is_sha256_hex;
use crate::keys::MANIFEST_FORMAT;

pub const PRODUCT: &str = "dtt-os-a800s";
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_COMPONENTS: usize = 16;
/// The component name for the A/B slot image (the initramfs).
pub const SLOT_COMPONENT: &str = "slot";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Replace one service's binary in `/pkg` and restart that service.
    Service,
    /// Needs a reboot into the other slot.
    Reboot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    None,
    Zstd,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delta {
    pub from_sha256: String,
    /// Only `zstd-patch`: a zstd frame made with the base as a raw-content
    /// prefix (`zstd --patch-from`).
    pub algo: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub name: String,
    pub scope: Scope,
    pub size_bytes: u64,
    pub sha256: String,
    pub payload_size_bytes: u64,
    pub payload_sha256: String,
    pub compression: Compression,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<Delta>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub product: String,
    pub hardware: Vec<String>,
    pub version: String,
    pub counter: u64,
    pub min_counter: u64,
    pub created_at: String,
    pub release_key_id: String,
    pub restart: Scope,
    pub components: Vec<Component>,
}

impl Manifest {
    /// Parses and checks everything that does not depend on the device.
    pub fn parse(bytes: &[u8]) -> Result<Manifest> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return err(Code::BadManifest, "manifest too large");
        }
        let m: Manifest = serde_json::from_slice(bytes).map_err(|e| {
            crate::UpdateError::new(Code::BadManifest, format!("manifest JSON: {e}"))
        })?;
        m.check()?;
        Ok(m)
    }

    fn check(&self) -> Result<()> {
        if self.format != MANIFEST_FORMAT {
            return err(Code::BadManifest, format!("format is {:?}", self.format));
        }
        if !valid_text(&self.version, 32) {
            return err(Code::BadManifest, "bad version string");
        }
        if !valid_text(&self.created_at, 40) {
            return err(Code::BadManifest, "bad created_at");
        }
        if self.counter == 0 || self.min_counter > self.counter {
            return err(Code::BadManifest, "counter must be >= 1 and >= min_counter");
        }
        if self.release_key_id.len() != 16 || crate::unhex::<8>(&self.release_key_id).is_none() {
            return err(
                Code::BadManifest,
                "release_key_id must be 16 hex characters",
            );
        }
        if self.hardware.is_empty() || self.hardware.iter().any(|h| !valid_text(h, 32)) {
            return err(Code::BadManifest, "bad hardware list");
        }
        if self.components.is_empty() || self.components.len() > MAX_COMPONENTS {
            return err(Code::BadManifest, "component count");
        }
        let mut names: Vec<&str> = Vec::new();
        for c in &self.components {
            if !valid_name(&c.name) {
                return err(
                    Code::BadManifest,
                    format!("bad component name {:?}", c.name),
                );
            }
            if names.contains(&c.name.as_str()) {
                return err(Code::BadManifest, format!("component {} twice", c.name));
            }
            names.push(&c.name);
            if !is_sha256_hex(&c.sha256) || !is_sha256_hex(&c.payload_sha256) {
                return err(
                    Code::BadManifest,
                    format!("{}: hashes must be 64 lowercase hex", c.name),
                );
            }
            if c.size_bytes == 0 || c.payload_size_bytes == 0 {
                return err(Code::BadManifest, format!("{}: empty", c.name));
            }
            if c.compression == Compression::None
                && (c.payload_size_bytes != c.size_bytes
                    || c.payload_sha256 != c.sha256
                    || c.delta.is_some())
            {
                return err(
                    Code::BadManifest,
                    format!("{}: uncompressed payload must equal the content", c.name),
                );
            }
            if let Some(d) = &c.delta {
                if d.algo != "zstd-patch" || c.compression != Compression::Zstd {
                    return err(
                        Code::BadManifest,
                        format!("{}: only zstd-patch deltas", c.name),
                    );
                }
                if !is_sha256_hex(&d.from_sha256) {
                    return err(Code::BadManifest, format!("{}: bad from_sha256", c.name));
                }
            }
            if c.name == SLOT_COMPONENT && c.scope != Scope::Reboot {
                return err(Code::BadManifest, "the slot image needs scope reboot");
            }
            if c.scope == Scope::Reboot && self.restart != Scope::Reboot {
                return err(
                    Code::BadManifest,
                    "a reboot-scope component needs restart = reboot",
                );
            }
        }
        Ok(())
    }

    pub fn total_payload_bytes(&self) -> u64 {
        self.components.iter().map(|c| c.payload_size_bytes).sum()
    }
}

/// Printable ASCII without quotes or backslashes, 1..=max bytes.
fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\')
}

/// Component names: `[a-z0-9-]`, 1..=32, not starting with `-` (used in paths).
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
