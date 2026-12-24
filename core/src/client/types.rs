//! JSON bodies and results of the client calls. Unknown fields are ignored (§1).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::events::Event;

/// `GET /api/v1/hello`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Hello {
    /// Major API version (1).
    pub api: u32,
    /// Additive revision, e.g. `1.0`.
    pub api_revision: String,
    /// `dtt-os-a800s`.
    pub product: String,
    /// `A800S`.
    pub model: String,
    /// 16 hex.
    pub camera_id: String,
    /// Hotspot SSID.
    #[serde(default)]
    pub ssid: Option<String>,
    /// Current epoch.
    pub epoch: String,
    /// Camera time.
    pub time: String,
    /// Camera clock set.
    pub time_valid: bool,
    /// At least one client paired.
    #[serde(default)]
    pub paired: Option<bool>,
    /// Pairing window.
    #[serde(default)]
    pub pairing: Option<PairingInfo>,
    /// Feature flags; hide what is absent.
    #[serde(default)]
    pub features: Vec<String>,
}

/// `hello.pairing`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PairingInfo {
    /// `open`, `closing` or `closed`.
    pub state: String,
    /// Seconds the code stays valid.
    #[serde(default)]
    pub code_expires_in_s: Option<u64>,
    /// Failures left.
    #[serde(default)]
    pub attempts_left: Option<u32>,
    /// While the camera asks its user to approve a phone: `pending`, `approved`, `denied` or
    /// `timeout` (API revision 1.1).
    #[serde(default)]
    pub approval: Option<String>,
}

/// `pair/start` request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairStartRequest {
    /// Shown in the client list.
    pub client_name: String,
    /// `phone`.
    pub client_kind: String,
    /// SPAKE2 side B message, base64url.
    pub msg_b: String,
    /// `qr` (the QR code's secret) or `code` (the fallback code).
    pub method: String,
}

/// `pair/confirm` answer while it is not an error (API.md §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Confirmation {
    /// 202: the camera still waits for its button. Ask again in a second.
    Pending {
        /// Seconds the camera keeps waiting.
        expires_in_s: Option<u64>,
    },
    /// 200: approved; the key is active.
    Approved,
}

/// `pair/start` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairStartResponse {
    /// Session id, base64url.
    pub session: String,
    /// SPAKE2 side A message, base64url.
    pub msg_a: String,
    /// Session lifetime.
    pub expires_in_s: u64,
}

/// `pair/finish` request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairFinishRequest {
    /// Session id, base64url.
    pub session: String,
    /// Confirmation tag, base64url.
    pub confirm: String,
}

/// `pair/finish` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairFinishResponse {
    /// New key id.
    pub kid: String,
    /// Sealed bundle, base64url.
    pub sealed: String,
}

/// Query of `GET /api/v1/files`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FilesQuery {
    /// Category folder, e.g. `Event`.
    pub category: Option<String>,
    /// `all`, `front` or `rear`.
    pub camera: Option<String>,
    /// Page size (default 50, max 200).
    pub limit: Option<u32>,
    /// Cursor from the previous page.
    pub cursor: Option<String>,
}

/// `GET /api/v1/files` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FilesPage {
    /// Clips, newest first.
    pub items: Vec<ClipEntry>,
    /// `None` on the last page.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Total, when cheap.
    #[serde(default)]
    pub total: Option<u64>,
}

/// One clip of a listing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ClipEntry {
    /// Clip id.
    pub id: String,
    /// Category folder.
    pub category: String,
    /// Type code.
    #[serde(rename = "type")]
    pub type_code: String,
    /// Local wall time.
    pub local_time: String,
    /// Clip index.
    pub index: u32,
    /// Duration, when cheap.
    #[serde(default)]
    pub duration_s: Option<f64>,
    /// Event or marked clip.
    #[serde(default)]
    pub protected: Option<bool>,
    /// `gsensor`/`parking`/`manual`/`marked`.
    #[serde(default)]
    pub reason: Option<String>,
    /// A manifest exists.
    #[serde(default)]
    pub hashed: Option<bool>,
    /// Front and rear files.
    #[serde(default)]
    pub files: Vec<FileEntry>,
}

