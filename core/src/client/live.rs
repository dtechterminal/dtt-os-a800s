//! Live view (§7): `GET /api/v1/live/{camera}` is one long streaming HTTP response (chunked
//! transfer encoding) carrying framed messages, exactly as camweb writes them
//! (`camweb/src/live/mod.rs`):
//!
//! ```text
//! repeat: [kind u8][length u32 big-endian][payload: length bytes]
//! ```
//!
//! | kind | payload | [`LiveMessage`] |
//! |---|---|---|
//! | 1 | JSON `{"codec","format","height","width"}` | `Meta` |
//! | 2 | MP4 init segment (`ftyp` + `moov`, one video track, timescale 90 000) | `Init` |
//! | 3 | media fragment (`moof` + `mdat`), one non-key access unit | `Fragment { key: false }` |
//! | 4 | §2.3 error object `{"error": {"code", "message"}}`; the stream ends | `Stopped` |
//! | 5 | media fragment of a key frame (a player can start or resync here) | `Fragment { key: true }` |
//!
//! camweb sends kind 1 and kind 2 at the first key frame, so the first fragment after an `Init`
//! is a key fragment; a new 1 + 2 pair follows whenever the parameter sets change. Fragment
//! sequence numbers restart at 1 and decode times at 0 after each `Init`. Unknown kinds are
//! skipped (§7: clients MUST ignore them). The chunked transfer encoding is HTTP framing only:
//! messages are not aligned to chunks, which the reader does not depend on.

use std::io::{self, Read};

use serde::Deserialize;
use serde_json::Value;

use super::net::SocketCloser;
use super::{ClientError, LiveMessage};

/// Kind 1: metadata.
pub const KIND_META: u8 = 1;
/// Kind 2: init segment.
pub const KIND_INIT: u8 = 2;
/// Kind 3: media fragment.
pub const KIND_FRAGMENT: u8 = 3;
/// Kind 4: error; the stream ends.
pub const KIND_ERROR: u8 = 4;
/// Kind 5: key-frame media fragment.
pub const KIND_KEY_FRAGMENT: u8 = 5;
/// Largest payload accepted. One access unit of the low-resolution stream is far smaller; this
/// only bounds the allocation for a corrupt length.
pub const MAX_PAYLOAD: u32 = 16 << 20;

/// Reads framed live messages from any byte stream (the HTTP body, or a test buffer).
#[derive(Debug)]
pub struct LiveReader<R> {
    r: R,
}

#[derive(Deserialize)]
struct MetaJson {
    #[serde(default)]
    codec: String,
    #[serde(default)]
    format: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
}

impl<R: Read> LiveReader<R> {
    /// Wraps a body positioned at a message boundary.
    pub fn new(r: R) -> Self {
        Self { r }
    }

    /// The next raw frame `(kind, payload)`, or `None` at a clean end of stream.
    pub fn next_frame(&mut self) -> Result<Option<(u8, Vec<u8>)>, ClientError> {
        let mut head = [0u8; 5];
        let mut got = 0;
        while got < head.len() {
            match self.r.read(&mut head[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => return Err(truncated()),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
        if len > MAX_PAYLOAD {
            return Err(ClientError::Protocol(format!(
                "live message of {len} bytes"
            )));
        }
        let mut payload = vec![0u8; len as usize];
        self.r
            .read_exact(&mut payload)
            .map_err(|e| match e.kind() {
                io::ErrorKind::UnexpectedEof => truncated(),
                _ => e.into(),
            })?;
        Ok(Some((head[0], payload)))
    }

    /// The next message, skipping unknown kinds; `None` at the end of the stream.
    pub fn next_message(&mut self) -> Result<Option<LiveMessage>, ClientError> {
        loop {
            let Some((kind, payload)) = self.next_frame()? else {
                return Ok(None);
            };
            if let Some(m) = decode(kind, payload)? {
                return Ok(Some(m));
            }
        }
    }
}

fn truncated() -> ClientError {
    ClientError::Protocol("live stream ended inside a message".into())
}

/// Decodes one frame; `None` for a kind this client does not know.
pub fn decode(kind: u8, payload: Vec<u8>) -> Result<Option<LiveMessage>, ClientError> {
    Ok(Some(match kind {
        KIND_META => {
            let m: MetaJson = serde_json::from_slice(&payload)
                .map_err(|e| ClientError::Protocol(format!("live metadata: {e}")))?;
            LiveMessage::Meta {
                codec: m.codec,
                format: m.format,
                width: m.width,
                height: m.height,
            }
        }
        KIND_INIT => LiveMessage::Init { bytes: payload },
        KIND_FRAGMENT | KIND_KEY_FRAGMENT => LiveMessage::Fragment {
            bytes: payload,
            key: kind == KIND_KEY_FRAGMENT,
        },
        KIND_ERROR => {
            let v: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
            // v1 error object; also the pre-v1 `{"error": "…"}` shape.
            let e = &v["error"];
            let (code, detail) = match e {
                Value::String(s) => ("unavailable".to_owned(), s.clone()),
                _ => (
                    e["code"].as_str().unwrap_or("unavailable").to_owned(),
                    e["message"].as_str().unwrap_or_default().to_owned(),
                ),
            };
            LiveMessage::Stopped { code, detail }
        }
        _ => return Ok(None),
    }))
}

/// An open live stream (from [`super::ApiClient::open_live`]).
///
/// [`Self::next_message`] blocks; [`Self::closer`] gives a handle that ends the stream from
/// another thread at once (it shuts the socket down, which wakes the blocked read).
pub struct LiveStream {
    pub(super) reader: LiveReader<Box<dyn Read + Send>>,
    pub(super) closer: SocketCloser,
}

impl std::fmt::Debug for LiveStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveStream").finish_non_exhaustive()
    }
}

impl LiveStream {
    /// Blocks for the next message. `None` when the stream ended: after a `Stopped` message,
    /// when the camera closed it, or after [`Self::close`]. Read errors are
    /// [`ClientError::Timeout`] (no data for `io_timeout`) or `Transport`.
    pub fn next_message(&mut self) -> Result<Option<LiveMessage>, ClientError> {
        if self.closer.is_closed() {
            return Ok(None);
        }
        match self.reader.next_message() {
            Err(_) if self.closer.is_closed() => Ok(None),
            r => r,
        }
    }

