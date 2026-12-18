//! Package format, signature and manifest checks.
mod common;

use std::fs::File;

use common::*;
use dtt_updater::error::Code;
use dtt_updater::keys::{self, Keyring};
use dtt_updater::manifest::Manifest;
use dtt_updater::package::Package;

fn open(path: &std::path::Path, kr: &Keyring) -> Result<Package, dtt_updater::UpdateError> {
    Package::open(&mut File::open(path).unwrap(), kr)
}

#[test]
fn signed_message_binds_the_exact_bytes() {
    let a = keys::signed_message(b"{\"a\":1}");
    let b = keys::signed_message(b"{\"a\": 1}");
    assert_ne!(a, b);
    assert_eq!(a.len(), 87);
    assert!(a.starts_with(b"dtt-update-manifest-v1\0"));
}

#[test]
fn key_id_is_first_8_bytes_of_sha256() {
    let k = test_key(7);
    let id = key_id(&k);
    assert_eq!(id.len(), 16);
    assert_eq!(id, sha(k.verifying_key().as_bytes())[..16]);
}

#[test]
fn valid_package_opens_and_payloads_check() {
    let key = test_key(1);
    let dir = tempdir("pkgok");
    let (m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("camweb", image(1, 5000))],
    );
    let path = package(&dir, &key, &m, &p);
    let pkg = open(&path, &keyring_for(&key)).unwrap();
    assert_eq!(pkg.manifest, m);
    assert_eq!(pkg.key_id, key_id(&key));
    pkg.check_payloads(&mut File::open(&path).unwrap()).unwrap();
}

#[test]
fn signature_failures() {
    let key = test_key(1);
    let other = test_key(2);
    let dir = tempdir("pkgsig");
    let (m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("camweb", image(1, 5000))],
    );
    let mb = serde_json::to_vec(&m).unwrap();
    let sig = sign(&key, &mb);

    // Wrong key.
    let path = package_raw(&dir, &mb, &sig, &p);
    assert_eq!(
        open(&path, &keyring_for(&other)).unwrap_err().code,
        Code::BadSignature
    );
    // No key built in: refuse everything.
    assert_eq!(
        open(&path, &Keyring::default()).unwrap_err().code,
        Code::BadSignature
    );
    // Flipped signature bit.
    let mut bad = sig;
    bad[10] ^= 1;
    let path = package_raw(&dir, &mb, &bad, &p);
    assert_eq!(
        open(&path, &keyring_for(&key)).unwrap_err().code,
        Code::BadSignature
    );
    // Manifest changed after signing (counter raised).
    let mb2 = String::from_utf8(mb.clone())
        .unwrap()
        .replace("\"counter\":11", "\"counter\":99")
        .into_bytes();
    assert_ne!(mb, mb2);
    let path = package_raw(&dir, &mb2, &sig, &p);
    assert_eq!(
        open(&path, &keyring_for(&key)).unwrap_err().code,
        Code::BadSignature
    );
    // Signed over the raw manifest instead of the signed message: refused.
    use ed25519_dalek::Signer;
    let raw_sig = key.sign(&mb).to_bytes();
    let path = package_raw(&dir, &mb, &raw_sig, &p);
    assert_eq!(
        open(&path, &keyring_for(&key)).unwrap_err().code,
        Code::BadSignature
    );
    // Non-canonical S (s + L) is rejected by verify_strict.
    let mut s_plus_l = sig;
    add_group_order(&mut s_plus_l[32..]);
    let path = package_raw(&dir, &mb, &s_plus_l, &p);
    assert_eq!(
        open(&path, &keyring_for(&key)).unwrap_err().code,
        Code::BadSignature
    );
}

/// Adds the Ed25519 group order L to a little-endian scalar in place.
fn add_group_order(s: &mut [u8]) {
    const L: [u8; 32] = [
        0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde,
        0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
    ];
    let mut carry = 0u16;
    for i in 0..32 {
        let v = s[i] as u16 + L[i] as u16 + carry;
        s[i] = v as u8;
        carry = v >> 8;
    }
}

