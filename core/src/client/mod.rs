//! Blocking API client for the app (feature `client`): every phone-facing endpoint of API v1
//! (docs/API.md): `hello`, pairing and unpairing, the events socket and history, status, still
//! pictures, live view, the file list and summary, thumbnails, ranged downloads with progress,
//! delete, GPS logs, marks, Not an event, incident manifests, settings, actions, time, network,
//! clients, updates and voice packs.
//!
//! - HTTP/1.1 through `ureq` (no TLS, no proxy, no redirects); the events WebSocket through
//!   `tungstenite`. Every socket comes from [`net`], which can bind it to one Android `Network`
//!   ([`ClientConfig::network_handle`]); see that module for why.
//! - Requests are signed with [`ClientSigner`] and follow its retry-once rule (§4.3). Every
//!   response updates the tracked epoch and camera-time offset, `hello` included.
//! - `X-Camweb: 1` goes on every non-GET/HEAD request (§2.5).
//! - Calls block; run them off the UI thread. [`ApiClient`] is `Send + Sync`.
//! - Long-lived streams (the events socket, live view) can be ended from another thread at
//!   once with a [`SocketCloser`]; downloads and uploads stop when the progress callback
//!   returns `false`: at the next bytes, a ranged download into a file
//!   ([`ApiClient::download_range_to_file`]) also when none come.

mod live;
mod nav;
mod net;
mod types;

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs as _};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize as _, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use tungstenite::client::IntoClientRequest as _;
use ureq::http;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
};

pub use live::{LiveReader, LiveStream};
pub use nav::{
    NAV_CHUNK_BYTES, NavGuidance, NavPack, NavPosition, NavRoute, NavStatus, NavUpload,
    NavUploadOutcome, nav_pack_header,
};
pub use net::SocketCloser;
pub use types::{
    ActionResult, CameraAction, ClientInfo, ClipEntry, Confirmation, DeleteResult, DownloadInfo,
    DownloadOutcome, FileEntry, FilesPage, FilesQuery, FolderSummary, GpsLogInfo, Hello,
    HistoryEntry, HistoryPage, HomeWifiInfo, HotspotInfo, HotspotRotation, IncidentManifest,
    ItemError, LiveMessage, Moment, MomentMarked, NetworkInfo, NotEventResult, PairingInfo,
    Settings, Still, Thumbnail, TimeSet, TransferProgress, UpdateCurrent, UpdateStaged,
    UpdateStatus, UpdateUploadOutcome, UploadProgress,
};
pub use types::{ActiveVoicePack, BuiltinVoicePack, ScreenLanguage, StartPicture, VoiceStatus};
pub use types::{SpeedcamSource, SpeedcamStatus, SpeedcamVoicePack, SpeedcamVoiceStatus};

/// Live-view framing constants and the frame decoder (§7).
pub mod live_frames {
    pub use super::live::{
        KIND_ERROR, KIND_FRAGMENT, KIND_INIT, KIND_KEY_FRAGMENT, KIND_META, MAX_PAYLOAD, decode,
    };
}

/// Largest gzipped speed-camera list the client sends (the camera takes up to 2 MiB; 2 MB
/// leaves a margin whichever way a limit is counted).
pub const SPEEDCAMS_MAX_BYTES: usize = 2_000_000;

use crate::auth::{AuthError, ClientSigner, ResponseMeta, encode_component, header};
use crate::encoding::{b64u, hex, is_lower_hex, unb64u};
use crate::events::{self, Event, Message, ResumeCursor};
use crate::media::{self, Camera, ClipIndex, GpsPoint};
use crate::pairing::{PairingClient, PairingError, PairingPassword, PairingResult};
use crate::pairing_qr::PairingQr;
use crate::time::unix_now;

/// How long an update upload waits while the camera answers `busy` (§11): the camera waits up to
/// 30 s for the rest of a chunk that a lost link cut off, and takes no other meanwhile.
const UPDATE_BUSY_WAIT: Duration = Duration::from_secs(45);
/// How often it is asked again meanwhile.
const UPDATE_BUSY_POLL: Duration = Duration::from_secs(2);
/// Largest update chunk the camera takes (§11).
pub const UPDATE_CHUNK_BYTES: usize = 4 << 20;
/// Least time between two progress reports of a transfer.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Read size of a download: what ureq holds of a connection at most.
const DOWNLOAD_BUFFER: usize = 128 * 1024;
/// Buffers of a ranged download between the thread that receives and the one that writes.
const RANGE_BUFFERS: usize = 4;

/// The clip watermark setting's id (API.md §10.1): `ON` puts the DTT OS logo on every clip,
/// `OFF` leaves clips blank. Its `apply` is `restart`: it takes effect the next time the camera
/// starts.
pub const SETTING_WATERMARK: &str = "watermark";

/// Where and how to reach the camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConfig {
    /// Camera address: `192.168.1.1` on the hotspot. Must be an IP literal when
    /// `network_handle` is set.
    pub host: String,
    /// API port (8080).
    pub port: u16,
    /// Android `Network.getNetworkHandle()` of the app-only Wi-Fi link. Every socket is bound
    /// to it before connecting. Android only; `None` uses the default network.
    pub network_handle: Option<u64>,
    /// TCP connect timeout.
    pub connect_timeout: Duration,
    /// Per-read and per-write timeout. Above 30 s, so the server's download pauses (§8.4)
    /// do not break a transfer.
    pub io_timeout: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            host: "192.168.1.1".into(),
            port: 8080,
            network_handle: None,
            connect_timeout: Duration::from_secs(5),
            io_timeout: Duration::from_secs(40),
        }
    }
}

impl ClientConfig {
    /// Checks the configuration: a non-empty host, and an IP literal when a network handle is
    /// set (name lookups would not use the bound network).
    pub fn validate(&self) -> Result<(), ClientError> {
        if self.host.is_empty() || self.host.contains(['/', '?', '#', '@', ' ']) {
            return Err(ClientError::InvalidInput("host".into()));
        }
        if self.network_handle.is_some() && self.host.parse::<IpAddr>().is_err() {
            return Err(ClientError::InvalidInput(
                "host must be an IP address when a network handle is set".into(),
            ));
        }
        Ok(())
    }

    fn authority(&self) -> String {
        match self.host.parse::<IpAddr>() {
            Ok(IpAddr::V6(a)) => format!("[{a}]:{}", self.port),
            _ => format!("{}:{}", self.host, self.port),
        }
    }
}

/// Client errors.
#[derive(Debug)]
pub enum ClientError {
    /// The camera answered with an error (§2.3). 416 has code `range_not_satisfiable`.
    Api {
        /// HTTP status.
        status: u16,
        /// Stable code.
        code: String,
        /// Log message.
        message: String,
        /// `retry_after_s` or `Retry-After`.
        retry_after_s: Option<u64>,
    },
    /// Connection or I/O failure.
    Transport(String),
    /// A read or write timed out (on the events socket: no message for 40 s).
    Timeout,
    /// The camera sent something that does not follow the contract.
    Protocol(String),
    /// Signing failed (bad path or query).
    Auth(AuthError),
    /// Pairing failed on the client side.
    Pairing(PairingError),
    /// A signed call without credentials.
    NotPaired,
    /// The events socket was closed (close code and reason; 1006 when no close frame).
    Closed {
        /// Close code (4000–4003, 1001, …).
        code: u16,
        /// Reason text.
        reason: String,
    },
    /// Bad argument.
    InvalidInput(String),
    /// The file on the phone cannot be written; the link is fine.
    File {
        /// The phone's storage is full.
        full: bool,
        /// Details.
        detail: String,
    },
}

impl ClientError {
    /// The API error code, if the camera sent one.
    pub fn api_code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api {
                status,
                code,
                message,
                ..
            } => write!(f, "{status} {code}: {message}"),
            Self::Transport(m) => write!(f, "transport: {m}"),
            Self::Timeout => f.write_str("timed out"),
            Self::Protocol(m) => write!(f, "protocol: {m}"),
            Self::Auth(e) => write!(f, "auth: {e}"),
            Self::Pairing(e) => write!(f, "pairing: {e}"),
            Self::NotPaired => f.write_str("not paired"),
            Self::Closed { code, reason } => write!(f, "closed {code}: {reason}"),
            Self::InvalidInput(m) => write!(f, "invalid input: {m}"),
            Self::File { detail, .. } => write!(f, "file: {detail}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<AuthError> for ClientError {
    fn from(e: AuthError) -> Self {
        Self::Auth(e)
    }
}

impl From<PairingError> for ClientError {
    fn from(e: PairingError) -> Self {
        Self::Pairing(e)
    }
}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Self::Timeout,
            _ => Self::Transport(e.to_string()),
        }
    }
}

impl From<ureq::Error> for ClientError {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::Timeout(_) => Self::Timeout,
            ureq::Error::Io(e) => e.into(),
            e => Self::Transport(e.to_string()),
        }
    }
}

impl From<http::Error> for ClientError {
    fn from(e: http::Error) -> Self {
        Self::InvalidInput(e.to_string())
    }
}

/// `ureq` connector that opens every socket with [`net::connect`], so it can be bound to the
/// Android network first. Uses `ureq`'s unversioned transport API, hence the exact `ureq`
/// version pin in Cargo.toml. A connector made for one stream also registers its sockets with
/// that stream's [`SocketCloser`].
#[derive(Debug)]
struct BoundConnector {
    network_handle: Option<u64>,
    closer: Option<SocketCloser>,
    /// For downloads: read in gulps ([`Gulps`]).
    bulk: bool,
}

/// Reads a download in gulps, so that the phone confirms it less often.
///
/// Wi-Fi is one lane for both directions. A socket that is read as data comes sends a TCP ACK
/// for about every 6 packets of the camera's, each a turn on the air of its own (the camera
/// takes no bundles of them, CAMERA-ISSUES A58), and those turns are a sixth of the air. With a
/// receive buffer that does not grow, and a short pause after each read, the window does not
/// move until the next read, so there is one ACK a read, for 25 to 30 packets. Measured with the
/// owner's camera and phone: 7.8 MB/s before, 8.4 to 8.8 after, and 9.6 is what the camera sends
/// when nobody answers at all.
#[derive(Debug, Default)]
struct Gulps {
    last: Option<Instant>,
}

impl Gulps {
    /// Holds about 60 ms at full speed: ten pauses.
    const BUFFER: usize = 512 * 1024;
    /// At full speed about 50 KB come in this time.
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(6);
    /// A read with less than this is no stream at full speed (a small file, a slow link): no pause.
    const FULL: usize = 16 * 1024;

    /// Before a read: waits out the rest of the pause.
    fn wait(&mut self) {
        if let Some(rest) = self
            .last
            .take()
            .and_then(|t| Self::PAUSE.checked_sub(t.elapsed()))
        {
            std::thread::sleep(rest);
        }
    }

    /// After a read of `n` bytes.
    fn read(&mut self, n: usize) {
        self.last = (n >= Self::FULL).then(Instant::now);
    }
}

