//! Connections and request bodies that never end: a phone that walks out of Wi-Fi range in the
//! middle of an upload, and a device on the hotspot that holds connections open. Neither may
//! keep the owner's phone out (API.md §2.1).

mod common;

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{Phone, TestServer, need_ffmpeg, signed_headers, test_server};
use dtt_core::encoding::sha256_hex;

/// Sends a request head with `Content-Length: len` and `sent` as the start of its body, and
/// leaves the connection open.
fn hold(
    addr: SocketAddr,
    line: &str,
    headers: &[(&str, &str)],
    len: usize,
    sent: &[u8],
) -> TcpStream {
    let mut s = TcpStream::connect(addr).expect("connect");
    let mut head = format!("{line} HTTP/1.1\r\nHost: {addr}\r\nX-Camweb: 1\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {len}\r\n\r\n"));
    s.write_all(head.as_bytes()).expect("head");
    s.write_all(sent).expect("body");
    s
}

/// The whole answer (camweb closes the connection after it) and how long it took.
fn answer(mut s: TcpStream, max: Duration) -> (String, Duration) {
    s.set_read_timeout(Some(max)).expect("timeout");
    let t0 = Instant::now();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if out.is_empty() => panic!("no answer in {max:?}: {e}"),
            Err(_) => break,
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), t0.elapsed())
}

fn put(ts: &TestServer, p: &Phone, sha: &str, pkg: &[u8]) -> common::Resp {
    let s = ts.signer(&p.kid, p.key);
    ts.signed(
        &s,
        "PUT",
        &format!("/api/v1/update/package/{sha}?offset=0&size={}", pkg.len()),
        Some(pkg),
        &[],
    )
}

/// The phone leaves in the middle of an update chunk, with no FIN or RST: later uploads are
/// `busy` only until the chunk's timer ends, not until the camera restarts.
#[test]
fn a_held_update_chunk_ends_and_the_next_upload_works() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    ts.state.v1.body_wait_ms.store(1500, Ordering::Relaxed);
    let p = ts.pair("phone");
    let pkg = vec![7u8; 300_000];
    let sha = sha256_hex(&pkg);
    let path = format!("/api/v1/update/package/{sha}?offset=0&size={}", pkg.len());
    let signer = ts.signer(&p.kid, p.key);
    let (h, _) = signed_headers(&signer, "PUT", &path, &pkg);
    let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let held = hold(ts.addr, &format!("PUT {path}"), &h, pkg.len(), &pkg[..1000]);
    let t0 = Instant::now();
    while !ts.state.v1.lock().update.writing {
        assert!(t0.elapsed() < Duration::from_secs(5), "never written");
        std::thread::sleep(Duration::from_millis(10));
    }
    let r = put(&ts, &p, &sha, &pkg);
    assert_eq!(
        (r.status, r.json()["error"]["code"].as_str()),
        (409, Some("busy"))
    );
    let (a, _) = answer(held, Duration::from_secs(10));
    assert!(a.starts_with("HTTP/1.1 400"), "{a}");
    assert!(a.contains("upload interrupted"), "{a}");
    let r = put(&ts, &p, &sha, &pkg);
    assert_eq!(r.status, 200, "{}", r.text());
}

