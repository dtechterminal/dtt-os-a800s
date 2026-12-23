//! Live view source (API.md §7): one stream of each camera, repackaged and never re-encoded,
//! fanned out to at most [`MAX_SUBSCRIBERS`] socket subscribers. The stream is the front's
//! low-resolution stream, and the rear's low-resolution stream if the backend has one, else
//! its main stream ([`live_stream`], API.md Q7).
//!
//! **Who publishes.** The thread that feeds the camera's live stream ([`LiveFeed`]): right
//! after it took the access unit from the encoder, before it offers it to the engine queue
//! ([`crate::runner`]). A viewer's delay is that thread's wake-up. What the engine is busy
//! with (a fragment, a command, an activity-log sync) and what its full queue drops (the
//! low-resolution stream first) no longer reach the live picture. The hub is made before the
//! engine, because the feeds start right after the bring-up.
//!
//! **Locks.** Each camera has its own state behind its own lock, so the two cameras' feeds
//! never meet. A feed does not wait for its camera's lock either: where a viewer joining (or
//! the engine ending the streams) holds it, the converted access unit waits in the feed and
//! goes first with the next one, in order. Only with [`MAX_WAITING`] of them waiting does the
//! feed wait for the lock. A viewer holds the lock to copy at most [`MAX_GOP`] references and
//! puts nothing into a channel under it. `std`'s mutex has no priority inheritance: this way
//! a feed thread, which also drains a recorded stream, is not held by a viewer's thread.
//!
//! The hub keeps the access units since the last key frame, so a new viewer starts at once
//! (from that key frame) instead of waiting up to a GOP. Each subscriber builds its own
//! fragments (one access unit per `moof`+`mdat`, sequence numbers from 1 and decode times
//! from 0 after every init segment), so viewers are independent. A subscriber whose queue is
//! full is dropped and gets a kind 4 `slow_client` frame.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use dtt_core::media::Camera;
use serde_json::{Value, json};

use crate::clip::key_params;
use crate::h265::{ParamSets, SpsInfo};
use crate::hal::{AccessUnit, StreamId, StreamInfo, StreamKind};
use crate::mp4::write::{
    HevcEntry, Run, Sample, TrackParts, TrackSpec, fragment_parts, init_segment,
};
use crate::nalus::SampleBytes;

/// Live subscribers per camera (camweb allows 2 viewers in total; the margin covers a viewer
/// reconnecting before its old stream is torn down).
pub const MAX_SUBSCRIBERS: usize = 4;
/// Queue per subscriber, in access units (about 4 s at 30 fps).
pub const QUEUE: usize = 128;
/// Longest GOP kept for fast start.
pub const MAX_GOP: usize = 300;
/// A camera whose newest access unit is older than this has no current picture for a viewer
/// that joins now ([`LiveHub::subscribe`]).
pub const STALE: Duration = Duration::from_secs(2);
/// Converted access units a feed keeps while its camera's lock is held, before it waits for
/// the lock (about a quarter of a second of video; a holder is done in microseconds).
pub const MAX_WAITING: usize = 8;

/// The stream live view shows of `camera`, among the streams the backend has: the
/// low-resolution one; for the rear, its main stream where it has no low-resolution one
/// (API.md Q7). `None`: no live view of that camera.
pub fn live_stream(camera: Camera, streams: &[StreamId]) -> Option<StreamId> {
    let has = |kind| {
        let s = StreamId { camera, kind };
        streams.contains(&s).then_some(s)
    };
    match camera {
        Camera::Front => has(StreamKind::Low),
        Camera::Rear => has(StreamKind::Low).or_else(|| has(StreamKind::Main)),
    }
}

/// The parameter sets of a stream and what its SPS says.
pub type Params = (ParamSets, SpsInfo);

/// One access unit for live view: an `hvc1` sample.
#[derive(Debug)]
pub struct LiveAu {
    /// Time.
    pub pts_us: u64,
    /// Key frame.
    pub key: bool,
    /// MP4 sample bytes (length-prefixed NALs, no parameter sets), in the buffer a clip of
    /// the same stream is written from.
    pub sample: SampleBytes,
}

