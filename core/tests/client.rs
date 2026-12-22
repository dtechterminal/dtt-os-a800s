//! The blocking API client against a small in-test camera: a std-only HTTP/1.1 server that
//! uses this crate's own server side ([`Verifier`], [`PairingServer`], [`EventStream`]), so the
//! tests also cover both ends together. Needs the `client` feature.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dtt_core::auth::{AuthError, BodyHash, SignedRequest, Verifier};
use dtt_core::client::{ApiClient, ClientConfig, ClientError, Confirmation, FilesQuery};
use dtt_core::encoding::{b64u, random_id, sha256, unb64u};
use dtt_core::events::{
    self, CursorStep, Event, EventKind, EventStream, MessageType, RecordingSection, ResumeCursor,
    Status,
};
use dtt_core::incident::DeviceKey;
use dtt_core::media::Camera;
use dtt_core::pairing::{
    Bundle, ConfirmOutcome, PairingError, PairingMethod, PairingServer, WindowState,
};
use dtt_core::pairing_qr::PairingQr;
use dtt_core::time::{format_rfc3339, unix_now};
use serde_json::{Value, json};

const CAMERA_ID: &str = "93a075e27a7b7052";

enum Outgoing {
    Frame(String),
    Close(u16),
}

struct Cam {
    verifier: Verifier<HashMap<String, [u8; 32]>>,
    pairing: PairingServer,
    events: EventStream,
    status: Status,
    device: DeviceKey,
    clock_skew_s: i64,
    media: Vec<u8>,
    still_frame: u32,
    log: Vec<(String, u16)>,
    ws: Option<Sender<Outgoing>>,
    /// The installed voice pack: (id, language, label, clips).
    voice: Option<(String, String, String, usize)>,
    /// The speed-camera list: (version, size of the gzipped document).
    speedcams: Option<(String, usize)>,
    /// Answer `PUT /speedcams` with `{"ok": true}` instead of the `GET` document.
    speedcams_ok_reply: bool,
    /// The speed-camera voice pack: (SHA-256 hex, size).
    speedcams_voice: Option<(String, usize)>,
    /// The update package received so far: (size, bytes).
    update: Option<(u64, Vec<u8>)>,
    /// Answer this many update chunks with 409 `busy` (`usize::MAX`: always).
    update_busy: usize,
    /// When the camera stops being busy, it cuts the package back to this length.
    update_cut: Option<usize>,
}

impl Cam {
    fn now(&self) -> i64 {
        unix_now() + self.clock_skew_s
    }

    fn push_state(&mut self, s: &Status) {
        let f = self.events.push_state(&format_rfc3339(self.now()), s);
        self.send(Outgoing::Frame(f));
    }

    fn push_event(&mut self, e: &Event) {
        let f = self.events.push_event(&format_rfc3339(self.now()), e);
        self.send(Outgoing::Frame(f));
    }

    fn send(&mut self, o: Outgoing) {
        if let Some(tx) = &self.ws
            && tx.send(o).is_err()
        {
            self.ws = None;
        }
    }
}

type Shared = Arc<Mutex<Cam>>;

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    head: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn json_reply(status: u16, v: Value) -> Reply {
    Reply {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: v.to_string().into_bytes(),
    }
}

fn error(status: u16, code: &str) -> Reply {
    json_reply(status, json!({"error": {"code": code, "message": code}}))
}

/// Reads a request; the body stays unread (and empty) when `refuse` says so.
fn read_request(
    stream: &mut TcpStream,
    refuse: impl FnOnce(&Request) -> bool,
) -> io::Result<Option<Request>> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            return Ok(None);
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next().unwrap_or_default().to_owned();
    let target = first.next().unwrap_or_default().to_owned();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (target, String::new()),
    };
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let mut req = Request {
        method,
        path,
        query,
        headers,
        body: Vec::new(),
        head,
    };
    let len: usize = req
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if refuse(&req) {
        return Ok(Some(req));
    }
    if req.header("Expect") == Some("100-continue") {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    req.body = vec![0; len];
    stream.read_exact(&mut req.body)?;
    Ok(Some(req))
}

/// The camera is busy and `req` is an update chunk: camweb answers it 409 without reading its
/// body and closes the connection.
fn refused_as_busy(cam: &Shared, req: &Request) -> bool {
    let mut c = cam.lock().unwrap();
    if c.update_busy == 0 || req.method != "PUT" || !req.path.starts_with("/api/v1/update/package/")
    {
        return false;
    }
    c.update_busy -= 1;
    if c.update_busy == 0
        && let Some(n) = c.update_cut.take()
        && let Some((_, got)) = &mut c.update
    {
        got.truncate(n);
    }
    true
}

fn write_reply(stream: &mut TcpStream, cam: &Shared, r: Reply) -> io::Result<()> {
    let (time, epoch) = {
        let c = cam.lock().unwrap();
        (c.now(), c.verifier.epoch().to_owned())
    };
    let mut out = format!(
        "HTTP/1.1 {} X\r\nContent-Length: {}\r\n",
        r.status,
        r.body.len()
    );
    out.push_str(&format!(
        "Dtt-Time: {time}\r\nDtt-Epoch: {epoch}\r\nCache-Control: no-store\r\n"
    ));
    for (k, v) in &r.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    let head = out.len();
    out.extend_from_slice(&r.body);
    // A link that stops: nothing, or that much of the body, and then silence until the client
    // closes the connection.
    if let Some((_, n)) = r.headers.iter().find(|(k, _)| k == "X-Stall") {
        let sent = n.parse::<usize>().map_or(0, |n| head + n);
        stream.write_all(&out[..sent])?;
        let _ = stream.read(&mut [0u8; 1]);
        return Ok(());
    }
    stream.write_all(&out)?;
    stream.flush()
}

/// Verifies a signed request against the camera's verifier.
fn verify(cam: &mut Cam, req: &Request) -> Result<String, AuthError> {
    let now = cam.now();
    let r = SignedRequest {
        method: &req.method,
        raw_path: &req.path,
        raw_query: &req.query,
        body: BodyHash::Known(sha256(&req.body)),
    };
    cam.verifier
        .verify(&r, |n| req.header(n), now, Instant::now())
        .map(|v| v.key_id)
}

fn auth_error(e: AuthError) -> Reply {
    error(e.http_status(), e.code())
}

fn pairing_error(e: PairingError) -> Reply {
    error(e.http_status(), e.code())
}

fn bundle(cam: &Cam) -> Bundle {
    Bundle {
        v: 1,
        kid: String::new(),
        camera_id: CAMERA_ID.into(),
        camera_name: "DTT-A800S-3F9A".into(),
        ssid: "DTT-A800S-3F9A".into(),
        passphrase: "k7m2p-xq4rt-9hnwe-c3vja".into(),
        security: "wpa2-psk".into(),
        bssid: "02:3c:7a:91:3f:9a".into(),
        address: "192.168.1.1".into(),
        port: 8080,
        device_key: b64u(&cam.device.public_key()),
        device_key_id: cam.device.key_id(),
    }
}

