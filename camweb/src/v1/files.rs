//! Files (API.md §8): clip listing grouped by clip with cursor pagination, the summary,
//! delete with companions and protection, media download at low I/O priority, thumbnails,
//! incident manifests (§9.3) and GPS logs. Names and paths are parsed by `dtt_core::media`.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dtt_core::encoding::{b64u, unb64u};
use dtt_core::incident::ManifestEnvelope;
use dtt_core::media::{
    CLIP_EXTENSIONS, Camera, Category, ClipName, FolderKind, MediaPath, camera_folder, downsample,
    is_gps_log_name, parse_gps_log,
};
use dtt_core::time::format_rfc3339;
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap};
use hyper::{Request, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::http::{ApiError, HResult, invalid_value, not_found, ok, parse_body};
use super::{V1, ctx_of};
use crate::files::{media_kind, summarize_media};
use crate::httputil::{Body, Query, Resp, attachment_disposition, set, set_static};
use crate::router::{BoxFut, Params, Req};
use crate::serve_content::{HttpRange, Source, serve_content};
use crate::state::AppState;

/// A file modified this recently while recording may still be written (as the Go camweb).
pub const IN_USE_WINDOW: Duration = Duration::from_secs(90);
/// Most downloads at once (§8.4).
pub const MAX_DOWNLOADS: usize = 2;
/// Read size for downloads (≤ 256 KiB, §8.4).
pub const CHUNK: usize = 128 << 10;
/// A download paused for SD latency is closed after this long.
pub const MAX_PAUSE: Duration = Duration::from_secs(30);
/// Delete and not-event batches.
pub const MAX_BATCH: usize = 500;

pub(crate) fn sd_ok(v1: &V1) -> Result<(), ApiError> {
    if v1.dev.sd_mounted() {
        Ok(())
    } else {
        Err(ApiError::new(503, "sd_missing", "no SD card").retry_after(10))
    }
}

fn mtime_ns(md: &std::fs::Metadata) -> i128 {
    match md.modified().map(|m| m.duration_since(UNIX_EPOCH)) {
        Ok(Ok(d)) => d.as_nanos() as i128,
        Ok(Err(e)) => -(e.duration().as_nanos() as i128),
        Err(_) => 0,
    }
}

fn mtime_s(md: &std::fs::Metadata) -> i64 {
    (mtime_ns(md).div_euclid(1_000_000_000)) as i64
}

/// True while the recorder may still append: modified less than 90 s ago while recording
/// (API.md §8.2 keeps today's 90 s protection window). A date in the future counts within the
/// same window only: after the clock was corrected backwards, closed clips may carry dates hours
/// ahead, while each write to an open one gives it the corrected time.
pub fn growing(md: &std::fs::Metadata, recording: bool) -> bool {
    recording
        && match md.modified().map(|m| SystemTime::now().duration_since(m)) {
            Ok(Ok(age)) => age < IN_USE_WINDOW,
            Ok(Err(ahead)) => ahead.duration() < IN_USE_WINDOW,
            Err(_) => true,
        }
}

/// Strong `ETag` of a closed file.
pub fn etag(md: &std::fs::Metadata) -> String {
    format!("\"{}-{}\"", md.len(), mtime_ns(md))
}

// ----------------------------------------------------------------- listing

/// One clip in a listing.
struct Clip {
    category: Category,
    name: ClipName,
    /// Files present per camera (the recording's file name).
    files: Vec<(Camera, String)>,
}

impl Clip {
    fn key(&self) -> (String, u32, String) {
        (
            self.name.local_time.to_string(),
            self.name.index,
            self.name.base(),
        )
    }

    fn id(&self) -> String {
        format!("{}/{}", self.category.folder(), self.name.base())
    }
}

fn encode_cursor(k: &(String, u32, String)) -> String {
    b64u(format!("{}|{}|{}", k.0, k.1, k.2).as_bytes())
}

fn decode_cursor(c: &str) -> Option<(String, u32, String)> {
    let s = String::from_utf8(unb64u(c)?).ok()?;
    let mut p = s.splitn(3, '|');
    Some((
        p.next()?.to_owned(),
        p.next()?.parse().ok()?,
        p.next()?.to_owned(),
    ))
}

fn read_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default()
}

