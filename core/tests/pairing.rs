//! Full pairing round trips: camera side A ([`PairingServer`]) and client side B
//! ([`PairingClient`]), through key confirmation, the sealed bundle and the signed
//! `pair/confirm`, plus the window and attempt rules of API.md §3.4.

use std::time::{Duration, Instant};

use dtt_core::auth::{BodyHash, ClientSigner, SignedRequest, Verifier};
use dtt_core::encoding::{b64u, sha256};
use dtt_core::incident::DeviceKey;
use dtt_core::pairing::{
    Approval, ApprovalState, Bundle, ConfirmOutcome, PairingClient, PairingError, PairingMethod,
    PairingPassword, PairingServer, WindowState, public_key_id,
};
use dtt_core::pairing_qr::PairingQr;

const CAMERA_ID: &str = "93a075e27a7b7052";

fn bundle(device: &DeviceKey) -> Bundle {
    Bundle {
        v: 0,
        kid: String::new(),
        camera_id: CAMERA_ID.into(),
        camera_name: "DTT-A800S-3F9A".into(),
        ssid: "DTT-A800S-3F9A".into(),
        passphrase: "k7m2p-xq4rt-9hnwe-c3vja".into(),
        security: "wpa2-psk".into(),
        bssid: "02:3c:7a:91:3f:9a".into(),
        address: "192.168.1.1".into(),
        port: 8080,
        device_key: b64u(&device.public_key()),
        device_key_id: device.key_id(),
    }
}

fn code_of(server: &mut PairingServer, now: Instant) -> String {
    match server.state(now) {
        WindowState::Open { code, .. } => code,
        s => panic!("window not open: {s:?}"),
    }
}

fn wrong(code: &str) -> String {
    let d = (code.as_bytes()[0] - b'0' + 1) % 10;
    format!("{d}{}", &code[1..])
}

