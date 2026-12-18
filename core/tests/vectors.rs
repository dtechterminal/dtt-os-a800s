//! Every case of every `contracts/vectors/*.json` file, loaded at test time (API.md §16).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use dtt_core::auth::{
    self, AuthError, BodyHash, CanonicalRequest, ClientSigner, SignedRequest, Verifier,
};
use dtt_core::encoding::{b64u, hex, sha256_hex, unb64u, unhex};
use dtt_core::events::{CursorStep, EventKind, Message, MessageType, ResumeCursor};
use dtt_core::incident::{self, DeviceKey, Hashed, ManifestBuilder, ManifestInfo};
use dtt_core::media::{self, Category, ClipName, GpsLine};
use dtt_core::pairing::{self, Bundle, KeySchedule};
use serde_json::Value;

fn load(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../contracts/vectors")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("vector JSON")
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_else(|| panic!("not a string: {v}"))
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}"))
}

fn body_of(req: &Value) -> Vec<u8> {
    unhex(s(&req["body_hex"])).expect("body hex")
}

// ---------------------------------------------------------------- hmac.json

#[test]
fn hmac_vectors() {
    let v = load("hmac.json");
    assert_eq!(s(&v["scheme"]), auth::SCHEME);
    assert_eq!(s(&v["empty_body_sha256"]), auth::EMPTY_BODY_SHA256);
    assert_eq!(sha256_hex(b""), auth::EMPTY_BODY_SHA256);
    let key: [u8; 32] = unhex(s(&v["key_hex"])).unwrap().try_into().unwrap();
    let kid = s(&v["key_id"]);
    let epoch = s(&v["epoch"]);
    let table: HashMap<String, [u8; 32]> = [(kid.to_owned(), key)].into();

    let cases = arr(&v["cases"]);
    assert_eq!(cases.len(), 12);
    for c in cases {
        let name = s(&c["name"]);
        let req = &c["request"];
        let exp = &c["expected"];
        let (method, path, query) = (s(&req["method"]), s(&req["raw_path"]), s(&req["raw_query"]));
        let body = body_of(req);
        if let Some(u) = req["body_utf8"].as_str() {
            assert_eq!(u.as_bytes(), &body[..], "{name}: body_utf8");
        }
        let h = &exp["headers"];
        let ts: i64 = s(&h["Dtt-Timestamp"]).parse().unwrap();
        let nonce = s(&h["Dtt-Nonce"]);

        assert_eq!(
            auth::canonical_path(path).unwrap(),
            s(&exp["canonical_path"]),
            "{name}"
        );
        assert_eq!(
            auth::canonical_query(query).unwrap(),
            s(&exp["canonical_query"]),
            "{name}"
        );
        assert_eq!(sha256_hex(&body), s(&exp["body_sha256"]), "{name}");
        let creq = CanonicalRequest {
            method,
            raw_path: path,
            raw_query: query,
            body_sha256: s(&exp["body_sha256"]),
            key_id: kid,
            epoch,
            timestamp: ts,
            nonce,
        };
        assert_eq!(
            creq.canonical_string().unwrap(),
            s(&exp["canonical_string"]),
            "{name}"
        );
        assert_eq!(creq.sign(&key).unwrap(), s(&exp["signature"]), "{name}");

        // Client signer: same headers, with camera time taken from a response.
        let mut signer = ClientSigner::new(kid, key);
        signer.observe(Some(&ts.to_string()), Some(epoch), ts - 1000);
        let nonce_bytes: [u8; 16] = unhex(nonce).unwrap().try_into().unwrap();
        let headers = signer
            .sign_with_nonce(method, path, query, &body, ts - 1000, nonce_bytes)
            .unwrap();
        let got: HashMap<String, String> = headers
            .to_pairs()
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        let want: HashMap<String, String> = h
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), s(v).to_owned()))
            .collect();
        assert_eq!(got, want, "{name}: headers");

        // Server: the case verifies.
        let mut verifier = Verifier::new(table.clone(), epoch.to_owned());
        let lookup = |n: &str| h.get(n).and_then(Value::as_str);
        let r = SignedRequest {
            method,
            raw_path: path,
            raw_query: query,
            body: BodyHash::Known(dtt_core::encoding::sha256(&body)),
        };
        let ok = verifier.verify(&r, lookup, ts, Instant::now()).unwrap();
        assert_eq!(ok.key_id, kid, "{name}");
    }

    let rejects = arr(&v["reject_cases"]);
    assert_eq!(rejects.len(), 9);
    for c in rejects {
        let name = s(&c["name"]);
        assert_eq!(s(&c["expected_error"]), "bad_request");
        let zero = "0".repeat(32);
        let creq = CanonicalRequest {
            method: s(&c["method"]),
            raw_path: s(&c["raw_path"]),
            raw_query: s(&c["raw_query"]),
            body_sha256: auth::EMPTY_BODY_SHA256,
            key_id: kid,
            epoch,
            timestamp: 1_797_584_400,
            nonce: &zero,
        };
        assert_eq!(
            creq.canonical_string(),
            Err(AuthError::BadRequest),
            "{name}"
        );
        // The server refuses it with 400 before looking at the key.
        let sig = "0".repeat(64);
        let headers: HashMap<&str, &str> = [
            ("Dtt-Key-Id", kid),
            ("Dtt-Epoch", epoch),
            ("Dtt-Timestamp", "1797584400"),
            ("Dtt-Nonce", zero.as_str()),
            ("Dtt-Signature", sig.as_str()),
        ]
        .into();
        let mut verifier = Verifier::new(table.clone(), epoch.to_owned());
        let r = SignedRequest {
            method: s(&c["method"]),
            raw_path: s(&c["raw_path"]),
            raw_query: s(&c["raw_query"]),
            body: BodyHash::Known(dtt_core::encoding::sha256(b"")),
        };
        let err = verifier
            .verify(
                &r,
                |n| headers.get(n).copied(),
                1_797_584_400,
                Instant::now(),
            )
            .unwrap_err();
        assert_eq!(err.code(), "bad_request", "{name}");
        assert_eq!(err.http_status(), 400);
    }

    let verifies = arr(&v["verify_cases"]);
    assert_eq!(verifies.len(), 4);
    for c in verifies {
        let name = s(&c["name"]);
        let req = &c["request"];
        let h = &c["headers"];
        let body = body_of(req);
        let mut verifier = Verifier::new(table.clone(), epoch.to_owned());
        let r = SignedRequest {
            method: s(&req["method"]),
            raw_path: s(&req["raw_path"]),
            raw_query: s(&req["raw_query"]),
            body: BodyHash::Known(dtt_core::encoding::sha256(&body)),
        };
        let res = verifier.verify(
            &r,
            |n| h.get(n).and_then(Value::as_str),
            1_797_584_400,
            Instant::now(),
        );
        match c.get("expected_error") {
            None => {
                assert_eq!(s(&c["expected"]), "ok");
                assert!(res.is_ok(), "{name}: {res:?}");
            }
            Some(e) => assert_eq!(res.unwrap_err().code(), s(e), "{name}"),
        }
    }
}

