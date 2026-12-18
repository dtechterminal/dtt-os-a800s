//! Pairing, API.md §3: SPAKE2 (`spake2` 0.4, `Ed25519Group`; camera = side A, client = side B),
//! the HKDF-SHA256 key schedule, key confirmation, the check code, the ChaCha20-Poly1305 sealed
//! bundle, key ids, and the camera's pairing-window rules as a state machine with no networking.
//!
//! The SPAKE2 password is either the 128-bit pairing secret from the QR code (UI-12, method
//! `qr`, see [`crate::pairing_qr`]) or the 6-digit fallback code (method `code`).
//!
//! Client flow ([`PairingClient`]): `start` → send `msg_b` → `finish(sid, msg_a)` → send the
//! confirmation tag → [`ConfirmedSession::open`] the sealed bundle → check the BSSID → show the
//! check code → send the signed `pair/confirm` until the camera's button approved it.
//!
//! Camera flow ([`PairingServer`]): `open_window` → `start` → `finish` (the approval starts:
//! the display shows the client name and the check code) → [`PairingServer::approve`] or
//! [`PairingServer::deny`] on a button press → the camweb verifier accepts `pair/confirm` with
//! [`PairingServer::pending_key`] → [`PairingServer::confirm`] activates the key once approved.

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
/// HKDF info label of the check code both screens show while the camera asks for approval.
pub const LABEL_CHECK: &[u8] = b"dtt-pair-v1 check";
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
/// How long the camera waits for its button after `pair/finish`.
pub const APPROVAL_LIFETIME: Duration = Duration::from_secs(60);
/// How long the phone has to send `pair/confirm` once the button approved it.
pub const APPROVED_CONFIRM_TIME: Duration = Duration::from_secs(30);
/// How long a denial or timeout stays readable (display, `pair/confirm`) before the window
/// closes.
pub const RESULT_LINGER: Duration = Duration::from_secs(5);
/// Digits of the check code.
pub const CHECK_CODE_DIGITS: usize = 4;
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
    /// 409 `approval_pending`: the camera is asking its user to approve another phone.
    ApprovalPending,
    /// 403 `pairing_denied`: the camera's user denied this phone.
    Denied,
    /// 409 `approval_timeout`: nobody pressed the camera's button in time.
    ApprovalTimeout,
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
            Self::ApprovalPending => "approval_pending",
            Self::Denied => "pairing_denied",
            Self::ApprovalTimeout => "approval_timeout",
            Self::BundleOpen => "bundle_open_failed",
            Self::BundleInvalid(_) => "bundle_invalid",
        }
    }

    /// HTTP status for camera-side errors (client-side ones map to 400).
    pub fn http_status(&self) -> u16 {
        match self {
            Self::BadRequest(_) | Self::BundleOpen | Self::BundleInvalid(_) => 400,
            Self::PairingClosed
            | Self::SessionReplaced
            | Self::Busy
            | Self::ApprovalPending
            | Self::ApprovalTimeout => 409,
            Self::Denied => 403,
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

    /// The 4 bytes behind the check code: `HKDF-Expand(PRK, "dtt-pair-v1 check", 4)`.
    pub fn check_bytes(&self) -> [u8; 4] {
        let hk = Hkdf::<Sha256>::from_prk(&*self.prk).expect("32-byte PRK");
        let mut out = [0u8; 4];
        hk.expand(LABEL_CHECK, &mut out)
            .expect("4 bytes is a valid HKDF length");
        out
    }

    /// The check code: the 4 bytes as a big-endian number modulo 10 000, as 4 digits. Both
    /// sides derive it from the SPAKE2 transcript; the camera shows it next to the phone's name
    /// and the phone shows it while it waits for the button.
    pub fn check_code(&self) -> String {
        check_code_of(self.check_bytes())
    }
}

/// Formats check-code bytes (see [`KeySchedule::check_code`]).
pub fn check_code_of(bytes: [u8; 4]) -> String {
    format!("{:04}", u32::from_be_bytes(bytes) % 10_000)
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

/// Which credential is the SPAKE2 password (`method` of `pair/start`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingMethod {
    /// The 128-bit secret from the QR code (UI-12).
    Qr,
    /// The 6-digit code shown as the fallback.
    Code,
}

impl PairingMethod {
    /// Wire name: `qr` or `code`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Qr => "qr",
            Self::Code => "code",
        }
    }

    /// Parses the wire name; an absent `method` means `code` (the v1.0 behaviour).
    pub fn parse(s: Option<&str>) -> Option<Self> {
        match s {
            None | Some("code") => Some(Self::Code),
            Some("qr") => Some(Self::Qr),
            Some(_) => None,
        }
    }
}

