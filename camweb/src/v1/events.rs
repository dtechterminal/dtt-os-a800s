//! `GET /api/v1/events` (API.md §5): the hub that numbers and fans out messages (on
//! `dtt_core::events::EventStream`, which also keeps the replay ring), the WebSocket
//! connection tasks, and the sampler that turns stock-firmware state into sections.
//!
//! Each connection has an unbounded queue with a byte counter: when more than 64 KB are
//! waiting the connection is closed with 4003 rather than buffering more. A newer connection
//! of the same `kid` closes the older one with 4001; revocation closes with 4002.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dtt_core::events::{
    ActivitySection, CameraSection, CamerasSection, Event, EventKind, EventStream,
    HEARTBEAT_INTERVAL, HomeWifiSection, RecordingSection, SUBPROTOCOL, SdSection, Status,
    ThermalSection, UpdateSection, WifiSection, close_code, parse_resume_query,
};
use dtt_core::media::{Camera, Category, ClipName};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{Notify, mpsc, watch};

use super::http::{ApiError, bad_request, hdr};
use super::store::HISTORY_MAX;
use super::ws;
use super::{V1, ctx_of, require_auth};
use crate::httputil::{Body, response};
use crate::logx::log;
use crate::router::{BoxFut, Params};
use crate::state::AppState;

/// Total event connections (API.md §14.2).
pub const MAX_CONNECTIONS: usize = 16;
/// Send backlog that closes a connection with 4003.
pub const MAX_BACKLOG: usize = 64 * 1024;
/// Client text frames tolerated before 1008.
pub const MAX_CLIENT_TEXT: u32 = 10;

enum Out {
    Text(Arc<str>),
    Pong(Vec<u8>),
}

struct Conn {
    id: u64,
    /// Opened with `?performance=1` (API.md §17.2): gets the live `performance` frames.
    perf: bool,
    tx: mpsc::UnboundedSender<Out>,
    queued: Arc<AtomicUsize>,
    kill: watch::Sender<Option<u16>>,
}

/// Fan-out of numbered messages, the current state and the stored-event history.
pub struct Hub {
    pub stream: EventStream,
    /// Current state (the `device` section is computed when read).
    pub status: Status,
    conns: HashMap<String, Conn>,
    next_conn: u64,
    pub history: VecDeque<Value>,
    next_history_id: u64,
}

fn stored(kind: &EventKind) -> bool {
    !matches!(
        kind,
        EventKind::ClipSaved { .. } | EventKind::EpochChanged { .. } | EventKind::Unknown
    )
}

/// The sections of `changed` that differ from `cur`.
fn diff(cur: &Status, changed: &Status) -> Status {
    let mut d = Status::default();
    macro_rules! sec {
        ($($f:ident),*) => {$(
            if changed.$f.is_some() && changed.$f != cur.$f { d.$f = changed.$f.clone(); }
        )*};
    }
    sec!(
        device,
        recording,
        cameras,
        sd,
        gps,
        thermal,
        power,
        wifi,
        activity,
        update,
        performance
    );
    d
}

fn is_empty(s: &Status) -> bool {
    *s == Status::default()
}

impl Hub {
    pub fn new(history: VecDeque<Value>) -> Hub {
        let next_history_id = history
            .back()
            .and_then(|v| v["history_id"].as_u64())
            .unwrap_or(0)
            + 1;
        Hub {
            stream: EventStream::new(),
            status: Status::default(),
            conns: HashMap::new(),
            next_conn: 0,
            history,
            next_history_id,
        }
    }

    pub fn connections(&self) -> usize {
        self.conns.len()
    }

    fn broadcast(&mut self, text: String) {
        let text: Arc<str> = text.into();
        let mut slow = Vec::new();
        for (kid, c) in &self.conns {
            let q = c.queued.fetch_add(text.len(), Ordering::AcqRel) + text.len();
            if q > MAX_BACKLOG || c.tx.send(Out::Text(text.clone())).is_err() {
                slow.push(kid.clone());
            }
        }
        for kid in slow {
            self.close_kid(&kid, close_code::TOO_SLOW);
        }
    }

