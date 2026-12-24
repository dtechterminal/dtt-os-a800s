//! `camweb mapstore`: the one writer of map packs on the card (docs/NAVIGATION.md "Camera
//! processes"), and camweb's side of its socket.
//!
//! camweb's own user cannot write the card: the stock recorder mounts it so that only root
//! may, and so does recorderd's start script. As for the rear-clip fix, the supervisor runs
//! this mode of the camweb binary as user `sdfix` with CAP_DAC_OVERRIDE and no network. It
//! writes nothing but files directly inside `<card>/.dtt-maps`, under names it checks, and
//! decides nothing: camweb (which can read the card) checks every pack before it asks for the
//! pack's name. It runs on demand and leaves after two minutes without a request.
//!
//! One request per connection, a line, answered `ok` or `err <why>`:
//! - `put <offset>`, then frames (u32 LE length, bytes; at most 4 MiB in all), a zero length
//!   to end: written to `upload.part` at `offset` (the file is cut there first) and synced.
//!   A connection that ends early, or a length of `0xffffffff`, cuts the file back.
//! - `cut <length>`: `upload.part` cut to that length.
//! - `commit <id>`: `upload.part` becomes `<id>.dttmap` (32 hex).
//! - `remove <name>`: that file goes.

use std::io::{self, BufRead as _, BufReader, Read, Seek as _, Write};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The socket on the camera.
pub const SOCKET: &str = "/run/dtt/mapstore.sock";
/// The folder on the card.
pub const DIR: &str = ".dtt-maps";
/// The upload being received.
pub const PART: &str = "upload.part";
/// One `put` at most.
pub const MAX_PUT: u64 = 4 << 20;
/// No pack is longer.
pub const MAX_FILE: u64 = 2 << 30;
const ABORT: u32 = u32::MAX;
const IO_WAIT: Duration = Duration::from_secs(30);

/// A file name this store touches: plain, short, not hidden.
pub fn name_ok(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn id_ok(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

// ------------------------------------------------------------------ the writes

/// Opens `upload.part` cut to `offset`, ready to append.
pub fn open_part(dir: &Path, offset: u64) -> io::Result<std::fs::File> {
    if offset > MAX_FILE {
        return Err(io::Error::other("offset out of range"));
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(PART))?;
    f.set_len(offset)?;
    f.seek(io::SeekFrom::Start(offset))?;
    Ok(f)
}

/// Cuts `upload.part` to `len` (nothing when it is not there or shorter).
pub fn cut(dir: &Path, len: u64) -> io::Result<()> {
    match std::fs::OpenOptions::new().write(true).open(dir.join(PART)) {
        Ok(f) if f.metadata()?.len() > len => f.set_len(len),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// `upload.part` becomes `<id>.dttmap`.
pub fn commit(dir: &Path, id: &str) -> io::Result<()> {
    if !id_ok(id) {
        return Err(io::Error::other("bad id"));
    }
    std::fs::rename(dir.join(PART), dir.join(format!("{id}.dttmap")))?;
    sync_dir(dir);
    Ok(())
}

/// Removes one file of the folder; one that is not there is no error.
pub fn remove(dir: &Path, name: &str) -> io::Result<()> {
    if !name_ok(name) {
        return Err(io::Error::other("bad name"));
    }
    match std::fs::remove_file(dir.join(name)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => {
            sync_dir(dir);
            Ok(())
        }
    }
}

// ------------------------------------------------------------------ the service

fn put(dir: &Path, offset: u64, r: &mut impl Read) -> io::Result<()> {
    let mut f = open_part(dir, offset)?;
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    let res = (|| loop {
        let mut len = [0u8; 4];
        r.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len);
        if len == 0 {
            return f.sync_data();
        }
        total += u64::from(len);
        if len == ABORT || total > MAX_PUT || offset + total > MAX_FILE {
            return Err(io::Error::other("given up"));
        }
        let mut left = len as usize;
        while left > 0 {
            let n = left.min(buf.len());
            r.read_exact(&mut buf[..n])?;
            f.write_all(&buf[..n])?;
            left -= n;
        }
    })();
    if res.is_err() {
        let _ = f.set_len(offset);
    }
    res
}

fn serve_one(dir: &Path, s: UnixStream) -> io::Result<()> {
    s.set_read_timeout(Some(IO_WAIT))?;
    s.set_write_timeout(Some(IO_WAIT))?;
    let mut r = BufReader::with_capacity(64 * 1024, &s);
    let mut line = String::new();
    (&mut r).take(128).read_line(&mut line)?;
    let (op, arg) = line
        .trim_end()
        .split_once(' ')
        .unwrap_or((line.trim_end(), ""));
    let number = || arg.parse::<u64>().map_err(io::Error::other);
    let res = match op {
        "put" => number().and_then(|at| put(dir, at, &mut r)),
        "cut" => number().and_then(|len| cut(dir, len)),
        "commit" => commit(dir, arg),
        "remove" => remove(dir, arg),
        _ => Err(io::Error::other("unknown request")),
    };
    let reply = match &res {
        Ok(()) => "ok\n".to_owned(),
        Err(e) => format!("err {}\n", e.to_string().replace('\n', " ")),
    };
    (&s).write_all(reply.as_bytes())
}

/// Serves `socket` for the folder `<sd>/.dtt-maps` until `stop`, or until nobody has asked
/// for `idle` (`None`: for ever). Requests are served one at a time.
pub fn serve(
    sd: &Path,
    socket: &Path,
    idle: Option<Duration>,
    stop: &AtomicBool,
) -> io::Result<()> {
    let _ = std::fs::remove_file(socket);
    let l = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o660))?;
    l.set_nonblocking(true)?;
    let dir = sd.join(DIR);
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) && idle.is_none_or(|i| last.elapsed() < i) {
        match l.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false)?;
                if let Err(e) = serve_one(&dir, s) {
                    crate::logx::log(&format!("mapstore: {e}"));
                }
                last = Instant::now();
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
    let _ = std::fs::remove_file(socket);
    Ok(())
}

