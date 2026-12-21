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
//! fragments, a rename comes after the create it refers to, and a hasher job for a file is
//! passed on only after every write queued before it. [`Io::barrier`] waits until everything
//! queued is done: the engine calls it before a clean-stop mark, at a power-loss warning, and
//! before the rare commands that read the card themselves (delete, Not an event, format).
//!
//! A fragment comes as the buffers it was collected in ([`Parts`]: the `moof` and the `mdat`
//! header, then every sample) and goes to the kernel with `writev`, [`WRITEV_BUFFERS`] buffers
//! a call, so its bytes are copied once here, into the page cache, and nowhere before
//! ([`write_parts`]).
//!
//! Incident hashing ([`crate::incident`]) costs the writer no SHA-256: a flagged clip queues a
//! hasher job behind each fragment write, sharing the fragment's buffers, and the writer
//! passes it on once the write is done ([`Op::Hash`]). The hasher sends each fragment's
//! journal line back ([`Op::Journal`]). The writer appends a line only once the bytes it
//! names are synced (a line never names bytes a power cut lost), all the lines that are due
//! in one append with one `fdatasync` per journal, right after a sync of a clip; while no
//! clip is open (after a stop) no such sync is coming, and a line goes to the card when it
//! arrives. No journal file stays open between two appends, and a line never creates one.
//! The writer never waits for the hasher: the lock they share for a cancel is only taken
//! when it is free, and what that put off is done at the next journal op or sync
//! ([`crate::incident::Journals::owed`]); only a barrier, whose caller waits for all of it,
//! tries for up to [`BARRIER_JOURNAL_WAIT`].
//!
//! Syncs come in bursts ([`SyncAfter::Burst`]). The stream that leads a clip set (the front)
//! syncs on its fragment count as before; the fragment that is due carries the other open
//! files that have unsynced bytes, and the writer syncs them right behind it: the leader's
//! file, the other main file, a low-resolution file when its turn has come, then the journal
//! lines all of that made due, in that order. Before, every stream synced on its own count
//! and the card was asked to commit at three unrelated moments every two seconds (every
//! second while a set was protected). A stream syncs alone ([`SyncAfter::Alone`]) only while
//! no leader records or the leader gives no frames, or when the leader's burst is overdue
//! ([`crate::clip`]). If the leader's own write fails, the files its burst named are synced
//! all the same.
//!
//! The queue carries card work only. A thumbnail's JPEG is encoded on a helper thread
//! ([`crate::thumb`]) and comes here as bytes to write; the loop's pass lists the card by
//! name and sizes nothing ([`crate::storage::make_room`]).
//!
//! What the writer measures ([`IoStats`], status `pipeline.writer`): every op's time under a
//! static name (no string is built per op), the slowest op of each [`Kind`], and for fragment
//! writes the `write` and the `fdatasync` apart, each with a histogram, since a card that is
//! slow to take data and one that is slow to commit it need different cures; how many
//! `writev` calls and buffers the fragments took, and how many calls the kernel cut short
//! ([`Writev`]); the sync bursts, the files they synced and the syncs a stream made alone
//! ([`Bursts`]). For the frame ledger ([`crate::ledger`]) it counts the video frames of the
//! fragments it was handed, wrote, and could not write.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, IoSlice, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::clip::WriteStat;
use crate::hal::{CardStep, Storage, StreamId};
use crate::incident::{Job, JournalOp, Journals, Link};
use crate::ledger::{CARD_US, Hist, HistSnap};
use crate::mp4::write::Parts;
use crate::pipeline::{AUDIO_SLOT, Slowest, slot};
use crate::storage::LoopOutcome;

/// Default budget of the writer queue: media bytes waiting for the card before the engine
/// drops GOPs from the files: about 7 s of the 4K front stream alone (36 Mb/s), about 5 s
/// with a rear main stream as well. The ACCEPT run (12 MiB, 20 Dec) lost frames with an
/// `fdatasync` held up to 5.7 s by another writer on a nearly full card, and a 1 s stall
/// lost low-resolution frames. Held only while the card falls behind; an empty queue costs
/// nothing.
pub const WRITER_BYTES: u64 = 32 << 20;

/// The part of [`WRITER_BYTES`] low-resolution streams may fill, in eighths: their GOPs go
/// first, and the last quarter is for the main streams. A low stream is a few percent of
/// the bytes, so dropping it earlier frees almost nothing.
pub const LOW_EIGHTHS: u64 = 6;

/// An op at least this long counts as slow (status, the pipeline report).
pub const SLOW_OP_MS: f64 = 150.0;

/// Most buffers one `writev` is given. A 4K fragment at 30 fps with audio is 47 (the head, 30
/// samples, 16 audio frames) and goes in one call; 1080p60 with audio is 77 and takes two.
/// The kernel's own limit is 1024 (`IOV_MAX`); 64 keeps the list on the stack (512 B on the
/// camera).
pub const WRITEV_BUFFERS: usize = 64;

/// For how long a barrier tries again to write the journal lines that are due when the
/// cancel lock is taken at that moment ([`crate::incident::Journals::flush_within`]). The
/// hasher has that lock for one rename, the engine for one push to a list; a holder that is
/// kept off the CPU for longer is not waited for, and the lines go with the next journal op.
pub const BARRIER_JOURNAL_WAIT: Duration = Duration::from_millis(20);

/// The name of the loop's pass among the [`Op::Run`] tasks: timed as its own [`Kind`].
pub const LOOP_OP: &str = "loop";
/// The name of a thumbnail's write among the [`Op::Run`] tasks: timed as its own [`Kind`].
pub const THUMBNAIL_OP: &str = "thumbnail";

/// Most files a burst syncs behind its leader: every other video stream's.
pub const BURST_OTHERS: usize = AUDIO_SLOT - 1;

/// What a fragment write syncs once its bytes are with the kernel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SyncAfter {
    /// Nothing.
    #[default]
    No,
    /// Its own file, then the journal lines that made due: a stream on its own count.
    Alone,
    /// A burst: its own file, then these files in this order (writer ids, 0 for none), then
    /// the journal lines all of it made due. A file that is not open, or has nothing unsynced,
    /// is passed over.
    Burst([u64; BURST_OTHERS]),
}

impl SyncAfter {
    /// Whether the fragment's own file is synced.
    pub fn syncs(self) -> bool {
        self != SyncAfter::No
    }
}

impl From<bool> for SyncAfter {
    /// `true`: the fragment's own file, alone.
    fn from(sync: bool) -> Self {
        if sync {
            SyncAfter::Alone
        } else {
            SyncAfter::No
        }
    }
}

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
        /// `moof`+`mdat` in the buffers they were collected in, shared with the fragment's
        /// hasher job if the clip is flagged.
        bytes: Arc<Parts>,
        /// Offset it goes to (the file's length before it).
        offset: u64,
        /// What is synced after it.
        sync: SyncAfter,
        /// Time of the next sample (`None`: at close).
        end_us: Option<u64>,
        /// Video frames in the fragment (the frame ledger counts them written or failed).
        frames: u32,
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
    /// Pass a job on to the hasher. A fragment keeps its bytes only while they fit beside
    /// what the hasher holds ([`Link::forward`]); a job of a file that is not open here (its
    /// create or a write failed) is not passed on.
    Hash(Job),
    /// Incident journal work: create one, take a line from the hasher, forget one.
    Journal(JournalOp),
    /// Anything else, by name (renames, thumbnails' bytes, the GPS log, the loop).
    Run(&'static str, Task),
    /// Reply once everything before it is done.
    Barrier(mpsc::Sender<()>),
}

