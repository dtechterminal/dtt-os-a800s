//! Performance mode (API.md §17) and clip telemetry (§8.7), served from `perfd`.
//!
//! - A link thread holds a `subscribe live` connection to perfd's socket: its `performance`
//!   section goes into the events hub, `performance_result` events are emitted, and live
//!   samples go out as unnumbered `performance` frames to event connections opened with
//!   `?performance=1`. While such connections exist, or a Performance endpoint was used in the
//!   last minute, the link sends `hold camweb 30` every 10 s, so perfd runs the GPS at 10 Hz
//!   only while someone looks.
//! - Commands open a short connection per request (perfd answers one JSON line).
//! - Results and telemetry are read from the SD card directly ([`perf::store`],
//!   [`dtt_core::telemetry`]); exports are made here.
//! - In mock mode perfd and its simulated GPS run in this process.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use dtt_core::events::{EventKind, PerformanceSection, Status};
use dtt_core::performance::{LapLine, LiveSample, TestSetup, is_result_id, presets};
use dtt_core::telemetry::{self, SpeedUnit};
use hyper::StatusCode;
use hyper::header::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};

use super::V1;
use super::http::{ApiError, HResult, invalid_json, invalid_value, not_found, ok, ok_true};
use crate::httputil::{Body, attachment_disposition, response, set, set_static};
use crate::logx::log;
use crate::router::Req;
use crate::state::AppState;

/// Where perfd is.
#[derive(Debug, Clone)]
pub struct PerfdCfg {
    /// perfd's socket.
    pub socket: PathBuf,
    /// Mock mode: run perfd with a simulated GPS at this speed (1.0 = real time).
    pub mock_speed: Option<f64>,
}

/// Features this module serves.
pub const FEATURES: [&str; 2] = ["performance", "telemetry"];

fn epoch() -> Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    *E.get_or_init(Instant::now)
}

/// Seconds (since process start) of the last Performance request.
static LAST_USE: AtomicU64 = AtomicU64::new(0);

fn used() {
    LAST_USE.store(epoch().elapsed().as_secs() + 1, Ordering::Relaxed);
}

/// Starts the link (and, in mock mode, perfd with its simulator).
pub fn start(v1: &Arc<V1>) {
    let Some(cfg) = v1.cfg.perfd.clone() else {
        return;
    };
    if let Some(speed) = cfg.mock_speed {
        let stop = Arc::new(AtomicBool::new(false));
        let gps = cfg.socket.with_file_name("gps.sock");
        match perf::sim::spawn(&gps, speed, stop.clone()) {
            Ok(sim) => {
                let opts = perf::daemon::Opts {
                    sd: v1.dev.sd_root().to_path_buf(),
                    socket: cfg.socket.clone(),
                    gps_socket: gps,
                    recorder_socket: None,
                    accel: false,
                    sidecars: true,
                    clock_offset_s: 0,
                    receiver: None,
                    clock: (speed != 1.0).then_some(sim.gps_ms),
                    settings: Some(cfg.socket.with_file_name("perfd.json")),
                    powerd_socket: None,
                    socket_mode: 0o600,
                    socket_group: None,
                };
                std::thread::spawn(move || match perf::daemon::Daemon::new(opts) {
                    Ok(mut d) => d.run(&stop),
                    Err(e) => log(&format!("mock perfd: {e}")),
                });
            }
            Err(e) => log(&format!("mock GPS: {e}")),
        }
    }
    let v1 = v1.clone();
    std::thread::spawn(move || link(&v1, &cfg.socket));
}

fn unavailable_section() -> PerformanceSection {
    PerformanceSection {
        state: Some("unavailable".into()),
        ..Default::default()
    }
}

