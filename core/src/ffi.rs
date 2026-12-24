//! UniFFI bindings (feature `uniffi`) for the Android app: the API client, the client side of
//! pairing, the events socket and resume cursor, live view, transfers with progress,
//! media-name and GPS-line parsing, incident verification, and voice packs. Kotlin package:
//! `uniffi.dtt_core` (see core/README.md).
//!
//! All calls block: call them from a background dispatcher (`Dispatchers.IO`). The exception
//! is `disconnect()` on [`DttEventSocket`] and [`DttLiveStream`], which returns at once and may
//! be called from any thread, including while another thread is blocked reading.
//!
//! The types are public so Rust tests can drive the same surface Kotlin sees.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use zeroize::Zeroizing;

use crate::client::{self, ApiClient, ClientError};
use crate::events::{self, CursorStep, Event, Message, MessageType, ResumeCursor, Status};
use crate::incident::{self, Verification};
use crate::media::{self, Camera, Category, GpsLine, GpsPoint};
use crate::pairing::{self, Bundle, ConfirmedSession, PairingClient, PairingError, PairingResult};

/// Errors seen from Kotlin (`DttException`). Text fields are called `detail` because
/// `message` would clash with `Throwable.message`.
#[derive(Debug, uniffi::Error)]
pub enum DttError {
    /// The camera answered with an API error (§2.3).
    Api {
        /// HTTP status.
        status: u16,
        /// Stable code, e.g. `pairing_mode`.
        code: String,
        /// Log message.
        detail: String,
        /// Suggested retry delay.
        retry_after_s: Option<u64>,
    },
    /// Connection or I/O failure.
    Transport {
        /// Details.
        detail: String,
    },
    /// Read or write timeout (events: 40 s of silence).
    Timeout,
    /// The camera broke the contract.
    Protocol {
        /// Details.
        detail: String,
    },
    /// Signing failed.
    Auth {
        /// Code.
        code: String,
    },
    /// Pairing failed on the phone.
    Pairing {
        /// Code, e.g. `bundle_open_failed`.
        code: String,
        /// Details.
        detail: String,
    },
    /// No credentials set.
    NotPaired,
    /// Events socket closed.
    Closed {
        /// Close code.
        code: u16,
        /// Reason.
        reason: String,
    },
    /// Bad argument.
    InvalidInput {
        /// Details.
        detail: String,
    },
    /// The file on the phone cannot be written; the link is fine.
    File {
        /// The phone's storage is full.
        full: bool,
        /// Details.
        detail: String,
    },
}

impl fmt::Display for DttError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for DttError {}

impl From<ClientError> for DttError {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Api {
                status,
                code,
                message,
                retry_after_s,
            } => Self::Api {
                status,
                code,
                detail: message,
                retry_after_s,
            },
            ClientError::Transport(detail) => Self::Transport { detail },
            ClientError::Timeout => Self::Timeout,
            ClientError::Protocol(detail) => Self::Protocol { detail },
            ClientError::Auth(e) => Self::Auth {
                code: e.code().into(),
            },
            ClientError::Pairing(e) => e.into(),
            ClientError::NotPaired => Self::NotPaired,
            ClientError::Closed { code, reason } => Self::Closed { code, reason },
            ClientError::InvalidInput(detail) => Self::InvalidInput { detail },
            ClientError::File { full, detail } => Self::File { full, detail },
        }
    }
}

impl From<PairingError> for DttError {
    fn from(e: PairingError) -> Self {
        Self::Pairing {
            code: e.code().into(),
            detail: e.to_string(),
        }
    }
}

impl From<io::Error> for DttError {
    fn from(e: io::Error) -> Self {
        ClientError::from(e).into()
    }
}

/// A Kotlin callback threw something other than a `DttException`.
impl From<uniffi::UnexpectedUniFFICallbackError> for DttError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::InvalidInput {
            detail: format!("callback failed: {}", e.reason),
        }
    }
}

fn invalid(detail: &str) -> DttError {
    DttError::InvalidInput {
        detail: detail.into(),
    }
}

fn key32(bytes: &[u8], what: &str) -> Result<[u8; 32], DttError> {
    bytes
        .try_into()
        .map_err(|_| invalid(&format!("{what} must be 32 bytes")))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Where and how to reach the camera.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ClientConfig {
    /// IP address (`192.168.1.1` on the hotspot).
    pub host: String,
    /// API port (8080).
    pub port: u16,
    /// `Network.getNetworkHandle()` of the app-only Wi-Fi link; every socket is bound to it.
    pub network_handle: Option<u64>,
    /// TCP connect timeout.
    pub connect_timeout_ms: u64,
    /// Per-read/write timeout (keep it above 30 s for downloads).
    pub io_timeout_ms: u64,
}

/// What pairing returns to the app. Store `api_key` wrapped with an Android Keystore key.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingOutcome {
    /// Key id.
    pub kid: String,
    /// 32-byte API key.
    pub api_key: Vec<u8>,
    /// The bundle (hotspot details, device key). Check `bundle.bssid` against the CDM
    /// association before confirming.
    pub bundle: Bundle,
    /// Device public key, 32 bytes (verify Incident packs with it).
    pub device_key: Vec<u8>,
    /// The 4-digit check code: show it while the camera asks its user to approve this phone.
    pub check_code: String,
}

impl From<&PairingResult> for PairingOutcome {
    fn from(r: &PairingResult) -> Self {
        Self {
            kid: r.kid.clone(),
            api_key: r.api_key.to_vec(),
            bundle: r.bundle.clone(),
            device_key: r.device_key.to_vec(),
            check_code: r.check_code.clone(),
        }
    }
}

