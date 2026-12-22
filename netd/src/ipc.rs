//! The netd ↔ camweb local socket (contract: netd/README.md "Socket contract", CONTRACTS
//! "netd socket"). A Unix stream socket; one JSON object per line in each direction, at most
//! 4096 bytes per line; every message carries `"v": 1`.
//!
//! Requests: `{"v":1,"id":7,"cmd":"hotspot"}`. Replies echo `id` and carry `"ok"`. After
//! `subscribe` the connection only carries events (`{"v":1,"event":…}`) until the client
//! closes it.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::daemon::{ApiError, Netd};
use crate::state::Mode;

pub const VERSION: u64 = 1;
pub const MAX_LINE: usize = 4096;
pub const MAX_CLIENTS: usize = 8;
/// A connection that sends nothing for this long is closed (subscribers excepted).
pub const IDLE: Duration = Duration::from_secs(60);

fn err(id: &Value, code: &str, message: &str) -> Value {
    json!({"v": VERSION, "id": id, "ok": false, "error": {"code": code, "message": message}})
}

/// Handles one request line. Returns the reply and whether the connection now subscribes.
pub fn handle(netd: &Netd, line: &str) -> (Value, bool) {
    let req: Value = match serde_json::from_str(line) {
        Ok(v @ Value::Object(_)) => v,
        _ => return (err(&Value::Null, "bad_request", "not a JSON object"), false),
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    if req.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return (err(&id, "bad_request", "\"v\" must be 1"), false);
    }
    let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
    let str_field = |k: &str| req.get(k).and_then(Value::as_str);
    let apply_in_s = |default: u64| -> Result<u64, ApiError> {
        match req.get("apply_in_s") {
            None => Ok(default),
            Some(v) => v
                .as_u64()
                .filter(|n| *n <= 60)
                .ok_or(("invalid_value", "apply_in_s must be 0-60".to_string())),
        }
    };
    let result: Result<Value, ApiError> = match cmd {
        "hotspot" => Ok(json!({"hotspot": netd.hotspot()})),
        "status" => Ok(netd.status()),
        "rotate" => {
            let reason = str_field("reason").unwrap_or("api");
            if !matches!(reason, "api" | "forget_all" | "owner") {
                Err((
                    "invalid_value",
                    "reason must be api, forget_all or owner".into(),
                ))
            } else {
                apply_in_s(netd.config().apply_delay_s).and_then(|a| {
                    netd.rotate(a, reason)
                        .map(|h| json!({"hotspot": h, "apply_in_s": a}))
                })
            }
        }
        "home_set" => match (
            str_field("ssid"),
            str_field("passphrase"),
            req.get("persist").map(Value::as_bool),
        ) {
            (_, _, Some(None)) => Err(("invalid_value", "persist must be true or false".into())),
            (Some(s), Some(p), persist) => netd
                .home_set(s, p, persist.flatten().unwrap_or(true))
                .map(|h| json!({"home": h})),
            _ => Err(("invalid_value", "ssid and passphrase are required".into())),
        },
        "home_clear" => apply_in_s(0)
            .and_then(|a| netd.home_clear(a))
            .map(|h| json!({"home": h})),
        "mode" => match str_field("mode") {
            Some("hotspot") => netd.set_mode(Mode::Hotspot),
            Some("home") => netd.set_mode(Mode::Home),
            _ => Err(("invalid_value", "mode must be hotspot or home".into())),
        },
        "subscribe" => {
            return (json!({"v": VERSION, "id": id, "ok": true}), true);
        }
        "" => Err(("bad_request", "\"cmd\" is required".into())),
        other => Err(("unknown_command", format!("unknown command {other:?}"))),
    };
    let reply = match result {
        Ok(Value::Object(mut m)) => {
            m.insert("v".into(), json!(VERSION));
            m.insert("id".into(), id);
            m.insert("ok".into(), json!(true));
            Value::Object(m)
        }
        Ok(other) => json!({"v": VERSION, "id": id, "ok": true, "result": other}),
        Err((code, msg)) => err(&id, code, &msg),
    };
    (reply, false)
}

/// Reads one line of at most [`MAX_LINE`] bytes. `Ok(None)` at end of stream.
fn read_line(r: &mut BufReader<UnixStream>) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = r
        .by_ref()
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    // A last line without a newline is accepted; a longer one is not.
    if buf.last() != Some(&b'\n') && buf.len() > MAX_LINE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not UTF-8"))
}

fn send(w: &mut UnixStream, v: &Value) -> io::Result<()> {
    let mut line = v.to_string();
    line.push('\n');
    w.write_all(line.as_bytes())
}

fn connection(netd: Arc<Netd>, stream: UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(IDLE))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut w = stream.try_clone()?;
    let mut r = BufReader::new(stream);
    loop {
        let line = match read_line(&mut r) {
            Ok(Some(l)) => l,
            Ok(None) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                let _ = send(&mut w, &err(&Value::Null, "too_large", &e.to_string()));
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if line.trim().is_empty() {
            continue;
        }
        let (reply, subscribe) = handle(&netd, &line);
        send(&mut w, &reply)?;
        if subscribe {
            return events(&netd, r, w);
        }
    }
}

/// Forwards events until the client closes or stops reading.
fn events(netd: &Netd, r: BufReader<UnixStream>, mut w: UnixStream) -> io::Result<()> {
    let rx = netd.subscribe();
    let closed = Arc::new(AtomicBool::new(false));
    let c = closed.clone();
    let mut stream = r.into_inner();
    stream.set_read_timeout(None)?;
    std::thread::spawn(move || {
        let mut sink = [0u8; 256];
        // Anything after subscribe is ignored; end of stream or an error ends the subscription.
        while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
        c.store(true, Ordering::SeqCst);
    });
    while !closed.load(Ordering::SeqCst) {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(line) => {
                w.write_all(line.as_bytes())?;
                w.write_all(b"\n")?;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
    Ok(())
}

/// Accepts connections until `stop` is set (checked between connections).
pub fn serve(netd: Arc<Netd>, listener: UnixListener, stop: Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    for conn in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut stream) = conn else { continue };
        if active.load(Ordering::SeqCst) >= MAX_CLIENTS {
            let _ = send(
                &mut stream,
                &err(&Value::Null, "busy", "too many connections"),
            );
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let (n, a) = (netd.clone(), active.clone());
        std::thread::spawn(move || {
            let _ = connection(n, stream);
            a.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// Binds the socket with mode `mode` (removing a stale one).
pub fn bind(path: &Path, mode: u32) -> io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;
    if path.exists() {
        // A live netd would answer; a dead one left its socket behind.
        if UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "netd already running",
            ));
        }
        std::fs::remove_file(path)?;
    }
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(l)
}

/// Sends one request and returns the reply line (`netd ctl`).
pub fn request(path: &Path, req: &Value) -> io::Result<Value> {
    let mut s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(Duration::from_secs(30)))?;
    send(&mut s, req)?;
    let mut r = BufReader::new(s);
    let line = read_line(&mut r)?.ok_or_else(|| io::Error::other("no reply"))?;
    serde_json::from_str(&line).map_err(io::Error::other)
}
