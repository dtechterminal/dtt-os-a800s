//! Live view from recorderd (Phase 2): recorderd already sends API.md §7 live frames on its
//! socket, so camweb relays them unchanged instead of remuxing cardv's RTSP stream
//! (docs/RECORDERD-VALIDATION.md G1).
//!
//! recorderd's framed mode (recorderd/src/ipc.rs): every message is
//! `[kind u8][length u32 BE][payload]`. camweb sends a `0x10` request `{"op":"live","camera":…}`;
//! recorderd answers with a `0x11` response, then live frames of kinds 1–5 until the connection
//! closes. A kind 4 frame is an error and ends the stream.

use std::path::Path;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;

/// Request frame.
const K_REQUEST: u8 = 0x10;
/// Response frame.
const K_RESPONSE: u8 = 0x11;
/// Largest frame accepted (a 4K key frame is well under this).
const MAX_FRAME: usize = 8 << 20;

/// Reads one frame; `None` at a clean end of the connection.
pub async fn read_frame(s: &mut UnixStream) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut h = [0u8; 5];
    match s.read_exact(&mut h).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame of {len} bytes"),
        ));
    }
    let mut payload = vec![0u8; len];
    s.read_exact(&mut payload).await?;
    Ok(Some((h[0], payload)))
}

/// Connects to recorderd and asks for `cam`'s live stream. Returns the connection, positioned
/// at the first live frame, or recorderd's error message.
pub async fn open_live(socket: &Path, cam: &str) -> Result<UnixStream, String> {
    let mut s = UnixStream::connect(socket)
        .await
        .map_err(|e| format!("recorderd: {e}"))?;
    let req = json!({"op": "live", "camera": cam}).to_string();
    let mut msg = vec![K_REQUEST];
    msg.extend_from_slice(&(req.len() as u32).to_be_bytes());
    msg.extend_from_slice(req.as_bytes());
    s.write_all(&msg)
        .await
        .map_err(|e| format!("recorderd: {e}"))?;
    match read_frame(&mut s).await {
        Ok(Some((K_RESPONSE, body))) => {
            let v: Value = serde_json::from_slice(&body).map_err(|_| "recorderd: bad response")?;
            if v.get("ok").and_then(Value::as_bool) == Some(true) {
                Ok(s)
            } else {
                Err(v
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("recorderd refused the live stream")
                    .to_owned())
            }
        }
        Ok(Some((k, _))) => Err(format!("recorderd: unexpected frame kind {k}")),
        Ok(None) => Err("recorderd closed the connection".into()),
        Err(e) => Err(format!("recorderd: {e}")),
    }
}

/// The message of a kind 4 error frame.
pub fn error_message(payload: &[u8]) -> String {
    serde_json::from_slice::<Value>(payload)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "live stream ended".into())
}
