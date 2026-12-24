//! Status and history (API.md §5.2, §5.4), live view (§7), settings, actions, time, network
//! and clients (§10).

use std::sync::Arc;

use dtt_core::encoding::random_bytes;
use dtt_core::events::{EventKind, close_code};
use dtt_core::time::{format_rfc3339, parse_rfc3339};
use hyper::Request;
use hyper::StatusCode;
use hyper::body::Incoming;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::http::{ApiError, HResult, invalid_value, json as json_resp, not_found, ok, parse_body};
use super::store::{self, Prefs};
use super::{V1, ctx_of, nav, recorder, require_auth, speedcams, watermark};
use crate::hotspot::{HotspotInfo, Reset};
use crate::live::{LiveCtl, LiveError, SESSION_LIMIT, StopReason, WRITE_TIMEOUT, handle_live};
use crate::logx::log;
use crate::router::{BoxFut, Params, Req};
use crate::settings::Setting;
use crate::state::AppState;
use crate::sys::civil_from_unix;

const PASSPHRASE_ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";

/// A hotspot passphrase in the CONTRACTS format: 4 groups of 5 characters.
pub fn new_passphrase() -> String {
    let mut out = String::with_capacity(23);
    let mut n = 0;
    while n < 20 {
        let b = random_bytes::<1>()[0];
        // Rejection sampling for a uniform pick from 31 symbols.
        if usize::from(b) < 248 {
            if n > 0 && n % 5 == 0 {
                out.push('-');
            }
            out.push(char::from(
                PASSPHRASE_ALPHABET[usize::from(b) % PASSPHRASE_ALPHABET.len()],
            ));
            n += 1;
        }
    }
    out
}

/// The current hotspot from the [`crate::hotspot::HotspotSource`]. Only the mock has a
/// passphrase of its own: on the camera hostapd runs with netd's, whatever an older camweb left
/// in the prefs.
pub fn hotspot(v1: &V1, g: &super::Inner) -> HotspotInfo {
    let mut h = v1.hotspot.info();
    if v1.cfg.mock
        && let Some(p) = &g.prefs.hotspot_passphrase
    {
        h.passphrase = p.clone();
    }
    h
}

// ------------------------------------------------------------------ status

/// `GET /api/v1/status`.
pub fn status(s: &AppState, _: &Req) -> HResult {
    super::events::fresh_blocking(&s.v1);
    ok(&s.v1.full_status())
}

/// `GET /api/v1/events/history?after=&limit=` (oldest first).
pub fn history(s: &AppState, req: &Req) -> HResult {
    let after: u64 = match req.query.get("after") {
        "" => 0,
        a => a
            .parse()
            .map_err(|_| invalid_value("after must be a history_id"))?,
    };
    let limit = match req.query.get("limit") {
        "" => 50,
        l => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=200).contains(n))
            .ok_or_else(|| invalid_value("limit must be 1-200"))?,
    };
    let g = s.v1.lock();
    let items: Vec<&Value> = g
        .hub
        .history
        .iter()
        .filter(|v| v["history_id"].as_u64().is_some_and(|id| id > after))
        .take(limit + 1)
        .collect();
    let more = items.len() > limit;
    let items = &items[..items.len().min(limit)];
    let next = if more {
        items
            .last()
            .and_then(|v| v["history_id"].as_u64())
            .map(|id| id.to_string())
    } else {
        None
    };
    ok(&json!({"items": items, "next_cursor": next}))
}

// -------------------------------------------------------------------- live

