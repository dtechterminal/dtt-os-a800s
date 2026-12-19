//! One local socket in the CONTRACTS.md "Local services" line protocol: one command per line
//! (at most 256 bytes), one JSON line back; `subscribe` gets a `snapshot`, then `state` lines
//! with the changed sections and `event` lines.

use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, RawFd};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

const MAX_CLIENTS: usize = 16;
const MAX_LINE: usize = 256;
const MAX_OUT: usize = 64 * 1024;

struct Client {
    stream: UnixStream,
    inbuf: Vec<u8>,
    out: Vec<u8>,
    subscribed: bool,
    dead: bool,
}

impl Client {
    fn send(&mut self, v: &Value) {
        if self.out.len() > MAX_OUT {
            self.dead = true;
            return;
        }
        self.out.extend_from_slice(v.to_string().as_bytes());
        self.out.push(b'\n');
    }

    fn flush(&mut self) {
        while !self.out.is_empty() {
            match self.stream.write(&self.out) {
                Ok(0) => {
                    self.dead = true;
                    return;
                }
                Ok(n) => {
                    self.out.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(_) => {
                    self.dead = true;
                    return;
                }
            }
        }
    }
}

/// A socket and its published sections.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    clients: Vec<Client>,
    sections: Map<String, Value>,
}

impl Server {
    /// Binds `path` (replacing a stale socket), mode 0600.
    pub fn bind(path: &Path) -> io::Result<Server> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Server {
            listener,
            path: path.to_path_buf(),
            clients: Vec::new(),
            sections: Map::new(),
        })
    }

    /// File descriptors to poll for input.
    pub fn fds(&self) -> Vec<RawFd> {
        let mut v = vec![self.listener.as_raw_fd()];
        v.extend(self.clients.iter().map(|c| c.stream.as_raw_fd()));
        v
    }

    /// The sections as published.
    pub fn sections(&self) -> &Map<String, Value> {
        &self.sections
    }

    /// Publishes `name`; subscribers get a `state` line when it changed.
    pub fn publish(&mut self, name: &str, v: Value) {
        if self.sections.get(name) == Some(&v) {
            return;
        }
        self.sections.insert(name.to_string(), v.clone());
        let msg = json!({"type": "state", "data": {name: v}});
        for c in self.clients.iter_mut().filter(|c| c.subscribed) {
            c.send(&msg);
        }
    }

    /// Sends an event to subscribers.
    pub fn event(&mut self, data: Value) {
        let msg = json!({"type": "event", "data": data});
        for c in self.clients.iter_mut().filter(|c| c.subscribed) {
            c.send(&msg);
        }
    }

    /// Accepts, reads commands, answers them through `handle` (`None`: unknown command),
    /// writes and drops dead clients.
    pub fn poll(&mut self, handle: &mut dyn FnMut(&str) -> Option<Value>) {
        while let Ok((s, _)) = self.listener.accept() {
            if self.clients.len() >= MAX_CLIENTS || s.set_nonblocking(true).is_err() {
                continue;
            }
            self.clients.push(Client {
                stream: s,
                inbuf: Vec::new(),
                out: Vec::new(),
                subscribed: false,
                dead: false,
            });
        }
        let snapshot = json!({"type": "snapshot", "data": Value::Object(self.sections.clone())});
        for c in self.clients.iter_mut() {
            let mut buf = [0u8; 1024];
            loop {
                match c.stream.read(&mut buf) {
                    Ok(0) => {
                        c.dead = true;
                        break;
                    }
                    Ok(n) => c.inbuf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        c.dead = true;
                        break;
                    }
                }
                if c.inbuf.len() > MAX_LINE * 4 {
                    break;
                }
            }
            while let Some(i) = c.inbuf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = c.inbuf.drain(..=i).collect();
                if line.len() > MAX_LINE + 1 {
                    c.send(&json!({"ok": false, "error": "too_large"}));
                    c.dead = true;
                    break;
                }
                let cmd = String::from_utf8_lossy(&line).trim().to_string();
                if cmd == "subscribe" {
                    c.subscribed = true;
                    c.send(&snapshot);
                    continue;
                }
                if cmd == "status" {
                    c.send(&json!({"ok": true, "data": Value::Object(self.sections.clone())}));
                    continue;
                }
                let reply = handle(&cmd).unwrap_or_else(
                    || json!({"ok": false, "error": "unknown_command", "message": cmd}),
                );
                c.send(&reply);
            }
            if c.inbuf.len() > MAX_LINE {
                c.send(&json!({"ok": false, "error": "too_large"}));
                c.dead = true;
            }
        }
        for c in self.clients.iter_mut() {
            c.flush();
        }
        self.clients.retain(|c| !c.dead);
    }

    /// Writes what is queued (after publish/event outside [`Server::poll`]).
    pub fn flush(&mut self) {
        for c in self.clients.iter_mut() {
            c.flush();
        }
        self.clients.retain(|c| !c.dead);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