/// `camweb mapstore [--sd DIR] [--socket PATH] [--idle-exit-s N]`.
pub fn run(args: &[String]) -> std::process::ExitCode {
    let (mut sd, mut socket) = (PathBuf::from("/mnt/mmc"), PathBuf::from(SOCKET));
    let mut idle = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--sd", Some(v)) => sd = v.into(),
            ("--socket", Some(v)) => socket = v.into(),
            ("--idle-exit-s", Some(v)) if v.parse::<u64>().is_ok() => {
                idle = v.parse().ok().map(Duration::from_secs);
            }
            _ => {
                eprintln!("usage: camweb mapstore [--sd DIR] [--socket PATH] [--idle-exit-s N]");
                return std::process::ExitCode::from(2);
            }
        }
    }
    match serve(&sd, &socket, idle, &AtomicBool::new(false)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mapstore: {}: {e}", socket.display());
            std::process::ExitCode::FAILURE
        }
    }
}

// ------------------------------------------------------------------ camweb's side

/// How camweb writes the folder.
#[derive(Debug, Clone)]
pub enum Store {
    /// Itself (mock mode, tests, a card it may write).
    Direct,
    /// Through `camweb mapstore`.
    Service {
        /// Its socket.
        socket: PathBuf,
        /// The supervisor's control socket, asked `start:mapstore` when the socket does not
        /// answer (`None`: it runs all the time, or tests).
        supervisor: Option<PathBuf>,
    },
}

/// A chunk on its way to `upload.part`.
pub enum Chunk {
    /// Written by camweb.
    File(std::fs::File),
    /// Sent to the service.
    Sent(UnixStream),
}

fn answer(s: UnixStream) -> io::Result<()> {
    let mut line = String::new();
    BufReader::new(s.take(256)).read_line(&mut line)?;
    match line.trim_end() {
        "ok" => Ok(()),
        "" => Err(io::Error::other("mapstore: no answer")),
        e => Err(io::Error::other(format!("mapstore: {e}"))),
    }
}

impl Store {
    fn connect(&self) -> io::Result<UnixStream> {
        let Store::Service { socket, supervisor } = self else {
            return Err(io::Error::other("no service"));
        };
        let s = match (UnixStream::connect(socket), supervisor) {
            (Ok(s), _) => s,
            (Err(e), None) => return Err(e),
            (Err(_), Some(sup)) => {
                crate::v1::updater::ask_supervisor(
                    sup,
                    "{\"op\":\"start\",\"name\":\"mapstore\"}\n",
                )?;
                let t0 = Instant::now();
                loop {
                    match UnixStream::connect(socket) {
                        Ok(s) => break s,
                        Err(e) if t0.elapsed() > Duration::from_secs(10) => return Err(e),
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            }
        };
        s.set_read_timeout(Some(IO_WAIT))?;
        s.set_write_timeout(Some(IO_WAIT))?;
        Ok(s)
    }

    fn ask(&self, line: &str) -> io::Result<()> {
        let mut s = self.connect()?;
        s.write_all(line.as_bytes())?;
        answer(s)
    }

    /// Starts a chunk at `offset` of `upload.part`.
    pub fn begin(&self, dir: &Path, offset: u64) -> io::Result<Chunk> {
        match self {
            Store::Direct => open_part(dir, offset).map(Chunk::File),
            Store::Service { .. } => {
                let mut s = self.connect()?;
                s.write_all(format!("put {offset}\n").as_bytes())?;
                Ok(Chunk::Sent(s))
            }
        }
    }

    /// See [`cut`].
    pub fn cut(&self, dir: &Path, len: u64) -> io::Result<()> {
        match self {
            Store::Direct => cut(dir, len),
            Store::Service { .. } => self.ask(&format!("cut {len}\n")),
        }
    }

    /// See [`commit`].
    pub fn commit(&self, dir: &Path, id: &str) -> io::Result<()> {
        match self {
            Store::Direct => commit(dir, id),
            Store::Service { .. } => self.ask(&format!("commit {id}\n")),
        }
    }

    /// See [`remove`].
    pub fn remove(&self, dir: &Path, name: &str) -> io::Result<()> {
        match self {
            Store::Direct => remove(dir, name),
            Store::Service { .. } if name_ok(name) => self.ask(&format!("remove {name}\n")),
            Store::Service { .. } => Err(io::Error::other("bad name")),
        }
    }
}

impl Chunk {
    /// More of the chunk.
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        match self {
            Chunk::File(f) => f.write_all(data),
            Chunk::Sent(s) => {
                for part in data.chunks(1 << 20) {
                    s.write_all(&(part.len() as u32).to_le_bytes())?;
                    s.write_all(part)?;
                }
                Ok(())
            }
        }
    }

    /// The chunk is whole: onto the card.
    pub fn finish(self) -> io::Result<()> {
        match self {
            Chunk::File(f) => f.sync_data(),
            Chunk::Sent(mut s) => {
                s.write_all(&0u32.to_le_bytes())?;
                answer(s)
            }
        }
    }

    /// The chunk is not taken: `upload.part` is as long as before it (`offset`).
    pub fn abort(self, offset: u64) {
        match self {
            Chunk::File(f) => {
                let _ = f.set_len(offset);
            }
            Chunk::Sent(mut s) => {
                let _ = s.write_all(&ABORT.to_le_bytes());
                let _ = answer(s);
            }
        }
    }
}
