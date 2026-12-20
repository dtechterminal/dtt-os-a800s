//! QR pairing end to end (UI-12, API.md §3): `camweb -ctl pair-open` → the QR payload →
//! dtt-core's client (SPAKE2 with the QR secret) → the camera asks for approval →
//! `ctl pair-approve` → `pair/confirm` → signed requests. Also denial, the display file the
//! display service reads, and the back-off after repeated bad signatures (API.md §4.7).

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{TestServer, api, get, need_ffmpeg, request, test_server};
use dtt_core::client::{ClientError, Confirmation};
use dtt_core::pairing_qr::PairingQr;
use serde_json::{Value, json};

fn display(ts: &TestServer) -> Value {
    serde_json::from_slice(&std::fs::read(ts.dir.path().join("display.json")).expect("display"))
        .expect("json")
}

/// Starts the control socket of `ts` (as `start_background` does) and returns its path.
fn ctl_socket(ts: &TestServer) -> PathBuf {
    let path = ts.dir.path().join("ctl.sock");
    let (p, st) = (path.clone(), ts.state.clone());
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let _ = camweb::ctl::serve(&p, st).await;
        });
    });
    for _ in 0..100 {
        if path.exists() {
            return path;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("ctl socket did not appear");
}

fn ctl(path: &Path, cmd: &str) -> Value {
    // The socket file appears at bind(), a moment before listen(): under load a connect can land
    // in between and be refused, so retry that briefly.
    let mut tries = 0;
    let reply = loop {
        match camweb::ctl::send(path, cmd) {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused && tries < 100 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            r => break r.expect("ctl"),
        }
    };
    serde_json::from_str(&reply).expect("ctl json")
}

fn api_err(e: &ClientError) -> (u16, &str) {
    match e {
        ClientError::Api { status, code, .. } => (*status, code.as_str()),
        other => panic!("not an API error: {other:?}"),
    }
}

/// The display file follows the latest change even while the every-second tick rewrites it
/// from another thread. Each writer took the state under the lock but wrote the file after
/// letting go, so a tick that read the state just before `pair-open` could rename its
/// older file over the new one: the display showed a closed window (and no QR code) until the
/// next tick. Seen as `qr_pairing_with_approval_on_the_camera` failing at the QR check.
#[test]
fn display_file_follows_the_latest_change() {
    let ts = test_server();
    let v1 = ts.state.v1.clone();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hammer = {
        let (v1, stop) = (v1.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                v1.tick();
            }
        })
    };
    // Before the fix this failed within 4 to 44 rounds.
    for i in 0..60 {
        let opened = camweb::v1::pairing::open_pairing(&v1);
        let d = display(&ts);
        assert_eq!(d["pairing"]["state"], "open", "round {i}: {d}");
        assert_eq!(
            d["pairing"]["qr"].as_str(),
            opened.qr.as_deref().ok(),
            "round {i}"
        );
        camweb::v1::pairing::close_pairing(&v1);
        assert_eq!(display(&ts)["pairing"]["state"], "closed", "round {i}");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    hammer.join().unwrap();
}

