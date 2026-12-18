//! v1 response helpers: JSON bodies with `Cache-Control: no-store` and the error object of
//! API.md §2.3 (`{"error": {"code", "message", "retry_after_s", "details"}}`).

use dtt_core::auth::AuthError;
use dtt_core::pairing::PairingError;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Request, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::httputil::{Body, Resp, response, set, set_static};

/// Result of a v1 handler.
pub type HResult = Result<Resp, ApiError>;

/// JSON body with the given status and `Cache-Control: no-store`.
pub fn json<T: Serialize + ?Sized>(code: StatusCode, v: &T) -> Resp {
    let mut h = HeaderMap::new();
    set_static(&mut h, "content-type", "application/json");
    set_static(&mut h, "cache-control", "no-store");
    response(
        code,
        h,
        Body::from_vec(serde_json::to_vec(v).unwrap_or_default()),
    )
}

/// 200 with a JSON body.
pub fn ok<T: Serialize + ?Sized>(v: &T) -> HResult {
    Ok(json(StatusCode::OK, v))
}

/// `{"ok": true}`.
pub fn ok_true() -> HResult {
    ok(&json!({"ok": true}))
}

/// An API error (§2.3). 429 and 503 always carry `Retry-After`.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub retry_after_s: Option<u64>,
    /// Boxed to keep `Result<_, ApiError>` small (clippy `result_large_err`).
    pub details: Option<Box<Value>>,
    pub headers: Vec<(header::HeaderName, String)>,
}

impl ApiError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> ApiError {
        ApiError {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code,
            message: message.into(),
            retry_after_s: None,
            details: None,
            headers: Vec::new(),
        }
    }

    pub fn retry_after(mut self, s: u64) -> ApiError {
        self.retry_after_s = Some(s);
        self
    }

    pub fn details(mut self, d: Value) -> ApiError {
        self.details = Some(Box::new(d));
        self
    }

    pub fn header(mut self, name: header::HeaderName, value: &str) -> ApiError {
        self.headers.push((name, value.to_owned()));
        self
    }

    pub fn into_resp(self) -> Resp {
        let mut e = serde_json::Map::new();
        e.insert("code".into(), self.code.into());
        e.insert("message".into(), self.message.into());
        let mut retry = self.retry_after_s;
        if retry.is_none()
            && (self.status == StatusCode::TOO_MANY_REQUESTS
                || self.status == StatusCode::SERVICE_UNAVAILABLE)
        {
            retry = Some(1);
        }
        if let Some(r) = retry {
            e.insert("retry_after_s".into(), r.into());
        }
        if let Some(d) = self.details {
            e.insert("details".into(), *d);
        }
        let mut resp = json(self.status, &json!({ "error": e }));
        if let Some(r) = retry {
            set(resp.headers_mut(), header::RETRY_AFTER, &r.to_string());
        }
        for (k, v) in self.headers {
            set(resp.headers_mut(), k, &v);
        }
        resp
    }
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> ApiError {
        let message = match e {
            AuthError::BadRequest => "malformed authentication headers or request line",
            AuthError::AuthRequired => "sign in or sign the request",
            AuthError::UnknownKey => "unknown or revoked key",
            AuthError::StaleEpoch => "the epoch changed; re-sign with Dtt-Epoch",
            AuthError::ClockSkew => "timestamp outside the 120 s window; use Dtt-Time",
            AuthError::BadSignature => "signature does not verify",
            AuthError::Replay => "nonce already used",
            AuthError::Busy => "replay cache full; retry shortly",
        };
        let err = ApiError::new(e.http_status(), e.code(), message);
        if e == AuthError::Busy {
            err.retry_after(5)
        } else {
            err
        }
    }
}

impl From<PairingError> for ApiError {
    fn from(e: PairingError) -> ApiError {
        let err = ApiError::new(e.http_status(), e.code(), e.to_string());
        match e {
            PairingError::Busy => {
                err.details(json!({ "limit": dtt_core::pairing::MAX_PHONE_KEYS }))
            }
            PairingError::RateLimited => err.retry_after(1),
            _ => err,
        }
    }
}

pub fn bad_request(msg: impl Into<String>) -> ApiError {
    ApiError::new(400, "bad_request", msg)
}

pub fn invalid_json(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(400, "invalid_json", e.to_string())
}

pub fn invalid_value(msg: impl Into<String>) -> ApiError {
    ApiError::new(400, "invalid_value", msg)
}

pub fn not_found(msg: impl Into<String>) -> ApiError {
    ApiError::new(404, "not_found", msg)
}

pub fn not_supported(feature: &str) -> ApiError {
    ApiError::new(
        501,
        "not_supported",
        format!("feature {feature:?} is not available on this camera build"),
    )
}

pub fn internal(msg: impl Into<String>) -> ApiError {
    ApiError::new(500, "unavailable", msg)
}

/// Parses a JSON request body (an empty body is `{}`).
pub fn parse_body<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    let b: &[u8] = if body.iter().all(u8::is_ascii_whitespace) {
        b"{}"
    } else {
        body
    };
    serde_json::from_slice(b).map_err(|e| {
        if e.is_data() {
            invalid_value(e.to_string())
        } else {
            invalid_json(e)
        }
    })
}

/// Value of one cookie from the `Cookie` headers.
pub fn cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
}

/// A request header as a string.
pub fn hdr<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

/// True when the request may carry a body (Content-Length > 0 or chunked).
pub fn has_body<B>(req: &Request<B>) -> bool {
    let h = req.headers();
    h.contains_key(header::TRANSFER_ENCODING)
        || hdr(h, "content-length")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .is_some_and(|n| n > 0)
}

/// Sets a header from a string (ignored if not a valid header value).
pub fn put(h: &mut HeaderMap, name: header::HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        h.insert(name, v);
    }
}
