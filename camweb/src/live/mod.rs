//! Live view: RTSP from the camera is remuxed into fragmented MP4 and
//! streamed to the browser over one HTTP response as a sequence of messages
//! `[kind u8][len u32 BE][payload]`:
//!
//! - kind 1: JSON metadata `{"codec":"avc1.640033","format":"h264","height":..,"width":..}`
//! - kind 2: MP4 init segment (ftyp+moov)
//! - kind 3: MP4 media fragment (moof+mdat), one non-key access unit
//! - kind 4: JSON error, the v1 error object `{"error":{"code","message"}}`
//! - kind 5: MP4 media fragment for a key frame (lets clients resync)

pub mod depack;
pub mod fmp4;
pub mod h26x;
pub mod recorderd;
pub mod rtsp;
pub mod rtspfake;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper::StatusCode;
use hyper::body::Bytes;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};

use self::depack::AccessUnit;
use self::fmp4::{FMP4_TIMESCALE, ParamSets, fragment, init_segment, video_info_for};
use self::h26x::Codec;
use self::rtsp::{AuSink, RtspStream, run_rtsp};
use crate::device::Device;
use crate::httputil::{Body, Resp, go_json, response, set_static};
use crate::logx::log;

pub const LIVE_META: u8 = 1;
pub const LIVE_INIT: u8 = 2;
pub const LIVE_FRAG: u8 = 3;
pub const LIVE_ERROR: u8 = 4;
pub const LIVE_KEY_FRAG: u8 = 5;

/// Delay before the camera's RTSP streamer is turned off after the last
/// viewer leaves.
pub const RTSP_OFF_DELAY: Duration = Duration::from_secs(20);

struct ManagerInner {
    viewers: usize,
    /// Bumped on every acquire; a pending off-timer only fires if unchanged.
    generation: u64,
}

/// Limits concurrent viewers and turns the camera's RTSP streamer on while
/// someone watches (`rtsp 1`) and off 20 s after the last viewer leaves
/// (`rtsp 0`).
pub struct LiveManager {
    dev: Arc<dyn Device>,
    /// Send "rtsp 1"/"rtsp 0" to cardv.
    control: bool,
    max_viewers: usize,
    off_delay: Duration,
    /// recorderd's socket: relay its live frames instead of cardv's RTSP stream.
    recorderd: Option<std::path::PathBuf>,
    inner: Mutex<ManagerInner>,
}

pub const ERR_TOO_MANY_VIEWERS: &str = "too many live viewers";

/// Holds one viewer slot; dropping it releases the slot.
pub struct ViewerGuard {
    mgr: Arc<LiveManager>,
}

impl LiveManager {
    pub fn new(dev: Arc<dyn Device>, control: bool, max_viewers: usize) -> Arc<LiveManager> {
        Self::with_off_delay(dev, control, max_viewers, RTSP_OFF_DELAY)
    }

    pub fn with_off_delay(
        dev: Arc<dyn Device>,
        control: bool,
        max_viewers: usize,
        off_delay: Duration,
    ) -> Arc<LiveManager> {
        Arc::new(LiveManager {
            dev,
            control,
            max_viewers,
            off_delay,
            recorderd: None,
            inner: Mutex::new(ManagerInner {
                viewers: 0,
                generation: 0,
            }),
        })
    }

