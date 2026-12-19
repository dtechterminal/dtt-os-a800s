//! The clip watermark setting (API.md §10.1 `watermark`): the DTT OS logo in the corner of
//! every clip, or nothing.
//!
//! The choice is one word in `<data dir>/watermark` (`dtt` or `off`; missing means `dtt`).
//! `/usr/sbin/dtt-watermark` reads it each time the supervisor starts cardv and points
//! `/run/dtt/watermark` at the matching bitmaps, which the vendor image's
//! `bootconfig/bin/70mai*.bmp` links lead to (tools/fwpack/README.md). cardv loads the
//! bitmaps only when it starts, so a change restarts the recorder: front and rear stop
//! together and start again a few seconds later (D18 allows a whole-camera stop by the owner).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::V1;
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

/// Stores the choice. If it changed, restarts the recorder in the background (the supervisor
/// answers once cardv has stopped, which takes seconds) and returns true.
pub fn set(v1: &V1, on: bool) -> Result<bool, String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = &v1.cfg.data_dir;
    if is_on(dir) == on {
        return Ok(false);
    }
    write_atomic(&path(dir), if on { b"dtt\n" } else { b"off\n" })
        .map_err(|e| format!("watermark: {e}"))?;
    log(&format!(
        "watermark: {}; restarting the recorder",
        if on { "DTT OS logo" } else { "off" }
    ));
    let dev = v1.dev.clone();
    std::thread::spawn(move || {
        if let Err(e) = dev.restart_recorder() {
            log(&format!("watermark: recorder restart: {e}"));
        }
    });
    Ok(true)
}
