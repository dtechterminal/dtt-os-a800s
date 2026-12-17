//! Pairing, API.md §3: SPAKE2 (`spake2` 0.4, `Ed25519Group`; camera = side A, client = side B),
//! the HKDF-SHA256 key schedule, key confirmation, the ChaCha20-Poly1305 sealed bundle, key ids,
//! and the camera's pairing-window rules as a state machine with no networking.
//!
//! Client flow ([`PairingClient`]): `start` → send `msg_b` → `finish(sid, msg_a)` → send the
//! confirmation tag → [`ConfirmedSession::open`] the sealed bundle → check the BSSID → send the
//! signed `pair/confirm`.
//!
//! Camera flow ([`PairingServer`]): `open_window` → `start` → `finish` → the camweb verifier
//! accepts `pair/confirm` with [`PairingServer::pending_key`] → [`PairingServer::confirm`].

use std::fmt;
use std::time::{Duration, Instant};

use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use crate::auth::hmac_sha256;
use crate::encoding::{hex, is_lower_hex, lv_cat, random_bytes, random_id, sha256, unb64u};

/// HKDF info label of the confirmation key.
pub const LABEL_CONFIRM: &[u8] = b"dtt-pair-v1 confirm";
/// HKDF info label of the bundle sealing key.
pub const LABEL_SEAL: &[u8] = b"dtt-pair-v1 seal";
/// HKDF info label of the API key.
pub const LABEL_API_KEY: &[u8] = b"dtt-pair-v1 api-key";
/// SPAKE2 identity of the client (side B).
pub const IDENTITY_B: &str = "dtt-a800s client";
/// Lifetime of a pairing code.
pub const CODE_LIFETIME: Duration = Duration::from_secs(120);
/// Lifetime of a session after `pair/start`.
pub const SESSION_LIFETIME: Duration = Duration::from_secs(30);
/// Failed attempts that close a window.
pub const MAX_FAILURES: u8 = 5;
/// Minimum spacing of `pair/start` calls.
pub const START_INTERVAL: Duration = Duration::from_secs(1);
/// Delay between answering `pair/confirm` and closing the window.
pub const CLOSE_DELAY: Duration = Duration::from_secs(3);
/// Most phone keys per camera.
pub const MAX_PHONE_KEYS: usize = 8;
/// Longest `client_name`, in UTF-8 bytes.
pub const MAX_CLIENT_NAME: usize = 64;

/// SPAKE2 identity of the camera (side A): `"dtt-a800s camera " + camera_id`.
pub fn identity_a(camera_id: &str) -> String {
    format!("dtt-a800s camera {camera_id}")
}

/// Pairing failures. [`PairingError::code`] and [`PairingError::http_status`] give the API.md
/// §2.3 code and status of the camera-side errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingError {
    /// 400 `bad_request` (bad code format, client name, SPAKE2 message or session id).
    BadRequest(&'static str),
    /// 409 `pairing_closed`: no window open.
    PairingClosed,
    /// 409 `session_replaced`: a newer `start` replaced this session.
    SessionReplaced,
    /// 401 `session_expired`: unknown or expired session.
    SessionExpired,
    /// 409 `busy`: 8 phone keys already.
    Busy,
    /// 429 `rate_limited`: more than one `start` per second.
    RateLimited,
    /// 401 `bad_signature`: wrong confirmation tag; a new code is shown.
    BadConfirm,
    /// 429 `too_many_attempts`: the 5th failure closed the window.
    TooManyAttempts,
    /// Client side: the sealed bundle did not open (wrong code, or tampering).
    BundleOpen,
    /// Client side: the bundle opened but is inconsistent (kid or device key id).
    BundleInvalid(&'static str),
}

impl PairingError {
    /// Stable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => "bad_request",
            Self::PairingClosed => "pairing_closed",
            Self::SessionReplaced => "session_replaced",
            Self::SessionExpired => "session_expired",
            Self::Busy => "busy",
            Self::RateLimited => "rate_limited",
            Self::BadConfirm => "bad_signature",
            Self::TooManyAttempts => "too_many_attempts",
            Self::BundleOpen => "bundle_open_failed",
            Self::BundleInvalid(_) => "bundle_invalid",
        }
    }

    /// HTTP status for camera-side errors (client-side ones map to 400).
    pub fn http_status(&self) -> u16 {
        match self {
            Self::BadRequest(_) | Self::BundleOpen | Self::BundleInvalid(_) => 400,
            Self::PairingClosed | Self::SessionReplaced | Self::Busy => 409,
            Self::SessionExpired | Self::BadConfirm => 401,
            Self::RateLimited | Self::TooManyAttempts => 429,
        }
    }
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(why) | Self::BundleInvalid(why) => write!(f, "{}: {why}", self.code()),
            _ => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for PairingError {}

