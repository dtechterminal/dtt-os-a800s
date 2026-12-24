//! End-to-end tests of API v1 in mock mode, part 2: files, media downloads (Range, If-Range,
//! ETag, slots, SD latency), live view, the simulated `recorderd` features, Phase 1 feature
//! flags, settings, actions, network, updates and factory reset.

mod common;

use std::io::Read as _;
use std::time::{Duration, Instant};

use common::{
    Opts, files_with_lengths, get, need_ffmpeg, open, request, signed_headers, test_server,
    test_server_opts,
};
use dtt_core::client::{ClientError, FilesQuery, SETTING_WATERMARK};
use dtt_core::encoding::sha256_hex;
use dtt_core::events::{EventKind, MessageType, ResumeCursor};
use dtt_core::media::Camera;
use serde_json::{Value, json};

const LIVE_META: u8 = 1;
const LIVE_INIT: u8 = 2;
const LIVE_FRAG: u8 = 3;
const LIVE_ERROR: u8 = 4;
const LIVE_KEY_FRAG: u8 = 5;

fn api_err(e: &ClientError) -> (u16, &str) {
    match e {
        ClientError::Api { status, code, .. } => (*status, code.as_str()),
        other => panic!("not an API error: {other:?}"),
    }
}

fn err(r: &common::Resp) -> (u16, String) {
    (
        r.status,
        r.json()["error"]["code"].as_str().unwrap_or("").to_owned(),
    )
}

/// A signed streaming request.
fn signed_open(
    ts: &common::TestServer,
    s: &dtt_core::auth::ClientSigner,
    path: &str,
    extra: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, common::BodyReader) {
    let (h, _) = signed_headers(s, "GET", path, b"");
    let mut hv: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    hv.extend_from_slice(extra);
    open(ts.addr, "GET", path, &hv, None)
}

#[test]
fn files_listing_delete_and_gps() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    // Paging through everything with a small page.
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let page = c
            .files(&FilesQuery {
                limit: Some(3),
                cursor: cursor.clone(),
                ..Default::default()
            })
            .expect("files");
        assert!(page.items.len() <= 3);
        ids.extend(page.items.iter().map(|i| i.id.clone()));
        match page.next_cursor {
            Some(n) => cursor = Some(n),
            None => break,
        }
    }
    assert_eq!(
        ids,
        [
            "Normal/NO20261217-101700-000103",
            "Event/EV20261217-101642-000201",
            "Normal/NO20261217-101600-000102",
            "Photo/PH20261217-101531-000002",
            "Photo/PH20261217-101530-000001",
            "Normal/NO20261217-101500-000101",
            "Lapse/TL20261216-230000-000401",
            "Parking/PA20261216-223010-000301",
        ]
    );
    let ev = files_with_lengths(
        c,
        &FilesQuery {
            category: Some("Event".into()),
            ..Default::default()
        },
        1,
    );
    assert_eq!(ev.items.len(), 1);
    let e = &ev.items[0];
    assert_eq!(
        (
            e.protected,
            e.hashed,
            e.reason.as_deref(),
            e.type_code.as_str()
        ),
        (Some(true), Some(true), Some("gsensor"), "EV")
    );
    assert_eq!(e.files.len(), 2, "front and rear grouped");
    assert_eq!(e.files[0].camera, "front");
    assert!(e.duration_s.is_some_and(|d| (d - 4.0).abs() < 0.2));
    let n = c
        .files(&FilesQuery {
            category: Some("Normal".into()),
            camera: Some("front".into()),
            ..Default::default()
        })
        .expect("normal");
    let f = &n.items[0].files[0];
    assert_eq!(f.kind.as_deref(), Some("video"));
    assert_eq!(f.thumb, Some(true));
    assert_eq!(
        f.low_res_path.as_deref(),
        Some("Normal/.s_Front/NO20261217-101700-000103F.mp4")
    );
    // The seeded clips carry their recording time as mtime: closed.
    assert_eq!(f.growing, Some(false));
    assert!(f.modified_at.as_deref().is_some_and(|m| m.ends_with('Z')));
    let e = c
        .files(&FilesQuery {
            category: Some("Nope".into()),
            ..Default::default()
        })
        .expect_err("bad category");
    assert_eq!(api_err(&e), (400, "invalid_value"));
    // Summary.
    let sum = c
        .call_json("GET", &["files", "summary"], &[], None)
        .expect("summary");
    let normal_front = sum
        .as_array()
        .expect("list")
        .iter()
        .find(|s| s["category"] == "Normal" && s["camera"] == "front")
        .expect("entry")
        .clone();
    assert_eq!(normal_front["count"], 3);
    // Delete: an id removes every camera's file and the companions.
    let sd = ts.mock_sd();
    let del = |body: Value| {
        c.call_json("POST", &["files", "delete"], &[], Some(&body))
            .expect("delete")
    };
    let r = del(json!({"ids": ["Normal/NO20261217-101500-000101"]}));
    assert_eq!(r["deleted"], json!(["Normal/NO20261217-101500-000101"]));
    for gone in [
        "Normal/Front/NO20261217-101500-000101F.mp4",
        "Normal/Back/NO20261217-101500-000101B.mp4",
        "Normal/.s_Front/NO20261217-101500-000101F.mp4",
        "Normal/.t_Front/NO20261217-101500-000101F.jpg",
    ] {
        assert!(!sd.join(gone).exists(), "{gone}");
    }
    // Protected clips need include_protected; companions cannot be deleted alone.
    let ev_path = "Event/Front/EV20261217-101642-000201F.mp4";
    let r = del(
        json!({"paths": [ev_path, "Normal/.s_Front/NO20261217-101600-000102F.mp4",
                                 "Normal/Front/missing.mp4", "../etc/passwd"]}),
    );
    assert_eq!(r["failed"][ev_path]["code"], "protected");
    assert_eq!(
        r["failed"]["Normal/.s_Front/NO20261217-101600-000102F.mp4"]["code"],
        "invalid_value"
    );
    assert_eq!(r["failed"]["Normal/Front/missing.mp4"]["code"], "not_found");
    assert_eq!(r["failed"]["../etc/passwd"]["code"], "invalid_value");
    let r = del(json!({"paths": [ev_path], "include_protected": true}));
    assert_eq!(r["deleted"], json!([ev_path]));
    assert!(
        !sd.join("Event/.h_Front/EV20261217-101642-000201F.mp4.manifest.json")
            .exists()
    );
    // A file the recorder may still be writing.
    let fresh = "Normal/Front/NO20261217-101900-000105F.mp4";
    std::fs::write(sd.join(fresh), b"growing").expect("write");
    let r = del(json!({"paths": [fresh]}));
    assert_eq!(r["failed"][fresh]["code"], "file_in_use");
    let page = c
        .files(&FilesQuery {
            category: Some("Normal".into()),
            camera: Some("front".into()),
            limit: Some(1),
            ..Default::default()
        })
        .expect("files");
    assert_eq!(page.items[0].files[0].growing, Some(true));
    let e = c
        .call_json(
            "POST",
            &["files", "delete"],
            &[],
            Some(&json!({"paths": vec!["x"; 501]})),
        )
        .expect_err("too many");
    assert_eq!(api_err(&e), (400, "invalid_value"));
    // GPS.
    let g = c.call_json("GET", &["gps"], &[], None).expect("gps");
    assert_eq!(g[0]["name"], "GPSData000001.txt");
    assert!(g[0]["size_bytes"].as_u64().is_some_and(|n| n > 1000));
    let pts = c
        .call_json(
            "GET",
            &["gps", "GPSData000001.txt", "points"],
            &[("max", "10".into())],
            None,
        )
        .expect("points");
    let pts = pts.as_array().expect("points");
    assert_eq!(pts.len(), 10);
    // The mock log's first line has column 5 = 4500 (0.01°) and column 6 = 1000 (cm/s): the
    // points carry degrees and km/h.
    assert_eq!(
        (
            pts[0]["lat"].clone(),
            pts[0]["speed"].clone(),
            pts[0]["heading"].clone()
        ),
        (json!(52.52), json!(36.0), json!(45.0))
    );
    let e = c
        .call_json("GET", &["gps", "nope.txt", "points"], &[], None)
        .expect_err("bad name");
    assert_eq!(api_err(&e), (404, "not_found"));
}

