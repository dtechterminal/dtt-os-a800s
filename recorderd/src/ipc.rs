//! The local socket camweb (and later shell and powerd) use to talk to recorderd.
//! Normative description: docs/CONTRACTS.md "recorderd socket" and recorderd/README.md.
//!
//! Unix stream socket, default `/tmp/recorderd.sock`, mode 0600, like the other local service
//! sockets (CONTRACTS "Local services"). A connection speaks one of two modes, chosen by its
//! first byte:
//!
//! - **Line mode** (first byte printable; shell, scripts): one command per line (at most 256
//!   bytes), one JSON line back, `{"ok":true,…}` or `{"ok":false,"error":"<code>","message":…}`.
//!   `subscribe` then streams `snapshot`/`state`/`event` lines, as powerd does.
//! - **Framed mode** (first byte `0x10`; camweb): every message in both directions is a frame
//!   `[kind u8][length u32 BE][payload]`, the framing of the live stream (API.md §7), so camweb
//!   can forward live frames unchanged and fetch stills as binary.
//!
//! | kind | direction | payload |
//! |---|---|---|
//! | 1–5 | server → client | live stream frames, exactly API.md §7 (after a `live` request) |
//! | 0x10 | client → server | request JSON `{"op": …}` |
//! | 0x11 | server → client | response JSON: `{"ok": true, …}` or `{"error": {…}}` (API.md §2.3) |
//! | 0x12 | server → client | binary body following a response with `"length"` (stills) |
//! | 0x13 | server → client | push JSON after `subscribe` |

use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dtt_core::media::Camera;
use serde_json::{Value, json};

use crate::engine::{Bus, Command, Input, Push, Shared, err, ok};
use crate::hal::{Clock, JpegEncoder, JpegSize};
use crate::live::{LiveHub, LiveMsg, LiveMuxer};
use crate::runner::send_now;
use crate::timefmt::rfc3339_us;

/// Protocol version (`hello`).
pub const PROTO: u32 = 1;
/// Request frame.
pub const K_REQUEST: u8 = 0x10;
/// Response frame.
pub const K_RESPONSE: u8 = 0x11;
/// Binary body.
pub const K_BLOB: u8 = 0x12;
/// Push frame.
pub const K_PUSH: u8 = 0x13;
/// Largest frame a client accepts (a still at full size).
pub const MAX_FRAME: usize = 16 << 20;
/// Largest request the server accepts. The longest are lists of 500 clips; camweb takes no
/// body over 64 KiB.
pub const MAX_REQUEST: usize = 128 << 10;
/// The first request of a connection, and the rest of a request once it has begun, must come
/// within this. Between requests a connection may idle.
pub const REQUEST_WAIT: Duration = Duration::from_secs(10);
/// A client that takes nothing for this long is given up.
pub const WRITE_WAIT: Duration = Duration::from_secs(5);
/// Connections at once.
pub const MAX_CONNECTIONS: usize = 16;

/// Writes one frame.
pub fn write_frame(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&head)?;
    w.write_all(payload)
}

/// Reads one frame; `None` at a clean end of stream. For clients: the server takes
/// [`MAX_REQUEST`] at most.
pub fn read_frame(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    match first_byte(r)? {
        Some(kind) => rest_of_frame(r, kind, MAX_FRAME).map(Some),
        None => Ok(None),
    }
}