    /// Replaces the given sections; pushes a `state` message with those that changed.
    pub fn set_sections(&mut self, changed: Status, time: &str, push: bool) {
        let d = diff(&self.status, &changed);
        if is_empty(&d) {
            return;
        }
        self.status.apply(d.clone());
        if push {
            let text = self.stream.push_state(time, &d);
            self.broadcast(text);
        }
    }

    /// Numbers and sends an event; stored kinds get a `history_id` and are returned as the
    /// history line to append.
    pub fn push_event(&mut self, kind: EventKind, time: &str) -> Option<Value> {
        let keep = stored(&kind);
        let ev = Event {
            history_id: keep.then_some(self.next_history_id),
            kind,
        };
        let text = self.stream.push_event(time, &ev);
        self.broadcast(text);
        if !keep {
            return None;
        }
        self.next_history_id += 1;
        let mut v = serde_json::to_value(&ev).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.insert("time".into(), time.into());
        }
        self.history.push_back(v.clone());
        while self.history.len() > HISTORY_MAX {
            self.history.pop_front();
        }
        Some(v)
    }

    /// Connections that asked for live performance frames.
    pub fn performance_listeners(&self) -> usize {
        self.conns.values().filter(|c| c.perf).count()
    }

    /// Sends a live `performance` frame (unnumbered, not kept) to the connections that asked
    /// for it. A connection with more than half the backlog limit waiting skips the frame
    /// instead of queueing it: live samples are dropped, never a reason to close.
    pub fn push_performance(&mut self, time: &str, sample: &dtt_core::performance::LiveSample) {
        if self.performance_listeners() == 0 {
            return;
        }
        let text: Arc<str> = self.stream.performance(time, sample).into();
        for c in self.conns.values().filter(|c| c.perf) {
            if c.queued.load(Ordering::Acquire) + text.len() > MAX_BACKLOG / 2 {
                continue;
            }
            c.queued.fetch_add(text.len(), Ordering::AcqRel);
            if c.tx.send(Out::Text(text.clone())).is_err() {
                c.queued.fetch_sub(text.len(), Ordering::AcqRel);
            }
        }
    }

    /// Closes the connection of `kid` with `code`.
    pub fn close_kid(&mut self, kid: &str, code: u16) {
        if let Some(c) = self.conns.remove(kid) {
            let _ = c.kill.send(Some(code));
        }
    }

    pub fn close_all(&mut self, code: u16) {
        for (_, c) in self.conns.drain() {
            let _ = c.kill.send(Some(code));
        }
    }

    fn remove(&mut self, kid: &str, id: u64) {
        if self.conns.get(kid).is_some_and(|c| c.id == id) {
            self.conns.remove(kid);
        }
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.next_history_id = 1;
    }
}

/// The current `wifi` section (mode follows the pairing window).
pub fn wifi_section(v1: &V1) -> WifiSection {
    let mut g = v1.lock();
    let pairing = g.pairing.is_open(Instant::now());
    let hs = v1.hotspot_info(&g);
    let base = g.hub.status.wifi.clone().unwrap_or_default();
    WifiSection {
        mode: Some(if pairing {
            "pairing".into()
        } else {
            base.mode.unwrap_or_else(|| "hotspot".into())
        }),
        band: Some(hs.band.clone()),
        channel: Some(hs.channel),
        clients: base.clients,
        home: if v1.has("network") {
            Some(HomeWifiSection {
                configured: Some(g.prefs.home_ssid.is_some()),
                connected: Some(false),
                ssid: g.prefs.home_ssid.clone(),
            })
        } else {
            None
        },
    }
}

// ------------------------------------------------------------------ WebSocket

fn upgrade_error(e: ApiError) -> Result<crate::httputil::Resp, ApiError> {
    Err(e)
}

