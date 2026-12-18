//! Voice packs (API.md §10.6, CONTRACTS "Voice prompts"): which pack the camera speaks its
//! prompts from, installing one from a phone, and going back to the built-in one.
//!
//! - Built-in: `/customer/.dtt/voice/en.dttvoice` on the camera ([`super::V1Config::voice_builtin`]).
//! - Active: `<data>/voice/active.dttvoice` when a phone installed a pack, else the built-in.
//!   It is written as `active.dttvoice.tmp`, fsynced and renamed, so `recorderd` (which
//!   re-reads the pack when its mtime changes) never sees half a pack.
//!
//! The format and its checks are `dtt_core::voicepack`. A pack is checked in full before
//! anything is written. Packs on disk are checked again when they change (size, mtime or
//! inode): a missing or damaged file counts as absent and is logged once, never an error, so
//! `GET` keeps working on a camera whose built-in pack has not been made yet.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use dtt_core::voicepack::{self, MAX_PACK_BYTES, PackError, REQUIRED_CLIPS};
use hyper::Request;
use hyper::body::Incoming;
use serde_json::{Value, json};

use super::http::{ApiError, HResult, internal, ok};
use super::{V1, ctx_of};
use crate::logx::log;
use crate::router::{BoxFut, Params, Req};
use crate::state::AppState;

/// Directory of the active pack, inside the data directory.
pub const VOICE_DIR: &str = "voice";
/// The active pack.
pub const ACTIVE_FILE: &str = "active.dttvoice";
/// Its temp file while it is written.
pub const ACTIVE_TMP: &str = "active.dttvoice.tmp";
/// What `GET` reports for the built-in pack when the firmware has none (or a damaged one).
pub const BUILTIN_LANGUAGE: &str = "en";
pub const BUILTIN_LABEL: &str = "English";
/// A body over the limit is read (and dropped) up to this much, so the client gets the 413
/// instead of a reset connection; beyond it the connection is closed.
const DRAIN_LIMIT: usize = 4 * MAX_PACK_BYTES;

/// What camweb knows of one pack file.
#[derive(Debug, Clone, PartialEq)]
struct Desc {
    id: String,
    language: String,
    label: String,
    source: String,
    clips: usize,
}

impl Desc {
    fn of(p: &voicepack::Pack) -> Desc {
        Desc {
            id: p.id.clone(),
            language: p.header.language.clone(),
            label: p.header.label.clone(),
            source: p.header.source.clone(),
            clips: p.header.clips.len(),
        }
    }
}

/// Identity of a file on disk: when it changes, the file is checked again.
type FileKey = (u64, u64, Option<SystemTime>);

fn file_key(m: &std::fs::Metadata) -> FileKey {
    (m.len(), m.ino(), m.modified().ok())
}

/// One pack file and what was found in it last time.
#[derive(Debug)]
struct Slot {
    path: Option<PathBuf>,
    /// `None`: not looked at yet, or absent.
    key: Option<FileKey>,
    desc: Option<Desc>,
    /// The file was missing last time (logged once until it appears).
    missing_logged: bool,
}

impl Slot {
    fn new(path: Option<PathBuf>) -> Slot {
        Slot {
            path,
            key: None,
            desc: None,
            missing_logged: false,
        }
    }

    /// The pack's description, checking the file again only when it changed. `log_missing`:
    /// log (once) when the file does not exist.
    fn load(&mut self, what: &str, log_missing: bool) -> Option<Desc> {
        let path = self.path.as_ref()?;
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                if (log_missing || e.kind() != io::ErrorKind::NotFound) && !self.missing_logged {
                    log(&format!("voice: no {what} pack at {}: {e}", path.display()));
                    self.missing_logged = true;
                }
                self.key = None;
                self.desc = None;
                return None;
            }
        };
        self.missing_logged = false;
        let key = file_key(&meta);
        if self.key == Some(key) {
            return self.desc.clone();
        }
        let desc = if meta.len() > MAX_PACK_BYTES as u64 {
            Err(PackError::TooLarge.reason())
        } else {
            std::fs::read(path)
                .map_err(|e| e.to_string())
                .and_then(|b| voicepack::parse(&b).map_err(|e| e.reason()))
                .map(|p| Desc::of(&p))
        };
        self.key = Some(key);
        self.desc = match desc {
            Ok(d) => Some(d),
            Err(reason) => {
                log(&format!(
                    "voice: {what} pack {} ignored: {reason}",
                    path.display()
                ));
                None
            }
        };
        self.desc.clone()
    }

    /// Records a pack just written, so it is not read back.
    fn set(&mut self, desc: Desc) {
        let key = self
            .path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| file_key(&m));
        self.key = key;
        self.desc = key.map(|_| desc);
    }
}

