//! `hello`, phone pairing (API.md §3, on `dtt_core::pairing::PairingServer`) and browser
//! sign-in (§4.6).
//!
//! **Codes on the camera display.** There is no display service (`shell`) yet, so the codes
//! are exposed through two local-only mechanisms that `shell` can use later:
//!
//! - the display file (default `/tmp/camweb-display.json`, mode 0600, replaced atomically):
//!   `{"pairing": {"state", "code", "code_expires_in_s", "attempts_left"}, "web_login": {…},
//!   "ssid", "uptime_ms"}`, rewritten every second while a window is open and once when both
//!   close;
//! - the control socket (`ctl`, default `/tmp/camweb.ctl`, mode 0600) to open and close the
//!   windows, list and revoke clients, and *Forget all*.
//!
//! In mock mode the codes are also logged, and `POST /api/v1/debug/pairing/open` and
//! `/debug/web-login/open` (loopback only) open the windows.

use std::time::{Duration, Instant};

use dtt_core::encoding::{b64u, hex, random_bytes, sha256_hex, unb64u};
use dtt_core::events::EventKind;
use dtt_core::pairing::{Bundle, MAX_CLIENT_NAME, MAX_PHONE_KEYS, WindowState, new_code, new_kid};
use hyper::header::{self, HeaderName};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle_eq::ct_eq;
use zeroize::Zeroizing;

use super::auth::SESSION_COOKIE;
use super::http::{ApiError, HResult, bad_request, invalid_value, ok, parse_body, put};
use super::store::ClientRec;
use super::{
    API_REVISION, Ctx, FEATURES_ALL, Inner, LoginWindow, MAX_BROWSER_SESSIONS, MODEL, PRODUCT,
    SESSION_LIFETIME_S, V1,
};
use crate::logx::log;
use crate::router::Req;
use crate::state::AppState;

/// Browser sign-in code lifetime (CONTRACTS).
pub const LOGIN_CODE_LIFETIME: Duration = Duration::from_secs(120);
/// Failures before sign-in closes.
pub const LOGIN_MAX_FAILURES: u8 = 5;