fn gather(sd: &Path, cats: &[Category], cams: &[Camera]) -> Vec<Clip> {
    let mut by_id: BTreeMap<(String, String), Clip> = BTreeMap::new();
    for &cat in cats {
        for &cam in cams {
            for n in read_names(&sd.join(cat.folder()).join(cam.folder())) {
                let Ok(c) = ClipName::parse(&n) else { continue };
                if c.camera != cam {
                    continue;
                }
                let key = (cat.folder().to_owned(), c.base());
                by_id
                    .entry(key)
                    .or_insert_with(|| Clip {
                        category: cat,
                        name: c.clone(),
                        files: Vec::new(),
                    })
                    .files
                    .push((cam, n));
            }
        }
    }
    let mut v: Vec<Clip> = by_id.into_values().collect();
    for c in &mut v {
        c.files.sort_by_key(|(cam, _)| *cam == Camera::Rear);
    }
    v.sort_by_key(|c| std::cmp::Reverse(c.key()));
    v
}

#[derive(Serialize)]
struct FileJson {
    camera: &'static str,
    name: String,
    path: String,
    size_bytes: u64,
    modified_at: String,
    kind: &'static str,
    growing: bool,
    thumb: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    low_res_path: Option<String>,
}

fn manifest_exists(sd: &Path, cat: Category, name: &str) -> bool {
    ClipName::parse(name).is_ok_and(|c| sd.join(c.manifest_paths(cat).0).exists())
}

/// The `reason` of a protected clip file (`gsensor`, `parking`, `manual`, `marked`) from its
/// Incident manifest, or from the header line of the manifest journal (`.manifest.partial`)
/// while the clip is still written. Marked moments are `EV` files on the card, as the stock
/// recorder's own locked clips, so the reason is what tells them apart (API.md §9.1).
fn saved_reason(sd: &Path, cat: Category, name: &str) -> Option<String> {
    let manifest = sd.join(ClipName::parse(name).ok()?.manifest_paths(cat).0);
    let text = std::fs::read_to_string(&manifest).ok().or_else(|| {
        let journal = std::fs::read_to_string(manifest.with_extension("partial")).ok()?;
        journal.lines().next().map(str::to_owned)
    })?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.get("reason")?
        .as_str()
        .filter(|r| matches!(*r, "gsensor" | "parking" | "manual" | "marked"))
        .map(str::to_owned)
}

/// Time a listing may spend reading clip lengths that are not cached yet; past it, the rest
/// of the page goes out without `duration_s` (optional, §8.2) and a later listing fills them.
pub const DURATION_BUDGET: Duration = Duration::from_secs(3);

