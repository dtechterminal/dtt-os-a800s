//! Generates the DTT OS API v1 test vectors (docs/API.md) into `contracts/vectors/*.json`.
//!
//! ```sh
//! cargo run -p contract-vectors-gen             # (re)write the JSON files
//! cargo run -p contract-vectors-gen -- --check  # exit 1 if a file differs from what would be written
//! ```
//!
//! Every value is deterministic: keys, nonces and payloads are derived from fixed labels. The
//! primitives (SHA-256, HMAC, HKDF, ChaCha20-Poly1305, Ed25519) come from RustCrypto/dalek crates
//! and are pinned to their RFC test vectors before anything is written.

mod clip;
mod gps;
mod prim;
mod signing;

use prim::{
    aead_seal, b64u, base45, ed25519_public, ed25519_sign, ed25519_verify, hex, hkdf_expand,
    hkdf_extract, hmac_sha256, lv_cat, sha256, test_bytes, test_hex, utc,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Pairing key schedule (docs/API.md §3), starting from the SPAKE2 output key.
fn pairing() -> Value {
    let camera_id = test_hex("camera-id", 8);
    let sid = test_bytes("pair-sid", 16);
    // Stand-ins for the 33-byte spake2 messages (side byte 'A'/'B' + 32 bytes).
    let msg_a = [&[0x41u8][..], &test_bytes("spake2-msg-a", 32)].concat();
    let msg_b = [&[0x42u8][..], &test_bytes("spake2-msg-b", 32)].concat();
    let k = test_bytes("spake2-key", 32);
    let client_name = "Pixel 9 Pro";
    let kid = test_hex("kid-1", 8);

    let prk = hkdf_extract(&sid, &k);
    let k_conf = hkdf_expand(&prk, b"dtt-pair-v1 confirm", 32);
    let k_seal: [u8; 32] = hkdf_expand(&prk, b"dtt-pair-v1 seal", 32)
        .try_into()
        .unwrap();
    let api_key = hkdf_expand(&prk, b"dtt-pair-v1 api-key", 32);
    let confirm_input = lv_cat(&[b"client", &sid, &msg_a, &msg_b, client_name.as_bytes()]);
    let confirm = hmac_sha256(&k_conf, &confirm_input);
    let check = hkdf_expand(&prk, b"dtt-pair-v1 check", 4);
    let check_code = format!(
        "{:04}",
        u32::from_be_bytes(check.clone().try_into().unwrap()) % 10_000
    );

    let dev_pub = ed25519_public(&sha256(b"dtt test device key"));
    let bundle = json!({
        "v": 1,
        "kid": kid,
        "camera_id": camera_id,
        "camera_name": "DTT-A800S-3F9A",
        "ssid": "DTT-A800S-3F9A",
        "passphrase": "k7m2p-xq4rt-9hnwe-c3vja",
        "security": "wpa2-psk",
        "bssid": "02:3c:7a:91:3f:9a",
        "address": "192.168.1.1",
        "port": 8080,
        "device_key": b64u(&dev_pub),
        "device_key_id": hex(&sha256(&dev_pub)[..8]),
    });
    let bundle_bytes = serde_json::to_string(&bundle).unwrap();
    let aad = lv_cat(&[b"bundle", &sid, kid.as_bytes()]);
    let sealed = aead_seal(&k_seal, &[0u8; 12], bundle_bytes.as_bytes(), &aad);
    let mut tampered = sealed.clone();
    tampered[5] ^= 1;

    json!({
        "description": "Pairing key schedule, docs/API.md section 3. Starts from the SPAKE2 output key K \
                        (spake2 crate, Ed25519Group); msg_a/msg_b are fixed stand-ins here, the real ones \
                        come from the crate and are covered by its own tests. HKDF-SHA256; lv_cat = each \
                        part prefixed with its LEB128 length; AEAD = ChaCha20-Poly1305 with a 12-byte zero \
                        nonce (each seal key is used once). check_code (API revision 1.1) = \
                        HKDF-Expand(PRK, 'dtt-pair-v1 check', 4) as a big-endian u32 mod 10000, 4 digits. \
                        The key schedule is the same for both SPAKE2 passwords (QR secret or code).",
        "inputs": {
            "code": "492817",
            "spake2_identity_a": format!("dtt-a800s camera {camera_id}"),
            "spake2_identity_b": "dtt-a800s client",
            "camera_id": camera_id,
            "sid_b64u": b64u(&sid),
            "msg_a_b64u": b64u(&msg_a),
            "msg_b_b64u": b64u(&msg_b),
            "spake2_key_hex": hex(&k),
            "client_name": client_name,
            "kid": kid,
            "bundle_json": bundle_bytes,
        },
        "expected": {
            "hkdf_prk_hex": hex(&prk),
            "k_confirm_hex": hex(&k_conf),
            "k_seal_hex": hex(&k_seal),
            "api_key_hex": hex(&api_key),
            "confirm_input_hex": hex(&confirm_input),
            "client_confirm_b64u": b64u(&confirm),
            "check_bytes_hex": hex(&check),
            "check_code": check_code,
            "aad_hex": hex(&aad),
            "sealed_b64u": b64u(&sealed),
        },
        "reject": {
            "tampered_sealed_b64u": b64u(&tampered),
            "expected_error": "AEAD open fails; the client discards the session",
        },
    })
}

/// One pairing QR body (docs/API.md §3.1): camera_id, secret, BSSID, security, SSID, passphrase.
fn qr_body(id: &str, secret: &[u8], bssid: &[u8; 6], sec: u8, ssid: &[u8], pass: &[u8]) -> Vec<u8> {
    let mut b = prim::unhex(id);
    b.extend_from_slice(secret);
    b.extend_from_slice(bssid);
    b.push(sec);
    b.push(ssid.len() as u8);
    b.extend_from_slice(ssid);
    b.push(pass.len() as u8);
    b.extend_from_slice(pass);
    b
}

/// Pairing QR payloads (UI-12, docs/API.md §3.1): `DTT1:` + Base45 of the body.
fn pairing_qr() -> Value {
    let id = test_hex("camera-id", 8);
    let secret = test_bytes("pair-secret", 16);
    let mac = [0x02, 0x3c, 0x7a, 0x91, 0x3f, 0x9a];
    let sec_names = ["wpa2-psk", "wpa3-sae-transition", "wpa3-sae"];
    let valid_inputs: Vec<(&str, u8, String, String)> = vec![
        (
            "dtt_hotspot",
            0,
            "DTT-A800S-3F9A".into(),
            "k7m2p-xq4rt-9hnwe-c3vja".into(),
        ),
        (
            "stock_70mai_ssid_phase1",
            0,
            "70mai_A800S_2C4F".into(),
            "12345678".into(),
        ),
        (
            "wpa3_transition",
            1,
            "DTT-A800S-3F9A".into(),
            "k7m2p-xq4rt-9hnwe-c3vja".into(),
        ),
        // 32 bytes of UTF-8 (é is 2 bytes) and the longest passphrase.
        (
            "longest_fields",
            2,
            format!("Caf\u{e9}-{}", "x".repeat(26)),
            " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^".into(),
        ),
    ];
    let mut valid = Vec::new();
    for (name, sec, ssid, pass) in &valid_inputs {
        assert!(ssid.len() <= 32 && (8..=63).contains(&pass.len()), "{name}");
        let body = qr_body(&id, &secret, &mac, *sec, ssid.as_bytes(), pass.as_bytes());
        let payload = format!("DTT1:{}", base45(&body));
        valid.push(json!({
            "name": name,
            "payload": payload,
            "body_hex": hex(&body),
            "expected": {
                "camera_id": id,
                "secret_hex": hex(&secret),
                "spake2_password_hex": hex(&secret),
                "bssid": "02:3c:7a:91:3f:9a",
                "security": sec_names[*sec as usize],
                "ssid": ssid,
                "passphrase": pass,
                "ssid_suffix": ssid.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>(),
            },
        }));
    }
    let good = qr_body(
        &id,
        &secret,
        &mac,
        0,
        b"DTT-A800S-3F9A",
        b"k7m2p-xq4rt-9hnwe-c3vja",
    );
    let enc = |b: &[u8]| format!("DTT1:{}", base45(b));
    let with = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut b = good.clone();
        f(&mut b);
        enc(&b)
    };
    let ssid_at = 8 + 16 + 6 + 1;
    let pass_at = ssid_at + 1 + 14;
    let reject = vec![
        json!({"name": "wifi_qr_code", "payload": "WIFI:T:WPA;S:DTT-A800S-3F9A;P:k7m2p-xq4rt-9hnwe-c3vja;;", "error": "not_dtt"}),
        json!({"name": "future_version", "payload": format!("DTT2:{}", base45(&good)), "error": "not_dtt"}),
        json!({"name": "lower_case_prefix", "payload": format!("dtt1:{}", base45(&good)), "error": "not_dtt"}),
        json!({"name": "lower_case_base45", "payload": format!("DTT1:{}", base45(&good).to_lowercase()), "error": "bad_base45"}),
        json!({"name": "base45_group_over_65535", "payload": format!("DTT1:GGW{}", base45(&good)), "error": "bad_base45"}),
        json!({"name": "base45_single_trailing_char", "payload": format!("{}0", enc(&good)), "error": "bad_base45"}),
        json!({"name": "truncated", "payload": enc(&good[..good.len() - 1]), "error": "bad_body"}),
        json!({"name": "trailing_byte", "payload": with(&|b| b.push(0)), "error": "bad_body"}),
        json!({"name": "unknown_security", "payload": with(&|b| b[30] = 3), "error": "bad_body"}),
        json!({"name": "empty_ssid", "payload": enc(&qr_body(&id, &secret, &mac, 0, b"", b"k7m2p-xq4rt-9hnwe-c3vja")), "error": "bad_body"}),
        json!({"name": "ssid_33_bytes", "payload": enc(&qr_body(&id, &secret, &mac, 0, &[b'a'; 33], b"k7m2p-xq4rt-9hnwe-c3vja")), "error": "bad_body"}),
        json!({"name": "ssid_not_utf8", "payload": with(&|b| b[ssid_at + 1] = 0xff), "error": "bad_body"}),
        json!({"name": "passphrase_7_chars", "payload": enc(&qr_body(&id, &secret, &mac, 0, b"DTT-A800S-3F9A", b"1234567")), "error": "bad_body"}),
        json!({"name": "passphrase_control_char", "payload": with(&|b| b[pass_at + 2] = 0x0a), "error": "bad_body"}),
    ];
    json!({
        "description": "Pairing QR code payloads (UI-12, docs/API.md section 3.1). Text = 'DTT1:' + Base45 (RFC 9285) \
                        of the body: camera_id (8 bytes), pairing secret (16), BSSID (6), security (1: 0 wpa2-psk, \
                        1 wpa3-sae-transition, 2 wpa3-sae), SSID length (1, 1-32) + SSID (UTF-8), passphrase \
                        length (1, 8-63) + passphrase (printable ASCII), nothing after. The QR method's SPAKE2 \
                        password is the 16 secret bytes; the fallback code's is its 6 ASCII digits. Every \
                        character is in the QR alphanumeric set. Reject errors: not_dtt (other prefix), \
                        bad_base45, bad_body.",
        "base45_rfc9285": [
            {"plain_utf8": "AB", "base45": "BB8"},
            {"plain_utf8": "Hello!!", "base45": "%69 VD92EX0"},
            {"plain_utf8": "base-45", "base45": "UJCLQE7W581"},
            {"plain_utf8": "ietf!", "base45": "QED8WEX0"},
        ],
        "valid": valid,
        "reject": reject,
    })
}