impl Connector<()> for BoundConnector {
    type Out = BoundTransport;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let timeout = details.timeout.not_zero().map(|d| *d);
        let mut last = None;
        for addr in details.addrs.iter() {
            let buffer = self.bulk.then_some(Gulps::BUFFER);
            match net::connect(*addr, timeout, self.network_handle, buffer) {
                Ok(stream) => {
                    if let Some(c) = &self.closer {
                        c.register(&stream)?;
                    }
                    let config = details.config;
                    return Ok(Some(BoundTransport {
                        stream,
                        gulps: self.bulk.then(Gulps::default),
                        buffers: LazyBuffers::new(
                            config.input_buffer_size(),
                            config.output_buffer_size(),
                        ),
                    }));
                }
                Err(e) => last = Some(e),
            }
        }
        Err(match last {
            Some(e) if e.kind() == io::ErrorKind::TimedOut => {
                ureq::Error::Timeout(ureq::Timeout::Connect)
            }
            Some(e) => ureq::Error::Io(e),
            None => ureq::Error::ConnectionFailed,
        })
    }
}

/// HTTP/1.1 transport over a [`net::connect`]ed stream (ureq's own TCP transport is not
/// public). Plain blocking I/O with ureq's per-call timeouts applied as socket timeouts.
#[derive(Debug)]
struct BoundTransport {
    stream: TcpStream,
    buffers: LazyBuffers,
    gulps: Option<Gulps>,
}

fn io_timeout(t: NextTimeout) -> Result<Option<std::time::Duration>, ureq::Error> {
    if t.after.is_zero() {
        return Err(ureq::Error::Timeout(t.reason));
    }
    Ok(t.not_zero().map(|d| *d))
}

fn map_io(e: io::Error, reason: ureq::Timeout) -> ureq::Error {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ureq::Error::Timeout(reason),
        _ => ureq::Error::Io(e),
    }
}

impl Transport for BoundTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let timeout = timeout.for_write();
        self.stream.set_write_timeout(io_timeout(timeout)?)?;
        let output = &self.buffers.output()[..amount];
        self.stream
            .write_all(output)
            .map_err(|e| map_io(e, timeout.reason))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = timeout.for_read();
        if let Some(g) = &mut self.gulps {
            g.wait();
        }
        self.stream.set_read_timeout(io_timeout(timeout)?)?;
        let input = self.buffers.input_append_buf();
        let n = loop {
            match io::Read::read(&mut self.stream, input) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => break r.map_err(|e| map_io(e, timeout.reason))?,
            }
        };
        self.buffers.input_appended(n);
        if let Some(g) = &mut self.gulps {
            g.read(n);
        }
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        // Idle pooled connection: open if a non-blocking read would block (no EOF, no junk).
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut b = [0u8; 1];
        let open = matches!(
            io::Read::read(&mut self.stream, &mut b),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock
        );
        open && self.stream.set_nonblocking(false).is_ok()
    }
}

#[derive(Default)]
struct Session {
    signer: Option<ClientSigner>,
    epoch: Option<String>,
    offset_s: Option<i64>,
}

/// The API client. One per camera.
pub struct ApiClient {
    config: ClientConfig,
    base: String,
    agent: ureq::Agent,
    /// For downloads of recordings, read in gulps.
    downloads: ureq::Agent,
    session: Mutex<Session>,
}

impl fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// One request, as signed and sent.
struct Req<'a> {
    method: &'a str,
    path: String,
    query: String,
    body: &'a [u8],
    json: bool,
    /// `application/octet-stream` body (update chunks).
    binary: bool,
    headers: Vec<(&'static str, String)>,
}

impl<'a> Req<'a> {
    fn new(method: &'a str, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: String::new(),
            body: b"",
            json: false,
            binary: false,
            headers: Vec::new(),
        }
    }
}

type Response = http::Response<ureq::Body>;

fn header_str<'r>(resp: &'r Response, name: &str) -> Option<&'r str> {
    resp.headers().get(name).and_then(|v| v.to_str().ok())
}

/// Reads a §2.3 error body into [`ClientError::Api`].
fn api_error(mut resp: Response) -> ClientError {
    let status = resp.status().as_u16();
    let retry_header = header_str(&resp, "Retry-After").and_then(|v| v.trim().parse().ok());
    let body: Value = resp
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_vec()
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let e = &body["error"];
    ClientError::Api {
        status,
        code: e["code"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| match status {
                416 => "range_not_satisfiable".into(),
                _ => format!("http_{status}"),
            }),
        message: e["message"].as_str().unwrap_or_default().to_owned(),
        retry_after_s: e["retry_after_s"].as_u64().or(retry_header),
    }
}

fn read_json<T: DeserializeOwned>(mut resp: Response) -> Result<T, ClientError> {
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()?;
    serde_json::from_slice(&bytes).map_err(|e| ClientError::Protocol(e.to_string()))
}

fn to_json(v: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(v).expect("request body serialises")
}

/// Canonical query from name/value pairs: encoded with the path rule and sorted.
fn query_of(pairs: &[(&str, String)]) -> String {
    let mut enc: Vec<String> = pairs
        .iter()
        .map(|(n, v)| {
            format!(
                "{}={}",
                encode_component(n.as_bytes()),
                encode_component(v.as_bytes())
            )
        })
        .collect();
    enc.sort();
    enc.join("&")
}

/// `/api/v1/` + segments, each percent-encoded (so the path is already canonical).
fn api_path(segments: &[&str]) -> String {
    let mut p = String::from("/api/v1");
    for s in segments {
        p.push('/');
        p.push_str(&encode_component(s.as_bytes()));
    }
    p
}

/// `/api/v1/<first>/` + the segments of a media path (`Event/Front/x.mp4`).
fn segments_path(first: &str, path: &str) -> String {
    let mut all = vec![first];
    all.extend(path.split('/'));
    api_path(&all)
}

/// Copies a download body into `sink`, reporting progress (see
/// [`ApiClient::download_with_progress`]).
fn copy_with_progress(
    d: &mut Download,
    sink: &mut dyn Write,
    progress: &mut dyn FnMut(&TransferProgress) -> bool,
) -> Result<DownloadOutcome, ClientError> {
    let report = |done: u64| TransferProgress {
        bytes_done: d.start + done,
        total_bytes: d.total_size,
        etag: d.etag.clone(),
    };
    let mut done = 0u64;
    if !progress(&report(0)) {
        return Ok(DownloadOutcome {
            info: d.info(0),
            cancelled: true,
        });
    }
    let mut buf = vec![0u8; DOWNLOAD_BUFFER];
    let mut last = Instant::now();
    loop {
        let n = match d.body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        sink.write_all(&buf[..n])?;
        done += n as u64;
        if last.elapsed() >= PROGRESS_INTERVAL {
            last = Instant::now();
            if !progress(&report(done)) {
                sink.flush()?;
                return Ok(DownloadOutcome {
                    info: d.info(done),
                    cancelled: true,
                });
            }
        }
    }
    sink.flush()?;
    progress(&report(done));
    Ok(DownloadOutcome {
        info: d.info(done),
        cancelled: false,
    })
}

/// What the receiving thread of [`ApiClient::download_range_to_file`] sends.
enum Part {
    /// The response head (its body stays with the thread).
    Head(DownloadInfo),
    /// A buffer and how many bytes in it.
    Data(Vec<u8>, usize),
    /// The end of the body, or why it ended early.
    End(Result<(), ClientError>),
}

/// Reads `d` into the buffers that come back through `free` until its end. The other side being
/// gone ends it too.
fn receive_parts(
    mut d: Download,
    parts: &mpsc::SyncSender<Part>,
    free: &mpsc::Receiver<Vec<u8>>,
) -> Result<(), ClientError> {
    if parts.send(Part::Head(d.info(0))).is_err() {
        return Ok(());
    }
    while let Ok(mut buf) = free.recv() {
        let n = loop {
            match d.body.read(&mut buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => break r?,
            }
        };
        if n == 0 || parts.send(Part::Data(buf, n)).is_err() {
            break;
        }
    }
    Ok(())
}

/// `bytes a-b/total` → (a, total).
fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (a, _) = range.split_once('-')?;
    Some((a.trim().parse().ok()?, total.trim().parse().ok()))
}

/// The part of a file asked for.
struct RangeWanted<'a> {
    start: u64,
    end: Option<u64>,
    if_range: Option<&'a str>,
}

impl RangeWanted<'_> {
    /// Checks the response head; how many bytes have to follow, if it says.
    fn check(&self, head: &DownloadInfo) -> Result<Option<u64>, ClientError> {
        let changed = match head.status {
            206 => self.if_range.is_some() && head.etag.as_deref() != self.if_range,
            // The whole file, which is what was asked for only without any limit.
            _ => {
                self.start > 0
                    || self.end.is_some()
                    || self.if_range.is_some() && head.etag.as_deref() != self.if_range
            }
        };
        if changed {
            return Err(ClientError::Api {
                status: 412,
                code: "file_changed".into(),
                message: "the file on the camera is no longer the same".into(),
                retry_after_s: None,
            });
        }
        if head.start != self.start {
            return Err(ClientError::Protocol("another range than asked for".into()));
        }
        Ok(head.total_size.map(|total| {
            let end = self.end.map_or(total, |e| total.min(e.saturating_add(1)));
            end.saturating_sub(self.start)
        }))
    }
}

/// An error of the file written to, which says nothing about the link.
fn file_error(e: io::Error) -> ClientError {
    ClientError::File {
        full: matches!(
            e.kind(),
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
        ),
        detail: e.to_string(),
    }
}

/// The calling thread's side of [`ApiClient::download_range_to_file`]: writes what arrives and
/// reports. Returning drops both channels, which ends the receiving thread.
fn write_parts(
    parts: mpsc::Receiver<Part>,
    free: mpsc::Sender<Vec<u8>>,
    dest: &Path,
    wanted: &RangeWanted<'_>,
    progress: &mut dyn FnMut(&TransferProgress) -> bool,
) -> Result<DownloadInfo, ClientError> {
    // What is known before the head is there.
    let mut info = DownloadInfo {
        status: 0,
        bytes_written: 0,
        start: wanted.start,
        total_size: None,
        etag: None,
    };
    let mut expected = None;
    let mut file: Option<File> = None;
    let mut last = Instant::now();
    loop {
        let mut report = false;
        match parts.recv_timeout(PROGRESS_INTERVAL.saturating_sub(last.elapsed())) {
            Ok(Part::Head(head)) => {
                expected = wanted.check(&head)?;
                let f = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(dest)
                    .and_then(|mut f| f.seek(SeekFrom::Start(head.start)).map(|_| f));
                file = Some(f.map_err(file_error)?);
                info = head;
                report = true;
            }
            Ok(Part::Data(buf, n)) => {
                if let Some(f) = &mut file {
                    f.write_all(&buf[..n]).map_err(file_error)?;
                }
                info.bytes_written += n as u64;
                let _ = free.send(buf);
            }
            Ok(Part::End(r)) => {
                r?;
                if expected.is_some_and(|n| n != info.bytes_written) {
                    return Err(ClientError::Transport("the download ended early".into()));
                }
                progress(&reached(&info));
                return Ok(info);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(ClientError::Transport("the download stopped".into()));
            }
        }
        if report || last.elapsed() >= PROGRESS_INTERVAL {
            last = Instant::now();
            if !progress(&reached(&info)) {
                return Ok(info);
            }
        }
    }
}

fn reached(info: &DownloadInfo) -> TransferProgress {
    TransferProgress {
        bytes_done: info.start + info.bytes_written,
        total_bytes: info.total_size,
        etag: info.etag.clone(),
    }
}

