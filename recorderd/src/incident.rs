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
//!   bytes it names are synced, with one `fdatasync` per journal per sync of a clip. After a
//!   power cut, [`complete_pending`] finishes and signs the manifest at the next boot,
//!   re-hashing only what the journal does not have; `signed_at` then shows the delay.
//!
//! Two rules hold across the three threads:
//! - **Cancel.** After [`Hasher::cancel_file`] returns, no journal is made and no journal
//!   line and no manifest is written for that file by a job it covers. One lock
//!   ([`Cancelled`]) is checked right before every such write and held for it: by the hasher
//!   for a manifest, by the card writer for a journal and its lines.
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

/// How the hasher is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HasherConfig {
    /// Media bytes it may hold in memory ([`HELD_BYTES`]).
    pub held_bytes: u64,
    /// Tests: hash at most this many bytes a second, as a hasher short of CPU would.
    pub slow_bytes_per_s: Option<u64>,
}

impl Default for HasherConfig {
    fn default() -> Self {
        Self {
            held_bytes: HELD_BYTES,
            slow_bytes_per_s: None,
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
    /// Forget a job (Not an event); its files are removed by the engine.
    Cancel(u64),
    /// Replies once every earlier job is done and nothing is left to read back.
    Barrier(mpsc::Sender<()>),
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
/// or a manifest for that file: the hasher holds it for a manifest, the card writer for a
/// journal and its lines.
#[derive(Default)]
struct Cancelled(VecDeque<(PathBuf, u64)>);

impl Cancelled {
    fn covers(&self, file: &Path, job: u64) -> bool {
        self.0.iter().any(|(p, before)| job < *before && p == file)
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
            let n = b.data.len() as u64;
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
    /// Lines whose fragment is not synced yet: (end of the fragment, line).
    waiting: Vec<(u64, Vec<u8>)>,
    /// Lines that go to the card with the next sync, and how many they are.
    ready: Vec<u8>,
    ready_lines: u64,
}

/// The Incident journals, as the card writer keeps them. A line is appended only once the
/// bytes it names are synced (so a line never names bytes a power cut lost), all the lines
/// that are due go in one append with one `fdatasync`, and no journal file stays open
/// between two appends (a format must be able to unmount the card).
pub struct Journals {
    map: BTreeMap<u64, JournalEntry>,
    shared: Arc<Shared>,
}

impl Journals {
    /// The journals of a writer that passes jobs on over `link` (none: a writer without a
    /// hasher, which then gets no lines).
    pub fn new(link: Option<&Link>) -> Self {
        Self {
            map: BTreeMap::new(),
            shared: link.map_or_else(|| Shared::new(HELD_BYTES), |l| l.shared.clone()),
        }
    }

    /// Creates the journal of `job` with its header, unless the job is cancelled for that file
    /// (`false`). `synced`: how much of the media file is on the card for certain now.
    pub fn open(
        &mut self,
        job: u64,
        path: PathBuf,
        header: &JournalHeader,
        media: PathBuf,
        clip: Option<u64>,
        synced: u64,
    ) -> io::Result<bool> {
        // One entry per file: an older job's lines never reach the new journal.
        self.map.retain(|_, e| e.path != path);
        {
            // Under the lock, as every write for a hashed file: a job that was cancelled
            // before its journal was made makes none. (The engine lets the card's queue run
            // out before it cancels; this holds without that.)
            let cancelled = self.shared.cancelled.lock().expect("cancelled");
            if cancelled.covers(&media, job) {
                return Ok(false);
            }
            create_journal(&path, header)?;
        }
        self.map.insert(
            job,
            JournalEntry {
                path,
                media,
                clip,
                synced,
                waiting: Vec::new(),
                ready: Vec::new(),
                ready_lines: 0,
            },
        );
        Ok(true)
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
            let n = e.ready_lines + e.waiting.len() as u64;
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

    /// Appends the lines that are due, one append and one `fdatasync` per journal, and
    /// says what it did. A journal that is gone is forgotten without a
    /// word. The cancel lock is taken without waiting: while the hasher signs a manifest or
    /// the engine cancels, the lines stay for the next call, so the card writer never waits
    /// for either.
    pub fn flush(&mut self, storage: Option<&dyn Storage>) -> Flushed {
        let mut done = Flushed::default();
        if self.map.values().all(|e| e.ready.is_empty()) {
            return done;
        }
        let Ok(cancelled) = self.shared.cancelled.try_lock() else {
            return done;
        };
        let st = &self.shared.stats;
        // Checked under the lock, held for the appends: after `cancel_file` returns no line
        // of a covered job is written.
        self.map.retain(|job, e| {
            let keep = !cancelled.covers(&e.media, *job);
            if !keep {
                let n = e.ready_lines + e.waiting.len() as u64;
                st.journal_dropped.fetch_add(n, Relaxed);
            }
            keep
        });
        let mut gone = Vec::new();
        for (job, e) in self.map.iter_mut().filter(|(_, e)| !e.ready.is_empty()) {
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
}

/// What a [`Journals::flush`] did.
#[derive(Debug, Default)]
pub struct Flushed {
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

/// Writes the signature, then the manifest (whose presence means "hashed"), then removes the
/// journal. Each file is written to a temp name, synced and renamed.
pub fn write_signed(
    manifest: &ManifestOut,
    key: &DeviceKey,
    paths: &(PathBuf, PathBuf),
    journal: Option<&Path>,
) -> io::Result<()> {
    let bytes = manifest_bytes(manifest);
    let sig = key.sign(&bytes);
    crate::sys::write_atomic(&paths.1, &sig)?;
    crate::sys::write_atomic(&paths.0, &bytes)?;
    if let Some(j) = journal {
        let _ = std::fs::remove_file(j);
    }
    if let Some(d) = paths.0.parent() {
        crate::sys::sync_dir(d);
    }
    Ok(())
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
            key,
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

    /// Stops all hashing of `file` by jobs with an id below `before_job` (later jobs, for a
    /// clip protected again, are unaffected). On return, no such job is writing a journal
    /// line or a manifest and none will: the caller can remove the journal and any manifest
    /// already written.
    pub fn cancel_file(&self, file: &Path, before_job: u64) {
        let mut c = self.link.shared.cancelled.lock().expect("cancelled");
        c.0.push_back((file.to_owned(), before_job));
        if c.0.len() > CANCELLED_MAX {
            c.0.pop_front();
        }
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
    key: Arc<DeviceKey>,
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
            Job::Barrier(_) | Job::Stop => {}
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
        {
            // Checked under the lock, held for the write: after `cancel_file` returns no
            // manifest of a covered job is written.
            let guard = self.shared.cancelled.lock().expect("cancelled");
            if guard.covers(&st.file, id) {
                return Ok(true);
            }
            write_signed(&m, &self.key, &c.manifest, Some(&c.journal))?;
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
            let dir = sd_root
                .join(cat.folder())
                .join(dtt_core::media::camera_folder(
                    dtt_core::media::FolderKind::Hashes,
                    cam,
                ));
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("partial") {
                    continue;
                }
                if let Some(only) = only {
                    let rel = p.strip_prefix(sd_root).unwrap_or(&p).to_string_lossy();
                    if !only.contains(rel.as_ref()) {
                        continue;
                    }
                }
                let Ok((header, journal)) = read_journal(&p) else {
                    let _ = std::fs::remove_file(&p);
                    continue;
                };
                let media = sd_root.join(&header.path);
                let Ok(mut f) = File::open(&media) else {
                    let _ = std::fs::remove_file(&p);
                    continue;
                };
                let layout = crate::mp4::parse::scan(&mut f)?;
                if layout.init_len == 0 {
                    let _ = std::fs::remove_file(&p);
                    continue;
                }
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
                let size = layout.valid_len;
                let closed_at = journal
                    .iter()
                    .map(|r| r.at.clone())
                    .max()
                    .unwrap_or_else(|| now.clone());
                let m = build_manifest(
                    &header,
                    records,
                    size,
                    hex(&whole.finalize()),
                    &closed_at,
                    &now,
                );
                let json = p.with_extension("json");
                let sig = p.with_extension("sig");
                write_signed(&m, key, &(json, sig), Some(&p))?;
                done.push(header.path);
            }
        }
    }
    Ok(done)
}
