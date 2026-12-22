//! End-to-end tests of API v1 against camweb in mock mode, driven by dtt-core's own blocking
//! client (feature `client`) and raw HTTP: pairing through the open window, signed requests
//! and their rejections, epoch changes, the events socket with resume and close codes, and
//! browser sessions (cookie, CSRF, Origin).

mod common;

use std::io::Read as _;
use std::time::{Duration, Instant};

use common::{api, get, need_ffmpeg, open, request, signed_headers, test_server};
use dtt_core::client::{ClientError, Confirmation};
use dtt_core::events::{EventKind, Message, MessageType, ResumeCursor};
use dtt_core::time::{format_rfc3339, unix_now};
use serde_json::json;

fn api_err(e: &ClientError) -> (u16, &str) {
    match e {
        ClientError::Api { status, code, .. } => (*status, code.as_str()),
        other => panic!("not an API error: {other:?}"),
    }
}

/// Reads messages until one satisfies `want` (applying the resume cursor).
fn wait_for(
    ws: &mut dtt_core::client::EventSocket,
    cur: &mut ResumeCursor,
    want: impl Fn(&Message) -> bool,
) -> Message {
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(20), "timed out");
        let m = ws.next_message().expect("message");
        cur.on_message(&m);
        if want(&m) {
            return m;
        }
    }
}

fn event_kind(m: &Message) -> Option<EventKind> {
    m.event().and_then(Result::ok).map(|e| e.kind)
}

fn is_event(m: &Message, f: impl Fn(&EventKind) -> bool) -> bool {
    event_kind(m).is_some_and(|k| f(&k))
}

/// Reads until the socket closes; returns the close code.
fn close_code(ws: &mut dtt_core::client::EventSocket) -> u16 {
    loop {
        match ws.next_message() {
            Ok(_) => {}
            Err(ClientError::Closed { code, .. }) => return code,
            Err(e) => panic!("expected a close, got {e:?}"),
        }
    }
}

#[test]
fn hello_routing_and_old_routes_gone() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.addr;
    let r = get(a, "/api/v1/hello");
    assert_eq!(r.status, 200);
    let h = r.json();
    assert_eq!(
        (h["api"].clone(), h["product"].clone()),
        (json!(1), json!("dtt-os-a800s"))
    );
    assert_eq!(h["pairing"]["state"], "closed");
    assert_eq!(h["paired"], false);
    assert!(h["features"].as_array().expect("features").len() >= 10);
    assert!(h["ssid"].as_str().expect("ssid").starts_with("DTT-A800S-"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let epoch = r.header("dtt-epoch").expect("epoch").to_owned();
    assert_eq!(h["epoch"], epoch.as_str());
    assert!(r.header("dtt-time").is_some());
    // Unauthenticated: 401 with Dtt-Time and Dtt-Epoch.
    let r = get(a, "/api/v1/status");
    assert_eq!(
        (r.status, r.json()["error"]["code"].clone()),
        (401, json!("auth_required"))
    );
    assert_eq!(r.header("dtt-epoch"), Some(epoch.as_str()));
    assert!(r.header("dtt-time").is_some());
    // The Go camweb's routes are gone (API.md §13).
    for (m, p) in [
        ("GET", "/api/status"),
        ("PUT", "/api/firmware"),
        ("GET", "/api/config"),
        ("PUT", "/api/config"),
        ("GET", "/api/nvconf"),
        ("GET", "/media/GPSData000001.txt"),
        ("GET", "/api/debug/fifo"),
    ] {
        let r = request(a, m, p, &[("X-Camweb", "1")], None);
        assert_eq!(r.status, 404, "{m} {p}");
    }
    let r = get(a, "/api/v1/nope");
    assert_eq!(
        (r.status, r.json()["error"]["code"].clone()),
        (404, json!("not_found"))
    );
    let r = request(a, "DELETE", "/api/v1/hello", &[("X-Camweb", "1")], None);
    assert_eq!((r.status, r.header("allow")), (405, Some("GET, HEAD")));
    // Static UI, open, with the security headers.
    let r = get(a, "/");
    assert_eq!(
        (r.status, r.header("content-type")),
        (200, Some("text/html; charset=utf-8"))
    );
    for k in [
        "content-security-policy",
        "referrer-policy",
        "x-content-type-options",
        "x-frame-options",
        "permissions-policy",
    ] {
        assert!(r.header(k).is_some(), "{k}");
    }
    let r = get(a, "/index.html");
    assert_eq!((r.status, r.header("location")), (301, Some("./")));
    assert_eq!(get(a, "/nope").status, 404);
    for p in ["/app.js", "/live.js", "/style.css", "/icon.svg"] {
        assert_eq!(get(a, p).status, 200, "{p}");
    }
}

#[test]
fn host_origin_and_csrf_checks() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.addr;
    let port = a.port().to_string();
    let code = |r: &common::Resp| r.json()["error"]["code"].as_str().unwrap_or("").to_owned();
    // Host allowlist (DNS rebinding).
    for host in ["evil.example", "127.0.0.2", "192.168.1.1:9999"] {
        let r = request(a, "GET", "/api/v1/hello", &[("Host", host)], None);
        assert_eq!(
            (r.status, code(&r)),
            (403, "host_not_allowed".into()),
            "{host}"
        );
    }
    for host in [
        "192.168.1.1".to_owned(),
        "192.168.1.1:8080".to_owned(),
        "dashcam.local".to_owned(),
        format!("dashcam.local:{port}"),
        format!("127.0.0.1:{port}"),
    ] {
        let r = request(a, "GET", "/api/v1/hello", &[("Host", &host)], None);
        assert_eq!(r.status, 200, "{host}");
    }
    let r = request(a, "GET", "/", &[("Host", "evil.example")], None);
    assert_eq!(r.status, 403, "the UI is also behind the Host check");
    // Origin must equal http:// + Host.
    let r = request(
        a,
        "GET",
        "/api/v1/hello",
        &[("Origin", "http://evil.example")],
        None,
    );
    assert_eq!((r.status, code(&r)), (403, "origin_mismatch".into()));
    let origin = format!("http://{a}");
    let r = request(a, "GET", "/api/v1/hello", &[("Origin", &origin)], None);
    assert_eq!(r.status, 200);
    // X-Camweb on every non-GET/HEAD request.
    let r = request(a, "POST", "/api/v1/web/login", &[], Some(b"{}"));
    assert_eq!((r.status, code(&r)), (403, "csrf_header_missing".into()));
    let r = request(
        a,
        "POST",
        "/api/v1/web/login",
        &[("X-Camweb", "2")],
        Some(b"{}"),
    );
    assert_eq!(code(&r), "csrf_header_missing");
    // 64 KiB body limit.
    let big = vec![b' '; 65 * 1024];
    let r = request(
        a,
        "POST",
        "/api/v1/web/login",
        &[("X-Camweb", "1")],
        Some(&big),
    );
    assert_eq!((r.status, code(&r)), (413, "too_large".into()));
}

