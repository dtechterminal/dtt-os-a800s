//! Release keys and the signed message (CONTRACTS "Signing keys").
//!
//! The release key is Ed25519. Its public half is committed in
//! `keys/release-pubkeys.txt` and built in (`build.rs`); the release workflow signs
//! with the secret half (DECISIONS D22, README "Release and signing"). The
//! signature is a plain (PureEdDSA) Ed25519 signature over a short message that
//! binds the exact manifest bytes:
//!
//! ```text
//! message = "dtt-update-manifest-v1" || 0x00 || SHA-512(manifest bytes)     (87 bytes)
//! ```
//!
//! Why not over the manifest bytes directly: hardware signers that hold the key
//! (an OpenPGP card behind gpg-agent's SSH agent, PIV) limit the input size, and
//! 87 bytes is below every limit we know of. The context string keeps these
//! signatures from ever being valid for anything else. See README "Signing".

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256, Sha512};

use crate::error::{Code, Result, err};

pub const MANIFEST_FORMAT: &str = "dtt-update-manifest-v1";
/// Signing context: the format name and a NUL.
pub const SIGNING_CONTEXT: &[u8] = b"dtt-update-manifest-v1\0";
pub const SIGNED_MESSAGE_LEN: usize = SIGNING_CONTEXT.len() + 64;

/// The bytes the release key signs for `manifest`.
pub fn signed_message(manifest: &[u8]) -> [u8; SIGNED_MESSAGE_LEN] {
    let mut msg = [0u8; SIGNED_MESSAGE_LEN];
    msg[..SIGNING_CONTEXT.len()].copy_from_slice(SIGNING_CONTEXT);
    msg[SIGNING_CONTEXT.len()..].copy_from_slice(&Sha512::digest(manifest));
    msg
}

/// Key id: first 8 bytes of SHA-256(public key), 16 lowercase hex (CONTRACTS).
pub fn key_id(public_key: &[u8; 32]) -> String {
    crate::hex(&Sha256::digest(public_key)[..8])
}

/// Trusted release public keys. Normally only the one built into the binary
/// (`keys/release-pubkeys.txt`, or `DTT_RELEASE_PUBKEYS` at build time for test
/// keys); more than one only during a key rotation.
#[derive(Clone, Debug, Default)]
pub struct Keyring {
    keys: Vec<(String, VerifyingKey)>,
}

impl Keyring {
    /// Parses a comma- or whitespace-separated list of 64-hex public keys.
    pub fn from_hex_list(list: &str) -> Result<Keyring> {
        let mut keys = Vec::new();
        for item in list
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
        {
            let Some(bytes) = crate::unhex::<32>(item) else {
                return err(
                    Code::BadSignature,
                    format!("release key is not 64 hex characters: {item}"),
                );
            };
            let Ok(vk) = VerifyingKey::from_bytes(&bytes) else {
                return err(
                    Code::BadSignature,
                    "release key is not a valid Ed25519 point",
                );
            };
            if vk.is_weak() {
                return err(
                    Code::BadSignature,
                    "release key is a weak (small-order) key",
                );
            }
            keys.push((key_id(&bytes), vk));
        }
        Ok(Keyring { keys })
    }

    /// The keys built into this binary (`build.rs`: `keys/release-pubkeys.txt`
    /// unless `DTT_RELEASE_PUBKEYS` replaced it). A key that is not a valid point
    /// leaves the keyring empty, and an empty keyring refuses every package (fail
    /// closed).
    pub fn built_in() -> Keyring {
        Keyring::from_hex_list(env!("DTT_BUILTIN_RELEASE_PUBKEYS")).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn key_ids(&self) -> Vec<String> {
        self.keys.iter().map(|(id, _)| id.clone()).collect()
    }

    /// Verifies `signature` over [`signed_message`] of `manifest` with any trusted
    /// key, strictly (no small-order keys, canonical `S`). Returns the key id.
    pub fn verify(&self, manifest: &[u8], signature: &[u8; 64]) -> Result<String> {
        if self.keys.is_empty() {
            return err(Code::BadSignature, "no release key built into this updater");
        }
        let sig = Signature::from_bytes(signature);
        let msg = signed_message(manifest);
        for (id, vk) in &self.keys {
            if vk.verify_strict(&msg, &sig).is_ok() {
                return Ok(id.clone());
            }
        }
        err(
            Code::BadSignature,
            "signature does not verify with any release key",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The committed release key (key_id b5b793aaa3814bcc, DECISIONS D22) parses as a
    /// strict Ed25519 key, and a build without `DTT_RELEASE_PUBKEYS` trusts exactly it.
    #[test]
    fn committed_release_key_is_built_in() {
        let text = include_str!("../keys/release-pubkeys.txt");
        let list: String = text
            .lines()
            .map(|l| l.split('#').next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join(" ");
        let committed = Keyring::from_hex_list(&list).unwrap();
        assert_eq!(committed.key_ids(), vec!["b5b793aaa3814bcc".to_string()]);
        if option_env!("DTT_RELEASE_PUBKEYS").is_none() {
            assert_eq!(Keyring::built_in().key_ids(), committed.key_ids());
        } else {
            assert!(!Keyring::built_in().is_empty());
        }
    }
}