impl common::TestServer {
    fn mock_sd(&self) -> std::path::PathBuf {
        self.dir.path().join("sd")
    }
}

#[test]
fn media_ranges_etags_slots_and_sd_latency() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let path = "Normal/Front/NO20261217-101500-000101F.mp4";
    let file = std::fs::read(ts.mock_sd().join(path)).expect("file");
    let mut all = Vec::new();
    let d = c.download(path, None, None, &mut all).expect("download");
    assert_eq!((d.status, all.len()), (200, file.len()));
    assert_eq!(all, file);
    let etag = d.etag.expect("etag");
    assert!(etag.starts_with(&format!("\"{}-", file.len())));
    // Resume with Range + If-Range.
    let mut part = Vec::new();
    let d = c
        .download(path, Some((100, Some(199))), Some(&etag), &mut part)
        .expect("range");
    assert_eq!(
        (d.status, d.start, part.as_slice()),
        (206, 100, &file[100..200])
    );
    assert_eq!(d.total_size, Some(file.len() as u64));
    // If-Range no longer matching: the whole file.
    let mut whole = Vec::new();
    let d = c
        .download(path, Some((100, None)), Some("\"0-0\""), &mut whole)
        .expect("stale if-range");
    assert_eq!((d.status, whole.len()), (200, file.len()));
    // Raw: 416 without a body, 304 on If-None-Match, cache headers, download disposition.
    let s = ts.signer(&p.kid, p.key);
    let r = ts.signed(
        &s,
        "GET",
        &format!("/api/v1/media/{path}"),
        None,
        &[("Range", "bytes=99999999-")],
    );
    assert_eq!((r.status, r.body.len()), (416, 0));
    assert_eq!(
        r.header("content-range"),
        Some(format!("bytes */{}", file.len()).as_str())
    );
    let r = ts.signed(
        &s,
        "GET",
        &format!("/api/v1/media/{path}"),
        None,
        &[("If-None-Match", &etag)],
    );
    assert_eq!(r.status, 304);
    let r = ts.signed(
        &s,
        "HEAD",
        &format!("/api/v1/media/{path}?download=1"),
        None,
        &[],
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("private, max-age=86400"));
    assert_eq!(
        r.header("content-disposition"),
        Some("attachment; filename=NO20261217-101500-000101F.mp4")
    );
    for bad in [
        "Event/.h_Front/EV20261217-101642-000201F.mp4.manifest.json",
        "config.txt",
        "Normal/Front/x.sh",
    ] {
        let r = ts.signed(&s, "GET", &format!("/api/v1/media/{bad}"), None, &[]);
        assert_eq!(r.status, 404, "{bad}");
    }
    // Dot segments cannot even be signed (the canonical path refuses them).
    let (h, _) = signed_headers(&s, "GET", &format!("/api/v1/media/{path}"), b"");
    let hv: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = request(
        ts.addr,
        "GET",
        "/api/v1/media/Normal/Front/../../x.mp4",
        &hv,
        None,
    );
    assert!(
        matches!(r.status, 400 | 401 | 404),
        "{} {}",
        r.status,
        r.text()
    );
    // A big (sparse) file to hold download slots: at most 2 at once.
    let big = "Normal/Front/NO20261216-090000-000050F.mp4";
    let f = std::fs::File::create(ts.mock_sd().join(big)).expect("create");
    f.set_len(100 << 20).expect("size");
    drop(f);
    let mp = format!("/api/v1/media/{big}");
    let (s1, _, mut b1) = signed_open(&ts, &s, &mp, &[]);
    let (s2, _, b2) = signed_open(&ts, &s, &mp, &[]);
    assert_eq!((s1, s2), (200, 200));
    let mut buf = vec![0u8; 1 << 20];
    b1.read_exact(&mut buf).expect("first MiB");
    std::thread::sleep(Duration::from_millis(300));
    let r = ts.signed(&s, "GET", &format!("/api/v1/media/{path}"), None, &[]);
    assert_eq!(err(&r), (503, "busy".into()));
    assert_eq!(r.header("retry-after"), Some("5"));
    assert_eq!(
        c.status()
            .expect("status")
            .activity
            .and_then(|a| a.downloads),
        Some(2)
    );
    // A player that seeks closes one and opens the next at once: it is let in every time,
    // whether or not the camera has seen the first one end.
    let mut b2 = b2;
    for i in 0..20u64 {
        drop(b2);
        let from = format!("bytes={}-", i << 20);
        let (st, _, b) = signed_open(&ts, &s, &mp, &[("Range", &from)]);
        assert_eq!(st, 206, "seek {i}");
        b2 = b;
    }
    let lat = |ms: u64| {
        c.call_json(
            "POST",
            &["debug", "sd-latency"],
            &[],
            Some(&json!({"ms": ms})),
        )
        .expect("latency")
    };
    let paused = || {
        ts.state
            .v1
            .paused
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    // Both have read as far ahead as they do, and wait for their client.
    b2.read_exact(&mut buf).expect("first MiB");
    std::thread::sleep(Duration::from_millis(500));
    // The card is slow: both wait. What is buffered is drained, so that they reach the pause.
    lat(500);
    let t0 = Instant::now();
    for (n, b) in [(1, &mut b1), (2, &mut b2)] {
        while paused() < n {
            assert!(t0.elapsed() < Duration::from_secs(10), "never paused");
            b.read_exact(&mut buf[..64 << 10]).expect("read");
        }
    }
    // Closing one frees its slot; the other still waits, and the status says so.
    drop(b2);
    let t0 = Instant::now();
    while ts
        .state
        .v1
        .downloads
        .load(std::sync::atomic::Ordering::Relaxed)
        >= 2
    {
        assert!(t0.elapsed() < Duration::from_secs(10), "slot not freed");
        std::thread::sleep(Duration::from_millis(50));
    }
    while paused() > 1 {
        assert!(t0.elapsed() < Duration::from_secs(10), "still counted");
        std::thread::sleep(Duration::from_millis(20));
    }
    let activity = c.status().expect("status").activity.expect("activity");
    assert_eq!(activity.downloads_throttled, Some(true));
    // New downloads get 503 sd_busy; the running one resumes when the card is free.
    let r = ts.signed(&s, "GET", &format!("/api/v1/media/{path}"), None, &[]);
    assert_eq!(err(&r), (503, "sd_busy".into()));
    lat(0);
    let mut n = 0u64;
    loop {
        match b1.read(&mut buf) {
            Ok(0) => break,
            Ok(k) => n += k as u64,
            Err(e) => panic!("{e}"),
        }
    }
    assert!(n > 90 << 20, "the transfer resumed and finished ({n})");
    assert_eq!(paused(), 0);
}

