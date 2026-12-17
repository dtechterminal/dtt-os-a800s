//! JSON bodies of the endpoints the app uses first. Unknown fields are ignored (§1).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
    /// `open` or `closed`.
    pub state: String,
    /// Seconds the code stays valid.
    #[serde(default)]
    pub code_expires_in_s: Option<u64>,
    /// Failures left.
    #[serde(default)]
    pub attempts_left: Option<u32>,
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
    /// 200 (whole file, also when `If-Range` no longer matched) or 206 (the range).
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