/// `GET /api/v1/live/{camera}`.
pub fn live(s: Arc<AppState>, req: Request<Incoming>, params: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("live")?;
        let ctx = ctx_of(&req);
        let auth = require_auth(&ctx)?;
        let cam = params.get("camera").to_owned();
        if cam != "front" && cam != "rear" {
            return Err(not_found("camera is front or rear"));
        }
        super::events::fresh(&s.v1).await;
        let rear = cam == "rear";
        let rear_state = |g: &super::Inner| -> Option<String> {
            g.hub.status.cameras.as_ref()?.rear.as_ref()?.state.clone()
        };
        let check = {
            let s = s.clone();
            move || {
                let g = s.v1.lock();
                let hot = g.hub.status.thermal.as_ref().and_then(|t| t.step) >= Some(2);
                if hot {
                    Some(StopReason::Heat)
                // Only `absent`, not every fault: recorderd ends the stream of a camera it
                // restarts (`no_signal`) itself, and the client may ask again sooner then.
                } else if rear && rear_state(&g).as_deref() == Some("absent") {
                    Some(StopReason::CameraLost)
                } else {
                    None
                }
            }
        };
        if check() == Some(StopReason::Heat) {
            return Err(
                ApiError::new(503, "heat", "live view is off while the camera is hot")
                    .retry_after(60),
            );
        }
        if rear && rear_state(&s.v1.lock()).is_some_and(|st| st != "ok") {
            return Err(camera_unavailable("the rear camera is not connected"));
        }
        let ctl = LiveCtl {
            cancel: s.v1.cancel_rx(&auth.kid),
            check: Arc::new(check),
            limit: SESSION_LIMIT,
            write_timeout: WRITE_TIMEOUT,
        };
        let r = handle_live(s.live.clone(), s.dev.clone(), &cam, ctl).await;
        super::events::update_activity(&s.v1);
        match r {
            Ok(r) => Ok(r),
            Err(LiveError::TooManyViewers) => {
                Err(
                    ApiError::new(503, "too_many_viewers", "two live viewers already")
                        .retry_after(5),
                )
            }
            Err(LiveError::Unavailable(e)) if e == "heat" => {
                Err(ApiError::new(503, "heat", "the camera is too hot").retry_after(60))
            }
            Err(LiveError::Unavailable(e)) if e == "revoked" => {
                Err(dtt_core::auth::AuthError::UnknownKey.into())
            }
            Err(LiveError::Unavailable(e)) => {
                Err(camera_unavailable(&format!("live stream unavailable: {e}")))
            }
        }
    })
}

fn camera_unavailable(msg: &str) -> ApiError {
    ApiError::new(503, "camera_unavailable", msg).retry_after(5)
}

// ---------------------------------------------------------------- settings

/// camweb's own setting (API.md §4.6, Q2).
pub const WEB_ON_HOME_WIFI: &str = "web_on_home_wifi";

fn schema_json(st: &Setting) -> Value {
    let mut o = json!({
        "id": st.prop, "group": st.group, "label": st.label, "type": "enum",
        "options": st.options, "apply": "live",
    });
    if !st.help.is_empty() {
        o["help"] = json!(st.help);
    }
    o
}

fn on_off_str(on: bool) -> &'static str {
    if on { "ON" } else { "OFF" }
}

/// The clip watermark ([`watermark`]): cardv reads it only when it starts, so `apply` is
/// `restart`: it takes effect the next time the camera starts.
fn watermark_schema() -> Value {
    json!({
        "id": watermark::SETTING, "group": "Watermark", "label": "DTT OS logo on clips",
        "help": "The DTT OS logo in the corner of every clip. A change takes effect the next time the camera starts.",
        "type": "enum", "options": [{"value": "ON", "label": "On"}, {"value": "OFF", "label": "Off"}],
        "apply": "restart",
    })
}

/// `GET /api/v1/settings`.
pub fn settings(s: &AppState, _: &Req) -> HResult {
    ok(&settings_doc(s)?)
}

/// The settings document of `GET /api/v1/settings`: `{"schema", "values"}`.
pub fn settings_doc(s: &AppState) -> Result<Value, ApiError> {
    s.v1.need("settings")?;
    if let Some(r) = recorder::of(s) {
        // recorderd's own settings (its burn-in replaces the clip watermark), plus camweb's.
        let (mut schema, mut values) = recorder::settings_get(r)?;
        s.v1.screen.add_to(&mut schema, &mut values);
        schema.push(web_on_home_wifi_schema());
        let web = s.v1.lock().prefs.web_on_home_wifi;
        values.insert(
            WEB_ON_HOME_WIFI.into(),
            if web { "ON" } else { "OFF" }.into(),
        );
        speedcam_settings(s, &mut schema, &mut values);
        nav_settings(s, &mut schema, &mut values);
        return Ok(json!({"schema": schema, "values": values}));
    }
    let dump = s
        .dev
        .nv_dump(0)
        .map_err(|e| super::http::internal(format!("nvconf: {e}")))?;
    let mut schema: Vec<Value> = s.settings.iter().map(schema_json).collect();
    let mut values = Map::new();
    for st in &s.settings {
        if let Some(v) = dump.get(&format!("Camera.Menu.{}", st.store)) {
            values.insert(st.prop.into(), v.clone().into());
        }
    }
    s.v1.screen.add_to(&mut schema, &mut values);
    schema.push(web_on_home_wifi_schema());
    let web = s.v1.lock().prefs.web_on_home_wifi;
    values.insert(
        WEB_ON_HOME_WIFI.into(),
        if web { "ON" } else { "OFF" }.into(),
    );
    schema.push(watermark_schema());
    values.insert(
        watermark::SETTING.into(),
        on_off_str(watermark::is_on(&s.v1.cfg.data_dir)).into(),
    );
    speedcam_settings(s, &mut schema, &mut values);
    nav_settings(s, &mut schema, &mut values);
    Ok(json!({"schema": schema, "values": values}))
}