/// The SPAKE2 password: the QR code's secret (its 16 raw bytes) or the 6-digit code (its 6
/// ASCII digits, as in API v1.0).
pub enum PairingPassword {
    /// The QR code's pairing secret.
    Secret(Zeroizing<[u8; crate::pairing_qr::SECRET_LEN]>),
    /// The fallback code.
    Code(Zeroizing<String>),
}

impl PairingPassword {
    /// The 6-digit fallback code (checked).
    pub fn code(code: &str) -> Result<Self, PairingError> {
        check_code(code)?;
        Ok(Self::Code(Zeroizing::new(code.to_owned())))
    }

    /// Which method this password belongs to.
    pub fn method(&self) -> PairingMethod {
        match self {
            Self::Secret(_) => PairingMethod::Qr,
            Self::Code(_) => PairingMethod::Code,
        }
    }

    /// The bytes given to SPAKE2.
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Secret(s) => &s[..],
            Self::Code(c) => c.as_bytes(),
        }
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
        Self::start_with(&PairingPassword::code(code)?, camera_id, client_name)
    }

    /// Starts side B with either password (the QR code's secret or the fallback code).
    pub fn start_with(
        password: &PairingPassword,
        camera_id: &str,
        client_name: &str,
    ) -> Result<Self, PairingError> {
        check_camera_id(camera_id)?;
        check_client_name(client_name)?;
        let (spake, msg_b) = Spake2::<Ed25519Group>::start_b_with_rng(
            &Password::new(password.bytes()),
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

    /// The check code the camera shows next to this phone's name (4 digits).
    pub fn check_code(&self) -> String {
        self.keys.check_code()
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
            check_code: self.keys.check_code(),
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
    /// The check code to show while the camera asks for approval.
    pub check_code: String,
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
    /// Window open; the QR code and `code` are shown on the camera display.
    Open {
        /// The current fallback code.
        code: String,
        /// Seconds the code (and the QR code's secret) stay valid.
        code_expires_in_s: u64,
        /// Failures left before the window closes.
        attempts_left: u8,
    },
    /// A phone finished SPAKE2; the camera asks its user to approve it ([`Approval`]). For
    /// `hello` this is still `open`.
    Approval(Approval),
    /// The window closes shortly: 3 s after a confirm (hotspot settles), or 5 s after a denial
    /// or timeout ([`PairingServer::approval`] still describes it).
    Closing {
        /// Seconds until it closes.
        in_s: u64,
    },
}

/// The button question after `pair/finish`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalState {
    /// Waiting for the button.
    Pending,
    /// Approved; waiting for the phone's `pair/confirm`.
    Approved,
    /// Denied on the camera.
    Denied,
    /// Nobody answered in time (or the phone did not confirm after approval).
    Timeout,
}

impl ApprovalState {
    /// Wire name: `pending`, `approved`, `denied`, `timeout`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Timeout => "timeout",
        }
    }
}

/// What the camera display shows while it asks for approval (and briefly after).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// State of the question.
    pub state: ApprovalState,
    /// `client_name` from `pair/start`.
    pub client_name: String,
    /// The 4-digit check code (the phone shows the same).
    pub check_code: String,
    /// Seconds until the question (or the shown result) ends.
    pub expires_in_s: u64,
}

