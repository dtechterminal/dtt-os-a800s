//! A tiny RTSP server that loops a list of access units over TCP-interleaved
//! RTP. Used by tests and by `-mock` so the full live pipeline (RTSP ->
//! depacketizer -> fMP4 -> browser) runs without a camera.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use super::fmp4::ParamSets;
use super::h26x::{Codec, is_param_set, nal_type, split_annex_b};
use super::rtsp::{read_headers, read_line};

/// Access units, each a list of NAL units.
pub type AccessUnits = Vec<Vec<Vec<u8>>>;

pub struct FakeRtspConfig {
    pub codec: Codec,
    pub aus: AccessUnits,
    pub fps: u32,
    pub mtu: usize,
    /// Send leading parameter sets as STAP-A / AP.
    pub use_agg: bool,
    /// Advertise parameter sets in the SDP.
    pub in_sdp: bool,
    /// Like the A800S recorder's live555: stop sending media while the client has sent no
    /// request for this long (`None`: never).
    pub liveness: Option<Duration>,
    /// Bytes sent before each GET_PARAMETER reply, as seen from the camera ("07RTSP/1.0 200 OK").
    pub keepalive_junk: Vec<u8>,
}

impl FakeRtspConfig {
    pub fn new(codec: Codec, aus: AccessUnits, fps: u32) -> Self {
        FakeRtspConfig {
            codec,
            aus,
            fps,
            mtu: 1200,
            use_agg: true,
            in_sdp: true,
            liveness: None,
            keepalive_junk: Vec::new(),
        }
    }
}

struct Shared {
    cfg: FakeRtspConfig,
    ps: ParamSets,
}

pub struct FakeRtspServer {
    addr: SocketAddr,
    accept: tokio::task::AbortHandle,
}

impl FakeRtspServer {
    /// Binds `addr` and serves in the background. Must be called inside a
    /// tokio runtime.
    pub fn start(addr: &str, cfg: FakeRtspConfig) -> std::io::Result<FakeRtspServer> {
        let std_ln = std::net::TcpListener::bind(addr)?;
        std_ln.set_nonblocking(true)?;
        let ln = TcpListener::from_std(std_ln)?;
        let addr = ln.local_addr()?;
        let mut ps = ParamSets::default();
        for au in &cfg.aus {
            for n in au {
                match nal_type(cfg.codec, n) {
                    7 | 33 if ps.sps.is_none() => ps.sps = Some(n.clone()),
                    8 | 34 if ps.pps.is_none() => ps.pps = Some(n.clone()),
                    32 if cfg.codec == Codec::H265 && ps.vps.is_none() => ps.vps = Some(n.clone()),
                    _ => {}
                }
            }
        }
        let shared = Arc::new(Shared { cfg, ps });
        let task = tokio::spawn(async move {
            loop {
                let Ok((c, _)) = ln.accept().await else {
                    return;
                };
                tokio::spawn(handle(shared.clone(), c));
            }
        });
        Ok(FakeRtspServer {
            addr,
            accept: task.abort_handle(),
        })
    }

    pub fn addr(&self) -> String {
        self.addr.to_string()
    }

    /// Stops accepting new connections (sessions in progress continue).
    pub fn close(&self) {
        self.accept.abort();
    }
}

impl Drop for FakeRtspServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

fn sdp(s: &Shared) -> String {
    let enc = |v: &Option<Vec<u8>>| STANDARD.encode(v.as_deref().unwrap_or(&[]));
    let ps = &s.ps;
    let fmtp = if s.cfg.codec == Codec::H265 {
        let mut f = String::from("a=rtpmap:96 H265/90000\r\n");
        if s.cfg.in_sdp {
            f += &format!(
                "a=fmtp:96 sprop-vps={};sprop-sps={};sprop-pps={}\r\n",
                enc(&ps.vps),
                enc(&ps.sps),
                enc(&ps.pps)
            );
        }
        f
    } else {
        let mut f = String::from("a=rtpmap:96 H264/90000\r\n");
        if s.cfg.in_sdp {
            f += &format!(
                "a=fmtp:96 packetization-mode=1;sprop-parameter-sets={},{}\r\n",
                enc(&ps.sps),
                enc(&ps.pps)
            );
        }
        f
    };
    format!(
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=fake\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\n{fmtp}a=control:track1\r\n"
    )
}

