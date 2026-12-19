//! The camera internals that the vendor CGI also uses: the nvconf settings
//! store, the cardv command FIFO and the SD card. All methods block (they run
//! processes or touch the SD card); call them from the blocking pool.

pub mod mock;
pub mod nvconf;
pub mod real;

use std::collections::BTreeMap;
use std::path::Path;

/// Errors are the user-visible message, as the Go `error` string was.
pub type DevResult<T> = Result<T, String>;

pub trait Device: Send + Sync {
    fn nv_get(&self, typ: i64, key: &str) -> DevResult<String>;
    fn nv_set(&self, typ: i64, key: &str, val: &str) -> DevResult<()>;
    fn nv_dump(&self, typ: i64) -> DevResult<BTreeMap<String, String>>;
    fn fifo(&self, cmd: &str) -> DevResult<()>;
    /// Sets the clock to `unix` seconds (the camera keeps local wall time).
    /// `display` is the same time as "2006-01-02 15:04:05".
    fn set_clock(&self, unix: i64, display: &str) -> DevResult<()>;
    fn reboot(&self) -> DevResult<()>;
    /// Restarts the recorder (stock cardv) through dtt-supervisor, for settings cardv reads
    /// only when it starts. Blocks until the supervisor answers (cardv stops in a few seconds).
    fn restart_recorder(&self) -> DevResult<()>;
    fn sd_root(&self) -> &Path;
    fn sd_mounted(&self) -> bool;
    fn rtsp_url(&self, cam: &str) -> String;
    fn fw_version(&self) -> String;
    /// (recording, known).
    fn recording(&self) -> (bool, bool);
    /// Seconds added to the system clock (mock mode simulates clock changes; 0 on the camera).
    fn clock_shift_s(&self) -> i64 {
        0
    }
}
