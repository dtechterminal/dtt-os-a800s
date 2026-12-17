//! Camera-side [`Verifier`] and phone-side [`ClientSigner`] behaviour (API.md §4.2, §4.3):
//! check order, replay, stale epoch, clock skew, the bounded nonce cache that junk cannot fill,
//! streamed bodies, and the retry-once rule.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dtt_core::auth::{
    AuthError, AuthHeaders, BodyHash, ClientSigner, NONCE_TTL, ResponseMeta, SignedRequest,
    Verifier,
};
use dtt_core::encoding::{hex, random_bytes, sha256};

const KID: &str = "626a92cc2e421565";
const KEY: [u8; 32] = [7; 32];
const EPOCH: &str = "5e560bcdeef6592b";
const NOW: i64 = 1_797_584_400;

fn table() -> HashMap<String, [u8; 32]> {
    [(KID.to_owned(), KEY)].into()
}

fn signer() -> ClientSigner {
    let mut s = ClientSigner::new(KID, KEY);
    s.observe(Some(&NOW.to_string()), Some(EPOCH), NOW);
    s
}

fn look<'a>(p: &'a [(&'static str, String)]) -> impl Fn(&str) -> Option<&'a str> + 'a {
    move |n| {
        p.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.as_str())
    }
}

fn get_req(body: &[u8]) -> SignedRequest<'static> {
    SignedRequest {
        method: "GET",
        raw_path: "/api/v1/status",
        raw_query: "",
        body: BodyHash::Known(sha256(body)),
    }
}

fn sign_get(s: &ClientSigner, at: i64) -> AuthHeaders {
    s.sign("GET", "/api/v1/status", "", b"", at).unwrap()
}

#[test]
fn valid_then_replay() {
    let mut v = Verifier::new(table(), EPOCH.into());
    let h = sign_get(&signer(), NOW);
    let t = Instant::now();
    assert!(v.verify(&get_req(b""), look(&h.to_pairs()), NOW, t).is_ok());
    assert_eq!(v.nonce_count(), 1);
    assert_eq!(
        v.verify(
            &get_req(b""),
            look(&h.to_pairs()),
            NOW,
            t + Duration::from_secs(1)
        ),
        Err(AuthError::Replay)
    );
    // A fresh nonce is fine.
    let h2 = sign_get(&signer(), NOW);
    assert!(
        v.verify(&get_req(b""), look(&h2.to_pairs()), NOW, t)
            .is_ok()
    );
}

#[test]
fn stale_epoch_after_rotation() {
    let mut v = Verifier::new(table(), EPOCH.into());
    let h = sign_get(&signer(), NOW);
    let t = Instant::now();
    v.verify(&get_req(b""), look(&h.to_pairs()), NOW, t)
        .unwrap();
    v.set_epoch("0123456789abcdef".into());
    assert_eq!(v.nonce_count(), 0, "rotation clears the cache");
    // A captured request from the old epoch never replays, even with a repeated clock.
    let err = v
        .verify(&get_req(b""), look(&h.to_pairs()), NOW, t)
        .unwrap_err();
    assert_eq!((err, err.http_status()), (AuthError::StaleEpoch, 401));
}

#[test]
fn clock_skew_window() {
    let s = signer();
    let t = Instant::now();
    for (delta, ok) in [
        (-120, true),
        (120, true),
        (-121, false),
        (121, false),
        (5000, false),
    ] {
        let mut v = Verifier::new(table(), EPOCH.into());
        let h = sign_get(&s, NOW + delta);
        let r = v.verify(&get_req(b""), look(&h.to_pairs()), NOW, t);
        assert_eq!(r.is_ok(), ok, "delta {delta}: {r:?}");
        if !ok {
            assert_eq!(r.unwrap_err(), AuthError::ClockSkew);
            assert_eq!(v.nonce_count(), 0);
        }
    }
}