    /// Live view from recorderd's socket (`-recorderd-live`): no RTSP streamer to switch.
    pub fn from_recorderd(
        dev: Arc<dyn Device>,
        max_viewers: usize,
        socket: std::path::PathBuf,
    ) -> Arc<LiveManager> {
        Arc::new(LiveManager {
            dev,
            control: false,
            max_viewers,
            off_delay: RTSP_OFF_DELAY,
            recorderd: Some(socket),
            inner: Mutex::new(ManagerInner {
                viewers: 0,
                generation: 0,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ManagerInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn viewers(&self) -> usize {
        self.lock().viewers
    }

    pub fn acquire(self: &Arc<Self>) -> Result<ViewerGuard, &'static str> {
        let mut g = self.lock();
        if g.viewers >= self.max_viewers {
            return Err(ERR_TOO_MANY_VIEWERS);
        }
        g.generation += 1; // cancels a pending off-timer
        if g.viewers == 0
            && self.control
            && let Err(e) = self.dev.fifo("rtsp 1")
        {
            log(&format!("live: enabling rtsp: {e}"));
        }
        g.viewers += 1;
        Ok(ViewerGuard { mgr: self.clone() })
    }

    fn release(self: &Arc<Self>) {
        let mut g = self.lock();
        g.viewers -= 1;
        if g.viewers == 0 && self.control {
            let generation = g.generation;
            let mgr = self.clone();
            let off = async move {
                tokio::time::sleep(mgr.off_delay).await;
                let g = mgr.lock();
                if g.viewers == 0 && g.generation == generation {
                    let _ = mgr.dev.fifo("rtsp 0");
                }
            };
            match tokio::runtime::Handle::try_current() {
                Ok(h) => {
                    h.spawn(off);
                }
                Err(_) => {
                    // Outside a runtime (should not happen): turn off at once.
                    let _ = self.dev.fifo("rtsp 0");
                }
            }
        }
    }
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.mgr.release();
    }
}

#[derive(Serialize)]
struct Meta<'a> {
    codec: &'a str,
    format: &'a str,
    height: i64,
    width: i64,
}

/// Frames one live message.
pub fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(5 + payload.len());
    b.push(kind);
    b.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    b.extend_from_slice(payload);
    b
}

/// Converts access units into fMP4 messages: metadata and init segment on
/// the first key frame and whenever the parameter sets change, then one
/// fragment per access unit on a monotonic timeline.
pub struct LiveMuxer {
    pub codec: Codec,
    ps: ParamSets,
    started: bool,
    seq: u32,
    dts: u64,
    last_ts: u32,
    last_dur: u32,
}

impl LiveMuxer {
    pub fn new(codec: Codec) -> LiveMuxer {
        LiveMuxer {
            codec,
            ps: ParamSets::default(),
            started: false,
            seq: 0,
            dts: 0,
            last_ts: 0,
            last_dur: 0,
        }
    }

    /// Returns the (kind, payload) messages for one access unit.
    pub fn handle(&mut self, au: &AccessUnit, ps: &ParamSets) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        if au.key && (!self.started || !ps.same(&self.ps)) {
            let Ok(vi) = video_info_for(self.codec, ps) else {
                return out; // wait for usable parameter sets
            };
            let meta = Meta {
                codec: &vi.codec,
                format: self.codec.as_str(),
                height: vi.height,
                width: vi.width,
            };
            let mut meta = go_json(&meta);
            meta.pop(); // json.Marshal: no trailing newline
            out.push((LIVE_META, meta));
            out.push((LIVE_INIT, init_segment(self.codec, ps, &vi)));
            self.ps = ps.clone();
            self.started = true;
            self.dts = 0;
            self.last_ts = au.ts;
            self.seq = 1;
            if self.last_dur == 0 {
                self.last_dur = 3000;
            }
        }
        if !self.started {
            return out;
        }
        let mut delta = au.ts.wrapping_sub(self.last_ts);
        if (delta as i32) < 0 || delta > 2 * FMP4_TIMESCALE {
            delta = self.last_dur; // discontinuity: keep the timeline monotonic
        }
        if delta > 0 {
            self.last_dur = delta;
        }
        self.dts += u64::from(delta);
        self.last_ts = au.ts;
        let frag = fragment(
            self.seq,
            self.dts,
            self.last_dur,
            au.key,
            self.codec,
            &au.nals,
        );
        self.seq = self.seq.wrapping_add(1);
        out.push((if au.key { LIVE_KEY_FRAG } else { LIVE_FRAG }, frag));
        out
    }
}

/// Why the server ended a stream (API.md §7), sent as a kind 4 v1 error object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Heat,
    SlowClient,
    SessionLimit,
    Revoked,
    /// The rear camera left the cable: its stream goes on, with a dark frame at full rate.
    CameraLost,
}

impl StopReason {
    pub fn code(self) -> &'static str {
        match self {
            StopReason::Heat => "heat",
            StopReason::SlowClient => "slow_client",
            StopReason::SessionLimit => "session_limit",
            StopReason::Revoked => "revoked",
            StopReason::CameraLost => "camera_unavailable",
        }
    }

    fn message(self) -> &'static str {
        match self {
            StopReason::Heat => "live view stopped: the camera is too hot",
            StopReason::SlowClient => "live view stopped: the client stopped reading",
            StopReason::SessionLimit => {
                "live view stopped after 10 minutes; reconnect if still visible"
            }
            StopReason::Revoked => "the key was revoked",
            StopReason::CameraLost => "the rear camera is not connected",
        }
    }
}

/// A kind 4 payload: the §2.3 error object.
pub fn error_payload(code: &str, message: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({"error": {"code": code, "message": message}}))
        .unwrap_or_default()
}

