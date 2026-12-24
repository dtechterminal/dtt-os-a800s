//! Updates (API.md §11): resumable chunked upload, status, cancel and install.
//!
//! camweb owns upload, resume and the API states; the package format, its verification and
//! the install belong to `dtt-updater` (updater/README.md), reached through its socket
//! ([`super::updater`], camweb `-updater-socket`, on demand through the supervisor). Without
//! it the feature is absent on the camera (501).
//!
//! - **Staging.** A package is streamed chunk by chunk to `<staging>/<sha256>.pkg`. The staging
//!   directory is the first of these that has room and where camweb can write: the RAM disk
//!   `/run/dtt-update`, `/data/update` (`-update-data-dir`), the card's `.dtt-update` (all are
//!   the updater's staging directories). On the camera only root can write the mounted card, so
//!   it comes last. The first chunk checks the free space for the whole package (plus 1 MiB)
//!   and removes older staged packages first; 507 `no_space` when no place has room.
//! - **Completion.** camweb checks the SHA-256 of the whole file, then asks the updater to
//!   `verify` it: `verified` with the manifest's version, or `failed` with the updater's code
//!   (the file is then removed).
//! - **Install.** The updater's progress lines become `installing` with `progress_pct`; a slot
//!   package ends in `restarting` (the updater reboots the camera into the trial slot), a
//!   service package in `idle` with the new version.
//! - **Status.** `armed` and `current` come from the updater's `status` (asked when
//!   `GET /update` comes, at most every 5 s, and before an upload starts); `armed` is left out
//!   while the updater has not answered.
//!
//! Mock mode (no updater configured) simulates it so clients can be developed: a complete
//! package whose SHA-256 matches becomes `verified` (version `mock-<first 8 hex>`), unless it
//! starts with `dtt-mock-fail:<code>`, which fails with that code; `install` walks through
//! `installing` and `restarting` back to `idle` with the new version.
//!
//! `armed` (`GET /api/v1/update`): whether this camera can install slot packages, i.e. our
//! A/B boot script is in its U-Boot environment (`dtt-updater status` `armed`; an SD install of
//! a current `FW_DR2800.bin` arms it, updater/README.md). Every release package is a slot
//! package, so while it is false an upload is refused at its first chunk (409 `not_armed`)
//! instead of after the whole package. An add-on (`?addon=1`; navd, updater/README.md
//! "Add-ons") needs no boot script and is taken anyway: whether the package is one, the
//! updater decides. The mock is armed; tests clear [`UpdateState::armed`].

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dtt_core::encoding::{hex, is_lower_hex};
use dtt_core::events::{EventKind, Status, UpdateSection};
use hyper::body::Incoming;
use hyper::{Request, StatusCode};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::http::{ApiError, HResult, invalid_value, json as json_resp, not_found, ok, parse_body};
use super::updater::{self, CallError, UpdaterCfg};
use super::{V1, auth, ctx_of};
use crate::logx::log;
use crate::router::{BoxFut, Params, Req};
use crate::state::AppState;

/// Largest upload chunk.
pub const MAX_CHUNK: u64 = 4 << 20;
/// Largest package.
pub const MAX_PACKAGE: u64 = 256 << 20;
/// Room left free besides the package when staging it.
const SPACE_MARGIN: u64 = 1 << 20;
/// `GET /update` asks the updater's status at most this often.
const STATUS_EVERY: Duration = Duration::from_secs(5);

/// Updater state, as `GET /api/v1/update` reports it.
#[derive(Debug, Clone)]
pub struct UpdateState {
    /// `idle|receiving|verifying|verified|installing|restarting|failed`.
    pub state: String,
    pub upload: Option<Upload>,
    /// `(version, sha256)` of the verified package.
    pub staged: Option<(String, String)>,
    pub progress_pct: Option<f64>,
    pub code: Option<String>,
    /// A chunk is being written.
    pub writing: bool,
    /// Slot packages can be installed (our boot script is in the environment).
    pub armed: bool,
    /// `armed` is known (always in mock mode; with the updater once it has answered).
    pub armed_known: bool,
    /// `(version, counter)` the updater reports (`None`: the mock's, from the prefs).
    pub current: Option<(String, u64)>,
    /// When the updater's status was last asked (whether it answered or not).
    pub asked: Option<Instant>,
}

