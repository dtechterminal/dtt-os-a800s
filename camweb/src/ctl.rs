//! Local control socket for the camera's display service (`shell`, not written yet).
//!
//! A Unix stream socket (default `/tmp/camweb.ctl`, mode 0600, so only camweb's user can
//! connect). One command per line, one JSON line back:
//!
//! | Command | Display action | Reply |
//! |---|---|---|
//! | `pair-open` | *Pair a phone* | `{"ok":true,"qr":"DTT1:…","code":"123456","ssid","passphrase","expires_in_s":120}` (`qr_error` instead of `qr` when the hotspot details are incomplete) |
//! | `pair-approve` | the button: *Approve* | `{"ok":true}`, or `{"ok":false,"error":"…"}` when no phone is waiting |
//! | `pair-deny` | the button: *Deny* | same |
//! | `pair-close` | cancel pairing | `{"ok":true}` |
//! | `login-open` | *Sign in a browser* | `{"ok":true,"code":"654321","expires_in_s":120}` |
//! | `login-close` | cancel sign-in | `{"ok":true}` |
//! | `status` | | the display state (same as the display file) |
//! | `clients` | client list | `{"ok":true,"clients":[{"kid","kind","name"}]}` |
//! | `revoke <kid>` | revoke one | `{"ok":true}` or `{"ok":false,"error":"…"}` |
//! | `forget-all` | *Forget all* | `{"ok":true,"revoked":n,"rotated":true}` (`rotated`: netd changed the Wi-Fi password; `false` also when netd did not answer or refused); `revoke` and `forget-all` add `"saved":false` when `/data` could not be written: the keys are refused now, but may work again after a restart |
//! | `settings` | Camera menus | `{"ok":true,"values":{"VideoRes":"3840x2160P30",…}}` (the values of `GET /api/v1/settings`) |
//! | `setting <id> <value>` | *Front camera*, *Clip* | `{"ok":true}`, or `{"ok":false,"error":"unknown_setting"\|"invalid_value"\|"internal"}` (validated as `PATCH /api/v1/settings`) |
//! | `wifi-details` | *Wi-Fi details* | `{"ok":true,"ssid":"…","passphrase":"…"}`, or `{"ok":false,"error":"unavailable","message":"…"}` while the SSID or passphrase is unknown |
//! | `watermark` | *DTT OS logo on clips* | `{"ok":true,"on":true}` |
//! | `watermark on` / `watermark off` | the same row, changed | `{"ok":true,"on":false,"changed":true}`: takes effect the next time the camera starts (`v1::watermark`) |
//!
//! `wifi-details` returns the passphrase because the display shows it for joining the hotspot
//! (CONTRACTS "camweb control socket", API.md Q3); the socket is mode 0600.
//!
//! `camweb -ctl "<command>"` sends one command and prints the reply; for `pair-open` it
//! prints the QR code as text (UTF-8 half blocks, light modules drawn, for a dark terminal),
//! the fallback code and the passphrase instead ([`render_pair_open`]).

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixListener;

use crate::logx::log;
use crate::state::AppState;
use crate::v1::{V1, control, pairing, watermark};

/// Runs one command against the running state: the camera settings here, the rest in [`command`].
pub fn command_state(s: &AppState, line: &str) -> Value {
    let mut it = line.split_whitespace();
    match (it.next().unwrap_or(""), it.next(), it.next(), it.next()) {
        ("settings", None, ..) => match control::setting_values(s) {
            Ok(values) => json!({"ok": true, "values": values}),
            Err(e) => {
                log(&format!("ctl: settings: {e}"));
                json!({"ok": false, "error": "internal"})
            }
        },
        ("setting", Some(id), Some(val), None) => match control::set_one(s, id, val) {
            Ok(()) => json!({"ok": true}),
            Err(e) => json!({"ok": false, "error": e}),
        },
        _ => command(&s.v1, line),
    }
}