/// One file of a clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FileEntry {
    /// `front` or `rear`.
    pub camera: String,
    /// File name.
    pub name: String,
    /// Media path.
    pub path: String,
    /// Size.
    pub size_bytes: u64,
    /// Modification instant.
    #[serde(default)]
    pub modified_at: Option<String>,
    /// `video` or `photo`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Still being written.
    #[serde(default)]
    pub growing: Option<bool>,
    /// A thumbnail exists.
    #[serde(default)]
    pub thumb: Option<bool>,
    /// Low-resolution companion.
    #[serde(default)]
    pub low_res_path: Option<String>,
}

/// A still picture (`GET /api/v1/still/{camera}`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Still {
    /// JPEG bytes.
    pub jpeg: Vec<u8>,
    /// `ETag`, for `If-None-Match`.
    pub etag: Option<String>,
    /// `Dtt-Captured-At`.
    pub captured_at: Option<String>,
    /// `Dtt-Refresh-S`, clamped to the 2–5 s client rule.
    pub refresh_s: u32,
}

/// `POST /api/v1/moments` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct MomentMarked {
    /// Moment id.
    pub moment_id: u64,
    /// The clip ids arrive later in a `moment_marked` event.
    #[serde(default)]
    pub clip_ids_pending: bool,
}

/// `GET /api/v1/settings`: a schema the client renders as-is, and the current values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// Setting descriptions (opaque ids; render forms from this only).
    pub schema: Vec<Value>,
    /// Current values by id.
    pub values: Map<String, Value>,
}

/// `PUT /api/v1/time` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TimeSet {
    /// New camera time.
    pub time: String,
    /// New epoch (the client already switched to it from the response headers).
    pub epoch: String,
}

/// Outcome of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DownloadInfo {
    /// 200 (whole file, also when `If-Range` no longer matched) or 206 (the range). 0 for a
    /// ranged download into a file that was stopped before the camera answered.
    pub status: u16,
    /// Bytes written to the sink.
    pub bytes_written: u64,
    /// First byte of the body in the file (0 for 200).
    pub start: u64,
    /// Total file size, from `Content-Range` or `Content-Length`.
    pub total_size: Option<u64>,
    /// Strong `ETag` of a closed file (use it as `If-Range` to resume).
    pub etag: Option<String>,
}

/// Progress of a download or an update upload, reported to the progress callback.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TransferProgress {
    /// Bytes of the file held so far, counted from its start (a resumed download starts at
    /// the bytes it already had).
    pub bytes_done: u64,
    /// File or package size, when known.
    pub total_bytes: Option<u64>,
    /// Download: strong `ETag` of a closed file. Store it with the partial file and pass it as
    /// `if_range` to resume. `None` for uploads and growing files.
    pub etag: Option<String>,
}

/// Outcome of a download with progress.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DownloadOutcome {
    /// What was received.
    pub info: DownloadInfo,
    /// The progress callback asked to stop. The partial data stays; resume with `Range` and
    /// `If-Range` (the ETag from the progress reports).
    pub cancelled: bool,
}

/// Outcome of an update package upload.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct UpdateUploadOutcome {
    /// SHA-256 of the package (lowercase hex): the name to use for `install_update`.
    pub sha256: String,
    /// Bytes the camera holds.
    pub received_bytes: u64,
    /// Package size.
    pub size_bytes: u64,
    /// The progress callback asked to stop; upload again later to resume.
    pub cancelled: bool,
}

/// One message of a live stream (§7), as the camera frames it.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum LiveMessage {
    /// Kind 1: the stream's codec. Precedes every `Init`.
    Meta {
        /// RFC 6381 codec string, e.g. `avc1.640033` or `hvc1.1.6.L150.B0`.
        codec: String,
        /// `h264` or `h265`.
        format: String,
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
    /// Kind 2: MP4 init segment (`ftyp` + `moov`, one video track, timescale 90 000). A new
    /// one (after a new `Meta`) means the parameter sets changed: re-initialise the decoder.
    Init {
        /// The segment.
        bytes: Vec<u8>,
    },
    /// Kind 3 (`key = false`) or kind 5 (`key = true`): one media fragment (`moof` +
    /// `mdat`) holding one access unit. Key fragments are where a player can start or resync.
    Fragment {
        /// The fragment.
        bytes: Vec<u8>,
        /// A key frame.
        key: bool,
    },
    /// Kind 4: the camera ended the stream (§7 stop rules): `code` is `heat`,
    /// `slow_client`, `session_limit`, `revoked`, `unavailable`, … The stream ends after it.
    Stopped {
        /// Error code.
        code: String,
        /// Log message.
        detail: String,
    },
}