fn link(v1: &Arc<V1>, sock: &std::path::Path) {
    let mut announced_down = false;
    loop {
        let conn = UnixStream::connect(sock).and_then(|s| {
            s.set_read_timeout(Some(Duration::from_secs(1)))?;
            Ok(s)
        });
        let mut s = match conn {
            Ok(s) => s,
            Err(_) => {
                if !announced_down {
                    announced_down = true;
                    v1.set_status(Status {
                        performance: Some(unavailable_section()),
                        ..Default::default()
                    });
                }
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        announced_down = false;
        if s.write_all(b"subscribe live\n").is_err() {
            continue;
        }
        let Ok(rs) = s.try_clone() else { continue };
        let mut r = BufReader::new(rs);
        let mut last_hold: Option<Instant> = None;
        loop {
            let watching = v1.lock().hub.performance_listeners() > 0
                || epoch().elapsed().as_secs() < LAST_USE.load(Ordering::Relaxed) + 60;
            if watching && last_hold.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
                if s.write_all(b"hold camweb 30\n").is_err() {
                    break;
                }
                last_hold = Some(Instant::now());
            }
            let mut line = String::new();
            match r.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => on_line(v1, &line),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn on_line(v1: &V1, line: &str) {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    match v["type"].as_str() {
        Some("snapshot" | "state") => {
            if let Ok(p) =
                serde_json::from_value::<PerformanceSection>(v["data"]["performance"].clone())
            {
                v1.set_status(Status {
                    performance: Some(p),
                    ..Default::default()
                });
            }
        }
        Some("event") => {
            if let Ok(k) = serde_json::from_value::<EventKind>(v["data"].clone()) {
                v1.emit(k);
            }
        }
        Some("sample") => {
            if let Ok(smp) = serde_json::from_value::<LiveSample>(v["data"].clone()) {
                let mut g = v1.lock();
                let t = v1.now_str(&g);
                g.hub.push_performance(&t, &smp);
            }
        }
        _ => {}
    }
}

/// Sends one command to perfd; its reply, or the API error.
fn call(v1: &V1, cmd: &str) -> Result<Value, ApiError> {
    used();
    let down = || ApiError::new(503, "unavailable", "the Performance service is not running");
    let sock = v1.cfg.perfd.as_ref().ok_or_else(down)?.socket.clone();
    let mut s = UnixStream::connect(&sock).map_err(|_| down())?;
    s.set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|_| down())?;
    s.write_all(format!("{cmd}\n").as_bytes())
        .map_err(|_| down())?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).map_err(|_| down())?;
    let v: Value = serde_json::from_str(&line).map_err(|_| down())?;
    if v["ok"] == true {
        return Ok(v);
    }
    let code = v["error"].as_str().unwrap_or("internal").to_owned();
    let msg = v["message"].as_str().unwrap_or("").to_owned();
    Err(match code.as_str() {
        "invalid_value" => invalid_value(msg),
        "not_found" => not_found(msg),
        "no_fix" => ApiError::new(409, "no_fix", msg),
        "no_heading" => ApiError::new(409, "no_heading", msg),
        "no_line" => ApiError::new(409, "no_line", msg),
        "no_session" => ApiError::new(409, "no_session", msg),
        "busy" => ApiError::new(409, "busy", msg),
        "heat" => ApiError::new(503, "heat", msg).retry_after(60),
        _ => ApiError::new(500, "internal", format!("{code}: {msg}")),
    })
}

fn need(v1: &V1) -> Result<(), ApiError> {
    v1.need("performance")
}

fn body_json<T: for<'de> Deserialize<'de>>(req: &Req) -> Result<Option<T>, ApiError> {
    if req.body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(&req.body)
        .map(Some)
        .map_err(invalid_json)
}

/// `GET /api/v1/performance`.
pub fn section(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    used();
    let p =
        s.v1.full_status()
            .performance
            .unwrap_or_else(unavailable_section);
    ok(&p)
}

/// `GET /api/v1/performance/presets`.
pub fn get_presets(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    ok(&json!({"items": presets()}))
}

/// `PUT /api/v1/performance/test`.
pub fn put_test(s: &AppState, req: &Req) -> HResult {
    need(&s.v1)?;
    let t: TestSetup = body_json(req)?.ok_or_else(|| invalid_value("a test setup is required"))?;
    let v = call(&s.v1, &format!("setup {}", compact(&t)?))?;
    ok(&v["test"])
}

fn compact<T: serde::Serialize>(v: &T) -> Result<String, ApiError> {
    let s = serde_json::to_string(v).map_err(|e| invalid_value(e.to_string()))?;
    if s.len() > 240 {
        return Err(invalid_value("request too long"));
    }
    Ok(s)
}

/// `POST /api/v1/performance/arm` (optional body: a test setup).
pub fn arm(s: &AppState, req: &Req) -> HResult {
    need(&s.v1)?;
    let cmd = match body_json::<TestSetup>(req)? {
        Some(t) => format!("arm {}", compact(&t)?),
        None => "arm".into(),
    };
    call(&s.v1, &cmd)?;
    ok_true()
}

/// `POST /api/v1/performance/cancel`.
pub fn cancel(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    call(&s.v1, "cancel")?;
    ok_true()
}

#[derive(Deserialize)]
struct GpsReq {
    mode: String,
}

/// `PUT /api/v1/performance/gps {"mode": "chip"|"gps_bds_glonass"|…}` (§17.7).
pub fn gps_settings(s: &AppState, req: &Req) -> HResult {
    need(&s.v1)?;
    let g: GpsReq = body_json(req)?.ok_or_else(|| invalid_value("mode is required"))?;
    if g.mode != "chip" && perf::mux::mode_number(&g.mode).is_none() {
        return Err(invalid_value("unknown constellation mode"));
    }
    call(&s.v1, &format!("gps mode {}", g.mode))?;
    ok(&json!({"ok": true, "mode": g.mode}))
}

/// `POST /api/v1/performance/speed/reset`.
pub fn speed_reset(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    call(&s.v1, "speed reset")?;
    ok_true()
}

#[derive(Deserialize, serde::Serialize)]
struct LineReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lat: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lon: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heading_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width_m: Option<f64>,
}

/// `POST /api/v1/performance/lap/line`: no body (or only `width_m`) takes the current position
/// and heading; `lat`, `lon` and `heading_deg` set the line explicitly.
pub fn line_set(s: &AppState, req: &Req) -> HResult {
    need(&s.v1)?;
    let b: Option<LineReq> = body_json(req)?;
    let cmd = match b {
        None => "line set".to_string(),
        Some(LineReq {
            lat: Some(lat),
            lon: Some(lon),
            heading_deg: Some(h),
            width_m,
        }) => {
            let l = LapLine {
                lat,
                lon,
                heading_deg: h,
                width_m: width_m.unwrap_or(perf::lap::DEFAULT_WIDTH_M),
            };
            l.validate().map_err(invalid_value)?;
            format!("line set {}", compact(&l)?)
        }
        Some(LineReq {
            lat: None,
            lon: None,
            heading_deg: None,
            width_m,
        }) => match width_m {
            Some(w) => format!("line set {}", json!({"width_m": w})),
            None => "line set".into(),
        },
        Some(_) => return Err(invalid_value("give lat, lon and heading_deg together")),
    };
    let v = call(&s.v1, &cmd)?;
    ok(&v["line"])
}

/// `DELETE /api/v1/performance/lap/line`.
pub fn line_clear(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    call(&s.v1, "line clear")?;
    ok_true()
}

/// `POST /api/v1/performance/lap/start`.
pub fn lap_start(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    call(&s.v1, "lap start")?;
    ok_true()
}

/// `POST /api/v1/performance/lap/stop` → `{"result_id": … | null}`.
pub fn lap_stop(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    let v = call(&s.v1, "lap stop")?;
    ok(&json!({"result_id": v["result_id"]}))
}

#[derive(Deserialize, serde::Serialize)]
struct RefReq {
    result_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lap: Option<u32>,
}

/// `PUT /api/v1/performance/lap/reference {"result_id", "lap"}`.
pub fn reference_set(s: &AppState, req: &Req) -> HResult {
    need(&s.v1)?;
    let r: RefReq = body_json(req)?.ok_or_else(|| invalid_value("result_id is required"))?;
    if !is_result_id(&r.result_id) {
        return Err(not_found("no such result"));
    }
    call(&s.v1, &format!("reference {}", compact(&r)?))?;
    ok_true()
}

/// `DELETE /api/v1/performance/lap/reference` (back to the session's best lap).
pub fn reference_clear(s: &AppState, _: &Req) -> HResult {
    need(&s.v1)?;
    call(&s.v1, "reference clear")?;
    ok_true()
}

fn store(v1: &V1) -> Result<perf::store::Store, ApiError> {
    super::files::sd_ok(v1)?;
    Ok(perf::store::Store::new(v1.dev.sd_root()))
}

/// `GET /api/v1/performance/results?limit=&cursor=`.
pub fn results(s: &AppState, req: &Req) -> HResult {
    need(&s.v1)?;
    used();
    let limit = match req.query.get("limit") {
        "" => 50,
        l => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=perf::store::MAX_PAGE).contains(n))
            .ok_or_else(|| invalid_value("limit must be 1-200"))?,
    };
    let cursor = match req.query.get("cursor") {
        "" => None,
        c if is_result_id(c) => Some(c),
        _ => return Err(invalid_value("bad cursor")),
    };
    ok(&store(&s.v1)?.list(limit, cursor))
}

