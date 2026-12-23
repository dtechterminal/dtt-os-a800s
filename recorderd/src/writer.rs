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
//! The card writer paces its own write-back ([`Writeback::Paced`], the default). A fragment
//! goes to the kernel in slices of at most [`SLICE_BYTES`]; after each one the card is asked
//! to take it (`sync_file_range`), and the writer waits for the slices before it until at
//! most one slice is on its way ([`Pacer`]). So recorderd never has more than about two
//! slices in the page cache that the card has not taken, whatever the card's speed: what
//! the card cannot take waits in the writer's queue, where the engine counts it and drops
//! whole GOPs past the budget, and not as dirty pages, where the kernel would put the next
//! `write` to sleep once its dirty limit is reached, for as long as it sees fit. That makes
//! small kernel dirty limits affordable (`vm.dirty_bytes`, set by the launcher in a recorderd
//! boot), and those bound what any other program can have waiting for the card ahead of the
//! recorder's bytes. The `fdatasync` calls are where they were and mean what they meant: a
//! wait for write-back puts data pages on the card, never the file's length or its clusters.
//! [`Writeback::Kernel`] is the path from before: the whole fragment in one go, its
//! write-back started and left to the kernel (kept for a comparison on the camera, and
//! what `recorderd run` does when it is not told: [`Writeback::for_run`]). What the page
//! cache held of a stall that way now waits in the queue, which is larger for it
//! ([`PACED_WRITER_BYTES`]).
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
//! ([`Bursts`]); of the write-back the `writev` calls of each slice, each request to the
//! card to take a range and each wait for the card apart (the three are all of a paced
//! `write`), and the most bytes that were on their way at once (`writeback`); and how long
//! media waited in its queue without a break ([`Backlog`]: after a stall, the stall and
//! the time the backlog took to drain, with that stall's own peak). With paced write-back
//! a fragment's `write` is its slices and the waits between them: time the card took,
//! where it used to be time the kernel took to copy. For the frame ledger
//! ([`crate::ledger`]) it counts the video frames of the fragments it was handed, wrote, and
//! could not write.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, IoSlice, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::clip::WriteStat;
use crate::hal::{CardStep, Space, Storage, StreamId, StreamKind};
use crate::incident::{Job, JournalOp, Journals, Link};
use crate::ledger::{CARD_US, Hist, HistSnap};
use crate::mp4::write::Parts;
use crate::pipeline::{AUDIO_SLOT, Slowest, slot};
use crate::stage::{self, Gather, Stage};
use crate::storage::LoopOutcome;

/// Default budget of the writer queue: media bytes waiting for the card before the engine
/// drops GOPs from the files: about 7 s of the 4K front stream alone (36 Mb/s), about 5 s
/// with a rear main stream as well. The ACCEPT run (12 MiB, 20 Dec) lost frames with an
/// `fdatasync` held up to 5.7 s by another writer on a nearly full card, and a 1 s stall
/// lost low-resolution frames. Held only while the card falls behind; an empty queue costs
/// nothing.
pub const WRITER_BYTES: u64 = 32 << 20;

/// The budget while the card writer paces the write-back ([`Writeback::Paced`]): 64 MiB,
/// twice [`WRITER_BYTES`]. Measured on the camera (22 Dec, ACCEPT with the `dd` load, card
/// 98 % full, front only at 26 to 27 Mbit/s): with 40 MiB the queue reached 43.7 MiB and
/// dropped 640 frames; with 64 MiB it reached 37 MiB in a run like it and dropped none.
///
/// It was 40 MiB, 8 MiB more than [`WRITER_BYTES`], for what the page cache no longer
/// holds:
///
/// With the write-back left to the kernel a fragment that does not sync is copied into the
/// page cache and leaves the queue whether the card takes it or not; the writer stops only
/// at the next `fdatasync`. A loop clip syncs every second fragment, so when the card
/// stalls, up to one second of every stream is out of the queue and waits as dirty pages
/// (7.4 MB at the default ceilings of 45 and 12 Mbit/s and 1 Mbit/s for each low-resolution
/// stream). Paced, the writer waits for the card after the second megabyte of a fragment
/// and the fragment stays in the queue's count until it is written, so the same stall
/// reaches the budget up to that second of video earlier (the review of S15: about 0.7 s
/// of roughly 4.7 s). The queue gets the second back.
///
/// The queue is memory only while the card is behind (about 190 MB were available on the
/// camera with the recorder running); the same boot gives up about 30 MB of dirty pages
/// (the launcher's limits are 6 MiB where the stock ratios allowed about 36 MB). With the
/// rear connected the recording is about a third larger and the stalls fill the queue that
/// much faster, which no run has measured yet. `writer_mb=` in `/data/recorder` sets
/// another budget for a comparison ([`parse_writer_mb`]).
pub const PACED_WRITER_BYTES: u64 = 64 << 20;

/// The budgets `--writer-mb` takes, MiB: from half of [`WRITER_BYTES`] to twice it. The
/// queue is anonymous memory of a process the kernel does not kill first, on a camera
/// with about 180 MB available.
pub const WRITER_MB: std::ops::RangeInclusive<u64> = 16..=64;

/// `--writer-mb N`: the card writer's budget in bytes, for a whole number of MiB in
/// [`WRITER_MB`] written in digits. `None` for anything else.
pub fn parse_writer_mb(s: &str) -> Option<u64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mb: u64 = s.parse().ok()?;
    WRITER_MB.contains(&mb).then_some(mb << 20)
}

/// A backlog: a stretch of time in which media bytes waited for the card writer without a
/// break ([`Backlog`]) counts as one from this long on. On a card that keeps up the queue
/// is empty at least once for every second of video, and once for every sync burst (2 s)
/// with the write-back left to the kernel.
pub const BACKLOG_MS: u64 = 2000;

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

/// Most bytes of a fragment that go to the kernel before the card is asked to take them
/// ([`Writeback::Paced`]). 1 MiB is 256 pages, the most the camera's kernel puts in one
/// block I/O, and about a quarter of a 4K second: small against the kernel's dirty limits,
/// large enough that a second of 4K costs four or five waits and not forty.
pub const SLICE_BYTES: usize = 1 << 20;

/// The page size the write-back ranges are cut at (the camera's, and every 32-bit ARM's). A
/// range ends at a page boundary because the kernel writes whole pages: the page a slice ends
/// in is filled by the next slice and would go to the card twice. On a host with larger
/// pages the ranges are still valid, only less exact.
const PAGE_BYTES: u64 = 4096;

/// How a fragment's bytes get from the page cache to the card.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Writeback {
    /// The card writer paces it (module docs): slices of at most [`SLICE_BYTES`], the
    /// write-back of each started at once, a wait for the slices before it.
    #[default]
    Paced,
    /// The kernel paces it, as before S15: the whole fragment in one go, its write-back
    /// started, and the kernel's dirty limits deciding when a `write` has to sleep.
    Kernel,
}

impl Writeback {
    /// `paced` or `kernel` (`recorderd run --writeback`, `writeback=` in `/data/recorder`).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "paced" => Some(Self::Paced),
            "kernel" => Some(Self::Kernel),
            _ => None,
        }
    }

    /// What `recorderd run` records with: what `--writeback` asked for, and without the
    /// option the kernel's write-back, as before the option existed. The launcher of an
    /// image always passes it. One from before it (an older lab image with this recorderd
    /// on the card) passes nothing and sets none of the small dirty limits the pacing is
    /// meant to run with: paced under the stock ratios is the pair expected to do worst
    /// under load (README "Write-back paced by the card writer"), and nothing would say
    /// that it runs. So a recorderd that is not told stays the recorder that launcher knew.
    pub fn for_run(asked: Option<Self>) -> Self {
        asked.unwrap_or(Self::Kernel)
    }

    /// The card writer's budget that goes with it ([`PACED_WRITER_BYTES`],
    /// [`WRITER_BYTES`]).
    pub fn writer_bytes(self) -> u64 {
        match self {
            Self::Paced => PACED_WRITER_BYTES,
            Self::Kernel => WRITER_BYTES,
        }
    }

    /// The name status and the command line use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Paced => "paced",
            Self::Kernel => "kernel",
        }
    }
}

/// For how long a barrier tries again to write the journal lines that are due when the
/// cancel lock is taken at that moment ([`crate::incident::Journals::flush_within`]). The
/// hasher has that lock for one rename, the engine for one push to a list; a holder that is
/// kept off the CPU for longer is not waited for, and the lines go with the next journal op.
pub const BARRIER_JOURNAL_WAIT: Duration = Duration::from_millis(20);

/// The name of the loop's pass among the [`Op::Run`] tasks: timed as its own [`Kind`].
pub const LOOP_OP: &str = "loop";
/// The name of a thumbnail's write among the [`Op::Run`] tasks: timed as its own [`Kind`].
pub const THUMBNAIL_OP: &str = "thumbnail";
/// The name of a read of the card's space for the engine among the [`Op::Run`] tasks.
pub const SPACE_OP: &str = "space";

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
            Op::Write { bytes, .. } => bytes.held() as u64,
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
    /// A loop pass, and the engine's count of card changes when it was queued.
    Room(u32, Result<LoopOutcome, String>),
    /// A look at the owner's shares of the card: the engine's count of card changes when it was
    /// queued, and the card's size it was told.
    Shares(u32, u64, crate::cardspace::Outcome),
    /// Bytes held by protected clips.
    ProtectedBytes(u64),
    /// The card's space, read on the card writer for the engine (`statvfs` waits for the
    /// FAT's lock while a deletion holds it: the engine does not read it itself).
    /// With the engine's count of card changes when it was queued.
    Space(u32, Result<Space, String>),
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
    /// The `writev` calls of each slice: the copy into the page cache, and whatever the
    /// kernel made the `write` wait for. One a fragment with [`Writeback::Kernel`].
    slice: Hist,
    /// Each request to the card to take a range (`sync_file_range` with
    /// `SYNC_FILE_RANGE_WRITE`): one a slice paced, one a fragment otherwise. It queues I/O
    /// and returns as a rule, but it is a call into the file system and the block layer and
    /// may sleep there.
    start: Hist,
    /// Each wait for the write-back of a slice ([`Writeback::Paced`]).
    wait: Hist,
    /// Most bytes whose write-back was started and not yet waited for, the newest slice
    /// included.
    max_held: AtomicU64,
    /// Files failed by a write-back error that a wait found.
    wait_errors: AtomicU64,
    /// The stretches of time in which media bytes waited without a break.
    backlog: Mutex<BacklogState>,
    frames: [FrameCounters; AUDIO_SLOT],
}