// ---------------------------------------------------------------- clip_names.json

#[test]
fn clip_name_vectors() {
    let v = load("clip_names.json");
    for (code, cat) in v["type_category"].as_object().unwrap() {
        assert_eq!(
            Category::from_type_code(code).map(Category::folder),
            Some(s(cat)),
            "{code}"
        );
    }
    let parse = arr(&v["parse"]);
    assert_eq!(parse.len(), 25);
    for c in parse {
        let name = s(&c["name"]);
        let want = &c["v1"];
        match ClipName::parse(name) {
            Ok(p) => {
                assert_eq!(want["valid"], true, "{name}");
                assert_eq!(p.type_code, s(&want["type"]), "{name}");
                assert_eq!(
                    p.category().map(Category::folder),
                    want["category"].as_str(),
                    "{name}"
                );
                assert_eq!(p.local_time.to_string(), s(&want["local_time"]), "{name}");
                assert_eq!(
                    u64::from(p.index),
                    want["index"].as_u64().unwrap(),
                    "{name}"
                );
                assert_eq!(p.camera.api_name(), s(&want["camera"]), "{name}");
                assert_eq!(p.ext, s(&want["ext"]), "{name}");
                assert_eq!(p.clip_id().as_deref(), want["clip_id"].as_str(), "{name}");
                assert_eq!(p.to_string(), name, "{name}: round trip");
            }
            Err(e) => {
                assert_eq!(want["valid"], false, "{name}");
                assert_eq!(e.code(), s(&want["error"]), "{name}");
            }
        }
        // v1 only narrows what camweb accepts today.
        if want["valid"] == true {
            assert_eq!(c["camweb_today"]["regex_match"], true, "{name}");
            assert_eq!(c["camweb_today"]["time"], want["local_time"], "{name}");
        }
    }
    let format = arr(&v["format"]);
    assert_eq!(format.len(), 11);
    for c in format {
        let p = &c["parts"];
        let got = media::format_clip_name(
            s(&p["type"]),
            s(&p["local_time"]),
            p["index"].as_i64().unwrap(),
            s(&p["camera"]),
            s(&p["ext"]),
        );
        match (c.get("expected"), c.get("expected_error")) {
            (Some(name), None) => {
                assert_eq!(got.as_deref(), Ok(s(name)), "{p}");
                assert!(ClipName::parse(s(name)).is_ok());
            }
            (None, Some(e)) => assert_eq!(got.unwrap_err().code(), s(e), "{p}"),
            _ => panic!("bad format case {c}"),
        }
    }
}

