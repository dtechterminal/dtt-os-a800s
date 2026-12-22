//! Request authentication (API.md §4): HMAC signatures through `dtt_core::auth::Verifier`,
//! or the browser session cookie (§4.6), and the back-off for sources that keep sending bad
//! signatures ([`SourceLimiter`], API.md §4.7).

use std::collections::HashMap;
use std::net::IpAddr;
use std::pin::Pin;
use std::time::{Duration, Instant};

use dtt_core::auth::{AuthError, BodyHash, SignedRequest, Verified, header as dh};
use dtt_core::encoding::sha256_hex;
use hyper::body::{Bytes, Incoming};
use hyper::{HeaderMap, Method};

use super::http::{ApiError, cookie};
use super::{Auth, V1};
use crate::logx::log;
use crate::state::AppState;

/// Name of the browser session cookie (CONTRACTS).
pub const SESSION_COOKIE: &str = "dtt_session";

/// Failed signatures (`bad_signature`, `unknown_key`) from one source address within
/// [`FAILURE_WINDOW`] that start a block (API.md §4.7).
pub const FAILURE_LIMIT: u32 = 10;
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// The first block; each further block doubles, up to [`BLOCK_MAX`].
pub const BLOCK_FIRST: Duration = Duration::from_secs(30);
pub const BLOCK_MAX: Duration = Duration::from_secs(15 * 60);
/// A source with no failures for this long (after its block ended) is forgotten.
pub const FORGET_AFTER: Duration = Duration::from_secs(10 * 60);
/// Sources tracked at once (the least recent is dropped beyond).
pub const MAX_SOURCES: usize = 256;

struct Source {
    window_start: Instant,
    failures: u32,
    blocked_until: Option<Instant>,
    next_block: Duration,
    /// Last failure, or the end of the current block.
    last: Instant,
}

/// Per-source-address back-off after repeated bad signatures (PLAN §11 S5). While a source is
/// blocked every signed request from it answers 429 `rate_limited` with `Retry-After`,
/// before its signature is checked. Stale epochs, clock skew and replays do not count: an
/// honest client causes those and recovers by itself.
#[derive(Default)]
pub struct SourceLimiter {
    sources: HashMap<IpAddr, Source>,
}

impl SourceLimiter {
    /// Seconds left of `ip`'s block, if it is blocked.
    pub fn blocked(&self, ip: IpAddr, now: Instant) -> Option<u64> {
        let until = self.sources.get(&ip)?.blocked_until.filter(|u| *u > now)?;
        let left = until.duration_since(now);
        Some(left.as_secs() + u64::from(left.subsec_nanos() > 0))
    }

    /// Records a failure; returns the block length when this failure starts a block.
    pub fn failure(&mut self, ip: IpAddr, now: Instant) -> Option<Duration> {
        self.sources.retain(|_, s| {
            now.saturating_duration_since(s.last) < FORGET_AFTER
                || s.blocked_until.is_some_and(|u| u > now)
        });
        if !self.sources.contains_key(&ip)
            && self.sources.len() >= MAX_SOURCES
            && let Some(oldest) = self
                .sources
                .iter()
                .min_by_key(|(_, s)| s.last)
                .map(|(k, _)| *k)
        {
            self.sources.remove(&oldest);
        }
        let s = self.sources.entry(ip).or_insert(Source {
            window_start: now,
            failures: 0,
            blocked_until: None,
            next_block: BLOCK_FIRST,
            last: now,
        });
        if now.saturating_duration_since(s.window_start) > FAILURE_WINDOW {
            s.window_start = now;
            s.failures = 0;
        }
        s.failures += 1;
        s.last = s.last.max(now);
        if s.failures < FAILURE_LIMIT {
            return None;
        }
        let d = s.next_block;
        s.blocked_until = Some(now + d);
        s.last = now + d;
        s.next_block = (d * 2).min(BLOCK_MAX);
        s.failures = 0;
        s.window_start = now;
        Some(d)
    }

    /// Number of sources tracked (tests).
    pub fn len(&self) -> usize {
        self.sources.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }
}

/// How long a request body may stand still, and the most a whole JSON body may take
/// ([`super::V1::body_wait`]). A phone that leaves the hotspot in the middle of a body sends
/// neither FIN nor RST, and the camera has nothing to send on that connection, so only a
/// timer ends the wait.
pub const BODY_WAIT: Duration = Duration::from_secs(30);

/// The next data of a request body (`None` at its end). Nothing for `wait`, or a connection
/// that broke, is the same 400: the upload was interrupted.
pub async fn next_data(body: &mut Incoming, wait: Duration) -> Result<Option<Bytes>, ApiError> {
    use hyper::body::Body as _;
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx));
        match tokio::time::timeout(wait, frame).await {
            Ok(None) => return Ok(None),
            Ok(Some(Ok(f))) => {
                if let Ok(d) = f.into_data() {
                    return Ok(Some(d));
                }
            }
            _ => return Err(super::http::bad_request("upload interrupted")),
        }
    }
}

/// Reads a request body of at most `limit` bytes (413 `too_large` beyond) within `wait`.
pub async fn read_body(
    body: &mut Incoming,
    limit: usize,
    wait: Duration,
) -> Result<Vec<u8>, ApiError> {
    let all = async {
        let mut out = Vec::new();
        while let Some(d) = next_data(body, wait).await? {
            if out.len() + d.len() > limit {
                return Err(ApiError::new(
                    413,
                    "too_large",
                    format!("request body over {limit} bytes"),
                ));
            }
            out.extend_from_slice(&d);
        }
        Ok(out)
    };
    tokio::time::timeout(wait, all)
        .await
        .unwrap_or_else(|_| Err(super::http::bad_request("upload interrupted")))
}

