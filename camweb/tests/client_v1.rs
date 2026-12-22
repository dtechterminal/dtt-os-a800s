//! End-to-end tests of dtt-core's client calls (feature `client`) against camweb in mock mode:
//! live view framing and closing, the events socket closed from another thread, revocation and
//! unpairing (4002), thumbnails, delete with the 90 s protection, downloads with progress and
//! resume, GPS logs, incident manifests, Not an event, moments, history, actions, network,
//! clients and update upload with resume and install.
//!
//! The Kotlin-facing wrappers (`dtt_core::ffi`) are tested in core/tests/client.rs: camweb
//! builds dtt-core with `client` only.

mod common;

use std::io::Write as _;
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use common::{Opts, need_ffmpeg, test_server, test_server_opts};
use dtt_core::client::{
    ApiClient, CameraAction, ClientError, LiveMessage, LiveStream, TransferProgress,
};
use dtt_core::events::{EventKind, MessageType};
use dtt_core::media::{Camera, downsample, parse_gps_log};

fn api_err(e: &ClientError) -> (u16, &str) {
    match e {
        ClientError::Api { status, code, .. } => (*status, code.as_str()),
        other => panic!("not an API error: {other:?}"),
    }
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

fn box_type(b: &[u8]) -> &[u8] {
    &b[4..8]
}

/// Reads the start of a live stream: `Meta`, `Init`, then `frags` fragments, the first a key
/// fragment. Returns the codec string.
fn read_live_start(s: &mut LiveStream, frags: usize) -> String {
    let codec = match s.next_message().expect("meta").expect("open") {
        LiveMessage::Meta {
            codec,
            format,
            width,
            height,
        } => {
            assert!(matches!(format.as_str(), "h264" | "h265"), "{format}");
            assert!(width > 0 && height > 0);
            codec
        }
        m => panic!("first message {m:?}"),
    };
    match s.next_message().expect("init").expect("open") {
        LiveMessage::Init { bytes } => {
            assert_eq!(box_type(&bytes), b"ftyp");
            assert!(bytes.windows(4).any(|w| w == b"moov"), "moov in init");
        }
        m => panic!("second message {m:?}"),
    }
    for i in 0..frags {
        match s.next_message().expect("fragment").expect("open") {
            LiveMessage::Fragment { bytes, key } => {
                assert_eq!(box_type(&bytes), b"moof");
                assert!(bytes.windows(4).any(|w| w == b"mdat"));
                if i == 0 {
                    assert!(key, "the first fragment is a key frame");
                }
            }
            m => panic!("fragment {i}: {m:?}"),
        }
    }
    codec
}

fn wait_viewers(ts: &common::TestServer, n: usize) {
    let t0 = Instant::now();
    while ts.state.live.viewers() != n {
        assert!(t0.elapsed() < Duration::from_secs(10), "viewers stuck");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn live_view_framing_limits_close_and_revoke() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let mut front = c.open_live(Camera::Front).expect("front");
    assert!(read_live_start(&mut front, 10).starts_with("avc1."));
    let mut rear = c.open_live(Camera::Rear).expect("rear");
    assert!(read_live_start(&mut rear, 3).starts_with("hvc1."));
    // Two viewers at most.
    let e = c.open_live(Camera::Front).expect_err("third viewer");
    assert_eq!(api_err(&e), (503, "too_many_viewers"));
    assert!(matches!(
        e,
        ClientError::Api {
            retry_after_s: Some(5),
            ..
        }
    ));
    // Closing from another thread ends a reader at once and frees the slot.
    let closer = front.closer();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut n = 0;
        let end = loop {
            match front.next_message() {
                Ok(Some(_)) => n += 1,
                other => break other.map(|_| ()),
            }
        };
        tx.send((Instant::now(), n, end)).expect("send");
    });
    std::thread::sleep(Duration::from_millis(300));
    let t0 = Instant::now();
    closer.close();
    let (at, n, end) = rx.recv_timeout(Duration::from_secs(5)).expect("reader");
    let latency = at - t0;
    eprintln!("live close latency: {latency:?} after {n} messages");
    assert!(latency < Duration::from_secs(1), "{latency:?}");
    assert!(end.is_ok(), "a closed stream ends cleanly: {end:?}");
    drop(rear);
    wait_viewers(&ts, 0);
    // Revocation ends a running stream with a Stopped message, then the stream ends.
    let q = ts.pair("other");
    let mut s = c.open_live(Camera::Front).expect("live");
    read_live_start(&mut s, 1);
    q.client.revoke_client(&p.kid).expect("revoke");
    let t0 = Instant::now();
    let stopped = loop {
        assert!(t0.elapsed() < Duration::from_secs(10), "no stop");
        match s.next_message().expect("message") {
            Some(LiveMessage::Stopped { code, detail }) => break (code, detail),
            Some(_) => {}
            None => panic!("ended without Stopped"),
        }
    };
    assert_eq!(stopped.0, "revoked");
    assert!(!stopped.1.is_empty());
    assert!(s.next_message().expect("end").is_none());
}

