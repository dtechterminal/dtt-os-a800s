//! The real A800S (camweb runs as its own user; as root when started from the card on stock
//! firmware).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use super::nvconf::{nv_store_paths, parse_nv_get, read_nv_store, valid_nv_token};
use super::{DevResult, Device};
use crate::httputil::path_clean;
use crate::sys::{go_errno, path_err, set_clock, sync};
use crate::v1::updater::ask_supervisor;

pub struct RealDevice {
    sd: PathBuf,
    rtsp_host: String,
    fifo_path: PathBuf,
    /// dtt-supervisor's control socket: it reboots the camera for camweb.
    supervisor: PathBuf,
    /// Serialises nvconf writes and FIFO commands.
    mu: Mutex<()>,
}

impl RealDevice {
    pub fn new(sd: &str, rtsp_host: &str, supervisor: PathBuf) -> RealDevice {
        RealDevice {
            sd: PathBuf::from(sd),
            rtsp_host: rtsp_host.to_string(),
            fifo_path: PathBuf::from("/tmp/cardv_fifo"),
            supervisor,
            mu: Mutex::new(()),
        }
    }
}

fn nvconf_bin() -> &'static str {
    ["/customer/wifi/nvconf", "/usr/bin/nvconf", "/bin/nvconf"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("nvconf")
}

fn nvconf(args: &[&str]) -> Command {
    let mut c = Command::new(nvconf_bin());
    c.args(args)
        .env("PATH", "/sbin:/bin:/customer/wifi:/usr/bin:/usr/sbin")
        .env("LD_LIBRARY_PATH", NVCONF_LIBS);
    c
}

/// Where the stock `nvconf` finds its C library: the stock rootfs has it in `/lib`; DTT OS keeps
/// the vendor userland's libraries (glibc, libpthread) in `/customer/.vendor/lib`.
const NVCONF_LIBS: &str = "/lib:/customer/wifi/lib:/customer/.vendor/lib";

/// `/tmp/rec_status` as the stock recorder writes it: `1` while recording, followed by a NUL
/// byte (`"1\0"`), so whitespace trimming alone is not enough.
pub fn rec_status_on(raw: &[u8]) -> bool {
    String::from_utf8_lossy(raw).trim_matches(|c: char| c.is_whitespace() || c == '\0') == "1"
}

/// exec.ExitError text: "exit status N" (or the signal).
fn exit_text(st: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt as _;
    match (st.code(), st.signal()) {
        (Some(c), _) => format!("exit status {c}"),
        (None, Some(s)) => format!("signal: {s}"),
        _ => st.to_string(),
    }
}

