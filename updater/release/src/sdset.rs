//! Dash-cam SD sets for the owner site (`fwpack::sdset`, format `dtt-sdcard-set-v1`):
//! the DTT OS slot image and the MISC pictures the site packs, in the browser, with
//! the owner's own 70mai file into `FW_DR2800.bin`. Same release key and the same
//! offline flow as update packages; its own signing context, so a set signature is
//! never a valid package signature or the reverse.
//!
//! On R2 a set is a folder `dashcam/<set>/` holding `manifest.json`, `manifest.sig`
//! and the files the manifest names (webflash/SITE.md "Dash cam").

use std::collections::BTreeMap;

use ed25519_dalek::{Signer, SigningKey};
use fwpack::sdset::{self, AppFile, MiscFile, SetFile, SetManifest};

pub struct SetSpec<'a> {
    pub set: &'a str,
    pub version: &'a str,
    pub counter: u64,
    pub created_at: &'a str,
    pub public_key: &'a [u8; 32],
}

fn entry(file: &str, data: &[u8]) -> SetFile {
    SetFile {
        file: file.into(),
        size_bytes: data.len() as u64,
        sha256: fwpack::image::sha256_hex(data),
    }
}

/// The manifest for a set: the slot image (served as `slot.img`), the MISC
/// pictures by name (served under the same name) and optional app files by label.
pub fn prepare(
    spec: &SetSpec,
    slot: &[u8],
    misc: &BTreeMap<String, Vec<u8>>,
    app: &[(String, String, Vec<u8>)],
) -> Result<Vec<u8>, String> {
    let m = SetManifest {
        format: sdset::FORMAT.into(),
        product: sdset::PRODUCT.into(),
        hardware: vec![sdset::HARDWARE.into()],
        set: spec.set.into(),
        version: spec.version.into(),
        counter: spec.counter,
        created_at: spec.created_at.into(),
        release_key_id: sdset::key_id(spec.public_key),
        install: sdset::InstallOptions::tested(),
        slot: entry("slot.img", slot),
        misc: misc
            .iter()
            .map(|(n, d)| {
                let e = entry(n, d);
                MiscFile {
                    name: n.clone(),
                    file: e.file,
                    size_bytes: e.size_bytes,
                    sha256: e.sha256,
                }
            })
            .collect(),
        app: app
            .iter()
            .map(|(label, file, d)| {
                let e = entry(file, d);
                AppFile {
                    label: label.clone(),
                    file: e.file,
                    size_bytes: e.size_bytes,
                    sha256: e.sha256,
                }
            })
            .collect(),
    };
    m.check()?;
    let mut bytes = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    // What the site parses after the signature check.
    SetManifest::parse(&bytes)?;
    Ok(bytes)
}

pub fn sign_with_seed(seed: &[u8; 32], manifest: &[u8]) -> ([u8; 64], [u8; 32]) {
    let sk = SigningKey::from_bytes(seed);
    let sig = sk.sign(&sdset::signed_message(manifest)).to_bytes();
    (sig, sk.verifying_key().to_bytes())
}

/// What the site checks: the signature with `public_key`, then every file the
/// manifest names, read by `read(file)`.
pub fn verify_dir(
    manifest: &[u8],
    sig: &[u8],
    public_key: &[u8; 32],
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<SetManifest, String> {
    let m = sdset::verify(manifest, sig, &[*public_key])?;
    let mut files = vec![(&m.slot.file, m.slot.size_bytes, &m.slot.sha256)];
    files.extend(m.misc.iter().map(|f| (&f.file, f.size_bytes, &f.sha256)));
    files.extend(m.app.iter().map(|f| (&f.file, f.size_bytes, &f.sha256)));
    for (f, size, sha) in files {
        sdset::check_file(f, size, sha, &read(f)?)?;
    }
    Ok(m)
}