/// `GET /api/v1/thumb/{path}`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Thumbnail {
    /// JPEG bytes.
    pub jpeg: Vec<u8>,
    /// Strong `ETag`, for `If-None-Match`.
    pub etag: Option<String>,
}

/// One entry of `GET /api/v1/files/summary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FolderSummary {
    /// Category folder.
    pub category: String,
    /// `front` or `rear`.
    pub camera: String,
    /// Files.
    pub count: u64,
    /// Total size.
    pub bytes: u64,
    /// Size of the low-resolution companions, not in `bytes` (0 from an older camera).
    #[serde(default)]
    pub low_bytes: u64,
}

/// Why one entry of a batch failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ItemError {
    /// Stable code: `file_in_use`, `protected`, `not_found`, `invalid_value`, …
    pub code: String,
    /// Log message.
    #[serde(default)]
    pub message: String,
}

/// `POST /api/v1/files/delete` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DeleteResult {
    /// Paths and ids that were deleted.
    #[serde(default)]
    pub deleted: Vec<String>,
    /// Path or id → why it was not deleted.
    #[serde(default)]
    pub failed: HashMap<String, ItemError>,
}

/// `POST /api/v1/files/not-event` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NotEventResult {
    /// Old clip id → new clip id (in `Normal`).
    #[serde(default)]
    pub moved: HashMap<String, String>,
    /// Clip id → why it was not moved.
    #[serde(default)]
    pub failed: HashMap<String, ItemError>,
}

/// One GPS log of `GET /api/v1/gps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GpsLogInfo {
    /// File name, `GPSData000001.txt`.
    pub name: String,
    /// Size.
    pub size_bytes: u64,
    /// Modification instant.
    #[serde(default)]
    pub modified_at: Option<String>,
}

/// One point of `GET /api/v1/gps/{name}/points`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GpsPointJson {
    pub t: i64,
    pub lat: f64,
    pub lon: f64,
    #[serde(default)]
    pub speed: Option<f64>,
    #[serde(default)]
    pub heading: Option<f64>,
}

/// One entry of `GET /api/v1/events/history`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct HistoryEntry {
    /// When it happened.
    pub time: Option<String>,
    /// The event, with its `history_id`.
    pub event: Event,
}

/// `GET /api/v1/events/history` page (oldest first).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct HistoryPage {
    /// Events.
    pub items: Vec<HistoryEntry>,
    /// Pass as `after` for the next page; `None` on the last page.
    pub next_cursor: Option<String>,
}

/// One marked moment of `GET /api/v1/moments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Moment {
    /// Moment id.
    pub moment_id: u64,
    /// The marked instant.
    #[serde(default)]
    pub at: Option<String>,
    /// Seconds before.
    #[serde(default)]
    pub pre_s: Option<u32>,
    /// Seconds after.
    #[serde(default)]
    pub post_s: Option<u32>,
    /// `pending` or `done`.
    #[serde(default)]
    pub state: Option<String>,
    /// Protected clips (once done).
    #[serde(default)]
    pub clip_ids: Vec<String>,
}

/// `GET /api/v1/manifest/{path}`: an incident manifest and its signature (§9.3), decoded.
/// Check it with `incident::verify` / `verify_incident_file` and the device key from pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct IncidentManifest {
    /// The exact signed manifest bytes (`<name>.manifest.json` in the pack).
    pub manifest: Vec<u8>,
    /// Ed25519 signature, 64 bytes (`<name>.manifest.sig` in the pack).
    pub signature: Vec<u8>,
    /// Device key id.
    pub device_key_id: String,
}

/// `POST /api/v1/actions/{name}` (§10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CameraAction {
    /// Start recording.
    RecordStart,
    /// Stop recording.
    RecordStop,
    /// Take a photo.
    Photo,
    /// Reboot (runs after the reply; the events socket closes with 4000).
    Reboot,
    /// Format the SD card (needs `confirm`).
    FormatSd,
    /// Erase `/data`: every key, so every client must pair again (needs `confirm`).
    FactoryReset,
}