/// Blocks a reader thread in `next_message`, closes the socket from this thread, and returns
/// how long the reader took to return, and what it returned.
fn close_while_reading(
    mut ws: dtt_core::client::EventSocket,
) -> (Duration, Result<(), ClientError>) {
    let closer = ws.closer();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let end = loop {
            match ws.next_message() {
                Ok(_) => {}
                Err(e) => break Err(e),
            }
        };
        tx.send((Instant::now(), end)).expect("send");
    });
    std::thread::sleep(Duration::from_millis(500));
    let t0 = Instant::now();
    closer.close();
    let (at, end) = rx.recv_timeout(Duration::from_secs(5)).expect("reader");
    (at - t0, end)
}

#[test]
fn events_close_latency_revoke_and_unpair() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let a = ts.pair("phone a");
    let b = ts.pair("phone b");
    // Closing from another thread: the blocked read returns at once with Closed(1000).
    let mut ws = a.client.open_events(None).expect("events");
    assert_eq!(
        ws.next_message().expect("snapshot").msg_type,
        MessageType::Snapshot
    );
    let (latency, end) = close_while_reading(ws);
    eprintln!("events close latency: {latency:?}");
    assert!(latency < Duration::from_secs(1), "{latency:?}");
    assert!(
        matches!(end, Err(ClientError::Closed { code: 1000, .. })),
        "{end:?}"
    );
    // The camera dropped that connection: a new one is not "replaced" by it.
    let mut ws = a.client.open_events(None).expect("events");
    ws.next_message().expect("snapshot");
    // Polite close from the reading thread still works.
    ws.close();
    assert!(matches!(
        ws.next_message(),
        Err(ClientError::Closed { code: 1000, .. })
    ));

    // Revocation by another phone: 4002, and the key stops working.
    let mut ws = a.client.open_events(None).expect("events");
    ws.next_message().expect("snapshot");
    let listed = b.client.clients().expect("clients");
    let me = listed.iter().find(|c| c.current).expect("current");
    assert_eq!(me.kid, b.kid);
    assert_eq!(me.kind.as_deref(), Some("phone"));
    assert!(listed.iter().any(|c| c.kid == a.kid && !c.current));
    b.client.revoke_client(&a.kid).expect("revoke");
    assert_eq!(close_code(&mut ws), 4002);
    let e = a.client.status().expect_err("revoked");
    assert_eq!(api_err(&e), (401, "unknown_key"));
    let e = b.client.revoke_client(&a.kid).expect_err("gone");
    assert_eq!(api_err(&e), (404, "not_found"));

    // Unpair on the phone revokes its own key: its own socket closes with 4002.
    let mut ws = b.client.open_events(None).expect("events");
    ws.next_message().expect("snapshot");
    b.client.unpair().expect("unpair");
    assert_eq!(close_code(&mut ws), 4002);
    assert_eq!(b.client.key_id(), None);
    assert!(matches!(b.client.status(), Err(ClientError::NotPaired)));
    assert!(matches!(b.client.unpair(), Err(ClientError::NotPaired)));
    // A key the camera no longer knows still unpairs locally.
    a.client.unpair().expect("unknown key counts as unpaired");
    let c = ts.pair("phone c");
    let listed = c.client.clients().expect("clients");
    assert_eq!(listed.len(), 1, "{listed:?}");
    // History shows both revocations.
    let h = c.client.events_history(None, Some(200)).expect("history");
    let revoked: Vec<String> = h
        .items
        .iter()
        .filter_map(|e| match &e.event.kind {
            EventKind::Client { change, kid, .. } if change == "revoked" => Some(kid.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(revoked, [a.kid.clone(), b.kid.clone()]);
    assert!(h.items.iter().all(|e| e.event.history_id.is_some()));
    assert!(h.items.iter().all(|e| e.time.is_some()));
    // Paging with `after`.
    let first = c.client.events_history(None, Some(1)).expect("page");
    assert_eq!(first.items.len(), 1);
    let after: u64 = first.next_cursor.expect("more").parse().expect("id");
    let rest = c.client.events_history(Some(after), None).expect("rest");
    assert_eq!(rest.items.len(), h.items.len() - 1);
}

#[test]
fn thumbnails_summary_delete_and_recent_file_protection() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let sd = ts.dir.path().join("sd");
    let sum = c.files_summary().expect("summary");
    let nf = sum
        .iter()
        .find(|s| s.category == "Normal" && s.camera == "front")
        .expect("Normal front");
    assert_eq!(nf.count, 3);
    assert!(nf.bytes > 0);
    // Thumbnails: JPEG with a strong ETag, 304 when unchanged, 404 no_thumbnail.
    let path = "Normal/Front/NO20261217-101700-000103F.mp4";
    let t = c.thumbnail(path, None).expect("thumb").expect("jpeg");
    assert_eq!(&t.jpeg[..2], &[0xff, 0xd8]);
    let tag = t.etag.expect("etag");
    assert!(c.thumbnail(path, Some(&tag)).expect("304").is_none());
    std::fs::remove_file(sd.join("Normal/.t_Front/NO20261217-101700-000103F.jpg"))
        .expect("rm thumb");
    let e = c.thumbnail(path, None).expect_err("no thumb");
    assert_eq!(api_err(&e), (404, "no_thumbnail"));

    // 90 s protection while recording: a file modified just now is in use.
    let fresh = "Normal/Front/NO20261217-101900-000105F.mp4";
    let full = sd.join(fresh);
    std::fs::write(&full, b"growing").expect("write");
    let r = c
        .delete_files(&[fresh.to_owned()], &[], false)
        .expect("delete");
    assert_eq!(r.failed[fresh].code, "file_in_use");
    assert!(r.deleted.is_empty());
    assert!(full.exists());
    // 91 s later it is closed and can go.
    std::fs::File::options()
        .write(true)
        .open(&full)
        .expect("open")
        .set_modified(SystemTime::now() - Duration::from_secs(91))
        .expect("mtime");
    let r = c
        .delete_files(&[fresh.to_owned()], &[], false)
        .expect("delete");
    assert_eq!(r.deleted, [fresh]);
    assert!(r.failed.is_empty());
    assert!(!full.exists());
    // Recording stopped: a fresh file is not protected any more.
    std::fs::write(&full, b"new").expect("write");
    c.action(CameraAction::RecordStop, false).expect("stop");
    let r = c
        .delete_files(&[fresh.to_owned()], &[], false)
        .expect("delete");
    assert_eq!(r.deleted, [fresh]);
    c.action(CameraAction::RecordStart, false).expect("start");
    // Protected clips, companions, ids, and the batch limit.
    let ev = "Event/Front/EV20261217-101642-000201F.mp4";
    let low = "Normal/.s_Front/NO20261217-101600-000102F.mp4";
    let r = c
        .delete_files(
            &[ev.into(), low.into(), "Normal/Front/missing.mp4".into()],
            &[],
            false,
        )
        .expect("delete");
    assert_eq!(r.failed[ev].code, "protected");
    assert_eq!(r.failed[low].code, "invalid_value");
    assert_eq!(r.failed["Normal/Front/missing.mp4"].code, "not_found");
    assert!(!r.failed[ev].message.is_empty());
    let id = "Normal/NO20261217-101500-000101";
    let r = c.delete_files(&[], &[id.into()], false).expect("delete id");
    assert_eq!(r.deleted, [id]);
    assert!(
        !sd.join("Normal/Back/NO20261217-101500-000101B.mp4")
            .exists()
    );
    let r = c
        .delete_files(&[], &["Event/EV20261217-101642-000201".into()], true)
        .expect("delete protected");
    assert_eq!(r.deleted.len(), 1);
    let e = c
        .delete_files(&vec!["x".to_owned(); 501], &[], false)
        .expect_err("too many");
    assert_eq!(api_err(&e), (400, "invalid_value"));
}

#[test]
fn downloads_with_progress_cancel_and_resume() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let path = "Event/Front/EV20261217-101642-000201F.mp4";
    let want = std::fs::read(ts.dir.path().join("sd").join(path)).expect("source");
    let size = want.len() as u64;
    // Into memory, recording every report.
    let mut reports: Vec<TransferProgress> = Vec::new();
    let mut got = Vec::new();
    let out = c
        .download_with_progress(path, None, None, &mut got, &mut |pr| {
            reports.push(pr.clone());
            true
        })
        .expect("download");
    assert!(!out.cancelled);
    assert_eq!(got, want);
    assert_eq!((out.info.status, out.info.bytes_written), (200, size));
    assert!(reports.len() >= 2);
    assert_eq!(reports[0].bytes_done, 0);
    assert_eq!(reports.last().map(|r| r.bytes_done), Some(size));
    assert!(reports.iter().all(|r| r.total_bytes == Some(size)));
    assert!(
        reports
            .windows(2)
            .all(|w| w[0].bytes_done <= w[1].bytes_done)
    );
    let etag = reports[0].etag.clone().expect("etag of a closed file");
    assert_eq!(out.info.etag.as_deref(), Some(etag.as_str()));

    let dir = common::TempDir::new();
    let dest = dir.path().join("clip.mp4");
    // Cancelled from the first report: nothing transferred, the ETag is known.
    let mut first = None;
    let out = c
        .download_file(path, &dest, false, None, &mut |pr| {
            first = Some(pr.clone());
            false
        })
        .expect("download");
    assert!(out.cancelled);
    assert_eq!(out.info.bytes_written, 0);
    assert_eq!(std::fs::metadata(&dest).expect("dest").len(), 0);
    assert_eq!(first.and_then(|f| f.etag), Some(etag.clone()));
    // A partial file (a dropped connection), resumed with Range + If-Range.
    let half = want.len() / 2;
    std::fs::write(&dest, &want[..half]).expect("partial");
    let mut starts = Vec::new();
    let out = c
        .download_file(path, &dest, true, Some(&etag), &mut |pr| {
            starts.push(pr.bytes_done);
            true
        })
        .expect("resume");
    assert_eq!(
        (out.info.status, out.info.start, out.info.bytes_written),
        (206, half as u64, size - half as u64)
    );
    assert_eq!(starts[0], half as u64);
    assert_eq!(std::fs::read(&dest).expect("dest"), want);
    // Resuming a complete file: 416, recognised as complete by HEAD, nothing transferred.
    let out = c
        .download_file(path, &dest, true, Some(&etag), &mut |_| true)
        .expect("complete");
    assert_eq!((out.info.bytes_written, out.info.start), (0, size));
    assert!(!out.cancelled);
    assert_eq!(std::fs::read(&dest).expect("dest"), want);
    // A stale ETag: the camera sends the whole file and it is rewritten.
    std::fs::write(&dest, b"junk junk junk").expect("junk");
    let out = c
        .download_file(path, &dest, true, Some("\"0-0\""), &mut |_| true)
        .expect("changed");
    assert_eq!((out.info.status, out.info.bytes_written), (200, size));
    assert_eq!(std::fs::read(&dest).expect("dest"), want);
}