/// The speed-camera settings (camweb's own, read by speedcamd, whichever recorder runs).
fn speedcam_settings(s: &AppState, schema: &mut Vec<Value>, values: &mut Map<String, Value>) {
    if s.v1.has("speedcams") {
        schema.extend(speedcams::schema());
        for (id, v) in speedcams::values(&s.v1.speedcams.settings()) {
            values.insert(id.into(), v.into());
        }
    }
}

/// The switch for route guidance (camweb's own, whichever recorder runs).
fn nav_settings(s: &AppState, schema: &mut Vec<Value>, values: &mut Map<String, Value>) {
    if s.v1.has("nav") {
        schema.push(nav::schema());
        values.insert(
            nav::SETTING.into(),
            on_off_str(nav::guidance_on(&s.v1)).into(),
        );
    }
}

/// Takes one of camweb's own switches out of a patch: `ON` or `OFF`, else a 400 for it all.
fn take_switch(values: &mut Map<String, Value>, id: &str) -> Result<Option<bool>, ApiError> {
    match values.remove(id) {
        None => Ok(None),
        Some(Value::String(v)) if v == "ON" || v == "OFF" => Ok(Some(v == "ON")),
        Some(_) => Err(ApiError::new(
            400,
            "invalid_value",
            "invalid settings; nothing was applied",
        )
        .details(json!({"errors": [{"id": id, "code": "invalid_value", "message": "ON or OFF"}]}))),
    }
}

/// The `&'static` id of a speed-camera setting.
fn speedcam_id(id: &str) -> &'static str {
    speedcams::IDS
        .into_iter()
        .find(|k| *k == id)
        .expect("is_setting")
}

fn web_on_home_wifi_schema() -> Value {
    json!({
        "id": WEB_ON_HOME_WIFI, "group": "Web UI", "label": "Web UI on home Wi-Fi",
        "help": "Allow browser sign-in and sessions on home Wi-Fi, not only on the camera hotspot.",
        "type": "enum", "options": [{"value": "ON", "label": "On"}, {"value": "OFF", "label": "Off"}],
        "apply": "live",
    })
}