/// The first byte of a message; `None` at a clean end of stream.
fn first_byte(r: &mut impl Read) -> io::Result<Option<u8>> {
    let mut first = [0u8; 1];
    match r.read_exact(&mut first) {
        Ok(()) => Ok(Some(first[0])),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

/// The rest of a frame that began with `kind`, of at most `max` bytes.
fn rest_of_frame(r: &mut impl Read, kind: u8, max: usize) -> io::Result<(u8, Vec<u8>)> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut p = vec![0u8; len];
    r.read_exact(&mut p)?;
    Ok((kind, p))
}

/// How long a read may wait from here on (`None`: for ever). An error means that the client
/// is gone, which the next read says too.
fn read_wait(conn: &UnixStream, wait: Option<Duration>) {
    let _ = conn.set_read_timeout(wait);
}

#[derive(Default)]
struct Still {
    counter: u64,
    bytes: Arc<Vec<u8>>,
    captured_mono: Option<u64>,
    captured_at: String,
}

/// Home stills (API.md §6): at most one hardware encode per second per camera and size,
/// shared by every client.
pub struct StillCache {
    jpeg: Arc<Mutex<Box<dyn JpegEncoder>>>,
    clock: Arc<dyn Clock>,
    shared: Arc<Shared>,
    stills: Mutex<std::collections::HashMap<(Camera, JpegSize), Still>>,
}

impl StillCache {
    /// New cache.
    pub fn new(
        jpeg: Arc<Mutex<Box<dyn JpegEncoder>>>,
        clock: Arc<dyn Clock>,
        shared: Arc<Shared>,
    ) -> Self {
        Self {
            jpeg,
            clock,
            shared,
            stills: Default::default(),
        }
    }

    /// The current still: (etag, captured_at, refresh_s, bytes).
    pub fn get(
        &self,
        camera: Camera,
        size: JpegSize,
    ) -> io::Result<(String, String, u32, Arc<Vec<u8>>)> {
        let now = self.clock.mono_us();
        let mut map = self.stills.lock().expect("stills");
        let s = map.entry((camera, size)).or_default();
        let fresh = s
            .captured_mono
            .is_some_and(|t| now.saturating_sub(t) < 1_000_000);
        if camera == Camera::Rear && self.shared.rear_absent.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "rear camera not connected",
            ));
        }
        if !fresh {
            let bytes = self.jpeg.lock().expect("jpeg").encode(camera, size)?;
            s.counter += 1;
            s.bytes = Arc::new(bytes);
            s.captured_mono = Some(now);
            s.captured_at = rfc3339_us(self.clock.utc_us_at(now));
        }
        let refresh = if self.shared.sd_slow.load(Ordering::Relaxed) {
            5
        } else {
            3
        };
        Ok((
            format!("\"{}-{}\"", s.counter, size.name()),
            s.captured_at.clone(),
            refresh,
            s.bytes.clone(),
        ))
    }
}

/// What connection threads need.
#[derive(Clone)]
pub struct Ctx {
    /// Engine queue.
    pub tx: SyncSender<Input>,
    /// Event bus.
    pub bus: Arc<Bus>,
    /// Live hub.
    pub live: Arc<LiveHub>,
    /// Stills.
    pub stills: Arc<StillCache>,
    /// Bench runs only (`run --lab-card-stall`): the card stalls `lab_card_stall` asks for.
    /// `None` everywhere else, and the op then answers `unavailable`.
    pub lab_stall: Option<Arc<crate::storage::LabStall>>,
    /// Bench runs only, as `lab_stall`: the switches `lab_tune` shows and sets
    /// ([`crate::tune::TUNE`]). `None` everywhere else: `unavailable`.
    pub lab_tune: Option<&'static crate::tune::Tune>,
}

/// Opens the socket to a group (`run --socket-group dtt-ctl`): mode 0660 and that group, so
/// camweb (in `dtt-ctl`, not root) can call it in a recorder switch boot. Without it the socket
/// stays 0600 and root's.
pub fn share_socket(path: &Path, group: &str) -> io::Result<()> {
    let groups = std::fs::read_to_string("/etc/group").unwrap_or_default();
    let gid =
        group_id(&groups, group).ok_or_else(|| io::Error::other(format!("no group {group}")))?;
    std::os::unix::fs::chown(path, None, Some(gid))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))
}

/// A group's id from `/etc/group` text.
pub fn group_id(groups: &str, name: &str) -> Option<u32> {
    groups.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next()? == name).then_some(())?;
        f.nth(1)?.parse().ok()
    })
}

/// A running server.
pub struct Server {
    /// Socket path.
    pub path: PathBuf,
}

/// One of the [`MAX_CONNECTIONS`]: given back when its thread ends, or was never started.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Server {
    /// Binds and serves in background threads.
    pub fn start(path: &Path, ctx: Ctx) -> io::Result<Self> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let active = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("ipc-accept".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    let Ok(mut conn) = conn else {
                        // No descriptor left, say: not in a loop at full speed.
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                        let _ = write_frame(
                            &mut conn,
                            K_RESPONSE,
                            err("busy", "Too many connections.").to_string().as_bytes(),
                        );
                        continue;
                    }
                    active.fetch_add(1, Ordering::Relaxed);
                    let slot = Slot(active.clone());
                    let ctx = ctx.clone();
                    let spawned = std::thread::Builder::new()
                        .name("ipc-conn".into())
                        .stack_size(256 * 1024)
                        .spawn(move || {
                            let _slot = slot;
                            let _ = serve(conn, &ctx);
                        });
                    if let Err(e) = spawned {
                        eprintln!("recorderd: socket: connection thread: {e}");
                    }
                }
            })?;
        Ok(Self {
            path: path.to_owned(),
        })
    }
}

fn respond(conn: &mut UnixStream, v: &Value) -> io::Result<()> {
    write_frame(conn, K_RESPONSE, v.to_string().as_bytes())
}

