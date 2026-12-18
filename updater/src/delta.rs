//! zstd payloads and zstd deltas, decoded with `ruzstd` (pure Rust, MIT).
//!
//! A delta (`algo: "zstd-patch"`) is one zstd frame compressed with the base
//! content as a raw-content prefix, as `zstd --patch-from=BASE NEW` writes it
//! (and `dtt-release` through libzstd's `ZSTD_CCtx_refPrefix`). Decoding needs the
//! same base as the decoder's history.
//!
//! `ruzstd` 0.9.1 has no constructor for a raw-content dictionary, but its
//! `Dictionary` has public fields. So we parse a minimal formatted dictionary
//! (magic, id, entropy tables, repeat offsets, no content) and then set its
//! content to the base and its repeat offsets to 1, 4, 8, which is exactly the
//! starting state the zstd format defines for raw-content dictionaries. The
//! entropy tables are never used: a frame made with a raw prefix cannot start
//! with "repeat" tables because the encoder had none (libzstd marks them
//! `repeat_none`), so every table the frame uses is defined in the frame.
//! `tests/delta.rs` checks this against frames made by the zstd CLI.

use std::io::{Read, Write};

use ruzstd::decoding::{BlockDecodingStrategy, Dictionary, FrameDecoder};

use crate::error::{Code, Result, UpdateError, err};

/// Dictionary id we register the base under (never on the wire).
const BASE_DICT_ID: u32 = 0x4454_5431; // "DTT1"
/// Default decoder window cap. A slot image is at most ~9 MiB and `--patch-from`
/// sets the window to cover the base, so 32 MiB leaves room; the camera has
/// about 120 MB for Linux (PLAN §2).
pub const DEFAULT_MAX_WINDOW: u64 = 32 * 1024 * 1024;

/// Magic, a dummy id, entropy tables, repeat offsets 1/4/8; no content.
/// The tables (86 bytes) come from a dictionary `zstd --train` produced from
/// synthetic text; they only need to parse (see the module comment).
fn raw_dictionary_header() -> Vec<u8> {
    const TABLES: [u8; 86] = [
        0x16, 0x10, 0xe8, 0xb2, 0x71, 0x00, 0x00, 0x00, 0x00, 0x54, 0x54, 0xd5, 0x82, 0x8b, 0x94,
        0x92, 0x94, 0x49, 0xa6, 0x31, 0xca, 0x3a, 0x01, 0xe3, 0x00, 0x00, 0x14, 0x10, 0x0c, 0x08,
        0xc5, 0xd2, 0x61, 0x89, 0x35, 0x00, 0x04, 0xc0, 0x05, 0x8d, 0x28, 0x1f, 0xce, 0x1c, 0x32,
        0xc8, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf4, 0xf0, 0xd3, 0x0b, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let mut d = Vec::with_capacity(8 + TABLES.len() + 12);
    d.extend_from_slice(&[0x37, 0xA4, 0x30, 0xEC]);
    d.extend_from_slice(&BASE_DICT_ID.to_le_bytes());
    d.extend_from_slice(&TABLES);
    for rep in [1u32, 4, 8] {
        d.extend_from_slice(&rep.to_le_bytes());
    }
    d
}

/// A reader that can tell whether more input follows (frames back to back).
struct Peek<R> {
    inner: R,
    byte: Option<u8>,
}

impl<R: Read> Peek<R> {
    fn at_eof(&mut self) -> std::io::Result<bool> {
        if self.byte.is_some() {
            return Ok(false);
        }
        let mut b = [0u8; 1];
        loop {
            match self.inner.read(&mut b) {
                Ok(0) => return Ok(true),
                Ok(_) => {
                    self.byte = Some(b[0]);
                    return Ok(false);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl<R: Read> Read for Peek<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if let Some(b) = self.byte.take() {
            buf[0] = b;
            return Ok(1);
        }
        self.inner.read(buf)
    }
}

fn zerr(e: impl std::fmt::Display) -> UpdateError {
    UpdateError::new(Code::BadHash, format!("zstd: {e}"))
}

/// Decodes zstd `src` into `out`, at most `max_out` bytes. With `base`, `src` must
/// be exactly one frame made against that base. Returns the bytes written.
pub fn decode_zstd<R: Read, W: Write + ?Sized>(
    src: R,
    base: Option<Vec<u8>>,
    out: &mut W,
    max_out: u64,
    max_window: u64,
) -> Result<u64> {
    let mut src = Peek {
        inner: src,
        byte: None,
    };
    let mut fd = FrameDecoder::new();
    fd.set_max_window_size(max_window);
    let is_delta = base.is_some();
    if let Some(content) = base {
        let mut dict = Dictionary::decode_dict(&raw_dictionary_header()).map_err(zerr)?;
        dict.id = BASE_DICT_ID;
        dict.dict_content = content;
        dict.offset_hist = [1, 4, 8];
        fd.add_dict(dict).map_err(zerr)?;
    }
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    let mut frames = 0u32;
    while !src.at_eof()? {
        if is_delta && frames == 1 {
            return err(Code::BadHash, "a delta must be a single zstd frame");
        }
        fd.reset(&mut src).map_err(zerr)?;
        if is_delta {
            fd.force_dict(BASE_DICT_ID).map_err(zerr)?;
        }
        loop {
            fd.decode_blocks(&mut src, BlockDecodingStrategy::UptoBytes(1 << 20))
                .map_err(zerr)?;
            loop {
                let n = fd.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                written += n as u64;
                if written > max_out {
                    return err(
                        Code::BadHash,
                        "decoded content is larger than the manifest says",
                    );
                }
                out.write_all(&buf[..n])?;
            }
            if fd.is_finished() {
                break;
            }
        }
        frames += 1;
    }
    if frames == 0 {
        return err(Code::BadHash, "empty zstd payload");
    }
    Ok(written)
}
