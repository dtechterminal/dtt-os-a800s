//! The real A800S (camweb runs on the camera as root).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use super::nvconf::{parse_nv_dump, parse_nv_get, valid_nv_token};
use super::{DevResult, Device};
use crate::httputil::path_clean;
use crate::sys::{go_errno, path_err, set_clock, sync};

pub struct RealDevice {
    sd: PathBuf,
    rtsp_host: String,
    fifo_path: PathBuf,
    /// Serialises nvconf writes and FIFO commands.
    mu: Mutex<()>,
}

impl RealDevice {
    pub fn new(sd: &str, rtsp_host: &str) -> RealDevice {
        RealDevice {
            sd: PathBuf::from(sd),
            rtsp_host: rtsp_host.to_string(),
            fifo_path: PathBuf::from("/tmp/cardv_fifo"),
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
        let name = Path::new(if typ == 1 {
            "/config/net_config.bin"
        } else {
            "/config/cgi_config.bin"
        });
        let b = std::fs::read(name).map_err(|e| path_err("open", name, &e))?;
        Ok(parse_nv_dump(&b))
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
        set_clock(unix).map_err(|e| go_errno(&e))
    }

    fn reboot(&self) -> DevResult<()> {
        sync();
        Command::new("reboot")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("exec: \"reboot\": {}", go_errno(&e)))
    }

    /// `{"op":"restart","name":"cardv"}` on dtt-supervisor's control socket
    /// (supervisor/README.md "Control socket"; services.toml lets camweb ask for it).
    fn restart_recorder(&self) -> DevResult<()> {
        supervisor_call(r#"{"op":"restart","name":"cardv"}"#)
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

/// dtt-supervisor's control socket.
pub const SUPERVISOR_SOCKET: &str = "/run/dtt/supervisor.sock";

/// Sends one request line to dtt-supervisor and checks its `{"ok": …}` reply.
fn supervisor_call(req: &str) -> DevResult<()> {
    use std::io::{BufRead as _, BufReader, Write as _};
    let mut s = std::os::unix::net::UnixStream::connect(SUPERVISOR_SOCKET)
        .map_err(|e| format!("supervisor: {e}"))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .map_err(|e| format!("supervisor: {e}"))?;
    s.write_all(format!("{req}\n").as_bytes())
        .map_err(|e| format!("supervisor: {e}"))?;
    let mut line = String::new();
    BufReader::new(&s)
        .read_line(&mut line)
        .map_err(|e| format!("supervisor: {e}"))?;
    let v: serde_json::Value =
        serde_json::from_str(&line).map_err(|e| format!("supervisor: {e}"))?;
    if v["ok"] == true {
        Ok(())
    } else {
        Err(format!(
            "supervisor: {}",
            v["error"].as_str().unwrap_or("refused")
        ))
    }
}
