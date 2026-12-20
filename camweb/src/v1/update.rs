//! Updates (API.md §11): resumable chunked upload, status, cancel and install.
//!
//! The package format and its verification belong to the updater, which does not exist yet,
//! so the feature is absent on the camera (501). Mock mode simulates it so clients can be
//! developed: a complete package whose SHA-256 matches becomes `verified` (version
//! `mock-<first 8 hex>`), unless it starts with `dtt-mock-fail:<code>`, which fails with that
//! code; `install` walks through `installing` and `restarting` back to `idle` with the new
//! version.
//!
//! `armed` (`GET /api/v1/update`): whether this camera can install slot packages, i.e. our
//! A/B boot script is in its U-Boot environment (`dtt-updater status` `armed`; an SD install of
//! a current `FW_DR2800.bin` arms it, updater/README.md). Every release package is a slot
//! package, so while it is false an upload is refused at its first chunk (409 `not_armed`)
//! instead of after the whole package. The mock is armed; tests clear [`UpdateState::armed`].

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use dtt_core::encoding::{hex, is_lower_hex};
use dtt_core::events::{EventKind, Status, UpdateSection};
use hyper::body::Incoming;
use hyper::{Request, StatusCode};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::http::{ApiError, HResult, invalid_value, json as json_resp, not_found, ok, parse_body};
use super::{V1, ctx_of};
use crate::logx::log;
use crate::router::{BoxFut, Params, Req};
use crate::state::AppState;

/// Largest upload chunk.
pub const MAX_CHUNK: u64 = 4 << 20;
/// Largest package (mock).
pub const MAX_PACKAGE: u64 = 256 << 20;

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
}

impl Default for UpdateState {
    fn default() -> Self {
        UpdateState {
            state: "idle".into(),
            upload: None,
            staged: None,
            progress_pct: None,
            code: None,
            writing: false,
            armed: true,
        }
    }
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
}

fn staging_dir(v1: &V1) -> Result<PathBuf, ApiError> {
    if let Some(d) = &v1.cfg.update_dir {
        return Ok(d.clone());
    }
    if !v1.dev.sd_mounted() {
        return Err(
            ApiError::new(503, "sd_missing", "no SD card to stage the package").retry_after(10),
        );
    }
    Ok(v1.dev.sd_root().join(".dtt-update"))
}

fn part_path(v1: &V1, sha: &str) -> Result<PathBuf, ApiError> {
    Ok(staging_dir(v1)?.join(format!("{sha}.pkg")))
}

fn heat_refusal(v1: &V1) -> Result<(), ApiError> {
    let step = v1
        .lock()
        .hub
        .status
        .thermal
        .as_ref()
        .and_then(|t| t.step)
        .unwrap_or(0);
    if step >= 2 {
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
    let g = v1.lock();
    let mut o = json!({
        "state": g.update.state,
        "current": {"version": g.prefs.os_version.clone().unwrap_or_else(|| v1.os_version()),
                    "counter": g.prefs.update_counter},
        "armed": g.update.armed,
    });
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
    let found = {
        let mut g = v1.lock();
        let up = g.update.upload.as_ref().is_some_and(|u| u.sha256 == sha);
        let staged = g.update.staged.as_ref().is_some_and(|st| st.1 == sha);
        if up {
            g.update.upload = None;
        }
        if staged {
            g.update.staged = None;
        }
        up || staged
    };
    if !found {
        return Err(not_found("no upload of this package"));
    }
    if let Ok(p) = part_path(v1, &sha) {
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
        let path = part_path(v1, &sha)?;
        let _writing = {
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
            if offset == 0 && !g.update.armed {
                return Err(not_armed());
            }
            if offset == 0 {
                let Some(total) = size else {
                    return Err(invalid_value("size is required with offset=0"));
                };
                if total == 0 || total > MAX_PACKAGE {
                    return Err(invalid_value("package size out of range"));
                }
                g.update.upload = Some(Upload {
                    sha256: sha.clone(),
                    size: total,
                    received: 0,
                });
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
            }
            g.update.writing = true;
            Writing(s.clone())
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
            use hyper::body::Body as _;
            let frame =
                std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await;
            let Some(frame) = frame else { break };
            let Ok(frame) = frame else {
                err = Some(super::http::bad_request("upload interrupted"));
                break;
            };
            let Ok(data) = frame.into_data() else {
                continue;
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

/// Mock verification of a complete package.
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
    std::thread::sleep(Duration::from_millis(300));
    let (got, head) = match res {
        Ok(x) => x,
        Err(e) => {
            log(&format!("update: {e}"));
            set_state(v1, "failed", None, Some("no_space"), true);
            return;
        }
    };
    if got != sha {
        let _ = std::fs::remove_file(path);
        v1.lock().update.upload = None;
        set_state(v1, "failed", None, Some("bad_hash"), true);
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
    heat_refusal(v1)?;
    let b: InstallReq = parse_body(&req.body)?;
    {
        let g = v1.lock();
        if g.update.state != "verified"
            || g.update.staged.as_ref().is_none_or(|st| st.1 != b.sha256)
        {
            return Err(not_found("no verified package with this sha256"));
        }
        if !g.update.armed {
            return Err(not_armed());
        }
        if g.mock.pending_moments() > 0 {
            return Err(ApiError::new(409, "busy", "an event clip is being written"));
        }
    }
    let v1 = s.v1.clone();
    std::thread::spawn(move || {
        let v1 = &v1;
        for p in [0.0, 25.0, 50.0, 75.0, 100.0] {
            set_state(v1, "installing", Some(p), None, p == 0.0);
            std::thread::sleep(Duration::from_millis(400));
        }
        set_state(v1, "restarting", None, None, true);
        std::thread::sleep(Duration::from_millis(500));
        let (version, sha) = v1.lock().update.staged.take().unwrap_or_default();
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
        if let Ok(p) = part_path(v1, &sha) {
            let _ = std::fs::remove_file(p);
        }
        log(&format!("mock update installed: {version}"));
        set_state(v1, "idle", None, None, true);
    });
    Ok(json_resp(StatusCode::ACCEPTED, &json!({"ok": true})))
}
