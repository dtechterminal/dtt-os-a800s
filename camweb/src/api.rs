//! The HTTP API the web UI uses today: the same paths, JSON shapes and status
//! codes as the Go camweb (docs/API.md §13 maps each one to its v1
//! replacement). These routes are unauthenticated apart from the optional
//! Basic password, so they are removed when v1 authentication is turned on.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use hyper::body::{Body as _, Bytes, Incoming};
use hyper::header::HeaderMap;
use hyper::{Method, Request, StatusCode};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::configtxt;
use crate::files::{delete_media, list_media, resolve_media_path, summarize_media};
use crate::firmware::{FW_MAX_SIZE, stage_firmware};
use crate::gojson::{self, Decoded, Kind};
use crate::gps::{gps_path, list_gps_files, parse_gps_file};
use crate::httputil::{
    Query, Resp, attachment_disposition, go_atoi, go_quote, http_error, json_err, json_ok,
    mime_by_ext, not_found, path_ext, set, set_static, unescape,
};
use crate::live::handle_live;
use crate::router::{BoxFut, Handler, Params, Req, Router};
use crate::serve_content::{Source, serve_content};
use crate::settings::find;
use crate::state::AppState;
use crate::sys::{civil_from_unix, days_from_civil, local_now, mtime_secs, sd_free_bytes};
use crate::{logx, static_files};

/// Registers today's routes. The debug route exists only in `-mock` mode.
pub fn routes(state: &AppState, r: &mut Router) {
    use Handler::{Async, Blocking};
    r.route(Method::GET, "/api/status", Blocking(status));
    r.route(Method::GET, "/api/settings", Blocking(get_settings));
    r.route(Method::POST, "/api/settings", Blocking(set_setting));
    r.route(Method::GET, "/api/nvconf", Blocking(nv_dump));
    r.route(Method::POST, "/api/nvconf", Blocking(nv_set));
    r.route(Method::POST, "/api/action", Blocking(action));
    r.route(Method::POST, "/api/time", Blocking(set_time));
    r.route(Method::GET, "/api/files", Blocking(files));
    r.route(Method::GET, "/api/files/summary", Blocking(summary));
    r.route(Method::POST, "/api/files/delete", Blocking(delete));
    r.route(Method::GET, "/media/{path...}", Async(media));
    r.route(Method::GET, "/api/live", Async(live));
    r.route(Method::PUT, "/api/firmware", Async(firmware));
    r.route(Method::GET, "/api/config", Blocking(get_config));
    r.route(Method::PUT, "/api/config", Blocking(put_config));
    r.route(Method::GET, "/api/gps", Blocking(gps_list));
    r.route(Method::GET, "/api/gps/{name}", Blocking(gps_file));
    if state.mock.is_some() {
        r.route(Method::GET, "/api/debug/fifo", Blocking(debug_fifo));
    }
    r.route(Method::GET, "/", Async(static_ui));
}

fn bad_request(e: &str) -> Resp {
    json_err(StatusCode::BAD_REQUEST, e)
}

/// Decodes the request body as the Go handler's anonymous struct.
fn json_body(req: &Req, go_type: &str, fields: &[(&'static str, Kind)]) -> Result<Decoded, Resp> {
    match &req.body {
        Ok(b) => gojson::decode(b, go_type, fields).map_err(|e| bad_request(&e)),
        Err(e) => Err(bad_request(e)),
    }
}

#[derive(Serialize)]
struct Ok_ {
    ok: bool,
}

const OK: Ok_ = Ok_ { ok: true };

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    adas_calibrated: String,
    camera_time: String,
    firmware: String,
    mock: bool,
    new_parking_video: String,
    rear_camera: String,
    recording: bool,
    recording_known: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sd_free: Option<u64>,
    sd_mounted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sd_total: Option<u64>,
    uptime: i64,
    wifi_mode: String,
}

fn status(s: &AppState, _: &Req) -> Resp {
    let d = &s.dev;
    let (recording, recording_known) = d.recording();
    let sd_mounted = d.sd_mounted();
    let mut st = Status {
        adas_calibrated: d.nv_get(0, "Camera.Menu.AdasMark").unwrap_or_default(),
        camera_time: local_now().iso(),
        firmware: d.fw_version(),
        mock: s.mock.is_some(),
        new_parking_video: d.nv_get(0, "ExistNewParkingVideo").unwrap_or_default(),
        rear_camera: d.nv_get(0, "RearCamStatus").unwrap_or_default(),
        recording,
        recording_known,
        sd_free: None,
        sd_mounted,
        sd_total: None,
        uptime: s.started.elapsed().as_secs() as i64,
        wifi_mode: d.nv_get(1, "wireless.apstaswitch").unwrap_or_default(),
    };
    if let Ok((free, total)) = sd_free_bytes(d.sd_root())
        && d.sd_mounted()
    {
        st.sd_free = Some(free);
        st.sd_total = Some(total);
    }
    json_ok(&st)
}

#[derive(Serialize)]
struct SettingsResp<'a> {
    schema: &'a [crate::settings::Setting],
    values: BTreeMap<&'a str, String>,
}

