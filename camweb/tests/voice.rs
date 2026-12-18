//! Voice packs (API.md §10.6): `GET /api/v1/voice`, `PUT`/`DELETE /api/v1/voice/pack`, over raw
//! signed HTTP and through dtt-core's client, against camweb in mock mode.

mod common;

use std::os::unix::fs::MetadataExt as _;

use common::{Opts, TestServer, api, get, request, signed_headers, test_server, test_server_opts};
use dtt_core::client::{CameraAction, ClientError, VoiceStatus};
use dtt_core::voicepack::{self, MAX_PACK_BYTES, REQUIRED_CLIPS};
use serde_json::{Value, json};

/// A valid 16 kHz mono IMA ADPCM clip of `samples` samples (one 256-byte block per 505).
fn test_clip(samples: u32) -> Vec<u8> {
    let blocks = (samples as usize).div_ceil(505).max(1);
    let data_len = blocks * 256;
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&((4 + 28 + 12 + 8 + data_len) as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&20u32.to_le_bytes());
    for v in [0x11u16, 1] {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(&16_000u32.to_le_bytes());
    w.extend_from_slice(&8110u32.to_le_bytes());
    for v in [256u16, 4, 2, 505] {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(b"fact");
    w.extend_from_slice(&4u32.to_le_bytes());
    w.extend_from_slice(&samples.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data_len as u32).to_le_bytes());
    w.extend(std::iter::repeat_n(0x11u8, data_len));
    w
}

/// A complete pack (every required clip) in `language`.
fn pack(language: &str, label: &str, samples: u32) -> Vec<u8> {
    let clips: Vec<(String, Vec<u8>)> = REQUIRED_CLIPS
        .iter()
        .map(|id| (id.to_string(), test_clip(samples)))
        .collect();
    voicepack::build(language, label, "test:voice", &clips).expect("build pack")
}

/// `pack` with one byte of clip `id`'s audio flipped.
fn damaged(pack: &[u8], id: &str) -> Vec<u8> {
    let p = voicepack::parse(pack).expect("valid pack");
    let i = p
        .header
        .clips
        .iter()
        .position(|c| c.id == id)
        .expect("clip");
    let (off, len) = p.spans[i];
    let mut out = pack.to_vec();
    out[off + len - 1] ^= 0x01;
    out
}

fn api_err(e: &ClientError) -> (u16, &str) {
    match e {
        ClientError::Api { status, code, .. } => (*status, code.as_str()),
        other => panic!("not an API error: {other:?}"),
    }
}

fn active_file(ts: &TestServer) -> std::path::PathBuf {
    ts.dir
        .path()
        .join("data")
        .join("voice")
        .join("active.dttvoice")
}

/// What `GET` says with no built-in pack file and nothing installed.
fn assert_builtin_missing(v: &VoiceStatus) {
    assert_eq!(v.active.id, None);
    assert_eq!(
        (
            v.active.language.as_str(),
            v.active.label.as_str(),
            v.active.builtin,
            v.active.clips
        ),
        ("en", "English", true, 0)
    );
    assert_eq!(v.active.source, None);
    assert_eq!(v.builtin.id, None);
    assert_eq!(
        (v.builtin.language.as_str(), v.builtin.label.as_str()),
        ("en", "English")
    );
}

#[test]
fn get_without_a_builtin_pack() {
    let ts = test_server();
    let h = get(ts.addr, "/api/v1/hello").json();
    assert!(
        h["features"].as_array().unwrap().contains(&json!("voice")),
        "{h}"
    );
    let phone = ts.pair("Pixel");
    let signer = ts.signer(&phone.kid, phone.key);
    let r = ts.signed(&signer, "GET", "/api/v1/voice", None, &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json();
    assert_eq!(
        v["active"],
        json!({"id": null, "language": "en", "label": "English", "source": null,
               "builtin": true, "clips": 0})
    );
    assert_eq!(
        v["builtin"],
        json!({"id": null, "language": "en", "label": "English"})
    );
    assert_eq!(v["required"], json!(REQUIRED_CLIPS));
    assert_eq!(v["max_bytes"], json!(1_572_864));
    assert_builtin_missing(&phone.client.voice_status().expect("status"));

    // A damaged built-in pack is ignored the same way.
    std::fs::write(ts.voice_builtin(), b"DTTVOX01 not really").unwrap();
    assert_builtin_missing(&phone.client.voice_status().expect("status"));
}

#[test]
fn install_reinstall_damaged_too_large_and_reset() {
    let ts = test_server();
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    let hi = pack("hi", "हिन्दी · Ritu", 800);
    let id = voicepack::sha256_hex(&hi);

    let v = c.voice_install(&hi).expect("install");
    assert_eq!(v.active.id.as_deref(), Some(id.as_str()));
    assert_eq!(
        (
            v.active.language.as_str(),
            v.active.label.as_str(),
            v.active.builtin,
            v.active.clips as usize
        ),
        ("hi", "हिन्दी · Ritu", false, REQUIRED_CLIPS.len())
    );
    assert_eq!(v.active.source.as_deref(), Some("test:voice"));
    assert_eq!(v.builtin.id, None);
    assert_eq!(c.voice_status().expect("status"), v);
    let file = active_file(&ts);
    assert_eq!(std::fs::read(&file).unwrap(), hi);
    assert!(!file.with_file_name("active.dttvoice.tmp").exists());
    let before = std::fs::metadata(&file).unwrap();
    assert_eq!(before.mode() & 0o777, 0o600);

    // The same pack again: 200, nothing rewritten.
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(c.voice_install(&hi).expect("again"), v);
    let after = std::fs::metadata(&file).unwrap();
    assert_eq!(
        (after.ino(), after.mtime_nsec(), after.mtime()),
        (before.ino(), before.mtime_nsec(), before.mtime())
    );

    // A damaged pack is refused with the reason; the installed one stays.
    let bad = damaged(&pack("ta", "தமிழ்", 800), "digit_4");
    let e = c.voice_install(&bad).expect_err("damaged");
    assert_eq!(api_err(&e), (400, "bad_voice_pack"));
    assert!(
        e.to_string().contains("clip digit_4: sha256 differs"),
        "{e}"
    );
    let signer = ts.signer(&phone.kid, phone.key);
    let r = ts.signed(
        &signer,
        "PUT",
        "/api/v1/voice/pack",
        Some(&bad),
        &[("Content-Type", "application/octet-stream")],
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "bad_voice_pack");
    assert_eq!(
        r.json()["error"]["details"],
        json!({"reason": "clip digit_4: sha256 differs"})
    );
    for junk in [&b""[..], b"not a pack", &hi[..hi.len() - 1]] {
        let e = c.voice_install(junk).expect_err("junk");
        assert_eq!(api_err(&e), (400, "bad_voice_pack"));
    }
    assert_eq!(c.voice_status().expect("status"), v);
    assert_eq!(std::fs::read(&file).unwrap(), hi);

    // Over 1.5 MiB: 413 from the camera; the client refuses before sending.
    let big = vec![0u8; MAX_PACK_BYTES + 1];
    let r = ts.signed(
        &signer,
        "PUT",
        "/api/v1/voice/pack",
        Some(&big),
        &[("Content-Type", "application/octet-stream")],
    );
    assert_eq!(r.status, 413, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "too_large");
    assert!(matches!(
        c.voice_install(&big),
        Err(ClientError::InvalidInput(_))
    ));
    assert_eq!(c.voice_status().expect("status"), v);

    // A body that does not match its signature.
    let (h, _) = signed_headers(&signer, "PUT", "/api/v1/voice/pack", &hi);
    let mut hdrs: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    hdrs.push(("X-Camweb", "1"));
    let other = pack("de", "Deutsch", 800);
    let r = request(ts.addr, "PUT", "/api/v1/voice/pack", &hdrs, Some(&other));
    assert_eq!(r.status, 401, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "bad_signature");
    assert_eq!(c.voice_status().expect("status"), v);

    // Another pack replaces it.
    let de = c.voice_install(&other).expect("install de");
    assert_eq!(de.active.language, "de");
    assert_eq!(std::fs::read(&file).unwrap(), other);

    // DELETE: the built-in pack again; DELETE again is fine.
    let r = c.voice_reset().expect("reset");
    assert_builtin_missing(&r);
    assert!(!file.exists());
    assert_builtin_missing(&c.voice_reset().expect("reset again"));
    assert_builtin_missing(&c.voice_status().expect("status"));
}

#[test]
fn builtin_pack_and_damaged_active_file() {
    let ts = test_server();
    let en = pack("en", "English · Simran", 600);
    let en_id = voicepack::sha256_hex(&en);
    std::fs::write(ts.voice_builtin(), &en).unwrap();
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    let v = c.voice_status().expect("status");
    assert_eq!(v.builtin.id.as_deref(), Some(en_id.as_str()));
    assert_eq!(v.builtin.label, "English · Simran");
    assert_eq!(v.active.id.as_deref(), Some(en_id.as_str()));
    assert!(v.active.builtin);
    assert_eq!(v.active.clips as usize, REQUIRED_CLIPS.len());

    // Installing the built-in pack while it is active changes nothing.
    assert_eq!(c.voice_install(&en).expect("install en"), v);
    assert!(!active_file(&ts).exists());

    // Over a phone's pack, the built-in pack's bytes put the built-in pack back.
    let hi = pack("hi", "हिन्दी", 600);
    let w = c.voice_install(&hi).expect("install hi");
    assert!(!w.active.builtin);
    assert_eq!(w.builtin, v.builtin);
    assert_eq!(c.voice_install(&en).expect("install en"), v);
    assert!(!active_file(&ts).exists());

    // A damaged active file (written behind camweb's back) counts as absent.
    c.voice_install(&hi).expect("install hi");
    std::fs::write(active_file(&ts), b"garbage").unwrap();
    assert_eq!(c.voice_status().expect("status"), v);
    // And it can be replaced or removed.
    assert_eq!(c.voice_install(&hi).expect("install hi"), w);
    assert_eq!(c.voice_reset().expect("reset"), v);
}

#[test]
fn factory_reset_removes_the_pack() {
    let ts = test_server();
    let phone = ts.pair("Pixel");
    phone
        .client
        .voice_install(&pack("hi", "हिन्दी", 600))
        .expect("install");
    assert!(active_file(&ts).exists());
    phone
        .client
        .action(CameraAction::FactoryReset, true)
        .expect("factory reset");
    assert!(!active_file(&ts).exists());
    let again = ts.pair("Pixel again");
    assert_builtin_missing(&again.client.voice_status().expect("status"));
}

#[test]
fn authentication_browser_session_and_phase1() {
    let ts = test_server();
    for (method, body) in [
        ("GET", None),
        ("PUT", Some(pack("hi", "हिन्दी", 600))),
        ("DELETE", None),
    ] {
        let path = if method == "GET" {
            "/api/v1/voice"
        } else {
            "/api/v1/voice/pack"
        };
        let r = request(ts.addr, method, path, &[("X-Camweb", "1")], body.as_deref());
        assert_eq!(r.status, 401, "{method}: {}", r.text());
        assert_eq!(r.json()["error"]["code"], "auth_required");
    }
    assert!(!active_file(&ts).exists());

    // A browser session may install and reset too.
    let cookie = ts.browser_login("Firefox");
    let hi = pack("hi", "हिन्दी", 600);
    let r = request(
        ts.addr,
        "PUT",
        "/api/v1/voice/pack",
        &[("Cookie", &cookie), ("X-Camweb", "1")],
        Some(&hi),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["active"]["id"], json!(voicepack::sha256_hex(&hi)));
    let r = request(
        ts.addr,
        "DELETE",
        "/api/v1/voice/pack",
        &[("Cookie", &cookie), ("X-Camweb", "1")],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["active"]["builtin"], Value::Bool(true));

    // Phase 1 (stock recorder) does not offer voice packs.
    let p1 = test_server_opts(Opts {
        phase1: true,
        ..Opts::default()
    });
    let cookie = p1.browser_login("Firefox");
    let r = request(
        p1.addr,
        "GET",
        "/api/v1/voice",
        &[("Cookie", &cookie)],
        None,
    );
    assert_eq!(r.status, 501, "{}", r.text());
    let h = api(p1.addr, "GET", "/api/v1/hello", None, false).json();
    assert!(!h["features"].as_array().unwrap().contains(&json!("voice")));
}
