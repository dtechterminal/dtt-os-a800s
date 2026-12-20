//! Live view source (API.md §7): the low-resolution stream of each camera, repackaged and
//! never re-encoded, fanned out to at most [`MAX_SUBSCRIBERS`] socket subscribers.
//!
//! The hub keeps the access units since the last key frame, so a new viewer starts at once
//! (from that key frame) instead of waiting up to a GOP. Each subscriber builds its own
//! fragments (one access unit per `moof`+`mdat`, sequence numbers from 1 and decode times
//! from 0 after every init segment), so viewers are independent. A subscriber whose queue is
//! full is dropped and gets a kind 4 `slow_client` frame.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use dtt_core::media::Camera;

use crate::h265::{ParamSets, SpsInfo};
use crate::mp4::write::{HevcEntry, Run, Sample, TrackRun, TrackSpec, fragment, init_segment};

/// Live subscribers per camera (camweb allows 2 viewers in total; the margin covers a viewer
/// reconnecting before its old stream is torn down).
pub const MAX_SUBSCRIBERS: usize = 4;
/// Queue per subscriber, in access units (about 4 s at 30 fps).
pub const QUEUE: usize = 128;
/// Longest GOP kept for fast start.
pub const MAX_GOP: usize = 300;

/// One access unit for live view: an `hvc1` sample.
#[derive(Debug)]
pub struct LiveAu {
    /// Time.
    pub pts_us: u64,
    /// Key frame.
    pub key: bool,
    /// MP4 sample bytes (length-prefixed NALs, no parameter sets).
    pub sample: Vec<u8>,
}

/// What a subscriber receives.
#[derive(Debug, Clone)]
pub enum LiveMsg {
    /// New parameter sets: send meta (kind 1) and init (kind 2).
    Init(Arc<(ParamSets, SpsInfo)>, f64),
    /// One access unit.
    Au(Arc<LiveAu>),
    /// The stream ends (kind 4 with this code).
    End(&'static str),
}

#[derive(Default)]
struct Feed {
    params: Option<Arc<(ParamSets, SpsInfo)>>,
    fps: f64,
    gop: Vec<Arc<LiveAu>>,
    subs: Vec<(SyncSender<LiveMsg>, Arc<AtomicBool>)>,
}

/// A subscription; dropping it frees the slot.
pub struct LiveSub {
    /// Messages.
    pub rx: Receiver<LiveMsg>,
    alive: Arc<AtomicBool>,
}

impl Drop for LiveSub {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

/// The hub.
#[derive(Default)]
pub struct LiveHub {
    feeds: Mutex<HashMap<Camera, Feed>>,
}

impl LiveHub {
    /// New hub.
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes one access unit of a camera's live stream.
    pub fn publish(
        &self,
        camera: Camera,
        au: LiveAu,
        params: Option<(ParamSets, SpsInfo)>,
        fps: f64,
    ) {
        let mut feeds = self.feeds.lock().expect("live lock");
        let feed = feeds.entry(camera).or_default();
        feed.fps = fps;
        let au = Arc::new(au);
        let mut out = Vec::with_capacity(2);
        if au.key {
            if let Some(p) = params
                && feed.params.as_ref().is_none_or(|old| old.0 != p.0)
            {
                let p = Arc::new(p);
                feed.params = Some(p.clone());
                out.push(LiveMsg::Init(p, fps));
            }
            feed.gop.clear();
        }
        if feed.params.is_none() {
            return; // nothing decodable before the first key frame with parameter sets
        }
        if feed.gop.len() < MAX_GOP {
            feed.gop.push(au.clone());
        }
        out.push(LiveMsg::Au(au));
        feed.subs.retain(|(tx, alive)| {
            if !alive.load(Ordering::Relaxed) {
                return false;
            }
            for m in &out {
                match tx.try_send(m.clone()) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        // Dropping the sender ends the subscriber's loop with slow_client.
                        return false;
                    }
                    Err(TrySendError::Disconnected(_)) => return false,
                }
            }
            true
        });
    }

    /// Subscribes to a camera. `None` when the subscriber limit is reached.
    pub fn subscribe(&self, camera: Camera) -> Option<LiveSub> {
        let mut feeds = self.feeds.lock().expect("live lock");
        let feed = feeds.entry(camera).or_default();
        feed.subs.retain(|s| s.1.load(Ordering::Relaxed));
        if feed.subs.len() >= MAX_SUBSCRIBERS {
            return None;
        }
        let (tx, rx) = mpsc::sync_channel(QUEUE + MAX_GOP);
        let alive = Arc::new(AtomicBool::new(true));
        if let Some(p) = &feed.params
            && !feed.gop.is_empty()
        {
            let _ = tx.try_send(LiveMsg::Init(p.clone(), feed.fps));
            for au in &feed.gop {
                let _ = tx.try_send(LiveMsg::Au(au.clone()));
            }
        }
        feed.subs.push((tx, alive.clone()));
        Some(LiveSub { rx, alive })
    }

    /// Number of subscribers of a camera.
    pub fn subscribers(&self, camera: Camera) -> usize {
        self.feeds
            .lock()
            .expect("live lock")
            .get(&camera)
            .map_or(0, |f| {
                f.subs
                    .iter()
                    .filter(|s| s.1.load(Ordering::Relaxed))
                    .count()
            })
    }

    /// Ends every stream (recorder stopping or restarting its stream).
    pub fn end_all(&self, code: &'static str) {
        let mut feeds = self.feeds.lock().expect("live lock");
        for f in feeds.values_mut() {
            for (s, _) in f.subs.drain(..) {
                let _ = s.try_send(LiveMsg::End(code));
            }
            f.params = None;
            f.gop.clear();
        }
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
                let frag = fragment(
                    self.seq,
                    &[TrackRun {
                        track_id: 1,
                        base_decode_time: au.pts_us.saturating_sub(base) * 9 / 100,
                        run: Run::Samples(vec![Sample {
                            duration: dur,
                            size: au.sample.len() as u32,
                            sync: au.key,
                        }]),
                        data: au.sample.clone(),
                    }],
                );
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
            sample: vec![0, 0, 0, 1, n as u8],
        }
    }

    /// What the recorder publishes after a GOP-aligned drop (CAMERA-ISSUES R20): a GOP's
    /// prefix, a hole, the next key frame. A viewer gets every access unit in order, the key
    /// frame after the hole as a resync fragment (kind 5), and decode times that keep the
    /// hole, so the picture holds the last frame instead of decoding past missing references.
    #[test]
    fn a_dropped_gop_reaches_a_viewer_as_a_hole_then_a_key_frame() {
        let hub = LiveHub::new();
        let sub = hub.subscribe(Camera::Rear).unwrap();
        let kept: Vec<u64> = (0..10).chain(50..60).collect();
        for &n in &kept {
            let p = n.is_multiple_of(25).then(params);
            hub.publish(Camera::Rear, au(n), p, 25.0);
        }
        let mut mux = LiveMuxer::default();
        let mut frags = Vec::new();
        for m in sub.rx.try_iter() {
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
}