#[test]
fn qr_pairing_with_approval_on_the_camera() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let sock = ctl_socket(&ts);
    let opened = ctl(&sock, "pair-open");
    assert_eq!(opened["ok"], true);
    let payload = opened["qr"].as_str().expect("qr").to_owned();
    // The terminal rendering: half blocks, the fallback code and the passphrase.
    let text = camweb::ctl::render_pair_open(&opened.to_string()).expect("rendered");
    assert!(text.contains('\u{2580}') || text.contains('\u{2584}'));
    assert!(text.contains(opened["code"].as_str().expect("code")));
    assert!(text.contains(opened["passphrase"].as_str().expect("passphrase")));
    // The payload describes this camera and its hotspot; the display shows the same.
    let qr = PairingQr::parse(&payload).expect("parses");
    let hello = get(ts.addr, "/api/v1/hello").json();
    assert_eq!(qr.camera_id, hello["camera_id"].as_str().expect("id"));
    assert_eq!(qr.ssid, hello["ssid"].as_str().expect("ssid"));
    assert_eq!(
        qr.passphrase.as_str(),
        opened["passphrase"].as_str().expect("p")
    );
    assert_eq!(qr.security, "wpa2-psk");
    assert!(
        payload
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || b" $%*+-./:".contains(&c))
    );
    let disp = display(&ts);
    assert_eq!(disp["pairing"]["qr"], payload.as_str());
    assert_eq!(disp["pairing"]["ssid_suffix"], qr.ssid_suffix());

    let client = ts.client();
    let res = client
        .pair_qr(&payload, "Pixel 9 Pro", "phone")
        .expect("pair with the QR code");
    assert_eq!(res.bundle.bssid, qr.bssid);
    assert_eq!(res.check_code.len(), 4);
    // The camera now asks; the display shows the phone's name and the check code.
    let disp = display(&ts);
    let approval = &disp["pairing"]["approval"];
    assert_eq!(approval["state"], "pending");
    assert_eq!(approval["client_name"], "Pixel 9 Pro");
    assert_eq!(approval["check_code"], res.check_code.as_str());
    assert!((55..=60).contains(&approval["expires_in_s"].as_u64().expect("s")));
    assert_eq!(disp["pairing"]["state"], "open");
    assert!(disp["pairing"].get("qr").is_none());
    let h = get(ts.addr, "/api/v1/hello").json();
    assert_eq!(h["pairing"]["state"], "open");
    assert_eq!(h["pairing"]["approval"], "pending");
    // Another phone cannot start meanwhile.
    let r = api(
        ts.addr,
        "POST",
        "/api/v1/pair/start",
        Some(
            json!({"client_name": "x", "client_kind": "phone", "msg_b": "AAAA",
                    "method": "qr"}),
        ),
        true,
    );
    assert_eq!(
        r.json()["error"]["code"],
        "approval_pending",
        "{}",
        r.text()
    );
    // The key does not work before approval, and confirm answers pending.
    assert!(matches!(
        client.confirm_pairing(&res).expect("confirm"),
        Confirmation::Pending {
            expires_in_s: Some(55..=60)
        }
    ));
    // The button.
    assert_eq!(ctl(&sock, "pair-approve"), json!({"ok": true}));
    assert_eq!(display(&ts)["pairing"]["approval"]["state"], "approved");
    assert_eq!(
        client.confirm_pairing(&res).expect("confirm"),
        Confirmation::Approved
    );
    // A repeated confirm (lost response) is still ok.
    assert_eq!(
        client.confirm_pairing(&res).expect("repeat confirm"),
        Confirmation::Approved
    );
    assert_eq!(ctl(&sock, "pair-approve")["ok"], false, "nothing waits now");
    // Signed requests work once the window has closed.
    assert_eq!(ctl(&sock, "pair-close"), json!({"ok": true}));
    client.status().expect("signed request");
    let clients = ctl(&sock, "clients");
    assert_eq!(clients["clients"][0]["name"], "Pixel 9 Pro");
    // The QR secret was one-time: the same payload no longer pairs.
    ctl(&sock, "pair-open");
    let e = ts
        .client()
        .pair_qr(&payload, "replay", "phone")
        .expect_err("stale QR");
    assert_eq!(api_err(&e), (401, "bad_signature"));
}

#[test]
fn a_denied_phone_learns_it_and_the_window_closes() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let v1 = &ts.state.v1;
    let opened = camweb::v1::pairing::open_pairing(v1);
    let client = ts.client();
    let res = client
        .pair_qr(opened.qr.as_deref().expect("qr"), "Stranger", "phone")
        .expect("pair");
    assert!(camweb::v1::pairing::answer_pairing(v1, false));
    let disp = display(&ts);
    assert_eq!(disp["pairing"]["state"], "closing");
    assert_eq!(disp["pairing"]["approval"]["state"], "denied");
    let e = client.confirm_pairing(&res).expect_err("denied");
    assert_eq!(api_err(&e), (403, "pairing_denied"));
    assert!(v1.lock().clients.is_empty());
    std::thread::sleep(Duration::from_millis(5300));
    assert_eq!(
        get(ts.addr, "/api/v1/hello").json()["pairing"]["state"],
        "closed"
    );
    // The issued key was never activated.
    let s = ts.signer(&res.kid, *res.api_key);
    let r = ts.signed(&s, "GET", "/api/v1/status", None, &[]);
    assert_eq!(r.json()["error"]["code"], "unknown_key");
}

#[test]
fn unknown_method_is_rejected() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    camweb::v1::pairing::open_pairing(&ts.state.v1);
    let r = api(
        ts.addr,
        "POST",
        "/api/v1/pair/start",
        Some(json!({"client_name": "x", "msg_b": "AAAA", "method": "nfc"})),
        true,
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "invalid_value");
}

#[test]
fn repeated_bad_signatures_block_the_source() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let good = ts.signer(&p.kid, p.key);
    let forged = ts.signer(&p.kid, [9u8; 32]);
    for i in 0..camweb::v1::auth::FAILURE_LIMIT {
        let r = ts.signed(&forged, "GET", "/api/v1/status", None, &[]);
        assert_eq!(r.json()["error"]["code"], "bad_signature", "attempt {i}");
    }
    // Blocked: even a good signature from this address waits, without being checked.
    let r = ts.signed(&good, "GET", "/api/v1/status", None, &[]);
    assert_eq!(r.status, 429, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "rate_limited");
    let after: u64 = r
        .header("retry-after")
        .expect("retry-after")
        .parse()
        .expect("s");
    assert!((29..=30).contains(&after), "{after}");
    // Unsigned endpoints are not affected.
    assert_eq!(get(ts.addr, "/api/v1/hello").status, 200);
    let r = request(ts.addr, "GET", "/api/v1/status", &[], None);
    assert_eq!(r.json()["error"]["code"], "auth_required");
}