mod subtle_eq {
    /// Constant-time comparison of two short strings.
    pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

/// The sign-in window, after expiry: `(code, seconds left, attempts left)`.
pub fn login_state(g: &mut Inner, now: Instant) -> Option<(String, u64, u8)> {
    if g.login.as_ref().is_some_and(|w| now >= w.expires) {
        g.login = None;
    }
    g.login.as_ref().map(|w| {
        (
            w.code.to_string(),
            w.expires.saturating_duration_since(now).as_secs(),
            LOGIN_MAX_FAILURES - w.failures,
        )
    })
}

/// Opens the pairing window (camera display: *Pair a phone*). Returns the code.
pub fn open_pairing(v1: &V1) -> String {
    let code = {
        let mut g = v1.lock();
        g.pairing.open_window(Instant::now())
    };
    if v1.cfg.mock {
        log(&format!("pairing window open: code {code} (valid 2:00)"));
    } else {
        log("pairing window open");
    }
    v1.refresh_display();
    v1.set_status(dtt_core::events::Status {
        wifi: Some(super::events::wifi_section(v1)),
        ..Default::default()
    });
    code
}

pub fn close_pairing(v1: &V1) {
    v1.lock().pairing.close_window();
    v1.refresh_display();
}

/// Opens browser sign-in (camera display: *Sign in a browser*). Returns the code.
pub fn open_login(v1: &V1) -> String {
    let code = new_code();
    let shown = code.to_string();
    v1.lock().login = Some(LoginWindow {
        code,
        expires: Instant::now() + LOGIN_CODE_LIFETIME,
        failures: 0,
        last_attempt: None,
    });
    if v1.cfg.mock {
        log(&format!("browser sign-in open: code {shown} (valid 2:00)"));
    } else {
        log("browser sign-in open");
    }
    v1.refresh_display();
    shown
}

pub fn close_login(v1: &V1) {
    v1.lock().login = None;
    v1.refresh_display();
}

fn window_json(st: WindowState) -> Value {
    match st {
        WindowState::Closed => json!({"state": "closed"}),
        WindowState::Open {
            code_expires_in_s,
            attempts_left,
            ..
        } => json!({"state": "open", "code_expires_in_s": code_expires_in_s,
                     "attempts_left": attempts_left}),
        WindowState::Closing { in_s } => json!({"state": "closing", "closes_in_s": in_s}),
    }
}

/// `GET /api/v1/hello` (open; nothing secret).
pub fn hello(s: &AppState, _: &Req) -> HResult {
    let v1 = &s.v1;
    let mut g = v1.lock();
    let now = Instant::now();
    let pairing = window_json(g.pairing.state(now));
    let web_login = match login_state(&mut g, now) {
        Some((_, exp, left)) => {
            json!({"state": "open", "code_expires_in_s": exp, "attempts_left": left})
        }
        None => json!({"state": "closed"}),
    };
    let features: Vec<&str> = FEATURES_ALL.iter().copied().filter(|f| v1.has(f)).collect();
    ok(&json!({
        "api": 1, "api_revision": API_REVISION, "product": PRODUCT, "model": MODEL,
        "camera_id": g.identity.camera_id, "ssid": v1.hotspot_info(&g).ssid,
        "epoch": g.verifier.epoch(), "time": v1.now_str(&g), "time_valid": v1.time_valid(&g),
        "paired": g.clients.iter().any(|c| !c.is_browser()),
        "pairing": pairing, "web_login": web_login, "features": features,
    }))
}

fn need_hotspot(ctx: &Ctx) -> Result<(), ApiError> {
    if ctx.on_hotspot {
        Ok(())
    } else {
        Err(ApiError::new(
            403,
            "not_on_hotspot",
            "only on the camera hotspot",
        ))
    }
}

fn b64_field(v: &str, what: &str) -> Result<Vec<u8>, ApiError> {
    unb64u(v).ok_or_else(|| bad_request(format!("{what} is not base64url")))
}

#[derive(Deserialize)]
struct StartReq {
    client_name: String,
    #[serde(default = "phone")]
    client_kind: String,
    msg_b: String,
}

fn phone() -> String {
    "phone".into()
}

/// `POST /api/v1/pair/start`.
pub fn pair_start(s: &AppState, req: &Req) -> HResult {
    need_hotspot(&req.ctx)?;
    let b: StartReq = parse_body(&req.body)?;
    if b.client_kind == "browser" || b.client_kind.is_empty() || b.client_kind.len() > 32 {
        return Err(invalid_value("client_kind must name a phone-like client"));
    }
    let msg_b = b64_field(&b.msg_b, "msg_b")?;
    let r = {
        let mut g = s.v1.lock();
        let phones = g.clients.iter().filter(|c| !c.is_browser()).count();
        g.pairing.start(
            Instant::now(),
            &b.client_name,
            &b.client_kind,
            &msg_b,
            phones,
        )?
    };
    ok(
        &json!({"session": b64u(&r.session), "msg_a": b64u(&r.msg_a),
               "expires_in_s": r.expires_in_s}),
    )
}

#[derive(Deserialize)]
struct FinishReq {
    session: String,
    confirm: String,
}

/// `POST /api/v1/pair/finish`.
pub fn pair_finish(s: &AppState, req: &Req) -> HResult {
    need_hotspot(&req.ctx)?;
    let b: FinishReq = parse_body(&req.body)?;
    let session = b64_field(&b.session, "session")?;
    let confirm = b64_field(&b.confirm, "confirm")?;
    let v1 = &s.v1;
    let port = req.ctx.conn.map_or(8080, |c| c.local.port());
    let res = {
        let mut g = v1.lock();
        let hs = v1.hotspot_info(&g);
        let key = &g.identity.device_key;
        let bundle = Bundle {
            v: 1,
            kid: String::new(),
            camera_id: g.identity.camera_id.clone(),
            camera_name: hs.ssid.clone(),
            ssid: hs.ssid.clone(),
            passphrase: hs.passphrase.clone(),
            security: hs.security.clone(),
            bssid: hs.bssid.clone(),
            address: v1.cfg.hotspot_ip.to_string(),
            port,
            device_key: b64u(&key.public_key()),
            device_key_id: key.key_id(),
        };
        let taken: Vec<String> = g.clients.iter().map(|c| c.kid.clone()).collect();
        g.pairing
            .finish(Instant::now(), &session, &confirm, bundle, |k| {
                taken.iter().any(|t| t == k)
            })
    };
    match res {
        Ok(r) => ok(&json!({"kid": r.kid, "sealed": b64u(&r.sealed)})),
        Err(e) => {
            // A wrong confirmation shows a new code (or closes the window).
            v1.refresh_display();
            Err(e.into())
        }
    }
}

/// `POST /api/v1/pair/confirm` (signed with the new key): activates it.
pub fn pair_confirm(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    let kid = req.ctx.kid().to_owned();
    let (snap, ev) = {
        let mut g = v1.lock();
        let phones = g.clients.iter().filter(|c| !c.is_browser()).count();
        if phones >= MAX_PHONE_KEYS {
            return Err(dtt_core::pairing::PairingError::Busy.into());
        }
        let issued = g.pairing.confirm(Instant::now(), &kid)?;
        let now = v1.camera_now_in(&g);
        g.verifier
            .keys_mut()
            .active
            .insert(issued.kid.clone(), Zeroizing::new(*issued.api_key));
        g.clients.push(ClientRec {
            kid: issued.kid.clone(),
            kind: issued.client_kind.clone(),
            name: issued.client_name.clone(),
            created_at: now,
            last_seen_at: now,
            key: Some(hex(&*issued.api_key)),
            token_sha256: None,
            expires_at: None,
        });
        let ev = v1.emit_locked(
            &mut g,
            EventKind::Client {
                change: "paired".into(),
                kid: issued.kid.clone(),
                name: issued.client_name.clone(),
                client_kind: issued.client_kind.clone(),
            },
        );
        (v1.clients_snapshot(&mut g), ev)
    };
    v1.save(super::store::CLIENTS_FILE, snap);
    if let Some(e) = ev {
        v1.append_history(&e);
    }
    log(&format!("paired {kid}"));
    v1.refresh_display();
    ok(&json!({"ok": true}))
}

#[derive(Deserialize)]
struct LoginReq {
    code: String,
    #[serde(default)]
    name: String,
}

fn session_cookie(token: &str, max_age: i64) -> String {
    format!("{SESSION_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}")
}

/// `POST /api/v1/web/login {"code", "name"}` → `{"kid"}` and the session cookie.
pub fn web_login(s: &AppState, req: &Req) -> HResult {
    let v1 = &s.v1;
    let b: LoginReq = parse_body(&req.body)?;
    let name = if b.name.trim().is_empty() {
        "Browser".to_owned()
    } else {
        b.name.trim().to_owned()
    };
    if name.len() > MAX_CLIENT_NAME || name.chars().any(char::is_control) {
        return Err(invalid_value(
            "name must be 1-64 bytes without control characters",
        ));
    }
    let now = Instant::now();
    let (kid, token, snap, ev) = {
        let mut g = v1.lock();
        if !req.ctx.on_hotspot && !g.prefs.web_on_home_wifi {
            return Err(ApiError::new(
                403,
                "not_on_hotspot",
                "browser sign-in works only on the camera hotspot",
            ));
        }
        if login_state(&mut g, now).is_none() {
            return Err(ApiError::new(
                409,
                "pairing_closed",
                "browser sign-in is not open; choose Sign in a browser on the camera",
            ));
        }
        let w = g.login.as_mut().expect("checked above");
        if w.last_attempt
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1))
        {
            return Err(ApiError::new(429, "rate_limited", "one attempt per second").retry_after(1));
        }
        w.last_attempt = Some(now);
        if !ct_eq(w.code.as_bytes(), b.code.trim().as_bytes()) {
            w.failures += 1;
            let closed = w.failures >= LOGIN_MAX_FAILURES;
            if closed {
                g.login = None;
            }
            drop(g);
            v1.refresh_display();
            return Err(if closed {
                ApiError::new(429, "too_many_attempts", "sign-in closed after 5 failures")
                    .retry_after(1)
            } else {
                ApiError::new(401, "bad_signature", "wrong code")
            });
        }
        let cam_now = v1.camera_now_in(&g);
        g.clients
            .retain(|c| !(c.is_browser() && c.expires_at.is_some_and(|e| cam_now > e)));
        if g.clients.iter().filter(|c| c.is_browser()).count() >= MAX_BROWSER_SESSIONS {
            return Err(ApiError::new(409, "busy", "too many browser sessions")
                .details(json!({"limit": MAX_BROWSER_SESSIONS})));
        }
        g.login = None;
        let token = Zeroizing::new(b64u(&random_bytes::<32>()));
        let kid = loop {
            let k = new_kid();
            if !g.clients.iter().any(|c| c.kid == k) {
                break k;
            }
        };
        g.clients.push(ClientRec {
            kid: kid.clone(),
            kind: "browser".into(),
            name: name.clone(),
            created_at: cam_now,
            last_seen_at: cam_now,
            key: None,
            token_sha256: Some(sha256_hex(token.as_bytes())),
            expires_at: Some(cam_now + SESSION_LIFETIME_S),
        });
        let ev = v1.emit_locked(
            &mut g,
            EventKind::Client {
                change: "paired".into(),
                kid: kid.clone(),
                name,
                client_kind: "browser".into(),
            },
        );
        (kid, token, v1.clients_snapshot(&mut g), ev)
    };
    v1.save(super::store::CLIENTS_FILE, snap);
    if let Some(e) = ev {
        v1.append_history(&e);
    }
    v1.refresh_display();
    log(&format!("browser signed in: {kid}"));
    let mut r = ok(&json!({ "kid": kid }))?;
    put(
        r.headers_mut(),
        header::SET_COOKIE,
        &session_cookie(&token, SESSION_LIFETIME_S),
    );
    Ok(r)
}

/// `POST /api/v1/web/logout`: ends this browser session and clears the cookie.
pub fn web_logout(s: &AppState, req: &Req) -> HResult {
    let Some(a) = req.ctx.auth.as_ref().filter(|a| a.cookie) else {
        return Err(bad_request(
            "not a browser session; phones revoke with DELETE /clients/{kid}",
        ));
    };
    super::control::revoke_kid(&s.v1, &a.kid);
    let mut r = ok(&json!({"ok": true}))?;
    put(r.headers_mut(), header::SET_COOKIE, &session_cookie("", 0));
    Ok(r)
}

/// `Set-Cookie` that clears the session cookie.
pub fn clear_cookie_header() -> (HeaderName, String) {
    (header::SET_COOKIE, session_cookie("", 0))
}