impl ApiClient {
    /// A client for one camera. Fails on an invalid [`ClientConfig`].
    pub fn new(config: ClientConfig) -> Result<Self, ClientError> {
        config.validate()?;
        let agent_config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .user_agent(concat!("dtt-core/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(config.connect_timeout))
            .timeout_per_read(Some(config.io_timeout))
            .timeout_per_write(Some(config.io_timeout))
            // Used only by calls with `Expect: 100-continue` (upload_update_chunk).
            .timeout_await_100(Some(config.io_timeout))
            .build();
        let agent = |bulk| {
            ureq::Agent::with_parts(
                agent_config.clone(),
                BoundConnector {
                    network_handle: config.network_handle,
                    closer: None,
                    bulk,
                },
                DefaultResolver::default(),
            )
        };
        let (downloads, agent) = (agent(true), agent(false));
        Ok(Self {
            base: format!("http://{}", config.authority()),
            config,
            agent,
            downloads,
            session: Mutex::new(Session::default()),
        })
    }

    /// The configuration.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    fn session(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Uses this key for signed calls (from storage, after pairing).
    pub fn set_credentials(&self, kid: &str, api_key: [u8; 32]) {
        let mut s = self.session();
        let mut signer = ClientSigner::new(kid, api_key);
        let now = unix_now();
        let time = s.offset_s.map(|o| (now + o).to_string());
        signer.observe(time.as_deref(), s.epoch.as_deref(), now);
        s.signer = Some(signer);
    }

    /// Forgets the key.
    pub fn clear_credentials(&self) {
        self.session().signer = None;
    }

    /// The key id in use, if any.
    pub fn key_id(&self) -> Option<String> {
        self.session()
            .signer
            .as_ref()
            .map(|s| s.key_id().to_owned())
    }

    /// Last camera epoch and `camera − phone` clock offset seen.
    pub fn camera_clock(&self) -> (Option<String>, Option<i64>) {
        let s = self.session();
        (s.epoch.clone(), s.offset_s)
    }

    fn observe(&self, dtt_time: Option<&str>, dtt_epoch: Option<&str>) {
        let now = unix_now();
        let mut s = self.session();
        if let Some(t) = dtt_time.and_then(|t| t.trim().parse::<i64>().ok()) {
            s.offset_s = Some(t - now);
        }
        if let Some(e) = dtt_epoch.filter(|e| crate::encoding::is_lower_hex(e, 16)) {
            s.epoch = Some(e.to_owned());
        }
        if let Some(signer) = s.signer.as_mut() {
            signer.observe(dtt_time, dtt_epoch, now);
        }
    }

    fn send_once(
        &self,
        agent: &ureq::Agent,
        r: &Req<'_>,
        auth: Option<&crate::auth::AuthHeaders>,
    ) -> Result<Response, ClientError> {
        let url = if r.query.is_empty() {
            format!("{}{}", self.base, r.path)
        } else {
            format!("{}{}?{}", self.base, r.path, r.query)
        };
        let mut b = http::Request::builder().method(r.method).uri(url);
        if !matches!(r.method, "GET" | "HEAD") {
            b = b.header(header::CSRF, "1");
        }
        if r.json {
            b = b.header("Content-Type", "application/json");
        } else if r.binary {
            b = b.header("Content-Type", "application/octet-stream");
        }
        for (k, v) in &r.headers {
            b = b.header(*k, v);
        }
        if let Some(a) = auth {
            for (k, v) in a.to_pairs() {
                b = b.header(k, v);
            }
        }
        let resp = if r.body.is_empty() && matches!(r.method, "GET" | "HEAD" | "DELETE") {
            agent.run(b.body(())?)?
        } else {
            agent.run(b.body(r.body)?)?
        };
        self.observe(
            header_str(&resp, header::TIME),
            header_str(&resp, header::EPOCH),
        );
        Ok(resp)
    }

    /// An unauthenticated call; statuses ≥ 400 become [`ClientError::Api`].
    fn open_call(&self, r: &Req<'_>) -> Result<Response, ClientError> {
        self.open_call_on(&self.agent, r)
    }

    /// [`Self::open_call`] through `agent`.
    fn open_call_on(&self, agent: &ureq::Agent, r: &Req<'_>) -> Result<Response, ClientError> {
        let resp = self.send_once(agent, r, None)?;
        if resp.status().as_u16() >= 400 {
            return Err(api_error(resp));
        }
        Ok(resp)
    }

    /// A signed call with the retry-once rule. Fetches `hello` first if no epoch is known.
    fn signed_call(&self, r: &Req<'_>) -> Result<Response, ClientError> {
        self.signed_call_on(&self.agent, r)
    }

    /// An agent of its own for one long-lived stream: same configuration and network binding,
    /// and every socket it opens is registered with `closer`.
    /// `bulk`: for a download ([`Gulps`]), not for live view, which needs each picture at once.
    fn stream_agent(&self, closer: &SocketCloser, bulk: bool) -> ureq::Agent {
        ureq::Agent::with_parts(
            self.agent.config().clone(),
            BoundConnector {
                network_handle: self.config.network_handle,
                closer: Some(closer.clone()),
                bulk,
            },
            DefaultResolver::default(),
        )
    }

    /// [`Self::signed_call`] through `agent`.
    fn signed_call_on(&self, agent: &ureq::Agent, r: &Req<'_>) -> Result<Response, ClientError> {
        if self.session().signer.is_none() {
            return Err(ClientError::NotPaired);
        }
        if self.session().epoch.is_none() {
            self.hello_on(agent)?;
        }
        // Sign with a snapshot of the signer, so the lock is not held over the network.
        let mut signer = {
            let s = self.session();
            let current = s.signer.as_ref().ok_or(ClientError::NotPaired)?;
            current.clone()
        };
        let result = signer.call_with_retry(
            r.method,
            &r.path,
            &r.query,
            r.body,
            unix_now,
            |h| -> Result<(ResponseMeta, Result<Response, ClientError>), ClientError> {
                let resp = self.send_once(agent, r, Some(h))?;
                let mut meta = ResponseMeta {
                    status: resp.status().as_u16(),
                    error_code: None,
                    dtt_time: header_str(&resp, header::TIME).map(str::to_owned),
                    dtt_epoch: header_str(&resp, header::EPOCH).map(str::to_owned),
                };
                if meta.status >= 400 {
                    let e = api_error(resp);
                    meta.error_code = e.api_code().map(str::to_owned);
                    return Ok((meta, Err(e)));
                }
                Ok((meta, Ok(resp)))
            },
        );
        result?.1
    }

    // ------------------------------------------------------------------ endpoints

    /// `GET /api/v1/hello` (open): camera id, epoch, time, pairing state, features.
    pub fn hello(&self) -> Result<Hello, ClientError> {
        self.hello_on(&self.agent)
    }

    /// [`Self::hello`] through `agent`.
    fn hello_on(&self, agent: &ureq::Agent) -> Result<Hello, ClientError> {
        read_json(self.open_call_on(agent, &Req::new("GET", api_path(&["hello"])))?)
    }

    /// Pairs with the 6-digit fallback code (§3.2): `hello`, `pair/start`, `pair/finish`,
    /// then opens and checks the bundle. The caller checks `bundle.bssid` against the CDM
    /// association, shows `check_code`, and calls [`Self::confirm_pairing`] until the camera's
    /// button approved it.
    pub fn pair(
        &self,
        code: &str,
        client_name: &str,
        client_kind: &str,
    ) -> Result<PairingResult, ClientError> {
        let password = PairingPassword::code(code)?;
        let hello = self.hello()?;
        self.pair_with(&password, &hello.camera_id, client_name, client_kind)
    }

    /// Pairs with a scanned QR code (UI-12, §3.2): parses the payload, checks that `hello`
    /// names the same `camera_id`, runs SPAKE2 with the QR code's secret, and checks that the
    /// bundle names the QR code's SSID and BSSID. Then as [`Self::pair`].
    pub fn pair_qr(
        &self,
        qr_payload: &str,
        client_name: &str,
        client_kind: &str,
    ) -> Result<PairingResult, ClientError> {
        let qr = PairingQr::parse(qr_payload.trim())
            .map_err(|e| ClientError::InvalidInput(e.to_string()))?;
        let hello = self.hello()?;
        if hello.camera_id != qr.camera_id {
            return Err(ClientError::Protocol(
                "this camera is not the one in the QR code".into(),
            ));
        }
        let password = PairingPassword::Secret(qr.secret.clone());
        let result = self.pair_with(&password, &qr.camera_id, client_name, client_kind)?;
        if !result.bundle.bssid_matches(&qr.bssid) || result.bundle.ssid != qr.ssid {
            return Err(ClientError::Pairing(PairingError::BundleInvalid(
                "the camera's Wi-Fi differs from its QR code",
            )));
        }
        Ok(result)
    }

    fn pair_with(
        &self,
        password: &PairingPassword,
        camera_id: &str,
        client_name: &str,
        client_kind: &str,
    ) -> Result<PairingResult, ClientError> {
        let client = PairingClient::start_with(password, camera_id, client_name)?;
        let mut r = Req::new("POST", api_path(&["pair", "start"]));
        let body = to_json(&types::PairStartRequest {
            client_name: client_name.to_owned(),
            client_kind: client_kind.to_owned(),
            msg_b: b64u(client.msg_b()),
            method: password.method().as_str().to_owned(),
        });
        r.body = &body;
        r.json = true;
        let start: types::PairStartResponse = read_json(self.open_call(&r)?)?;
        let bad = |what: &str| ClientError::Protocol(format!("pair/start: bad {what}"));
        let sid = unb64u(&start.session).ok_or_else(|| bad("session"))?;
        let msg_a = unb64u(&start.msg_a).ok_or_else(|| bad("msg_a"))?;
        let session = client.finish(&sid, &msg_a)?;

        let mut r = Req::new("POST", api_path(&["pair", "finish"]));
        let body = to_json(&types::PairFinishRequest {
            session: start.session,
            confirm: b64u(&session.confirm()),
        });
        r.body = &body;
        r.json = true;
        let fin: types::PairFinishResponse = read_json(self.open_call(&r)?)?;
        let sealed = unb64u(&fin.sealed).ok_or_else(|| bad("sealed"))?;
        Ok(session.open(&fin.kid, &sealed)?)
    }

    /// `POST /api/v1/pair/confirm`, signed with the new key. While the camera's button has not
    /// been pressed the answer is [`Confirmation::Pending`]: call again (about once a second)
    /// with a fresh signature. [`Confirmation::Approved`] means the key is active and the
    /// client keeps using it. A denial is the API error 403 `pairing_denied`, a timeout 409
    /// `approval_timeout`. Until approved, the previous credentials stay in use.
    pub fn confirm_pairing(&self, result: &PairingResult) -> Result<Confirmation, ClientError> {
        let previous = self.session().signer.take();
        self.set_credentials(&result.kid, *result.api_key);
        let r = self.signed_call(&Req::new("POST", api_path(&["pair", "confirm"])));
        let outcome = match r {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let v: Value = read_json(resp)?;
                match (status, v["state"].as_str()) {
                    (202, _) | (_, Some("pending")) => Ok(Confirmation::Pending {
                        expires_in_s: v["expires_in_s"].as_u64(),
                    }),
                    _ if v["ok"] == Value::Bool(true) => Ok(Confirmation::Approved),
                    _ => Err(ClientError::Protocol("pair/confirm: not ok".into())),
                }
            }
            Err(e) => Err(e),
        };
        if !matches!(outcome, Ok(Confirmation::Approved)) {
            self.session().signer = previous;
        }
        outcome
    }

    /// Calls [`Self::confirm_pairing`] every `poll` until the camera approves (Ok), denies or
    /// times out (the API error), or `limit` has passed (409 `approval_timeout`).
    pub fn await_approval(
        &self,
        result: &PairingResult,
        poll: Duration,
        limit: Duration,
    ) -> Result<(), ClientError> {
        let start = Instant::now();
        loop {
            if let Confirmation::Approved = self.confirm_pairing(result)? {
                return Ok(());
            }
            if start.elapsed() >= limit {
                return Err(ClientError::Api {
                    status: 409,
                    code: "approval_timeout".into(),
                    message: "the camera's button was not pressed in time".into(),
                    retry_after_s: None,
                });
            }
            std::thread::sleep(poll);
        }
    }

    /// `GET /api/v1/diagnostics?boots=N` (§19): the camera's diagnostics bundle, a ZIP archive
    /// redacted on the camera (docs/DIAGNOSTICS.md). At most 16 MiB.
    pub fn diagnostics(&self, boots: Option<u32>) -> Result<Vec<u8>, ClientError> {
        let mut r = Req::new("GET", api_path(&["diagnostics"]));
        if let Some(b) = boots {
            r.query = query_of(&[("boots", b.to_string())]);
        }
        let mut resp = self.signed_call(&r)?;
        Ok(resp
            .body_mut()
            .with_config()
            .limit(16 << 20)
            .read_to_vec()?)
    }

    /// `GET /api/v1/status`: the full state (same sections as the events snapshot).
    pub fn status(&self) -> Result<events::Status, ClientError> {
        read_json(self.signed_call(&Req::new("GET", api_path(&["status"])))?)
    }

    /// `GET /api/v1/still/{camera}?size=small|large`. With `if_none_match` (the last ETag),
    /// `Ok(None)` means the picture has not changed (304).
    pub fn still(
        &self,
        camera: Camera,
        large: bool,
        if_none_match: Option<&str>,
    ) -> Result<Option<Still>, ClientError> {
        let mut r = Req::new("GET", api_path(&["still", camera.api_name()]));
        r.query = query_of(&[("size", if large { "large" } else { "small" }.into())]);
        if let Some(tag) = if_none_match {
            r.headers.push(("If-None-Match", tag.to_owned()));
        }
        let mut resp = self.signed_call(&r)?;
        if resp.status().as_u16() == 304 {
            return Ok(None);
        }
        let etag = header_str(&resp, "ETag").map(str::to_owned);
        let captured_at = header_str(&resp, "Dtt-Captured-At").map(str::to_owned);
        let refresh_s = header_str(&resp, "Dtt-Refresh-S")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(3)
            .clamp(2, 5);
        let jpeg = resp
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()?;
        Ok(Some(Still {
            jpeg,
            etag,
            captured_at,
            refresh_s,
        }))
    }

    /// `GET /api/v1/files`.
    pub fn files(&self, q: &FilesQuery) -> Result<FilesPage, ClientError> {
        let mut pairs = Vec::new();
        if let Some(v) = &q.category {
            pairs.push(("category", v.clone()));
        }
        if let Some(v) = &q.camera {
            pairs.push(("camera", v.clone()));
        }
        if let Some(v) = q.limit {
            pairs.push(("limit", v.to_string()));
        }
        if let Some(v) = &q.cursor {
            pairs.push(("cursor", v.clone()));
        }
        let mut r = Req::new("GET", api_path(&["files"]));
        r.query = query_of(&pairs);
        read_json(self.signed_call(&r)?)
    }

    /// `GET /api/v1/media/{path}`, returning the response head and a body reader. `range` is
    /// `(start, inclusive end)`; to resume, pass the bytes already held as `start` and the
    /// earlier ETag as `if_range`. Status 200 then means the file changed and the whole file
    /// follows (start over); 206 means the range follows. The camera may pause up to 30 s
    /// mid-transfer (§8.4); reads tolerate that with the default `io_timeout`.
    pub fn open_download(
        &self,
        path: &str,
        range: Option<(u64, Option<u64>)>,
        if_range: Option<&str>,
    ) -> Result<Download, ClientError> {
        self.open_download_on(&self.downloads, path, range, if_range)
    }

    /// [`Self::open_download`] through `agent`.
    fn open_download_on(
        &self,
        agent: &ureq::Agent,
        path: &str,
        range: Option<(u64, Option<u64>)>,
        if_range: Option<&str>,
    ) -> Result<Download, ClientError> {
        let mut r = Req::new("GET", segments_path("media", path));
        if let Some((start, end)) = range {
            let end = end.map(|e| e.to_string()).unwrap_or_default();
            r.headers.push(("Range", format!("bytes={start}-{end}")));
            if let Some(tag) = if_range {
                r.headers.push(("If-Range", tag.to_owned()));
            }
        }
        let resp = self.signed_call_on(agent, &r)?;
        let status = resp.status().as_u16();
        let etag = header_str(&resp, "ETag").map(str::to_owned);
        let (start, total_size) = match status {
            206 => header_str(&resp, "Content-Range")
                .and_then(parse_content_range)
                .ok_or_else(|| ClientError::Protocol("206 without Content-Range".into()))?,
            _ => (0, resp.body().content_length()),
        };
        Ok(Download {
            status,
            start,
            total_size,
            etag,
            body: Box::new(resp.into_body().into_reader()),
        })
    }

    /// [`Self::open_download`] copied into `sink`.
    pub fn download(
        &self,
        path: &str,
        range: Option<(u64, Option<u64>)>,
        if_range: Option<&str>,
        sink: &mut dyn Write,
    ) -> Result<DownloadInfo, ClientError> {
        let mut d = self.open_download(path, range, if_range)?;
        let bytes_written = io::copy(&mut d.body, sink)?;
        Ok(d.info(bytes_written))
    }

    /// `POST /api/v1/moments`: mark this moment. `at` is camera time (default now).
    pub fn mark(
        &self,
        at: Option<i64>,
        pre_s: Option<u32>,
        post_s: Option<u32>,
    ) -> Result<MomentMarked, ClientError> {
        let mut body = Map::new();
        if let Some(v) = at {
            body.insert("at".into(), v.into());
        }
        if let Some(v) = pre_s {
            body.insert("pre_s".into(), v.into());
        }
        if let Some(v) = post_s {
            body.insert("post_s".into(), v.into());
        }
        let bytes = to_json(&body);
        let mut r = Req::new("POST", api_path(&["moments"]));
        r.body = &bytes;
        r.json = true;
        read_json(self.signed_call(&r)?)
    }

    /// `GET /api/v1/settings`.
    pub fn settings(&self) -> Result<Settings, ClientError> {
        read_json(self.signed_call(&Req::new("GET", api_path(&["settings"])))?)
    }

    /// `PATCH /api/v1/settings` (atomic). Returns `applied`: id → `live` or `restart`.
    pub fn patch_settings(
        &self,
        values: &Map<String, Value>,
    ) -> Result<Map<String, Value>, ClientError> {
        let bytes = to_json(&serde_json::json!({ "values": values }));
        let mut r = Req::new("PATCH", api_path(&["settings"]));
        r.body = &bytes;
        r.json = true;
        let v: Value = read_json(self.signed_call(&r)?)?;
        match v.get("applied") {
            Some(Value::Object(m)) => Ok(m.clone()),
            _ => Err(ClientError::Protocol("settings: no applied map".into())),
        }
    }

    /// Whether clips get the DTT OS logo ([`SETTING_WATERMARK`]). Cameras without the setting
    /// answer `None`.
    pub fn watermark_on(&self) -> Result<Option<bool>, ClientError> {
        let s = self.settings()?;
        Ok(s.values
            .get(SETTING_WATERMARK)
            .and_then(Value::as_str)
            .map(|v| v == "ON"))
    }

    /// Turns the DTT OS logo on clips on or off ([`SETTING_WATERMARK`]). Returns `applied`
    /// (`{"watermark": "restart"}`): it takes effect the next time the camera starts.
    pub fn set_watermark(&self, on: bool) -> Result<Map<String, Value>, ClientError> {
        let mut values = Map::new();
        values.insert(
            SETTING_WATERMARK.into(),
            if on { "ON" } else { "OFF" }.into(),
        );
        self.patch_settings(&values)
    }

    /// `PUT /api/v1/time`. Rotates the epoch; the response headers already carry it.
    pub fn set_time(
        &self,
        utc: &str,
        utc_offset_s: i64,
        source: &str,
    ) -> Result<TimeSet, ClientError> {
        self.set_time_in(utc, utc_offset_s, source, None)
    }

    /// `PUT /api/v1/time` with the phone's country (ISO 3166-1 alpha-2): the camera's
    /// anti-flicker follows its mains unless someone chose a value.
    pub fn set_time_in(
        &self,
        utc: &str,
        utc_offset_s: i64,
        source: &str,
        country: Option<&str>,
    ) -> Result<TimeSet, ClientError> {
        let mut body = serde_json::json!({
            "utc": utc, "utc_offset_s": utc_offset_s, "source": source
        });
        if let Some(c) = country {
            body["country"] = c.into();
        }
        let bytes = to_json(&body);
        let mut r = Req::new("PUT", api_path(&["time"]));
        r.body = &bytes;
        r.json = true;
        read_json(self.signed_call(&r)?)
    }

    /// A signed call to any `/api/v1` endpoint, for endpoints without a typed method:
    /// `segments` are the path segments after `/api/v1` (each percent-encoded here), `query`
    /// the query pairs (sent in canonical order) and `body` an optional JSON body. Statuses
    /// ≥ 400 are [`ClientError::Api`]; an empty body is `Value::Null`.
    pub fn call_json(
        &self,
        method: &str,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, ClientError> {
        let bytes = body.map(to_json).unwrap_or_default();
        let mut r = Req::new(method, api_path(segments));
        r.query = query_of(query);
        r.body = &bytes;
        r.json = body.is_some();
        let mut resp = self.signed_call(&r)?;
        let b = resp
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_vec()?;
        if b.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&b).map_err(|e| ClientError::Protocol(e.to_string()))
    }

    /// A signed JSON call; `body` is sent as JSON when given.
    fn json_call<T: DeserializeOwned>(
        &self,
        method: &str,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<T, ClientError> {
        let bytes = body.map(to_json).unwrap_or_default();
        let mut r = Req::new(method, api_path(segments));
        r.query = query_of(query);
        r.body = &bytes;
        r.json = body.is_some();
        read_json(self.signed_call(&r)?)
    }

    /// A signed call answered with `{"ok": true}`.
    fn ok_call(
        &self,
        method: &str,
        segments: &[&str],
        body: Option<&Value>,
    ) -> Result<(), ClientError> {
        self.ok_reply(method, segments, body).map(|_| ())
    }

    /// [`Self::ok_call`], with what else the answer says.
    fn ok_reply(
        &self,
        method: &str,
        segments: &[&str],
        body: Option<&Value>,
    ) -> Result<Value, ClientError> {
        let v: Value = self.json_call(method, segments, &[], body)?;
        if v["ok"] != Value::Bool(true) {
            return Err(ClientError::Protocol(format!(
                "{}: not ok",
                segments.join("/")
            )));
        }
        Ok(v)
    }

    // ------------------------------------------------------------ events history

    /// `GET /api/v1/events/history?after=&limit=` (§5.4), oldest first. Read it after a
    /// snapshot with `lost: true`; pass `next_cursor` as `after` for the next page.
    pub fn events_history(
        &self,
        after: Option<u64>,
        limit: Option<u32>,
    ) -> Result<HistoryPage, ClientError> {
        let mut q = Vec::new();
        if let Some(a) = after {
            q.push(("after", a.to_string()));
        }
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        let v: Value = self.json_call("GET", &["events", "history"], &q, None)?;
        let items = v["items"]
            .as_array()
            .ok_or_else(|| ClientError::Protocol("history: no items".into()))?
            .iter()
            .map(|item| {
                Ok(HistoryEntry {
                    time: item["time"].as_str().map(str::to_owned),
                    event: Event::deserialize(item)
                        .map_err(|e| ClientError::Protocol(format!("history: {e}")))?,
                })
            })
            .collect::<Result<Vec<_>, ClientError>>()?;
        let next_cursor = match &v["next_cursor"] {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        Ok(HistoryPage { items, next_cursor })
    }

    // -------------------------------------------------------------------- live

    /// `GET /api/v1/live/{camera}` (§7): starts live view and returns the stream of framed
    /// fMP4 messages (see [`LiveStream`] and `client::live_frames`). Errors before the stream
    /// starts are [`ClientError::Api`]: 503 `too_many_viewers` (`retry_after_s` 5), `heat`,
    /// `camera_unavailable`. Hold one stream at a time; close it when the view goes away.
    pub fn open_live(&self, camera: Camera) -> Result<LiveStream, ClientError> {
        let closer = SocketCloser::new();
        let agent = self.stream_agent(&closer, false);
        let r = Req::new("GET", api_path(&["live", camera.api_name()]));
        let resp = self.signed_call_on(&agent, &r)?;
        Ok(LiveStream {
            reader: LiveReader::new(Box::new(resp.into_body().into_reader())),
            closer,
        })
    }

    // ------------------------------------------------------------------- files

    /// `GET /api/v1/files/summary`: count and size per category and camera.
    pub fn files_summary(&self) -> Result<Vec<FolderSummary>, ClientError> {
        self.json_call("GET", &["files", "summary"], &[], None)
    }

    /// `GET /api/v1/thumb/{path}` (feature `thumbs`) for a recording path. `Ok(None)` means
    /// unchanged since `if_none_match` (304). 404 `no_thumbnail` (every Phase 1 clip): fall
    /// back to a frame of the low-resolution companion.
    pub fn thumbnail(
        &self,
        path: &str,
        if_none_match: Option<&str>,
    ) -> Result<Option<Thumbnail>, ClientError> {
        let mut r = Req::new("GET", segments_path("thumb", path));
        if let Some(tag) = if_none_match {
            r.headers.push(("If-None-Match", tag.to_owned()));
        }
        let mut resp = self.signed_call(&r)?;
        if resp.status().as_u16() == 304 {
            return Ok(None);
        }
        let etag = header_str(&resp, "ETag").map(str::to_owned);
        let jpeg = resp
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()?;
        Ok(Some(Thumbnail { jpeg, etag }))
    }

    /// `POST /api/v1/files/delete` (§8.5): recordings by `paths` and whole clips by `ids` (at
    /// most 500 entries). Per-entry failures are in `failed`: `file_in_use` (open, or modified
    /// less than 90 s ago while recording), `protected` (Event, marked or hashed clips without
    /// `include_protected`), `not_found`, `invalid_value` (companions, other paths).
    pub fn delete_files(
        &self,
        paths: &[String],
        ids: &[String],
        include_protected: bool,
    ) -> Result<DeleteResult, ClientError> {
        let body = serde_json::json!({
            "paths": paths, "ids": ids, "include_protected": include_protected
        });
        self.json_call("POST", &["files", "delete"], &[], Some(&body))
    }

    /// [`Self::open_download`] copied into `sink`, reporting progress. `progress` is called
    /// once after the response head (with the ETag to keep for a resume), then at most every
    /// [`PROGRESS_INTERVAL`], and once at the end. Returning `false` stops the transfer; the
    /// outcome then has `cancelled` set. Transport errors after some bytes leave them in
    /// `sink`: resume with `Range` + `If-Range`.
    pub fn download_with_progress(
        &self,
        path: &str,
        range: Option<(u64, Option<u64>)>,
        if_range: Option<&str>,
        sink: &mut dyn Write,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<DownloadOutcome, ClientError> {
        let mut d = self.open_download(path, range, if_range)?;
        copy_with_progress(&mut d, sink, progress)
    }

    /// Downloads `path` into the file `dest`, with progress (see
    /// [`Self::download_with_progress`]). With `resume` and a non-empty `dest`, asks for the
    /// rest (`Range: bytes=<len>-`) with `If-Range: if_range` (the ETag from an earlier
    /// attempt): 206 appends, 200 (the file changed) rewrites `dest` from the start. If `dest`
    /// already holds the whole file (416 with a matching ETag), nothing is transferred.
    pub fn download_file(
        &self,
        path: &str,
        dest: &Path,
        resume: bool,
        if_range: Option<&str>,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<DownloadOutcome, ClientError> {
        let have = if resume {
            std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        let range = (have > 0).then_some((have, None));
        let mut d = match self.open_download(path, range, if_range) {
            Err(e @ ClientError::Api { status: 416, .. }) => {
                let Some(info) = self.already_complete(path, have, if_range)? else {
                    return Err(e);
                };
                progress(&TransferProgress {
                    bytes_done: have,
                    total_bytes: info.total_size,
                    etag: info.etag.clone(),
                });
                return Ok(DownloadOutcome {
                    info,
                    cancelled: false,
                });
            }
            r => r?,
        };
        let mut file: File = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dest)?;
        if d.status == 206 {
            file.set_len(d.start)?;
            file.seek(SeekFrom::Start(d.start))?;
        } else {
            file.set_len(0)?;
        }
        let out = copy_with_progress(&mut d, &mut file, progress);
        file.sync_all()?;
        out
    }

    /// Downloads the bytes `start..=end` of `path` (to the end of the file without `end`) into
    /// `dest`, each at its own offset. `dest` is created if it is missing, never shortened and
    /// not synced, so parts can be fetched in any order, also at the same time into one file.
    ///
    /// `if_range` is the `ETag` the other parts have ([`ClipIndex::etag`]). When the file is no
    /// longer that one, or the camera sends all of it instead of the part, the error is `Api`
    /// 412 `file_changed`; nothing is written then, nor on any other error of the camera's.
    /// [`ClientError::File`] is about `dest`: trying again helps only once the phone has room.
    ///
    /// `progress` is called about every [`PROGRESS_INTERVAL`] from the start, also while nothing
    /// arrives, once after the response head and once at the end. `bytes_done` is the offset
    /// reached (`start` at first); `total_bytes` and `etag` are `None` until the head is there.
    /// Returning `false` ends the download at once, also when the link has stalled (only a
    /// connection still being made is waited for): the connection is closed, which frees its
    /// place on the camera (§8.4), and the result has the bytes written so far. Each call has a
    /// connection of its own.
    pub fn download_range_to_file(
        &self,
        path: &str,
        dest: &Path,
        start: u64,
        end: Option<u64>,
        if_range: Option<&str>,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<DownloadInfo, ClientError> {
        if end.is_some_and(|e| e < start) {
            return Err(ClientError::InvalidInput("range".into()));
        }
        let closer = SocketCloser::new();
        let agent = self.stream_agent(&closer, true);
        let (parts_tx, parts) = mpsc::sync_channel(RANGE_BUFFERS);
        let (free_tx, free) = mpsc::channel();
        for _ in 0..RANGE_BUFFERS {
            let _ = free_tx.send(vec![0u8; DOWNLOAD_BUFFER]);
        }
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("dtt-download".into())
                .spawn_scoped(scope, move || {
                    let r = self
                        .open_download_on(&agent, path, Some((start, end)), if_range)
                        .and_then(|d| receive_parts(d, &parts_tx, &free));
                    let _ = parts_tx.send(Part::End(r));
                })?;
            let wanted = RangeWanted {
                start,
                end,
                if_range,
            };
            let r = write_parts(parts, free_tx, dest, &wanted, progress);
            // Wakes the thread if it still waits for the camera; the scope ends with it.
            closer.close();
            r
        })
    }

    /// `GET /api/v1/index/{path}` (§8.8, feature `clip_index`): where the fragments of a
    /// recording are. Errors: 422 `not_fragmented` (a clip of the stock recorder, or none
    /// finished yet), 503 `sd_busy`, 404 `not_found`.
    pub fn clip_index(&self, path: &str) -> Result<ClipIndex, ClientError> {
        read_json(self.signed_call(&Req::new("GET", segments_path("index", path)))?)
    }

    /// After a 416 on resume: `HEAD` the file; complete when the size equals `have` and the
    /// ETag still matches.
    fn already_complete(
        &self,
        path: &str,
        have: u64,
        if_range: Option<&str>,
    ) -> Result<Option<DownloadInfo>, ClientError> {
        let (Some(tag), true) = (if_range, have > 0) else {
            return Ok(None);
        };
        let resp = self.signed_call(&Req::new("HEAD", segments_path("media", path)))?;
        let size = header_str(&resp, "Content-Length").and_then(|v| v.trim().parse::<u64>().ok());
        let etag = header_str(&resp, "ETag").map(str::to_owned);
        if size != Some(have) || etag.as_deref() != Some(tag) {
            return Ok(None);
        }
        Ok(Some(DownloadInfo {
            status: 206,
            bytes_written: 0,
            start: have,
            total_size: Some(have),
            etag,
        }))
    }

    // --------------------------------------------------------------------- GPS

    /// `GET /api/v1/gps`: the GPS logs, newest first.
    pub fn gps_logs(&self) -> Result<Vec<GpsLogInfo>, ClientError> {
        self.json_call("GET", &["gps"], &[], None)
    }

    /// `GET /api/v1/gps/{name}/points?max=` (default 5000, at most 20 000): the camera's
    /// parse with the v1 line rules, evenly downsampled. `aux` and `clip` are not sent: use
    /// [`Self::gps_log`] for every column.
    pub fn gps_points(&self, name: &str, max: Option<u32>) -> Result<Vec<GpsPoint>, ClientError> {
        let q: Vec<(&str, String)> = max.map(|m| ("max", m.to_string())).into_iter().collect();
        let pts: Vec<types::GpsPointJson> =
            self.json_call("GET", &["gps", name, "points"], &q, None)?;
        Ok(pts
            .into_iter()
            .map(|p| GpsPoint {
                t: p.t,
                lat: p.lat,
                lon: p.lon,
                speed: p.speed,
                heading: p.heading,
                aux: Vec::new(),
                clip: None,
            })
            .collect())
    }

    /// Downloads the raw log `GET /api/v1/media/{name}` and parses every fix on the phone with
    /// the v1 line rules ([`media::parse_gps_log`]): full resolution, all columns. This is
    /// what Trips uses (PLAN §7: trips are computed on the phone).
    pub fn gps_log(&self, name: &str) -> Result<Vec<GpsPoint>, ClientError> {
        if !media::is_gps_log_name(name) {
            return Err(ClientError::InvalidInput("not a GPS log name".into()));
        }
        let mut resp = self.signed_call(&Req::new("GET", api_path(&["media", name])))?;
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(256 * 1024 * 1024)
            .read_to_vec()?;
        Ok(media::parse_gps_log(&String::from_utf8_lossy(&bytes)))
    }

    // ------------------------------------------------------------ UI-8 features

    /// `GET /api/v1/moments`: marked moments, newest first.
    pub fn moments(&self) -> Result<Vec<Moment>, ClientError> {
        self.json_call("GET", &["moments"], &[], None)
    }

    /// `POST /api/v1/files/not-event` (§9.2): moves `EV`/`MK` clips back to `Normal`; they lose
    /// protection and their manifests.
    pub fn not_event(&self, ids: &[String]) -> Result<NotEventResult, ClientError> {
        let body = serde_json::json!({ "ids": ids });
        self.json_call("POST", &["files", "not-event"], &[], Some(&body))
    }

    /// `GET /api/v1/manifest/{path}` (§9.3) for a recording path: the signed incident
    /// manifest, decoded. 404 `not_hashed` when there is none.
    pub fn manifest(&self, path: &str) -> Result<IncidentManifest, ClientError> {
        let v: Value =
            read_json(self.signed_call(&Req::new("GET", segments_path("manifest", path)))?)?;
        let field = |n: &str| {
            v[n].as_str()
                .ok_or_else(|| ClientError::Protocol(format!("manifest: no {n}")))
        };
        let bad = |n: &str| ClientError::Protocol(format!("manifest: bad {n}"));
        Ok(IncidentManifest {
            manifest: unb64u(field("manifest")?).ok_or_else(|| bad("manifest"))?,
            signature: unb64u(field("signature")?).ok_or_else(|| bad("signature"))?,
            device_key_id: field("device_key_id")?.to_owned(),
        })
    }

    // ----------------------------------------------------------------- actions

    /// `POST /api/v1/actions/{name}` (§10.2). `format_sd` and `factory_reset` need `confirm`
    /// (sent as `{"confirm": "<name>"}`), otherwise 409 `confirm_required`.
    pub fn action(&self, action: CameraAction, confirm: bool) -> Result<ActionResult, ClientError> {
        let name = action.api_name();
        let body = if confirm {
            serde_json::json!({ "confirm": name })
        } else {
            serde_json::json!({})
        };
        let v = self.ok_reply("POST", &["actions", name], Some(&body))?;
        serde_json::from_value(v).map_err(|e| ClientError::Protocol(format!("{name}: {e}")))
    }

    // ----------------------------------------------------------------- network

    /// `GET /api/v1/network` (feature `network`).
    pub fn network(&self) -> Result<NetworkInfo, ClientError> {
        self.json_call("GET", &["network"], &[], None)
    }

    /// `PUT /api/v1/network/home`: stores home Wi-Fi (the passphrase is write-only).
    pub fn set_home_wifi(&self, ssid: &str, passphrase: &str) -> Result<(), ClientError> {
        let body = serde_json::json!({ "ssid": ssid, "passphrase": passphrase });
        self.ok_call("PUT", &["network", "home"], Some(&body))
    }

    /// `DELETE /api/v1/network/home`.
    pub fn forget_home_wifi(&self) -> Result<(), ClientError> {
        self.ok_call("DELETE", &["network", "home"], None)
    }

    /// `POST /api/v1/network/hotspot/rotate` (hotspot only): a new hotspot passphrase. Store it;
    /// paired phones that are not connected now must pair again.
    pub fn rotate_hotspot_passphrase(&self) -> Result<HotspotRotation, ClientError> {
        self.json_call("POST", &["network", "hotspot", "rotate"], &[], None)
    }

    // ----------------------------------------------------------------- clients

    /// `GET /api/v1/clients`: paired phones and browser sessions.
    pub fn clients(&self) -> Result<Vec<ClientInfo>, ClientError> {
        self.json_call("GET", &["clients"], &[], None)
    }

    /// `DELETE /api/v1/clients/{kid}` (§3.5): revokes a key or session. Its events socket
    /// closes with 4002, its live streams and downloads end.
    pub fn revoke_client(&self, kid: &str) -> Result<(), ClientError> {
        self.ok_call("DELETE", &["clients", kid], None)
    }

    /// Unpairs this phone: revokes its own key on the camera, then forgets it. A key the
    /// camera no longer knows (401 `unknown_key`, 404) counts as unpaired. On any other error
    /// the credentials are kept, so the call can be retried.
    pub fn unpair(&self) -> Result<(), ClientError> {
        let kid = self.key_id().ok_or(ClientError::NotPaired)?;
        match self.revoke_client(&kid) {
            Ok(()) => {}
            Err(ClientError::Api {
                status: 401, code, ..
            }) if code == "unknown_key" => {}
            Err(ClientError::Api { status: 404, .. }) => {}
            Err(e) => return Err(e),
        }
        self.clear_credentials();
        Ok(())
    }

    // ----------------------------------------------------------------- updates

    /// `GET /api/v1/update` (§11).
    pub fn update_status(&self) -> Result<UpdateStatus, ClientError> {
        self.json_call("GET", &["update"], &[], None)
    }

    /// `GET /api/v1/update/package/{sha256}`: how much of that upload the camera holds;
    /// `None` when it has none (404).
    pub fn update_upload_progress(
        &self,
        sha256: &str,
    ) -> Result<Option<UploadProgress>, ClientError> {
        match self.json_call("GET", &["update", "package", sha256], &[], None) {
            Ok(p) => Ok(Some(p)),
            Err(ClientError::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `PUT /api/v1/update/package/{sha256}?offset=&size=`: one chunk (at most 4 MiB), signed
    /// with its own body hash. `size` (the package size) is required with offset 0. Returns
    /// the bytes the camera now holds. A wrong offset is 409 `upload_offset_mismatch`.
    pub fn upload_update_chunk(
        &self,
        sha256: &str,
        offset: u64,
        size: Option<u64>,
        chunk: &[u8],
    ) -> Result<u64, ClientError> {
        self.upload_package_chunk(sha256, offset, size, chunk, false)
    }

    fn upload_package_chunk(
        &self,
        sha256: &str,
        offset: u64,
        size: Option<u64>,
        chunk: &[u8],
        addon: bool,
    ) -> Result<u64, ClientError> {
        if !is_lower_hex(sha256, 64) {
            return Err(ClientError::InvalidInput(
                "sha256 must be 64 lowercase hex".into(),
            ));
        }
        if chunk.len() > UPDATE_CHUNK_BYTES {
            return Err(ClientError::InvalidInput("chunk over 4 MiB".into()));
        }
        let mut q = vec![("offset", offset.to_string())];
        if let Some(s) = size {
            q.push(("size", s.to_string()));
        }
        if addon {
            q.push(("addon", "1".into()));
        }
        let mut r = Req::new("PUT", api_path(&["update", "package", sha256]));
        r.query = query_of(&q);
        r.body = chunk;
        r.binary = true;
        // The camera refuses a chunk (`busy`) without reading it and closes the connection. A
        // client still sending 4 MiB would see a broken pipe instead of the answer, so the body
        // waits until the camera asks for it.
        r.headers.push(("Expect", "100-continue".into()));
        let v: Value = read_json(self.signed_call(&r)?)?;
        v["received_bytes"]
            .as_u64()
            .ok_or_else(|| ClientError::Protocol("upload: no received_bytes".into()))
    }

    /// Uploads the package file at `path`, resuming where the camera left off: hashes it,
    /// asks for the upload's progress, then sends 4 MiB chunks. `progress` is called before
    /// the first chunk and after each one; returning `false` stops (upload again to resume).
    /// A `busy` camera (an earlier chunk still being written after a lost link, or the updater
    /// at work) is asked again every 2 s for up to 45 s, and `progress` is called each time.
    /// When the last chunk lands the camera verifies the package: poll
    /// [`Self::update_status`] or watch `update` events for `verified`, then
    /// [`Self::install_update`].
    pub fn upload_update_file(
        &self,
        path: &Path,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<UpdateUploadOutcome, ClientError> {
        self.upload_update_file_within(path, UPDATE_BUSY_WAIT, progress)
    }

    /// [`Self::upload_update_file`] for an add-on's package (`?addon=1`), which a camera takes
    /// even when it cannot install updates over Wi-Fi.
    pub fn upload_addon_file(
        &self,
        path: &Path,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<UpdateUploadOutcome, ClientError> {
        self.upload_package_file(path, UPDATE_BUSY_WAIT, true, progress)
    }

    /// [`Self::upload_update_file`] with another limit for a `busy` camera (tests).
    #[doc(hidden)]
    pub fn upload_update_file_within(
        &self,
        path: &Path,
        busy_wait: Duration,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<UpdateUploadOutcome, ClientError> {
        self.upload_package_file(path, busy_wait, false, progress)
    }

    fn upload_package_file(
        &self,
        path: &Path,
        busy_wait: Duration,
        addon: bool,
        progress: &mut dyn FnMut(&TransferProgress) -> bool,
    ) -> Result<UpdateUploadOutcome, ClientError> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        if size == 0 {
            return Err(ClientError::InvalidInput("empty package".into()));
        }
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf)? {
                0 => break,
                n => h.update(&buf[..n]),
            }
        }
        let sha = hex(&h.finalize());
        let resume_at = |p: Option<UploadProgress>| match p {
            Some(p) if p.size_bytes == size && p.received_bytes <= size => p.received_bytes,
            _ => 0,
        };
        let mut offset = resume_at(self.update_upload_progress(&sha)?);
        let outcome = |received, cancelled| UpdateUploadOutcome {
            sha256: sha.clone(),
            received_bytes: received,
            size_bytes: size,
            cancelled,
        };
        let report = |done| TransferProgress {
            bytes_done: done,
            total_bytes: Some(size),
            etag: None,
        };
        if !progress(&report(offset)) {
            return Ok(outcome(offset, true));
        }
        let mut chunk = vec![0u8; UPDATE_CHUNK_BYTES];
        let mut resyncs = 0;
        let mut busy_since: Option<Instant> = None;
        while offset < size {
            let n = (size - offset).min(UPDATE_CHUNK_BYTES as u64) as usize;
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut chunk[..n])?;
            let first = (offset == 0).then_some(size);
            match self.upload_package_chunk(&sha, offset, first, &chunk[..n], addon) {
                Ok(received) => {
                    offset = received;
                    busy_since = None;
                }
                Err(ClientError::Api {
                    status: 409, code, ..
                }) if code == "upload_offset_mismatch" && resyncs < 3 => {
                    resyncs += 1;
                    offset = resume_at(self.update_upload_progress(&sha)?);
                    continue;
                }
                Err(ClientError::Api {
                    status: 409, code, ..
                }) if code == "busy"
                    && busy_since.get_or_insert_with(Instant::now).elapsed() < busy_wait =>
                {
                    std::thread::sleep(UPDATE_BUSY_POLL.min(busy_wait));
                    // The camera cuts a chunk it gave up, so what it holds may have changed.
                    offset = resume_at(self.update_upload_progress(&sha)?);
                }
                Err(e) => return Err(e),
            }
            if !progress(&report(offset)) && offset < size {
                return Ok(outcome(offset, true));
            }
        }
        Ok(outcome(offset, false))
    }

    /// `DELETE /api/v1/update/package/{sha256}`: drops a partial or staged package.
    pub fn cancel_update(&self, sha256: &str) -> Result<(), ClientError> {
        self.ok_call("DELETE", &["update", "package", sha256], None)
    }

    /// `POST /api/v1/update/install` → 202; progress arrives as `update` events and in
    /// [`Self::update_status`]. 409 `busy` while an event clip is being written.
    pub fn install_update(&self, sha256: &str) -> Result<(), ClientError> {
        let body = serde_json::json!({ "sha256": sha256 });
        self.ok_call("POST", &["update", "install"], Some(&body))
    }

    // ------------------------------------------------------------------- voice

    /// `GET /api/v1/voice` (§10.6, feature `voice`): the active and built-in voice packs.
    pub fn voice_status(&self) -> Result<VoiceStatus, ClientError> {
        self.json_call("GET", &["voice"], &[], None)
    }

    /// `PUT /api/v1/voice/pack`: makes `pack` (a `DTTVOX01` file, at most
    /// [`crate::voicepack::MAX_PACK_BYTES`]) the camera's voice, signed with its body hash.
    /// The camera checks it in full first: 400 `bad_voice_pack` (the reason is in the
    /// message), 413 `too_large`. Installing the active pack again changes nothing.
    pub fn voice_install(&self, pack: &[u8]) -> Result<VoiceStatus, ClientError> {
        if pack.len() > crate::voicepack::MAX_PACK_BYTES {
            return Err(ClientError::InvalidInput(format!(
                "voice pack over {} bytes",
                crate::voicepack::MAX_PACK_BYTES
            )));
        }
        let mut r = Req::new("PUT", api_path(&["voice", "pack"]));
        r.body = pack;
        r.binary = true;
        read_json(self.signed_call(&r)?)
    }

    /// `DELETE /api/v1/voice/pack`: the built-in pack speaks again.
    pub fn voice_reset(&self) -> Result<VoiceStatus, ClientError> {
        self.json_call("DELETE", &["voice", "pack"], &[], None)
    }

    // ----------------------------------------------------------- start picture

    /// `GET /api/v1/start-picture` (§10.7, feature `start_picture`).
    pub fn start_picture(&self) -> Result<StartPicture, ClientError> {
        self.json_call("GET", &["start-picture"], &[], None)
    }

    /// `PUT /api/v1/start-picture`: the picture the camera shows while it starts, ready to
    /// draw (CONTRACTS "Start picture"). 400 `bad_picture` when it is not exactly that.
    pub fn start_picture_set(&self, file: &[u8]) -> Result<StartPicture, ClientError> {
        let mut r = Req::new("PUT", api_path(&["start-picture"]));
        r.body = file;
        r.binary = true;
        read_json(self.signed_call(&r)?)
    }

    /// `DELETE /api/v1/start-picture`: the DTT OS start screen again.
    pub fn start_picture_reset(&self) -> Result<StartPicture, ClientError> {
        self.json_call("DELETE", &["start-picture"], &[], None)
    }

    // --------------------------------------------------------- screen language

    /// `GET /api/v1/screen/language` (§10.8, feature `screen_language`): the language pack of
    /// the camera's own screen.
    pub fn screen_language(&self) -> Result<ScreenLanguage, ClientError> {
        self.json_call("GET", &["screen", "language"], &[], None)
    }

    /// `PUT /api/v1/screen/language`: replaces the pack (CONTRACTS "Language packs"). 400
    /// `bad_language_pack`, 409 `language_pack_version` when it is for other firmware.
    pub fn screen_language_set(&self, pack: &[u8]) -> Result<ScreenLanguage, ClientError> {
        let mut r = Req::new("PUT", api_path(&["screen", "language"]));
        r.body = pack;
        r.binary = true;
        read_json(self.signed_call(&r)?)
    }

    // --------------------------------------------------------------- speedcams

    /// `GET /api/v1/speedcams` (feature `speedcams`): the speed-camera list the camera holds,
    /// or `None` when it has none (404).
    pub fn speedcams_status(&self) -> Result<Option<SpeedcamStatus>, ClientError> {
        match self.json_call("GET", &["speedcams"], &[], None) {
            Ok(s) => Ok(Some(s)),
            Err(ClientError::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `PUT /api/v1/speedcams`: replaces the camera's list with `doc`, a gzipped
    /// `dtt-speedcams` v1 document (`Content-Type: application/gzip`, at most
    /// [`SPEEDCAMS_MAX_BYTES`]), signed with its body hash. Returns what the camera then holds:
    /// the reply when it is the `GET` document, else a `GET` after it.
    pub fn speedcams_put(&self, doc: &[u8]) -> Result<SpeedcamStatus, ClientError> {
        if doc.len() > SPEEDCAMS_MAX_BYTES {
            return Err(ClientError::InvalidInput(format!(
                "speed-camera list over {SPEEDCAMS_MAX_BYTES} bytes"
            )));
        }
        if !doc.starts_with(&[0x1f, 0x8b]) {
            return Err(ClientError::InvalidInput(
                "speed-camera list is not gzipped".into(),
            ));
        }
        let mut r = Req::new("PUT", api_path(&["speedcams"]));
        r.body = doc;
        r.headers.push(("Content-Type", "application/gzip".into()));
        let reply: Value = read_json(self.signed_call(&r)?)?;
        match serde_json::from_value::<SpeedcamStatus>(reply) {
            Ok(s) => Ok(s),
            Err(_) => self
                .speedcams_status()?
                .ok_or_else(|| ClientError::Protocol("speedcams: no list after PUT".into())),
        }
    }

    /// `GET /api/v1/speedcams/voice`: the pack speed-camera alerts are spoken from.
    pub fn speedcams_voice_status(&self) -> Result<SpeedcamVoiceStatus, ClientError> {
        self.json_call("GET", &["speedcams", "voice"], &[], None)
    }

    /// `PUT /api/v1/speedcams/voice`: installs `pack` (a `DTTVOX01` file, at most
    /// [`crate::voicepack::MAX_PACK_BYTES`]) as the alert voice, signed with its body hash.
    /// 400 `bad_voice_pack` (reason in the message), 413 `too_large`.
    pub fn speedcams_voice_install(&self, pack: &[u8]) -> Result<SpeedcamVoiceStatus, ClientError> {
        if pack.len() > crate::voicepack::MAX_PACK_BYTES {
            return Err(ClientError::InvalidInput(format!(
                "voice pack over {} bytes",
                crate::voicepack::MAX_PACK_BYTES
            )));
        }
        let mut r = Req::new("PUT", api_path(&["speedcams", "voice"]));
        r.body = pack;
        r.binary = true;
        read_json(self.signed_call(&r)?)
    }

    fn socket_addr(&self) -> Result<SocketAddr, ClientError> {
        if let Ok(ip) = self.config.host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, self.config.port));
        }
        (self.config.host.as_str(), self.config.port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| ClientError::Transport("host did not resolve".into()))
    }

    /// Opens `GET /api/v1/events` (signed, subprotocol `dtt-events.v1`), resuming from
    /// `cursor` when it has seen a snapshot. Reads time out after 40 s without a message
    /// ([`events::LIVENESS_TIMEOUT`]); reconnect with [`events::reconnect_delay`].
    pub fn open_events(&self, cursor: Option<&ResumeCursor>) -> Result<EventSocket, ClientError> {
        self.open_events_with(cursor, false)
    }

    /// [`Self::open_events`]; with `performance`, the socket also carries the live
    /// `performance` frames (API.md §17.2; read them with [`Message::performance`]).
    pub fn open_events_with(
        &self,
        cursor: Option<&ResumeCursor>,
        performance: bool,
    ) -> Result<EventSocket, ClientError> {
        if self.session().signer.is_none() {
            return Err(ClientError::NotPaired);
        }
        if self.session().epoch.is_none() {
            self.hello()?;
        }
        let path = api_path(&["events"]);
        let mut parts: Vec<String> = cursor
            .and_then(ResumeCursor::query)
            .map(|q| q.split('&').map(str::to_owned).collect())
            .unwrap_or_default();
        if performance {
            parts.push("performance=1".into());
        }
        parts.sort();
        let query = parts.join("&");
        let addr = self.socket_addr()?;
        let mut signer = {
            let s = self.session();
            s.signer.as_ref().ok_or(ClientError::NotPaired)?.clone()
        };
        let url = if query.is_empty() {
            format!("ws://{}{path}", self.config.authority())
        } else {
            format!("ws://{}{path}?{query}", self.config.authority())
        };
        let closer = SocketCloser::new();
        let result = signer.call_with_retry("GET", &path, &query, b"", unix_now, |h| {
            let stream = net::connect(
                addr,
                Some(self.config.connect_timeout),
                self.config.network_handle,
                None,
            )?;
            closer.register(&stream)?;
            stream.set_read_timeout(Some(self.config.io_timeout))?;
            stream.set_write_timeout(Some(self.config.io_timeout))?;
            let mut req = url
                .as_str()
                .into_client_request()
                .map_err(|e| ClientError::InvalidInput(e.to_string()))?;
            let hdrs = req.headers_mut();
            let mut put = |k: &'static str, v: &str| {
                let v = http::HeaderValue::from_str(v)
                    .map_err(|e| ClientError::InvalidInput(e.to_string()))?;
                hdrs.insert(k, v);
                Ok::<_, ClientError>(())
            };
            put("Sec-WebSocket-Protocol", events::SUBPROTOCOL)?;
            for (k, v) in h.to_pairs() {
                put(k, &v)?;
            }
            match tungstenite::client::client_with_config(req, stream, None) {
                Ok((mut ws, resp)) => {
                    let get = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok());
                    let meta = ResponseMeta {
                        status: 101,
                        error_code: None,
                        dtt_time: get(header::TIME).map(str::to_owned),
                        dtt_epoch: get(header::EPOCH).map(str::to_owned),
                    };
                    if get("Sec-WebSocket-Protocol") != Some(events::SUBPROTOCOL) {
                        let _ = ws.close(None);
                        return Err(ClientError::Protocol("subprotocol not accepted".into()));
                    }
                    // Liveness: the camera sends something at least every 15 s.
                    ws.get_mut()
                        .set_read_timeout(Some(events::LIVENESS_TIMEOUT))?;
                    Ok((meta, Ok(ws)))
                }
                Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp))) => {
                    let get = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok());
                    let status = resp.status().as_u16();
                    let body: Value = resp
                        .body()
                        .as_deref()
                        .and_then(|b| serde_json::from_slice(b).ok())
                        .unwrap_or(Value::Null);
                    let code = body["error"]["code"].as_str().map(str::to_owned);
                    let meta = ResponseMeta {
                        status,
                        error_code: code.clone(),
                        dtt_time: get(header::TIME).map(str::to_owned),
                        dtt_epoch: get(header::EPOCH).map(str::to_owned),
                    };
                    let err = ClientError::Api {
                        status,
                        code: code.unwrap_or_else(|| format!("http_{status}")),
                        message: body["error"]["message"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        retry_after_s: body["error"]["retry_after_s"].as_u64(),
                    };
                    Ok((meta, Err(err)))
                }
                Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Io(e))) => {
                    Err(e.into())
                }
                Err(e) => Err(ClientError::Transport(e.to_string())),
            }
        });
        let (meta, ws) = result?;
        self.observe(meta.dtt_time.as_deref(), meta.dtt_epoch.as_deref());
        Ok(EventSocket { ws: ws?, closer })
    }
}

