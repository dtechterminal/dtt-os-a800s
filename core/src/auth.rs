//! Request authentication, API.md §4: the `DTT1-HMAC-SHA256` canonical string, signing, the
//! camera-side [`Verifier`] and the phone-side [`ClientSigner`].
//!
//! The server checks in the exact order of §4.2 (malformed → unknown key → epoch → clock skew →
//! constant-time MAC → replay) and records a nonce only after the MAC is valid, so
//! unauthenticated junk can never fill the replay cache.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::encoding::{hex, is_lower_hex, random_bytes, sha256, unhex_lower};

/// Scheme name, the first line of the canonical string.
pub const SCHEME: &str = "DTT1-HMAC-SHA256";
/// Accepted distance between `Dtt-Timestamp` and camera time, in seconds.
pub const SIGNATURE_WINDOW_S: i64 = 120;
/// How long a `(kid, nonce)` pair is remembered (monotonic time).
pub const NONCE_TTL: Duration = Duration::from_secs(300);
/// Most `(kid, nonce)` pairs kept; beyond this signed requests get 503 `busy`.
pub const NONCE_CACHE_CAPACITY: usize = 8192;
/// SHA-256 of the empty body, as lowercase hex.
pub const EMPTY_BODY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// Methods that may be signed (exact, uppercase).
pub const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// Header names (CONTRACTS "Request auth headers", "Response headers", "CSRF header").
pub mod header {
    /// Key id from pairing.
    pub const KEY_ID: &str = "Dtt-Key-Id";
    /// Server epoch.
    pub const EPOCH: &str = "Dtt-Epoch";
    /// Camera Unix seconds of the request.
    pub const TIMESTAMP: &str = "Dtt-Timestamp";
    /// 16 random bytes as 32 hex characters.
    pub const NONCE: &str = "Dtt-Nonce";
    /// SHA-256 of the body.
    pub const CONTENT_SHA256: &str = "Dtt-Content-SHA256";
    /// The HMAC.
    pub const SIGNATURE: &str = "Dtt-Signature";
    /// Camera Unix seconds, on every API response.
    pub const TIME: &str = "Dtt-Time";
    /// CSRF header, `X-Camweb: 1` on every non-GET/HEAD request.
    pub const CSRF: &str = "X-Camweb";
}

/// Why a request was refused. [`AuthError::code`] and [`AuthError::http_status`] give the
/// API.md §2.3 error code and status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// 400 `bad_request`: malformed headers, method, path or query.
    BadRequest,
    /// 401 `auth_required`: no signature headers at all.
    AuthRequired,
    /// 401 `unknown_key`.
    UnknownKey,
    /// 401 `stale_epoch`. Also returned by [`ClientSigner`] before any epoch is known.
    StaleEpoch,
    /// 401 `clock_skew`.
    ClockSkew,
    /// 401 `bad_signature`: wrong MAC or body hash mismatch.
    BadSignature,
    /// 401 `replay`.
    Replay,
    /// 503 `busy`: the nonce cache is full.
    Busy,
}

impl AuthError {
    /// Stable error code (API.md §2.3).
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::AuthRequired => "auth_required",
            Self::UnknownKey => "unknown_key",
            Self::StaleEpoch => "stale_epoch",
            Self::ClockSkew => "clock_skew",
            Self::BadSignature => "bad_signature",
            Self::Replay => "replay",
            Self::Busy => "busy",
        }
    }

    /// HTTP status for the error.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::Busy => 503,
            _ => 401,
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for AuthError {}

fn unreserved(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~')
}

/// Percent-encodes bytes with the canonical rule: `A–Z a–z 0–9 - . _ ~` stay, everything else
/// becomes `%XX` (uppercase hex). Use it to build request paths: an encoded segment is already
/// canonical, so the client signs exactly what it sends.
pub fn encode_component(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &c in bytes {
        if unreserved(c) {
            s.push(c as char);
        } else {
            s.push_str(&format!("%{c:02X}"));
        }
    }
    s
}

