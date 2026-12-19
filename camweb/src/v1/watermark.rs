//! The clip watermark setting (API.md §10.1 `watermark`): the DTT OS logo in the corner of
//! every clip, or nothing.
//!
//! The choice is one word in `<data dir>/watermark` (`dtt` or `off`; missing means `dtt`).
//! `/usr/sbin/dtt-watermark` reads it each time the supervisor starts cardv and points
//! `/run/dtt/watermark` at the matching bitmaps, which the vendor image's
//! `bootconfig/bin/70mai*.bmp` links lead to (tools/fwpack/README.md). cardv loads the
//! bitmaps only when it starts (camera, lab14: a swapped link changed nothing until cardv
//! started again), so a change takes effect the next time the camera starts. camweb does not
//! restart cardv for it: a second cardv start in the same boot fails to mount the SD card
//! ("SD0=NEEDFORMAT") and the camera reset about 10 s later (docs/CAMERA-ISSUES.md R4).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::store::write_atomic;
use crate::logx::log;

/// The setting's id in `GET /api/v1/settings`.
pub const SETTING: &str = "watermark";
/// The file in the data directory.
pub const FILE: &str = "watermark";

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// Whether clips get the DTT OS logo (the default; only `off` turns it off).
pub fn is_on(data_dir: &Path) -> bool {
    std::fs::read_to_string(path(data_dir)).map_or(true, |s| s.trim() != "off")
}

/// Stores the choice for the next camera start; returns whether it changed.
pub fn set(data_dir: &Path, on: bool) -> Result<bool, String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if is_on(data_dir) == on {
        return Ok(false);
    }
    write_atomic(&path(data_dir), if on { b"dtt\n" } else { b"off\n" })
        .map_err(|e| format!("watermark: {e}"))?;
    log(&format!(
        "watermark: {} from the next camera start",
        if on { "DTT OS logo" } else { "off" }
    ));
    Ok(true)
}