fn load(
    s: &AppState,
    req: &Req,
) -> Result<
    (
        dtt_core::performance::ResultDetail,
        f64,
        Vec<perf::engine::Row>,
    ),
    ApiError,
> {
    need(&s.v1)?;
    let id = req.params.get("id");
    if !is_result_id(id) {
        return Err(not_found("no such result"));
    }
    store(&s.v1)?
        .load(id)
        .map_err(|_| not_found("no such result"))
}

/// `GET /api/v1/performance/results/{id}?max=2000`.
pub fn result(s: &AppState, req: &Req) -> HResult {
    let max = match req.query.get("max") {
        "" => 2000,
        m => m
            .parse::<usize>()
            .ok()
            .filter(|n| (2..=20_000).contains(n))
            .ok_or_else(|| invalid_value("max must be 2-20000"))?,
    };
    let (mut d, t0, rows) = load(s, req)?;
    d.trace = perf::engine::trace(&rows, t0, max);
    ok(&d)
}

/// `DELETE /api/v1/performance/results/{id}`.
pub fn result_delete(s: &AppState, req: &Req) -> HResult {
    need(&s.v1)?;
    let id = req.params.get("id");
    if !is_result_id(id) {
        return Err(not_found("no such result"));
    }
    call(&s.v1, &format!("delete {id}"))?;
    ok_true()
}

