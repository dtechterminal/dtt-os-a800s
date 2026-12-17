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

use camweb::device::mock::{MockDevice, ffmpeg, have_ffmpeg};
use camweb::live::LiveManager;
use camweb::live::fmp4::ParamSets;
use camweb::live::h26x::{Codec, nal_type};
use camweb::live::rtspfake::{AccessUnits, split_access_units};
use camweb::server::{App, serve};
use camweb::state::AppState;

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

/// A camweb server on 127.0.0.1 against a fresh mock camera.
pub struct TestServer {
    pub addr: SocketAddr,
    pub state: Arc<AppState>,
    pub mock: Arc<MockDevice>,
    _dir: TempDir,
}

pub fn test_server(password: &str) -> TestServer {
    test_server_with(password, 2)
}

pub fn test_server_with(password: &str, max_viewers: usize) -> TestServer {
    let dir = TempDir::new();
    let sd = dir.path().join("sd").to_string_lossy().into_owned();
    let password = password.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let md = Arc::new(MockDevice::new(&sd).expect("mock device"));
            let live = LiveManager::new(md.clone(), false, max_viewers);
            let state = Arc::new(AppState::new(md.clone(), Some(md.clone()), live, password));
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
        _dir: dir,
    }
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
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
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