#[test]
fn check_order_of_section_4_2() {
    let t = Instant::now();
    let good = sign_get(&signer(), NOW);
    let mut other_key = ClientSigner::new("0000000000000001", [9; 32]);
    other_key.observe(Some(&NOW.to_string()), Some("ffffffffffffffff"), NOW);

    // Unknown kid wins over a stale epoch and a skewed clock.
    let h = other_key
        .sign("GET", "/api/v1/status", "", b"", NOW + 999)
        .unwrap();
    let mut v = Verifier::new(table(), EPOCH.into());
    assert_eq!(
        v.verify(&get_req(b""), look(&h.to_pairs()), NOW, t),
        Err(AuthError::UnknownKey)
    );

    // Stale epoch wins over skew and a bad MAC.
    let mut s = signer();
    s.observe(None, Some("ffffffffffffffff"), NOW);
    let mut h = s.sign("GET", "/api/v1/status", "", b"", NOW + 999).unwrap();
    h.signature = "0".repeat(64);
    assert_eq!(
        v.verify(&get_req(b""), look(&h.to_pairs()), NOW, t),
        Err(AuthError::StaleEpoch)
    );

    // Skew wins over a bad MAC.
    let mut h = sign_get(&signer(), NOW + 999);
    h.signature = "0".repeat(64);
    assert_eq!(
        v.verify(&get_req(b""), look(&h.to_pairs()), NOW, t),
        Err(AuthError::ClockSkew)
    );

    // A bad MAC wins over a replayed nonce.
    v.verify(&get_req(b""), look(&good.to_pairs()), NOW, t)
        .unwrap();
    let mut forged = good.clone();
    forged.signature = hex(&[1; 32]);
    assert_eq!(
        v.verify(&get_req(b""), look(&forged.to_pairs()), NOW, t),
        Err(AuthError::BadSignature)
    );
    assert_eq!(
        v.verify(&get_req(b""), look(&good.to_pairs()), NOW, t),
        Err(AuthError::Replay)
    );

    // Malformed beats everything: uppercase hex, missing headers, bad method or path.
    let mut upper = good.clone();
    upper.nonce = upper.nonce.to_uppercase();
    assert_eq!(
        v.verify(&get_req(b""), look(&upper.to_pairs()), NOW, t),
        Err(AuthError::BadRequest)
    );
    assert_eq!(
        v.verify(&get_req(b""), |_| None, NOW, t),
        Err(AuthError::AuthRequired)
    );
    let bad_path = SignedRequest {
        raw_path: "/api/v1/../x",
        ..get_req(b"")
    };
    assert_eq!(
        v.verify(&bad_path, look(&good.to_pairs()), NOW, t),
        Err(AuthError::BadRequest)
    );
    // Revoked key.
    v.keys_mut().remove(KID);
    let fresh = sign_get(&signer(), NOW);
    assert_eq!(
        v.verify(&get_req(b""), look(&fresh.to_pairs()), NOW, t),
        Err(AuthError::UnknownKey)
    );
}

#[test]
fn junk_never_fills_the_nonce_cache() {
    let mut v = Verifier::with_limits(table(), EPOCH.into(), 120, NONCE_TTL, 4);
    let t = Instant::now();
    let s = signer();
    // 10 000 requests with valid syntax but wrong MACs, unknown keys, stale epochs or skew.
    for i in 0..10_000 {
        let mut h = sign_get(&s, NOW);
        match i % 4 {
            0 => h.signature = hex(&random_bytes::<32>()),
            1 => h.key_id = hex(&random_bytes::<8>()),
            2 => h.epoch = hex(&random_bytes::<8>()),
            _ => h.timestamp = NOW + 10_000,
        }
        assert!(
            v.verify(&get_req(b""), look(&h.to_pairs()), NOW, t)
                .is_err()
        );
    }
    assert_eq!(v.nonce_count(), 0);
    // Capacity holds valid requests only; when full, valid ones get 503 busy.
    for _ in 0..4 {
        v.verify(&get_req(b""), look(&sign_get(&s, NOW).to_pairs()), NOW, t)
            .unwrap();
    }
    let err = v
        .verify(&get_req(b""), look(&sign_get(&s, NOW).to_pairs()), NOW, t)
        .unwrap_err();
    assert_eq!(
        (err, err.http_status(), err.code()),
        (AuthError::Busy, 503, "busy")
    );
    // After 300 s of monotonic time the entries expire.
    let later = t + NONCE_TTL;
    v.verify(
        &get_req(b""),
        look(&sign_get(&s, NOW).to_pairs()),
        NOW,
        later,
    )
    .unwrap();
    assert_eq!(v.nonce_count(), 1);
}

