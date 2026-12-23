//! The camera screen's settings (API.md §10.1 group `Camera screen`, v1/screen.rs):
//! `driving_view`, `driving_keys` and `language`, owned by the shell. camweb validates them and forwards
//! them to the shell's socket (here a stand-in speaking its line protocol); mock mode keeps
//! them in memory.

mod common;

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use camweb::v1::screen::Link;
use common::{Opts, TempDir, TestServer, test_server, test_server_opts};
use serde_json::{Value, json};

/// A stand-in shell: answers `settings` and `setting <id> <value>` as `shell/src/shell/remote.rs`
/// does, and records every line.
struct FakeShell {
    socket: PathBuf,
    lines: Arc<Mutex<Vec<String>>>,
    _dir: TempDir,
}

fn fake_shell() -> FakeShell {
    let dir = TempDir::new();
    let socket = dir.path().join("shell.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let seen = lines.clone();
    std::thread::spawn(move || {
        let mut values =
            json!({"driving_view": "live", "driving_keys": "hidden", "language": "en"});
        for conn in listener.incoming() {
            let Ok(c) = conn else { return };
            let mut line = String::new();
            BufReader::new(&c).read_line(&mut line).unwrap();
            let line = line.trim().to_owned();
            seen.lock().unwrap().push(line.clone());
            let w: Vec<&str> = line.split(' ').collect();
            let reply = match w.as_slice() {
                ["settings"] => json!({"ok": true, "values": values}),
                ["setting", id, v] if values.get(*id).is_some() => {
                    values[*id] = json!(v);
                    json!({"ok": true})
                }
                _ => json!({"ok": false, "error": "unknown_setting"}),
            };
            (&c).write_all(format!("{reply}\n").as_bytes()).unwrap();
        }
    });
    FakeShell {
        socket,
        lines,
        _dir: dir,
    }
}

fn get(ts: &TestServer, s: &dtt_core::auth::ClientSigner) -> Value {
    let r = ts.signed(s, "GET", "/api/v1/settings", None, &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()
}

fn patch(ts: &TestServer, s: &dtt_core::auth::ClientSigner, values: Value) -> common::Resp {
    let body = json!({ "values": values }).to_string();
    ts.signed(s, "PATCH", "/api/v1/settings", Some(body.as_bytes()), &[])
}

fn group(doc: &Value) -> Vec<Value> {
    doc["schema"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["group"] == "Camera screen")
        .cloned()
        .collect()
}

#[test]
fn schema_values_and_validation_in_memory() {
    let ts = test_server();
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let doc = get(&ts, &s);
    let g = group(&doc);
    let ids: Vec<&str> = g.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["driving_view", "driving_keys", "language"]);
    let keys = &g[1];
    assert_eq!(keys["label"], "Buttons while driving");
    assert_eq!(keys["type"], "enum");
    assert_eq!(keys["apply"], "live");
    assert_eq!(
        keys["options"],
        json!([{"value": "hidden", "label": "Hidden"}, {"value": "shown", "label": "Shown"}])
    );
    let views: Vec<&str> = g[0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["value"].as_str().unwrap())
        .collect();
    assert_eq!(views, ["live", "speed", "clock", "off"]);
    assert_eq!(doc["values"]["driving_keys"], "hidden");
    assert_eq!(doc["values"]["driving_view"], "live");

    let r = patch(&ts, &s, json!({"driving_keys": "shown"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["applied"], json!({"driving_keys": "live"}));
    assert_eq!(get(&ts, &s)["values"]["driving_keys"], "shown");

    // Invalid values: 400 invalid_value, and nothing of the request is applied.
    let before = get(&ts, &s)["values"].clone();
    for bad in [json!("SHOWN"), json!("sometimes"), json!(true), json!(1)] {
        let r = patch(
            &ts,
            &s,
            json!({"driving_keys": bad, "speedcam_volume": "30"}),
        );
        assert_eq!(r.status, 400, "{}", r.text());
        let e = &r.json()["error"];
        assert_eq!(e["code"], "invalid_value");
        assert_eq!(e["details"]["errors"][0]["id"], "driving_keys");
    }
    let r = patch(
        &ts,
        &s,
        json!({"driving_view": "full", "driving_keys": "hidden"}),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(get(&ts, &s)["values"], before);
}

#[test]
fn forwarded_to_the_shell_socket() {
    let shell = fake_shell();
    let ts = test_server_opts(Opts {
        screen: Some(Link::Socket(shell.socket.clone())),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    assert_eq!(get(&ts, &s)["values"]["driving_keys"], "hidden");
    assert_eq!(shell.lines.lock().unwrap().as_slice(), ["settings"]);

    let r = patch(
        &ts,
        &s,
        json!({"driving_keys": "shown", "driving_view": "clock", "speedcam_volume": "30"}),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let applied = &r.json()["applied"];
    assert_eq!(applied["driving_keys"], "live");
    assert_eq!(applied["driving_view"], "live");
    assert_eq!(applied["speedcam_volume"], "live");
    let lines = shell.lines.lock().unwrap().clone();
    assert!(
        lines.contains(&"setting driving_keys shown".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"setting driving_view clock".to_owned()),
        "{lines:?}"
    );
    let doc = get(&ts, &s);
    assert_eq!(doc["values"]["driving_keys"], "shown");
    assert_eq!(doc["values"]["driving_view"], "clock");

    // An invalid value never reaches the shell.
    let n = shell.lines.lock().unwrap().len();
    let r = patch(&ts, &s, json!({"driving_view": "map"}));
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "invalid_value");
    assert_eq!(shell.lines.lock().unwrap().len(), n);
}

/// The language of the camera's screens: the app's eight codes, each option by its own name.
#[test]
fn language_of_the_screen() {
    let shell = fake_shell();
    let ts = test_server_opts(Opts {
        screen: Some(Link::Socket(shell.socket.clone())),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let doc = get(&ts, &s);
    assert_eq!(doc["values"]["language"], "en");
    let entry = group(&doc)[2].clone();
    assert_eq!(
        (&entry["type"], &entry["apply"]),
        (&json!("enum"), &json!("live"))
    );
    let options = entry["options"].as_array().unwrap();
    let codes: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(codes, ["en", "hi", "es", "pt", "ru", "tr", "pl", "fa"]);
    assert_eq!(options[4]["label"], "Русский");

    let r = patch(&ts, &s, json!({"language": "ru"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["applied"], json!({"language": "live"}));
    assert_eq!(get(&ts, &s)["values"]["language"], "ru");
    let sent = "setting language ru".to_owned();
    assert!(shell.lines.lock().unwrap().contains(&sent));

    for bad in [json!("de"), json!("RU"), json!(4), json!(null)] {
        let r = patch(&ts, &s, json!({"language": bad}));
        assert_eq!(r.status, 400, "{}", r.text());
        assert_eq!(r.json()["error"]["code"], "invalid_value");
    }
    assert_eq!(get(&ts, &s)["values"]["language"], "ru");
}

#[test]
fn shell_not_answering() {
    let dir = TempDir::new();
    let ts = test_server_opts(Opts {
        screen: Some(Link::Socket(dir.path().join("nobody.sock"))),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    // The group is left out.
    let doc = get(&ts, &s);
    assert!(group(&doc).is_empty());
    assert!(doc["values"].get("driving_keys").is_none());
    // A change for it: 503, and the rest of the request is not applied either.
    let vol = doc["values"]["speedcam_volume"].clone();
    let r = patch(
        &ts,
        &s,
        json!({"driving_keys": "shown", "speedcam_volume": "30"}),
    );
    assert_eq!(r.status, 503, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "camera_unavailable");
    assert_eq!(get(&ts, &s)["values"]["speedcam_volume"], vol);
    // Without the shell's ids, settings work as before.
    let r = patch(&ts, &s, json!({"speedcam_volume": "30"}));
    assert_eq!(r.status, 200, "{}", r.text());
}

#[test]
fn off_means_unknown() {
    let ts = test_server_opts(Opts {
        screen: Some(Link::Off),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    assert!(group(&get(&ts, &s)).is_empty());
    let r = patch(&ts, &s, json!({"driving_keys": "shown"}));
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "unknown_setting");
}

/// A stand-in recorderd (framed protocol) with one setting, for the recorderd path.
fn fake_recorderd(dir: &TempDir) -> PathBuf {
    let socket = dir.path().join("recorderd.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut c) = conn else { return };
            std::thread::spawn(move || {
                loop {
                    let mut h = [0u8; 5];
                    if c.read_exact(&mut h).is_err() {
                        return;
                    }
                    let mut p = vec![0u8; u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize];
                    c.read_exact(&mut p).unwrap();
                    let req: Value = serde_json::from_slice(&p).unwrap();
                    let reply = match req["op"].as_str().unwrap_or("") {
                        "settings_get" => json!({"ok": true,
                            "schema": [{"id": "audio", "type": "bool", "apply": "live"}],
                            "values": {"audio": true}}),
                        "settings_patch" => {
                            if req["values"]["audio"].is_boolean() {
                                json!({"ok": true, "applied": {"audio": "live"}})
                            } else {
                                json!({"error": {"code": "invalid_value", "message": "invalid settings",
                                    "details": {"errors": [{"id": "audio"}]}}})
                            }
                        }
                        _ => json!({"ok": true}),
                    };
                    let b = reply.to_string();
                    let mut m = vec![0x11u8];
                    m.extend_from_slice(&(b.len() as u32).to_be_bytes());
                    m.extend_from_slice(b.as_bytes());
                    if c.write_all(&m).is_err() {
                        return;
                    }
                }
            });
        }
    });
    socket
}

#[test]
fn with_recorderd_as_the_recorder() {
    let dir = TempDir::new();
    let rec = fake_recorderd(&dir);
    let shell = fake_shell();
    let ts = test_server_opts(Opts {
        recorderd: Some(rec),
        screen: Some(Link::Socket(shell.socket.clone())),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let doc = get(&ts, &s);
    assert_eq!(group(&doc).len(), 3);
    assert_eq!(doc["values"]["audio"], true);
    assert_eq!(doc["values"]["driving_view"], "live");

    let r = patch(&ts, &s, json!({"audio": false, "driving_keys": "shown"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.json()["applied"],
        json!({"audio": "live", "driving_keys": "live"})
    );
    assert!(
        shell
            .lines
            .lock()
            .unwrap()
            .contains(&"setting driving_keys shown".to_owned())
    );
    // recorderd refuses its part: the shell's is not applied.
    let r = patch(&ts, &s, json!({"audio": "yes", "driving_view": "speed"}));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        !shell
            .lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("driving_view"))
    );
    // A bad value of ours: 400 before recorderd is asked.
    let r = patch(&ts, &s, json!({"audio": true, "driving_keys": "on"}));
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(
        r.json()["error"]["details"]["errors"][0]["id"],
        "driving_keys"
    );
}
