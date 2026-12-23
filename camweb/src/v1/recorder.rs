//! camweb with recorderd as the recorder (`-recorderd PATH`; docs/RECORDERD-VALIDATION.md G5).
//!
//! recorderd owns the recording, the card and its own settings (`/data/recorderd.json`), so the
//! API routes that Phase 1 answers from cardv's FIFO and nvconf go to recorderd's socket here,
//! in its framed mode (recorderd/README.md "Framed mode"): settings, actions, moments, Not an
//! event, deletes, stills, the time zone, and the status sections recorderd owns. Each call is
//! one short connection: `0x10` request, `0x11` response (and a `0x12` body for stills).
//! recorderd's errors are API.md §2.3 objects and pass through with their code and details.
//!
//! Also here: the one-time carry-over of the owner's cardv settings (nvconf) into recorderd's
//! ([`migration_values`]), done at the first start with recorderd.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyper::header::{self, HeaderName};
use hyper::{Method, StatusCode};
use serde_json::{Map, Value, json};

use super::http::{ApiError, HResult, json as json_resp, ok, parse_body, put};
use crate::httputil::{Body, response};
use crate::logx::log;
use crate::router::Req;
use crate::state::AppState;

const K_REQUEST: u8 = 0x10;
const K_RESPONSE: u8 = 0x11;
const K_BLOB: u8 = 0x12;
/// Largest response accepted (a large still is well under this).
const MAX_FRAME: usize = 4 << 20;
/// How long one call may take (recorderd answers engine calls within its tick).
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long the ones may take that move or delete clips: recorderd answers when the card has
/// done them all, and gives up after 30 s itself. The app waits 40 s.
const CARD_TIMEOUT: Duration = Duration::from_secs(35);

/// How long recorderd may take to answer `op`.
pub fn answer_timeout(op: &str) -> Duration {
    match op {
        "not_event" | "delete" => CARD_TIMEOUT,
        _ => TIMEOUT,
    }
}

/// The features recorderd adds to Phase 1's (`hello.features`).
pub const FEATURES: &[&str] = &[
    "still",
    "thumbs",
    "clip_index",
    "moments",
    "not_event",
    "incident",
];

/// A connection-per-call client for recorderd's framed socket.
#[derive(Debug, Clone)]
pub struct Recorder {
    pub socket: PathBuf,
}

/// Why a call failed.
#[derive(Debug)]
pub enum CallError {
    /// recorderd is not reachable or broke the protocol.
    Unavailable(String),
    /// recorderd answered with an API error object.
    Api(Value),
}

impl CallError {
    pub fn into_api(self) -> ApiError {
        match self {
            CallError::Unavailable(m) => {
                ApiError::new(503, "recorder_unavailable", format!("recorderd: {m}")).retry_after(5)
            }
            CallError::Api(e) => {
                let code = e.get("code").and_then(Value::as_str).unwrap_or("internal");
                let message = e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("recorderd error")
                    .to_owned();
                let (status, code) = static_code(code);
                let mut err = ApiError::new(status, code, message);
                if let Some(d) = e.get("details") {
                    err = err.details(d.clone());
                }
                if let Some(s) = e.get("retry_after_s").and_then(Value::as_u64) {
                    err = err.retry_after(s);
                }
                err
            }
        }
    }
}

/// recorderd's error codes as camweb's (static) codes, with their HTTP status.
pub fn static_code(code: &str) -> (u16, &'static str) {
    const CODES: &[(&str, u16)] = &[
        ("bad_request", 400),
        ("invalid_json", 400),
        ("invalid_value", 400),
        ("unknown_setting", 400),
        ("not_found", 404),
        ("protected", 409),
        ("event_space_full", 409),
        ("file_in_use", 409),
        ("conflict", 409),
        ("busy", 409),
        ("no_card", 503),
        ("sd_unavailable", 503),
        ("sd_busy", 503),
        ("camera_unavailable", 503),
        ("heat", 503),
        ("unavailable", 503),
        ("not_supported", 501),
    ];
    CODES
        .iter()
        .find(|(c, _)| *c == code)
        .map_or((500, "internal"), |&(c, s)| (s, c))
}

fn write_frame(s: &mut UnixStream, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut msg = Vec::with_capacity(5 + payload.len());
    msg.push(kind);
    msg.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    msg.extend_from_slice(payload);
    s.write_all(&msg)
}