/// The kinds of card work timed apart (`pipeline.writer.slowest_by_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Creating a clip: the file, its init segment, both synced.
    Create,
    /// The `write` of a fragment (and the simulation's slow-card hook).
    Write,
    /// An `fdatasync`: a fragment's, or the one of a power-loss warning.
    Sync,
    /// `fsync` and close.
    Close,
    /// An Incident journal: its creation, and the lines appended with a sync of a clip.
    Journal,
    /// A loop pass ([`LOOP_OP`]): the card's space, and when something is to delete the
    /// listing by name and the deletions.
    Loop,
    /// A thumbnail's write ([`THUMBNAIL_OP`]): the bytes only, the JPEG was encoded elsewhere.
    Thumbnail,
    /// Anything else by name ([`Op::Run`]): renames, the GPS log, the protected clips' sizes.
    Run,
}

impl Kind {
    /// How many kinds there are.
    pub const N: usize = 8;

    /// All of them, in counter order.
    pub const ALL: [Kind; Self::N] = [
        Kind::Create,
        Kind::Write,
        Kind::Sync,
        Kind::Close,
        Kind::Journal,
        Kind::Loop,
        Kind::Thumbnail,
        Kind::Run,
    ];

    /// The name status uses.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Create => "create",
            Kind::Write => "write",
            Kind::Sync => "sync",
            Kind::Close => "close",
            Kind::Journal => "journal",
            Kind::Loop => "loop",
            Kind::Thumbnail => "thumbnail",
            Kind::Run => "run",
        }
    }
}

/// `create front-main`, `write rear-low`, …: an op's name, without building a string for it.
fn stream_op(kind: Kind, stream: StreamId) -> &'static str {
    const NAMES: [[&str; AUDIO_SLOT]; 4] = [
        [
            "create front-main",
            "create front-low",
            "create rear-main",
            "create rear-low",
        ],
        [
            "write front-main",
            "write front-low",
            "write rear-main",
            "write rear-low",
        ],
        [
            "sync front-main",
            "sync front-low",
            "sync rear-main",
            "sync rear-low",
        ],
        [
            "close front-main",
            "close front-low",
            "close rear-main",
            "close rear-low",
        ],
    ];
    let row = match kind {
        Kind::Create => 0,
        Kind::Write => 1,
        Kind::Sync => 2,
        _ => 3,
    };
    NAMES[row][slot(stream)]
}

/// What the counters need of an op once it has been handed over.
#[derive(Debug, Clone, Copy)]
struct OpMeta {
    name: &'static str,
    kind: Option<Kind>,
    /// A fragment write's sync, named apart.
    sync_name: &'static str,
    bytes: u64,
    /// A fragment write: its stream's slot and its video frames.
    frames: Option<(usize, u64)>,
}

impl Op {
    fn meta(&self) -> OpMeta {
        let (name, kind) = match self {
            Op::Create { stream, .. } => (stream_op(Kind::Create, *stream), Some(Kind::Create)),
            Op::Write { stream, .. } => (stream_op(Kind::Write, *stream), Some(Kind::Write)),
            Op::Sync { .. } => ("sync", Some(Kind::Sync)),
            Op::Close { stream, .. } => (stream_op(Kind::Close, *stream), Some(Kind::Close)),
            Op::Hash(_) => ("hash job", None),
            Op::Journal(JournalOp::Open { .. }) => ("journal", Some(Kind::Journal)),
            Op::Journal(JournalOp::Line { .. }) => ("journal line", None),
            Op::Journal(JournalOp::End { .. }) => ("journal end", None),
            Op::Run(n, _) => (
                *n,
                Some(match *n {
                    LOOP_OP => Kind::Loop,
                    THUMBNAIL_OP => Kind::Thumbnail,
                    _ => Kind::Run,
                }),
            ),
            Op::Barrier(_) => ("barrier", None),
        };
        let (sync_name, frames) = match self {
            Op::Write { stream, frames, .. } => (
                stream_op(Kind::Sync, *stream),
                Some((slot(*stream), u64::from(*frames))),
            ),
            _ => ("sync", None),
        };
        OpMeta {
            name,
            kind,
            sync_name,
            bytes: self.bytes(),
            frames,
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
    /// A file op failed (once per file; its later ops are skipped).
    Failed {
        /// Stream.
        stream: StreamId,
        /// File id.
        id: u64,
        /// `open`, `write`, `sync`, `close`.
        what: &'static str,
        /// The error.
        message: String,
    },
    /// An Incident journal could not be created or appended to (`path: error`). The clip goes
    /// on; the manifest is completed from the clip at the next start if the journal is short.
    JournalFailed(String),
    /// A loop pass.
    Room(Result<LoopOutcome, String>),
    /// Bytes held by protected clips.
    ProtectedBytes(u64),
    /// An activity entry for the engine to write (`kind`, data).
    Activity(&'static str, Value),
}

/// The slowest ops: since the start, in the current period, and of each [`Kind`].
#[derive(Debug, Default)]
struct Slow {
    all: Slowest,
    period: Slowest,
    kinds: [Slowest; Kind::N],
}

/// Video frames of one stream's fragments, as the writer saw them (the frame ledger).
#[derive(Debug, Default)]
struct FrameCounters {
    submitted: AtomicU64,
    written: AtomicU64,
    failed: AtomicU64,
    clip_lost: AtomicU64,
}

/// [`Io::frames`]: one stream's video frames at the writer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Frames {
    /// In fragments handed to the writer.
    pub submitted: u64,
    /// In fragments whose write returned.
    pub written: u64,
    /// In fragments whose write failed, or that were skipped after their file failed.
    pub failed: u64,
    /// Lost before the writer got them ([`Io::frames_lost`]).
    pub clip_lost: u64,
}

/// Writer counters (shared).
#[derive(Debug)]
pub struct IoStats {
    queued: AtomicU64,
    max_queued: AtomicU64,
    period_max_queued: AtomicU64,
    next_id: AtomicU64,
    ops: AtomicU64,
    slow_ops: AtomicU64,
    period_slow_ops: AtomicU64,
    slow: Mutex<Slow>,
    /// The `write` of each fragment.
    write: Hist,
    /// Each `fdatasync`.
    sync: Hist,
    /// The `writev` calls of the fragments written (one lock a fragment, so a status reads
    /// figures that belong together).
    writev: Mutex<Writev>,
    /// Sync bursts led, the files they synced, and syncs a stream made alone.
    bursts: AtomicU64,
    burst_files: AtomicU64,
    alone: AtomicU64,
    frames: [FrameCounters; AUDIO_SLOT],
}

/// [`Io::bursts`]: how the fragment writes synced (`pipeline.writer.bursts`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bursts {
    /// Bursts: syncing fragments of the stream that leads ([`SyncAfter::Burst`]).
    pub n: u64,
    /// Files those bursts synced, the leader's own included (one `fdatasync` each).
    pub files: u64,
    /// Fragments that synced their own file alone ([`SyncAfter::Alone`]).
    pub alone: u64,
}

/// [`Io::writev`]: how the fragments written so far went to the kernel
/// (`pipeline.writer.writev` with the detail).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Writev {
    /// Fragments written.
    pub fragments: u64,
    /// `writev` calls they took: one a fragment, one more for every [`WRITEV_BUFFERS`]
    /// buffers past the first, and one more for every call cut short.
    pub calls: u64,
    /// Buffers handed over: a fragment's head, its video samples and its audio frames.
    pub buffers: u64,
    /// Most buffers in one fragment.
    pub max_buffers: u64,
    /// Calls that took only part of what they were given; the rest went with the next call.
    pub short: u64,
}

