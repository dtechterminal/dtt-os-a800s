//! What Phase 1 cannot do because it needs `recorderd` (Phase 2): the Home still (§6), Mark
//! this moment, Not an event and incident manifests (§9). On the camera these features are
//! absent from `hello.features` and answer 501 `not_supported`. Mock mode simulates them so
//! clients can be developed:
//!
//! - **Still:** JPEG frames pre-rendered by ffmpeg (640×360 and 1280×720 per camera), one
//!   per second while recording; the frame counter stops when recording stops.
//! - **Mark:** after the post-window (compressed 10×, at least 1 s) the newest overlapping
//!   `Normal` clips (or, on the static mock card, the newest ones) are copied to `Event` as
//!   `EV` clips (as recorderd and the stock recorder name locked clips; the manifest's reason
//!   says `marked`) with their companions, hashed and signed with the device key; then
//!   `moment_marked`. The mock copies rather than moves so the mock card is not used up.
//! - **Not an event:** `EV` (and older `MK`) clips move back to `Normal` as `NO`; manifests
//!   are deleted. An `Event` copy whose `NO` original still exists is simply removed.
//! - **Manifests** for the seeded `EV` clip, re-signed if the device key changed.
//! - **Thumbnails** in `.t_<Camera>` for every clip, from ffmpeg.
//!
//! Debug endpoints (mock only): `GET /api/v1/debug/fifo`, `POST /api/v1/debug/state` (a
//! `Status` whose sections override the sampled ones; `{}` clears), `POST
//! /api/v1/debug/event` (any event object), `POST /api/v1/debug/clock-jump {"by_s"}`,
//! `POST /api/v1/debug/sd-latency {"ms"}`; and, unauthenticated from loopback only, `POST
//! /api/v1/debug/pairing/open` (`{"code", "qr"}`), `/debug/pairing/approve` and
//! `/debug/pairing/deny` (the camera's button) and `/debug/web-login/open`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dtt_core::events::{EventKind, Status};
use dtt_core::incident::{Hashed, ManifestBuilder, ManifestInfo, manifest_bytes};
use dtt_core::media::{Camera, Category, ClipName, FolderKind};
use dtt_core::time::{format_rfc3339, unix_now};
use hyper::header::{self, HeaderName};
use hyper::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::{clip_files, companions};
use super::http::{
    ApiError, HResult, invalid_value, json as json_resp, not_found, ok, parse_body, put,
};
use super::{V1, pairing};
use crate::device::mock::{ffmpeg, have_ffmpeg};
use crate::httputil::{Body, response};
use crate::logx::log;
use crate::router::{Handler, Req, Router};
use crate::state::AppState;

/// One marked moment.
#[derive(Debug, Clone)]
pub struct Moment {
    pub id: u64,
    pub at: i64,
    pub pre_s: u32,
    pub post_s: u32,
    pub clip_ids: Vec<String>,
    pub done: bool,
}

/// Mock recorder state.
#[derive(Debug, Default)]
pub struct MockState {
    pub moments: Vec<Moment>,
    pub overrides: Status,
    /// Still frame counter: (counter, last advance).
    still: Option<(u64, Instant)>,
}

impl MockState {
    pub fn pending_moments(&self) -> usize {
        self.moments.iter().filter(|m| !m.done).count()
    }
}

// ------------------------------------------------------------------ setup

fn stills_dir() -> PathBuf {
    std::env::temp_dir().join("camweb-mock-stills")
}

const STILL_FRAMES: u64 = 8;