fn get_settings(s: &AppState, _: &Req) -> Resp {
    let dump = s.dev.nv_dump(0);
    let mut values = BTreeMap::new();
    for st in &s.settings {
        let key = format!("Camera.Menu.{}", st.store);
        if let Ok(d) = &dump
            && let Some(v) = d.get(&key)
        {
            values.insert(st.prop, v.clone());
            continue;
        }
        if let Ok(v) = s.dev.nv_get(0, &key)
            && !v.is_empty()
        {
            values.insert(st.prop, v);
        }
    }
    json_ok(&SettingsResp {
        schema: &s.settings,
        values,
    })
}

#[derive(Serialize)]
struct SetResp {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
}

fn set_setting(s: &AppState, req: &Req) -> Resp {
    let j = match json_body(
        req,
        "struct { Prop string; Value string }",
        &[("Prop", Kind::Str), ("Value", Kind::Str)],
    ) {
        Ok(j) => j,
        Err(r) => return r,
    };
    let (prop, value) = (j.string("Prop"), j.string("Value"));
    let Some(i) = find(&s.settings, &prop) else {
        return bad_request(&format!("unknown setting {}", go_quote(&prop)));
    };
    let st = &s.settings[i];
    if !st.allows(&value) {
        return bad_request(&format!("value {} not allowed", go_quote(&value)));
    }
    if let Err(e) = s
        .dev
        .nv_set(0, &format!("Camera.Menu.{}", st.store), &value)
    {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    let mut resp = SetResp {
        ok: true,
        warning: None,
    };
    if s.dev.fifo(&format!("MenuSet {}={value}", st.prop)).is_err() {
        resp.warning =
            Some("Saved. The recorder did not accept the change live; it applies after a restart.");
    }
    json_ok(&resp)
}

fn nv_dump(s: &AppState, req: &Req) -> Resp {
    let typ = go_atoi(req.query.get("type"));
    if typ != 0 && typ != 1 {
        return bad_request("type must be 0 or 1");
    }
    let mut m = match s.dev.nv_dump(typ) {
        Ok(m) => m,
        Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    // Never expose Wi-Fi secrets through the raw view.
    for (k, v) in m.iter_mut() {
        let lk = k.to_lowercase();
        if ["psk", "passwd", "cryptokey", "token"]
            .iter()
            .any(|w| lk.contains(w))
        {
            *v = "••••••".into();
        }
    }
    json_ok(&m)
}

fn nv_set(s: &AppState, req: &Req) -> Resp {
    let fields = [
        ("Type", Kind::Int),
        ("Key", Kind::Str),
        ("Value", Kind::Str),
    ];
    let j = match json_body(
        req,
        "struct { Type int; Key string; Value string }",
        &fields,
    ) {
        Ok(j) => j,
        Err(r) => return r,
    };
    let (typ, key, value) = (j.int("Type"), j.string("Key"), j.string("Value"));
    if typ != 0 && typ != 1 {
        return bad_request("type must be 0 or 1");
    }
    if let Err(e) = s.dev.nv_set(typ, &key, &value) {
        return bad_request(&e);
    }
    json_ok(&OK)
}

/// Actions map to the commands the vendor CGI / UI send to cardv.
fn action_command(a: &str) -> Option<&'static str> {
    Some(match a {
        "record_start" => "rec 1",
        "record_stop" => "rec 0",
        "photo" => "capture",
        "format_sd" => "app 14",
        "factory_reset" => "FactoryReset 0",
        _ => return None,
    })
}

fn action(s: &AppState, req: &Req) -> Resp {
    let a = match json_body(req, "struct { Action string }", &[("Action", Kind::Str)]) {
        Ok(j) => j.string("Action"),
        Err(r) => return r,
    };
    if a == "reboot" {
        let dev = s.dev.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            if let Err(e) = dev.reboot() {
                logx::log(&format!("reboot: {e}"));
            }
        });
        return json_ok(&OK);
    }
    let Some(cmd) = action_command(&a) else {
        return bad_request(&format!("unknown action {}", go_quote(&a)));
    };
    if let Err(e) = s.dev.fifo(cmd) {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    json_ok(&OK)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimeResp {
    camera_time: String,
    ok: bool,
}

/// Go time.Date normalisation for a date in the supported range: returns
/// the Unix seconds, or None when the date does not exist as given (month,
/// day or overflow out of range).
fn civil_to_unix(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> Option<i64> {
    if !(1..=12).contains(&month) {
        return None; // normalises into another month, which Go rejects
    }
    let base = i128::from(days_from_civil(year, month as u32, 1)) * 86400;
    let t = base
        + (i128::from(day) - 1) * 86400
        + i128::from(hour) * 3600
        + i128::from(min) * 60
        + i128::from(sec);
    let t = i64::try_from(t).ok()?;
    let c = civil_from_unix(t);
    (i64::from(c.month) == month && i64::from(c.day) == day).then_some(t)
}

/// Sets the camera clock to the phone's local wall-clock time. Like the
/// vendor TimeSettings command, the system clock holds local time.
fn set_time(s: &AppState, req: &Req) -> Resp {
    const NAMES: [&str; 6] = ["Year", "Month", "Day", "Hour", "Minute", "Second"];
    let go_type = "struct { Year int; Month int; Day int; Hour int; Minute int; Second int }";
    let j = match json_body(req, go_type, &NAMES.map(|n| (n, Kind::Int))) {
        Ok(j) => j,
        Err(r) => return r,
    };
    let f = NAMES.map(|n| j.int(n));
    let t = if (2020..=2037).contains(&f[0]) {
        civil_to_unix(f[0], f[1], f[2], f[3], f[4], f[5])
    } else {
        None
    };
    let Some(t) = t else {
        return bad_request("invalid date (camera supports 2020-2037)");
    };
    let c = civil_from_unix(t);
    if let Err(e) = s.dev.set_clock(t, &c.date_time()) {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    json_ok(&TimeResp {
        camera_time: c.iso(),
        ok: true,
    })
}

#[derive(Serialize)]
struct FilesResp {
    items: Vec<crate::files::MediaFile>,
    total: usize,
}

fn files(s: &AppState, req: &Req) -> Resp {
    let q = &req.query;
    let offset = go_atoi(q.get("offset"));
    let mut limit = go_atoi(q.get("limit"));
    if limit <= 0 || limit > 200 {
        limit = 60;
    }
    let cam = match q.get("camera") {
        "" => "front",
        c => c,
    };
    match list_media(
        s.dev.sd_root(),
        q.get("category"),
        cam,
        offset.max(0) as usize,
        limit as usize,
    ) {
        Ok((items, total)) => json_ok(&FilesResp { items, total }),
        Err(e) => bad_request(&e),
    }
}

fn summary(s: &AppState, _: &Req) -> Resp {
    json_ok(&summarize_media(s.dev.sd_root()))
}

#[derive(Serialize)]
struct DeleteResp {
    deleted: usize,
    failed: BTreeMap<String, String>,
}

fn delete(s: &AppState, req: &Req) -> Resp {
    let paths = match json_body(
        req,
        "struct { Paths []string }",
        &[("Paths", Kind::StrList)],
    ) {
        Ok(j) => j.string_list("Paths"),
        Err(r) => return r,
    };
    if paths.len() > 500 {
        return bad_request("too many files");
    }
    let (rec, _) = s.dev.recording();
    let mut resp = DeleteResp {
        deleted: 0,
        failed: BTreeMap::new(),
    };
    for p in paths {
        match delete_media(s.dev.sd_root(), &p, rec, SystemTime::now()) {
            Ok(()) => resp.deleted += 1,
            Err(e) => {
                resp.failed.insert(p, e);
            }
        }
    }
    json_ok(&resp)
}

fn media(s: Arc<AppState>, req: Request<Incoming>, params: Params) -> BoxFut {
    Box::pin(async move {
        let full = match resolve_media_path(s.dev.sd_root(), params.get("path")) {
            Ok(p) => p,
            Err(e) => return http_error(StatusCode::FORBIDDEN, &e),
        };
        let path = full.clone();
        let opened = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let f = std::fs::File::open(&path)?;
            let md = f.metadata()?;
            Ok((f, md))
        })
        .await;
        let (f, md) = match opened {
            Ok(Ok((f, md))) if !md.is_dir() => (f, md),
            _ => return not_found(),
        };
        let name = full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut h = HeaderMap::new();
        if let Some(ct) = mime_by_ext(&path_ext(&name).to_lowercase()) {
            set(&mut h, hyper::header::CONTENT_TYPE, ct);
        }
        let q = Query::parse(req.uri().query().unwrap_or(""));
        if q.get("download") == "1" {
            set(
                &mut h,
                hyper::header::CONTENT_DISPOSITION,
                &attachment_disposition(&name),
            );
        }
        set_static(&mut h, "cache-control", "private, max-age=300");
        let modtime = md.modified().ok().and_then(mtime_secs);
        let src = Source::File(tokio::fs::File::from_std(f));
        serve_content(
            req.method(),
            req.headers(),
            h,
            &name,
            modtime,
            md.len(),
            src,
        )
        .await
    })
}

fn live(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    let q = Query::parse(req.uri().query().unwrap_or(""));
    let cam = q.get("cam").to_string();
    Box::pin(async move { handle_live(s.live.clone(), s.dev.clone(), &cam).await })
}

/// Clears the upload flag when the upload ends.
struct UploadSlot(Arc<AppState>);

impl Drop for UploadSlot {
    fn drop(&mut self) {
        self.0.upload_busy.store(false, Ordering::Release);
    }
}

/// Blocking reader over body chunks pumped from the async side.
struct ChanReader {
    rx: mpsc::Receiver<Result<Bytes, String>>,
    cur: Bytes,
}

impl Read for ChanReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                None => return Ok(0),
                Some(Err(e)) => return Err(io::Error::other(e)),
                Some(Ok(b)) => self.cur = b,
            }
        }
        let n = buf.len().min(self.cur.len());
        buf[..n].copy_from_slice(&self.cur[..n]);
        self.cur = self.cur.slice(n..);
        Ok(n)
    }
}