/// `GET /api/v1/events` (WebSocket, subprotocol `dtt-events.v1`).
pub fn events(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        let ctx = ctx_of(&req);
        let auth = require_auth(&ctx)?;
        if auth.cookie && !ctx.origin_present {
            return upgrade_error(ApiError::new(
                403,
                "origin_mismatch",
                "browser WebSocket upgrades must carry Origin",
            ));
        }
        let h = req.headers();
        let has_token = |name: header::HeaderName, tok: &str| {
            h.get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .any(|t| t.trim().eq_ignore_ascii_case(tok))
        };
        let key = hdr(h, "sec-websocket-key").unwrap_or("").to_owned();
        if !has_token(header::UPGRADE, "websocket")
            || !has_token(header::CONNECTION, "upgrade")
            || hdr(h, "sec-websocket-version") != Some("13")
            || !ws::valid_key(&key)
        {
            return upgrade_error(bad_request("WebSocket upgrade required"));
        }
        if !has_token(header::SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL) {
            return upgrade_error(bad_request(format!("subprotocol {SUBPROTOCOL} required")));
        }
        let resume = parse_resume_query(req.uri().query().unwrap_or(""));
        let perf = s.v1.has("performance")
            && req
                .uri()
                .query()
                .unwrap_or("")
                .split('&')
                .any(|p| p == "performance=1");
        // What happened while nobody was connected goes into the stream first: a resumed client
        // gets it replayed, a new one has it in its snapshot.
        fresh(&s.v1).await;
        let (id, rx, queued, kill) = {
            let v1 = &s.v1;
            let mut g = v1.lock();
            let replacing = g.hub.conns.contains_key(&auth.kid);
            if !replacing && g.hub.conns.len() >= MAX_CONNECTIONS {
                return upgrade_error(
                    ApiError::new(503, "busy", "too many event connections").retry_after(5),
                );
            }
            g.hub.close_kid(&auth.kid, close_code::REPLACED);
            let t = v1.now_str(&g);
            let full = v1.full_status_in(&g);
            let first =
                g.hub
                    .stream
                    .connect(resume.as_ref().map(|(st, n)| (st.as_str(), *n)), &t, || {
                        full
                    });
            let (tx, rx) = mpsc::unbounded_channel();
            let queued = Arc::new(AtomicUsize::new(0));
            for f in first {
                queued.fetch_add(f.len(), Ordering::AcqRel);
                let _ = tx.send(Out::Text(f.into()));
            }
            let (kill, kill_rx) = watch::channel(None);
            g.hub.next_conn += 1;
            let id = g.hub.next_conn;
            g.hub.conns.insert(
                auth.kid.clone(),
                Conn {
                    id,
                    perf,
                    tx: tx.clone(),
                    queued: queued.clone(),
                    kill,
                },
            );
            (id, (rx, tx), queued, kill_rx)
        };
        update_activity(&s.v1);
        let state = s.clone();
        let kid = auth.kid.clone();
        tokio::spawn(async move {
            match hyper::upgrade::on(req).await {
                Ok(up) => run_conn(&state, TokioIo::new(up), rx, queued, kill).await,
                Err(e) => log(&format!("events: upgrade failed: {e}")),
            }
            state.v1.lock().hub.remove(&kid, id);
            update_activity(&state.v1);
        });
        let mut r = response(
            StatusCode::SWITCHING_PROTOCOLS,
            Default::default(),
            Body::empty(),
        );
        let rh = r.headers_mut();
        rh.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        rh.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        if let Ok(v) = HeaderValue::from_str(&ws::accept_key(&key)) {
            rh.insert(header::SEC_WEBSOCKET_ACCEPT, v);
        }
        rh.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static(SUBPROTOCOL),
        );
        Ok(r)
    })
}

/// Writes one frame unless the connection is being killed; false when the socket is done.
async fn write<W: tokio::io::AsyncWrite + Unpin>(
    w: &mut W,
    frame: &[u8],
    kill: &mut watch::Receiver<Option<u16>>,
) -> bool {
    tokio::select! {
        r = w.write_all(frame) => r.is_ok(),
        _ = kill.changed() => false,
    }
}