impl Default for UpdateState {
    fn default() -> Self {
        UpdateState::new(false)
    }
}

impl UpdateState {
    /// `real`: the updater answers for `armed` and `current` (mock mode: armed).
    pub fn new(real: bool) -> Self {
        UpdateState {
            state: "idle".into(),
            upload: None,
            staged: None,
            progress_pct: None,
            code: None,
            writing: false,
            armed: !real,
            armed_known: !real,
            current: None,
            asked: None,
        }
    }
}

/// Asks the updater to remove an add-on.
pub fn remove_addon(v1: &V1, name: &str) -> Result<(), ApiError> {
    {
        let g = v1.lock();
        if matches!(
            g.update.state.as_str(),
            "verifying" | "installing" | "restarting"
        ) {
            return Err(ApiError::new(409, "busy", "the updater is busy"));
        }
    }
    let Some(cfg) = updater_cfg(v1) else {
        return Err(ApiError::new(503, "updater_unavailable", "no updater"));
    };
    updater::remove_addon(cfg, name)
        .map(|_| ())
        .map_err(|e| match e {
            // It answered: not the same as an updater that does not.
            CallError::Failed { .. } => {
                log(&format!("update: remove {name}: {e}"));
                ApiError::new(
                    500,
                    "internal",
                    format!("the updater could not remove it: {e}"),
                )
            }
            e => unavailable(&e),
        })
}

/// 409 `not_armed`: the camera's boot environment has no A/B boot script yet.
fn not_armed() -> ApiError {
    ApiError::new(
        409,
        "not_armed",
        "this camera needs a one-time setup over the SD card before it can take updates",
    )
}

#[derive(Debug, Clone)]
pub struct Upload {
    pub sha256: String,
    pub size: u64,
    pub received: u64,
    /// The staged file (`<staging>/<sha256>.pkg`).
    pub path: PathBuf,
    /// An add-on (`?addon=1`): installed without the A/B boot script.
    pub addon: bool,
}

fn updater_cfg(v1: &V1) -> Option<&UpdaterCfg> {
    v1.cfg.updater.as_ref()
}

/// The staging directories in the order they are tried: `update_dir` if set, else the
/// updater's in RAM (where the image has one) and on `/data`, then the card's `.dtt-update`
/// (when mounted).
fn staging_dirs(v1: &V1) -> Vec<PathBuf> {
    if let Some(d) = &v1.cfg.update_dir {
        return vec![d.clone()];
    }
    let mut v = Vec::new();
    if let Some(c) = updater_cfg(v1) {
        // Only the mounted RAM disk: never a directory of our own making beside it.
        v.extend(c.ram_staging.clone().filter(|d| d.is_dir()));
        v.extend(c.data_staging.clone());
    }
    if v1.dev.sd_mounted() {
        v.push(v1.dev.sd_root().join(".dtt-update"));
    }
    v
}

/// Free bytes where `dir` is (or would be created).
fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    let mut d = dir;
    loop {
        if d.exists() {
            return crate::sys::sd_free_bytes(d).ok().map(|(free, _)| free);
        }
        d = d.parent()?;
    }
}

/// Whether `name` is a staged package (`<64 hex>.pkg`).
fn is_package_name(name: &str) -> bool {
    name.strip_suffix(".pkg")
        .is_some_and(|h| is_lower_hex(h, 64))
}