fn read_frame(s: &mut UnixStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    s.read_exact(&mut h)?;
    let len = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame of {len} bytes"),
        ));
    }
    let mut payload = vec![0u8; len];
    s.read_exact(&mut payload)?;
    Ok((h[0], payload))
}

impl Recorder {
    pub fn new(socket: PathBuf) -> Recorder {
        Recorder { socket }
    }

    /// Sends `req` and returns recorderd's `{"ok": true, …}` response, and the body frame that
    /// follows when the response has a non-zero `length` (stills).
    pub fn call_with_body(&self, req: &Value) -> Result<(Value, Option<Vec<u8>>), CallError> {
        let un = |e: std::io::Error| CallError::Unavailable(e.to_string());
        let mut s = UnixStream::connect(&self.socket).map_err(un)?;
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        s.set_read_timeout(Some(answer_timeout(op))).map_err(un)?;
        s.set_write_timeout(Some(TIMEOUT)).map_err(un)?;
        write_frame(&mut s, K_REQUEST, req.to_string().as_bytes()).map_err(un)?;
        let (kind, body) = read_frame(&mut s).map_err(un)?;
        if kind != K_RESPONSE {
            return Err(CallError::Unavailable(format!("frame kind {kind:#x}")));
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| CallError::Unavailable("response is not JSON".into()))?;
        if v.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(CallError::Api(v.get("error").cloned().unwrap_or(v)));
        }
        let len = v.get("length").and_then(Value::as_u64).unwrap_or(0);
        if len == 0 {
            return Ok((v, None));
        }
        let (kind, blob) = read_frame(&mut s).map_err(un)?;
        if kind != K_BLOB || blob.len() as u64 != len {
            return Err(CallError::Unavailable("bad body frame".into()));
        }
        Ok((v, Some(blob)))
    }

    pub fn call(&self, req: &Value) -> Result<Value, CallError> {
        self.call_with_body(req).map(|(v, _)| v)
    }

    /// As [`Recorder::call`], as an API result.
    pub fn api(&self, req: &Value) -> Result<Value, ApiError> {
        self.call(req).map_err(CallError::into_api)
    }
}

/// The response without its `ok` member.
fn strip_ok(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("ok");
    }
    v
}

/// Who made a change, for recorderd's activity log.
fn by(req: &Req) -> String {
    match req.ctx.kid() {
        "" => "camweb".into(),
        kid => format!("camweb:{kid}"),
    }
}

// ----------------------------------------------------------------- settings

/// recorderd's schema and values (`settings_get`).
pub fn settings_get(r: &Recorder) -> Result<(Vec<Value>, Map<String, Value>), ApiError> {
    let v = r.api(&json!({"op": "settings_get"}))?;
    let schema = v
        .get("schema")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let values = v
        .get("values")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Ok((schema, values))
}

/// `settings_patch` (all-or-nothing in recorderd).
pub fn settings_patch(
    r: &Recorder,
    values: Map<String, Value>,
    who: &str,
) -> Result<Value, ApiError> {
    r.api(&json!({"op": "settings_patch", "values": values, "by": who}))
        .map(strip_ok)
}

// ------------------------------------------------------------------ actions

/// `record_start`, `record_stop`, `photo`, `format_sd` (the rest stay camweb's).
pub fn action(r: &Recorder, name: &str, req: &Req) -> HResult {
    let v = r.api(&json!({"op": "action", "name": name, "by": by(req)}))?;
    let mut v = strip_ok(v);
    if let Some(o) = v.as_object_mut() {
        o.insert("ok".into(), true.into());
    }
    ok(&v)
}

// ------------------------------------------------------------------ moments

/// `POST /api/v1/moments` (API.md §9.1).
pub fn mark(r: &Recorder, req: &Req) -> HResult {
    let mut b: Map<String, Value> = if req.body.is_empty() {
        Map::new()
    } else {
        parse_body(&req.body)?
    };
    b.insert("op".into(), "mark".into());
    b.insert("by".into(), by(req).into());
    let v = r.api(&Value::Object(b))?;
    Ok(json_resp(StatusCode::ACCEPTED, &strip_ok(v)))
}