fn clip_json(v1: &V1, sd: &Path, c: &Clip, recording: bool, until: Instant) -> Value {
    let mut files = Vec::new();
    let mut hashed = false;
    let mut duration = None;
    for (cam, n) in &c.files {
        let path = format!("{}/{}/{}", c.category.folder(), cam.folder(), n);
        let Ok(md) = std::fs::metadata(sd.join(&path)) else {
            continue;
        };
        let Ok(cn) = ClipName::parse(n) else { continue };
        let low = cn.path(c.category, FolderKind::LowRes);
        let kind = media_kind(n);
        if duration.is_none() && kind == "video" {
            let full = sd.join(&path);
            duration = match crate::files::cached_duration(&full) {
                Some(d) => Some(d),
                None if Instant::now() < until => crate::files::mp4_duration_cached(&full),
                None => None,
            };
        }
        hashed |= manifest_exists(sd, c.category, n);
        files.push(FileJson {
            camera: cam.api_name(),
            name: n.clone(),
            size_bytes: md.len(),
            modified_at: format_rfc3339(v1.sys_to_utc(mtime_s(&md))),
            kind: if kind.is_empty() { "video" } else { kind },
            growing: growing(&md, recording),
            thumb: sd.join(cn.thumbnail_path(c.category)).exists(),
            low_res_path: sd.join(&low).exists().then_some(low),
            path,
        });
    }
    let tc = c.name.type_code.as_str();
    let reason = match tc {
        // Written by an earlier recorderd; marked moments are `EV` now (CAMERA-ISSUES R16).
        "MK" => Some("marked".to_owned()),
        // Why an EV clip was saved is in its manifest (or, while it is written, the journal),
        // which only recorderd (and the mock) write; the stock recorder does not say.
        "EV" if v1.has("moments") => Some(
            c.files
                .iter()
                .find_map(|(_, n)| saved_reason(sd, c.category, n))
                .unwrap_or_else(|| "gsensor".to_owned()),
        ),
        _ => None,
    };
    let mut o = json!({
        "id": c.id(), "category": c.category.folder(), "type": tc,
        "local_time": c.name.local_time.to_string(), "index": c.name.index,
        "protected": c.category == Category::Event || hashed, "hashed": hashed,
        "files": files,
    });
    if let Some(d) = duration {
        o["duration_s"] = json!((d * 1000.0).round() / 1000.0);
    }
    if v1.has("telemetry") {
        let rel = dtt_core::telemetry::sidecar_path(c.category, &c.name.base());
        o["telemetry"] = json!(sd.join(rel).exists());
    }
    if let Some(r) = reason {
        o["reason"] = json!(r);
    }
    o
}

fn parse_limit(q: &Query) -> Result<usize, ApiError> {
    match q.get("limit") {
        "" => Ok(50),
        l => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=200).contains(n))
            .ok_or_else(|| invalid_value("limit must be 1-200")),
    }
}

/// `GET /api/v1/files?category=&camera=all|front|rear&limit=&cursor=`.
pub fn list(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("files")?;
    sd_ok(v1)?;
    let q = &req.query;
    let cats: Vec<Category> = match q.get("category") {
        "" => Category::ALL.to_vec(),
        c => vec![Category::from_folder(c).ok_or_else(|| invalid_value("unknown category"))?],
    };
    let cams: Vec<Camera> = match q.get("camera") {
        "" | "all" => vec![Camera::Front, Camera::Rear],
        c => vec![Camera::from_api_name(c).ok_or_else(|| invalid_value("unknown camera"))?],
    };
    let limit = parse_limit(q)?;
    let after = match q.get("cursor") {
        "" => None,
        c => Some(decode_cursor(c).ok_or_else(|| invalid_value("bad cursor"))?),
    };
    let sd = v1.dev.sd_root();
    let all = gather(sd, &cats, &cams);
    let total = all.len();
    let page: Vec<&Clip> = all
        .iter()
        .filter(|c| after.as_ref().is_none_or(|a| c.key() < *a))
        .take(limit + 1)
        .collect();
    let more = page.len() > limit;
    let page = &page[..page.len().min(limit)];
    let (recording, _) = v1.dev.recording();
    let until = Instant::now() + DURATION_BUDGET;
    let items: Vec<Value> = page
        .iter()
        .map(|c| clip_json(v1, sd, c, recording, until))
        .collect();
    let next = if more {
        page.last().map(|c| encode_cursor(&c.key()))
    } else {
        None
    };
    ok(&json!({"items": items, "next_cursor": next, "total": total}))
}

/// `GET /api/v1/files/summary`.
pub fn summary(s: &AppState, _: &Req) -> HResult {
    s.v1.need("files")?;
    sd_ok(&s.v1)?;
    ok(&summarize_media(s.v1.dev.sd_root()))
}