/// Stop rules of one v1 stream.
pub struct LiveCtl {
    /// Becomes true when the client's key is revoked.
    pub cancel: watch::Receiver<bool>,
    /// Asked every 2 s: what in the camera's status ends the stream now (heat, a lost camera).
    pub check: Arc<dyn Fn() -> Option<StopReason> + Send + Sync>,
    /// Session limit (10 minutes).
    pub limit: Duration,
    /// A client that does not read for this long is dropped.
    pub write_timeout: Duration,
}

/// Session limit of a live stream.
pub const SESSION_LIMIT: Duration = Duration::from_secs(600);
/// Slow-client limit.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolves when a stop rule fires, recording which.
async fn stop_rule(mut ctl: LiveCtl, reason: Arc<Mutex<Option<StopReason>>>) {
    let deadline = tokio::time::Instant::now() + ctl.limit;
    let mut check = tokio::time::interval(Duration::from_secs(2));
    let r = loop {
        tokio::select! {
            ch = ctl.cancel.changed() => {
                if ch.is_err() || *ctl.cancel.borrow() { break StopReason::Revoked; }
            }
            _ = tokio::time::sleep_until(deadline) => break StopReason::SessionLimit,
            _ = check.tick() => if let Some(r) = (ctl.check)() { break r; },
        }
    };
    *reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
}

/// Feeds muxer output into the response channel.
struct LiveSink<'a> {
    mux: LiveMuxer,
    tx: &'a mpsc::Sender<Bytes>,
    started: &'a mut Option<oneshot::Sender<Result<(), String>>>,
    wrote: &'a mut bool,
    write_timeout: Duration,
    slow: &'a mut bool,
}

impl AuSink for LiveSink<'_> {
    fn on_stream(&mut self, st: &RtspStream) {
        self.mux.codec = st.codec;
    }

    async fn on_au(&mut self, au: AccessUnit, ps: &ParamSets) -> Result<(), String> {
        for (kind, payload) in self.mux.handle(&au, ps) {
            if let Some(s) = self.started.take() {
                let _ = s.send(Ok(()));
            }
            *self.wrote = true;
            match tokio::time::timeout(
                self.write_timeout,
                self.tx.send(Bytes::from(frame(kind, &payload))),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err("client went away".into()),
                Err(_) => {
                    *self.slow = true;
                    return Err("slow client".into());
                }
            }
        }
        Ok(())
    }
}

/// Runs the RTSP session(s) for one viewer: up to 4 attempts, 1 s apart, until the first
/// data is sent; after that a failure ends the stream with a kind 4 error and the client
/// reconnects. The stop rules end it with a kind 4 error naming the rule.
async fn live_task(
    url: String,
    cam: &'static str,
    tx: mpsc::Sender<Bytes>,
    started: oneshot::Sender<Result<(), String>>,
    guard: ViewerGuard,
    ctl: LiveCtl,
) {
    let mut started = Some(started);
    let mut wrote = false;
    let mut slow = false;
    let mut last_err: Option<String> = None;
    let write_timeout = ctl.write_timeout;
    let reason = Arc::new(Mutex::new(None));
    let stop = stop_rule(ctl, reason.clone());
    tokio::pin!(stop);
    let stopped = |r: &Arc<Mutex<Option<StopReason>>>| *r.lock().unwrap_or_else(|e| e.into_inner());
    for attempt in 0..4 {
        if tx.is_closed() || stopped(&reason).is_some() {
            break;
        }
        if attempt > 0 {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = tx.closed() => break,
                _ = &mut stop => break,
            }
        }
        let mut sink = LiveSink {
            mux: LiveMuxer::new(Codec::H264),
            tx: &tx,
            started: &mut started,
            wrote: &mut wrote,
            write_timeout,
            slow: &mut slow,
        };
        let cancel = async {
            tokio::select! {
                _ = tx.closed() => {}
                _ = &mut stop => {}
            }
        };
        last_err = run_rtsp(&url, cancel, &mut sink).await.err();
        if last_err.is_none() || wrote || slow {
            break; // stream ended after delivering data; let the client reconnect
        }
    }
    let reason = stopped(&reason).or(slow.then_some(StopReason::SlowClient));
    match reason {
        Some(StopReason::SlowClient) => {
            log(&format!("live {cam}: client stopped reading"));
        }
        Some(r) => {
            if let Some(s) = started.take() {
                let _ = s.send(Err(r.code().into()));
            } else {
                let msg = frame(LIVE_ERROR, &error_payload(r.code(), r.message()));
                let _ = tokio::time::timeout(write_timeout, tx.send(Bytes::from(msg))).await;
            }
        }
        None => {
            if let Some(e) = last_err
                && !tx.is_closed()
            {
                log(&format!("live {cam}: {e}"));
                if wrote {
                    let msg = frame(LIVE_ERROR, &error_payload("unavailable", &e));
                    let _ = tokio::time::timeout(write_timeout, tx.send(Bytes::from(msg))).await;
                } else if let Some(s) = started.take() {
                    let _ = s.send(Err(e));
                }
            }
        }
    }
    drop(guard);
}