struct Packs {
    builtin: Slot,
    active: Slot,
}

/// The voice packs of one camweb process. One lock serialises reads, installs and resets.
pub struct Voice {
    dir: PathBuf,
    packs: Mutex<Packs>,
}

impl Voice {
    /// `data_dir`: camweb's data directory (`/data`); `builtin`: the firmware's pack.
    pub fn new(data_dir: &Path, builtin: Option<PathBuf>) -> Voice {
        let dir = data_dir.join(VOICE_DIR);
        Voice {
            packs: Mutex::new(Packs {
                builtin: Slot::new(builtin),
                active: Slot::new(Some(dir.join(ACTIVE_FILE))),
            }),
            dir,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Packs> {
        self.packs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Checks the firmware's pack once at startup and logs what was found, so the log shows
    /// whether the vendor image carries an intact built-in pack. A missing or damaged file is
    /// logged by [`Slot::load`]; without a built-in path (mock mode) nothing is logged.
    pub fn log_builtin(&self) {
        let mut p = self.lock();
        if let Some(d) = p.builtin.load("built-in", true)
            && let Some(path) = &p.builtin.path
        {
            log(&format!(
                "voice: built-in pack {} ({}, {} clips, {}) at {}",
                d.label,
                d.language,
                d.clips,
                d.id,
                path.display()
            ));
        }
    }

    /// Path of the active pack file (present only while a phone's pack is active).
    pub fn active_path(&self) -> PathBuf {
        self.dir.join(ACTIVE_FILE)
    }

    /// The `GET /api/v1/voice` document.
    pub fn document(&self) -> Value {
        let mut p = self.lock();
        Self::document_in(&mut p)
    }

    fn document_in(p: &mut Packs) -> Value {
        let builtin = p.builtin.load("built-in", true);
        let active = p.active.load("active", false);
        let builtin_json = match &builtin {
            Some(d) => json!({"id": d.id, "language": d.language, "label": d.label}),
            None => json!({"id": null, "language": BUILTIN_LANGUAGE, "label": BUILTIN_LABEL}),
        };
        let active_json = match (&active, &builtin) {
            (Some(d), _) => json!({"id": d.id, "language": d.language, "label": d.label,
                                   "source": d.source, "builtin": false, "clips": d.clips}),
            (None, Some(d)) => json!({"id": d.id, "language": d.language, "label": d.label,
                                      "source": d.source, "builtin": true, "clips": d.clips}),
            (None, None) => json!({"id": null, "language": BUILTIN_LANGUAGE,
                                   "label": BUILTIN_LABEL, "source": null, "builtin": true,
                                   "clips": 0}),
        };
        json!({"active": active_json, "builtin": builtin_json, "required": REQUIRED_CLIPS,
               "max_bytes": MAX_PACK_BYTES})
    }

    /// Checks `pack` in full, then makes it the active pack (atomically). Installing the pack
    /// that is already active changes nothing; installing the built-in pack is a reset.
    /// Returns the `GET` document.
    pub fn install(&self, pack: &[u8]) -> Result<Value, ApiError> {
        let parsed = voicepack::parse(pack).map_err(pack_error)?;
        let mut p = self.lock();
        let builtin = p.builtin.load("built-in", true);
        let active = p.active.load("active", false);
        let builtin_id = builtin.as_ref().map(|d| d.id.as_str());
        let active_id = active.as_ref().map(|d| d.id.as_str()).or(builtin_id);
        if active_id == Some(parsed.id.as_str()) {
            return Ok(Self::document_in(&mut p));
        }
        if builtin_id == Some(parsed.id.as_str()) {
            self.remove_active(&mut p)
                .map_err(|e| internal(format!("voice pack: {e}")))?;
            log("voice: built-in pack installed (active pack removed)");
            return Ok(Self::document_in(&mut p));
        }
        write_active(&self.dir, pack).map_err(|e| {
            log(&format!("voice: writing the pack: {e}"));
            internal(format!("voice pack: {e}"))
        })?;
        let desc = Desc::of(&parsed);
        log(&format!(
            "voice: installed {} ({}, {} clips, {})",
            desc.label, desc.language, desc.clips, desc.id
        ));
        p.active.set(desc);
        Ok(Self::document_in(&mut p))
    }

    /// Removes the active pack (if any): the built-in pack speaks again. Returns the `GET`
    /// document.
    pub fn reset(&self) -> io::Result<Value> {
        let mut p = self.lock();
        self.remove_active(&mut p)?;
        Ok(Self::document_in(&mut p))
    }

    fn remove_active(&self, p: &mut Packs) -> io::Result<()> {
        let path = self.active_path();
        match std::fs::remove_file(&path) {
            Ok(()) => {
                if let Ok(d) = File::open(&self.dir) {
                    let _ = d.sync_all();
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let _ = std::fs::remove_file(self.dir.join(ACTIVE_TMP));
        p.active = Slot::new(Some(path));
        Ok(())
    }
}

/// Writes the active pack: `active.dttvoice.tmp`, fsync, rename, fsync the directory
/// (CONTRACTS). The directory is 0700 and the file 0600, like the rest of the data directory.
fn write_active(dir: &Path, bytes: &[u8]) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let tmp = dir.join(ACTIVE_TMP);
    let res = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, dir.join(ACTIVE_FILE))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res?;
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn too_large() -> ApiError {
    ApiError::new(
        413,
        "too_large",
        format!("a voice pack is at most {MAX_PACK_BYTES} bytes"),
    )
}

/// 400 `bad_voice_pack` with `details.reason` (413 `too_large` for an oversized pack).
fn pack_error(e: PackError) -> ApiError {
    if e == PackError::TooLarge {
        return too_large();
    }
    let reason = e.reason();
    ApiError::new(
        400,
        "bad_voice_pack",
        format!("voice pack refused: {reason}"),
    )
    .details(json!({ "reason": reason }))
}

/// `GET /api/v1/voice`.
pub fn status(s: &AppState, _: &Req) -> HResult {
    s.v1.need("voice")?;
    ok(&s.v1.voice.document())
}

/// `DELETE /api/v1/voice/pack`: the built-in pack again.
pub fn reset(s: &AppState, _: &Req) -> HResult {
    s.v1.need("voice")?;
    match s.v1.voice.reset() {
        Ok(doc) => {
            log("voice: active pack removed, built-in pack active");
            ok(&doc)
        }
        Err(e) => Err(internal(format!("voice pack: {e}"))),
    }
}

/// Factory reset: removes the phone's pack.
pub fn factory_reset(v1: &V1) {
    if let Err(e) = v1.voice.reset() {
        log(&format!("factory reset: voice pack: {e}"));
    }
}

/// `PUT /api/v1/voice/pack` (body: the pack, at most [`MAX_PACK_BYTES`]). Async so the
/// signature is checked before the body is read; the body hash is checked once it is in.
pub fn install(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("voice")?;
        let ctx = ctx_of(&req);
        let hint = super::http::hdr(req.headers(), "content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let mut buf = Vec::with_capacity(hint.min(MAX_PACK_BYTES));
        let mut total = 0usize;
        let mut body = req.into_body();
        loop {
            use hyper::body::Body as _;
            let frame =
                std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await;
            let Some(frame) = frame else { break };
            let Ok(frame) = frame else {
                return Err(super::http::bad_request("upload interrupted"));
            };
            let Ok(data) = frame.into_data() else {
                continue;
            };
            total += data.len();
            if total > MAX_PACK_BYTES {
                buf = Vec::new();
                if total > DRAIN_LIMIT {
                    break;
                }
                continue;
            }
            buf.extend_from_slice(&data);
        }
        if total > MAX_PACK_BYTES {
            return Err(too_large());
        }
        if let Some(v) = &ctx.verified {
            v.check_body(&dtt_core::encoding::sha256(&buf))
                .map_err(ApiError::from)?;
        }
        let st = s.clone();
        let doc = tokio::task::spawn_blocking(move || st.v1.voice.install(&buf))
            .await
            .map_err(|_| internal("internal error"))??;
        ok(&doc)
    })
}