/// The display file `shell` reads.
fn display(ts: &common::TestServer) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(ts.dir.path().join("display.json")).expect("display"))
        .expect("json")
}

#[test]
fn pairing_window_signed_requests_and_close_delay() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.addr;
    let opened = camweb::v1::pairing::open_pairing(&ts.state.v1);
    let code = opened.code.clone();
    // The display file has the QR code, the code and the passphrase for `shell`.
    let disp = display(&ts);
    assert_eq!(disp["pairing"]["code"], code.as_str());
    assert_eq!(disp["pairing"]["state"], "open");
    assert_eq!(disp["pairing"]["qr"], opened.qr.as_deref().expect("qr"));
    assert_eq!(disp["pairing"]["passphrase"], opened.passphrase.as_str());
    let ssid = disp["ssid"].as_str().expect("ssid");
    assert_eq!(disp["pairing"]["ssid_suffix"], &ssid[ssid.len() - 4..]);
    let h = get(a, "/api/v1/hello").json();
    assert_eq!(h["pairing"]["state"], "open");
    assert_eq!(h["pairing"]["attempts_left"], 5);
    assert!(
        h["pairing"].get("code").is_none(),
        "hello never shows the code"
    );
    // While the window is open, everything but hello and pair/* is 503 pairing_mode.
    let r = get(a, "/api/v1/status");
    assert_eq!(
        (r.status, r.json()["error"]["code"].clone()),
        (503, json!("pairing_mode"))
    );
    assert!(r.header("retry-after").is_some());

    // The typed fallback: the 6-digit code.
    let client = ts.client();
    let res = client.pair(&code, "Pixel 9 Pro", "phone").expect("pair");
    let b = &res.bundle;
    assert_eq!(b.camera_id, h["camera_id"].as_str().expect("id"));
    assert!(b.ssid.starts_with("DTT-A800S-") && b.ssid == b.camera_name);
    assert_eq!(b.security, "wpa2-psk");
    assert_eq!(b.address, "192.168.1.1");
    assert_eq!(b.port, a.port());
    assert_eq!(b.passphrase.len(), 23);
    assert_eq!(b.bssid.len(), 17);
    assert_eq!(
        b.device_key_id,
        ts.state.v1.lock().identity.device_key.key_id()
    );
    // The camera asks for approval; the phone waits.
    let disp = display(&ts);
    assert_eq!(disp["pairing"]["approval"]["state"], "pending");
    assert_eq!(disp["pairing"]["approval"]["client_name"], "Pixel 9 Pro");
    assert_eq!(
        disp["pairing"]["approval"]["check_code"],
        res.check_code.as_str()
    );
    assert!(disp["pairing"].get("code").is_none() && disp["pairing"].get("qr").is_none());
    assert!(matches!(
        client.confirm_pairing(&res).expect("confirm"),
        Confirmation::Pending {
            expires_in_s: Some(55..=60)
        }
    ));
    assert!(camweb::v1::pairing::answer_pairing(&ts.state.v1, true));
    assert_eq!(
        client.confirm_pairing(&res).expect("confirm"),
        Confirmation::Approved
    );
    // The window closes 3 s after confirm; until then still pairing_mode.
    let h = get(a, "/api/v1/hello").json();
    assert_eq!(h["pairing"]["state"], "closing");
    assert_eq!(h["paired"], true);
    let e = client.status().expect_err("pairing mode");
    assert_eq!(api_err(&e), (503, "pairing_mode"));
    std::thread::sleep(Duration::from_millis(3300));
    assert_eq!(get(a, "/api/v1/hello").json()["pairing"]["state"], "closed");
    let st = client.status().expect("status");
    assert_eq!(
        st.device
            .as_ref()
            .and_then(|d| d.camera_id.clone())
            .as_deref(),
        Some(b.camera_id.as_str())
    );
    // Persisted: clients.json and device.json, mode 0600.
    use std::os::unix::fs::PermissionsExt as _;
    for f in ["clients.json", "device.json"] {
        let md = std::fs::metadata(ts.dir.path().join("data").join(f)).expect(f);
        assert_eq!(md.permissions().mode() & 0o777, 0o600, "{f}");
    }
    let dmd = std::fs::metadata(ts.dir.path().join("data")).expect("data dir");
    assert_eq!(dmd.permissions().mode() & 0o777, 0o700);
    let clients = client
        .call_json("GET", &["clients"], &[], None)
        .expect("clients");
    assert_eq!(clients[0]["kid"], res.kid.as_str());
    assert_eq!(clients[0]["kind"], "phone");
    assert_eq!(clients[0]["current"], true);
    // The pairing is in history.
    let hist = client
        .call_json("GET", &["events", "history"], &[], None)
        .expect("history");
    assert_eq!(hist["items"][0]["kind"], "client");
    assert_eq!(hist["items"][0]["change"], "paired");
    assert_eq!(hist["items"][0]["history_id"], 1);
}