// ---------------------------------------------------------------- gps_lines.json

fn close(a: f64, b: &Value, tol: f64, what: &str) {
    let b = b
        .as_f64()
        .unwrap_or_else(|| panic!("{what}: not a number: {b}"));
    assert!((a - b).abs() <= tol, "{what}: {a} vs {b}");
}

fn close_opt(a: Option<f64>, b: &Value, tol: f64, what: &str) {
    match a {
        None => assert!(b.is_null(), "{what}: None vs {b}"),
        Some(a) => close(a, b, tol, what),
    }
}

#[test]
fn gps_line_vectors() {
    let v = load("gps_lines.json");
    let tol = v["float_tolerance"].as_f64().unwrap();
    let cases = arr(&v["cases"]);
    assert_eq!(cases.len(), 20);
    for c in cases {
        let line = s(&c["line"]);
        let want = &c["v1"];
        let got = media::parse_gps_line(line);
        match (s(&want["kind"]), got) {
            ("empty", GpsLine::Empty) => {}
            ("header", GpsLine::Header { version }) => assert_eq!(version, s(&want["version"])),
            ("nofix", GpsLine::NoFix { status }) => assert_eq!(status, s(&want["status"])),
            ("invalid", GpsLine::Invalid { error }) => {
                assert_eq!(error.code(), s(&want["error"]), "{line}")
            }
            ("point", GpsLine::Point { point }) => {
                assert_eq!(point.t, want["t"].as_i64().unwrap(), "{line}");
                close(point.lat, &want["lat"], tol, line);
                close(point.lon, &want["lon"], tol, line);
                close_opt(point.speed, &want["speed"], tol, line);
                close_opt(point.heading, &want["heading"], tol, line);
                let aux = arr(&want["aux"]);
                assert_eq!(point.aux.len(), aux.len());
                for (a, b) in point.aux.iter().zip(aux) {
                    close_opt(*a, b, tol, line);
                }
                assert_eq!(point.clip.as_deref(), want["clip"].as_str(), "{line}");
            }
            (k, g) => panic!("{line:?}: expected {k}, got {g:?}"),
        }
    }
    // A whole log keeps exactly the points.
    let log: String = cases
        .iter()
        .map(|c| format!("{}\n", s(&c["line"])))
        .collect();
    let points = cases.iter().filter(|c| c["v1"]["kind"] == "point").count();
    assert_eq!(media::parse_gps_log(&log).len(), points);
}