/// An open media download: response head and body.
pub struct Download {
    /// 200 or 206.
    pub status: u16,
    /// First byte of the body in the file.
    pub start: u64,
    /// Total file size, if known.
    pub total_size: Option<u64>,
    /// ETag of a closed file.
    pub etag: Option<String>,
    /// The body.
    pub body: Box<dyn io::Read + Send>,
}

impl fmt::Debug for Download {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Download")
            .field("status", &self.status)
            .field("start", &self.start)
            .field("total_size", &self.total_size)
            .field("etag", &self.etag)
            .finish_non_exhaustive()
    }
}

impl Download {
    /// The summary after `bytes_written` bytes of the body were stored.
    pub fn info(&self, bytes_written: u64) -> DownloadInfo {
        DownloadInfo {
            status: self.status,
            bytes_written,
            start: self.start,
            total_size: self.total_size,
            etag: self.etag.clone(),
        }
    }
}

/// An open events WebSocket.
///
/// [`Self::next_message`] blocks for up to 40 s. To end the socket from another thread while a
/// read is blocked, use [`Self::closer`]: [`SocketCloser::close`] shuts the TCP connection down,
/// the blocked read returns at once with [`ClientError::Closed`] (code 1000), and so does every
/// later read. [`Self::close`] is the polite variant for the reading thread itself (it sends a
/// close frame first).
pub struct EventSocket {
    ws: tungstenite::WebSocket<TcpStream>,
    closer: SocketCloser,
}