/// `pair/confirm` with a verified signature: what to answer.
#[derive(Debug)]
pub enum ConfirmOutcome {
    /// 202: the button has not been pressed yet; ask again in a second.
    Pending {
        /// Seconds the camera keeps waiting.
        expires_in_s: u64,
    },
    /// 200: approved; store and activate this key now.
    Activated(IssuedKey),
    /// 200: this key was already activated by an earlier `pair/confirm` (lost response).
    AlreadyActive,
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

enum Phase {
    /// Accepting `start` and `finish`.
    Open,
    /// Waiting for the button (or, once approved, for `pair/confirm`) until `deadline`.
    Approval {
        issued: IssuedKey,
        check_code: String,
        state: ApprovalState,
        deadline: Instant,
    },
    /// Closing at `at`. After a denial or timeout the key stays readable so the phone's next
    /// `pair/confirm` learns the outcome; after a confirm only its kid is kept.
    Closing {
        at: Instant,
        result: Option<Resolved>,
    },
}

struct Resolved {
    kid: String,
    /// Present for a denial or timeout (verifies the phone's last `pair/confirm`).
    api_key: Option<Zeroizing<[u8; 32]>>,
    client_name: String,
    check_code: String,
    state: ApprovalState,
}

struct Window {
    code: Zeroizing<String>,
    secret: Zeroizing<[u8; crate::pairing_qr::SECRET_LEN]>,
    code_expires: Instant,
    failures: u8,
    session: Option<CameraSession>,
    replaced: Option<[u8; 16]>,
    last_start: Option<Instant>,
    phase: Phase,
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

/// A new one-time pairing secret for the QR code.
pub fn new_secret() -> Zeroizing<[u8; crate::pairing_qr::SECRET_LEN]> {
    Zeroizing::new(random_bytes())
}

fn secs_until(t: Instant, now: Instant) -> u64 {
    t.saturating_duration_since(now).as_secs()
}

/// Camera side A: the pairing window, its QR secret and code, the one live session, the
/// button approval and the attempt limits of §3.4, as a state machine driven by the caller's
/// clock. No networking; camweb maps the endpoints onto these calls and [`PairingError`]s onto
/// responses.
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

    /// Opens (or restarts) the window with a new QR secret and a new code. Returns the code
    /// (the secret is read with [`Self::secret`]).
    pub fn open_window(&mut self, now: Instant) -> String {
        let code = new_code();
        let shown = code.to_string();
        self.window = Some(Window {
            code,
            secret: new_secret(),
            code_expires: now + CODE_LIFETIME,
            failures: 0,
            session: None,
            replaced: None,
            last_start: None,
            phase: Phase::Open,
        });
        shown
    }

    /// Closes the window now (user cancel), discarding any unconfirmed key.
    pub fn close_window(&mut self) {
        self.window = None;
    }

    /// Applies expiry: an open window ends when its code expires; an approval times out at its
    /// deadline (the result is then shown for 5 s); a closing window ends at its time; a session
    /// ends after 30 s.
    fn refresh(&mut self, now: Instant) {
        let Some(w) = &mut self.window else { return };
        let ended = match &w.phase {
            Phase::Open => now >= w.code_expires,
            Phase::Closing { at, .. } => now >= *at,
            Phase::Approval { .. } => false,
        };
        if ended {
            self.window = None;
            return;
        }
        if let Phase::Approval { deadline, .. } = &w.phase
            && now >= *deadline
        {
            let at = *deadline + RESULT_LINGER;
            if now >= at {
                self.window = None;
                return;
            }
            Self::resolve(w, ApprovalState::Timeout, at);
        }
        if w.session.as_ref().is_some_and(|s| now >= s.expires) {
            w.session = None;
        }
    }

    /// Ends the approval with a denial or timeout: the key stays readable until `at`.
    fn resolve(w: &mut Window, state: ApprovalState, at: Instant) {
        let phase = std::mem::replace(&mut w.phase, Phase::Open);
        let Phase::Approval {
            issued, check_code, ..
        } = phase
        else {
            w.phase = phase;
            return;
        };
        w.phase = Phase::Closing {
            at,
            result: Some(Resolved {
                kid: issued.kid,
                api_key: Some(issued.api_key),
                client_name: issued.client_name,
                check_code,
                state,
            }),
        };
    }