fn route(cam: &Shared, req: &Request) -> Reply {
    let mut c = cam.lock().unwrap();
    if !matches!(req.method.as_str(), "GET" | "HEAD") && req.header("X-Camweb") != Some("1") {
        return error(403, "csrf_header_missing");
    }
    let mono = Instant::now();
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/hello") => {
            let pairing = match c.pairing.state(mono) {
                WindowState::Open {
                    code_expires_in_s,
                    attempts_left,
                    ..
                } => json!({"state": "open", "code_expires_in_s": code_expires_in_s,
                            "attempts_left": attempts_left}),
                _ => json!({"state": "closed"}),
            };
            let epoch = c.verifier.epoch().to_owned();
            return json_reply(
                200,
                json!({"api": 1, "api_revision": "1.0", "product": "dtt-os-a800s",
                       "model": "A800S", "camera_id": CAMERA_ID, "ssid": "DTT-A800S-3F9A",
                       "epoch": epoch, "time": format_rfc3339(c.now()), "time_valid": false,
                       "paired": false, "pairing": pairing, "web_login": {"state": "closed"},
                       "features": ["events", "still", "files", "settings", "time"],
                       "future_field": {"ignored": true}}),
            );
        }
        ("POST", "/api/v1/pair/start") => {
            let msg_b = unb64u(body["msg_b"].as_str().unwrap_or_default()).unwrap_or_default();
            let keys = c.verifier.keys().len();
            let Some(method) = PairingMethod::parse(body["method"].as_str()) else {
                return error(400, "bad_request");
            };
            return match c.pairing.start(
                mono,
                method,
                body["client_name"].as_str().unwrap_or_default(),
                body["client_kind"].as_str().unwrap_or_default(),
                &msg_b,
                keys,
            ) {
                Ok(r) => json_reply(
                    200,
                    json!({"session": b64u(&r.session), "msg_a": b64u(&r.msg_a),
                           "expires_in_s": r.expires_in_s}),
                ),
                Err(e) => pairing_error(e),
            };
        }
        ("POST", "/api/v1/pair/finish") => {
            let sid = unb64u(body["session"].as_str().unwrap_or_default()).unwrap_or_default();
            let confirm = unb64u(body["confirm"].as_str().unwrap_or_default()).unwrap_or_default();
            let b = bundle(&c);
            let taken: Vec<String> = c.verifier.keys().keys().cloned().collect();
            return match c
                .pairing
                .finish(mono, &sid, &confirm, b, |k| taken.iter().any(|t| t == k))
            {
                Ok(f) => json_reply(200, json!({"kid": f.kid, "sealed": b64u(&f.sealed)})),
                Err(e) => pairing_error(e),
            };
        }
        ("POST", "/api/v1/pair/confirm") => {
            let kid = req.header("Dtt-Key-Id").unwrap_or_default().to_owned();
            let Some(key) = c.pairing.pending_key(mono, &kid) else {
                return auth_error(AuthError::UnknownKey);
            };
            c.verifier.keys_mut().insert(kid.clone(), *key);
            if let Err(e) = verify(&mut c, req) {
                c.verifier.keys_mut().remove(&kid);
                return auth_error(e);
            }
            return match c.pairing.confirm(mono, &kid) {
                Ok(ConfirmOutcome::Pending { expires_in_s }) => json_reply(
                    202,
                    json!({"state": "pending", "expires_in_s": expires_in_s}),
                ),
                Ok(_) => json_reply(200, json!({"ok": true, "state": "approved"})),
                Err(e) => {
                    c.verifier.keys_mut().remove(&kid);
                    pairing_error(e)
                }
            };
        }
        _ => {}
    }

    // Everything else is signed.
    if c.pairing.is_open(mono) {
        return error(503, "pairing_mode");
    }
    if let Err(e) = verify(&mut c, req) {
        return auth_error(e);
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/v1/status") => json_reply(200, serde_json::to_value(&c.status).unwrap()),
        ("GET", "/api/v1/still/front") => {
            let size = if req.query == "size=large" {
                "large"
            } else {
                "small"
            };
            let etag = format!("\"{}-{size}\"", c.still_frame);
            if req.header("If-None-Match") == Some(etag.as_str()) {
                return Reply {
                    status: 304,
                    headers: vec![("ETag".into(), etag)],
                    body: Vec::new(),
                };
            }
            Reply {
                status: 200,
                headers: vec![
                    ("Content-Type".into(), "image/jpeg".into()),
                    ("ETag".into(), etag),
                    ("Dtt-Captured-At".into(), format_rfc3339(c.now())),
                    ("Dtt-Refresh-S".into(), "9".into()),
                ],
                body: vec![0xff, 0xd8, 0xff, 0xe0, 1, 2, 3, 0xff, 0xd9],
            }
        }
        ("GET", "/api/v1/files") => {
            // The client sends the canonical, sorted query.
            assert_eq!(
                req.query,
                "camera=all&category=Event&cursor=a%2Bb%20c&limit=2"
            );
            json_reply(
                200,
                json!({"items": [{
                    "id": "Event/EV20261217-101642-000201", "category": "Event", "type": "EV",
                    "local_time": "2026-12-17T10:16:42", "index": 201, "duration_s": 60.0,
                    "protected": true, "reason": "gsensor", "hashed": true, "extra": 1,
                    "files": [{"camera": "front", "name": "EV20261217-101642-000201F.mp4",
                               "path": "Event/Front/EV20261217-101642-000201F.mp4",
                               "size_bytes": 187654321, "kind": "video", "growing": false,
                               "thumb": true}]}],
                       "next_cursor": null}),
            )
        }
        ("GET", "/api/v1/media/Event/Front/EV20261217-101642-000201F.mp4") => {
            let total = c.media.len() as u64;
            let etag = format!("\"{total}-1\"");
            let range = req.header("Range").and_then(|r| r.strip_prefix("bytes="));
            let if_range_ok = req.header("If-Range").is_none_or(|t| t == etag);
            match range {
                Some(r) if if_range_ok => {
                    let (a, b) = r.split_once('-').unwrap();
                    let a: u64 = a.parse().unwrap();
                    let b: u64 = if b.is_empty() {
                        total - 1
                    } else {
                        b.parse().unwrap()
                    };
                    if a >= total {
                        return Reply {
                            status: 416,
                            headers: vec![("Content-Range".into(), format!("bytes */{total}"))],
                            body: Vec::new(),
                        };
                    }
                    let b = b.min(total - 1);
                    Reply {
                        status: 206,
                        headers: vec![
                            ("Content-Range".into(), format!("bytes {a}-{b}/{total}")),
                            ("ETag".into(), etag),
                        ],
                        body: c.media[a as usize..=b as usize].to_vec(),
                    }
                }
                _ => Reply {
                    status: 200,
                    headers: vec![("ETag".into(), etag)],
                    body: c.media.clone(),
                },
            }
        }
        ("GET", "/api/v1/media/Event/Front/STALLS") => Reply {
            status: 206,
            headers: vec![
                ("Content-Range".into(), "bytes 100-299/300".into()),
                ("ETag".into(), "\"300-1\"".into()),
                ("X-Stall".into(), "10".into()),
            ],
            body: vec![7; 200],
        },
        ("GET", "/api/v1/media/Event/Front/SILENT") => Reply {
            status: 206,
            headers: vec![("X-Stall".into(), "nothing".into())],
            body: Vec::new(),
        },
        ("GET", "/api/v1/index/Event/Front/EV20261217-101642-000201F.mp4") => json_reply(
            200,
            json!({"size": 300, "etag": null, "init_size": 40, "track_id": 1, "timescale": 90000,
                   "later": true, "fragments": [[40, 100, 0, 45000, 0], [140, 160, 45000, 45000, null]]}),
        ),
        ("GET", "/api/v1/index/Event/Front/EV20261217-101642-000202F.mp4") => {
            error(422, "not_fragmented")
        }
        ("POST", "/api/v1/moments") => {
            assert_eq!(body, json!({"pre_s": 30, "post_s": 20}));
            json_reply(202, json!({"moment_id": 7, "clip_ids_pending": true}))
        }
        ("GET", "/api/v1/settings") => json_reply(
            200,
            json!({"schema": [{"id": "VideoRes", "type": "enum", "apply": "live"}],
                   "values": {"VideoRes": "3840x2160P30"}}),
        ),
        ("PATCH", "/api/v1/settings") => {
            let applied: serde_json::Map<String, Value> = body["values"]
                .as_object()
                .unwrap()
                .keys()
                .map(|k| (k.clone(), json!("restart")))
                .collect();
            json_reply(200, json!({"applied": applied}))
        }
        ("GET" | "PUT" | "DELETE", "/api/v1/voice" | "/api/v1/voice/pack") => {
            if req.method == "PUT" {
                assert_eq!(req.header("Content-Type"), Some("application/octet-stream"));
                match dtt_core::voicepack::parse(&req.body) {
                    Ok(p) => {
                        c.voice = Some((
                            p.id,
                            p.header.language,
                            p.header.label,
                            p.header.clips.len(),
                        ))
                    }
                    Err(e) => {
                        return json_reply(
                            400,
                            json!({"error": {"code": "bad_voice_pack",
                                             "message": format!("voice pack refused: {}", e.reason()),
                                             "details": {"reason": e.reason()}}}),
                        );
                    }
                }
            } else if req.method == "DELETE" {
                c.voice = None;
            }
            let builtin = json!({"id": null, "language": "en", "label": "English"});
            let active = match &c.voice {
                Some((id, lang, label, clips)) => json!({"id": id, "language": lang,
                    "label": label, "source": "test", "builtin": false, "clips": clips}),
                None => json!({"id": null, "language": "en", "label": "English",
                               "source": null, "builtin": true, "clips": 0}),
            };
            json_reply(
                200,
                json!({"active": active, "builtin": builtin,
                       "required": dtt_core::voicepack::REQUIRED_CLIPS,
                       "max_bytes": dtt_core::voicepack::MAX_PACK_BYTES, "later": 1}),
            )
        }
        ("GET" | "PUT", "/api/v1/speedcams/voice") => {
            if req.method == "PUT" {
                assert_eq!(req.header("Content-Type"), Some("application/octet-stream"));
                if !req.body.starts_with(b"DTTVOX01") {
                    return json_reply(
                        400,
                        json!({"error": {"code": "bad_voice_pack", "message": "not a pack",
                                         "details": {"reason": "not a DTTVOX01 pack"}}}),
                    );
                }
                c.speedcams_voice = Some((hex(&sha256(&req.body)), req.body.len()));
            }
            let active = c.speedcams_voice.as_ref().map(|(id, _)| {
                json!({"id": id, "language": "en", "label": "English", "clips": 12, "later": 1})
            });
            json_reply(
                200,
                json!({"active": active, "required": ["speedcam_ahead"], "max_bytes": 1572864}),
            )
        }
        ("GET" | "PUT", "/api/v1/speedcams") => {
            if req.method == "PUT" {
                assert_eq!(req.header("Content-Type"), Some("application/gzip"));
                assert!(req.body.starts_with(&[0x1f, 0x8b]));
                let version = format!("2026-12-15-{}", &hex(&sha256(&req.body))[..12]);
                c.speedcams = Some((version, req.body.len()));
                if c.speedcams_ok_reply {
                    return json_reply(200, json!({"ok": true}));
                }
            }
            match &c.speedcams {
                Some((version, size)) => json_reply(
                    200,
                    json!({"version": version, "count": size, "fetched_at": "2026-12-20T08:00:00Z",
                           "sources": [{"name": "netbus.in OpenStreetMap layer", "licence": "ODbL 1.0",
                                        "attribution": "© OpenStreetMap contributors via Geofabrik",
                                        "updated": "2026-12-15", "later": 1}],
                           "later": true}),
                ),
                None => error(404, "not_found"),
            }
        }
        ("GET", p) if p.starts_with("/api/v1/update/package/") => match &c.update {
            Some((size, got)) => json_reply(
                200,
                json!({"received_bytes": got.len(), "size_bytes": size}),
            ),
            None => error(404, "not_found"),
        },
        ("PUT", p) if p.starts_with("/api/v1/update/package/") => {
            let q: HashMap<&str, u64> = req
                .query
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k, v.parse().unwrap()))
                .collect();
            if q["offset"] == 0 {
                c.update = Some((q["size"], Vec::new()));
            }
            let Some((_, got)) = &mut c.update else {
                return error(409, "upload_offset_mismatch");
            };
            if q["offset"] != got.len() as u64 {
                return error(409, "upload_offset_mismatch");
            }
            got.extend_from_slice(&req.body);
            json_reply(200, json!({"received_bytes": got.len()}))
        }
        ("PUT", "/api/v1/time") => {
            // Setting the time steps the clock and rotates the epoch (§10.3).
            c.clock_skew_s = 0;
            let epoch = random_id();
            c.verifier.set_epoch(epoch.clone());
            json_reply(
                200,
                json!({"time": format_rfc3339(c.now()), "epoch": epoch}),
            )
        }
        _ => error(404, "not_found"),
    }
}