/// A scanned pairing QR code (UI-12), without its secret: what the phone needs to join the
/// camera's Wi-Fi before pairing. Pass the payload text itself to [`DttClient::pair_qr`].
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingQrInfo {
    /// `camera_id`.
    pub camera_id: String,
    /// Hotspot SSID.
    pub ssid: String,
    /// Hotspot BSSID (pin it in the CDM filter and in every `WifiNetworkSpecifier`).
    pub bssid: String,
    /// `wpa2-psk`, `wpa3-sae-transition` or `wpa3-sae`.
    pub security: String,
    /// Hotspot passphrase (secret).
    pub passphrase: String,
    /// Last four characters of the SSID, as the camera display shows them.
    pub ssid_suffix: String,
}

/// One events-socket message.
#[derive(Debug, Clone, uniffi::Record)]
pub struct EventMessage {
    /// Type.
    pub msg_type: MessageType,
    /// Stream id.
    pub stream: String,
    /// Sequence number.
    pub seq: u64,
    /// Instant.
    pub time: String,
    /// `resumed`: messages that follow.
    pub replay: Option<u64>,
    /// `snapshot`: events may have been missed.
    pub lost: Option<bool>,
    /// `snapshot`/`state`: the sections.
    pub status: Option<Status>,
    /// `event`: the event.
    pub event: Option<Event>,
    /// `performance`: the live sample (API.md §17.2).
    pub performance: Option<crate::performance::LiveSample>,
}

impl From<Message> for EventMessage {
    fn from(m: Message) -> Self {
        Self {
            status: m.status().and_then(Result::ok),
            event: m.event().and_then(Result::ok),
            performance: m.performance().and_then(Result::ok),
            msg_type: m.msg_type,
            stream: m.stream,
            seq: m.seq,
            time: m.time,
            replay: m.replay,
            lost: m.lost,
        }
    }
}

/// The API client.
#[derive(uniffi::Object)]
pub struct DttClient {
    inner: ApiClient,
    pending: Mutex<Option<PairingResult>>,
}

impl DttClient {
    /// The client behind the bindings (for the bindings in other files).
    pub(crate) fn api(&self) -> &ApiClient {
        &self.inner
    }
}

#[uniffi::export]
impl DttClient {
    /// A client for one camera.
    #[uniffi::constructor]
    pub fn new(config: ClientConfig) -> Result<Arc<Self>, DttError> {
        let inner = ApiClient::new(client::ClientConfig {
            host: config.host,
            port: config.port,
            network_handle: config.network_handle,
            connect_timeout: Duration::from_millis(config.connect_timeout_ms),
            io_timeout: Duration::from_millis(config.io_timeout_ms),
        })?;
        Ok(Arc::new(Self {
            inner,
            pending: Mutex::new(None),
        }))
    }

    /// Uses a stored key for signed calls.
    pub fn set_credentials(&self, kid: String, api_key: Vec<u8>) -> Result<(), DttError> {
        let key = Zeroizing::new(key32(&api_key, "api_key")?);
        self.inner.set_credentials(&kid, *key);
        Ok(())
    }

    /// Forgets the key.
    pub fn clear_credentials(&self) {
        self.inner.clear_credentials();
    }

    /// `GET /api/v1/hello`.
    pub fn hello(&self) -> Result<client::Hello, DttError> {
        Ok(self.inner.hello()?)
    }

    /// Pairs with the scanned QR code (UI-12): checks the camera id, runs SPAKE2 with the QR
    /// code's secret and checks the bundle against the QR code's SSID and BSSID. Then show
    /// `check_code` and call [`Self::confirm_pairing`] until it is approved.
    pub fn pair_qr(
        &self,
        payload: String,
        client_name: String,
        client_kind: String,
    ) -> Result<PairingOutcome, DttError> {
        let r = self.inner.pair_qr(&payload, &client_name, &client_kind)?;
        let out = PairingOutcome::from(&r);
        *lock(&self.pending) = Some(r);
        Ok(out)
    }

    /// Pairs with the fallback code (§3.2). Then check the BSSID, show `check_code` and call
    /// [`Self::confirm_pairing`] until it is approved.
    pub fn pair(
        &self,
        code: String,
        client_name: String,
        client_kind: String,
    ) -> Result<PairingOutcome, DttError> {
        let r = self.inner.pair(&code, &client_name, &client_kind)?;
        let out = PairingOutcome::from(&r);
        *lock(&self.pending) = Some(r);
        Ok(out)
    }

    /// Signed `pair/confirm` for the key from the last [`Self::pair`] or [`Self::pair_qr`].
    /// `Pending` while the camera's button has not been pressed: call again in about a second.
    /// `Approved` activates the key. A denial throws `Api(403, pairing_denied)`, a timeout
    /// `Api(409, approval_timeout)`.
    pub fn confirm_pairing(&self) -> Result<client::Confirmation, DttError> {
        let pending = lock(&self.pending).take().ok_or(DttError::NotPaired)?;
        let r = self.inner.confirm_pairing(&pending);
        if !matches!(r, Ok(client::Confirmation::Approved)) {
            *lock(&self.pending) = Some(pending);
        }
        Ok(r?)
    }

    /// `GET /api/v1/diagnostics?boots=` (§19): the camera's redacted diagnostics bundle (ZIP).
    pub fn diagnostics(&self, boots: Option<u32>) -> Result<Vec<u8>, DttError> {
        Ok(self.inner.diagnostics(boots)?)
    }

    /// `GET /api/v1/status`.
    pub fn status(&self) -> Result<Status, DttError> {
        Ok(self.inner.status()?)
    }