/// Relays recorderd's live frames for one viewer. Before the first frame a failure is the
/// request's error; after it the stream ends with a kind 4 error and the client reconnects.
/// The stop rules end it as for RTSP.
async fn recorderd_task(
    socket: std::path::PathBuf,
    cam: &'static str,
    tx: mpsc::Sender<Bytes>,
    started: oneshot::Sender<Result<(), String>>,
    guard: ViewerGuard,
    ctl: LiveCtl,
) {
    let mut started = Some(started);
    let write_timeout = ctl.write_timeout;
    let reason = Arc::new(Mutex::new(None));
    let stop = stop_rule(ctl, reason.clone());
    tokio::pin!(stop);
    let relay = async {
        let mut s = recorderd::open_live(&socket, cam).await?;
        loop {
            let (kind, payload) = match recorderd::read_frame(&mut s).await {
                Ok(Some(f)) => f,
                Ok(None) => return Err("recorderd ended the stream".to_string()),
                Err(e) => return Err(format!("recorderd: {e}")),
            };
            if kind == LIVE_ERROR {
                return Err(recorderd::error_message(&payload));
            }
            if !(LIVE_META..=LIVE_KEY_FRAG).contains(&kind) {
                continue;
            }
            if let Some(s) = started.take() {
                let _ = s.send(Ok(()));
            }
            match tokio::time::timeout(write_timeout, tx.send(Bytes::from(frame(kind, &payload))))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Ok(()),
                Err(_) => return Err("slow client".to_string()),
            }
        }
    };
    let result = tokio::select! {
        r = relay => r,
        _ = &mut stop => Ok(()),
        _ = tx.closed() => Ok(()),
    };
    let stopped = *reason.lock().unwrap_or_else(|e| e.into_inner());
    let (code, message) = match (stopped, &result) {
        (Some(r), _) => (r.code(), r.message().to_string()),
        (None, Err(e)) if e == "slow client" => {
            log(&format!("live {cam}: client stopped reading"));
            drop(guard);
            return;
        }
        (None, Err(e)) => ("unavailable", e.clone()),
        (None, Ok(())) => {
            drop(guard);
            return;
        }
    };
    if let Some(s) = started.take() {
        let _ = s.send(Err(if stopped.is_some() {
            code.into()
        } else {
            message
        }));
    } else if !tx.is_closed() {
        log(&format!("live {cam}: {message}"));
        let msg = frame(LIVE_ERROR, &error_payload(code, &message));
        let _ = tokio::time::timeout(write_timeout, tx.send(Bytes::from(msg))).await;
    }
    drop(guard);
}

/// Why a stream could not start.
#[derive(Debug)]
pub enum LiveError {
    TooManyViewers,
    /// The upstream stream failed before any data (or a stop rule fired first).
    Unavailable(String),
}

/// `GET /api/v1/live/{camera}`: starts a viewer and returns the streaming response once the
/// first message is ready.
pub async fn handle_live(
    live: Arc<LiveManager>,
    dev: Arc<dyn Device>,
    cam: &str,
    ctl: LiveCtl,
) -> Result<Resp, LiveError> {
    let cam: &'static str = if cam == "rear" { "rear" } else { "front" };
    let guard = live.acquire().map_err(|_| LiveError::TooManyViewers)?;
    let (tx, rx) = mpsc::channel::<Bytes>(8);
    let (started_tx, started_rx) = oneshot::channel();
    match live.recorderd.clone() {
        Some(socket) => {
            tokio::spawn(recorderd_task(socket, cam, tx, started_tx, guard, ctl));
        }
        None => {
            let url = dev.rtsp_url(cam);
            tokio::spawn(live_task(url, cam, tx, started_tx, guard, ctl));
        }
    }
    match started_rx.await {
        Ok(Ok(())) => {
            let mut h = hyper::HeaderMap::new();
            set_static(&mut h, "content-type", "application/octet-stream");
            set_static(&mut h, "cache-control", "no-store");
            set_static(&mut h, "x-accel-buffering", "no");
            Ok(response(StatusCode::OK, h, Body::Chan(rx)))
        }
        Ok(Err(e)) => Err(LiveError::Unavailable(e)),
        Err(_) => Err(LiveError::Unavailable("live stream unavailable".into())),
    }
}