/// Keys derived from the SPAKE2 output `K` with salt = session id (§3.3).
pub struct KeySchedule {
    /// `HKDF-Extract(salt = sid, IKM = K)`.
    pub prk: Zeroizing<[u8; 32]>,
    /// Confirmation key.
    pub k_confirm: Zeroizing<[u8; 32]>,
    /// Bundle sealing key.
    pub k_seal: Zeroizing<[u8; 32]>,
    /// The per-phone API key.
    pub api_key: Zeroizing<[u8; 32]>,
}

impl KeySchedule {
    /// Derives the keys from the session id and the 32-byte SPAKE2 key.
    pub fn derive(sid: &[u8], k: &[u8]) -> Self {
        let (prk, hk) = Hkdf::<Sha256>::extract(Some(sid), k);
        let expand = |info: &[u8]| {
            let mut out = Zeroizing::new([0u8; 32]);
            hk.expand(info, &mut *out)
                .expect("32 bytes is a valid HKDF length");
            out
        };
        let mut p = Zeroizing::new([0u8; 32]);
        p.copy_from_slice(&prk);
        Self {
            prk: p,
            k_confirm: expand(LABEL_CONFIRM),
            k_seal: expand(LABEL_SEAL),
            api_key: expand(LABEL_API_KEY),
        }
    }
}

/// `lv_cat("client", sid, msg_a, msg_b, client_name_utf8)`, the confirmation transcript.
pub fn confirm_input(sid: &[u8], msg_a: &[u8], msg_b: &[u8], client_name: &str) -> Vec<u8> {
    lv_cat(&[b"client", sid, msg_a, msg_b, client_name.as_bytes()])
}

/// `HMAC-SHA256(K_confirm, confirm_input(..))`.
pub fn client_confirm(
    k_confirm: &[u8; 32],
    sid: &[u8],
    msg_a: &[u8],
    msg_b: &[u8],
    client_name: &str,
) -> [u8; 32] {
    hmac_sha256(k_confirm, &confirm_input(sid, msg_a, msg_b, client_name))
}

/// Bundle AAD: `lv_cat("bundle", sid, kid_ascii)`.
pub fn bundle_aad(sid: &[u8], kid: &str) -> Vec<u8> {
    lv_cat(&[b"bundle", sid, kid.as_bytes()])
}

/// Seals the bundle JSON with ChaCha20-Poly1305, a zero nonce (each `K_seal` seals one
/// message) and the bundle AAD.
pub fn seal_bundle(k_seal: &[u8; 32], sid: &[u8], kid: &str, bundle_json: &[u8]) -> Vec<u8> {
    ChaCha20Poly1305::new(k_seal.into())
        .encrypt(
            &[0u8; 12].into(),
            Payload {
                msg: bundle_json,
                aad: &bundle_aad(sid, kid),
            },
        )
        .expect("ChaCha20-Poly1305 seals any message under 256 GiB")
}