/// Example messages on the events WebSocket (docs/API.md §5).
fn events() -> Value {
    let stream = test_hex("stream-1", 8);
    let t0: i64 = 1_797_584_400;
    let gps = json!({"fix": "3d", "satellites": 11, "lat": 52.520008, "lon": 13.404954,
                     "speed_mps": 13.9, "heading_deg": 87, "hdop": 0.9});
    let recording = json!({"state": "recording", "mode": "normal", "audio": false,
                           "since": utc(t0 - 5300), "event_active": false});
    let state = json!({
        "device": {"camera_id": test_hex("camera-id", 8), "model": "A800S", "os_version": "0.1.0",
                   "api_revision": "1.0", "uptime_s": 5400, "time": utc(t0), "time_valid": true,
                   "time_source": "gps", "utc_offset_s": 3600, "epoch": test_hex("epoch-1", 8)},
        "recording": recording,
        "cameras": {"front": {"state": "ok", "resolution": "3840x2160", "fps": 30, "codec": "h265"},
                    "rear": {"state": "ok", "resolution": "1920x1080", "fps": 30, "codec": "h265"}},
        "sd": {"state": "ok", "total_bytes": 127_865_454_592_u64, "free_bytes": 3_221_225_472_u64,
               "protected_bytes": 2_147_483_648_u64, "write_latency_ms": 18, "loop_ok": true},
        "gps": gps,
        "thermal": {"step": 0, "step_name": "normal", "soc_c": 62.5, "battery_c": 41.0, "actions": []},
        "power": {"source": "acc", "acc": true, "parking": false, "battery": {"mv": 4120, "charging": true}},
        "wifi": {"mode": "hotspot", "band": "5ghz", "channel": 36, "clients": 1,
                 "home": {"configured": true, "connected": false}},
        "activity": {"live_viewers": 0, "downloads": 0, "downloads_throttled": false, "event_clients": 1},
        "update": {"state": "idle"},
    });
    let mut gps2 = gps.clone();
    gps2["lat"] = json!(52.520127);
    gps2["lon"] = json!(13.405131);
    gps2["speed_mps"] = json!(14.2);
    let mut rec2 = recording.clone();
    rec2["event_active"] = json!(true);
    let msg = |typ: &str, seq: u64, dt: i64, data: Value| json!({"type": typ, "stream": stream, "seq": seq, "time": utc(t0 + dt), "data": data});
    let messages = vec![
        msg("snapshot", 41, 0, state),
        msg("state", 42, 1, json!({"gps": gps2})),
        msg(
            "event",
            43,
            2,
            json!({"kind": "gsensor", "history_id": 118, "g_peak": 2.7, "parking": false,
                                   "clip_ids": ["Event/EV20261218-100002-000502"]}),
        ),
        msg("state", 44, 2, json!({"recording": rec2})),
        msg(
            "event",
            45,
            30,
            json!({"kind": "heat", "history_id": 119, "step": 2, "previous_step": 1,
                                    "actions": ["screen_dim", "live_off", "downloads_paused"]}),
        ),
        msg(
            "event",
            46,
            31,
            json!({"kind": "storage", "history_id": 120, "level": "warning",
                                    "reason": "low_space", "free_bytes": 1_073_741_824_u64}),
        ),
        msg(
            "event",
            47,
            40,
            json!({"kind": "moment_marked", "history_id": 121, "moment_id": 7,
                                    "clip_ids": ["Event/MK20261218-100030-000503", "Event/MK20261218-100130-000504"]}),
        ),
        msg(
            "event",
            48,
            50,
            json!({"kind": "power", "history_id": 122, "change": "acc_off", "parking_in_s": 300}),
        ),
        msg(
            "event",
            49,
            60,
            json!({"kind": "epoch_changed", "epoch": test_hex("epoch-2", 8), "reason": "clock_set"}),
        ),
        json!({"type": "heartbeat", "stream": stream, "seq": 49, "time": utc(t0 + 75)}),
        json!({"type": "resumed", "stream": stream, "seq": 45, "replay": 4, "time": utc(t0 + 80)}),
    ];
    json!({
        "description": "Messages on the /api/v1/events WebSocket (docs/API.md section 5): one JSON object per \
                        text frame. A 'state' message replaces whole sections. 'resumed' is sent first on a \
                        successful resume (here: since=45) and is followed by the replayed messages 46..49 \
                        with their original seq.",
        "messages": messages,
    })
}