/// Runs one command against the running state.
pub fn command(v1: &V1, line: &str) -> Value {
    let mut it = line.split_whitespace();
    match (it.next().unwrap_or(""), it.next()) {
        ("pair-open", None) => {
            let o = pairing::open_pairing(v1);
            let mut v = json!({"ok": true, "code": o.code, "ssid": o.ssid,
                "passphrase": *o.passphrase, "expires_in_s": o.expires_in_s});
            match o.qr {
                Ok(qr) => v["qr"] = qr.into(),
                Err(e) => v["qr_error"] = e.into(),
            }
            v
        }
        ("pair-approve" | "pair-deny", None) => {
            if pairing::answer_pairing(v1, line.starts_with("pair-approve")) {
                json!({"ok": true})
            } else {
                json!({"ok": false, "error": "no phone is waiting for approval"})
            }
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
        ("revoke", Some(kid)) => match control::revoke_kid(v1, kid) {
            Some(saved) => control::revoked(saved, json!({"ok": true})),
            None => json!({"ok": false, "error": "no such client"}),
        },
        ("forget-all", None) => {
            let (n, saved, rotated) = control::forget_all(v1);
            control::revoked(saved, json!({"ok": true, "revoked": n, "rotated": rotated}))
        }
        ("wifi-details", None) => wifi_details(v1),
        ("watermark", None) => json!({"ok": true, "on": watermark::is_on(&v1.cfg.data_dir)}),
        ("watermark", Some(w @ ("on" | "off"))) => {
            match watermark::set(&v1.cfg.data_dir, w == "on") {
                Ok(changed) => json!({"ok": true, "on": w == "on", "changed": changed}),
                Err(e) => json!({"ok": false, "error": e}),
            }
        }
        _ => json!({"ok": false, "error": "unknown command"}),
    }
}

/// `wifi-details`: the hotspot as camweb knows it (netd's `hotspot` answer, else the flags or the
/// stock configuration: [`V1::hotspot_info`]).
/// Unknown details are an error, so the display asks its netd feed instead of showing blanks.
fn wifi_details(v1: &V1) -> Value {
    let hs = {
        let g = v1.lock();
        v1.hotspot_info(&g)
    };
    let missing = if hs.ssid.is_empty() {
        Some("hotspot SSID unknown")
    } else if hs.passphrase.is_empty() {
        Some("hotspot passphrase unknown")
    } else {
        None
    };
    match missing {
        Some(m) => json!({"ok": false, "error": "unavailable", "message": m}),
        None => json!({"ok": true, "ssid": hs.ssid, "passphrase": hs.passphrase}),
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
                let reply = tokio::task::spawn_blocking(move || command_state(&st2, line.trim()))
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

/// Draws `text` as a QR code (ECC level M) in UTF-8 half blocks: two module rows per line,
/// light modules and a 2-module quiet zone drawn as blocks, so it scans from a dark terminal.
pub fn qr_text(text: &str) -> Option<String> {
    use qrcodegen::{QrCode, QrCodeEcc};
    let qr = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let quiet = 2;
    let size = qr.size();
    let light = |x: i32, y: i32| !qr.get_module(x, y);
    let mut out = String::new();
    let mut y = -quiet;
    while y < size + quiet {
        for x in -quiet..size + quiet {
            out.push(match (light(x, y), light(x, y + 1)) {
                (true, true) => '\u{2588}',
                (true, false) => '\u{2580}',
                (false, true) => '\u{2584}',
                (false, false) => ' ',
            });
        }
        out.push('\n');
        y += 2;
    }
    Some(out)
}

/// The terminal text for a `pair-open` reply: QR code, fallback code, network and passphrase.
/// `None` if the reply is not a successful `pair-open`.
pub fn render_pair_open(reply: &str) -> Option<String> {
    let v: Value = serde_json::from_str(reply).ok()?;
    if v["ok"] != true {
        return None;
    }
    let mut out = String::new();
    match v["qr"].as_str().and_then(qr_text) {
        Some(q) => {
            out.push_str(&q);
            out.push_str("Scan with the DTT app (Pair a camera).\n");
        }
        None => {
            let why = v["qr_error"].as_str().unwrap_or("no QR code");
            out.push_str(&format!("{why}\n"));
        }
    }
    out.push_str(&format!(
        "Cannot scan? In the app enter code {}, Wi-Fi {}, passphrase {}\nValid {} s. Then: camweb -ctl pair-approve (or pair-deny).\n",
        v["code"].as_str()?,
        v["ssid"].as_str().unwrap_or(""),
        v["passphrase"].as_str().unwrap_or(""),
        v["expires_in_s"].as_u64().unwrap_or(120),
    ));
    Some(out)
}