/// Reads live messages until `frags` fragments arrived; returns kind counts and metadata.
fn read_live(
    r: &mut impl std::io::Read,
    frags: usize,
) -> (std::collections::BTreeMap<u8, usize>, Value) {
    let mut kinds = std::collections::BTreeMap::new();
    let mut meta = Value::Null;
    while kinds.get(&LIVE_FRAG).unwrap_or(&0) + kinds.get(&LIVE_KEY_FRAG).unwrap_or(&0) < frags {
        let (k, p) = live_msg(r).expect("message");
        *kinds.entry(k).or_insert(0) += 1;
        if k == LIVE_META {
            meta = serde_json::from_slice(&p).expect("meta json");
        }
        assert_ne!(k, LIVE_ERROR, "live error {}", String::from_utf8_lossy(&p));
    }
    (kinds, meta)
}

fn live_msg(r: &mut impl std::io::Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let mut p = vec![0u8; u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize];
    r.read_exact(&mut p)?;
    Ok((h[0], p))
}

#[test]
fn live_view_v1() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server_opts(Opts {
        max_viewers: 1,
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    for (cam, want) in [("front", "avc1."), ("rear", "hvc1.")] {
        let (status, headers, mut body) = signed_open(&ts, &s, &format!("/api/v1/live/{cam}"), &[]);
        assert_eq!(status, 200);
        let ct = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        assert_eq!(ct, Some("application/octet-stream"));
        let (kinds, meta) = read_live(&mut body, 5);
        assert_eq!(
            (kinds.get(&LIVE_META), kinds.get(&LIVE_INIT)),
            (Some(&1), Some(&1))
        );
        assert!(
            meta["codec"].as_str().is_some_and(|c| c.starts_with(want)),
            "{meta}"
        );
        drop(body);
        let t0 = Instant::now();
        while ts.state.live.viewers() > 0 {
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "viewer not released"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    // Viewer limit (1 here): 503 too_many_viewers with Retry-After 5.
    let (st, _, mut body) = signed_open(&ts, &s, "/api/v1/live/front", &[]);
    assert_eq!(st, 200);
    read_live(&mut body, 1);
    let r = ts.signed(&s, "GET", "/api/v1/live/rear", None, &[]);
    assert_eq!(err(&r), (503, "too_many_viewers".into()));
    assert_eq!(r.header("retry-after"), Some("5"));
    assert_eq!(get(ts.addr, "/api/v1/live/front").status, 401);
    let r = ts.signed(&s, "GET", "/api/v1/live/side", None, &[]);
    assert_eq!(r.status, 404);
    // Heat step 2 ends the stream with a kind 4 v1 error.
    p.client
        .call_json(
            "POST",
            &["debug", "state"],
            &[],
            Some(&json!({"thermal": {"step": 2}})),
        )
        .expect("heat");
    let t0 = Instant::now();
    let err4 = loop {
        assert!(t0.elapsed() < Duration::from_secs(10), "no stop");
        let (k, payload) = live_msg(&mut body).expect("msg");
        if k == LIVE_ERROR {
            break serde_json::from_slice::<Value>(&payload).expect("json");
        }
    };
    assert_eq!(err4["error"]["code"], "heat");
    drop(body);
    std::thread::sleep(Duration::from_millis(200));
    let r = ts.signed(&s, "GET", "/api/v1/live/front", None, &[]);
    assert_eq!(err(&r), (503, "heat".into()));
    p.client
        .call_json("POST", &["debug", "state"], &[], Some(&json!({})))
        .expect("clear");
    // Revocation ends a running stream.
    ts.state.v1.lock().mock.overrides = Default::default();
    ts.state.v1.set_status(dtt_core::events::Status {
        thermal: Some(dtt_core::events::ThermalSection {
            step: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    });
    let q = ts.pair("other");
    let (st, _, mut body) = signed_open(&ts, &s, "/api/v1/live/front", &[]);
    assert_eq!(st, 200);
    read_live(&mut body, 1);
    q.client
        .call_json("DELETE", &["clients", &p.kid], &[], None)
        .expect("revoke");
    let t0 = Instant::now();
    let err4 = loop {
        assert!(t0.elapsed() < Duration::from_secs(10), "no stop");
        match live_msg(&mut body) {
            Ok((LIVE_ERROR, payload)) => {
                break serde_json::from_slice::<Value>(&payload).expect("json");
            }
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(err4["error"]["code"], "revoked");
}

/// The clock was hours ahead while a clip was recorded and was then corrected: the closed clip
/// keeps its future date and is still a closed clip, with an ETag. A date a few seconds ahead
/// may be the clip being written.
#[test]
fn a_clip_dated_in_the_future_is_closed() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let path = "Normal/Front/NO20261217-101500-000101F.mp4";
    let etag = |ahead: u64| {
        std::fs::File::options()
            .write(true)
            .open(ts.mock_sd().join(path))
            .and_then(|f| f.set_modified(std::time::SystemTime::now() + Duration::from_secs(ahead)))
            .expect("mtime");
        let mut out = Vec::new();
        p.client
            .download(path, None, None, &mut out)
            .expect("download")
            .etag
    };
    assert!(etag(3600).is_some());
    assert!(etag(20).is_none());
}

/// The rear camera is unplugged while it is watched: the recorder goes on with a dark frame at
/// full rate, so the stream itself never stops. camweb ends it when the status says `absent`;
/// a channel fault (`no_signal`) and the front camera's stream are left alone.
#[test]
fn a_rear_stream_ends_when_the_camera_is_gone() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let rear = |state: &str| {
        let doc = json!({"cameras": {"front": {"state": "ok"}, "rear": {"state": state}}});
        p.client
            .call_json("POST", &["debug", "state"], &[], Some(&doc))
            .expect("state");
    };
    let (st, _, mut body) = signed_open(&ts, &s, "/api/v1/live/rear", &[]);
    assert_eq!(st, 200);
    rear("no_signal");
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        let (k, payload) = live_msg(&mut body).expect("msg");
        assert_ne!(k, LIVE_ERROR, "{}", String::from_utf8_lossy(&payload));
    }
    rear("absent");
    let t0 = Instant::now();
    let end = loop {
        assert!(t0.elapsed() < Duration::from_secs(5), "never ended");
        let (k, payload) = live_msg(&mut body).expect("msg");
        if k == LIVE_ERROR {
            break serde_json::from_slice::<Value>(&payload).expect("json");
        }
    };
    assert_eq!(end["error"]["code"], "camera_unavailable");
    let r = ts.signed(&s, "GET", "/api/v1/live/rear", None, &[]);
    assert_eq!(err(&r), (503, "camera_unavailable".into()));
    // The front camera's stream does not care.
    let (st, _, mut front) = signed_open(&ts, &s, "/api/v1/live/front", &[]);
    assert_eq!(st, 200);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        let (k, payload) = live_msg(&mut front).expect("msg");
        assert_ne!(k, LIVE_ERROR, "{}", String::from_utf8_lossy(&payload));
    }
}

#[test]
fn mock_recorderd_still_mark_not_event_manifest() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    // Still: JPEG, ETag "<counter>-<size>", 304 while the picture is unchanged.
    c.call_json("POST", &["actions", "record_stop"], &[], None)
        .expect("stop");
    let st = c
        .still(Camera::Front, false, None)
        .expect("still")
        .expect("jpeg");
    assert_eq!(&st.jpeg[..2], &[0xff, 0xd8]);
    let tag = st.etag.clone().expect("etag");
    assert!(tag.ends_with("-small\""), "{tag}");
    assert_eq!(st.refresh_s, 3);
    assert!(st.captured_at.is_some());
    assert!(
        c.still(Camera::Front, false, Some(&tag))
            .expect("304")
            .is_none()
    );
    let large = c
        .still(Camera::Rear, true, None)
        .expect("still")
        .expect("jpeg");
    assert!(large.etag.expect("etag").ends_with("-large\""));
    c.call_json("POST", &["actions", "record_start"], &[], None)
        .expect("start");
    // Mark this moment: 202, then moment_marked with the marked clips: `EV` on the card (as the
    // stock recorder's locked clips, CAMERA-ISSUES R16), reason `marked` from the manifest.
    let mut ws = c.open_events(None).expect("events");
    let mut cur = ResumeCursor::default();
    cur.on_message(&ws.next_message().expect("snapshot"));
    let m = c.mark(None, Some(5), Some(10)).expect("mark");
    assert!(m.clip_ids_pending);
    let t0 = Instant::now();
    let ids = loop {
        assert!(t0.elapsed() < Duration::from_secs(20), "no moment_marked");
        let msg = ws.next_message().expect("msg");
        cur.on_message(&msg);
        if let Some(Ok(e)) = msg.event()
            && let EventKind::MomentMarked {
                moment_id,
                clip_ids,
            } = e.kind
        {
            assert_eq!(moment_id, m.moment_id);
            break clip_ids;
        }
    };
    assert_eq!(ids, ["Event/EV20261217-101700-000103"]);
    let moments = c
        .call_json("GET", &["moments"], &[], None)
        .expect("moments");
    assert_eq!(moments[0]["state"], "done");
    let e = c.mark(None, Some(61), None).expect_err("range");
    assert_eq!(api_err(&e), (400, "invalid_value"));
    let ev = c
        .files(&FilesQuery {
            category: Some("Event".into()),
            ..Default::default()
        })
        .expect("files");
    assert!(
        ev.items.iter().all(|i| i.type_code == "EV"),
        "{:?}",
        ev.items
    );
    let mk = ev
        .items
        .iter()
        .find(|i| i.id == ids[0])
        .expect("marked clip");
    assert_eq!(
        (mk.reason.as_deref(), mk.hashed, mk.protected),
        (Some("marked"), Some(true), Some(true))
    );
    // The seeded impact clip keeps its own reason.
    let impact = ev
        .items
        .iter()
        .find(|i| i.id == "Event/EV20261217-101642-000201")
        .expect("impact clip");
    assert_eq!(impact.reason.as_deref(), Some("gsensor"));
    // The manifest verifies against the device key from the pairing bundle.
    let mk_path = &mk.files[0].path;
    let env = c
        .call_json(
            "GET",
            &[
                "manifest",
                "Event",
                "Front",
                "EV20261217-101700-000103F.mp4",
            ],
            &[],
            None,
        )
        .expect("manifest");
    let manifest = dtt_core::encoding::unb64u(env["manifest"].as_str().expect("m")).expect("b64");
    let sig = dtt_core::encoding::unb64u(env["signature"].as_str().expect("s")).expect("b64");
    let file = std::fs::read(ts.mock_sd().join(mk_path)).expect("file");
    let v = dtt_core::incident::verify(&manifest, &sig, &p.device_key, &file);
    assert!(v.is_valid(), "{v:?}");
    let mut tampered = file.clone();
    tampered[1000] ^= 1;
    assert!(!dtt_core::incident::verify(&manifest, &sig, &p.device_key, &tampered).is_valid());
    let e = c
        .call_json(
            "GET",
            &[
                "manifest",
                "Normal",
                "Front",
                "NO20261217-101700-000103F.mp4",
            ],
            &[],
            None,
        )
        .expect_err("not hashed");
    assert_eq!(api_err(&e), (404, "not_hashed"));
    // Thumbnails.
    let s = ts.signer(&p.kid, p.key);
    let r = ts.signed(
        &s,
        "GET",
        "/api/v1/thumb/Event/Front/EV20261217-101642-000201F.mp4",
        None,
        &[],
    );
    assert_eq!(
        (r.status, r.header("content-type")),
        (200, Some("image/jpeg"))
    );
    assert_eq!(r.header("cache-control"), Some("private, max-age=86400"));
    let r = ts.signed(
        &s,
        "GET",
        "/api/v1/thumb/Normal/Front/NO20261217-111111-000999F.mp4",
        None,
        &[],
    );
    assert_eq!(err(&r), (404, "no_thumbnail".into()));
    // Not an event: EV moves to Normal as NO; the marked copy goes away (its original exists).
    let r = c
        .call_json(
            "POST",
            &["files", "not-event"],
            &[],
            Some(
                &json!({"ids": ["Event/EV20261217-101642-000201", "Event/EV20261217-101700-000103",
                                 "Normal/NO20261217-101600-000102"]}),
            ),
        )
        .expect("not-event");
    assert_eq!(
        r["moved"],
        json!({"Event/EV20261217-101642-000201": "Normal/NO20261217-101642-000201",
               "Event/EV20261217-101700-000103": "Normal/NO20261217-101700-000103"})
    );
    assert_eq!(
        r["failed"]["Normal/NO20261217-101600-000102"]["code"],
        "invalid_value"
    );
    let sd = ts.mock_sd();
    assert!(
        sd.join("Normal/Front/NO20261217-101642-000201F.mp4")
            .exists()
    );
    assert!(
        sd.join("Normal/Back/NO20261217-101642-000201B.mp4")
            .exists()
    );
    assert!(
        !sd.join("Event/.h_Front/EV20261217-101642-000201F.mp4.manifest.json")
            .exists()
    );
    let n = c
        .files(&FilesQuery {
            category: Some("Normal".into()),
            ..Default::default()
        })
        .expect("files");
    let moved = n
        .items
        .iter()
        .find(|i| i.id == "Normal/NO20261217-101642-000201")
        .expect("moved clip");
    assert_eq!((moved.protected, moved.hashed), (Some(false), Some(false)));
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < Duration::from_secs(10), "no not_event event");
        let msg = ws.next_message().expect("msg");
        if let Some(Ok(e)) = msg.event()
            && matches!(e.kind, EventKind::NotEvent { .. })
        {
            assert!(e.history_id.is_some());
            break;
        }
    }
}