/// A JSON body that trickles in ends as a whole after the same time, however often a byte comes.
#[test]
fn a_trickled_json_body_ends() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    ts.state.v1.body_wait_ms.store(1500, Ordering::Relaxed);
    let s = hold(ts.addr, "POST /api/v1/web/login", &[], 60_000, b"{");
    let mut w = s.try_clone().expect("clone");
    std::thread::spawn(move || {
        while w.write_all(b" ").is_ok() {
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let (a, took) = answer(s, Duration::from_secs(10));
    assert!(a.starts_with("HTTP/1.1 400"), "{a}");
    assert!(took < Duration::from_secs(5), "{took:?}");
}

/// A device without a key cannot make camweb wait for a body: the 401 comes at once, before the
/// rest of the body, for an unsigned request, an unknown key id and an unknown session.
#[test]
fn a_request_that_cannot_pass_is_refused_before_its_body() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let path = "/api/v1/clients/0123456789abcdef";
    let line = format!("DELETE {path}");
    let quick = Duration::from_secs(5); // far below the 30 s a body may take
    let (a, _) = answer(hold(ts.addr, &line, &[], 65_536, &[b' '; 65_000]), quick);
    assert!(
        a.starts_with("HTTP/1.1 401") && a.contains("auth_required"),
        "{a}"
    );
    let cookie = [("Cookie", "dtt_session=nobody")];
    let (a, _) = answer(hold(ts.addr, &line, &cookie, 65_536, b"{"), quick);
    assert!(a.contains("auth_required"), "{a}");
    // An unknown key: 401 `unknown_key`, and it still counts for the back-off (API.md 4.7).
    let stranger = ts.signer("00000000000000aa", [1; 32]);
    for n in 0..=camweb::v1::auth::FAILURE_LIMIT {
        let (h, _) = signed_headers(&stranger, "DELETE", path, b"");
        let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (a, _) = answer(hold(ts.addr, &line, &h, 65_536, b"{"), quick);
        let want = if n < camweb::v1::auth::FAILURE_LIMIT {
            "unknown_key"
        } else {
            "rate_limited"
        };
        assert!(a.contains(want), "{n}: {a}");
    }
    // A paired phone's body is waited for: no answer yet.
    ts.state.v1.lock().limiter = Default::default();
    let s = ts.signer(&p.kid, p.key);
    let (h, _) = signed_headers(&s, "DELETE", path, b"");
    let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut held = hold(ts.addr, &line, &h, 65_536, b"{");
    held.set_read_timeout(Some(Duration::from_millis(700)))
        .expect("timeout");
    assert!(
        held.read(&mut [0; 16]).is_err(),
        "answered without the body"
    );
}

/// One device's connections above the limit are closed at once, and a freed one is given again.
#[test]
fn connections_of_one_peer_are_limited() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let mut held: Vec<TcpStream> = (0..camweb::server::MAX_CONNS_PER_PEER)
        .map(|_| {
            // Answered once, so each is counted before the next connects; then kept open.
            let mut s = TcpStream::connect(ts.addr).expect("connect");
            s.write_all(format!("GET /icon.svg HTTP/1.1\r\nHost: {}\r\n\r\n", ts.addr).as_bytes())
                .expect("request");
            assert!(s.read(&mut [0; 64]).expect("answer") > 0);
            s
        })
        .collect();
    let hello = || {
        let mut s = TcpStream::connect(ts.addr).expect("connect");
        let _ = s.write_all(
            format!("GET /api/v1/hello HTTP/1.1\r\nHost: {}\r\n\r\n", ts.addr).as_bytes(),
        );
        s.set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        s.read(&mut [0; 64]).unwrap_or(0)
    };
    assert_eq!(hello(), 0, "one more than the limit is closed");
    held.pop();
    let t0 = Instant::now();
    while hello() == 0 {
        assert!(t0.elapsed() < Duration::from_secs(5), "never admitted");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The package cannot be read back for its check (here it is deleted while its last bytes come
/// in; on the camera a card error): it is `failed` with `io` and gone, so the client can send
/// it again from the start.
#[test]
fn a_package_that_cannot_be_read_back_can_be_sent_again() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let pkg = vec![9u8; 200_000];
    let sha = sha256_hex(&pkg);
    let path = format!("/api/v1/update/package/{sha}?offset=0&size={}", pkg.len());
    let signer = ts.signer(&p.kid, p.key);
    let (h, _) = signed_headers(&signer, "PUT", &path, &pkg);
    let mut h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    h.push(("Connection", "close"));
    let line = format!("PUT {path}");
    let mut s = hold(ts.addr, &line, &h, pkg.len(), &pkg[..1000]);
    let staged = camweb::device::Device::sd_root(&*ts.mock)
        .join(".dtt-update")
        .join(format!("{sha}.pkg"));
    // The first bytes are in the file: it is open, and deleting its name changes only the check.
    let t0 = Instant::now();
    while std::fs::metadata(&staged).map_or(0, |m| m.len()) < 1000 {
        assert!(t0.elapsed() < Duration::from_secs(5), "never written");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::remove_file(&staged).expect("remove");
    s.write_all(&pkg[1000..]).expect("rest");
    let (a, _) = answer(s, Duration::from_secs(10));
    assert!(a.starts_with("HTTP/1.1 200"), "{a}");
    let wait = |want: &str| {
        let t0 = Instant::now();
        loop {
            let u = p
                .client
                .call_json("GET", &["update"], &[], None)
                .expect("update");
            if u["state"] == want {
                return u;
            }
            assert!(t0.elapsed() < Duration::from_secs(10), "{u}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    assert_eq!(wait("failed")["code"], "io");
    assert!(
        p.client
            .update_upload_progress(&sha)
            .expect("progress")
            .is_none()
    );
    assert_eq!(put(&ts, &p, &sha, &pkg).status, 200);
    wait("verified");
}
