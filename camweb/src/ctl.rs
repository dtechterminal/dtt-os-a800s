//! Local control socket for the camera's display service (`shell`, not written yet).
//!
//! A Unix stream socket (default `/tmp/camweb.ctl`, mode 0600, so only camweb's user can
//! connect). One command per line, one JSON line back:
//!
//! | Command | Display action | Reply |
//! |---|---|---|
//! | `pair-open` | *Pair a phone* | `{"ok":true,"code":"123456","expires_in_s":120}` |
//! | `pair-close` | cancel pairing | `{"ok":true}` |
//! | `login-open` | *Sign in a browser* | `{"ok":true,"code":"654321","expires_in_s":120}` |
//! | `login-close` | cancel sign-in | `{"ok":true}` |
//! | `status` | | the display state (same as the display file) |
//! | `clients` | client list | `{"ok":true,"clients":[{"kid","kind","name"}]}` |
//! | `revoke <kid>` | revoke one | `{"ok":true}` or `{"ok":false,"error":"…"}` |
//! | `forget-all` | *Forget all* | `{"ok":true,"revoked":n}` |
//!
//! `camweb -ctl "<command>"` sends one command and prints the reply.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixListener;

use crate::logx::log;
use crate::state::AppState;
use crate::v1::{V1, control, pairing};

/// Runs one command against the running state.
pub fn command(v1: &V1, line: &str) -> Value {
    let mut it = line.split_whitespace();
    match (it.next().unwrap_or(""), it.next()) {
        ("pair-open", None) => {
            json!({"ok": true, "code": pairing::open_pairing(v1), "expires_in_s": 120})
        }
        ("pair-close", None) => {
            pairing::close_pairing(v1);
            json!({"ok": true})
        }
        ("login-open", None) => {
            json!({"ok": true, "code": pairing::open_login(v1), "expires_in_s": 120})
        }
        ("login-close", None) => {
            pairing::close_login(v1);
            json!({"ok": true})
        }
        ("status", None) => {
            let mut g = v1.lock();
            v1.display_state(&mut g)
        }
        ("clients", None) => {
            let g = v1.lock();
            let c: Vec<Value> = g
                .clients
                .iter()
                .map(|c| json!({"kid": c.kid, "kind": c.kind, "name": c.name}))
                .collect();
            json!({"ok": true, "clients": c})
        }
        ("revoke", Some(kid)) => {
            if control::revoke_kid(v1, kid) {
                json!({"ok": true})
            } else {
                json!({"ok": false, "error": "no such client"})
            }
        }
        ("forget-all", None) => json!({"ok": true, "revoked": control::forget_all(v1)}),
        _ => json!({"ok": false, "error": "unknown command"}),
    }
}

/// Serves the control socket until the task is dropped.
pub async fn serve(path: &Path, state: Arc<AppState>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                log(&format!("ctl: accept: {e}"));
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let st = state.clone();
        tokio::spawn(async move {
            let (rd, mut wr) = stream.into_split();
            let mut lines = tokio::io::BufReader::new(rd).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.len() > 256 {
                    break;
                }
                let st2 = st.clone();
                let reply = tokio::task::spawn_blocking(move || command(&st2.v1, line.trim()))
                    .await
                    .unwrap_or_else(|_| json!({"ok": false, "error": "internal"}));
                if wr.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        });
    }
}

/// Client mode: sends `cmd` and returns the reply line.
pub fn send(path: &Path, cmd: &str) -> std::io::Result<String> {
    let mut s = std::os::unix::net::UnixStream::connect(path)?;
    s.write_all(format!("{cmd}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    Ok(line)
}
