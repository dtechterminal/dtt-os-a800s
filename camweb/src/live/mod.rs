//! Live view: RTSP from the camera is remuxed into fragmented MP4 and
//! streamed to the browser over one HTTP response as a sequence of messages
//! `[kind u8][len u32 BE][payload]`:
//!
//! - kind 1: JSON metadata `{"codec":"avc1.640033","format":"h264","height":..,"width":..}`
//! - kind 2: MP4 init segment (ftyp+moov)
//! - kind 3: MP4 media fragment (moof+mdat), one non-key access unit
//! - kind 4: JSON error `{"error":"..."}`
//! - kind 5: MP4 media fragment for a key frame (lets clients resync)

pub mod depack;
pub mod fmp4;
pub mod h26x;
pub mod rtsp;
pub mod rtspfake;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper::StatusCode;
use hyper::body::Bytes;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

use self::depack::AccessUnit;
use self::fmp4::{FMP4_TIMESCALE, ParamSets, fragment, init_segment, video_info_for};
use self::h26x::Codec;
use self::rtsp::{AuSink, RtspStream, run_rtsp};
use crate::device::Device;
use crate::httputil::{Body, Resp, go_json, http_error, response, set_static};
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

/// Feeds muxer output into the response channel.
struct LiveSink<'a> {
    mux: LiveMuxer,
    tx: &'a mpsc::Sender<Bytes>,
    started: &'a mut Option<oneshot::Sender<Result<(), String>>>,
    wrote: &'a mut bool,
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
            if self
                .tx
                .send(Bytes::from(frame(kind, &payload)))
                .await
                .is_err()
            {
                return Err("client went away".into());
            }
        }
        Ok(())
    }
}

/// Runs the RTSP session(s) for one viewer: up to 4 attempts, 1 s apart,
/// until the first data is sent; after that a failure ends the stream with
/// an error message (kind 4) and the client reconnects.
async fn live_task(
    url: String,
    cam: &'static str,
    tx: mpsc::Sender<Bytes>,
    started: oneshot::Sender<Result<(), String>>,
    guard: ViewerGuard,
) {
    let mut started = Some(started);
    let mut wrote = false;
    let mut last_err: Option<String> = None;
    for attempt in 0..4 {
        if tx.is_closed() {
            break;
        }
        if attempt > 0 {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = tx.closed() => break,
            }
        }
        let mut sink = LiveSink {
            mux: LiveMuxer::new(Codec::H264),
            tx: &tx,
            started: &mut started,
            wrote: &mut wrote,
        };
        last_err = run_rtsp(&url, tx.closed(), &mut sink).await.err();
        if last_err.is_none() || wrote {
            break; // stream ended after delivering data; let the client reconnect
        }
    }
    if let Some(e) = last_err
        && !tx.is_closed()
    {
        log(&format!("live {cam}: {e}"));
        if wrote {
            let mut m = std::collections::BTreeMap::new();
            m.insert("error", e.as_str());
            let mut msg = go_json(&m);
            msg.pop();
            let _ = tx.send(Bytes::from(frame(LIVE_ERROR, &msg))).await;
        } else if let Some(s) = started.take() {
            let _ = s.send(Err(e));
        }
    }
    drop(guard);
}

/// `GET /api/live?cam=front|rear`.
pub async fn handle_live(live: Arc<LiveManager>, dev: Arc<dyn Device>, cam: &str) -> Resp {
    let cam: &'static str = if cam == "rear" { "rear" } else { "front" };
    let guard = match live.acquire() {
        Ok(g) => g,
        Err(e) => return http_error(StatusCode::SERVICE_UNAVAILABLE, e),
    };
    let url = dev.rtsp_url(cam);
    let (tx, rx) = mpsc::channel::<Bytes>(8);
    let (started_tx, started_rx) = oneshot::channel();
    tokio::spawn(live_task(url, cam, tx, started_tx, guard));
    match started_rx.await {
        Ok(Ok(())) => {
            let mut h = hyper::HeaderMap::new();
            set_static(&mut h, "content-type", "application/octet-stream");
            set_static(&mut h, "cache-control", "no-store");
            set_static(&mut h, "x-accel-buffering", "no");
            response(StatusCode::OK, h, Body::Chan(rx))
        }
        Ok(Err(e)) => http_error(
            StatusCode::BAD_GATEWAY,
            &format!("live stream unavailable: {e}"),
        ),
        Err(_) => http_error(StatusCode::BAD_GATEWAY, "live stream unavailable"),
    }
}