/// Removes staged packages other than `keep` from every staging directory (a package left
/// by an install that rebooted, a cancelled or failed upload).
fn clean_staged(v1: &V1, keep: Option<&std::path::Path>) {
    for d in staging_dirs(v1) {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name();
            if is_package_name(&name.to_string_lossy()) && Some(p.as_path()) != keep {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

/// Where a new package of `total` bytes is staged: the first staging directory with room where
/// its file can be made.
fn pick_staging(v1: &V1, sha: &str, total: u64) -> Result<PathBuf, ApiError> {
    let dirs = staging_dirs(v1);
    if dirs.is_empty() {
        return Err(
            ApiError::new(503, "sd_missing", "no SD card to stage the package").retry_after(10),
        );
    }
    clean_staged(v1, None);
    let need = total + SPACE_MARGIN;
    let mut full = false;
    let mut last = None;
    for d in &dirs {
        // An unknown free space (an odd file system) is tried; the write reports a full one.
        if free_bytes(d).is_some_and(|f| f < need) {
            full = true;
            continue;
        }
        let p = d.join(format!("{sha}.pkg"));
        match std::fs::create_dir_all(d).and_then(|()| std::fs::File::create(&p)) {
            Ok(_) => return Ok(p),
            Err(e) => last = Some(e),
        }
    }
    match last {
        Some(e) if !full => Err(super::http::internal(format!("staging: {e}"))),
        _ => Err(ApiError::new(
            507,
            "no_space",
            "not enough free space on the camera for the package",
        )
        .details(json!({"needed_bytes": need}))),
    }
}

/// 503 `updater_unavailable`: the updater did not answer (or could not be started).
fn unavailable(e: &CallError) -> ApiError {
    log(&format!("update: {e}"));
    ApiError::new(503, "updater_unavailable", "the updater does not answer").retry_after(10)
}

/// Asks the updater's status and records `armed` and `current`.
fn refresh(v1: &V1, cfg: &UpdaterCfg) -> Result<(), CallError> {
    v1.lock().update.asked = Some(Instant::now());
    let st = updater::status(cfg)?;
    let mut g = v1.lock();
    if let Some(a) = st["armed"].as_bool() {
        g.update.armed = a;
        g.update.armed_known = true;
    }
    if let Some(v) = st["current"]["version"].as_str() {
        g.update.current = Some((v.to_owned(), st["current"]["counter"].as_u64().unwrap_or(0)));
    }
    Ok(())
}

/// 503 `heat` from step 2 (recorderd boots; the status section's step is the mock's).
fn heat_refusal(v1: &V1) -> Result<(), ApiError> {
    let g = v1.lock();
    let shown = g.hub.status.thermal.as_ref().and_then(|t| t.step);
    if g.heat_step.max(shown.unwrap_or(0)) >= 2 {
        return Err(ApiError::new(503, "heat", "the camera is too hot").retry_after(60));
    }
    Ok(())
}

/// Sets the state, pushes the `update` section and (for state changes) the event.
fn set_state(v1: &V1, state: &str, progress: Option<f64>, code: Option<&str>, event: bool) {
    let (sec, version) = {
        let mut g = v1.lock();
        g.update.state = state.to_owned();
        g.update.progress_pct = progress;
        g.update.code = code.map(str::to_owned);
        let version = g.update.staged.as_ref().map(|s| s.0.clone());
        (
            UpdateSection {
                state: Some(state.to_owned()),
                version: version.clone(),
                progress_pct: progress,
            },
            version,
        )
    };
    v1.set_status(Status {
        update: Some(sec),
        ..Default::default()
    });
    if event {
        v1.emit(EventKind::Update {
            state: state.to_owned(),
            version,
            code: code.map(str::to_owned),
        });
    }
}

/// `GET /api/v1/update`.
pub fn status(s: &AppState, _: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("update")?;
    if let Some(cfg) = updater_cfg(v1) {
        let (busy, due, idle) = {
            let g = v1.lock();
            (
                matches!(
                    g.update.state.as_str(),
                    "receiving" | "verifying" | "installing" | "restarting"
                ) || g.update.writing,
                g.update.asked.is_none_or(|t| t.elapsed() >= STATUS_EVERY),
                g.update.upload.is_none() && matches!(g.update.state.as_str(), "idle" | "failed"),
            )
        };
        // The updater serves one request at a time: not while it verifies or installs.
        if !busy
            && due
            && let Err(e) = refresh(v1, cfg)
        {
            log(&format!("update: status: {e}"));
        }
        if idle {
            clean_staged(v1, None);
        }
    }
    let g = v1.lock();
    let (version, counter) = match &g.update.current {
        Some((v, c)) => (v.clone(), *c),
        None => (
            g.prefs
                .os_version
                .clone()
                .unwrap_or_else(|| v1.os_version()),
            g.prefs.update_counter,
        ),
    };
    let mut o = json!({
        "state": g.update.state,
        "current": {"version": version, "counter": counter},
    });
    if g.update.armed_known {
        o["armed"] = json!(g.update.armed);
    }
    if let Some((v, sha)) = &g.update.staged {
        o["staged"] = json!({"version": v, "sha256": sha});
    }
    if let Some(p) = g.update.progress_pct {
        o["progress_pct"] = json!(p);
    }
    if let Some(c) = &g.update.code {
        o["code"] = json!(c);
    }
    ok(&o)
}

fn sha_param(p: &Params) -> Result<String, ApiError> {
    let sha = p.get("sha256");
    if !is_lower_hex(sha, 64) {
        return Err(invalid_value("sha256 must be 64 lowercase hex"));
    }
    Ok(sha.to_owned())
}

/// `GET /api/v1/update/package/{sha256}` → `{"received_bytes", "size_bytes"}`.
pub fn progress(s: &AppState, req: &Req) -> HResult {
    s.v1.need("update")?;
    let sha = sha_param(&req.params)?;
    let g = s.v1.lock();
    match g.update.upload.as_ref().filter(|u| u.sha256 == sha) {
        Some(u) => ok(&json!({"received_bytes": u.received, "size_bytes": u.size})),
        None => Err(not_found("no upload of this package")),
    }
}

/// `DELETE /api/v1/update/package/{sha256}`.
pub fn cancel(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("update")?;
    let sha = sha_param(&req.params)?;
    let (found, path) = {
        let mut g = v1.lock();
        if matches!(
            g.update.state.as_str(),
            "verifying" | "installing" | "restarting"
        ) {
            return Err(ApiError::new(409, "busy", "the updater is busy"));
        }
        let up = g.update.upload.as_ref().is_some_and(|u| u.sha256 == sha);
        let staged = g.update.staged.as_ref().is_some_and(|st| st.1 == sha);
        let path = g
            .update
            .upload
            .as_ref()
            .filter(|u| u.sha256 == sha)
            .map(|u| u.path.clone());
        if up {
            g.update.upload = None;
        }
        if staged {
            g.update.staged = None;
        }
        (up || staged, path)
    };
    if !found {
        return Err(not_found("no upload of this package"));
    }
    if let Some(p) = path {
        let _ = std::fs::remove_file(p);
    }
    set_state(v1, "idle", None, None, false);
    ok(&json!({"ok": true}))
}

/// Clears the "chunk being written" flag.
struct Writing(Arc<AppState>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.v1.lock().update.writing = false;
    }
}

/// `PUT /api/v1/update/package/{sha256}?offset=N&size=TOTAL` (body ≤ 4 MiB).
pub fn upload(s: Arc<AppState>, req: Request<Incoming>, params: Params) -> BoxFut {
    Box::pin(async move {
        let v1 = &s.v1;
        v1.need("update")?;
        super::events::fresh(v1).await;
        heat_refusal(v1)?;
        let ctx = ctx_of(&req);
        let sha = sha_param(&params)?;
        let q = crate::httputil::Query::parse(req.uri().query().unwrap_or(""));
        let offset: u64 = q
            .get("offset")
            .parse()
            .map_err(|_| invalid_value("offset is required"))?;
        let size: Option<u64> = match q.get("size") {
            "" => None,
            v => Some(v.parse().map_err(|_| invalid_value("bad size"))?),
        };
        let addon = q.get("addon") == "1";
        // A new upload: the updater's word on `armed`, and a place with room for it.
        let mut fresh: Option<PathBuf> = None;
        if offset == 0 {
            {
                let g = v1.lock();
                if g.update.writing {
                    return Err(ApiError::new(409, "busy", "another chunk is being written"));
                }
                if matches!(
                    g.update.state.as_str(),
                    "verifying" | "installing" | "restarting"
                ) {
                    return Err(ApiError::new(409, "busy", "the updater is busy"));
                }
            }
            if let Some(cfg) = updater_cfg(v1).cloned() {
                let st = s.clone();
                let r = tokio::task::spawn_blocking(move || refresh(&st.v1, &cfg))
                    .await
                    .map_err(|_| super::http::internal("internal error"))?;
                if let Err(e) = r {
                    return Err(unavailable(&e));
                }
            }
            // An add-on is a file next to the running slot: no boot script is needed for it.
            if !addon && !v1.lock().update.armed {
                return Err(not_armed());
            }
            let Some(total) = size else {
                return Err(invalid_value("size is required with offset=0"));
            };
            if total == 0 || total > MAX_PACKAGE {
                return Err(invalid_value("package size out of range"));
            }
            let st = s.clone();
            let sha2 = sha.clone();
            fresh = Some(
                tokio::task::spawn_blocking(move || pick_staging(&st.v1, &sha2, total))
                    .await
                    .map_err(|_| super::http::internal("internal error"))??,
            );
        }
        let (path, _writing) = {
            let mut g = v1.lock();
            if g.update.writing {
                return Err(ApiError::new(409, "busy", "another chunk is being written"));
            }
            if matches!(
                g.update.state.as_str(),
                "verifying" | "installing" | "restarting"
            ) {
                return Err(ApiError::new(409, "busy", "the updater is busy"));
            }
            let cur = g.update.upload.clone().filter(|u| u.sha256 == sha);
            let path = if let Some(path) = fresh {
                g.update.upload = Some(Upload {
                    sha256: sha.clone(),
                    size: size.unwrap_or(0),
                    received: 0,
                    path: path.clone(),
                    addon,
                });
                g.update.staged = None;
                path
            } else {
                let received = cur.as_ref().map_or(0, |u| u.received);
                if cur.is_none() || offset != received {
                    return Err(ApiError::new(
                        409,
                        "upload_offset_mismatch",
                        "offset does not match the bytes received",
                    )
                    .details(json!({"received_bytes": received})));
                }
                cur.map(|u| u.path).unwrap_or_default()
            };
            g.update.writing = true;
            (path, Writing(s.clone()))
        };
        let total = v1.lock().update.upload.as_ref().map_or(0, |u| u.size);
        if offset == 0 {
            set_state(v1, "receiving", Some(0.0), None, false);
        }
        // Stream the chunk to the staging file at `offset`, hashing it.
        let dir = path.parent().map(PathBuf::from).unwrap_or_default();
        let p2 = path.clone();
        let file = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
            std::fs::create_dir_all(&dir)?;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .read(true)
                .truncate(false)
                .open(&p2)?;
            f.set_len(offset)?;
            std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(offset))?;
            Ok(f)
        })
        .await
        .map_err(|_| super::http::internal("internal error"))?
        .map_err(|e| super::http::internal(format!("staging: {e}")))?;
        let mut file = file;
        let mut hasher = Sha256::new();
        let mut body = req.into_body();
        let mut n: u64 = 0;
        let mut err: Option<ApiError> = None;
        loop {
            // A phone that left in the middle of the chunk ends here after `body_wait`: the
            // `Writing` guard must not keep every later upload out.
            let data = match auth::next_data(&mut body, v1.body_wait()).await {
                Ok(Some(d)) => d,
                Ok(None) => break,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            };
            n += data.len() as u64;
            if n > MAX_CHUNK || offset + n > total {
                err = Some(ApiError::new(
                    413,
                    "too_large",
                    "chunk too large or past size",
                ));
                break;
            }
            hasher.update(&data);
            let r = tokio::task::spawn_blocking(move || {
                let res = file.write_all(&data);
                (file, res)
            })
            .await;
            match r {
                Ok((f, Ok(()))) => file = f,
                Ok((_, Err(e))) => {
                    return Err(super::http::internal(format!("staging: {e}")));
                }
                Err(_) => return Err(super::http::internal("internal error")),
            }
        }
        let digest: [u8; 32] = hasher.finalize().into();
        if err.is_none()
            && let Some(v) = &ctx.verified
            && let Err(e) = v.check_body(&digest)
        {
            err = Some(e.into());
        }
        if let Some(e) = err {
            // Not committed: cut the file back to the old offset.
            let _ = tokio::task::spawn_blocking(move || file.set_len(offset)).await;
            return Err(e);
        }
        let _ = tokio::task::spawn_blocking(move || file.sync_data()).await;
        let received = offset + n;
        {
            let mut g = v1.lock();
            if let Some(u) = g.update.upload.as_mut() {
                u.received = received;
            }
        }
        let pct = (received as f64 * 100.0 / total.max(1) as f64 * 10.0).round() / 10.0;
        if received == total {
            set_state(v1, "verifying", None, None, true);
            let st = s.clone();
            let sha2 = sha.clone();
            tokio::task::spawn_blocking(move || verify(&st.v1, &path, &sha2));
        } else {
            set_state(v1, "receiving", Some(pct), None, false);
        }
        Ok(json_resp(
            StatusCode::OK,
            &json!({"received_bytes": received}),
        ))
    })
}

