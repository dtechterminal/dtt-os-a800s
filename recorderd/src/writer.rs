//! The card writer: every write, sync, rename and delete on the SD card, in one ordered queue,
//! so the engine thread never waits on the card (CAMERA-ISSUES R20).
//!
//! The engine builds fragments, keeps clip state and decides; the writer does the I/O in the
//! order the engine asked for it. Two modes, same code ([`Worker`]):
//! - **thread** (the camera): ops go to the `card-writer` thread. Results come back as
//!   [`Event`]s the engine polls. The engine admits media to the queue against
//!   [`Io::queued_bytes`] ([`crate::pipeline`]: GOP-aligned, low-resolution first), so a slow
//!   card drops whole GOPs from the files instead of stalling the engine, its live view and
//!   its commands.
//! - **direct** (simulations by default, the power-cut tests): each op runs at once in the
//!   caller's thread and file ops return their result; runs stay deterministic.
//!
//! Ordering is what keeps the power-cut guarantees: a file is created and synced before its
//! fragments, a fragment is written (and synced, per the policy) before its Incident journal
//! line, a rename comes after the create it refers to, and a hasher job for a file is passed
//! on only after every write queued before it. [`Io::barrier`] waits until everything queued
//! is done: the engine calls it before a clean-stop mark, at a power-loss warning, and before
//! the rare commands that read the card themselves (delete, Not an event, format).

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::clip::WriteStat;
use crate::hal::{Storage, StreamId};
use crate::incident::Job;
use crate::pipeline::Slowest;
use crate::storage::LoopOutcome;

/// Default budget of the writer queue: media bytes waiting for the card before the engine
/// drops GOPs from the files (about 2.5 s of every stream at 4K, 36 Mb/s front).
pub const WRITER_BYTES: u64 = 12 << 20;

/// An op at least this long counts as slow (status, the pipeline report).
pub const SLOW_OP_MS: f64 = 150.0;

/// A closure run on the writer, in order.
pub type Task = Box<dyn FnOnce(&mut Worker) + Send>;

/// One operation.
pub enum Op {
    /// Create a clip: `create_new`, the init segment, `fdatasync`, the directory synced.
    Create {
        /// File id ([`Io::next_id`]).
        id: u64,
        /// Stream (for events).
        stream: StreamId,
        /// Absolute path.
        abs: PathBuf,
        /// Path relative to the card root (the loop never deletes it while open).
        rel: String,
        /// Init segment.
        init: Vec<u8>,
    },
    /// Append one fragment.
    Write {
        /// File id.
        id: u64,
        /// Stream.
        stream: StreamId,
        /// `moof`+`mdat`.
        bytes: Vec<u8>,
        /// Offset it goes to (the file's length before it).
        offset: u64,
        /// `fdatasync` after it.
        sync: bool,
        /// Time of the next sample (`None`: at close).
        end_us: Option<u64>,
        /// Incident journal line to append (and sync) once the fragment is written.
        journal: Option<(PathBuf, Vec<u8>)>,
    },
    /// `fdatasync` now (power-loss warning).
    Sync {
        /// File id.
        id: u64,
    },
    /// `fsync` and close.
    Close {
        /// File id.
        id: u64,
        /// Stream.
        stream: StreamId,
    },
    /// Pass a job on to the hasher.
    Hash(Job),
    /// Anything else, by name (renames, journals, thumbnails, the GPS log, the loop).
    Run(&'static str, Task),
    /// Reply once everything before it is done.
    Barrier(mpsc::Sender<()>),
}

impl Op {
    fn name(&self) -> String {
        match self {
            Op::Create { stream, .. } => format!("create {}", stream.name()),
            Op::Write { stream, .. } => format!("write {}", stream.name()),
            Op::Sync { .. } => "sync".into(),
            Op::Close { stream, .. } => format!("close {}", stream.name()),
            Op::Hash(_) => "hash job".into(),
            Op::Run(n, _) => (*n).into(),
            Op::Barrier(_) => "barrier".into(),
        }
    }