/// `GET /api/v1/moments`: recorderd's items, newest first.
pub fn moments(r: &Recorder) -> HResult {
    let v = r.api(&json!({"op": "moments"}))?;
    ok(&v.get("items").cloned().unwrap_or_else(|| json!([])))
}

/// `POST /api/v1/files/not-event {"ids"}`.
pub fn not_event(r: &Recorder, req: &Req) -> HResult {
    let mut b: Map<String, Value> = parse_body(&req.body)?;
    b.insert("op".into(), "not_event".into());
    b.insert("by".into(), by(req).into());
    ok(&strip_ok(r.api(&Value::Object(b))?))
}

/// `POST /api/v1/files/delete {"paths", "ids", "include_protected"}`: recorderd checks open
/// files and protection, and deletes (the card is its own, mounted root-only).
pub fn delete(r: &Recorder, req: &Req) -> HResult {
    let mut b: Map<String, Value> = parse_body(&req.body)?;
    b.retain(|k, _| matches!(k.as_str(), "paths" | "ids" | "include_protected"));
    b.insert("op".into(), "delete".into());
    b.insert("by".into(), by(req).into());
    ok(&strip_ok(r.api(&Value::Object(b))?))
}

// ------------------------------------------------------------------- stills

/// `GET|HEAD /api/v1/still/{camera}?size=` (API.md §6): recorderd's JPEG with its ETag.
pub fn still(r: &Recorder, req: &Req) -> HResult {
    let cam = req.params.get("camera");
    if cam != "front" && cam != "rear" {
        return Err(super::http::not_found("camera is front or rear"));
    }
    let size = match req.query.get("size") {
        "" | "small" => "small",
        "large" => "large",
        _ => return Err(super::http::invalid_value("size is small or large")),
    };
    let inm = req
        .headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut q = json!({"op": "still", "camera": cam, "size": size});
    if !inm.is_empty() && inm != "*" {
        q["if_none_match"] = json!(inm.trim_matches('"'));
    }
    let (v, jpeg) = r.call_with_body(&q).map_err(CallError::into_api)?;
    let etag = v.get("etag").and_then(Value::as_str).unwrap_or("");
    let tag = format!("\"{}\"", etag.trim_matches('"'));
    let mut h = hyper::HeaderMap::new();
    put(&mut h, header::CACHE_CONTROL, "private, no-cache");
    put(&mut h, header::ETAG, &tag);
    if let Some(at) = v.get("captured_at").and_then(Value::as_str) {
        put(&mut h, HeaderName::from_static("dtt-captured-at"), at);
    }
    let refresh = v.get("refresh_s").and_then(Value::as_u64).unwrap_or(3);
    put(
        &mut h,
        HeaderName::from_static("dtt-refresh-s"),
        &refresh.to_string(),
    );
    if inm == "*" || v.get("not_modified").and_then(Value::as_bool) == Some(true) {
        return Ok(response(StatusCode::NOT_MODIFIED, h, Body::empty()));
    }
    put(&mut h, header::CONTENT_TYPE, "image/jpeg");
    if req.method == Method::HEAD {
        return Ok(response(StatusCode::OK, h, Body::empty()));
    }
    Ok(response(
        StatusCode::OK,
        h,
        Body::from_vec(jpeg.unwrap_or_default()),
    ))
}

// --------------------------------------------------------------------- time

/// Tells recorderd the zone and source after camweb has set the clock (API.md §10.3); its
/// clip names follow the zone. A failure is logged: the clock itself is set.
pub fn time(r: &Recorder, utc_offset_s: i64, source: &str, who: &str) {
    let q = json!({"op": "time", "utc_offset_s": utc_offset_s, "source": source, "by": who});
    if let Err(e) = r.call(&q) {
        log(&format!("recorderd time: {e:?}"));
    }
}

// ------------------------------------------------------------------- clock

/// How often recorderd has set the clock from GPS in this run, and whether a fix has agreed
/// with the clock as it was (`clock` op); `None` when it does not answer.
pub fn gps_clock(r: &Recorder) -> Option<(u64, bool)> {
    let v = r.call(&json!({"op": "clock"})).ok()?;
    Some((v["gps_sets"].as_u64()?, v["gps_agrees"] == true))
}

// ------------------------------------------------------------------- status

