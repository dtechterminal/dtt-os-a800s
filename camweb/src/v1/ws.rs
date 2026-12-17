//! The server half of RFC 6455 that the events socket needs: the `Sec-WebSocket-Accept`
//! key, unmasked server frames (text, pong, close) and reading masked client frames.
//! Clients send nothing but control frames (API.md §5), so client messages are read only to
//! be counted and dropped; their payload is capped at [`MAX_CLIENT_PAYLOAD`].

use std::io;

use base64::Engine as _;
use sha1::{Digest as _, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt as _};

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

/// Largest client frame payload accepted (anything bigger closes with 1009).
pub const MAX_CLIENT_PAYLOAD: u64 = 16 * 1024;

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// `Sec-WebSocket-Accept` for a `Sec-WebSocket-Key`.
pub fn accept_key(key: &str) -> String {
    let mut h = Sha1::new();
    h.update(key.trim().as_bytes());
    h.update(GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(h.finalize())
}

/// True for a syntactically valid `Sec-WebSocket-Key` (base64 of 16 bytes).
pub fn valid_key(key: &str) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(key.trim())
        .is_ok_and(|b| b.len() == 16)
}

/// One unmasked server frame (FIN set).
pub fn encode(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let n = payload.len();
    let mut out = Vec::with_capacity(n + 10);
    out.push(0x80 | opcode);
    if n < 126 {
        out.push(n as u8);
    } else if n <= 0xffff {
        out.push(126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// A close frame with a status code and a short reason.
pub fn close_frame(code: u16, reason: &str) -> Vec<u8> {
    let mut p = code.to_be_bytes().to_vec();
    p.extend_from_slice(&reason.as_bytes()[..reason.len().min(120)]);
    encode(OP_CLOSE, &p)
}

/// A frame read from the client.
#[derive(Debug, PartialEq, Eq)]
pub struct ClientFrame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

/// Why reading failed: an I/O error or EOF, or a protocol violation to answer with a close
/// code.
#[derive(Debug)]
pub enum ReadError {
    Io(io::Error),
    Protocol(u16),
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> ReadError {
        ReadError::Io(e)
    }
}

/// Reads one client frame. Client frames must be masked (1002 otherwise); control frames
/// must be final and at most 125 bytes; payloads above [`MAX_CLIENT_PAYLOAD`] get 1009.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<ClientFrame, ReadError> {
    let mut h = [0u8; 2];
    r.read_exact(&mut h).await?;
    let fin = h[0] & 0x80 != 0;
    if h[0] & 0x70 != 0 {
        return Err(ReadError::Protocol(1002)); // no extensions negotiated
    }
    let opcode = h[0] & 0x0f;
    let masked = h[1] & 0x80 != 0;
    let mut len = u64::from(h[1] & 0x7f);
    if len == 126 {
        let mut b = [0u8; 2];
        r.read_exact(&mut b).await?;
        len = u64::from(u16::from_be_bytes(b));
    } else if len == 127 {
        let mut b = [0u8; 8];
        r.read_exact(&mut b).await?;
        len = u64::from_be_bytes(b);
    }
    if !masked {
        return Err(ReadError::Protocol(1002));
    }
    let control = opcode & 0x8 != 0;
    if control && (!fin || len > 125) {
        return Err(ReadError::Protocol(1002));
    }
    if !matches!(
        opcode,
        OP_CONT | OP_TEXT | OP_BINARY | OP_CLOSE | OP_PING | OP_PONG
    ) {
        return Err(ReadError::Protocol(1002));
    }
    if len > MAX_CLIENT_PAYLOAD {
        return Err(ReadError::Protocol(1009));
    }
    let mut mask = [0u8; 4];
    r.read_exact(&mut mask).await?;
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload).await?;
    for (i, b) in payload.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    Ok(ClientFrame {
        fin,
        opcode,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_example() {
        // RFC 6455 §1.3.
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert!(valid_key("dGhlIHNhbXBsZSBub25jZQ=="));
        assert!(!valid_key("abc"));
    }

    #[test]
    fn frame_lengths() {
        assert_eq!(encode(OP_TEXT, b"hi"), [0x81, 2, b'h', b'i']);
        let f = encode(OP_TEXT, &[0u8; 300]);
        assert_eq!(&f[..4], &[0x81, 126, 1, 44]);
        let f = encode(OP_TEXT, &[0u8; 70000]);
        assert_eq!(&f[..2], &[0x81, 127]);
        assert_eq!(close_frame(4002, "revoked")[..4], [0x88, 9, 0x0f, 0xa2]);
    }

    #[tokio::test]
    async fn reads_masked_frames() {
        let mask = [1u8, 2, 3, 4];
        let mut f = vec![0x89, 0x80 | 3];
        f.extend_from_slice(&mask);
        f.extend(b"abc".iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        let fr = read_frame(&mut &f[..]).await.unwrap();
        assert_eq!((fr.opcode, fr.payload.as_slice()), (OP_PING, &b"abc"[..]));
        // Unmasked client frame: protocol error.
        let r = read_frame(&mut &[0x81u8, 0][..]).await;
        assert!(matches!(r, Err(ReadError::Protocol(1002))));
    }
}
