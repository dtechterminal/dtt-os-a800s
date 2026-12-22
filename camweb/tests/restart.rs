//! *Restart camera* (`POST /api/v1/actions/reboot`, API.md §10.2) on the real device: camweb's
//! own user may not signal init, so the supervisor is asked, and a refusal reaches the client.

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use camweb::device::real::RealDevice;
use camweb::live::LiveManager;
use camweb::server::{App, serve};
use camweb::state::AppState;
use camweb::v1::V1Config;
use dtt_core::client::{ApiClient, ClientConfig, ClientError};
use serde_json::{Value, json};

#[test]
fn the_supervisor_restarts_the_camera_or_the_client_hears_that_it_did_not() {
    let dir = common::TempDir::new();
    // The supervisor's socket: every request line is recorded; `allow` answers it.
    let sock = dir.path().join("supervisor.sock");
    let l = UnixListener::bind(&sock).expect("bind");
    let allow = Arc::new(AtomicBool::new(false));
    let (seen_tx, seen) = mpsc::channel::<Value>();
    let ok = allow.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.expect("accept");
            let mut line = String::new();
            BufReader::new(c.try_clone().expect("clone"))
                .read_line(&mut line)
                .expect("line");
            seen_tx
                .send(serde_json::from_str(&line).expect("json"))
                .expect("send");
            let reply = if ok.load(Ordering::SeqCst) {
                json!({"ok": true})
            } else {
                json!({"ok": false, "error": "not allowed"})
            };
            writeln!(c, "{reply}").expect("reply");
        }
    });

    let mut cfg = V1Config::new(false, dir.path().join("data"));
    cfg.display_file = Some(dir.path().join("display.json"));
    let sd = dir.path().join("sd").to_string_lossy().into_owned();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let d = Arc::new(RealDevice::new(&sd, "127.0.0.1", sock));
            let live = LiveManager::new(d.clone(), false, 2);
            let state = Arc::new(AppState::new(d, None, live, cfg).expect("state"));
            let l = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            tx.send((l.local_addr().expect("addr"), state.clone()))
                .expect("send");
            serve(l, App::new(state)).await;
        });
    });
    let (addr, state) = rx.recv().expect("start");
    let code = camweb::v1::pairing::open_pairing(&state.v1).code;
    let client = ApiClient::new(ClientConfig {
        host: "127.0.0.1".into(),
        port: addr.port(),
        io_timeout: Duration::from_secs(20),
        ..ClientConfig::default()
    })
    .expect("client");
    let res = client.pair(&code, "Test phone", "phone").expect("pair");
    client.confirm_pairing(&res).expect("confirm (pending)");
    assert!(camweb::v1::pairing::answer_pairing(&state.v1, true));
    client.confirm_pairing(&res).expect("confirm");
    camweb::v1::pairing::close_pairing(&state.v1);

    let mut ws = client.open_events(None).expect("events");
    ws.next_message().expect("snapshot");
    let reboot = || client.call_json("POST", &["actions", "reboot"], &[], Some(&json!({})));

    // Refused: an error, and the events socket stays open.
    match reboot() {
        Err(ClientError::Api { status, code, .. }) => {
            assert_eq!((status, code.as_str()), (503, "unavailable"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(seen.recv().expect("asked"), json!({"op": "reboot"}));
    assert_eq!(state.v1.lock().hub.connections(), 1);

    // Accepted: 202, and every client is told (4000).
    allow.store(true, Ordering::SeqCst);
    reboot().expect("202");
    assert_eq!(seen.recv().expect("asked"), json!({"op": "reboot"}));
    loop {
        match ws.next_message() {
            Ok(_) => {}
            Err(ClientError::Closed { code, .. }) => {
                assert_eq!(code, 4000);
                break;
            }
            Err(e) => panic!("{e:?}"),
        }
    }
}