fn is_signed(h: &HeaderMap) -> bool {
    h.contains_key(dh::KEY_ID) || h.contains_key(dh::SIGNATURE)
}

/// Whether a request could pass [`authenticate`] at all, by its headers alone: a key id the
/// camera knows (for `pair/confirm` also the one it just issued), or a valid session. The body
/// of any other request is not read. Nothing is recorded here, neither the nonce nor a failure:
/// `authenticate` gives the answer and counts it.
pub fn may_pass(v1: &V1, pair_confirm: bool, h: &HeaderMap, on_hotspot: bool) -> bool {
    if is_signed(h) {
        let kid = super::http::hdr(h, dh::KEY_ID).unwrap_or("");
        let mut g = v1.lock();
        return g.verifier.keys().active.contains_key(kid)
            || (pair_confirm && g.pairing.pending_key(Instant::now(), kid).is_some());
    }
    !pair_confirm
        && cookie(h, SESSION_COOKIE).is_some_and(|t| session_kid(v1, t, on_hotspot).is_ok())
}

/// Authenticates a request whose body hash is known. See [`authenticate_verified`].
#[allow(clippy::too_many_arguments)]
pub fn authenticate(
    s: &AppState,
    peer: Option<IpAddr>,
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
        peer,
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
/// `pair/confirm` only HMAC with the issued, unconfirmed key is accepted (or, for 3 s after
/// it was activated, the same key again: a lost response). Returns the `Verified` of an HMAC
/// request, whose `check_body` a streamed upload must call. `peer` is the source address
/// for the [`SourceLimiter`].
#[allow(clippy::too_many_arguments)]
pub fn authenticate_verified(
    s: &AppState,
    peer: Option<IpAddr>,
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
        if let Some(ip) = peer
            && let Some(left) = g.limiter.blocked(ip, now)
        {
            return Err(ApiError::new(
                429,
                "rate_limited",
                "too many bad signatures from this address",
            )
            .retry_after(left.max(1)));
        }
        let kid = get(dh::KEY_ID).unwrap_or("").to_owned();
        let mut repeat_confirm = false;
        if pair_confirm {
            let pending = g.pairing.pending_key(now, &kid);
            repeat_confirm = pending.is_none() && g.pairing.recently_confirmed(now, &kid);
            g.verifier.keys_mut().pending = pending.map(|k| (kid.clone(), k));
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
        let verified = match res {
            Ok(v) => v,
            Err(e) => {
                if matches!(e, AuthError::BadSignature | AuthError::UnknownKey)
                    && let Some(ip) = peer
                    && let Some(d) = g.limiter.failure(ip, now)
                {
                    log(&format!(
                        "{ip}: {FAILURE_LIMIT} bad signatures, blocked for {} s",
                        d.as_secs()
                    ));
                }
                return Err(e.into());
            }
        };
        if pair_confirm {
            let issued = was_pending.is_some_and(|(k, _)| k == verified.key_id);
            if !issued && !(repeat_confirm && verified.key_id == kid) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([192, 168, 1, n])
    }

    fn fail_n(l: &mut SourceLimiter, a: IpAddr, now: Instant, n: u32) -> Option<Duration> {
        let mut last = None;
        for _ in 0..n {
            last = l.failure(a, now);
        }
        last
    }

    #[test]
    fn blocks_after_ten_failures_and_doubles() {
        let mut l = SourceLimiter::default();
        let t = Instant::now();
        assert_eq!(fail_n(&mut l, ip(2), t, FAILURE_LIMIT - 1), None);
        assert_eq!(l.blocked(ip(2), t), None);
        assert_eq!(l.failure(ip(2), t), Some(BLOCK_FIRST));
        assert_eq!(l.blocked(ip(2), t), Some(30));
        assert_eq!(l.blocked(ip(3), t), None, "other sources are not affected");
        // After the block, ten more failures block for twice as long, up to 15 min.
        let mut at = t + BLOCK_FIRST;
        assert_eq!(l.blocked(ip(2), at), None);
        let mut want = BLOCK_FIRST * 2;
        for _ in 0..8 {
            assert_eq!(fail_n(&mut l, ip(2), at, FAILURE_LIMIT), Some(want));
            at += want;
            want = (want * 2).min(BLOCK_MAX);
        }
        assert_eq!(want, BLOCK_MAX);
    }

    #[test]
    fn slow_failures_and_old_sources_are_forgotten() {
        let mut l = SourceLimiter::default();
        let t = Instant::now();
        // Nine failures a minute never block.
        for m in 0..5 {
            let at = t + Duration::from_secs(61 * m);
            assert_eq!(fail_n(&mut l, ip(2), at, FAILURE_LIMIT - 1), None);
        }
        // A blocked source is forgotten 10 min after its block ends: back to 30 s.
        let at = t + Duration::from_secs(400);
        assert_eq!(fail_n(&mut l, ip(4), at, FAILURE_LIMIT), Some(BLOCK_FIRST));
        let later = at + BLOCK_FIRST + FORGET_AFTER;
        assert_eq!(
            fail_n(&mut l, ip(4), later, FAILURE_LIMIT),
            Some(BLOCK_FIRST)
        );
    }

    #[test]
    fn the_table_is_bounded() {
        let mut l = SourceLimiter::default();
        let t = Instant::now();
        for i in 0..(MAX_SOURCES as u32 + 50) {
            let a = IpAddr::from((0x0a00_0000u32 + i).to_be_bytes());
            l.failure(a, t + Duration::from_millis(u64::from(i)));
        }
        assert_eq!(l.len(), MAX_SOURCES);
    }
}