// ---------------------------------------------------------------- pairing.json

#[test]
fn pairing_vectors() {
    let v = load("pairing.json");
    let i = &v["inputs"];
    let e = &v["expected"];
    let camera_id = s(&i["camera_id"]);
    assert_eq!(pairing::identity_a(camera_id), s(&i["spake2_identity_a"]));
    assert_eq!(pairing::IDENTITY_B, s(&i["spake2_identity_b"]));
    assert_eq!(s(&i["code"]).len(), 6);

    let sid = unb64u(s(&i["sid_b64u"])).unwrap();
    let msg_a = unb64u(s(&i["msg_a_b64u"])).unwrap();
    let msg_b = unb64u(s(&i["msg_b_b64u"])).unwrap();
    assert_eq!((sid.len(), msg_a.len(), msg_b.len()), (16, 33, 33));
    let k = unhex(s(&i["spake2_key_hex"])).unwrap();
    let client_name = s(&i["client_name"]);
    let kid = s(&i["kid"]);
    let bundle_json = s(&i["bundle_json"]);

    let ks = KeySchedule::derive(&sid, &k);
    assert_eq!(hex(&*ks.prk), s(&e["hkdf_prk_hex"]));
    assert_eq!(hex(&*ks.k_confirm), s(&e["k_confirm_hex"]));
    assert_eq!(hex(&*ks.k_seal), s(&e["k_seal_hex"]));
    assert_eq!(hex(&*ks.api_key), s(&e["api_key_hex"]));
    assert_eq!(
        hex(&pairing::confirm_input(&sid, &msg_a, &msg_b, client_name)),
        s(&e["confirm_input_hex"])
    );
    assert_eq!(
        b64u(&pairing::client_confirm(
            &ks.k_confirm,
            &sid,
            &msg_a,
            &msg_b,
            client_name
        )),
        s(&e["client_confirm_b64u"])
    );
    assert_eq!(hex(&pairing::bundle_aad(&sid, kid)), s(&e["aad_hex"]));
    let sealed = pairing::seal_bundle(&ks.k_seal, &sid, kid, bundle_json.as_bytes());
    assert_eq!(b64u(&sealed), s(&e["sealed_b64u"]));
    let opened = pairing::open_bundle(&ks.k_seal, &sid, kid, &sealed).unwrap();
    assert_eq!(&opened[..], bundle_json.as_bytes());
    // Wrong kid in the AAD, and the tampered ciphertext, both fail.
    assert!(pairing::open_bundle(&ks.k_seal, &sid, "0000000000000000", &sealed).is_err());
    let tampered = unb64u(s(&v["reject"]["tampered_sealed_b64u"])).unwrap();
    assert_eq!(
        pairing::open_bundle(&ks.k_seal, &sid, kid, &tampered).unwrap_err(),
        pairing::PairingError::BundleOpen
    );

    // The bundle type reads and writes this exact JSON, and its key id is consistent.
    let bundle: Bundle = serde_json::from_str(bundle_json).unwrap();
    assert_eq!(serde_json::to_string(&bundle).unwrap(), bundle_json);
    assert_eq!(bundle.kid, kid);
    let dk = bundle.device_public_key().unwrap();
    assert_eq!(pairing::public_key_id(&dk), bundle.device_key_id);
    assert!(bundle.bssid_matches("02-3C-7A-91-3F-9A"));
    assert!(!format!("{bundle:?}").contains(&bundle.passphrase));

    // API revision 1.1: the check code both screens show during the approval.
    assert_eq!(hex(&ks.check_bytes()), s(&e["check_bytes_hex"]));
    assert_eq!(ks.check_code(), s(&e["check_code"]));
}

// ---------------------------------------------------------------- pairing_qr.json