#[test]
fn round_trip_camera_and_client() {
    let device = DeviceKey::generate();
    let t0 = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);
    assert_eq!(server.state(t0), WindowState::Closed);
    let code = server.open_window(t0);
    assert_eq!(
        server.state(t0),
        WindowState::Open {
            code: code.clone(),
            code_expires_in_s: 120,
            attempts_left: 5
        }
    );

    // Client: start, camera: start.
    let client = PairingClient::start(&code, CAMERA_ID, "Pixel 9 Pro").unwrap();
    assert_eq!(client.msg_b().len(), 33);
    let reply = server
        .start(
            t0,
            PairingMethod::Code,
            "Pixel 9 Pro",
            "phone",
            client.msg_b(),
            0,
        )
        .unwrap();
    assert_eq!(reply.msg_a.len(), 33);
    assert_eq!(reply.expires_in_s, 30);

    // Client: finish (confirmation tag), camera: finish (kid + sealed bundle).
    let session = client.finish(&reply.session, &reply.msg_a).unwrap();
    let t1 = t0 + Duration::from_secs(2);
    let fin = server
        .finish(
            t1,
            &reply.session,
            &session.confirm(),
            bundle(&device),
            |_| false,
        )
        .unwrap();
    assert_eq!(fin.kid.len(), 16);

    // Client: open the bundle.
    let result = session.open(&fin.kid, &fin.sealed).unwrap();
    assert_eq!(result.kid, fin.kid);
    assert_eq!(result.bundle.kid, fin.kid);
    assert_eq!(result.bundle.v, 1);
    assert_eq!(result.device_key, device.public_key());
    assert_eq!(public_key_id(&result.device_key), device.key_id());
    assert!(result.bundle.bssid_matches("02:3C:7A:91:3F:9A"));

    // Camera: the pending key verifies the signed pair/confirm; only then is it active.
    let pending = server.pending_key(t1, &fin.kid).expect("pending key");
    assert_eq!(*pending, *result.api_key);
    let epoch = "5e560bcdeef6592b".to_owned();
    let mut signer = ClientSigner::new(result.kid.clone(), *result.api_key);
    signer.observe(Some("1797584400"), Some(&epoch), 1_797_584_400);
    let headers = signer
        .sign("POST", "/api/v1/pair/confirm", "", b"", 1_797_584_400)
        .unwrap();
    let pairs = headers.to_pairs();
    let pending_copy = *pending;
    let kid = fin.kid.clone();
    let mut verifier = Verifier::new(move |k: &str| (k == kid).then_some(pending_copy), epoch);
    let verified = verifier
        .verify(
            &SignedRequest {
                method: "POST",
                raw_path: "/api/v1/pair/confirm",
                raw_query: "",
                body: BodyHash::Known(sha256(b"")),
            },
            |n| {
                pairs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(n))
                    .map(|(_, v)| v.as_str())
            },
            1_797_584_400,
            t1,
        )
        .unwrap();
    assert_eq!(verified.key_id, fin.kid);
    // The camera asks for its button, showing the name and the same check code as the phone.
    let ask = server.approval(t1).expect("approval");
    assert_eq!(
        ask,
        Approval {
            state: ApprovalState::Pending,
            client_name: "Pixel 9 Pro".into(),
            check_code: result.check_code.clone(),
            expires_in_s: 60,
        }
    );
    assert_eq!(result.check_code.len(), 4);
    assert!(matches!(
        server.confirm(t1, &fin.kid),
        Ok(ConfirmOutcome::Pending { expires_in_s: 60 })
    ));
    // Nobody else can start while the camera asks.
    assert_eq!(
        server.start(t1, PairingMethod::Code, "y", "phone", &[0; 33], 0),
        Err(PairingError::ApprovalPending)
    );
    assert!(server.approve(t1));
    assert!(!server.approve(t1), "only once");
    let Ok(ConfirmOutcome::Activated(issued)) = server.confirm(t1, &fin.kid) else {
        panic!("not activated")
    };
    assert_eq!(*issued.api_key, *result.api_key);
    assert_eq!(issued.client_name, "Pixel 9 Pro");
    assert_eq!(issued.client_kind, "phone");

    // The window closes 3 s after confirm; meanwhile pairing is refused.
    assert_eq!(server.state(t1), WindowState::Closing { in_s: 3 });
    // A repeated confirm (lost response) is still ok during the close delay.
    assert!(server.recently_confirmed(t1, &fin.kid));
    assert!(matches!(
        server.confirm(t1, &fin.kid),
        Ok(ConfirmOutcome::AlreadyActive)
    ));
    assert_eq!(
        server.start(
            t1 + Duration::from_secs(1),
            PairingMethod::Code,
            "x",
            "phone",
            &[0; 33],
            1
        ),
        Err(PairingError::PairingClosed)
    );
    assert!(server.pending_key(t1, &fin.kid).is_none());
    assert_eq!(
        server.state(t1 + Duration::from_secs(3)),
        WindowState::Closed
    );
}

#[test]
fn wrong_code_counts_and_rotates_the_code() {
    let device = DeviceKey::generate();
    let mut now = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);
    server.open_window(now);
    for attempt in 1..=5u8 {
        let code = code_of(&mut server, now);
        let client = PairingClient::start(&wrong(&code), CAMERA_ID, "Phone").unwrap();
        let reply = server
            .start(
                now,
                PairingMethod::Code,
                "Phone",
                "phone",
                client.msg_b(),
                0,
            )
            .unwrap();
        // The client cannot tell the code was wrong: SPAKE2 just yields a different key.
        let session = client.finish(&reply.session, &reply.msg_a).unwrap();
        let err = server
            .finish(
                now,
                &reply.session,
                &session.confirm(),
                bundle(&device),
                |_| false,
            )
            .unwrap_err();
        if attempt < 5 {
            assert_eq!(err, PairingError::BadConfirm);
            assert_eq!((err.http_status(), err.code()), (401, "bad_signature"));
            // New code, fresh 2:00, one attempt fewer; the session is gone.
            match server.state(now) {
                WindowState::Open {
                    code_expires_in_s,
                    attempts_left,
                    ..
                } => assert_eq!((code_expires_in_s, attempts_left), (120, 5 - attempt)),
                s => panic!("{s:?}"),
            }
            assert_eq!(
                server
                    .finish(
                        now,
                        &reply.session,
                        &session.confirm(),
                        bundle(&device),
                        |_| false
                    )
                    .unwrap_err(),
                PairingError::SessionExpired
            );
        } else {
            assert_eq!(err, PairingError::TooManyAttempts);
            assert_eq!(err.http_status(), 429);
            assert_eq!(server.state(now), WindowState::Closed);
        }
        now += Duration::from_secs(2);
    }
}

