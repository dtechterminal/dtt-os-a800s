//! The owner's start picture (API.md §10.7, CONTRACTS "Start picture"): shown on the camera's
//! screen while it starts, in place of the DTT OS start screen.
//!
//! The phone sends it ready to draw; camweb checks it whole, writes it atomically as
//! `<data>/start-picture.bin` and never looks inside again. The shell reads it once at its
//! start and checks it too, so a damaged file only means the DTT OS start screen. Nothing here
//! touches the bootloader's own logo (MISC).

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hyper::Request;
use hyper::body::Incoming;
use serde_json::{Value, json};

use super::http::{ApiError, HResult, internal, ok};
use super::{V1, ctx_of, store};
use crate::logx::log;
use crate::router::{BoxFut, Params, Req};
use crate::state::AppState;

/// The file, in camweb's data directory.
pub const FILE: &str = "start-picture.bin";
/// The panel the shell draws on.
pub const WIDTH: usize = 896;
/// See [`WIDTH`].
pub const HEIGHT: usize = 512;
const HEADER: usize = 20;
/// The length of every start picture: 688,148 bytes.
pub const FILE_BYTES: usize = HEADER + WIDTH * HEIGHT / 2 * 3;

/// Checks a whole file; the checksum of its pixels, or what is wrong.
fn check(b: &[u8]) -> Result<u32, &'static str> {
    if b.len() != FILE_BYTES {
        return Err("length");
    }
    let (head, pixels) = b.split_at(HEADER);
    if &head[..8] != b"DTTPIC01" || head[16..] != [0; 4] {
        return Err("header");
    }
    let size = [(WIDTH as u16).to_le_bytes(), (HEIGHT as u16).to_le_bytes()].concat();
    if head[8..12] != size {
        return Err("size");
    }
    let crc = u32::from_le_bytes([head[12], head[13], head[14], head[15]]);
    let mut h = flate2::Crc::new();
    h.update(pixels);
    (h.sum() == crc).then_some(crc).ok_or("checksum")
}

fn path(v1: &V1) -> PathBuf {
    v1.cfg.data_dir.join(FILE)
}

/// The checksum of the stored picture, from its header alone.
fn stored(p: &Path) -> Option<u32> {
    let mut f = std::fs::File::open(p).ok()?;
    if f.metadata().ok()?.len() != FILE_BYTES as u64 {
        return None;
    }
    let mut head = [0; HEADER];
    f.read_exact(&mut head).ok()?;
    head.starts_with(b"DTTPIC01")
        .then(|| u32::from_le_bytes([head[12], head[13], head[14], head[15]]))
}

fn document(v1: &V1) -> Value {
    json!({
        "id": stored(&path(v1)).map(|c| format!("{c:08x}")),
        "width": WIDTH, "height": HEIGHT, "bytes": FILE_BYTES,
    })
}

/// `GET /api/v1/start-picture`.
pub fn status(s: &AppState, _: &Req) -> HResult {
    s.v1.need("start_picture")?;
    ok(&document(&s.v1))
}

/// `DELETE /api/v1/start-picture`: the DTT OS start screen again.
pub fn reset(s: &AppState, _: &Req) -> HResult {
    s.v1.need("start_picture")?;
    remove(&s.v1).map_err(|e| internal(format!("start picture: {e}")))?;
    ok(&document(&s.v1))
}

fn remove(v1: &V1) -> io::Result<()> {
    match std::fs::remove_file(path(v1)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Factory reset: removes the picture.
pub fn factory_reset(v1: &V1) {
    if let Err(e) = remove(v1) {
        log(&format!("factory reset: start picture: {e}"));
    }
}

/// `PUT /api/v1/start-picture`, body the file. A picture that is there already is not written
/// again.
pub fn install(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("start_picture")?;
        let ctx = ctx_of(&req);
        let mut body = req.into_body();
        let buf = super::auth::read_body(&mut body, FILE_BYTES, s.v1.body_wait()).await?;
        if let Some(v) = &ctx.verified {
            v.check_body(&dtt_core::encoding::sha256(&buf))
                .map_err(ApiError::from)?;
        }
        let st = s.clone();
        let doc = tokio::task::spawn_blocking(move || {
            let v1 = &st.v1;
            let crc = check(&buf).map_err(|why| {
                ApiError::new(400, "bad_picture", format!("start picture refused: {why}"))
                    .details(json!({ "reason": why }))
            })?;
            let p = path(v1);
            if std::fs::read(&p).is_ok_and(|b| b == buf) {
                return Ok(document(v1));
            }
            store::write_atomic(&p, &buf).map_err(|e| {
                log(&format!("start picture: {e}"));
                internal(format!("start picture: {e}"))
            })?;
            log(&format!("start picture: installed {crc:08x}"));
            Ok::<_, ApiError>(document(v1))
        })
        .await
        .map_err(|_| internal("internal error"))??;
        ok(&doc)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contract's test picture (CONTRACTS "Start picture"), as shell/src/startpic.rs and
    /// the app make it.
    pub fn vector() -> Vec<u8> {
        let px = |x: usize, y: usize| [(x / 56) as u8, (y / 32) as u8, ((x + y) % 16) as u8];
        let mut b = b"DTTPIC01".to_vec();
        b.extend(896u16.to_le_bytes());
        b.extend(512u16.to_le_bytes());
        b.extend(0x085a_965d_u32.to_le_bytes());
        b.extend([0; 4]);
        for y in 0..HEIGHT {
            for x in (0..WIDTH).step_by(2) {
                let ([r0, g0, b0], [r1, g1, b1]) = (px(x, y), px(x + 1, y));
                b.extend([r0 << 4 | g0, b0 << 4 | r1, g1 << 4 | b1]);
            }
        }
        b
    }

    #[test]
    fn only_a_whole_picture_passes() {
        let good = vector();
        assert_eq!(check(&good), Ok(0x085a_965d));
        for (at, why) in [
            (0, "header"),
            (8, "size"),
            (12, "checksum"),
            (19, "header"),
            (FILE_BYTES - 1, "checksum"),
        ] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert_eq!(check(&bad), Err(why));
        }
        assert_eq!(check(&good[1..]), Err("length"));
    }
}