/// Opens a sealed bundle. Failure means a wrong code or tampering: discard the session.
pub fn open_bundle(
    k_seal: &[u8; 32],
    sid: &[u8],
    kid: &str,
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, PairingError> {
    ChaCha20Poly1305::new(k_seal.into())
        .decrypt(
            &[0u8; 12].into(),
            Payload {
                msg: sealed,
                aad: &bundle_aad(sid, kid),
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| PairingError::BundleOpen)
}

/// Key id of a device or release public key: first 8 bytes of SHA-256(public key), as hex.
pub fn public_key_id(public_key: &[u8; 32]) -> String {
    hex(&sha256(public_key)[..8])
}

/// A new client key id: 64 random bits as 16 lowercase hex characters.
pub fn new_kid() -> String {
    random_id()
}

/// The pairing bundle (plaintext of `sealed`). Unknown fields are ignored on input.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Bundle {
    /// Bundle version, 1.
    pub v: u32,
    /// Key id assigned by the camera.
    pub kid: String,
    /// `camera_id`.
    pub camera_id: String,
    /// Display name.
    pub camera_name: String,
    /// Hotspot SSID.
    pub ssid: String,
    /// Hotspot passphrase (secret).
    pub passphrase: String,
    /// `wpa2-psk` or `wpa3-sae-transition`.
    pub security: String,
    /// Hotspot BSSID, lowercase `xx:xx:xx:xx:xx:xx`.
    pub bssid: String,
    /// Camera address on the hotspot.
    pub address: String,
    /// API port.
    pub port: u16,
    /// Device Ed25519 public key, base64url.
    pub device_key: String,
    /// Key id of the device key.
    pub device_key_id: String,
}

impl fmt::Debug for Bundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bundle")
            .field("kid", &self.kid)
            .field("camera_id", &self.camera_id)
            .field("ssid", &self.ssid)
            .field("bssid", &self.bssid)
            .field("passphrase", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl Bundle {
    /// True when `bssid` (any case, `:` or `-` separators) is the bundle's BSSID. The app
    /// compares it with the Companion Device Manager association's MAC (§3.2 step 6).
    pub fn bssid_matches(&self, bssid: &str) -> bool {
        let norm = |s: &str| s.to_ascii_lowercase().replace('-', ":");
        norm(&self.bssid) == norm(bssid)
    }

    /// The device public key, decoded.
    pub fn device_public_key(&self) -> Option<[u8; 32]> {
        unb64u(&self.device_key)?.try_into().ok()
    }
}

/// `rand_core` 0.6 adapter over `getrandom` 0.4 for the `spake2` crate, which still uses the
/// previous `rand_core` (see core/README.md, Q4).
struct OsRng06;

impl rand_core_06::RngCore for OsRng06 {
    fn next_u32(&mut self) -> u32 {
        u32::from_le_bytes(random_bytes())
    }
    fn next_u64(&mut self) -> u64 {
        u64::from_le_bytes(random_bytes())
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        getrandom::fill(dest).expect("OS random number generator unavailable");
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core_06::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl rand_core_06::CryptoRng for OsRng06 {}

fn check_code(code: &str) -> Result<(), PairingError> {
    if code.len() == 6 && code.bytes().all(|c| c.is_ascii_digit()) {
        Ok(())
    } else {
        Err(PairingError::BadRequest("code must be 6 digits"))
    }
}

fn check_client_name(name: &str) -> Result<(), PairingError> {
    if (1..=MAX_CLIENT_NAME).contains(&name.len()) {
        Ok(())
    } else {
        Err(PairingError::BadRequest("client_name must be 1-64 bytes"))
    }
}

fn check_camera_id(id: &str) -> Result<(), PairingError> {
    if is_lower_hex(id, 16) {
        Ok(())
    } else {
        Err(PairingError::BadRequest("camera_id must be 16 hex"))
    }
}

/// Client side B, before the camera's answer.
pub struct PairingClient {
    spake: Spake2<Ed25519Group>,
    msg_b: Vec<u8>,
    client_name: String,
}

impl PairingClient {
    /// Starts side B with the 6-digit code shown on the camera, the `camera_id` from `hello`,
    /// and the name shown in the client list (1–64 bytes).
    pub fn start(code: &str, camera_id: &str, client_name: &str) -> Result<Self, PairingError> {
        check_code(code)?;
        check_camera_id(camera_id)?;
        check_client_name(client_name)?;
        let (spake, msg_b) = Spake2::<Ed25519Group>::start_b_with_rng(
            &Password::new(code.as_bytes()),
            &Identity::new(identity_a(camera_id).as_bytes()),
            &Identity::new(IDENTITY_B.as_bytes()),
            OsRng06,
        );
        Ok(Self {
            spake,
            msg_b,
            client_name: client_name.to_owned(),
        })
    }

    /// `msg_b` for `pair/start` (33 bytes).
    pub fn msg_b(&self) -> &[u8] {
        &self.msg_b
    }

    /// Finishes SPAKE2 with the camera's session id and `msg_a`, derives the keys and
    /// computes the confirmation tag for `pair/finish`.
    pub fn finish(self, sid: &[u8], msg_a: &[u8]) -> Result<ConfirmedSession, PairingError> {
        if sid.len() != 16 {
            return Err(PairingError::BadRequest("session id must be 16 bytes"));
        }
        let k = Zeroizing::new(
            self.spake
                .finish(msg_a)
                .map_err(|_| PairingError::BadRequest("invalid msg_a"))?,
        );
        let keys = KeySchedule::derive(sid, &k);
        let confirm = client_confirm(&keys.k_confirm, sid, msg_a, &self.msg_b, &self.client_name);
        Ok(ConfirmedSession {
            sid: sid.to_vec(),
            keys,
            confirm,
        })
    }
}

/// Client side B after SPAKE2: holds the derived keys until the bundle arrives.
pub struct ConfirmedSession {
    sid: Vec<u8>,
    keys: KeySchedule,
    confirm: [u8; 32],
}

impl ConfirmedSession {
    /// The confirmation tag for `pair/finish`.
    pub fn confirm(&self) -> [u8; 32] {
        self.confirm
    }

    /// Opens and checks the sealed bundle from `pair/finish`: AEAD, `bundle.kid == kid`, a
    /// 32-byte device key whose key id matches `device_key_id`. The caller still checks the
    /// BSSID against the CDM association before sending `pair/confirm`.
    pub fn open(self, kid: &str, sealed: &[u8]) -> Result<PairingResult, PairingError> {
        if !is_lower_hex(kid, 16) {
            return Err(PairingError::BundleInvalid("kid must be 16 hex"));
        }
        let plain = open_bundle(&self.keys.k_seal, &self.sid, kid, sealed)?;
        let bundle: Bundle = serde_json::from_slice(&plain)
            .map_err(|_| PairingError::BundleInvalid("bundle is not valid JSON"))?;
        if bundle.kid != kid {
            return Err(PairingError::BundleInvalid("bundle kid differs"));
        }
        let device_key = bundle
            .device_public_key()
            .ok_or(PairingError::BundleInvalid("device_key is not 32 bytes"))?;
        if public_key_id(&device_key) != bundle.device_key_id {
            return Err(PairingError::BundleInvalid("device_key_id does not match"));
        }
        Ok(PairingResult {
            kid: kid.to_owned(),
            api_key: Zeroizing::new(*self.keys.api_key),
            bundle,
            device_key,
        })
    }
}

/// What the phone keeps after pairing.
pub struct PairingResult {
    /// Key id.
    pub kid: String,
    /// The API key (store it Keystore-wrapped).
    pub api_key: Zeroizing<[u8; 32]>,
    /// The bundle.
    pub bundle: Bundle,
    /// The camera's device public key (also in the bundle).
    pub device_key: [u8; 32],
}

impl fmt::Debug for PairingResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingResult")
            .field("kid", &self.kid)
            .field("bundle", &self.bundle)
            .finish_non_exhaustive()
    }
}

/// A key issued by `finish`, active only after `pair/confirm`.
pub struct IssuedKey {
    /// Key id.
    pub kid: String,
    /// API key.
    pub api_key: Zeroizing<[u8; 32]>,
    /// `client_name` from `pair/start`.
    pub client_name: String,
    /// `client_kind` from `pair/start`.
    pub client_kind: String,
}

impl fmt::Debug for IssuedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedKey")
            .field("kid", &self.kid)
            .field("client_name", &self.client_name)
            .field("client_kind", &self.client_kind)
            .finish_non_exhaustive()
    }
}