#[test]
fn pairing_qr_vectors() {
    use dtt_core::encoding::{base45, unbase45};
    use dtt_core::pairing_qr::{PairingQr, QrError};
    let v = load("pairing_qr.json");
    for c in arr(&v["base45_rfc9285"]) {
        let plain = s(&c["plain_utf8"]).as_bytes();
        assert_eq!(base45(plain), s(&c["base45"]));
        assert_eq!(unbase45(s(&c["base45"])).as_deref(), Some(plain));
    }
    let valid = arr(&v["valid"]);
    assert_eq!(valid.len(), 4);
    for c in valid {
        let name = s(&c["name"]);
        let payload = s(&c["payload"]);
        let e = &c["expected"];
        assert!(
            payload
                .bytes()
                .all(|b| dtt_core::encoding::BASE45_ALPHABET.contains(&b)),
            "{name}: QR alphanumeric only"
        );
        let q = PairingQr::parse(payload).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(q.camera_id, s(&e["camera_id"]), "{name}");
        assert_eq!(hex(&*q.secret), s(&e["secret_hex"]), "{name}");
        let pw = pairing::PairingPassword::Secret(q.secret.clone());
        assert_eq!(hex(pw.bytes()), s(&e["spake2_password_hex"]), "{name}");
        assert_eq!(q.bssid, s(&e["bssid"]), "{name}");
        assert_eq!(q.security, s(&e["security"]), "{name}");
        assert_eq!(q.ssid, s(&e["ssid"]), "{name}");
        assert_eq!(&*q.passphrase, s(&e["passphrase"]), "{name}");
        assert_eq!(q.ssid_suffix(), s(&e["ssid_suffix"]), "{name}");
        assert_eq!(
            hex(&unbase45(&payload[5..]).unwrap()),
            s(&c["body_hex"]),
            "{name}"
        );
        // Encoding gives back the same text.
        assert_eq!(q.encode().unwrap(), payload, "{name}");
    }
    let reject = arr(&v["reject"]);
    assert_eq!(reject.len(), 14);
    for c in reject {
        let name = s(&c["name"]);
        let err = PairingQr::parse(s(&c["payload"])).expect_err(name);
        let kind = match err {
            QrError::NotDtt => "not_dtt",
            QrError::BadBase45 => "bad_base45",
            QrError::BadBody(_) => "bad_body",
        };
        assert_eq!(kind, s(&c["error"]), "{name}");
    }
}

// ---------------------------------------------------------------- events.json

/// JSON equality with numbers compared as f64 (30 == 30.0).
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, p)| y.get(k).is_some_and(|q| json_eq(p, q)))
        }
        _ => a == b,
    }
}

#[test]
fn event_vectors() {
    let v = load("events.json");
    let msgs = arr(&v["messages"]);
    assert_eq!(msgs.len(), 11);
    let mut cursor = ResumeCursor::default();
    let mut status = None;
    let mut steps = Vec::new();
    for raw in msgs {
        let text = raw.to_string();
        let m = Message::parse(&text).unwrap();
        assert_ne!(m.msg_type, MessageType::Unknown, "{text}");
        // Untyped round trip is exact.
        assert_eq!(serde_json::to_value(&m).unwrap(), *raw);
        // Typed round trip keeps every field.
        if let Some(st) = m.status() {
            let st = st.unwrap();
            let back = serde_json::to_value(&st).unwrap();
            assert!(json_eq(&back, &raw["data"]), "{back} vs {}", raw["data"]);
            match m.msg_type {
                MessageType::Snapshot => status = Some(st),
                _ => status.as_mut().expect("snapshot first").apply(st),
            }
        }
        if let Some(ev) = m.event() {
            let ev = ev.unwrap();
            assert_ne!(ev.kind, EventKind::Unknown, "{text}");
            let back = serde_json::to_value(&ev).unwrap();
            assert!(json_eq(&back, &raw["data"]), "{back} vs {}", raw["data"]);
        }
        steps.push(cursor.on_message(&m));
    }
    // snapshot 41, state/event 42..49 in order, heartbeat at 49, then a resumed header with
    // since=45 while the cursor is at 49 (replays 46..49 follow on a real connection).
    assert_eq!(steps[0], CursorStep::Snapshot { lost: false });
    assert!(
        steps[1..9].iter().all(|s| *s == CursorStep::Apply),
        "{steps:?}"
    );
    assert_eq!(steps[9], CursorStep::Heartbeat { behind: false });
    assert_eq!(steps[10], CursorStep::Resumed { replay: 4 });
    let st = status.unwrap();
    assert_eq!(st.recording.unwrap().event_active, Some(true));
    assert_eq!(st.gps.unwrap().lat, Some(52.520127));
}