    /// `GET /api/v1/still/{camera}`; `None` when unchanged since `if_none_match`.
    pub fn still(
        &self,
        camera: Camera,
        large: bool,
        if_none_match: Option<String>,
    ) -> Result<Option<client::Still>, DttError> {
        Ok(self.inner.still(camera, large, if_none_match.as_deref())?)
    }

    /// `GET /api/v1/files`.
    pub fn files(&self, query: client::FilesQuery) -> Result<client::FilesPage, DttError> {
        Ok(self.inner.files(&query)?)
    }

    /// Downloads `path` into the file `dest`. With `resume` and an existing `dest`, asks for
    /// the rest with `If-Range: if_range` (the ETag of the earlier attempt); if the camera
    /// answers 200 (file changed), `dest` is rewritten from the start.
    pub fn download_to_file(
        &self,
        path: String,
        dest: String,
        resume: bool,
        if_range: Option<String>,
    ) -> Result<client::DownloadInfo, DttError> {
        let out = self.inner.download_file(
            &path,
            Path::new(&dest),
            resume,
            if_range.as_deref(),
            &mut |_| true,
        )?;
        Ok(out.info)
    }

    /// [`Self::download_to_file`] with progress: `listener.on_progress` is called once after
    /// the response head (its `etag` is what to pass as `if_range` to resume later), then at
    /// most every 100 ms, and once at the end. Returning `false` stops the download; the
    /// outcome then has `cancelled` set and `dest` keeps the bytes received.
    pub fn download_to_file_with_progress(
        &self,
        path: String,
        dest: String,
        resume: bool,
        if_range: Option<String>,
        listener: Arc<dyn TransferListener>,
    ) -> Result<client::DownloadOutcome, DttError> {
        let mut failure = None;
        let mut progress = listener_fn(&*listener, &mut failure);
        let out = self.inner.download_file(
            &path,
            Path::new(&dest),
            resume,
            if_range.as_deref(),
            &mut progress,
        );
        drop(progress);
        match failure {
            Some(e) => Err(e),
            None => Ok(out?),
        }
    }

    /// Downloads the bytes `start..=end` of `path` (to the end without `end`) into the file
    /// `dest`, each at its own offset: `dest` is created if missing, never shortened, not synced.
    /// `if_range` is the ETag of the clip index; a file that is no longer that one throws
    /// `Api(412, file_changed)` and writes nothing.
    ///
    /// `listener.on_progress` is called about every 100 ms, also while nothing arrives, with
    /// the offset reached in `bytes_done` (total and ETag once the camera has answered).
    /// Returning `false` ends the download at once; the result then has fewer bytes than asked
    /// for.
    pub fn download_range_to_file(
        &self,
        path: String,
        dest: String,
        start: u64,
        end: Option<u64>,
        if_range: Option<String>,
        listener: Arc<dyn TransferListener>,
    ) -> Result<client::DownloadInfo, DttError> {
        let mut failure = None;
        let mut progress = listener_fn(&*listener, &mut failure);
        let out = self.inner.download_range_to_file(
            &path,
            Path::new(&dest),
            start,
            end,
            if_range.as_deref(),
            &mut progress,
        );
        drop(progress);
        match failure {
            Some(e) => Err(e),
            None => Ok(out?),
        }
    }

    /// `GET /api/v1/index/{path}` (feature `clip_index`): where the fragments of a recording
    /// are. Throws `Api(422, not_fragmented)` for a clip without fragments, `Api(503, sd_busy)`
    /// while the recorder needs the card.
    pub fn clip_index(&self, path: String) -> Result<media::ClipIndex, DttError> {
        Ok(self.inner.clip_index(&path)?)
    }

    /// `POST /api/v1/moments`.
    pub fn mark(
        &self,
        at: Option<i64>,
        pre_s: Option<u32>,
        post_s: Option<u32>,
    ) -> Result<client::MomentMarked, DttError> {
        Ok(self.inner.mark(at, pre_s, post_s)?)
    }

    /// `GET /api/v1/settings` as JSON (`{"schema": [...], "values": {...}}`).
    pub fn settings_json(&self) -> Result<String, DttError> {
        let s = self.inner.settings()?;
        Ok(serde_json::to_string(&s).expect("settings serialise"))
    }