async fn close<W: tokio::io::AsyncWrite + Unpin>(w: &mut W, code: u16, reason: &str) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let _ = w.write_all(&ws::close_frame(code, reason)).await;
        let _ = w.flush().await;
    })
    .await;
}

fn close_reason(code: u16) -> &'static str {
    match code {
        close_code::SHUTDOWN => "shutdown",
        close_code::REPLACED => "replaced",
        close_code::REVOKED => "revoked",
        close_code::TOO_SLOW => "too slow",
        close_code::GOING_AWAY => "restarting",
        close_code::POLICY => "clients send nothing",
        _ => "",
    }
}

async fn run_conn<S>(
    s: &AppState,
    io: S,
    (mut rx, tx): (mpsc::UnboundedReceiver<Out>, mpsc::UnboundedSender<Out>),
    queued: Arc<AtomicUsize>,
    mut kill: watch::Receiver<Option<u16>>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut rd, mut wr) = tokio::io::split(io);
    // Reader: counts and drops client messages, answers pings, notices close.
    let (end_tx, mut end_rx) = mpsc::channel::<u16>(1);
    let reader = tokio::spawn(async move {
        let mut texts = 0u32;
        loop {
            match ws::read_frame(&mut rd).await {
                Ok(f) => match f.opcode {
                    ws::OP_PING => {
                        if tx.send(Out::Pong(f.payload)).is_err() {
                            return;
                        }
                    }
                    ws::OP_CLOSE => {
                        let _ = end_tx.send(1000).await;
                        return;
                    }
                    ws::OP_TEXT | ws::OP_BINARY => {
                        texts += 1;
                        if texts >= MAX_CLIENT_TEXT {
                            let _ = end_tx.send(close_code::POLICY).await;
                            return;
                        }
                    }
                    _ => {}
                },
                Err(ws::ReadError::Protocol(code)) => {
                    let _ = end_tx.send(code).await;
                    return;
                }
                Err(ws::ReadError::Io(_)) => {
                    let _ = end_tx.send(0).await;
                    return;
                }
            }
        }
    });
    let mut last_sent = Instant::now();
    loop {
        let hb_at = last_sent + HEARTBEAT_INTERVAL;
        tokio::select! {
            m = rx.recv() => {
                let frame = match m {
                    Some(Out::Text(t)) => {
                        queued.fetch_sub(t.len(), Ordering::AcqRel);
                        ws::encode(ws::OP_TEXT, t.as_bytes())
                    }
                    Some(Out::Pong(p)) => ws::encode(ws::OP_PONG, &p),
                    None => break,
                };
                if !write(&mut wr, &frame, &mut kill).await {
                    let code = *kill.borrow();
                    if let Some(code) = code {
                        close(&mut wr, code, close_reason(code)).await;
                    }
                    break;
                }
                last_sent = Instant::now();
            }
            _ = tokio::time::sleep_until(hb_at.into()) => {
                let text = {
                    let g = s.v1.lock();
                    let t = s.v1.now_str(&g);
                    g.hub.stream.heartbeat(&t)
                };
                if !write(&mut wr, &ws::encode(ws::OP_TEXT, text.as_bytes()), &mut kill).await {
                    break;
                }
                last_sent = Instant::now();
            }
            _ = kill.changed() => {
                let code = (*kill.borrow()).unwrap_or(close_code::GOING_AWAY);
                close(&mut wr, code, close_reason(code)).await;
                break;
            }
            code = end_rx.recv() => {
                match code {
                    Some(0) | None => {}
                    Some(c) => close(&mut wr, c, close_reason(c)).await,
                }
                break;
            }
        }
    }
    reader.abort();
}

// -------------------------------------------------------------------- sampler

/// Time between the sampler's rounds while somebody looks.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(2);
/// How long a reader waits for that round; then it reads what there is (a card that hangs).
const SAMPLE_WAIT: Duration = Duration::from_secs(1);

/// The sampler as its readers see it ([`fresh`]).
pub struct Sampling {
    /// The last tick had no round to do ([`round_due`]): the state may be old.
    resting: AtomicBool,
    ask: Notify,
    /// The end of the last round.
    done: watch::Sender<Option<Instant>>,
    slow_said: AtomicBool,
}