/// The end of a failed package: the file and the upload are dropped.
fn fail(v1: &V1, path: &std::path::Path, code: &str) {
    let _ = std::fs::remove_file(path);
    {
        let mut g = v1.lock();
        g.update.upload = None;
        g.update.staged = None;
    }
    set_state(v1, "failed", None, Some(code), true);
}

/// The API code for a failed updater call.
fn call_code(e: &CallError) -> String {
    match e {
        CallError::Failed { code, .. } => code.clone(),
        CallError::Unavailable(_) => "updater_unavailable".into(),
        CallError::Broken(_) => "io".into(),
    }
}

/// Verification of a complete package: its SHA-256 here, then the updater's `verify` (the
/// mock's rules without an updater).
fn verify(v1: &V1, path: &std::path::Path, sha: &str) {
    let res = (|| -> std::io::Result<(String, Vec<u8>)> {
        let mut f = std::fs::File::open(path)?;
        let mut head = Vec::new();
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 64 << 10];
        loop {
            match f.read(&mut buf)? {
                0 => break,
                k => {
                    if head.len() < 64 {
                        head.extend_from_slice(&buf[..k.min(64 - head.len())]);
                    }
                    h.update(&buf[..k]);
                }
            }
        }
        Ok((hex(&h.finalize()), head))
    })();
    if updater_cfg(v1).is_none() {
        std::thread::sleep(Duration::from_millis(300));
    }
    let (got, head) = match res {
        Ok(x) => x,
        Err(e) => {
            // The card or its reader failed. Kept, the upload would count as complete: the
            // client could never send the package again.
            log(&format!("update: {e}"));
            fail(v1, path, "io");
            return;
        }
    };
    if got != sha {
        fail(v1, path, "bad_hash");
        return;
    }
    if let Some(cfg) = updater_cfg(v1) {
        match updater::verify(cfg, path) {
            Ok(r) => {
                let version = r["version"].as_str().unwrap_or("").to_owned();
                v1.lock().update.staged = Some((version, sha.to_owned()));
                set_state(v1, "verified", None, None, true);
            }
            Err(e) => {
                log(&format!("update: verify: {e}"));
                fail(v1, path, &call_code(&e));
            }
        }
        return;
    }
    if let Some(code) = head.strip_prefix(b"dtt-mock-fail:").map(|r| {
        String::from_utf8_lossy(r)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned()
    }) {
        let code = match code.as_str() {
            "bad_signature" | "rollback" | "wrong_product" | "no_space" | "not_armed" => code,
            _ => "bad_signature".into(),
        };
        set_state(v1, "failed", None, Some(&code), true);
        return;
    }
    v1.lock().update.staged = Some((format!("mock-{}", &sha[..8]), sha.to_owned()));
    set_state(v1, "verified", None, None, true);
}