/// Stream that replays the already-read request head before reading the socket.
struct Replay {
    head: io::Cursor<Vec<u8>>,
    inner: TcpStream,
}

impl Read for Replay {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.head.position() as usize) < self.head.get_ref().len() {
            return self.head.read(buf);
        }
        self.inner.read(buf)
    }
}

impl Write for Replay {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn serve_events(cam: Shared, stream: TcpStream, req: Request) {
    use tungstenite::handshake::server::{ErrorResponse, Request as WsReq, Response as WsResp};
    let (tx, rx): (Sender<Outgoing>, Receiver<Outgoing>) = mpsc::channel();
    let cam2 = cam.clone();
    let callback = |r: &WsReq, mut resp: WsResp| -> Result<WsResp, ErrorResponse> {
        let mut c = cam2.lock().unwrap();
        let hdr = |n: &str| r.headers().get(n).and_then(|v| v.to_str().ok());
        let (time, epoch) = (c.now().to_string(), c.verifier.epoch().to_owned());
        let parts = Request {
            method: "GET".into(),
            path: r.uri().path().to_owned(),
            query: r.uri().query().unwrap_or_default().to_owned(),
            headers: r
                .headers()
                .iter()
                .map(|(k, v)| {
                    (
                        k.as_str().to_owned(),
                        v.to_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect(),
            body: Vec::new(),
            head: Vec::new(),
        };
        if let Err(e) = verify(&mut c, &parts) {
            let mut err = ErrorResponse::new(Some(
                json!({"error": {"code": e.code(), "message": "auth"}}).to_string(),
            ));
            *err.status_mut() = tungstenite::http::StatusCode::from_u16(e.http_status()).unwrap();
            err.headers_mut().insert("Dtt-Time", time.parse().unwrap());
            err.headers_mut()
                .insert("Dtt-Epoch", epoch.parse().unwrap());
            return Err(err);
        }
        assert_eq!(hdr("Sec-WebSocket-Protocol"), Some(events::SUBPROTOCOL));
        resp.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            events::SUBPROTOCOL.parse().unwrap(),
        );
        resp.headers_mut().insert("Dtt-Time", time.parse().unwrap());
        resp.headers_mut()
            .insert("Dtt-Epoch", epoch.parse().unwrap());
        Ok(resp)
    };
    let replay = Replay {
        head: io::Cursor::new(req.head),
        inner: stream,
    };
    let Ok(mut ws) = tungstenite::accept_hdr(replay, callback) else {
        return;
    };
    let first = {
        let mut c = cam.lock().unwrap();
        c.ws = Some(tx);
        let resume = events::parse_resume_query(&req.query);
        let time = format_rfc3339(c.now());
        let full = c.status.clone();
        c.events.connect(
            resume.as_ref().map(|(s, n)| (s.as_str(), *n)),
            &time,
            || full,
        )
    };
    for f in first {
        if ws.send(tungstenite::Message::text(f)).is_err() {
            return;
        }
    }
    loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Outgoing::Frame(f)) => {
                if ws.send(tungstenite::Message::text(f)).is_err() {
                    return;
                }
            }
            Ok(Outgoing::Close(code)) => {
                let frame = tungstenite::protocol::CloseFrame {
                    code: code.into(),
                    reason: "replaced".into(),
                };
                let _ = ws.close(Some(frame));
                let _ = ws.flush();
                // Drain until the client answers the close.
                while ws.read().is_ok() {}
                return;
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn serve_conn(cam: Shared, mut stream: TcpStream) {
    loop {
        let mut busy = false;
        let read = read_request(&mut stream, |r| {
            busy = refused_as_busy(&cam, r);
            busy
        });
        let Ok(Some(req)) = read else { return };
        if busy {
            let _ = write_reply(&mut stream, &cam, error(409, "busy"));
            return;
        }
        if req.path == "/api/v1/events" {
            serve_events(cam, stream, req);
            return;
        }
        let reply = route(&cam, &req);
        cam.lock()
            .unwrap()
            .log
            .push((format!("{} {}", req.method, req.path), reply.status));
        if write_reply(&mut stream, &cam, reply).is_err() {
            return;
        }
    }
}

fn start_camera() -> (Shared, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let status = Status {
        recording: Some(RecordingSection {
            state: Some("recording".into()),
            ..RecordingSection::default()
        }),
        ..Status::default()
    };
    let cam = Arc::new(Mutex::new(Cam {
        verifier: Verifier::new(HashMap::new(), random_id()),
        pairing: PairingServer::new(CAMERA_ID),
        events: EventStream::new(),
        status,
        device: DeviceKey::generate(),
        clock_skew_s: -50_000,
        media: (0..300_000u32).map(|i| (i % 251) as u8).collect(),
        still_frame: 1,
        log: Vec::new(),
        ws: None,
        voice: None,
        speedcams: None,
        speedcams_ok_reply: false,
        speedcams_voice: None,
        update: None,
        update_busy: 0,
        update_cut: None,
    }));
    let c = cam.clone();
    thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let c = c.clone();
            thread::spawn(move || serve_conn(c, s));
        }
    });
    (cam, addr)
}

fn client_for(addr: SocketAddr) -> ApiClient {
    ApiClient::new(ClientConfig {
        host: addr.ip().to_string(),
        port: addr.port(),
        connect_timeout: Duration::from_secs(2),
        io_timeout: Duration::from_secs(5),
        ..ClientConfig::default()
    })
    .unwrap()
}

/// Opens the window and pairs a client the way the app does.
fn paired_client(cam: &Shared, addr: SocketAddr) -> ApiClient {
    let code = cam.lock().unwrap().pairing.open_window(Instant::now());
    let client = client_for(addr);
    let hello = client.hello().unwrap();
    assert_eq!(hello.camera_id, CAMERA_ID);
    assert_eq!(hello.pairing.as_ref().unwrap().state, "open");
    let result = client.pair(&code, "Pixel 9 Pro", "phone").unwrap();
    assert!(result.bundle.bssid_matches("02:3C:7A:91:3F:9A"));
    assert_eq!(result.device_key, cam.lock().unwrap().device.public_key());
    // Until the camera's button is pressed, confirm answers pending and the key is not used.
    assert!(matches!(
        client.confirm_pairing(&result).unwrap(),
        Confirmation::Pending {
            expires_in_s: Some(_)
        }
    ));
    assert_eq!(client.key_id(), None);
    assert!(cam.lock().unwrap().pairing.approve(Instant::now()));
    assert_eq!(
        client.confirm_pairing(&result).unwrap(),
        Confirmation::Approved
    );
    assert_eq!(client.key_id().as_deref(), Some(result.kid.as_str()));
    // The camera closes the window 3 s after confirm; tests skip the wait.
    cam.lock().unwrap().pairing.close_window();
    client
}

#[test]
fn pair_then_use_every_endpoint() {
    let (cam, addr) = start_camera();
    let client = paired_client(&cam, addr);
    // Camera clock is 50 000 s behind; the client follows it.
    let (_, offset) = client.camera_clock();
    assert!((offset.unwrap() + 50_000).abs() <= 2, "{offset:?}");

    let st = client.status().unwrap();
    assert_eq!(st.recording.unwrap().state.as_deref(), Some("recording"));

    let still = client.still(Camera::Front, false, None).unwrap().unwrap();
    assert_eq!(&still.jpeg[..2], &[0xff, 0xd8]);
    assert_eq!(still.refresh_s, 5, "clamped to the 2-5 s rule");
    assert!(still.captured_at.is_some());
    let etag = still.etag.unwrap();
    assert_eq!(
        client.still(Camera::Front, false, Some(&etag)).unwrap(),
        None
    );

    let page = client
        .files(&FilesQuery {
            category: Some("Event".into()),
            camera: Some("all".into()),
            limit: Some(2),
            cursor: Some("a+b c".into()),
        })
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].type_code, "EV");
    assert_eq!(page.items[0].files[0].size_bytes, 187_654_321);
    assert_eq!(page.next_cursor, None);

    let path = "Event/Front/EV20261217-101642-000201F.mp4";
    let media = cam.lock().unwrap().media.clone();
    let mut whole = Vec::new();
    let info = client.download(path, None, None, &mut whole).unwrap();
    assert_eq!(
        (info.status, info.start, info.total_size),
        (200, 0, Some(300_000))
    );
    assert_eq!(whole, media);
    let etag = info.etag.unwrap();
    // Resume from byte 123 456 with If-Range.
    let mut tail = Vec::new();
    let info = client
        .download(path, Some((123_456, None)), Some(&etag), &mut tail)
        .unwrap();
    assert_eq!(
        (info.status, info.start, info.total_size),
        (206, 123_456, Some(300_000))
    );
    assert_eq!(tail, &media[123_456..]);
    // A changed file: If-Range no longer matches, the whole file comes back.
    let mut again = Vec::new();
    let info = client
        .download(path, Some((10, Some(19))), Some("\"other\""), &mut again)
        .unwrap();
    assert_eq!((info.status, again.len()), (200, 300_000));
    let err = client
        .download(path, Some((999_999, None)), None, &mut Vec::new())
        .unwrap_err();
    assert_eq!(err.api_code(), Some("range_not_satisfiable"));
    let err = client.download("Event/Front/missing.mp4", None, None, &mut Vec::new());
    assert_eq!(err.unwrap_err().api_code(), Some("not_found"));

    let m = client.mark(None, Some(30), Some(20)).unwrap();
    assert_eq!((m.moment_id, m.clip_ids_pending), (7, true));

    let s = client.settings().unwrap();
    assert_eq!(s.values["VideoRes"], "3840x2160P30");
    let mut values = serde_json::Map::new();
    values.insert("VideoRes".into(), json!("1920x1080P30"));
    let applied = client.patch_settings(&values).unwrap();
    assert_eq!(applied["VideoRes"], "restart");

    // Setting the time steps the camera clock and rotates the epoch; later calls follow.
    let old_epoch = client.camera_clock().0.unwrap();
    let t = client
        .set_time(&format_rfc3339(unix_now()), 3600, "phone")
        .unwrap();
    assert_ne!(t.epoch, old_epoch);
    assert_eq!(client.camera_clock().0.unwrap(), t.epoch);
    assert!(client.camera_clock().1.unwrap().abs() <= 2);
    client.status().unwrap();

    // No request was refused for CSRF, and only the expected statuses occurred.
    let log = cam.lock().unwrap().log.clone();
    assert!(log.iter().all(|(_, s)| *s != 403), "{log:?}");
}