/// Renders the still frames once (cached in the temp dir, like the mock RTSP clips).
fn ensure_stills() -> Result<PathBuf, String> {
    let dir = stills_dir();
    let marker = dir.join(".done");
    if marker.exists() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (cam, src) in [("front", "testsrc2"), ("rear", "smptebars")] {
        for (size, wh) in [("small", "640x360"), ("large", "1280x720")] {
            let out = dir.join(format!("{cam}-{size}-%d.jpg"));
            ffmpeg(&[
                "-f",
                "lavfi",
                "-i",
                &format!("{src}=size={wh}:rate=1"),
                "-frames:v",
                &STILL_FRAMES.to_string(),
                "-q:v",
                "6",
                &out.to_string_lossy(),
            ])?;
        }
    }
    std::fs::write(&marker, "ok").map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Mock start-up: thumbnails for every clip and a signed manifest for each `EV` clip.
pub fn init(v1: &V1) {
    if !v1.cfg.mock || !have_ffmpeg() {
        return;
    }
    let sd = v1.dev.sd_root().to_path_buf();
    for cat in Category::ALL {
        for cam in [Camera::Front, Camera::Rear] {
            let dir = sd.join(cat.folder()).join(cam.folder());
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.filter_map(Result::ok) {
                let n = e.file_name().to_string_lossy().into_owned();
                let Ok(c) = ClipName::parse(&n) else { continue };
                if v1.has("thumbs") {
                    make_thumbnail(&sd, cat, &c);
                }
                if v1.has("incident") && c.type_code == "EV" {
                    let (m, _) = c.manifest_paths(cat);
                    let key_id = v1.lock().identity.device_key.key_id();
                    let current = std::fs::read(sd.join(&m))
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                        .is_some_and(|v| v["device_key_id"] == key_id.as_str());
                    if !current && let Err(e) = write_manifest(v1, &sd, cat, &c, "gsensor") {
                        log(&format!("mock manifest {n}: {e}"));
                    }
                }
            }
        }
    }
}

fn make_thumbnail(sd: &Path, cat: Category, c: &ClipName) {
    let out = sd.join(c.thumbnail_path(cat));
    if out.exists() {
        return;
    }
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let src = sd.join(c.path(cat, FolderKind::Recording));
    let r = ffmpeg(&[
        "-i",
        &src.to_string_lossy(),
        "-frames:v",
        "1",
        "-vf",
        "scale=320:-2",
        "-q:v",
        "6",
        &out.to_string_lossy(),
    ]);
    if let Err(e) = r {
        log(&format!("mock thumbnail {c}: {e}"));
    }
}

/// Offset just past `moov` (the init part of a progressive MP4), if found.
fn init_len(b: &[u8]) -> Option<usize> {
    let mut off = 0usize;
    while off + 8 <= b.len() {
        let size = u32::from_be_bytes(b[off..off + 4].try_into().ok()?) as usize;
        let (size, _) = match size {
            1 => (
                u64::from_be_bytes(b.get(off + 8..off + 16)?.try_into().ok()?) as usize,
                16,
            ),
            0 => (b.len() - off, 8),
            s => (s, 8),
        };
        if size < 8 {
            return None;
        }
        let end = off.checked_add(size)?;
        if &b[off + 4..off + 8] == b"moov" {
            return Some(end.min(b.len()));
        }
        off = end;
    }
    None
}

/// Hashes a closed clip as `recorderd` would after a trigger (every fragment `catch_up`) and
/// writes the signed manifest to `.h_<Camera>`.
fn write_manifest(
    v1: &V1,
    sd: &Path,
    cat: Category,
    c: &ClipName,
    reason: &str,
) -> Result<(), String> {
    let path = c.path(cat, FolderKind::Recording);
    let bytes = std::fs::read(sd.join(&path)).map_err(|e| e.to_string())?;
    let (info, signer_now, time_valid) = {
        let g = v1.lock();
        let key = &g.identity.device_key;
        (
            ManifestInfo {
                camera_id: g.identity.camera_id.clone(),
                device_key_id: key.key_id(),
                clip_id: format!("{}/{}", cat.folder(), c.base()),
                reason: reason.to_owned(),
                path: path.clone(),
                time_valid: v1.time_valid(&g),
                started_at: String::new(),
            },
            v1.now_str(&g),
            v1.time_valid(&g),
        )
    };
    let mut info = info;
    info.started_at = signer_now.clone();
    info.time_valid = time_valid;
    let mut b = ManifestBuilder::new(info);
    let first = init_len(&bytes).unwrap_or(bytes.len().min(4096));
    b.add_fragment(&bytes[..first], Hashed::CatchUp, &signer_now);
    for chunk in bytes[first..].chunks(256 << 10) {
        b.add_fragment(chunk, Hashed::CatchUp, &signer_now);
    }
    let m = manifest_bytes(&b.finish(&signer_now, &signer_now));
    let sig = v1.lock().identity.device_key.sign(&m);
    let (mp, sp) = c.manifest_paths(cat);
    if let Some(d) = sd.join(&mp).parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(sd.join(mp), &m).map_err(|e| e.to_string())?;
    std::fs::write(sd.join(sp), sig).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ still

/// `GET /api/v1/still/{camera}?size=small|large` (feature `still`).
pub fn still(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("still")?;
    if let Some(r) = super::recorder::of(s) {
        return super::recorder::still(r, req);
    }
    let cam = req.params.get("camera");
    if cam != "front" && cam != "rear" {
        return Err(not_found("camera is front or rear"));
    }
    let size = match req.query.get("size") {
        "" | "small" => "small",
        "large" => "large",
        _ => return Err(invalid_value("size is small or large")),
    };
    let (step, rear_ok, sd_slow) = {
        let g = v1.lock();
        let st = &g.hub.status;
        (
            st.thermal.as_ref().and_then(|t| t.step).unwrap_or(0),
            st.cameras
                .as_ref()
                .and_then(|c| c.rear.as_ref())
                .and_then(|r| r.state.as_deref())
                .is_none_or(|x| x == "ok"),
            st.sd.as_ref().and_then(|x| x.state.as_deref()) == Some("slow"),
        )
    };
    if step >= 3 {
        return Err(ApiError::new(503, "heat", "the camera is too hot").retry_after(60));
    }
    if cam == "rear" && !rear_ok {
        return Err(ApiError::new(503, "camera_unavailable", "no rear camera").retry_after(5));
    }
    let dir = ensure_stills().map_err(|e| ApiError::new(503, "camera_unavailable", e))?;
    let (recording, _) = v1.dev.recording();
    let counter = {
        let mut g = v1.lock();
        let now = Instant::now();
        let (mut c, mut last) = g.mock.still.unwrap_or((1, now));
        if recording {
            let adv = now.saturating_duration_since(last).as_secs();
            c += adv;
            last += Duration::from_secs(adv);
        } else {
            last = now;
        }
        g.mock.still = Some((c, last));
        c
    };
    let frame = dir.join(format!("{cam}-{size}-{}.jpg", (counter % STILL_FRAMES) + 1));
    let jpeg = std::fs::read(frame)
        .map_err(|e| ApiError::new(503, "camera_unavailable", e.to_string()))?;
    let tag = format!("\"{counter}-{size}\"");
    let refresh = if step >= 1 || sd_slow { "5" } else { "3" };
    let captured = {
        let g = v1.lock();
        v1.now_str(&g)
    };
    let mut h = hyper::HeaderMap::new();
    put(&mut h, header::CACHE_CONTROL, "private, no-cache");
    put(&mut h, header::ETAG, &tag);
    put(
        &mut h,
        HeaderName::from_static("dtt-captured-at"),
        &captured,
    );
    put(&mut h, HeaderName::from_static("dtt-refresh-s"), refresh);
    let inm = req
        .headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if inm.split(',').any(|t| t.trim() == tag || t.trim() == "*") {
        return Ok(response(StatusCode::NOT_MODIFIED, h, Body::empty()));
    }
    put(&mut h, header::CONTENT_TYPE, "image/jpeg");
    if req.method == Method::HEAD {
        return Ok(response(StatusCode::OK, h, Body::empty()));
    }
    Ok(response(StatusCode::OK, h, Body::from_vec(jpeg)))
}

// ------------------------------------------------------------------ moments

#[derive(Deserialize)]
struct MarkReq {
    at: Option<i64>,
    #[serde(default = "thirty")]
    pre_s: u32,
    #[serde(default = "thirty")]
    post_s: u32,
}

fn thirty() -> u32 {
    30
}

/// `POST /api/v1/moments {"at", "pre_s", "post_s"}` → 202.
pub fn mark(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("moments")?;
    if let Some(r) = super::recorder::of(s) {
        return super::recorder::mark(r, req);
    }
    let b: MarkReq = parse_body(&req.body)?;
    if b.pre_s > 60 || !(10..=60).contains(&b.post_s) {
        return Err(invalid_value("pre_s is 0-60 and post_s 10-60"));
    }
    let id = {
        let mut g = v1.lock();
        let at = b.at.unwrap_or_else(|| v1.camera_now_in(&g));
        let id = g.mock.moments.iter().map(|m| m.id).max().unwrap_or(0) + 1;
        g.mock.moments.push(Moment {
            id,
            at,
            pre_s: b.pre_s,
            post_s: b.post_s,
            clip_ids: Vec::new(),
            done: false,
        });
        id
    };
    let v1c = s.v1.clone();
    let wait = Duration::from_millis(u64::from(b.post_s) * 100).max(Duration::from_secs(1));
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        let ids = mark_clips(&v1c);
        {
            let mut g = v1c.lock();
            if let Some(m) = g.mock.moments.iter_mut().find(|m| m.id == id) {
                m.clip_ids = ids.clone();
                m.done = true;
            }
        }
        v1c.emit(EventKind::MomentMarked {
            moment_id: id,
            clip_ids: ids,
        });
    });
    Ok(json_resp(
        StatusCode::ACCEPTED,
        &json!({"moment_id": id, "clip_ids_pending": true}),
    ))
}