    /// A handle that closes this stream from any thread.
    pub fn closer(&self) -> SocketCloser {
        self.closer.clone()
    }

    /// Ends the stream (the camera then frees the viewer slot).
    pub fn close(&self) {
        self.closer.close();
    }
}

impl Drop for LiveStream {
    fn drop(&mut self) {
        // Do not let ureq try to drain an endless body into its pool.
        self.closer.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![kind];
        b.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        b.extend_from_slice(payload);
        b
    }

    /// Reads one byte per call, like a body that arrives in tiny chunks.
    struct Trickle(io::Cursor<Vec<u8>>);

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn frames_decode_in_order_and_unknown_kinds_are_skipped() {
        let mut b = Vec::new();
        b.extend(frame(
            1,
            br#"{"codec":"avc1.640033","format":"h264","height":360,"width":640,"x":1}"#,
        ));
        b.extend(frame(2, b"\0\0\0\x10ftypisom"));
        b.extend(frame(9, b"audio, later"));
        b.extend(frame(5, b"key"));
        b.extend(frame(3, b""));
        b.extend(frame(
            4,
            br#"{"error":{"code":"session_limit","message":"10 minutes"}}"#,
        ));
        b.extend(frame(4, br#"{"error":"old shape"}"#));
        let mut r = LiveReader::new(Trickle(io::Cursor::new(b)));
        let mut got = Vec::new();
        while let Some(m) = r.next_message().unwrap() {
            got.push(m);
        }
        assert_eq!(
            got,
            vec![
                LiveMessage::Meta {
                    codec: "avc1.640033".into(),
                    format: "h264".into(),
                    width: 640,
                    height: 360
                },
                LiveMessage::Init {
                    bytes: b"\0\0\0\x10ftypisom".to_vec()
                },
                LiveMessage::Fragment {
                    bytes: b"key".to_vec(),
                    key: true
                },
                LiveMessage::Fragment {
                    bytes: Vec::new(),
                    key: false
                },
                LiveMessage::Stopped {
                    code: "session_limit".into(),
                    detail: "10 minutes".into()
                },
                LiveMessage::Stopped {
                    code: "unavailable".into(),
                    detail: "old shape".into()
                },
            ]
        );
        assert!(r.next_message().unwrap().is_none(), "stays at the end");
    }

    #[test]
    fn truncated_oversized_and_bad_meta_are_protocol_errors() {
        let mut b = frame(3, b"abcdef");
        b.truncate(8);
        let e = LiveReader::new(io::Cursor::new(b)).next_message();
        assert!(matches!(e, Err(ClientError::Protocol(_))), "{e:?}");
        let e = LiveReader::new(io::Cursor::new(vec![3, 0, 0])).next_message();
        assert!(matches!(e, Err(ClientError::Protocol(_))), "{e:?}");
        let mut b = vec![3];
        b.extend_from_slice(&(MAX_PAYLOAD + 1).to_be_bytes());
        let e = LiveReader::new(io::Cursor::new(b)).next_message();
        assert!(matches!(e, Err(ClientError::Protocol(_))), "{e:?}");
        let e = LiveReader::new(io::Cursor::new(frame(1, b"not json"))).next_message();
        assert!(matches!(e, Err(ClientError::Protocol(_))), "{e:?}");
    }
}