    /// `PATCH /api/v1/settings` with a JSON object of id → value; returns `applied` as JSON.
    pub fn patch_settings_json(&self, values_json: String) -> Result<String, DttError> {
        let values: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&values_json).map_err(|e| invalid(&e.to_string()))?;
        let applied = self.inner.patch_settings(&values)?;
        Ok(serde_json::Value::Object(applied).to_string())
    }

    /// Whether clips get the DTT OS logo (setting `watermark`); `None` if the camera has no such
    /// setting.
    pub fn watermark_on(&self) -> Result<Option<bool>, DttError> {
        Ok(self.inner.watermark_on()?)
    }

    /// Turns the DTT OS logo on clips on or off; returns `applied` as JSON
    /// (`{"watermark":"restart"}`: it takes effect the next time the camera starts).
    pub fn set_watermark(&self, on: bool) -> Result<String, DttError> {
        let applied = self.inner.set_watermark(on)?;
        Ok(serde_json::Value::Object(applied).to_string())
    }

    /// `PUT /api/v1/time`, with the phone's country when known (the camera's anti-flicker).
    pub fn set_time(
        &self,
        utc: String,
        utc_offset_s: i64,
        source: String,
        country: Option<String>,
    ) -> Result<client::TimeSet, DttError> {
        Ok(self
            .inner
            .set_time_in(&utc, utc_offset_s, &source, country.as_deref())?)
    }

    /// Opens the events socket with the live `performance` frames (API.md §17.2).
    pub fn open_events_performance(
        &self,
        cursor: Option<ResumeCursor>,
    ) -> Result<Arc<DttEventSocket>, DttError> {
        let sock = self.inner.open_events_with(cursor.as_ref(), true)?;
        Ok(Arc::new(DttEventSocket {
            closer: sock.closer(),
            inner: Mutex::new(sock),
        }))
    }

    /// `GET /api/v1/performance`.
    pub fn performance(&self) -> Result<crate::events::PerformanceSection, DttError> {
        Ok(self.inner.performance()?)
    }

    /// `GET /api/v1/performance/presets`.
    pub fn performance_presets(&self) -> Result<Vec<crate::performance::Preset>, DttError> {
        Ok(self.inner.performance_presets()?)
    }

    /// `PUT /api/v1/performance/test`.
    pub fn set_performance_test(
        &self,
        setup: crate::performance::TestSetup,
    ) -> Result<crate::performance::TestSetup, DttError> {
        Ok(self.inner.set_performance_test(&setup)?)
    }

    /// `POST /api/v1/performance/arm`.
    pub fn performance_arm(
        &self,
        setup: Option<crate::performance::TestSetup>,
    ) -> Result<(), DttError> {
        Ok(self.inner.performance_arm(setup.as_ref())?)
    }

    /// `POST /api/v1/performance/cancel`.
    pub fn performance_cancel(&self) -> Result<(), DttError> {
        Ok(self.inner.performance_cancel()?)
    }

    /// `POST /api/v1/performance/speed/reset`.
    pub fn performance_speed_reset(&self) -> Result<(), DttError> {
        Ok(self.inner.performance_speed_reset()?)
    }

    /// `PUT /api/v1/performance/gps`.
    pub fn set_performance_gps_mode(&self, mode: String) -> Result<(), DttError> {
        Ok(self.inner.set_performance_gps_mode(&mode)?)
    }

    /// `POST /api/v1/performance/lap/line`.
    pub fn lap_line_set(
        &self,
        line: Option<crate::performance::LapLine>,
        width_m: Option<f64>,
    ) -> Result<crate::performance::LapLine, DttError> {
        Ok(self.inner.lap_line_set(line.as_ref(), width_m)?)
    }

    /// `DELETE /api/v1/performance/lap/line`.
    pub fn lap_line_clear(&self) -> Result<(), DttError> {
        Ok(self.inner.lap_line_clear()?)
    }

    /// `POST /api/v1/performance/lap/start`.
    pub fn lap_start(&self) -> Result<(), DttError> {
        Ok(self.inner.lap_start()?)
    }

    /// `POST /api/v1/performance/lap/stop`.
    pub fn lap_stop(&self) -> Result<Option<String>, DttError> {
        Ok(self.inner.lap_stop()?)
    }

    /// `PUT /api/v1/performance/lap/reference`.
    pub fn lap_reference_set(&self, result_id: String, lap: Option<u32>) -> Result<(), DttError> {
        Ok(self.inner.lap_reference_set(&result_id, lap)?)
    }

    /// `DELETE /api/v1/performance/lap/reference`.
    pub fn lap_reference_clear(&self) -> Result<(), DttError> {
        Ok(self.inner.lap_reference_clear()?)
    }

    /// `GET /api/v1/performance/results`.
    pub fn performance_results(
        &self,
        limit: Option<u32>,
        cursor: Option<String>,
    ) -> Result<crate::performance::ResultsPage, DttError> {
        Ok(self.inner.performance_results(limit, cursor.as_deref())?)
    }

    /// `GET /api/v1/performance/results/{id}`.
    pub fn performance_result(
        &self,
        id: String,
        max: Option<u32>,
    ) -> Result<crate::performance::ResultDetail, DttError> {
        Ok(self.inner.performance_result(&id, max)?)
    }

    /// `DELETE /api/v1/performance/results/{id}`.
    pub fn delete_performance_result(&self, id: String) -> Result<(), DttError> {
        Ok(self.inner.delete_performance_result(&id)?)
    }

    /// `GET /api/v1/performance/results/{id}/export` (`csv` or `vbo`).
    pub fn export_performance_result(
        &self,
        id: String,
        format: String,
    ) -> Result<String, DttError> {
        Ok(self.inner.export_performance_result(&id, &format)?)
    }

    /// `GET /api/v1/telemetry/{clip_id}`, parsed (API.md §8.7).
    pub fn clip_telemetry(&self, clip_id: String) -> Result<crate::telemetry::Telemetry, DttError> {
        Ok(self.inner.clip_telemetry(&clip_id)?)
    }

    /// `GET /api/v1/telemetry/{clip_id}?format=srt`.
    pub fn clip_telemetry_srt(&self, clip_id: String, mph: bool) -> Result<String, DttError> {
        Ok(self.inner.clip_telemetry_text(&clip_id, "srt", mph)?)
    }

    /// Opens the events socket, resuming from `cursor` if it has seen a snapshot.
    pub fn open_events(
        &self,
        cursor: Option<ResumeCursor>,
    ) -> Result<Arc<DttEventSocket>, DttError> {
        let sock = self.inner.open_events(cursor.as_ref())?;
        Ok(Arc::new(DttEventSocket {
            closer: sock.closer(),
            inner: Mutex::new(sock),
        }))
    }

    /// `GET /api/v1/events/history` (§5.4), oldest first. Read it after a snapshot with
    /// `lost = true`; pass `next_cursor` (as a number) as `after` for the next page.
    pub fn events_history(
        &self,
        after: Option<u64>,
        limit: Option<u32>,
    ) -> Result<client::HistoryPage, DttError> {
        Ok(self.inner.events_history(after, limit)?)
    }

    /// Starts live view of `camera` (§7). Read messages with `next_message()` on a background
    /// thread and feed them to the player; call `disconnect()` when the view goes away.
    pub fn open_live(&self, camera: Camera) -> Result<Arc<DttLiveStream>, DttError> {
        let stream = self.inner.open_live(camera)?;
        Ok(Arc::new(DttLiveStream {
            closer: stream.closer(),
            inner: Mutex::new(stream),
        }))
    }

    /// `GET /api/v1/files/summary`.
    pub fn files_summary(&self) -> Result<Vec<client::FolderSummary>, DttError> {
        Ok(self.inner.files_summary()?)
    }

    /// `GET /api/v1/thumb/{path}` for a recording path; `None` when unchanged since
    /// `if_none_match`. 404 `no_thumbnail`: use a frame of the low-resolution companion.
    pub fn thumbnail(
        &self,
        path: String,
        if_none_match: Option<String>,
    ) -> Result<Option<client::Thumbnail>, DttError> {
        Ok(self.inner.thumbnail(&path, if_none_match.as_deref())?)
    }

    /// `POST /api/v1/files/delete`: recordings by path, whole clips by id. Per-entry failures
    /// (`file_in_use`, `protected`, `not_found`, `invalid_value`) are in `failed`.
    pub fn delete_files(
        &self,
        paths: Vec<String>,
        ids: Vec<String>,
        include_protected: bool,
    ) -> Result<client::DeleteResult, DttError> {
        Ok(self.inner.delete_files(&paths, &ids, include_protected)?)
    }

    /// `GET /api/v1/gps`: GPS logs, newest first.
    pub fn gps_logs(&self) -> Result<Vec<client::GpsLogInfo>, DttError> {
        Ok(self.inner.gps_logs()?)
    }

    /// Every fix of the log `name`, parsed on the phone from the raw file (for Trips).
    pub fn gps_log(&self, name: String) -> Result<Vec<GpsPoint>, DttError> {
        Ok(self.inner.gps_log(&name)?)
    }

    /// `GET /api/v1/gps/{name}/points?max=`: the camera's downsampled parse (no `aux`/`clip`).
    pub fn gps_points(&self, name: String, max: Option<u32>) -> Result<Vec<GpsPoint>, DttError> {
        Ok(self.inner.gps_points(&name, max)?)
    }

    /// `GET /api/v1/moments`, newest first.
    pub fn moments(&self) -> Result<Vec<client::Moment>, DttError> {
        Ok(self.inner.moments()?)
    }

    /// `POST /api/v1/files/not-event`: moves `EV`/`MK` clips back to `Normal`.
    pub fn not_event(&self, ids: Vec<String>) -> Result<client::NotEventResult, DttError> {
        Ok(self.inner.not_event(&ids)?)
    }

    /// `GET /api/v1/manifest/{path}`: the signed incident manifest of a recording. Check it
    /// with `verifyIncidentFile` and the device key from pairing, and put `manifest` and
    /// `signature` into the pack as `<name>.manifest.json` and `<name>.manifest.sig`.
    pub fn manifest(&self, path: String) -> Result<client::IncidentManifest, DttError> {
        Ok(self.inner.manifest(&path)?)
    }

    /// `POST /api/v1/actions/{name}`. `confirm` is required for `FORMAT_SD` and
    /// `FACTORY_RESET` (409 `confirm_required` otherwise).
    pub fn action(
        &self,
        action: client::CameraAction,
        confirm: bool,
    ) -> Result<client::ActionResult, DttError> {
        Ok(self.inner.action(action, confirm)?)
    }

    /// `GET /api/v1/network`.
    pub fn network(&self) -> Result<client::NetworkInfo, DttError> {
        Ok(self.inner.network()?)
    }

    /// `PUT /api/v1/network/home`.
    pub fn set_home_wifi(&self, ssid: String, passphrase: String) -> Result<(), DttError> {
        let passphrase = Zeroizing::new(passphrase);
        Ok(self.inner.set_home_wifi(&ssid, &passphrase)?)
    }

    /// `DELETE /api/v1/network/home`.
    pub fn forget_home_wifi(&self) -> Result<(), DttError> {
        Ok(self.inner.forget_home_wifi()?)
    }

    /// `POST /api/v1/network/hotspot/rotate` (hotspot only).
    pub fn rotate_hotspot_passphrase(&self) -> Result<client::HotspotRotation, DttError> {
        Ok(self.inner.rotate_hotspot_passphrase()?)
    }

    /// `GET /api/v1/clients`.
    pub fn clients(&self) -> Result<Vec<client::ClientInfo>, DttError> {
        Ok(self.inner.clients()?)
    }

    /// `DELETE /api/v1/clients/{kid}`: its events socket closes with 4002.
    pub fn revoke_client(&self, kid: String) -> Result<(), DttError> {
        Ok(self.inner.revoke_client(&kid)?)
    }

    /// Unpairs this phone: revokes its own key on the camera (its events socket closes with
    /// 4002), then forgets the key. A key the camera no longer knows counts as unpaired. On
    /// other errors the key is kept so the call can be retried; delete the stored key after
    /// this succeeds.
    pub fn unpair(&self) -> Result<(), DttError> {
        self.inner.unpair()?;
        *lock(&self.pending) = None;
        Ok(())
    }

    /// `GET /api/v1/update`.
    pub fn update_status(&self) -> Result<client::UpdateStatus, DttError> {
        Ok(self.inner.update_status()?)
    }

    /// `GET /api/v1/update/package/{sha256}`; `None` when the camera holds none of it.
    pub fn update_upload_progress(
        &self,
        sha256: String,
    ) -> Result<Option<client::UploadProgress>, DttError> {
        Ok(self.inner.update_upload_progress(&sha256)?)
    }

    /// Uploads the update package file at `path` in 4 MiB chunks, resuming where the camera
    /// left off. `listener` is called before the first chunk and after each; returning `false`
    /// stops (call again to resume). Then wait for `verified` (status or `update` events) and
    /// call `install_update(outcome.sha256)`.
    pub fn upload_update_file(
        &self,
        path: String,
        listener: Option<Arc<dyn TransferListener>>,
    ) -> Result<client::UpdateUploadOutcome, DttError> {
        let mut failure = None;
        let out = match &listener {
            Some(l) => {
                let mut progress = listener_fn(&**l, &mut failure);
                self.inner
                    .upload_update_file(Path::new(&path), &mut progress)
            }
            None => self
                .inner
                .upload_update_file(Path::new(&path), &mut |_| true),
        };
        match failure {
            Some(e) => Err(e),
            None => Ok(out?),
        }
    }

    /// [`Self::upload_update_file`] for an add-on's package: the camera takes it even when it
    /// cannot install updates over Wi-Fi.
    pub fn upload_addon_file(
        &self,
        path: String,
        listener: Option<Arc<dyn TransferListener>>,
    ) -> Result<client::UpdateUploadOutcome, DttError> {
        let mut failure = None;
        let out = match &listener {
            Some(l) => {
                let mut progress = listener_fn(&**l, &mut failure);
                self.inner
                    .upload_addon_file(Path::new(&path), &mut progress)
            }
            None => self
                .inner
                .upload_addon_file(Path::new(&path), &mut |_| true),
        };
        match failure {
            Some(e) => Err(e),
            None => Ok(out?),
        }
    }

    /// `DELETE /api/v1/update/package/{sha256}`.
    pub fn cancel_update(&self, sha256: String) -> Result<(), DttError> {
        Ok(self.inner.cancel_update(&sha256)?)
    }

    /// `POST /api/v1/update/install` (202; progress arrives as `update` events).
    pub fn install_update(&self, sha256: String) -> Result<(), DttError> {
        Ok(self.inner.install_update(&sha256)?)
    }

    /// `GET /api/v1/voice`: the active and built-in voice packs (feature `voice`).
    pub fn voice_status(&self) -> Result<client::VoiceStatus, DttError> {
        Ok(self.inner.voice_status()?)
    }

    /// `PUT /api/v1/voice/pack`: installs a `.dttvoice` pack (at most `max_bytes`). Throws
    /// `Api(400, bad_voice_pack)` with the reason in `detail`, or `Api(413, too_large)`;
    /// `InvalidInput` for a pack over 1.5 MiB without sending it.
    pub fn voice_install(&self, pack: Vec<u8>) -> Result<client::VoiceStatus, DttError> {
        Ok(self.inner.voice_install(&pack)?)
    }

    /// `DELETE /api/v1/voice/pack`: back to the built-in pack.
    pub fn voice_reset(&self) -> Result<client::VoiceStatus, DttError> {
        Ok(self.inner.voice_reset()?)
    }

    /// `GET /api/v1/start-picture`: the owner's start picture (feature `start_picture`).
    pub fn start_picture(&self) -> Result<client::StartPicture, DttError> {
        Ok(self.inner.start_picture()?)
    }

    /// `PUT /api/v1/start-picture`: a ready-to-draw picture. Throws `Api(400, bad_picture)`.
    pub fn start_picture_set(&self, file: Vec<u8>) -> Result<client::StartPicture, DttError> {
        Ok(self.inner.start_picture_set(&file)?)
    }

    /// `DELETE /api/v1/start-picture`: the DTT OS start screen again.
    pub fn start_picture_reset(&self) -> Result<client::StartPicture, DttError> {
        Ok(self.inner.start_picture_reset()?)
    }

    /// `GET /api/v1/screen/language`: the language pack of the camera's own screen (feature
    /// `screen_language`).
    pub fn screen_language(&self) -> Result<client::ScreenLanguage, DttError> {
        Ok(self.inner.screen_language()?)
    }

    /// `PUT /api/v1/screen/language`: sends a `.dttlang` pack. Throws `Api(400,
    /// bad_language_pack)`, or `Api(409, language_pack_version)`.
    pub fn screen_language_set(&self, pack: Vec<u8>) -> Result<client::ScreenLanguage, DttError> {
        Ok(self.inner.screen_language_set(&pack)?)
    }

    /// `GET /api/v1/speedcams`: the camera's speed-camera list, or `None` when it has none
    /// (feature `speedcams`).
    pub fn speedcams_status(&self) -> Result<Option<client::SpeedcamStatus>, DttError> {
        Ok(self.inner.speedcams_status()?)
    }

    /// `PUT /api/v1/speedcams`: sends a gzipped `dtt-speedcams` v1 document. `InvalidInput`
    /// for one over 2 MB or not gzipped, without sending it.
    pub fn speedcams_put(&self, doc: Vec<u8>) -> Result<client::SpeedcamStatus, DttError> {
        Ok(self.inner.speedcams_put(&doc)?)
    }

    /// `GET /api/v1/speedcams/voice`: the speed-camera alert voice pack, if any.
    pub fn speedcams_voice_status(&self) -> Result<client::SpeedcamVoiceStatus, DttError> {
        Ok(self.inner.speedcams_voice_status()?)
    }

    /// `PUT /api/v1/speedcams/voice`: installs a `DTTVOX01` pack as the alert voice. Throws
    /// `Api(400, bad_voice_pack)` or `Api(413, too_large)`; `InvalidInput` over 1.5 MiB.
    pub fn speedcams_voice_install(
        &self,
        pack: Vec<u8>,
    ) -> Result<client::SpeedcamVoiceStatus, DttError> {
        Ok(self.inner.speedcams_voice_install(&pack)?)
    }
}