// ------------------------------------------------------------------ delete

#[derive(Deserialize, Default)]
struct DeleteReq {
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    include_protected: bool,
}

fn fail(code: &str, message: &str) -> Value {
    json!({"code": code, "message": message})
}

/// Every file of a clip id (`Category/BASE`): `(camera, recording file name)`.
pub fn clip_files(sd: &Path, id: &str) -> Option<(Category, Vec<(Camera, String)>)> {
    let (cat, base) = id.split_once('/')?;
    let cat = Category::from_folder(cat)?;
    let mut out = Vec::new();
    for cam in [Camera::Front, Camera::Rear] {
        for n in read_names(&sd.join(cat.folder()).join(cam.folder())) {
            if let Ok(c) = ClipName::parse(&n)
                && c.base() == base
                && c.camera == cam
            {
                out.push((cam, n));
            }
        }
    }
    Some((cat, out))
}

/// The companion files of a recording: low-res, thumbnail, manifest and signature.
pub fn companions(sd: &Path, cat: Category, name: &str) -> Vec<PathBuf> {
    let Ok(c) = ClipName::parse(name) else {
        return Vec::new();
    };
    let (m, sig) = c.manifest_paths(cat);
    [
        c.path(cat, FolderKind::LowRes),
        c.thumbnail_path(cat),
        m,
        sig,
    ]
    .iter()
    .map(|p| sd.join(p))
    .collect()
}

/// Checks and removes one recording with its companions.
fn delete_one(
    sd: &Path,
    cat: Category,
    cam: Camera,
    name: &str,
    recording: bool,
    include_protected: bool,
) -> Result<(), Value> {
    let full = sd.join(cat.folder()).join(cam.folder()).join(name);
    let md = std::fs::metadata(&full).map_err(|_| fail("not_found", "no such file"))?;
    if growing(&md, recording) {
        return Err(fail("file_in_use", "the file is still being recorded"));
    }
    let hashed = manifest_exists(sd, cat, name);
    if (cat == Category::Event || hashed) && !include_protected {
        return Err(fail("protected", "protected clip; set include_protected"));
    }
    std::fs::remove_file(&full).map_err(|e| fail("unavailable", &e.to_string()))?;
    for p in companions(sd, cat, name) {
        let _ = std::fs::remove_file(p);
    }
    drop_telemetry_if_last(sd, cat, name);
    Ok(())
}

/// Removes the clip's telemetry sidecar once its last recording is gone (API.md §8.5).
fn drop_telemetry_if_last(sd: &Path, cat: Category, name: &str) {
    let Ok(c) = ClipName::parse(name) else {
        return;
    };
    let base = c.base();
    let left = [Camera::Front, Camera::Rear].iter().any(|cam| {
        CLIP_EXTENSIONS.iter().any(|ext| {
            sd.join(cat.folder())
                .join(cam.folder())
                .join(format!("{base}{}.{ext}", cam.letter()))
                .exists()
        })
    });
    // Only its own path: a same-key sidecar elsewhere belongs to a copy that still exists
    // (perfd's cleanup removes true orphans).
    if !left {
        let _ = std::fs::remove_file(sd.join(dtt_core::telemetry::sidecar_path(cat, &base)));
    }
}