    fn bytes(&self) -> u64 {
        match self {
            Op::Create { init, .. } => init.len() as u64,
            Op::Write { bytes, .. } => bytes.len() as u64,
            _ => 0,
        }
    }
}

/// What the writer tells the engine (thread mode; direct mode returns file results instead).
#[derive(Debug)]
pub enum Event {
    /// A fragment is on the card (written, synced per the policy).
    Written {
        /// Stream.
        stream: StreamId,
        /// File id.
        id: u64,
        /// Bytes, time, synced.
        stat: WriteStat,
        /// Time of the next sample (`None`: at close).
        end_us: Option<u64>,
    },
    /// A file op failed (once per file; its later ops are skipped), or (`journal`) an
    /// Incident journal line could not be written (the clip goes on).
    Failed {
        /// Stream.
        stream: StreamId,
        /// File id.
        id: u64,
        /// `open`, `write`, `sync`, `close`, `journal`.
        what: &'static str,
        /// The error.
        message: String,
    },
    /// A loop pass.
    Room(Result<LoopOutcome, String>),
    /// Bytes held by protected clips.
    ProtectedBytes(u64),
    /// An activity entry for the engine to write (`kind`, data).
    Activity(&'static str, Value),
}

/// Writer counters (shared).
#[derive(Debug, Default)]
pub struct IoStats {
    queued: AtomicU64,
    max_queued: AtomicU64,
    period_max_queued: AtomicU64,
    next_id: AtomicU64,
    ops: AtomicU64,
    slow_ops: AtomicU64,
    period_slow_ops: AtomicU64,
    slow: Mutex<(Slowest, Slowest)>,
}

impl IoStats {
    fn op_done(&self, took: Duration, name: impl FnOnce() -> String) {
        self.ops.fetch_add(1, Ordering::Relaxed);
        let ms = took.as_secs_f64() * 1000.0;
        if ms >= SLOW_OP_MS {
            self.slow_ops.fetch_add(1, Ordering::Relaxed);
            self.period_slow_ops.fetch_add(1, Ordering::Relaxed);
        }
        let mut s = self.slow.lock().expect("writer stats");
        if ms > s.0.ms || ms > s.1.ms {
            let n = name();
            s.0.note(ms, &n);
            s.1.note(ms, &n);
        }
    }
}

struct OpenClip {
    file: File,
    stream: StreamId,
    rel: String,
    synced_to: u64,
    end: u64,
}

/// The writer's state: open clips, the GPS log, where to send events and hasher jobs.
pub struct Worker {
    files: HashMap<u64, OpenClip>,
    failed: HashSet<u64>,
    /// The card (sizes, the simulation's slow-card hook); `None` in bare uses.
    pub storage: Option<Arc<dyn Storage>>,
    hasher: Option<mpsc::Sender<Job>>,
    events: mpsc::Sender<Event>,
    /// The GPS log being written.
    pub gps: Option<crate::gps::GpsLog>,
}

impl Worker {
    /// Sends an event to the engine.
    pub fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    /// Paths (relative) of the clips open now: the loop never deletes them.
    pub fn open_rels(&self) -> HashSet<String> {
        self.files.values().map(|f| f.rel.clone()).collect()
    }

    /// A clip moved (protect, Not an event): its path for [`Worker::open_rels`].
    pub fn renamed(&mut self, from: &str, to: &str) {
        for f in self.files.values_mut() {
            if f.rel == from {
                f.rel = to.to_owned();
            }
        }
    }

    fn file(&mut self, id: u64) -> io::Result<&mut OpenClip> {
        self.files
            .get_mut(&id)
            .ok_or_else(|| io::Error::other("file not open"))
    }