impl CameraAction {
    /// The `{name}` path segment.
    pub fn api_name(self) -> &'static str {
        match self {
            Self::RecordStart => "record_start",
            Self::RecordStop => "record_stop",
            Self::Photo => "photo",
            Self::Reboot => "reboot",
            Self::FormatSd => "format_sd",
            Self::FactoryReset => "factory_reset",
        }
    }
}

/// `network.hotspot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct HotspotInfo {
    /// SSID.
    #[serde(default)]
    pub ssid: Option<String>,
    /// BSSID.
    #[serde(default)]
    pub bssid: Option<String>,
    /// `5ghz` or `2.4ghz`.
    #[serde(default)]
    pub band: Option<String>,
    /// Channel.
    #[serde(default)]
    pub channel: Option<u32>,
    /// `wpa2-psk`, …
    #[serde(default)]
    pub security: Option<String>,
}

/// `network.home`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct HomeWifiInfo {
    /// Home Wi-Fi is set up.
    #[serde(default)]
    pub configured: bool,
    /// Its SSID.
    #[serde(default)]
    pub ssid: Option<String>,
    /// The camera is connected to it.
    #[serde(default)]
    pub connected: bool,
    /// The camera's address there.
    #[serde(default)]
    pub ip: Option<String>,
}

/// `GET /api/v1/network` (passphrases are never returned).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NetworkInfo {
    /// The camera hotspot.
    #[serde(default)]
    pub hotspot: Option<HotspotInfo>,
    /// Home Wi-Fi.
    #[serde(default)]
    pub home: Option<HomeWifiInfo>,
}

/// What `POST /api/v1/actions/{name}` says besides `ok`: only `factory_reset` says anything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ActionResult {
    /// The camera's Wi-Fi password changed. `None`: an older camera, which keeps it.
    #[serde(default)]
    pub rotated: Option<bool>,
    /// The saved home network is forgotten.
    #[serde(default)]
    pub home_cleared: Option<bool>,
}

/// `POST /api/v1/network/hotspot/rotate` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct HotspotRotation {
    /// New passphrase: store it for the next `WifiNetworkSpecifier`.
    pub passphrase: String,
    /// Seconds until the hotspot switches to it.
    #[serde(default)]
    pub apply_in_s: Option<u64>,
}

/// One client of `GET /api/v1/clients`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ClientInfo {
    /// Key id (or browser session id).
    pub kid: String,
    /// `phone` or `browser`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Name given at pairing.
    #[serde(default)]
    pub name: Option<String>,
    /// Paired at.
    #[serde(default)]
    pub created_at: Option<String>,
    /// Last request.
    #[serde(default)]
    pub last_seen_at: Option<String>,
    /// This is the calling client.
    #[serde(default)]
    pub current: bool,
}

/// `update.current`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct UpdateCurrent {
    /// Installed version.
    #[serde(default)]
    pub version: Option<String>,
    /// Anti-rollback counter.
    #[serde(default)]
    pub counter: Option<u64>,
}

/// `update.staged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct UpdateStaged {
    /// Version of the verified package.
    #[serde(default)]
    pub version: Option<String>,
    /// Its SHA-256.
    pub sha256: String,
}

/// `GET /api/v1/update` (§11).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct UpdateStatus {
    /// `idle`, `receiving`, `verifying`, `verified`, `installing`, `restarting` or `failed`.
    pub state: String,
    /// What is installed.
    #[serde(default)]
    pub current: Option<UpdateCurrent>,
    /// The verified package, ready to install.
    #[serde(default)]
    pub staged: Option<UpdateStaged>,
    /// Progress of the current step.
    #[serde(default)]
    pub progress_pct: Option<f64>,
    /// Failure code: `bad_hash`, `bad_signature`, `rollback`, `wrong_product`, `no_space`,
    /// `not_armed`, another of the updater's codes, or `updater_unavailable` (API.md §11).
    #[serde(default)]
    pub code: Option<String>,
    /// Whether the camera can install slot packages (every release package is one): `false`
    /// until its boot environment has the A/B boot script (a one-time SD-card install of a
    /// current `FW_DR2800.bin`); an upload then gets 409 `not_armed` at its first chunk.
    /// `None` from a camera older than this field.
    #[serde(default)]
    pub armed: Option<bool>,
}

/// `GET /api/v1/update/package/{sha256}`: how much of an upload the camera holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct UploadProgress {
    /// Bytes received (resume from here).
    pub received_bytes: u64,
    /// Package size.
    pub size_bytes: u64,
}