    /// Window state for `hello` and the display.
    pub fn state(&mut self, now: Instant) -> WindowState {
        self.refresh(now);
        let Some(w) = &self.window else {
            return WindowState::Closed;
        };
        match &w.phase {
            Phase::Open => WindowState::Open {
                code: w.code.to_string(),
                code_expires_in_s: secs_until(w.code_expires, now),
                attempts_left: MAX_FAILURES - w.failures,
            },
            Phase::Approval {
                issued,
                check_code,
                state,
                deadline,
            } => WindowState::Approval(Approval {
                state: *state,
                client_name: issued.client_name.clone(),
                check_code: check_code.clone(),
                expires_in_s: secs_until(*deadline, now),
            }),
            Phase::Closing { at, .. } => WindowState::Closing {
                in_s: secs_until(*at, now),
            },
        }
    }

    /// The approval question or its result (also while closing), for the display.
    pub fn approval(&mut self, now: Instant) -> Option<Approval> {
        match self.state(now) {
            WindowState::Approval(a) => Some(a),
            WindowState::Closing { in_s } => {
                let Some(Window {
                    phase:
                        Phase::Closing {
                            result: Some(r), ..
                        },
                    ..
                }) = &self.window
                else {
                    return None;
                };
                Some(Approval {
                    state: r.state,
                    client_name: r.client_name.clone(),
                    check_code: r.check_code.clone(),
                    expires_in_s: in_s,
                })
            }
            _ => None,
        }
    }

    /// The QR code's pairing secret while the window accepts new sessions.
    pub fn secret(
        &mut self,
        now: Instant,
    ) -> Option<Zeroizing<[u8; crate::pairing_qr::SECRET_LEN]>> {
        self.refresh(now);
        match &self.window {
            Some(w) if matches!(w.phase, Phase::Open) => Some(w.secret.clone()),
            _ => None,
        }
    }

    /// True while every endpoint except `hello` and `pair/*` must answer 503 `pairing_mode`.
    pub fn is_open(&mut self, now: Instant) -> bool {
        self.refresh(now);
        self.window.is_some()
    }

    fn open_window_mut(&mut self, now: Instant) -> Result<&mut Window, PairingError> {
        self.refresh(now);
        match self.window.as_ref().map(|w| &w.phase) {
            Some(Phase::Open) => Ok(self.window.as_mut().expect("checked")),
            Some(Phase::Approval { .. }) => Err(PairingError::ApprovalPending),
            _ => Err(PairingError::PairingClosed),
        }
    }