    /// Runs one op. File ops return their result; the rest report through events.
    fn exec(&mut self, op: Op) -> io::Result<Option<WriteStat>> {
        match op {
            Op::Create {
                id,
                stream,
                abs,
                rel,
                init,
            } => {
                if let Some(d) = abs.parent() {
                    std::fs::create_dir_all(d)?;
                }
                let mut file = OpenOptions::new().write(true).create_new(true).open(&abs)?;
                file.write_all(&init)?;
                file.sync_data()?;
                if let Some(d) = abs.parent() {
                    crate::sys::sync_dir(d);
                }
                self.files.insert(
                    id,
                    OpenClip {
                        file,
                        stream,
                        rel,
                        synced_to: 0,
                        end: init.len() as u64,
                    },
                );
                Ok(None)
            }
            Op::Write {
                id,
                stream,
                bytes,
                offset,
                sync,
                journal,
                ..
            } => {
                let t = Instant::now();
                let f = self.file(id)?;
                f.file.write_all(&bytes)?;
                crate::sys::start_writeback(&f.file, offset, bytes.len() as u64);
                f.end = offset + bytes.len() as u64;
                if sync {
                    f.file.sync_data()?;
                    let end = f.end;
                    drop_synced(f, end);
                }
                if let Some(s) = &self.storage {
                    s.after_write(bytes.len());
                }
                // The journal line after its fragment: a line never names bytes a cut lost.
                // A journal error is reported; the clip goes on (the manifest is completed
                // from the clip at the next start if the journal is short).
                if let Some((path, line)) = journal
                    && let Err(e) = crate::incident::append_journal(&path, &line)
                {
                    self.emit(Event::Failed {
                        stream,
                        id,
                        what: "journal",
                        message: format!("{}: {e}", path.display()),
                    });
                }
                Ok(Some(WriteStat {
                    bytes: bytes.len(),
                    latency_ms: t.elapsed().as_secs_f64() * 1000.0,
                    synced: sync,
                }))
            }
            Op::Sync { id } => {
                let f = self.file(id)?;
                f.file.sync_data()?;
                let end = f.end;
                drop_synced(f, end);
                Ok(None)
            }
            Op::Close { id, .. } => {
                let f = self
                    .files
                    .remove(&id)
                    .ok_or_else(|| io::Error::other("file not open"))?;
                f.file.sync_all()?;
                Ok(None)
            }
            Op::Hash(job) => {
                if let Some(h) = &self.hasher {
                    let _ = h.send(job);
                }
                Ok(None)
            }
            Op::Run(_, task) => {
                task(self);
                Ok(None)
            }
            Op::Barrier(tx) => {
                let _ = tx.send(());
                Ok(None)
            }
        }
    }

    /// Thread mode: one op, its result turned into events.
    fn run_queued(&mut self, op: Op) {
        let (id, stream, what) = match &op {
            Op::Create { id, stream, .. } => (Some(*id), Some(*stream), "open"),
            Op::Write { id, stream, .. } => (Some(*id), Some(*stream), "write"),
            Op::Sync { id } => (Some(*id), None, "sync"),
            Op::Close { id, stream } => (Some(*id), Some(*stream), "close"),
            _ => (None, None, ""),
        };
        if let Some(id) = id
            && self.failed.contains(&id)
        {
            // A failed file: its later ops are skipped (the engine was told once).
            if matches!(op, Op::Close { .. }) {
                self.failed.remove(&id);
            }
            return;
        }
        let end_us = match &op {
            Op::Write { end_us, .. } => *end_us,
            _ => None,
        };
        let stream = stream.or_else(|| id.and_then(|i| self.files.get(&i)).map(|f| f.stream));
        match self.exec(op) {
            Ok(Some(stat)) => {
                if let (Some(id), Some(stream)) = (id, stream) {
                    self.emit(Event::Written {
                        stream,
                        id,
                        stat,
                        end_us,
                    });
                }
            }
            Ok(None) => {}
            Err(e) => {
                if let (Some(id), Some(stream)) = (id, stream) {
                    if what != "close" {
                        self.failed.insert(id);
                    }
                    self.files.remove(&id);
                    self.emit(Event::Failed {
                        stream,
                        id,
                        what,
                        message: e.to_string(),
                    });
                }
            }
        }
    }
}

/// Everything up to `end` is on the card: out of the page cache.
fn drop_synced(f: &mut OpenClip, end: u64) {
    if end > f.synced_to {
        crate::sys::drop_cached(&f.file, f.synced_to, end - f.synced_to);
        f.synced_to = end;
    }
}

#[derive(Clone)]
enum Mode {
    Direct(Arc<Mutex<Worker>>),
    Thread(mpsc::Sender<Op>),
}

/// Handle to the writer; cheap to clone.
#[derive(Clone)]
pub struct Io {
    mode: Mode,
    stats: Arc<IoStats>,
}

/// What a writer is made with.
#[derive(Default)]
pub struct WorkerEnv {
    /// The card.
    pub storage: Option<Arc<dyn Storage>>,
    /// The hasher's queue.
    pub hasher: Option<mpsc::Sender<Job>>,
}

impl WorkerEnv {
    fn worker(self, events: mpsc::Sender<Event>) -> Worker {
        Worker {
            files: HashMap::new(),
            failed: HashSet::new(),
            storage: self.storage,
            hasher: self.hasher,
            events,
            gps: None,
        }
    }
}

impl Io {
    /// Ops run at once in the caller's thread.
    pub fn direct(env: WorkerEnv) -> (Self, mpsc::Receiver<Event>) {
        let (etx, erx) = mpsc::channel();
        let io = Self {
            mode: Mode::Direct(Arc::new(Mutex::new(env.worker(etx)))),
            stats: Arc::default(),
        };
        (io, erx)
    }