fn camera_arg(req: &Value) -> Option<Camera> {
    req.get("camera")
        .and_then(Value::as_str)
        .and_then(Camera::from_api_name)
}

/// Sections recorderd owns; `power` and `thermal` come from powerd.
pub const SECTIONS: [&str; 4] = ["recording", "cameras", "sd", "gps"];

fn owned_sections(status: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(m) = status.as_object() {
        for k in SECTIONS {
            if let Some(v) = m.get(k)
                && !v.is_null()
            {
                out.insert(k.to_owned(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// Sends a command to the engine and waits for its reply.
fn engine_call(ctx: &Ctx, cmd: Command) -> Value {
    let (rtx, rrx) = mpsc::channel();
    if !send_now(&ctx.tx, Input::Command(cmd, rtx)) {
        return err("unavailable", "Recorder is stopping.");
    }
    rrx.recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|_| err("unavailable", "Recorder did not answer."))
}

fn serve(mut conn: UnixStream, ctx: &Ctx) -> io::Result<()> {
    // There are few connections: one that sends nothing, or takes nothing, does not keep its
    // place from the others.
    let _ = conn.set_write_timeout(Some(WRITE_WAIT));
    read_wait(&conn, Some(REQUEST_WAIT));
    let Some(first) = first_byte(&mut conn)? else {
        return Ok(());
    };
    if first == K_REQUEST {
        serve_framed(conn, ctx, first)
    } else {
        serve_lines(conn, ctx, first)
    }
}

// ---- line mode ----------------------------------------------------------------------------

/// Longest command line.
pub const MAX_LINE: usize = 256;

fn line_reply(v: &Value) -> Value {
    if let Some(e) = v.get("error") {
        json!({"ok": false, "error": e["code"], "message": e["message"]})
    } else {
        v.clone()
    }
}

fn write_line(conn: &mut UnixStream, v: &Value) -> io::Result<()> {
    let mut b = v.to_string().into_bytes();
    b.push(b'\n');
    conn.write_all(&b)
}

fn serve_lines(mut conn: UnixStream, ctx: &Ctx, first: u8) -> io::Result<()> {
    use io::BufRead as _;
    let mut reader = io::BufReader::new(io::Cursor::new([first]).chain(conn.try_clone()?));
    let mut begun = true;
    loop {
        if !std::mem::take(&mut begun) && reader.buffer().is_empty() {
            read_wait(&conn, None);
            reader.fill_buf()?;
            read_wait(&conn, Some(REQUEST_WAIT));
        }
        let mut line = Vec::new();
        (&mut reader)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            // End of stream, or a line over the limit.
            if line.len() > MAX_LINE {
                write_line(&mut conn, &json!({"ok": false, "error": "line_too_long"}))?;
            }
            return Ok(());
        }
        let text = String::from_utf8_lossy(&line).trim().to_owned();
        if text.is_empty() {
            continue;
        }
        let (cmd, arg) = text.split_once(' ').unwrap_or((text.as_str(), ""));
        let by = Some("shell".to_owned());
        let reply = match (cmd, arg.trim()) {
            ("status", "") => {
                let r = engine_call(ctx, Command::Status { detail: false });
                if r.get("error").is_some() {
                    line_reply(&r)
                } else {
                    json!({"ok": true, "data": owned_sections(&r["status"]), "display": r["display"]})
                }
            }
            ("subscribe", "") => return subscribe_lines(conn, ctx),
            ("photo", "") => line_reply(&engine_call(
                ctx,
                Command::Action {
                    name: "photo".into(),
                    by,
                },
            )),
            ("mark", "") => line_reply(&engine_call(
                ctx,
                Command::Mark {
                    at: None,
                    pre_s: 30,
                    post_s: 30,
                    by,
                },
            )),
            ("mic", "on" | "off") => {
                let mut values = serde_json::Map::new();
                values.insert("audio".into(), json!(arg.trim() == "on"));
                line_reply(&engine_call(ctx, Command::SettingsPatch { values, by }))
            }
            ("video", layout) => match serde_json::from_value(json!(layout)) {
                Ok(layout) => line_reply(&engine_call(ctx, Command::Video { layout })),
                Err(_) => json!({"ok": false, "error": "invalid_value",
                                 "message": "video front+rear, front+rear-high, front, rear, off or sleep"}),
            },
            _ => json!({"ok": false, "error": "unknown_command"}),
        };
        write_line(&mut conn, &reply)?;
    }
}

fn subscribe_lines(mut conn: UnixStream, ctx: &Ctx) -> io::Result<()> {
    // Subscribe before the snapshot so nothing between them is lost.
    let rx = ctx.bus.subscribe();
    let st = engine_call(ctx, Command::Status { detail: false });
    write_line(
        &mut conn,
        &json!({"type": "snapshot", "data": owned_sections(&st["status"])}),
    )?;
    loop {
        let msg = match rx.recv() {
            Ok(Push::State(st)) => {
                let data = owned_sections(&serde_json::to_value(&*st).unwrap_or_default());
                if data.as_object().is_some_and(|m| m.is_empty()) {
                    continue;
                }
                json!({"type": "state", "data": data})
            }
            Ok(Push::Event(e)) => json!({"type": "event", "data": e}),
            Ok(Push::Clock { .. }) => continue,
            Err(_) => return Ok(()),
        };
        write_line(&mut conn, &msg)?;
    }
}

// ---- framed mode --------------------------------------------------------------------------

fn serve_framed(mut conn: UnixStream, ctx: &Ctx, first: u8) -> io::Result<()> {
    let mut first = Some(first);
    loop {
        let kind = match first.take() {
            Some(kind) => kind,
            None => {
                read_wait(&conn, None);
                let Some(kind) = first_byte(&mut conn)? else {
                    return Ok(());
                };
                read_wait(&conn, Some(REQUEST_WAIT));
                kind
            }
        };
        let (kind, payload) = match rest_of_frame(&mut conn, kind, MAX_REQUEST) {
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                // What follows it cannot be told from its body.
                return respond(&mut conn, &err("too_large", "Request too large."));
            }
            frame => frame?,
        };
        if kind != K_REQUEST {
            respond(&mut conn, &err("bad_request", "Expected a request frame."))?;
            continue;
        }
        let Ok(req) = serde_json::from_slice::<Value>(&payload) else {
            respond(&mut conn, &err("invalid_json", "Request is not JSON."))?;
            continue;
        };
        match req.get("op").and_then(Value::as_str).unwrap_or("") {
            "hello" => respond(
                &mut conn,
                &ok(
                    json!({"proto": PROTO, "server": "recorderd", "version": env!("CARGO_PKG_VERSION"),
                           "features": ["status", "events", "live", "still", "moments", "not_event", "delete",
                                        "settings", "actions", "time", "heat", "activity"]}),
                ),
            )?,
            "subscribe" => return subscribe(conn, ctx),
            "live" => {
                let Some(cam) = camera_arg(&req) else {
                    respond(
                        &mut conn,
                        &err("invalid_value", "camera must be front or rear."),
                    )?;
                    continue;
                };
                return live(conn, ctx, cam);
            }
            "still" => {
                let size = match req.get("size").and_then(Value::as_str).unwrap_or("small") {
                    "small" => JpegSize::Small,
                    "large" => JpegSize::Large,
                    _ => {
                        respond(
                            &mut conn,
                            &err("invalid_value", "size must be small or large."),
                        )?;
                        continue;
                    }
                };
                let Some(cam) = camera_arg(&req) else {
                    respond(
                        &mut conn,
                        &err("invalid_value", "camera must be front or rear."),
                    )?;
                    continue;
                };
                match ctx.stills.get(cam, size) {
                    Ok((etag, captured_at, refresh_s, bytes)) => {
                        let not_modified =
                            req.get("if_none_match").and_then(Value::as_str) == Some(etag.as_str());
                        let length = if not_modified { 0 } else { bytes.len() };
                        respond(
                            &mut conn,
                            &ok(
                                json!({"etag": etag, "captured_at": captured_at, "refresh_s": refresh_s,
                                       "not_modified": not_modified, "length": length}),
                            ),
                        )?;
                        if !not_modified {
                            write_frame(&mut conn, K_BLOB, &bytes)?;
                        }
                    }
                    Err(_) => respond(
                        &mut conn,
                        &err("camera_unavailable", "No picture from this camera."),
                    )?,
                }
            }
            "lab_card_stall" => respond(&mut conn, &lab_card_stall(ctx, &req))?,
            "lab_tune" => respond(&mut conn, &lab_tune(ctx, &req))?,
            _ => {
                let reply = match serde_json::from_value::<Command>(req) {
                    Ok(cmd) => engine_call(ctx, cmd),
                    Err(e) => err("bad_request", &format!("Unknown op or bad fields: {e}")),
                };
                respond(&mut conn, &reply)?;
            }
        }
    }
}

/// `lab_card_stall` (README "Card stall on request"): with `ms`, the card writer holds its
/// next fragment write that long; without, only the counts. Answered here, not by the engine:
/// the stall is the card writer's, and the engine must not know one is coming.
fn lab_card_stall(ctx: &Ctx, req: &Value) -> Value {
    let Some(stall) = &ctx.lab_stall else {
        return err(
            "unavailable",
            "Card stalls are for bench runs: recorderd was not started with --lab-card-stall.",
        );
    };
    match req.get("ms") {
        None => {}
        Some(ms) => {
            let asked = ms
                .as_u64()
                .ok_or_else(|| "ms must be a whole number".to_owned())
                .and_then(|ms| stall.arm(ms).map(|()| ms));
            match asked {
                Ok(ms) => eprintln!(
                    "recorderd: lab card stall: the card writer holds its next write for {ms} ms"
                ),
                Err(e) => return err("invalid_value", &e),
            }
        }
    }
    ok(stall.status())
}

/// `lab_tune` (README "Switches for the CPU work"): with `set`, sets the switches of that
/// `KEY=VALUE[,…]` list, all or none; the reply has every switch and the counters. Answered
/// here: a switch is an atomic, and the engine is not to be woken for it.
fn lab_tune(ctx: &Ctx, req: &Value) -> Value {
    let Some(tune) = ctx.lab_tune else {
        return err(
            "unavailable",
            "Switches are set at run time only in bench runs: recorderd was not started with --lab-card-stall.",
        );
    };
    match req.get("set") {
        None => {}
        Some(list) => {
            let set = list
                .as_str()
                .ok_or_else(|| "set must be a string: KEY=VALUE[,KEY=VALUE...]".to_owned())
                .and_then(|list| tune.set(list));
            match set {
                Ok(()) => eprintln!("recorderd: lab tune: {}", tune.text()),
                Err(e) => return err("invalid_value", &e),
            }
        }
    }
    ok(tune.status())
}

fn subscribe(mut conn: UnixStream, ctx: &Ctx) -> io::Result<()> {
    let rx = ctx.bus.subscribe();
    respond(&mut conn, &ok(json!({})))?;
    let st = engine_call(ctx, Command::Status { detail: false });
    write_frame(
        &mut conn,
        K_PUSH,
        json!({"type": "snapshot", "data": owned_sections(&st["status"])})
            .to_string()
            .as_bytes(),
    )?;
    loop {
        let msg = match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(Push::State(st)) => {
                let data = owned_sections(&serde_json::to_value(&*st).unwrap_or_default());
                if data.as_object().is_some_and(|m| m.is_empty()) {
                    continue;
                }
                json!({"type": "state", "data": data})
            }
            Ok(Push::Event(e)) => json!({"type": "event", "data": e}),
            Ok(Push::Clock { utc, source }) => {
                json!({"type": "clock", "data": {"utc": utc, "source": source}})
            }
            Err(RecvTimeoutError::Timeout) => json!({"type": "heartbeat"}),
            Err(RecvTimeoutError::Disconnected) => {
                // Dropped for falling 256 messages behind: the client resubscribes and reads
                // `status` for a full snapshot.
                write_frame(
                    &mut conn,
                    K_PUSH,
                    json!({"type": "lost"}).to_string().as_bytes(),
                )?;
                return Ok(());
            }
        };
        write_frame(&mut conn, K_PUSH, msg.to_string().as_bytes())?;
    }
}

fn live(mut conn: UnixStream, ctx: &Ctx, cam: Camera) -> io::Result<()> {
    let Some(mut sub) = ctx.live.subscribe(cam) else {
        return respond(
            &mut conn,
            &err("too_many_viewers", "Live viewer limit reached."),
        );
    };
    respond(&mut conn, &ok(json!({})))?;
    let mut mux = LiveMuxer::default();
    loop {
        let msg = match sub.recv_timeout(Duration::from_secs(5)) {
            Ok(m) => m,
            // No frames for 5 s: the camera stopped delivering.
            Err(RecvTimeoutError::Timeout) => LiveMsg::End("unavailable"),
            // The hub dropped us: we fell behind.
            Err(RecvTimeoutError::Disconnected) => LiveMsg::End("slow_client"),
        };
        let end = matches!(msg, LiveMsg::End(_));
        for (k, p) in mux.frames(&msg) {
            write_frame(&mut conn, k, &p)?;
        }
        if end {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn group_lookup() {
        let g = "root:x:0:\ndtt-ctl:x:2001:camweb,netd\nmedia:x:2002:\n";
        assert_eq!(super::group_id(g, "dtt-ctl"), Some(2001));
        assert_eq!(super::group_id(g, "dtt"), None);
        assert_eq!(super::group_id("dtt-ctl:x:\n", "dtt-ctl"), None);
    }
}