/// Progress of a download or upload, implemented in Kotlin. Called on the thread that runs the
/// transfer. Return `false` to stop it. A thrown `DttException` stops it too and is rethrown
/// by the transfer call; any other exception becomes `DttException.InvalidInput`.
#[uniffi::export(foreign)]
pub trait TransferListener: Send + Sync {
    /// Bytes held so far, the total when known, and the ETag to resume a download with.
    fn on_progress(&self, progress: client::TransferProgress) -> Result<bool, DttError>;
}

/// Adapts a listener to the client's progress callback; a listener error stops the transfer
/// and is kept in `failure`.
pub(crate) fn listener_fn<'a>(
    l: &'a dyn TransferListener,
    failure: &'a mut Option<DttError>,
) -> impl FnMut(&client::TransferProgress) -> bool + 'a {
    move |p| match l.on_progress(p.clone()) {
        Ok(go) => go,
        Err(e) => {
            *failure = Some(e);
            false
        }
    }
}

/// Runs `f` on the stream unless a reader holds it; otherwise only shuts the socket down.
fn try_with<T>(m: &Mutex<T>, f: impl FnOnce(&mut T)) -> bool {
    match m.try_lock() {
        Ok(mut g) => {
            f(&mut g);
            true
        }
        Err(TryLockError::Poisoned(p)) => {
            f(&mut p.into_inner());
            true
        }
        Err(TryLockError::WouldBlock) => false,
    }
}

