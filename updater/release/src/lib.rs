//! Host-side release tooling (updater/README.md "Release and signing").
//!
//! The release workflow signs in CI with the key from a GitHub secret (DECISIONS
//! D22; the offline path below still works). The flow is split so the only step
//! that needs the key is small and can run anywhere, offline included:
//! 1. `prepare` (no key): compress payloads, make deltas, write `manifest.json`
//!    and `payloads/`.
//! 2. `sign`: signs the 87-byte message for `manifest.json` with a key file (or
//!    stdin) or an SSH agent that holds the key on hardware, checks the signature
//!    against the release public key, writes `manifest.sig` (64 bytes).
//! 3. `pack` (anywhere): manifest + signature + payloads → the package file.
//! 4. `verify` (anywhere): what the camera checks, with the public key.
//! 5. `release-index`: `release.json` for the GitHub release ([`index`]).
//!
//! `sdset-prepare` / `sdset-sign` / `sdset-verify` do the same for the dash-cam SD
//! sets the owner site serves ([`sdset`]).

pub mod agent;
pub mod index;
pub mod sdset;

use std::path::Path;

use dtt_updater::manifest::{Component, Compression, Delta, Manifest, PRODUCT, Scope};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub fn sha256_hex(b: &[u8]) -> String {
    dtt_updater::hex(&Sha256::digest(b))
}

/// zstd level 19 with content size and checksum. With `base`: the base is a raw
/// prefix (libzstd `ZSTD_CCtx_refPrefix`, what `zstd --patch-from` does), with
/// long-distance matching and a window that covers base + content.
pub fn compress(data: &[u8], base: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use zstd::zstd_safe::{CCtx, CParameter};
    let e = |c: usize| format!("zstd error {c}");
    let mut cctx = CCtx::create();
    cctx.set_parameter(CParameter::CompressionLevel(19))
        .map_err(e)?;
    cctx.set_parameter(CParameter::ChecksumFlag(true))
        .map_err(e)?;
    cctx.set_parameter(CParameter::ContentSizeFlag(true))
        .map_err(e)?;
    if let Some(b) = base {
        let span = (b.len() + data.len()).max(1024) as u64;
        let wlog = 64 - (span - 1).leading_zeros();
        if wlog > 25 {
            return Err("delta window above 32 MiB: the camera decoder refuses it".into());
        }
        cctx.set_parameter(CParameter::WindowLog(wlog.max(10)))
            .map_err(e)?;
        cctx.set_parameter(CParameter::EnableLongDistanceMatching(true))
            .map_err(e)?;
        cctx.ref_prefix(b).map_err(e)?;
    }
    cctx.set_pledged_src_size(Some(data.len() as u64))
        .map_err(e)?;
    let mut out = Vec::with_capacity(zstd::zstd_safe::compress_bound(data.len()));
    cctx.compress2(&mut out, data).map_err(e)?;
    Ok(out)
}

/// One component to put in a release.
pub struct Input<'a> {
    pub name: &'a str,
    pub content: &'a [u8],
    /// The installed content to make a delta against (the camera checks its hash).
    pub base: Option<&'a [u8]>,
}

pub struct ReleaseSpec<'a> {
    pub version: &'a str,
    pub counter: u64,
    pub min_counter: u64,
    pub hardware: Vec<String>,
    pub created_at: &'a str,
    pub release_key_id: &'a str,
}

/// Builds the manifest and payloads. A delta is used only when it is smaller.
pub fn prepare(spec: &ReleaseSpec, inputs: &[Input]) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
    let mut components = Vec::new();
    let mut payloads = Vec::new();
    let mut reboot = false;
    for i in inputs {
        let scope = if i.name == dtt_updater::manifest::SLOT_COMPONENT {
            Scope::Reboot
        } else {
            Scope::Service
        };
        reboot |= scope == Scope::Reboot;
        let full = compress(i.content, None)?;
        let (payload, delta) = match i.base {
            Some(b) => {
                let d = compress(i.content, Some(b))?;
                if d.len() < full.len() {
                    (
                        d,
                        Some(Delta {
                            from_sha256: sha256_hex(b),
                            algo: "zstd-patch".into(),
                        }),
                    )
                } else {
                    (full, None)
                }
            }
            None => (full, None),
        };
        components.push(Component {
            name: i.name.into(),
            scope,
            size_bytes: i.content.len() as u64,
            sha256: sha256_hex(i.content),
            payload_size_bytes: payload.len() as u64,
            payload_sha256: sha256_hex(&payload),
            compression: Compression::Zstd,
            delta,
        });
        payloads.push(payload);
    }
    let m = Manifest {
        format: dtt_updater::keys::MANIFEST_FORMAT.into(),
        product: PRODUCT.into(),
        hardware: spec.hardware.clone(),
        version: spec.version.into(),
        counter: spec.counter,
        min_counter: spec.min_counter,
        created_at: spec.created_at.into(),
        release_key_id: spec.release_key_id.into(),
        restart: if reboot {
            Scope::Reboot
        } else {
            Scope::Service
        },
        components,
    };
    let bytes = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
    // Same checks the camera runs.
    Manifest::parse(&bytes).map_err(|e| e.to_string())?;
    Ok((bytes, payloads))
}

/// Reads a 32-byte Ed25519 seed: 64 hex characters (whitespace ignored) or 32
/// raw bytes. `-` reads standard input, e.g. `age -d release.key.age | dtt-release sign --key-file -`.
pub fn read_seed(path: &Path) -> Result<Zeroizing<[u8; 32]>, String> {
    use std::io::Read;
    let mut raw = Zeroizing::new(Vec::new());
    if path == Path::new("-") {
        std::io::stdin()
            .read_to_end(&mut raw)
            .map_err(|e| e.to_string())?;
    } else {
        raw = Zeroizing::new(std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?);
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    if raw.len() == 32 {
        seed.copy_from_slice(&raw);
        return Ok(seed);
    }
    let text: Zeroizing<String> = Zeroizing::new(
        raw.iter()
            .filter(|b| !b.is_ascii_whitespace())
            .map(|b| *b as char)
            .collect(),
    );
    match dtt_updater::unhex::<32>(&text) {
        Some(s) => {
            seed.copy_from_slice(&s);
            Ok(seed)
        }
        None => {
            Err("key file must hold a 32-byte seed as 64 hex characters or 32 raw bytes".into())
        }
    }
}

pub fn sign_with_seed(seed: &[u8; 32], manifest: &[u8]) -> ([u8; 64], VerifyingKey) {
    let sk = SigningKey::from_bytes(seed);
    let sig = sk
        .sign(&dtt_updater::keys::signed_message(manifest))
        .to_bytes();
    (sig, sk.verifying_key())
}

/// Writes the package (format in `dtt_updater::package`) and returns its SHA-256,
/// the id the phone uploads it under.
pub fn pack(
    manifest: &[u8],
    sig: &[u8; 64],
    payloads: &[Vec<u8>],
) -> Result<(Vec<u8>, String), String> {
    let refs: Vec<&[u8]> = payloads.iter().map(|p| &p[..]).collect();
    let mut out = Vec::new();
    dtt_updater::package::write_package(&mut out, manifest, sig, &refs)
        .map_err(|e| e.to_string())?;
    let id = sha256_hex(&out);
    Ok((out, id))
}