#[test]
fn gps_logs_points_and_phone_side_parse() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let logs = c.gps_logs().expect("gps");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].name, "GPSData000001.txt");
    let raw = std::fs::read_to_string(ts.dir.path().join("sd/GPSData000001.txt")).expect("raw");
    assert_eq!(logs[0].size_bytes, raw.len() as u64);
    assert!(
        logs[0]
            .modified_at
            .as_deref()
            .is_some_and(|m| m.ends_with('Z'))
    );
    // Full resolution, every column, parsed on the phone.
    let full = c.gps_log(&logs[0].name).expect("log");
    assert_eq!(full, parse_gps_log(&raw));
    assert_eq!(full.len(), 300);
    assert_eq!(
        (full[0].lat, full[0].lon, full[0].speed),
        (52.52, 13.405, Some(36.0))
    );
    assert_eq!(full[0].heading, Some(45.0));
    assert_eq!(
        full[0].clip.as_deref(),
        Some("NO20261217-101500-000101F.mp4")
    );
    assert_eq!(full[0].aux, [Some(0.0), Some(0.0), Some(0.0)]);
    assert!(full.windows(2).all(|w| w[0].t < w[1].t));
    // The camera's downsampled parse agrees on what it sends.
    let pts = c.gps_points(&logs[0].name, Some(10)).expect("points");
    let want = downsample(&full, 10);
    assert_eq!(pts.len(), 10);
    for (a, b) in pts.iter().zip(&want) {
        assert_eq!(
            (a.t, a.lat, a.lon, a.speed, a.heading),
            (b.t, b.lat, b.lon, b.speed, b.heading)
        );
        assert!(a.aux.is_empty() && a.clip.is_none());
    }
    assert_eq!(c.gps_points(&logs[0].name, None).expect("all").len(), 300);
    assert!(matches!(
        c.gps_log("../etc/passwd"),
        Err(ClientError::InvalidInput(_))
    ));
    let e = c.gps_points("nope.txt", None).expect_err("bad name");
    assert_eq!(api_err(&e), (404, "not_found"));
}

