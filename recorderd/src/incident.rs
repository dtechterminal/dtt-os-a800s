//! Incident hashing on the camera (API.md §9.3): per-fragment SHA-256 of a flagged clip,
//! catch-up hashing of what was written before the trigger, a journal that survives a power
//! cut, and the signed manifest.
//!
//! Who does what:
//! - The engine hashes nothing. A flagged clip hands each fragment to the card writer twice:
//!   the write, and behind it a hasher job that shares the fragment's bytes
//!   ([`Job::Fragment`]).
//! - The card writer passes a job on once the fragment is written: with the bytes while the
//!   hasher then holds no more than its budget ([`HELD_BYTES`]) or holds nothing else,
//!   without them otherwise, so a write never waits for a hash ([`Link::forward`]). It also
//!   owns the journals ([`Journals`]).
//! - The [`Hasher`] thread (nice 10) computes every digest. A fragment that came with its
//!   bytes is hashed from memory (`live`); what was on the card before the trigger, and a
//!   fragment that came without bytes, is read back (`catch_up`). The whole-file SHA-256 is
//!   one running state per file: fed from memory while it is level with the newest fragment,
//!   and otherwise brought up from the card in turns of [`SLICE_BYTES`] whenever no job
//!   waits. Reading back therefore never keeps fragments waiting in memory, and one fragment
//!   that missed the memory path costs its own read, not the rest of the clip's. The hasher
//!   keeps no file open between two turns.
//! - Every fragment hash becomes a line of `.h_<Camera>/<name>.manifest.partial` (JSON
//!   lines). The hasher sends the line to the card writer, which appends it only once the
//!   bytes it names are synced, with one `fdatasync` per journal per sync of a clip; with no
//!   clip open (after a stop) a line goes to the card when it comes. After a power cut,
//!   [`complete_pending`] finishes and signs the manifest at the next boot, re-hashing only
//!   what the journal does not have; `signed_at` then shows the delay.
//!
//! Three rules hold across the three threads:
//! - **Cancel.** After [`Hasher::cancel_file`] returns, no journal is made and no journal
//!   line and no manifest is written for that file by a job it covers. One lock
//!   ([`Cancelled`]) is checked right before every such write and held for it: by the hasher
//!   for each step that puts a manifest in place, by the card writer for a journal and its
//!   lines.
//! - **The card writer never waits for the hasher.** The hasher has that lock only for a
//!   rename or a removal ([`write_signed_gated`]: the signing, the temp files and every sync are
//!   outside it), and the card writer only takes it when it is free: a journal that is due
//!   while it is taken is made, and its lines appended, with the next flush
//!   ([`Journals::open`], [`Journals::flush`]). The one exception is a cancel (Not an event,
//!   a delete), which the card writer does in a task of its own: it waits out that rename.
//! - **A line never makes a journal.** Only [`create_journal`] creates the file; lines are
//!   appended to a file that exists. A journal that was removed (its manifest is signed, Not
//!   an event, a delete, a format) stays removed whatever line arrives late.
//!
//! The manifest is dtt-core's `dtt-incident-manifest-v1` with one additive field, `clock`: the
//! GPS time next to the camera clock at the trigger (S11). Unknown fields are ignored by
//! `dtt_core::incident::verify`, and the signature covers the exact bytes, so verifiers that do
//! not know `clock` still verify the manifest (tested).

use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dtt_core::encoding::hex;
use dtt_core::incident::{DeviceKey, Fragment, HASH_ALG, MANIFEST_FORMAT, Manifest, ManifestFile};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::hal::{CardStep, Clock, Storage};
use crate::mp4::write::Parts;
use crate::timefmt::rfc3339_us;
use crate::writer::{Io, Op};

/// GPS time beside the camera clock, taken at the trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClockInfo {
    /// Camera clock (UTC) at the moment of the comparison.
    pub camera_utc: String,
    /// Camera clock valid.
    pub camera_valid: bool,
    /// `time_source` of the camera clock.
    pub camera_source: String,
    /// GPS UTC from the last valid RMC, when one is recent (< 5 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gps_utc: Option<String>,
    /// Camera clock minus GPS time, milliseconds (positive: camera ahead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_minus_gps_ms: Option<i64>,
}

/// The manifest as recorderd writes it: core's fields, then `clock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestOut {
    /// dtt-core manifest.
    #[serde(flatten)]
    pub base: Manifest,
    /// Proposed additive field (see module docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<ClockInfo>,
}

/// Exact manifest bytes: one-space indented JSON and a final LF, as dtt-core writes them.
pub fn manifest_bytes(m: &ManifestOut) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut out,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    m.serialize(&mut ser).expect("manifest serialises");
    out.push(b'\n');
    out
}

/// First line of a journal: what the manifest says about the clip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalHeader {
    /// Journal version (1).
    pub v: u32,
    /// `camera_id`.
    pub camera_id: String,
    /// Device key id.
    pub device_key_id: String,
    /// Clip id.
    pub clip_id: String,
    /// `gsensor`/`parking`/`manual`/`marked`.
    pub reason: String,
    /// Media path relative to the SD root.
    pub path: String,
    /// Camera clock valid.
    pub time_valid: bool,
    /// Clip start (RFC 3339).
    pub started_at: String,
    /// Clock comparison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<ClockInfo>,
}

/// Journal path of a manifest path (`….manifest.json` → `….manifest.partial`).
pub fn journal_path(manifest_json: &Path) -> PathBuf {
    manifest_json.with_extension("partial")
}

fn json_line(value: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value).map_err(io::Error::other)?;
    line.push(b'\n');
    Ok(line)
}

/// Creates a journal with its header (synced), in place of an old one. The only place a
/// journal file is made.
pub fn create_journal(path: &Path, header: &JournalHeader) -> io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    f.write_all(&json_line(header)?)?;
    f.sync_data()
}

/// Appends lines to a journal that exists and syncs it once. It never creates the file: a
/// journal that was removed stays removed (`NotFound`).
fn append_lines(path: &Path, lines: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().append(true).open(path)?;
    f.write_all(lines)?;
    f.sync_data()
}

/// Reads a journal: the header and every complete fragment line (a partial last line from a
/// power cut is ignored).
pub fn read_journal(path: &Path) -> io::Result<(JournalHeader, Vec<Fragment>)> {
    let r = BufReader::new(File::open(path)?);
    let mut lines = r.lines();
    let header: JournalHeader =
        serde_json::from_str(&lines.next().ok_or(io::ErrorKind::UnexpectedEof)??)
            .map_err(io::Error::other)?;
    let mut frags = Vec::new();
    for l in lines {
        let Ok(l) = l else { break };
        if let Ok(f) = serde_json::from_str::<Fragment>(&l) {
            frags.push(f);
        }
    }
    Ok((header, frags))
}

fn fragment(
    i: u64,
    offset: u64,
    bytes_hash: String,
    length: u64,
    hashed: &str,
    at: &str,
) -> Fragment {
    Fragment {
        i,
        offset,
        length,
        sha256: bytes_hash,
        hashed: hashed.to_owned(),
        at: at.to_owned(),
    }
}

/// Media bytes the hasher may hold in memory while they wait to be hashed (the plan's RAM
/// budget). A fragment that would take it over is passed on without its bytes and read back
/// from the card; it is never left out.
///
/// One fragment goes along whatever its size when the hasher holds nothing: a front second
/// at its cap is larger than this from about 68 Mbit/s (`front_bitrate_mbps` goes to 80:
/// 10 MB), and would otherwise never be hashed from memory. So the most held is this
/// budget, or one fragment where a single one is larger ([`Link::forward`]).
pub const HELD_BYTES: u64 = 8 << 20;

/// What one turn of reading back takes from the card before the hasher looks at its queue
/// again.
pub const SLICE_BYTES: u64 = 1 << 20;

/// Bytes given to the fragment hash and then to the whole-file hash in one go: small enough
/// to still be in the cache for the second.
const CHUNK: usize = 16 * 1024;

/// Most cancelled files remembered ([`Cancelled`]); the oldest go first.
const CANCELLED_MAX: usize = 1024;

/// Most jobs remembered as signed ([`Cancelled::signed`]). One matters only until the card
/// writer has its `End`, which the hasher sends right after the manifest.
const SIGNED_MAX: usize = 64;