/// One stretch of time in which media bytes (fragments, and the first bytes of a new clip)
/// waited for the card writer without a break.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BacklogPeriod {
    /// How long it lasted, milliseconds.
    pub ms: u64,
    /// The most media bytes that waited during it, the fragment being written included.
    pub max_bytes: u64,
}

/// [`Io::backlog`]: how long the card writer was behind (`pipeline.writer.backlog`).
///
/// The queue's high-water mark says how near the budget a stall came, but not which stall,
/// and nothing said how long the queue took to empty again. A period begins when media
/// bytes are handed to an idle writer and ends when none are left; after a stall it is the
/// stall and the time the backlog took to drain, and its peak is that stall's own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Backlog {
    /// Periods of at least [`BACKLOG_MS`] that have ended.
    pub n: u64,
    /// The period running now (zeros while the queue is empty), whatever its length.
    pub now: BacklogPeriod,
    /// The last period of at least [`BACKLOG_MS`] that ended, and how long ago,
    /// milliseconds.
    pub last: Option<(BacklogPeriod, u64)>,
    /// The longest period that ended.
    pub longest: BacklogPeriod,
}

#[derive(Debug, Default)]
struct BacklogState {
    /// Media bytes handed over and not done. Counted under this lock, apart from
    /// [`IoStats::queued`], so that a period's end and the next one's beginning are told
    /// apart whichever thread comes first.
    bytes: u64,
    /// When the running period began, and its peak.
    running: Option<(Instant, u64)>,
    n: u64,
    last: Option<(BacklogPeriod, Instant)>,
    longest: BacklogPeriod,
}

impl BacklogState {
    /// Media bytes were handed to the writer's queue at `at`.
    fn add(&mut self, bytes: u64, at: Instant) {
        if bytes == 0 {
            return;
        }
        self.bytes += bytes;
        match &mut self.running {
            Some((_, max)) => *max = (*max).max(self.bytes),
            None => self.running = Some((at, self.bytes)),
        }
    }

    /// The writer was done at `at` with media bytes that were handed over (written, failed
    /// or never run).
    fn done(&mut self, bytes: u64, at: Instant) {
        if bytes == 0 {
            return;
        }
        self.bytes = self.bytes.saturating_sub(bytes);
        if self.bytes > 0 {
            return;
        }
        let Some((since, max_bytes)) = self.running.take() else {
            return;
        };
        let period = BacklogPeriod {
            ms: at.saturating_duration_since(since).as_millis() as u64,
            max_bytes,
        };
        if period.ms > self.longest.ms {
            self.longest = period;
        }
        if period.ms >= BACKLOG_MS {
            self.n += 1;
            self.last = Some((period, at));
        }
    }

    /// What there is to say at `at`.
    fn read(&self, at: Instant) -> Backlog {
        Backlog {
            n: self.n,
            now: self
                .running
                .map_or_else(BacklogPeriod::default, |(since, max_bytes)| BacklogPeriod {
                    ms: at.saturating_duration_since(since).as_millis() as u64,
                    max_bytes,
                }),
            last: self
                .last
                .map(|(p, ended)| (p, at.saturating_duration_since(ended).as_millis() as u64)),
            longest: self.longest,
        }
    }
}

/// [`Io::paced`]: what the paced write-back did (`pipeline.writer.writeback`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paced {
    /// The `writev` calls of each slice.
    pub slice: HistSnap,
    /// Each request to the card to take a range.
    pub start: HistSnap,
    /// Each wait for the write-back of a slice.
    pub wait: HistSnap,
    /// Most bytes whose write-back was started and not yet waited for.
    pub max_held_bytes: u64,
    /// Files failed by a write-back error that a wait found.
    pub wait_errors: u64,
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

/// What one fragment's `writev` calls took ([`Slices`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Vectored {
    calls: u32,
    buffers: u32,
    short: u32,
}

/// A fragment's buffers on their way to the kernel, a slice at a time: vectored writes of at
/// most [`WRITEV_BUFFERS`] buffers each, in order, so a fragment of more buffers than that
/// takes several calls. A call that takes only part of its buffers (a short write: the kernel
/// may return one at any byte) is followed by one for the rest of them, from the byte it
/// stopped at, before the next buffers are taken; an interrupted call is made again. Empty
/// buffers are left out, so a call that returns 0 took nothing of at least one byte: an
/// error, as in `write_all`. A slice may end inside a buffer; the next one goes on from that
/// byte, and the buffer is counted once.
struct Slices<'a, I> {
    parts: I,
    /// What is left of the buffer the last slice ended in.
    rest: &'a [u8],
    done: Vectored,
}

