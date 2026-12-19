//! Minimal RTSP client for the camera's live555 server: OPTIONS, DESCRIBE,
//! SETUP (RTP over TCP, interleaved channels 0-1), PLAY, GET_PARAMETER
//! keepalive every 20 s and TEARDOWN on cancel. Every handshake step has an
//! 8 s read deadline and the stream a 10 s one, as in the Go version.

use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Mutex;
use tokio::time::{Instant, interval_at, timeout};

use super::depack::{AccessUnit, Depacketizer, parse_rtp};
use super::fmp4::ParamSets;
use super::h26x::{Codec, h264_nal_type};
use crate::sys::go_errno;

/// The video track found via DESCRIBE.
#[derive(Clone, Debug)]
pub struct RtspStream {
    pub codec: Codec,
    pub pt: u8,
    pub control: String,
    pub ps: ParamSets,
}

/// Receives the stream description and the access units of one RTSP session.
pub trait AuSink {
    fn on_stream(&mut self, st: &RtspStream);
    /// An error stops the session and is returned by [`run_rtsp`].
    fn on_au(
        &mut self,
        au: AccessUnit,
        ps: &ParamSets,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

/// Case-insensitive header list, in arrival order.
#[derive(Clone, Debug, Default)]
pub struct Headers(pub Vec<(String, String)>);

impl Headers {
    /// First value of `key`, or "".
    pub fn get(&self, key: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
}

const MAX_LINE: usize = 64 << 10;
/// How often a playing session sends GET_PARAMETER (see `run_rtsp`).
const KEEPALIVE: Duration = Duration::from_secs(1);

/// Reads one line ending in "\n" and strips "\r\n" / "\n" (textproto.ReadLine).
pub async fn read_line<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<String> {
    let mut buf = Vec::new();
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            break;
        }
        if let Some(i) = avail.iter().position(|&c| c == b'\n') {
            buf.extend_from_slice(&avail[..i]);
            r.consume(i + 1);
            break;
        }
        let n = avail.len();
        buf.extend_from_slice(avail);
        r.consume(n);
        if buf.len() > MAX_LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
        }
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Reads "Key: value" lines up to the blank line (textproto.ReadMIMEHeader).
/// An EOF inside the header returns what was read so far.
pub async fn read_headers<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Headers> {
    let mut h = Headers::default();
    loop {
        let line = match read_line(r).await {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(h),
            Err(e) => return Err(e),
        };
        if line.is_empty() {
            return Ok(h);
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = h.0.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed MIME header initial line",
            ));
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed MIME header line: {line}"),
            ));
        };
        h.0.push((k.trim().to_string(), v.trim().to_string()));
    }
}

struct Reader {
    br: BufReader<OwnedReadHalf>,
    local: String,
    remote: String,
}

struct Writer {
    w: OwnedWriteHalf,
    cseq: u32,
    session: String,
    local: String,
    remote: String,
}

struct Response {
    status: i64,
    header: Headers,
    body: Vec<u8>,
}

impl Reader {
    fn err(&self, e: io::Error) -> String {
        match e.kind() {
            io::ErrorKind::UnexpectedEof => "EOF".into(),
            _ => format!("read tcp {}->{}: {}", self.local, self.remote, go_errno(&e)),
        }
    }

    fn timeout_err(&self) -> String {
        format!("read tcp {}->{}: i/o timeout", self.local, self.remote)
    }

    /// Peeks at the next byte.
    async fn peek(&mut self) -> Result<u8, String> {
        match self.br.fill_buf().await {
            Ok([]) => Err("EOF".into()),
            Ok(b) => Ok(b[0]),
            Err(e) => Err(self.err(e)),
        }
    }

    async fn read_interleaved(&mut self) -> Result<(u8, Vec<u8>), String> {
        let mut h = [0u8; 4];
        if let Err(e) = self.br.read_exact(&mut h).await {
            return Err(self.err(e));
        }
        let n = usize::from(u16::from_be_bytes([h[2], h[3]]));
        let mut buf = vec![0u8; n];
        if let Err(e) = self.br.read_exact(&mut buf).await {
            return Err(if e.kind() == io::ErrorKind::UnexpectedEof {
                "unexpected EOF".into()
            } else {
                self.err(e)
            });
        }
        Ok((h[1], buf))
    }

    async fn read_response_text(&mut self) -> Result<Response, String> {
        let line = read_line(&mut self.br).await.map_err(|e| self.err(e))?;
        let parts: Vec<&str> = line.splitn(3, ' ').collect();
        if parts.len() < 2 || !parts[0].starts_with("RTSP/") {
            return Err(format!("bad RTSP status line {line:?}"));
        }
        let status = parts[1].parse::<i64>().unwrap_or(0);
        let header = read_headers(&mut self.br).await.map_err(|e| self.err(e))?;
        let mut resp = Response {
            status,
            header,
            body: Vec::new(),
        };
        let n = resp
            .header
            .get("Content-Length")
            .parse::<i64>()
            .unwrap_or(0);
        if n > 0 {
            if n > 1 << 20 {
                return Err("RTSP body too large".into());
            }
            resp.body = vec![0u8; n as usize];
            if let Err(e) = self.br.read_exact(&mut resp.body).await {
                return Err(if e.kind() == io::ErrorKind::UnexpectedEof {
                    "unexpected EOF".into()
                } else {
                    self.err(e)
                });
            }
        }
        Ok(resp)
    }