/// How long a whole-camera stop (a power-loss warning, powerd's shutdown) waits for the
/// hasher to finish the fragments it was handed with their bytes, so that their journal
/// lines are on the card when the stop returns. The hasher has had the stop's own card work
/// (the last syncs, the closes, the clean-stop mark) for them already, and holds at most
/// [`HELD_BYTES`]; a hasher that needs longer is not waited for, and what it sends later
/// goes to the card when it comes. Not measured on the camera.
pub const STOP_WAIT: Duration = Duration::from_millis(300);

/// How the hasher is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HasherConfig {
    /// Media bytes it may hold in memory ([`HELD_BYTES`]).
    pub held_bytes: u64,
    /// Tests: hash at most this many bytes a second, as a hasher short of CPU would.
    pub slow_bytes_per_s: Option<u64>,
    /// What a whole-camera stop waits for it at most ([`STOP_WAIT`]).
    pub stop_wait: Duration,
}

impl Default for HasherConfig {
    fn default() -> Self {
        Self {
            held_bytes: HELD_BYTES,
            slow_bytes_per_s: None,
            stop_wait: STOP_WAIT,
        }
    }
}

/// What the engine keeps of an open, flagged file: which hasher job it is and what its
/// manifest will say. The hashing itself is the hasher's.
#[derive(Debug, Clone)]
pub struct LiveHash {
    /// Hasher job id.
    pub job: u64,
    /// Journal path.
    pub journal: PathBuf,
    /// Manifest paths (json, sig).
    pub manifest: (PathBuf, PathBuf),
    /// Header.
    pub header: JournalHeader,
}

/// A fragment's bytes on their way to the hasher: the buffers of the write, shared, not
/// copied ([`Parts`]: the head, then every sample, hashed in that order, which is the order
/// they have in the file). They count against the hasher's budget from the moment the card
/// writer passes them on ([`Link::forward`]) until the hasher has hashed them.
pub struct FragmentBytes {
    data: Arc<Parts>,
    hold: Option<Hold>,
}

impl FragmentBytes {
    /// The buffers of a write.
    pub fn new(data: Arc<Parts>) -> Self {
        Self { data, hold: None }
    }
}

/// Bytes counted as held by the hasher, until dropped.
struct Hold {
    shared: Arc<Shared>,
    n: u64,
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.shared.stats.held.fetch_sub(self.n, Relaxed);
    }
}

/// Work for the hasher thread. The jobs of one file reach it in file order, each after the
/// card writer has done what was queued before it ([`crate::writer::Op::Hash`]).
pub enum Job {
    /// Start hashing `file` as job `id`. `spans` (index, offset, length) are on the card
    /// already and are read back; none for a file hashed from its first byte.
    Start {
        /// Job id.
        id: u64,
        /// Media file.
        file: PathBuf,
        /// The writer's id of the file while it is open (`None`: it is closed).
        clip: Option<u64>,
        /// Fragments to read back.
        spans: Vec<(u64, u64, u64)>,
    },
    /// One fragment, as it was written.
    Fragment {
        /// Job id.
        id: u64,
        /// The writer's id of the file (a fragment whose write failed is not passed on).
        clip: u64,
        /// Index in the file (0: the init segment).
        i: u64,
        /// Offset in the file.
        offset: u64,
        /// Length.
        len: u64,
        /// Its bytes; `None` once they did not fit beside what the hasher held (then it is
        /// read back).
        bytes: Option<FragmentBytes>,
        /// When it was cut (the record's `at`).
        at: String,
    },
    /// The file is closed: once everything is hashed, write and sign the manifest.
    Finish {
        /// Job id.
        id: u64,
        /// Journal (removed once the manifest is written).
        journal: PathBuf,
        /// Manifest paths (json, sig).
        manifest: (PathBuf, PathBuf),
        /// Header (boxed: it is most of the job's size).
        header: Box<JournalHeader>,
        /// Close time.
        closed_at: String,
    },
    /// Forget a job (Not an event); the card writer removes its files.
    Cancel(u64),
    /// The manifests of headers that name this key are signed with it from here on
    /// ([`Hasher::set_key`]).
    Key(Arc<DeviceKey>),
    /// Replies once every earlier job is done and nothing is left to read back.
    Barrier(mpsc::Sender<()>),
    /// Replies as soon as every earlier job is taken: each fragment that came with its bytes
    /// is hashed and its journal line sent. Nothing is read back for it.
    Reached(mpsc::Sender<()>),
    /// The hasher ends (its owner is gone).
    Stop,
}

/// Counters for status and tests.
#[derive(Debug, Default)]
pub struct HasherStats {
    /// Manifests signed.
    pub signed: AtomicU64,
    /// Bytes read back from the card.
    pub bytes_read: AtomicU64,
    /// Failures (logged).
    pub failed: AtomicU64,
    /// Fragments hashed from memory.
    pub live: AtomicU64,
    /// Fragments written while their file was hashed, but read back: they came without bytes.
    pub read_back: AtomicU64,
    /// Fragments written before the trigger, read back.
    pub catch_up: AtomicU64,
    /// Bytes of fragments hashed from memory.
    pub bytes_ram: AtomicU64,
    /// Of those, bytes that also went into the whole-file hash from memory.
    pub whole_ram: AtomicU64,
    /// Media bytes held now.
    pub held: AtomicU64,
    /// Most held at once.
    pub max_held: AtomicU64,
    /// Files being hashed now.
    pub files: AtomicU64,
    /// Journal lines on the card.
    pub journal_lines: AtomicU64,
    /// Journal appends, one `fdatasync` each.
    pub journal_syncs: AtomicU64,
    /// Journal lines not written: their job was over or cancelled, their journal was gone, or
    /// their bytes never reached the card.
    pub journal_dropped: AtomicU64,
}

impl HasherStats {
    /// JSON for status (`pipeline.hasher`). `live_share` is what the plan's pass criterion
    /// reads: of the fragments written while their file was hashed, the part hashed from
    /// memory (`null` before the first).
    pub fn json(&self, budget: u64) -> Value {
        let n = |a: &AtomicU64| a.load(Relaxed);
        let (live, read_back) = (n(&self.live), n(&self.read_back));
        let share = (live + read_back > 0).then(|| live as f64 / (live + read_back) as f64);
        json!({
            "fragments": {"live": live, "read_back": read_back, "catch_up": n(&self.catch_up)},
            "live_share": share,
            "held_bytes": n(&self.held),
            "max_held_bytes": n(&self.max_held),
            "budget_bytes": budget,
            "ram_bytes": n(&self.bytes_ram),
            "whole_ram_bytes": n(&self.whole_ram),
            "card_bytes": n(&self.bytes_read),
            "files": n(&self.files),
            "signed": n(&self.signed),
            "failed": n(&self.failed),
            "journal": {
                "lines": n(&self.journal_lines),
                "syncs": n(&self.journal_syncs),
                "dropped": n(&self.journal_dropped),
            },
        })
    }
}

/// Files whose hashing was cancelled (Not an event, a delete): `(media path, first job id not
/// covered)`. The lock around it is held while a covered write could happen, so after
/// [`Hasher::cancel_file`] returns no job it covers makes a journal or writes a journal line
/// or a manifest for that file: the hasher holds it for each rename that puts a manifest in
/// place (and for nothing slower), the card writer for a journal and its lines.
#[derive(Default)]
struct Cancelled {
    files: VecDeque<(PathBuf, u64)>,
    /// Jobs whose manifest is in place, noted under the lock that placed it. Their journal
    /// is not needed any more, and the card writer makes none for them: a journal that was
    /// still owed then ([`Journals::open`]) would otherwise be made after the hasher had
    /// removed it, and the next start would sign the clip again from it.
    signed: VecDeque<u64>,
}

impl Cancelled {
    fn covers(&self, file: &Path, job: u64) -> bool {
        self.files
            .iter()
            .any(|(p, before)| job < *before && p == file)
    }
}

/// What the hasher, the card writer and the engine share.
struct Shared {
    cancelled: Mutex<Cancelled>,
    stats: HasherStats,
    budget: u64,
    stop: AtomicBool,
}

impl Shared {
    fn new(budget: u64) -> Arc<Self> {
        Arc::new(Self {
            cancelled: Mutex::default(),
            stats: HasherStats::default(),
            budget,
            stop: AtomicBool::new(false),
        })
    }

    fn covers(&self, file: &Path, job: u64) -> bool {
        self.cancelled.lock().expect("cancelled").covers(file, job)
    }
}

/// The card writer's end of the hasher: its job queue, its budget and the cancel list.
#[derive(Clone)]
pub struct Link {
    jobs: mpsc::Sender<Job>,
    shared: Arc<Shared>,
}

