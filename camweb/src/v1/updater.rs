//! Client of `dtt-updater serve` (updater/README.md "Socket (for camweb)"): one JSON request
//! line, then progress lines (`{"event":"progress",…}`, install only) and one result line
//! (`{"ok":true,…}` or `{"ok":false,"code","error"}`).
//!
//! The updater runs on demand (services.toml, updater/README.md "On demand"): when its socket
//! does not answer, camweb asks the supervisor `{"op":"start","name":"updater"}` (rule
//! `start:updater`) and waits for the socket. Everything here blocks; callers run it on a
//! blocking thread.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The updater's socket on the camera.
pub const SOCKET: &str = "/run/dtt/updater.sock";
/// The staging directory in RAM: a tmpfs of its own that rcS mounts for camweb. The updater
/// accepts packages there, in [`DATA_STAGING`] and in `<sd>/.dtt-update` (`layout.toml`
/// `[paths] staging`).
pub const RAM_STAGING: &str = "/run/dtt-update";
/// The staging directory on `/data`, for an image without the one in RAM.
pub const DATA_STAGING: &str = "/data/update";
/// How long a start through the supervisor may take before the socket answers (the updater
/// runs its boot check first: a `fw_printenv`, `state.json`).
const START_WAIT: Duration = Duration::from_secs(15);

/// How camweb reaches the updater.
#[derive(Debug, Clone)]
pub struct UpdaterCfg {
    /// `dtt-updater serve`'s socket.
    pub socket: PathBuf,
    /// The supervisor's control socket, asked `start:updater` when the socket does not
    /// answer (`None`: the updater runs all the time, or tests).
    pub supervisor: Option<PathBuf>,
    /// Staging in RAM, used when it exists.
    pub ram_staging: Option<PathBuf>,
    /// Staging on `/data`, tried next; the card is the last (`None`: the card only).
    pub data_staging: Option<PathBuf>,
}

/// What a call can end in.
#[derive(Debug)]
pub enum CallError {
    /// No updater: the socket does not answer (and the supervisor could not start it).
    Unavailable(String),
    /// The updater answered `{"ok":false}` with this code and message.
    Failed { code: String, error: String },
    /// The connection ended before the result line (an install that reboots or restarts
    /// camweb ends this way after its `restarting` line), or the reply was not JSON.
    Broken(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unavailable(e) => write!(f, "updater unavailable: {e}"),
            CallError::Failed { code, error } => write!(f, "{code}: {error}"),
            CallError::Broken(e) => write!(f, "updater connection: {e}"),
        }
    }
}

/// Sends the supervisor one request line (supervisor/README.md "Control socket"). An error is
/// the connection's, or the supervisor's refusal.
pub fn ask_supervisor(supervisor: &Path, req: &str) -> std::io::Result<()> {
    let mut s = UnixStream::connect(supervisor)?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    s.write_all(req.as_bytes())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    match serde_json::from_str::<Value>(&line) {
        Ok(v) if v["ok"] == true => Ok(()),
        _ => Err(std::io::Error::other(format!(
            "supervisor: {}",
            line.trim()
        ))),
    }
}

/// Connects, starting the updater through the supervisor when its socket does not answer.
fn connect(cfg: &UpdaterCfg) -> Result<UnixStream, CallError> {
    let first = match UnixStream::connect(&cfg.socket) {
        Ok(s) => return Ok(s),
        Err(e) => e,
    };
    let Some(sup) = &cfg.supervisor else {
        return Err(CallError::Unavailable(format!(
            "{}: {first}",
            cfg.socket.display()
        )));
    };
    ask_supervisor(sup, "{\"op\":\"start\",\"name\":\"updater\"}\n")
        .map_err(|e| CallError::Unavailable(format!("start:updater: {e}")))?;
    let t0 = Instant::now();
    loop {
        match UnixStream::connect(&cfg.socket) {
            Ok(s) => return Ok(s),
            Err(e) if t0.elapsed() >= START_WAIT => {
                return Err(CallError::Unavailable(format!(
                    "{} after start:updater: {e}",
                    cfg.socket.display()
                )));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Sends `req` and returns the result line (`{"ok":true,…}`); progress lines go to
/// `on_event` as they come. `timeout`: the longest wait for any one line.
pub fn call(
    cfg: &UpdaterCfg,
    req: &Value,
    timeout: Duration,
    on_event: &mut dyn FnMut(&Value),
) -> Result<Value, CallError> {
    let mut s = connect(cfg)?;
    let broken = |e: std::io::Error| CallError::Broken(e.to_string());
    s.set_read_timeout(Some(timeout)).map_err(broken)?;
    s.set_write_timeout(Some(Duration::from_secs(10)))
        .map_err(broken)?;
    s.write_all(format!("{req}\n").as_bytes()).map_err(broken)?;
    let mut r = BufReader::new(s);
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).map_err(broken)? == 0 {
            return Err(CallError::Broken("closed before the result".into()));
        }
        let v: Value = serde_json::from_str(line.trim())
            .map_err(|e| CallError::Broken(format!("bad reply {:?}: {e}", line.trim())))?;
        if v.get("event").is_some() {
            on_event(&v);
            continue;
        }
        if v["ok"] == true {
            return Ok(v);
        }
        return Err(CallError::Failed {
            code: v["code"].as_str().unwrap_or("io").to_owned(),
            error: v["error"].as_str().unwrap_or("").to_owned(),
        });
    }
}

/// `{"op":"status"}`.
pub fn status(cfg: &UpdaterCfg) -> Result<Value, CallError> {
    call(
        cfg,
        &json!({"op": "status"}),
        Duration::from_secs(10),
        &mut |_| {},
    )
}

/// `{"op":"verify","path"}`: reads and checks the whole package (signature, product, counter,
/// armed for a slot package). Returns the result line (`version`).
pub fn verify(cfg: &UpdaterCfg, path: &Path) -> Result<Value, CallError> {
    call(
        cfg,
        &json!({"op": "verify", "path": path}),
        Duration::from_secs(300),
        &mut |_| {},
    )
}

/// `{"op":"remove_addon","name"}`.
pub fn remove_addon(cfg: &UpdaterCfg, name: &str) -> Result<Value, CallError> {
    call(
        cfg,
        &json!({"op": "remove_addon", "name": name}),
        Duration::from_secs(30),
        &mut |_| {},
    )
}

/// `{"op":"install","path"}`: progress lines to `on_event`, then the result: `state`
/// `idle` (services restarted) or `restarting` (a slot install; the updater reboots next).
pub fn install(
    cfg: &UpdaterCfg,
    path: &Path,
    on_event: &mut dyn FnMut(&Value),
) -> Result<Value, CallError> {
    call(
        cfg,
        &json!({"op": "install", "path": path}),
        Duration::from_secs(600),
        on_event,
    )
}
