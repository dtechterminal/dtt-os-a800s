//! Blocking API client for the app (feature `client`): `hello`, pairing, the events socket,
//! status, still pictures, the file list, ranged downloads, marks, settings and time.
//!
//! - HTTP/1.1 through `ureq` (no TLS, no proxy, no redirects); the events WebSocket through
//!   `tungstenite`. Every socket comes from [`net`], which can bind it to one Android `Network`
//!   ([`ClientConfig::network_handle`]); see that module for why.
//! - Requests are signed with [`ClientSigner`] and follow its retry-once rule (§4.3). Every
//!   response updates the tracked epoch and camera-time offset, `hello` included.
//! - `X-Camweb: 1` goes on every non-GET/HEAD request (§2.5).
//! - Calls block; run them off the UI thread. [`ApiClient`] is `Send + Sync`.

mod net;
mod types;

use std::fmt;
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs as _};
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tungstenite::client::IntoClientRequest as _;
use ureq::http;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
};

pub use types::{
    ClipEntry, DownloadInfo, FileEntry, FilesPage, FilesQuery, Hello, MomentMarked, PairingInfo,
    Settings, Still, TimeSet,
};

use crate::auth::{AuthError, ClientSigner, ResponseMeta, encode_component, header};
use crate::encoding::{b64u, unb64u};
use crate::events::{self, Message, ResumeCursor};
use crate::media::Camera;
use crate::pairing::{PairingClient, PairingError, PairingResult};
use crate::time::unix_now;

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
/// version pin in Cargo.toml.
#[derive(Debug)]
struct BoundConnector {
    network_handle: Option<u64>,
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
            match net::connect(*addr, timeout, self.network_handle) {
                Ok(stream) => {
                    let config = details.config;
                    return Ok(Some(BoundTransport {
                        stream,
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
        self.stream.set_read_timeout(io_timeout(timeout)?)?;
        let input = self.buffers.input_append_buf();
        let n = loop {
            match io::Read::read(&mut self.stream, input) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => break r.map_err(|e| map_io(e, timeout.reason))?,
            }
        };
        self.buffers.input_appended(n);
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

/// `bytes a-b/total` → (a, total).
fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (a, _) = range.split_once('-')?;
    Some((a.trim().parse().ok()?, total.trim().parse().ok()))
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
            .build();
        let agent = ureq::Agent::with_parts(
            agent_config,
            BoundConnector {
                network_handle: config.network_handle,
            },
            DefaultResolver::default(),
        );
        Ok(Self {
            base: format!("http://{}", config.authority()),
            config,
            agent,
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
            self.agent.run(b.body(())?)?
        } else {
            self.agent.run(b.body(r.body)?)?
        };
        self.observe(
            header_str(&resp, header::TIME),
            header_str(&resp, header::EPOCH),
        );
        Ok(resp)
    }

    /// An unauthenticated call; statuses ≥ 400 become [`ClientError::Api`].
    fn open_call(&self, r: &Req<'_>) -> Result<Response, ClientError> {
        let resp = self.send_once(r, None)?;
        if resp.status().as_u16() >= 400 {
            return Err(api_error(resp));
        }
        Ok(resp)
    }

    /// A signed call with the retry-once rule. Fetches `hello` first if no epoch is known.
    fn signed_call(&self, r: &Req<'_>) -> Result<Response, ClientError> {
        if self.session().signer.is_none() {
            return Err(ClientError::NotPaired);
        }
        if self.session().epoch.is_none() {
            self.hello()?;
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
                let resp = self.send_once(r, Some(h))?;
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
        read_json(self.open_call(&Req::new("GET", api_path(&["hello"])))?)
    }

    /// Pairs with the 6-digit code (§3.2 steps 3–6): `hello`, `pair/start`, `pair/finish`,
    /// then opens and checks the bundle. The caller checks `bundle.bssid` against the CDM
    /// association, stores the key, and calls [`Self::confirm_pairing`].
    pub fn pair(
        &self,
        code: &str,
        client_name: &str,
        client_kind: &str,
    ) -> Result<PairingResult, ClientError> {
        let hello = self.hello()?;
        let client = PairingClient::start(code, &hello.camera_id, client_name)?;
        let mut r = Req::new("POST", api_path(&["pair", "start"]));
        let body = to_json(&types::PairStartRequest {
            client_name: client_name.to_owned(),
            client_kind: client_kind.to_owned(),
            msg_b: b64u(client.msg_b()),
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

    /// `POST /api/v1/pair/confirm`, signed with the new key: activates it on the camera. On
    /// success the client keeps using this key; on failure the previous credentials return.
    pub fn confirm_pairing(&self, result: &PairingResult) -> Result<(), ClientError> {
        let previous = self.session().signer.take();
        self.set_credentials(&result.kid, *result.api_key);
        let r = self.signed_call(&Req::new("POST", api_path(&["pair", "confirm"])));
        match r {
            Ok(resp) => {
                let v: Value = read_json(resp)?;
                if v["ok"] != Value::Bool(true) {
                    return Err(ClientError::Protocol("pair/confirm: not ok".into()));
                }
                Ok(())
            }
            Err(e) => {
                self.session().signer = previous;
                Err(e)
            }
        }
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
        let segments: Vec<&str> = path.split('/').collect();
        let mut all = vec!["media"];
        all.extend(segments);
        let mut r = Req::new("GET", api_path(&all));
        if let Some((start, end)) = range {
            let end = end.map(|e| e.to_string()).unwrap_or_default();
            r.headers.push(("Range", format!("bytes={start}-{end}")));
            if let Some(tag) = if_range {
                r.headers.push(("If-Range", tag.to_owned()));
            }
        }
        let resp = self.signed_call(&r)?;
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

    /// `PUT /api/v1/time`. Rotates the epoch; the response headers already carry it.
    pub fn set_time(
        &self,
        utc: &str,
        utc_offset_s: i64,
        source: &str,
    ) -> Result<TimeSet, ClientError> {
        let bytes = to_json(&serde_json::json!({
            "utc": utc, "utc_offset_s": utc_offset_s, "source": source
        }));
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
        if self.session().signer.is_none() {
            return Err(ClientError::NotPaired);
        }
        if self.session().epoch.is_none() {
            self.hello()?;
        }
        let path = api_path(&["events"]);
        let query = cursor.and_then(ResumeCursor::query).unwrap_or_default();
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
        let result = signer.call_with_retry("GET", &path, &query, b"", unix_now, |h| {
            let stream = net::connect(
                addr,
                Some(self.config.connect_timeout),
                self.config.network_handle,
            )?;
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
        Ok(EventSocket { ws: ws? })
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
pub struct EventSocket {
    ws: tungstenite::WebSocket<TcpStream>,
}

impl fmt::Debug for EventSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventSocket").finish_non_exhaustive()
    }
}

impl EventSocket {
    /// Blocks for the next message. Control frames are handled internally. A close frame is
    /// [`ClientError::Closed`]; 40 s of silence is [`ClientError::Timeout`]. After either,
    /// reconnect with [`ApiClient::open_events`] and the cursor.
    pub fn next_message(&mut self) -> Result<Message, ClientError> {
        loop {
            match self.ws.read() {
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

    /// Closes the socket (normal closure).
    pub fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

/// `ApiClient` is shared across threads by the app (and UniFFI requires it).
const _: () = {
    const fn send_sync<T: Send + Sync>() {}
    send_sync::<ApiClient>();
    send_sync::<EventSocket>();
};