/// A hasher's queue before the hasher runs: the card writer is made with the [`Link`], the
/// hasher with the writer's handle ([`Hasher::start`]).
pub fn link(cfg: HasherConfig) -> (Link, mpsc::Receiver<Job>) {
    let (jobs, rx) = mpsc::channel();
    let shared = Shared::new(cfg.held_bytes);
    (Link { jobs, shared }, rx)
}

impl Link {
    /// Passes a job on to the hasher. A fragment keeps its bytes only while the hasher then
    /// holds no more than its budget; past that they are let go here and the hasher reads the
    /// fragment back. A fragment that is larger than the budget by itself keeps them when
    /// the hasher holds nothing: it is the only thing held then, and without this no such
    /// fragment would ever be hashed from memory. Nothing waits: the card writer calls this
    /// between two writes.
    pub fn forward(&self, mut job: Job) {
        if let Job::Fragment { bytes, .. } = &mut job
            && let Some(b) = bytes
        {
            let st = &self.shared.stats;
            let n = b.data.held() as u64;
            // Only this thread adds; the hasher only takes away: a 0 read here stays 0.
            let held = st.held.load(Relaxed);
            if held != 0 && held + n > self.shared.budget {
                *bytes = None;
            } else {
                let now = st.held.fetch_add(n, Relaxed) + n;
                st.max_held.fetch_max(now, Relaxed);
                b.hold = Some(Hold {
                    shared: self.shared.clone(),
                    n,
                });
            }
        }
        let _ = self.jobs.send(job);
    }

    /// Stops all hashing of `file` by jobs with an id below `before_job` (later jobs, for a
    /// clip protected again, are unaffected). On return, no such job is writing a journal
    /// line or a manifest and none will: the caller can remove the journal and any manifest
    /// already written.
    ///
    /// It waits for the one who has the lock. For the card writer, whose own journal work is
    /// done then, that is a rename or a removal by the hasher; it calls this in a task that
    /// renames files itself. Any other thread can wait for as long as the card takes for the
    /// syncs of the journals: not one for the engine while it records.
    pub fn cancel_file(&self, file: &Path, before_job: u64) {
        let mut c = self.shared.cancelled.lock().expect("cancelled");
        c.files.push_back((file.to_owned(), before_job));
        if c.files.len() > CANCELLED_MAX {
            c.files.pop_front();
        }
    }
}

/// Journal work for the card writer ([`crate::writer::Op::Journal`]).
pub enum JournalOp {
    /// Create the journal of hasher job `job` with its header.
    Open {
        /// Hasher job id.
        job: u64,
        /// Journal path.
        path: PathBuf,
        /// Header.
        header: Box<JournalHeader>,
        /// The media file its lines name.
        media: PathBuf,
        /// The writer's id of that file while it is open (`None`: it is closed, all of it is
        /// on the card).
        clip: Option<u64>,
    },
    /// One fragment's line, from the hasher. `end` is where the fragment ends in the file.
    Line {
        /// Hasher job id.
        job: u64,
        /// Offset + length of the fragment.
        end: u64,
        /// The JSON line.
        line: Vec<u8>,
    },
    /// The job is over (its manifest is signed, it was cancelled or it failed): forget its
    /// journal. Lines that come after this are dropped.
    End {
        /// Hasher job id.
        job: u64,
    },
}

struct JournalEntry {
    path: PathBuf,
    media: PathBuf,
    /// The clip the lines name, while the writer has it open.
    clip: Option<u64>,
    /// Bytes of that clip that are on the card for certain (`u64::MAX`: all, it is closed).
    synced: u64,
    /// The header of a journal that is not on the card yet: the cancel lock was taken when
    /// its job began ([`Journals::open`]). The next flush makes the file.
    unmade: Option<Box<JournalHeader>>,
    /// Lines whose fragment is not synced yet: (end of the fragment, line).
    waiting: Vec<(u64, Vec<u8>)>,
    /// Lines that go to the card with the next sync, and how many they are.
    ready: Vec<u8>,
    ready_lines: u64,
}

impl JournalEntry {
    /// Creates the file with its header, if that is still to do. The caller holds the cancel
    /// lock and has checked the job against it.
    fn make(&mut self, storage: Option<&dyn Storage>) -> io::Result<()> {
        let Some(header) = self.unmade.take() else {
            return Ok(());
        };
        create_journal(&self.path, &header)?;
        if let Some(s) = storage {
            s.card_step(&CardStep::JournalCreated {
                journal: &self.path,
                media: &self.media,
                clip: self.clip,
            });
        }
        Ok(())
    }

    /// Lines kept in memory.
    fn pending(&self) -> u64 {
        self.ready_lines + self.waiting.len() as u64
    }
}

/// The Incident journals, as the card writer keeps them. A line is appended only once the
/// bytes it names are synced (so a line never names bytes a power cut lost), all the lines
/// that are due go in one append with one `fdatasync`, and no journal file stays open
/// between two appends (a format must be able to unmount the card). The cancel lock is only
/// ever taken when it is free: what it kept from being done is owed ([`Journals::owed`]) and
/// done by a later flush.
pub struct Journals {
    map: BTreeMap<u64, JournalEntry>,
    shared: Arc<Shared>,
    /// A journal to make or lines to append that a taken cancel lock put off.
    owed: bool,
}

impl Journals {
    /// The journals of a writer that passes jobs on over `link` (none: a writer without a
    /// hasher, which then gets no lines).
    pub fn new(link: Option<&Link>) -> Self {
        Self {
            map: BTreeMap::new(),
            shared: link.map_or_else(|| Shared::new(HELD_BYTES), |l| l.shared.clone()),
            owed: false,
        }
    }