    /// Reads one RTSP response, discarding interleaved packets before it.
    async fn read_response(&mut self) -> Result<Response, String> {
        loop {
            if self.peek().await? == b'$' {
                self.read_interleaved().await?;
                continue;
            }
            return self.read_response_text().await;
        }
    }
}

async fn send(
    w: &Mutex<Writer>,
    method: &str,
    url: &str,
    extra: &[(&str, &str)],
) -> Result<(), String> {
    let mut w = w.lock().await;
    w.cseq += 1;
    let mut b = format!(
        "{method} {url} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: camweb\r\n",
        w.cseq
    );
    if !w.session.is_empty() {
        b.push_str(&format!("Session: {}\r\n", w.session));
    }
    for (k, v) in extra {
        b.push_str(&format!("{k}: {v}\r\n"));
    }
    b.push_str("\r\n");
    match timeout(Duration::from_secs(5), w.w.write_all(b.as_bytes())).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(format!(
            "write tcp {}->{}: {}",
            w.local,
            w.remote,
            go_errno(&e)
        )),
        Err(_) => Err(format!("write tcp {}->{}: i/o timeout", w.local, w.remote)),
    }
}

async fn do_req(
    r: &mut Reader,
    w: &Mutex<Writer>,
    method: &str,
    url: &str,
    extra: &[(&str, &str)],
) -> Result<Response, String> {
    send(w, method, url, extra).await?;
    let resp = match timeout(Duration::from_secs(8), r.read_response()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => return Err(format!("{method}: {e}")),
        Err(_) => return Err(format!("{method}: {}", r.timeout_err())),
    };
    if resp.status != 200 {
        return Err(format!("{method}: RTSP status {}", resp.status));
    }
    Ok(resp)
}

async fn dial(url: &str) -> Result<(Reader, Writer), String> {
    let mut host = url.strip_prefix("rtsp://").unwrap_or(url).to_string();
    if let Some(i) = host.find('/') {
        host.truncate(i);
    }
    if !host.contains(':') {
        host.push_str(":554");
    }
    let conn = match timeout(Duration::from_secs(5), TcpStream::connect(&host)).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return Err(format!("dial tcp {host}: connect: {}", go_errno(&e))),
        Err(_) => return Err(format!("dial tcp {host}: i/o timeout")),
    };
    let _ = conn.set_nodelay(true);
    let local = conn.local_addr().map(|a| a.to_string()).unwrap_or_default();
    let remote = conn.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let (rd, wr) = conn.into_split();
    Ok((
        Reader {
            br: BufReader::with_capacity(64 << 10, rd),
            local: local.clone(),
            remote: remote.clone(),
        },
        Writer {
            w: wr,
            cseq: 0,
            session: String::new(),
            local,
            remote,
        },
    ))
}

fn b64_engine(pad: DecodePaddingMode) -> GeneralPurpose {
    GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(pad),
    )
}

fn b64_decode(s: &str) -> Vec<u8> {
    let s = s.trim();
    match b64_engine(DecodePaddingMode::RequireCanonical).decode(s) {
        Ok(b) => b,
        Err(_) => b64_engine(DecodePaddingMode::RequireNone)
            .decode(s.trim_end_matches('='))
            .unwrap_or_default(),
    }
}

/// Finds the first H.264/H.265 video track.
pub fn parse_sdp(sdp: &str) -> Result<RtspStream, String> {
    let mut st = RtspStream {
        codec: Codec::H264,
        pt: 0,
        control: String::new(),
        ps: ParamSets::default(),
    };
    let mut in_video = false;
    let mut found = false;
    for raw in sdp.split('\n') {
        let line = raw.trim();
        if line.starts_with("m=") {
            if found {
                return Ok(st);
            }
            in_video = line.starts_with("m=video");
            if in_video {
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() >= 4 {
                    st.pt = go_atoi(f[3]) as u8;
                }
            }
        } else if !in_video {
            continue;
        } else if line.starts_with("a=rtpmap:") {
            let v = line.to_uppercase();
            if v.contains("H265") || v.contains("HEVC") {
                st.codec = Codec::H265;
                found = true;
            } else if v.contains("H264") {
                st.codec = Codec::H264;
                found = true;
            }
        } else if let Some(c) = line.strip_prefix("a=control:") {
            st.control = c.to_string();
        } else if line.starts_with("a=fmtp:") {
            parse_fmtp(line, &mut st);
        }
    }
    if !found {
        return Err("no H.264/H.265 video track in SDP".into());
    }
    Ok(st)
}

fn go_atoi(s: &str) -> i64 {
    crate::httputil::go_atoi(s)
}