impl fmt::Debug for EventSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventSocket").finish_non_exhaustive()
    }
}

/// Close code reported after the client closed the socket itself.
pub const CLIENT_CLOSE_CODE: u16 = 1000;

fn closed_by_client() -> ClientError {
    ClientError::Closed {
        code: CLIENT_CLOSE_CODE,
        reason: "closed by the client".into(),
    }
}

impl EventSocket {
    /// Blocks for the next message. Control frames are handled internally. A close frame is
    /// [`ClientError::Closed`]; 40 s of silence is [`ClientError::Timeout`]. After either,
    /// reconnect with [`ApiClient::open_events`] and the cursor. After [`Self::close`] or
    /// [`SocketCloser::close`]: `Closed` with code 1000.
    pub fn next_message(&mut self) -> Result<Message, ClientError> {
        if self.closer.is_closed() {
            return Err(closed_by_client());
        }
        loop {
            let r = self.ws.read();
            if r.is_err() && self.closer.is_closed() {
                return Err(closed_by_client());
            }
            match r {
                Ok(tungstenite::Message::Text(t)) => {
                    return Message::parse(t.as_str())
                        .map_err(|e| ClientError::Protocol(e.to_string()));
                }
                Ok(tungstenite::Message::Close(frame)) => {
                    let (code, reason) = frame
                        .map(|f| (u16::from(f.code), f.reason.as_str().to_owned()))
                        .unwrap_or((1005, String::new()));
                    return Err(ClientError::Closed { code, reason });
                }
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e)) => return Err(e.into()),
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    return Err(ClientError::Closed {
                        code: 1006,
                        reason: String::new(),
                    });
                }
                Err(e) => return Err(ClientError::Transport(e.to_string())),
            }
        }
    }

    /// A handle that closes this socket from any thread, even while a read is blocked.
    pub fn closer(&self) -> SocketCloser {
        self.closer.clone()
    }

    /// Closes the socket (normal closure): sends a close frame (waiting at most 1 s for the
    /// send buffer), then shuts the connection down.
    pub fn close(&mut self) {
        if !self.closer.is_closed() {
            let _ = self
                .ws
                .get_mut()
                .set_write_timeout(Some(Duration::from_secs(1)));
            let _ = self.ws.close(None);
            let _ = self.ws.flush();
        }
        self.closer.close();
    }
}