/// Feeds the request body to the blocking reader, enforcing the size cap
/// (http.MaxBytesReader). If staging gives up early (bad header), the rest
/// of the upload is read and discarded, up to the cap, so the client gets
/// the error response instead of a reset connection.
async fn pump_body(mut body: Incoming, tx: mpsc::Sender<Result<Bytes, String>>) {
    let mut total: u64 = 0;
    let mut discard = false;
    loop {
        let frame = std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await;
        let chunk = match frame {
            None => return,
            Some(Err(e)) => Err(e.to_string()),
            Some(Ok(f)) => match f.into_data() {
                Ok(d) => {
                    total += d.len() as u64;
                    if total > FW_MAX_SIZE {
                        Err("http: request body too large".to_string())
                    } else {
                        Ok(d)
                    }
                }
                Err(_) => continue,
            },
        };
        let stop = chunk.is_err();
        if stop {
            let _ = tx.send(chunk).await;
            return;
        }
        if !discard && tx.send(chunk).await.is_err() {
            discard = true;
        }
    }
}

#[derive(Serialize)]
struct FirmwareResp {
    header: String,
    ok: bool,
}

fn firmware(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        if s.upload_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return json_err(StatusCode::CONFLICT, "another upload is in progress");
        }
        let _slot = UploadSlot(s.clone());
        let dev = s.dev.clone();
        if !tokio::task::spawn_blocking(move || dev.sd_mounted())
            .await
            .unwrap_or(false)
        {
            return json_err(StatusCode::SERVICE_UNAVAILABLE, "SD card not mounted");
        }
        let q = Query::parse(req.uri().query().unwrap_or(""));
        let pause = q.get("pause") != "0";
        let force = q.get("force") == "1";
        let fifo = |cmd: &'static str| {
            let dev = s.dev.clone();
            tokio::task::spawn_blocking(move || {
                let _ = dev.fifo(cmd);
            })
        };
        if pause {
            // Like the vendor OTA path: stop recording during the transfer.
            let _ = fifo("rec 0").await;
        }
        let size = req.body().size_hint().exact();
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(pump_body(req.into_body(), tx));
        let sd = s.dev.sd_root().to_path_buf();
        let staged = tokio::task::spawn_blocking(move || {
            let mut r = ChanReader {
                rx,
                cur: Bytes::new(),
            };
            let res = stage_firmware(&sd, &mut r, size);
            if res.is_ok() && force {
                let _ = configtxt::write_file_atomic(&sd.join("FORCEUPD.txt"), b"\n");
            }
            res
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match staged {
            Ok(header) => json_ok(&FirmwareResp { header, ok: true }),
            Err(e) => {
                if pause {
                    let _ = fifo("rec 1").await;
                }
                bad_request(&e)
            }
        }
    })
}