fn pct_decode(s: &str, plus_is_space: bool) -> Result<Vec<u8>, AuthError> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let pair = b.get(i + 1..i + 3).ok_or(AuthError::BadRequest)?;
                let hi = (pair[0] as char)
                    .to_digit(16)
                    .ok_or(AuthError::BadRequest)?;
                let lo = (pair[1] as char)
                    .to_digit(16)
                    .ok_or(AuthError::BadRequest)?;
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Canonical path (§4.2): starts with `/`; no empty, `.` or `..` segments (also when
/// percent-encoded); each segment percent-decoded (`+` literal) and re-encoded.
pub fn canonical_path(raw: &str) -> Result<String, AuthError> {
    let rest = raw.strip_prefix('/').ok_or(AuthError::BadRequest)?;
    if rest.is_empty() {
        return Ok("/".into());
    }
    let mut out = String::with_capacity(raw.len() + 8);
    for seg in rest.split('/') {
        if seg.is_empty() {
            return Err(AuthError::BadRequest);
        }
        let dec = pct_decode(seg, false)?;
        if dec == b"." || dec == b".." {
            return Err(AuthError::BadRequest);
        }
        out.push('/');
        out.push_str(&encode_component(&dec));
    }
    Ok(out)
}

/// Canonical query (§4.2): pieces split on `&` (empty ones dropped), name and value split at the
/// first `=`, decoded with `+` as space, re-encoded, sorted bytewise by name then value.
pub fn canonical_query(raw: &str) -> Result<String, AuthError> {
    let mut pairs = Vec::new();
    for piece in raw.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = piece.split_once('=').unwrap_or((piece, ""));
        pairs.push((
            encode_component(&pct_decode(name, true)?),
            encode_component(&pct_decode(value, true)?),
        ));
    }
    pairs.sort();
    let mut out = String::with_capacity(raw.len());
    for (i, (n, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(n);
        out.push('=');
        out.push_str(v);
    }
    Ok(out)
}

/// The nine signed fields of a request.
#[derive(Debug, Clone, Copy)]
pub struct CanonicalRequest<'a> {
    /// Method as sent; must be one of [`METHODS`].
    pub method: &'a str,
    /// Path as sent, before any routing or cleaning.
    pub raw_path: &'a str,
    /// Raw query string after `?` (empty if none).
    pub raw_query: &'a str,
    /// Lowercase hex SHA-256 of the body.
    pub body_sha256: &'a str,
    /// `Dtt-Key-Id`.
    pub key_id: &'a str,
    /// `Dtt-Epoch`.
    pub epoch: &'a str,
    /// `Dtt-Timestamp` (camera Unix seconds).
    pub timestamp: i64,
    /// `Dtt-Nonce`.
    pub nonce: &'a str,
}

impl CanonicalRequest<'_> {
    /// The canonical string: nine lines joined by LF, no trailing LF.
    pub fn canonical_string(&self) -> Result<String, AuthError> {
        if !METHODS.contains(&self.method) {
            return Err(AuthError::BadRequest);
        }
        Ok([
            SCHEME,
            self.method,
            &canonical_path(self.raw_path)?,
            &canonical_query(self.raw_query)?,
            self.body_sha256,
            self.key_id,
            self.epoch,
            &self.timestamp.to_string(),
            self.nonce,
        ]
        .join("\n"))
    }

    /// `HMAC-SHA256(key, canonical_string)`.
    pub fn mac(&self, key: &[u8; 32]) -> Result<[u8; 32], AuthError> {
        Ok(hmac_sha256(key, self.canonical_string()?.as_bytes()))
    }

    /// The `Dtt-Signature` value: lowercase hex of [`Self::mac`].
    pub fn sign(&self, key: &[u8; 32]) -> Result<String, AuthError> {
        Ok(hex(&self.mac(key)?))
    }
}

/// HMAC-SHA256.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    m.update(msg);
    m.finalize().into_bytes().into()
}

/// The six request auth headers, syntax-checked (§4.2 table; all lowercase).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthHeaders {
    /// `Dtt-Key-Id`, 16 hex.
    pub key_id: String,
    /// `Dtt-Epoch`, 16 hex.
    pub epoch: String,
    /// `Dtt-Timestamp`.
    pub timestamp: i64,
    /// `Dtt-Nonce`, 32 hex.
    pub nonce: String,
    /// `Dtt-Content-SHA256`, 64 hex; required with a non-empty body.
    pub content_sha256: Option<String>,
    /// `Dtt-Signature`, 64 hex.
    pub signature: String,
}