/// `POST /api/v1/files/delete {"paths", "ids", "include_protected"}`.
pub fn delete(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("files")?;
    sd_ok(v1)?;
    if let Some(r) = super::recorder::of(s) {
        return super::recorder::delete(r, req);
    }
    let b: DeleteReq = parse_body(&req.body)?;
    if b.paths.len() + b.ids.len() > MAX_BATCH {
        return Err(invalid_value("at most 500 entries"));
    }
    let sd = v1.dev.sd_root();
    let (recording, _) = v1.dev.recording();
    let mut deleted = Vec::new();
    let mut failed = serde_json::Map::new();
    for p in &b.paths {
        let r = match MediaPath::parse(p) {
            Some(MediaPath::Recording {
                category,
                kind: FolderKind::Recording,
                camera,
                name,
            }) => delete_one(sd, category, camera, &name, recording, b.include_protected),
            Some(MediaPath::Recording { .. }) => Err(fail(
                "invalid_value",
                "companions are deleted with their recording",
            )),
            _ => Err(fail("invalid_value", "not a recording path")),
        };
        match r {
            Ok(()) => deleted.push(p.clone()),
            Err(e) => {
                failed.insert(p.clone(), e);
            }
        }
    }
    for id in &b.ids {
        let r = match clip_files(sd, id) {
            None => Err(fail("invalid_value", "not a clip id")),
            Some((_, files)) if files.is_empty() => Err(fail("not_found", "no such clip")),
            Some((cat, files)) => {
                // Check every file first so a clip is not half deleted.
                let mut res = Ok(());
                for (cam, n) in &files {
                    let full = sd.join(cat.folder()).join(cam.folder()).join(n);
                    if let Ok(md) = std::fs::metadata(&full)
                        && growing(&md, recording)
                    {
                        res = Err(fail("file_in_use", "the clip is still being recorded"));
                    }
                }
                res.and_then(|()| {
                    files.iter().try_for_each(|(cam, n)| {
                        delete_one(sd, cat, *cam, n, recording, b.include_protected)
                    })
                })
            }
        };
        match r {
            Ok(()) => deleted.push(id.clone()),
            Err(e) => {
                failed.insert(id.clone(), e);
            }
        }
    }
    ok(&json!({"deleted": deleted, "failed": failed}))
}

// ------------------------------------------------------------------ media

/// Holds a download slot; dropping it frees the slot.
struct DownloadSlot(Arc<AppState>);

impl Drop for DownloadSlot {
    fn drop(&mut self) {
        self.0.v1.downloads.fetch_sub(1, Ordering::AcqRel);
        let s = self.0.clone();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move { super::events::update_activity(&s.v1) });
        }
    }
}

fn take_slot(s: &Arc<AppState>) -> Result<DownloadSlot, ApiError> {
    let n = s.v1.downloads.fetch_add(1, Ordering::AcqRel);
    if n >= MAX_DOWNLOADS {
        s.v1.downloads.fetch_sub(1, Ordering::AcqRel);
        return Err(ApiError::new(503, "busy", "two downloads are running").retry_after(5));
    }
    Ok(DownloadSlot(s.clone()))
}

pub(crate) fn sd_slow(v1: &V1) -> bool {
    v1.sd_latency_ms.load(Ordering::Relaxed) > super::SD_LATENCY_LIMIT_MS
}

/// Idle I/O class for the calling thread while reading (Linux; no-op elsewhere).
pub(crate) struct IdleIo;

impl IdleIo {
    pub(crate) fn enter() -> IdleIo {
        #[cfg(target_os = "linux")]
        // SAFETY: ioprio_set(IOPRIO_WHO_PROCESS, 0 = this thread, IOPRIO_CLASS_IDLE << 13).
        unsafe {
            libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
        }
        IdleIo
    }
}

impl Drop for IdleIo {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        // SAFETY: back to the default class (IOPRIO_CLASS_NONE).
        unsafe {
            libc::syscall(libc::SYS_ioprio_set, 1, 0, 0);
        }
    }
}