#[derive(Deserialize)]
struct InstallReq {
    sha256: String,
}

/// `POST /api/v1/update/install {"sha256"}` → 202; progress arrives as events.
pub fn install(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("update")?;
    super::events::fresh_blocking(v1);
    heat_refusal(v1)?;
    let b: InstallReq = parse_body(&req.body)?;
    let path = {
        let g = v1.lock();
        if g.update.state != "verified"
            || g.update.staged.as_ref().is_none_or(|st| st.1 != b.sha256)
        {
            return Err(not_found("no verified package with this sha256"));
        }
        if !g.update.armed && !g.update.upload.as_ref().is_some_and(|u| u.addon) {
            return Err(not_armed());
        }
        if g.mock.pending_moments() > 0 {
            return Err(ApiError::new(409, "busy", "an event clip is being written"));
        }
        g.update
            .upload
            .as_ref()
            .map(|u| u.path.clone())
            .unwrap_or_default()
    };
    let v1 = s.v1.clone();
    if let Some(cfg) = updater_cfg(&v1).cloned() {
        // The first progress state before the thread runs: a second install is refused.
        set_state(&v1, "installing", Some(0.0), None, true);
        std::thread::spawn(move || install_real(&v1, &cfg, &path));
        return Ok(json_resp(StatusCode::ACCEPTED, &json!({"ok": true})));
    }
    std::thread::spawn(move || {
        let v1 = &v1;
        for p in [0.0, 25.0, 50.0, 75.0, 100.0] {
            set_state(v1, "installing", Some(p), None, p == 0.0);
            std::thread::sleep(Duration::from_millis(400));
        }
        set_state(v1, "restarting", None, None, true);
        std::thread::sleep(Duration::from_millis(500));
        let (version, _) = v1.lock().update.staged.take().unwrap_or_default();
        {
            let mut g = v1.lock();
            g.prefs.os_version = Some(version.clone());
            g.prefs.update_counter += 1;
            g.update.upload = None;
        }
        v1.save_prefs();
        let dev = {
            let g = v1.lock();
            v1.device_section(&g)
        };
        v1.set_status(Status {
            device: Some(dev),
            ..Status::default()
        });
        let _ = std::fs::remove_file(&path);
        log(&format!("mock update installed: {version}"));
        set_state(v1, "idle", None, None, true);
    });
    Ok(json_resp(StatusCode::ACCEPTED, &json!({"ok": true})))
}