impl<'a, I: Iterator<Item = &'a [u8]>> Slices<'a, I> {
    fn new(parts: impl IntoIterator<IntoIter = I>) -> Self {
        Self {
            parts: parts.into_iter(),
            rest: &[],
            done: Vectored::default(),
        }
    }

    /// Writes the next bytes to `w`, at most `max` of them, and returns how many: fewer than
    /// `max` only at the end of the buffers, 0 once nothing is left.
    fn write_next<W: Write + ?Sized>(&mut self, w: &mut W, max: usize) -> io::Result<usize> {
        let mut written = 0;
        let mut batch = [IoSlice::new(&[]); WRITEV_BUFFERS];
        while written < max {
            let (mut n, mut bytes) = (0, 0);
            while n < WRITEV_BUFFERS && written + bytes < max {
                if self.rest.is_empty() {
                    match self.parts.next() {
                        Some([]) => continue,
                        Some(p) => {
                            self.rest = p;
                            self.done.buffers += 1;
                        }
                        None => break,
                    }
                }
                let (head, rest) = self
                    .rest
                    .split_at(self.rest.len().min(max - written - bytes));
                batch[n] = IoSlice::new(head);
                self.rest = rest;
                n += 1;
                bytes += head.len();
            }
            if n == 0 {
                break;
            }
            let mut left = &mut batch[..n];
            while !left.is_empty() {
                match w.write_vectored(left) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(taken) => {
                        self.done.calls += 1;
                        IoSlice::advance_slices(&mut left, taken);
                        if !left.is_empty() {
                            self.done.short += 1;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            written += bytes;
        }
        Ok(written)
    }
}

/// Writes all of `parts` to `w` in order ([`Slices`], as one slice).
fn write_parts<'a, W: Write + ?Sized>(
    w: &mut W,
    parts: impl IntoIterator<Item = &'a [u8]>,
) -> io::Result<Vectored> {
    let mut slices = Slices::new(parts);
    slices.write_next(w, usize::MAX)?;
    Ok(slices.done)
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
            slice: Hist::new(CARD_US),
            start: Hist::new(CARD_US),
            wait: Hist::new(CARD_US),
            max_held: AtomicU64::new(0),
            wait_errors: AtomicU64::new(0),
            backlog: Mutex::default(),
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

    /// Media bytes were handed to the writer's queue.
    fn backlog_add(&self, bytes: u64) {
        if bytes > 0 {
            let mut b = self.backlog.lock().expect("writer stats");
            b.add(bytes, Instant::now());
        }
    }

    /// The writer is done with media bytes that were handed over.
    fn backlog_done(&self, bytes: u64) {
        if bytes > 0 {
            let mut b = self.backlog.lock().expect("writer stats");
            b.done(bytes, Instant::now());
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
    /// Paced write-back: the page boundary up to which the card was asked to take the file.
    started_to: u64,
    /// Written directly ([`crate::stage`]): the descriptor for that, and up to where the file
    /// has clusters.
    direct: Option<Direct>,
}

struct Direct {
    file: File,
    allocated: u64,
}

impl OpenClip {
    /// Writes `chunk` at `pos`, the file's end: directly, or, from the first thing about that
    /// which is refused, through the page cache. An error is one of the card.
    fn put(&mut self, stage: &Stage, chunk: &[u8], pos: u64) -> io::Result<()> {
        use std::os::unix::fs::FileExt as _;
        let end = pos + chunk.len() as u64;
        if let Some(d) = &mut self.direct {
            let dev = stage.dev();
            let ready = (|| {
                if d.allocated < end {
                    let ahead = stage::AHEAD.max(chunk.len());
                    d.allocated = dev.prealloc(&self.file, ahead)?.allocated;
                }
                dev.raise(&self.file, end)
            })();
            match ready {
                // Never over bytes that are there, never beyond what was asked for.
                Ok(s) if s.size == pos && s.mapped == end => {
                    match d.file.write_all_at(chunk, pos) {
                        // The kernel does not take this write directly; the card is well.
                        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {
                            self.leave_direct(stage, &e.to_string(), pos)?;
                        }
                        r => return r,
                    }
                }
                Ok(s) => {
                    let why = format!("sizes {s:?} for {pos} to {end}");
                    self.leave_direct(stage, &why, pos)?;
                }
                Err(e) => self.leave_direct(stage, &e.to_string(), pos)?,
            }
        }
        self.file.write_all_at(chunk, pos)
    }

    /// Back to the page cache at `pos`, the file's end; what lies behind it is given back.
    fn leave_direct(&mut self, stage: &Stage, why: &str, pos: u64) -> io::Result<()> {
        eprintln!(
            "recorderd: {}: through the page cache from here on: {why}",
            self.rel
        );
        stage.left();
        self.direct = None;
        self.file.set_len(pos)
    }
}

/// Bytes of a clip that the card was asked to take and that were not waited for yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Started {
    /// The clip.
    id: u64,
    from: u64,
    to: u64,
}

impl Started {
    fn len(&self) -> u64 {
        self.to - self.from
    }
}

/// When the card writer waits for the card ([`Writeback::Paced`]): which of the ranges it
/// started are due.
///
/// The rule is the one for writing a stream to a slow device without filling the page cache:
/// start the write-back of each slice as it is written, and wait for the slice before it.
/// The wait is one slice behind on purpose. Waiting for the slice just written would leave
/// the card idle while the next one is copied; this way the card always has the next slice
/// queued when it ends one, and a backlog drains at the card's own speed.
///
/// Stated in bytes, because the ranges are not all whole slices (a fragment's last slice, a
/// low-resolution fragment of a few kilobytes) and they belong to several files: after each
/// range that is started, the oldest ranges are waited for until at most [`SLICE_BYTES`] are
/// on their way, the newest range never. So after every wait at most one slice is with the
/// card, and with the slice being written next recorderd holds about two slices of pages the
/// card has not taken, never more.
#[derive(Debug, Default)]
struct Pacer {
    /// Started and not waited for, oldest first.
    started: VecDeque<Started>,
    /// Their bytes.
    held: u64,
}

impl Pacer {
    /// The card was asked to take `r`.
    fn started(&mut self, r: Started) {
        self.held += r.len();
        self.started.push_back(r);
    }

    /// The next range to wait for before more is written, if one is due.
    fn due(&mut self) -> Option<Started> {
        if self.started.len() < 2 || self.held <= SLICE_BYTES as u64 {
            return None;
        }
        let r = self.started.pop_front()?;
        self.held -= r.len();
        Some(r)
    }

    /// Nothing of the clip is waited for any more: it was synced, which waited for all of
    /// it, or it is gone.
    fn forget(&mut self, id: u64) {
        if self.started.iter().any(|r| r.id == id) {
            self.started.retain(|r| r.id != id);
            self.held = self.started.iter().map(Started::len).sum();
        }
    }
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
    /// Who paces the write-back.
    writeback: Writeback,
    pacer: Pacer,
    /// Joins the fragments of files that are written directly.
    gather: Option<Gather>,
    /// Media bytes queued above which a file leaves the direct way.
    direct_behind: u64,
    /// Whether the card's file system takes direct writes: asked at the first file.
    direct_ok: Option<bool>,
    /// Tests: the wait for a range of this clip fails, as a card that did not take it, and so
    /// does the first sync of its file.
    #[cfg(test)]
    wait_fails: Option<u64>,
    /// Tests: every wait stops here while the gate is shut, as with a card that takes
    /// nothing.
    #[cfg(test)]
    wait_gate: Option<Arc<tests::Gate>>,
    /// Tests: every request to the card to take a range takes this long.
    #[cfg(test)]
    start_takes: Option<Duration>,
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

    /// Stops the hashing of `file` ([`Link::cancel_file`]) by jobs before `before_job`.
    pub fn cancel_hash(&self, file: &Path, before_job: u64) {
        if let Some(h) = &self.hasher {
            h.cancel_file(file, before_job);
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
                self.pacer.forget(id);
                self.stats.burst_file(
                    t.elapsed().as_secs_f64() * 1000.0,
                    stream_op(Kind::Sync, stream),
                );
                step(&self.storage, &CardStep::Synced { clip: id, len: end });
                self.journals.synced(id, end);
            }
            Err(e) => self.fail_other(id, "sync", &e),
        }
    }

    /// A file that is not the current op's own failed (a burst's sync of it, the wait for
    /// its write-back): its later ops are skipped and the engine is told once, as if an op
    /// of its own had failed.
    fn fail_other(&mut self, id: u64, what: &'static str, e: &io::Error) {
        let Some(f) = self.files.remove(&id) else {
            return;
        };
        self.failed.insert(id);
        self.pacer.forget(id);
        self.journals.closed(id, false);
        self.emit(Event::Failed {
            stream: f.stream,
            id,
            what,
            message: e.to_string(),
        });
    }

    /// Waits for the write-back of one range ([`crate::sys::wait_writeback`]).
    fn wait_for(&self, file: &File, r: &Started) -> io::Result<()> {
        #[cfg(test)]
        if let Some(gate) = &self.wait_gate {
            gate.pass();
        }
        #[cfg(test)]
        if self.wait_fails == Some(r.id) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        crate::sys::wait_writeback(file, r.from, r.len())
    }

    /// Waits for the ranges that are due ([`Pacer`]) and returns the time that took,
    /// milliseconds. A wait that fails is a write error of the file the range is in: the
    /// card did not take bytes whose `write` had returned, and the kernel reports that once,
    /// here, not again at the file's `fdatasync` ([`crate::sys::wait_writeback`]). For the
    /// fragment's own file `own` it is this write's error; another file fails for itself.
    fn pace(&mut self, own: u64) -> io::Result<f64> {
        let mut waited = 0.0;
        while let Some(r) = self.pacer.due() {
            // Closed or failed since (a close syncs the file): nothing left to wait for.
            let Some(f) = self.files.get(&r.id) else {
                continue;
            };
            let t = Instant::now();
            let res = self.wait_for(&f.file, &r);
            let took = t.elapsed();
            self.stats.wait.add(took.as_micros() as u64);
            waited += took.as_secs_f64() * 1000.0;
            match res {
                Ok(()) => {
                    let done = CardStep::WritebackDone {
                        clip: r.id,
                        from: r.from,
                        to: r.to,
                    };
                    step(&self.storage, &done);
                }
                Err(e) => {
                    self.stats.wait_errors.fetch_add(1, Ordering::Relaxed);
                    if r.id == own {
                        return Err(e);
                    }
                    self.fail_other(r.id, "write", &e);
                }
            }
        }
        Ok(waited)
    }

    /// [`Writeback::Paced`]: the fragment a slice at a time. After each slice the card is
    /// asked to take the whole pages written so far, and the ranges that are due are waited
    /// for. Returns the time spent waiting, milliseconds.
    fn write_paced(&mut self, id: u64, bytes: &Parts, offset: u64) -> io::Result<f64> {
        let mut slices = Slices::new(bytes.iter());
        let mut pos = offset;
        let mut waited = 0.0;
        loop {
            // Looked up for every slice: a wait may have failed another file meanwhile,
            // which takes it out of the map.
            let f = self
                .files
                .get_mut(&id)
                .ok_or_else(|| io::Error::other("file not open"))?;
            let t = Instant::now();
            let n = slices.write_next(&mut f.file, SLICE_BYTES)?;
            if n == 0 {
                break;
            }
            self.stats.slice.add(t.elapsed().as_micros() as u64);
            pos += n as u64;
            let to = pos & !(PAGE_BYTES - 1);
            if to > f.started_to {
                let r = Started {
                    id,
                    from: f.started_to,
                    to,
                };
                // Timed apart: neither the copy nor a wait, and it may sleep (`start`).
                let ts = Instant::now();
                #[cfg(test)]
                if let Some(d) = self.start_takes {
                    std::thread::sleep(d);
                }
                crate::sys::start_writeback(&f.file, r.from, r.len());
                self.stats.start.add(ts.elapsed().as_micros() as u64);
                f.started_to = to;
                let started = CardStep::WritebackStarted {
                    clip: id,
                    from: r.from,
                    to,
                };
                step(&self.storage, &started);
                self.pacer.started(r);
                self.stats
                    .max_held
                    .fetch_max(self.pacer.held, Ordering::Relaxed);
            }
            waited += self.pace(id)?;
        }
        self.stats.vectored(slices.done);
        Ok(waited)
    }

    /// One fragment of a file that is written directly. False: not such a file, or no longer:
    /// with more than `direct_behind` queued the rest of the file goes through the page cache.
    /// A direct write is one request the card has to finish before the next is asked for. While
    /// somebody else keeps the card's queue full, each waits behind all of that, and the writer
    /// falls further behind; from the page cache many requests wait side by side.
    fn write_direct(&mut self, id: u64, bytes: &Parts, offset: u64) -> io::Result<bool> {
        let (Some(g), Some(f)) = (&mut self.gather, self.files.get_mut(&id)) else {
            return Ok(false);
        };
        if f.direct.is_none() {
            return Ok(false);
        }
        let stage = g.stage().clone();
        let queued = self.stats.queued.load(Ordering::Relaxed);
        if queued > self.direct_behind {
            let why = format!("{} KiB wait for the card", queued >> 10);
            f.leave_direct(&stage, &why, offset)?;
            f.file.seek(SeekFrom::Start(offset))?;
            return Ok(false);
        }
        let mut pos = offset;
        g.join(bytes.iter(), |chunk| {
            let t = Instant::now();
            f.put(&stage, chunk, pos)?;
            pos += chunk.len() as u64;
            self.stats.slice.add(t.elapsed().as_micros() as u64);
            Ok(())
        })?;
        if f.direct.is_some() {
            stage.wrote(bytes.len());
        } else {
            // Later fragments are appended at the descriptor's own position.
            f.file.seek(SeekFrom::Start(pos))?;
        }
        f.started_to = f.started_to.max(pos & !(PAGE_BYTES - 1));
        Ok(true)
    }

    /// The new file `path` for direct writes, if the stage is there and the card takes them.
    fn direct_for(&mut self, stream: StreamId, path: &Path, len: u64) -> Option<Direct> {
        if stream.kind != StreamKind::Main || !len.is_multiple_of(stage::ALIGN as u64) {
            return None;
        }
        let dev = self.gather.as_ref()?.stage().clone();
        let ok = *self.direct_ok.get_or_insert_with(|| {
            let r = path.parent().map_or(Ok(()), |d| dev.dev().check_dir(d));
            match &r {
                Ok(()) => eprintln!("recorderd: the card takes direct writes"),
                Err(e) => eprintln!("recorderd: no direct writes to this card: {e}"),
            }
            r.is_ok()
        });
        if !ok {
            return None;
        }
        match dev.dev().open_direct(path) {
            Ok(file) => Some(Direct { file, allocated: 0 }),
            Err(e) => {
                eprintln!("recorderd: {}: no direct writes: {e}", path.display());
                None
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
        let direct = self.write_direct(id, bytes, offset)?;
        let wait_ms = match self.writeback {
            // All of a direct write is the wait for the card.
            _ if direct => ms(t.elapsed()),
            Writeback::Paced => self.write_paced(id, bytes, offset)?,
            Writeback::Kernel => {
                let f = self
                    .files
                    .get_mut(&id)
                    .ok_or_else(|| io::Error::other("file not open"))?;
                let vectored = write_parts(&mut f.file, bytes.iter())?;
                self.stats.vectored(vectored);
                self.stats.slice.add(t.elapsed().as_micros() as u64);
                let ts = Instant::now();
                #[cfg(test)]
                if let Some(d) = self.start_takes {
                    std::thread::sleep(d);
                }
                crate::sys::start_writeback(&f.file, offset, bytes.len() as u64);
                self.stats.start.add(ts.elapsed().as_micros() as u64);
                0.0
            }
        };
        let f = self
            .files
            .get_mut(&id)
            .ok_or_else(|| io::Error::other("file not open"))?;
        let end = offset + bytes.len() as u64;
        f.end = end;
        let mut write = t.elapsed();
        step(&self.storage, &CardStep::Written { clip: id, len: end });
        let mut sync_ms = 0.0;
        if sync.syncs() {
            let ts = Instant::now();
            f.file.sync_data()?;
            drop_synced(f, end);
            self.pacer.forget(id);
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
            wait_ms,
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
        self.pacer.forget(id);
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
        self.pacer.forget(id);
        let end = f.end;
        if f.direct.as_ref().is_some_and(|d| d.allocated > end) {
            // The clusters behind the end go back.
            f.file.set_len(end)?;
        }
        f.file.sync_all()?;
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
                let made = file.write_all(&init).and_then(|()| file.sync_data());
                #[cfg(test)]
                let made = match self.wait_fails {
                    Some(i) if i == id => Err(io::Error::from_raw_os_error(libc::EIO)),
                    _ => made,
                };
                if let Err(e) = made {
                    // The engine asks for the same name again at the next key frame, and a
                    // file that is left here would refuse it until the next set. Only this
                    // op's own file: a failed open may be a clip that exists.
                    drop(file);
                    let _ = std::fs::remove_file(&abs);
                    return Err(e);
                }
                if let Some(d) = abs.parent() {
                    crate::sys::sync_dir(d);
                }
                let len = init.len() as u64;
                let direct = self.direct_for(stream, &abs, len);
                self.files.insert(
                    id,
                    OpenClip {
                        file,
                        stream,
                        rel,
                        synced_to: len,
                        end: len,
                        // The page the init segment ends in is filled by the first
                        // fragment.
                        started_to: len & !(PAGE_BYTES - 1),
                        direct,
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
                    self.pacer.forget(id);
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

/// Everything up to `end` is on the card: out of the page cache, and nothing of it is left
/// for the paced write-back to start (the page `end` is in is filled by the next fragment).
fn drop_synced(f: &mut OpenClip, end: u64) {
    if end > f.synced_to {
        crate::sys::drop_cached(&f.file, f.synced_to, end - f.synced_to);
        f.synced_to = end;
    }
    f.started_to = f.started_to.max(end & !(PAGE_BYTES - 1));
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
    writeback: Writeback,
    /// Main files are written directly: their length stays a multiple of [`stage::ALIGN`].
    staged: bool,
}

/// What a writer is made with.
#[derive(Default)]
pub struct WorkerEnv {
    /// The card.
    pub storage: Option<Arc<dyn Storage>>,
    /// The hasher's queue, budget and cancel list ([`crate::incident::link`]).
    pub hasher: Option<Link>,
    /// Who paces the write-back (paced by the writer unless asked otherwise).
    pub writeback: Writeback,
    /// Where main files are joined for direct writes; `None`: through the page cache.
    pub stage: Option<Arc<Stage>>,
    /// Media bytes queued above which a file is not written directly any more; `None`:
    /// [`DIRECT_BEHIND`].
    pub direct_behind: Option<u64>,
}

/// About three seconds of the front camera: more than a sync or a busy moment of the card
/// makes, and well under what makes the queue drop low-resolution frames.
pub const DIRECT_BEHIND: u64 = 12 << 20;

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
            writeback: self.writeback,
            pacer: Pacer::default(),
            gather: self.stage.and_then(Gather::new),
            direct_behind: self.direct_behind.unwrap_or(DIRECT_BEHIND),
            direct_ok: None,
            #[cfg(test)]
            wait_fails: None,
            #[cfg(test)]
            wait_gate: None,
            #[cfg(test)]
            start_takes: None,
        }
    }
}

impl Io {
    /// Ops run at once in the caller's thread.
    pub fn direct(env: WorkerEnv) -> (Self, mpsc::Receiver<Event>) {
        let (etx, erx) = mpsc::channel();
        let stats: Arc<IoStats> = Arc::default();
        let (writeback, staged) = (env.writeback, env.stage.is_some());
        let io = Self {
            mode: Mode::Direct(Arc::new(Mutex::new(env.worker(etx, stats.clone())))),
            stats,
            writeback,
            staged,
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
        let (writeback, staged) = (env.writeback, env.stage.is_some());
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
                    st.backlog_done(meta.bytes);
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
                writeback,
                staged,
            },
            erx,
        ))
    }

    /// What the length of the init segment and of each fragment of a file of `stream` has to
    /// be a multiple of.
    pub fn align(&self, stream: StreamId) -> usize {
        if self.staged && stream.kind == StreamKind::Main {
            stage::ALIGN
        } else {
            1
        }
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

    /// Who paces the write-back.
    pub fn writeback(&self) -> Writeback {
        self.writeback
    }

    /// How long the card writer was behind: the stretches of time in which media bytes
    /// waited for it without a break (thread mode; in line nothing ever waits).
    pub fn backlog(&self) -> Backlog {
        let b = self.stats.backlog.lock().expect("writer stats");
        b.read(Instant::now())
    }

    /// What the write-back did: the `writev` calls of each slice, each request to the card
    /// to take a range, each wait for the card, and the most bytes that were on their way
    /// at once.
    pub fn paced(&self) -> Paced {
        Paced {
            slice: self.stats.slice.snapshot(),
            start: self.stats.start.snapshot(),
            wait: self.stats.wait.snapshot(),
            max_held_bytes: self.stats.max_held.load(Ordering::Relaxed),
            wait_errors: self.stats.wait_errors.load(Ordering::Relaxed),
        }
    }

    /// JSON for status: `write` and `sync` (count, mean, shortest, longest, the bounds the
    /// 95 % and 99 % quantiles stay under), `bursts` ([`Bursts`]) and `writeback.mode`
    /// ([`Writeback`]); with `detail` also their counts per bucket, `slowest_by_kind`,
    /// `writev` ([`Writev`]), the rest of `writeback` ([`Paced`], and `slice_bytes`) and
    /// `backlog` ([`Backlog`]).
    pub fn timing_json(&self, detail: bool) -> Value {
        let (write, sync) = self.write_sync();
        let b = self.bursts();
        let mut v = json!({
            "write": write.json(detail),
            "sync": sync.json(detail),
            "bursts": {"n": b.n, "files": b.files, "alone": b.alone},
            "writeback": {"mode": self.writeback.name()},
        });
        if detail {
            let p = self.paced();
            let wb = &mut v["writeback"];
            wb["slice_bytes"] = json!(SLICE_BYTES);
            wb["max_held_bytes"] = json!(p.max_held_bytes);
            wb["slice"] = p.slice.json(true);
            wb["start"] = p.start.json(true);
            wb["wait"] = p.wait.json(true);
            wb["wait_errors"] = json!(p.wait_errors);
            let b = self.backlog();
            let period = |p: BacklogPeriod| json!({"ms": p.ms, "max_bytes": p.max_bytes});
            v["backlog"] = json!({
                "over_ms": BACKLOG_MS,
                "n": b.n,
                "now": period(b.now),
                "last": b.last.map(|(p, ago_ms)| {
                    json!({"ms": p.ms, "max_bytes": p.max_bytes, "ago_ms": ago_ms})
                }),
                "longest": period(b.longest),
            });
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
                self.stats.backlog_add(n);
                tx.send(op).map_err(|_| {
                    self.stats.queued.fetch_sub(n, Ordering::Relaxed);
                    self.stats.backlog_done(n);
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

/// Renames `from` to `to` under `root` (creating the target folder), on the writer, and syncs
/// the rename ([`crate::sys::sync_renamed`]). Errors are logged, as the engine did when it
/// renamed itself; whether the file has its new name is returned. A sync that fails is a write
/// error of the clip if it is open here: the kernel does not report it again.
pub fn rename_on(w: &mut Worker, root: &Path, from: &str, to: &str) -> bool {
    let (a, b) = (root.join(from), root.join(to));
    if let Some(d) = b.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match crate::sys::rename(&a, &b) {
        Ok(()) => {
            w.renamed(from, to);
            if let Err(e) = crate::sys::sync_renamed(&a, &b) {
                eprintln!("recorderd: sync {to}: {e}");
                let open = w.files.iter().find(|(_, f)| f.rel == to).map(|(id, _)| *id);
                if let Some(id) = open {
                    w.fail_other(id, "sync", &e);
                }
            }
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

    /// A card that takes nothing while the gate is shut: every wait for write-back stops
    /// at it ([`Worker::wait_for`]).
    #[derive(Default)]
    pub(super) struct Gate {
        shut: Mutex<bool>,
        moved: std::sync::Condvar,
        /// Waits that came to the gate.
        came: AtomicU64,
    }

    impl Gate {
        fn set(&self, shut: bool) {
            *self.shut.lock().unwrap() = shut;
            self.moved.notify_all();
        }

        pub(super) fn pass(&self) {
            self.came.fetch_add(1, Ordering::SeqCst);
            let mut shut = self.shut.lock().unwrap();
            while *shut {
                shut = self.moved.wait(shut).unwrap();
            }
        }
    }

    /// Polls `done` every millisecond; panics with `what` after 20 s.
    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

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
            ..WorkerEnv::default()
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
                ..WorkerEnv::default()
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
            ..WorkerEnv::default()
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
        let parts = Parts::new(head, bufs.into_iter().map(Into::into).collect());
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

    #[test]
    fn the_write_back_switch_has_two_values() {
        assert_eq!(Writeback::parse("paced"), Some(Writeback::Paced));
        assert_eq!(Writeback::parse("kernel"), Some(Writeback::Kernel));
        for bad in [
            "",
            "Paced",
            "KERNEL",
            "on",
            "paced ",
            "kernel\n",
            "paced,kernel",
        ] {
            assert_eq!(Writeback::parse(bad), None, "{bad:?}");
        }
        for w in [Writeback::Paced, Writeback::Kernel] {
            assert_eq!(Writeback::parse(w.name()), Some(w));
        }
        // What a recorder is made with unless it is asked otherwise.
        assert_eq!(Writeback::default(), Writeback::Paced);
        assert_eq!(WorkerEnv::default().writeback, Writeback::Paced);
    }

    /// The pacing rule on its own. A stream of whole slices is the case it is named for:
    /// once slice N is started, slice N - 1 is waited for, and only that one. Ranges of any
    /// size from three files, as three streams make them, are waited for oldest first, the
    /// newest never, and never more than two slices are on their way.
    #[test]
    fn the_pacer_waits_one_slice_behind_and_holds_two_slices_at_most() {
        const SLICE: u64 = SLICE_BYTES as u64;
        let mut p = Pacer::default();
        for n in 0..8u64 {
            p.started(Started {
                id: 1,
                from: n * SLICE,
                to: (n + 1) * SLICE,
            });
            assert!(p.held <= 2 * SLICE, "slice {n}");
            if n == 0 {
                assert_eq!(p.due(), None, "the only slice is not waited for");
            } else {
                let before = Started {
                    id: 1,
                    from: (n - 1) * SLICE,
                    to: n * SLICE,
                };
                assert_eq!(p.due(), Some(before), "slice {n}");
                assert_eq!(p.due(), None, "slice {n}: one wait, not two");
            }
            assert_eq!(p.held, SLICE, "slice {n}");
        }

        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let sum = |m: &VecDeque<Started>| m.iter().map(Started::len).sum::<u64>();
        let mut p = Pacer::default();
        let mut model: VecDeque<Started> = VecDeque::new();
        let mut ends = [0u64; 3];
        let (mut waits, mut most) = (0u32, 0u64);
        for round in 0..20_000 {
            // The third file is a low-resolution stream: a few pages a fragment.
            let k = rnd(3) as usize;
            let pages = if k == 2 { 1 + rnd(12) } else { 1 + rnd(256) };
            let r = Started {
                id: k as u64 + 1,
                from: ends[k],
                to: ends[k] + pages * PAGE_BYTES,
            };
            ends[k] = r.to;
            p.started(r);
            model.push_back(r);
            assert_eq!(p.held, sum(&model), "round {round}");
            assert!(p.held <= 2 * SLICE, "round {round}: {} bytes", p.held);
            most = most.max(p.held);
            while let Some(d) = p.due() {
                assert_eq!(Some(d), model.pop_front(), "round {round}: not the oldest");
                assert!(!model.is_empty(), "round {round}: waited for the newest");
                waits += 1;
            }
            assert_eq!(p.held, sum(&model), "round {round}");
            assert!(p.held <= SLICE || model.len() == 1, "round {round}");
            // A sync or a close now and then: that file's ranges are done with.
            if rnd(40) == 0 {
                let id = rnd(3) + 1;
                p.forget(id);
                model.retain(|r| r.id != id);
                assert_eq!(p.started, model, "round {round}");
                assert_eq!(p.held, sum(&model), "round {round}");
            }
        }
        assert!(waits > 5000, "{waits} waits");
        assert!(most > SLICE + SLICE / 2, "the bound was never near: {most}");
    }

    /// A fragment in slices of any size: a slice may end anywhere in a buffer, the next goes
    /// on from that byte, the file has the same bytes, and a buffer cut in two counts once.
    #[test]
    fn slices_end_anywhere_in_a_buffer_and_leave_the_same_bytes() {
        for n in [0usize, 1, 46, 65, 129, 300] {
            let bufs = buffers(n);
            let want: Vec<u8> = bufs.concat();
            let filled = bufs.iter().filter(|b| !b.is_empty()).count();
            for max in [1usize, 2, 3, 5, 7, 64, 100, 1000, usize::MAX] {
                // The file takes all it is offered, or three bytes a call.
                for most in [usize::MAX, 3] {
                    let what = format!("{n} buffers, slices of {max}, {most} a call");
                    let mut file = Choppy::new(move |b: &[IoSlice<'_>]| {
                        Ok(most.min(b.iter().map(|x| x.len()).sum()))
                    });
                    let mut slices = Slices::new(bufs.iter().map(Vec::as_slice));
                    let mut sizes = Vec::new();
                    loop {
                        let before = file.calls.len();
                        let k = slices.write_next(&mut file, max).unwrap();
                        if k == 0 {
                            break;
                        }
                        // No call offered more than the slice had room for.
                        assert!(file.calls[before..].iter().all(|c| c.1 <= max), "{what}");
                        sizes.push(k);
                    }
                    assert!(file.out == want, "{what}: the bytes differ");
                    // Every slice is full but the last.
                    if let Some((last, full)) = sizes.split_last() {
                        assert!(full.iter().all(|k| *k == max), "{what}");
                        assert!(*last <= max, "{what}");
                    }
                    assert_eq!(sizes.iter().sum::<usize>(), want.len(), "{what}");
                    assert_eq!(sizes.len(), want.len().div_ceil(max), "{what}");
                    assert_eq!(slices.done.buffers as usize, filled, "{what}");
                    assert_eq!(slices.done.calls as usize, file.calls.len(), "{what}");
                    // At the end it stays there.
                    assert_eq!(slices.write_next(&mut file, max).unwrap(), 0, "{what}");
                    assert_eq!(slices.done.buffers as usize, filled, "{what}");
                }
            }
        }
    }

    /// One step of the card writer, the paced write-back's included.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Step {
        Written(u64, u64),
        Synced(u64, u64),
        Closed(u64),
        Started(u64, u64, u64),
        Done(u64, u64, u64),
    }

    /// A card that keeps every step the writer tells it.
    #[derive(Default)]
    struct AllSteps(Mutex<Vec<Step>>);

    impl Storage for AllSteps {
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
            let s = match *step {
                CardStep::Written { clip, len } => Step::Written(clip, len),
                CardStep::Synced { clip, len } => Step::Synced(clip, len),
                CardStep::Closed { clip } => Step::Closed(clip),
                CardStep::WritebackStarted { clip, from, to } => Step::Started(clip, from, to),
                CardStep::WritebackDone { clip, from, to } => Step::Done(clip, from, to),
                _ => return,
            };
            self.0.lock().unwrap().push(s);
        }
    }

    /// A fragment of `len` bytes in a head and `samples` buffers, its bytes told apart by
    /// `seed`.
    fn fragment_of(len: usize, samples: usize, seed: u8) -> Parts {
        let fill = |n: usize, k: usize| -> Vec<u8> {
            (0..n)
                .map(|i| (i as u8).wrapping_mul(31) ^ seed.wrapping_add(k as u8))
                .collect()
        };
        let head = fill(200.min(len), 0);
        let rest = len - head.len();
        let each = rest / samples.max(1);
        let mut bufs: Vec<Vec<u8>> = (1..samples).map(|k| fill(each, k)).collect();
        bufs.push(fill(rest - each * (samples.max(1) - 1), samples));
        let parts = Parts::new(head, bufs.into_iter().map(Into::into).collect());
        assert_eq!(parts.len(), len);
        parts
    }

    /// What [`record_three`] wrote.
    struct Recorded {
        /// The writer's ids: front, rear, low.
        ids: [u64; 3],
        /// Each file and the bytes it must have.
        files: Vec<(PathBuf, Vec<u8>)>,
        /// Every fragment's length, in the order written.
        fragments: Vec<u64>,
    }

    /// Three clips as a recording makes them: `rounds` times a rear fragment of 1.2 MiB, a
    /// low-resolution one of 40 KiB and a front one of 3.5 MiB, none of them whole pages. The
    /// front syncs all three in a burst every other round; then the clips are closed.
    fn record_three(io: &Io, dir: &Path, rounds: usize) -> Recorded {
        let streams = [
            StreamId::FRONT_MAIN,
            StreamId::REAR_MAIN,
            StreamId::FRONT_LOW,
        ];
        let mut files = Vec::new();
        let mut ids = [0u64; 3];
        for (k, &stream) in streams.iter().enumerate() {
            let id = io.next_id();
            let abs = dir.join(format!("{k}.mp4"));
            // An init segment that ends inside a page, as a real one does.
            let init = vec![k as u8 + 1; 700 + k];
            io.submit(Op::Create {
                id,
                stream,
                abs: abs.clone(),
                rel: format!("{k}.mp4"),
                init: init.clone(),
            })
            .unwrap();
            ids[k] = id;
            files.push((abs, init));
        }
        let sizes = [(3 << 20) + (1 << 19) + 123, (1 << 20) + 209_715 + 7, 40_961];
        let mut fragments = Vec::new();
        for round in 0..rounds {
            for k in [1usize, 2, 0] {
                let parts = fragment_of(sizes[k], 47, (round * 3 + k) as u8);
                let sync = if k == 0 && round % 2 == 1 {
                    SyncAfter::Burst([ids[1], ids[2], 0])
                } else {
                    SyncAfter::No
                };
                let offset = files[k].1.len() as u64;
                files[k].1.extend(parts.to_vec());
                fragments.push(parts.len() as u64);
                io.submit(Op::Write {
                    id: ids[k],
                    stream: streams[k],
                    bytes: Arc::new(parts),
                    offset,
                    sync,
                    end_us: None,
                    frames: 30,
                })
                .unwrap();
            }
        }
        for k in [2usize, 1, 0] {
            io.submit(Op::Close {
                id: ids[k],
                stream: streams[k],
            })
            .unwrap();
        }
        io.barrier();
        Recorded {
            ids,
            files,
            fragments,
        }
    }

    /// The steps that change what the card holds for certain, without the write-back's.
    fn certain(steps: &[Step]) -> Vec<Step> {
        steps
            .iter()
            .copied()
            .filter(|s| !matches!(s, Step::Started(..) | Step::Done(..)))
            .collect()
    }

    /// The plan's test of the pacing, on the card writer's thread and in line: with fragments
    /// of several slices in three files the writer never has more than two slices on their
    /// way, waits for the oldest range first and never for the newest, starts every page
    /// once, and the files and the order of writes and syncs are what they are with the
    /// write-back left to the kernel.
    #[test]
    fn paced_write_back_holds_two_slices_at_most_and_keeps_the_order() {
        const SLICE: u64 = SLICE_BYTES as u64;
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-paced-{}",
            dtt_core::encoding::random_id()
        ));
        let rounds = 4;
        let mut orders = Vec::new();
        for (name, threaded, writeback) in [
            ("thread-paced", true, Writeback::Paced),
            ("direct-paced", false, Writeback::Paced),
            ("thread-kernel", true, Writeback::Kernel),
        ] {
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let steps: Arc<AllSteps> = Arc::default();
            let env = WorkerEnv {
                storage: Some(steps.clone()),
                hasher: None,
                writeback,
                ..WorkerEnv::default()
            };
            let (io, ev) = if threaded {
                Io::thread(env).unwrap()
            } else {
                Io::direct(env)
            };
            assert_eq!(io.writeback(), writeback);
            let rec = record_three(&io, &d, rounds);
            for (abs, want) in &rec.files {
                let got = std::fs::read(abs).unwrap();
                assert!(got == *want, "{name}: {} differs", abs.display());
            }
            let bad: Vec<Event> = ev
                .try_iter()
                .filter(|e| matches!(e, Event::Failed { .. }))
                .collect();
            assert!(bad.is_empty(), "{name}: {bad:?}");
            let steps = steps.0.lock().unwrap().clone();
            orders.push(certain(&steps));
            let p = io.paced();
            let brief = io.timing_json(false);
            let detail = io.timing_json(true);
            assert_eq!(brief["writeback"], json!({"mode": writeback.name()}));
            assert_eq!(detail["writeback"]["mode"], writeback.name());
            assert_eq!(detail["writeback"]["slice_bytes"], SLICE_BYTES);
            assert_eq!(detail["writeback"]["max_held_bytes"], p.max_held_bytes);
            assert_eq!(detail["writeback"]["wait"]["n"], p.wait.n);
            assert_eq!(detail["writeback"]["slice"]["n"], p.slice.n);
            assert_eq!(detail["writeback"]["wait_errors"], 0);
            assert_eq!(p.wait_errors, 0, "{name}");
            if writeback == Writeback::Kernel {
                // One go a fragment, nothing started or waited for by the writer.
                assert_eq!(steps.len(), orders.last().unwrap().len(), "{name}");
                assert_eq!(p.slice.n, rec.fragments.len() as u64, "{name}");
                assert_eq!((p.wait.n, p.max_held_bytes), (0, 0), "{name}");
                continue;
            }

            let mut open: VecDeque<(u64, u64, u64)> = VecDeque::new();
            let mut last_to: HashMap<u64, u64> = HashMap::new();
            let mut started: HashMap<u64, u64> = HashMap::new();
            let (mut most, mut dones) = (0u64, 0u64);
            let held = |o: &VecDeque<(u64, u64, u64)>| o.iter().map(|r| r.2 - r.1).sum::<u64>();
            for (i, s) in steps.iter().enumerate() {
                match *s {
                    Step::Started(id, from, to) => {
                        assert!(from < to, "{name} step {i}: {s:?}");
                        assert!(
                            from.is_multiple_of(PAGE_BYTES) && to.is_multiple_of(PAGE_BYTES),
                            "{name} step {i}: {s:?} is not whole pages"
                        );
                        assert!(to - from <= SLICE, "{name} step {i}: {s:?}");
                        // Ascending, and no page asked for twice.
                        let before = last_to.insert(id, to).unwrap_or(0);
                        assert!(from >= before, "{name} step {i}: {s:?} after {before}");
                        *started.entry(id).or_default() += 1;
                        open.push_back((id, from, to));
                        most = most.max(held(&open));
                        assert!(
                            held(&open) <= 2 * SLICE,
                            "{name} step {i}: {} bytes on their way",
                            held(&open)
                        );
                    }
                    Step::Done(id, from, to) => {
                        assert_eq!(
                            open.front(),
                            Some(&(id, from, to)),
                            "{name} step {i}: not the oldest"
                        );
                        assert!(open.len() >= 2, "{name} step {i}: waited for the newest");
                        open.pop_front();
                        dones += 1;
                    }
                    // A sync waits for all of the file: nothing of it is left to wait for.
                    Step::Synced(id, _) | Step::Closed(id) => open.retain(|r| r.0 != id),
                    // A fragment is in: at most one slice is still with the card.
                    Step::Written(..) => assert!(
                        held(&open) <= SLICE || open.len() == 1,
                        "{name} step {i}: {} bytes left after a fragment",
                        held(&open)
                    ),
                }
            }
            assert!(open.is_empty(), "{name}: {open:?}");
            assert_eq!(p.max_held_bytes, most, "{name}");
            assert!(most > SLICE && most <= 2 * SLICE, "{name}: {most}");
            assert_eq!(p.wait.n, dones, "{name}");
            assert!(dones >= 3 * rounds as u64, "{name}: {dones} waits");
            let slices: u64 = rec.fragments.iter().map(|l| l.div_ceil(SLICE)).sum();
            assert_eq!(p.slice.n, slices, "{name}");
            // Every slice of the front's and the rear's fragments was started on its own.
            assert!(
                started[&rec.ids[0]] >= 4 * rounds as u64,
                "{name}: {started:?}"
            );
            assert!(
                started[&rec.ids[1]] >= 2 * rounds as u64,
                "{name}: {started:?}"
            );
            // Nothing past the last whole page of a file was asked for.
            for (k, (_, want)) in rec.files.iter().enumerate() {
                let to = last_to.get(&rec.ids[k]).copied().unwrap_or(0);
                assert!(
                    to <= want.len() as u64 & !(PAGE_BYTES - 1),
                    "{name}: file {k}"
                );
            }
        }
        // What a power cut keeps is decided by the same steps in the same order, whoever
        // paces the write-back and wherever the card work runs.
        assert_eq!(orders[0], orders[1]);
        assert_eq!(orders[0], orders[2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file whose first bytes did not reach the card is not left behind: the engine asks for
    /// the same name again. A clip that exists under the name asked for is never touched.
    #[test]
    fn a_failed_create_leaves_the_name_free_and_an_existing_clip_alone() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-create-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (io, ev) = Io::thread(WorkerEnv::default()).unwrap();
        let create = |name: &str, fails: bool| {
            let id = io.next_id();
            io.run("fail", move |w| w.wait_fails = fails.then_some(id));
            io.submit(Op::Create {
                id,
                stream: StreamId::FRONT_MAIN,
                abs: dir.join(name),
                rel: name.into(),
                init: b"init".to_vec(),
            })
            .unwrap();
            io.barrier();
            ev.try_iter()
                .any(|e| matches!(e, Event::Failed { what: "open", .. }))
        };
        assert!(create("a", true));
        assert!(!dir.join("a").exists());
        assert!(!create("a", false), "the same name again");
        assert_eq!(std::fs::read(dir.join("a")).unwrap(), b"init");
        std::fs::write(dir.join("b"), b"a clip").unwrap();
        assert!(create("b", false));
        assert_eq!(std::fs::read(dir.join("b")).unwrap(), b"a clip");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The sync that follows a rename takes the kernel's one report of a write error with it:
    /// a clip that is open is failed there and then, and has its new name all the same.
    #[test]
    fn a_failed_sync_after_a_rename_fails_the_open_clip() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-rename-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (io, ev) = Io::thread(WorkerEnv::default()).unwrap();
        let ids = ["a", "b"].map(|n| {
            let id = io.next_id();
            io.submit(Op::Create {
                id,
                stream: StreamId::FRONT_MAIN,
                abs: dir.join(n),
                rel: n.into(),
                init: b"init".to_vec(),
            })
            .unwrap();
            id
        });
        io.barrier();
        // Stands for the error: this file cannot be opened for the sync.
        let locked = dir.join("a");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o0)).unwrap();
        if File::open(&locked).is_ok() {
            return; // root opens it
        }
        let root = dir.clone();
        io.run("protect", move |w| {
            assert!(rename_on(w, &root, "a", "Event/a"));
            assert!(rename_on(w, &root, "b", "Event/b"));
        });
        io.barrier();
        assert!(dir.join("Event/a").exists() && dir.join("Event/b").exists());
        let failed: Vec<(u64, &str)> = ev
            .try_iter()
            .filter_map(|e| match e {
                Event::Failed { id, what, .. } => Some((id, what)),
                _ => None,
            })
            .collect();
        assert_eq!(failed, [(ids[0], "sync")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wait that fails is the write error of the file the range is in (the kernel reports
    /// it once, there): that file fails as `write` and its later ops are skipped, whichever
    /// fragment's pacing found it, and every other file goes on.
    #[test]
    fn a_failed_wait_fails_the_file_it_was_for_and_no_other() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-wait-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (io, ev) = Io::thread(WorkerEnv::default()).unwrap();
        let streams = [
            StreamId::FRONT_MAIN,
            StreamId::REAR_MAIN,
            StreamId::FRONT_LOW,
        ];
        let ids: Vec<u64> = streams
            .iter()
            .enumerate()
            .map(|(k, &stream)| {
                let id = io.next_id();
                io.submit(Op::Create {
                    id,
                    stream,
                    abs: dir.join(format!("{k}.mp4")),
                    rel: format!("{k}.mp4"),
                    init: b"init".to_vec(),
                })
                .unwrap();
                id
            })
            .collect();
        let mut ends = [4u64; 3];
        let mut wants: [Vec<u8>; 3] = std::array::from_fn(|_| b"init".to_vec());
        let mut write = |k: usize, len: usize, kept: bool| {
            let parts = fragment_of(len, 10, (k * 16 + len % 13) as u8);
            if kept {
                wants[k].extend(parts.to_vec());
            }
            io.submit(Op::Write {
                id: ids[k],
                stream: streams[k],
                bytes: Arc::new(parts),
                offset: ends[k],
                sync: SyncAfter::No,
                end_us: None,
                frames: 30,
            })
            .unwrap();
            ends[k] += len as u64;
        };
        // The front has one slice on its way. Its wait is going to fail, and the rear's
        // fragment is the one whose pacing makes that wait due.
        write(0, SLICE_BYTES + 100, true);
        let front = ids[0];
        io.run("fail", move |w| w.wait_fails = Some(front));
        write(1, 2 * SLICE_BYTES + 100, true);
        // The front is failed: this is skipped.
        write(0, 5000, false);
        // The low file's own wait fails in the middle of its own fragment: of that fragment
        // the bytes before the wait are in the file, the rest never gets there.
        let low = ids[2];
        io.run("fail", move |w| w.wait_fails = Some(low));
        write(2, 3 * SLICE_BYTES, false);
        write(2, 5000, false);
        // The rear is still written.
        io.run("fail", |w| w.wait_fails = None);
        write(1, SLICE_BYTES + 5000, true);
        for k in 0..3 {
            io.submit(Op::Close {
                id: ids[k],
                stream: streams[k],
            })
            .unwrap();
        }
        io.barrier();
        let events: Vec<Event> = ev.try_iter().collect();
        let failed: Vec<(u64, &str)> = events
            .iter()
            .filter_map(|e| match e {
                Event::Failed { id, what, .. } => Some((*id, *what)),
                _ => None,
            })
            .collect();
        assert_eq!(failed, [(ids[0], "write"), (ids[2], "write")]);
        let written: Vec<(u64, usize)> = events
            .iter()
            .filter_map(|e| match e {
                Event::Written { id, stat, .. } => Some((*id, stat.bytes)),
                _ => None,
            })
            .collect();
        assert_eq!(
            written,
            [
                (ids[0], SLICE_BYTES + 100),
                (ids[1], 2 * SLICE_BYTES + 100),
                (ids[1], SLICE_BYTES + 5000),
            ]
        );
        assert_eq!(io.paced().wait_errors, 2);
        assert_eq!(io.timing_json(true)["writeback"]["wait_errors"], 2);
        // The rear's file is whole; the front's has what was written before it failed.
        assert!(std::fs::read(dir.join("1.mp4")).unwrap() == wants[1]);
        assert!(std::fs::read(dir.join("0.mp4")).unwrap() == wants[0]);
        let low_file = std::fs::read(dir.join("2.mp4")).unwrap();
        assert!(low_file.len() < 4 + 3 * SLICE_BYTES, "{}", low_file.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What `recorderd run` records with and how large its queue is. Not told, it leaves the
    /// write-back to the kernel with the budget of before: a launcher from before the
    /// option sets none of the limits the pacing is meant to run with (the review of S15).
    #[test]
    fn a_run_that_is_not_told_leaves_the_write_back_to_the_kernel() {
        assert_eq!(Writeback::for_run(None), Writeback::Kernel);
        assert_eq!(Writeback::for_run(Some(Writeback::Paced)), Writeback::Paced);
        assert_eq!(
            Writeback::for_run(Some(Writeback::Kernel)),
            Writeback::Kernel
        );
        assert_eq!(Writeback::for_run(None).writer_bytes(), WRITER_BYTES);
        assert_eq!(Writeback::Kernel.writer_bytes(), 32 << 20);
        assert_eq!(Writeback::Paced.writer_bytes(), PACED_WRITER_BYTES);
    }

    /// `--writer-mb` takes a whole number of MiB from 16 to 64, in digits.
    #[test]
    fn the_budget_option_takes_16_to_64_mib() {
        assert_eq!(parse_writer_mb("16"), Some(16 << 20));
        assert_eq!(parse_writer_mb("32"), Some(WRITER_BYTES));
        assert_eq!(parse_writer_mb("40"), Some(40 << 20));
        assert_eq!(parse_writer_mb("64"), Some(PACED_WRITER_BYTES));
        for bad in [
            "",
            "0",
            "8",
            "15",
            "65",
            "128",
            "032",
            "32m",
            "32 ",
            " 32",
            "+32",
            "-32",
            "3.2e1",
            "0x20",
            "99999999999999999999",
        ] {
            assert_eq!(parse_writer_mb(bad), None, "{bad:?}");
        }
    }

    /// The review of S15: with paced write-back a card stall reaches the queue's budget
    /// earlier. One second of every stream at the default ceilings, none of it syncing (a
    /// loop clip right after its burst), and a card that takes nothing. Left to the kernel
    /// the second is copied into the page cache and leaves the queue. Paced, the writer
    /// stops at its first wait with 2 MiB handed to the kernel, and the whole second stays
    /// in the queue's count. The paced budget is larger by at least that second.
    #[test]
    fn a_stalled_card_keeps_a_second_in_the_paced_queue_and_its_budget_has_room_for_it() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-stall-{}",
            dtt_core::encoding::random_id()
        ));
        let streams = [
            StreamId::FRONT_MAIN,
            StreamId::REAR_MAIN,
            StreamId::FRONT_LOW,
            StreamId::REAR_LOW,
        ];
        let settings = crate::settings::Settings::default();
        let sizes: Vec<usize> = streams
            .iter()
            .map(|s| (settings.recorded_bps(*s) / 8) as usize)
            .collect();
        let second: u64 = sizes.iter().map(|n| *n as u64).sum();
        // 45 and 12 Mbit/s and 1 Mbit/s for each low-resolution stream.
        assert_eq!(second, 59_000_000 / 8);
        let mut waiting = Vec::new();
        for writeback in [Writeback::Paced, Writeback::Kernel] {
            let d = dir.join(writeback.name());
            std::fs::create_dir_all(&d).unwrap();
            let (io, ev) = Io::thread(WorkerEnv {
                writeback,
                ..WorkerEnv::default()
            })
            .unwrap();
            let ids: Vec<u64> = streams
                .iter()
                .enumerate()
                .map(|(k, &stream)| {
                    let id = io.next_id();
                    io.submit(Op::Create {
                        id,
                        stream,
                        abs: d.join(format!("{k}.mp4")),
                        rel: format!("{k}.mp4"),
                        init: b"init".to_vec(),
                    })
                    .unwrap();
                    id
                })
                .collect();
            io.barrier();
            // The four files were made (their first bytes are counted too): nothing waits.
            let made = io.backlog();
            assert_eq!(
                (made.n, made.now),
                (0, BacklogPeriod::default()),
                "{made:?}"
            );
            let gate: Arc<Gate> = Arc::default();
            gate.set(true);
            let g = gate.clone();
            io.run("the card stalls", move |w| w.wait_gate = Some(g));
            for (k, &stream) in streams.iter().enumerate() {
                io.submit(Op::Write {
                    id: ids[k],
                    stream,
                    bytes: Arc::new(fragment_of(sizes[k], 31, k as u8)),
                    offset: 4,
                    sync: SyncAfter::No,
                    end_us: None,
                    frames: 30,
                })
                .unwrap();
            }
            match writeback {
                // The writer is in its first wait, and stays there.
                Writeback::Paced => {
                    wait_until("no wait came", || gate.came.load(Ordering::SeqCst) > 0);
                    std::thread::sleep(Duration::from_millis(50));
                    assert_eq!(gate.came.load(Ordering::SeqCst), 1);
                    assert_eq!(io.paced().max_held_bytes, 2 * SLICE_BYTES as u64);
                }
                // Nothing waits for the card: the queue empties.
                Writeback::Kernel => {
                    wait_until("the queue did not empty", || io.queued_bytes() == 0);
                    assert_eq!(gate.came.load(Ordering::SeqCst), 0);
                }
            }
            waiting.push(io.queued_bytes());
            let b = io.backlog();
            match writeback {
                Writeback::Paced => {
                    // The backlog that is running: all of the second, since it came. Held
                    // until it is the longest so far.
                    assert_eq!(b.now.max_bytes, second, "{b:?}");
                    assert!(b.now.ms >= 50, "{b:?}");
                    assert_eq!((b.n, b.last), (0, None), "{b:?}");
                    wait_until("the stall", || io.backlog().now.ms > made.longest.ms + 20);
                }
                Writeback::Kernel => assert_eq!(b.now, BacklogPeriod::default(), "{b:?}"),
            }
            // The card takes bytes again.
            gate.set(false);
            for (k, &stream) in streams.iter().enumerate() {
                io.submit(Op::Close { id: ids[k], stream }).unwrap();
            }
            io.barrier();
            assert!(
                !ev.try_iter().any(|e| matches!(e, Event::Failed { .. })),
                "{}",
                writeback.name()
            );
            for (k, n) in sizes.iter().enumerate() {
                let len = std::fs::metadata(d.join(format!("{k}.mp4"))).unwrap().len();
                assert_eq!(len, 4 + *n as u64, "{} file {k}", writeback.name());
            }
            // The period ended with the queue empty. Paced it was the longest so far,
            // and its peak the second; too short to count as a backlog in this test.
            let b = io.backlog();
            assert_eq!((b.n, b.now), (0, BacklogPeriod::default()), "{b:?}");
            let detail = io.timing_json(true);
            assert_eq!(detail["backlog"]["over_ms"], BACKLOG_MS);
            assert_eq!(detail["backlog"]["now"]["ms"], 0);
            assert_eq!(detail["backlog"]["last"], Value::Null);
            assert_eq!(detail["backlog"]["longest"]["ms"], b.longest.ms);
            if writeback == Writeback::Paced {
                assert_eq!(b.longest.max_bytes, second, "{b:?}");
                assert_eq!(detail["backlog"]["longest"]["max_bytes"], second);
            }
            assert!(io.timing_json(false).get("backlog").is_none());
        }
        assert_eq!(waiting, [second, 0]);
        assert!(
            PACED_WRITER_BYTES - WRITER_BYTES >= waiting[0] - waiting[1],
            "{} more for {} that wait",
            PACED_WRITER_BYTES - WRITER_BYTES,
            waiting[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A backlog is timed from the first media byte handed to an idle writer to the moment
    /// none is left, with the most that waited in between. Only one of 2 s or more counts
    /// and is kept as the last one; the longest is kept whatever its length.
    #[test]
    fn a_backlog_runs_from_the_first_byte_that_waits_to_the_empty_queue() {
        const MB: u64 = 1_000_000;
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let period = |ms, max_bytes| BacklogPeriod { ms, max_bytes };
        let mut b = BacklogState::default();
        assert_eq!(b.read(at(0)), Backlog::default());
        // A second of a card that keeps up: three fragments, done within 700 ms.
        b.add(5 * MB, at(0));
        b.add(MB, at(300));
        assert_eq!(b.read(at(400)).now, period(400, 6 * MB));
        b.done(5 * MB, at(500));
        b.add(MB, at(600));
        b.done(MB, at(650));
        b.done(MB, at(700));
        let r = b.read(at(900));
        assert_eq!((r.n, r.last, r.now), (0, None, period(0, 0)));
        assert_eq!(r.longest, period(700, 6 * MB));
        // A stall: three seconds of video come before the first is written, then the
        // writer catches up. One period of 4.5 s, with 15 MB waiting at its peak.
        b.add(5 * MB, at(1000));
        b.add(5 * MB, at(2000));
        b.add(5 * MB, at(3000));
        b.done(5 * MB, at(3500));
        b.add(5 * MB, at(4000));
        b.done(5 * MB, at(4300));
        b.done(5 * MB, at(4900));
        assert_eq!(b.read(at(5000)).now, period(4000, 15 * MB));
        b.done(5 * MB, at(5500));
        let r = b.read(at(7500));
        assert_eq!(r.n, 1);
        assert_eq!(r.last, Some((period(4500, 15 * MB), 2000)));
        assert_eq!(r.longest, period(4500, 15 * MB));
        assert_eq!(r.now, period(0, 0));
        // The next second of a card that keeps up changes none of it.
        b.add(5 * MB, at(8000));
        b.done(5 * MB, at(8500));
        let r = b.read(at(9000));
        assert_eq!((r.n, r.longest), (1, period(4500, 15 * MB)));
        assert_eq!(r.last, Some((period(4500, 15 * MB), 3500)));
        // Ops without media bytes (the loop's pass, a rename) neither begin nor end one.
        b.add(0, at(9100));
        b.done(0, at(9200));
        assert_eq!(b.read(at(9300)).now, period(0, 0));
    }

    /// The review of S15: the request to the card to take a range was timed by neither
    /// `slice` nor `wait`, so a write that slept there would have looked short in both.
    /// With each request taking 20 ms: `start` has every one of them, and `slice`, `start`
    /// and `wait` together are the `write`, all but what is small beside the requests.
    #[test]
    fn slice_start_and_wait_are_all_of_a_write() {
        let dir = std::env::temp_dir().join(format!(
            "recorderd-writer-start-{}",
            dtt_core::encoding::random_id()
        ));
        const TAKES: Duration = Duration::from_millis(20);
        let fragments = 3u64;
        for writeback in [Writeback::Paced, Writeback::Kernel] {
            let name = writeback.name();
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let steps: Arc<AllSteps> = Arc::default();
            let (io, ev) = Io::thread(WorkerEnv {
                storage: Some(steps.clone()),
                hasher: None,
                writeback,
                ..WorkerEnv::default()
            })
            .unwrap();
            let id = io.next_id();
            io.submit(Op::Create {
                id,
                stream: StreamId::FRONT_MAIN,
                abs: d.join("0.mp4"),
                rel: "0.mp4".into(),
                init: b"init".to_vec(),
            })
            .unwrap();
            io.run("slow requests", |w| w.start_takes = Some(TAKES));
            let len = 3 * SLICE_BYTES + (SLICE_BYTES >> 1) + 123;
            for k in 0..fragments {
                io.submit(Op::Write {
                    id,
                    stream: StreamId::FRONT_MAIN,
                    bytes: Arc::new(fragment_of(len, 31, k as u8)),
                    offset: 4 + k * len as u64,
                    sync: SyncAfter::No,
                    end_us: None,
                    frames: 30,
                })
                .unwrap();
            }
            io.barrier();
            assert!(
                !ev.try_iter().any(|e| matches!(e, Event::Failed { .. })),
                "{name}"
            );
            let p = io.paced();
            let asked = steps
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|s| matches!(s, Step::Started(..)))
                .count() as u64;
            match writeback {
                // One request a slice: four a fragment here.
                Writeback::Paced => {
                    assert_eq!(asked, 4 * fragments, "{name}");
                    assert_eq!(p.start.n, asked, "{name}");
                }
                // One a fragment, and nothing told to the card's steps.
                Writeback::Kernel => assert_eq!((p.start.n, asked), (fragments, 0), "{name}"),
            }
            let took = TAKES.as_micros() as u64;
            assert!(p.start.sum_us >= p.start.n * took, "{name}: {:?}", p.start);
            assert!(p.start.min_us >= took, "{name}: {:?}", p.start);
            let (write, _) = io.write_sync();
            assert_eq!(write.n, fragments, "{name}");
            let parts = p.slice.sum_us + p.start.sum_us + p.wait.sum_us;
            // The three are inside the write (100 µs for the rounding of each figure).
            assert!(
                write.sum_us + 100 >= parts,
                "{name}: {} of {parts}",
                write.sum_us
            );
            // And they are all of it: what is in none of them is far less than the
            // requests took. Before the fix it was at least as much.
            let rest = write.sum_us.saturating_sub(parts);
            assert!(rest < p.start.sum_us / 2, "{name}: {rest} µs in no figure");
            let detail = io.timing_json(true);
            assert_eq!(detail["writeback"]["start"]["n"], p.start.n, "{name}");
            assert!(detail["writeback"]["start"]["le_ms"].is_object(), "{name}");
            assert!(io.timing_json(false)["writeback"].get("start").is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