#[test]
fn retry_once_on_stale_epoch_and_clock_skew() {
    let (cam, addr) = start_camera();
    let client = paired_client(&cam, addr);
    client.status().unwrap();
    let count = |cam: &Shared| {
        cam.lock()
            .unwrap()
            .log
            .iter()
            .filter(|(r, _)| r == "GET /api/v1/status")
            .map(|(_, s)| *s)
            .collect::<Vec<_>>()
    };
    // The camera rebooted (new epoch) without the client noticing.
    cam.lock().unwrap().verifier.set_epoch(random_id());
    client.status().unwrap();
    assert_eq!(count(&cam), vec![200, 401, 200]);
    // The camera clock jumped by an hour (same epoch here, to isolate the skew rule).
    cam.lock().unwrap().clock_skew_s += 3600;
    client.status().unwrap();
    assert_eq!(count(&cam), vec![200, 401, 200, 401, 200]);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn speedcams_status_and_put() {
    use dtt_core::client::SPEEDCAMS_MAX_BYTES;
    let (cam, addr) = start_camera();
    let client = paired_client(&cam, addr);
    // No list yet: 404 is "none", not an error.
    assert_eq!(client.speedcams_status().unwrap(), None);

    let doc = [&[0x1f, 0x8b, 0x08, 0x00][..], b"not really deflate"].concat();
    let put = client.speedcams_put(&doc).unwrap();
    let expected = format!("2026-12-15-{}", &hex(&sha256(&doc))[..12]);
    assert_eq!(put.version, expected);
    assert_eq!(put.count, doc.len() as u64);
    assert_eq!(put.fetched_at.as_deref(), Some("2026-12-20T08:00:00Z"));
    assert_eq!(put.sources[0].licence, "ODbL 1.0");
    assert_eq!(client.speedcams_status().unwrap(), Some(put.clone()));

    // A camera answering {"ok": true}: the client reads the list back.
    cam.lock().unwrap().speedcams_ok_reply = true;
    let doc2 = [&doc[..], b"2"].concat();
    let put2 = client.speedcams_put(&doc2).unwrap();
    assert_ne!(put2.version, put.version);
    assert_eq!(put2.count, doc2.len() as u64);

    // Refused before sending: not gzipped, or too large.
    let sent = cam.lock().unwrap().log.len();
    assert!(matches!(
        client.speedcams_put(b"{\"format\":\"dtt-speedcams\"}"),
        Err(ClientError::InvalidInput(_))
    ));
    let mut big = vec![0u8; SPEEDCAMS_MAX_BYTES + 1];
    big[0] = 0x1f;
    big[1] = 0x8b;
    assert!(matches!(
        client.speedcams_put(&big),
        Err(ClientError::InvalidInput(_))
    ));
    assert_eq!(cam.lock().unwrap().log.len(), sent);

    // The alert voice: none, then the pack's SHA-256 as its id.
    let v = client.speedcams_voice_status().unwrap();
    assert_eq!(v.active, None);
    assert_eq!(v.max_bytes, 1572864);
    let pack = b"DTTVOX01 placeholder".to_vec();
    let w = client.speedcams_voice_install(&pack).unwrap();
    assert_eq!(
        w.active.as_ref().map(|a| a.id.clone()),
        Some(hex(&sha256(&pack)))
    );
    assert_eq!(client.speedcams_voice_status().unwrap(), w);
    match client.speedcams_voice_install(b"junk").unwrap_err() {
        ClientError::Api { status, code, .. } => {
            assert_eq!((status, code.as_str()), (400, "bad_voice_pack"))
        }
        e => panic!("{e:?}"),
    }
}

#[test]
fn update_upload_waits_for_a_busy_camera() {
    use dtt_core::client::UPDATE_CHUNK_BYTES;
    let (cam, addr) = start_camera();
    let client = paired_client(&cam, addr);
    let file = std::env::temp_dir().join(format!("dtt-core-busy-{}.pkg", std::process::id()));
    let package: Vec<u8> = (0..UPDATE_CHUNK_BYTES + 1_000)
        .map(|i| (i % 253) as u8)
        .collect();
    std::fs::write(&file, &package).unwrap();

    // The phone comes back while the camera still waits for the chunk the lost link cut off:
    // busy once, then the camera drops that chunk and holds 100 bytes less.
    {
        let mut c = cam.lock().unwrap();
        c.update = Some((package.len() as u64, package[..600].to_vec()));
        c.update_busy = 1;
        c.update_cut = Some(500);
    }
    let mut seen = Vec::new();
    let done = client
        .upload_update_file(&file, &mut |p| {
            seen.push(p.bytes_done);
            true
        })
        .unwrap();
    assert!(!done.cancelled);
    assert_eq!(done.received_bytes, package.len() as u64);
    assert_eq!(cam.lock().unwrap().update.as_ref().unwrap().1, package);
    assert_eq!(seen[..2], [600, 500], "asked again where the camera is now");

    // Still busy after the wait: the camera's code. Stopping while it waits works too.
    {
        let mut c = cam.lock().unwrap();
        c.update = None;
        c.update_busy = usize::MAX;
    }
    let err = client
        .upload_update_file_within(&file, Duration::from_millis(50), &mut |_| true)
        .unwrap_err();
    assert_eq!(err.api_code(), Some("busy"));
    let mut calls = 0;
    let stopped = client
        .upload_update_file(&file, &mut |_| {
            calls += 1;
            calls < 2
        })
        .unwrap();
    assert!(stopped.cancelled);
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn errors_are_reported() {
    let (cam, addr) = start_camera();
    let client = client_for(addr);
    assert!(matches!(client.status(), Err(ClientError::NotPaired)));
    // Signed calls with an unknown key.
    client.set_credentials("0123456789abcdef", [1; 32]);
    let err = client.status().unwrap_err();
    assert_eq!(err.api_code(), Some("unknown_key"));
    // A wrong code: the camera refuses the confirmation and shows a new code.
    let code = cam.lock().unwrap().pairing.open_window(Instant::now());
    let wrong = format!("{}{}", (code.as_bytes()[0] - b'0' + 1) % 10, &code[1..]);
    let err = client.pair(&wrong, "Phone", "phone").unwrap_err();
    assert_eq!(err.api_code(), Some("bad_signature"));
    // During the window everything else answers pairing_mode.
    let err = client.status().unwrap_err();
    assert_eq!(err.api_code(), Some("pairing_mode"));
    // Bad client input never reaches the network.
    assert!(matches!(
        client.pair("12ab56", "Phone", "phone"),
        Err(ClientError::Pairing(PairingError::BadRequest(_)))
    ));
    // Nothing listening.
    let dead = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert!(matches!(
        client_for(dead).hello(),
        Err(ClientError::Transport(_))
    ));
}

#[test]
fn network_handle_rules() {
    // A handle needs an IP literal (no DNS on the default network).
    let cfg = ClientConfig {
        host: "dashcam.local".into(),
        network_handle: Some(42),
        ..ClientConfig::default()
    };
    assert!(matches!(
        ApiClient::new(cfg),
        Err(ClientError::InvalidInput(_))
    ));
    // Off Android, a handle is refused when connecting rather than silently ignored.
    let (_cam, addr) = start_camera();
    let client = ApiClient::new(ClientConfig {
        host: addr.ip().to_string(),
        port: addr.port(),
        network_handle: Some(42),
        ..ClientConfig::default()
    })
    .unwrap();
    let err = client.hello().unwrap_err();
    assert!(
        cfg!(target_os = "android") || matches!(err, ClientError::Transport(_)),
        "{err:?}"
    );
}

#[test]
fn events_snapshot_push_close_and_resume() {
    let (cam, addr) = start_camera();
    let client = paired_client(&cam, addr);
    let mut cursor = ResumeCursor::default();

    let mut sock = client.open_events(None).unwrap();
    let m = sock.next_message().unwrap();
    assert_eq!(m.msg_type, MessageType::Snapshot);
    assert_eq!(cursor.on_message(&m), CursorStep::Snapshot { lost: false });
    assert_eq!(
        m.status()
            .unwrap()
            .unwrap()
            .recording
            .unwrap()
            .state
            .as_deref(),
        Some("recording")
    );

    // State and event pushes arrive in order.
    let changed = Status {
        recording: Some(RecordingSection {
            event_active: Some(true),
            ..RecordingSection::default()
        }),
        ..Status::default()
    };
    let gsensor = Event {
        history_id: Some(118),
        kind: EventKind::Gsensor {
            g_peak: 2.7,
            parking: false,
            clip_ids: vec!["Event/EV20261218-100002-000502".into()],
        },
    };
    {
        let mut c = cam.lock().unwrap();
        c.push_state(&changed);
        c.push_event(&gsensor);
    }
    let m1 = sock.next_message().unwrap();
    assert_eq!(cursor.on_message(&m1), CursorStep::Apply);
    assert_eq!(m1.status().unwrap().unwrap(), changed);
    let m2 = sock.next_message().unwrap();
    assert_eq!(cursor.on_message(&m2), CursorStep::Apply);
    assert_eq!(m2.event().unwrap().unwrap(), gsensor);

    // Replaced by another connection: close code 4001.
    cam.lock()
        .unwrap()
        .send(Outgoing::Close(events::close_code::REPLACED));
    match sock.next_message() {
        Err(ClientError::Closed { code, .. }) => assert_eq!(code, 4001),
        other => panic!("{other:?}"),
    }
    // While away, one more event.
    let heat = Event {
        history_id: Some(119),
        kind: EventKind::Heat {
            step: 2,
            previous_step: 1,
            actions: vec!["live_off".into()],
        },
    };
    cam.lock().unwrap().push_event(&heat);

    // Resume: `resumed` + the one missed message.
    let mut sock = client.open_events(Some(&cursor)).unwrap();
    let r = sock.next_message().unwrap();
    assert_eq!(cursor.on_message(&r), CursorStep::Resumed { replay: 1 });
    let m3 = sock.next_message().unwrap();
    assert_eq!(cursor.on_message(&m3), CursorStep::Apply);
    assert_eq!(m3.event().unwrap().unwrap(), heat);
    assert_eq!(cursor.last_seq, Some(3));
    sock.close();

    // A cursor from another stream (camweb restarted): snapshot with lost=true.
    let stale = ResumeCursor {
        stream: Some("0000000000000000".into()),
        last_seq: Some(99),
    };
    let mut sock = client.open_events(Some(&stale)).unwrap();
    let m = sock.next_message().unwrap();
    assert_eq!(m.msg_type, MessageType::Snapshot);
    assert_eq!(m.lost, Some(true));

    // The upgrade also follows the retry-once rule.
    cam.lock().unwrap().verifier.set_epoch(random_id());
    let mut sock = client.open_events(None).unwrap();
    assert_eq!(sock.next_message().unwrap().msg_type, MessageType::Snapshot);
}

/// The Kotlin-facing surface (`dtt_core::ffi`) against the in-test camera.
#[cfg(feature = "uniffi")]
mod ffi {
    use super::*;
    use dtt_core::client::TransferProgress;
    use dtt_core::ffi::{
        ClientConfig as FfiConfig, DttClient, DttError, DttEventSocket, TransferListener,
    };

    fn ffi_client(cam: &Shared, addr: SocketAddr) -> Arc<DttClient> {
        let c = DttClient::new(FfiConfig {
            host: addr.ip().to_string(),
            port: addr.port(),
            network_handle: None,
            connect_timeout_ms: 2000,
            io_timeout_ms: 40_000,
        })
        .unwrap();
        let code = cam.lock().unwrap().pairing.open_window(Instant::now());
        c.pair(code, "Pixel 9 Pro".into(), "phone".into()).unwrap();
        assert!(matches!(
            c.confirm_pairing().unwrap(),
            dtt_core::client::Confirmation::Pending { .. }
        ));
        assert!(cam.lock().unwrap().pairing.approve(Instant::now()));
        assert_eq!(
            c.confirm_pairing().unwrap(),
            dtt_core::client::Confirmation::Approved
        );
        cam.lock().unwrap().pairing.close_window();
        c
    }

    /// Reads on another thread; returns how long `disconnect()` took to end that read.
    fn disconnect_while_reading(sock: Arc<DttEventSocket>) -> (Duration, Result<(), DttError>) {
        let (tx, rx) = mpsc::channel();
        let reader = sock.clone();
        thread::spawn(move || {
            let r = reader.next_message().map(|_| ());
            tx.send((Instant::now(), r)).unwrap();
        });
        // Let the reader block in recv (the camera sends nothing for 15 s).
        thread::sleep(Duration::from_millis(300));
        let t0 = Instant::now();
        sock.disconnect();
        let returned_at = t0.elapsed();
        assert!(returned_at < Duration::from_millis(100), "{returned_at:?}");
        let (at, r) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reader woke");
        (at - t0, r)
    }

    #[test]
    fn disconnect_ends_a_blocked_read_at_once() {
        let (cam, addr) = start_camera();
        let c = ffi_client(&cam, addr);
        let sock = c.open_events(None).unwrap();
        let first = sock.next_message().unwrap();
        assert_eq!(first.msg_type, MessageType::Snapshot);
        let (latency, r) = disconnect_while_reading(sock.clone());
        eprintln!("disconnect latency with a blocked reader: {latency:?}");
        assert!(latency < Duration::from_secs(1), "{latency:?}");
        match r {
            Err(DttError::Closed { code, .. }) => assert_eq!(code, 1000),
            other => panic!("{other:?}"),
        }
        // Later reads fail the same way at once; disconnect again is harmless.
        assert!(matches!(
            sock.next_message(),
            Err(DttError::Closed { code: 1000, .. })
        ));
        sock.disconnect();

        // No reader: a close frame is sent first (the camera sees a normal closure).
        let sock = c.open_events(None).unwrap();
        sock.next_message().unwrap();
        let t0 = Instant::now();
        sock.disconnect();
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert!(matches!(
            sock.next_message(),
            Err(DttError::Closed { code: 1000, .. })
        ));
    }

    struct Recorder {
        calls: Mutex<Vec<TransferProgress>>,
        /// Answer `false` from this call on (0-based).
        stop_at: Option<usize>,
        fail: bool,
    }

    impl TransferListener for Recorder {
        fn on_progress(&self, p: TransferProgress) -> Result<bool, DttError> {
            let mut calls = self.calls.lock().unwrap();
            calls.push(p);
            if self.fail {
                return Err(DttError::InvalidInput {
                    detail: "listener says no".into(),
                });
            }
            Ok(self.stop_at.is_none_or(|n| calls.len() <= n))
        }
    }

    fn recorder(stop_at: Option<usize>, fail: bool) -> Arc<Recorder> {
        Arc::new(Recorder {
            calls: Mutex::new(Vec::new()),
            stop_at,
            fail,
        })
    }

    #[test]
    fn download_progress_cancel_and_resume() {
        let (cam, addr) = start_camera();
        let c = ffi_client(&cam, addr);
        let media = cam.lock().unwrap().media.clone();
        let dir = std::env::temp_dir().join(format!("dtt-core-ffi-{}", random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("clip.mp4").to_string_lossy().into_owned();
        let path = "Event/Front/EV20261217-101642-000201F.mp4".to_owned();

        // Cancelled at the first report: nothing written, but the ETag is known.
        let l = recorder(Some(0), false);
        let out = c
            .download_to_file_with_progress(path.clone(), dest.clone(), false, None, l.clone())
            .unwrap();
        assert!(out.cancelled);
        assert_eq!(out.info.bytes_written, 0);
        let first = l.calls.lock().unwrap()[0].clone();
        assert_eq!(first.bytes_done, 0);
        assert_eq!(first.total_bytes, Some(300_000));
        let etag = first.etag.clone().expect("etag");

        // A partial file (as after a dropped connection), then a resume with If-Range.
        std::fs::write(&dest, &media[..100_000]).unwrap();
        let l = recorder(None, false);
        let out = c
            .download_to_file_with_progress(
                path.clone(),
                dest.clone(),
                true,
                Some(etag.clone()),
                l.clone(),
            )
            .unwrap();
        assert!(!out.cancelled);
        assert_eq!(
            (out.info.status, out.info.start, out.info.bytes_written),
            (206, 100_000, 200_000)
        );
        assert_eq!(std::fs::read(&dest).unwrap(), media);
        let calls = l.calls.lock().unwrap().clone();
        assert!(calls.len() >= 2, "{calls:?}");
        assert_eq!(calls[0].bytes_done, 100_000, "starts at what was held");
        assert_eq!(calls.last().unwrap().bytes_done, 300_000);
        assert!(calls.windows(2).all(|w| w[0].bytes_done <= w[1].bytes_done));

        // A listener error stops the transfer and is rethrown.
        let l = recorder(None, true);
        let e = c
            .download_to_file_with_progress(path.clone(), dest.clone(), false, None, l)
            .unwrap_err();
        assert!(matches!(e, DttError::InvalidInput { .. }), "{e:?}");

        // The plain call still works (whole file, no resume).
        let info = c.download_to_file(path, dest.clone(), false, None).unwrap();
        assert_eq!((info.status, info.bytes_written), (200, 300_000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_part_and_the_index_of_a_clip() {
        let (cam, addr) = start_camera();
        let c = ffi_client(&cam, addr);
        let media = cam.lock().unwrap().media.clone();
        let dir = std::env::temp_dir().join(format!("dtt-core-part-{}", random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("clip.mp4").to_string_lossy().into_owned();
        let path = "Event/Front/EV20261217-101642-000201F.mp4".to_owned();
        let part = |path: &str, start, end, l: Arc<Recorder>| {
            c.download_range_to_file(path.into(), dest.clone(), start, end, None, l)
        };

        let l = recorder(None, false);
        let info = part(&path, 200_000, Some(249_999), l.clone()).unwrap();
        assert_eq!((info.start, info.bytes_written), (200_000, 50_000));
        let calls = l.calls.lock().unwrap().clone();
        assert_eq!(calls.last().unwrap().bytes_done, 250_000);
        assert_eq!(calls.last().unwrap().total_bytes, Some(300_000));
        let got = std::fs::read(&dest).unwrap();
        assert!(got.len() == 250_000 && got[200_000..] == media[200_000..250_000]);

        // The camera falls silent in the middle, or never answers: the listener is still asked,
        // and its no ends the call at once.
        for (path, written) in [("Event/Front/STALLS", 10), ("Event/Front/SILENT", 0)] {
            let l = recorder(Some(4), false);
            let t0 = Instant::now();
            let info = part(path, 100, None, l.clone()).unwrap();
            assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
            assert_eq!((info.start, info.bytes_written), (100, written));
            let calls = l.calls.lock().unwrap();
            assert_eq!(calls.len(), 5);
            assert_eq!(calls[4].bytes_done, 100 + written);
            assert_eq!(calls[4].etag.is_some(), written > 0);
        }
        assert_eq!(std::fs::read(&dest).unwrap()[100..110], [7; 10]);
        // What a listener throws is rethrown.
        let e = part(&path, 0, None, recorder(None, true)).unwrap_err();
        assert!(matches!(e, DttError::InvalidInput { .. }), "{e:?}");
        // A file that cannot be written is not a lost link.
        let l = recorder(None, false);
        let folder = dir.to_string_lossy().into_owned();
        let e = c
            .download_range_to_file(path.clone(), folder, 0, None, None, l)
            .unwrap_err();
        assert!(matches!(e, DttError::File { full: false, .. }), "{e:?}");
        let _ = std::fs::remove_dir_all(&dir);

        // The first call of a client asks for the epoch first: that too ends at once.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let fresh = DttClient::new(FfiConfig {
            host: "127.0.0.1".into(),
            port: silent.local_addr().unwrap().port(),
            network_handle: None,
            connect_timeout_ms: 2000,
            io_timeout_ms: 40_000,
        })
        .unwrap();
        fresh
            .set_credentials("0011223344556677".into(), vec![1; 32])
            .unwrap();
        let t0 = Instant::now();
        let info = fresh
            .download_range_to_file(path.clone(), dest, 0, None, None, recorder(Some(2), false))
            .unwrap();
        assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
        assert_eq!((info.status, info.bytes_written), (0, 0));

        let ix = c.clip_index(path.clone()).unwrap();
        assert_eq!((ix.size, ix.etag, ix.init_size), (300, None, 40));
        let f = &ix.fragments[1];
        assert_eq!(
            (f.offset, f.size, f.start, f.duration, f.key),
            (140, 160, 45_000, 45_000, None)
        );
        match c.clip_index(path.replace("201F", "202F")) {
            Err(DttError::Api { status, code, .. }) => {
                assert_eq!((status, code.as_str()), (422, "not_fragmented"));
            }
            other => panic!("{other:?}"),
        }
    }

    /// A valid 16 kHz mono IMA ADPCM clip (one 256-byte block per 505 samples).
    fn test_clip(samples: u32) -> Vec<u8> {
        let data_len = (samples as usize).div_ceil(505).max(1) * 256;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&((4 + 28 + 12 + 8 + data_len) as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&20u32.to_le_bytes());
        for v in [0x11u16, 1] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(&16_000u32.to_le_bytes());
        w.extend_from_slice(&8110u32.to_le_bytes());
        for v in [256u16, 4, 2, 505] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(b"fact");
        w.extend_from_slice(&4u32.to_le_bytes());
        w.extend_from_slice(&samples.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data_len as u32).to_le_bytes());
        w.extend(std::iter::repeat_n(0x11u8, data_len));
        w
    }

    #[test]
    fn voice_status_install_and_reset() {
        use dtt_core::voicepack::{self, MAX_PACK_BYTES, REQUIRED_CLIPS};
        let (cam, addr) = start_camera();
        let c = ffi_client(&cam, addr);
        let v = c.voice_status().unwrap();
        assert_eq!(v.active.id, None);
        assert!(v.active.builtin);
        assert_eq!(v.active.clips, 0);
        assert_eq!(v.builtin.label, "English");
        assert_eq!(v.required.len(), REQUIRED_CLIPS.len());
        assert_eq!(v.max_bytes, MAX_PACK_BYTES as u64);

        let clips: Vec<(String, Vec<u8>)> = REQUIRED_CLIPS
            .iter()
            .map(|id| (id.to_string(), test_clip(400)))
            .collect();
        let pack = voicepack::build("hi", "Hindi", "test", &clips).unwrap();
        let w = c.voice_install(pack.clone()).unwrap();
        assert_eq!(w.active.id, Some(voicepack::sha256_hex(&pack)));
        assert_eq!(
            (w.active.language.as_str(), w.active.builtin),
            ("hi", false)
        );
        assert_eq!(w.active.clips as usize, REQUIRED_CLIPS.len());
        assert_eq!(c.voice_status().unwrap(), w);

        // A damaged pack: the camera's code and reason come through.
        let mut bad = pack.clone();
        *bad.last_mut().unwrap() ^= 1;
        match c.voice_install(bad).unwrap_err() {
            DttError::Api {
                status,
                code,
                detail,
                ..
            } => {
                assert_eq!((status, code.as_str()), (400, "bad_voice_pack"));
                assert!(
                    detail.contains("more_than_nine: sha256 differs"),
                    "{detail}"
                );
            }
            e => panic!("{e:?}"),
        }
        // Too large: refused before sending.
        assert!(matches!(
            c.voice_install(vec![0; MAX_PACK_BYTES + 1]),
            Err(DttError::InvalidInput { .. })
        ));
        assert_eq!(c.voice_reset().unwrap(), v);
    }
}

/// The QR code the in-test camera would show, with `ssid`/`bssid` as given.
fn qr_text(cam: &Shared, camera_id: &str, ssid: &str, bssid: &str) -> String {
    let secret = cam
        .lock()
        .unwrap()
        .pairing
        .secret(Instant::now())
        .expect("window open");
    PairingQr {
        camera_id: camera_id.into(),
        secret,
        bssid: bssid.into(),
        security: "wpa2-psk".into(),
        ssid: ssid.into(),
        passphrase: zeroize::Zeroizing::new("k7m2p-xq4rt-9hnwe-c3vja".into()),
    }
    .encode()
    .unwrap()
}

#[test]
fn pairs_with_a_qr_code_and_waits_for_the_button() {
    let (cam, addr) = start_camera();
    cam.lock().unwrap().pairing.open_window(Instant::now());
    let client = client_for(addr);

    // A QR code from another camera is refused before any SPAKE2 attempt.
    let other = qr_text(
        &cam,
        "0123456789abcdef",
        "DTT-A800S-3F9A",
        "02:3c:7a:91:3f:9a",
    );
    let e = client.pair_qr(&other, "Pixel 9 Pro", "phone").unwrap_err();
    assert!(matches!(e, ClientError::Protocol(_)), "{e}");
    // Not a pairing code at all.
    assert!(matches!(
        client.pair_qr("WIFI:S:home;T:WPA;P:x;;", "Pixel 9 Pro", "phone"),
        Err(ClientError::InvalidInput(_))
    ));

    // A QR code whose Wi-Fi details differ from the camera's sealed bundle is refused after
    // SPAKE2 (it would make the phone pin the wrong network).
    let wrong_ap = qr_text(&cam, CAMERA_ID, "DTT-A800S-3F9A", "02:00:00:00:00:01");
    let e = client
        .pair_qr(&wrong_ap, "Pixel 9 Pro", "phone")
        .unwrap_err();
    assert!(
        matches!(e, ClientError::Pairing(PairingError::BundleInvalid(_))),
        "{e}"
    );
    cam.lock().unwrap().pairing.deny(Instant::now());
    cam.lock().unwrap().pairing.close_window();

    cam.lock().unwrap().pairing.open_window(Instant::now());
    let good = qr_text(&cam, CAMERA_ID, "DTT-A800S-3F9A", "02:3c:7a:91:3f:9a");
    let result = client.pair_qr(&good, "Pixel 9 Pro", "phone").unwrap();
    let shown = cam
        .lock()
        .unwrap()
        .pairing
        .approval(Instant::now())
        .unwrap();
    assert_eq!(shown.check_code, result.check_code);
    assert_eq!(shown.client_name, "Pixel 9 Pro");
    // The camera's button, pressed a little later on another thread.
    let cam2 = cam.clone();
    let presser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        assert!(cam2.lock().unwrap().pairing.approve(Instant::now()));
    });
    client
        .await_approval(&result, Duration::from_millis(100), Duration::from_secs(5))
        .unwrap();
    presser.join().unwrap();
    assert_eq!(client.key_id().as_deref(), Some(result.kid.as_str()));
    cam.lock().unwrap().pairing.close_window();
    client.status().unwrap();
}

#[test]
fn a_denied_phone_gets_pairing_denied() {
    let (cam, addr) = start_camera();
    let code = cam.lock().unwrap().pairing.open_window(Instant::now());
    let client = client_for(addr);
    let result = client.pair(&code, "Stranger", "phone").unwrap();
    assert!(cam.lock().unwrap().pairing.deny(Instant::now()));
    let e = client.confirm_pairing(&result).unwrap_err();
    assert_eq!(e.api_code(), Some("pairing_denied"));
    assert_eq!(client.key_id(), None);
}
