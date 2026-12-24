//! Talking to `dtt-supervisor` (restart scopes and reboot). The protocol is the
//! supervisor's control socket (supervisor/README.md "Control socket"): one JSON
//! request line, one JSON response line, on `/run/dtt/supervisor.sock`.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::error::{Code, Result, UpdateError, err};

pub trait ServiceControl {
    /// Restarts one service (scope `service`).
    fn restart(&mut self, name: &str) -> Result<()>;
    /// Stops one service (an add-on that is removed).
    fn stop(&mut self, name: &str) -> Result<()>;
    /// Waits until `name` has run `window_s` seconds without exiting. False if it
    /// exited, was restarted or failed in that time.
    fn wait_healthy(&mut self, name: &str, window_s: u64) -> Result<bool>;
    /// True when every critical service has been up at least `min_uptime_s`.
    fn critical_healthy(&mut self, min_uptime_s: u64) -> Result<bool>;
    /// Clean reboot through the supervisor and init (scope `reboot`).
    fn reboot(&mut self) -> Result<()>;
}

#[derive(Debug, Deserialize)]
pub struct ServiceStatus {
    pub name: String,
    pub state: String,
    #[serde(default)]
    pub pid: Option<u32>,
    pub restarts: u32,
    #[serde(default)]
    pub uptime_s: Option<u64>,
    pub critical: bool,
}

#[derive(Debug, Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    services: Vec<ServiceStatus>,
}

pub struct SupervisorClient {
    pub socket: PathBuf,
}

impl Default for SupervisorClient {
    fn default() -> Self {
        SupervisorClient {
            socket: "/run/dtt/supervisor.sock".into(),
        }
    }
}

impl SupervisorClient {
    fn call(&self, request: &str) -> Result<Reply> {
        let mut s = std::os::unix::net::UnixStream::connect(&self.socket)?;
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        s.write_all(request.as_bytes())?;
        s.write_all(b"\n")?;
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line)?;
        let r: Reply = serde_json::from_str(&line)
            .map_err(|e| UpdateError::new(Code::Io, format!("supervisor: {e}")))?;
        if !r.ok {
            return err(
                Code::Io,
                format!("supervisor: {}", r.error.unwrap_or_default()),
            );
        }
        Ok(r)
    }

    pub fn status(&self) -> Result<Vec<ServiceStatus>> {
        Ok(self.call(r#"{"op":"status"}"#)?.services)
    }
}

impl ServiceControl for SupervisorClient {
    fn restart(&mut self, name: &str) -> Result<()> {
        let req = serde_json::json!({"op": "restart", "name": name}).to_string();
        self.call(&req).map(|_| ())
    }

    fn stop(&mut self, name: &str) -> Result<()> {
        let req = serde_json::json!({"op": "stop", "name": name}).to_string();
        self.call(&req).map(|_| ())
    }

    fn wait_healthy(&mut self, name: &str, window_s: u64) -> Result<bool> {
        let start = Instant::now();
        let mut first_restarts = None;
        loop {
            let st = self.status()?;
            let Some(s) = st.into_iter().find(|s| s.name == name) else {
                return err(Code::Io, format!("supervisor does not know {name}"));
            };
            let base = *first_restarts.get_or_insert(s.restarts);
            if s.restarts != base || s.state == "failed" || s.state == "backoff" {
                return Ok(false);
            }
            if s.state == "running" && s.uptime_s.unwrap_or(0) >= window_s {
                return Ok(true);
            }
            if start.elapsed() > Duration::from_secs(window_s * 3 + 30) {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn critical_healthy(&mut self, min_uptime_s: u64) -> Result<bool> {
        Ok(self
            .status()?
            .iter()
            .filter(|s| s.critical)
            .all(|s| s.state == "running" && s.uptime_s.unwrap_or(0) >= min_uptime_s))
    }

    fn reboot(&mut self) -> Result<()> {
        self.call(r#"{"op":"reboot"}"#).map(|_| ())
    }
}
