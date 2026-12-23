//! `dtt-sdcard-set-v1`: the signed set of DTT OS files the owner's site offers
//! for the dash cam (R2 `dashcam/<set>/`, webflash/SITE.md "Dash cam"): our slot
//! image, our MISC pictures and, once there is one, the phone app. Never any
//! 70mai content: the site builds the vendor image from the owner's own file.
//!
//! Signed with the DTT OS release key exactly as update packages are
//! (updater/README.md "Package format"), with this format's own context so a
//! signature over one can never pass as the other:
//!
//! ```text
//! message = "dtt-sdcard-set-v1" || 0x00 || SHA-512(manifest.json bytes)   (82 bytes)
//! ```
//!
//! Ed25519 `verify_strict` with a pinned public key; `release_key_id` must be
//! the verifying key's id (first 8 bytes of SHA-256 of the key, 16 hex). The
//! signature is checked before the JSON is parsed. Unknown fields are refused.
//!
//! ```json
//! {"format": "dtt-sdcard-set-v1", "product": "dtt-os-a800s", "hardware": ["A800S-1"],
//!  "set": "a800s-1.2.0", "version": "1.2.0", "counter": 42,
//!  "created_at": "2026-12-19T10:00:00Z", "release_key_id": "0123456789abcdef",
//!  "install": {"boot_env": "stock", "mma_heap": "0x10000000"},
//!  "slot": {"file": "slot.img", "size_bytes": 7340032, "sha256": "…"},
//!  "misc": [{"name": "boot0_480x854.jpg", "file": "boot0_480x854.jpg", "size_bytes": 13570, "sha256": "…"}, …],
//!  "app": [{"label": "DTT A800S", "file": "dtt-a800s-full-1.2.0.apk", "size_bytes": 1, "sha256": "…"}]}
//! ```

//! `install` names the boot set-up the image must be built with, in the words of
//! `dtt-fwpack pack`'s options. A packer refuses a set that asks for another one than
//! it builds ([`InstallOptions::tested`]), and a packer from before this field (which
//! built the A/B set-up) refuses the set, because it does not know the field.

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

pub const FORMAT: &str = "dtt-sdcard-set-v1";
pub const SIGNING_CONTEXT: &[u8] = b"dtt-sdcard-set-v1\0";
pub const SIGNED_MESSAGE_LEN: usize = SIGNING_CONTEXT.len() + 64;
pub const PRODUCT: &str = "dtt-os-a800s";
pub const HARDWARE: &str = "A800S-1";
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// The power-on logo: a set must carry it (D19, `config.ini` `m_sLogoFile0`).
pub const LOGO: &str = "boot0_480x854.jpg";

/// The bytes the release key signs for `manifest`.
pub fn signed_message(manifest: &[u8]) -> [u8; SIGNED_MESSAGE_LEN] {
    let mut m = [0u8; SIGNED_MESSAGE_LEN];
    m[..SIGNING_CONTEXT.len()].copy_from_slice(SIGNING_CONTEXT);
    m[SIGNING_CONTEXT.len()..].copy_from_slice(&Sha512::digest(manifest));
    m
}