/// recorderd's status for the sampler: the sections ([`owned_sections`] picks its own), and
/// the heat step it has from powerd (0 when it does not say). The step is a plain number among
/// the sections: a `thermal` section would replace the temperatures camweb measured.
pub fn status(r: &Recorder) -> Option<(Value, u8)> {
    let mut v = r.call(&json!({"op": "status"})).ok()?;
    let st = v.get_mut("status")?.take();
    let step = st["heat_step"].as_u64().unwrap_or(0).min(3) as u8;
    Some((st, step))
}

/// Whether clients see the heat step (`thermal.step`, `step_name`, `actions`). Off: a
/// step of 2 would end live view here ([`super::control::live`]) and in the app, the rear view
/// in Android Auto with it, and live view goes on in a hot camera (owner, DECISIONS D24).
/// Updates are refused from step 2 either way.
pub const HEAT_STEP_TO_CLIENTS: bool = false;

/// Adds the heat step to the temperatures: powerd's names and actions (powerd/src/heat.rs).
pub fn set_heat(t: &mut dtt_core::events::ThermalSection, step: u8) {
    const NAMES: [&str; 4] = ["normal", "warm", "hot", "critical"];
    const ACTIONS: [&str; 4] = ["screen_dim", "live_off", "downloads_paused", "fps_reduced"];
    let i = usize::from(step.min(3));
    t.step = Some(step);
    t.step_name = Some(NAMES[i].into());
    let n = [0, 1, 3, 4][i];
    t.actions = Some(ACTIONS[..n].iter().map(|a| (*a).into()).collect());
}

/// recorderd's whole status with the instruments' tables in its `pipeline` object (the frame
/// ledger by reason, the feeds' counters, per-thread CPU, the preflight), for the diagnostics
/// bundle. recorderd builds them only when asked: they are too much for every poll. A
/// recorderd that does not know `detail` answers with its plain status.
pub fn status_detail(r: &Recorder) -> Option<Value> {
    r.call(&json!({"op": "status", "detail": true}))
        .ok()
        .and_then(|v| v.get("status").cloned())
}

// ---------------------------------------------------------------- migration

/// The marker in camweb's data directory: the cardv settings have been carried over.
pub const MIGRATED_FILE: &str = "recorderd-migrated";
/// The second marker: the settings recorderd gained after the first migration
/// ([`LATER_IDS`]) have been carried over too. A camera migrated before them gets only those.
pub const MIGRATED_LATER_FILE: &str = "recorderd-migrated-2";
/// recorderd settings added after the first migration (G3: the speaker volume).
pub const LATER_IDS: &[&str] = &["speaker_volume"];

/// Both markers written: nothing left to carry over.
pub fn migrated(data_dir: &Path) -> bool {
    data_dir.join(MIGRATED_FILE).exists() && data_dir.join(MIGRATED_LATER_FILE).exists()
}