    /// The journal of `job` with its header, unless the job is cancelled for that file.
    /// `synced`: how much of the media file is on the card for certain now.
    ///
    /// The file is made here if the cancel lock is free. If it is taken at this moment (the
    /// hasher puts a manifest in place, a file is cancelled), the journal is owed and the
    /// next flush makes it, before its first line: the card writer comes here between two
    /// writes of media and does not wait for that lock. The lines that come meanwhile are
    /// kept as for any journal. A job cancelled by then makes no journal.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &mut self,
        job: u64,
        path: PathBuf,
        header: Box<JournalHeader>,
        media: PathBuf,
        clip: Option<u64>,
        synced: u64,
        storage: Option<&dyn Storage>,
    ) -> io::Result<()> {
        // One entry per file: an older job's lines never reach the new journal.
        self.map.retain(|_, e| e.path != path);
        let mut e = JournalEntry {
            path,
            media,
            clip,
            synced,
            unmade: Some(header),
            waiting: Vec::new(),
            ready: Vec::new(),
            ready_lines: 0,
        };
        match self.shared.cancelled.try_lock() {
            // Under the lock, as every write for a hashed file: a job that was cancelled
            // before its journal was made makes none. (The engine lets the card's queue run
            // out before it cancels; this holds without that.)
            Ok(cancelled) => {
                if cancelled.covers(&e.media, job) {
                    return Ok(());
                }
                e.make(storage)?;
            }
            Err(_) => self.owed = true,
        }
        self.map.insert(job, e);
        Ok(())
    }

    /// Whether a taken cancel lock put something off: a journal to make, lines to append.
    /// The card writer flushes again at its next journal op and its next sync of a clip.
    pub fn owed(&self) -> bool {
        self.owed
    }

    /// A line from the hasher. Kept in memory until its fragment is synced and the next
    /// [`Journals::flush`].
    pub fn line(&mut self, job: u64, end: u64, line: Vec<u8>) {
        let dropped = &self.shared.stats.journal_dropped;
        match self.map.get_mut(&job) {
            Some(e) if end <= e.synced => {
                e.ready.extend_from_slice(&line);
                e.ready_lines += 1;
            }
            Some(e) if e.clip.is_some() => e.waiting.push((end, line)),
            // The job is over, or the clip failed before these bytes were synced.
            _ => {
                dropped.fetch_add(1, Relaxed);
            }
        }
    }

    /// The job is over: its journal is forgotten with the lines not yet written.
    pub fn end(&mut self, job: u64) {
        if let Some(e) = self.map.remove(&job) {
            let n = e.pending();
            self.shared.stats.journal_dropped.fetch_add(n, Relaxed);
        }
    }

    /// `len` bytes of `clip` are on the card: the lines up to there are due.
    pub fn synced(&mut self, clip: u64, len: u64) {
        for e in self.map.values_mut().filter(|e| e.clip == Some(clip)) {
            e.synced = e.synced.max(len);
            let synced = e.synced;
            let (ready, lines) = (&mut e.ready, &mut e.ready_lines);
            e.waiting.retain(|(end, line)| {
                let due = *end <= synced;
                if due {
                    ready.extend_from_slice(line);
                    *lines += 1;
                }
                !due
            });
        }
    }

    /// `clip` is no longer open. `ok`: its close synced all of it; otherwise it failed, and
    /// lines for bytes that were not synced are dropped.
    pub fn closed(&mut self, clip: u64, ok: bool) {
        if ok {
            self.synced(clip, u64::MAX);
        }
        for e in self.map.values_mut().filter(|e| e.clip == Some(clip)) {
            e.clip = None;
            let n = e.waiting.len() as u64;
            e.waiting.clear();
            self.shared.stats.journal_dropped.fetch_add(n, Relaxed);
        }
    }

    /// Forgets every journal (the card is about to be formatted).
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Makes the journals that are owed and appends the lines that are due, one append and
    /// one `fdatasync` per journal, and says what it did. A journal that is gone is
    /// forgotten without a word. The cancel lock is taken without waiting: while the hasher
    /// puts a manifest in place or a format cancels, everything stays for the next call
    /// ([`Journals::owed`]), so the card writer never waits for either.
    pub fn flush(&mut self, storage: Option<&dyn Storage>) -> Flushed {
        let mut done = Flushed::default();
        let due = |e: &JournalEntry| e.unmade.is_some() || !e.ready.is_empty();
        if !self.map.values().any(due) {
            self.owed = false;
            return done;
        }
        let Ok(cancelled) = self.shared.cancelled.try_lock() else {
            self.owed = true;
            return done;
        };
        self.owed = false;
        let st = &self.shared.stats;
        // Checked under the lock, held for the creates and the appends: after `cancel_file`
        // returns no journal of a covered job is made and no line of one is written.
        self.map.retain(|job, e| {
            // Nor is anything written for a job whose manifest is in place: its journal is
            // about to go, and one that was still owed is not made any more.
            let keep = !cancelled.covers(&e.media, *job) && !cancelled.signed.contains(job);
            if !keep {
                st.journal_dropped.fetch_add(e.pending(), Relaxed);
            }
            keep
        });
        let mut gone = Vec::new();
        for (job, e) in self.map.iter_mut().filter(|(_, e)| due(e)) {
            if e.unmade.is_some() {
                // Its job began while the lock was taken: made now, before its lines.
                if let Err(err) = e.make(storage) {
                    done.errors.push(format!("{}: {err}", e.path.display()));
                    st.journal_dropped.fetch_add(e.pending(), Relaxed);
                    gone.push(*job);
                    continue;
                }
                done.made += 1;
            }
            if e.ready.is_empty() {
                continue;
            }
            match append_lines(&e.path, &e.ready) {
                Ok(()) => {
                    done.appends += 1;
                    st.journal_lines.fetch_add(e.ready_lines, Relaxed);
                    st.journal_syncs.fetch_add(1, Relaxed);
                    if let Some(s) = storage {
                        s.card_step(&CardStep::JournalLines {
                            journal: &e.path,
                            media: &e.media,
                            clip: e.clip,
                            lines: &e.ready,
                        });
                    }
                    e.ready.clear();
                    e.ready_lines = 0;
                }
                Err(err) => {
                    // Removed since (its manifest is signed, Not an event, a delete): not
                    // made again. Anything else is a card error.
                    if err.kind() != io::ErrorKind::NotFound {
                        done.errors.push(format!("{}: {err}", e.path.display()));
                    }
                    st.journal_dropped.fetch_add(e.ready_lines, Relaxed);
                    gone.push(*job);
                }
            }
        }
        drop(cancelled);
        for job in gone {
            self.map.remove(&job);
        }
        done
    }

    /// [`Journals::flush`] for a barrier, whose caller waits for everything that is due: if
    /// the cancel lock is taken at that moment, the flush is tried again every millisecond
    /// for at most `wait`. The others have that lock for a rename or for one push to a list,
    /// so this is a moment; past `wait` the rest stays owed.
    pub fn flush_within(&mut self, storage: Option<&dyn Storage>, wait: Duration) -> Flushed {
        let end = Instant::now() + wait;
        loop {
            // A flush that found the lock taken did nothing: the last one is the result.
            let done = self.flush(storage);
            if !self.owed || Instant::now() >= end {
                return done;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// What a [`Journals::flush`] did.
#[derive(Debug, Default)]
pub struct Flushed {
    /// Journals made that were owed (one `fdatasync` each).
    pub made: u32,
    /// Journals appended to (one `fdatasync` each).
    pub appends: u32,
    /// Failures, as `path: error`.
    pub errors: Vec<String>,
}

/// One fragment of a file being hashed.
struct Span {
    i: u64,
    off: u64,
    len: u64,
    /// Its record, once hashed.
    rec: Option<Fragment>,
    /// Written while the file was hashed (not before the trigger).
    fresh: bool,
}

/// What a closed file's manifest needs.
struct Closing {
    journal: PathBuf,
    manifest: (PathBuf, PathBuf),
    header: Box<JournalHeader>,
    closed_at: String,
    since: Instant,
}

/// One file being hashed.
struct FileState {
    file: PathBuf,
    /// Every fragment known, in file order and without a gap from byte 0.
    spans: Vec<Span>,
    /// The whole-file hash of bytes `[0, whole_to)`.
    whole: Sha256,
    whole_to: u64,
    /// The first span `whole` has not finished (`spans.len()`: it is level with the file).
    cursor: usize,
    /// The fragment hash of `spans[cursor]` so far, when that span has no record yet.
    part: Option<Sha256>,
    /// Set once the file is closed.
    closing: Option<Closing>,
    /// Bytes the whole-file hash took from memory.
    whole_ram: u64,
}

impl FileState {
    fn new(file: PathBuf) -> Self {
        Self {
            file,
            spans: Vec::new(),
            whole: Sha256::new(),
            whole_to: 0,
            cursor: 0,
            part: None,
            closing: None,
            whole_ram: 0,
        }
    }

    fn end(&self) -> u64 {
        self.spans.last().map_or(0, |s| s.off + s.len)
    }

    /// Something to read back, or a manifest to write.
    fn has_work(&self) -> bool {
        self.cursor < self.spans.len() || self.closing.is_some()
    }
}

/// The hasher thread.
pub struct Hasher {
    link: Link,
}

impl Drop for Hasher {
    /// The thread holds a handle to the card writer and the writer one to its queue: it is
    /// told to end, so both go with their owner.
    fn drop(&mut self) {
        self.link.shared.stop.store(true, Relaxed);
        let _ = self.link.jobs.send(Job::Stop);
    }
}

fn read_range(f: &mut File, off: u64, len: u64, hashers: &mut [&mut Sha256]) -> io::Result<()> {
    f.seek(SeekFrom::Start(off))?;
    let mut left = len;
    let mut buf = vec![0u8; 256 * 1024];
    while left > 0 {
        let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        for h in hashers.iter_mut() {
            h.update(&buf[..n]);
        }
        left -= n as u64;
    }
    Ok(())
}

/// The steps of a manifest write that show on the card under a final name, in their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placing {
    /// The signature renamed into place.
    Signature,
    /// The manifest renamed into place: the clip is hashed from here on.
    Manifest,
    /// The journal removed.
    JournalGone,
}

/// Writes the signature, then the manifest (whose presence means "hashed"), then removes the
/// journal. Each file is written to a temp name, synced and renamed. Every step that shows on
/// the card under a final name goes through `gate`: the rename of the signature, the rename of
/// the manifest, the removal of the journal, in that order and each synced before the next.
/// `gate` is told which step it is and runs it, or answers `Ok(false)`: not any more (the job
/// was cancelled). Then nothing further is put in place, the temp file of that step is
/// removed, and this returns `Ok(false)`.
///
/// Everything slow is outside the gate: the manifest's bytes, the Ed25519 signature, both
/// temp files with their `fsync`, and the syncs of the directory. The hasher's gate is the
/// cancel lock, which the card writer also takes, for the journals and for a cancel: the
/// cancel waits for a rename at most.
fn write_signed_gated(
    manifest: &ManifestOut,
    key: &DeviceKey,
    paths: &(PathBuf, PathBuf),
    journal: Option<&Path>,
    mut gate: impl FnMut(Placing, &mut dyn FnMut() -> io::Result<()>) -> io::Result<bool>,
) -> io::Result<bool> {
    let bytes = manifest_bytes(manifest);
    let sig = key.sign(&bytes);
    for (what, path, data) in [
        (Placing::Signature, &paths.1, &sig[..]),
        (Placing::Manifest, &paths.0, &bytes[..]),
    ] {
        let tmp = crate::sys::write_temp(path, data)?;
        let placed = gate(what, &mut || crate::sys::rename(&tmp, path));
        if !matches!(placed, Ok(true)) {
            let _ = std::fs::remove_file(&tmp);
        }
        if !placed? {
            return Ok(false);
        }
        match crate::sys::sync_renamed(&tmp, path) {
            // Removed by the one who cancelled, right behind the gate: the next step asks.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            r => r?,
        }
    }
    if let Some(j) = journal {
        let mut remove = || {
            let _ = std::fs::remove_file(j);
            #[cfg(debug_assertions)]
            crate::sys::trace::note(crate::sys::trace::FsOp::Removed(j.to_owned()));
            Ok(())
        };
        // A job cancelled since leaves it alone: it may be the journal of the next job for
        // this file by now, and the one who cancelled removes what is there.
        if !gate(Placing::JournalGone, &mut remove)? {
            return Ok(false);
        }
    }
    if let Some(d) = paths.0.parent() {
        crate::sys::sync_dir(d);
    }
    Ok(true)
}

/// Builds the manifest from fragment records sorted by index.
pub fn build_manifest(
    header: &JournalHeader,
    mut fragments: Vec<Fragment>,
    size: u64,
    whole: String,
    closed_at: &str,
    signed_at: &str,
) -> ManifestOut {
    fragments.sort_by_key(|f| f.i);
    ManifestOut {
        base: Manifest {
            format: MANIFEST_FORMAT.to_owned(),
            camera_id: header.camera_id.clone(),
            device_key_id: header.device_key_id.clone(),
            clip_id: header.clip_id.clone(),
            reason: header.reason.clone(),
            file: ManifestFile {
                path: header.path.clone(),
                size_bytes: size,
                sha256: whole,
            },
            hash_alg: HASH_ALG.to_owned(),
            time_valid: header.time_valid,
            started_at: header.started_at.clone(),
            closed_at: closed_at.to_owned(),
            fragments,
            signed_at: signed_at.to_owned(),
        },
        clock: header.clock.clone(),
    }
}

impl Hasher {
    /// Starts the thread on the queue of `link` ([`link`]). `io` is the card writer made
    /// with that link: the journal lines go to it.
    pub fn start(
        link: Link,
        jobs: mpsc::Receiver<Job>,
        io: Io,
        key: Arc<DeviceKey>,
        clock: Arc<dyn Clock>,
        cfg: HasherConfig,
    ) -> Self {
        let run = HasherThread {
            files: BTreeMap::new(),
            keys: vec![key],
            clock,
            shared: link.shared.clone(),
            io,
            buf: vec![0u8; 256 * 1024],
            slow: cfg.slow_bytes_per_s,
        };
        thread::Builder::new()
            .name("hasher".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                crate::sys::set_io_priority(crate::sys::IoPriority::BestEffortLow);
                // SHA-256 of a 4K clip in software, twice over (each fragment and the whole
                // file): below the engine, the writer and the feeds for the CPU too.
                crate::sys::set_thread_nice(10);
                run.run(&jobs);
            })
            .expect("spawn hasher");
        Self { link }
    }

    /// [`Link::cancel_file`].
    pub fn cancel_file(&self, file: &Path, before_job: u64) {
        self.link.cancel_file(file, before_job);
    }

    /// Another device key (camweb made a new one at a factory reset). Each manifest is signed
    /// with the key its header names: one begun before this is finished with the key before.
    pub fn set_key(&self, key: Arc<DeviceKey>) {
        self.send(Job::Key(key));
    }

    /// Queues a job at once, past the card writer (a cancel).
    pub fn send(&self, job: Job) {
        let _ = self.link.jobs.send(job);
    }

    /// Waits until every job queued so far is done and nothing is left to read back.
    pub fn barrier(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Job::Barrier(tx));
        let _ = rx.recv();
    }

    /// Waits, for at most `limit`, until the hasher has taken every job queued so far: each
    /// fragment that came with its bytes is hashed and its journal line is on its way to
    /// the card writer. Reading back and manifests are not waited for. Whether it got there
    /// in time.
    pub fn caught_up_within(&self, limit: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        self.send(Job::Reached(tx));
        rx.recv_timeout(limit).is_ok()
    }

    /// Counters.
    pub fn stats(&self) -> &HasherStats {
        &self.link.shared.stats
    }

    /// JSON for status (`pipeline.hasher`).
    pub fn status(&self) -> Value {
        self.link.shared.stats.json(self.link.shared.budget)
    }
}