impl AuthHeaders {
    /// Reads and checks the headers. `get` looks a header up by name; HTTP header names are
    /// case-insensitive, so it must ignore case. No `Dtt-Key-Id` and no `Dtt-Signature` means
    /// [`AuthError::AuthRequired`]; anything partial or malformed is [`AuthError::BadRequest`].
    pub fn parse<'h>(get: impl Fn(&str) -> Option<&'h str>) -> Result<Self, AuthError> {
        let (kid, sig) = (get(header::KEY_ID), get(header::SIGNATURE));
        if kid.is_none() && sig.is_none() {
            return Err(AuthError::AuthRequired);
        }
        let need = |v: Option<&str>, len: usize| match v {
            Some(s) if is_lower_hex(s, len) => Ok(s.to_owned()),
            _ => Err(AuthError::BadRequest),
        };
        let ts = get(header::TIMESTAMP).ok_or(AuthError::BadRequest)?;
        if !(1..=12).contains(&ts.len()) || !ts.bytes().all(|c| c.is_ascii_digit()) {
            return Err(AuthError::BadRequest);
        }
        Ok(Self {
            key_id: need(kid, 16)?,
            epoch: need(get(header::EPOCH), 16)?,
            timestamp: ts.parse().map_err(|_| AuthError::BadRequest)?,
            nonce: need(get(header::NONCE), 32)?,
            content_sha256: match get(header::CONTENT_SHA256) {
                None => None,
                v => Some(need(v, 64)?),
            },
            signature: need(sig, 64)?,
        })
    }

    /// Header name/value pairs to send.
    pub fn to_pairs(&self) -> Vec<(&'static str, String)> {
        let mut v = vec![
            (header::KEY_ID, self.key_id.clone()),
            (header::EPOCH, self.epoch.clone()),
            (header::TIMESTAMP, self.timestamp.to_string()),
            (header::NONCE, self.nonce.clone()),
        ];
        if let Some(c) = &self.content_sha256 {
            v.push((header::CONTENT_SHA256, c.clone()));
        }
        v.push((header::SIGNATURE, self.signature.clone()));
        v
    }
}

/// Looks up the API key of an active `kid` (the camera's client table). Revoked or unknown
/// keys return `None`.
pub trait KeyLookup {
    /// The 32-byte key of `key_id`, if active.
    fn api_key(&self, key_id: &str) -> Option<Zeroizing<[u8; 32]>>;
}

impl KeyLookup for HashMap<String, [u8; 32]> {
    fn api_key(&self, key_id: &str) -> Option<Zeroizing<[u8; 32]>> {
        self.get(key_id).map(|k| Zeroizing::new(*k))
    }
}

impl<F: Fn(&str) -> Option<[u8; 32]>> KeyLookup for F {
    fn api_key(&self, key_id: &str) -> Option<Zeroizing<[u8; 32]>> {
        self(key_id).map(Zeroizing::new)
    }
}

/// What the server knows about the body when it verifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyHash {
    /// The body was read in full (bodies up to 64 KiB); this is its SHA-256.
    Known([u8; 32]),
    /// A non-empty upload that will be streamed after verification. The MAC is checked against
    /// the claimed `Dtt-Content-SHA256` (then required), and the caller must call
    /// [`Verified::check_body`] with the real hash before committing the upload.
    Deferred,
}

/// The request line parts the server verifies.
#[derive(Debug, Clone, Copy)]
pub struct SignedRequest<'a> {
    /// Method as received.
    pub method: &'a str,
    /// Path as received (before routing or cleaning).
    pub raw_path: &'a str,
    /// Raw query string (empty if none).
    pub raw_query: &'a str,
    /// Body hash, or [`BodyHash::Deferred`] for streamed uploads.
    pub body: BodyHash,
}

/// A request that passed verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The authenticated key id.
    pub key_id: String,
    deferred_body: Option<[u8; 32]>,
}