#[test]
fn signature_rejections() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let err = |r: &common::Resp| {
        (
            r.status,
            r.json()["error"]["code"].as_str().unwrap_or("").to_owned(),
        )
    };
    assert_eq!(
        ts.signed(&s, "GET", "/api/v1/status", None, &[]).status,
        200
    );
    // Replay: the same signed request twice.
    let (h, _) = signed_headers(&s, "GET", "/api/v1/files/summary", b"");
    let hv: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    assert_eq!(
        request(ts.addr, "GET", "/api/v1/files/summary", &hv, None).status,
        200
    );
    let r = request(ts.addr, "GET", "/api/v1/files/summary", &hv, None);
    assert_eq!(err(&r), (401, "replay".into()));
    // Stale epoch.
    let mut stale = ts.signer(&p.kid, p.key);
    stale.observe(None, Some("0123456789abcdef"), unix_now());
    let r = ts.signed(&stale, "GET", "/api/v1/status", None, &[]);
    assert_eq!(err(&r), (401, "stale_epoch".into()));
    assert_eq!(r.header("dtt-epoch"), s.epoch());
    // Clock skew: 1000 s off camera time.
    let mut skew = ts.signer(&p.kid, p.key);
    skew.observe(Some(&(unix_now() - 1000).to_string()), None, unix_now());
    let r = ts.signed(&skew, "GET", "/api/v1/status", None, &[]);
    assert_eq!(err(&r), (401, "clock_skew".into()));
    let t: i64 = r.header("dtt-time").expect("time").parse().expect("int");
    assert!((t - unix_now()).abs() < 5);
    // Bad signature: signed for one path, sent to another.
    let (h, _) = signed_headers(&s, "GET", "/api/v1/status", b"");
    let hv: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = request(ts.addr, "GET", "/api/v1/clients", &hv, None);
    assert_eq!(err(&r), (401, "bad_signature".into()));
    // Body different from the signed one.
    let body = br#"{"values":{}}"#;
    let (h, _) = signed_headers(&s, "PATCH", "/api/v1/settings", body);
    let mut hv: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    hv.push(("X-Camweb", "1"));
    let r = request(
        ts.addr,
        "PATCH",
        "/api/v1/settings",
        &hv,
        Some(br#"{"values":{"x":1}}"#),
    );
    assert_eq!(r.status, 401, "{}", r.text());
    // Unknown key and malformed headers.
    let other = ts.signer("0011223344556677", [7u8; 32]);
    let r = ts.signed(&other, "GET", "/api/v1/status", None, &[]);
    assert_eq!(err(&r), (401, "unknown_key".into()));
    let r = request(
        ts.addr,
        "GET",
        "/api/v1/status",
        &[("Dtt-Key-Id", "XYZ"), ("Dtt-Signature", "00")],
        None,
    );
    assert_eq!(err(&r), (400, "bad_request".into()));
    // The client's own retry handles a stale epoch after PUT /time.
    let now = format_rfc3339(unix_now());
    let t = p.client.set_time(&now, 3600, "phone").expect("time");
    assert_ne!(Some(t.epoch.as_str()), s.epoch());
    let r = ts.signed(&s, "GET", "/api/v1/status", None, &[]);
    assert_eq!(err(&r), (401, "stale_epoch".into()));
    p.client
        .status()
        .expect("client re-signs with the new epoch");
}