impl Default for Sampling {
    fn default() -> Sampling {
        Sampling {
            resting: AtomicBool::new(false),
            ask: Notify::new(),
            done: watch::channel(None).0,
            slow_said: AtomicBool::new(false),
        }
    }
}

fn recent(t: &Option<Instant>) -> bool {
    t.is_some_and(|t| t.elapsed() < SAMPLE_EVERY)
}

/// Brings the sampled state up to date before it is read, if the sampler rests: one round,
/// waited for at most [`SAMPLE_WAIT`]. Nothing to do while it runs.
pub async fn fresh(v1: &V1) {
    let s = &v1.sampling;
    if !s.resting.load(Ordering::Acquire) || recent(&s.done.borrow()) {
        return;
    }
    let mut done = s.done.subscribe();
    s.ask.notify_one();
    if tokio::time::timeout(SAMPLE_WAIT, done.wait_for(recent))
        .await
        .is_err()
        && !s.slow_said.swap(true, Ordering::Relaxed)
    {
        log("status: a sampling round takes more than 1 s, the state before it is served");
    }
}

/// [`fresh`] for the handlers on the blocking pool.
pub fn fresh_blocking(v1: &V1) {
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        rt.block_on(fresh(v1));
    }
}

/// Whether the sampler's round is due without a reader asking. With recorderd, each round asks
/// it for its status and lists the card's folders, so it is left out while nothing uses it: no
/// events client, no viewer, no download, no clip length to read. It still runs until the clock has a source and after
/// a clock jump (the round asks recorderd for GPS), and when the card goes or comes back (the
/// history keeps that). With cardv the times in the state are those of the rounds: always.
fn round_due(v1: &V1, sm: &Sampler) -> bool {
    if v1.rec.is_none() || sm.sd_mounted != Some(v1.dev.sd_mounted()) {
        return true;
    }
    if v1.live.viewers() > 0 || v1.downloads.load(Ordering::Relaxed) > 0 {
        return true;
    }
    // The reader of clip lengths goes by the card's state in the rounds.
    if v1.lengths.busy() {
        return true;
    }
    let g = v1.lock();
    g.hub.connections() > 0 || g.clock_check || !v1.time_valid(&g)
}

/// What the sampler remembers between rounds.
#[derive(Default)]
pub struct Sampler {
    rec_since: Option<String>,
    was_recording: Option<bool>,
    sd_free_reported: Option<u64>,
    sd_mounted: Option<bool>,
    known_clips: Option<HashSet<String>>,
    slow: Status,
    last_slow: Option<Instant>,
    protected_bytes: Option<u64>,
    /// When recorderd was last asked about the clock.
    clock_asked: Option<Instant>,
}