/// The updater's install of the verified package at `path`, its progress as `installing`.
fn install_real(v1: &V1, cfg: &UpdaterCfg, path: &std::path::Path) {
    let mut restarting = false;
    let r = updater::install(cfg, path, &mut |e| match e["state"].as_str() {
        Some("restarting") => {
            if !restarting {
                restarting = true;
                set_state(v1, "restarting", None, None, true);
            }
        }
        Some("idle") => {}
        _ => {
            let pct = e["progress_pct"].as_f64().unwrap_or(0.0);
            set_state(v1, "installing", Some(pct), None, false);
        }
    });
    match r {
        // A slot package: the updater reboots the camera into the trial slot now.
        Ok(v) if v["state"] == "restarting" => {
            log(&format!(
                "update: installed into slot {}, the camera restarts",
                v["trial_slot"].as_str().unwrap_or("?")
            ));
            if !restarting {
                set_state(v1, "restarting", None, None, true);
            }
        }
        Ok(v) => {
            let _ = std::fs::remove_file(path);
            {
                let mut g = v1.lock();
                g.update.staged = None;
                g.update.upload = None;
                g.update.asked = None;
            }
            log(&format!("update: installed, restarted {}", v["restarted"]));
            if let Err(e) = refresh(v1, cfg) {
                log(&format!("update: status: {e}"));
            }
            set_state(v1, "idle", None, None, true);
        }
        // The connection ends with the reboot (or a restart of camweb itself).
        Err(CallError::Broken(_)) if restarting => {}
        Err(e) => {
            log(&format!("update: install: {e}"));
            fail(v1, path, &call_code(&e));
        }
    }
}