#[test]
fn a_failure_then_success_with_the_new_code() {
    let device = DeviceKey::generate();
    let now = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);
    let first = server.open_window(now);
    let client = PairingClient::start(&wrong(&first), CAMERA_ID, "Phone").unwrap();
    let r = server
        .start(
            now,
            PairingMethod::Code,
            "Phone",
            "phone",
            client.msg_b(),
            0,
        )
        .unwrap();
    let s = client.finish(&r.session, &r.msg_a).unwrap();
    assert!(
        server
            .finish(now, &r.session, &s.confirm(), bundle(&device), |_| false)
            .is_err()
    );

    let later = now + Duration::from_secs(2);
    let code = code_of(&mut server, later);
    let client = PairingClient::start(&code, CAMERA_ID, "Phone").unwrap();
    let r = server
        .start(
            later,
            PairingMethod::Code,
            "Phone",
            "phone",
            client.msg_b(),
            0,
        )
        .unwrap();
    let s = client.finish(&r.session, &r.msg_a).unwrap();
    let fin = server
        .finish(later, &r.session, &s.confirm(), bundle(&device), |_| false)
        .unwrap();
    assert!(s.open(&fin.kid, &fin.sealed).is_ok());
}

#[test]
fn bundle_tampering_and_kid_swap_are_detected_by_the_client() {
    let device = DeviceKey::generate();
    let now = Instant::now();
    for case in 0..2 {
        let mut server = PairingServer::new(CAMERA_ID);
        let code = server.open_window(now);
        let client = PairingClient::start(&code, CAMERA_ID, "Phone").unwrap();
        let r = server
            .start(
                now,
                PairingMethod::Code,
                "Phone",
                "phone",
                client.msg_b(),
                0,
            )
            .unwrap();
        let s = client.finish(&r.session, &r.msg_a).unwrap();
        let mut fin = server
            .finish(now, &r.session, &s.confirm(), bundle(&device), |_| false)
            .unwrap();
        let err = if case == 0 {
            fin.sealed[3] ^= 1;
            s.open(&fin.kid, &fin.sealed).unwrap_err()
        } else {
            s.open("0123456789abcdef", &fin.sealed).unwrap_err()
        };
        assert_eq!(err, PairingError::BundleOpen);
    }
}

#[test]
fn window_session_and_rate_rules() {
    let device = DeviceKey::generate();
    let t0 = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);

    // Closed window.
    assert_eq!(
        server.start(t0, PairingMethod::Code, "a", "phone", &[0; 33], 0),
        Err(PairingError::PairingClosed)
    );
    let code = server.open_window(t0);

    // Garbage msg_b is a bad request, not an attempt.
    let err = server
        .start(t0, PairingMethod::Code, "a", "phone", &[0x42; 33], 0)
        .unwrap_err();
    assert_eq!(err.code(), "bad_request");
    // One start per second.
    let c1 = PairingClient::start(&code, CAMERA_ID, "a").unwrap();
    assert_eq!(
        server.start(t0, PairingMethod::Code, "a", "phone", c1.msg_b(), 0),
        Err(PairingError::RateLimited)
    );
    let t1 = t0 + Duration::from_secs(1);
    let r1 = server
        .start(t1, PairingMethod::Code, "a", "phone", c1.msg_b(), 0)
        .unwrap();
    // A new start replaces the unfinished session.
    let c2 = PairingClient::start(&code, CAMERA_ID, "b").unwrap();
    let t2 = t1 + Duration::from_secs(1);
    let r2 = server
        .start(t2, PairingMethod::Code, "b", "phone", c2.msg_b(), 0)
        .unwrap();
    let s1 = c1.finish(&r1.session, &r1.msg_a).unwrap();
    assert_eq!(
        server.finish(t2, &r1.session, &s1.confirm(), bundle(&device), |_| false),
        Err(PairingError::SessionReplaced)
    );
    // The session expires after 30 s (not counted as a failure).
    let s2 = c2.finish(&r2.session, &r2.msg_a).unwrap();
    let t3 = t2 + Duration::from_secs(30);
    assert_eq!(
        server.finish(t3, &r2.session, &s2.confirm(), bundle(&device), |_| false),
        Err(PairingError::SessionExpired)
    );
    match server.state(t3) {
        WindowState::Open { attempts_left, .. } => assert_eq!(attempts_left, 5),
        s => panic!("{s:?}"),
    }
    // 8 phone keys: busy.
    let c3 = PairingClient::start(&code, CAMERA_ID, "c").unwrap();
    assert_eq!(
        server.start(t3, PairingMethod::Code, "c", "phone", c3.msg_b(), 8),
        Err(PairingError::Busy)
    );
    // Client name limits.
    assert!(PairingClient::start(&code, CAMERA_ID, "").is_err());
    assert!(PairingClient::start(&code, CAMERA_ID, &"x".repeat(65)).is_err());
    assert!(PairingClient::start("12345", CAMERA_ID, "a").is_err());
    assert!(PairingClient::start(&code, "XYZ", "a").is_err());
    // The code expires at 2:00 and closes the window.
    assert_eq!(
        server.state(t0 + Duration::from_secs(120)),
        WindowState::Closed
    );
}