#[test]
fn incident_manifest_moments_and_not_event() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let sd = ts.dir.path().join("sd");
    // The seeded EV clip has a signed manifest that verifies with the pairing device key.
    let ev = "Event/Front/EV20261217-101642-000201F.mp4";
    let m = c.manifest(ev).expect("manifest");
    assert_eq!(m.signature.len(), 64);
    assert_eq!(
        m.device_key_id,
        dtt_core::pairing::public_key_id(&p.device_key)
    );
    let file = std::fs::read(sd.join(ev)).expect("clip");
    let v = dtt_core::incident::verify(&m.manifest, &m.signature, &p.device_key, &file);
    assert!(v.is_valid(), "{v:?}");
    let e = c
        .manifest("Normal/Front/NO20261217-101700-000103F.mp4")
        .expect_err("not hashed");
    assert_eq!(api_err(&e), (404, "not_hashed"));
    // Mark a moment; it shows up in the list, pending then done.
    let mk = c.mark(None, Some(5), Some(10)).expect("mark");
    let t0 = Instant::now();
    let done = loop {
        assert!(t0.elapsed() < Duration::from_secs(20), "moment not done");
        let list = c.moments().expect("moments");
        let me = list
            .iter()
            .find(|x| x.moment_id == mk.moment_id)
            .expect("listed")
            .clone();
        if me.state.as_deref() == Some("done") {
            break me;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!((done.pre_s, done.post_s), (Some(5), Some(10)));
    assert!(!done.clip_ids.is_empty());
    // Not an event: EV moves back to Normal as NO and loses its manifest.
    let id = "Event/EV20261217-101642-000201";
    let r = c
        .not_event(&[id.into(), "Normal/NO20261217-101700-000103".into()])
        .expect("not event");
    assert_eq!(r.moved[id], "Normal/NO20261217-101642-000201");
    assert_eq!(
        r.failed["Normal/NO20261217-101700-000103"].code,
        "invalid_value"
    );
    assert!(
        sd.join("Normal/Front/NO20261217-101642-000201F.mp4")
            .exists()
    );
    let e = c.manifest(ev).expect_err("gone");
    assert_eq!(api_err(&e), (404, "not_hashed"));
    let h = c.events_history(None, None).expect("history");
    assert!(h.items.iter().any(|e| matches!(
        &e.event.kind,
        EventKind::NotEvent { moved } if moved.get(id).map(String::as_str)
            == Some("Normal/NO20261217-101642-000201")
    )));
}

#[test]
fn actions_network_and_feature_gaps() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let fifo = |c: &ApiClient| -> Vec<String> {
        serde_json::from_value(
            c.call_json("GET", &["debug", "fifo"], &[], None)
                .expect("fifo"),
        )
        .unwrap_or_default()
    };
    c.action(CameraAction::RecordStop, false).expect("stop");
    c.action(CameraAction::Photo, false).expect("photo");
    c.action(CameraAction::RecordStart, false).expect("start");
    let log = fifo(c).join("\n");
    for cmd in ["rec 0", "capture", "rec 1"] {
        assert!(log.contains(cmd), "{cmd} in {log}");
    }
    let e = c
        .action(CameraAction::FormatSd, false)
        .expect_err("needs confirm");
    assert_eq!(api_err(&e), (409, "confirm_required"));
    let e = c
        .action(CameraAction::FactoryReset, false)
        .expect_err("needs confirm");
    assert_eq!(api_err(&e), (409, "confirm_required"));
    c.action(CameraAction::FormatSd, true).expect("format");
    assert!(fifo(c).join("\n").contains("app 14"));
    // Network.
    let n = c.network().expect("network");
    let hs = n.hotspot.expect("hotspot");
    assert!(
        hs.ssid
            .as_deref()
            .is_some_and(|s| s.starts_with("DTT-A800S-"))
    );
    assert_eq!(hs.security.as_deref(), Some("wpa2-psk"));
    assert!(!n.home.expect("home").configured);
    c.set_home_wifi("Home", "correct horse").expect("home");
    let home = c.network().expect("network").home.expect("home");
    assert_eq!(
        (home.configured, home.ssid.as_deref()),
        (true, Some("Home"))
    );
    let e = c.set_home_wifi("Home", "short").expect_err("short");
    assert_eq!(api_err(&e), (400, "invalid_value"));
    c.forget_home_wifi().expect("forget");
    assert!(!c.network().expect("network").home.expect("home").configured);
    let rot = c.rotate_hotspot_passphrase().expect("rotate");
    assert_eq!(rot.passphrase.len(), 23);
    assert_eq!(rot.apply_in_s, Some(10));
    // Phase 1 builds report what they lack as 501 not_supported.
    let ts1 = test_server_opts(Opts {
        phase1: true,
        ..Opts::default()
    });
    let q = ts1.pair("phone");
    let qc = &q.client;
    let path = "Normal/Front/NO20261217-101700-000103F.mp4";
    for e in [
        qc.thumbnail(path, None).map(|_| ()).expect_err("thumbs"),
        qc.manifest(path).map(|_| ()).expect_err("incident"),
        qc.not_event(&[]).map(|_| ()).expect_err("not_event"),
        qc.moments().map(|_| ()).expect_err("moments"),
        qc.network().map(|_| ()).expect_err("network"),
        qc.update_status().map(|_| ()).expect_err("update"),
    ] {
        assert_eq!(api_err(&e), (501, "not_supported"));
    }
    assert!(!qc.gps_logs().expect("gps is phase 1").is_empty());
}

