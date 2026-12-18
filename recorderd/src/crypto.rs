//! S7 prototype (feature `encryption`, off by default): per-fragment ChaCha20-Poly1305 for
//! clips. Design in README.md, "S7: encrypted recordings". Not optimised: a separate
//! measurement decides whether the CPU cost fits (PLAN §7: under 15% for our services).
//!
//! File layout (`.dtte`):
//!
//! ```text
//! header  32 bytes: "DTTE1\0\0\0" | file_id (16 random bytes) | key_id (8 bytes)
//! record  len u32 BE (ciphertext + 16-byte tag) | index u32 BE | ciphertext | tag
//! ```
//!
//! - Record 0 is the init segment, then one record per `moof`+`mdat`, written with the same
//!   single `write` + fsync policy as plain clips. A power cut leaves a valid prefix of
//!   records, and the decrypted prefix is a playable fMP4 prefix.
//! - Per-file key: HKDF-SHA256(recording key, salt = file_id, info = "dtt-clip-v1"). The
//!   nonce is the record index (big-endian, zero-padded to 12 bytes); keys are never reused
//!   across files, so index nonces are unique per key.
//! - AAD = header ‖ index: records cannot be moved between files or reordered.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

/// Magic.
pub const MAGIC: &[u8; 8] = b"DTTE1\0\0\0";
/// Header length.
pub const HEADER_LEN: usize = 32;
const TAG: usize = 16;

fn file_cipher(recording_key: &[u8; 32], file_id: &[u8; 16]) -> ChaCha20Poly1305 {
    let hk = Hkdf::<Sha256>::new(Some(file_id), recording_key);
    let mut k = Zeroizing::new([0u8; 32]);
    hk.expand(b"dtt-clip-v1", &mut *k)
        .expect("32 bytes is a valid HKDF length");
    ChaCha20Poly1305::new(&Key::from(*k))
}

fn nonce(index: u32) -> Nonce {
    let mut n = [0u8; 12];
    n[8..].copy_from_slice(&index.to_be_bytes());
    Nonce::from(n)
}

fn aad(header: &[u8], index: u32) -> Vec<u8> {
    let mut a = header.to_vec();
    a.extend_from_slice(&index.to_be_bytes());
    a
}

/// Seals one file's records.
pub struct Sealer {
    cipher: ChaCha20Poly1305,
    header: [u8; HEADER_LEN],
    next: u32,
}

impl Sealer {
    /// New file: random `file_id`.
    pub fn new(recording_key: &[u8; 32], key_id: &[u8; 8]) -> Self {
        let file_id: [u8; 16] = dtt_core::encoding::random_bytes();
        let mut header = [0u8; HEADER_LEN];
        header[..8].copy_from_slice(MAGIC);
        header[8..24].copy_from_slice(&file_id);
        header[24..].copy_from_slice(key_id);
        Self {
            cipher: file_cipher(recording_key, &file_id),
            header,
            next: 0,
        }
    }

    /// The header (written first).
    pub fn header(&self) -> &[u8; HEADER_LEN] {
        &self.header
    }

    /// Seals the next fragment (record 0 = init segment).
    pub fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let i = self.next;
        self.next += 1;
        let ct = self
            .cipher
            .encrypt(
                &nonce(i),
                Payload {
                    msg: plaintext,
                    aad: &aad(&self.header, i),
                },
            )
            .expect("ChaCha20-Poly1305 encryption cannot fail for these sizes");
        let mut out = Vec::with_capacity(8 + ct.len());
        out.extend_from_slice(&(ct.len() as u32).to_be_bytes());
        out.extend_from_slice(&i.to_be_bytes());
        out.extend_from_slice(&ct);
        out
    }
}

/// Why opening stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// Every record opened.
    End,
    /// The file ends inside a record (power cut): everything before it is returned.
    Truncated,
    /// A record failed authentication or is out of order: tampered or damaged.
    Bad(u32),
    /// Not a DTTE1 file or wrong key id.
    BadHeader,
}

/// Opens a whole file in memory: the plaintext fragments in order, and why it stopped.
pub fn open(recording_key: &[u8; 32], key_id: &[u8; 8], file: &[u8]) -> (Vec<Vec<u8>>, Stop) {
    if file.len() < HEADER_LEN || &file[..8] != MAGIC || &file[24..32] != key_id {
        return (Vec::new(), Stop::BadHeader);
    }
    let header = &file[..HEADER_LEN];
    let file_id: [u8; 16] = header[8..24].try_into().expect("16 bytes");
    let cipher = file_cipher(recording_key, &file_id);
    let mut out = Vec::new();
    let mut pos = HEADER_LEN;
    let mut i = 0u32;
    while pos < file.len() {
        let Some(h) = file.get(pos..pos + 8) else {
            return (out, Stop::Truncated);
        };
        let len = u32::from_be_bytes(h[..4].try_into().expect("4")) as usize;
        let idx = u32::from_be_bytes(h[4..].try_into().expect("4"));
        if idx != i || len < TAG {
            return (out, Stop::Bad(i));
        }
        let Some(ct) = file.get(pos + 8..pos + 8 + len) else {
            return (out, Stop::Truncated);
        };
        match cipher.decrypt(
            &nonce(i),
            Payload {
                msg: ct,
                aad: &aad(header, i),
            },
        ) {
            Ok(p) => out.push(p),
            Err(_) => return (out, Stop::Bad(i)),
        }
        pos += 8 + len;
        i += 1;
    }
    (out, Stop::End)
}