impl Verified {
    /// For [`BodyHash::Deferred`]: compare the streamed body's real SHA-256 with the signed
    /// claim. A mismatch is 401 `bad_signature` (§4.2) and the upload must be discarded.
    /// Always `Ok` for bodies that were [`BodyHash::Known`].
    pub fn check_body(&self, actual_sha256: &[u8; 32]) -> Result<(), AuthError> {
        match &self.deferred_body {
            Some(claimed) if !bool::from(claimed.ct_eq(actual_sha256)) => {
                Err(AuthError::BadSignature)
            }
            _ => Ok(()),
        }
    }
}

/// Bounded `(kid, nonce)` replay cache with monotonic expiry. Entries expire in insertion order
/// because the TTL is constant, so a queue is enough.
#[derive(Debug)]
struct NonceCache {
    seen: HashSet<[u8; 24]>,
    order: VecDeque<(Instant, [u8; 24])>,
    ttl: Duration,
    capacity: usize,
}

impl NonceCache {
    fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            seen: HashSet::new(),
            order: VecDeque::new(),
            ttl,
            capacity,
        }
    }

    fn purge(&mut self, now: Instant) {
        while let Some(&(t, k)) = self.order.front() {
            if now.saturating_duration_since(t) < self.ttl {
                break;
            }
            self.order.pop_front();
            self.seen.remove(&k);
        }
    }

    fn clear(&mut self) {
        self.seen.clear();
        self.order.clear();
    }
}

/// Camera-side verifier: key table, current epoch, ±120 s window and the bounded nonce cache.
///
/// One instance per camweb process. It needs `&mut self` for the cache, so share it behind a
/// mutex. `verify` is cheap: one HMAC over the canonical string.
#[derive(Debug)]
pub struct Verifier<K> {
    keys: K,
    epoch: String,
    window_s: i64,
    nonces: NonceCache,
}

impl<K: KeyLookup> Verifier<K> {
    /// A verifier with the contract's limits. `epoch` is 16 lowercase hex characters
    /// ([`crate::encoding::random_id`] makes one).
    pub fn new(keys: K, epoch: String) -> Self {
        Self::with_limits(
            keys,
            epoch,
            SIGNATURE_WINDOW_S,
            NONCE_TTL,
            NONCE_CACHE_CAPACITY,
        )
    }

    /// A verifier with custom limits (tests).
    pub fn with_limits(
        keys: K,
        epoch: String,
        window_s: i64,
        nonce_ttl: Duration,
        nonce_capacity: usize,
    ) -> Self {
        Self {
            keys,
            epoch,
            window_s,
            nonces: NonceCache::new(nonce_ttl, nonce_capacity),
        }
    }

    /// The current epoch (send it as `Dtt-Epoch` on every response).
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// Switches to a new epoch (camweb start, wall-clock step, §4.3). Requests signed for the
    /// old epoch are refused from now on, so the nonce cache is cleared too.
    pub fn set_epoch(&mut self, epoch: String) {
        self.epoch = epoch;
        self.nonces.clear();
    }

    /// The key table.
    pub fn keys(&self) -> &K {
        &self.keys
    }

    /// The key table, for adding and revoking keys.
    pub fn keys_mut(&mut self) -> &mut K {
        &mut self.keys
    }

    /// Number of nonces held.
    pub fn nonce_count(&self) -> usize {
        self.nonces.seen.len()
    }

