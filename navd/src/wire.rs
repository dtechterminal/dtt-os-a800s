//! One message: the length of its JSON and of its bytes (u32 LE each), the JSON, the bytes.
//! A connection carries requests and one answer to each, in order.
//!
//! | Request (`op`) | Bytes | Answer | Bytes |
//! |---|---|---|---|
//! | `draw`: `view`, `night`, `route_seq`, `car`, `route` (bytes are the new route) | the route, or none | `outcome` (`drawn`, `no_map`, `failed`), `labels`, `credit` | the picture |
//! | `follow`: `number` | the route | `ok`, or `lost` (why) | the route |
//! | `fix`: `t`, `lat`, `lon`, `course`, `speed` | | `section`, `dist_m`, `say`, `arrived`, `limit_kmh`, or `lost` | the new route after a wrong turn |
//! | `check` | the route | `ok`, or `err` (`map`, `impossible`) | |
//! | `verify`: `id` | | `bytes`, or `err` (`unreadable`, `bad_pack`, `wrong_id`) | |

use std::io::{self, Read, Write};

use serde_json::Value;

/// JSON of one message at most.
pub const MAX_JSON: usize = 1 << 20;
/// Bytes of one message at most: a picture of the whole panel is 1.8 MB.
pub const MAX_BLOB: usize = 4 << 20;

/// Sends a message.
pub fn send(w: &mut impl Write, v: &Value, blob: &[u8]) -> io::Result<()> {
    let json = v.to_string();
    if json.len() > MAX_JSON || blob.len() > MAX_BLOB {
        return Err(io::Error::other("message too long"));
    }
    let mut head = Vec::with_capacity(8 + json.len());
    head.extend_from_slice(&(json.len() as u32).to_le_bytes());
    head.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    head.extend_from_slice(json.as_bytes());
    w.write_all(&head)?;
    w.write_all(blob)
}

/// Reads a message, its bytes into `blob` (whose memory is used again); `None` when the other
/// side is done.
pub fn recv(r: &mut impl Read, blob: &mut Vec<u8>) -> io::Result<Option<Value>> {
    let mut head = [0u8; 8];
    match r.read(&mut head[..1]) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) => return Err(e),
    }
    r.read_exact(&mut head[1..])?;
    let n =
        |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]) as usize;
    let (json, bytes) = (n(0), n(4));
    if json > MAX_JSON || bytes > MAX_BLOB {
        return Err(io::Error::other("message too long"));
    }
    let mut text = vec![0; json];
    r.read_exact(&mut text)?;
    blob.resize(bytes, 0);
    r.read_exact(blob)?;
    serde_json::from_slice(&text)
        .map(Some)
        .map_err(|e| io::Error::other(e.to_string()))
}