#[test]
fn key_id_must_name_the_signing_key() {
    let key = test_key(1);
    let other = test_key(2);
    let dir = tempdir("pkgkid");
    let (mut m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("camweb", image(1, 5000))],
    );
    m.release_key_id = key_id(&other);
    let path = package(&dir, &key, &m, &p);
    assert_eq!(
        open(&path, &keyring_for(&key)).unwrap_err().code,
        Code::BadSignature
    );
}

#[test]
fn length_and_payload_tampering() {
    let key = test_key(1);
    let kr = keyring_for(&key);
    let dir = tempdir("pkglen");
    let (m, p) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("camweb", image(1, 5000))],
    );
    let path = package(&dir, &key, &m, &p);
    let good = std::fs::read(&path).unwrap();

    // Trailing byte.
    let mut v = good.clone();
    v.push(0);
    std::fs::write(&path, &v).unwrap();
    assert_eq!(open(&path, &kr).unwrap_err().code, Code::BadHash);
    // Truncated payload.
    std::fs::write(&path, &good[..good.len() - 1]).unwrap();
    assert_eq!(open(&path, &kr).unwrap_err().code, Code::BadHash);
    // Truncated header.
    std::fs::write(&path, &good[..20]).unwrap();
    assert_eq!(open(&path, &kr).unwrap_err().code, Code::BadManifest);
    // Bad magic.
    let mut v = good.clone();
    v[0] = b'X';
    std::fs::write(&path, &v).unwrap();
    assert_eq!(open(&path, &kr).unwrap_err().code, Code::BadManifest);
    // Payload byte flipped: header fine, payload hash fails.
    let mut v = good.clone();
    let last = v.len() - 1;
    v[last] ^= 0xff;
    std::fs::write(&path, &v).unwrap();
    let pkg = open(&path, &kr).unwrap();
    assert_eq!(
        pkg.check_payloads(&mut File::open(&path).unwrap())
            .unwrap_err()
            .code,
        Code::BadHash
    );
}

#[test]
fn manifest_rules() {
    let key = test_key(1);
    let (m, _) = manifest_for(
        &key,
        "1.1.0",
        11,
        0,
        &[service_part("camweb", image(1, 100))],
    );
    let ok = serde_json::to_string(&m).unwrap();
    assert!(Manifest::parse(ok.as_bytes()).is_ok());
    let bad = |s: String| Manifest::parse(s.as_bytes()).unwrap_err().code;
    assert_eq!(
        bad(ok.replace("dtt-update-manifest-v1", "dtt-update-manifest-v2")),
        Code::BadManifest
    );
    assert_eq!(
        bad(ok.replace("\"counter\":11", "\"counter\":0")),
        Code::BadManifest
    );
    assert_eq!(
        bad(ok.replace("\"min_counter\":0", "\"min_counter\":12")),
        Code::BadManifest
    );
    assert_eq!(bad(ok.replacen('{', "{\"extra\":1,", 1)), Code::BadManifest);
    assert_eq!(
        bad(ok.replace("\"camweb\"", "\"../etc/passwd\"")),
        Code::BadManifest
    );
    assert_eq!(bad(ok.replace("\"camweb\"", "\"-x\"")), Code::BadManifest);
    assert_eq!(
        bad(ok.replace("\"1.1.0\"", "\"1.1.0\\n\"")),
        Code::BadManifest
    );
    assert_eq!(
        bad(ok.replace("\"hardware\":[\"A800S-1\"]", "\"hardware\":[]")),
        Code::BadManifest
    );
    // A slot image must be reboot-scoped, and reboot scope needs restart = reboot.
    let (ms, _) = manifest_for(&key, "1.1.0", 11, 0, &[slot_part(image(1, 100))]);
    let s = serde_json::to_string(&ms).unwrap();
    assert!(Manifest::parse(s.as_bytes()).is_ok());
    assert_eq!(
        bad(s.replace("\"scope\":\"reboot\"", "\"scope\":\"service\"")),
        Code::BadManifest
    );
    assert_eq!(
        bad(s.replace("\"restart\":\"reboot\"", "\"restart\":\"service\"")),
        Code::BadManifest
    );
}