/// An open events socket.
#[derive(uniffi::Object)]
pub struct DttEventSocket {
    inner: Mutex<client::EventSocket>,
    /// Shuts the socket down without taking `inner`, which a blocked reader holds.
    closer: client::SocketCloser,
}

#[uniffi::export]
impl DttEventSocket {
    /// Blocks for the next message; `Closed` or `Timeout` mean reconnect. After
    /// `disconnect()`: `Closed` with code 1000.
    pub fn next_message(&self) -> Result<EventMessage, DttError> {
        if self.closer.is_closed() {
            return Err(ClientError::Closed {
                code: client::CLIENT_CLOSE_CODE,
                reason: "closed by the client".into(),
            }
            .into());
        }
        Ok(lock(&self.inner).next_message()?.into())
    }

    /// Closes the socket. Returns at once from any thread: if another thread is blocked in
    /// `next_message()`, the connection is shut down and that call returns `Closed` (1000)
    /// immediately; otherwise a close frame is sent first (normal closure). Named
    /// `disconnect` because Kotlin's generated `close()` releases the Rust object.
    pub fn disconnect(&self) {
        if !try_with(&self.inner, client::EventSocket::close) {
            self.closer.close();
        }
    }
}

/// An open live stream (§7).
#[derive(uniffi::Object)]
pub struct DttLiveStream {
    inner: Mutex<client::LiveStream>,
    closer: client::SocketCloser,
}

