//! UniFFI bindings (feature `uniffi`) for the Android app: the API client, the client side of
//! pairing, the events socket and resume cursor, media-name and GPS-line parsing, and incident
//! verification. Kotlin package: `uniffi.dtt_core` (see core/README.md).
//!
//! All calls block: call them from a background dispatcher (`Dispatchers.IO`).

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek as _, SeekFrom};
use std::sync::{Arc, Mutex, MutexGuard};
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
}

impl From<&PairingResult> for PairingOutcome {
    fn from(r: &PairingResult) -> Self {
        Self {
            kid: r.kid.clone(),
            api_key: r.api_key.to_vec(),
            bundle: r.bundle.clone(),
            device_key: r.device_key.to_vec(),
        }
    }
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
}

impl From<Message> for EventMessage {
    fn from(m: Message) -> Self {
        Self {
            status: m.status().and_then(Result::ok),
            event: m.event().and_then(Result::ok),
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

    /// Pairs with the code (§3.2 steps 3–6). Then check the BSSID and call
    /// [`Self::confirm_pairing`].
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

    /// Activates the key from the last [`Self::pair`] (signed `pair/confirm`).
    pub fn confirm_pairing(&self) -> Result<(), DttError> {
        let pending = lock(&self.pending).take().ok_or(DttError::NotPaired)?;
        let r = self.inner.confirm_pairing(&pending);
        if r.is_err() {
            *lock(&self.pending) = Some(pending);
        }
        Ok(r?)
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
        let have = if resume {
            std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        let range = (have > 0).then_some((have, None));
        let mut d = self
            .inner
            .open_download(&path, range, if_range.as_deref())?;
        let mut file: File = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&dest)?;
        if d.status == 206 {
            file.seek(SeekFrom::Start(d.start))?;
            file.set_len(d.start)?;
        } else {
            file.set_len(0)?;
        }
        let n = io::copy(&mut d.body, &mut file)?;
        file.sync_all()?;
        Ok(d.info(n))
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

    /// `PUT /api/v1/time`.
    pub fn set_time(
        &self,
        utc: String,
        utc_offset_s: i64,
        source: String,
    ) -> Result<client::TimeSet, DttError> {
        Ok(self.inner.set_time(&utc, utc_offset_s, &source)?)
    }

    /// Opens the events socket, resuming from `cursor` if it has seen a snapshot.
    pub fn open_events(
        &self,
        cursor: Option<ResumeCursor>,
    ) -> Result<Arc<DttEventSocket>, DttError> {
        let sock = self.inner.open_events(cursor.as_ref())?;
        Ok(Arc::new(DttEventSocket {
            inner: Mutex::new(sock),
        }))
    }
}

/// An open events socket.
#[derive(uniffi::Object)]
pub struct DttEventSocket {
    inner: Mutex<client::EventSocket>,
}

#[uniffi::export]
impl DttEventSocket {
    /// Blocks for the next message; `Closed` or `Timeout` mean reconnect.
    pub fn next_message(&self) -> Result<EventMessage, DttError> {
        Ok(lock(&self.inner).next_message()?.into())
    }

    /// Closes the socket (normal closure). Named `disconnect` because Kotlin's generated
    /// `close()` releases the Rust object.
    pub fn disconnect(&self) {
        lock(&self.inner).close();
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

    /// Opens the sealed bundle from `pair/finish`.
    pub fn open(&self, kid: String, sealed: Vec<u8>) -> Result<PairingOutcome, DttError> {
        let mut st = lock(&self.stage);
        let Stage::Finished(s) = std::mem::replace(&mut *st, Stage::Done) else {
            return Err(invalid("open before finish"));
        };
        Ok(PairingOutcome::from(&s.open(&kid, &sealed)?))
    }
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