    /// Ops run on the `card-writer` thread (real-time I/O class, as the engine had). The
    /// thread ends when the last handle is dropped.
    pub fn thread(env: WorkerEnv) -> io::Result<(Self, mpsc::Receiver<Event>)> {
        let (etx, erx) = mpsc::channel();
        let (tx, rx) = mpsc::channel::<Op>();
        let stats: Arc<IoStats> = Arc::default();
        let st = stats.clone();
        let mut w = env.worker(etx);
        std::thread::Builder::new()
            .name("card-writer".into())
            .spawn(move || {
                crate::sys::set_io_priority(crate::sys::IoPriority::Recording);
                while let Ok(op) = rx.recv() {
                    let n = op.bytes();
                    let t = Instant::now();
                    let name = op.name();
                    w.run_queued(op);
                    st.queued.fetch_sub(n, Ordering::Relaxed);
                    st.op_done(t.elapsed(), || name);
                }
            })?;
        Ok((
            Self {
                mode: Mode::Thread(tx),
                stats,
            },
            erx,
        ))
    }

    /// Whether ops run at once in the caller's thread.
    pub fn is_direct(&self) -> bool {
        matches!(self.mode, Mode::Direct(_))
    }

    /// A new file id.
    pub fn next_id(&self) -> u64 {
        self.stats.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Media bytes queued and not yet written.
    pub fn queued_bytes(&self) -> u64 {
        self.stats.queued.load(Ordering::Relaxed)
    }

    /// Most media bytes queued at once.
    pub fn max_queued_bytes(&self) -> u64 {
        self.stats.max_queued.load(Ordering::Relaxed)
    }

    /// Ops done.
    pub fn ops(&self) -> u64 {
        self.stats.ops.load(Ordering::Relaxed)
    }

    /// Ops of at least [`SLOW_OP_MS`] since the start.
    pub fn slow_ops(&self) -> u64 {
        self.stats.slow_ops.load(Ordering::Relaxed)
    }

    /// Slowest op since the start, and in the current period ([`Io::take_period`]).
    pub fn slowest(&self) -> (Slowest, Slowest) {
        self.stats.slow.lock().expect("writer stats").clone()
    }

    /// Ends a reporting period: its slowest op, slow-op count and queue high-water mark.
    pub fn take_period(&self) -> (Slowest, u64, u64) {
        let slowest = std::mem::take(&mut self.stats.slow.lock().expect("writer stats").1);
        (
            slowest,
            self.stats.period_slow_ops.swap(0, Ordering::Relaxed),
            self.stats
                .period_max_queued
                .swap(self.queued_bytes(), Ordering::Relaxed),
        )
    }

    /// Queues one op (direct: runs it). File ops in direct mode return their result; in
    /// thread mode their result comes as an [`Event`] and this returns `Ok(None)`.
    pub fn submit(&self, op: Op) -> io::Result<Option<WriteStat>> {
        match &self.mode {
            Mode::Direct(w) => {
                let t = Instant::now();
                let name = op.name();
                let r = w.lock().expect("writer").exec(op);
                self.stats.op_done(t.elapsed(), || name);
                r
            }
            Mode::Thread(tx) => {
                let n = op.bytes();
                let q = self.stats.queued.fetch_add(n, Ordering::Relaxed) + n;
                self.stats.max_queued.fetch_max(q, Ordering::Relaxed);
                self.stats.period_max_queued.fetch_max(q, Ordering::Relaxed);
                tx.send(op).map_err(|e| {
                    self.stats.queued.fetch_sub(e.0.bytes(), Ordering::Relaxed);
                    io::Error::other("the card writer stopped")
                })?;
                Ok(None)
            }
        }
    }

    /// Runs `task` on the writer, in order.
    pub fn run(&self, name: &'static str, task: impl FnOnce(&mut Worker) + Send + 'static) {
        if let Err(e) = self.submit(Op::Run(name, Box::new(task))) {
            eprintln!("recorderd: {name}: {e}");
        }
    }

    /// Passes a hasher job on after everything queued before it.
    pub fn to_hasher(&self, job: Job) {
        let _ = self.submit(Op::Hash(job));
    }

    /// Waits until everything queued so far is done (direct: nothing to wait for).
    pub fn barrier(&self) {
        if let Mode::Thread(tx) = &self.mode {
            let (btx, brx) = mpsc::channel();
            if tx.send(Op::Barrier(btx)).is_ok() {
                let _ = brx.recv();
            }
        }
    }
}

/// Renames `from` to `to` under `root` (creating the target folder), on the writer. Errors are
/// logged, as the engine did when it renamed itself.
pub fn rename_on(w: &mut Worker, root: &Path, from: &str, to: &str) -> bool {
    let (a, b) = (root.join(from), root.join(to));
    if let Some(d) = b.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match std::fs::rename(&a, &b) {
        Ok(()) => {
            w.renamed(from, to);
            true
        }
        Err(e) => {
            eprintln!("recorderd: move {from}: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_ops_run_in_order_and_report() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (io, ev) = Io::thread(WorkerEnv::default()).unwrap();
        let s = StreamId::REAR_MAIN;
        let id = io.next_id();
        let abs = dir.join("a.mp4");
        io.submit(Op::Create {
            id,
            stream: s,
            abs: abs.clone(),
            rel: "a.mp4".into(),
            init: b"init".to_vec(),
        })
        .unwrap();
        for k in 0..3u64 {
            io.submit(Op::Write {
                id,
                stream: s,
                bytes: vec![k as u8; 10],
                offset: 4 + k * 10,
                sync: k == 2,
                end_us: Some(k),
                journal: None,
            })
            .unwrap();
        }
        io.submit(Op::Close { id, stream: s }).unwrap();
        // A write to a file that never opened fails once, and its close is skipped.
        let bad = io.next_id();
        io.submit(Op::Create {
            id: bad,
            stream: s,
            abs: dir.join("no/such/\0dir"),
            rel: "x".into(),
            init: Vec::new(),
        })
        .unwrap();
        io.submit(Op::Write {
            id: bad,
            stream: s,
            bytes: vec![1],
            offset: 0,
            sync: false,
            end_us: None,
            journal: None,
        })
        .unwrap();
        io.barrier();
        assert_eq!(io.queued_bytes(), 0);
        let got: Vec<Event> = ev.try_iter().collect();
        let written = got
            .iter()
            .filter(|e| matches!(e, Event::Written { .. }))
            .count();
        assert_eq!(written, 3);
        let failed: Vec<_> = got
            .iter()
            .filter_map(|e| match e {
                Event::Failed { id, what, .. } => Some((*id, *what)),
                _ => None,
            })
            .collect();
        assert_eq!(failed, vec![(bad, "open")]);
        let b = std::fs::read(&abs).unwrap();
        assert_eq!(b.len(), 34);
        assert_eq!(&b[..4], b"init");
        assert!(io.slowest().0.ms >= 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