#[test]
fn epoch_changes_on_time_set_and_clock_steps() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let mut ws = p.client.open_events(None).expect("events");
    let mut cur = ResumeCursor::default();
    let first = ws.next_message().expect("snapshot");
    cur.on_message(&first);
    assert_eq!(first.msg_type, MessageType::Snapshot);
    let e1 = get(ts.addr, "/api/v1/hello").json()["epoch"].clone();
    assert_eq!(get(ts.addr, "/api/v1/hello").json()["time_valid"], false);
    // PUT /time: new epoch, epoch_changed(clock_set), time valid with the offset applied.
    let utc = unix_now() - 7200;
    let t = p
        .client
        .set_time(&format_rfc3339(utc), 3600, "phone")
        .expect("set time");
    assert_ne!(json!(t.epoch), e1);
    let m = wait_for(&mut ws, &mut cur, |m| {
        is_event(m, |k| matches!(k, EventKind::EpochChanged { .. }))
    });
    assert_eq!(
        event_kind(&m),
        Some(EventKind::EpochChanged {
            epoch: t.epoch.clone(),
            reason: "clock_set".into()
        })
    );
    let h = get(ts.addr, "/api/v1/hello");
    let hj = h.json();
    assert_eq!(hj["time_valid"], true);
    let dtt_time: i64 = h.header("dtt-time").expect("time").parse().expect("int");
    assert!((dtt_time - utc).abs() <= 2, "camera time follows PUT /time");
    let st = p.client.status().expect("status");
    let dev = st.device.expect("device");
    assert_eq!(dev.time_source.as_deref(), Some("phone"));
    assert_eq!(dev.utc_offset_s, Some(3600));
    // The system clock holds UTC (the mock's shift is the set time minus the host clock), and
    // the zone file the shell, recorderd and cardv read has the offset (CONTRACTS "Camera
    // clock").
    use camweb::device::Device as _;
    assert!((ts.mock.clock_shift_s() + unix_now() - utc).abs() <= 2);
    let zone = ts.state.v1.zone_file();
    assert_eq!(std::fs::read_to_string(&zone).unwrap(), "3600\n");
    assert_eq!(dtt_core::clock::read_offset(&zone), Some(3600));
    // Out of the stock 2020-2037 range.
    let e = p
        .client
        .set_time("2040-01-01T00:00:00Z", 0, "phone")
        .expect_err("range");
    assert_eq!(api_err(&e), (400, "invalid_value"));
    // A clock step seen by the wall-minus-monotonic watch: epoch_changed(clock_jump).
    ts.mock.shift_clock(600);
    let m = wait_for(&mut ws, &mut cur, |m| {
        is_event(m, |k| matches!(k, EventKind::EpochChanged { .. }))
    });
    let Some(EventKind::EpochChanged { epoch, reason }) = event_kind(&m) else {
        unreachable!()
    };
    assert_eq!(reason, "clock_jump");
    assert_ne!(epoch, t.epoch);
    assert_eq!(
        get(ts.addr, "/api/v1/hello").json()["epoch"],
        epoch.as_str()
    );
}