async fn handle(s: Arc<Shared>, c: TcpStream) {
    let _ = c.set_nodelay(true);
    let (rd, mut wr) = c.into_split();
    let mut br = BufReader::new(rd);
    // Closing `stop` ends the writer and the streamer.
    let (stop_tx, stop_rx) = watch::channel(());
    let (writes, mut wq) = mpsc::channel::<Vec<u8>>(256);
    {
        let mut stop = stop_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    b = wq.recv() => {
                        let Some(b) = b else { return };
                        if wr.write_all(&b).await.is_err() {
                            return;
                        }
                    }
                    _ = stop.changed() => return,
                }
            }
        });
    }
    let mut playing = false;
    let last_req = Arc::new(std::sync::Mutex::new(tokio::time::Instant::now()));
    loop {
        let Ok(line) = read_line(&mut br).await else {
            break;
        };
        let Ok(hdr) = read_headers(&mut br).await else {
            break;
        };
        *last_req.lock().unwrap_or_else(|e| e.into_inner()) = tokio::time::Instant::now();
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 2 {
            break;
        }
        let (method, url) = (f[0], f[1]);
        let cseq = hdr.get("CSeq");
        let mut resp = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n");
        match method {
            "OPTIONS" => {
                resp += "Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER\r\n\r\n";
            }
            "GET_PARAMETER" => {
                // live555 answers with its version as the body.
                resp += "Session: 1A2B3C4D\r\nContent-Length: 10\r\n\r\n2016.08.07";
                if !s.cfg.keepalive_junk.is_empty() {
                    resp = String::from_utf8_lossy(&s.cfg.keepalive_junk).into_owned() + &resp;
                }
            }
            "DESCRIBE" => {
                let body = sdp(&s);
                let mut base = url.to_string();
                if !base.ends_with('/') {
                    base.push('/');
                }
                resp += &format!(
                    "Content-Base: {base}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
            "SETUP" => {
                resp += "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\nSession: 1A2B3C4D;timeout=60\r\n\r\n";
            }
            "PLAY" => {
                resp += "Session: 1A2B3C4D\r\n\r\n";
                if hdr.get("Session") != "1A2B3C4D" {
                    resp = format!("RTSP/1.0 454 Session Not Found\r\nCSeq: {cseq}\r\n\r\n");
                } else if !playing {
                    playing = true;
                    tokio::spawn(stream(
                        s.clone(),
                        writes.clone(),
                        stop_rx.clone(),
                        last_req.clone(),
                    ));
                }
            }
            "TEARDOWN" => {
                resp += "\r\n";
                let _ = writes.send(resp.into_bytes()).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                break;
            }
            _ => {
                resp = format!("RTSP/1.0 405 Method Not Allowed\r\nCSeq: {cseq}\r\n\r\n");
            }
        }
        if writes.send(resp.into_bytes()).await.is_err() {
            break;
        }
    }
    drop(stop_tx);
}

async fn stream(
    s: Arc<Shared>,
    writes: mpsc::Sender<Vec<u8>>,
    mut stop: watch::Receiver<()>,
    last_req: Arc<std::sync::Mutex<tokio::time::Instant>>,
) {
    let cfg = &s.cfg;
    if cfg.aus.is_empty() {
        return;
    }
    let mut seq: u16 = 1000;
    let mut ts: u32 = 12345;
    let step = 90000 / cfg.fps;
    let mut tick = tokio::time::interval(Duration::from_secs(1) / cfg.fps);
    tick.tick().await; // the first tick completes immediately
    let mut i = 0usize;
    loop {
        let au = &cfg.aus[i % cfg.aus.len()];
        let idle = last_req.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
        let silent = cfg.liveness.is_some_and(|l| idle > l);
        for pl in packetize(cfg.codec, au, cfg.mtu, cfg.use_agg) {
            let mut frame = Vec::with_capacity(16 + pl.payload.len());
            frame.extend_from_slice(&[b'$', 0]);
            frame.extend_from_slice(&((12 + pl.payload.len()) as u16).to_be_bytes());
            frame.push(0x80);
            frame.push(if pl.marker { 96 | 0x80 } else { 96 });
            frame.extend_from_slice(&seq.to_be_bytes());
            frame.extend_from_slice(&ts.to_be_bytes());
            frame.extend_from_slice(&0xC0FFEEu32.to_be_bytes());
            frame.extend_from_slice(&pl.payload);
            seq = seq.wrapping_add(1);
            if silent {
                continue;
            }
            tokio::select! {
                r = writes.send(frame) => if r.is_err() { return },
                _ = stop.changed() => return,
            }
        }
        ts = ts.wrapping_add(step);
        i += 1;
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.changed() => return,
        }
    }
}