/// Key id: first 8 bytes of SHA-256(public key), 16 lowercase hex (CONTRACTS "Key ids").
pub fn key_id(public_key: &[u8; 32]) -> String {
    crate::image::hex_lower(&Sha256::digest(public_key)[..8])
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetFile {
    pub file: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MiscFile {
    /// The stock MISC file it replaces.
    pub name: String,
    pub file: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppFile {
    pub label: String,
    pub file: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// `dtt-fwpack pack --boot-env … --mma-heap …`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallOptions {
    pub boot_env: String,
    pub mma_heap: String,
}

impl InstallOptions {
    /// What [`crate::sdcard::build_install`] builds.
    pub fn tested() -> InstallOptions {
        InstallOptions {
            boot_env: crate::sdcard::BOOT_ENV.into(),
            mma_heap: crate::sdcard::MEDIA_HEAP.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetManifest {
    pub format: String,
    pub product: String,
    pub hardware: Vec<String>,
    pub set: String,
    pub version: String,
    pub counter: u64,
    pub created_at: String,
    pub release_key_id: String,
    pub install: InstallOptions,
    pub slot: SetFile,
    pub misc: Vec<MiscFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app: Vec<AppFile>,
}

/// A name the site's R2 function serves: letters, digits, `.`, `_`, `-`, 1–128.
pub fn safe_name(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(c))
}

fn sha_ok(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl SetManifest {
    /// Parses and checks a manifest (after its signature was checked).
    pub fn parse(bytes: &[u8]) -> Result<SetManifest, String> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err("manifest over 64 KiB".into());
        }
        let m: SetManifest = serde_json::from_slice(bytes).map_err(|e| format!("manifest: {e}"))?;
        m.check()?;
        Ok(m)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!(
                "manifest format {:?}, expected {FORMAT}",
                self.format
            ));
        }
        if self.product != PRODUCT || !self.hardware.iter().any(|h| h == HARDWARE) {
            return Err(format!(
                "this set is for {} {:?}, not the {HARDWARE}",
                self.product, self.hardware
            ));
        }
        if !safe_name(&self.set) || self.set.len() > 64 {
            return Err(format!("bad set id {:?}", self.set));
        }
        if self.version.is_empty() || self.version.len() > 32 || self.counter == 0 {
            return Err("bad version or counter".into());
        }
        if self.release_key_id.len() != 16 {
            return Err("bad release_key_id".into());
        }
        if self.install != InstallOptions::tested() {
            return Err(format!(
                "this set asks for the boot set-up {} with media heap {}; this packer builds {} with {}",
                self.install.boot_env,
                self.install.mma_heap,
                crate::sdcard::BOOT_ENV,
                crate::sdcard::MEDIA_HEAP
            ));
        }
        let mut files: Vec<(&str, &str, u64)> =
            vec![(&self.slot.file, &self.slot.sha256, self.slot.size_bytes)];
        if self.slot.size_bytes as usize > crate::image::SLOT_MAX || self.slot.size_bytes < 2 {
            return Err(format!("slot image of {} bytes", self.slot.size_bytes));
        }
        let mut names = Vec::new();
        for m in &self.misc {
            if !safe_name(&m.name) || names.contains(&m.name.as_str()) {
                return Err(format!("bad or repeated MISC name {:?}", m.name));
            }
            names.push(&m.name);
            if m.size_bytes as usize > crate::lfs::BLOCK {
                return Err(format!("MISC {} over one littlefs block", m.name));
            }
            files.push((&m.file, &m.sha256, m.size_bytes));
        }
        if !names.contains(&LOGO) {
            return Err(format!("the set has no {LOGO} (the power-on logo)"));
        }
        for a in &self.app {
            if a.label.is_empty() || a.label.len() > 64 {
                return Err("bad app label".into());
            }
            files.push((&a.file, &a.sha256, a.size_bytes));
        }
        let mut seen = Vec::new();
        for (f, sha, _) in files {
            if !safe_name(f) || f == "manifest.json" || f == "manifest.sig" || seen.contains(&f) {
                return Err(format!("bad or repeated file name {f:?}"));
            }
            if !sha_ok(sha) {
                return Err(format!("{f}: sha256 is not 64 lowercase hex"));
            }
            seen.push(f);
        }
        Ok(())
    }
}

/// Parses pinned public keys: 64-hex strings. Weak (small-order) keys are refused.
pub fn parse_keys(hex: &[&str]) -> Result<Vec<[u8; 32]>, String> {
    let mut out = Vec::new();
    for h in hex {
        let h = h.trim();
        if h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("release key is not 64 hex characters: {h}"));
        }
        let mut k = [0u8; 32];
        for (i, b) in k.iter_mut().enumerate() {
            *b = u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).map_err(|_| "hex")?;
        }
        let vk = VerifyingKey::from_bytes(&k).map_err(|_| "release key is not an Ed25519 point")?;
        if vk.is_weak() {
            return Err("release key is a weak key".into());
        }
        out.push(k);
    }
    Ok(out)
}