    /// `pair/start`. `phone_keys_in_use` is the number of active phone keys (9th → `busy`).
    /// Replaces an unfinished session. The camera computes `K` right away, with the QR secret
    /// or the code as the password, as `method` says.
    pub fn start(
        &mut self,
        now: Instant,
        method: PairingMethod,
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
        let password = match method {
            PairingMethod::Qr => Password::new(&w.secret[..]),
            PairingMethod::Code => Password::new(w.code.as_bytes()),
        };
        let (spake, msg_a) = Spake2::<Ed25519Group>::start_a_with_rng(
            &password,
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
    /// is true), seals `bundle` (its `v` and `kid` are filled in here) and starts the approval:
    /// the display asks its user to approve `client_name` showing the check code, and the key
    /// stays pending until [`Self::approve`] and [`Self::confirm`]. A wrong tag discards the
    /// session, counts a failure and shows a new QR code and code
    /// ([`PairingError::BadConfirm`]); the 5th closes the window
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
            w.secret = new_secret();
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
        w.phase = Phase::Approval {
            issued: IssuedKey {
                kid: kid.clone(),
                api_key: Zeroizing::new(*s.keys.api_key),
                client_name: s.client_name,
                client_kind: s.client_kind,
            },
            check_code: s.keys.check_code(),
            state: ApprovalState::Pending,
            deadline: now + APPROVAL_LIFETIME,
        };
        Ok(FinishReply { kid, sealed })
    }

    /// The camera's button: approve the phone that is asking. Returns false when nothing is
    /// waiting for approval.
    pub fn approve(&mut self, now: Instant) -> bool {
        self.refresh(now);
        match self.window.as_mut().map(|w| &mut w.phase) {
            Some(Phase::Approval {
                state, deadline, ..
            }) if *state == ApprovalState::Pending => {
                *state = ApprovalState::Approved;
                *deadline = now + APPROVED_CONFIRM_TIME;
                true
            }
            _ => false,
        }
    }

    /// The camera's button: deny the phone that is asking (also after approving, until the
    /// phone confirmed). The result is shown for 5 s, then the window closes. Returns false
    /// when nothing is waiting.
    pub fn deny(&mut self, now: Instant) -> bool {
        self.refresh(now);
        let Some(w) = self.window.as_mut() else {
            return false;
        };
        if !matches!(w.phase, Phase::Approval { .. }) {
            return false;
        }
        Self::resolve(w, ApprovalState::Denied, now + RESULT_LINGER);
        true
    }

    /// The API key of the issued, not yet active `kid`, so the verifier can check the signed
    /// `pair/confirm` (also after a denial or timeout, for 5 s, so the phone learns why).
    /// `None` once the window has closed or the key was activated.
    pub fn pending_key(&mut self, now: Instant, kid: &str) -> Option<Zeroizing<[u8; 32]>> {
        self.refresh(now);
        match &self.window.as_ref()?.phase {
            Phase::Approval { issued, .. } if issued.kid == kid => {
                Some(Zeroizing::new(*issued.api_key))
            }
            Phase::Closing {
                result: Some(r), ..
            } if r.kid == kid => r.api_key.clone(),
            _ => None,
        }
    }

    /// True for 3 s after `kid` was activated by `pair/confirm`, so a repeated confirm (lost
    /// response) is answered `ok` instead of `unknown_key`.
    pub fn recently_confirmed(&mut self, now: Instant, kid: &str) -> bool {
        self.refresh(now);
        matches!(
            self.window.as_ref().map(|w| &w.phase),
            Some(Phase::Closing { result: Some(r), .. })
                if r.kid == kid && r.state == ApprovalState::Approved
        )
    }

    /// `pair/confirm`, after its signature verified with [`Self::pending_key`]: answers
    /// pending while the button has not been pressed, and once approved activates the key (the
    /// caller stores it) and schedules the window to close 3 s later. A denial or timeout is
    /// [`PairingError::Denied`] or [`PairingError::ApprovalTimeout`].
    pub fn confirm(&mut self, now: Instant, kid: &str) -> Result<ConfirmOutcome, PairingError> {
        self.refresh(now);
        let Some(w) = self.window.as_mut() else {
            return Err(PairingError::PairingClosed);
        };
        match &w.phase {
            Phase::Open => Err(PairingError::SessionExpired),
            Phase::Approval { issued, .. } if issued.kid != kid => {
                Err(PairingError::SessionExpired)
            }
            Phase::Approval {
                state: ApprovalState::Pending,
                deadline,
                ..
            } => Ok(ConfirmOutcome::Pending {
                expires_in_s: secs_until(*deadline, now),
            }),
            Phase::Approval { .. } => {
                let Phase::Approval {
                    issued, check_code, ..
                } = std::mem::replace(&mut w.phase, Phase::Open)
                else {
                    unreachable!("matched above")
                };
                w.phase = Phase::Closing {
                    at: now + CLOSE_DELAY,
                    result: Some(Resolved {
                        kid: issued.kid.clone(),
                        api_key: None,
                        client_name: issued.client_name.clone(),
                        check_code,
                        state: ApprovalState::Approved,
                    }),
                };
                Ok(ConfirmOutcome::Activated(issued))
            }
            Phase::Closing {
                result: Some(r), ..
            } if r.kid == kid => match r.state {
                ApprovalState::Denied => Err(PairingError::Denied),
                ApprovalState::Approved => Ok(ConfirmOutcome::AlreadyActive),
                _ => Err(PairingError::ApprovalTimeout),
            },
            Phase::Closing { .. } => Err(PairingError::PairingClosed),
        }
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