    /// Verifies a signed request in the order of §4.2. `headers` looks a request header up by
    /// name, ignoring case. `camera_now` is camera Unix seconds; `mono_now` is a monotonic
    /// instant for the nonce cache.
    pub fn verify<'h>(
        &mut self,
        req: &SignedRequest<'_>,
        headers: impl Fn(&str) -> Option<&'h str>,
        camera_now: i64,
        mono_now: Instant,
    ) -> Result<Verified, AuthError> {
        // 1. Malformed headers, method, path or query.
        let h = AuthHeaders::parse(headers)?;
        let empty: [u8; 32] = sha256(b"");
        let claimed = match &h.content_sha256 {
            Some(c) => Some(unhex_lower::<32>(c).ok_or(AuthError::BadRequest)?),
            None => None,
        };
        let (signed_body, deferred) = match req.body {
            BodyHash::Known(actual) => {
                if actual != empty && claimed.is_none() {
                    return Err(AuthError::BadRequest);
                }
                (actual, None)
            }
            BodyHash::Deferred => {
                let c = claimed.ok_or(AuthError::BadRequest)?;
                (c, Some(c))
            }
        };
        let body_hex = hex(&signed_body);
        let creq = CanonicalRequest {
            method: req.method,
            raw_path: req.raw_path,
            raw_query: req.raw_query,
            body_sha256: &body_hex,
            key_id: &h.key_id,
            epoch: &h.epoch,
            timestamp: h.timestamp,
            nonce: &h.nonce,
        };
        let canonical = creq.canonical_string()?;
        let signature = unhex_lower::<32>(&h.signature).ok_or(AuthError::BadRequest)?;
        // 2. Unknown or revoked key.
        let key = self.keys.api_key(&h.key_id).ok_or(AuthError::UnknownKey)?;
        // 3. Epoch.
        if h.epoch != self.epoch {
            return Err(AuthError::StaleEpoch);
        }
        // 4. Clock skew.
        if (h.timestamp - camera_now).abs() > self.window_s {
            return Err(AuthError::ClockSkew);
        }
        // 5. Constant-time MAC, and the body hash claim (a mismatch is also bad_signature).
        let mac = hmac_sha256(&*key, canonical.as_bytes());
        let mac_ok: bool = mac.ct_eq(&signature).into();
        let claim_ok = match (req.body, claimed) {
            (BodyHash::Known(actual), Some(c)) => bool::from(actual.ct_eq(&c)),
            _ => true,
        };
        if !(mac_ok & claim_ok) {
            return Err(AuthError::BadSignature);
        }
        // 6. Replay.
        let kid = unhex_lower::<8>(&h.key_id).ok_or(AuthError::BadRequest)?;
        let nonce = unhex_lower::<16>(&h.nonce).ok_or(AuthError::BadRequest)?;
        let mut entry = [0u8; 24];
        entry[..8].copy_from_slice(&kid);
        entry[8..].copy_from_slice(&nonce);
        self.nonces.purge(mono_now);
        if self.nonces.seen.contains(&entry) {
            return Err(AuthError::Replay);
        }
        // 7. Only now record the nonce.
        if self.nonces.seen.len() >= self.nonces.capacity {
            return Err(AuthError::Busy);
        }
        self.nonces.seen.insert(entry);
        self.nonces.order.push_back((mono_now, entry));
        Ok(Verified {
            key_id: h.key_id,
            deferred_body: deferred,
        })
    }
}

/// True when a response allows the one retry of §4.3: 401 with `stale_epoch` or `clock_skew`.
pub fn should_retry(status: u16, error_code: Option<&str>) -> bool {
    status == 401 && matches!(error_code, Some("stale_epoch" | "clock_skew"))
}

/// What the retry rule needs from a response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResponseMeta {
    /// HTTP status.
    pub status: u16,
    /// `error.code` of the body, when the status is ≥ 400 and the body is a §2.3 error.
    pub error_code: Option<String>,
    /// `Dtt-Time` header.
    pub dtt_time: Option<String>,
    /// `Dtt-Epoch` header.
    pub dtt_epoch: Option<String>,
}

/// Phone-side signer: holds the key, and tracks the camera's epoch and clock offset from the
/// `Dtt-Epoch`/`Dtt-Time` headers of every response (§4.3).
#[derive(Clone)]
pub struct ClientSigner {
    key_id: String,
    key: Zeroizing<[u8; 32]>,
    epoch: Option<String>,
    offset_s: i64,
}

impl fmt::Debug for ClientSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientSigner")
            .field("key_id", &self.key_id)
            .field("epoch", &self.epoch)
            .field("offset_s", &self.offset_s)
            .finish_non_exhaustive()
    }
}

impl ClientSigner {
    /// A signer for `key_id` (16 hex) and its 32-byte API key. No epoch is known yet: call
    /// [`Self::observe`] with a response (`GET /api/v1/hello` gives one) before signing.
    pub fn new(key_id: impl Into<String>, api_key: [u8; 32]) -> Self {
        Self {
            key_id: key_id.into(),
            key: Zeroizing::new(api_key),
            epoch: None,
            offset_s: 0,
        }
    }

