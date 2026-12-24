//! `/tmp/speedcam.sock`: the local-service socket the screen reads (docs/CONTRACTS.md "Local
//! services"): one command per line, at most 256 bytes; `status` → `{"ok":true,"data":{…}}`;
//! `subscribe` → `{"type":"snapshot","data":{"speedcam":…}}`, then
//! `{"type":"state","data":{"speedcam":…}}` whenever the section changes. With a route to follow
//! the data also has the `nav` section (docs/NAVIGATION.md), sent on its own when it changes. A client that does
//! not keep up is dropped, never waited for.

use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const MAX_CLIENTS: usize = 8;
const MAX_LINE: usize = 256;

struct Client {
    stream: UnixStream,
    inbuf: Vec<u8>,
    subscribed: bool,
}

/// The listening socket and its clients.
pub struct Feed {
    path: PathBuf,
    listener: UnixListener,
    clients: Vec<Client>,
    section: Value,
    /// The `nav` section (guidance); null without a route.
    nav: Value,
}

impl Feed {
    /// Binds `path` (mode 0600, replacing a stale socket).
    pub fn bind(path: &Path) -> io::Result<Feed> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Feed {
            path: path.to_owned(),
            listener,
            clients: Vec::new(),
            section: Value::Null,
            nav: Value::Null,
        })
    }

    fn write(c: &mut Client, v: &Value) -> bool {
        let mut b = v.to_string().into_bytes();
        b.push(b'\n');
        // Non-blocking: a partial or refused write means the client is not keeping up.
        matches!(c.stream.write(&b), Ok(n) if n == b.len())
    }

    /// Accepts and answers clients (call often; never blocks).
    pub fn poll(&mut self) {
        while let Ok((s, _)) = self.listener.accept() {
            if self.clients.len() >= MAX_CLIENTS || s.set_nonblocking(true).is_err() {
                continue;
            }
            self.clients.push(Client {
                stream: s,
                inbuf: Vec::new(),
                subscribed: false,
            });
        }
        let section = self.section.clone();
        let nav = self.nav.clone();
        self.clients.retain_mut(|c| {
            let mut buf = [0u8; 512];
            loop {
                match c.stream.read(&mut buf) {
                    Ok(0) => return false,
                    Ok(n) => c.inbuf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return false,
                }
            }
            while let Some(i) = c.inbuf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = c.inbuf.drain(..=i).collect();
                let cmd = String::from_utf8_lossy(&line).trim().to_string();
                let reply = match cmd.as_str() {
                    "status" => json!({"ok": true, "data": {"speedcam": section, "nav": nav}}),
                    "subscribe" => {
                        c.subscribed = true;
                        json!({"type": "snapshot", "data": {"speedcam": section, "nav": nav}})
                    }
                    _ => json!({"ok": false, "error": "invalid_value",
                                "message": "commands: status, subscribe"}),
                };
                if !Self::write(c, &reply) {
                    return false;
                }
            }
            c.inbuf.len() <= MAX_LINE
        });
    }

    /// The listening socket and the clients, for the caller's `poll`.
    pub fn fds(&self) -> Vec<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd as _;
        std::iter::once(self.listener.as_raw_fd())
            .chain(self.clients.iter().map(|c| c.stream.as_raw_fd()))
            .collect()
    }

    /// Sets the section; subscribers get it when it changed.
    pub fn publish(&mut self, section: Value) {
        if section == self.section {
            return;
        }
        self.section = section;
        let msg = json!({"type": "state", "data": {"speedcam": self.section}});
        self.clients
            .retain_mut(|c| !c.subscribed || Self::write(c, &msg));
    }
}

impl Feed {
    /// Sets the `nav` section (`Value::Null`: no route); subscribers get it when it changed,
    /// on its own, so the speed-camera section is not sent again with every metre driven.
    pub fn publish_nav(&mut self, nav: Value) {
        if nav == self.nav {
            return;
        }
        self.nav = nav;
        let msg = json!({"type": "state", "data": {"nav": self.nav}});
        self.clients
            .retain_mut(|c| !c.subscribed || Self::write(c, &msg));
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead as _;

    #[test]
    fn status_subscribe_and_changes() {
        let p = std::env::temp_dir().join(format!("speedcam-feed-{}.sock", std::process::id()));
        let mut f = Feed::bind(&p).unwrap();
        f.publish(json!({"enabled": true, "alert": null}));
        let s = UnixStream::connect(&p).unwrap();
        let mut w = s.try_clone().unwrap();
        let mut r = io::BufReader::new(s);
        w.write_all(b"status\nsubscribe\nbogus\n").unwrap();
        let mut line = String::new();
        let mut next = |f: &mut Feed| {
            line.clear();
            for _ in 0..100 {
                f.poll();
                std::thread::sleep(std::time::Duration::from_millis(5));
                r.get_mut().set_nonblocking(true).unwrap();
                if r.read_line(&mut line).is_ok() && line.ends_with('\n') {
                    break;
                }
            }
            serde_json::from_str::<Value>(&line).unwrap()
        };
        assert_eq!(next(&mut f)["data"]["speedcam"]["enabled"], true);
        assert_eq!(next(&mut f)["type"], "snapshot");
        assert_eq!(next(&mut f)["ok"], false);
        f.publish(json!({"enabled": true, "alert": {"distance_m": 200}}));
        let v = next(&mut f);
        assert_eq!(v["type"], "state");
        assert_eq!(v["data"]["speedcam"]["alert"]["distance_m"], 200);
        drop(f);
        assert!(!p.exists());
    }
}