/// Copies the newest `Normal` clip (all cameras) to `Event` as `EV`, with companions and
/// manifests that say `marked`. Returns the clip ids.
fn mark_clips(v1: &V1) -> Vec<String> {
    let sd = v1.dev.sd_root().to_path_buf();
    let mut newest: Option<ClipName> = None;
    for cam in [Camera::Front, Camera::Rear] {
        let dir = sd.join("Normal").join(cam.folder());
        for e in std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            if let Ok(c) = ClipName::parse(&e.file_name().to_string_lossy())
                && newest
                    .as_ref()
                    .is_none_or(|n| (c.local_time, c.index) > (n.local_time, n.index))
            {
                newest = Some(c);
            }
        }
    }
    let Some(n) = newest else { return Vec::new() };
    let Some((_, files)) = clip_files(&sd, &format!("Normal/{}", n.base())) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for (_, name) in files {
        let Ok(c) = ClipName::parse(&name) else {
            continue;
        };
        let mut mk = c.clone();
        mk.type_code = "EV".into();
        for kind in [FolderKind::Recording, FolderKind::LowRes] {
            let from = sd.join(c.path(Category::Normal, kind));
            let to = sd.join(mk.path(Category::Event, kind));
            if from.exists() && !to.exists() {
                if let Some(d) = to.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::copy(&from, &to);
            }
        }
        if v1.has("thumbs") {
            make_thumbnail(&sd, Category::Event, &mk);
        }
        if let Err(e) = write_manifest(v1, &sd, Category::Event, &mk, "marked") {
            log(&format!("mock mark {mk}: {e}"));
        }
        let id = format!("Event/{}", mk.base());
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// `GET /api/v1/moments` (newest first).
pub fn moments(s: &AppState, _: &Req) -> HResult {
    s.v1.need("moments")?;
    if let Some(r) = super::recorder::of(s) {
        return super::recorder::moments(r);
    }
    let g = s.v1.lock();
    let items: Vec<Value> = g
        .mock
        .moments
        .iter()
        .rev()
        .map(|m| {
            json!({"moment_id": m.id, "at": format_rfc3339(m.at), "pre_s": m.pre_s,
                   "post_s": m.post_s, "state": if m.done { "done" } else { "pending" },
                   "clip_ids": m.clip_ids})
        })
        .collect();
    ok(&items)
}

#[derive(Deserialize)]
struct NotEventReq {
    ids: Vec<String>,
}

/// `POST /api/v1/files/not-event {"ids"}`.
pub fn not_event(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("not_event")?;
    if let Some(r) = super::recorder::of(s) {
        return super::recorder::not_event(r, req);
    }
    let b: NotEventReq = parse_body(&req.body)?;
    if b.ids.len() > super::files::MAX_BATCH {
        return Err(invalid_value("at most 500 ids"));
    }
    let sd = v1.dev.sd_root().to_path_buf();
    let mut moved = HashMap::new();
    let mut failed = serde_json::Map::new();
    for id in &b.ids {
        let f = |code: &str, msg: &str| json!({"code": code, "message": msg});
        let Some((cat, files)) = clip_files(&sd, id) else {
            failed.insert(id.clone(), f("invalid_value", "not a clip id"));
            continue;
        };
        let tc = id
            .split('/')
            .nth(1)
            .map(|b| &b[..b.len().min(2)])
            .unwrap_or("");
        if cat != Category::Event || !matches!(tc, "EV" | "MK") {
            failed.insert(id.clone(), f("invalid_value", "only EV and MK clips"));
            continue;
        }
        if files.is_empty() {
            failed.insert(id.clone(), f("not_found", "no such clip"));
            continue;
        }
        let mut new_id = String::new();
        for (_, name) in files {
            let Ok(c) = ClipName::parse(&name) else {
                continue;
            };
            let mut no = c.clone();
            no.type_code = "NO".into();
            new_id = format!("Normal/{}", no.base());
            let target = sd.join(no.path(Category::Normal, FolderKind::Recording));
            let comp = companions(&sd, Category::Event, &name);
            if target.exists() {
                // A marked copy of a clip that is still in Normal.
                let _ =
                    std::fs::remove_file(sd.join(c.path(Category::Event, FolderKind::Recording)));
                for p in comp {
                    let _ = std::fs::remove_file(p);
                }
                continue;
            }
            for kind in [
                FolderKind::Recording,
                FolderKind::LowRes,
                FolderKind::Thumbnail,
            ] {
                let (from, to) = if kind == FolderKind::Thumbnail {
                    (
                        c.thumbnail_path(Category::Event),
                        no.thumbnail_path(Category::Normal),
                    )
                } else {
                    (
                        c.path(Category::Event, kind),
                        no.path(Category::Normal, kind),
                    )
                };
                let (from, to) = (sd.join(from), sd.join(to));
                if from.exists() {
                    if let Some(d) = to.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    let _ = std::fs::rename(&from, &to);
                }
            }
            let (m, sig) = c.manifest_paths(Category::Event);
            let _ = std::fs::remove_file(sd.join(m));
            let _ = std::fs::remove_file(sd.join(sig));
        }
        moved.insert(id.clone(), new_id);
    }
    if !moved.is_empty() {
        v1.emit(EventKind::NotEvent {
            moved: moved.clone(),
        });
    }
    ok(&json!({"moved": moved, "failed": failed}))
}

// ------------------------------------------------------------------ debug

pub fn debug_routes(r: &mut Router) {
    use Handler::Blocking;
    r.route(Method::GET, "/api/v1/debug/fifo", Blocking(debug_fifo));
    r.route(Method::POST, "/api/v1/debug/state", Blocking(debug_state));
    r.route(Method::POST, "/api/v1/debug/event", Blocking(debug_event));
    r.route(
        Method::POST,
        "/api/v1/debug/clock-jump",
        Blocking(debug_clock_jump),
    );
    r.route(
        Method::POST,
        "/api/v1/debug/sd-latency",
        Blocking(debug_sd_latency),
    );
    r.route(
        Method::POST,
        "/api/v1/debug/pairing/open",
        Blocking(debug_pairing_open),
    );
    r.route(
        Method::POST,
        "/api/v1/debug/pairing/approve",
        Blocking(debug_pairing_approve),
    );
    r.route(
        Method::POST,
        "/api/v1/debug/pairing/deny",
        Blocking(debug_pairing_deny),
    );
    r.route(
        Method::POST,
        "/api/v1/debug/web-login/open",
        Blocking(debug_login_open),
    );
}

fn debug_fifo(s: &AppState, _: &Req) -> HResult {
    let log = s
        .mock
        .as_ref()
        .and_then(|m| m.fifo_log())
        .unwrap_or_default();
    ok(&log)
}

fn debug_state(s: &AppState, req: &Req) -> HResult {
    let st: Status = parse_body(&req.body)?;
    s.v1.lock().mock.overrides = st.clone();
    s.v1.set_status(st);
    ok(&json!({"ok": true}))
}

fn debug_event(s: &AppState, req: &Req) -> HResult {
    let kind: EventKind = parse_body(&req.body)?;
    if kind == EventKind::Unknown {
        return Err(invalid_value("unknown event kind"));
    }
    s.v1.emit(kind);
    ok(&json!({"ok": true}))
}

#[derive(Deserialize)]
struct ClockJump {
    by_s: i64,
}

fn debug_clock_jump(s: &AppState, req: &Req) -> HResult {
    let b: ClockJump = parse_body(&req.body)?;
    let Some(m) = &s.mock else {
        return Err(not_found("mock only"));
    };
    m.shift_clock(b.by_s);
    ok(&json!({"ok": true, "now": unix_now() + m.clock_shift()}))
}

#[derive(Deserialize)]
struct SdLatency {
    ms: u64,
}

fn debug_sd_latency(s: &AppState, req: &Req) -> HResult {
    let b: SdLatency = parse_body(&req.body)?;
    s.v1.sd_latency_ms
        .store(b.ms, std::sync::atomic::Ordering::Relaxed);
    ok(&json!({"ok": true}))
}

fn debug_pairing_open(s: &AppState, _: &Req) -> HResult {
    let o = pairing::open_pairing(&s.v1);
    ok(&json!({"code": o.code, "qr": o.qr.ok(), "expires_in_s": o.expires_in_s}))
}

fn debug_pairing_answer(s: &AppState, approve: bool) -> HResult {
    if pairing::answer_pairing(&s.v1, approve) {
        ok(&json!({"ok": true}))
    } else {
        Err(super::http::ApiError::new(
            409,
            "pairing_closed",
            "no phone is waiting for approval",
        ))
    }
}

fn debug_pairing_approve(s: &AppState, _: &Req) -> HResult {
    debug_pairing_answer(s, true)
}

fn debug_pairing_deny(s: &AppState, _: &Req) -> HResult {
    debug_pairing_answer(s, false)
}

fn debug_login_open(s: &AppState, _: &Req) -> HResult {
    ok(&json!({"code": pairing::open_login(&s.v1)}))
}
