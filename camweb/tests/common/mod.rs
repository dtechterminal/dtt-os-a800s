//! Test helpers: temp dirs, ffmpeg test streams, a server against the mock
//! camera, and a minimal blocking HTTP/1.1 client (Connection: close,
//! chunked decoding) so the tests need no extra crates.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use camweb::device::mock::{MockDevice, ffmpeg, have_ffmpeg};
use camweb::hotspot::HotspotSource;
use camweb::live::LiveManager;
use camweb::live::fmp4::ParamSets;
use camweb::live::h26x::{Codec, nal_type};
use camweb::live::rtspfake::{AccessUnits, split_access_units};
use camweb::server::{App, serve};
use camweb::state::AppState;
use camweb::v1::{FEATURES_PHASE1, V1Config};
use dtt_core::auth::{AuthHeaders, ClientSigner};
use dtt_core::client::{ApiClient, ClientConfig, Confirmation, FilesPage, FilesQuery};
use dtt_core::time::unix_now;

/// A temp directory removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "camweb-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create temp dir");
        TempDir(p)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Skips the test (returns false) when ffmpeg is missing, like Go's t.Skip.
pub fn need_ffmpeg() -> bool {
    if have_ffmpeg() {
        return true;
    }
    eprintln!("ffmpeg not installed: skipping");
    false
}

pub fn have_ffprobe() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Access units of a small ffmpeg-encoded 640x360 clip (2 s at 25 fps).
pub fn test_stream(codec: Codec) -> AccessUnits {
    let dir = TempDir::new();
    let file = dir.path().join(format!("s.{}", codec.as_str()));
    let f = file.to_string_lossy().into_owned();
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=25",
        "-t",
        "2",
    ];
    match codec {
        Codec::H265 => args.extend([
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-x265-params",
            "aud=1:repeat-headers=1:bframes=0:keyint=25:log-level=error",
            "-f",
            "hevc",
            &f,
        ]),
        Codec::H264 => args.extend([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-bf",
            "0",
            "-g",
            "25",
            "-x264-params",
            "aud=1:repeat-headers=1",
            "-f",
            "h264",
            &f,
        ]),
    }
    ffmpeg(&args).expect("ffmpeg");
    let b = std::fs::read(&file).expect("read stream");
    let aus = split_access_units(codec, &b);
    assert!(aus.len() >= 25, "only {} access units", aus.len());
    aus
}

/// Parameter sets from the first access unit.
pub fn ps_from(codec: Codec, aus: &AccessUnits) -> ParamSets {
    let mut ps = ParamSets::default();
    for n in &aus[0] {
        match nal_type(codec, n) {
            7 | 33 => ps.sps = Some(n.clone()),
            8 | 34 => ps.pps = Some(n.clone()),
            32 => ps.vps = Some(n.clone()),
            _ => {}
        }
    }
    ps
}

/// A camweb server on 127.0.0.1 against a fresh mock camera, with its own data directory.
pub struct TestServer {
    pub addr: SocketAddr,
    pub state: Arc<AppState>,
    pub mock: Arc<MockDevice>,
    pub dir: TempDir,
}

/// Test server options.
#[derive(Clone)]
pub struct Opts {
    pub max_viewers: usize,
    /// Only the Phase 1 features (as on the camera with the stock recorder).
    pub phase1: bool,
    /// Where the hotspot details come from (`None`: the mock's).
    pub hotspot: Option<Arc<dyn HotspotSource>>,
    /// Run perfd with a simulated GPS at this speed (Performance mode and telemetry).
    pub performance: Option<f64>,
    /// recorderd's socket: recorderd is the recorder (camweb -recorderd).
    pub recorderd: Option<PathBuf>,
    /// perfd as configured here instead (the camera's on-demand perfd, for one).
    pub perfd: Option<camweb::v1::performance::PerfdCfg>,
    /// The camera screen's settings (`None`: the mock's, in memory).
    pub screen: Option<camweb::v1::screen::Link>,
    /// dtt-updater's socket and staging (`None`: the simulated updater).
    pub updater: Option<camweb::v1::updater::UpdaterCfg>,
    /// netd's socket: camweb gets the hotspot from there, as on the camera, instead of making up
    /// its own passphrase as the mock does.
    pub netd: Option<PathBuf>,
    /// An SD card made elsewhere (recorderd's simulation, for one) instead of the mock's
    /// ffmpeg-made one.
    pub sd: Option<PathBuf>,
    /// The GPS mux the maps ask whether the car moves (`None`: nobody to ask).
    pub nav_gps: Option<PathBuf>,
    /// All map packs together at most (`None`: the camera's limit).
    pub nav_max_bytes: Option<u64>,
    /// `camweb mapstore`'s socket: the maps are written through it, as on the camera.
    pub nav_store: Option<PathBuf>,
    /// The navigation add-on's program, installed or not (`None`: always there).
    pub navd_file: Option<PathBuf>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            max_viewers: 2,
            phase1: false,
            hotspot: None,
            performance: None,
            recorderd: None,
            perfd: None,
            screen: None,
            updater: None,
            netd: None,
            sd: None,
            nav_gps: None,
            nav_max_bytes: None,
            nav_store: None,
            navd_file: None,
        }
    }
}