#[uniffi::export]
impl DttLiveStream {
    /// Blocks for the next message: `Meta`, then `Init`, then `Fragment`s (the first one a key
    /// fragment); a new `Meta` + `Init` pair when the parameter sets change. `Stopped` carries
    /// the camera's reason for ending the stream (`heat`, `session_limit`, `revoked`, …).
    /// `None` when the stream has ended or after `disconnect()`.
    pub fn next_message(&self) -> Result<Option<client::LiveMessage>, DttError> {
        if self.closer.is_closed() {
            return Ok(None);
        }
        Ok(lock(&self.inner).next_message()?)
    }

    /// Ends the stream at once, from any thread; a blocked `next_message()` returns `None`.
    pub fn disconnect(&self) {
        self.closer.close();
    }
}

/// The cursor after a message, and what to do with the message.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CursorUpdate {
    /// Updated cursor (keep it for the next connection).
    pub cursor: ResumeCursor,
    /// What to do.
    pub step: CursorStep,
}

/// Advances a resume cursor with a received message.
#[uniffi::export]
pub fn cursor_on_message(cursor: ResumeCursor, message: EventMessage) -> CursorUpdate {
    let mut cursor = cursor;
    let m = Message {
        msg_type: message.msg_type,
        stream: message.stream,
        seq: message.seq,
        time: message.time,
        data: None,
        replay: message.replay,
        lost: message.lost,
    };
    let step = cursor.on_message(&m);
    CursorUpdate { cursor, step }
}

/// Reconnect delay in milliseconds after `attempt` failures (1, 2, 4, 8, then 15 s).
/// Redacts free text (log lines) with the shared rules and these known secrets
/// (`dtt_core::redact`, docs/DIAGNOSTICS.md): what the app's "Report a problem" shares.
#[uniffi::export]
pub fn redact_text(text: String, secrets: Vec<String>) -> String {
    crate::redact::Redactor::with_secrets(secrets).text(&text)
}

/// Redacts a JSON or JSON-lines document by key and value; anything else as text.
#[uniffi::export]
pub fn redact_json_text(text: String, secrets: Vec<String>) -> String {
    crate::redact::Redactor::with_secrets(secrets).json_text(&text)
}

#[uniffi::export]
pub fn reconnect_delay_ms(attempt: u32) -> u64 {
    events::reconnect_delay(attempt).as_millis() as u64
}

/// Client side B of pairing without networking, for apps that drive the HTTP calls
/// themselves: `new` → `msg_b` → `finish` → `open`.
#[derive(uniffi::Object)]
pub struct PairingSession {
    stage: Mutex<Stage>,
}