/// Signed incident manifest (docs/API.md §9.3).
fn incident() -> Value {
    let camera_id = test_hex("camera-id", 8);
    let seed = sha256(b"dtt test device key");
    let dev_pub = ed25519_public(&seed);
    let dev_kid = hex(&sha256(&dev_pub)[..8]);
    let lengths = [96usize, 333, 257, 301]; // fragment 0 = init segment, then moof+mdat pairs
    let frags: Vec<Vec<u8>> = lengths
        .iter()
        .enumerate()
        .map(|(i, n)| test_bytes(&format!("fragment-{i}"), *n))
        .collect();
    let data = frags.concat();
    let t0: i64 = 1_797_588_002;
    let mut off = 0;
    let mut fl = Vec::new();
    for (i, fb) in frags.iter().enumerate() {
        fl.push(json!({"i": i, "offset": off, "length": fb.len(), "sha256": hex(&sha256(fb)),
                       "hashed": if i < 2 { "catch_up" } else { "live" }, "at": utc(t0 + i as i64)}));
        off += fb.len();
    }
    let manifest = json!({
        "format": "dtt-incident-manifest-v1",
        "camera_id": camera_id,
        "device_key_id": dev_kid,
        "clip_id": "Event/EV20261218-100002-000502",
        "reason": "gsensor",
        "file": {"path": "Event/Front/EV20261218-100002-000502F.mp4", "size_bytes": data.len(),
                 "sha256": hex(&sha256(&data))},
        "hash_alg": "sha256",
        "time_valid": true,
        "started_at": utc(t0 - 2),
        "closed_at": utc(t0 + 60),
        "fragments": fl,
        "signed_at": utc(t0 + 61),
    });
    let mut mbytes = to_pretty(&manifest, b" ");
    mbytes.push(b'\n');
    let sig = ed25519_sign(&seed, &mbytes);
    assert!(ed25519_verify(&dev_pub, &mbytes, &sig));

    let mut bad_file = data.clone();
    bad_file[lengths[0] + lengths[1] + 10] ^= 0xff; // inside fragment 2
    let bad_manifest = String::from_utf8(mbytes.clone())
        .unwrap()
        .replace("\"reason\": \"gsensor\"", "\"reason\": \"manual\"")
        .into_bytes();
    assert!(bad_manifest != mbytes && !ed25519_verify(&dev_pub, &bad_manifest, &sig));

    json!({
        "description": "Incident manifest (docs/API.md section 9.3). The manifest is verified as raw bytes (no \
                        JSON canonicalisation): Ed25519 over manifest bytes with the camera's device key, then \
                        each fragment's SHA-256 over file[offset:offset+length], fragments contiguous from 0 to \
                        size_bytes, then the whole-file SHA-256. The test device key is derived from a fixed \
                        label; never use it.",
        "device_key": {"seed_hex_TEST_ONLY": hex(&seed), "public_b64u": b64u(&dev_pub), "key_id": dev_kid},
        "file_hex": hex(&data),
        "envelope": {"manifest": b64u(&mbytes), "signature": b64u(&sig), "device_key_id": dev_kid},
        "manifest_text": String::from_utf8(mbytes).unwrap(),
        "expected": {"signature_ok": true, "fragments_ok": vec![true; frags.len()], "file_ok": true},
        "tampered": [
            {"name": "file_byte_flipped_in_fragment_2", "file_hex": hex(&bad_file),
             "expected": {"signature_ok": true, "fragments_ok": [true, true, false, true], "file_ok": false}},
            {"name": "manifest_edited", "manifest": b64u(&bad_manifest),
             "expected": {"signature_ok": false,
                          "note": "stop: fragment results are meaningless without a valid signature"}},
        ],
    })
}