/// A deterministic package: `size` bytes, optionally with a mock-failure prefix.
fn package(size: usize, seed: u32, prefix: &[u8]) -> Vec<u8> {
    let mut v = prefix.to_vec();
    let mut x = seed;
    while v.len() < size {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        v.push((x >> 24) as u8);
    }
    v
}

fn wait_update(c: &ApiClient, want: &str) -> dtt_core::client::UpdateStatus {
    let t0 = Instant::now();
    loop {
        let s = c.update_status().expect("status");
        if s.state == want {
            return s;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "update stuck in {s:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn update_upload_resume_cancel_and_install() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let dir = common::TempDir::new();
    let before = c.update_status().expect("status");
    assert_eq!(before.state, "idle");
    let counter = before.current.and_then(|cur| cur.counter).unwrap_or(0);

    // 9 MiB + 1000: three chunks. Send the first one by hand, then resume with the file call.
    let pkg = package((9 << 20) + 1000, 7, b"");
    let size = pkg.len() as u64;
    let sha = dtt_core::encoding::sha256_hex(&pkg);
    let file = dir.path().join("update.pkg");
    std::fs::write(&file, &pkg).expect("pkg");
    assert_eq!(c.update_upload_progress(&sha).expect("progress"), None);
    let chunk = dtt_core::client::UPDATE_CHUNK_BYTES;
    let n = c
        .upload_update_chunk(&sha, 0, Some(size), &pkg[..chunk])
        .expect("chunk 0");
    assert_eq!(n, chunk as u64);
    let pr = c
        .update_upload_progress(&sha)
        .expect("progress")
        .expect("some");
    assert_eq!((pr.received_bytes, pr.size_bytes), (chunk as u64, size));
    let e = c
        .upload_update_chunk(&sha, 123, None, b"x")
        .expect_err("offset");
    assert_eq!(api_err(&e), (409, "upload_offset_mismatch"));
    assert_eq!(c.update_status().expect("status").state, "receiving");
    // Resume: progress starts at what the camera holds; cancel after the next chunk.
    let mut seen = Vec::new();
    let out = c
        .upload_update_file(&file, &mut |pr| {
            seen.push(pr.bytes_done);
            seen.len() < 2
        })
        .expect("upload");
    assert!(out.cancelled);
    assert_eq!(out.sha256, sha);
    assert_eq!(seen, [chunk as u64, 2 * chunk as u64]);
    assert_eq!(out.received_bytes, 2 * chunk as u64);
    // And the rest.
    let mut seen = Vec::new();
    let out = c
        .upload_update_file(&file, &mut |pr| {
            assert_eq!(pr.total_bytes, Some(size));
            assert!(pr.etag.is_none());
            seen.push(pr.bytes_done);
            true
        })
        .expect("upload");
    assert!(!out.cancelled);
    assert_eq!((out.received_bytes, out.size_bytes), (size, size));
    assert_eq!(seen, [2 * chunk as u64, size]);
    let st = wait_update(c, "verified");
    let staged = st.staged.expect("staged");
    assert_eq!(staged.sha256, sha);
    let version = staged.version.expect("version");
    assert_eq!(version, format!("mock-{}", &sha[..8]));
    // Install: installing → restarting → idle with the new version.
    c.install_update(&sha).expect("install");
    let st = wait_update(c, "idle");
    let cur = st.current.expect("current");
    assert_eq!(cur.version.as_deref(), Some(version.as_str()));
    assert_eq!(cur.counter, Some(counter + 1));
    let e = c.install_update(&sha).expect_err("nothing staged");
    assert_eq!(api_err(&e), (404, "not_found"));

    // A package the camera rejects, and cancelling a partial upload.
    let bad = package(1000, 9, b"dtt-mock-fail:rollback ");
    let bad_file = dir.path().join("bad.pkg");
    std::fs::write(&bad_file, &bad).expect("bad");
    let out = c
        .upload_update_file(&bad_file, &mut |_| true)
        .expect("upload");
    assert_eq!(out.received_bytes, 1000);
    let st = wait_update(c, "failed");
    assert_eq!(st.code.as_deref(), Some("rollback"));
    let other = package(5 << 20, 11, b"");
    let other_file = dir.path().join("other.pkg");
    std::fs::write(&other_file, &other).expect("other");
    let out = c
        .upload_update_file(&other_file, &mut |pr| pr.bytes_done == 0)
        .expect("upload");
    assert!(out.cancelled);
    assert_eq!(out.received_bytes, chunk as u64);
    c.cancel_update(&out.sha256).expect("cancel");
    assert_eq!(
        c.update_upload_progress(&out.sha256).expect("progress"),
        None
    );
    assert_eq!(c.update_status().expect("status").state, "idle");
    let e = c.cancel_update(&out.sha256).expect_err("nothing");
    assert_eq!(api_err(&e), (404, "not_found"));
}

/// A phone whose link dropped in the middle of a chunk comes back while the camera still waits
/// for the rest of it: the client sees `busy`, although the camera answers without reading the
/// new chunk, and the upload goes on once the camera lets go of the old one.
#[test]
fn update_upload_waits_while_an_earlier_chunk_is_held() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let dir = common::TempDir::new();
    let pkg = package((9 << 20) + 1000, 13, b"");
    let size = pkg.len() as u64;
    let sha = dtt_core::encoding::sha256_hex(&pkg);
    let file = dir.path().join("update.pkg");
    std::fs::write(&file, &pkg).expect("pkg");
    let chunk = dtt_core::client::UPDATE_CHUNK_BYTES;
    c.upload_update_chunk(&sha, 0, Some(size), &pkg[..chunk])
        .expect("chunk 0");

    // The cut-off chunk: signed for 4 MiB, but only 1,000 bytes arrive.
    let signer = ts.signer(&p.kid, p.key);
    let path = format!("/api/v1/update/package/{sha}?offset={chunk}");
    let body = &pkg[chunk..2 * chunk];
    let mut head = format!(
        "PUT {path} HTTP/1.1\r\nHost: {}\r\nX-Camweb: 1\r\nContent-Length: {chunk}\r\n",
        ts.addr
    );
    for (k, v) in common::signed_headers(&signer, "PUT", &path, body).0 {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut held = TcpStream::connect(ts.addr).expect("connect");
    held.write_all(head.as_bytes()).expect("head");
    held.write_all(&body[..1000]).expect("part");
    // Held once the camera answers busy before it looks at the offset.
    let t0 = Instant::now();
    loop {
        let e = c
            .upload_update_chunk(&sha, 123, None, b"x")
            .expect_err("wrong offset");
        if api_err(&e) == (409, "busy") {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "not held: {e:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    for _ in 0..5 {
        let e = c
            .upload_update_chunk(&sha, chunk as u64, None, body)
            .expect_err("held");
        assert_eq!(api_err(&e), (409, "busy"));
    }

    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        drop(held);
    });
    let mut seen = Vec::new();
    let out = c
        .upload_update_file(&file, &mut |pr| {
            seen.push(pr.bytes_done);
            true
        })
        .expect("upload");
    release.join().expect("release");
    assert_eq!((out.received_bytes, out.cancelled), (size, false));
    assert_eq!(seen[..2], [chunk as u64; 2], "it waited: {seen:?}");
    assert_eq!(
        wait_update(c, "verified").staged.expect("staged").sha256,
        sha
    );
}