enum Stage {
    Started(PairingClient),
    Finished(ConfirmedSession),
    Done,
}

#[uniffi::export]
impl PairingSession {
    /// Starts side B.
    #[uniffi::constructor]
    pub fn new(
        code: String,
        camera_id: String,
        client_name: String,
    ) -> Result<Arc<Self>, DttError> {
        let c = PairingClient::start(&code, &camera_id, &client_name)?;
        Ok(Arc::new(Self {
            stage: Mutex::new(Stage::Started(c)),
        }))
    }

    /// `msg_b` for `pair/start` (empty after `finish`).
    pub fn msg_b(&self) -> Vec<u8> {
        match &*lock(&self.stage) {
            Stage::Started(c) => c.msg_b().to_vec(),
            _ => Vec::new(),
        }
    }

    /// Finishes SPAKE2 with `session` and `msg_a`; returns the confirmation tag.
    pub fn finish(&self, session: Vec<u8>, msg_a: Vec<u8>) -> Result<Vec<u8>, DttError> {
        let mut st = lock(&self.stage);
        let Stage::Started(c) = std::mem::replace(&mut *st, Stage::Done) else {
            return Err(invalid("finish called twice"));
        };
        let s = c.finish(&session, &msg_a)?;
        let tag = s.confirm().to_vec();
        *st = Stage::Finished(s);
        Ok(tag)
    }

    /// The check code (after `finish`).
    pub fn check_code(&self) -> Option<String> {
        match &*lock(&self.stage) {
            Stage::Finished(s) => Some(s.check_code()),
            _ => None,
        }
    }

    /// Opens the sealed bundle from `pair/finish`.
    pub fn open(&self, kid: String, sealed: Vec<u8>) -> Result<PairingOutcome, DttError> {
        let mut st = lock(&self.stage);
        let Stage::Finished(s) = std::mem::replace(&mut *st, Stage::Done) else {
            return Err(invalid("open before finish"));
        };
        Ok(PairingOutcome::from(&s.open(&kid, &sealed)?))
    }
}

/// Parses a scanned pairing QR code (`DTT1:` + Base45). Errors: `InvalidInput` with
/// `not a DTT pairing code` for any other QR code.
#[uniffi::export]
pub fn parse_pairing_qr(payload: String) -> Result<PairingQrInfo, DttError> {
    let q =
        crate::pairing_qr::PairingQr::parse(payload.trim()).map_err(|e| invalid(&e.to_string()))?;
    Ok(PairingQrInfo {
        ssid_suffix: q.ssid_suffix(),
        camera_id: q.camera_id.clone(),
        ssid: q.ssid.clone(),
        bssid: q.bssid.clone(),
        security: q.security.clone(),
        passphrase: q.passphrase.to_string(),
    })
}

/// A parsed clip name.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ClipNameInfo {
    /// Type code.
    pub type_code: String,
    /// Category, `None` for an unknown type code.
    pub category: Option<Category>,
    /// Local time `YYYY-MM-DDTHH:MM:SS`.
    pub local_time: String,
    /// Index.
    pub index: u32,
    /// Camera.
    pub camera: Camera,
    /// Extension.
    pub ext: String,
    /// Clip id, `None` for an unknown type code.
    pub clip_id: Option<String>,
    /// `video` or `photo`.
    pub media_kind: String,
}

/// Parses a v1 clip name.
#[uniffi::export]
pub fn parse_clip_name(name: String) -> Result<ClipNameInfo, DttError> {
    let c = media::ClipName::parse(&name).map_err(|e| invalid(e.code()))?;
    Ok(ClipNameInfo {
        category: c.category(),
        local_time: c.local_time.to_string(),
        clip_id: c.clip_id(),
        media_kind: c.media_kind().into(),
        type_code: c.type_code,
        index: c.index,
        camera: c.camera,
        ext: c.ext,
    })
}

/// Formats clip-name parts.
#[uniffi::export]
pub fn format_clip_name(
    type_code: String,
    local_time: String,
    index: i64,
    camera: String,
    ext: String,
) -> Result<String, DttError> {
    media::format_clip_name(&type_code, &local_time, index, &camera, &ext)
        .map_err(|e| invalid(e.code()))
}

/// Classifies one GPS log line.
#[uniffi::export]
pub fn parse_gps_line(line: String) -> GpsLine {
    media::parse_gps_line(&line)
}

/// Every fix of a GPS log.
#[uniffi::export]
pub fn parse_gps_log(text: String) -> Vec<GpsPoint> {
    media::parse_gps_log(&text)
}

/// Key id of an Ed25519 public key (device or release key).
#[uniffi::export]
pub fn public_key_id(public_key: Vec<u8>) -> Result<String, DttError> {
    Ok(pairing::public_key_id(&key32(&public_key, "public_key")?))
}

/// Verifies a clip held in memory against its signed manifest.
#[uniffi::export]
pub fn verify_incident(
    manifest: Vec<u8>,
    signature: Vec<u8>,
    device_key: Vec<u8>,
    file: Vec<u8>,
) -> Result<Verification, DttError> {
    let key = key32(&device_key, "device_key")?;
    Ok(incident::verify(&manifest, &signature, &key, &file))
}

/// Verifies a clip file against its signed manifest (streams the file).
#[uniffi::export]
pub fn verify_incident_file(
    manifest: Vec<u8>,
    signature: Vec<u8>,
    device_key: Vec<u8>,
    path: String,
) -> Result<Verification, DttError> {
    let key = key32(&device_key, "device_key")?;
    Ok(incident::verify_reader(
        &manifest,
        &signature,
        &key,
        File::open(path)?,
    )?)
}