/// `ApiClient` is shared across threads by the app (and UniFFI requires it).
const _: () = {
    const fn send_sync<T: Send + Sync>() {}
    const fn send<T: Send>() {}
    send_sync::<ApiClient>();
    send_sync::<EventSocket>();
    send::<LiveStream>();
    send_sync::<SocketCloser>();
};

/// Performance mode (API.md §17) and clip telemetry (§8.7).
impl ApiClient {
    /// `GET /api/v1/performance`.
    pub fn performance(&self) -> Result<crate::events::PerformanceSection, ClientError> {
        self.json_call("GET", &["performance"], &[], None)
    }

    /// `GET /api/v1/performance/presets`.
    pub fn performance_presets(&self) -> Result<Vec<crate::performance::Preset>, ClientError> {
        let v: Value = self.json_call("GET", &["performance", "presets"], &[], None)?;
        serde_json::from_value(v["items"].clone()).map_err(|e| ClientError::Protocol(e.to_string()))
    }

    /// `PUT /api/v1/performance/test`: the setup as the camera stored it.
    pub fn set_performance_test(
        &self,
        setup: &crate::performance::TestSetup,
    ) -> Result<crate::performance::TestSetup, ClientError> {
        let body = serde_json::to_value(setup).expect("setup serialises");
        self.json_call("PUT", &["performance", "test"], &[], Some(&body))
    }