#[test]
fn phase1_features_report_not_supported() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server_opts(Opts {
        phase1: true,
        ..Opts::default()
    });
    let h = get(ts.addr, "/api/v1/hello").json();
    assert_eq!(
        h["features"],
        json!([
            "events",
            "live",
            "files",
            "gps",
            "settings",
            "actions",
            "time",
            "clients",
            "speedcams",
            "diagnostics",
            "start_picture",
            "screen_language",
            "nav"
        ])
    );
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    for (m, path, body) in [
        ("GET", "/api/v1/still/front", None),
        ("POST", "/api/v1/moments", Some(&b"{}"[..])),
        ("GET", "/api/v1/moments", None),
        (
            "POST",
            "/api/v1/files/not-event",
            Some(&br#"{"ids":[]}"#[..]),
        ),
        (
            "GET",
            "/api/v1/thumb/Event/Front/EV20261217-101642-000201F.mp4",
            None,
        ),
        (
            "GET",
            "/api/v1/manifest/Event/Front/EV20261217-101642-000201F.mp4",
            None,
        ),
        ("GET", "/api/v1/network", None),
        ("GET", "/api/v1/update", None),
    ] {
        let r = ts.signed(&s, m, path, body, &[]);
        assert_eq!(err(&r), (501, "not_supported".into()), "{m} {path}");
    }
    // Phase 1 listing: no reason for EV clips, no thumbnails, no hashes.
    let ev = p
        .client
        .files(&FilesQuery {
            category: Some("Event".into()),
            ..Default::default()
        })
        .expect("files");
    let e = &ev.items[0];
    assert_eq!(
        (e.reason.as_deref(), e.hashed, e.protected),
        (None, Some(false), Some(true))
    );
    assert_eq!(e.files[0].thumb, Some(false));
    // Events still work (camweb samples the stock state).
    let mut ws = p.client.open_events(None).expect("events");
    let m = ws.next_message().expect("snapshot");
    assert_eq!(m.msg_type, MessageType::Snapshot);
    let st = m.status().expect("status").expect("parse");
    assert_eq!(
        st.recording.and_then(|r| r.state).as_deref(),
        Some("recording")
    );
}