// ---------------------------------------------------------------- incident_manifest.json

#[test]
fn incident_vectors() {
    let v = load("incident_manifest.json");
    let dk = &v["device_key"];
    let seed: [u8; 32] = unhex(s(&dk["seed_hex_TEST_ONLY"]))
        .unwrap()
        .try_into()
        .unwrap();
    let key = DeviceKey::from_seed(&seed);
    let public: [u8; 32] = unb64u(s(&dk["public_b64u"])).unwrap().try_into().unwrap();
    assert_eq!(key.public_key(), public);
    assert_eq!(key.key_id(), s(&dk["key_id"]));

    let env = &v["envelope"];
    let manifest = unb64u(s(&env["manifest"])).unwrap();
    let sig = unb64u(s(&env["signature"])).unwrap();
    assert_eq!(s(&env["device_key_id"]), key.key_id());
    assert_eq!(manifest, s(&v["manifest_text"]).as_bytes());
    let file = unhex(s(&v["file_hex"])).unwrap();

    let check = |got: &incident::Verification, want: &Value, name: &str| {
        assert_eq!(
            got.signature_ok,
            want["signature_ok"].as_bool().unwrap(),
            "{name}"
        );
        if let Some(f) = want.get("fragments_ok") {
            let f: Vec<bool> = arr(f).iter().map(|b| b.as_bool().unwrap()).collect();
            assert_eq!(got.fragments_ok, f, "{name}");
            assert_eq!(got.file_ok, want["file_ok"].as_bool().unwrap(), "{name}");
        } else {
            // Signature failed: stop, nothing else is reported.
            assert!(got.fragments_ok.is_empty() && !got.file_ok, "{name}");
        }
    };
    let good = incident::verify(&manifest, &sig, &public, &file);
    check(&good, &v["expected"], "valid");
    assert!(good.is_valid());

    let tampered = arr(&v["tampered"]);
    assert_eq!(tampered.len(), 2);
    for t in tampered {
        let name = s(&t["name"]);
        let m = t
            .get("manifest")
            .map_or(manifest.clone(), |m| unb64u(s(m)).unwrap());
        let f = t
            .get("file_hex")
            .map_or(file.clone(), |f| unhex(s(f)).unwrap());
        let got = incident::verify(&m, &sig, &public, &f);
        check(&got, &t["expected"], name);
        assert!(!got.is_valid(), "{name}");
    }

    // The camera side reproduces the manifest bytes and the (deterministic) signature.
    let parsed: incident::Manifest = serde_json::from_slice(&manifest).unwrap();
    let mut b = ManifestBuilder::new(ManifestInfo {
        camera_id: parsed.camera_id.clone(),
        device_key_id: key.key_id(),
        clip_id: parsed.clip_id.clone(),
        reason: parsed.reason.clone(),
        path: parsed.file.path.clone(),
        time_valid: parsed.time_valid,
        started_at: parsed.started_at.clone(),
    });
    for f in &parsed.fragments {
        let (o, l) = (f.offset as usize, f.length as usize);
        let mode = if f.hashed == "live" {
            Hashed::Live
        } else {
            Hashed::CatchUp
        };
        b.add_fragment(&file[o..o + l], mode, &f.at);
    }
    let rebuilt = b.finish(&parsed.closed_at, &parsed.signed_at);
    assert_eq!(rebuilt, parsed);
    let bytes = incident::manifest_bytes(&rebuilt);
    assert_eq!(bytes, manifest);
    assert_eq!(key.sign(&bytes).to_vec(), sig);
}