/// `pair/start` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartReply {
    /// Session id (`session` in JSON, base64url).
    pub session: [u8; 16],
    /// SPAKE2 message of side A.
    pub msg_a: Vec<u8>,
    /// Seconds until the session expires.
    pub expires_in_s: u64,
}

/// `pair/finish` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishReply {
    /// The new key id.
    pub kid: String,
    /// The sealed bundle.
    pub sealed: Vec<u8>,
}

/// Pairing window as `hello.pairing` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowState {
    /// No window.
    Closed,
    /// Window open; `code` is shown on the camera display.
    Open {
        /// The current code.
        code: String,
        /// Seconds the code stays valid.
        code_expires_in_s: u64,
        /// Failures left before the window closes.
        attempts_left: u8,
    },
    /// A key was confirmed; the window closes shortly (hotspot back to WPA2).
    Closing {
        /// Seconds until it closes.
        in_s: u64,
    },
}

struct CameraSession {
    sid: [u8; 16],
    expires: Instant,
    keys: KeySchedule,
    msg_a: Vec<u8>,
    msg_b: Vec<u8>,
    client_name: String,
    client_kind: String,
}

struct Window {
    code: Zeroizing<String>,
    code_expires: Instant,
    failures: u8,
    session: Option<CameraSession>,
    replaced: Option<[u8; 16]>,
    last_start: Option<Instant>,
    issued: Option<IssuedKey>,
    closes_at: Option<Instant>,
}

