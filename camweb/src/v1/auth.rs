//! Request authentication (API.md §4): HMAC signatures through `dtt_core::auth::Verifier`,
//! or the browser session cookie (§4.6).

use std::pin::Pin;
use std::time::Instant;

use dtt_core::auth::{AuthError, BodyHash, SignedRequest, Verified, header as dh};
use dtt_core::encoding::sha256_hex;
use hyper::body::Incoming;
use hyper::{HeaderMap, Method};

use super::http::{ApiError, cookie};
use super::{Auth, V1};
use crate::state::AppState;

/// Name of the browser session cookie (CONTRACTS).
pub const SESSION_COOKIE: &str = "dtt_session";

/// Reads a request body of at most `limit` bytes (413 `too_large` beyond).
pub async fn read_body(body: &mut Incoming, limit: usize) -> Result<Vec<u8>, ApiError> {
    use hyper::body::Body as _;
    let mut out = Vec::new();
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx)).await;
        match frame {
            None => return Ok(out),
            Some(Err(e)) => return Err(super::http::bad_request(format!("reading body: {e}"))),
            Some(Ok(f)) => {
                if let Ok(d) = f.into_data() {
                    if out.len() + d.len() > limit {
                        return Err(ApiError::new(
                            413,
                            "too_large",
                            format!("request body over {limit} bytes"),
                        ));
                    }
                    out.extend_from_slice(&d);
                }
            }
        }
    }
}

fn is_signed(h: &HeaderMap) -> bool {
    h.contains_key(dh::KEY_ID) || h.contains_key(dh::SIGNATURE)
}

/// Authenticates a request whose body hash is known. See [`authenticate_verified`].
#[allow(clippy::too_many_arguments)]
pub fn authenticate(
    s: &AppState,
    pair_confirm: bool,
    method: &Method,
    raw_path: &str,
    raw_query: &str,
    h: &HeaderMap,
    body: BodyHash,
    on_hotspot: bool,
) -> Result<Auth, ApiError> {
    authenticate_verified(
        s,
        pair_confirm,
        method,
        raw_path,
        raw_query,
        h,
        body,
        on_hotspot,
    )
    .map(|(a, _)| a)
}

/// HMAC (when `Dtt-Key-Id`/`Dtt-Signature` are present) or the session cookie. For
/// `pair/confirm` only HMAC with the issued, unconfirmed key is accepted. Returns the
/// `Verified` of an HMAC request, whose `check_body` a streamed upload must call.
#[allow(clippy::too_many_arguments)]
pub fn authenticate_verified(
    s: &AppState,
    pair_confirm: bool,
    method: &Method,
    raw_path: &str,
    raw_query: &str,
    h: &HeaderMap,
    body: BodyHash,
    on_hotspot: bool,
) -> Result<(Auth, Option<Verified>), ApiError> {
    let v1 = &s.v1;
    if is_signed(h) {
        let get = |name: &str| h.get(name).and_then(|v| v.to_str().ok());
        let mut g = v1.lock();
        let now = Instant::now();
        if pair_confirm {
            let kid = get(dh::KEY_ID).unwrap_or("").to_owned();
            let pending = g.pairing.pending_key(now, &kid);
            g.verifier.keys_mut().pending = pending.map(|k| (kid, k));
        }
        let camera_now = v1.camera_now_in(&g);
        let req = SignedRequest {
            method: method.as_str(),
            raw_path,
            raw_query,
            body,
        };
        let res = g.verifier.verify(&req, get, camera_now, now);
        let was_pending = g.verifier.keys_mut().pending.take();
        let verified = res?;
        if pair_confirm {
            if was_pending.is_none_or(|(k, _)| k != verified.key_id) {
                return Err(AuthError::UnknownKey.into());
            }
        } else {
            v1.touch(&mut g, &verified.key_id);
        }
        return Ok((
            Auth {
                kid: verified.key_id.clone(),
                cookie: false,
            },
            Some(verified),
        ));
    }
    if pair_confirm {
        return Err(AuthError::AuthRequired.into());
    }
    let Some(token) = cookie(h, SESSION_COOKIE) else {
        return Err(AuthError::AuthRequired.into());
    };
    let kid = session_kid(v1, token, on_hotspot)?;
    Ok((Auth { kid, cookie: true }, None))
}

/// The kid of a session token: 401 `auth_required` if unknown, 401 `session_expired` after
/// 30 days, 403 `not_on_hotspot` on home Wi-Fi unless `web_on_home_wifi`.
pub fn session_kid(v1: &V1, token: &str, on_hotspot: bool) -> Result<String, ApiError> {
    let hash = sha256_hex(token.as_bytes());
    let mut g = v1.lock();
    let now = v1.camera_now_in(&g);
    let Some(c) = g
        .clients
        .iter()
        .find(|c| c.is_browser() && c.token_sha256.as_deref() == Some(hash.as_str()))
    else {
        return Err(AuthError::AuthRequired.into());
    };
    if c.expires_at.is_some_and(|e| now > e) {
        return Err(ApiError::new(
            401,
            "session_expired",
            "the browser session expired; sign in again",
        ));
    }
    if !on_hotspot && !g.prefs.web_on_home_wifi {
        return Err(ApiError::new(
            403,
            "not_on_hotspot",
            "browser sessions work only on the camera hotspot",
        ));
    }
    let kid = c.kid.clone();
    v1.touch(&mut g, &kid);
    Ok(kid)
}