fn read_chunk(f: &mut File, buf_len: usize) -> io::Result<Vec<u8>> {
    let _io = IdleIo::enter();
    let mut buf = vec![0u8; buf_len];
    let mut n = 0;
    while n < buf_len {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    buf.truncate(n);
    Ok(buf)
}

/// Streams `part` of `f` in ≤ 128 KiB chunks read at idle I/O priority, pausing while the SD
/// card is slow (up to 30 s), and stopping on revocation or a 30 s client stall.
async fn stream(
    s: Arc<AppState>,
    mut f: File,
    part: HttpRange,
    tx: mpsc::Sender<Bytes>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
    slot: DownloadSlot,
    patches: Vec<u64>,
) {
    let _slot = slot;
    let res =
        tokio::task::spawn_blocking(move || f.seek(SeekFrom::Start(part.start)).map(|_| f)).await;
    let Ok(Ok(mut f)) = res else { return };
    let mut left = part.length;
    while left > 0 {
        if *cancel.borrow() {
            return;
        }
        if sd_slow(&s.v1) {
            s.v1.throttled.store(true, Ordering::Relaxed);
            super::events::update_activity(&s.v1);
            let since = Instant::now();
            while sd_slow(&s.v1) {
                if since.elapsed() >= MAX_PAUSE || *cancel.borrow() {
                    s.v1.throttled.store(false, Ordering::Relaxed);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            s.v1.throttled.store(false, Ordering::Relaxed);
            super::events::update_activity(&s.v1);
        }
        let n = CHUNK.min(left as usize);
        let res = tokio::task::spawn_blocking(move || read_chunk(&mut f, n).map(|b| (f, b))).await;
        let Ok(Ok((f2, mut buf))) = res else { return };
        f = f2;
        crate::rearfix::apply(&mut buf, part.start + (part.length - left), &patches);
        if buf.is_empty() {
            return; // truncated: the client sees a short body
        }
        left -= buf.len() as u64;
        tokio::select! {
            r = tokio::time::timeout(MAX_PAUSE, tx.send(Bytes::from(buf))) => {
                if !matches!(r, Ok(Ok(()))) { return; }
            }
            _ = cancel.changed() => return,
        }
    }
}

/// `GET /api/v1/media/{path}`.
pub fn media(s: Arc<AppState>, req: Request<Incoming>, params: Params) -> BoxFut {
    Box::pin(async move {
        let v1 = &s.v1;
        v1.need("files")?;
        let ctx = ctx_of(&req);
        let rel = params.get("path").to_owned();
        let mp = MediaPath::parse(&rel).ok_or_else(|| not_found("no such media file"))?;
        if matches!(
            mp,
            MediaPath::Recording {
                kind: FolderKind::Thumbnail | FolderKind::Hashes,
                ..
            }
        ) {
            return Err(not_found("no such media file"));
        }
        let st = s.clone();
        let full = v1.dev.sd_root().join(mp.to_string());
        let rear_fix = match &mp {
            MediaPath::Recording {
                category,
                kind: FolderKind::Recording,
                camera: Camera::Rear,
                name,
            } => Some((*category, name.clone())),
            _ => None,
        };
        let opened = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
            sd_ok(&st.v1)?;
            // Quick Look on macOS needs the stock rear file's extra track hidden; camweb
            // cannot write the card, so the download gets it hidden in the stream.
            let patches = rear_fix.map_or_else(Vec::new, |(category, name)| {
                crate::rearfix::download_patches(st.v1.dev.sd_root(), category, Camera::Rear, &name)
            });
            let f = File::open(&full).map_err(|_| not_found("no such media file"))?;
            let md = f.metadata().map_err(|_| not_found("no such media file"))?;
            if !md.is_file() {
                return Err(not_found("no such media file"));
            }
            let (rec, _) = st.v1.dev.recording();
            let grow = growing(&md, rec);
            Ok((f, md, rec, grow, patches))
        })
        .await
        .map_err(|_| super::http::internal("internal error"))??;
        let (f, md, recording, grow, patches) = opened;
        let slot = take_slot(&s)?;
        if sd_slow(v1) {
            return Err(
                ApiError::new(503, "sd_busy", "the recorder needs the SD card").retry_after(5),
            );
        }
        super::events::update_activity(v1);
        let name = match &mp {
            MediaPath::GpsLog(n) => n.clone(),
            MediaPath::Recording { name, .. } => name.clone(),
        };
        let mut h = HeaderMap::new();
        if Query::parse(req.uri().query().unwrap_or("")).get("download") == "1" {
            set(
                &mut h,
                header::CONTENT_DISPOSITION,
                &attachment_disposition(&name),
            );
        }
        let grow = grow || matches!(mp, MediaPath::GpsLog(_)) && recording;
        if grow {
            set_static(&mut h, "cache-control", "no-store");
        } else {
            set_static(&mut h, "cache-control", "private, max-age=86400");
            set(&mut h, header::ETAG, &etag(&md));
        }
        let cancel = v1.cancel_rx(ctx.kid());
        let modtime = Some(mtime_s(&md));
        let size = md.len();
        let st = s.clone();
        let src = Source::Lazy(Box::new(move |part: HttpRange| {
            let (tx, rx) = mpsc::channel::<Bytes>(2);
            tokio::spawn(stream(st, f, part, tx, cancel, slot, patches));
            Body::Chan(rx)
        }));
        let r = serve_content(req.method(), req.headers(), h, &name, modtime, size, src).await;
        Ok(no_body_416(r))
    })
}

/// API.md §2.3: 416 has no body.
fn no_body_416(mut r: Resp) -> Resp {
    if r.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        *r.body_mut() = Body::empty();
        let h = r.headers_mut();
        h.remove(header::CONTENT_TYPE);
        h.remove("x-content-type-options");
        set(h, header::CONTENT_LENGTH, "0");
    }
    r
}

