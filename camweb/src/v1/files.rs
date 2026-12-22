//! Files (API.md §8; the listing itself is [`super::listing`]): the summary, delete with
//! companions and protection, media download at low I/O priority, the fragment index,
//! thumbnails, incident manifests (§9.3) and GPS logs. Names and paths are parsed by
//! `dtt_core::media`.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dtt_core::incident::ManifestEnvelope;
use dtt_core::media::{
    CLIP_EXTENSIONS, Camera, Category, ClipIndex, ClipName, FolderKind, MediaPath, camera_folder,
    downsample, is_gps_log_name, parse_gps_log,
};
use dtt_core::time::format_rfc3339;
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap};
use hyper::{Request, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::http::{ApiError, HResult, invalid_value, not_found, ok, parse_body};
use super::{V1, ctx_of};
use crate::files::summarize_media;
use crate::httputil::{Body, Query, Resp, attachment_disposition, set, set_static};
use crate::router::{BoxFut, Params, Req};
use crate::serve_content::{HttpRange, Source, serve_content};
use crate::state::AppState;

/// A file modified this recently while recording may still be written (as the Go camweb).
pub const IN_USE_WINDOW: Duration = Duration::from_secs(90);
/// The same with recorderd once it has said that it does not record: by the next time it is
/// asked it may have begun again.
pub const JUST_STOPPED: Duration = Duration::from_secs(10);
/// Most downloads at once (§8.4).
pub const MAX_DOWNLOADS: usize = 2;
/// How long a download waits for one of them to end. A player that seeks closes one connection
/// and opens the next at once, and a lost packet can put the two in the other order here.
const SLOT_WAIT: Duration = Duration::from_secs(1);
/// How long a lookup of a clip's fragments waits for the one before it.
const WALK_WAIT: Duration = Duration::from_secs(3);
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

pub(crate) fn mtime_s(md: &std::fs::Metadata) -> i64 {
    (mtime_ns(md).div_euclid(1_000_000_000)) as i64
}

/// True while the recorder may still append: modified less than `window` ago
/// ([`V1::open_file_age`]; API.md §8.2 keeps today's 90 s while recording). A date in the
/// future counts within the same window only: after the clock was corrected backwards, closed
/// clips may carry dates hours ahead, while each write to an open one gives it the corrected
/// time.
pub fn growing(md: &std::fs::Metadata, window: Duration) -> bool {
    !window.is_zero()
        && match md.modified().map(|m| SystemTime::now().duration_since(m)) {
            Ok(Ok(age)) => age < window,
            Ok(Err(ahead)) => ahead.duration() < window,
            Err(_) => true,
        }
}

/// The card's FAT keeps a file's time in steps of 2 s. The kernel has the exact one until it
/// drops the file from memory, and the rounded one after that.
const FAT_STEP_NS: i128 = 2_000_000_000;

/// Strong `ETag` of a closed file: the same whether its time comes from memory or the card.
pub fn etag(md: &std::fs::Metadata) -> String {
    let ns = mtime_ns(md);
    format!("\"{}-{}\"", md.len(), ns - ns.rem_euclid(FAT_STEP_NS))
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

fn manifest_exists(sd: &Path, cat: Category, name: &str) -> bool {
    ClipName::parse(name).is_ok_and(|c| sd.join(c.manifest_paths(cat).0).exists())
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
    window: Duration,
    include_protected: bool,
) -> Result<(), Value> {
    let full = sd.join(cat.folder()).join(cam.folder()).join(name);
    let md = std::fs::metadata(&full).map_err(|_| fail("not_found", "no such file"))?;
    if growing(&md, window) {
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
    let window = v1.open_file_age();
    let mut deleted = Vec::new();
    let mut failed = serde_json::Map::new();
    for p in &b.paths {
        let r = match MediaPath::parse(p) {
            Some(MediaPath::Recording {
                category,
                kind: FolderKind::Recording,
                camera,
                name,
            }) => delete_one(sd, category, camera, &name, window, b.include_protected),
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
                        && growing(&md, window)
                    {
                        res = Err(fail("file_in_use", "the clip is still being recorded"));
                    }
                }
                res.and_then(|()| {
                    files.iter().try_for_each(|(cam, n)| {
                        delete_one(sd, cat, *cam, n, window, b.include_protected)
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
struct DownloadSlot {
    s: Arc<AppState>,
    /// Tells powerd that a clip is sent; closing it lets go.
    _lock: Option<File>,
}

impl Drop for DownloadSlot {
    fn drop(&mut self) {
        self.s.v1.downloads.fetch_sub(1, Ordering::AcqRel);
        self.s.v1.slot_freed.notify_one();
        let s = self.s.clone();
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
    Ok(DownloadSlot {
        s: s.clone(),
        _lock: s.v1.cfg.download_lock.as_deref().and_then(lock_shared),
    })
}

/// The file `p` (made if missing) with a shared lock. Without it a download is only slower.
/// powerd looks at the lock by taking it for a moment, so a miss tries again.
fn lock_shared(p: &Path) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = File::options()
        .create(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
        .ok()?;
    (0..3)
        .any(|_| match f.try_lock_shared() {
            Ok(()) => true,
            Err(_) => {
                std::thread::yield_now();
                false
            }
        })
        .then_some(f)
}

/// [`take_slot`], waiting up to [`SLOT_WAIT`] for one.
async fn wait_for_slot(s: &Arc<AppState>) -> Result<DownloadSlot, ApiError> {
    let until = tokio::time::Instant::now() + SLOT_WAIT;
    loop {
        let e = match take_slot(s) {
            Ok(slot) => return Ok(slot),
            Err(e) => e,
        };
        let freed = tokio::time::timeout_at(until, s.v1.slot_freed.notified());
        if freed.await.is_err() {
            return Err(e);
        }
    }
}

/// The card holds the downloads up: the mock's latency only. recorderd's `sd.state` `slow` says
/// that its writes take long, not that it falls behind, and a download at full speed makes them
/// take longer: a player that went by it would stop again and again on a healthy card. What a
/// download may take from the recorder is bounded by its I/O class and what it reads ahead.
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

/// Buffers of one download, [`CHUNK`] bytes each and used again and again: what has been read
/// and not yet been given to the kernel is never more than this.
const BUFFERS: usize = 6;

/// How often a reader that waits looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(250);

/// A buffer on its way to the client. Dropped (sent, or the client is gone) it goes back to the
/// reader.
struct Chunk {
    buf: Vec<u8>,
    len: usize,
    back: std_mpsc::Sender<Vec<u8>>,
}

impl AsRef<[u8]> for Chunk {
    fn as_ref(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        let _ = self.back.send(std::mem::take(&mut self.buf));
    }
}

/// The download's slot, held by its reader and by its response body: whichever ends first
/// frees it. The body goes as soon as the client closes the connection, also while the reader
/// waits for the card.
#[derive(Clone)]
struct SharedSlot(Arc<Mutex<Option<DownloadSlot>>>);

impl SharedSlot {
    fn new(slot: DownloadSlot) -> SharedSlot {
        SharedSlot(Arc::new(Mutex::new(Some(slot))))
    }
}

impl Drop for SharedSlot {
    fn drop(&mut self) {
        let slot = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(slot);
    }
}

/// Reads one download on a thread of its own, up to [`BUFFERS`] chunks ahead of the network, at
/// idle I/O priority. Ends when the client is gone, its key is revoked, the card has been slow
/// or the client has taken nothing for [`MAX_PAUSE`].
struct Reader {
    s: Arc<AppState>,
    f: File,
    part: HttpRange,
    patches: Vec<u64>,
    tx: mpsc::Sender<Bytes>,
    cancel: tokio::sync::watch::Receiver<bool>,
}

impl Reader {
    fn unwanted(&self) -> bool {
        *self.cancel.borrow() || self.tx.is_closed()
    }

    /// Waits while the card is slow; false when the download has to end.
    fn card_is_free(&self) -> bool {
        let v1 = &self.s.v1;
        if !sd_slow(v1) {
            return true;
        }
        v1.paused.fetch_add(1, Ordering::Relaxed);
        super::events::update_activity(v1);
        let since = Instant::now();
        while sd_slow(v1) && since.elapsed() < MAX_PAUSE && !self.unwanted() {
            std::thread::sleep(LOOK);
        }
        v1.paused.fetch_sub(1, Ordering::Relaxed);
        super::events::update_activity(v1);
        !sd_slow(v1)
    }

    /// The next buffer the client is done with; `None` when the download has to end.
    fn sent(&self, back: &std_mpsc::Receiver<Vec<u8>>) -> Option<Vec<u8>> {
        let since = Instant::now();
        while since.elapsed() < MAX_PAUSE {
            if let Ok(b) = back.recv_timeout(LOOK) {
                return Some(b);
            }
            if self.unwanted() {
                return None;
            }
        }
        None
    }

    fn run(self) {
        let _io = IdleIo::enter();
        let (to_reader, back) = std_mpsc::channel();
        let mut made = 0;
        let mut pos = self.part.start;
        let end = pos + self.part.length;
        while pos < end {
            if self.unwanted() || !self.card_is_free() {
                return;
            }
            let n = CHUNK.min(usize::try_from(end - pos).unwrap_or(CHUNK));
            let mut buf = match back.try_recv() {
                Ok(b) => b,
                Err(_) if made < BUFFERS => {
                    made += 1;
                    vec![0; n]
                }
                Err(_) => match self.sent(&back) {
                    Some(b) => b,
                    None => return,
                },
            };
            let len = match read_up_to(&self.f, &mut buf[..n], pos) {
                Ok(0) | Err(_) => return, // truncated: the client sees a short body
                Ok(len) => len,
            };
            crate::rearfix::apply(&mut buf[..len], pos, &self.patches);
            pos += len as u64;
            let chunk = Chunk {
                buf,
                len,
                back: to_reader.clone(),
            };
            // Never full: it has room for every buffer there is.
            if self.tx.try_send(Bytes::from_owner(chunk)).is_err() {
                return;
            }
        }
    }
}

/// Fills `buf` from `pos`, or up to the end of the file.
fn read_up_to(f: &File, buf: &mut [u8], pos: u64) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read_at(&mut buf[n..], pos + n as u64) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Starts the reader of `part` of `f`; the body it feeds.
fn stream(
    s: Arc<AppState>,
    f: File,
    part: HttpRange,
    cancel: tokio::sync::watch::Receiver<bool>,
    slot: DownloadSlot,
    patches: Vec<u64>,
) -> Body {
    let (tx, rx) = mpsc::channel::<Bytes>(BUFFERS);
    let slot = SharedSlot::new(slot);
    let held = slot.clone();
    let reader = Reader {
        s,
        f,
        part,
        patches,
        tx,
        cancel,
    };
    let rt = tokio::runtime::Handle::current();
    // Without a thread the body ends at once, and the client sees a short one.
    let _ = std::thread::Builder::new()
        .name("media-read".into())
        .stack_size(128 << 10)
        .spawn(move || {
            // Freeing the slot tells the status about it on the runtime.
            let _rt = rt.enter();
            let _slot = slot;
            reader.run();
        });
    Body::Held(rx, Box::new(held))
}

/// `ETag` of a recording as its download has it: none while it is being written.
fn media_etag(v1: &V1, md: &std::fs::Metadata) -> Option<String> {
    (!growing(md, v1.open_file_age())).then(|| etag(md))
}

fn sd_busy() -> ApiError {
    ApiError::new(503, "sd_busy", "the recorder needs the SD card").retry_after(5)
}

/// Set when dropped: the client is gone and nobody waits for the answer.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// `GET /api/v1/index/{path}` (feature `clip_index`): where the fragments of a recording are.
/// One small read a fragment, never the media, for one clip at a time, and none while the
/// recorder needs the card or once the client has closed the connection.
pub fn index(s: Arc<AppState>, _: Request<Incoming>, params: Params) -> BoxFut {
    Box::pin(async move {
        let v1 = &s.v1;
        v1.need("clip_index")?;
        let mp = match MediaPath::parse(params.get("path")) {
            Some(
                mp @ MediaPath::Recording {
                    kind: FolderKind::Recording | FolderKind::LowRes,
                    ..
                },
            ) => mp,
            _ => return Err(not_found("not a recording path")),
        };
        // The one before is often of the same phone, which has just closed it.
        let turn = tokio::time::timeout(WALK_WAIT, v1.index_walk.clone().lock_owned())
            .await
            .map_err(|_| sd_busy().retry_after(1))?;
        let gone = Gone(Arc::default());
        let (st, stop) = (s.clone(), gone.0.clone());
        tokio::task::spawn_blocking(move || {
            // Until the last read is done, also when the client does not wait for it.
            let _turn = turn;
            walk(&st.v1, &mp, &stop)
        })
        .await
        .map_err(|_| super::http::internal("internal error"))?
    })
}

/// Reads the index of `mp`, until `stop` is set.
fn walk(v1: &V1, mp: &MediaPath, stop: &AtomicBool) -> HResult {
    sd_ok(v1)?;
    // Told of as every clip opened here, so that a format finds it closed; dropped after the file.
    let _open = v1.lengths.open().ok_or_else(sd_busy)?;
    let f = File::open(v1.dev.sd_root().join(mp.to_string()))
        .map_err(|_| not_found("no such recording"))?;
    let md = f
        .metadata()
        .ok()
        .filter(std::fs::Metadata::is_file)
        .ok_or_else(|| not_found("no such recording"))?;
    crate::lengths::random_access(&f);
    let _io = IdleIo::enter();
    let mut stopped = false;
    let go = || {
        stopped = stop.load(Ordering::Relaxed) || sd_slow(v1) || !v1.lengths.usable();
        !stopped
    };
    match crate::files::clip_index(&f, md.len(), go) {
        Ok(ix) => ok(&ClipIndex {
            etag: media_etag(v1, &md),
            ..ix
        }),
        Err(_) if stopped => Err(sd_busy()),
        Err(e) if crate::files::is_bad_file(&e) => Err(ApiError::new(
            422,
            "not_fragmented",
            format!("no fragments to index: {e}"),
        )),
        Err(e) => Err(super::http::internal(format!("SD card: {e}"))),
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
        let is_log = matches!(mp, MediaPath::GpsLog(_));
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
            let etag = media_etag(&st.v1, &md).filter(|_| {
                // A log is one file for the whole drive.
                !is_log || st.v1.open_file_age() < IN_USE_WINDOW
            });
            Ok((f, md, etag, patches))
        })
        .await
        .map_err(|_| super::http::internal("internal error"))??;
        let (f, md, etag, patches) = opened;
        let slot = wait_for_slot(&s).await?;
        if sd_slow(v1) {
            return Err(sd_busy());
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
        if let Some(etag) = etag {
            set_static(&mut h, "cache-control", "private, max-age=86400");
            set(&mut h, header::ETAG, &etag);
        } else {
            set_static(&mut h, "cache-control", "no-store");
        }
        let cancel = v1.cancel_rx(ctx.kid());
        let modtime = Some(mtime_s(&md));
        let size = md.len();
        let st = s.clone();
        let src = Source::Lazy(Box::new(move |part: HttpRange| {
            stream(st, f, part, cancel, slot, patches)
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

    #[test]
    fn an_etag_does_not_change_when_the_card_rounds_the_time() {
        let p = std::env::temp_dir().join(format!("camweb-etag-{}", std::process::id()));
        let f = File::create(&p).unwrap();
        f.set_len(1000).unwrap();
        let at = |ns: u64| {
            f.set_modified(UNIX_EPOCH + Duration::from_nanos(ns))
                .unwrap();
            etag(&f.metadata().unwrap())
        };
        let on_card = at(1_797_584_400_000_000_000);
        assert_eq!(on_card, "\"1000-1797584400000000000\"");
        assert_eq!(at(1_797_584_401_681_231_000), on_card);
        assert_ne!(at(1_797_584_402_000_000_000), on_card);
        std::fs::remove_file(p).unwrap();
    }

    /// powerd's look at the lock (`powerd::clock`) fails while any download holds it.
    #[test]
    fn the_download_lock_is_held_until_the_last_download_ends() {
        let p = std::env::temp_dir().join(format!("camweb-lock-{}", std::process::id()));
        let (a, b) = (lock_shared(&p).unwrap(), lock_shared(&p).unwrap());
        let free = || File::open(&p).unwrap().try_lock().is_ok();
        assert!(!free());
        drop(a);
        assert!(!free());
        drop(b);
        assert!(free());
        std::fs::remove_file(p).unwrap();
    }
}