fn to_pretty(v: &Value, indent: &[u8]) -> Vec<u8> {
    use serde::Serialize as _;
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut out,
        serde_json::ser::PrettyFormatter::with_indent(indent),
    );
    v.serialize(&mut ser).expect("serialize JSON");
    out
}

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("gen/ has a parent")
        .to_path_buf()
}

/// One output file and the function that builds its contents.
type Output = (&'static str, fn() -> Value);

fn main() -> ExitCode {
    prim::self_test();
    let check = std::env::args().skip(1).any(|a| a == "--check");
    let outputs: [Output; 7] = [
        ("hmac.json", signing::vectors),
        ("clip_names.json", clip::vectors),
        ("gps_lines.json", gps::vectors),
        ("pairing.json", pairing),
        ("pairing_qr.json", pairing_qr),
        ("events.json", events),
        ("incident_manifest.json", incident),
    ];
    let dir = out_dir();
    let mut stale = Vec::new();
    for (name, f) in outputs {
        let path = dir.join(name);
        let mut bytes = to_pretty(&f(), b"  ");
        bytes.push(b'\n');
        if check {
            if std::fs::read(&path).ok().as_deref() != Some(&bytes[..]) {
                stale.push(name);
            }
        } else if let Err(e) = std::fs::write(&path, &bytes) {
            eprintln!("writing {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    }
    if !stale.is_empty() {
        eprintln!("out of date: {}", stale.join(", "));
        return ExitCode::FAILURE;
    }
    let names: Vec<&str> = outputs.iter().map(|(n, _)| *n).collect();
    println!(
        "{} {}",
        if check { "checked" } else { "wrote" },
        names.join(", ")
    );
    ExitCode::SUCCESS
}