/// The recording a `thumb`/`manifest` path names.
fn recording_of(rel: &str) -> Result<(Category, ClipName), ApiError> {
    match MediaPath::parse(rel) {
        Some(MediaPath::Recording {
            category,
            kind: FolderKind::Recording,
            name,
            ..
        }) => Ok((
            category,
            ClipName::parse(&name).map_err(|_| not_found("not a clip"))?,
        )),
        _ => Err(not_found("not a recording path")),
    }
}

/// `GET /api/v1/thumb/{path}` (feature `thumbs`).
pub fn thumb(s: Arc<AppState>, req: Request<Incoming>, params: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("thumbs")?;
        let (cat, cn) = recording_of(params.get("path"))?;
        let full = s.v1.dev.sd_root().join(cn.thumbnail_path(cat));
        let opened = tokio::task::spawn_blocking(move || {
            let f = File::open(&full).ok()?;
            let md = f.metadata().ok()?;
            md.is_file().then_some((f, md))
        })
        .await
        .ok()
        .flatten();
        let Some((f, md)) = opened else {
            return Err(ApiError::new(
                404,
                "no_thumbnail",
                "no thumbnail for this clip",
            ));
        };
        let mut h = HeaderMap::new();
        set_static(&mut h, "cache-control", "private, max-age=86400");
        set_static(&mut h, "content-type", "image/jpeg");
        set(&mut h, header::ETAG, &etag(&md));
        let src = Source::File(tokio::fs::File::from_std(f));
        let r = serve_content(
            req.method(),
            req.headers(),
            h,
            "thumb.jpg",
            Some(mtime_s(&md)),
            md.len(),
            src,
        )
        .await;
        Ok(no_body_416(r))
    })
}

