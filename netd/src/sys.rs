//! Everything netd does to the system goes through [`Sys`], so every component also runs against
//! [`crate::fake::FakeSys`] in tests. [`RealSys`] is the camera implementation.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A program to run: path or name, arguments, optional standard input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<Vec<u8>>,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Cmd {
        Cmd {
            program: program.into(),
            args: Vec::new(),
            stdin: None,
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Cmd {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, it: I) -> Cmd
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(it.into_iter().map(Into::into));
        self
    }

    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Cmd {
        self.stdin = Some(data.into());
        self
    }

    /// `program arg arg` (standard input is not shown, it may hold rules or secrets).
    pub fn line(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            s.push_str(a);
        }
        s
    }
}

/// What a finished command returned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CmdOutput {
    pub fn success(stdout: impl Into<Vec<u8>>) -> CmdOutput {
        CmdOutput {
            status: 0,
            stdout: stdout.into(),
            stderr: Vec::new(),
        }
    }

    pub fn failure(status: i32, stderr: impl Into<Vec<u8>>) -> CmdOutput {
        CmdOutput {
            status,
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    pub fn ok(&self) -> bool {
        self.status == 0
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn err_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }
}

/// System access used by netd.
pub trait Sys: Send + Sync {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    fn read_string(&self, path: &Path) -> io::Result<String> {
        self.read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// Writes a temporary file next to `path`, syncs it and renames it over `path`, so a reader
    /// sees the old or the new content, never a mix. `mode` applies to the new file.
    fn write_atomic(&self, path: &Path, data: &[u8], mode: u32) -> io::Result<()>;

    /// Writes in place: procfs and sysfs files cannot be replaced by a rename.
    fn write_in_place(&self, path: &Path, data: &[u8]) -> io::Result<()>;

    fn exists(&self, path: &Path) -> bool;

    fn remove(&self, path: &Path) -> io::Result<()>;

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Size in bytes, if the file exists.
    fn file_size(&self, path: &Path) -> Option<u64>;

    fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()>;

    /// Runs a program to completion.
    fn run(&self, cmd: &Cmd) -> io::Result<CmdOutput>;

    /// Starts a long-running program (hostapd, udhcpd, …) and returns its pid.
    fn spawn(&self, cmd: &Cmd) -> io::Result<u32>;

    /// True while a process started by [`Sys::spawn`] runs.
    fn alive(&self, pid: u32) -> bool;

    /// SIGTERM, then SIGKILL after 3 s, for a process started by [`Sys::spawn`].
    fn terminate(&self, pid: u32);

    fn fill_random(&self, buf: &mut [u8]) -> io::Result<()>;

    fn sleep(&self, d: Duration);

    /// Wall-clock seconds, for log lines only. It jumps when the time is set (the app's time
    /// sync after boot, CAMERA-ISSUES A48), so no interval is ever measured on it.
    fn now_unix(&self) -> u64;

    /// Seconds on a clock that never jumps (CLOCK_MONOTONIC, from netd's first call; timers
    /// live in memory only). Every netd timer and wait uses this.
    fn now_mono(&self) -> u64;
}

/// The real system.
#[derive(Default)]
pub struct RealSys {
    children: Mutex<HashMap<u32, Child>>,
}

impl RealSys {
    pub fn new() -> RealSys {
        RealSys::default()
    }
}

impl Sys for RealSys {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn write_atomic(&self, path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        let tmp = path.with_file_name(format!(
            ".{}.tmp.{}",
            name.to_string_lossy(),
            std::process::id()
        ));
        let res = (|| {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(mode)
                .open(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
            return res;
        }
        // Best effort: FAT (the SD card) cannot sync a directory.
        if let Some(dir) = path.parent()
            && let Ok(d) = fs::File::open(dir)
        {
            let _ = d.sync_all();
        }
        Ok(())
    }

    fn write_in_place(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).open(path)?;
        f.write_all(data)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn file_size(&self, path: &Path) -> Option<u64> {
        fs::metadata(path).ok().map(|m| m.len())
    }

    fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(path)
    }

    fn run(&self, cmd: &Cmd) -> io::Result<CmdOutput> {
        let mut c = Command::new(&cmd.program);
        c.args(&cmd.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if cmd.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = c.spawn()?;
        if let Some(data) = &cmd.stdin {
            let mut stdin = child.stdin.take().expect("piped stdin");
            // Write from a thread so a full stdout pipe cannot deadlock us.
            let data = data.clone();
            let writer = std::thread::spawn(move || stdin.write_all(&data));
            let out = child.wait_with_output()?;
            writer
                .join()
                .map_err(|_| io::Error::other("stdin writer panicked"))??;
            return Ok(output(out));
        }
        Ok(output(child.wait_with_output()?))
    }

    fn spawn(&self, cmd: &Cmd) -> io::Result<u32> {
        let child = Command::new(&cmd.program)
            .args(&cmd.args)
            .stdin(Stdio::null())
            .spawn()?;
        let pid = child.id();
        self.children.lock().expect("children").insert(pid, child);
        Ok(pid)
    }

    fn alive(&self, pid: u32) -> bool {
        let mut m = self.children.lock().expect("children");
        match m.get_mut(&pid) {
            Some(c) => match c.try_wait() {
                Ok(None) => true,
                _ => {
                    m.remove(&pid);
                    false
                }
            },
            None => false,
        }
    }

    fn terminate(&self, pid: u32) {
        let Some(mut child) = self.children.lock().expect("children").remove(&pid) else {
            return;
        };
        let Ok(raw) = i32::try_from(pid) else {
            return;
        };
        // SAFETY: plain kill(2) on a child we started and have not reaped yet, so the pid
        // cannot have been reused.
        #[allow(unsafe_code)]
        unsafe {
            libc::kill(raw, libc::SIGTERM);
        }
        for _ in 0..30 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn fill_random(&self, buf: &mut [u8]) -> io::Result<()> {
        getrandom::fill(buf).map_err(|e| io::Error::other(e.to_string()))
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }

    fn now_unix(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    fn now_mono(&self) -> u64 {
        // `Instant` is CLOCK_MONOTONIC on Linux: it never jumps when the time is set.
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_secs()
    }
}

fn output(o: std::process::Output) -> CmdOutput {
    CmdOutput {
        status: o.status.code().unwrap_or(-1),
        stdout: o.stdout,
        stderr: o.stderr,
    }
}
