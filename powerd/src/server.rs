//! The local socket (`/tmp/powerd.sock`, mode 0600): one command per line, JSON lines back.
//! Protocol: CONTRACTS.md "Local service sockets" and powerd/README.md.

use std::io::{self, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::daemon::{Daemon, Out};
use crate::settings;

const MAX_CLIENTS: usize = 16;
const MAX_LINE: usize = 256;
const MAX_OUT: usize = 64 * 1024;

struct Client {
    stream: UnixStream,
    inbuf: Vec<u8>,
    out: Vec<u8>,
    subscribed: bool,
    participant: Option<String>,
    ready: bool,
    dead: bool,
}

impl Client {
    fn send(&mut self, v: &Value) {
        if self.out.len() > MAX_OUT {
            // Too slow: drop it rather than grow (like camweb's 4003).
            self.dead = true;
            return;
        }
        self.out.extend_from_slice(v.to_string().as_bytes());
        self.out.push(b'\n');
    }
}

/// The socket server.
pub struct Server {
    listener: UnixListener,
    clients: Vec<Client>,
    path: PathBuf,
    settings_path: Option<PathBuf>,
}

impl Server {
    /// Binds `path` (replacing a stale socket), mode 0600.
    pub fn bind(path: &Path, settings_path: Option<PathBuf>) -> io::Result<Server> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Server {
            listener,
            clients: Vec::new(),
            path: path.to_path_buf(),
            settings_path,
        })
    }

    /// File descriptors to poll.
    pub fn pollfds(&self) -> Vec<libc::pollfd> {
        let mut v = vec![libc::pollfd {
            fd: self.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        for c in &self.clients {
            let mut ev = libc::POLLIN;
            if !c.out.is_empty() {
                ev |= libc::POLLOUT;
            }
            v.push(libc::pollfd {
                fd: c.stream.as_raw_fd(),
                events: ev,
                revents: 0,
            });
        }
        v
    }

    /// Accepts, reads, answers and writes. Returns what commands asked the daemon to do.
    pub fn service(&mut self, d: &mut Daemon, now_ms: u64) -> Vec<Out> {
        while let Ok((s, _)) = self.listener.accept() {
            if self.clients.len() >= MAX_CLIENTS || s.set_nonblocking(true).is_err() {
                continue;
            }
            self.clients.push(Client {
                stream: s,
                inbuf: Vec::new(),
                out: Vec::new(),
                subscribed: false,
                participant: None,
                ready: false,
                dead: false,
            });
        }
        let mut outs = Vec::new();
        for i in 0..self.clients.len() {
            let mut buf = [0u8; 1024];
            loop {
                match self.clients[i].stream.read(&mut buf) {
                    Ok(0) => {
                        self.clients[i].dead = true;
                        break;
                    }
                    Ok(n) => self.clients[i].inbuf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.clients[i].dead = true;
                        break;
                    }
                }
                if self.clients[i].inbuf.len() > 4 * MAX_LINE {
                    self.clients[i].dead = true;
                    break;
                }
            }
            while let Some(p) = self.clients[i].inbuf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.clients[i].inbuf.drain(..=p).collect();
                let line = String::from_utf8_lossy(&line).trim().to_string();
                if line.len() > MAX_LINE {
                    self.clients[i].send(&json!({"ok": false, "error": "line too long"}));
                    continue;
                }
                let reply = self.command(i, &line, d, now_ms, &mut outs);
                if let Some(r) = reply {
                    self.clients[i].send(&r);
                }
            }
        }
        // Results of commands go to everyone, including the caller.
        for o in &outs {
            self.broadcast(o);
        }
        self.flush();
        outs
    }

    fn command(
        &mut self,
        i: usize,
        line: &str,
        d: &mut Daemon,
        now_ms: u64,
        outs: &mut Vec<Out>,
    ) -> Option<Value> {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        Some(match verb {
            "status" => json!({"ok": true, "data": d.snapshot(now_ms)}),
            "subscribe" => {
                self.clients[i].subscribed = true;
                json!({"type": "snapshot", "data": d.snapshot(now_ms)})
            }
            "settings" => {
                json!({"ok": true, "settings": d.settings.to_value(), "schema": settings::schema()})
            }
            "set" => {
                let (id, val) = rest.split_once(' ').unwrap_or((rest, ""));
                match serde_json::from_str::<Value>(val) {
                    Ok(v) => match d.settings.set(id, &v) {
                        Ok(()) => {
                            if let Some(p) = &self.settings_path
                                && let Err(e) = d.settings.save(p)
                            {
                                return Some(json!({"ok": false, "error": format!("save: {e}")}));
                            }
                            json!({"ok": true})
                        }
                        Err(e) => json!({"ok": false, "error": e}),
                    },
                    Err(_) => json!({"ok": false, "error": "value must be JSON"}),
                }
            }
            "participate" if !rest.is_empty() && rest.len() <= 32 => {
                self.clients[i].participant = Some(rest.to_string());
                json!({"ok": true})
            }
            "ready" => {
                self.clients[i].ready = true;
                json!({"ok": true})
            }
            "shutdown" => {
                outs.extend(d.request_shutdown(now_ms));
                json!({"ok": true})
            }
            _ => json!({"ok": false, "error": "unknown command"}),
        })
    }

    /// Sends a daemon output to the clients that want it.
    pub fn broadcast(&mut self, o: &Out) {
        match o {
            Out::State(v) => {
                let m = json!({"type": "state", "data": v});
                self.clients
                    .iter_mut()
                    .filter(|c| c.subscribed)
                    .for_each(|c| c.send(&m));
            }
            Out::Event(v) => {
                let m = json!({"type": "event", "data": v});
                self.clients
                    .iter_mut()
                    .filter(|c| c.subscribed)
                    .for_each(|c| c.send(&m));
            }
            Out::Prepare {
                reason,
                deadline_ms,
            } => {
                let m = json!({"type": "prepare_shutdown", "reason": reason, "deadline_ms": deadline_ms});
                self.clients
                    .iter_mut()
                    .filter(|c| c.participant.is_some())
                    .for_each(|c| c.send(&m));
            }
        }
    }

    /// Writes pending output and drops dead clients.
    pub fn flush(&mut self) {
        for c in self.clients.iter_mut() {
            while !c.out.is_empty() && !c.dead {
                match c.stream.write(&c.out) {
                    Ok(0) => c.dead = true,
                    Ok(n) => {
                        c.out.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => c.dead = true,
                }
            }
        }
        self.clients.retain(|c| !c.dead);
    }

    /// True when every connected participant said `ready` (a participant that went away no
    /// longer holds the shutdown up).
    pub fn all_ready(&self) -> bool {
        self.clients
            .iter()
            .filter(|c| c.participant.is_some())
            .all(|c| c.ready)
    }

    /// Names of participants still closing files.
    pub fn waiting(&self) -> Vec<String> {
        self.clients
            .iter()
            .filter(|c| !c.ready)
            .filter_map(|c| c.participant.clone())
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