/// Holds the thread to `slow` bytes a second (tests).
fn pace(slow: Option<u64>, stop: &AtomicBool, n: usize) {
    let Some(rate) = slow.filter(|r| *r > 0) else {
        return;
    };
    let mut left = Duration::from_secs_f64(n as f64 / rate as f64);
    while !left.is_zero() && !stop.load(Relaxed) {
        let step = left.min(Duration::from_millis(20));
        thread::sleep(step);
        left -= step;
    }
}

struct HasherThread {
    files: BTreeMap<u64, FileState>,
    /// The device keys of this run, the newest last.
    keys: Vec<Arc<DeviceKey>>,
    clock: Arc<dyn Clock>,
    shared: Arc<Shared>,
    io: Io,
    buf: Vec<u8>,
    slow: Option<u64>,
}

impl HasherThread {
    fn run(mut self, jobs: &mpsc::Receiver<Job>) {
        while !self.shared.stop.load(Relaxed) {
            // Jobs first: a fragment that waits here holds memory. Reading back takes the
            // time between them, a turn at a time.
            let job = if self.files.values().any(FileState::has_work) {
                match jobs.try_recv() {
                    Ok(j) => Some(j),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            } else {
                match jobs.recv() {
                    Ok(j) => Some(j),
                    Err(_) => break,
                }
            };
            match job {
                Some(Job::Stop) => break,
                Some(Job::Barrier(tx)) => {
                    // Every turn there is: all the read-back and every manifest that is due.
                    loop {
                        if self.shared.stop.load(Relaxed) || !self.turn() {
                            break;
                        }
                    }
                    let _ = tx.send(());
                }
                Some(Job::Reached(tx)) => {
                    let _ = tx.send(());
                }
                Some(job) => self.job(job),
                None => {
                    self.turn();
                }
            }
        }
    }

    fn now(&self) -> String {
        rfc3339_us(self.clock.utc_us_at(self.clock.mono_us()))
    }

    /// Sends a record's journal line to the card writer.
    fn line(&self, job: u64, rec: &Fragment) {
        if let Ok(line) = json_line(rec) {
            let end = rec.offset + rec.length;
            let _ = self
                .io
                .submit(Op::Journal(JournalOp::Line { job, end, line }));
        }
    }

    /// The job is over here: the card writer forgets its journal.
    fn gone(&mut self, job: u64) {
        self.files.remove(&job);
        self.shared
            .stats
            .files
            .store(self.files.len() as u64, Relaxed);
        let _ = self.io.submit(Op::Journal(JournalOp::End { job }));
    }

    /// A job failed: counted and logged. Its journal stays on the card, so the next start
    /// completes the manifest ([`complete_pending`]).
    fn fail(&mut self, job: u64, file: &Path, e: &io::Error) {
        self.shared.stats.failed.fetch_add(1, Relaxed);
        eprintln!("recorderd: hasher: {}: {e}", file.display());
        self.gone(job);
    }

    fn job(&mut self, job: Job) {
        match job {
            Job::Start {
                id, file, spans, ..
            } => {
                let mut st = FileState::new(file);
                for (i, off, len) in spans {
                    if off != st.end() {
                        let e = io::Error::other("catch-up spans not contiguous");
                        return self.fail(id, &st.file, &e);
                    }
                    st.spans.push(Span {
                        i,
                        off,
                        len,
                        rec: None,
                        fresh: false,
                    });
                }
                self.files.insert(id, st);
                self.shared
                    .stats
                    .files
                    .store(self.files.len() as u64, Relaxed);
            }
            Job::Fragment {
                id,
                i,
                offset,
                len,
                bytes,
                at,
                ..
            } => self.fragment(id, i, offset, len, bytes, &at),
            Job::Finish {
                id,
                journal,
                manifest,
                header,
                closed_at,
            } => {
                // No state: the job was cancelled, or it failed (then the journal completes
                // it at the next start).
                if let Some(st) = self.files.get_mut(&id) {
                    st.closing = Some(Closing {
                        journal,
                        manifest,
                        header,
                        closed_at,
                        since: Instant::now(),
                    });
                }
            }
            Job::Cancel(id) => self.gone(id),
            Job::Key(key) => self.keys.push(key),
            Job::Barrier(_) | Job::Reached(_) | Job::Stop => {}
        }
    }

    /// One fragment as it was written: hashed from memory if it came with its bytes, and
    /// into the whole-file hash too while that is level with the file. Without bytes it is
    /// only noted, and read back in a later turn.
    fn fragment(
        &mut self,
        id: u64,
        i: u64,
        offset: u64,
        len: u64,
        bytes: Option<FragmentBytes>,
        at: &str,
    ) {
        // No state: cancelled or failed; the bytes are let go.
        let Some(st) = self.files.get_mut(&id) else {
            return;
        };
        if self.shared.covers(&st.file, id) {
            return self.gone(id);
        }
        if offset != st.end() || bytes.as_ref().is_some_and(|b| b.data.len() as u64 != len) {
            let (file, e) = (st.file.clone(), io::Error::other("fragment out of place"));
            return self.fail(id, &file, &e);
        }
        let mut span = Span {
            i,
            off: offset,
            len,
            rec: None,
            fresh: true,
        };
        let mut rec = None;
        let mut leveled = false;
        if let Some(b) = bytes {
            let stats = &self.shared.stats;
            let level = st.whole_to == offset;
            let mut h = Sha256::new();
            // In file order: the buffers as the write handed them to the kernel.
            for c in b.data.iter().flat_map(|part| part.chunks(CHUNK)) {
                h.update(c);
                if level {
                    st.whole.update(c);
                }
                pace(self.slow, &self.shared.stop, c.len());
            }
            stats.live.fetch_add(1, Relaxed);
            stats.bytes_ram.fetch_add(len, Relaxed);
            if level {
                st.whole_to = offset + len;
                st.whole_ram += len;
                stats.whole_ram.fetch_add(len, Relaxed);
                leveled = true;
            }
            let r = fragment(i, offset, hex(&h.finalize()), len, "live", at);
            span.rec = Some(r.clone());
            rec = Some(r);
            // `b` goes here: the bytes are let go, and the budget with them.
        }
        st.spans.push(span);
        if leveled {
            st.cursor = st.spans.len();
        }
        if let Some(r) = rec {
            self.line(id, &r);
        }
    }

    /// One turn of reading back, for the file that is closed first (its manifest waits for
    /// it), then the oldest. False if nothing was left to do.
    fn turn(&mut self) -> bool {
        let next = self
            .files
            .iter()
            .filter(|(_, s)| s.has_work())
            .min_by_key(|(id, s)| (s.closing.is_none(), **id))
            .map(|(id, _)| *id);
        let Some(id) = next else {
            return false;
        };
        let mut st = self.files.remove(&id).expect("file");
        if self.shared.covers(&st.file, id) {
            self.gone(id);
            return true;
        }
        match self.advance(id, &mut st) {
            Ok(true) => self.gone(id),
            Ok(false) => {
                self.files.insert(id, st);
            }
            Err(e) => self.fail(id, &st.file, &e),
        }
        true
    }

    /// Reads up to [`SLICE_BYTES`] of `st` back from the card into its whole-file hash, and
    /// into the fragment hash of every span that has no record yet. Once everything is
    /// hashed and the file is closed, writes and signs the manifest: true then.
    fn advance(&mut self, id: u64, st: &mut FileState) -> io::Result<bool> {
        let stats = &self.shared.stats;
        if st.cursor < st.spans.len() {
            // Opened for this turn only: nothing of the hasher's stays open on the card.
            let mut f = File::open(&st.file)?;
            f.seek(SeekFrom::Start(st.whole_to))?;
            let mut left = SLICE_BYTES;
            while left > 0 && st.cursor < st.spans.len() {
                let sp = &mut st.spans[st.cursor];
                let end = sp.off + sp.len;
                if st.whole_to < end {
                    let want = (end - st.whole_to).min(left).min(self.buf.len() as u64);
                    let n = f.read(&mut self.buf[..want as usize])?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    let part = match sp.rec {
                        Some(_) => None,
                        None => Some(st.part.get_or_insert_with(Sha256::new)),
                    };
                    match part {
                        Some(p) => {
                            for c in self.buf[..n].chunks(CHUNK) {
                                p.update(c);
                                st.whole.update(c);
                            }
                        }
                        None => st.whole.update(&self.buf[..n]),
                    }
                    st.whole_to += n as u64;
                    left -= n as u64;
                    stats.bytes_read.fetch_add(n as u64, Relaxed);
                    pace(self.slow, &self.shared.stop, n);
                }
                if st.whole_to == end {
                    if sp.rec.is_none() {
                        let h = st.part.take().unwrap_or_default();
                        let at = rfc3339_us(self.clock.utc_us_at(self.clock.mono_us()));
                        let rec =
                            fragment(sp.i, sp.off, hex(&h.finalize()), sp.len, "catch_up", &at);
                        let n = if sp.fresh {
                            &stats.read_back
                        } else {
                            &stats.catch_up
                        };
                        n.fetch_add(1, Relaxed);
                        if let Ok(line) = json_line(&rec) {
                            let _ =
                                self.io
                                    .submit(Op::Journal(JournalOp::Line { job: id, end, line }));
                        }
                        sp.rec = Some(rec);
                    }
                    st.cursor += 1;
                }
            }
        }
        if st.cursor < st.spans.len() || st.closing.is_none() {
            return Ok(false);
        }
        // Everything known is hashed and the file is closed.
        let size = std::fs::metadata(&st.file)?.len();
        if st.whole_to > size {
            return Err(io::Error::other("the file is shorter than what was hashed"));
        }
        if st.whole_to < size {
            // Bytes no fragment job named (a write that failed part-way): one more span, so
            // that the manifest covers the file as it is.
            st.spans.push(Span {
                i: st.spans.len() as u64,
                off: st.whole_to,
                len: size - st.whole_to,
                rec: None,
                fresh: true,
            });
            return Ok(false);
        }
        let c = st.closing.take().expect("closing");
        let (mut live, mut read_back, mut catch_up) = (0u32, 0u32, 0u32);
        let mut records = Vec::with_capacity(st.spans.len());
        for s in st.spans.drain(..) {
            let rec = s.rec.expect("hashed");
            match (rec.hashed.as_str(), s.fresh) {
                ("live", _) => live += 1,
                (_, true) => read_back += 1,
                (_, false) => catch_up += 1,
            }
            records.push(rec);
        }
        let whole = hex(&std::mem::take(&mut st.whole).finalize());
        let m = build_manifest(&c.header, records, size, whole, &c.closed_at, &self.now());
        // The cancel lock is checked right before each step that shows on the card (the
        // signature and the manifest renamed into place, the journal removed) and held for
        // that step only: after `cancel_file` returns nothing of a covered job is put in
        // place. The signing, the temp files and the syncs happen without it, so the card
        // writer's journals and its cancels never wait for them.
        let key = self
            .keys
            .iter()
            .find(|k| k.key_id() == c.header.device_key_id)
            .ok_or_else(|| io::Error::other("its header names another device key"))?;
        let (cancelled, file) = (&self.shared.cancelled, &st.file);
        let gate = |what: Placing, step: &mut dyn FnMut() -> io::Result<()>| {
            let mut guard = cancelled.lock().expect("cancelled");
            if guard.covers(file, id) {
                return Ok(false);
            }
            step()?;
            if what == Placing::Manifest {
                // Under the lock that placed it: the card writer makes no journal for this
                // job from here on (one may still be owed).
                guard.signed.push_back(id);
                if guard.signed.len() > SIGNED_MAX {
                    guard.signed.pop_front();
                }
            }
            Ok(true)
        };
        let placed = write_signed_gated(&m, key, &c.manifest, Some(&c.journal), gate)?;
        if !placed {
            // Cancelled meanwhile: the one who cancelled removes what was put in place.
            return Ok(true);
        }
        stats.signed.fetch_add(1, Relaxed);
        eprintln!(
            "recorderd: manifest {}: {} fragments ({live} from memory, {read_back} read back, {catch_up} catch-up), {:.1} MB, whole-file hash {} % from memory, signed {:.1} s after the close",
            c.header.path,
            live + read_back + catch_up,
            size as f64 / 1e6,
            (st.whole_ram * 100).checked_div(size).unwrap_or(0),
            c.since.elapsed().as_secs_f64(),
        );
        Ok(true)
    }
}

/// Boot-time completion of manifests whose clips were flagged when power was lost: for each
/// journal under `<Category>/.h_<Camera>/`, re-scan the (already recovered) clip, reuse each
/// journal hash whose offset and length match a complete fragment, hash the rest from the card
/// (`catch_up`), and sign. Returns the media paths completed.
pub fn complete_pending(
    sd_root: &Path,
    key: &DeviceKey,
    clock: &dyn Clock,
) -> io::Result<Vec<String>> {
    complete_pending_in(sd_root, key, clock, None)
}

/// [`complete_pending`] limited to the journals named in `only` (paths relative to the card
/// root), when given: the background start-up pass completes the journals a cut left, never one
/// the running recorder's hasher is writing (README "Card recovery").
///
/// Each journal is for itself: an error is logged, that journal stays for the next start, and
/// the pass goes on.
pub fn complete_pending_in(
    sd_root: &Path,
    key: &DeviceKey,
    clock: &dyn Clock,
    only: Option<&std::collections::HashSet<String>>,
) -> io::Result<Vec<String>> {
    let mut done = Vec::new();
    for cat in dtt_core::media::Category::ALL {
        for cam in [
            dtt_core::media::Camera::Front,
            dtt_core::media::Camera::Rear,
        ] {
            let folder = |kind| {
                format!(
                    "{}/{}",
                    cat.folder(),
                    dtt_core::media::camera_folder(kind, cam)
                )
            };
            let hashes = folder(dtt_core::media::FolderKind::Hashes);
            let clips = folder(dtt_core::media::FolderKind::Recording);
            let Ok(rd) = std::fs::read_dir(sd_root.join(&hashes)) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Some(clip) = name.strip_suffix(".manifest.partial") else {
                    continue;
                };
                let rel = format!("{hashes}/{name}");
                if only.is_some_and(|o| !o.contains(&rel)) {
                    continue;
                }
                let clip = format!("{clips}/{clip}");
                match complete_one(sd_root, key, clock, &sd_root.join(&rel), &clip) {
                    Ok(true) => done.push(clip),
                    Ok(false) => {}
                    Err(e) => eprintln!("recorderd: manifest {clip}: {e}; its journal stays"),
                }
            }
        }
    }
    Ok(done)
}

