//! The language pack of the camera's own screen (API.md §10.8, CONTRACTS "Language packs"). The
//! firmware's screens are English; the phone carries the other languages and sends the one the
//! owner picks.
//!
//! camweb checks the pack's header and checksum, asks the shell what a pack must be made for,
//! writes it atomically as `<data>/language.dttlang` (one language at a time) and has the shell
//! read it. The shell checks all the rest, as it is what draws from it; a pack it refuses is
//! removed. Which language shows is the setting `language` ([`super::screen`]).

use std::io;
use std::path::Path;
use std::sync::Arc;

use hyper::Request;
use hyper::body::Incoming;
use serde_json::{Value, json};

use super::http::{ApiError, HResult, internal, ok};
use super::screen::LANGUAGES;
use super::{V1, ctx_of, store};
use crate::logx::log;
use crate::router::{BoxFut, Params, Req};
use crate::state::AppState;

/// The file, in camweb's data directory.
pub const FILE: &str = "language.dttlang";
/// The largest pack, as the shell has it (`shell/src/pack.rs`).
pub const MAX_BYTES: usize = 384 * 1024;
const HEADER: usize = 32;

/// What a pack's header says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub language: &'static str,
    /// The text styles it is made for.
    pub styles: String,
    /// Its checksum, which names it.
    pub id: String,
}

/// Checks a pack's header and checksum, or says what is wrong.
pub fn check(b: &[u8]) -> Result<Header, &'static str> {
    if b.len() <= HEADER {
        return Err("length");
    }
    if &b[..8] != b"DTTLNG01" {
        return Err("header");
    }
    let number = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let id = number(HEADER - 4);
    let mut crc = flate2::Crc::new();
    crc.update(&b[..HEADER - 4]);
    crc.update(&b[HEADER..]);
    if crc.sum() != id {
        return Err("checksum");
    }
    let code = std::str::from_utf8(&b[8..12]).unwrap_or_default();
    let language = LANGUAGES[1..]
        .iter()
        .find(|l| l.0 == code.trim_end_matches('\0'))
        .ok_or("language")?
        .0;
    Ok(Header {
        language,
        styles: format!("{:08x}", number(12)),
        id: format!("{id:08x}"),
    })
}

/// The stored pack's header, without a shell to ask (mock mode).
pub fn stored(data_dir: &Path) -> Option<Header> {
    check(&std::fs::read(data_dir.join(FILE)).ok()?).ok()
}

fn document(v1: &V1) -> Result<Value, ApiError> {
    let mut doc = v1.screen.pack()?;
    if let Some(o) = doc.as_object_mut() {
        o.remove("ok");
        o.insert("max_bytes".into(), MAX_BYTES.into());
    }
    Ok(doc)
}

/// `GET /api/v1/screen/language`.
pub fn status(s: &AppState, _: &Req) -> HResult {
    s.v1.need("screen_language")?;
    ok(&document(&s.v1)?)
}

fn refused(why: &str) -> ApiError {
    ApiError::new(
        400,
        "bad_language_pack",
        format!("language pack refused: {why}"),
    )
    .details(json!({ "reason": why }))
}

fn put(v1: &V1, pack: &[u8]) -> Result<Value, ApiError> {
    let h = check(pack).map_err(refused)?;
    let _one = v1.screen.packs();
    let now = document(v1)?;
    if now["id"] == h.id.as_str() {
        return Ok(now);
    }
    if now["styles"].as_str().is_some_and(|s| s != h.styles) {
        return Err(ApiError::new(
            409,
            "language_pack_version",
            "the pack is for another version of the camera's software",
        )
        .details(json!({"styles": now["styles"]})));
    }
    let path = v1.cfg.data_dir.join(FILE);
    store::write_atomic(&path, pack).map_err(|e| {
        log(&format!("language pack: {e}"));
        internal(format!("language pack: {e}"))
    })?;
    if let Some(why) = v1.screen.reload_pack()? {
        log(&format!("language pack: the screen refused it: {why}"));
        remove(v1);
        return Err(refused(&why));
    }
    log(&format!("language pack: {} {}", h.language, h.id));
    document(v1)
}

/// `PUT /api/v1/screen/language`, body the pack. A pack that is there already is not written
/// again.
pub fn install(s: Arc<AppState>, req: Request<Incoming>, _: Params) -> BoxFut {
    Box::pin(async move {
        s.v1.need("screen_language")?;
        let ctx = ctx_of(&req);
        let mut body = req.into_body();
        let buf = super::auth::read_body(&mut body, MAX_BYTES, s.v1.body_wait()).await?;
        if let Some(v) = &ctx.verified {
            v.check_body(&dtt_core::encoding::sha256(&buf))
                .map_err(ApiError::from)?;
        }
        let st = s.clone();
        let doc = tokio::task::spawn_blocking(move || put(&st.v1, &buf))
            .await
            .map_err(|_| internal("internal error"))??;
        ok(&doc)
    })
}

fn remove(v1: &V1) {
    match std::fs::remove_file(v1.cfg.data_dir.join(FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => log(&format!("language pack: {e}")),
        _ => {}
    }
    // The screen should not offer it any more; it says "no file", which is the point.
    let _ = v1.screen.reload_pack();
}

/// Factory reset: the screen is English again and the pack goes.
pub fn factory_reset(v1: &V1) {
    if !v1.has("screen_language") {
        return;
    }
    let _one = v1.screen.packs();
    if let Err(e) = v1.screen.english() {
        log(&format!("factory reset: language: {e:?}"));
    }
    remove(v1);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The packs the app carries pass; a changed byte anywhere does not.
    #[test]
    fn the_apps_packs_pass() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../shell/packs");
        for (code, _) in &LANGUAGES[1..] {
            let pack = std::fs::read(format!("{dir}/{code}.dttlang")).unwrap();
            assert!(pack.len() <= MAX_BYTES);
            assert_eq!(check(&pack).unwrap().language, *code);
            for (at, why) in [
                (0, "header"),
                (8, "checksum"),
                (28, "checksum"),
                (pack.len() - 1, "checksum"),
            ] {
                let mut bad = pack.clone();
                bad[at] ^= 1;
                assert_eq!(check(&bad), Err(why), "{code}: byte {at}");
            }
            assert_eq!(check(&pack[..HEADER]), Err("length"));
        }
    }
}