/// `GET /api/v1/manifest/{path}` (feature `incident`).
pub fn manifest(s: &AppState, req: &Req) -> HResult {
    s.v1.need("incident")?;
    let (cat, cn) = recording_of(req.params.get("path"))?;
    let sd = s.v1.dev.sd_root();
    let (m, sig) = cn.manifest_paths(cat);
    let not_hashed = || ApiError::new(404, "not_hashed", "this clip has no manifest");
    let mb = std::fs::read(sd.join(m)).map_err(|_| not_hashed())?;
    let sb: [u8; 64] = std::fs::read(sd.join(sig))
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(not_hashed)?;
    let kid = serde_json::from_slice::<Value>(&mb)
        .ok()
        .and_then(|v| v["device_key_id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| s.v1.lock().identity.device_key.key_id());
    ok(&ManifestEnvelope::new(&mb, &sb, &kid))
}

// -------------------------------------------------------------------- GPS

/// `GET /api/v1/gps`: logs at the SD root, newest first.
pub fn gps_list(s: &AppState, _: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("gps")?;
    sd_ok(v1)?;
    let sd = v1.dev.sd_root();
    let mut logs: Vec<(i64, String, u64)> = read_names(sd)
        .into_iter()
        .filter(|n| is_gps_log_name(n))
        .filter_map(|n| {
            let md = std::fs::metadata(sd.join(&n)).ok()?;
            Some((mtime_s(&md), n, md.len()))
        })
        .collect();
    logs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let items: Vec<Value> = logs
        .into_iter()
        .map(|(m, n, size)| {
            json!({"name": n, "size_bytes": size,
                   "modified_at": format_rfc3339(v1.sys_to_utc(m))})
        })
        .collect();
    ok(&items)
}

/// `GET /api/v1/gps/{name}/points?max=5000`.
pub fn gps_points(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("gps")?;
    let name = req.params.get("name");
    if !is_gps_log_name(name) {
        return Err(not_found("not a GPS log name"));
    }
    let max = match req.query.get("max") {
        "" => 5000,
        m => m
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=20_000).contains(n))
            .ok_or_else(|| invalid_value("max must be 1-20000"))?,
    };
    sd_ok(v1)?;
    let text =
        std::fs::read(v1.dev.sd_root().join(name)).map_err(|_| not_found("no such GPS log"))?;
    let pts = parse_gps_log(&String::from_utf8_lossy(&text));
    let out: Vec<Value> = downsample(&pts, max)
        .into_iter()
        .map(|p| json!({"t": p.t, "lat": p.lat, "lon": p.lon, "speed": p.speed, "heading": p.heading}))
        .collect();
    ok(&out)
}

/// Folder of a camera's recordings in a category (helper for mock mode).
pub fn camera_dir(sd: &Path, cat: Category, kind: FolderKind, cam: Camera) -> PathBuf {
    sd.join(cat.folder()).join(camera_folder(kind, cam))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Marked moments are `EV` files; the reason comes from the manifest, or from the journal
    /// header while the clip is written (CAMERA-ISSUES R16).
    #[test]
    fn saved_reason_from_the_manifest_or_the_journal() {
        let sd = std::env::temp_dir().join(format!("camweb-reason-{}", std::process::id()));
        let h = sd.join("Event/.h_Front");
        std::fs::create_dir_all(&h).unwrap();
        let name = "EV20261220-090000-000007F.mp4";
        // Nothing yet.
        assert_eq!(saved_reason(&sd, Category::Event, name), None);
        // Being written: the journal's header line (fragment lines follow).
        std::fs::write(
            h.join(format!("{name}.manifest.partial")),
            "{\"v\":1,\"clip_id\":\"Event/EV20261220-090000-000007\",\"reason\":\"marked\"}\n\
             {\"i\":0,\"sha256\":\"00\"}\n",
        )
        .unwrap();
        assert_eq!(
            saved_reason(&sd, Category::Event, name).as_deref(),
            Some("marked")
        );
        // Signed: the manifest wins.
        std::fs::write(
            h.join(format!("{name}.manifest.json")),
            "{\n \"reason\": \"parking\"\n}\n",
        )
        .unwrap();
        assert_eq!(
            saved_reason(&sd, Category::Event, name).as_deref(),
            Some("parking")
        );
        // An unknown reason is not reported.
        std::fs::write(
            h.join(format!("{name}.manifest.json")),
            "{\"reason\":\"x\"}",
        )
        .unwrap();
        assert_eq!(saved_reason(&sd, Category::Event, name), None);
        let _ = std::fs::remove_dir_all(&sd);
    }
}