    /// `POST /api/v1/performance/arm` (with a new setup, or the current one).
    pub fn performance_arm(
        &self,
        setup: Option<&crate::performance::TestSetup>,
    ) -> Result<(), ClientError> {
        let body = setup.map(|s| serde_json::to_value(s).expect("setup serialises"));
        self.ok_call("POST", &["performance", "arm"], body.as_ref())
    }

    /// `POST /api/v1/performance/cancel`.
    pub fn performance_cancel(&self) -> Result<(), ClientError> {
        self.ok_call("POST", &["performance", "cancel"], None)
    }

    /// `POST /api/v1/performance/speed/reset`.
    pub fn performance_speed_reset(&self) -> Result<(), ClientError> {
        self.ok_call("POST", &["performance", "speed", "reset"], None)
    }

    /// `PUT /api/v1/performance/gps`: the GNSS constellation mode (`chip`, `gps`, `bds`,
    /// `gps_bds`, `glonass`, `gps_glonass`, `bds_glonass`, `gps_bds_glonass`). The camera keeps
    /// it across restarts; the current one is `performance.gps.mode`.
    pub fn set_performance_gps_mode(&self, mode: &str) -> Result<(), ClientError> {
        self.ok_call(
            "PUT",
            &["performance", "gps"],
            Some(&serde_json::json!({ "mode": mode })),
        )
    }