impl Device for RealDevice {
    fn nv_get(&self, typ: i64, key: &str) -> DevResult<String> {
        if !valid_nv_token(key) {
            return Err(format!("invalid key {key:?}"));
        }
        let out = nvconf(&["get", &typ.to_string(), key])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|e| format!("nvconf get {key}: exec: {}", go_errno(&e)))?;
        if !out.status.success() {
            return Err(format!("nvconf get {key}: {}", exit_text(out.status)));
        }
        let v = parse_nv_get(key, &String::from_utf8_lossy(&out.stdout));
        if v.to_lowercase().contains("no this key") {
            return Ok(String::new());
        }
        Ok(v)
    }

    fn nv_set(&self, typ: i64, key: &str, val: &str) -> DevResult<()> {
        if !valid_nv_token(key) {
            return Err(format!("invalid key {key:?}"));
        }
        if !val.is_empty() && !valid_nv_token(val) {
            return Err(format!("invalid value {val:?}"));
        }
        let _g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let out = nvconf(&["set", &typ.to_string(), key, val])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("nvconf set {key}: exec: {}", go_errno(&e)))?;
        if !out.status.success() {
            let mut combined = out.stdout;
            combined.extend_from_slice(&out.stderr);
            return Err(format!(
                "nvconf set {key}: {} {}",
                exit_text(out.status),
                String::from_utf8_lossy(&combined).trim()
            ));
        }
        Ok(())
    }

    fn nv_dump(&self, typ: i64) -> DevResult<BTreeMap<String, String>> {
        // The live RAM copy (what cardv and nvconf edit), else the persisted one (A42).
        read_nv_store(Path::new("/"), typ).map_err(|e| {
            let name = nv_store_paths(Path::new("/"), typ)[1].clone();
            path_err("open", &name, &e)
        })
    }

    fn fifo(&self, cmd: &str) -> DevResult<()> {
        if cmd.contains(['\n', '\r']) {
            return Err("invalid fifo command".into());
        }
        let _g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        // Non-blocking open: fails at once instead of hanging when cardv
        // is not reading the FIFO.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.fifo_path)
            .map_err(|e| format!("cardv fifo: {}", path_err("open", &self.fifo_path, &e)))?;
        f.write_all(format!("{cmd}\n").as_bytes())
            .map_err(|e| path_err("write", &self.fifo_path, &e))
    }

    fn set_clock(&self, unix: i64, _display: &str) -> DevResult<()> {
        let before = crate::sys::unix_now();
        set_clock(unix).map_err(|e| go_errno(&e))?;
        // Each RTC write costs the recording a frame or two (CAMERA-ISSUES R21).
        if !dtt_core::clock::rtc_write(before, unix) {
            return Ok(());
        }
        // Best effort: the clock is set; the RTC keeps it for the next boot.
        let rtc = std::path::Path::new("/dev/rtc0");
        if let Err(e) = crate::sys::write_rtc(unix, rtc) {
            crate::logx::log(&format!("RTC {}: {e}", rtc.display()));
        }
        Ok(())
    }

    /// Through the supervisor (`reboot`, granted to camweb in services.toml), which stops the
    /// recorder cleanly first; init syncs after that (inittab). No sync here before asking: a
    /// hung card would keep the request from ever being sent. camweb's user may not signal
    /// init, so busybox `reboot` works only where camweb runs as root without a supervisor
    /// (started from the card on stock firmware); its exit status says so.
    fn reboot(&self) -> DevResult<()> {
        if self.supervisor.exists() {
            return ask_supervisor(&self.supervisor, "{\"op\":\"reboot\"}\n")
                .map_err(|e| e.to_string());
        }
        sync();
        match Command::new("reboot").stdin(Stdio::null()).status() {
            Ok(st) if st.success() => Ok(()),
            Ok(st) => Err(format!("reboot: {}", exit_text(st))),
            Err(e) => Err(format!("exec: \"reboot\": {}", go_errno(&e))),
        }
    }

    fn sd_root(&self) -> &Path {
        &self.sd
    }

    fn sd_mounted(&self) -> bool {
        let Ok(b) = std::fs::read("/proc/mounts") else {
            return false;
        };
        let needle = format!(" {} ", path_clean(&self.sd.to_string_lossy()));
        b.windows(needle.len()).any(|w| w == needle.as_bytes())
    }

    /// cardv's live555 serves `liveRTSP/av0` (front) and `av1` (rear); it logs both URLs at
    /// start ("using url rtsp://0.0.0.0/liveRTSP/av0"), and other channels answer 404.
    fn rtsp_url(&self, cam: &str) -> String {
        let ch = if cam == "rear" { 1 } else { 0 };
        format!("rtsp://{}/liveRTSP/av{ch}", self.rtsp_host)
    }

    fn fw_version(&self) -> String {
        if let Ok(b) = std::fs::read("/tmp/BanyaVersion") {
            let v = String::from_utf8_lossy(&b).trim().to_string();
            if !v.is_empty() {
                return v;
            }
        }
        self.nv_get(0, "Camera.Menu.FWversion").unwrap_or_default()
    }

    fn recording(&self) -> (bool, bool) {
        match std::fs::read("/tmp/rec_status") {
            Ok(b) => (rec_status_on(&b), true),
            Err(_) => (false, false),
        }
    }
}
