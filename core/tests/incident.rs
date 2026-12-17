//! Incident manifests (API.md §9.3): build, sign with the device key, verify, and every kind of
//! tampering the verifier must catch and locate.

use std::io::Write as _;

use dtt_core::encoding::random_bytes;
use dtt_core::incident::{
    self, DeviceKey, Hashed, Manifest, ManifestBuilder, ManifestEnvelope, ManifestInfo,
    manifest_bytes,
};

const FRAGMENTS: [usize; 5] = [120, 4000, 3500, 64, 9000];

fn signed_clip(key: &DeviceKey) -> (Vec<u8>, Vec<u8>, [u8; 64], Manifest) {
    let mut b = ManifestBuilder::new(ManifestInfo {
        camera_id: "93a075e27a7b7052".into(),
        device_key_id: key.key_id(),
        clip_id: "Event/EV20261218-100002-000502".into(),
        reason: "gsensor".into(),
        path: "Event/Front/EV20261218-100002-000502F.mp4".into(),
        time_valid: true,
        started_at: "2026-12-18T10:00:00Z".into(),
    });
    let mut file = Vec::new();
    for (i, n) in FRAGMENTS.iter().enumerate() {
        let frag: Vec<u8> = (0..*n).map(|j| (i * 31 + j * 7) as u8).collect();
        let mode = if i < 2 { Hashed::CatchUp } else { Hashed::Live };
        b.add_fragment(&frag, mode, "2026-12-18T10:00:02Z");
        file.extend_from_slice(&frag);
    }
    let m = b.finish("2026-12-18T10:01:02Z", "2026-12-18T10:01:03Z");
    let bytes = manifest_bytes(&m);
    let sig = key.sign(&bytes);
    (file, bytes, sig, m)
}

fn resign(key: &DeviceKey, m: &Manifest) -> (Vec<u8>, [u8; 64]) {
    let bytes = manifest_bytes(m);
    let sig = key.sign(&bytes);
    (bytes, sig)
}