#[test]
fn unconfirmed_key_is_discarded_with_the_window() {
    let device = DeviceKey::generate();
    let t0 = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);
    let code = server.open_window(t0);
    let c = PairingClient::start(&code, CAMERA_ID, "a").unwrap();
    let r = server
        .start(t0, PairingMethod::Code, "a", "phone", c.msg_b(), 0)
        .unwrap();
    let s = c.finish(&r.session, &r.msg_a).unwrap();
    let fin = server
        .finish(t0, &r.session, &s.confirm(), bundle(&device), |_| false)
        .unwrap();
    assert!(server.pending_key(t0, &fin.kid).is_some());
    let late = t0 + Duration::from_secs(121);
    assert!(server.pending_key(late, &fin.kid).is_none());
    assert_eq!(
        server.confirm(late, &fin.kid).unwrap_err(),
        PairingError::PairingClosed
    );
}

/// The QR code the camera would show for this window.
fn qr_of(server: &mut PairingServer, now: Instant) -> PairingQr {
    PairingQr {
        camera_id: CAMERA_ID.into(),
        secret: server.secret(now).expect("open window has a secret"),
        bssid: "02:3c:7a:91:3f:9a".into(),
        security: "wpa2-psk".into(),
        ssid: "DTT-A800S-3F9A".into(),
        passphrase: zeroize::Zeroizing::new("k7m2p-xq4rt-9hnwe-c3vja".into()),
    }
}

/// Runs start + finish with `password` and `method`; returns the client's result and kid.
fn finish_with(
    server: &mut PairingServer,
    now: Instant,
    password: &PairingPassword,
    method: PairingMethod,
    device: &DeviceKey,
) -> Result<dtt_core::pairing::PairingResult, PairingError> {
    let client = PairingClient::start_with(password, CAMERA_ID, "Pixel 9 Pro").unwrap();
    let r = server.start(now, method, "Pixel 9 Pro", "phone", client.msg_b(), 0)?;
    let s = client.finish(&r.session, &r.msg_a).unwrap();
    let check = s.check_code();
    let fin = server.finish(now, &r.session, &s.confirm(), bundle(device), |_| false)?;
    let res = s.open(&fin.kid, &fin.sealed).unwrap();
    assert_eq!(res.check_code, check);
    Ok(res)
}

#[test]
fn qr_secret_pairs_and_is_one_time() {
    let device = DeviceKey::generate();
    let t0 = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);
    server.open_window(t0);
    // The payload the display shows round-trips, and carries the window's secret.
    let qr = qr_of(&mut server, t0);
    let text = qr.encode().unwrap();
    let scanned = PairingQr::parse(&text).unwrap();
    assert_eq!(scanned, qr);
    let pw = PairingPassword::Secret(scanned.secret.clone());
    assert_eq!(pw.method(), PairingMethod::Qr);
    let res = finish_with(&mut server, t0, &pw, PairingMethod::Qr, &device).unwrap();
    assert!(res.bundle.bssid_matches(&scanned.bssid));
    // The secret is spent: during the approval there is none to show.
    assert!(server.secret(t0).is_none());
    assert!(server.approve(t0));
    assert!(matches!(
        server.confirm(t0, &res.kid),
        Ok(ConfirmOutcome::Activated(_))
    ));
}