#[derive(Serialize)]
struct ConfigResp {
    exists: bool,
    known: &'static [&'static str],
    raw: String,
    values: BTreeMap<String, String>,
}

fn get_config(s: &AppState, _: &Req) -> Resp {
    let path = s.dev.sd_root().join("config.txt");
    let (exists, raw) = match std::fs::read(&path) {
        Ok(b) => (true, String::from_utf8_lossy(&b).into_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (false, String::new()),
        Err(e) => {
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                &crate::sys::path_err("open", &path, &e),
            );
        }
    };
    let values = configtxt::values(&configtxt::parse(&raw));
    json_ok(&ConfigResp {
        exists,
        known: &configtxt::KNOWN_KEYS,
        raw,
        values,
    })
}

#[derive(Serialize)]
struct PutConfigResp {
    ok: bool,
    values: BTreeMap<String, String>,
}

fn put_config(s: &AppState, req: &Req) -> Resp {
    let fields = [("Values", Kind::StrMap), ("Raw", Kind::OptStr)];
    let j = match json_body(
        req,
        "struct { Values map[string]string; Raw *string }",
        &fields,
    ) {
        Ok(j) => j,
        Err(r) => return r,
    };
    let (values, raw) = (
        j.string_map("Values").unwrap_or_default(),
        j.opt_string("Raw"),
    );
    let path = s.dev.sd_root().join("config.txt");
    let out = if let Some(raw) = raw {
        if raw.len() > 64 << 10 {
            return bad_request("config too large");
        }
        raw.replace("\r\n", "\n")
    } else {
        if let Some(v) = values.get("wifi_ap_pass")
            && !v.is_empty()
            && v.len() != 8
        {
            return bad_request("the camera's hotspot password must be exactly 8 characters");
        }
        let cur = std::fs::read(&path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        match configtxt::update(&cur, &values) {
            Ok(o) => o,
            Err(e) => return bad_request(&e),
        }
    };
    if let Err(e) = configtxt::write_file_atomic(&path, out.as_bytes()) {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    json_ok(&PutConfigResp {
        ok: true,
        values: configtxt::values(&configtxt::parse(&out)),
    })
}

fn gps_list(s: &AppState, _: &Req) -> Resp {
    match list_gps_files(s.dev.sd_root()) {
        Ok(files) => json_ok(&files),
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

fn gps_file(s: &AppState, req: &Req) -> Resp {
    let Some(p) = gps_path(s.dev.sd_root(), req.params.get("name")) else {
        return bad_request("invalid name");
    };
    match parse_gps_file(&p, 5000) {
        Ok(pts) => json_ok(&pts),
        Err(e) => json_err(StatusCode::NOT_FOUND, &e),
    }
}

fn debug_fifo(s: &AppState, _: &Req) -> Resp {
    match &s.mock {
        Some(m) => json_ok(&m.fifo_log()),
        None => not_found(),
    }
}

fn static_ui(_: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        let Some(path) = unescape(req.uri().path(), false) else {
            return http_error(StatusCode::BAD_REQUEST, "400 Bad Request");
        };
        static_files::serve(req.method(), req.headers(), &path, req.uri().query()).await
    })
}