#[test]
fn settings_actions_network_update_and_factory_reset() {
    if !need_ffmpeg() {
        return;
    }
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let fifo = || {
        c.call_json("GET", &["debug", "fifo"], &[], None)
            .expect("fifo")
            .as_array()
            .expect("list")
            .iter()
            .map(|v| v.as_str().unwrap_or("").to_owned())
            .collect::<Vec<_>>()
    };
    // Settings: schema with ids, atomic PATCH.
    let st = c.settings().expect("settings");
    let ids: Vec<&str> = st.schema.iter().filter_map(|s| s["id"].as_str()).collect();
    assert!(ids.contains(&"VideoRes") && ids.contains(&"web_on_home_wifi"));
    assert!(
        !ids.iter()
            .any(|i| ["ADAS", "LDWS", "FCWS", "SAG"].contains(i))
    );
    assert!(st.schema.iter().all(|s| s.get("store").is_none()
        && s["apply"]
            == if s["id"] == SETTING_WATERMARK {
                "restart"
            } else {
                "live"
            }));
    // The clip watermark: the DTT OS logo by default; a change applies at the next camera
    // start, and camweb never restarts the recorder for it.
    assert_eq!(st.values[SETTING_WATERMARK], "ON");
    assert_eq!(c.watermark_on().expect("wm"), Some(true));
    assert_eq!(
        c.set_watermark(true).expect("same")[SETTING_WATERMARK],
        "restart"
    );
    let applied = c.set_watermark(false).expect("off");
    assert_eq!(applied[SETTING_WATERMARK], "restart");
    assert_eq!(c.watermark_on().expect("wm"), Some(false));
    assert!(
        !fifo()
            .iter()
            .any(|l| l.contains("restart") || l.contains("watermark")),
        "the recorder is left alone"
    );
    let mut wm = serde_json::Map::new();
    wm.insert(SETTING_WATERMARK.into(), json!("BLANK"));
    assert_eq!(
        api_err(&c.patch_settings(&wm).expect_err("bad")),
        (400, "invalid_value")
    );
    assert_eq!(st.values["VideoRes"], "3840x2160P30");
    let mut bad = serde_json::Map::new();
    bad.insert("VideoRes".into(), json!("1920x1080P30"));
    bad.insert("SpeedUnit".into(), json!("furlongs"));
    let e = c.patch_settings(&bad).expect_err("invalid");
    assert_eq!(api_err(&e), (400, "invalid_value"));
    assert_eq!(
        c.settings().expect("s").values["VideoRes"],
        "3840x2160P30",
        "nothing applied"
    );
    let mut unk = serde_json::Map::new();
    unk.insert("Nope".into(), json!("1"));
    assert_eq!(
        api_err(&c.patch_settings(&unk).expect_err("unknown")),
        (400, "unknown_setting")
    );
    let mut good = serde_json::Map::new();
    good.insert("VideoRes".into(), json!("1920x1080P30"));
    good.insert("web_on_home_wifi".into(), json!("ON"));
    let applied = c.patch_settings(&good).expect("patch");
    assert_eq!(applied["VideoRes"], "live");
    assert!(
        fifo()
            .iter()
            .any(|l| l.ends_with("MenuSet VideoRes=1920x1080P30"))
    );
    assert_eq!(c.settings().expect("s").values["web_on_home_wifi"], "ON");
    // Actions.
    c.call_json("POST", &["actions", "photo"], &[], None)
        .expect("photo");
    assert!(fifo().iter().any(|l| l.ends_with("fifo: capture")));
    let e = c
        .call_json("POST", &["actions", "format_sd"], &[], None)
        .expect_err("confirm");
    assert_eq!(api_err(&e), (409, "confirm_required"));
    c.call_json(
        "POST",
        &["actions", "format_sd"],
        &[],
        Some(&json!({"confirm": "format_sd"})),
    )
    .expect("format");
    assert!(fifo().iter().any(|l| l.ends_with("fifo: app 14")));
    assert!(
        !ts.state.v1.lengths.reading(),
        "no clip is opened while cardv formats"
    );
    let e = c
        .call_json("POST", &["actions", "dance"], &[], None)
        .expect_err("unknown");
    assert_eq!(api_err(&e), (404, "not_found"));
    // Network.
    let n = c
        .call_json("GET", &["network"], &[], None)
        .expect("network");
    assert!(n["hotspot"].get("passphrase").is_none());
    assert_eq!(n["home"]["configured"], false);
    let e = c
        .call_json(
            "PUT",
            &["network", "home"],
            &[],
            Some(&json!({"ssid": "Home", "passphrase": "short"})),
        )
        .expect_err("short");
    assert_eq!(api_err(&e), (400, "invalid_value"));
    c.call_json(
        "PUT",
        &["network", "home"],
        &[],
        Some(&json!({"ssid": "Home", "passphrase": "longenough"})),
    )
    .expect("home");
    let n = c
        .call_json("GET", &["network"], &[], None)
        .expect("network");
    assert_eq!(
        (n["home"]["configured"].clone(), n["home"]["ssid"].clone()),
        (json!(true), json!("Home"))
    );
    assert!(!n.to_string().contains("longenough"));
    let r = c
        .call_json("POST", &["network", "hotspot", "rotate"], &[], None)
        .expect("rotate");
    let pass = r["passphrase"].as_str().expect("pass");
    assert_eq!(pass.len(), 23);
    assert!(pass.split('-').all(|g| {
        g.len() == 5
            && g.bytes()
                .all(|b| b"23456789abcdefghjkmnpqrstuvwxyz".contains(&b))
    }));
    c.call_json("DELETE", &["network", "home"], &[], None)
        .expect("delete home");
    // Update: chunked upload with offsets, verification, install.
    let pkg: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let sha = sha256_hex(&pkg);
    let s = ts.signer(&p.kid, p.key);
    let put = |off: usize, end: usize, size: bool| {
        let q = if size {
            format!("?offset={off}&size={}", pkg.len())
        } else {
            format!("?offset={off}")
        };
        ts.signed(
            &s,
            "PUT",
            &format!("/api/v1/update/package/{sha}{q}"),
            Some(&pkg[off..end]),
            &[("Content-Type", "application/octet-stream")],
        )
    };
    let r = put(0, 100_000, true);
    assert_eq!(
        (r.status, r.json()["received_bytes"].clone()),
        (200, json!(100_000)),
        "{}",
        r.text()
    );
    let r = put(150_000, 200_000, false);
    assert_eq!(err(&r), (409, "upload_offset_mismatch".into()));
    assert_eq!(r.json()["error"]["details"]["received_bytes"], 100_000);
    // A chunk whose bytes differ from the signed hash is not committed.
    let (h, _) = signed_headers(
        &s,
        "PUT",
        &format!("/api/v1/update/package/{sha}?offset=100000"),
        &pkg[100_000..200_000],
    );
    let mut hv: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    hv.push(("X-Camweb", "1"));
    let forged = vec![0u8; 100_000];
    let r = request(
        ts.addr,
        "PUT",
        &format!("/api/v1/update/package/{sha}?offset=100000"),
        &hv,
        Some(&forged),
    );
    assert_eq!(err(&r), (401, "bad_signature".into()));
    let pr = c
        .call_json("GET", &["update", "package", &sha], &[], None)
        .expect("progress");
    assert_eq!(
        pr,
        json!({"received_bytes": 100_000, "size_bytes": 300_000})
    );
    assert_eq!(put(100_000, 200_000, false).status, 200);
    assert_eq!(put(200_000, 300_000, false).status, 200);
    let wait_state = |want: &str| {
        let t0 = Instant::now();
        loop {
            let u = c.call_json("GET", &["update"], &[], None).expect("update");
            if u["state"] == want {
                return u;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(15),
                "update stuck at {u}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let u = wait_state("verified");
    let version = format!("mock-{}", &sha[..8]);
    assert_eq!(u["staged"]["version"], version.as_str());
    let e = c
        .call_json(
            "POST",
            &["update", "install"],
            &[],
            Some(&json!({"sha256": "00".repeat(32)})),
        )
        .expect_err("not staged");
    assert_eq!(api_err(&e), (404, "not_found"));
    c.call_json(
        "POST",
        &["update", "install"],
        &[],
        Some(&json!({"sha256": sha})),
    )
    .expect("install");
    std::thread::sleep(Duration::from_millis(200));
    let u = wait_state("idle");
    assert_eq!(u["current"]["version"], version.as_str());
    assert_eq!(u["current"]["counter"], 1);
    let hist = c
        .call_json(
            "GET",
            &["events", "history"],
            &[("limit", "200".into())],
            None,
        )
        .expect("history");
    let states: Vec<&str> = hist["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|i| i["kind"] == "update")
        .filter_map(|i| i["state"].as_str())
        .collect();
    assert_eq!(
        states,
        ["verifying", "verified", "installing", "restarting", "idle"]
    );
    // Factory reset: new identity, every key gone.
    let id0 = get(ts.addr, "/api/v1/hello").json()["camera_id"].clone();
    let mut ws = c.open_events(None).expect("events");
    ws.next_message().expect("snapshot");
    c.call_json(
        "POST",
        &["actions", "factory_reset"],
        &[],
        Some(&json!({"confirm": "factory_reset"})),
    )
    .expect("reset");
    let code = loop {
        match ws.next_message() {
            Ok(_) => {}
            Err(ClientError::Closed { code, .. }) => break code,
            Err(e) => panic!("{e:?}"),
        }
    };
    assert_eq!(code, 4002);
    let h = get(ts.addr, "/api/v1/hello").json();
    assert_ne!(h["camera_id"], id0);
    assert_eq!(h["paired"], false);
    let e = c.status().expect_err("key gone");
    assert_eq!(api_err(&e), (401, "unknown_key"));
}

/// API.md §11 `armed`: a camera without the A/B boot script says so before any upload,
/// refuses the first chunk with 409 `not_armed` (nothing is staged) and refuses install.
#[test]
fn update_reports_armed_and_refuses_uploads_when_not_armed() {
    let ts = test_server();
    let p = ts.pair("phone");
    let c = &p.client;
    let u = c.update_status().expect("status");
    assert_eq!(u.armed, Some(true), "the mock is armed");
    ts.state.v1.lock().update.armed = false;
    let raw = c.call_json("GET", &["update"], &[], None).expect("update");
    assert_eq!(raw["armed"], json!(false));
    assert_eq!(c.update_status().expect("status").armed, Some(false));
    let pkg: Vec<u8> = (0..50_000u32).map(|i| (i % 253) as u8).collect();
    let sha = sha256_hex(&pkg);
    let s = ts.signer(&p.kid, p.key);
    let r = ts.signed(
        &s,
        "PUT",
        &format!("/api/v1/update/package/{sha}?offset=0&size={}", pkg.len()),
        Some(&pkg),
        &[("Content-Type", "application/octet-stream")],
    );
    assert_eq!(err(&r), (409, "not_armed".into()), "{}", r.text());
    assert!(r.text().contains("one-time setup"), "{}", r.text());
    assert!(c.update_upload_progress(&sha).expect("progress").is_none());
    assert_eq!(c.update_status().expect("status").state, "idle");
    // Armed again (an SD install): the same upload goes through.
    ts.state.v1.lock().update.armed = true;
    let r = ts.signed(
        &s,
        "PUT",
        &format!("/api/v1/update/package/{sha}?offset=0&size={}", pkg.len()),
        Some(&pkg),
        &[("Content-Type", "application/octet-stream")],
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let t0 = Instant::now();
    while c.update_status().expect("status").state != "verified" {
        assert!(t0.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(50));
    }
    // Not armed by the time of the install: refused, nothing changes.
    ts.state.v1.lock().update.armed = false;
    let e = c
        .call_json(
            "POST",
            &["update", "install"],
            &[],
            Some(&json!({"sha256": sha})),
        )
        .expect_err("not armed");
    assert_eq!(api_err(&e), (409, "not_armed"));
    assert_eq!(c.update_status().expect("status").state, "verified");
}