/// `voice.active`: the pack the camera speaks from (§10.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ActiveVoicePack {
    /// SHA-256 of the pack file; `None` when the firmware has no built-in pack file yet.
    #[serde(default)]
    pub id: Option<String>,
    /// BCP 47 primary language, e.g. `en`, `hi`.
    pub language: String,
    /// What to show, e.g. `English · Simran`.
    pub label: String,
    /// Where the audio came from.
    #[serde(default)]
    pub source: Option<String>,
    /// The firmware's built-in pack (no pack installed from a phone).
    pub builtin: bool,
    /// Clips in the pack (0 when the built-in pack file is missing).
    #[serde(default)]
    pub clips: u32,
}

/// `voice.builtin`: the firmware's own pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BuiltinVoicePack {
    /// SHA-256 of the pack file; `None` when the firmware has no built-in pack file yet.
    #[serde(default)]
    pub id: Option<String>,
    /// Language (`en`).
    pub language: String,
    /// What to show.
    pub label: String,
}

/// `GET /api/v1/voice` (§10.6), also returned by installing and resetting a pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct VoiceStatus {
    /// The pack in use.
    pub active: ActiveVoicePack,
    /// The built-in pack (`DELETE` goes back to it).
    pub builtin: BuiltinVoicePack,
    /// Clip ids this firmware plays; a pack without one of them is refused.
    #[serde(default)]
    pub required: Vec<String>,
    /// Largest pack the camera takes.
    #[serde(default)]
    pub max_bytes: u64,
}

/// `GET /api/v1/start-picture` (§10.7), also returned by setting and removing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct StartPicture {
    /// The checksum of the owner's picture; `None`: the DTT OS start screen.
    #[serde(default)]
    pub id: Option<String>,
    /// Pixels the camera wants.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// The length of the file.
    pub bytes: u64,
}

/// `GET /api/v1/screen/language` (§10.8), also returned by sending a pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ScreenLanguage {
    /// What a pack must be made for (bytes 12 to 15 of its header); `None`: any (mock mode).
    #[serde(default)]
    pub styles: Option<String>,
    /// The language of the pack on the camera; `None` without one.
    #[serde(default)]
    pub language: Option<String>,
    /// The checksum of that pack.
    #[serde(default)]
    pub id: Option<String>,
    /// How many of the firmware's texts the pack does not have (they show in English).
    #[serde(default)]
    pub missing: u32,
    /// Largest pack the camera takes.
    #[serde(default)]
    pub max_bytes: u64,
}

/// One source of a speed-camera list (`dtt-speedcams` v1 `sources`), as the phone credited it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SpeedcamSource {
    /// What the source is, e.g. `netbus.in OpenStreetMap layer`.
    #[serde(default)]
    pub name: String,
    /// Its licence, e.g. `ODbL 1.0`.
    #[serde(default)]
    pub licence: String,
    /// The credit the licence asks for.
    #[serde(default)]
    pub attribution: String,
    /// The source's own date (`YYYY-MM-DD`).
    #[serde(default)]
    pub updated: Option<String>,
}

/// `GET /api/v1/speedcams` (feature `speedcams`): the speed-camera list the camera holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SpeedcamStatus {
    /// The phone's hash of the list; the phone sends its list when this differs.
    pub version: String,
    /// Cameras in the list.
    pub count: u64,
    /// When the phone fetched the list (RFC 3339).
    #[serde(default)]
    pub fetched_at: Option<String>,
    #[serde(default)]
    pub sources: Vec<SpeedcamSource>,
}

/// `speedcams/voice` `active`: the pack the camera speaks speed-camera alerts from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SpeedcamVoicePack {
    /// SHA-256 of the pack file.
    pub id: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub clips: u32,
}

/// `GET /api/v1/speedcams/voice`: the speed-camera alert voice. Without a pack the camera
/// chimes and shows the alert on its screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SpeedcamVoiceStatus {
    /// The installed pack, `None` when there is none.
    #[serde(default)]
    pub active: Option<SpeedcamVoicePack>,
    /// Clip ids a pack must carry.
    #[serde(default)]
    pub required: Vec<String>,
    /// Largest pack the camera takes.
    #[serde(default)]
    pub max_bytes: u64,
}