/// Completes the journal at `path`, which by its own name is that of the clip `clip`. Whether
/// a manifest was signed.
///
/// The journal goes with the clip: only when it has no readable header, or when there is no
/// clip (any more). One that names another clip, or another camera's key, is not ours to sign
/// and is left where it is, and so is one whose clip another recorder wrote.
fn complete_one(
    sd_root: &Path,
    key: &DeviceKey,
    clock: &dyn Clock,
    path: &Path,
    clip: &str,
) -> io::Result<bool> {
    use crate::recovery::{FileOutcome, is_clip_path, recover_tail};
    let gone = || {
        let _ = std::fs::remove_file(path);
        Ok(false)
    };
    let (header, journal) = match read_journal(path) {
        Ok(j) => j,
        // No line, or not a header. An error of the card has a number.
        Err(e) if e.raw_os_error().is_none() => return gone(),
        Err(e) => return Err(e),
    };
    if header.path != clip || !is_clip_path(clip) || header.device_key_id != key.key_id() {
        eprintln!(
            "recorderd: {}: not a journal of this camera, left alone",
            path.display()
        );
        return Ok(false);
    }
    let media = sd_root.join(clip);
    // The clip has to end where its last whole fragment does, or its size would not be the
    // manifest's: a second cut can leave one behind that the repair did not look at.
    let layout = match recover_tail(&media) {
        Ok((_, Some(l))) => l,
        Ok((FileOutcome::Deleted, _)) => return gone(),
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return gone(),
        Err(e) => return Err(e),
    };
    let mut f = File::open(&media)?;
    let mut spans = vec![(0u64, layout.init_len)];
    spans.extend(layout.fragments.iter().map(|s| (s.offset, s.len)));
    let mut whole = Sha256::new();
    let mut records = Vec::new();
    let now = rfc3339_us(clock.utc_us_at(clock.mono_us()));
    for (i, (off, len)) in spans.iter().enumerate() {
        let mut h = Sha256::new();
        read_range(&mut f, *off, *len, &mut [&mut h, &mut whole])?;
        let disk = hex(&h.finalize());
        let rec = match journal
            .iter()
            .find(|r| r.offset == *off && r.length == *len)
        {
            // Keep what was recorded when written, even if the card now differs:
            // verification then points at the damaged fragment.
            Some(r) => Fragment {
                i: i as u64,
                ..r.clone()
            },
            None => fragment(i as u64, *off, disk, *len, "catch_up", &now),
        };
        records.push(rec);
    }
    let closed_at = journal
        .iter()
        .map(|r| r.at.clone())
        .max()
        .unwrap_or_else(|| now.clone());
    let m = build_manifest(
        &header,
        records,
        layout.valid_len,
        hex(&whole.finalize()),
        &closed_at,
        &now,
    );
    let paths = (path.with_extension("json"), path.with_extension("sig"));
    // The clip may have been deleted, or marked Not an event, while it was read: that takes
    // the journal and the clip away, and no manifest is put behind them.
    let placed = write_signed_gated(&m, key, &paths, Some(path), |what, step| {
        if what != Placing::JournalGone && !(path.exists() && media.exists()) {
            return Ok(false);
        }
        step().map(|()| true)
    })?;
    if !placed {
        let _ = std::fs::remove_file(&paths.1);
    }
    Ok(placed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "recorderd-incident-{tag}-{}",
            dtt_core::encoding::random_id()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn header(name: &str) -> JournalHeader {
        JournalHeader {
            v: 1,
            camera_id: "0123456789abcdef".into(),
            device_key_id: "k".into(),
            clip_id: "Event/EV20261218-090000-000001".into(),
            reason: "gsensor".into(),
            path: format!("Event/Front/{name}"),
            time_valid: true,
            started_at: "2026-12-18T09:00:00.000000Z".into(),
            clock: None,
        }
    }

    /// A journal for a closed file `name` in `dir`: the journals, the lock's owner, the media
    /// and the journal path.
    fn rig(dir: &Path, name: &str) -> (Journals, Link, PathBuf, PathBuf) {
        let (media, path) = (dir.join(name), dir.join(format!("{name}.manifest.partial")));
        std::fs::write(&media, [7u8; 64]).unwrap();
        let (link, _jobs) = link(HasherConfig::default());
        (Journals::new(Some(&link)), link, media, path)
    }

    const NAME: &str = "EV20261218-090000-000001F.mp4";

    /// The card writer makes a journal between two writes of media. While the hasher puts a
    /// manifest in place, or a file is cancelled, the cancel lock is taken: the writer does
    /// not wait for it. The journal is owed, its lines are kept, and the first flush that
    /// finds the lock free makes the file and appends them.
    #[test]
    fn the_card_writer_does_not_wait_for_the_cancel_lock_to_make_a_journal() {
        let dir = tmp("open");
        let (mut journals, link, media, path) = rig(&dir, NAME);
        let held = link.shared.cancelled.lock().unwrap();
        let (tx, rx) = mpsc::channel();
        let (p, m, h) = (path.clone(), media.clone(), Box::new(header(NAME)));
        let t = thread::spawn(move || {
            let made = journals.open(1, p, h, m, None, u64::MAX, None);
            let _ = tx.send(());
            (journals, made)
        });
        let came_back = rx.recv_timeout(Duration::from_secs(2)).is_ok();
        if !came_back {
            // Let the thread end before the test fails.
            drop(held);
            t.join().unwrap().1.unwrap();
            panic!("the card writer waited for the cancel lock");
        }
        let (mut journals, made) = t.join().unwrap();
        made.unwrap();
        assert!(!path.exists(), "made without the lock");
        assert!(journals.owed());
        // A line comes, and a sync of a clip: still taken, nothing written, nothing lost.
        journals.line(1, 64, b"{\"i\":0}\n".to_vec());
        let done = journals.flush(None);
        assert_eq!((done.made, done.appends), (0, 0));
        assert!(!path.exists() && journals.owed());
        drop(held);
        let done = journals.flush(None);
        assert_eq!((done.made, done.appends), (1, 1), "{:?}", done.errors);
        assert!(!journals.owed());
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].contains("\"clip_id\""), "the header first: {text}");
        assert_eq!(lines[1], "{\"i\":0}");
        assert_eq!(link.shared.stats.journal_lines.load(Relaxed), 1);
        assert_eq!(link.shared.stats.journal_dropped.load(Relaxed), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cancel rule for a journal that was owed: a job cancelled before the lock was free
    /// makes none, and its lines are dropped.
    #[test]
    fn a_journal_that_was_owed_is_not_made_once_its_job_is_cancelled() {
        let dir = tmp("open-cancel");
        let (mut journals, link, media, path) = rig(&dir, NAME);
        let mut held = link.shared.cancelled.lock().unwrap();
        journals
            .open(
                1,
                path.clone(),
                Box::new(header(NAME)),
                media.clone(),
                None,
                u64::MAX,
                None,
            )
            .unwrap();
        journals.line(1, 64, b"{\"i\":0}\n".to_vec());
        // What `cancel_file` does, by the one who has the lock.
        held.files.push_back((media.clone(), 2));
        drop(held);
        let done = journals.flush(None);
        assert_eq!((done.made, done.appends), (0, 0));
        assert!(done.errors.is_empty(), "{:?}", done.errors);
        assert!(!path.exists(), "a journal after the cancel");
        assert_eq!(link.shared.stats.journal_dropped.load(Relaxed), 1);
        // A later line of that job finds nothing.
        journals.line(1, 64, b"{\"i\":1}\n".to_vec());
        journals.flush(None);
        assert!(!path.exists());
        // The next job for the file is not covered.
        journals
            .open(
                2,
                path.clone(),
                Box::new(header(NAME)),
                media,
                None,
                u64::MAX,
                None,
            )
            .unwrap();
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A journal that is still owed when its job's manifest is put in place is not made any
    /// more: the hasher removes the journal right after, and one made behind that would have
    /// the next start sign the clip again. The hasher notes the job under the lock that
    /// places the manifest; the card writer reads that under the same lock.
    #[test]
    fn a_journal_that_was_owed_is_not_made_once_its_manifest_is_in_place() {
        let dir = tmp("open-signed");
        let (mut journals, link, media, path) = rig(&dir, NAME);
        let mut held = link.shared.cancelled.lock().unwrap();
        journals
            .open(
                1,
                path.clone(),
                Box::new(header(NAME)),
                media,
                None,
                u64::MAX,
                None,
            )
            .unwrap();
        journals.line(1, 64, b"{\"i\":0}\n".to_vec());
        assert!(journals.owed());
        // What the hasher's gate does when it has renamed the manifest into place.
        held.signed.push_back(1);
        drop(held);
        let done = journals.flush(None);
        assert_eq!((done.made, done.appends), (0, 0));
        assert!(done.errors.is_empty(), "{:?}", done.errors);
        assert!(!path.exists(), "a journal behind its manifest");
        assert!(!journals.owed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A barrier's flush: the lock is taken at that moment and let go a little later. The
    /// flush is tried again and writes; with the lock taken for longer than it may wait, it
    /// gives up after that time and the lines stay owed.
    #[test]
    fn a_barrier_s_flush_tries_again_while_the_cancel_lock_is_taken() {
        let dir = tmp("flush-within");
        let (mut journals, link, media, path) = rig(&dir, NAME);
        journals
            .open(
                1,
                path.clone(),
                Box::new(header(NAME)),
                media,
                None,
                u64::MAX,
                None,
            )
            .unwrap();
        journals.line(1, 64, b"{\"i\":0}\n".to_vec());
        let lines = |p: &Path| std::fs::read_to_string(p).unwrap().lines().count();
        let hold = |ms: u64| {
            let (l, (tx, rx)) = (link.clone(), mpsc::channel());
            let t = thread::spawn(move || {
                let _held = l.shared.cancelled.lock().unwrap();
                tx.send(()).unwrap();
                thread::sleep(Duration::from_millis(ms));
            });
            rx.recv().unwrap();
            t
        };
        let holder = hold(30);
        let t = Instant::now();
        let done = journals.flush_within(None, Duration::from_secs(20));
        assert_eq!(done.appends, 1, "{:?}", done.errors);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(!journals.owed());
        assert_eq!(lines(&path), 2);
        holder.join().unwrap();

        journals.line(1, 64, b"{\"i\":1}\n".to_vec());
        let holder = hold(400);
        let t = Instant::now();
        let done = journals.flush_within(None, Duration::from_millis(40));
        let took = t.elapsed();
        assert_eq!(done.appends, 0);
        assert!(took >= Duration::from_millis(40), "{took:?}");
        assert!(journals.owed());
        assert_eq!(lines(&path), 2, "written without the lock");
        holder.join().unwrap();
        assert_eq!(journals.flush(None).appends, 1);
        assert_eq!(lines(&path), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// The hasher has the cancel lock only for the steps that show on the card: when the
    /// gate is asked, the temp file of that step is already written and synced, and the
    /// signing is done. A gate that says no (the job was cancelled) ends it there: nothing
    /// further is put in place, no temp file is left, and the journal is left alone.
    #[test]
    fn a_manifest_is_staged_outside_its_gate_and_only_placed_through_it() {
        let dir = tmp("gate");
        let key = DeviceKey::generate();
        let media = [9u8; 300];
        let digest = |b: &[u8]| hex(&Sha256::digest(b));
        let records = vec![
            fragment(0, 0, digest(&media[..100]), 100, "live", "t0"),
            fragment(1, 100, digest(&media[100..]), 200, "live", "t1"),
        ];
        let head = JournalHeader {
            device_key_id: key.key_id(),
            ..header(NAME)
        };
        let m = build_manifest(&head, records, 300, digest(&media), "t2", "t3");
        let base = format!("{NAME}.manifest");
        let names = |ext: &str| format!("{base}.{ext}");
        let fresh = |tag: &str| {
            let d = dir.join(tag);
            std::fs::create_dir_all(&d).unwrap();
            let journal = d.join(names("partial"));
            std::fs::write(&journal, b"{}\n").unwrap();
            let paths = (d.join(names("json")), d.join(names("sig")));
            (d, paths, journal)
        };

        // Every step let through: what is on the card each time the gate is asked.
        let (d, paths, journal) = fresh("all");
        let (mut seen, mut steps) = (Vec::new(), Vec::new());
        let placed = write_signed_gated(&m, &key, &paths, Some(&journal), |what, step| {
            seen.push(listing(&d));
            steps.push(what);
            step().map(|()| true)
        })
        .unwrap();
        assert!(placed);
        assert_eq!(
            steps,
            [Placing::Signature, Placing::Manifest, Placing::JournalGone]
        );
        let tmp_of = |ext: &str| format!(".{}.tmp", names(ext));
        assert_eq!(
            seen,
            [
                vec![tmp_of("sig"), names("partial")],
                vec![tmp_of("json"), names("partial"), names("sig")],
                vec![names("json"), names("partial"), names("sig")],
            ],
            "the signature, the manifest, the journal's removal"
        );
        assert_eq!(listing(&d), [names("json"), names("sig")]);
        let (mj, sig) = (
            std::fs::read(&paths.0).unwrap(),
            std::fs::read(&paths.1).unwrap(),
        );
        let v = dtt_core::incident::verify(&mj, &sig, &key.public_key(), &media);
        assert!(v.is_valid(), "{v:?}");

        // Cancelled before the first, the second and the third step.
        let left = [
            vec![names("partial")],
            vec![names("partial"), names("sig")],
            vec![names("json"), names("partial"), names("sig")],
        ];
        for (no_at, left) in left.iter().enumerate() {
            let (d, paths, journal) = fresh(&format!("no-{no_at}"));
            let mut asked = 0;
            let placed = write_signed_gated(&m, &key, &paths, Some(&journal), |_, step| {
                asked += 1;
                if asked > no_at {
                    return Ok(false);
                }
                step().map(|()| true)
            })
            .unwrap();
            assert!(!placed, "cancelled at step {no_at}");
            assert_eq!(asked, no_at + 1, "asked again after a no");
            assert_eq!(&listing(&d), left, "cancelled at step {no_at}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
