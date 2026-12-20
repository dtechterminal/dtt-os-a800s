//! Performance mode (API.md §17) and clip telemetry (§8.7), served from `perfd`.
//!
//! - A link thread holds a `subscribe live` connection to perfd's socket: its `performance`
//!   section goes into the events hub, `performance_result` events are emitted, and live
//!   samples go out as unnumbered `performance` frames to event connections opened with
//!   `?performance=1`. While such connections exist, or a Performance endpoint was used in the
//!   last minute, the link sends `hold camweb 30` every 10 s, so perfd runs the GPS at 10 Hz
//!   only while someone looks.
//! - On demand ([`PerfdCfg::supervisor`], the camera): perfd is not started at boot. While
//!   Performance is wanted (the cases above, or perfd reports an armed test or a lap session)
//!   and perfd's socket does not answer, camweb asks the supervisor `start:perfd`; otherwise the
//!   link lets go of perfd, which exits on its own when idle (`perfd run --idle-exit-s`). The
//!   section reads `inactive` while perfd is stopped that way, and `unavailable` only when it
//!   could not be started.
//! - Commands open a short connection per request (perfd answers one JSON line); on demand a
//!   command first starts perfd when its socket does not answer.
//! - Results and telemetry are read from the SD card directly ([`perf::store`],
//!   [`dtt_core::telemetry`]); exports are made here.
//! - In mock mode perfd and its simulated GPS run in this process.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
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

/// perfd's socket on the camera (services.toml).
pub const PERFD_SOCKET: &str = "/tmp/perfd.sock";
/// dtt-supervisor's control socket (supervisor/README.md "Control socket").
pub const SUPERVISOR_SOCKET: &str = "/run/dtt/supervisor.sock";
/// How long a command waits for an on-demand perfd to answer after asking for its start.
const START_WAIT: Duration = Duration::from_secs(5);
/// Asked for a start this long ago with no answer since: the section says `unavailable`.
const START_GIVE_UP: Duration = Duration::from_secs(10);

/// Where perfd is.
#[derive(Debug, Clone)]
pub struct PerfdCfg {
    /// perfd's socket.
    pub socket: PathBuf,
    /// Mock mode: run perfd with a simulated GPS at this speed (1.0 = real time).
    pub mock_speed: Option<f64>,
    /// On demand: the supervisor's control socket, asked `{"op":"start","name":"perfd"}`
    /// (rule `start:perfd`) when Performance is wanted and perfd does not answer. Such a perfd
    /// writes no telemetry sidecars, so only the `performance` feature is offered.
    pub supervisor: Option<PathBuf>,
}

/// Features this module serves.
pub const FEATURES: [&str; 2] = ["performance", "telemetry"];

/// The link thread's state, shared with the request handlers ([`V1::perf_link`]).
#[derive(Debug, Default)]
pub struct Link {
    /// The link holds a subscription to perfd right now.
    connected: AtomicBool,
    /// perfd's last section had an armed or running test or a lap session.
    busy: AtomicBool,
    /// When the supervisor was last asked to start perfd (ms since [`epoch`], 0 = never).
    asked_ms: AtomicU64,
    /// A start request failed and was logged (logged again only after one succeeds).
    warned: AtomicBool,
}

fn epoch() -> Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    *E.get_or_init(Instant::now)
}

/// Seconds (since [`epoch`]) of the last Performance request, plus 1 (0: none yet).
static LAST_USE: AtomicU64 = AtomicU64::new(0);

fn used() {
    LAST_USE.store(epoch().elapsed().as_secs() + 1, Ordering::Relaxed);
}

/// Someone looks at Performance: an events connection with `?performance=1`, or a Performance
/// endpoint used in the last minute.
fn watching(v1: &V1) -> bool {
    // 0: never used (not "used at second 0", which held perfd for camweb's first minute).
    let last = LAST_USE.load(Ordering::Relaxed);
    v1.lock().hub.performance_listeners() > 0
        || (last != 0 && epoch().elapsed().as_secs() < last + 60)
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
                    zone_file: Some(v1.zone_file()),
                    receiver: None,
                    clock: (speed != 1.0).then_some(sim.gps_ms),
                    settings: Some(cfg.socket.with_file_name("perfd.json")),
                    powerd_socket: None,
                    socket_mode: 0o600,
                    socket_group: None,
                    idle_exit_s: 0,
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
    std::thread::spawn(move || link(&v1, &cfg));
}

/// The section while perfd does not run: `state` alone (the newest result id stays).
fn placeholder(state: &str) -> PerformanceSection {
    PerformanceSection {
        state: Some(state.into()),
        ..Default::default()
    }
}

fn unavailable_section() -> PerformanceSection {
    placeholder("unavailable")
}