/// What one fragment's [`write_parts`] took.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Vectored {
    calls: u32,
    buffers: u32,
    short: u32,
}

/// Writes `parts` to `w` in order with vectored writes of at most [`WRITEV_BUFFERS`] buffers
/// each, so a fragment of more buffers than that takes several calls. A call that takes only
/// part of its buffers (a short write: the kernel may return one at any byte) is followed by
/// one for the rest of them, from the byte it stopped at, before the next buffers are taken;
/// an interrupted call is made again. Empty buffers are left out, so a call that returns 0
/// took nothing of at least one byte: an error, as in `write_all`.
fn write_parts<'a, W: Write + ?Sized>(
    w: &mut W,
    parts: impl IntoIterator<Item = &'a [u8]>,
) -> io::Result<Vectored> {
    let mut parts = parts.into_iter().filter(|p| !p.is_empty());
    let mut done = Vectored::default();
    let mut batch = [IoSlice::new(&[]); WRITEV_BUFFERS];
    loop {
        let mut n = 0;
        for p in parts.by_ref().take(WRITEV_BUFFERS) {
            batch[n] = IoSlice::new(p);
            n += 1;
        }
        if n == 0 {
            return Ok(done);
        }
        done.buffers += n as u32;
        let mut left = &mut batch[..n];
        while !left.is_empty() {
            match w.write_vectored(left) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(taken) => {
                    done.calls += 1;
                    IoSlice::advance_slices(&mut left, taken);
                    if !left.is_empty() {
                        done.short += 1;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Default for IoStats {
    fn default() -> Self {
        Self {
            queued: AtomicU64::new(0),
            max_queued: AtomicU64::new(0),
            period_max_queued: AtomicU64::new(0),
            next_id: AtomicU64::new(0),
            ops: AtomicU64::new(0),
            slow_ops: AtomicU64::new(0),
            period_slow_ops: AtomicU64::new(0),
            slow: Mutex::default(),
            write: Hist::new(CARD_US),
            sync: Hist::new(CARD_US),
            writev: Mutex::default(),
            bursts: AtomicU64::new(0),
            burst_files: AtomicU64::new(0),
            alone: AtomicU64::new(0),
            frames: Default::default(),
        }
    }
}

impl IoStats {
    /// An op is handed over (queued, or about to run in line).
    fn submitted(&self, m: &OpMeta) {
        if let Some((slot, n)) = m.frames {
            self.frames[slot].submitted.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// A fragment went to the kernel.
    fn vectored(&self, v: Vectored) {
        let mut w = self.writev.lock().expect("writer stats");
        w.fragments += 1;
        w.calls += u64::from(v.calls);
        w.buffers += u64::from(v.buffers);
        w.max_buffers = w.max_buffers.max(u64::from(v.buffers));
        w.short += u64::from(v.short);
    }

    /// A fragment synced its own file: leading a burst, or alone.
    fn synced(&self, sync: SyncAfter) {
        match sync {
            SyncAfter::No => {}
            SyncAfter::Alone => {
                self.alone.fetch_add(1, Ordering::Relaxed);
            }
            SyncAfter::Burst(_) => {
                self.bursts.fetch_add(1, Ordering::Relaxed);
                self.burst_files.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// A burst synced one more file behind its leader's: an `fdatasync` like any other, in
    /// the histogram and among the slowest syncs under that file's stream.
    fn burst_file(&self, ms: f64, name: &'static str) {
        self.burst_files.fetch_add(1, Ordering::Relaxed);
        self.sync.add((ms * 1000.0) as u64);
        let mut s = self.slow.lock().expect("writer stats");
        s.kinds[Kind::Sync as usize].note(ms, name);
    }

    /// An op that was handed over never ran (the writer stopped).
    fn never_ran(&self, m: &OpMeta) {
        if let Some((slot, n)) = m.frames {
            self.frames[slot].failed.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// An op ran: `ok` unless it failed or was skipped after its file failed; `stat` for a
    /// fragment that was written; `journal_ms` the Incident journal lines appended with it.
    fn op_done(
        &self,
        m: &OpMeta,
        took: Duration,
        ok: bool,
        stat: Option<&WriteStat>,
        journal_ms: f64,
    ) {
        self.ops.fetch_add(1, Ordering::Relaxed);
        let ms = took.as_secs_f64() * 1000.0;
        if ms >= SLOW_OP_MS {
            self.slow_ops.fetch_add(1, Ordering::Relaxed);
            self.period_slow_ops.fetch_add(1, Ordering::Relaxed);
        }
        if let Some((slot, n)) = m.frames {
            let f = &self.frames[slot];
            let c = if ok { &f.written } else { &f.failed };
            c.fetch_add(n, Ordering::Relaxed);
        }
        let us = |ms: f64| (ms * 1000.0) as u64;
        match stat {
            Some(w) => {
                self.write.add(us(w.write_ms));
                if w.synced {
                    self.sync.add(us(w.sync_ms));
                }
            }
            None if ok && m.kind == Some(Kind::Sync) => self.sync.add(us(ms)),
            None => {}
        }
        let mut s = self.slow.lock().expect("writer stats");
        s.all.note(ms, m.name);
        s.period.note(ms, m.name);
        match (stat, m.kind) {
            // A fragment: its write and its sync apart.
            (Some(w), _) => {
                s.kinds[Kind::Write as usize].note(w.write_ms, m.name);
                if w.synced {
                    s.kinds[Kind::Sync as usize].note(w.sync_ms, m.sync_name);
                }
            }
            (None, Some(k)) => s.kinds[k as usize].note((ms - journal_ms).max(0.0), m.name),
            (None, None) => {}
        }
        // The journal lines that went to the card with the op, apart from it.
        if journal_ms > 0.0 {
            s.kinds[Kind::Journal as usize].note(journal_ms, "journal lines");
        }
    }
}

/// How an op ended on the writer.
struct Outcome {
    ok: bool,
    stat: Option<WriteStat>,
    journal_ms: f64,
}

struct OpenClip {
    file: File,
    stream: StreamId,
    rel: String,
    synced_to: u64,
    end: u64,
}

/// The writer's state: open clips, the Incident journals, the GPS log, where to send events
/// and hasher jobs.
pub struct Worker {
    files: HashMap<u64, OpenClip>,
    failed: HashSet<u64>,
    /// The card (sizes, the simulation's slow-card hook); `None` in bare uses.
    pub storage: Option<Arc<dyn Storage>>,
    hasher: Option<Link>,
    journals: Journals,
    /// Time the current op spent appending journal lines, milliseconds.
    journal_ms: f64,
    events: mpsc::Sender<Event>,
    stats: Arc<IoStats>,
    /// The GPS log being written.
    pub gps: Option<crate::gps::GpsLog>,
}

/// Tells the card what the writer just did ([`Storage::card_step`]).
fn step(storage: &Option<Arc<dyn Storage>>, s: &CardStep<'_>) {
    if let Some(card) = storage {
        card.card_step(s);
    }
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

    /// Forgets every Incident journal (the card is about to be formatted).
    pub fn forget_journals(&mut self) {
        self.journals.clear();
    }

    /// Appends the Incident journal lines whose fragments are synced, one append and one
    /// `fdatasync` per journal, and makes the journals that are owed. Called right after a
    /// sync of a clip, at a barrier (`wait`: [`BARRIER_JOURNAL_WAIT`]), for a line that
    /// comes while no clip is open, and at a journal op while something is owed.
    fn flush_journals(&mut self, wait: Duration) {
        let t = Instant::now();
        let storage = self.storage.as_deref();
        let done = if wait.is_zero() {
            self.journals.flush(storage)
        } else {
            self.journals.flush_within(storage, wait)
        };
        if done.appends > 0 || done.made > 0 || !done.errors.is_empty() {
            self.journal_ms += t.elapsed().as_secs_f64() * 1000.0;
        }
        for message in done.errors {
            self.emit(Event::JournalFailed(message));
        }
    }

    fn journal(&mut self, op: JournalOp) {
        // Whether the card gets what is due now, not with the next sync of a clip.
        let mut now = false;
        match op {
            JournalOp::Open {
                job,
                path,
                header,
                media,
                clip,
            } => {
                let (clip, synced) = match clip {
                    None => (None, u64::MAX),
                    Some(id) => match self.files.get(&id) {
                        Some(f) => (Some(id), f.synced_to),
                        // The file never opened: no journal for it.
                        None => return,
                    },
                };
                // Made now, or owed if the cancel lock is taken; not made if the job was
                // cancelled before the card writer came to it.
                let storage = self.storage.as_deref();
                let made =
                    self.journals
                        .open(job, path.clone(), header, media, clip, synced, storage);
                if let Err(e) = made {
                    self.emit(Event::JournalFailed(format!("{}: {e}", path.display())));
                }
            }
            JournalOp::Line { job, end, line } => {
                self.journals.line(job, end, line);
                // No clip is open (a stop, and the hasher still at the fragments written
                // last): no sync is coming that would take the line along, and nothing
                // waits for the card behind it. Every file a line can name is closed then,
                // so its bytes are synced.
                now = self.files.is_empty();
            }
            JournalOp::End { job } => self.journals.end(job),
        }
        // What a taken cancel lock put off is tried again at every journal op: the hasher's
        // `End` comes right after it let the lock go.
        if now || self.journals.owed() {
            self.flush_journals(Duration::ZERO);
        }
    }

    /// One more file of a burst, behind the leader's own sync: `fdatasync`, its pages out of
    /// the cache, its journal lines made due. A file that is not open here (it failed, or it
    /// was closed, which synced it) or has nothing unsynced is passed over. An error is that
    /// file's own, as if its own sync had failed: its later ops are skipped and the engine is
    /// told once; the burst goes on.
    fn sync_other(&mut self, id: u64) {
        let Some(f) = self.files.get_mut(&id) else {
            return;
        };
        if f.end <= f.synced_to {
            return;
        }
        let (stream, end) = (f.stream, f.end);
        let t = Instant::now();
        match f.file.sync_data() {
            Ok(()) => {
                drop_synced(f, end);
                self.stats.burst_file(
                    t.elapsed().as_secs_f64() * 1000.0,
                    stream_op(Kind::Sync, stream),
                );
                step(&self.storage, &CardStep::Synced { clip: id, len: end });
                self.journals.synced(id, end);
            }
            Err(e) => {
                self.files.remove(&id);
                self.failed.insert(id);
                self.journals.closed(id, false);
                self.emit(Event::Failed {
                    stream,
                    id,
                    what: "sync",
                    message: e.to_string(),
                });
            }
        }
    }

    /// The files a burst syncs behind its leader `own`, in the order given.
    fn sync_others(&mut self, own: u64, sync: SyncAfter) {
        if let SyncAfter::Burst(others) = sync {
            for other in others.into_iter().filter(|o| *o != 0 && *o != own) {
                self.sync_other(other);
            }
        }
    }

    /// A burst whose leader could not be written or synced (its file failed, now or
    /// earlier): the other files are synced all the same, and their journal lines
    /// appended. The engine has counted them as synced from the moment it queued the burst.
    fn burst_without_leader(&mut self, own: u64, sync: SyncAfter) {
        if matches!(sync, SyncAfter::Burst(_)) {
            self.sync_others(own, sync);
            self.flush_journals(Duration::ZERO);
        }
    }

    /// Appends one fragment from the buffers it came in, syncs what `sync` says (its file;
    /// for a burst the other files behind it, in the order given), and then appends the
    /// journal lines that all of it made due.
    fn write(
        &mut self,
        id: u64,
        bytes: &Parts,
        offset: u64,
        sync: SyncAfter,
    ) -> io::Result<WriteStat> {
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let t = Instant::now();
        let f = self
            .files
            .get_mut(&id)
            .ok_or_else(|| io::Error::other("file not open"))?;
        let vectored = write_parts(&mut f.file, bytes.iter())?;
        self.stats.vectored(vectored);
        crate::sys::start_writeback(&f.file, offset, bytes.len() as u64);
        let end = offset + bytes.len() as u64;
        f.end = end;
        let mut write = t.elapsed();
        step(&self.storage, &CardStep::Written { clip: id, len: end });
        let mut sync_ms = 0.0;
        if sync.syncs() {
            let ts = Instant::now();
            f.file.sync_data()?;
            drop_synced(f, end);
            sync_ms = ms(ts.elapsed());
            step(&self.storage, &CardStep::Synced { clip: id, len: end });
            self.journals.synced(id, end);
            self.stats.synced(sync);
            self.sync_others(id, sync);
        }
        if let Some(s) = &self.storage {
            // The simulation's slow card: part of the write, as the trait says.
            let th = Instant::now();
            s.after_write(bytes.len());
            write += th.elapsed();
        }
        // The journal lines after their fragments: a line never names bytes a cut lost. They
        // go with a sync of a clip, after the last file of a burst, so the card flushes once
        // for the lines of several fragments and files. A journal error is reported; the clip
        // goes on (the manifest is completed from the clip at the next start if the journal
        // is short).
        if sync.syncs() {
            self.flush_journals(Duration::ZERO);
        }
        Ok(WriteStat {
            bytes: bytes.len(),
            latency_ms: ms(t.elapsed()),
            synced: sync.syncs(),
            write_ms: ms(write),
            sync_ms,
            journal_ms: self.journal_ms,
        })
    }

    fn sync(&mut self, id: u64) -> io::Result<()> {
        let f = self
            .files
            .get_mut(&id)
            .ok_or_else(|| io::Error::other("file not open"))?;
        f.file.sync_data()?;
        let end = f.end;
        drop_synced(f, end);
        step(&self.storage, &CardStep::Synced { clip: id, len: end });
        self.journals.synced(id, end);
        self.flush_journals(Duration::ZERO);
        Ok(())
    }

    fn close(&mut self, id: u64) -> io::Result<()> {
        let f = self
            .files
            .remove(&id)
            .ok_or_else(|| io::Error::other("file not open"))?;
        f.file.sync_all()?;
        let end = f.end;
        drop(f);
        step(&self.storage, &CardStep::Synced { clip: id, len: end });
        step(&self.storage, &CardStep::Closed { clip: id });
        self.journals.closed(id, true);
        self.flush_journals(Duration::ZERO);
        Ok(())
    }

    /// Runs one op. File ops return their result; the rest report through events.
    fn exec(&mut self, op: Op) -> io::Result<Option<WriteStat>> {
        self.journal_ms = 0.0;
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
                let len = init.len() as u64;
                self.files.insert(
                    id,
                    OpenClip {
                        file,
                        stream,
                        rel,
                        synced_to: len,
                        end: len,
                    },
                );
                let created = CardStep::Created {
                    clip: id,
                    path: &abs,
                    len,
                };
                step(&self.storage, &created);
                Ok(None)
            }
            Op::Write {
                id,
                bytes,
                offset,
                sync,
                ..
            } => {
                let r = self.write(id, &bytes, offset, sync);
                if r.is_err() {
                    // Lines for bytes that were not synced will never be due.
                    self.journals.closed(id, false);
                    self.burst_without_leader(id, sync);
                }
                r.map(Some)
            }
            Op::Sync { id } => {
                let r = self.sync(id);
                if r.is_err() {
                    self.journals.closed(id, false);
                }
                r.map(|()| None)
            }
            Op::Close { id, .. } => {
                let r = self.close(id);
                if r.is_err() {
                    self.journals.closed(id, false);
                }
                r.map(|()| None)
            }
            Op::Hash(job) => {
                if let Some(h) = &self.hasher {
                    // Of a file that is not open here (its create or a write failed) there
                    // is nothing on the card to hash.
                    let open = match &job {
                        Job::Fragment { clip, .. }
                        | Job::Start {
                            clip: Some(clip), ..
                        } => self.files.contains_key(clip),
                        _ => true,
                    };
                    if open {
                        h.forward(job);
                    }
                }
                Ok(None)
            }
            Op::Journal(op) => {
                self.journal(op);
                Ok(None)
            }
            Op::Run(_, task) => {
                task(self);
                Ok(None)
            }
            Op::Barrier(tx) => {
                // Done with everything queued: the journal lines that are due as well.
                self.flush_journals(BARRIER_JOURNAL_WAIT);
                let _ = tx.send(());
                Ok(None)
            }
        }
    }

    /// Thread mode: one op, its result turned into events.
    fn run_queued(&mut self, op: Op) -> Outcome {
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
            // A failed file: its later ops are skipped (the engine was told once). What a
            // burst of its was to sync behind it is synced all the same.
            match op {
                Op::Close { .. } => {
                    self.failed.remove(&id);
                }
                Op::Write { sync, .. } => self.burst_without_leader(id, sync),
                _ => {}
            }
            return Outcome {
                ok: false,
                stat: None,
                journal_ms: 0.0,
            };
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
                Outcome {
                    ok: true,
                    stat: Some(stat),
                    journal_ms: self.journal_ms,
                }
            }
            Ok(None) => Outcome {
                ok: true,
                stat: None,
                journal_ms: self.journal_ms,
            },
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
                Outcome {
                    ok: false,
                    stat: None,
                    journal_ms: self.journal_ms,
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
    /// The hasher's queue, budget and cancel list ([`crate::incident::link`]).
    pub hasher: Option<Link>,
}

impl WorkerEnv {
    fn worker(self, events: mpsc::Sender<Event>, stats: Arc<IoStats>) -> Worker {
        Worker {
            files: HashMap::new(),
            failed: HashSet::new(),
            storage: self.storage,
            journals: Journals::new(self.hasher.as_ref()),
            hasher: self.hasher,
            journal_ms: 0.0,
            events,
            stats,
            gps: None,
        }
    }
}

impl Io {
    /// Ops run at once in the caller's thread.
    pub fn direct(env: WorkerEnv) -> (Self, mpsc::Receiver<Event>) {
        let (etx, erx) = mpsc::channel();
        let stats: Arc<IoStats> = Arc::default();
        let io = Self {
            mode: Mode::Direct(Arc::new(Mutex::new(env.worker(etx, stats.clone())))),
            stats,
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
        let mut w = env.worker(etx, stats.clone());
        std::thread::Builder::new()
            .name("card-writer".into())
            .spawn(move || {
                crate::sys::set_io_priority(crate::sys::IoPriority::Recording);
                while let Ok(op) = rx.recv() {
                    let meta = op.meta();
                    let t = Instant::now();
                    let out = w.run_queued(op);
                    st.queued.fetch_sub(meta.bytes, Ordering::Relaxed);
                    st.op_done(
                        &meta,
                        t.elapsed(),
                        out.ok,
                        out.stat.as_ref(),
                        out.journal_ms,
                    );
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
        let s = self.stats.slow.lock().expect("writer stats");
        (s.all.clone(), s.period.clone())
    }

    /// The slowest op of each [`Kind`] since the start. A fragment's `write` and `fdatasync`
    /// are timed apart, so `sync` names the stream whose sync it was.
    pub fn slowest_by_kind(&self) -> [Slowest; Kind::N] {
        self.stats.slow.lock().expect("writer stats").kinds.clone()
    }

    /// The `write` of every fragment and every `fdatasync`, as histograms.
    pub fn write_sync(&self) -> (HistSnap, HistSnap) {
        (self.stats.write.snapshot(), self.stats.sync.snapshot())
    }

    /// How the fragments written so far went to the kernel: `writev` calls and buffers.
    pub fn writev(&self) -> Writev {
        *self.stats.writev.lock().expect("writer stats")
    }

    /// How the fragment writes synced: bursts, the files they synced, syncs alone.
    pub fn bursts(&self) -> Bursts {
        Bursts {
            n: self.stats.bursts.load(Ordering::Relaxed),
            files: self.stats.burst_files.load(Ordering::Relaxed),
            alone: self.stats.alone.load(Ordering::Relaxed),
        }
    }

    /// JSON for status: `write` and `sync` (count, mean, shortest, longest, the bounds the
    /// 95 % and 99 % quantiles stay under) and `bursts` ([`Bursts`]); with `detail` also
    /// their counts per bucket, `slowest_by_kind` and `writev` ([`Writev`]).
    pub fn timing_json(&self, detail: bool) -> Value {
        let (write, sync) = self.write_sync();
        let b = self.bursts();
        let mut v = json!({
            "write": write.json(detail),
            "sync": sync.json(detail),
            "bursts": {"n": b.n, "files": b.files, "alone": b.alone},
        });
        if detail {
            let w = self.writev();
            v["writev"] = json!({
                "fragments": w.fragments,
                "calls": w.calls,
                "buffers": w.buffers,
                "max_buffers": w.max_buffers,
                "short": w.short,
            });
            let kinds: serde_json::Map<String, Value> = Kind::ALL
                .iter()
                .zip(self.slowest_by_kind())
                .map(|(k, s)| (k.name().to_owned(), s.json()))
                .collect();
            v["slowest_by_kind"] = Value::Object(kinds);
        }
        v
    }

    /// One stream's video frames at the writer (the frame ledger).
    pub fn frames(&self, stream: StreamId) -> Frames {
        let f = &self.stats.frames[slot(stream)];
        Frames {
            submitted: f.submitted.load(Ordering::Relaxed),
            written: f.written.load(Ordering::Relaxed),
            failed: f.failed.load(Ordering::Relaxed),
            clip_lost: f.clip_lost.load(Ordering::Relaxed),
        }
    }

    /// Video frames a clip lost before the writer got them: a file given up with samples
    /// pending.
    pub fn frames_lost(&self, stream: StreamId, n: u64) {
        self.stats.frames[slot(stream)]
            .clip_lost
            .fetch_add(n, Ordering::Relaxed);
    }

    /// Ends a reporting period: its slowest op, slow-op count and queue high-water mark.
    pub fn take_period(&self) -> (Slowest, u64, u64) {
        let slowest = std::mem::take(&mut self.stats.slow.lock().expect("writer stats").period);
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
        let meta = op.meta();
        self.stats.submitted(&meta);
        match &self.mode {
            Mode::Direct(w) => {
                let t = Instant::now();
                let mut w = w.lock().expect("writer");
                let r = w.exec(op);
                let journal_ms = w.journal_ms;
                drop(w);
                let stat = r.as_ref().ok().and_then(Option::as_ref);
                self.stats
                    .op_done(&meta, t.elapsed(), r.is_ok(), stat, journal_ms);
                r
            }
            Mode::Thread(tx) => {
                let n = meta.bytes;
                let q = self.stats.queued.fetch_add(n, Ordering::Relaxed) + n;
                self.stats.max_queued.fetch_max(q, Ordering::Relaxed);
                self.stats.period_max_queued.fetch_max(q, Ordering::Relaxed);
                tx.send(op).map_err(|_| {
                    self.stats.queued.fetch_sub(n, Ordering::Relaxed);
                    self.stats.never_ran(&meta);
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

    /// Queues Incident journal work.
    pub fn journal(&self, op: JournalOp) {
        let _ = self.submit(Op::Journal(op));
    }

    /// Waits until everything queued so far is done, the journal lines that are due included
    /// (direct: nothing is queued, so only those lines are left to write).
    pub fn barrier(&self) {
        match &self.mode {
            Mode::Thread(tx) => {
                let (btx, brx) = mpsc::channel();
                if tx.send(Op::Barrier(btx)).is_ok() {
                    let _ = brx.recv();
                }
            }
            Mode::Direct(w) => w
                .lock()
                .expect("writer")
                .flush_journals(BARRIER_JOURNAL_WAIT),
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

    /// A card that writes down which clip was written and which synced, in order.
    #[derive(Default)]
    struct Steps(Mutex<Vec<(&'static str, u64)>>);

    impl Storage for Steps {
        fn root(&self) -> &Path {
            Path::new("/")
        }

        fn space(&self) -> io::Result<crate::hal::Space> {
            Ok(crate::hal::Space::default())
        }

        fn mounted(&self) -> bool {
            true
        }

        fn card_step(&self, step: &CardStep<'_>) {
            let s = match step {
                CardStep::Written { clip, .. } => ("written", *clip),
                CardStep::Synced { clip, .. } => ("synced", *clip),
                CardStep::Closed { clip } => ("closed", *clip),
                _ => return,
            };
            self.0.lock().unwrap().push(s);
        }
    }

    #[test]
    fn a_burst_syncs_the_leaders_file_then_the_others_in_the_order_given() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-burst-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let steps: Arc<Steps> = Arc::default();
        let (io, _ev) = Io::thread(WorkerEnv {
            storage: Some(steps.clone()),
            hasher: None,
        })
        .unwrap();
        let streams = [
            StreamId::FRONT_MAIN,
            StreamId::REAR_MAIN,
            StreamId::FRONT_LOW,
        ];
        let ids: Vec<u64> = streams
            .iter()
            .map(|&stream| {
                let id = io.next_id();
                io.submit(Op::Create {
                    id,
                    stream,
                    abs: dir.join(format!("{id}.mp4")),
                    rel: format!("{id}.mp4"),
                    init: b"init".to_vec(),
                })
                .unwrap();
                id
            })
            .collect();
        let (front, rear, low) = (ids[0], ids[1], ids[2]);
        let mut ends = [4u64; 3];
        let mut write = |k: usize, sync: SyncAfter| {
            io.submit(Op::Write {
                id: ids[k],
                stream: streams[k],
                bytes: Arc::new(vec![7u8; 10].into()),
                offset: ends[k],
                sync,
                end_us: None,
                frames: 30,
            })
            .unwrap();
            ends[k] += 10;
        };
        // Rear and low have a fragment each; the front's burst names low before rear, a
        // file that was never opened, and itself.
        write(1, SyncAfter::No);
        write(2, SyncAfter::No);
        write(0, SyncAfter::Burst([low, rear, 999]));
        // Nothing of the rear's is unsynced now: the next burst passes it over.
        write(2, SyncAfter::No);
        write(0, SyncAfter::Burst([rear, low, front]));
        // A file on its own count, and one that has been closed meanwhile.
        write(1, SyncAfter::Alone);
        write(2, SyncAfter::No);
        io.submit(Op::Close {
            id: low,
            stream: streams[2],
        })
        .unwrap();
        write(0, SyncAfter::Burst([rear, low, 0]));
        io.barrier();
        let got = steps.0.lock().unwrap().clone();
        assert_eq!(
            got,
            [
                ("written", rear),
                ("written", low),
                ("written", front),
                ("synced", front),
                ("synced", low),
                ("synced", rear),
                ("written", low),
                ("written", front),
                ("synced", front),
                ("synced", low),
                ("written", rear),
                ("synced", rear),
                ("written", low),
                ("synced", low),
                ("closed", low),
                ("written", front),
                ("synced", front),
            ]
        );
        // Three bursts and the six files they synced (3, 2 and the leader's alone); one
        // sync on a file's own count. Each `fdatasync` is in the histogram, the close's
        // apart.
        assert_eq!(
            io.bursts(),
            Bursts {
                n: 3,
                files: 6,
                alone: 1
            }
        );
        let (write, sync) = io.write_sync();
        assert_eq!((write.n, sync.n), (8, 7));
        let brief = io.timing_json(false);
        assert_eq!(brief["bursts"]["n"], 3);
        assert_eq!(brief["bursts"]["files"], 6);
        assert_eq!(brief["bursts"]["alone"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_burst_whose_leader_failed_still_syncs_the_others() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-burst-failed-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for threaded in [false, true] {
            let steps: Arc<Steps> = Arc::default();
            let env = WorkerEnv {
                storage: Some(steps.clone()),
                hasher: None,
            };
            let (io, _ev) = if threaded {
                Io::thread(env).unwrap()
            } else {
                Io::direct(env)
            };
            // The rear's file opens; the front's cannot be created.
            let (front, rear) = (io.next_id(), io.next_id());
            let _ = io.submit(Op::Create {
                id: front,
                stream: StreamId::FRONT_MAIN,
                abs: dir.join("no/such/\0dir"),
                rel: "x".into(),
                init: Vec::new(),
            });
            io.submit(Op::Create {
                id: rear,
                stream: StreamId::REAR_MAIN,
                abs: dir.join(format!("rear-{threaded}.mp4")),
                rel: "rear.mp4".into(),
                init: b"init".to_vec(),
            })
            .unwrap();
            let write = |id: u64, stream: StreamId, sync: SyncAfter| {
                let _ = io.submit(Op::Write {
                    id,
                    stream,
                    bytes: Arc::new(vec![7u8; 10].into()),
                    offset: 4,
                    sync,
                    end_us: None,
                    frames: 30,
                });
            };
            write(rear, StreamId::REAR_MAIN, SyncAfter::No);
            write(front, StreamId::FRONT_MAIN, SyncAfter::Burst([rear, 0, 0]));
            io.barrier();
            assert_eq!(
                steps.0.lock().unwrap().clone(),
                [("written", rear), ("synced", rear)],
                "writer thread: {threaded}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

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
                bytes: Arc::new(vec![k as u8; 10].into()),
                offset: 4 + k * 10,
                sync: (k == 2).into(),
                end_us: Some(k),
                frames: 30,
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
            bytes: Arc::new(vec![1].into()),
            offset: 0,
            sync: SyncAfter::No,
            end_us: None,
            frames: 7,
        })
        .unwrap();
        io.barrier();
        assert_eq!(io.queued_bytes(), 0);
        // The ledger's view: 90 frames written, the 7 of the file that never opened failed.
        let f = io.frames(s);
        assert_eq!((f.submitted, f.written, f.failed), (97, 90, 7));
        assert_eq!(io.frames(StreamId::FRONT_MAIN), Frames::default());
        // Three writes and one fdatasync, timed apart; the slowest of each kind is named
        // without a string per op.
        let (write, sync) = io.write_sync();
        assert_eq!((write.n, sync.n), (3, 1));
        let kinds = io.slowest_by_kind();
        assert_eq!(kinds[Kind::Create as usize].what, "create rear-main");
        assert_eq!(kinds[Kind::Write as usize].what, "write rear-main");
        assert_eq!(kinds[Kind::Sync as usize].what, "sync rear-main");
        assert_eq!(kinds[Kind::Close as usize].what, "close rear-main");
        let j = io.timing_json(true);
        assert_eq!(j["write"]["n"], 3);
        assert_eq!(j["sync"]["n"], 1);
        assert_eq!(j["slowest_by_kind"]["sync"]["in"], "sync rear-main");
        assert!(j["write"]["le_ms"].is_object());
        // For every status poll: the two figures without the tables.
        let brief = io.timing_json(false);
        assert_eq!(
            (&brief["write"]["n"], &brief["sync"]["n"]),
            (&j["write"]["n"], &j["sync"]["n"])
        );
        assert!(brief.get("slowest_by_kind").is_none() && brief["write"].get("le_ms").is_none());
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

    /// A bench run's card stall (`--lab-card-stall`): the writer thread holds one fragment
    /// write for the time asked, the write is timed with it, the ops behind it wait in the
    /// queue, and every byte still reaches the file.
    #[test]
    fn a_lab_card_stall_is_one_long_write_with_the_queue_waiting_behind_it() {
        use crate::storage::{CardStorage, LabStall};
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-stall-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let stall = Arc::new(LabStall::default());
        let card = CardStorage::new(&dir).with_lab_stall(stall.clone());
        let (io, ev) = Io::thread(WorkerEnv {
            storage: Some(Arc::new(card)),
            hasher: None,
        })
        .unwrap();
        let s = StreamId::FRONT_MAIN;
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
        let write = |k: u64| {
            io.submit(Op::Write {
                id,
                stream: s,
                bytes: Arc::new(vec![k as u8; 10].into()),
                offset: 4 + k * 10,
                sync: SyncAfter::No,
                end_us: Some(k),
                frames: 30,
            })
            .unwrap();
        };
        write(0);
        io.barrier();
        // Asked now: the next write (1) is the one held, and write 2 waits behind it.
        stall.arm(300).unwrap();
        write(1);
        write(2);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            io.queued_bytes(),
            20,
            "both still count against the writer budget"
        );
        io.submit(Op::Close { id, stream: s }).unwrap();
        io.barrier();
        assert_eq!(io.queued_bytes(), 0);
        let write_ms: Vec<f64> = ev
            .try_iter()
            .filter_map(|e| match e {
                Event::Written { stat, .. } => Some(stat.write_ms),
                _ => None,
            })
            .collect();
        assert_eq!(write_ms.len(), 3);
        assert!(write_ms[1] >= 300.0, "{write_ms:?}");
        assert!(write_ms[0] < 300.0 && write_ms[2] < 300.0, "{write_ms:?}");
        // The instruments see it as the slowest write; nothing was lost on the way.
        assert!(io.slowest_by_kind()[Kind::Write as usize].ms >= 300.0);
        assert!(io.slow_ops() >= 1);
        let f = io.frames(s);
        assert_eq!((f.submitted, f.written, f.failed), (90, 90, 0));
        assert_eq!(std::fs::read(&abs).unwrap().len(), 34);
        let st = stall.status();
        assert_eq!((&st["stalls"], &st["pending_ms"]), (&1.into(), &0.into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that takes of each vectored write what a rule says, as the kernel may, and
    /// checks what it is offered: never more than [`WRITEV_BUFFERS`] buffers, never an empty
    /// one, never nothing.
    struct Choppy<F> {
        out: Vec<u8>,
        rule: F,
        /// Per call that took something: buffers offered, bytes offered, bytes taken.
        calls: Vec<(usize, usize, usize)>,
    }

    impl<F: FnMut(&[IoSlice<'_>]) -> io::Result<usize>> Choppy<F> {
        fn new(rule: F) -> Self {
            Self {
                out: Vec::new(),
                rule,
                calls: Vec::new(),
            }
        }
    }

    impl<F: FnMut(&[IoSlice<'_>]) -> io::Result<usize>> Write for Choppy<F> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_vectored(&[IoSlice::new(buf)])
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
            assert!(!bufs.is_empty() && bufs.len() <= WRITEV_BUFFERS);
            assert!(bufs.iter().all(|b| !b.is_empty()), "an empty buffer");
            let offered: usize = bufs.iter().map(|b| b.len()).sum();
            let taken = (self.rule)(bufs)?.min(offered);
            let mut left = taken;
            for b in bufs {
                let k = left.min(b.len());
                self.out.extend_from_slice(&b[..k]);
                left -= k;
            }
            if taken > 0 {
                self.calls.push((bufs.len(), offered, taken));
            }
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// `n` buffers of 0 to 9 bytes behind a 5-byte head, every byte different from the one
    /// before it in the file.
    fn buffers(n: usize) -> Vec<Vec<u8>> {
        let mut next = 0u8;
        let mut fill = |len: usize| -> Vec<u8> {
            (0..len)
                .map(|_| {
                    next = next.wrapping_add(1);
                    next
                })
                .collect()
        };
        let mut all = vec![fill(5)];
        all.extend((0..n).map(|i| fill((i * 7 + 3) % 10)));
        all
    }

    /// The plan's writer test, with the verifier's two cases: a fragment of more buffers than
    /// one `writev` takes goes in batches, and a file that cuts writes short at every buffer
    /// boundary, a byte either side of one, and anywhere else still ends up with the same
    /// bytes in the same order.
    #[test]
    fn short_writes_at_every_boundary_and_batches_past_64_buffers_leave_the_same_bytes() {
        type Rule = Box<dyn FnMut(&[IoSlice<'_>]) -> io::Result<usize>>;
        let offered = |b: &[IoSlice<'_>]| b.iter().map(|x| x.len()).sum::<usize>();
        // Fragments of the camera's shapes and around the batch size: 47 buffers is 4K at
        // 30 fps with audio, 77 is 1080p60 with audio.
        for n in [0usize, 1, 46, 62, 63, 64, 65, 76, 127, 128, 129, 300] {
            let bufs = buffers(n);
            let want: Vec<u8> = bufs.concat();
            let filled = bufs.iter().filter(|b| !b.is_empty()).count();
            let mut rules: Vec<(String, Rule)> = vec![
                ("everything".into(), Box::new(move |b| Ok(offered(b)))),
                // Stops at every buffer boundary.
                ("the first buffer".into(), Box::new(|b| Ok(b[0].len()))),
                // A byte before a boundary, and a byte past one.
                (
                    "a byte short of the first buffer".into(),
                    Box::new(|b| Ok(b[0].len().saturating_sub(1).max(1))),
                ),
                (
                    "a byte into the second buffer".into(),
                    Box::new(|b| Ok(b[0].len() + 1)),
                ),
                (
                    "all but the last byte".into(),
                    Box::new(move |b| Ok((offered(b) - 1).max(1))),
                ),
            ];
            for most in [1usize, 2, 3, 7, 10, 64, 200] {
                rules.push((
                    format!("at most {most} bytes"),
                    Box::new(move |b| Ok(most.min(offered(b)))),
                ));
            }
            let mut x = 0x2545_f491_4f6c_dd1du64 + n as u64;
            rules.push((
                "any number of bytes".into(),
                Box::new(move |b| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    Ok(1 + (x % offered(b) as u64) as usize)
                }),
            ));
            // Every other call is interrupted and made again.
            let mut odd = false;
            rules.push((
                "interrupted every other call".into(),
                Box::new(move |b| {
                    odd = !odd;
                    if odd {
                        Err(io::ErrorKind::Interrupted.into())
                    } else {
                        Ok(b[0].len())
                    }
                }),
            ));
            for (name, rule) in rules {
                let mut file = Choppy::new(rule);
                let done = write_parts(&mut file, bufs.iter().map(Vec::as_slice))
                    .unwrap_or_else(|e| panic!("{n} buffers, {name}: {e}"));
                assert!(file.out == want, "{n} buffers, {name}: the bytes differ");
                assert_eq!(done.buffers as usize, filled, "{n} buffers, {name}");
                assert_eq!(done.calls as usize, file.calls.len(), "{n} buffers, {name}");
                let short = file.calls.iter().filter(|c| c.2 < c.1).count();
                assert_eq!(done.short as usize, short, "{n} buffers, {name}");
                if name == "everything" {
                    // One call for every 64 buffers, none cut short.
                    assert_eq!(file.calls.len(), filled.div_ceil(WRITEV_BUFFERS), "{n}");
                    assert_eq!(short, 0, "{n} buffers");
                    let full = file.calls.iter().rev().skip(1);
                    assert!(full.clone().all(|c| c.0 == WRITEV_BUFFERS), "{n} buffers");
                }
            }
        }
    }

    /// A card that takes no more (a write that returns 0) or fails part-way ends the fragment
    /// with the error, as `write_all` did; what it took before stays in the file, in order.
    #[test]
    fn a_write_that_takes_nothing_or_fails_part_way_is_an_error() {
        let bufs = buffers(100);
        let want: Vec<u8> = bufs.concat();
        let mut left = 3;
        let mut full = Choppy::new(|b: &[IoSlice<'_>]| {
            left -= 1;
            Ok(if left >= 0 { b[0].len() } else { 0 })
        });
        let e = write_parts(&mut full, bufs.iter().map(Vec::as_slice)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::WriteZero);
        assert!(!full.out.is_empty() && want.starts_with(&full.out));
        let mut calls = 0;
        let mut broken = Choppy::new(|b: &[IoSlice<'_>]| {
            calls += 1;
            if calls > 70 {
                return Err(io::Error::from_raw_os_error(libc::ENOSPC));
            }
            Ok(b[0].len() + 1)
        });
        let e = write_parts(&mut broken, bufs.iter().map(Vec::as_slice)).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENOSPC));
        assert!(broken.out.len() > 70 && want.starts_with(&broken.out));
        // Nothing to write is no call at all.
        let mut none = Choppy::new(|_: &[IoSlice<'_>]| panic!("called"));
        let empty: [&[u8]; 3] = [&[], &[], &[]];
        assert_eq!(write_parts(&mut none, empty).unwrap(), Vectored::default());
    }

    /// Through the writer thread: a fragment in 150 buffers reaches the file whole and in
    /// order, in three `writev` calls, and the counters say so.
    #[test]
    fn a_fragment_of_many_buffers_is_written_in_batches() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-parts-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (io, ev) = Io::thread(WorkerEnv::default()).unwrap();
        let s = StreamId::FRONT_MAIN;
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
        let mut bufs = buffers(149);
        let want: Vec<u8> = bufs.concat();
        let filled = bufs.iter().filter(|b| !b.is_empty()).count();
        let head = bufs.remove(0);
        let parts = Parts::new(head, bufs);
        assert_eq!(parts.len(), want.len());
        let op = Op::Write {
            id,
            stream: s,
            bytes: Arc::new(parts),
            offset: 4,
            sync: SyncAfter::Alone,
            end_us: None,
            frames: 60,
        };
        // What counts against the writer's budget is every buffer's bytes.
        assert_eq!(op.bytes(), want.len() as u64);
        io.submit(op).unwrap();
        io.submit(Op::Write {
            id,
            stream: s,
            bytes: Arc::new(b"tail".to_vec().into()),
            offset: 4 + want.len() as u64,
            sync: SyncAfter::No,
            end_us: None,
            frames: 1,
        })
        .unwrap();
        io.submit(Op::Close { id, stream: s }).unwrap();
        io.barrier();
        assert_eq!(io.queued_bytes(), 0);
        let file = std::fs::read(&abs).unwrap();
        assert_eq!(&file[..4], b"init");
        assert!(file[4..4 + want.len()] == want[..], "the fragment differs");
        assert_eq!(&file[4 + want.len()..], b"tail");
        let w = io.writev();
        assert_eq!(
            w,
            Writev {
                fragments: 2,
                calls: filled.div_ceil(WRITEV_BUFFERS) as u64 + 1,
                buffers: filled as u64 + 1,
                max_buffers: filled as u64,
                short: 0,
            }
        );
        assert!(filled > 2 * WRITEV_BUFFERS, "{filled} buffers");
        let j = io.timing_json(true);
        assert_eq!(j["writev"]["calls"], w.calls);
        assert_eq!(j["writev"]["max_buffers"], w.max_buffers);
        assert!(io.timing_json(false).get("writev").is_none());
        let stats: Vec<usize> = ev
            .try_iter()
            .filter_map(|e| match e {
                Event::Written { stat, .. } => Some(stat.bytes),
                _ => None,
            })
            .collect();
        assert_eq!(stats, vec![want.len(), 4]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