    /// The key id.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The last epoch seen, if any.
    pub fn epoch(&self) -> Option<&str> {
        self.epoch.as_deref()
    }

    /// `camera time − phone time` from the latest response, in seconds.
    pub fn offset_s(&self) -> i64 {
        self.offset_s
    }

    /// Camera time now, from phone time and the tracked offset.
    pub fn camera_now(&self, phone_now: i64) -> i64 {
        phone_now + self.offset_s
    }

    /// Takes `Dtt-Time` and `Dtt-Epoch` from any API response, 401s included. Malformed values
    /// are ignored.
    pub fn observe(&mut self, dtt_time: Option<&str>, dtt_epoch: Option<&str>, phone_now: i64) {
        if let Some(t) = dtt_time.and_then(|t| t.trim().parse::<i64>().ok()) {
            self.offset_s = t - phone_now;
        }
        if let Some(e) = dtt_epoch.map(str::trim).filter(|e| is_lower_hex(e, 16)) {
            self.epoch = Some(e.to_owned());
        }
    }

    /// Signs a request with a fresh random nonce. `raw_path` and `raw_query` must be exactly
    /// what is sent. Fails with [`AuthError::StaleEpoch`] if no epoch is known yet, and with
    /// [`AuthError::BadRequest`] for a method, path or query the server would reject.
    pub fn sign(
        &self,
        method: &str,
        raw_path: &str,
        raw_query: &str,
        body: &[u8],
        phone_now: i64,
    ) -> Result<AuthHeaders, AuthError> {
        self.sign_with_nonce(method, raw_path, raw_query, body, phone_now, random_bytes())
    }

    /// [`Self::sign`] with a given nonce (tests and vectors).
    pub fn sign_with_nonce(
        &self,
        method: &str,
        raw_path: &str,
        raw_query: &str,
        body: &[u8],
        phone_now: i64,
        nonce: [u8; 16],
    ) -> Result<AuthHeaders, AuthError> {
        let epoch = self.epoch.as_deref().ok_or(AuthError::StaleEpoch)?;
        let body_sha = hex(&sha256(body));
        let nonce = hex(&nonce);
        let timestamp = self.camera_now(phone_now);
        let signature = CanonicalRequest {
            method,
            raw_path,
            raw_query,
            body_sha256: &body_sha,
            key_id: &self.key_id,
            epoch,
            timestamp,
            nonce: &nonce,
        }
        .sign(&self.key)?;
        Ok(AuthHeaders {
            key_id: self.key_id.clone(),
            epoch: epoch.to_owned(),
            timestamp,
            nonce,
            content_sha256: (!body.is_empty()).then_some(body_sha),
            signature,
        })
    }

    /// Runs one signed request with the retry-once rule of §4.3. `send` performs the request
    /// with the given headers and reports the response; every response updates the epoch and
    /// offset. On 401 `stale_epoch`/`clock_skew` the request is re-signed with a new nonce and
    /// sent once more; the second response is returned whatever it is.
    pub fn call_with_retry<T, E: From<AuthError>>(
        &mut self,
        method: &str,
        raw_path: &str,
        raw_query: &str,
        body: &[u8],
        phone_clock: impl Fn() -> i64,
        mut send: impl FnMut(&AuthHeaders) -> Result<(ResponseMeta, T), E>,
    ) -> Result<(ResponseMeta, T), E> {
        let mut retried = false;
        loop {
            let headers = self.sign(method, raw_path, raw_query, body, phone_clock())?;
            let (meta, value) = send(&headers)?;
            self.observe(
                meta.dtt_time.as_deref(),
                meta.dtt_epoch.as_deref(),
                phone_clock(),
            );
            if !retried && should_retry(meta.status, meta.error_code.as_deref()) {
                retried = true;
                continue;
            }
            return Ok((meta, value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_path_and_empty_query() {
        assert_eq!(canonical_path("/").unwrap(), "/");
        assert_eq!(canonical_query("").unwrap(), "");
        assert_eq!(canonical_query("&&").unwrap(), "");
    }

    #[test]
    fn auth_required_without_headers() {
        assert_eq!(AuthHeaders::parse(|_| None), Err(AuthError::AuthRequired));
    }
}