#[test]
fn wrong_method_or_stale_qr_fails_and_rotates_the_secret() {
    let device = DeviceKey::generate();
    let t0 = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);
    let code = server.open_window(t0);
    let old = server.secret(t0).unwrap();
    // The right secret sent as method "code": the camera uses the code, so it fails.
    let pw = PairingPassword::Secret(old.clone());
    assert_eq!(
        finish_with(&mut server, t0, &pw, PairingMethod::Code, &device).unwrap_err(),
        PairingError::BadConfirm
    );
    // A failure shows a new QR code and a new code.
    let new = server.secret(t0).unwrap();
    assert_ne!(*new, *old);
    assert_ne!(code_of(&mut server, t0), code);
    // The old (photographed) QR code no longer works.
    let t1 = t0 + Duration::from_secs(1);
    assert_eq!(
        finish_with(&mut server, t1, &pw, PairingMethod::Qr, &device).unwrap_err(),
        PairingError::BadConfirm
    );
    match server.state(t1) {
        WindowState::Open { attempts_left, .. } => assert_eq!(attempts_left, 3),
        s => panic!("{s:?}"),
    }
    // The fallback code works alongside the QR code.
    let t2 = t1 + Duration::from_secs(1);
    let pw = PairingPassword::code(&code_of(&mut server, t2)).unwrap();
    assert!(finish_with(&mut server, t2, &pw, PairingMethod::Code, &device).is_ok());
}

#[test]
fn denied_phone_learns_it_then_the_window_closes() {
    let device = DeviceKey::generate();
    let t0 = Instant::now();
    let mut server = PairingServer::new(CAMERA_ID);
    let code = server.open_window(t0);
    let pw = PairingPassword::code(&code).unwrap();
    let res = finish_with(&mut server, t0, &pw, PairingMethod::Code, &device).unwrap();
    assert!(server.deny(t0));
    // For 5 s the key still verifies the phone's confirm, which learns the denial.
    assert!(server.pending_key(t0, &res.kid).is_some());
    let e = server.confirm(t0, &res.kid).unwrap_err();
    assert_eq!(
        (e, e.http_status(), e.code()),
        (PairingError::Denied, 403, "pairing_denied")
    );
    assert_eq!(server.state(t0), WindowState::Closing { in_s: 5 });
    assert_eq!(server.approval(t0).unwrap().state, ApprovalState::Denied);
    assert!(!server.approve(t0), "a denial is final");
    let t5 = t0 + Duration::from_secs(5);
    assert_eq!(server.state(t5), WindowState::Closed);
    assert!(server.pending_key(t5, &res.kid).is_none());
}

#[test]
fn approval_times_out_without_the_button_or_without_a_confirm() {
    let device = DeviceKey::generate();
    for approve_first in [false, true] {
        let t0 = Instant::now();
        let mut server = PairingServer::new(CAMERA_ID);
        let code = server.open_window(t0);
        let pw = PairingPassword::code(&code).unwrap();
        let res = finish_with(&mut server, t0, &pw, PairingMethod::Code, &device).unwrap();
        // The code's 2:00 no longer applies once the approval started.
        let limit = if approve_first {
            assert!(server.approve(t0));
            Duration::from_secs(30)
        } else {
            Duration::from_secs(60)
        };
        let late = t0 + limit;
        let e = server.confirm(late, &res.kid).unwrap_err();
        assert_eq!(
            (e, e.http_status(), e.code()),
            (PairingError::ApprovalTimeout, 409, "approval_timeout")
        );
        assert_eq!(server.approval(late).unwrap().state, ApprovalState::Timeout);
        assert_eq!(
            server.state(late + Duration::from_secs(5)),
            WindowState::Closed
        );
    }
}

#[test]
fn check_code_comes_from_the_transcript() {
    let device = DeviceKey::generate();
    let mut codes = std::collections::HashSet::new();
    for _ in 0..8 {
        let t0 = Instant::now();
        let mut server = PairingServer::new(CAMERA_ID);
        let code = server.open_window(t0);
        let pw = PairingPassword::code(&code).unwrap();
        let res = finish_with(&mut server, t0, &pw, PairingMethod::Code, &device).unwrap();
        assert!(res.check_code.bytes().all(|b| b.is_ascii_digit()) && res.check_code.len() == 4);
        assert_eq!(server.approval(t0).unwrap().check_code, res.check_code);
        codes.insert(res.check_code);
    }
    assert!(codes.len() > 1, "fresh per session");
}