    /// `POST /api/v1/performance/lap/line`: `line` sets it explicitly; without it the camera
    /// takes its current position and heading (`width_m` optional).
    pub fn lap_line_set(
        &self,
        line: Option<&crate::performance::LapLine>,
        width_m: Option<f64>,
    ) -> Result<crate::performance::LapLine, ClientError> {
        let body = match (line, width_m) {
            (Some(l), _) => Some(serde_json::to_value(l).expect("line serialises")),
            (None, Some(w)) => Some(serde_json::json!({ "width_m": w })),
            (None, None) => None,
        };
        self.json_call("POST", &["performance", "lap", "line"], &[], body.as_ref())
    }

    /// `DELETE /api/v1/performance/lap/line`.
    pub fn lap_line_clear(&self) -> Result<(), ClientError> {
        self.ok_call("DELETE", &["performance", "lap", "line"], None)
    }

    /// `POST /api/v1/performance/lap/start`.
    pub fn lap_start(&self) -> Result<(), ClientError> {
        self.ok_call("POST", &["performance", "lap", "start"], None)
    }

    /// `POST /api/v1/performance/lap/stop`: the saved session's id (none without a lap).
    pub fn lap_stop(&self) -> Result<Option<String>, ClientError> {
        let v: Value = self.json_call("POST", &["performance", "lap", "stop"], &[], None)?;
        Ok(v["result_id"].as_str().map(str::to_owned))
    }

    /// `PUT /api/v1/performance/lap/reference`: a lap of a saved session (its best without
    /// `lap`).
    pub fn lap_reference_set(&self, result_id: &str, lap: Option<u32>) -> Result<(), ClientError> {
        let body = serde_json::json!({ "result_id": result_id, "lap": lap });
        self.ok_call("PUT", &["performance", "lap", "reference"], Some(&body))
    }

    /// `DELETE /api/v1/performance/lap/reference`.
    pub fn lap_reference_clear(&self) -> Result<(), ClientError> {
        self.ok_call("DELETE", &["performance", "lap", "reference"], None)
    }

    /// `GET /api/v1/performance/results`.
    pub fn performance_results(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<crate::performance::ResultsPage, ClientError> {
        let mut q: Vec<(&str, String)> = Vec::new();
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        if let Some(c) = cursor {
            q.push(("cursor", c.to_owned()));
        }
        self.json_call("GET", &["performance", "results"], &q, None)
    }

    /// `GET /api/v1/performance/results/{id}`, the trace downsampled to `max` points.
    pub fn performance_result(
        &self,
        id: &str,
        max: Option<u32>,
    ) -> Result<crate::performance::ResultDetail, ClientError> {
        let q: Vec<(&str, String)> = max.map(|m| ("max", m.to_string())).into_iter().collect();
        self.json_call("GET", &["performance", "results", id], &q, None)
    }

    /// `DELETE /api/v1/performance/results/{id}`.
    pub fn delete_performance_result(&self, id: &str) -> Result<(), ClientError> {
        self.ok_call("DELETE", &["performance", "results", id], None)
    }

    fn text_call(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<String, ClientError> {
        let mut r = Req::new("GET", api_path(segments));
        r.query = query_of(query);
        let mut resp = self.signed_call(&r)?;
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_vec()?;
        String::from_utf8(bytes).map_err(|e| ClientError::Protocol(e.to_string()))
    }

    /// `GET /api/v1/performance/results/{id}/export?format=csv|vbo`.
    pub fn export_performance_result(&self, id: &str, format: &str) -> Result<String, ClientError> {
        self.text_call(
            &["performance", "results", id, "export"],
            &[("format", format.to_owned())],
        )
    }

    /// `GET /api/v1/telemetry/{clip_id}` as text: `jsonl` (the sidecar) or `srt` (SubRip;
    /// `mph` picks the speed unit).
    pub fn clip_telemetry_text(
        &self,
        clip_id: &str,
        format: &str,
        mph: bool,
    ) -> Result<String, ClientError> {
        let mut segs = vec!["telemetry"];
        segs.extend(clip_id.split('/'));
        let mut q = vec![("format", format.to_owned())];
        if mph {
            q.push(("units", "mph".to_owned()));
        }
        self.text_call(&segs, &q)
    }

    /// `GET /api/v1/telemetry/{clip_id}`, parsed.
    pub fn clip_telemetry(
        &self,
        clip_id: &str,
    ) -> Result<crate::telemetry::Telemetry, ClientError> {
        Ok(crate::telemetry::parse(
            &self.clip_telemetry_text(clip_id, "jsonl", false)?,
        ))
    }
}