#[test]
fn wifi_details_for_the_display() {
    use camweb::hotspot::{HotspotInfo, StaticHotspot};
    use common::{Opts, test_server_opts};
    use std::sync::Arc;
    if !need_ffmpeg() {
        return;
    }
    // The mock hotspot: the same network and passphrase as the pairing code view and `hello`.
    let ts = test_server();
    let sock = ctl_socket(&ts);
    let wd = ctl(&sock, "wifi-details");
    assert_eq!(wd["ok"], true, "{wd}");
    let opened = ctl(&sock, "pair-open");
    assert_eq!(wd["ssid"], opened["ssid"]);
    assert_eq!(wd["passphrase"], opened["passphrase"]);
    assert!(wd["passphrase"].as_str().is_some_and(|p| p.len() >= 8));
    assert_eq!(wd["ssid"], get(ts.addr, "/api/v1/hello").json()["ssid"]);
    assert_eq!(ctl(&sock, "wifi-details extra")["error"], "unknown command");

    // What the hotspot source (netd on our OS) reports.
    let netd = HotspotInfo {
        ssid: "DTT-A800S-7F2C".into(),
        bssid: "02:3c:7a:91:7f:2c".into(),
        passphrase: "abcde-fghjk-mnpqr-stuvw".into(),
        security: "wpa2-psk".into(),
        ..HotspotInfo::default()
    };
    let ts = test_server_opts(Opts {
        hotspot: Some(Arc::new(StaticHotspot(netd))),
        ..Opts::default()
    });
    let sock = ctl_socket(&ts);
    let wd = ctl(&sock, "wifi-details");
    assert_eq!(wd["ok"], true, "{wd}");
    assert_eq!(wd["ssid"], "DTT-A800S-7F2C");
    // In mock mode camweb's own rotated passphrase wins over the source's (as for pair-open).
    assert_eq!(wd["passphrase"], ctl(&sock, "pair-open")["passphrase"]);

    // Nothing known yet: an error, so the display asks its netd feed instead of showing blanks.
    let ts = test_server_opts(Opts {
        hotspot: Some(Arc::new(StaticHotspot(HotspotInfo::default()))),
        ..Opts::default()
    });
    let wd = ctl(&ctl_socket(&ts), "wifi-details");
    assert_eq!(wd["ok"], false, "{wd}");
    assert_eq!(wd["error"], "unavailable");
    assert!(wd.get("passphrase").is_none() && wd.get("ssid").is_none());
}

/// The display's watermark row (`ctl watermark [on|off]`): the DTT OS logo by default, the
/// choice kept in the data directory for `dtt-watermark` (read at the next camera start).
#[test]
fn watermark_over_the_control_socket() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let sock = ctl_socket(&ts);
    assert_eq!(ctl(&sock, "watermark"), json!({"ok": true, "on": true}));
    assert_eq!(
        ctl(&sock, "watermark on"),
        json!({"ok": true, "on": true, "changed": false})
    );
    assert_eq!(
        ctl(&sock, "watermark off"),
        json!({"ok": true, "on": false, "changed": true})
    );
    assert_eq!(ctl(&sock, "watermark"), json!({"ok": true, "on": false}));
    let file = ts.state.v1.cfg.data_dir.join("watermark");
    assert_eq!(std::fs::read_to_string(&file).expect("file"), "off\n");
    assert_eq!(ctl(&sock, "watermark blank")["ok"], false);
    assert_eq!(ctl(&sock, "watermark on")["changed"], true);
    assert_eq!(std::fs::read_to_string(&file).expect("file"), "dtt\n");
}

/// The camera's own menus read and change camera settings over the control socket, validated
/// as `PATCH /api/v1/settings` validates them.
#[test]
fn camera_settings_over_the_control_socket() {
    let ts = test_server();
    let sock = ctl_socket(&ts);
    assert_eq!(ctl(&sock, "setting VideoClipTime 2MIN")["ok"], true);
    assert_eq!(ctl(&sock, "settings")["values"]["VideoClipTime"], "2MIN");
    assert_eq!(
        ctl(&sock, "setting VideoClipTime 9MIN")["error"],
        "invalid_value"
    );
    assert_eq!(ctl(&sock, "setting NoSuch 1")["error"], "unknown_setting");
    let log = ts.mock.fifo_log().unwrap_or_default();
    assert!(
        log.iter()
            .any(|c| c.ends_with("fifo: MenuSet VideoClipTime=2MIN")),
        "{log:?}"
    );
}