#[test]
fn bodies_known_and_streamed() {
    let s = signer();
    let t = Instant::now();
    let body = br#"{"paths":["a"]}"#;
    let h = s
        .sign("POST", "/api/v1/files/delete", "", body, NOW)
        .unwrap();
    assert!(h.content_sha256.is_some());
    let req = |b: BodyHash| SignedRequest {
        method: "POST",
        raw_path: "/api/v1/files/delete",
        raw_query: "",
        body: b,
    };
    let mut v = Verifier::new(table(), EPOCH.into());
    assert!(
        v.verify(
            &req(BodyHash::Known(sha256(body))),
            look(&h.to_pairs()),
            NOW,
            t
        )
        .is_ok()
    );
    // Different bytes received: bad_signature.
    let mut v = Verifier::new(table(), EPOCH.into());
    assert_eq!(
        v.verify(
            &req(BodyHash::Known(sha256(b"{}"))),
            look(&h.to_pairs()),
            NOW,
            t
        ),
        Err(AuthError::BadSignature)
    );
    // Non-empty body without Dtt-Content-SHA256: malformed.
    let mut no_hash = h.clone();
    no_hash.content_sha256 = None;
    assert_eq!(
        v.verify(
            &req(BodyHash::Known(sha256(body))),
            look(&no_hash.to_pairs()),
            NOW,
            t
        ),
        Err(AuthError::BadRequest)
    );
    // Streamed upload: verified against the claim, then the real hash is compared.
    let mut v = Verifier::new(table(), EPOCH.into());
    let ok = v
        .verify(&req(BodyHash::Deferred), look(&h.to_pairs()), NOW, t)
        .unwrap();
    assert!(ok.check_body(&sha256(body)).is_ok());
    assert_eq!(
        ok.check_body(&sha256(b"other")),
        Err(AuthError::BadSignature)
    );
    assert_eq!(
        v.verify(&req(BodyHash::Deferred), look(&no_hash.to_pairs()), NOW, t),
        Err(AuthError::BadRequest)
    );
}

#[test]
fn signer_tracks_camera_time_and_epoch() {
    let mut s = ClientSigner::new(KID, KEY);
    assert_eq!(
        s.sign("GET", "/api/v1/status", "", b"", NOW).unwrap_err(),
        AuthError::StaleEpoch,
        "no epoch before the first response"
    );
    // Camera clock 1000 s behind the phone.
    s.observe(Some(&(NOW - 1000).to_string()), Some(EPOCH), NOW);
    assert_eq!(s.offset_s(), -1000);
    let h = s.sign("GET", "/api/v1/status", "", b"", NOW + 5).unwrap();
    assert_eq!(h.timestamp, NOW - 995);
    assert_eq!(h.epoch, EPOCH);
    // Junk headers are ignored.
    s.observe(Some("soon"), Some("NOT-HEX"), NOW);
    assert_eq!((s.offset_s(), s.epoch()), (-1000, Some(EPOCH)));
}

#[test]
fn retry_once_on_stale_epoch_or_clock_skew() {
    let new_epoch = "0123456789abcdef";
    for code in ["stale_epoch", "clock_skew"] {
        // The camera rotated its epoch and its clock jumped; the client still has old values.
        let mut v = Verifier::new(table(), new_epoch.into());
        let camera_now = NOW + 3600;
        let mut s = signer();
        let mut calls = 0;
        let (meta, verified) = s
            .call_with_retry::<_, AuthError>(
                "GET",
                "/api/v1/status",
                "",
                b"",
                || NOW,
                |h| {
                    calls += 1;
                    let r = v.verify(
                        &get_req(b""),
                        look(&h.to_pairs()),
                        camera_now,
                        Instant::now(),
                    );
                    let meta = ResponseMeta {
                        status: if r.is_ok() { 200 } else { 401 },
                        error_code: r.as_ref().err().map(|_| code.to_owned()),
                        dtt_time: Some(camera_now.to_string()),
                        dtt_epoch: Some(new_epoch.into()),
                    };
                    Ok((meta, r.is_ok()))
                },
            )
            .unwrap();
        assert_eq!((calls, meta.status, verified), (2, 200, true), "{code}");
        assert_eq!(s.epoch(), Some(new_epoch));
        assert_eq!(s.offset_s(), 3600);
    }
    // Only once: a second 401 is returned as is; other 401s are not retried at all.
    for (code, want_calls) in [("stale_epoch", 2), ("bad_signature", 1), ("replay", 1)] {
        let mut s = signer();
        let mut calls = 0;
        let (meta, ()) = s
            .call_with_retry::<_, AuthError>(
                "GET",
                "/api/v1/status",
                "",
                b"",
                || NOW,
                |_| {
                    calls += 1;
                    Ok((
                        ResponseMeta {
                            status: 401,
                            error_code: Some(code.into()),
                            ..ResponseMeta::default()
                        },
                        (),
                    ))
                },
            )
            .unwrap();
        assert_eq!((calls, meta.status), (want_calls, 401), "{code}");
    }
}