#[test]
fn valid_clip_verifies_in_memory_and_from_a_file() {
    let key = DeviceKey::generate();
    let (file, manifest, sig, m) = signed_clip(&key);
    assert_eq!(m.file.size_bytes, file.len() as u64);
    assert_eq!(m.fragments.len(), FRAGMENTS.len());
    let v = incident::verify(&manifest, &sig, &key.public_key(), &file);
    assert!(v.is_valid(), "{v:?}");
    assert_eq!(v.fragments_ok, vec![true; FRAGMENTS.len()]);

    let dir = std::env::temp_dir().join(format!("dtt-core-incident-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clip.mp4");
    std::fs::File::create(&path)
        .unwrap()
        .write_all(&file)
        .unwrap();
    let v = incident::verify_reader(
        &manifest,
        &sig,
        &key.public_key(),
        std::fs::File::open(&path).unwrap(),
    )
    .unwrap();
    assert!(v.is_valid());
    std::fs::remove_dir_all(&dir).unwrap();

    // The envelope of GET /api/v1/manifest carries the same bytes.
    let env = ManifestEnvelope::new(&manifest, &sig, &key.key_id());
    let json = serde_json::to_string(&env).unwrap();
    let back: ManifestEnvelope = serde_json::from_str(&json).unwrap();
    assert_eq!(back, env);
}

#[test]
fn flipped_byte_is_located() {
    let key = DeviceKey::generate();
    let (mut file, manifest, sig, _) = signed_clip(&key);
    for target in 0..FRAGMENTS.len() {
        let offset: usize = FRAGMENTS[..target].iter().sum::<usize>() + FRAGMENTS[target] / 2;
        file[offset] ^= 0x80;
        let v = incident::verify(&manifest, &sig, &key.public_key(), &file);
        let want: Vec<bool> = (0..FRAGMENTS.len()).map(|i| i != target).collect();
        assert!(v.signature_ok && v.layout_ok && !v.file_ok);
        assert_eq!(v.fragments_ok, want, "fragment {target}");
        assert!(!v.is_valid());
        file[offset] ^= 0x80;
    }
}

#[test]
fn truncated_and_extended_files() {
    let key = DeviceKey::generate();
    let (file, manifest, sig, _) = signed_clip(&key);
    let short = &file[..file.len() - 10];
    let v = incident::verify(&manifest, &sig, &key.public_key(), short);
    assert!(v.signature_ok && !v.layout_ok && !v.file_ok);
    assert_eq!(v.fragments_ok, vec![true, true, true, true, false]);

    let mut long = file.clone();
    long.push(0);
    let v = incident::verify(&manifest, &sig, &key.public_key(), &long);
    assert!(v.signature_ok && !v.layout_ok && !v.file_ok);
    assert_eq!(v.fragments_ok, vec![true; FRAGMENTS.len()]);
}

#[test]
fn manifest_edits_wrong_key_and_bad_signatures_stop_at_step_1() {
    let key = DeviceKey::generate();
    let (file, manifest, sig, _) = signed_clip(&key);
    let stop = |v: &incident::Verification| {
        assert!(!v.signature_ok, "{v:?}");
        assert!(v.fragments_ok.is_empty() && !v.file_ok && !v.is_valid());
    };
    // One byte of the manifest changed.
    let mut edited = manifest.clone();
    let at = edited.len() / 2;
    edited[at] ^= 1;
    stop(&incident::verify(&edited, &sig, &key.public_key(), &file));
    // Another camera's key.
    let other = DeviceKey::generate();
    stop(&incident::verify(
        &manifest,
        &sig,
        &other.public_key(),
        &file,
    ));
    // Signed by the other key: the signature checks out with that key, but the manifest names
    // a different device key id.
    let other_sig = other.sign(&manifest);
    stop(&incident::verify(
        &manifest,
        &other_sig,
        &other.public_key(),
        &file,
    ));
    // Truncated or corrupted signatures.
    stop(&incident::verify(
        &manifest,
        &sig[..63],
        &key.public_key(),
        &file,
    ));
    let mut bad = sig;
    bad[0] ^= 1;
    stop(&incident::verify(&manifest, &bad, &key.public_key(), &file));
    // Not a curve point as the key.
    stop(&incident::verify(&manifest, &sig, &[0xff; 32], &file));
}

#[test]
fn signed_but_inconsistent_manifests() {
    let key = DeviceKey::generate();
    let (file, _, _, m) = signed_clip(&key);

    // A gap between fragments.
    let mut gap = m.clone();
    gap.fragments[2].offset += 1;
    let (bytes, sig) = resign(&key, &gap);
    let v = incident::verify(&bytes, &sig, &key.public_key(), &file);
    assert!(v.signature_ok && v.manifest_ok && !v.layout_ok && !v.is_valid());
    assert!(!v.fragments_ok[2] && v.fragments_ok[0] && v.fragments_ok[1]);
    assert!(v.file_ok, "the whole file still matches");

    // A wrong size_bytes.
    let mut size = m.clone();
    size.file.size_bytes += 1;
    let (bytes, sig) = resign(&key, &size);
    let v = incident::verify(&bytes, &sig, &key.public_key(), &file);
    assert!(!v.layout_ok && !v.file_ok);

    // Unknown format or hash algorithm: not checked further.
    for edit in [0, 1] {
        let mut u = m.clone();
        if edit == 0 {
            u.format = "dtt-incident-manifest-v9".into();
        } else {
            u.hash_alg = "blake3".into();
        }
        let (bytes, sig) = resign(&key, &u);
        let v = incident::verify(&bytes, &sig, &key.public_key(), &file);
        assert!(v.signature_ok && !v.manifest_ok && v.fragments_ok.is_empty());
    }

    // A fragment hash that lies.
    let mut lie = m.clone();
    lie.fragments[1].sha256 = dtt_core::encoding::hex(&random_bytes::<32>());
    let (bytes, sig) = resign(&key, &lie);
    let v = incident::verify(&bytes, &sig, &key.public_key(), &file);
    assert_eq!(v.fragments_ok, vec![true, false, true, true, true]);
    assert!(v.file_ok && !v.is_valid());
}

#[test]
fn device_key_seed_round_trip() {
    let key = DeviceKey::generate();
    let again = DeviceKey::from_seed(&key.seed());
    assert_eq!(again.public_key(), key.public_key());
    assert_eq!(again.key_id(), key.key_id());
    assert!(!format!("{key:?}").contains(&dtt_core::encoding::hex(&*key.seed())));
}