/// `PATCH /api/v1/settings` with recorderd as the recorder: camweb's own id here, the rest in
/// one all-or-nothing `settings_patch`; camweb's is applied only once recorderd's succeeded.
fn patch_recorderd(
    s: &AppState,
    r: &recorder::Recorder,
    req: &Req,
    mut values: Map<String, Value>,
) -> HResult {
    let web = take_switch(&mut values, WEB_ON_HOME_WIFI)?;
    let guidance = if s.v1.has("nav") {
        take_switch(&mut values, nav::SETTING)?
    } else {
        None
    };
    // Speed-camera settings stay with camweb (speedcamd reads them): checked before anything
    // goes to recorderd, applied after it took its part. The camera screen's go to the shell:
    // checked here too (and that it answers), applied last.
    let mut errors = Vec::new();
    let screen_plan = s.v1.screen.take(&mut values, &mut errors);
    let mut sc_plan: Vec<(&str, String)> = Vec::new();
    if s.v1.has("speedcams") {
        let ids: Vec<String> = values
            .keys()
            .filter(|k| speedcams::is_setting(k))
            .cloned()
            .collect();
        for id in ids {
            let v = values.remove(&id).unwrap_or(Value::Null);
            match v.as_str().map(|val| (val, speedcams::validate(&id, val))) {
                Some((val, Ok(()))) => sc_plan.push((speedcam_id(&id), val.to_owned())),
                Some((_, Err(m))) => {
                    errors.push(json!({"id": id, "code": "invalid_value", "message": m}))
                }
                None => errors.push(
                    json!({"id": id, "code": "invalid_value", "message": "value must be a string"}),
                ),
            }
        }
    }
    if !errors.is_empty() {
        return Err(ApiError::new(
            400,
            "invalid_value",
            "invalid settings; nothing was applied",
        )
        .details(json!({ "errors": errors })));
    }
    s.v1.screen.ready(&screen_plan)?;
    let mut applied = Map::new();
    if !values.is_empty() {
        let who = match req.ctx.kid() {
            "" => "camweb".to_owned(),
            k => format!("camweb:{k}"),
        };
        // A changed anti-flicker is someone's choice: the phone's country stops setting it.
        let flicker = values
            .get(super::mains::RECORDERD_ID)
            .and_then(Value::as_str)
            .map(str::to_owned);
        let old_flicker = flicker.as_ref().and_then(|_| {
            recorder::settings_get(r).ok().and_then(|(_, v)| {
                v.get(super::mains::RECORDERD_ID)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        });
        let v = recorder::settings_patch(r, values, &who)?;
        if let Some(f) = &flicker {
            super::mains::chosen(s, old_flicker.as_deref(), f);
        }
        if let Some(a) = v.get("applied").and_then(Value::as_object) {
            applied.extend(a.clone());
        }
    }
    if !sc_plan.is_empty() {
        speedcams::apply(&s.v1, &sc_plan)
            .map_err(|e| super::http::internal(format!("speedcam settings: {e}")))?;
        for (id, _) in &sc_plan {
            applied.insert((*id).into(), "live".into());
        }
    }
    if let Some(on) = web {
        s.v1.lock().prefs.web_on_home_wifi = on;
        s.v1.save_prefs();
        applied.insert(WEB_ON_HOME_WIFI.into(), "live".into());
    }
    if let Some(on) = guidance {
        nav::set_guidance(&s.v1, on)
            .map_err(|e| super::http::internal(format!("route guidance: {e}")))?;
        applied.insert(nav::SETTING.into(), "live".into());
    }
    s.v1.screen.apply(&screen_plan, &mut applied)?;
    ok(&json!({ "applied": applied }))
}

#[derive(Deserialize)]
struct PatchReq {
    values: Map<String, Value>,
}

/// `PATCH /api/v1/settings {"values": {...}}`: validated as a whole, then applied.
pub fn patch_settings(s: &AppState, req: &Req) -> HResult {
    s.v1.need("settings")?;
    let mut b: PatchReq = parse_body(&req.body)?;
    if let Some(r) = recorder::of(s) {
        return patch_recorderd(s, r, req, b.values);
    }
    let mut errors = Vec::new();
    // The camera screen's settings go to the shell (applied first: it is the part that may
    // not answer, and everything is validated by then).
    let screen_plan = s.v1.screen.take(&mut b.values, &mut errors);
    let mut plan: Vec<(&str, String)> = Vec::new();
    let mut sc_plan: Vec<(&str, String)> = Vec::new();
    let mut unknown = false;
    for (id, v) in &b.values {
        let Some(val) = v.as_str() else {
            errors.push(
                json!({"id": id, "code": "invalid_value", "message": "value must be a string"}),
            );
            continue;
        };
        if speedcams::is_setting(id) && s.v1.has("speedcams") {
            match speedcams::validate(id, val) {
                Ok(()) => sc_plan.push((speedcam_id(id), val.to_owned())),
                Err(m) => errors.push(json!({"id": id, "code": "invalid_value", "message": m})),
            }
            continue;
        }
        let own = [WEB_ON_HOME_WIFI, watermark::SETTING, nav::SETTING]
            .into_iter()
            .find(|k| *k == id && (*k != nav::SETTING || s.v1.has("nav")));
        if let Some(id) = own {
            if val == "ON" || val == "OFF" {
                plan.push((id, val.to_owned()));
            } else {
                errors.push(json!({"id": id, "code": "invalid_value", "message": "ON or OFF"}));
            }
            continue;
        }
        match s.settings.iter().find(|st| st.prop == id) {
            None => {
                unknown = true;
                errors.push(
                    json!({"id": id, "code": "unknown_setting", "message": "no such setting"}),
                );
            }
            Some(st) if !st.allows(val) => {
                errors.push(
                    json!({"id": id, "code": "invalid_value", "message": "not one of the options"}),
                );
            }
            Some(st) => plan.push((st.prop, val.to_owned())),
        }
    }
    if !errors.is_empty() {
        let code = if unknown {
            "unknown_setting"
        } else {
            "invalid_value"
        };
        return Err(
            ApiError::new(400, code, "invalid settings; nothing was applied")
                .details(json!({"errors": errors})),
        );
    }
    let mut applied = Map::new();
    s.v1.screen.ready(&screen_plan)?;
    s.v1.screen.apply(&screen_plan, &mut applied)?;
    if !sc_plan.is_empty() {
        speedcams::apply(&s.v1, &sc_plan)
            .map_err(|e| super::http::internal(format!("speedcam settings: {e}")))?;
        for (id, _) in &sc_plan {
            applied.insert((*id).into(), "live".into());
        }
    }
    for (id, val) in plan {
        if id == super::mains::CARDV_ID {
            let old = s.dev.nv_get(0, "Camera.Menu.Flicker").ok();
            super::mains::chosen(s, old.as_deref().map(str::trim), &val);
        }
        if id == WEB_ON_HOME_WIFI {
            s.v1.lock().prefs.web_on_home_wifi = val == "ON";
            s.v1.save_prefs();
        } else if id == nav::SETTING {
            nav::set_guidance(&s.v1, val == "ON")
                .map_err(|e| super::http::internal(format!("route guidance: {e}")))?;
        } else if id == watermark::SETTING {
            watermark::set(&s.v1.cfg.data_dir, val == "ON").map_err(super::http::internal)?;
            applied.insert(id.into(), "restart".into());
            continue;
        } else {
            let st = s
                .settings
                .iter()
                .find(|st| st.prop == id)
                .expect("validated above");
            apply_setting(s, st, &val).map_err(super::http::internal)?;
        }
        applied.insert(id.into(), "live".into());
    }
    ok(&json!({ "applied": applied }))
}

/// Stores a validated camera setting in nvconf and tells cardv (`MenuSet`).
fn apply_setting(s: &AppState, st: &Setting, val: &str) -> Result<(), String> {
    s.dev
        .nv_set(0, &format!("Camera.Menu.{}", st.store), val)
        .map_err(|e| format!("nvconf: {e}"))?;
    if let Err(e) = s.dev.fifo(&format!("MenuSet {}={val}", st.prop)) {
        log(&format!("settings: MenuSet {}: {e}", st.prop));
    }
    Ok(())
}

/// The camera settings' current values, for the camera's own display (ctl `settings`).
pub fn setting_values(s: &AppState) -> Result<Map<String, Value>, String> {
    if let Some(r) = recorder::of(s) {
        return recorder::settings_get(r)
            .map(|(_, v)| v)
            .map_err(|e| e.message);
    }
    let dump = s.dev.nv_dump(0).map_err(|e| format!("nvconf: {e}"))?;
    let mut values = Map::new();
    for st in &s.settings {
        if let Some(v) = dump.get(&format!("Camera.Menu.{}", st.store)) {
            values.insert(st.prop.into(), v.clone().into());
        }
    }
    Ok(values)
}

/// One camera setting from the camera's own display (ctl `setting <id> <value>`), validated as
/// `PATCH /api/v1/settings` validates it. Errors are the API codes.
pub fn set_one(s: &AppState, id: &str, val: &str) -> Result<(), &'static str> {
    if let Some(r) = recorder::of(s) {
        return recorder::set_one(r, id, val, "screen");
    }
    let st = s
        .settings
        .iter()
        .find(|st| st.prop == id)
        .ok_or("unknown_setting")?;
    if !st.allows(val) {
        return Err("invalid_value");
    }
    apply_setting(s, st, val).map_err(|e| {
        log(&format!("settings: {e}"));
        "internal"
    })
}

// ----------------------------------------------------------------- actions

#[derive(Deserialize, Default)]
struct ConfirmReq {
    #[serde(default)]
    confirm: String,
}

/// `POST /api/v1/actions/{name}`.
pub fn action(s: &AppState, req: &Req) -> HResult {
    s.v1.need("actions")?;
    let name = req.params.get("name");
    let b: ConfirmReq = parse_body(&req.body)?;
    if matches!(name, "format_sd" | "factory_reset") && b.confirm != name {
        return Err(ApiError::new(
            409,
            "confirm_required",
            format!("send {{\"confirm\": \"{name}\"}}"),
        ));
    }
    let fifo = |cmd: &str| {
        s.dev
            .fifo(cmd)
            .map_err(|e| super::http::internal(format!("recorder: {e}")))
    };
    if name == "format_sd" {
        // A file open here would keep the card from being unmounted.
        s.v1.lengths.close_for_format();
    }
    if let Some(r) = recorder::of(s)
        && matches!(name, "record_start" | "record_stop" | "photo" | "format_sd")
    {
        return recorder::action(r, name, req);
    }
    match name {
        "record_start" => fifo("rec 1")?,
        "record_stop" => fifo("rec 0")?,
        "photo" => fifo("capture")?,
        "format_sd" => fifo("app 14")?,
        "reboot" => {
            s.v1.flush_last_seen();
            // Asked first: a refusal is this request's answer, and the clients stay connected.
            if let Err(e) = s.dev.reboot() {
                log(&format!("reboot: {e}"));
                return Err(ApiError::new(
                    503,
                    "unavailable",
                    "the camera did not restart",
                ));
            }
            s.v1.lock().hub.close_all(close_code::SHUTDOWN);
            return Ok(json_resp(StatusCode::ACCEPTED, &json!({"ok": true})));
        }
        "factory_reset" => {
            // With recorderd its settings go back to their defaults (the cardv store is not
            // the recorder's then); camweb's own data goes in both cases.
            match recorder::of(s) {
                Some(r) => {
                    r.api(
                        &json!({"op": "action", "name": "reset_settings", "by": "factory_reset"}),
                    )?;
                }
                None => fifo("FactoryReset 0")?,
            }
            return ok(&factory_reset(&s.v1, req.ctx.kid()));
        }
        _ => return Err(not_found("unknown action")),
    }
    ok(&json!({"ok": true}))
}

/// Erases `/data` and starts over with a new identity: every key and session is gone, and the
/// built-in voice pack speaks again. Then netd changes the Wi-Fi password and forgets the home
/// network; the keys are gone also when it does not. Returns the answer (API.md §10.2).
/// `caller`: the client that asked keeps its event socket until netd is done, because the app
/// leaves the camera's Wi-Fi once that closes, and would miss the answer.
pub fn factory_reset(v1: &V1, caller: &str) -> Value {
    if let Err(e) = v1.store.erase() {
        log(&format!("factory reset: {e}"));
    }
    super::voice::factory_reset(v1);
    super::startpic::factory_reset(v1);
    super::language::factory_reset(v1);
    super::nav::factory_reset(v1);
    v1.speedcams.erase();
    let identity = store::load_identity(&v1.store)
        .inspect_err(|e| log(&format!("factory reset: new identity: {e}")))
        .ok();
    let snap = {
        let mut g = v1.lock();
        for c in std::mem::take(&mut g.clients) {
            if c.kid != caller {
                v1.cancel_kid(&mut g, &c.kid);
            }
        }
        g.verifier.keys_mut().active.clear();
        if let Some(i) = identity {
            g.identity = i;
        }
        g.pairing = dtt_core::pairing::PairingServer::new(g.identity.camera_id.clone());
        g.login = None;
        g.hub.clear_history();
        let keep_os = (g.prefs.os_version.clone(), g.prefs.update_counter);
        g.prefs = Prefs {
            hotspot_passphrase: g.prefs.hotspot_passphrase.take().filter(|_| v1.cfg.mock),
            os_version: keep_os.0,
            update_counter: keep_os.1,
            // The zone stays, as the clock does (the zone file is not a key or a setting); so
            // does the country (the settings, a chosen anti-flicker with them, are erased).
            utc_offset_s: g.prefs.utc_offset_s,
            country: g.prefs.country.clone(),
            ..Prefs::default()
        };
        v1.rotate_epoch(&mut g, "clock_set");
        v1.prefs_snapshot(&mut g)
    };
    v1.save(store::PREFS_FILE, snap);
    let saved = v1.save_clients();
    log("factory reset: /data erased, new camera identity");
    let r = reset_hotspot(v1, true, RESET_APPLY_S);
    {
        let mut g = v1.lock();
        v1.cancel_kid(&mut g, caller);
        g.hub.close_all(close_code::REVOKED);
    }
    revoked(
        saved,
        json!({"ok": true, "rotated": r.rotated, "home_cleared": r.home_cleared}),
    )
}

// -------------------------------------------------------------------- time

#[derive(Deserialize)]
struct TimeReq {
    utc: String,
    #[serde(default)]
    utc_offset_s: i64,
    #[serde(default = "phone")]
    source: String,
    /// The phone's country (ISO 3166-1 alpha-2): the anti-flicker follows its mains.
    #[serde(default)]
    country: Option<String>,
}

fn phone() -> String {
    "phone".into()
}

/// `PUT /api/v1/time {"utc", "utc_offset_s", "source"}`: sets the clock, rotates the epoch.
pub fn set_time(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("time")?;
    let b: TimeReq = parse_body(&req.body)?;
    let utc = parse_rfc3339(&b.utc).ok_or_else(|| invalid_value("utc must be RFC 3339 UTC"))?;
    if !(-14 * 3600..=14 * 3600).contains(&b.utc_offset_s) {
        return Err(invalid_value("utc_offset_s must be within ±14 h"));
    }
    if !matches!(b.source.as_str(), "phone" | "gps" | "ntp") {
        return Err(invalid_value("source is phone, gps or ntp"));
    }
    // The system clock holds UTC (CONTRACTS "Camera clock"); local time (cardv's names) stays
    // within the stock 2020-2037 limit.
    if !(2020..=2037).contains(&civil_from_unix(utc + b.utc_offset_s).year) {
        return Err(invalid_value("the camera supports 2020-2037"));
    }
    let country = match b.country.as_deref() {
        None => None,
        Some(c) => Some(
            dtt_core::mains::country_code(c)
                .ok_or_else(|| invalid_value("country is an ISO 3166-1 two-letter code"))?,
        ),
    };
    if let Some(cc) = country {
        let changed = {
            let mut g = v1.lock();
            let changed = g.prefs.country.as_deref() != Some(cc.as_str());
            g.prefs.country = Some(cc);
            changed
        };
        if changed {
            v1.save_prefs();
        }
        // Each time, not only on a change: the recorder may have been switched meanwhile.
        super::mains::apply(s);
    }
    let c = civil_from_unix(utc);
    let snap = {
        let mut g = v1.lock();
        let disciplined = v1.time_valid(&g) && g.prefs.time_source.as_deref() == Some("gps");
        let same_zone = g.prefs.utc_offset_s == b.utc_offset_s;
        if disciplined && same_zone && (utc - v1.camera_now_in(&g)).abs() < 2 && b.source != "gps" {
            return ok(&json!({"time": v1.now_str(&g), "epoch": g.verifier.epoch()}));
        }
        v1.dev
            .set_clock(utc, &c.date_time())
            .map_err(|e| super::http::internal(format!("set clock: {e}")))?;
        v1.set_zone(&mut g, b.utc_offset_s);
        g.prefs.time_source = Some(b.source.clone());
        g.prefs.time_boot_id = Some(v1.boot_id.clone());
        v1.rotate_epoch(&mut g, "clock_set");
        v1.prefs_snapshot(&mut g)
    };
    v1.save(store::PREFS_FILE, snap);
    if let Some(r) = &v1.rec {
        recorder::time(r, b.utc_offset_s, &b.source, "camweb");
    }
    let g = v1.lock();
    ok(&json!({"time": v1.now_str(&g), "epoch": g.verifier.epoch()}))
}

// ----------------------------------------------------------------- network

/// `GET /api/v1/network` (no passphrases).
pub fn network(s: &AppState, _: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("network")?;
    let g = v1.lock();
    let h = hotspot(v1, &g);
    let mut home = json!({"configured": g.prefs.home_ssid.is_some(), "connected": false});
    if let Some(ssid) = &g.prefs.home_ssid {
        home["ssid"] = json!(ssid);
    }
    ok(&json!({
        "hotspot": {"ssid": h.ssid, "bssid": h.bssid, "band": h.band, "channel": h.channel,
                    "security": h.security},
        "home": home,
    }))
}

#[derive(Deserialize)]
struct HomeReq {
    ssid: String,
    passphrase: String,
}

/// `PUT /api/v1/network/home {"ssid", "passphrase"}` (write-only passphrase).
pub fn put_home(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("network")?;
    let b: HomeReq = parse_body(&req.body)?;
    if b.ssid.is_empty() || b.ssid.len() > 32 {
        return Err(invalid_value("ssid must be 1-32 bytes"));
    }
    if !(8..=63).contains(&b.passphrase.len()) {
        return Err(invalid_value("passphrase must be 8-63 characters"));
    }
    {
        let mut g = v1.lock();
        g.prefs.home_ssid = Some(b.ssid);
        g.prefs.home_passphrase = Some(b.passphrase);
    }
    v1.save_prefs();
    push_wifi(v1);
    ok(&json!({"ok": true}))
}

/// `DELETE /api/v1/network/home`.
pub fn delete_home(s: &AppState, _: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("network")?;
    {
        let mut g = v1.lock();
        g.prefs.home_ssid = None;
        g.prefs.home_passphrase = None;
    }
    v1.save_prefs();
    push_wifi(v1);
    ok(&json!({"ok": true}))
}

fn push_wifi(v1: &V1) {
    let w = super::events::wifi_section(v1);
    v1.set_status(dtt_core::events::Status {
        wifi: Some(w),
        ..Default::default()
    });
}

/// `POST /api/v1/network/hotspot/rotate` (hotspot only).
pub fn rotate(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    v1.need("network")?;
    if !req.ctx.on_hotspot {
        return Err(ApiError::new(
            403,
            "not_on_hotspot",
            "only on the camera hotspot",
        ));
    }
    if !reset_hotspot(v1, false, ROTATE_APPLY_S).rotated {
        return Err(ApiError::new(
            503,
            "unavailable",
            "the Wi-Fi password did not change",
        ));
    }
    let p = hotspot(v1, &v1.lock()).passphrase;
    ok(&json!({"passphrase": p, "apply_in_s": ROTATE_APPLY_S}))
}

/// Seconds until the hotspot takes a new passphrase, so that the answer still gets out over the
/// old one: `network/hotspot/rotate`, a factory reset, and *Forget all*, whose answer goes to
/// the camera's own screen (the phones' event sockets still close properly).
const ROTATE_APPLY_S: u64 = 10;
const RESET_APPLY_S: u64 = 5;
const FORGET_APPLY_S: u64 = 2;

/// Has netd give the hotspot a new passphrase and, with `clear_home`, forget the home network.
/// netd owns both and saves them first; camweb keeps no copy. The mock has only its prefs.
fn reset_hotspot(v1: &V1, clear_home: bool, apply_in_s: u64) -> Reset {
    let r = if v1.cfg.mock {
        v1.lock().prefs.hotspot_passphrase = Some(new_passphrase());
        v1.save_prefs();
        Reset {
            rotated: true,
            home_cleared: clear_home,
        }
    } else {
        v1.hotspot.reset(clear_home, apply_in_s)
    };
    log(if r.rotated {
        "the hotspot has a new passphrase"
    } else {
        "the hotspot passphrase was not changed"
    });
    r
}

// ----------------------------------------------------------------- clients

/// `GET /api/v1/clients`.
pub fn clients(s: &AppState, req: &Req) -> HResult {
    s.v1.need("clients")?;
    let mut g = s.v1.lock();
    let now = s.v1.camera_now_in(&g);
    g.clients
        .retain(|c| !(c.is_browser() && c.expires_at.is_some_and(|e| now > e)));
    let me = req.ctx.kid();
    let items: Vec<Value> = g
        .clients
        .iter()
        .map(|c| {
            json!({"kid": c.kid, "kind": c.kind, "name": c.name,
                   "created_at": format_rfc3339(c.created_at),
                   "last_seen_at": format_rfc3339(c.last_seen_at), "current": c.kid == me})
        })
        .collect();
    ok(&items)
}

/// Revokes a key or session: closes its sockets, streams and downloads, records the event.
/// `None` if `kid` was not known, else whether the client table without it is on flash. That is
/// the result of this write, not `last_seen_dirty`: any other client's request sets that too.
pub fn revoke_kid(v1: &V1, kid: &str) -> Option<bool> {
    let (snap, ev) = {
        let mut g = v1.lock();
        let i = g.clients.iter().position(|c| c.kid == kid)?;
        let c = g.clients.remove(i);
        g.verifier.keys_mut().active.remove(kid);
        v1.cancel_kid(&mut g, kid);
        let kind = if c.is_browser() { "browser" } else { "phone" };
        let ev = v1.emit_locked(
            &mut g,
            EventKind::Client {
                change: "revoked".into(),
                kid: c.kid.clone(),
                name: c.name.clone(),
                client_kind: kind.into(),
            },
        );
        (v1.clients_snapshot(&mut g), ev)
    };
    let saved = v1.save(store::CLIENTS_FILE, snap);
    if let Some(e) = ev {
        v1.append_history(&e);
    }
    log(&format!("revoked {kid}"));
    Some(saved)
}

/// The answer to a revocation: with `"saved": false` when `/data` could not be written. The key
/// is refused from now on, but would work again after a restart unless a later try saves it
/// ([`V1::flush_last_seen`], every 5 minutes).
pub fn revoked(saved: bool, mut answer: Value) -> Value {
    if !saved {
        answer["saved"] = false.into();
    }
    answer
}

/// `DELETE /api/v1/clients/{kid}`.
pub fn revoke(s: &AppState, req: &Req) -> HResult {
    s.v1.need("clients")?;
    let kid = req.params.get("kid");
    let Some(saved) = revoke_kid(&s.v1, kid) else {
        return Err(not_found("no such client"));
    };
    let mut r = ok(&revoked(saved, json!({"ok": true})))?;
    if req
        .ctx
        .auth
        .as_ref()
        .is_some_and(|a| a.cookie && a.kid == kid)
    {
        let (k, v) = super::pairing::clear_cookie_header();
        super::http::put(r.headers_mut(), k, &v);
    }
    Ok(r)
}

/// *Forget all* (camera display): revokes every key and session, then has netd change the
/// Wi-Fi password. Returns how many, whether the empty client table is on flash, and whether the
/// password changed.
pub fn forget_all(v1: &V1) -> (usize, bool, bool) {
    // First, so that no phone or browser gets in after the others went.
    super::pairing::close_pairing(v1);
    super::pairing::close_login(v1);
    let kids: Vec<String> = v1.lock().clients.iter().map(|c| c.kid.clone()).collect();
    let mut saved = None;
    for k in &kids {
        // Each write has the whole table, so the last one counts.
        saved = revoke_kid(v1, k).or(saved);
    }
    // Nobody left to revoke, but an earlier revocation may not be on flash yet.
    let saved = saved.unwrap_or_else(|| v1.flush_last_seen());
    let rotated = reset_hotspot(v1, false, FORGET_APPLY_S).rotated;
    (kids.len(), saved, rotated)
}
