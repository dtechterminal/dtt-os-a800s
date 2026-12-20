//! An in-memory [`Sys`] for tests: files in a map, scripted command results, recorded commands,
//! simulated processes and a settable clock. Deterministic randomness.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::sys::{Cmd, CmdOutput, Sys};

type Responder = Arc<dyn Fn(&Cmd) -> CmdOutput + Send + Sync>;

#[derive(Default)]
struct State {
    files: BTreeMap<PathBuf, (Vec<u8>, u32)>,
    responders: Vec<(String, Responder)>,
    log: Vec<String>,
    procs: BTreeMap<u32, (String, bool)>,
    next_pid: u32,
    rng: u64,
    now: u64,
    /// The wall clock minus `now` (set by [`FakeSys::set_wall`]).
    wall_offset: i64,
    slept_ms: u64,
    read_only: Vec<PathBuf>,
}

/// See the module documentation.
pub struct FakeSys {
    s: Mutex<State>,
}

impl Default for FakeSys {
    fn default() -> Self {
        FakeSys::new()
    }
}

impl FakeSys {
    pub fn new() -> FakeSys {
        FakeSys {
            s: Mutex::new(State {
                next_pid: 100,
                rng: 0x9e37_79b9_7f4a_7c15,
                now: 1_800_000_000,
                ..State::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.s.lock().expect("fake state")
    }

    /// Creates or replaces a file (mode 0644).
    pub fn put(&self, path: impl AsRef<Path>, data: impl AsRef<[u8]>) {
        self.lock()
            .files
            .insert(path.as_ref().to_path_buf(), (data.as_ref().to_vec(), 0o644));
    }

    pub fn get(&self, path: impl AsRef<Path>) -> Option<Vec<u8>> {
        self.lock().files.get(path.as_ref()).map(|(d, _)| d.clone())
    }

    pub fn get_string(&self, path: impl AsRef<Path>) -> Option<String> {
        self.get(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    pub fn mode(&self, path: impl AsRef<Path>) -> Option<u32> {
        self.lock().files.get(path.as_ref()).map(|(_, m)| *m)
    }

    /// Makes writes to `path` fail (a read-only or full SD card).
    pub fn deny_writes(&self, path: impl AsRef<Path>) {
        self.lock().read_only.push(path.as_ref().to_path_buf());
    }

    /// Answers every command whose line starts with `prefix`. The newest matching responder
    /// wins. Commands without a responder fail with status 127, as an absent program would.
    pub fn on<F>(&self, prefix: &str, f: F)
    where
        F: Fn(&Cmd) -> CmdOutput + Send + Sync + 'static,
    {
        self.lock()
            .responders
            .push((prefix.to_string(), Arc::new(f)));
    }

    /// Shorthand: `prefix` succeeds and prints `stdout`.
    pub fn on_ok(&self, prefix: &str, stdout: &str) {
        let out = stdout.to_string();
        self.on(prefix, move |_| CmdOutput::success(out.clone()));
    }

    /// Every command line run or spawned so far (`run: …` / `spawn: …`), in order.
    pub fn log(&self) -> Vec<String> {
        self.lock().log.clone()
    }

    pub fn clear_log(&self) {
        self.lock().log.clear();
    }

    /// Running processes as `(pid, command line)`.
    pub fn running(&self) -> Vec<(u32, String)> {
        self.lock()
            .procs
            .iter()
            .filter(|(_, (_, alive))| *alive)
            .map(|(p, (l, _))| (*p, l.clone()))
            .collect()
    }

    /// Simulates a crash of every running process whose command line starts with `prefix`.
    pub fn crash(&self, prefix: &str) {
        for (l, alive) in self.lock().procs.values_mut() {
            if l.starts_with(prefix) {
                *alive = false;
            }
        }
    }

    /// Sets the wall clock (the time set by the app or camweb) without moving the clock netd
    /// times its intervals on.
    pub fn set_wall(&self, unix: u64) {
        let mut s = self.lock();
        s.wall_offset = unix as i64 - s.now as i64;
    }

    pub fn advance(&self, secs: u64) {
        self.lock().now += secs;
    }

    pub fn slept_ms(&self) -> u64 {
        self.lock().slept_ms
    }

    fn respond(&self, cmd: &Cmd) -> Option<CmdOutput> {
        let line = cmd.line();
        let r = {
            let s = self.lock();
            s.responders
                .iter()
                .rev()
                .find(|(p, _)| line.starts_with(p.as_str()))
                .map(|(_, f)| f.clone())
        };
        r.map(|f| f(cmd))
    }
}

impl Sys for FakeSys {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.get(path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.display().to_string()))
    }

    fn write_atomic(&self, path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
        let mut s = self.lock();
        if s.read_only.iter().any(|p| p == path) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only"));
        }
        s.files.insert(path.to_path_buf(), (data.to_vec(), mode));
        Ok(())
    }

    fn write_in_place(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut s = self.lock();
        if s.read_only.iter().any(|p| p == path) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "read-only"));
        }
        match s.files.get_mut(path) {
            Some(f) => {
                f.0 = data.to_vec();
                Ok(())
            }
            None => Err(io::Error::new(io::ErrorKind::NotFound, "no such file")),
        }
    }

    fn exists(&self, path: &Path) -> bool {
        let s = self.lock();
        s.files.contains_key(path) || s.files.keys().any(|k| k.starts_with(path))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.lock()
            .files
            .remove(path)
            .map(|_| ())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut s = self.lock();
        let f = s
            .files
            .remove(from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))?;
        s.files.insert(to.to_path_buf(), f);
        Ok(())
    }

    fn file_size(&self, path: &Path) -> Option<u64> {
        self.get(path).map(|d| d.len() as u64)
    }

    fn create_dir_all(&self, _path: &Path, _mode: u32) -> io::Result<()> {
        Ok(())
    }

    fn run(&self, cmd: &Cmd) -> io::Result<CmdOutput> {
        self.lock().log.push(format!("run: {}", cmd.line()));
        Ok(self
            .respond(cmd)
            .unwrap_or_else(|| CmdOutput::failure(127, "fake: not found")))
    }

    fn spawn(&self, cmd: &Cmd) -> io::Result<u32> {
        self.lock().log.push(format!("spawn: {}", cmd.line()));
        // A responder with a non-zero status makes the program exit at once.
        let exits = self.respond(cmd).is_some_and(|o| !o.ok());
        let mut s = self.lock();
        let pid = s.next_pid;
        s.next_pid += 1;
        s.procs.insert(pid, (cmd.line(), !exits));
        Ok(pid)
    }

    fn alive(&self, pid: u32) -> bool {
        self.lock().procs.get(&pid).is_some_and(|(_, a)| *a)
    }

    fn terminate(&self, pid: u32) {
        let mut s = self.lock();
        let line = s.procs.get(&pid).map(|(l, _)| l.clone());
        if let Some(l) = line {
            s.log.push(format!("terminate: {l}"));
            s.procs.insert(pid, (l, false));
        }
    }

    fn fill_random(&self, buf: &mut [u8]) -> io::Result<()> {
        let mut s = self.lock();
        for b in buf.iter_mut() {
            s.rng ^= s.rng << 13;
            s.rng ^= s.rng >> 7;
            s.rng ^= s.rng << 17;
            *b = (s.rng >> 24) as u8;
        }
        Ok(())
    }

    fn sleep(&self, d: Duration) {
        let mut s = self.lock();
        s.slept_ms += u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        s.now += d.as_secs();
    }

    fn now_unix(&self) -> u64 {
        let s = self.lock();
        s.now.saturating_add_signed(s.wall_offset)
    }

    fn now_mono(&self) -> u64 {
        self.lock().now
    }
}