#[test]
fn events_resume_replace_and_revoke() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.pair("phone A");
    let b = ts.pair("phone B");
    let mut ws = a.client.open_events(None).expect("events");
    let mut cur = ResumeCursor::default();
    let snap = ws.next_message().expect("snapshot");
    cur.on_message(&snap);
    assert_eq!((snap.msg_type, snap.lost), (MessageType::Snapshot, None));
    let full = snap.status().expect("status").expect("parse");
    assert!(full.device.is_some() && full.recording.is_some());
    let gs = |g: f64| EventKind::Gsensor {
        g_peak: g,
        parking: false,
        clip_ids: vec![],
    };
    ts.state.v1.emit(gs(1.5));
    let m = wait_for(&mut ws, &mut cur, |m| is_event(m, |k| *k == gs(1.5)));
    let ev = m.event().expect("event").expect("parse");
    assert!(ev.history_id.is_some(), "gsensor is stored");
    // Disconnect, miss two events, resume.
    ws.close();
    drop(ws);
    ts.state.v1.emit(gs(2.0));
    ts.state.v1.emit(EventKind::ClipSaved {
        clip_id: "Event/EV20261217-101642-000201".into(),
        category: "Event".into(),
    });
    let mut ws = a.client.open_events(Some(&cur)).expect("resume");
    let first = ws.next_message().expect("resumed");
    assert_eq!(first.msg_type, MessageType::Resumed, "{first:?}");
    let replay = first.replay.expect("replay count");
    assert!(replay >= 2, "replay {replay}");
    cur.on_message(&first);
    let mut kinds = Vec::new();
    for _ in 0..replay {
        let m = ws.next_message().expect("replayed");
        cur.on_message(&m);
        if let Some(k) = event_kind(&m) {
            kinds.push(k);
        }
    }
    assert!(kinds.contains(&gs(2.0)), "{kinds:?}");
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::ClipSaved { .. })),
        "{kinds:?}"
    );
    // An unknown stream: snapshot with lost.
    let bogus = ResumeCursor {
        stream: Some("0000000000000000".into()),
        last_seq: Some(3),
    };
    // (A second connection of the same kid replaces the first: 4001.)
    let mut ws2 = a.client.open_events(Some(&bogus)).expect("second");
    let s2 = ws2.next_message().expect("snapshot");
    assert_eq!((s2.msg_type, s2.lost), (MessageType::Snapshot, Some(true)));
    assert_eq!(close_code(&mut ws), 4001);
    // History has the stored events, oldest first, after a cursor.
    let hist = b
        .client
        .call_json(
            "GET",
            &["events", "history"],
            &[("limit", "200".into())],
            None,
        )
        .expect("history");
    let items = hist["items"].as_array().expect("items");
    let gsens: Vec<_> = items.iter().filter(|i| i["kind"] == "gsensor").collect();
    assert_eq!(gsens.len(), 2);
    assert!(
        items.iter().all(|i| i["kind"] != "clip_saved"),
        "not stored"
    );
    let after = gsens[0]["history_id"].as_u64().expect("id");
    let later = b
        .client
        .call_json(
            "GET",
            &["events", "history"],
            &[("after", after.to_string())],
            None,
        )
        .expect("history");
    assert_eq!(later["items"][0]["g_peak"], 2.0);
    // Revocation by another client closes the socket with 4002 and the key stops working.
    b.client
        .call_json("DELETE", &["clients", &a.kid], &[], None)
        .expect("revoke");
    assert_eq!(close_code(&mut ws2), 4002);
    let e = a.client.status().expect_err("revoked");
    assert_eq!(api_err(&e), (401, "unknown_key"));
    let mut bws = b.client.open_events(None).expect("events");
    let mut bc = ResumeCursor::default();
    let m = wait_for(&mut bws, &mut bc, |m| m.msg_type == MessageType::Snapshot);
    assert_eq!(m.msg_type, MessageType::Snapshot);
    // Unknown client: 404.
    let e = b
        .client
        .call_json("DELETE", &["clients", "0011223344556677"], &[], None)
        .expect_err("unknown");
    assert_eq!(api_err(&e), (404, "not_found"));
    // Heartbeat after 15 s without other messages. State messages may come first: the
    // mock SD is on the host's disk, whose free space other processes change.
    let t0 = Instant::now();
    let mut last = Instant::now();
    let hb = loop {
        assert!(t0.elapsed() < Duration::from_secs(90), "no heartbeat");
        let m = bws.next_message().expect("message");
        bc.on_message(&m);
        let quiet = last.elapsed();
        last = Instant::now();
        if m.msg_type == MessageType::Heartbeat {
            assert!(
                (Duration::from_millis(14_500)..Duration::from_secs(17)).contains(&quiet),
                "heartbeat after {quiet:?} of quiet"
            );
            break m;
        }
    };
    assert_eq!(hb.seq, bc.last_seq.expect("seq"));
}

/// A browser-style WebSocket request with the cookie and optional Origin.
fn browser_ws(
    ts: &common::TestServer,
    cookie: &str,
    origin: Option<&str>,
) -> Result<tungstenite::WebSocket<std::net::TcpStream>, u16> {
    use tungstenite::client::IntoClientRequest as _;
    let url = format!("ws://{}/api/v1/events", ts.addr);
    let mut req = url.into_client_request().expect("request");
    let h = req.headers_mut();
    h.insert("Cookie", cookie.parse().expect("cookie"));
    h.insert(
        "Sec-WebSocket-Protocol",
        "dtt-events.v1".parse().expect("proto"),
    );
    if let Some(o) = origin {
        h.insert("Origin", o.parse().expect("origin"));
    }
    let stream = std::net::TcpStream::connect(ts.addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("timeout");
    match tungstenite::client(req, stream) {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r))) => {
            Err(r.status().as_u16())
        }
        Err(e) => panic!("handshake: {e:?}"),
    }
}