/// Asks the supervisor to start perfd, at most once every 2 s. Returns whether it said yes
/// (or a request is still within those 2 s).
fn ask_start(v1: &V1, supervisor: &Path) -> bool {
    let lk = &v1.perf_link;
    let now = epoch().elapsed().as_millis() as u64 + 1;
    let last = lk.asked_ms.load(Ordering::Relaxed);
    if last != 0 && now < last + 2000 {
        return true;
    }
    lk.asked_ms.store(now, Ordering::Relaxed);
    let reply = (|| -> std::io::Result<String> {
        let mut s = UnixStream::connect(supervisor)?;
        s.set_read_timeout(Some(Duration::from_secs(2)))?;
        s.set_write_timeout(Some(Duration::from_secs(2)))?;
        s.write_all(b"{\"op\":\"start\",\"name\":\"perfd\"}\n")?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line)?;
        Ok(line)
    })();
    let ok = reply
        .as_deref()
        .ok()
        .and_then(|l| serde_json::from_str::<Value>(l).ok())
        .is_some_and(|v| v["ok"] == true);
    if ok {
        if lk.warned.swap(false, Ordering::Relaxed) {
            log("performance: the supervisor starts perfd again");
        }
    } else if !lk.warned.swap(true, Ordering::Relaxed) {
        let why = match reply {
            Ok(l) => l.trim().to_owned(),
            Err(e) => format!("{}: {e}", supervisor.display()),
        };
        log(&format!("performance: start:perfd failed: {why}"));
    }
    ok
}

fn link(v1: &Arc<V1>, cfg: &PerfdCfg) {
    let lk = &v1.perf_link;
    let sock = cfg.socket.as_path();
    // What the section says while there is no subscription ("" = perfd's own section).
    let mut shown = "";
    let show = |state: &'static str, shown: &mut &'static str| {
        if *shown != state {
            *shown = state;
            v1.set_status(Status {
                performance: Some(placeholder(state)),
                ..Default::default()
            });
        }
    };
    let mut down_since: Option<Instant> = None;
    loop {
        if cfg.supervisor.is_some() && !watching(v1) && !lk.busy.load(Ordering::Relaxed) {
            // Not wanted: no subscription, so an on-demand perfd exits when idle.
            down_since = None;
            show("inactive", &mut shown);
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let conn = UnixStream::connect(sock).and_then(|s| {
            s.set_read_timeout(Some(Duration::from_secs(1)))?;
            Ok(s)
        });
        let mut s = match conn {
            Ok(s) => s,
            Err(_) => {
                let since = *down_since.get_or_insert_with(Instant::now);
                match &cfg.supervisor {
                    Some(sup) => {
                        ask_start(v1, sup);
                        if since.elapsed() >= START_GIVE_UP {
                            show("unavailable", &mut shown);
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    None => {
                        show("unavailable", &mut shown);
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
                continue;
            }
        };
        down_since = None;
        if s.write_all(b"subscribe live\n").is_err() {
            continue;
        }
        let Ok(rs) = s.try_clone() else { continue };
        let mut r = BufReader::new(rs);
        shown = "";
        lk.connected.store(true, Ordering::Relaxed);
        let mut last_hold: Option<Instant> = None;
        loop {
            let watching = watching(v1);
            if cfg.supervisor.is_some() && !watching && !lk.busy.load(Ordering::Relaxed) {
                break;
            }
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
        lk.connected.store(false, Ordering::Relaxed);
        lk.busy.store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// A test is armed or running, or a lap session is open: the link keeps perfd (and its
/// `performance_result` events) while nobody looks.
fn section_busy(p: &PerformanceSection) -> bool {
    matches!(
        p.state.as_deref(),
        Some("waiting" | "armed" | "running" | "done")
    ) || p
        .lap
        .as_ref()
        .and_then(|l| l.state.as_deref())
        .is_some_and(|s| s != "off")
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
                v1.perf_link.busy.store(section_busy(&p), Ordering::Relaxed);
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
    let cfg = v1.cfg.perfd.as_ref().ok_or_else(down)?;
    let mut s = connect(v1, cfg).ok_or_else(down)?;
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

/// Connects to perfd; on demand, asks the supervisor to start it first when its socket does
/// not answer, and waits up to [`START_WAIT`] for it.
fn connect(v1: &V1, cfg: &PerfdCfg) -> Option<UnixStream> {
    if let Ok(s) = UnixStream::connect(&cfg.socket) {
        return Some(s);
    }
    let sup = cfg.supervisor.as_ref()?;
    let end = Instant::now() + START_WAIT;
    while Instant::now() < end {
        ask_start(v1, sup);
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(s) = UnixStream::connect(&cfg.socket) {
            return Some(s);
        }
    }
    None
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
    // On demand, the first look starts perfd: wait a little for its own section.
    if s.v1
        .cfg
        .perfd
        .as_ref()
        .is_some_and(|c| c.supervisor.is_some())
    {
        let end = Instant::now() + Duration::from_secs(3);
        while !s.v1.perf_link.connected.load(Ordering::Relaxed) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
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
    // The clips as they are on the card now (perf::clips: perfd on demand saves none, and the
    // lock after a test renames the clip).
    perf::clips::resolve(s.v1.dev.sd_root(), &mut d.summary, t0, &rows, &|p| {
        crate::files::mp4_duration_cached(p)
    });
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
