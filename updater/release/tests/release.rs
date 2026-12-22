//! dtt-release end to end: prepare → sign (key file and SSH agent) → pack → the
//! camera-side verification accepts it; FIDO keys are refused.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;

use dtt_release::{Input, ReleaseSpec, agent, pack, prepare, sign_with_seed};
use dtt_updater::keys::{self, Keyring};
use dtt_updater::package::Package;
use ed25519_dalek::{Signer, SigningKey};

fn spec<'a>(key_id: &'a str) -> ReleaseSpec<'a> {
    ReleaseSpec {
        version: "1.2.0",
        counter: 42,
        min_counter: 40,
        hardware: vec!["A800S-1".into()],
        created_at: "2026-12-18T12:00:00Z",
        release_key_id: key_id,
    }
}

fn data(seed: u8, n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(seed) ^ (i / 97) as u8)
        .collect()
}

/// A directory of one test, removed when the test is done with it. Kept after a failed test.
struct TempDir(std::path::PathBuf);

impl std::ops::Deref for TempDir {
    type Target = std::path::PathBuf;
    fn deref(&self) -> &std::path::PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn tmp(tag: &str) -> TempDir {
    let d = std::env::temp_dir().join(format!("dtt-release-test-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

#[test]
fn prepare_sign_pack_verify_with_a_key_file() {
    let seed = [3u8; 32];
    let (_, vk) = sign_with_seed(&seed, b"");
    let id = keys::key_id(vk.as_bytes());
    let old = data(5, 200_000);
    let mut new = old.clone();
    new[100] = 1;
    let (manifest, payloads) = prepare(
        &spec(&id),
        &[Input {
            name: "slot",
            content: &new,
            base: Some(&old),
        }],
    )
    .unwrap();
    let m = dtt_updater::manifest::Manifest::parse(&manifest).unwrap();
    assert!(
        m.components[0].delta.is_some(),
        "delta chosen because it is smaller"
    );
    let (sig, _) = sign_with_seed(&seed, &manifest);
    let (bytes, pkg_id) = pack(&manifest, &sig, &payloads).unwrap();
    assert_eq!(pkg_id.len(), 64);
    let p = Package::open(
        &mut std::io::Cursor::new(&bytes),
        &Keyring::from_hex_list(&dtt_updater::hex(vk.as_bytes())).unwrap(),
    )
    .unwrap();
    p.check_payloads(&mut std::io::Cursor::new(&bytes)).unwrap();
    // And the payload decodes to the new content against the old one.
    let mut out = Vec::new();
    dtt_updater::delta::decode_zstd(
        &payloads[0][..],
        Some(old),
        &mut out,
        new.len() as u64,
        dtt_updater::delta::DEFAULT_MAX_WINDOW,
    )
    .unwrap();
    assert_eq!(out, new);
}

/// A minimal SSH agent holding `keys` (blob type, Ed25519 key).
fn fake_agent(
    path: &std::path::Path,
    key: SigningKey,
    sk_only: bool,
) -> std::thread::JoinHandle<()> {
    let l = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        loop {
            let mut len = [0u8; 4];
            if s.read_exact(&mut len).is_err() {
                return;
            }
            let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
            s.read_exact(&mut body).unwrap();
            let reply = match body[0] {
                11 => {
                    let mut blob = Vec::new();
                    let t: &[u8] = if sk_only {
                        b"sk-ssh-ed25519@openssh.com"
                    } else {
                        b"ssh-ed25519"
                    };
                    blob.extend_from_slice(&(t.len() as u32).to_be_bytes());
                    blob.extend_from_slice(t);
                    blob.extend_from_slice(&32u32.to_be_bytes());
                    blob.extend_from_slice(key.verifying_key().as_bytes());
                    let mut r = vec![12];
                    r.extend_from_slice(&1u32.to_be_bytes());
                    r.extend_from_slice(&(blob.len() as u32).to_be_bytes());
                    r.extend_from_slice(&blob);
                    r.extend_from_slice(&4u32.to_be_bytes());
                    r.extend_from_slice(b"test");
                    r
                }
                13 => {
                    // string key_blob, string data, uint32 flags
                    let kb = u32::from_be_bytes(body[1..5].try_into().unwrap()) as usize;
                    let d0 = 5 + kb;
                    let dl = u32::from_be_bytes(body[d0..d0 + 4].try_into().unwrap()) as usize;
                    let msg = &body[d0 + 4..d0 + 4 + dl];
                    let sig = key.sign(msg).to_bytes();
                    let mut sb = Vec::new();
                    sb.extend_from_slice(&11u32.to_be_bytes());
                    sb.extend_from_slice(b"ssh-ed25519");
                    sb.extend_from_slice(&64u32.to_be_bytes());
                    sb.extend_from_slice(&sig);
                    let mut r = vec![14];
                    r.extend_from_slice(&(sb.len() as u32).to_be_bytes());
                    r.extend_from_slice(&sb);
                    r
                }
                _ => vec![5],
            };
            s.write_all(&(reply.len() as u32).to_be_bytes()).unwrap();
            s.write_all(&reply).unwrap();
        }
    })
}

#[test]
fn ssh_agent_signature_verifies_on_the_camera() {
    let dir = tmp("agent");
    let key = SigningKey::from_bytes(&[9u8; 32]);
    let pk = *key.verifying_key().as_bytes();
    let sock = dir.join("agent.sock");
    let h = fake_agent(&sock, key, false);
    let id = keys::key_id(&pk);
    let (manifest, payloads) = prepare(
        &spec(&id),
        &[Input {
            name: "camweb",
            content: &data(7, 10_000),
            base: None,
        }],
    )
    .unwrap();
    let sig = agent::sign(&sock, &pk, &keys::signed_message(&manifest)).unwrap();
    drop(h);
    let (bytes, _) = pack(&manifest, &sig, &payloads).unwrap();
    let kr = Keyring::from_hex_list(&dtt_updater::hex(&pk)).unwrap();
    assert!(Package::open(&mut std::io::Cursor::new(&bytes), &kr).is_ok());
}

#[test]
fn fido_sk_keys_are_refused_with_an_explanation() {
    let dir = tmp("agent-sk");
    let key = SigningKey::from_bytes(&[10u8; 32]);
    let pk = *key.verifying_key().as_bytes();
    let sock = dir.join("agent.sock");
    let _h = fake_agent(&sock, key, true);
    let e = agent::sign(&sock, &pk, b"x").unwrap_err();
    assert!(e.contains("FIDO"), "{e}");
}

/// Dash-cam SD set: prepare → sign → the site's check (`fwpack::sdset::verify`)
/// accepts it; an update-package signature over the same bytes does not.
#[test]
fn sdset_prepare_sign_verify() {
    use dtt_release::sdset::{
        SetSpec, prepare as set_prepare, sign_with_seed as set_sign, verify_dir,
    };
    let seed = [9u8; 32];
    let (_, pk) = set_sign(&seed, b"");
    let slot = data(7, 50_000);
    let mut misc = std::collections::BTreeMap::new();
    misc.insert("boot0_480x854.jpg".to_string(), data(3, 4000));
    let spec = SetSpec {
        set: "a800s-0.1.0",
        version: "0.1.0",
        counter: 1,
        created_at: "2026-12-19T00:00:00Z",
        public_key: &pk,
    };
    let manifest = set_prepare(&spec, &slot, &misc, &[]).unwrap();
    let (sig, _) = set_sign(&seed, &manifest);
    let files = |f: &str| -> Result<Vec<u8>, String> {
        Ok(match f {
            "slot.img" => slot.clone(),
            "boot0_480x854.jpg" => misc[f].clone(),
            _ => return Err(f.into()),
        })
    };
    let m = verify_dir(&manifest, &sig, &pk, &mut |f| files(f)).unwrap();
    assert_eq!(m.release_key_id, keys::key_id(&pk));
    // An update-manifest signature over the same bytes is not a set signature.
    let (pkg_sig, _) = sign_with_seed(&seed, &manifest);
    assert!(fwpack::sdset::verify(&manifest, &pkg_sig, &[pk]).is_err());
    // A changed file is refused.
    let e = verify_dir(&manifest, &sig, &pk, &mut |f| {
        let mut d = files(f)?;
        if f == "slot.img" {
            d[0] ^= 1;
        }
        Ok(d)
    })
    .unwrap_err();
    assert!(e.contains("slot.img"), "{e}");
    // No logo, no set.
    assert!(set_prepare(&spec, &slot, &Default::default(), &[]).is_err());
}