pub fn test_server() -> TestServer {
    test_server_opts(Opts::default())
}

pub fn test_server_opts(o: Opts) -> TestServer {
    let dir = TempDir::new();
    let external_card = o.sd.is_some();
    let sd = match &o.sd {
        Some(card) => {
            // The mock fills a card only when it has no marker yet.
            std::fs::write(card.join(".camweb-mock"), b"").expect("mock marker");
            card.to_string_lossy().into_owned()
        }
        None => dir.path().join("sd").to_string_lossy().into_owned(),
    };
    let mut cfg = V1Config::new(true, dir.path().join("data"));
    if o.phase1 {
        cfg.features = FEATURES_PHASE1.to_vec();
    }
    cfg.hotspot_source = o.hotspot;
    if o.netd.is_some() {
        cfg.mock = false;
        cfg.netd_socket = o.netd;
    }
    if let Some(speed) = o.performance {
        cfg.enable_performance(camweb::v1::performance::PerfdCfg {
            socket: dir.path().join("perfd.sock"),
            mock_speed: Some(speed),
            supervisor: None,
        });
    }
    if let Some(sock) = o.recorderd.clone() {
        cfg.enable_recorderd(sock);
    }
    if let Some(p) = o.perfd {
        cfg.enable_performance(p);
    }
    if let Some(l) = o.screen {
        cfg.screen = l;
    }
    cfg.nav.navd_here(Path::new(&sd));
    cfg.nav.navd_file = o.navd_file;
    cfg.nav.gps_socket = o.nav_gps;
    cfg.nav.max_bytes = o.nav_max_bytes;
    if let Some(socket) = o.nav_store {
        cfg.nav.store = camweb::mapstore::Store::Service {
            socket,
            supervisor: None,
        };
    }
    if let Some(u) = o.updater {
        cfg.enable_updater(u);
    }
    cfg.display_file = Some(dir.path().join("display.json"));
    // Absent until a test writes it, as on today's camera (see [`TestServer::voice_builtin`]).
    cfg.voice_builtin = Some(dir.path().join("pkg-voice-en.dttvoice"));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let md = Arc::new(MockDevice::new(&sd).expect("mock device"));
            let live = LiveManager::new(md.clone(), false, o.max_viewers);
            let state =
                Arc::new(AppState::new(md.clone(), Some(md.clone()), live, cfg).expect("state"));
            // A card made elsewhere is served as it is: the mock recorder's start-up would add
            // its own thumbnails and re-sign the Event manifests with its key.
            if !external_card {
                camweb::v1::mockrec::init(&state.v1);
            }
            camweb::v1::events::start(state.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            tx.send((addr, state.clone(), md)).expect("send");
            serve(listener, App::new(state)).await;
        });
    });
    let (addr, state, mock) = rx.recv().expect("server start");
    TestServer {
        addr,
        state,
        mock,
        dir,
    }
}

/// A paired phone: its client and key.
pub struct Phone {
    pub client: ApiClient,
    pub kid: String,
    pub key: [u8; 32],
    pub device_key: [u8; 32],
}

impl TestServer {
    /// Where this server looks for the firmware's built-in voice pack.
    pub fn voice_builtin(&self) -> PathBuf {
        self.dir.path().join("pkg-voice-en.dttvoice")
    }

    pub fn client(&self) -> ApiClient {
        ApiClient::new(ClientConfig {
            host: "127.0.0.1".into(),
            port: self.addr.port(),
            io_timeout: std::time::Duration::from_secs(20),
            ..ClientConfig::default()
        })
        .expect("client")
    }

    /// Opens the pairing window, pairs a phone with dtt-core's client from the QR code,
    /// presses *Approve* on the camera, confirms and closes the window (instead of waiting the
    /// 3 s close delay).
    pub fn pair(&self, name: &str) -> Phone {
        let opened = camweb::v1::pairing::open_pairing(&self.state.v1);
        let client = self.client();
        let res = client
            .pair_qr(opened.qr.as_deref().expect("QR payload"), name, "phone")
            .expect("pair");
        assert!(matches!(
            client.confirm_pairing(&res).expect("confirm"),
            Confirmation::Pending {
                expires_in_s: Some(55..=60)
            }
        ));
        assert!(camweb::v1::pairing::answer_pairing(&self.state.v1, true));
        assert_eq!(
            client.confirm_pairing(&res).expect("confirm"),
            Confirmation::Approved
        );
        camweb::v1::pairing::close_pairing(&self.state.v1);
        Phone {
            client,
            kid: res.kid.clone(),
            key: *res.api_key,
            device_key: res.device_key,
        }
    }