/// Checks `sig` over `manifest` with any of `keys`, then parses the manifest and
/// checks its `release_key_id` names that key. Returns the manifest.
pub fn verify(manifest: &[u8], sig: &[u8], keys: &[[u8; 32]]) -> Result<SetManifest, String> {
    if keys.is_empty() {
        return Err("no DTT release key is pinned on this site yet".into());
    }
    let sig: [u8; 64] = sig.try_into().map_err(|_| "manifest.sig is not 64 bytes")?;
    let sig = Signature::from_bytes(&sig);
    let msg = signed_message(manifest);
    let key = keys
        .iter()
        .find(|k| VerifyingKey::from_bytes(k).is_ok_and(|vk| vk.verify_strict(&msg, &sig).is_ok()))
        .ok_or("manifest.sig does not verify with the DTT release key")?;
    let m = SetManifest::parse(manifest)?;
    if m.release_key_id != key_id(key) {
        return Err("release_key_id does not name the key that signed the set".into());
    }
    Ok(m)
}

/// Checks a downloaded file against its manifest entry.
pub fn check_file(name: &str, size: u64, sha256: &str, data: &[u8]) -> Result<(), String> {
    if data.len() as u64 != size {
        return Err(format!(
            "{name}: {} bytes, the signed set says {size}",
            data.len()
        ));
    }
    let got = crate::image::sha256_hex(data);
    if got != sha256 {
        return Err(format!("{name}: sha256 {got} is not the signed {sha256}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample(key_id: &str) -> SetManifest {
        let f = |n: &str| SetFile {
            file: n.into(),
            size_bytes: 10,
            sha256: "ab".repeat(32),
        };
        SetManifest {
            format: FORMAT.into(),
            product: PRODUCT.into(),
            hardware: vec![HARDWARE.into()],
            set: "a800s-0.1.0".into(),
            version: "0.1.0".into(),
            counter: 1,
            created_at: "2026-12-19T00:00:00Z".into(),
            release_key_id: key_id.into(),
            install: InstallOptions::tested(),
            slot: f("slot.img"),
            misc: vec![MiscFile {
                name: LOGO.into(),
                file: LOGO.into(),
                size_bytes: 10,
                sha256: "cd".repeat(32),
            }],
            app: vec![],
        }
    }

    #[test]
    fn checks_names_and_fields() {
        let m = sample("0123456789abcdef");
        m.check().unwrap();
        let mut b = m.clone();
        b.misc.clear();
        assert!(b.check().unwrap_err().contains("power-on logo"));
        let mut b = m.clone();
        b.slot.file = "../slot.img".into();
        assert!(b.check().is_err());
        let mut b = m.clone();
        b.misc[0].file = "slot.img".into();
        assert!(b.check().unwrap_err().contains("repeated"));
        let mut b = m.clone();
        b.hardware = vec!["M3".into()];
        assert!(b.check().is_err());
        let mut b = m.clone();
        b.install.boot_env = "ab".into();
        assert!(b.check().unwrap_err().contains("boot set-up ab"));
        let j = serde_json::to_string(&m)
            .unwrap()
            .replace("\"install\"", "\"instal\"");
        assert!(SetManifest::parse(j.as_bytes()).is_err(), "no install");
        let j = serde_json::to_string(&m)
            .unwrap()
            .replace("\"counter\"", "\"extra\":1,\"counter\"");
        assert!(SetManifest::parse(j.as_bytes()).is_err(), "unknown field");
    }

    #[test]
    fn message_is_bound_to_this_format() {
        let m = signed_message(b"{}");
        assert_eq!(m.len(), 82);
        assert!(m.starts_with(b"dtt-sdcard-set-v1\0"));
        assert!(!m.starts_with(b"dtt-update-manifest-v1"));
    }
}