pub struct RtpPayload {
    pub payload: Vec<u8>,
    pub marker: bool,
}

/// Splits one access unit into RTP payloads (RFC 6184 / RFC 7798).
pub fn packetize(codec: Codec, au: &[Vec<u8>], mtu: usize, use_agg: bool) -> Vec<RtpPayload> {
    let mut out = Vec::new();
    let mut i = 0;
    if use_agg {
        // Aggregate leading parameter sets.
        while i < au.len() && is_param_set(codec, &au[i]) {
            i += 1;
        }
        let agg = &au[..i];
        if agg.len() >= 2 {
            let mut p = if codec == Codec::H265 {
                vec![48 << 1, 1]
            } else {
                vec![24 | (agg[0][0] & 0x60)]
            };
            for n in agg {
                p.push((n.len() >> 8) as u8);
                p.push(n.len() as u8);
                p.extend_from_slice(n);
            }
            out.push(RtpPayload {
                payload: p,
                marker: false,
            });
        } else {
            i = 0;
        }
    }
    for n in &au[i..] {
        if n.len() <= mtu {
            out.push(RtpPayload {
                payload: n.clone(),
                marker: false,
            });
            continue;
        }
        let (hdr, typ, mut data): (Vec<u8>, u8, &[u8]) = if codec == Codec::H265 {
            (
                vec![(n[0] & 0x81) | (49 << 1), n[1]],
                (n[0] >> 1) & 0x3f,
                &n[2..],
            )
        } else {
            (vec![(n[0] & 0xe0) | 28], n[0] & 0x1f, &n[1..])
        };
        let mut first = true;
        while !data.is_empty() {
            let k = data.len().min(mtu);
            let mut fu = typ;
            if first {
                fu |= 0x80;
            }
            if k == data.len() {
                fu |= 0x40;
            }
            let mut p = hdr.clone();
            p.push(fu);
            p.extend_from_slice(&data[..k]);
            out.push(RtpPayload {
                payload: p,
                marker: false,
            });
            data = &data[k..];
            first = false;
        }
    }
    if let Some(last) = out.last_mut() {
        last.marker = true;
    }
    out
}

/// Groups an Annex-B elementary stream into access units, starting a new
/// unit at each AUD (H.264 type 9 / H.265 type 35).
pub fn split_access_units(codec: Codec, stream: &[u8]) -> AccessUnits {
    let mut aus = Vec::new();
    let mut cur: Vec<Vec<u8>> = Vec::new();
    for n in split_annex_b(stream) {
        let t = nal_type(codec, n);
        if (codec == Codec::H264 && t == 9) || (codec == Codec::H265 && t == 35) {
            if !cur.is_empty() {
                aus.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(n.to_vec());
    }
    if !cur.is_empty() {
        aus.push(cur);
    }
    if aus.is_empty() {
        crate::logx::log("fake rtsp: no access units found");
    }
    aus
}