/// recorderd settings from the owner's cardv settings (`Camera.Menu.*` in nvconf) and camweb's
/// watermark setting. Only values that map cleanly; everything else keeps recorderd's default.
pub fn migration_values(
    nv: &BTreeMap<String, String>,
    watermark_on: Option<bool>,
) -> Map<String, Value> {
    let get = |k: &str| nv.get(&format!("Camera.Menu.{k}")).map(|v| v.trim());
    let on = |k: &str| match get(k) {
        Some("ON") => Some(true),
        Some("OFF") => Some(false),
        _ => None,
    };
    let mut m = Map::new();
    if let Some(n) = match get("VideoClipTime") {
        Some("1MIN") => Some(60),
        Some("2MIN") => Some(120),
        Some("3MIN") => Some(180),
        _ => None,
    } {
        m.insert("clip_length_s".into(), json!(n));
    }
    if let Some(b) = on("ApkGetMic") {
        m.insert("audio".into(), json!(b));
    }
    if let Some(s) = match get("GSensor") {
        Some("LEVEL4") => Some("high"),
        Some("LEVEL2") => Some("mid"),
        Some("LEVEL0") => Some("low"),
        Some("OFF") => Some("off"),
        _ => None,
    } {
        m.insert("gsensor_sensitivity".into(), json!(s));
    }
    if let Some(s) = match get("ParkMonitoring") {
        Some("HIGH") => Some("high"),
        Some("LOW") => Some("low"),
        Some("OFF") => Some("off"),
        _ => None,
    } {
        m.insert("gsensor_parking_sensitivity".into(), json!(s));
    }
    if let Some(s) = match get("VideoRes") {
        Some(r) if r.starts_with("3840x2160") => Some("2160p30"),
        Some(r) if r.starts_with("2560x1440") => Some("1440p30"),
        Some(r) if r.eq_ignore_ascii_case("1920x1080P60") => Some("1080p60"),
        _ => None,
    } {
        m.insert("front_mode".into(), json!(s));
    }
    // `60HZ` is the stock factory value (cgi_config.bin), set whether or not anyone chose it:
    // carried over, it put 60 Hz on a camera in India (car test, 20 Dec 2026). Only a change
    // from it is a choice; otherwise recorderd's 50 Hz stands until the phone gives its country
    // (super::mains).
    if let Some(s) = match get("Flicker") {
        Some("50HZ") => Some("50"),
        _ => None,
    } {
        m.insert("anti_flicker".into(), json!(s));
    }
    if let Some(b) = on("SpeedStamp") {
        m.insert("burnin_speed".into(), json!(b));
    }
    if let Some(b) = on("GpsStamp") {
        m.insert("burnin_gps".into(), json!(b));
    }
    if let Some(u) = match get("SpeedUnit") {
        Some("km/h") => Some("kmh"),
        Some("mph") => Some("mph"),
        _ => None,
    } {
        m.insert("burnin_speed_unit".into(), json!(u));
    }
    if let Some(f) = match get("DateFormat") {
        Some("0") => Some("ymd"),
        Some("1") => Some("mdy"),
        Some("2") => Some("dmy"),
        _ => None,
    } {
        m.insert("burnin_date_format".into(), json!(f));
    }
    // The stock web CGI's levels (speedcam::player::stock_db): OFF, VOL4, VOL7, VOL10.
    if let Some(v) = match get("ApkGetVol") {
        Some("OFF") => Some(0),
        Some("VOL4") => Some(40),
        Some("VOL7") => Some(70),
        Some("VOL10") => Some(100),
        _ => None,
    } {
        m.insert("speaker_volume".into(), json!(v));
    }
    if let Some(b) = watermark_on {
        m.insert("burnin_logo".into(), json!(b));
    }
    m
}

/// Keeps only the ids recorderd's schema has, with values it allows (recorderd's patch is
/// all-or-nothing, so one bad value would lose every other).
pub fn filter_to_schema(values: Map<String, Value>, schema: &[Value]) -> Map<String, Value> {
    values
        .into_iter()
        .filter(|(id, v)| {
            schema
                .iter()
                .find(|s| s.get("id").and_then(Value::as_str) == Some(id))
                .is_some_and(|s| allowed(s, v))
        })
        .collect()
}

fn allowed(spec: &Value, v: &Value) -> bool {
    match spec.get("type").and_then(Value::as_str) {
        Some("bool") => v.is_boolean(),
        Some("int") => v.as_i64().is_some_and(|n| {
            spec.get("min")
                .and_then(Value::as_i64)
                .is_none_or(|m| n >= m)
                && spec
                    .get("max")
                    .and_then(Value::as_i64)
                    .is_none_or(|m| n <= m)
        }),
        _ => spec
            .get("options")
            .and_then(Value::as_array)
            .is_some_and(|o| o.iter().any(|x| x.get("value") == Some(v))),
    }
}

/// Once per camera: carries the cardv settings over (see [`migration_values`]), then writes
/// the marker. Retried at the next start when recorderd is not up yet.
pub fn migrate_once(
    r: &Recorder,
    data_dir: &Path,
    nv: &BTreeMap<String, String>,
    watermark_on: Option<bool>,
) {
    let marker = data_dir.join(MIGRATED_FILE);
    let later = data_dir.join(MIGRATED_LATER_FILE);
    if later.exists() && marker.exists() {
        return;
    }
    // Migrated before LATER_IDS existed: only those, so the owner's changes since stay.
    let only_later = marker.exists();
    let (schema, _) = match settings_get(r) {
        Ok(s) => s,
        Err(e) => {
            log(&format!(
                "settings migration: recorderd not ready ({})",
                e.message
            ));
            return;
        }
    };
    let mut values = filter_to_schema(migration_values(nv, watermark_on), &schema);
    if only_later {
        values.retain(|k, _| LATER_IDS.contains(&k.as_str()));
    }
    let n = values.len();
    if n > 0
        && let Err(e) = settings_patch(r, values, "migration")
    {
        log(&format!("settings migration: {}", e.message));
        return;
    }
    let written = if only_later {
        std::fs::write(&later, format!("{n}\n"))
    } else {
        std::fs::write(&marker, format!("{n}\n")).and_then(|()| std::fs::write(&later, "0\n"))
    };
    match written {
        Ok(()) => log(&format!(
            "settings migration: {n} cardv settings carried over to recorderd"
        )),
        Err(e) => log(&format!("settings migration: marker: {e}")),
    }
}