fn parse_fmtp(line: &str, st: &mut RtspStream) {
    let line = match line.find(' ') {
        Some(i) => &line[i + 1..],
        None => line,
    };
    for kv in line.split(';') {
        let Some((k, v)) = kv.trim().split_once('=') else {
            continue;
        };
        match k.to_lowercase().as_str() {
            "sprop-parameter-sets" => {
                for p in v.split(',') {
                    let n = b64_decode(p);
                    match h264_nal_type(&n) {
                        7 => st.ps.sps = Some(n),
                        8 => st.ps.pps = Some(n),
                        _ => {}
                    }
                }
            }
            "sprop-vps" => st.ps.vps = Some(b64_decode(v)),
            "sprop-sps" => st.ps.sps = Some(b64_decode(v)),
            "sprop-pps" => st.ps.pps = Some(b64_decode(v)),
            _ => {}
        }
    }
}

pub fn resolve_control(base: &str, control: &str) -> String {
    if control.is_empty() || control == "*" {
        base.to_string()
    } else if control.starts_with("rtsp://") {
        control.to_string()
    } else if base.ends_with('/') {
        format!("{base}{control}")
    } else {
        format!("{base}/{control}")
    }
}

/// Aborts the keepalive task when the session ends.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Connects to `url` and delivers access units to `sink` until `cancel`
/// completes (returns `Ok`) or the stream fails.
pub async fn run_rtsp<S: AuSink + Send>(
    url: &str,
    cancel: impl Future<Output = ()>,
    sink: &mut S,
) -> Result<(), String> {
    let mut cancel = std::pin::pin!(cancel);

    let (mut r, w) = tokio::select! {
        res = dial(url) => res?,
        _ = &mut cancel => return Ok(()),
    };
    let w = Arc::new(Mutex::new(w));

    let handshake = async {
        do_req(&mut r, &w, "OPTIONS", url, &[]).await?;
        let resp = do_req(
            &mut r,
            &w,
            "DESCRIBE",
            url,
            &[("Accept", "application/sdp")],
        )
        .await?;
        let st = parse_sdp(&String::from_utf8_lossy(&resp.body))?;
        let mut base = resp.header.get("Content-Base").to_string();
        if base.is_empty() {
            base = resp.header.get("Content-Location").to_string();
        }
        if base.is_empty() {
            base = url.to_string();
        }
        let setup_url = resolve_control(&base, &st.control);
        let resp = do_req(
            &mut r,
            &w,
            "SETUP",
            &setup_url,
            &[("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1")],
        )
        .await?;
        let mut sess = resp.header.get("Session");
        if let Some(i) = sess.find(';') {
            sess = &sess[..i];
        }
        w.lock().await.session = sess.trim().to_string();
        do_req(&mut r, &w, "PLAY", &base, &[("Range", "npt=0.000-")]).await?;
        Ok::<_, String>((st, base))
    };
    let (st, base) = tokio::select! {
        res = handshake => res?,
        _ = &mut cancel => return Ok(()),
    };
    sink.on_stream(&st);

    // Keepalive: stock live555 drops sessions after ~65 s without client activity, but the
    // A800S recorder's build stops sending after ~3 s (88 frames at 30 fps) without an RTSP
    // request or RTCP report. One GET_PARAMETER a second keeps it streaming.
    let ka = {
        let w = w.clone();
        let base = base.clone();
        tokio::spawn(async move {
            let period = KEEPALIVE;
            let mut t = interval_at(Instant::now() + period, period);
            loop {
                t.tick().await;
                if send(&w, "GET_PARAMETER", &base, &[]).await.is_err() {
                    return;
                }
            }
        })
    };
    let _ka = AbortOnDrop(ka.abort_handle());

    let mut dp = Depacketizer::new(st.codec, st.ps.clone());
    let stream = async {
        loop {
            let item = timeout(Duration::from_secs(10), async {
                match r.peek().await? {
                    b'$' => r.read_interleaved().await.map(Some),
                    // Keepalive answers: nothing in them matters while playing, so a reply that
                    // does not parse is skipped, not fatal. On the camera (loopback, busy CPU)
                    // a reply has been seen to start 2 bytes late ("07RTSP/1.0 200 OK").
                    b'R' => {
                        if let Err(e) = r.read_response_text().await
                            && !e.starts_with("bad RTSP status line")
                        {
                            return Err(e);
                        }
                        Ok(None)
                    }
                    // A stray byte between messages: resynchronise on the next '$' or 'R'.
                    _ => {
                        r.br.consume(1);
                        Ok(None)
                    }
                }
            })
            .await;
            let (ch, pkt) = match item {
                Err(_) => return Err(r.timeout_err()),
                Ok(Err(e)) => return Err(e),
                Ok(Ok(None)) => continue,
                Ok(Ok(Some(x))) => x,
            };
            if ch != 0 {
                continue; // RTCP
            }
            let p = match parse_rtp(&pkt) {
                Ok(p) if st.pt == 0 || p.pt == st.pt => p,
                _ => continue,
            };
            for au in dp.push(&p) {
                sink.on_au(au, &dp.ps).await?;
            }
        }
    };
    tokio::select! {
        res = stream => res,
        _ = &mut cancel => {
            let _ = timeout(Duration::from_secs(1), send(&w, "TEARDOWN", &base, &[])).await;
            Ok(())
        }
    }
}