    /// Signs in a browser and returns the `Cookie` header value.
    pub fn browser_login(&self, name: &str) -> String {
        let code = camweb::v1::pairing::open_login(&self.state.v1);
        let r = api(
            self.addr,
            "POST",
            "/api/v1/web/login",
            Some(serde_json::json!({"code": code, "name": name})),
            true,
        );
        assert_eq!(r.status, 200, "{}", r.text());
        let c = r.header("set-cookie").expect("cookie").to_owned();
        c.split(';').next().expect("cookie pair").to_owned()
    }

    /// A signer that knows the camera's epoch and time.
    pub fn signer(&self, kid: &str, key: [u8; 32]) -> ClientSigner {
        let mut s = ClientSigner::new(kid, key);
        let h = get(self.addr, "/api/v1/hello");
        s.observe(h.header("dtt-time"), h.header("dtt-epoch"), unix_now());
        s
    }

    /// A raw signed request (`path` may carry a query).
    pub fn signed(
        &self,
        signer: &ClientSigner,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let (h, _) = signed_headers(signer, method, path, body.unwrap_or(b""));
        let mut all: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
        all.extend_from_slice(extra);
        if method != "GET" && method != "HEAD" {
            all.push(("X-Camweb", "1"));
        }
        request(self.addr, method, path, &all, body)
    }
}

/// A listing asked for until `n` of its clips have a length: the camera reads those it does not
/// know after the answer (API.md §8.2).
pub fn files_with_lengths(c: &ApiClient, q: &FilesQuery, n: usize) -> FilesPage {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let page = c.files(q).expect("files");
        if page.items.iter().filter(|i| i.duration_s.is_some()).count() >= n {
            return page;
        }
        assert!(Instant::now() < until, "lengths missing: {page:#?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Signature headers for a request line.
pub fn signed_headers(
    signer: &ClientSigner,
    method: &str,
    path: &str,
    body: &[u8],
) -> (Vec<(&'static str, String)>, AuthHeaders) {
    let (p, q) = path.split_once('?').unwrap_or((path, ""));
    let h = signer.sign(method, p, q, body, unix_now()).expect("sign");
    (h.to_pairs(), h)
}

#[derive(Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Reads an HTTP/1.1 chunked body incrementally.
pub struct Chunked<R: BufRead> {
    r: R,
    left: usize,
    done: bool,
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            self.r.read_line(&mut line)?;
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|_| std::io::Error::other(format!("bad chunk size {line:?}")))?;
            if size == 0 {
                self.done = true;
                return Ok(0);
            }
            self.left = size;
        }
        let n = buf.len().min(self.left);
        let n = self.r.read(&mut buf[..n])?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n;
        if self.left == 0 {
            let mut crlf = String::new();
            self.r.read_line(&mut crlf)?;
        }
        Ok(n)
    }
}

pub enum BodyReader {
    Chunked(Chunked<BufReader<TcpStream>>),
    Plain(std::io::Take<BufReader<TcpStream>>),
}

impl Read for BodyReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            BodyReader::Chunked(c) => c.read(buf),
            BodyReader::Plain(p) => p.read(buf),
        }
    }
}

/// Sends a request and returns status, headers and a body reader.
pub fn open(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> (u16, Vec<(String, String)>, BodyReader) {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(std::time::Duration::from_secs(20)))
        .ok();
    let mut req = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: {addr}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).expect("write");
    if let Some(b) = body {
        s.write_all(b).expect("write body");
    }
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).expect("status line");
    let status: u16 = line
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .expect("status code");
    let mut hdrs = Vec::new();
    loop {
        let mut l = String::new();
        r.read_line(&mut l).expect("header");
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            hdrs.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let get = |n: &str| {
        hdrs.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.clone())
    };
    let reader = if method == "HEAD" || status == 304 || status == 204 {
        BodyReader::Plain(r.take(0))
    } else if get("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        BodyReader::Chunked(Chunked {
            r,
            left: 0,
            done: false,
        })
    } else if let Some(n) = get("content-length").and_then(|v| v.parse::<u64>().ok()) {
        BodyReader::Plain(r.take(n))
    } else {
        BodyReader::Plain(r.take(u64::MAX))
    };
    (status, hdrs, reader)
}

pub fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Resp {
    let (status, headers, mut r) = open(addr, method, path, headers, body);
    let mut body = Vec::new();
    r.read_to_end(&mut body).expect("read body");
    Resp {
        status,
        headers,
        body,
    }
}

pub fn get(addr: SocketAddr, path: &str) -> Resp {
    request(addr, "GET", path, &[], None)
}

/// JSON request; `csrf` adds the X-Camweb header.
pub fn api(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    csrf: bool,
) -> Resp {
    let b = body.map(|v| serde_json::to_vec(&v).expect("json"));
    let mut h = vec![("Content-Type", "application/json")];
    if csrf {
        h.push(("X-Camweb", "1"));
    }
    request(addr, method, path, &h, b.as_deref())
}