/// `AppState`'s recorder, if recorderd is the recorder.
pub fn of(s: &AppState) -> Option<&Recorder> {
    s.v1.rec.as_ref()
}

/// The owner's cardv settings as stored (the persisted `/config` copy: with recorderd there is
/// no cardv to keep the RAM copy).
fn stock_settings() -> BTreeMap<String, String> {
    crate::device::nvconf::read_nv_store(Path::new("/"), 0).unwrap_or_default()
}

/// Runs [`migrate_once`] in the background until it has written its marker (recorderd may
/// still be starting), then brings the anti-flicker to the phone's country
/// ([`super::mains::apply`]): every 10 s for 10 min.
pub fn start_migration(s: &Arc<AppState>) {
    let Some(r) = s.v1.rec.clone() else {
        return;
    };
    let data = s.v1.cfg.data_dir.clone();
    let s = s.clone();
    std::thread::spawn(move || {
        let nv = (!migrated(&data)).then(stock_settings);
        let watermark = super::watermark::is_on(&data);
        for _ in 0..60 {
            if let Some(nv) = &nv
                && !migrated(&data)
            {
                migrate_once(&r, &data, nv, Some(watermark));
            }
            if migrated(&data) && super::mains::apply(&s) {
                return;
            }
            std::thread::sleep(Duration::from_secs(10));
        }
    });
}

/// A setting value typed from its text (the screen's ctl `setting <id> <value>`), per the
/// schema entry's type: `true`/`false` (also `ON`/`OFF`), numbers, or an option string.
pub fn typed(spec: &Value, text: &str) -> Option<Value> {
    match spec.get("type").and_then(Value::as_str) {
        Some("bool") => match text {
            "true" | "ON" | "on" => Some(json!(true)),
            "false" | "OFF" | "off" => Some(json!(false)),
            _ => None,
        },
        Some("int") => text.parse::<i64>().ok().map(Value::from),
        _ => {
            // Options may be numbers (clip length) or strings.
            let opts = spec.get("options").and_then(Value::as_array)?;
            opts.iter()
                .filter_map(|o| o.get("value"))
                .find(|v| {
                    v.as_str() == Some(text) || v.as_i64().is_some_and(|n| n.to_string() == text)
                })
                .cloned()
        }
    }
}

/// One setting from the screen (camweb ctl), with the API's error codes.
pub fn set_one(r: &Recorder, id: &str, text: &str, who: &str) -> Result<(), &'static str> {
    let (schema, _) = settings_get(r).map_err(|e| e.code)?;
    let spec = schema
        .iter()
        .find(|s| s.get("id").and_then(Value::as_str) == Some(id))
        .ok_or("unknown_setting")?;
    let v = typed(spec, text).ok_or("invalid_value")?;
    let mut m = Map::new();
    m.insert(id.into(), v);
    settings_patch(r, m, &format!("camweb:{who}"))
        .map(|_| ())
        .map_err(|e| e.code)
}

/// The sections recorderd owns, from its `status` (anything else in it is ignored, and a
/// section that does not parse is left out rather than failing the rest).
pub fn owned_sections(v: Value) -> dtt_core::events::Status {
    let mut out = Map::new();
    for k in ["recording", "cameras", "sd", "gps"] {
        if let Some(x) = v.get(k) {
            out.insert(k.into(), x.clone());
        }
    }
    serde_json::from_value(Value::Object(out.clone())).unwrap_or_else(|_| {
        let mut st = dtt_core::events::Status::default();
        for (k, x) in out {
            let one: Map<String, Value> = [(k, x)].into_iter().collect();
            if let Ok(part) = serde_json::from_value::<dtt_core::events::Status>(Value::Object(one))
            {
                st.apply(part);
            }
        }
        st
    })
}