/// A uniformly random 6-digit code, as shown on the camera display. Used for the pairing code
/// and, by camweb, for the browser sign-in code (API.md §4.6, CONTRACTS "Browser sign-in code").
pub fn new_code() -> Zeroizing<String> {
    // Rejection sampling over 20 random bits for a uniform 6-digit code.
    loop {
        let n = u32::from_le_bytes(random_bytes()) & 0x000f_ffff;
        if n < 1_000_000 {
            return Zeroizing::new(format!("{n:06}"));
        }
    }
}

fn secs_until(t: Instant, now: Instant) -> u64 {
    t.saturating_duration_since(now).as_secs()
}

/// Camera side A: the pairing window, its code, the one live session and the attempt limits
/// of §3.4, as a state machine driven by the caller's clock. No networking; camweb maps the
/// endpoints onto these calls and [`PairingError`]s onto responses.
pub struct PairingServer {
    camera_id: String,
    window: Option<Window>,
}

impl PairingServer {
    /// A pairing state machine for this camera.
    pub fn new(camera_id: impl Into<String>) -> Self {
        Self {
            camera_id: camera_id.into(),
            window: None,
        }
    }

    /// Opens (or restarts) the window with a new code, returned for the display.
    pub fn open_window(&mut self, now: Instant) -> String {
        let code = new_code();
        let shown = code.to_string();
        self.window = Some(Window {
            code,
            code_expires: now + CODE_LIFETIME,
            failures: 0,
            session: None,
            replaced: None,
            last_start: None,
            issued: None,
            closes_at: None,
        });
        shown
    }

    /// Closes the window now (user cancel), discarding any unconfirmed key.
    pub fn close_window(&mut self) {
        self.window = None;
    }

    /// Applies expiry: the window ends when its code expires (unless a key was confirmed and it
    /// is closing), or when the post-confirm delay ends; a session ends after 30 s.
    fn refresh(&mut self, now: Instant) {
        let Some(w) = &mut self.window else { return };
        let ended = match w.closes_at {
            Some(t) => now >= t,
            None => now >= w.code_expires,
        };
        if ended {
            self.window = None;
            return;
        }
        if w.session.as_ref().is_some_and(|s| now >= s.expires) {
            w.session = None;
        }
    }

    /// Window state for `hello` and the display.
    pub fn state(&mut self, now: Instant) -> WindowState {
        self.refresh(now);
        match &self.window {
            None => WindowState::Closed,
            Some(w) => match w.closes_at {
                Some(t) => WindowState::Closing {
                    in_s: secs_until(t, now),
                },
                None => WindowState::Open {
                    code: w.code.to_string(),
                    code_expires_in_s: secs_until(w.code_expires, now),
                    attempts_left: MAX_FAILURES - w.failures,
                },
            },
        }
    }

    /// True while every endpoint except `hello` and `pair/*` must answer 503 `pairing_mode`.
    pub fn is_open(&mut self, now: Instant) -> bool {
        self.refresh(now);
        self.window.is_some()
    }

    fn open_window_mut(&mut self, now: Instant) -> Result<&mut Window, PairingError> {
        self.refresh(now);
        match &mut self.window {
            Some(w) if w.closes_at.is_none() => Ok(w),
            _ => Err(PairingError::PairingClosed),
        }
    }

    /// `pair/start`. `phone_keys_in_use` is the number of active phone keys (9th → `busy`).
    /// Replaces an unfinished session. The camera computes `K` right away.
    pub fn start(
        &mut self,
        now: Instant,
        client_name: &str,
        client_kind: &str,
        msg_b: &[u8],
        phone_keys_in_use: usize,
    ) -> Result<StartReply, PairingError> {
        let identity = identity_a(&self.camera_id);
        let w = self.open_window_mut(now)?;
        if w.last_start
            .is_some_and(|t| now.saturating_duration_since(t) < START_INTERVAL)
        {
            return Err(PairingError::RateLimited);
        }
        w.last_start = Some(now);
        if phone_keys_in_use >= MAX_PHONE_KEYS {
            return Err(PairingError::Busy);
        }
        check_client_name(client_name)?;
        let (spake, msg_a) = Spake2::<Ed25519Group>::start_a_with_rng(
            &Password::new(w.code.as_bytes()),
            &Identity::new(identity.as_bytes()),
            &Identity::new(IDENTITY_B.as_bytes()),
            OsRng06,
        );
        let k = Zeroizing::new(
            spake
                .finish(msg_b)
                .map_err(|_| PairingError::BadRequest("invalid msg_b"))?,
        );
        let sid: [u8; 16] = random_bytes();
        let expires = (now + SESSION_LIFETIME).min(w.code_expires);
        if let Some(old) = w.session.take() {
            w.replaced = Some(old.sid);
        }
        w.session = Some(CameraSession {
            sid,
            expires,
            keys: KeySchedule::derive(&sid, &k),
            msg_a: msg_a.clone(),
            msg_b: msg_b.to_vec(),
            client_name: client_name.to_owned(),
            client_kind: client_kind.to_owned(),
        });
        Ok(StartReply {
            session: sid,
            msg_a,
            expires_in_s: secs_until(expires, now),
        })
    }