/// What a subscriber receives.
#[derive(Debug, Clone)]
pub enum LiveMsg {
    /// New parameter sets: send meta (kind 1) and init (kind 2).
    Init(Arc<Params>, f64),
    /// One access unit.
    Au(Arc<LiveAu>),
    /// The stream ends (kind 4 with this code).
    End(&'static str),
}

/// What one camera's viewers get, behind the camera's lock.
struct State {
    params: Option<Arc<Params>>,
    fps: f64,
    gop: Vec<Arc<LiveAu>>,
    /// When the newest access unit came.
    last: Option<Instant>,
    subs: Vec<(SyncSender<LiveMsg>, Arc<AtomicBool>)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            params: None,
            fps: 0.0,
            gop: Vec::new(),
            last: None,
            // Never more: a viewer joining allocates nothing under the lock.
            subs: Vec::with_capacity(MAX_SUBSCRIBERS),
        }
    }
}

impl State {
    /// One access unit into the cache and to every viewer. Nothing blocks: a viewer whose
    /// queue is full is dropped.
    fn deliver(&mut self, cam: &Cam, au: Arc<LiveAu>, params: Option<Params>, fps: f64) {
        self.fps = fps;
        self.last = Some(Instant::now());
        let mut init = None;
        if au.key {
            if let Some(p) = params
                && self.params.as_ref().is_none_or(|old| old.0 != p.0)
            {
                let p = Arc::new(p);
                self.params = Some(p.clone());
                init = Some(LiveMsg::Init(p, fps));
            }
            self.gop.clear();
        }
        if self.params.is_none() {
            return; // nothing decodable before the first key frame with parameter sets
        }
        if self.gop.len() < MAX_GOP {
            self.gop.push(au.clone());
        }
        let mut slow = 0;
        self.subs.retain(|(tx, alive)| {
            if !alive.load(Ordering::Relaxed) {
                return false;
            }
            let sent = match &init {
                Some(i) => tx.try_send(i.clone()),
                None => Ok(()),
            }
            .and_then(|()| tx.try_send(LiveMsg::Au(au.clone())));
            match sent {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    // Dropping the sender ends the subscriber's loop with slow_client.
                    slow += 1;
                    false
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        cam.published.fetch_add(1, Ordering::Relaxed);
        cam.slow_viewers.fetch_add(slow, Ordering::Relaxed);
        cam.viewers.store(self.subs.len(), Ordering::Relaxed);
    }
}

/// One camera: its viewers' state and what its feed counted (status `pipeline.live`).
#[derive(Default)]
struct Cam {
    state: Mutex<State>,
    /// The stream a feed publishes: 0 none, 1 low-resolution, 2 main.
    stream: AtomicU8,
    /// Access units the feed converted.
    access_units: AtomicU64,
    /// Of those, the ones that went to the cache and the viewers.
    published: AtomicU64,
    /// Publishes that found the lock held: the access unit went with the next one.
    deferred: AtomicU64,
    /// Times the feed waited for the lock, [`MAX_WAITING`] access units waiting.
    waited: AtomicU64,
    /// Viewers at the last publish or subscription.
    viewers: AtomicUsize,
    /// Viewers dropped with a full queue.
    slow_viewers: AtomicU64,
    /// What converting and publishing took the feed thread: in total, and the longest.
    work_us: AtomicU64,
    max_work_us: AtomicU64,
}

/// A subscription; dropping it frees the slot.
pub struct LiveSub {
    /// What the hub held when the viewer joined (the parameter sets and the GOP so far):
    /// read before anything from the channel.
    start: std::vec::IntoIter<LiveMsg>,
    rx: Receiver<LiveMsg>,
    alive: Arc<AtomicBool>,
}

impl LiveSub {
    /// The next message, waiting up to `timeout` for the feed. `Disconnected`: the hub
    /// dropped this viewer (its queue was full).
    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<LiveMsg, RecvTimeoutError> {
        match self.start.next() {
            Some(m) => Ok(m),
            None => self.rx.recv_timeout(timeout),
        }
    }

    /// The next message if one is there.
    pub fn try_recv(&mut self) -> Result<LiveMsg, TryRecvError> {
        match self.start.next() {
            Some(m) => Ok(m),
            None => self.rx.try_recv(),
        }
    }
}

impl Drop for LiveSub {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

/// The hub.
#[derive(Default)]
pub struct LiveHub {
    /// Front, rear.
    cams: [Cam; 2],
}

impl LiveHub {
    /// New hub.
    pub fn new() -> Self {
        Self::default()
    }

    fn cam(&self, camera: Camera) -> &Cam {
        &self.cams[usize::from(camera == Camera::Rear)]
    }

    /// Publishes one access unit of a camera's live stream, waiting for the camera's lock.
    /// The feed threads publish through a [`LiveFeed`], which does not wait.
    pub fn publish(&self, camera: Camera, au: LiveAu, params: Option<Params>, fps: f64) {
        let cam = self.cam(camera);
        let mut state = cam.state.lock().expect("live lock");
        state.deliver(cam, Arc::new(au), params, fps);
    }

    /// Subscribes to a camera. `None` when the subscriber limit is reached. The viewer
    /// starts with the parameter sets and the GOP so far, if the hub has them. If the
    /// stream has stood still for [`STALE`], the cache is from before that and not the
    /// picture of now: it is dropped, and the next key frame brings the parameter sets to
    /// every viewer again.
    pub fn subscribe(&self, camera: Camera) -> Option<LiveSub> {
        let cam = self.cam(camera);
        // Made before the lock is taken: under it only references are copied.
        let (tx, rx) = mpsc::sync_channel(QUEUE + MAX_GOP);
        let alive = Arc::new(AtomicBool::new(true));
        let mut start = Vec::with_capacity(MAX_GOP + 1);
        {
            let mut state = cam.state.lock().expect("live lock");
            state.subs.retain(|s| s.1.load(Ordering::Relaxed));
            if state.subs.len() >= MAX_SUBSCRIBERS {
                return None;
            }
            if state.last.is_some_and(|t| t.elapsed() >= STALE) {
                state.params = None;
                state.gop.clear();
            }
            if let Some(p) = &state.params
                && !state.gop.is_empty()
            {
                start.push(LiveMsg::Init(p.clone(), state.fps));
                start.extend(state.gop.iter().cloned().map(LiveMsg::Au));
            }
            state.subs.push((tx, alive.clone()));
            cam.viewers.store(state.subs.len(), Ordering::Relaxed);
        }
        Some(LiveSub {
            start: start.into_iter(),
            rx,
            alive,
        })
    }

    /// Number of subscribers of a camera.
    pub fn subscribers(&self, camera: Camera) -> usize {
        let state = self.cam(camera).state.lock().expect("live lock");
        state
            .subs
            .iter()
            .filter(|s| s.1.load(Ordering::Relaxed))
            .count()
    }

    /// Ends every stream (the recorder stops). A feed that goes on publishing starts a new
    /// cache at its next key frame.
    pub fn end_all(&self, code: &'static str) {
        for cam in &self.cams {
            let mut state = cam.state.lock().expect("live lock");
            for (s, _) in state.subs.drain(..) {
                let _ = s.try_send(LiveMsg::End(code));
            }
            state.params = None;
            state.gop.clear();
            cam.viewers.store(0, Ordering::Relaxed);
        }
    }

    /// Status `pipeline.live`: per camera with a publishing feed, its stream and what the
    /// feed counted. Reads counters only: a status never takes a camera's lock.
    pub fn status(&self) -> Value {
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let mut out = serde_json::Map::new();
        for (camera, cam) in [Camera::Front, Camera::Rear].into_iter().zip(&self.cams) {
            let kind = match cam.stream.load(Ordering::Relaxed) {
                1 => StreamKind::Low,
                2 => StreamKind::Main,
                _ => continue,
            };
            out.insert(
                camera.api_name().to_owned(),
                json!({
                    "stream": StreamId { camera, kind }.name().replace('-', "_"),
                    "access_units": n(&cam.access_units),
                    "published": n(&cam.published),
                    "deferred": n(&cam.deferred),
                    "waited": n(&cam.waited),
                    "viewers": cam.viewers.load(Ordering::Relaxed),
                    "slow_viewers": n(&cam.slow_viewers),
                    "work_ms": (n(&cam.work_us) as f64 / 100.0).round() / 10.0,
                    "max_work_us": n(&cam.max_work_us),
                }),
            );
        }
        Value::Object(out)
    }
}

/// The publishing end of one camera's live stream, owned by the thread that feeds that
/// stream. It converts each access unit the way a clip does (parameter sets from a key
/// frame, `hvc1` sample) and hands it to the hub without waiting for a viewer (the module
/// text, "Locks").
pub struct LiveFeed {
    hub: Arc<LiveHub>,
    stream: StreamId,
    fps: f64,
    /// Converted access units whose publish found the lock held, oldest first.
    waiting: Vec<(Arc<LiveAu>, Option<Params>)>,
}

impl LiveFeed {
    /// The publisher for `info`'s stream, if that is the stream live view shows of its
    /// camera among `streams` ([`live_stream`]). The frame rate viewers are told is the
    /// stream's configured one, as before: no rate change reaches a running viewer.
    pub fn for_stream(hub: &Arc<LiveHub>, info: &StreamInfo, streams: &[StreamId]) -> Option<Self> {
        let stream = info.stream;
        if live_stream(stream.camera, streams) != Some(stream) {
            return None;
        }
        let kind = match stream.kind {
            StreamKind::Low => 1,
            StreamKind::Main => 2,
        };
        hub.cam(stream.camera).stream.store(kind, Ordering::Relaxed);
        Some(Self {
            hub: hub.clone(),
            stream,
            fps: info.fps,
            waiting: Vec::with_capacity(MAX_WAITING + 1),
        })
    }

    /// The stream this feed publishes.
    pub fn stream(&self) -> StreamId {
        self.stream
    }

    fn cam(&self) -> &Cam {
        self.hub.cam(self.stream.camera)
    }

    /// Whether somebody watches this stream: its access units are then wanted as they come.
    pub fn watched(&self) -> bool {
        self.cam().viewers.load(Ordering::Relaxed) > 0
    }

    /// Converts one access unit of the stream and publishes it, with any that waited, in
    /// order. An access unit of another stream is ignored.
    pub fn publish(&mut self, au: &AccessUnit) {
        if au.stream != self.stream {
            return;
        }
        let t = Instant::now();
        let params = if au.key { key_params(&au.data) } else { None };
        let live = Arc::new(LiveAu {
            pts_us: au.pts_us,
            key: au.key,
            sample: au.data.sample(HevcEntry::Hvc1),
        });
        self.waiting.push((live, params));
        // Counted before it is published: a status never sees more published than converted.
        self.cam().access_units.fetch_add(1, Ordering::Relaxed);
        self.deliver(self.waiting.len() > MAX_WAITING);
        let us = t.elapsed().as_micros() as u64;
        self.cam().work_us.fetch_add(us, Ordering::Relaxed);
        self.cam().max_work_us.fetch_max(us, Ordering::Relaxed);
    }

    /// Publishes what waits, waiting for the lock: the feed's source ended or failed, so no
    /// next access unit may come to take it along.
    pub fn flush(&mut self) {
        self.deliver(true);
    }

    fn deliver(&mut self, wait: bool) {
        if self.waiting.is_empty() {
            return;
        }
        let cam = self.hub.cam(self.stream.camera);
        let mut state = match cam.state.try_lock() {
            Ok(s) => s,
            Err(TryLockError::WouldBlock) if wait => {
                cam.waited.fetch_add(1, Ordering::Relaxed);
                cam.state.lock().expect("live lock")
            }
            Err(TryLockError::WouldBlock) => {
                cam.deferred.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(TryLockError::Poisoned(e)) => panic!("live lock: {e}"),
        };
        for (au, params) in self.waiting.drain(..) {
            state.deliver(cam, au, params, self.fps);
        }
    }
}

impl Drop for LiveFeed {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Builds the framed live messages of API.md §7 for one subscriber.
#[derive(Default)]
pub struct LiveMuxer {
    seq: u32,
    base_pts: Option<u64>,
    fps: f64,
    started: bool,
}

impl LiveMuxer {
    /// Turns a hub message into `(kind, payload)` frames. Access units before the first key
    /// frame after an init are skipped.
    pub fn frames(&mut self, m: &LiveMsg) -> Vec<(u8, Vec<u8>)> {
        match m {
            LiveMsg::Init(p, fps) => {
                self.seq = 0;
                self.base_pts = None;
                self.fps = *fps;
                self.started = false;
                let (ps, sps) = &**p;
                let meta = serde_json::json!({
                    "codec": sps.codec, "width": sps.width, "height": sps.height, "format": "h265"
                });
                let init = init_segment(&[TrackSpec::Video {
                    ps: ps.clone(),
                    sps: sps.clone(),
                    entry: HevcEntry::Hvc1,
                }]);
                vec![(1, meta.to_string().into_bytes()), (2, init)]
            }
            LiveMsg::Au(au) => {
                if au.sample.is_empty() || (!self.started && !au.key) {
                    return Vec::new();
                }
                self.started = true;
                let base = *self.base_pts.get_or_insert(au.pts_us);
                self.seq += 1;
                let dur = (90_000.0 / self.fps.max(1.0)) as u32;
                let frag = fragment_parts(
                    self.seq,
                    vec![TrackParts {
                        track_id: 1,
                        base_decode_time: au.pts_us.saturating_sub(base) * 9 / 100,
                        run: Run::Samples(vec![Sample {
                            duration: dur,
                            size: au.sample.len() as u32,
                            sync: au.key,
                        }]),
                        data: vec![au.sample.clone()],
                    }],
                )
                .to_vec();
                vec![(if au.key { 5 } else { 3 }, frag)]
            }
            LiveMsg::End(code) => {
                let e = serde_json::json!({"error": {"code": code, "message": "The live stream ended."}});
                vec![(4, e.to_string().into_bytes())]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> (ParamSets, SpsInfo) {
        (
            ParamSets {
                vps: vec![0x40, 1],
                sps: vec![0x42, 1],
                pps: vec![0x44, 1],
            },
            SpsInfo {
                width: 320,
                height: 180,
                ptl: [0; 12],
                chroma_format: 1,
                bit_depth_luma: 8,
                bit_depth_chroma: 8,
                codec: "hvc1.1.6.L60.B0".into(),
            },
        )
    }

    fn au(n: u64) -> LiveAu {
        LiveAu {
            pts_us: n * 40_000,
            key: n.is_multiple_of(25),
            sample: vec![0, 0, 0, 1, n as u8].into(),
        }
    }

    /// A viewer that joins after the camera stood still is not shown the GOP from before, and
    /// what it gets first once frames come again are the parameter sets, though they are the
    /// same as before.
    #[test]
    fn a_viewer_joining_a_stream_that_stood_still_waits_for_the_next_key_frame() {
        let hub = LiveHub::new();
        for n in 0..3 {
            let p = (n == 0).then(params);
            hub.publish(Camera::Front, au(n), p, 25.0);
        }
        let mut now = hub.subscribe(Camera::Front).unwrap();
        assert!(matches!(now.try_recv(), Ok(LiveMsg::Init(..))));
        let stood = Instant::now().checked_sub(STALE).unwrap();
        hub.cam(Camera::Front).state.lock().unwrap().last = Some(stood);
        let mut late = hub.subscribe(Camera::Front).unwrap();
        assert!(late.try_recv().is_err());
        // The rest of a GOP nobody can decode, then a key frame.
        for n in 24..27 {
            let p = (n == 25).then(params);
            hub.publish(Camera::Front, au(n), p, 25.0);
        }
        assert!(matches!(late.try_recv(), Ok(LiveMsg::Init(..))));
        assert!(matches!(late.try_recv(), Ok(LiveMsg::Au(a)) if a.key));
        assert!(matches!(late.try_recv(), Ok(LiveMsg::Au(a)) if !a.key));
    }

    /// What the recorder publishes after a GOP-aligned drop (CAMERA-ISSUES R20): a GOP's
    /// prefix, a hole, the next key frame. A viewer gets every access unit in order, the key
    /// frame after the hole as a resync fragment (kind 5), and decode times that keep the
    /// hole, so the picture holds the last frame instead of decoding past missing references.
    #[test]
    fn a_dropped_gop_reaches_a_viewer_as_a_hole_then_a_key_frame() {
        let hub = LiveHub::new();
        let mut sub = hub.subscribe(Camera::Rear).unwrap();
        let kept: Vec<u64> = (0..10).chain(50..60).collect();
        for &n in &kept {
            let p = n.is_multiple_of(25).then(params);
            hub.publish(Camera::Rear, au(n), p, 25.0);
        }
        let mut mux = LiveMuxer::default();
        let mut frags = Vec::new();
        while let Ok(m) = sub.try_recv() {
            match &m {
                // The init segment is built from real parameter sets; only its arrival matters.
                LiveMsg::Init(..) => frags.push((0, 0)),
                LiveMsg::Au(a) => {
                    let out = mux.frames(&m);
                    assert_eq!(out.len(), 1);
                    let (kind, frag) = &out[0];
                    let moof_len = u32::from_be_bytes(frag[..4].try_into().unwrap()) as usize;
                    let moof = crate::mp4::parse::parse_moof(&frag[8..moof_len]).unwrap();
                    let tfdt = moof.trafs[0].base_decode_time;
                    assert_eq!(*kind == 5, a.key);
                    frags.push((*kind, tfdt));
                }
                LiveMsg::End(_) => panic!("ended"),
            }
        }
        // One init (parameter sets unchanged at the second key frame), then 20 fragments.
        assert_eq!(frags.iter().filter(|f| f.0 == 0).count(), 1);
        let aus: Vec<_> = frags.iter().filter(|f| f.0 != 0).collect();
        assert_eq!(aus.len(), kept.len());
        assert_eq!(aus[10].0, 5, "resync at the key frame after the hole");
        // Decode times (90 kHz) follow the presentation times, hole included.
        for (i, &n) in kept.iter().enumerate() {
            assert_eq!(aus[i].1, n * 3600, "access unit {n}");
        }
    }

    /// What a viewer has so far: `i` for an init, else the access unit's number.
    fn drain(sub: &mut LiveSub) -> Vec<String> {
        let mut got = Vec::new();
        while let Ok(m) = sub.try_recv() {
            got.push(match m {
                LiveMsg::Init(..) => "i".to_owned(),
                LiveMsg::Au(a) => (a.pts_us / 40_000).to_string(),
                LiveMsg::End(code) => format!("end {code}"),
            });
        }
        got
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    /// An Annex-B access unit of the stream the simulation's parameter sets describe: on a
    /// key frame VPS, SPS and PPS in front of an IDR slice, else one trailing slice. The slice
    /// payload is the frame number.
    fn annexb(n: u64, real: &(ParamSets, SpsInfo)) -> AccessUnit {
        let key = n.is_multiple_of(25);
        let mut data = Vec::new();
        let mut nal = |b: &[u8]| {
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(b);
        };
        if key {
            nal(&real.0.vps);
            nal(&real.0.sps);
            nal(&real.0.pps);
            // IDR_W_RADL (type 19), layer 0, temporal id 1.
            nal(&[19 << 1, 1, 0x80, n as u8]);
        } else {
            // TRAIL_R (type 1).
            nal(&[1 << 1, 1, 0x80, n as u8]);
        }
        AccessUnit {
            stream: StreamId::REAR_MAIN,
            pts_us: n * 40_000,
            key,
            data: data.into(),
        }
    }

    /// Parameter sets a parser accepts: an SPS written bit by bit for 320x180, 4:2:0, 8 bit,
    /// Main profile, level 2 (the unit tests need no ffmpeg); the VPS and PPS are opaque here.
    fn real_params() -> (ParamSets, SpsInfo) {
        fn u(bits: &mut String, v: u64, n: usize) {
            if n > 0 {
                bits.push_str(&format!("{v:0n$b}"));
            }
        }
        fn ue(bits: &mut String, v: u64) {
            let n = 64 - (v + 1).leading_zeros() as usize;
            u(bits, 0, n - 1);
            u(bits, v + 1, n);
        }
        let b = &mut String::new();
        u(b, 0, 4); // sps_video_parameter_set_id
        u(b, 0, 3); // sps_max_sub_layers_minus1
        u(b, 1, 1); // sps_temporal_id_nesting_flag
        u(b, 0, 2); // general_profile_space
        u(b, 0, 1); // general_tier_flag
        u(b, 1, 5); // general_profile_idc: Main
        u(b, 0x6000_0000, 32); // general_profile_compatibility_flags
        u(b, 0x90, 8); // progressive, frame only
        u(b, 0, 40);
        u(b, 60, 8); // general_level_idc: 2
        ue(b, 0); // sps_seq_parameter_set_id
        ue(b, 1); // chroma_format_idc
        ue(b, 320);
        ue(b, 180);
        u(b, 0, 1); // conformance_window_flag
        ue(b, 0); // bit_depth_luma_minus8
        ue(b, 0); // bit_depth_chroma_minus8
        let mut bits = std::mem::take(b);
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
        let mut sps = vec![0x42, 0x01];
        sps.extend(
            bits.as_bytes()
                .chunks(8)
                .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 2).unwrap()),
        );
        let info = crate::h265::parse_sps(&sps).expect("the SPS parses");
        assert_eq!((info.width, info.height), (320, 180));
        let ps = ParamSets {
            vps: vec![0x40, 0x01, 0xaa],
            sps,
            pps: vec![0x44, 0x01, 0xbb],
        };
        (ps, info)
    }

    fn rear_feed(hub: &Arc<LiveHub>) -> LiveFeed {
        let info = StreamInfo {
            stream: StreamId::REAR_MAIN,
            fps: 25.0,
            width: 320,
            height: 180,
        };
        LiveFeed::for_stream(hub, &info, &[StreamId::FRONT_MAIN, StreamId::REAR_MAIN])
            .expect("the rear main stream is the rear's live stream")
    }

    #[test]
    fn the_live_stream_of_each_camera() {
        use StreamId as S;
        let all = [S::FRONT_MAIN, S::FRONT_LOW, S::REAR_MAIN, S::REAR_LOW];
        assert_eq!(live_stream(Camera::Front, &all), Some(S::FRONT_LOW));
        assert_eq!(live_stream(Camera::Rear, &all), Some(S::REAR_LOW));
        // No rear low-resolution stream (the camera today): the rear main stream.
        assert_eq!(live_stream(Camera::Rear, &all[..3]), Some(S::REAR_MAIN));
        // The front has live view only from its low-resolution stream.
        assert_eq!(live_stream(Camera::Front, &[S::FRONT_MAIN]), None);
        assert_eq!(live_stream(Camera::Rear, &all[..2]), None);
        // Only that stream gets a publisher.
        let hub = Arc::new(LiveHub::new());
        let info = |stream| StreamInfo {
            stream,
            fps: 30.0,
            width: 320,
            height: 180,
        };
        let feeds: Vec<StreamId> = all[..3]
            .iter()
            .filter_map(|s| LiveFeed::for_stream(&hub, &info(*s), &all[..3]))
            .map(|f| f.stream())
            .collect();
        assert_eq!(feeds, [S::FRONT_LOW, S::REAR_MAIN]);
        let st = hub.status();
        assert_eq!(st["front"]["stream"], "front_low", "{st}");
        assert_eq!(st["rear"]["stream"], "rear_main", "{st}");
    }

    /// A viewer that joins mid-GOP starts with the parameter sets and the GOP so far, at
    /// once: nothing more has to be published for it.
    #[test]
    fn a_new_viewer_starts_from_the_cached_gop() {
        let hub = LiveHub::new();
        for n in 0..32u64 {
            let p = n.is_multiple_of(25).then(params);
            hub.publish(Camera::Front, au(n), p, 25.0);
        }
        let mut sub = hub.subscribe(Camera::Front).unwrap();
        assert_eq!(
            drain(&mut sub),
            names(&["i", "25", "26", "27", "28", "29", "30", "31"])
        );
        // Then what is published, in order; the other camera has its own cache.
        hub.publish(Camera::Front, au(32), None, 25.0);
        assert_eq!(drain(&mut sub), names(&["32"]));
        assert!(drain(&mut hub.subscribe(Camera::Rear).unwrap()).is_empty());
        // Before the first key frame with parameter sets nothing is decodable.
        let hub = LiveHub::new();
        hub.publish(Camera::Front, au(3), None, 25.0);
        assert!(drain(&mut hub.subscribe(Camera::Front).unwrap()).is_empty());
    }

    /// The feed's conversion is the clip's: parameter sets from the key frame, an `hvc1`
    /// sample without them. What it counts is in the status.
    #[test]
    fn a_feed_converts_and_publishes_its_stream_only() {
        let real = real_params();
        let hub = Arc::new(LiveHub::new());
        let mut feed = rear_feed(&hub);
        let mut sub = hub.subscribe(Camera::Rear).unwrap();
        for n in 0..3 {
            feed.publish(&annexb(n, &real));
        }
        // Another stream's access unit is not this feed's.
        let mut other = annexb(3, &real);
        other.stream = StreamId::FRONT_MAIN;
        feed.publish(&other);
        match sub.try_recv().unwrap() {
            LiveMsg::Init(p, fps) => {
                assert_eq!(p.0, real.0);
                assert_eq!((p.1.width, p.1.height), (320, 180));
                assert_eq!(fps, 25.0);
            }
            m => panic!("{m:?}"),
        }
        match sub.try_recv().unwrap() {
            LiveMsg::Au(a) => {
                assert!(a.key);
                // The IDR slice alone, behind its length.
                assert_eq!(*a.sample, [0, 0, 0, 4, 19 << 1, 1, 0x80, 0]);
            }
            m => panic!("{m:?}"),
        }
        assert_eq!(drain(&mut sub), names(&["1", "2"]));
        let st = hub.status();
        assert!(
            st.get("front").is_none(),
            "no feed publishes the front: {st}"
        );
        let rear = &st["rear"];
        assert_eq!(rear["stream"], "rear_main", "{st}");
        assert_eq!(
            (&rear["access_units"], &rear["published"], &rear["viewers"]),
            (&json!(3), &json!(3), &json!(1)),
            "{st}"
        );
        assert_eq!((&rear["deferred"], &rear["waited"]), (&json!(0), &json!(0)));
    }

    /// A feed never waits for a viewer: while its camera's lock is held, `publish` returns
    /// and the access unit goes with the next one, in order. The other camera's feed is not
    /// touched by that lock at all. With [`MAX_WAITING`] waiting the feed waits for the lock.
    #[test]
    fn a_held_lock_defers_the_publish_and_keeps_the_order() {
        let real = real_params();
        let hub = Arc::new(LiveHub::new());
        let mut feed = rear_feed(&hub);
        let mut sub = hub.subscribe(Camera::Rear).unwrap();
        feed.publish(&annexb(0, &real));
        assert_eq!(drain(&mut sub), names(&["i", "0"]));

        let held = hub.cam(Camera::Rear).state.lock().unwrap();
        let t = Instant::now();
        for n in 1..=3 {
            feed.publish(&annexb(n, &real));
        }
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        assert!(drain(&mut sub).is_empty());
        // The front's state has its own lock.
        hub.publish(Camera::Front, au(0), Some(params()), 25.0);
        assert_eq!(hub.subscribers(Camera::Front), 0);
        drop(held);
        feed.publish(&annexb(4, &real));
        assert_eq!(drain(&mut sub), names(&["1", "2", "3", "4"]));
        let st = hub.status();
        assert_eq!(st["rear"]["deferred"], 3, "{st}");
        assert_eq!(st["rear"]["waited"], 0, "{st}");
        assert_eq!(st["rear"]["published"], 5, "{st}");

        // More than MAX_WAITING behind a lock that stays held: the feed waits for it.
        let hub2 = hub.clone();
        let (locked_tx, locked_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let held = hub2.cam(Camera::Rear).state.lock().unwrap();
            locked_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(150));
            drop(held);
        });
        locked_rx.recv().unwrap();
        let t = Instant::now();
        let last = 5 + MAX_WAITING as u64;
        for n in 5..=last {
            feed.publish(&annexb(n, &real));
        }
        assert!(
            t.elapsed() >= Duration::from_millis(100),
            "{:?}",
            t.elapsed()
        );
        holder.join().unwrap();
        let want: Vec<String> = (5..=last).map(|n| n.to_string()).collect();
        assert_eq!(drain(&mut sub), want);
        let st = hub.status();
        assert_eq!(st["rear"]["deferred"], 3 + MAX_WAITING, "{st}");
        assert_eq!(st["rear"]["waited"], 1, "{st}");
    }

    /// What waits when the feed ends is published then: the last access units are not lost.
    #[test]
    fn a_feed_that_ends_publishes_what_waited() {
        let real = real_params();
        let hub = Arc::new(LiveHub::new());
        let mut feed = rear_feed(&hub);
        let mut sub = hub.subscribe(Camera::Rear).unwrap();
        let held = hub.cam(Camera::Rear).state.lock().unwrap();
        feed.publish(&annexb(0, &real));
        feed.publish(&annexb(1, &real));
        drop(held);
        assert!(drain(&mut sub).is_empty());
        drop(feed);
        assert_eq!(drain(&mut sub), names(&["i", "0", "1"]));
    }

    /// A viewer that does not read is dropped when its queue is full, and counted; the
    /// others and the cache go on. `end_all` ends the rest.
    #[test]
    fn a_viewer_with_a_full_queue_is_dropped_and_the_stop_ends_the_rest() {
        let hub = LiveHub::new();
        let mut slow = hub.subscribe(Camera::Front).unwrap();
        let total = (QUEUE + MAX_GOP) as u64 + 10;
        let mut reader = hub.subscribe(Camera::Front).unwrap();
        let mut read = 0;
        for n in 0..total {
            let p = n.is_multiple_of(25).then(params);
            hub.publish(Camera::Front, au(n), p, 25.0);
            read += drain(&mut reader).len();
        }
        assert_eq!(read as u64, total + 1, "every access unit and one init");
        assert_eq!(hub.subscribers(Camera::Front), 1);
        assert_eq!(
            hub.cam(Camera::Front).slow_viewers.load(Ordering::Relaxed),
            1
        );
        // The slow viewer has what fitted, then finds the hub gone.
        let mut n = 0;
        let end = loop {
            match slow.try_recv() {
                Ok(_) => n += 1,
                Err(e) => break e,
            }
        };
        assert_eq!(n, QUEUE + MAX_GOP);
        assert_eq!(end, TryRecvError::Disconnected);
        hub.end_all("unavailable");
        assert_eq!(drain(&mut reader), names(&["end unavailable"]));
        assert_eq!(hub.subscribers(Camera::Front), 0);
        // After the stop a new viewer has no cache to start from.
        assert!(drain(&mut hub.subscribe(Camera::Front).unwrap()).is_empty());
    }

    #[test]
    fn at_most_four_viewers_per_camera() {
        let hub = LiveHub::new();
        let subs: Vec<LiveSub> = (0..MAX_SUBSCRIBERS)
            .map(|_| hub.subscribe(Camera::Rear).unwrap())
            .collect();
        assert!(hub.subscribe(Camera::Rear).is_none());
        assert!(hub.subscribe(Camera::Front).is_some(), "per camera");
        drop(subs);
        assert!(
            hub.subscribe(Camera::Rear).is_some(),
            "the slots are free again"
        );
    }
}