fn text_resp(body: String, ctype: &'static str, name: &str, no_store: bool) -> HResult {
    let mut h = HeaderMap::new();
    set_static(&mut h, "content-type", ctype);
    set_static(
        &mut h,
        "cache-control",
        if no_store {
            "no-store"
        } else {
            "private, max-age=60"
        },
    );
    set(
        &mut h,
        hyper::header::CONTENT_DISPOSITION,
        &attachment_disposition(name),
    );
    Ok(response(
        StatusCode::OK,
        h,
        Body::from_vec(body.into_bytes()),
    ))
}

/// `GET /api/v1/performance/results/{id}/export?format=csv|vbo`.
pub fn export(s: &AppState, req: &Req) -> HResult {
    let format = match req.query.get("format") {
        "" | "csv" => "csv",
        "vbo" => "vbo",
        _ => return Err(invalid_value("format must be csv or vbo")),
    };
    let (d, t0, rows) = load(s, req)?;
    let name = perf::export::file_name(&d.summary.id, format);
    if format == "csv" {
        text_resp(
            perf::export::csv(&rows, t0),
            "text/csv; charset=utf-8",
            &name,
            false,
        )
    } else {
        let created = rows.last().map_or(t0, |r| r.t);
        text_resp(
            perf::export::vbo(&d, &rows, created),
            "text/plain; charset=utf-8",
            &name,
            false,
        )
    }
}

/// `GET /api/v1/telemetry/{clip_id}?format=jsonl|srt&units=kmh|mph` (API.md §8.7).
pub fn telemetry(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("telemetry")?;
    let id = req.params.get("id");
    let base = telemetry::sidecar_path_for_id(id)
        .ok_or_else(|| not_found("not a clip id"))
        .map(|_| id.split_once('/').map_or("", |(_, b)| b).to_owned())?;
    super::files::sd_ok(v1)?;
    let path = telemetry::find_sidecar(v1.dev.sd_root(), id)
        .ok_or_else(|| ApiError::new(404, "no_telemetry", "this clip has no telemetry"))?;
    let growing = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_none_or(|age| age < Duration::from_secs(10));
    let text = std::fs::read_to_string(&path)
        .map_err(|_| ApiError::new(404, "no_telemetry", "this clip has no telemetry"))?;
    match req.query.get("format") {
        "" | "jsonl" => text_resp(
            text,
            "application/x-ndjson",
            &format!("{base}.jsonl"),
            growing,
        ),
        "srt" => {
            let unit = match req.query.get("units") {
                "" | "kmh" => SpeedUnit::Kmh,
                "mph" => SpeedUnit::Mph,
                _ => return Err(invalid_value("units must be kmh or mph")),
            };
            let t = telemetry::parse(&text);
            // Named like the front recording, so players load it next to the video.
            let name = format!("{base}F.srt");
            text_resp(
                telemetry::srt(&t, unit),
                "application/x-subrip; charset=utf-8",
                &name,
                growing,
            )
        }
        _ => Err(invalid_value("format must be jsonl or srt")),
    }
}