    /// `pair/finish`. On a correct tag, issues a key id (avoiding ids for which `kid_taken`
    /// is true), seals `bundle` (its `v` and `kid` are filled in here) and keeps the key
    /// pending until [`Self::confirm`]. A wrong tag discards the session, counts a failure and
    /// shows a new code ([`PairingError::BadConfirm`]); the 5th closes the window
    /// ([`PairingError::TooManyAttempts`]).
    pub fn finish(
        &mut self,
        now: Instant,
        session: &[u8],
        confirm: &[u8],
        mut bundle: Bundle,
        kid_taken: impl Fn(&str) -> bool,
    ) -> Result<FinishReply, PairingError> {
        let w = self.open_window_mut(now)?;
        let sid: [u8; 16] = session
            .try_into()
            .map_err(|_| PairingError::BadRequest("session id must be 16 bytes"))?;
        let Some(s) = w.session.as_ref().filter(|s| s.sid == sid) else {
            return Err(if w.replaced == Some(sid) {
                PairingError::SessionReplaced
            } else {
                PairingError::SessionExpired
            });
        };
        let expected = client_confirm(
            &s.keys.k_confirm,
            &s.sid,
            &s.msg_a,
            &s.msg_b,
            &s.client_name,
        );
        let ok = confirm.len() == 32 && bool::from(expected.ct_eq(confirm));
        let s = w.session.take().expect("checked above");
        if !ok {
            w.failures += 1;
            if w.failures >= MAX_FAILURES {
                self.window = None;
                return Err(PairingError::TooManyAttempts);
            }
            w.code = new_code();
            w.code_expires = now + CODE_LIFETIME;
            return Err(PairingError::BadConfirm);
        }
        let kid = loop {
            let k = new_kid();
            if !kid_taken(&k) {
                break k;
            }
        };
        bundle.v = 1;
        bundle.kid = kid.clone();
        let json = Zeroizing::new(serde_json::to_vec(&bundle).expect("bundle serialises"));
        let sealed = seal_bundle(&s.keys.k_seal, &s.sid, &kid, &json);
        w.issued = Some(IssuedKey {
            kid: kid.clone(),
            api_key: Zeroizing::new(*s.keys.api_key),
            client_name: s.client_name,
            client_kind: s.client_kind,
        });
        Ok(FinishReply { kid, sealed })
    }

    /// The API key of the issued, not yet confirmed `kid`, so the verifier can check the
    /// signed `pair/confirm`. `None` once the window has closed.
    pub fn pending_key(&mut self, now: Instant, kid: &str) -> Option<Zeroizing<[u8; 32]>> {
        let w = self.open_window_mut(now).ok()?;
        w.issued
            .as_ref()
            .filter(|k| k.kid == kid)
            .map(|k| Zeroizing::new(*k.api_key))
    }

    /// `pair/confirm`, after its signature verified with [`Self::pending_key`]: activates the
    /// key (the caller stores it) and schedules the window to close 3 s later.
    pub fn confirm(&mut self, now: Instant, kid: &str) -> Result<IssuedKey, PairingError> {
        let w = self.open_window_mut(now)?;
        if !w.issued.as_ref().is_some_and(|k| k.kid == kid) {
            return Err(PairingError::SessionExpired);
        }
        w.closes_at = Some(now + CLOSE_DELAY);
        Ok(w.issued.take().expect("checked above"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..50 {
            let c = new_code();
            assert_eq!(c.len(), 6);
            assert!(c.bytes().all(|b| b.is_ascii_digit()));
        }
    }
}