#[test]
fn browser_login_cookie_csrf_and_origin() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.addr;
    let v1 = &ts.state.v1;
    let err = |r: &common::Resp| {
        (
            r.status,
            r.json()["error"]["code"].as_str().unwrap_or("").to_owned(),
        )
    };
    let login = |code: &str| {
        api(
            a,
            "POST",
            "/api/v1/web/login",
            Some(json!({"code": code, "name": "Laptop"})),
            true,
        )
    };
    // Closed: 409 pairing_closed.
    assert_eq!(err(&login("123456")), (409, "pairing_closed".into()));
    let code = camweb::v1::pairing::open_login(v1);
    let wrong = if code == "000000" { "000001" } else { "000000" };
    assert_eq!(err(&login(wrong)), (401, "bad_signature".into()));
    assert_eq!(err(&login(&code)), (429, "rate_limited".into()));
    std::thread::sleep(Duration::from_millis(1100));
    let r = login(&code);
    assert_eq!(r.status, 200, "{}", r.text());
    let set = r.header("set-cookie").expect("set-cookie").to_owned();
    let token = set
        .strip_prefix("dtt_session=")
        .and_then(|s| s.split(';').next())
        .expect("token");
    assert_eq!(token.len(), 43);
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict") && set.contains("Path=/"));
    assert!(set.contains("Max-Age=2592000"));
    let kid = r.json()["kid"].as_str().expect("kid").to_owned();
    // Single use.
    assert_eq!(err(&login(&code)), (409, "pairing_closed".into()));
    // Only the token's hash is stored.
    let clients =
        std::fs::read_to_string(ts.dir.path().join("data/clients.json")).expect("clients");
    assert!(!clients.contains(token));
    assert!(clients.contains(&dtt_core::encoding::sha256_hex(token.as_bytes())));

    let cookie = format!("dtt_session={token}");
    let ck = [("Cookie", cookie.as_str())];
    let r = request(a, "GET", "/api/v1/status", &ck, None);
    assert_eq!(r.status, 200);
    let r = request(a, "GET", "/api/v1/clients", &ck, None);
    let list = r.json();
    let me = list
        .as_array()
        .expect("list")
        .iter()
        .find(|c| c["kid"] == kid.as_str())
        .expect("listed")
        .clone();
    assert_eq!(
        (me["kind"].clone(), me["current"].clone()),
        (json!("browser"), json!(true))
    );
    // CSRF and Origin on cookie requests.
    let r = request(a, "POST", "/api/v1/actions/photo", &ck, Some(b"{}"));
    assert_eq!(err(&r), (403, "csrf_header_missing".into()));
    let r = request(
        a,
        "POST",
        "/api/v1/actions/photo",
        &[
            ("Cookie", &cookie),
            ("X-Camweb", "1"),
            ("Origin", "http://evil.example"),
        ],
        Some(b"{}"),
    );
    assert_eq!(err(&r), (403, "origin_mismatch".into()));
    let origin = format!("http://{a}");
    let r = request(
        a,
        "POST",
        "/api/v1/actions/photo",
        &[("Cookie", &cookie), ("X-Camweb", "1"), ("Origin", &origin)],
        Some(b"{}"),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    // Media works with the cookie alone (for <video>).
    let (st, _, mut body) = open(a, "GET", "/api/v1/media/GPSData000001.txt", &ck, None);
    assert_eq!(st, 200);
    let mut s = String::new();
    body.read_to_string(&mut s).expect("read");
    assert!(s.starts_with("$V02"));
    // WebSocket: a browser upgrade needs the matching Origin.
    assert_eq!(browser_ws(&ts, &cookie, None).err(), Some(403));
    assert_eq!(
        browser_ws(&ts, &cookie, Some("http://evil.example")).err(),
        Some(403)
    );
    let mut ws = browser_ws(&ts, &cookie, Some(&origin)).expect("ws");
    let m = ws.read().expect("snapshot");
    let msg = Message::parse(m.to_text().expect("text")).expect("message");
    assert_eq!(msg.msg_type, MessageType::Snapshot);
    // Without the subprotocol: 400.
    {
        use tungstenite::client::IntoClientRequest as _;
        let mut req = format!("ws://{a}/api/v1/events")
            .into_client_request()
            .expect("req");
        req.headers_mut()
            .insert("Cookie", cookie.parse().expect("c"));
        req.headers_mut()
            .insert("Origin", origin.parse().expect("o"));
        let s = std::net::TcpStream::connect(a).expect("connect");
        match tungstenite::client(req, s) {
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r))) => {
                assert_eq!(r.status().as_u16(), 400)
            }
            other => panic!("expected 400, got {:?}", other.map(|_| ())),
        }
    }
    // Client text frames are ignored; the 10th closes with 1008.
    for i in 0..10 {
        if ws
            .send(tungstenite::Message::text(format!("hi {i}")))
            .is_err()
        {
            break;
        }
    }
    let code = loop {
        match ws.read() {
            Ok(tungstenite::Message::Close(Some(f))) => break u16::from(f.code),
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(code, 1008);
    // Off the hotspot, sessions are refused unless web_on_home_wifi.
    v1.loopback_is_hotspot
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let r = request(a, "GET", "/api/v1/status", &ck, None);
    assert_eq!(err(&r), (403, "not_on_hotspot".into()));
    let c2 = camweb::v1::pairing::open_login(v1);
    assert_eq!(err(&login(&c2)), (403, "not_on_hotspot".into()));
    let r = api(
        a,
        "POST",
        "/api/v1/pair/start",
        Some(json!({"client_name": "x", "msg_b": "AA"})),
        true,
    );
    assert_eq!(err(&r), (403, "not_on_hotspot".into()));
    v1.lock().prefs.web_on_home_wifi = true;
    assert_eq!(request(a, "GET", "/api/v1/status", &ck, None).status, 200);
    v1.lock().prefs.web_on_home_wifi = false;
    v1.loopback_is_hotspot
        .store(true, std::sync::atomic::Ordering::Relaxed);
    camweb::v1::pairing::close_login(v1);
    // Logout clears the cookie and ends the session.
    let r = request(
        a,
        "POST",
        "/api/v1/web/logout",
        &[("Cookie", &cookie), ("X-Camweb", "1")],
        None,
    );
    assert_eq!(r.status, 200);
    assert!(r.header("set-cookie").expect("clear").contains("Max-Age=0"));
    let r = request(a, "GET", "/api/v1/status", &ck, None);
    assert_eq!(err(&r), (401, "auth_required".into()));
}

#[test]
fn browser_login_limits_and_revocation() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.addr;
    let v1 = &ts.state.v1;
    let err = |r: &common::Resp| {
        (
            r.status,
            r.json()["error"]["code"].as_str().unwrap_or("").to_owned(),
        )
    };
    let login = |code: &str| {
        api(
            a,
            "POST",
            "/api/v1/web/login",
            Some(json!({"code": code})),
            true,
        )
    };
    // 5 failures close sign-in.
    let code = camweb::v1::pairing::open_login(v1);
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for i in 0..5 {
        if let Some(w) = v1.lock().login.as_mut() {
            w.last_attempt = None; // skip the 1 s spacing
        }
        let want = if i < 4 {
            (401, "bad_signature")
        } else {
            (429, "too_many_attempts")
        };
        assert_eq!(err(&login(wrong)), (want.0, want.1.into()), "attempt {i}");
    }
    assert_eq!(err(&login(&code)), (409, "pairing_closed".into()));
    // 8 sessions at most.
    let mut cookies = Vec::new();
    for i in 0..8 {
        cookies.push(ts.browser_login(&format!("b{i}")));
    }
    let c = camweb::v1::pairing::open_login(v1);
    let r = login(&c);
    assert_eq!(err(&r), (409, "busy".into()));
    assert_eq!(r.json()["error"]["details"]["limit"], 8);
    // A phone revokes a browser: its socket closes with 4002, the cookie stops working.
    let p = ts.pair("phone");
    let origin = format!("http://{a}");
    let mut ws = browser_ws(&ts, &cookies[0], Some(&origin)).expect("ws");
    ws.read().expect("snapshot");
    let r = request(
        a,
        "GET",
        "/api/v1/clients",
        &[("Cookie", &cookies[0])],
        None,
    );
    let kid = r
        .json()
        .as_array()
        .expect("list")
        .iter()
        .find(|c| c["current"] == true)
        .expect("me")["kid"]
        .as_str()
        .expect("kid")
        .to_owned();
    p.client
        .call_json("DELETE", &["clients", &kid], &[], None)
        .expect("revoke");
    let code = loop {
        match ws.read() {
            Ok(tungstenite::Message::Close(Some(f))) => break u16::from(f.code),
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(code, 4002);
    let r = request(a, "GET", "/api/v1/status", &[("Cookie", &cookies[0])], None);
    assert_eq!(err(&r), (401, "auth_required".into()));
    // A revoked session frees a slot.
    let c = camweb::v1::pairing::open_login(v1);
    assert_eq!(login(&c).status, 200);
}

#[test]
fn pairing_attempt_limits() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.addr;
    let v1 = &ts.state.v1;
    let client = ts.client();
    // Outside a window.
    let e = client.pair("123456", "x", "phone").expect_err("closed");
    assert_eq!(api_err(&e), (409, "pairing_closed"));
    // One start per second.
    let code = camweb::v1::pairing::open_pairing(v1).code;
    let start = || {
        api(
            a,
            "POST",
            "/api/v1/pair/start",
            Some(json!({"client_name": "x", "client_kind": "phone", "msg_b": "AAAA"})),
            true,
        )
    };
    assert_eq!(start().status, 400, "junk msg_b");
    let r = start();
    assert_eq!(
        (r.status, r.json()["error"]["code"].clone()),
        (429, json!("rate_limited"))
    );
    assert!(r.header("retry-after").is_some());
    // Wrong codes: each shows a new code; the 5th closes the window.
    let wrong = |c: &str| {
        if c == "000000" {
            "000001".to_owned()
        } else {
            "000000".to_owned()
        }
    };
    let mut shown = code;
    for i in 0..5 {
        std::thread::sleep(Duration::from_millis(1050));
        let e = client
            .pair(&wrong(&shown), "x", "phone")
            .expect_err("wrong code");
        if i < 4 {
            assert_eq!(api_err(&e), (401, "bad_signature"), "attempt {i}");
            let h = get(a, "/api/v1/hello").json();
            assert_eq!(h["pairing"]["attempts_left"], 4 - i);
            let disp = display(&ts);
            let new = disp["pairing"]["code"].as_str().expect("code").to_owned();
            assert_ne!(new, shown, "a new code is shown");
            shown = new;
        } else {
            assert_eq!(api_err(&e), (429, "too_many_attempts"));
        }
    }
    assert_eq!(get(a, "/api/v1/hello").json()["pairing"]["state"], "closed");
    // 8 phone keys at most.
    for i in 0..8 {
        ts.pair(&format!("phone {i}"));
    }
    let code = camweb::v1::pairing::open_pairing(v1).code;
    let e = ts.client().pair(&code, "ninth", "phone").expect_err("busy");
    assert_eq!(api_err(&e), (409, "busy"));
    camweb::v1::pairing::close_pairing(v1);
    assert_eq!(v1.lock().clients.len(), 8);
}

/// `/data` cannot be written when a phone is revoked: the key is refused at once, the answer
/// says that it was not saved, and a later flush saves it.
#[test]
fn a_revocation_that_was_not_saved_says_so_and_is_tried_again() {
    use std::os::unix::fs::PermissionsExt as _;
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let v1 = &ts.state.v1;
    let (a, b, c) = (ts.pair("a"), ts.pair("b"), ts.pair("c"));
    let data = v1.store.dir().to_path_buf();
    let mode = |m: u32| {
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(m)).expect("chmod");
    };
    let on_disk = || std::fs::read_to_string(data.join("clients.json")).expect("clients.json");
    mode(0o500);
    if std::fs::write(data.join("probe"), b"").is_ok() {
        mode(0o700);
        eprintln!("running as root: skipping");
        return;
    }
    let revoke = |kid: &str| {
        a.client
            .call_json("DELETE", &["clients", kid], &[], None)
            .expect("revoke")
    };
    assert_eq!(revoke(&b.kid), json!({"ok": true, "saved": false}));
    let e = b.client.status().expect_err("revoked");
    assert_eq!(api_err(&e), (401, "unknown_key"));
    assert!(on_disk().contains(&b.kid), "the file still has it");
    assert_eq!(
        camweb::ctl::command(v1, &format!("revoke {}", c.kid)),
        json!({"ok": true, "saved": false})
    );
    // The periodic flush keeps trying.
    assert!(!v1.flush_last_seen());
    mode(0o700);
    assert!(v1.flush_last_seen());
    assert!(!on_disk().contains(&b.kid) && !on_disk().contains(&c.kid));
    // Saved: nothing more to say.
    assert_eq!(
        camweb::ctl::command(v1, "forget-all"),
        json!({"ok": true, "revoked": 1, "rotated": true})
    );
    assert!(!on_disk().contains(&a.kid));
}