fn nv(v1: &V1, key: &str) -> Option<String> {
    v1.dev
        .nv_get(0, key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn resolution(v: &str) -> Option<(String, f64)> {
    // e.g. "3840x2160P30"
    let (res, fps) = v.split_once(['P', 'p'])?;
    Some((res.to_owned(), fps.parse().ok()?))
}

/// The slow-changing sections (nvconf reads run processes on the camera): every 10 s.
fn sample_slow(v1: &V1) -> Status {
    let res = nv(v1, "Camera.Menu.VideoRes").and_then(|r| resolution(&r));
    let codec = nv(v1, "Camera.Menu.EnCodingFormat").map(|c| c.to_ascii_lowercase());
    let rear_ok = nv(v1, "RearCamStatus").is_some_and(|v| v == "CONNECT");
    let front = CameraSection {
        state: Some("ok".into()),
        resolution: res.as_ref().map(|r| r.0.clone()),
        fps: res.as_ref().map(|r| r.1),
        codec: codec.clone(),
    };
    let rear = CameraSection {
        state: Some(if rear_ok { "ok" } else { "absent" }.into()),
        ..Default::default()
    };
    let mode = if nv(v1, "Camera.Menu.Timelapse").is_some_and(|v| v != "OFF") {
        "lapse"
    } else {
        "normal"
    };
    let audio = nv(v1, "Camera.Menu.ApkGetMic").map(|v| v == "ON");
    let wifi_mode = v1
        .dev
        .nv_get(1, "wireless.apstaswitch")
        .ok()
        .map(|m| if m.trim() == "STA" { "home" } else { "hotspot" }.to_owned());
    Status {
        cameras: Some(CamerasSection {
            front: Some(front),
            rear: Some(rear),
        }),
        recording: Some(RecordingSection {
            mode: Some(mode.into()),
            audio,
            ..Default::default()
        }),
        wifi: Some(WifiSection {
            mode: wifi_mode,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn dir_bytes(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

/// Event and Photo clips seen on the card (for `clip_saved`).
fn scan_saved(v1: &V1) -> HashSet<String> {
    let sd = v1.dev.sd_root();
    let mut out = HashSet::new();
    for cat in [Category::Event, Category::Photo] {
        for cam in [Camera::Front, Camera::Rear] {
            let dir = sd.join(cat.folder()).join(cam.folder());
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.filter_map(Result::ok) {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if let Ok(c) = ClipName::parse(&n) {
                        out.insert(format!("{}/{}", cat.folder(), c.base()));
                    }
                }
            }
        }
    }
    out
}

/// One sampling round (blocking: touches the SD card and nvconf). Returns the changed
/// sections and the events to emit.
pub fn sample(v1: &V1, sm: &mut Sampler) -> (Status, Vec<EventKind>) {
    let mut events = Vec::new();
    let refresh = sm
        .last_slow
        .is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
    if refresh {
        // With recorderd there is no cardv nvconf to read; its sections come below.
        sm.slow = if v1.rec.is_some() {
            Status::default()
        } else {
            sample_slow(v1)
        };
        sm.last_slow = Some(Instant::now());
    }
    let mut st = sm.slow.clone();
    let (rec, known) = v1.dev.recording();
    if sm.was_recording != Some(rec) {
        sm.rec_since = rec.then(|| {
            let g = v1.lock();
            v1.now_str(&g)
        });
        sm.was_recording = Some(rec);
    }
    let mut r = st.recording.take().unwrap_or_default();
    r.state = Some(
        match (known, rec) {
            (false, _) => "unknown",
            (true, true) => "recording",
            (true, false) => "stopped",
        }
        .into(),
    );
    r.since = sm.rec_since.clone();
    r.event_active = Some(v1.lock().mock.pending_moments() > 0);
    st.recording = Some(r);

    let sd = v1.dev.sd_root();
    let mounted = v1.dev.sd_mounted();
    let mut sds = SdSection {
        state: Some(if mounted { "ok" } else { "missing" }.into()),
        ..Default::default()
    };
    if mounted && let Ok((free, total)) = crate::sys::sd_free_bytes(sd) {
        let reported = match sm.sd_free_reported {
            Some(p) if p.abs_diff(free) < 64 << 20 => p,
            _ => free,
        };
        sm.sd_free_reported = Some(reported);
        sds.free_bytes = Some(reported);
        sds.total_bytes = Some(total);
        if refresh || sm.protected_bytes.is_none() {
            sm.protected_bytes = Some(
                [Camera::Front, Camera::Rear]
                    .iter()
                    .map(|c| dir_bytes(&sd.join("Event").join(c.folder())))
                    .sum(),
            );
        }
        sds.protected_bytes = sm.protected_bytes;
    }
    if v1.cfg.mock {
        let lat = v1.sd_latency_ms.load(Ordering::Relaxed);
        sds.write_latency_ms = Some(lat as f64);
        if lat > super::SD_LATENCY_LIMIT_MS {
            sds.state = Some("slow".into());
        }
    }
    if sm.sd_mounted == Some(true) && !mounted {
        events.push(EventKind::Storage {
            level: "critical".into(),
            reason: "card_removed".into(),
            free_bytes: None,
        });
    }
    sm.sd_mounted = Some(mounted);
    st.sd = Some(sds);

    let mut w = wifi_section(v1);
    if let Some(m) = st.wifi.take().and_then(|x| x.mode)
        && w.mode.as_deref() != Some("pairing")
    {
        w.mode = Some(m);
    }
    st.wifi = Some(w);

    if mounted {
        let now = scan_saved(v1);
        if let Some(old) = &sm.known_clips {
            let mut new: Vec<&String> = now.difference(old).collect();
            new.sort();
            for id in new {
                let cat = id.split('/').next().unwrap_or("").to_owned();
                events.push(EventKind::ClipSaved {
                    clip_id: id.clone(),
                    category: cat,
                });
            }
        }
        sm.known_clips = Some(now);
    }

    st.activity = Some(activity(v1));
    if v1.cfg.mock {
        st.thermal = Some(ThermalSection {
            step: Some(0),
            step_name: Some("normal".into()),
            soc_c: Some(52.0),
            actions: Some(Vec::new()),
            ..Default::default()
        });
    } else {
        let (soc, battery) = (soc_temp(), battery_temp());
        if soc.is_some() || battery.is_some() {
            st.thermal = Some(ThermalSection {
                soc_c: soc,
                battery_c: battery,
                ..Default::default()
            });
        }
    }
    if v1.has("update") {
        let g = v1.lock();
        st.update = Some(UpdateSection {
            state: Some(g.update.state.clone()),
            version: g.update.staged.as_ref().map(|s| s.0.clone()),
            progress_pct: g.update.progress_pct,
        });
    }
    // GPS (recorderd) may have set the clock, or found it right: at start, after a clock jump,
    // and every 30 s while nothing has set it.
    if v1.rec.is_some() {
        let ask = {
            let mut g = v1.lock();
            std::mem::take(&mut g.clock_check)
                || (!v1.time_valid(&g)
                    && sm
                        .clock_asked
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(30)))
        };
        if ask {
            sm.clock_asked = Some(Instant::now());
            v1.learn_gps_clock();
        }
    }
    // Whether `sd` comes from the recorder: camweb alone sees only that a card is mounted.
    let mut card_known = v1.rec.is_none();
    // What recorderd says of its recording; none while it does not answer.
    let mut recording = None;
    // recorderd's own sections (recording, cameras, sd, gps) replace what camweb sampled.
    if let Some(r) = &v1.rec
        && let Some((rs, heat_step)) = super::recorder::status(r)
    {
        st.apply(super::recorder::owned_sections(rs));
        card_known = true;
        recording = st.recording.as_ref().and_then(|r| r.state.clone());
        v1.lock().heat_step = heat_step;
        if super::recorder::HEAT_STEP_TO_CLIENTS {
            super::recorder::set_heat(st.thermal.get_or_insert_default(), heat_step);
        }
    }
    let stopped = recording.is_some_and(|r| r == "stopped" || r == "error");
    v1.rec_stopped.store(stopped, Ordering::Relaxed);
    // Mock overrides (POST /api/v1/debug/state) win.
    st.apply(v1.lock().mock.overrides.clone());
    // A recorderd that does not answer leaves the last state: it may be the card it waits for.
    if card_known && let Some(state) = st.sd.as_ref().and_then(|sd| sd.state.as_deref()) {
        // recorderd's `slow` is about its last writes, and stays when it stops writing.
        v1.lengths.card_state(if stopped && state == "slow" {
            "ok"
        } else {
            state
        });
    }
    (st, events)
}

/// SoC temperature: the kernel's thermal zone if there is one, else the SigmaStar driver's
/// `TEMP_R` (`Temperature 83`, °C; the A800S kernel has no thermal class).
pub(crate) fn soc_temp() -> Option<f64> {
    if let Ok(s) = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp") {
        let v: f64 = s.trim().parse().ok()?;
        return Some(if v > 1000.0 { v / 1000.0 } else { v });
    }
    parse_celsius(&std::fs::read_to_string("/sys/class/mstar/msys/TEMP_R").ok()?)
}

/// Battery temperature from the ip6303 PMIC's NTC input (°C), when camweb may read it (the
/// node is root-only on the Phase 1 image; see docs/CAMERA-ISSUES.md).
pub(crate) fn battery_temp() -> Option<f64> {
    parse_celsius(
        &std::fs::read_to_string(
            "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC",
        )
        .ok()?,
    )
}

/// The last number in `text` as °C, if it is a plausible temperature (`"Temperature 83"`, `"47"`).
pub fn parse_celsius(text: &str) -> Option<f64> {
    let v: f64 = text
        .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .rfind(|t| !t.is_empty())?
        .parse()
        .ok()?;
    (-40.0..=150.0).contains(&v).then_some(v)
}

pub fn activity(v1: &V1) -> ActivitySection {
    ActivitySection {
        live_viewers: Some(v1.live.viewers() as u32),
        downloads: Some(v1.downloads.load(Ordering::Relaxed) as u32),
        downloads_throttled: Some(v1.paused.load(Ordering::Relaxed) > 0),
        event_clients: Some(v1.lock().hub.connections() as u32),
    }
}

/// Pushes the `activity` section now (connections, viewers or downloads changed).
pub fn update_activity(v1: &V1) {
    let a = activity(v1);
    v1.set_status(Status {
        activity: Some(a),
        ..Default::default()
    });
}

/// Starts the 1 s ticker (windows, display file, clock watch) and the 2 s sampler. The ticker
/// always runs: pairing and sign-in windows close on time with nobody connected.
pub fn start(state: Arc<AppState>) {
    super::performance::start(&state.v1);
    let s = state.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(1));
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut n: u64 = 0;
        loop {
            iv.tick().await;
            s.v1.tick();
            n += 1;
            if n.is_multiple_of(300) {
                let st = s.clone();
                let _ = tokio::task::spawn_blocking(move || st.v1.flush_last_seen()).await;
            }
        }
    });
    tokio::spawn(async move {
        let sampler = Arc::new(std::sync::Mutex::new(Sampler::default()));
        let mut iv = tokio::time::interval(SAMPLE_EVERY);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let asked = tokio::select! {
                _ = iv.tick() => false,
                _ = state.v1.sampling.ask.notified() => true,
            };
            let sampling = &state.v1.sampling;
            if asked {
                if recent(&sampling.done.borrow()) {
                    continue;
                }
            } else if !round_due(
                &state.v1,
                &sampler.lock().unwrap_or_else(|e| e.into_inner()),
            ) {
                sampling.resting.store(true, Ordering::Release);
                // It may start again unseen: a clip counts as growing until a round says better.
                state.v1.rec_stopped.store(false, Ordering::Relaxed);
                continue;
            }
            let st = state.clone();
            let sm = sampler.clone();
            let res = tokio::task::spawn_blocking(move || {
                let mut sm = sm.lock().unwrap_or_else(|e| e.into_inner());
                sample(&st.v1, &mut sm)
            })
            .await;
            if let Ok((status, events)) = res {
                state.v1.set_status(status);
                for e in events {
                    state.v1.emit(e);
                }
                sampling.done.send_replace(Some(Instant::now()));
                if !asked {
                    // Only now: until here the state was the old one.
                    sampling.resting.store(false, Ordering::Release);
                }
            }
        }
    });
}

#[cfg(test)]
mod camera_readings {
    #[test]
    fn celsius_from_the_camera_nodes() {
        assert_eq!(super::parse_celsius("Temperature 83\n"), Some(83.0));
        assert_eq!(super::parse_celsius("47\n"), Some(47.0));
        assert_eq!(super::parse_celsius("garbage"), None);
        assert_eq!(super::parse_celsius("Temperature 9999"), None);
    }

    #[test]
    fn rec_status_with_trailing_nul() {
        use crate::device::real::rec_status_on;
        assert!(rec_status_on(b"1\0"));
        assert!(rec_status_on(b"1\n"));
        assert!(!rec_status_on(b"0\0"));
        assert!(!rec_status_on(b""));
    }
}