/// Requests of other clients want the table written again all the time; that says nothing about
/// a revocation that is on flash.
#[test]
fn a_saved_revocation_is_not_called_unsaved_because_of_other_clients() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let v1 = &ts.state.v1;
    let a = ts.pair("a");
    let gone: Vec<_> = (0..4).map(|i| ts.pair(&format!("b{i}")).kid).collect();
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                {
                    let mut g = v1.lock();
                    for c in &mut g.clients {
                        c.last_seen_at = 0;
                    }
                    v1.touch(&mut g, &a.kid);
                }
                std::thread::sleep(Duration::from_micros(50));
            }
        });
        let said: Vec<_> = gone
            .iter()
            .map(|kid| camweb::ctl::command(v1, &format!("revoke {kid}")))
            .collect();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(said, vec![json!({"ok": true}); 4]);
    });
}

/// A device on the home network can reach the hotspot's address through the camera's home
/// address; it is not on the hotspot for that.
#[test]
fn the_hotspot_address_alone_is_not_the_hotspot() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let on = |local: &str, peer: &str| {
        ts.state.v1.on_hotspot(Some(&camweb::v1::ConnInfo {
            local: local.parse().expect("local"),
            peer: peer.parse().expect("peer"),
        }))
    };
    assert!(on("192.168.1.1:8080", "192.168.1.20:40000"));
    // As the dual-stack listener reports IPv4 connections.
    assert!(on(
        "[::ffff:192.168.1.1]:8080",
        "[::ffff:192.168.1.20]:40000"
    ));
    assert!(!on("192.168.1.1:8080", "192.168.0.20:40000"));
    assert!(!on("192.168.0.50:8080", "192.168.0.20:40000"));
    assert!(!on("192.168.1.1:8080", "[fe80::1]:40000"));
    assert!(
        on("127.0.0.1:8080", "127.0.0.1:40000"),
        "tests and mock mode"
    );
}
