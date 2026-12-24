//! The recorder: one thread that owns every clip file and all recording state.
//!
//! Inputs arrive as [`Input`]s with monotonic timestamps (from source threads on the camera,
//! or from the simulation driver in timestamp order). The engine:
//! - rotates clip sets on a key frame of the leading stream (front main) once the clip length
//!   is reached, and each other stream follows at its own next key frame;
//! - writes each stream to its file through [`ClipWriter`] and measures write latency, and
//!   says which file leads its clip set's sync bursts ([`crate::clip::SyncRole`]);
//! - keeps the loop's free space and works toward its reserve
//!   ([`crate::storage::make_room`]);
//! - turns impacts, *Mark this moment* and *Not an event* into protection changes (moves into
//!   `Event`, Incident hashing) and events;
//! - publishes status changes and events to the socket subscribers (live view is published
//!   by the feed threads, before the queue: [`crate::live`]);
//! - writes the GPS log and the activity log.
//!
//! The engine does no card I/O itself while recording: writes, syncs, renames, journals,
//! thumbnails, the GPS log and loop deletions go to the card writer in order
//! ([`crate::writer`]), so a slow card never holds up live view, commands or the queue
//! (CAMERA-ISSUES R20). What the card cannot take is dropped from the files GOP by GOP
//! ([`crate::pipeline`]). Delete, Not an event and a mark of an older time are requests to the
//! card writer, one clip set at a time, and are answered when it has done them
//! ([`Engine::run_requests`]). Only the stops and the format wait for the writer
//! ([`crate::writer::Io::barrier`]): nothing is recorded then.
//!
//! The writer's queue carries card work only. A thumbnail's JPEG is encoded by a helper
//! thread ([`crate::thumb`]); the engine takes the bytes and queues their write under the
//! name the clip set has by then.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use dtt_core::events::{
    CameraSection, CamerasSection, EventKind, RecordingSection, SdSection, Status,
};
use dtt_core::incident::DeviceKey;
use dtt_core::media::{Camera, Category, ClipName, FolderKind, LocalTime, camera_folder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::ActivityLog;
use crate::clip::{ClipWriter, SyncRole, WriteStat, WriterConfig, key_params};
use crate::gps::{GpsLog, GpsState};
use crate::gsensor::{Detector, Impact};
use crate::h265::{ParamSets, SpsInfo};
use crate::hal::{
    AccessUnit, AudioConfig, AudioFrame, Clock, EncoderControl, JpegEncoder, JpegSize,
    MotionSample, PmuEvent, Space, Storage, StreamId, StreamInfo, StreamKind, VideoLayout,
    VideoOut,
};
use crate::incident::{
    ClockInfo, Hasher, HasherConfig, Job, JournalHeader, JournalOp, LiveHash, journal_path,
};
use crate::ledger::{FEEDS, Gaps, LEDGER_EVERY_US, Period, PtsSteps, Row, Skip};
use crate::live::LiveHub;
use crate::mp4::write::HevcEntry;
use crate::pipeline::{
    AUDIO_SLOT, DropCounters, FEED_SLOTS, FrameCount, GopGate, QUEUE_DROPS, Slowest, Steps,
    VIDEO_STREAMS, Verdict, feed_slot_name, slot, slot_name,
};
use crate::presence::{Change, Presence, PresenceConfig, Prompter, Rear};
use crate::settings::Settings;
use crate::storage::{ClipSet, FLOOR_BYTES, LatencyMonitor, LoopOutcome, LoopPolicy};
use crate::thumb::Thumbs;
use crate::timefmt::{local_to_unix, rfc3339_us, unix_to_local};
use crate::writer::{
    BURST_OTHERS, Event as IoEvent, Io, LOOP_OP, SPACE_OP, THUMBNAIL_OP, Worker, WorkerEnv,
};

/// One input to the engine.
pub enum Input {
    /// Encoded video.
    Video(AccessUnit),
    /// Audio.
    Audio(AudioFrame),
    /// G-sensor reading.
    Motion(MotionSample),
    /// NMEA line.
    Gps(u64, String),
    /// PMU event.
    Pmu(u64, PmuEvent),
    /// Once a second.
    Tick(u64),
    /// Heat step from powerd (0–3).
    Heat(u64, u8),
    /// The rear decoder's status word, polled ([`crate::presence`]; `None`: the read failed).
    RearSignal(u64, Option<u32>),
    /// A socket command and where to send the reply.
    Command(Command, mpsc::Sender<Value>),
    /// A feed's source returned an error; the feed calls it again ([`crate::runner`]). Sent
    /// at most once a second per feed: the counters hold every error
    /// ([`crate::ledger::feed_failures`]), this carries the text for the pipeline line.
    FeedError {
        /// The feed slot ([`crate::pipeline::FEED_SLOTS`]).
        feed: usize,
        /// The error.
        error: String,
    },
}

/// Socket commands handled by the engine (the `op` field; CONTRACTS "recorderd socket").
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    /// Full state. With `detail` its `pipeline` object carries the instruments' tables too
    /// (per-thread CPU, the feeds' counters, the preflight, the ledger by reason, the
    /// writer's histograms): too much to build for every poll.
    Status {
        /// Whether to include them.
        #[serde(default)]
        detail: bool,
    },
    /// Mark this moment (API.md §9.1).
    Mark {
        /// Camera Unix seconds (default now).
        #[serde(default)]
        at: Option<i64>,
        /// Seconds before.
        #[serde(default = "default_window")]
        pre_s: u32,
        /// Seconds after.
        #[serde(default = "default_window")]
        post_s: u32,
        /// Who asked (activity log).
        #[serde(default)]
        by: Option<String>,
    },
    /// List moments.
    Moments,
    /// Not an event (API.md §9.2).
    NotEvent {
        /// Clip ids.
        ids: Vec<String>,
        /// Who asked.
        #[serde(default)]
        by: Option<String>,
    },
    /// Delete (API.md §8.5).
    Delete {
        /// Media paths.
        #[serde(default)]
        paths: Vec<String>,
        /// Clip ids.
        #[serde(default)]
        ids: Vec<String>,
        /// Allow protected clips.
        #[serde(default)]
        include_protected: bool,
        /// Who asked.
        #[serde(default)]
        by: Option<String>,
    },
    /// Files being written.
    OpenFiles,
    /// Settings schema and values.
    SettingsGet,
    /// Atomic settings change.
    SettingsPatch {
        /// New values.
        values: serde_json::Map<String, Value>,
        /// Who asked.
        #[serde(default)]
        by: Option<String>,
    },
    /// `record_start`, `record_stop`, `photo`, `format_sd`.
    Action {
        /// Action name.
        name: String,
        /// Who asked.
        #[serde(default)]
        by: Option<String>,
    },
    /// camweb set the clock (API.md §10.3) or the time zone; the zone file has the offset too.
    Time {
        /// Offset for clip names and the burn-in.
        utc_offset_s: i64,
        /// `phone`/`ntp`/`gps`/`unset`.
        source: String,
        /// Who asked.
        #[serde(default)]
        by: Option<String>,
    },
    /// Activity log head and verification.
    ActivityVerify,
    /// The camera clock: `camera_utc`, `camera_valid`, `camera_source`, GPS time and the
    /// difference when a fix is recent, and `gps_sets` (how often this run set or stepped the
    /// clock from GPS; camweb asks at start and after a clock jump, API.md §10.3) and
    /// `gps_agrees` (a fix of this run agreed with it).
    Clock,
    /// powerd's heat step (0–3): lowers bitrate and frame rate on both channels (D18).
    Heat {
        /// Step.
        step: u8,
    },
    /// shell: what the camera's screen shows (display only; recording is unaffected).
    Video {
        /// `front+rear`, `front+rear-high`, `front`, `rear` or `off`.
        layout: VideoLayout,
    },
    /// powerd's `prepare_shutdown`: close every file, checkpoint the log, then reply (powerd
    /// waits for the reply's `ready` before powering off).
    PrepareShutdown {
        /// `power_loss`, `acc_off`, `heat`, `parking_timeout`, `request`.
        reason: String,
    },
}

fn default_window() -> u32 {
    30
}

impl Command {
    /// The `op` name (stall reports).
    pub fn name(&self) -> &'static str {
        match self {
            Command::Status { .. } => "status",
            Command::Mark { .. } => "mark",
            Command::Moments => "moments",
            Command::NotEvent { .. } => "not_event",
            Command::Delete { .. } => "delete",
            Command::OpenFiles => "open_files",
            Command::SettingsGet => "settings_get",
            Command::SettingsPatch { .. } => "settings_patch",
            Command::Action { .. } => "action",
            Command::Time { .. } => "time",
            Command::ActivityVerify => "activity_verify",
            Command::Clock => "clock",
            Command::Heat { .. } => "heat",
            Command::Video { .. } => "video",
            Command::PrepareShutdown { .. } => "prepare_shutdown",
        }
    }
}

/// Messages to event subscribers.
#[derive(Debug, Clone)]
pub enum Push {
    /// Changed state sections.
    State(Box<Status>),
    /// An event (no `history_id`: camweb stores history).
    Event(EventKind),
    /// The recorder set the clock from GPS.
    Clock {
        /// New UTC.
        utc: String,
        /// `gps`.
        source: String,
    },
}

/// Fan-out of [`Push`] messages.
#[derive(Default)]
pub struct Bus {
    subs: Mutex<Vec<mpsc::SyncSender<Push>>>,
}

impl Bus {
    /// Subscribes (queue of 256 messages; a full queue drops the subscriber).
    pub fn subscribe(&self) -> mpsc::Receiver<Push> {
        let (tx, rx) = mpsc::sync_channel(256);
        self.subs.lock().expect("bus").push(tx);
        rx
    }

    /// Sends to every subscriber.
    pub fn send(&self, p: Push) {
        self.subs
            .lock()
            .expect("bus")
            .retain(|s| s.try_send(p.clone()).is_ok());
    }
}

/// State shared with socket threads without going through the engine.
#[derive(Default)]
pub struct Shared {
    /// p95 above the limit.
    pub sd_slow: AtomicBool,
    /// p95 write latency, microseconds.
    pub write_latency_us: AtomicU64,
    /// Recording.
    pub recording: AtomicBool,
    /// The `speaker_volume` setting (0 = off), for the audio socket ([`crate::speaker`]).
    pub speaker_volume: AtomicU32,
    /// No rear camera on the cable ([`crate::presence`]): rear stills are refused.
    pub rear_absent: AtomicBool,
    /// Per-thread CPU of the last sampling window, written by the `tick` thread
    /// ([`crate::sampler`]; status `pipeline.threads`).
    pub threads: Mutex<Option<Value>>,
}

/// Engine configuration.
#[derive(Clone)]
pub struct Config {
    /// SD root.
    pub sd_root: PathBuf,
    /// Data directory (`/data`).
    pub data_dir: PathBuf,
    /// Writer settings (fragment length, sample entry, fsync policy).
    pub writer: WriterConfig,
    /// Configured streams; the first main stream leads clip rotation.
    pub streams: Vec<StreamInfo>,
    /// Audio format, if a microphone source exists.
    pub audio: Option<AudioConfig>,
    /// Card recovery off the critical path (`run` on the camera): only a snapshot of the card
    /// and the quick steps run before recording; the clip repairs and Incident completions
    /// run on a thread while recording ([`crate::recovery::repair`], README "Card recovery").
    /// Off: the whole pass runs in [`Engine::open`] and at a card insertion.
    pub background_recovery: bool,
    /// Card I/O on the `card-writer` thread (`run` on the camera); off: at once in the engine
    /// thread, as simulations do by default (deterministic).
    pub writer_thread: bool,
    /// Media bytes the card writer may hold before GOPs are dropped from the files
    /// ([`crate::writer::Writeback::writer_bytes`] unless the run was given its own);
    /// low-resolution streams get [`crate::writer::LOW_EIGHTHS`] eighths of it.
    pub writer_bytes: u64,
    /// Who paces the write-back of the fragments: the card writer (the default) or the
    /// kernel, as before S15 ([`crate::writer::Writeback`]).
    pub writeback: crate::writer::Writeback,
    /// The Incident hasher: the media bytes it may hold in memory
    /// ([`crate::incident::HELD_BYTES`]), and for tests a pace.
    pub hasher: HasherConfig,
    /// The live view hub. Made before the engine: on the camera the feed threads publish
    /// into it from the bring-up on ([`crate::runner::start_media_feeds`]), and the socket
    /// serves its viewers. The engine only ends the streams at its stop and reports the
    /// hub's counters.
    pub live: Arc<LiveHub>,
}

/// [`crate::hal::Storage::stock_layout`]; a card without it still records with recorderd.
fn make_stock_layout(storage: &dyn crate::hal::Storage) {
    if let Err(e) = storage.stock_layout() {
        eprintln!("recorderd: the 70mai recorder's marks on the card: {e}");
    }
}

/// The background part of a card recovery that has not reported yet.
struct PendingRecovery {
    /// The card as it was before this run wrote anything.
    snapshot: Arc<crate::recovery::Snapshot>,
    /// The clean-stop mark the pass goes by.
    mark: Option<crate::recovery::CleanMark>,
    /// What the quick steps did (temp files, moves), logged with the result.
    prepared: crate::recovery::Report,
    /// The thread's result: the repairs and the Incident manifests completed, and how long
    /// (`None` once the thread failed: the clean stop repairs instead).
    done: Option<RecoveryResult>,
}

/// A whole-card format that has not reported yet (`format_sd`).
struct PendingFormat {
    /// The format thread's result.
    done: mpsc::Receiver<io::Result<()>>,
    /// Record again once the card is back (`record_start`/`record_stop` meanwhile change it).
    resume: bool,
    started: Instant,
}

type RecoveryResult = mpsc::Receiver<RecoveryDone>;

/// What a background recovery did, also when part of it failed.
struct RecoveryDone {
    report: crate::recovery::Report,
    /// Why not every clip could be repaired.
    repair: io::Result<()>,
    /// The manifests completed.
    completed: io::Result<Vec<String>>,
    ms: u128,
}

/// The repairs, then the journals: each journal's clip is hashed as it now is. A clip that
/// cannot be read does not keep the other clips' manifests from being completed.
fn recover_snapshot(
    root: &Path,
    snap: &crate::recovery::Snapshot,
    mark: Option<crate::recovery::CleanMark>,
    key: &DeviceKey,
    clock: &dyn Clock,
) -> RecoveryDone {
    let t = Instant::now();
    let mut report = crate::recovery::Report::default();
    let scope = crate::recovery::Scope::OpenAtCut(mark);
    let repair = crate::recovery::repair(root, snap, &scope, &mut report);
    let completed = crate::incident::complete_pending_in(root, key, clock, Some(&snap.journals()));
    RecoveryDone {
        report,
        repair,
        completed,
        ms: t.elapsed().as_millis(),
    }
}

/// Default writer settings: 1 s fragments, `hvc1`, default fsync policy.
pub fn default_writer(fps: f64) -> WriterConfig {
    WriterConfig {
        fragment_us: 1_000_000,
        entry: HevcEntry::Hvc1,
        fps,
        fsync: Default::default(),
    }
}

#[derive(Debug, Clone)]
struct FileRec {
    stream: StreamId,
    rel: String,
    spans: Vec<(u64, u64)>,
    open: bool,
}

#[derive(Debug, Clone)]
struct SetRec {
    index: u32,
    local: LocalTime,
    start_us: u64,
    end_us: Option<u64>,
    category: Category,
    type_code: String,
    reason: Option<String>,
    files: Vec<FileRec>,
    saved_sent: bool,
}

impl SetRec {
    fn base(&self) -> String {
        ClipName {
            type_code: self.type_code.clone(),
            local_time: self.local,
            index: self.index,
            camera: Camera::Front,
            ext: "mp4".into(),
        }
        .base()
    }

    fn id(&self) -> String {
        format!("{}/{}", self.category.folder(), self.base())
    }

    fn protected(&self) -> bool {
        self.category == Category::Event
    }

    /// Whether the set reaches into the time `from` to `to` (which may lie before the start
    /// of the monotonic clock).
    fn overlaps(&self, from: i64, to: i64) -> bool {
        self.start_us as i64 <= to && self.end_us.is_none_or(|e| e as i64 > from)
    }
}

#[derive(Debug, Clone)]
enum WindowKind {
    Impact(Impact),
    Moment(u64),
}

#[derive(Debug, Clone)]
struct Window {
    /// Monotonic time; negative for a moment before the camera started.
    from_us: i64,
    to_us: i64,
    reason: String,
    kind: WindowKind,
    clip_ids: BTreeSet<String>,
    /// The card writer is looking for clips of this window that are not in memory any more:
    /// the window is not complete before it has answered.
    on_card: Option<Lookup>,
}

/// A lookup of a marked window on the card, on its way.
#[derive(Debug, Clone)]
struct Lookup {
    /// Who asked, if only the card can say whether there is a clip of that time.
    reply: Option<mpsc::Sender<Value>>,
}

/// What the card writer found for the engine ([`Engine::poll_card`]).
enum CardFound {
    /// The clip sets of moment `moment`, now protected.
    Locked { moment: u64, sets: Vec<CardSet> },
    /// The fragments of a clip of `set` that was just protected.
    Spans {
        set: SetRec,
        stream: StreamId,
        rel: String,
        started_s: i64,
        spans: Vec<(u64, u64)>,
        /// Start of the last fragment, seconds into the clip.
        last_s: i64,
    },
    /// The clips that `request` names, and the names there is no such clip of.
    Clips {
        request: u64,
        clips: VecDeque<CardClip>,
        failed: serde_json::Map<String, Value>,
    },
    /// One clip of `request` is deleted, or in `Normal` again.
    Clip {
        request: u64,
        clip: CardClip,
        /// The bytes deleted, or why it is not done (the error object of the reply).
        done: Result<u64, Value>,
        /// Files of a set in memory that still have the first name and not the second.
        stayed: Vec<(String, String)>,
        /// Windows to have back: there was no such clip.
        windows: Vec<Window>,
    },
    /// A photo's files are on the card, or none is.
    Photo {
        saved: bool,
        clip_id: String,
        reply: mpsc::Sender<Value>,
    },
}

/// What a [`CardRequest`] asks for.
enum Ask {
    /// The clips of a marked moment, `from` to `to` (Unix seconds), that are not in memory.
    Mark {
        moment: u64,
        from: i64,
        to: i64,
    },
    NotEvent,
    Delete,
}

/// A command that changes clips on the card. The card writer does it in steps, one with it at a
/// time, so that the recording's writes go between, and one request after the other
/// ([`Engine::run_requests`]).
struct CardRequest {
    id: u64,
    ask: Ask,
    /// Who asked (activity log).
    by: String,
    /// Where the answer goes; a mark's goes by its window ([`Lookup`]).
    reply: Option<mpsc::Sender<Value>>,
    /// The first step: finds the clips on the card.
    look: Option<crate::writer::Task>,
    /// The clips to do; until they are looked up, only what they were asked for by.
    clips: VecDeque<CardClip>,
    /// Not an event: old id to new id.
    moved: serde_json::Map<String, Value>,
    /// Deleted: as asked for.
    deleted: Vec<String>,
    failed: serde_json::Map<String, Value>,
}

/// A clip set, or one camera's files of it, that a [`CardRequest`] is to change.
#[derive(Debug, Default)]
struct CardClip {
    /// The id or path it was asked for by.
    key: String,
    /// Files, relative to the card's root.
    files: Vec<String>,
    protected: bool,
}

/// The list of them, which is only ever held to add or take one.
fn found_on_card(found: &Mutex<Vec<CardFound>>) -> std::sync::MutexGuard<'_, Vec<CardFound>> {
    found.lock().unwrap_or_else(|e| e.into_inner())
}

/// A protected clip set on the card, not one of those in memory.
struct CardSet {
    /// Its name before; `None`: it was protected already.
    from: Option<String>,
    set: SetRec,
    /// Start, Unix seconds.
    started_s: i64,
}

/// One marked moment (`GET /moments`).
#[derive(Debug, Clone, Serialize)]
pub struct Moment {
    /// Id.
    pub moment_id: u64,
    /// Camera Unix seconds.
    pub at: i64,
    /// Seconds before.
    pub pre_s: u32,
    /// Seconds after.
    pub post_s: u32,
    /// When marked (RFC 3339).
    pub created_at: String,
    /// `pending` until the post window is written, then `saved`.
    pub state: String,
    /// Protected clip ids.
    pub clip_ids: Vec<String>,
}

struct StreamWriter {
    cw: Option<ClipWriter>,
    set: Option<u32>,
    params: Option<(ParamSets, SpsInfo)>,
    info: StreamInfo,
    /// Why the stream has no file, for the frames that come meanwhile ([`Skip::NoFile`]
    /// unless a fault, new parameter sets or a card error closed it).
    idle: Skip,
}

/// The engine's side of one stream's frame ledger ([`crate::ledger`]).
#[derive(Debug, Default)]
struct StreamLedger {
    /// Access units taken from the queue.
    received: u64,
    /// Of them, not put into a clip, by reason.
    skipped: [u64; Skip::N],
    /// Put into a clip.
    admitted: u64,
    /// Parameter-set changes seen.
    params_changed: u64,
    /// Continuity of what went into the files, across clip seams.
    file_pts: PtsSteps,
}

/// The engine's side of the frame ledger, and what the last ledger line reported.
#[derive(Debug, Default)]
struct LedgerState {
    /// Per video stream, by [`crate::pipeline::slot`].
    streams: [StreamLedger; AUDIO_SLOT],
    /// Audio frames taken from the queue.
    audio_received: u64,
    /// The media comes through feed threads ([`Engine::ledger_from_feeds`]).
    feeds: bool,
    /// When the last line was due, and the uptime then.
    at_us: u64,
    uptime: String,
    /// The rows of the last line, and the gap counts then.
    then: [Row; AUDIO_SLOT],
    gaps_then: [Gaps; AUDIO_SLOT],
    /// Frames the lines so far reported lost, and how many of them said LOST.
    lost: u64,
    lost_lines: u64,
    /// The frame rate was lowered (a heat step, parking) at some time since the last line.
    rate_lowered: bool,
    /// The last line (status `pipeline.ledger.last_line`).
    line: Option<String>,
}

/// Small state kept across restarts in `/data/recorderd-state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Persist {
    /// Time-zone offset for clip names and the burn-in (the zone file's, when there is one:
    /// [`Engine::set_zone_file`]).
    pub utc_offset_s: i64,
    /// `unset`/`phone`/`gps`/`ntp`.
    pub time_source: String,
    /// Next moment id.
    pub next_moment: u64,
}

/// Counters for status, tests and the simulation report.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Counters {
    /// Fragments written.
    pub fragments: u64,
    /// Bytes written to clips.
    pub bytes: u64,
    /// Files closed.
    pub files_closed: u64,
    /// Clip sets started.
    pub sets: u64,
    /// Clip sets deleted by the loop.
    pub loop_deleted: u64,
    /// Of them, deleted for the reserve alone (free space was already at `need`).
    pub loop_deleted_for_reserve: u64,
    /// Loop passes done.
    pub loop_passes: u64,
    /// Of them, the passes that listed the card (the others read only its free space).
    pub loop_listings: u64,
    /// The card's space read on the card writer for the engine, besides the loop passes.
    pub space_writer_reads: u64,
    /// Times the protected clips were sized (`sd.protected_bytes`).
    pub protected_scans: u64,
    /// Thumbnails queued for the card.
    pub thumbnails: u64,
    /// Times a file was synced at once because the stream that led its bursts had fallen
    /// silent ([`LEADER_SILENT_US`]).
    pub leader_silent_syncs: u64,
    /// Write errors.
    pub write_errors: u64,
    /// Times the card began to count as slow (`sd.state: slow`, a `slow_writes` event).
    pub slow_reports: u64,
    /// Impacts detected.
    pub impacts: u64,
    /// Channel faults detected (a stream stopped delivering).
    pub faults: u64,
    /// Channel restarts requested.
    pub restarts: u64,
    /// Impacts below [`crate::perfcard::PERF_RUN_IMPACT_G`] during a performance run, not
    /// protected.
    pub impacts_in_perf_run: u64,
    /// Impacts whose clips stayed normal ones: the owner's share for event clips was full.
    pub impacts_unsaved: u64,
    /// Inputs that took the engine [`SLOW_INPUT_MS`] or more.
    pub slow_inputs: u64,
}

/// A stream that stopped delivering access units is a fault after this long.
pub const STREAM_TIMEOUT_US: u64 = 2_000_000;
/// A stream that leads its clip set's sync bursts and has given no frame for this long
/// leads them no more: the files it led are synced at once and count for themselves
/// ([`Engine::set_sync_role`]). Far below [`STREAM_TIMEOUT_US`], because a burst that does
/// not come is seconds of the other camera's video left unsynced, and the front going
/// silent with an impact is the very case a protected rear clip is for. Well above a frame
/// (67 ms at 15 fps, the lowest rate the heat policy sets), so a stream that is only late
/// leads on.
pub const LEADER_SILENT_US: u64 = 250_000;
/// The engine looks for the card once more this long after the first tick.
const CARD_CHECK_US: u64 = 5_000_000;
/// How long after its due time a clip set may still be recorded: the leader's next key frame,
/// one that is late.
const LATE_KEY_US: u64 = 5_000_000;
/// Frames that long with nothing to record on, or with recording off: the recorder has started
/// ([`Engine::set_ready_file`]).
const READY_IDLE_US: u64 = 5_000_000;
/// A moment may be marked this far ahead (a phone's clock is not the camera's).
pub const MARK_AHEAD_S: i64 = 300;
/// Restart attempts of a faulted channel, at most this often.
pub const RESTART_EVERY_US: u64 = 5_000_000;
/// After a failed write or sync a new clip set starts early, at most this often.
pub const LOST_FILE_RETRY_US: u64 = 10_000_000;
/// A card error is a `fault` entry of the activity log at most this often.
pub const FAULT_ENTRY_EVERY_US: u64 = 300_000_000;

#[derive(Debug, Clone, Copy)]
struct Fault {
    since_us: u64,
    /// The last restart of this stream's camera since the fault: a restart is the camera's
    /// whole chain, whichever of its streams asked for it.
    last_restart_us: Option<u64>,
}

/// The loop's reserve and its last pass (status `pipeline.loop`).
#[derive(Debug, Default)]
struct LoopState {
    /// What the last pass was asked to keep free at the least ([`LoopPolicy::need`]).
    need_bytes: u64,
    /// The card's reserve as the last pass found it ([`crate::storage::reserve_of`]).
    reserve_bytes: u64,
    /// Free space after the last pass.
    free_bytes: u64,
    /// A pass that was to work toward the reserve found no set it may delete for it. Until
    /// the next clip set starts the passes ask for `need` only, and so list the card only
    /// when `need` itself is short: nothing becomes deletable before a set closes, and a
    /// card full of Event clips would otherwise be listed every 10 s for nothing.
    reserve_waits: bool,
    /// The closed loop clip sets a deletion for the reserve must leave on the card
    /// ([`crate::storage::reserve_keeps`]), as the last pass was told.
    keep_sets: u32,
    /// The card is held short of its reserve: the last pass that worked toward it could
    /// delete no further set for it. Stays up through the passes that only wait; down
    /// again once a pass finds the reserve free or may delete for it again.
    reserve_held: bool,
    /// The closed loop clip sets on the card when a pass last said so.
    loop_sets: u32,
    /// That the card is held short of its reserve is in the activity log: written once for
    /// a card (at the start, when one is put in, after a format), not with every clip set.
    held_logged: bool,
}

/// The owner's shares of the card (status `pipeline.card_space`; [`crate::cardspace`]).
#[derive(Default)]
struct ShareState {
    /// The last look, `None` before the first is complete.
    last: Option<crate::cardspace::Outcome>,
    /// The card's size at that look.
    total_bytes: u64,
    /// A look is due: a clip set has started or closed, a setting or the card has changed.
    dirty: bool,
    pending: bool,
    /// The sets sized so far, on the card writer.
    sizes: Arc<Mutex<crate::cardspace::Sizes>>,
    /// That the space for event clips is full was announced; again only once it was not.
    told: bool,
}

/// The engine.
pub struct Engine {
    cfg: Config,
    /// Settings.
    pub settings: Settings,
    persist: Persist,
    storage: Arc<dyn Storage>,
    clock: Arc<dyn Clock>,
    jpeg: Arc<Mutex<Box<dyn JpegEncoder>>>,
    key: Arc<DeviceKey>,
    camera_id: String,
    /// The `device.json` that `key` and `camera_id` are from ([`Engine::check_device_key`]).
    key_stamp: crate::identity::Stamp,
    hasher: Hasher,
    log: ActivityLog,
    /// Why the last entry is not in the activity log (status `pipeline.activity_error`).
    log_error: Option<String>,
    /// Live view hub ([`Config::live`]): the feeds publish, the socket subscribes.
    pub live: Arc<LiveHub>,
    /// Event bus.
    pub bus: Arc<Bus>,
    /// Shared flags.
    pub shared: Arc<Shared>,
    writers: HashMap<StreamId, StreamWriter>,
    encoder: Box<dyn EncoderControl>,
    heat_step: u8,
    last_au: HashMap<StreamId, u64>,
    faults: HashMap<StreamId, Fault>,
    started_us: Option<u64>,
    sets: VecDeque<SetRec>,
    next_index: u32,
    rotate_at: Option<u64>,
    force_rotate: bool,
    /// When the last clip set brought forward by a failed file was due
    /// ([`Engine::file_lost`]).
    lost_file_us: Option<u64>,
    parking: bool,
    acc: Option<bool>,
    recording: bool,
    /// Recording stopped because of the card (full, or gone after a format that failed), not
    /// at the owner's request: it resumes once the card has room or another one is in
    /// ([`Engine::resume_when_card`]).
    stopped_full: bool,
    rec_since: Option<String>,
    /// Why the recording stopped, if it did not at the owner's request.
    rec_error: Option<String>,
    /// A card error (a failed open, write or sync), as the writer's file number at that
    /// time: over once a main stream's fragment is written to a file opened after it.
    card_error: Option<u64>,
    /// When a card error was last a `fault` entry ([`FAULT_ENTRY_EVERY_US`]).
    fault_entry_us: Option<u64>,
    windows: Vec<Window>,
    moments: Vec<Moment>,
    detector: Detector,
    gps: GpsState,
    last_gps_log_s: i64,
    /// The speed the burn-in was last given ([`Engine::post_speed`]).
    stamp_speed: String,
    latency: LatencyMonitor,
    bytes_per_s: f64,
    last_rate: Option<(u64, u64)>,
    sd_present: bool,
    /// When [`Engine::check_card`] looks, once (`u64::MAX`: it has).
    card_check_us: Option<u64>,
    loop_ok: bool,
    sd_full: bool,
    last_status: Status,
    free_reported: Option<u64>,
    /// The card's space as last read on the card writer (a loop pass, or a read for the
    /// engine), and when, on the engine's clock: status and the start of a clip set use it,
    /// less what was written since ([`Engine::space_estimate`]).
    space_known: Option<(Space, u64)>,
    /// A read of the card's space is queued on the card writer.
    space_pending: bool,
    /// `space_known` is the preflight's reading of the boot card, taken before recording
    /// started: it serves only until the card writer's first.
    space_seed: bool,
    /// Counts card changes: a reading taken before one (a pass or a read still queued
    /// then) is not kept for the card after it.
    space_card: u32,
    now: u64,
    last_space_check: u64,
    last_retention: u64,
    next_job: u64,
    leader_written_us: u64,
    slow_reported: bool,
    video_out: Option<Box<dyn VideoOut>>,
    /// Created when the first main clip opens ([`Engine::set_ready_file`]), then `None`.
    ready_file: Option<PathBuf>,
    /// The first front frame that had nowhere to go (no card, recording off), for
    /// `ready_file`: [`READY_IDLE_US`] later the recorder counts as started.
    idle_since_us: Option<u64>,
    /// GPS minus clock (s) of the last fix that found the clock wrong: a second fix must agree
    /// before a valid clock is stepped.
    gps_step_seen: Option<i64>,
    /// How often this run set the clock from GPS (recorderd runs once per boot).
    gps_sets: u64,
    /// A fix of this run agreed with the clock: it was right, though GPS never set it.
    gps_agrees: bool,
    video_layout: Option<VideoLayout>,
    /// The background card recovery still running ([`Config::background_recovery`]).
    recovery: Option<PendingRecovery>,
    /// A whole-card format running on its own thread (`format_sd`).
    formatting: Option<PendingFormat>,
    /// Whether a rear camera is on the cable ([`crate::presence`]).
    rear: Presence,
    /// Voice prompts (`rear_lost`, `rear_back`); none in tests by default.
    prompter: Option<Box<dyn Prompter>>,
    /// The card writer.
    io: Io,
    io_events: mpsc::Receiver<IoEvent>,
    /// What lookups on the card found: the card writer adds, the engine takes.
    card_found: Arc<Mutex<Vec<CardFound>>>,
    /// Taking a lookup's result queued more for the card ([`Engine::wait_writer`]).
    card_more: bool,
    /// Tasks whose [`CardFound`] has not been taken.
    card_tasks: u32,
    /// The commands that change clips on the card, in the order they came.
    requests: VecDeque<CardRequest>,
    next_request: u64,
    /// Where the reply of the command being handled goes, until something takes it to
    /// answer later.
    reply: Option<mpsc::Sender<Value>>,
    /// GOP-aligned dropping at the writer queue, per stream.
    write_gates: HashMap<StreamId, GopGate>,
    /// Drops at the writer queue.
    writer_drops: DropCounters,
    /// `sd.protected_bytes`, scanned by the writer.
    protected_bytes: u64,
    protected_pending: bool,
    protected_dirty: bool,
    protected_at: u64,
    /// Manifests signed when the protected clips were last sized: a signed manifest takes
    /// the place of its journal, which changes what the protected clips hold.
    protected_signed: u64,
    /// A loop pass is queued.
    room_pending: bool,
    /// The loop's reserve and its last pass.
    loop_state: LoopState,
    /// The owner's shares of the card.
    shares: ShareState,
    /// The thumbnail helper.
    thumbs: Thumbs,
    /// Slowest input since the start and since the last report.
    stall: (Slowest, Slowest),
    /// Slowest named step of the input being handled.
    step: Option<(&'static str, f64)>,
    /// Every named step's own times since the start (`pipeline.engine.steps`).
    steps: Steps,
    /// Last pipeline report (drops, stalls) and the counters it reported.
    last_report_us: u64,
    /// Uptime (s) at the last report, the period's slow inputs and impacts not protected.
    report_uptime: String,
    period_slow_inputs: u64,
    period_perf_impacts: u64,
    /// The last report line (status `pipeline.last_report`).
    last_report: Option<String>,
    reported: (crate::pipeline::DropSnapshot, crate::pipeline::DropSnapshot),
    /// Per feed slot: the failures the last report counted up to, and the newest error text
    /// its feed sent ([`Input::FeedError`]).
    feed_reported: [u64; FEED_SLOTS],
    feed_last_error: [Option<String>; FEED_SLOTS],
    /// The last closed file of each stream and its frame count.
    last_clips: HashMap<StreamId, (String, FrameCount)>,
    /// The frame ledger ([`crate::ledger`]).
    ledger: LedgerState,
    /// The preflight's facts, once read ([`Engine::set_preflight`]).
    preflight: Option<crate::preflight::Report>,
    /// Counters.
    pub counters: Counters,
}

/// An input that takes the engine this long is slow: counted, and reported (with what it was
/// doing) even without drops.
pub const SLOW_INPUT_MS: f64 = 150.0;
/// At most one pipeline report this often.
pub const REPORT_EVERY_US: u64 = 10_000_000;
/// The protected clips are sized again this long after the last time when nothing is known
/// to have changed (a protect, a protected clip's close, a delete and the like ask for it at
/// once). Meanwhile `sd.protected_bytes` lags a protected clip that is being written.
pub const PROTECTED_EVERY_US: u64 = 60_000_000;
/// A reading of the card's space serves this long before the card writer reads it again
/// ([`Engine::space_estimate`]); a loop pass, every 10 s while recording, reads it too.
pub const SPACE_FRESH_US: u64 = 10_000_000;
/// How long a clean stop waits for a thumbnail that is still being encoded (the hardware
/// encoder gives up on a picture after 1.5 s).
pub const THUMB_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Reply helpers: `{"ok": true, …}` and the API.md §2.3 error object.
pub fn ok(v: Value) -> Value {
    let mut v = if v.is_object() { v } else { json!({}) };
    v["ok"] = json!(true);
    v
}

/// Error reply.
pub fn err(code: &str, message: &str) -> Value {
    json!({"error": {"code": code, "message": message}})
}

/// The error object of [`err`], as it is in a `failed` list.
fn failure(code: &str, message: &str) -> Value {
    err(code, message)["error"].take()
}

/// The message of a `mark` for a time of which there is no clip.
const NO_CLIP: &str = "No clip of that time.";
/// The message of a mark while old event clips are kept and there is no space for new ones.
const EVENT_SPACE_FULL: &str = "The space for event clips is full, and old ones are kept. The recording is a normal clip and will be overwritten.";
/// The message of a photo of which no picture was made or saved.
const NO_PICTURE: &str = "No picture.";
/// The message for the clips of a request that were not done when the card went.
const CARD_OUT: &str = "The card was taken out.";

/// The reply to a `mark`.
fn marked(moment: u64) -> Value {
    ok(json!({"moment_id": moment, "clip_ids_pending": true}))
}

fn rel_of(category: Category, kind: FolderKind, camera: Camera, base: &str, ext: &str) -> String {
    format!(
        "{}/{}/{}{}.{ext}",
        category.folder(),
        camera_folder(kind, camera),
        base,
        camera.letter()
    )
}

/// The longest clip (`clip_length_s`, and the key frame that ends it), seconds.
const CLIP_MAX_S: i64 = 185;

/// Protects the clip sets on the card that reach into `from` to `to` (seconds of the
/// camera's local time, as in the names), except those in `known` (names without their type
/// code). Runs on the card writer. The card is listed by name only; a clip ends where the
/// next one starts, and where none follows soon (the camera was off, `clip_s` is the clip
/// length) at its last fragment. `offset_s` is the zone of the names.
fn lock_on_card(
    w: &mut Worker,
    root: &Path,
    (from, to): (i64, i64),
    (clip_s, offset_s): (i64, i64),
    known: &HashSet<String>,
) -> Vec<CardSet> {
    let all = crate::storage::scan_names(root);
    let sets: Vec<(i64, ClipName, &crate::storage::ClipSet)> = all
        .iter()
        .filter(|s| s.category != Category::Photo)
        .filter_map(|s| {
            let n = ClipName::parse(&format!("{}F.mp4", s.base)).ok()?;
            Some((local_to_unix(&n.local_time), n, s))
        })
        .collect();
    let mut out = Vec::new();
    for (start, name, s) in &sets {
        if *start > to
            || start + CLIP_MAX_S <= from
            || known.contains(s.base.get(2..).unwrap_or(""))
        {
            continue;
        }
        let main = s.files.iter().find(|f| main_stream(f).is_some());
        let next = sets.iter().map(|x| x.0).filter(|n| n > start).min();
        let end = match next.filter(|n| n - start <= clip_s + LATE_KEY_US as i64 / 1_000_000) {
            Some(n) => n,
            None => match main.map(|f| closed_spans(&root.join(f))) {
                Some(Ok((spans, last_s))) if !spans.is_empty() => start + last_s + 1,
                _ => start + clip_s,
            },
        };
        if end <= from {
            continue;
        }
        let from_id = match s.category {
            Category::Event if matches!(s.type_code.as_str(), "EV" | "MK") => None,
            Category::Normal | Category::Parking => Some(s.id()),
            _ => continue,
        };
        let mut set = SetRec {
            index: name.index,
            local: name.local_time,
            start_us: 0,
            end_us: Some(0),
            category: Category::Event,
            type_code: s.type_code.clone(),
            reason: Some("marked".to_owned()),
            files: Vec::new(),
            saved_sent: true,
        };
        if from_id.is_some() {
            set.type_code = "EV".to_owned();
            let mut moved = Vec::new();
            for f in &s.files {
                let Some((dir, name)) = f.rsplit_once('/') else {
                    continue;
                };
                let dir = dir.split_once('/').map_or("", |x| x.1);
                let to = format!("Event/{dir}/EV{}", &name[2..]);
                // A file that is in Event already, under this name or an older code's, is
                // never replaced: after a power cut it is this one, on the same clusters.
                if !crate::storage::second_names(&all, std::slice::from_ref(f)).is_empty()
                    || !crate::writer::rename_on(w, root, f, &to)
                {
                    continue;
                }
                moved.push((f.clone(), to.clone()));
                if let Some(stream) = main_stream(&to) {
                    set.files.push(FileRec {
                        stream,
                        rel: to,
                        spans: Vec::new(),
                        open: false,
                    });
                }
            }
            sync_folders(root, &moved);
            if set.files.is_empty() {
                continue;
            }
        }
        out.push(CardSet {
            from: from_id,
            set,
            started_s: start - offset_s,
        });
    }
    out
}

/// Syncs the folders of files renamed on the card (from, to; paths relative to its root), each
/// once: those with the new names before those the old names went from.
fn sync_folders(root: &Path, moved: &[(String, String)]) {
    sync_parents(
        root,
        moved.iter().map(|m| &m.1).chain(moved.iter().map(|m| &m.0)),
    );
}

/// Syncs the folders of `files` (paths relative to the card's root), each once, in that order.
fn sync_parents<'a>(root: &Path, files: impl Iterator<Item = &'a String>) {
    let mut done = Vec::new();
    for p in files {
        let dir = p.rsplit_once('/').map_or("", |x| x.0);
        if !done.contains(&dir) {
            done.push(dir);
            crate::sys::sync_dir(&root.join(dir));
        }
    }
}

/// The name of a file of an Event set once it is Not an event.
fn in_normal(rel: &str) -> String {
    let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
    let dir = dir.split_once('/').map_or("", |x| x.1);
    format!("Normal/{dir}/NO{}", name.get(2..).unwrap_or(""))
}

/// Not an event on the card writer: stops the hashing of `files` (all of one Event set),
/// removes their journals and manifests, then moves the rest to `Normal`. The writer's open
/// files follow their names. Returns those that stayed: from, to.
fn unprotect_on_card(
    w: &mut Worker,
    root: &Path,
    files: &[String],
    before_job: u64,
) -> Vec<(String, String)> {
    drop_hashes(w, root, files, before_job);
    files
        .iter()
        .filter(|f| !f.contains("/.h_"))
        .map(|f| (f.clone(), in_normal(f)))
        // A clip that is there already is never replaced.
        .filter(|(f, to)| root.join(to).exists() || !crate::writer::rename_on(w, root, f, to))
        .collect()
}

/// Stops the hashing of `files` by jobs before `before_job`, then removes their journals and
/// manifests: also one the hasher wrote since the card was listed.
fn drop_hashes(w: &Worker, root: &Path, files: &[String], before_job: u64) {
    for f in files {
        w.cancel_hash(&root.join(f), before_job);
    }
    let mut gone = Vec::new();
    for f in files.iter().filter(|f| main_stream(f).is_some()) {
        let Some((cat, dir, name)) = split_rel(f) else {
            continue;
        };
        for ext in ["manifest.json", "manifest.sig", "manifest.partial"] {
            gone.push(format!("{cat}/.h_{dir}/{name}.{ext}"));
        }
    }
    gone.extend(files.iter().filter(|f| f.contains("/.h_")).cloned());
    gone.retain(|f| std::fs::remove_file(root.join(f)).is_ok());
    sync_parents(root, gone.iter());
}

/// Category folder, camera folder and name of a file on the card.
fn split_rel(rel: &str) -> Option<(&str, &str, &str)> {
    let (cat, rest) = rel.split_once('/')?;
    let (dir, name) = rest.split_once('/')?;
    Some((cat, dir, name))
}

/// Deletes `clip` on the card writer, its files in Event last: after a power cut it may be
/// there and in a loop folder. Returns the bytes its files had. A clip that was protected since
/// it was looked up is not deleted: it has another name by then.
fn delete_on_card(
    w: &Worker,
    root: &Path,
    clip: &mut CardClip,
    before_job: u64,
) -> Result<u64, Value> {
    let files = &mut clip.files;
    // A thumbnail may have been written since: alone it would list as a clip set.
    for f in files.clone().iter().filter(|f| main_stream(f).is_some()) {
        if let Some((cat, dir, name)) = split_rel(f) {
            let thumb = format!("{cat}/.t_{dir}/{}.jpg", name.trim_end_matches(".mp4"));
            if !files.contains(&thumb) && root.join(&thumb).exists() {
                files.push(thumb);
            }
        }
    }
    // Two names of one file have the same bytes, which count once.
    let mut seen = HashSet::new();
    let sizes: Vec<u64> = files
        .iter()
        .filter_map(|f| Some((in_normal(f), std::fs::metadata(root.join(f)).ok()?.len())))
        .filter_map(|(name, len)| seen.insert(name).then_some(len))
        .collect();
    // Not there: deleted with an entry before this one, or moved since it was looked up.
    let moved = |f: &String| {
        let to = match split_rel(f) {
            Some(("Event", ..)) => in_normal(f),
            Some((_, dir, name)) => format!("Event/{dir}/EV{}", name.get(2..).unwrap_or("")),
            None => return false,
        };
        root.join(to).exists()
    };
    if sizes.is_empty() && files.iter().any(moved) {
        return Err(if clip.protected {
            failure("not_found", "No such clip.")
        } else {
            failure("protected", "Protected clip.")
        });
    }
    if clip.protected {
        drop_hashes(w, root, files, before_job);
    }
    let (event, mut first): (Vec<String>, Vec<String>) =
        files.drain(..).partition(|f| f.starts_with("Event/"));
    first.extend(event);
    *files = first;
    for f in files.iter() {
        let _ = std::fs::remove_file(root.join(f));
    }
    sync_parents(root, files.iter());
    Ok(sizes.iter().sum())
}

/// Deletes a clip set the owner's shares have no more room for, as the owner's own delete
/// would: its hashing stops and its manifests go with it.
fn delete_share(w: &Worker, root: &Path, s: &ClipSet, before_job: u64) -> bool {
    let mut clip = CardClip {
        key: s.id(),
        files: s.files.clone(),
        protected: s.category == Category::Event,
    };
    delete_on_card(w, root, &mut clip, before_job).is_ok()
}

/// A clip as it was asked for, not looked up yet.
fn asked_for(key: &str) -> CardClip {
    CardClip {
        key: key.to_owned(),
        ..CardClip::default()
    }
}

/// The outcome of Not an event for a set of which `stayed` could not be moved.
fn all_moved(stayed: &[(String, String)]) -> Result<u64, Value> {
    if stayed.is_empty() {
        Ok(0)
    } else {
        Err(failure("unavailable", "Could not move every file."))
    }
}

/// The stream of a full-resolution clip, by its path on the card.
fn main_stream(rel: &str) -> Option<StreamId> {
    let (dir, name) = rel.rsplit_once('/')?;
    let dir = dir.split_once('/')?.1;
    [StreamId::FRONT_MAIN, StreamId::REAR_MAIN]
        .into_iter()
        .find(|s| name.ends_with(".mp4") && dir == camera_folder(FolderKind::Recording, s.camera))
}

/// The init segment and the fragments of a closed clip as (offset, length), read from its box
/// headers alone, and where the last fragment starts, in seconds. Nothing for a file of
/// another kind (stock cardv's clips are not fragmented); a tail that is not a whole fragment
/// is left out.
fn closed_spans(path: &Path) -> io::Result<(Vec<(u64, u64)>, i64)> {
    use std::os::unix::fs::FileExt as _;
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    // Two boxes to a span: `ftyp` and `moov`, then `moof` and `mdat`.
    let pair = |at: u64, types: [&[u8; 4]; 2]| {
        let mut len = 0;
        let mut first = 0;
        for t in types {
            let mut b = [0; 16];
            file.read_exact_at(&mut b, at + len).ok()?;
            let h = crate::mp4::parse::header(&b).filter(|h| h.typ == *t)?;
            len = len.checked_add(h.size)?;
            if first == 0 {
                first = h.size;
            }
        }
        (at.checked_add(len)? <= size).then_some((len, first))
    };
    let mut spans = Vec::new();
    let mut last = None;
    let mut at = 0;
    let mut types = [b"ftyp", b"moov"];
    while let Some((len, moof)) = pair(at, types) {
        if at > 0 {
            last = Some((at, moof));
        }
        spans.push((at, len));
        at += len;
        types = [b"moof", b"mdat"];
    }
    let last_s = last
        .filter(|(_, len)| (8..1 << 20).contains(len))
        .and_then(|(at, len)| {
            let mut b = vec![0; len as usize - 8];
            file.read_exact_at(&mut b, at + 8).ok()?;
            let t = crate::mp4::parse::parse_moof(&b)?
                .trafs
                .first()?
                .base_decode_time;
            i64::try_from(t / u64::from(crate::mp4::VIDEO_TIMESCALE)).ok()
        });
    Ok((spans, last_s.unwrap_or(0)))
}

/// The protected clips among `sets` whose hashing may still be going on: they have no
/// manifest. The newest thousand, about as many as the hasher remembers as cancelled.
fn unsigned(sets: &[crate::storage::ClipSet]) -> impl Iterator<Item = &String> {
    sets.iter()
        .rev()
        .filter(|s| s.category == Category::Event)
        .flat_map(|s| {
            s.files.iter().filter(|f| {
                main_stream(f).is_some() && {
                    let name = f.rsplit('/').next().unwrap_or(f);
                    !s.files
                        .iter()
                        .any(|m| m.ends_with(".manifest.json") && m.contains(name))
                }
            })
        })
        .take(1000)
}

fn folder_kind(s: StreamId) -> FolderKind {
    match s.kind {
        StreamKind::Main => FolderKind::Recording,
        StreamKind::Low => FolderKind::LowRes,
    }
}

impl Engine {
    /// Opens the engine: settings and state from the data directory, device identity, the
    /// activity log (verified), card recovery and pending Incident manifests.
    pub fn open(
        cfg: Config,
        storage: Arc<dyn Storage>,
        clock: Arc<dyn Clock>,
        jpeg: Box<dyn JpegEncoder>,
        encoder: Box<dyn EncoderControl>,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(&cfg.data_dir)?;
        let settings = Settings::load(&cfg.data_dir.join("recorderd.json"))?;
        let settings_speaker = settings.speaker_volume;
        let persist: Persist = std::fs::read(cfg.data_dir.join("recorderd-state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Persist {
                time_source: "unset".into(),
                next_moment: 1,
                ..Persist::default()
            });
        // Before the read: a file replaced in between is read again.
        let key_stamp = crate::identity::stamp(&cfg.data_dir);
        let ident = crate::identity::load_or_create(&cfg.data_dir);
        let key = Arc::new(ident.device_key);
        // Nothing about the log keeps the recorder from starting.
        let (mut log, verification) = ActivityLog::open(&cfg.data_dir.join("activity.jsonl"));
        if let Some(p) = &verification.problem {
            eprintln!("recorderd: activity log: {p}");
        }
        let writers = cfg
            .streams
            .iter()
            .map(|i| {
                (
                    i.stream,
                    StreamWriter {
                        cw: None,
                        set: None,
                        params: None,
                        info: i.clone(),
                        idle: Skip::NoFile,
                    },
                )
            })
            .collect();
        let at = rfc3339_us(clock.utc_us_at(clock.mono_us()));
        let valid = clock.valid();
        if let Err(e) = log.rotate_if_due(&at, valid, &key) {
            eprintln!("recorderd: activity log: rotate: {e}");
        }
        let booted = log.append(
            &at,
            valid,
            None,
            "boot",
            "recorderd",
            json!({"version": env!("CARGO_PKG_VERSION"), "log_ok": verification.ok(), "log_problem": verification.problem}),
        );
        // The card writer passes jobs on to the hasher, and the hasher sends its journal
        // lines to the card writer: the queue first, then the writer, then the thread.
        let (link, jobs) = crate::incident::link(cfg.hasher);
        let env = WorkerEnv {
            storage: Some(storage.clone()),
            hasher: Some(link.clone()),
            writeback: cfg.writeback,
            stage: crate::stage::global(),
            direct_behind: None,
        };
        let (io, io_events) = if cfg.writer_thread {
            Io::thread(env)?
        } else {
            Io::direct(env)
        };
        let hasher = Hasher::start(
            link,
            jobs,
            io.clone(),
            key.clone(),
            clock.clone(),
            cfg.hasher,
        );
        let jpeg = Arc::new(Mutex::new(jpeg));
        let mut e = Self {
            detector: Detector::new(settings.driving_threshold()),
            settings,
            persist,
            storage,
            clock,
            thumbs: Thumbs::start(jpeg.clone(), cfg.writer_thread),
            jpeg,
            key,
            camera_id: ident.camera_id,
            key_stamp,
            hasher,
            log,
            log_error: None,
            live: cfg.live.clone(),
            bus: Arc::new(Bus::default()),
            shared: Arc::new(Shared {
                speaker_volume: AtomicU32::new(settings_speaker),
                ..Shared::default()
            }),
            writers,
            encoder,
            heat_step: 0,
            last_au: HashMap::new(),
            faults: HashMap::new(),
            started_us: None,
            sets: VecDeque::new(),
            next_index: 1,
            rotate_at: None,
            force_rotate: false,
            lost_file_us: None,
            parking: false,
            acc: None,
            recording: true,
            stopped_full: false,
            rec_since: None,
            rec_error: None,
            card_error: None,
            fault_entry_us: None,
            windows: Vec::new(),
            moments: Vec::new(),
            gps: GpsState::default(),
            last_gps_log_s: 0,
            stamp_speed: String::new(),
            // What the share of time spent writing means depends on who paces the
            // write-back, and so does the line above which the card is slow.
            latency: LatencyMonitor::for_writeback(cfg.writeback),
            bytes_per_s: 0.0,
            last_rate: None,
            sd_present: true,
            card_check_us: None,
            loop_ok: true,
            sd_full: false,
            last_status: Status::default(),
            free_reported: None,
            space_known: None,
            space_pending: false,
            space_seed: false,
            space_card: 0,
            now: 0,
            last_space_check: 0,
            last_retention: 0,
            next_job: 1,
            leader_written_us: 0,
            slow_reported: false,
            video_out: None,
            ready_file: None,
            idle_since_us: None,
            gps_step_seen: None,
            gps_sets: 0,
            gps_agrees: false,
            video_layout: None,
            recovery: None,
            formatting: None,
            rear: Presence::default(),
            prompter: None,
            io,
            io_events,
            card_found: Arc::default(),
            card_more: false,
            card_tasks: 0,
            requests: VecDeque::new(),
            next_request: 0,
            reply: None,
            write_gates: HashMap::new(),
            writer_drops: DropCounters::new(),
            protected_bytes: 0,
            protected_pending: false,
            protected_dirty: true,
            protected_at: 0,
            protected_signed: 0,
            room_pending: false,
            loop_state: LoopState::default(),
            shares: ShareState::default(),
            stall: Default::default(),
            step: None,
            steps: Steps::default(),
            last_report_us: 0,
            report_uptime: crate::sys::uptime(),
            period_slow_inputs: 0,
            period_perf_impacts: 0,
            last_report: None,
            reported: Default::default(),
            feed_reported: [0; FEED_SLOTS],
            feed_last_error: Default::default(),
            last_clips: HashMap::new(),
            ledger: LedgerState {
                uptime: crate::sys::uptime(),
                ..LedgerState::default()
            },
            preflight: None,
            counters: Counters::default(),
            cfg,
        };
        e.mount()?;
        crate::runner::set_sound_recorded(e.settings.audio);
        e.apply_tuning();
        e.apply_rates();
        e.check_quota();
        e.log_result(booted);
        if let Some(why) = ident.problem {
            eprintln!("recorderd: device key: {why}");
            e.activity("fault", "recorderd", json!({"device_key": why}));
        }
        let signed = e.log.checkpoint(&at, valid, &e.key);
        e.log_result(signed);
        Ok(e)
    }

    /// The JPEG encoder (shared with the still handler of the socket).
    pub fn jpeg(&self) -> Arc<Mutex<Box<dyn JpegEncoder>>> {
        self.jpeg.clone()
    }

    /// The clock.
    pub fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    /// Device public key.
    pub fn device_public_key(&self) -> [u8; 32] {
        self.key.public_key()
    }

    /// `camera_id`.
    pub fn camera_id(&self) -> &str {
        &self.camera_id
    }

    /// The display's video layer (shell's `video` command); none in tests by default.
    pub fn set_video_out(&mut self, out: Box<dyn VideoOut>) {
        self.video_out = Some(out);
    }

    /// Rear presence debounce times and picture guard ([`crate::presence`]; tests).
    pub fn set_rear_presence(&mut self, cfg: PresenceConfig) {
        self.rear = Presence::new(cfg);
        self.rear_to_feeds();
        crate::runner::set_rear_absent(None);
    }

    /// Tells the feeds what the engine wants of the rear frames ([`crate::runner`]): whether
    /// they are recorded, and whether it waits for one though they are not (a rear stream
    /// with a fault, which only a frame ends).
    fn rear_to_feeds(&self) {
        crate::runner::set_rear_recorded(self.rear.records());
        let fault = self.faults.keys().any(|s| s.camera == Camera::Rear);
        crate::runner::set_rear_awaited(fault);
    }

    /// Whether the next input must not wait for the end of a batch (`engine_batch_ms`,
    /// [`crate::runner::run_threads`]), whatever it is: the card writer has a step of a
    /// request (a delete, Not an event, a mark, a photo), whose result is taken and whose
    /// next step is queued with an input; or an impact has begun, and the sample that ends
    /// its peak window protects the clips.
    pub fn takes_each_input(&self) -> bool {
        self.card_tasks > 0 || !self.requests.is_empty() || self.detector.in_impact()
    }

    /// Where the voice prompts go.
    pub fn set_prompter(&mut self, p: Box<dyn Prompter>) {
        self.prompter = Some(p);
    }

    /// Whether a rear camera is on the cable.
    pub fn rear_presence(&self) -> Rear {
        self.rear.state()
    }

    /// A file to create when the first main clip opens: the supervisor's "recording" gate
    /// (`/tmp/recorderd_rec`, as cardv's `/tmp/cardv_rec`), so Wi-Fi and camweb start once
    /// recording does instead of on their 20 s timeout. Without a card, or with recording
    /// off, it is created once frames have come for [`READY_IDLE_US`]: such a start is no
    /// failed one, which the supervisor would answer with the stock recorder.
    pub fn set_ready_file(&mut self, path: PathBuf) {
        self.ready_file = Some(path);
    }

    /// Creates the ready file, once.
    fn mark_ready(&mut self, why: &str, more: &str) {
        let Some(p) = self.ready_file.take() else {
            return;
        };
        eprintln!(
            "recorderd: {why} at uptime {} s{more}",
            crate::sys::uptime()
        );
        if let Err(e) = std::fs::write(&p, b"") {
            eprintln!("recorderd: ready file {}: {e}", p.display());
        }
    }

    /// The media comes through feed threads ([`crate::runner::run_threads`]): the ledger's
    /// `fed` and queue drops are theirs ([`crate::ledger::FEEDS`]). Without it (the merged
    /// simulation, which hands each access unit straight to the engine) what the engine
    /// received is what was fed.
    pub fn ledger_from_feeds(&mut self) {
        self.ledger.feeds = true;
    }

    /// Where the preflight keeps its facts (status `pipeline.preflight`).
    pub fn set_preflight(&mut self, report: crate::preflight::Report) {
        self.preflight = Some(report);
    }

    /// The zone file camweb keeps (docs/CONTRACTS.md "Camera clock"): its offset names the clips
    /// and stamps the burn-in from the start, also when it was changed in a cardv boot. Missing
    /// or invalid: the offset recorderd kept.
    pub fn set_zone_file(&mut self, path: PathBuf) {
        let Some(off) = dtt_core::clock::read_offset(&path) else {
            return;
        };
        if off != self.persist.utc_offset_s {
            let old = self.persist.utc_offset_s;
            self.persist.utc_offset_s = off;
            self.save_persist();
            self.activity(
                "time",
                "recorderd",
                json!({"utc_offset_s": [old, off], "source": "zone_file"}),
            );
        }
    }

    /// Waits until the card writer and the hasher have finished everything queued (tests,
    /// shutdown): the writer first (it passes the jobs on), then the hasher, then the writer
    /// again for the journal lines the hasher sent it.
    pub fn hasher_barrier(&self) {
        self.io.barrier();
        self.hasher.barrier();
        self.io.barrier();
    }

    /// Waits until the background recovery's thread has reported (tests, whose simulated time
    /// can end before the thread does).
    pub fn recovery_barrier(&mut self) {
        while self.recovery.as_ref().is_some_and(|p| p.done.is_some()) {
            self.poll_recovery();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Waits until the card writer has done everything queued and every request is answered
    /// (tests; the end of a stop, when all clips are closed).
    pub fn writer_barrier(&mut self) {
        loop {
            self.wait_writer();
            // A result that did not come: there is no writer any more.
            if self.card_tasks > 0 {
                return;
            }
            self.run_requests();
            if self.card_tasks == 0 && self.requests.is_empty() {
                return;
            }
        }
    }

    /// Waits until the card writer has done everything queued, and leaves it with nothing to
    /// do: a stop relies on that for its mark, a format because it empties the card. The next
    /// step of a request is not queued here: a stop closes its clips first.
    ///
    /// So the thumbnails the helper has encoded are queued before the wait, and after it
    /// only the writer's results are taken. Taken after it, as they were at first, a
    /// thumbnail's write went into the queue behind the barrier and ran beside the
    /// caller's own work on the card. A thumbnail that is encoded during the wait or after it
    /// is taken with the next input, under the name its clip set has then.
    fn wait_writer(&mut self) {
        self.poll_thumbs();
        loop {
            let t = Instant::now();
            self.io.barrier();
            self.step("barrier", t);
            self.poll_writer();
            // A lookup's result has more for the card writer to do.
            if !std::mem::take(&mut self.card_more) {
                break;
            }
        }
    }

    /// Records a named step of the input being handled (the slowest names a stall), and
    /// its time in the step's own row.
    fn step(&mut self, name: &'static str, t: Instant) {
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        self.steps.note(name, ms);
        if self.step.is_none_or(|(_, m)| ms > m) {
            self.step = Some((name, ms));
        }
    }

    /// Takes the card writer's results, then queues the thumbnails that have been encoded
    /// and the next step of a request (with every input).
    fn poll_io(&mut self) {
        self.poll_writer();
        self.poll_thumbs();
        self.run_requests();
    }

    /// Takes the card writer's results: fragments written, failures, loop passes, lookups.
    /// Queues nothing for the card that the caller's next barrier would not cover: a result
    /// that stops the recording ends with a barrier of its own, and what a lookup's result
    /// queues is waited for in the same barrier.
    fn poll_writer(&mut self) {
        while let Ok(ev) = self.io_events.try_recv() {
            match ev {
                IoEvent::Written {
                    stream,
                    id,
                    stat,
                    end_us,
                } => self.after_write(stream, id, stat, end_us.unwrap_or(self.now)),
                IoEvent::Failed {
                    stream,
                    id,
                    what,
                    message,
                } => {
                    if what == "open" {
                        // The file never opened: forget it, so the stream opens a file again
                        // at its next key frame (as a synchronous open failure did).
                        let dropped = self
                            .writers
                            .get_mut(&stream)
                            .filter(|w| w.cw.as_ref().is_some_and(|c| c.id == id))
                            .and_then(|w| w.set.take().zip(w.cw.take()));
                        if let Some((set, cw)) = dropped {
                            // Until the next file opens, this stream's frames are a card
                            // error's (the samples pending in `cw` are counted when it drops).
                            if let Some(w) = self.writers.get_mut(&stream) {
                                w.idle = Skip::WriteError;
                            }
                            if let Some(h) = &cw.hash {
                                self.hasher.send(Job::Cancel(h.job));
                            }
                            if let Some(s) = self.set_mut(set) {
                                s.files.retain(|f| f.rel != cw.rel);
                            }
                        }
                    } else if self
                        .writers
                        .get(&stream)
                        .is_some_and(|w| w.cw.as_ref().is_some_and(|c| c.id == id))
                    {
                        self.file_lost(stream);
                    }
                    self.write_error(&format!("{what} {}: {message}", stream.name()));
                }
                IoEvent::JournalFailed(message) => {
                    self.write_error(&format!("journal {message}"));
                }
                IoEvent::Room(card, r) => self.apply_room(card, r),
                IoEvent::Shares(card, total, out) => self.apply_shares(card, total, out),
                IoEvent::ProtectedBytes(b) => {
                    self.protected_bytes = b;
                    self.protected_pending = false;
                }
                IoEvent::Space(card, r) => {
                    self.space_pending = false;
                    // An error leaves nothing known: status leaves the space out, and the
                    // next loop pass reports the error.
                    if card == self.space_card {
                        self.space_known = r.ok().map(|sp| (sp, self.now));
                        self.space_seed = false;
                    }
                }
                IoEvent::Activity(kind, data) => self.activity(kind, "recorderd", data),
            }
        }
        self.poll_card();
    }

    /// Takes what lookups on the card found ([`Engine::look_on_card`]).
    fn poll_card(&mut self) {
        // One at a time, the lock not held: without the writer's thread handling one adds more.
        loop {
            let next = {
                let mut found = found_on_card(&self.card_found);
                if found.is_empty() {
                    return;
                }
                found.remove(0)
            };
            self.card_tasks = self.card_tasks.saturating_sub(1);
            match next {
                CardFound::Locked { moment, sets } => self.locked_on_card(moment, sets),
                CardFound::Spans {
                    set,
                    stream,
                    rel,
                    started_s,
                    spans,
                    last_s,
                } if !spans.is_empty() => {
                    let mut hash = self.live_hash(&set, stream, &rel);
                    hash.header.started_at = rfc3339_us(started_s * 1_000_000);
                    let closed_at = rfc3339_us((started_s + last_s + 1) * 1_000_000);
                    self.hash_closed(hash, &rel, &spans, closed_at);
                    self.card_more = true;
                }
                // Not a clip that can be hashed.
                CardFound::Spans { .. } => {}
                CardFound::Clips {
                    request,
                    clips,
                    failed,
                } => {
                    // Refused meanwhile, it has none left to do.
                    if let Some(r) = self.requests.iter_mut().find(|r| r.id == request)
                        && !r.clips.is_empty()
                    {
                        r.clips = clips;
                        r.failed.extend(failed);
                    }
                }
                CardFound::Clip {
                    request,
                    clip,
                    done,
                    stayed,
                    windows,
                } => {
                    self.windows.extend(windows);
                    self.names_stayed(&stayed);
                    self.clip_done(request, clip, done);
                }
                CardFound::Photo {
                    saved,
                    clip_id,
                    reply,
                } => {
                    let _ = reply.send(self.photo_done(saved, clip_id));
                }
            }
        }
    }

    /// Queues the thumbnails the helper has encoded for the card, each under the name its
    /// clip set has now: a protect since the clip opened has moved the set, and the write
    /// goes behind that rename in the card writer's order. A thumbnail whose clip set or
    /// clip is gone is dropped, on the card writer too (a delete or the loop took the clip:
    /// a thumbnail alone would list as a clip set).
    fn poll_thumbs(&mut self) {
        while let Some(t) = self.thumbs.take() {
            let main = StreamId {
                camera: t.camera,
                kind: StreamKind::Main,
            };
            let names = self
                .sets
                .iter()
                .find(|s| s.index == t.set)
                .filter(|_| self.sd_present && self.formatting.is_none())
                .and_then(|set| {
                    let clip = set.files.iter().find(|f| f.stream == main)?;
                    let base = set.base();
                    let thumb = rel_of(set.category, FolderKind::Thumbnail, t.camera, &base, "jpg");
                    Some((clip.rel.clone(), thumb))
                });
            let Some((clip, thumb)) = names else {
                self.thumbs.dropped();
                continue;
            };
            self.counters.thumbnails += 1;
            let root = self.cfg.sd_root.clone();
            self.io.run(THUMBNAIL_OP, move |_| {
                if !root.join(&clip).exists() {
                    return;
                }
                let p = root.join(thumb);
                if let Some(d) = p.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(p, t.jpeg);
            });
        }
    }

    /// Waits until the thumbnail helper has encoded what it was asked for, at most `limit`,
    /// and queues the writes (tests; the clean stop). False if it was still encoding.
    pub fn thumb_barrier(&mut self, limit: std::time::Duration) -> bool {
        let idle = self.thumbs.wait_idle(limit);
        self.poll_thumbs();
        idle
    }

    /// Manifests signed so far.
    pub fn manifests_signed(&self) -> u64 {
        self.hasher.stats().signed.load(Ordering::Relaxed)
    }

    /// Card recovery and pending manifests (at start and when a card is inserted).
    fn mount(&mut self) -> io::Result<()> {
        let root = self.cfg.sd_root.clone();
        self.sd_present = self.storage.mounted();
        if !self.sd_present {
            return Ok(());
        }
        if self.cfg.background_recovery {
            return self.mount_background(&root);
        }
        let report = crate::recovery::recover_at_start(&root, &self.cfg.data_dir)?;
        let completed = crate::incident::complete_pending(&root, &self.key, self.clock.as_ref())?;
        self.log_recovery(&report, &completed);
        let sets = crate::storage::scan_names(&root);
        self.next_index = crate::storage::next_index(&sets);
        make_stock_layout(self.storage.as_ref());
        Ok(())
    }

    /// [`Engine::mount`] with [`Config::background_recovery`]: the snapshot and the quick
    /// steps now (directory listings and renames, no file read), the rest on a thread. The
    /// snapshot is taken before this run opens a clip, so the thread only ever sees files that
    /// existed before (README "Card recovery").
    fn mount_background(&mut self, root: &Path) -> io::Result<()> {
        let t0 = std::time::Instant::now();
        let mark = crate::recovery::read_clean_mark(&self.cfg.data_dir);
        let mut prepared = crate::recovery::Report::default();
        let snap =
            crate::recovery::prepare(root, crate::recovery::Snapshot::take(root), &mut prepared)?;
        self.next_index = crate::storage::next_index(&snap.sets);
        let snap = Arc::new(snap);
        let (tx, rx) = mpsc::channel();
        let (root2, snap2, mark2) = (root.to_owned(), snap.clone(), mark.clone());
        let (key, clock) = (self.key.clone(), self.clock.clone());
        let storage = self.storage.clone();
        let spawned = std::thread::Builder::new()
            .name("card-recovery".into())
            .spawn(move || {
                crate::sys::set_thread_nice(10);
                // It reads whole clips while the first ones of this run are written.
                crate::sys::set_io_priority(crate::sys::IoPriority::BestEffortLow);
                make_stock_layout(storage.as_ref());
                let _ = tx.send(recover_snapshot(
                    &root2,
                    &snap2,
                    mark2,
                    &key,
                    clock.as_ref(),
                ));
            });
        if let Err(e) = spawned {
            // No thread: the whole pass now, as without background recovery.
            eprintln!("recorderd: card recovery thread: {e}; recovering before recording");
            let done = recover_snapshot(root, &snap, mark.clone(), &self.key, self.clock.as_ref());
            let pending = PendingRecovery {
                snapshot: snap,
                mark,
                prepared,
                done: None,
            };
            self.recovered(pending, done);
            return Ok(());
        }
        eprintln!(
            "recorderd: card snapshot: {} clip sets, {} temp files removed, {} files moved, {} ms; repairs continue while recording",
            snap.sets.len(),
            prepared.temp_removed,
            prepared.moved.len(),
            t0.elapsed().as_millis()
        );
        self.recovery = Some(PendingRecovery {
            snapshot: snap,
            mark,
            prepared,
            done: Some(rx),
        });
        Ok(())
    }

    /// The `recover` activity entry, when the pass changed anything.
    fn log_recovery(&mut self, report: &crate::recovery::Report, completed: &[String]) {
        if report.truncated.is_empty()
            && report.deleted.is_empty()
            && report.moved.is_empty()
            && completed.is_empty()
        {
            return;
        }
        self.activity(
            "recover",
            "recorderd",
            json!({"truncated": report.truncated, "deleted": report.deleted, "moved": report.moved,
                   "manifests_completed": completed, "temp_removed": report.temp_removed}),
        );
    }

    /// Takes the background recovery's result if it has come (once a second, and before a
    /// clean-stop mark).
    fn poll_recovery(&mut self) {
        let Some(done) = self.recovery.as_ref().and_then(|p| p.done.as_ref()) else {
            return;
        };
        let res = match done.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => RecoveryDone {
                report: Default::default(),
                repair: Err(io::Error::other(
                    "the recovery thread ended without a result",
                )),
                completed: Ok(Vec::new()),
                ms: 0,
            },
        };
        let p = self.recovery.take().expect("pending recovery");
        self.recovered(p, res);
    }

    /// Reports what the background recovery did.
    fn recovered(&mut self, p: PendingRecovery, done: RecoveryDone) {
        // It may have cut back or deleted a protected clip.
        self.protected_dirty = true;
        let (r, ms) = (done.report, done.ms);
        let completed = done.completed.unwrap_or_else(|e| {
            eprintln!("recorderd: card recovery: manifests: {e}");
            Vec::new()
        });
        eprintln!(
            "recorderd: card recovery (while recording): {} clips checked, {} skipped (closed before a clean stop or older), {} not recorderd's (left alone), {} cut back, {} deleted, {} manifests completed, {ms} ms",
            r.scanned,
            r.skipped,
            r.foreign,
            r.truncated.len(),
            r.deleted.len(),
            completed.len()
        );
        let all = crate::recovery::Report {
            moved: p.prepared.moved,
            temp_removed: p.prepared.temp_removed,
            ..r
        };
        self.log_recovery(&all, &completed);
        if let Err(e) = done.repair {
            eprintln!("recorderd: card recovery: {e}");
            // Kept for the clean stop, which repairs the snapshot itself. What was done until
            // here is logged.
            self.recovery = Some(PendingRecovery {
                done: None,
                prepared: Default::default(),
                ..p
            });
        }
    }

    /// Formats the whole card on a thread (FAT32, [`crate::storage::CARD_LABEL`]): nothing of
    /// recorderd's is open on it, the GPS log closed and the writer idle. Live view goes on;
    /// recording comes back with the card ([`Engine::poll_format`]). The caller has waited
    /// for the hasher: it has no file open, and what it sent the writer is done by the
    /// wait here. The writer keeps no journal open between two appends.
    fn start_format(&mut self, was_recording: bool) -> Value {
        self.io.run("gps log", |w| {
            w.gps = None;
            w.forget_journals();
        });
        self.wait_writer();
        self.sd_present = false;
        let storage = self.storage.clone();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("card-format".into())
            .spawn(move || {
                let _ = tx.send(storage.format(crate::storage::CARD_LABEL));
            });
        if let Err(e) = spawned {
            self.sd_present = self.storage.mounted();
            if was_recording {
                self.resume_when_card();
            }
            return err("unavailable", &format!("format thread: {e}"));
        }
        eprintln!(
            "recorderd: formatting the card as {}",
            crate::storage::CARD_LABEL
        );
        self.formatting = Some(PendingFormat {
            done: rx,
            resume: was_recording,
            started: Instant::now(),
        });
        ok(json!({"formatting": true}))
    }

    /// The format's end: the card is mounted again (or not), looked at as at a start, and
    /// recording resumes if it was on. A failure is a recording error the app shows.
    fn poll_format(&mut self) {
        self.end_format(false);
    }

    /// Waits for a running format to end, then handles it as [`Engine::poll_format`] (tests).
    pub fn format_barrier(&mut self) {
        self.end_format(true);
    }

    fn end_format(&mut self, wait: bool) {
        let Some(f) = &self.formatting else {
            return;
        };
        let gone = || Err(io::Error::other("the format thread ended without a result"));
        let res = if wait {
            f.done.recv().unwrap_or_else(|_| gone())
        } else {
            match f.done.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => gone(),
            }
        };
        let f = self.formatting.take().expect("pending format");
        let ms = f.started.elapsed().as_millis();
        if res.is_ok() {
            // Its snapshot named clips that are gone.
            self.recovery = None;
            self.sd_full = false;
        }
        self.protected_dirty = true;
        self.sets.clear();
        self.loop_card_changed();
        if let Err(e) = self.mount() {
            self.write_error(&format!("mount: {e}"));
        }
        if f.resume {
            self.resume_when_card();
        }
        match res {
            Ok(()) => eprintln!(
                "recorderd: card formatted as {} in {ms} ms",
                crate::storage::CARD_LABEL
            ),
            Err(e) => {
                eprintln!("recorderd: formatting the card failed after {ms} ms: {e}");
                let why = format!("Formatting the card failed: {e}");
                self.rec_error = Some(why.clone());
                self.bus
                    .send(Push::Event(EventKind::RecordingError { message: why }));
            }
        }
    }

    fn resume_recording(&mut self) {
        self.recording = true;
        self.stopped_full = false;
        self.card_error = None;
        // The next clip set's loop pass says so again if the card is still full.
        self.sd_full = false;
        self.rec_error = None;
        self.rotate_at = None;
        self.shared.recording.store(true, Ordering::Relaxed);
    }

    /// Records again if there is a card, else as soon as one is put in.
    fn resume_when_card(&mut self) {
        if self.sd_present {
            self.resume_recording();
        } else {
            self.stopped_full = true;
        }
    }

    /// The owner removed or released clips. If the full card had stopped the recording, a
    /// loop pass finds out whether there is room now (or a clip set the loop may delete for
    /// it): with room the recording resumes ([`Engine::apply_room`]).
    fn room_was_made(&mut self) {
        if self.stopped_full {
            self.ensure_space(false);
        }
    }

    fn now_str(&self) -> String {
        rfc3339_us(self.clock.utc_us_at(self.now.max(self.clock.mono_us())))
    }

    fn utc_at(&self, mono: u64) -> i64 {
        self.clock.utc_us_at(mono)
    }

    fn gps_at(&self) -> Option<String> {
        let (utc, at) = (self.gps.utc_s?, self.gps.utc_mono_us?);
        (self.now.saturating_sub(at) < 5_000_000)
            .then(|| rfc3339_us(utc * 1_000_000 + (self.now - at) as i64))
    }

    fn activity(&mut self, kind: &str, by: &str, data: Value) {
        let t = Instant::now();
        let at = self.now_str();
        let valid = self.clock.valid();
        let gps = self.gps_at();
        let res = self.log.append(&at, valid, gps, kind, by, data);
        self.log_result(res);
        if self.log.checkpoint_due() {
            let res = match self.log.rotate_if_due(&at, valid, &self.key) {
                // The first entry of the new file is signed.
                Ok(true) => Ok(String::new()),
                Ok(false) => self.log.checkpoint(&at, valid, &self.key),
                Err(e) => {
                    let _ = self.log.checkpoint(&at, valid, &self.key);
                    Err(e)
                }
            };
            self.log_result(res);
        }
        self.step("activity log", t);
    }

    /// The outcome of an entry for the activity log. One that is lost is reported (stderr,
    /// status) and stops nothing.
    fn log_result(&mut self, res: io::Result<String>) {
        self.log_error = res.err().map(|e| {
            eprintln!("recorderd: activity log: {e}");
            e.to_string()
        });
    }

    /// Handles one input.
    pub fn handle(&mut self, input: Input) {
        let t0 = Instant::now();
        let kind = match &input {
            Input::Video(_) => "video",
            Input::Audio(_) => "audio",
            Input::Motion(_) => "motion",
            Input::Gps(..) => "gps",
            Input::Pmu(..) => "pmu",
            Input::Tick(_) => "tick",
            Input::Heat(..) => "heat",
            Input::RearSignal(..) => "rear_signal",
            Input::Command(c, _) => c.name(),
            Input::FeedError { .. } => "feed_error",
        };
        self.step = None;
        self.poll_io();
        self.handle_inner(input);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if ms >= SLOW_INPUT_MS {
            self.counters.slow_inputs += 1;
            self.period_slow_inputs += 1;
        }
        if ms > self.stall.0.ms || ms > self.stall.1.ms {
            let what = match self.step {
                Some((step, _)) => format!("{kind}/{step}"),
                None => kind.to_owned(),
            };
            self.stall.0.note(ms, &what);
            self.stall.1.note(ms, &what);
        }
    }

    fn handle_inner(&mut self, input: Input) {
        match input {
            Input::Video(au) => {
                self.now = self.now.max(au.pts_us);
                self.on_video(au);
            }
            Input::Audio(f) => {
                self.now = self.now.max(f.pts_us);
                self.ledger.audio_received += 1;
                if self.settings.audio {
                    for w in self.writers.values_mut() {
                        if let Some(cw) = &mut w.cw {
                            cw.push_audio(&f);
                        }
                    }
                }
            }
            Input::Motion(s) => {
                self.now = self.now.max(s.mono_us);
                if let Some(i) = self.detector.push(&s) {
                    self.on_impact(i);
                }
            }
            Input::Gps(t, line) => {
                self.now = self.now.max(t);
                self.on_gps(t, &line);
            }
            Input::Pmu(t, ev) => {
                self.now = self.now.max(t);
                self.on_pmu(ev);
            }
            Input::Tick(t) => {
                self.now = self.now.max(t);
                self.on_tick();
            }
            Input::Heat(t, step) => {
                self.now = self.now.max(t);
                self.set_heat(step);
            }
            Input::RearSignal(t, status) => {
                self.now = self.now.max(t);
                let recorded = self.rear.records();
                // What the feed counted without sending it (`engine_batch_ms`).
                self.rear
                    .note_bytes(crate::runner::take_rear_kept_bytes() as usize);
                let change = self.rear.sample(self.now, status);
                // A rear that is not recorded uses no queue budget (crate::runner).
                self.rear_to_feeds();
                crate::runner::set_rear_absent(self.rear.absent().then_some(t));
                if recorded && !self.rear.records() {
                    self.close_rear();
                }
                if let Some(c) = change {
                    self.rear_changed(c);
                }
            }
            Input::Command(c, reply) => {
                self.reply = Some(reply);
                let v = self.command(c);
                if let Some(r) = self.reply.take() {
                    let _ = r.send(v);
                }
            }
            Input::FeedError { feed, error } => {
                if let Some(last) = self.feed_last_error.get_mut(feed) {
                    *last = Some(error);
                }
            }
        }
    }

    // ---- video and files -------------------------------------------------------------

    /// The stream that leads clip rotation: the first configured main stream that is not
    /// faulted. If the front channel fails, the rear keeps rotating clips (D18 in reverse: one
    /// camera's fault never stops the other).
    fn leader(&self) -> StreamId {
        let mains = self
            .cfg
            .streams
            .iter()
            .map(|s| s.stream)
            .filter(|s| s.kind == StreamKind::Main);
        mains
            .clone()
            .find(|s| !self.faults.contains_key(s))
            .or_else(|| mains.clone().next())
            .unwrap_or(StreamId::FRONT_MAIN)
    }

    /// Pushes the picture and encoder settings to the camera. Returns what failed, as
    /// `(setting id, reason)`; the rest is in effect.
    fn apply_tuning(&mut self) -> Vec<(String, String)> {
        let failed = self.encoder.tune(&self.settings.tuning());
        for (id, why) in &failed {
            eprintln!("recorderd: setting {id} not applied: {why}");
        }
        failed
    }

    /// Applies the heat policy to both main channels (D18: rates only, never off). The
    /// owner's bit rate is the ceiling: with no heat and not parked it applies as set; heat
    /// steps and parking only ever lower it.
    fn apply_rates(&mut self) {
        let t = crate::policy::targets(self.heat_step, self.parking);
        if self.heat_step > 0 || self.parking {
            self.ledger.rate_lowered = true;
        }
        for (stream, rate) in [
            (StreamId::FRONT_MAIN, t.front),
            (StreamId::REAR_MAIN, t.rear),
        ] {
            let ceiling = self.settings.bitrate_ceiling(stream);
            let bps = if self.heat_step == 0 && !self.parking {
                ceiling
            } else {
                rate.max_bitrate_bps.min(ceiling)
            };
            if self.writers.contains_key(&stream)
                && let Err(e) = self.encoder.set_rate(stream, bps, rate.fps)
            {
                eprintln!("recorderd: set_rate {}: {e}", stream.name());
            }
        }
    }

    /// A test quota (`--sd-quota-mb`) below what the loop needs is raised to the minimum
    /// ([`crate::storage::min_quota`]: 2.5 clip sets at the current mode's bit rates), at the
    /// start and when a setting changes: a smaller one fills before the loop can delete and
    /// recording stops (CAMERA-ISSUES R17). Logged to stderr and the activity log.
    fn check_quota(&mut self) {
        let Some(quota) = self.storage.quota() else {
            return;
        };
        let bps: u64 = self
            .cfg
            .streams
            .iter()
            .map(|s| self.settings.recorded_bps(s.stream))
            .sum();
        let clip_s = u64::from(self.settings.clip_length_s);
        let min = crate::storage::min_quota(bps / 8 * clip_s);
        if quota >= min {
            return;
        }
        self.storage.raise_quota(min);
        let (from_mb, to_mb) = (quota >> 20, min.div_ceil(1 << 20));
        eprintln!(
            "recorderd: sd quota {from_mb} MB is below 2.5 clip sets ({} Mbit/s, {clip_s} s clips); raised to {to_mb} MB",
            bps as f64 / 1e6
        );
        self.activity(
            "settings",
            "recorderd",
            json!({"sd_quota_mb": {"from": from_mb, "to": to_mb}, "reason": "below_loop_minimum", "bitrate_bps": bps, "clip_length_s": clip_s}),
        );
    }

    fn set_heat(&mut self, step: u8) {
        let step = step.min(3);
        if step != self.heat_step {
            self.heat_step = step;
            self.apply_rates();
        }
    }

    /// Stream liveness (once a second). A configured stream that delivers nothing for
    /// [`STREAM_TIMEOUT_US`] while recording is a fault: its file is closed (complete and
    /// synced), the event is reported, and its camera is restarted every
    /// [`RESTART_EVERY_US`] until frames come back: once for all of its streams, since a
    /// restart rebuilds the camera's whole chain. Nothing else stops.
    fn check_streams(&mut self) {
        if !self.recording || !self.sd_present {
            return;
        }
        let started = *self.started_us.get_or_insert(self.now);
        let streams: Vec<StreamId> = self.cfg.streams.iter().map(|s| s.stream).collect();
        for s in streams {
            // A stream whose frames reach the feed but wait in (or drop from) a full queue is
            // alive: the engine is behind, not the encoder (CAMERA-ISSUES R13).
            let last = self
                .last_au
                .get(&s)
                .copied()
                .unwrap_or(started)
                .max(crate::runner::arrived_us(s));
            if self.now.saturating_sub(last) < STREAM_TIMEOUT_US {
                continue;
            }
            let new_fault = !self.faults.contains_key(&s);
            let last_restart = self
                .faults
                .iter()
                .filter(|(f, _)| f.camera == s.camera)
                .filter_map(|(_, f)| f.last_restart_us)
                .max();
            let restart_due =
                last_restart.is_none_or(|t| self.now.saturating_sub(t) >= RESTART_EVERY_US);
            if new_fault {
                self.counters.faults += 1;
                if let Some(cw) = self.writers.get_mut(&s).and_then(|w| w.cw.take()) {
                    self.close_writer(s, cw);
                }
                // What comes back before the stream joins the next clip set is the fault's.
                if let Some(w) = self.writers.get_mut(&s) {
                    w.idle = Skip::Fault;
                }
                let msg = format!(
                    "{} camera: no video from the {} stream; restarting the channel",
                    s.camera.api_name(),
                    s.name()
                );
                self.activity(
                    "fault",
                    "recorderd",
                    json!({"stream": s.name(), "state": "lost"}),
                );
                self.bus
                    .send(Push::Event(EventKind::RecordingError { message: msg }));
                self.faults.insert(
                    s,
                    Fault {
                        since_us: self.now,
                        last_restart_us: last_restart,
                    },
                );
                self.rear_to_feeds();
            }
            if restart_due {
                self.counters.restarts += 1;
                if let Err(e) = self.encoder.restart(s) {
                    eprintln!("recorderd: restart {}: {e}", s.name());
                }
                for (_, f) in self.faults.iter_mut().filter(|(f, _)| f.camera == s.camera) {
                    f.last_restart_us = Some(self.now);
                }
            }
        }
    }

    // ---- rear presence (crate::presence) ----------------------------------------------

    /// Closes the rear files (complete and synced, as at a fault): the camera went, or the
    /// first decision is pending. The pipeline keeps running.
    fn close_rear(&mut self) {
        for s in [StreamId::REAR_MAIN, StreamId::REAR_LOW] {
            if let Some(cw) = self.writers.get_mut(&s).and_then(|w| w.cw.take()) {
                self.close_writer(s, cw);
            }
            // Back on the cable, the rear starts a file at its key frame like at a start.
            if let Some(w) = self.writers.get_mut(&s) {
                w.idle = Skip::NoFile;
            }
            // The next frame written follows no other, also when the frames until then stay
            // in the feed.
            self.ledger.streams[slot(s)].file_pts.reset();
        }
    }

    /// A rear presence decision. Not connected: no rear file opens (the open one was closed
    /// when the frames stopped counting) and the status says `absent`. Connected: the rear
    /// joins the open clip set at its next key frame if it has no file in it yet; otherwise a
    /// new set starts at the front's next key frame, as a stream back from a fault does (one
    /// file per stream and set).
    fn rear_changed(&mut self, c: Change) {
        eprintln!(
            "recorderd: rear camera {} (was {}): decoder status {}, rear stream {} B/s{}",
            c.to.name(),
            c.from.name(),
            c.status,
            c.bytes_per_s,
            if c.by_picture {
                "; connected by its picture, not the status"
            } else {
                ""
            }
        );
        self.shared
            .rear_absent
            .store(c.to == Rear::NotConnected, Ordering::Relaxed);
        self.activity(
            "camera",
            "recorderd",
            json!({"camera": "rear", "state": c.to.name(), "decoder_status": c.status,
                   "bytes_per_s": c.bytes_per_s, "by_picture": c.by_picture}),
        );
        if c.to == Rear::Connected {
            let in_set = self.sets.back().is_some_and(|s| {
                s.end_us.is_none() && s.files.iter().any(|f| f.stream.camera == Camera::Rear)
            });
            if in_set {
                self.force_rotate = true;
            }
        }
        if let Some(id) = self.rear.prompt(&c, self.now)
            && let Some(p) = self.prompter.as_mut()
        {
            p.say(id);
        }
    }

    /// Counts an access unit that does not go into a clip ([`crate::ledger`]). Where nothing
    /// was being recorded for the stream, the next frame written follows no other.
    fn skip(&mut self, stream: StreamId, why: Skip) {
        let l = &mut self.ledger.streams[slot(stream)];
        l.skipped[why as usize] += 1;
        if !why.is_loss() {
            l.file_pts.reset();
        }
    }

    fn on_video(&mut self, au: AccessUnit) {
        self.ledger.streams[slot(au.stream)].received += 1;
        self.last_au.insert(au.stream, au.pts_us);
        if au.stream == StreamId::REAR_MAIN {
            self.rear.note_bytes(au.data.len());
        }
        if let Some(f) = self.faults.remove(&au.stream) {
            let lost_s = (au.pts_us.saturating_sub(f.since_us)) as f64 / 1e6;
            self.activity(
                "fault",
                "recorderd",
                json!({"stream": au.stream.name(), "state": "recovered", "lost_s": lost_s}),
            );
            // Rejoin with a new clip set (this stream's file of the current set is closed).
            self.force_rotate = true;
            self.rear_to_feeds();
        }
        // Live view has this access unit already: the feed of its stream published it before
        // it came into the queue (crate::live).
        let params = if au.key { key_params(&au.data) } else { None };
        if !self.recording || !self.sd_present {
            if self.ready_file.is_some() && au.stream == self.leader() {
                let since = *self.idle_since_us.get_or_insert(au.pts_us);
                if au.pts_us.saturating_sub(since) >= READY_IDLE_US {
                    self.mark_ready(
                        "started without recording",
                        " (no card, or recording is off)",
                    );
                }
            }
            self.skip(au.stream, Skip::NotRecording);
            return;
        }
        // No rear camera on the cable (or not decided yet): its frames are the decoder's
        // no-signal picture, nothing to record (crate::presence). Before the writer budget:
        // they use none of it and are not counted as drops.
        if au.stream.camera == Camera::Rear && !self.rear.records() {
            self.skip(au.stream, Skip::RearNotRecorded);
            return;
        }
        // The card writer's budget: what it cannot take is dropped from the files GOP by GOP,
        // low-resolution streams first (live view already has the access unit).
        if self.writers.contains_key(&au.stream) {
            let limit = match au.stream.kind {
                StreamKind::Low => self.cfg.writer_bytes / 8 * crate::writer::LOW_EIGHTHS,
                StreamKind::Main => self.cfg.writer_bytes,
            };
            let room = self.io.queued_bytes() + au.data.len() as u64 <= limit;
            let v = self
                .write_gates
                .entry(au.stream)
                .or_default()
                .admit(au.key, room);
            if v != Verdict::Keep {
                self.writer_drops.count(slot(au.stream), v);
                self.skip(au.stream, Skip::WriterDrop);
                return;
            }
        }
        let leader = self.leader();
        if au.stream == leader && au.key {
            let due = self.rotate_at.is_none_or(|t| au.pts_us >= t);
            if due || self.force_rotate {
                self.force_rotate = false;
                if !self.new_set(au.pts_us) {
                    // No room (recording stopped), or the card did not say how much.
                    let why = if self.recording {
                        Skip::WriteError
                    } else {
                        Skip::NotRecording
                    };
                    self.skip(au.stream, why);
                    return;
                }
            }
        }
        let Some(current) = self
            .sets
            .back()
            .filter(|s| s.end_us.is_none())
            .map(|s| s.index)
        else {
            self.skip(au.stream, Skip::NoFile);
            return;
        };
        let at = self.now_str();
        let mut changed_params = false;
        let mut to_close = None;
        let mut open_new = false;
        {
            let Some(w) = self.writers.get_mut(&au.stream) else {
                self.skip(au.stream, Skip::NoFile);
                return;
            };
            if let Some(p) = &params {
                if w.params.as_ref().is_some_and(|old| old.0 != p.0) {
                    changed_params = true;
                }
                w.params = Some(p.clone());
            }
            if au.key && (w.set != Some(current) || changed_params) {
                to_close = w.cw.take();
                open_new = w.params.is_some() && !changed_params;
            }
        }
        if let Some(cw) = to_close {
            self.close_writer(au.stream, cw);
        }
        if changed_params {
            // New parameter sets mid-set: a new clip set (names must stay unique). This key
            // frame and what follows until the stream joins that set are not written.
            self.force_rotate = true;
            if let Some(w) = self.writers.get_mut(&au.stream) {
                w.set = None;
                w.idle = Skip::ParamsRotate;
            }
            self.ledger.streams[slot(au.stream)].params_changed += 1;
            self.skip(au.stream, Skip::ParamsRotate);
            return;
        }
        // Why this stream has no file, if it has none (a fault, new parameter sets, a card
        // error; else it only waits for its key frame).
        let idle = self
            .writers
            .get(&au.stream)
            .map_or(Skip::NoFile, |w| w.idle);
        // A stream that already wrote a file in this set (closed at a fault) rejoins at the
        // next set.
        let already = self
            .sets
            .iter()
            .find(|s| s.index == current)
            .is_some_and(|s| s.files.iter().any(|f| f.stream == au.stream));
        if open_new && already {
            self.skip(au.stream, idle);
            return;
        }
        if open_new && let Err(e) = self.open_writer(au.stream, current, au.pts_us, &at) {
            self.write_error(&format!("open {}: {e}", au.stream.name()));
            if let Some(w) = self.writers.get_mut(&au.stream) {
                w.idle = Skip::WriteError;
            }
            self.skip(au.stream, Skip::WriteError);
            return;
        }
        let t = Instant::now();
        self.set_sync_role(au.stream, leader, au.pts_us);
        let (id, res, cut) = match self.writers.get_mut(&au.stream).and_then(|w| w.cw.as_mut()) {
            Some(cw) => {
                let res = cw.push_video(au.pts_us, au.key, &au.data, &at);
                (cw.id, res, cw.take_cut_ms())
            }
            None => {
                self.skip(au.stream, idle);
                return;
            }
        };
        self.step("fragment", t);
        // The cut alone, apart from the rest of `push_video` that `fragment` also holds.
        if let Some(ms) = cut {
            self.steps.note("cut", ms);
        }
        match res {
            Ok(stat) => {
                // In the clip: the first sample of a new file continues the stream's times
                // across the seam.
                let l = &mut self.ledger.streams[slot(au.stream)];
                l.admitted += 1;
                l.file_pts.note(au.pts_us, open_new);
                if let Some(stat) = stat {
                    self.after_write(au.stream, id, stat, au.pts_us);
                }
            }
            Err(e) => {
                // Not taken (the fragment before it failed: its samples are counted by the
                // clip or the writer).
                self.skip(au.stream, Skip::WriteError);
                self.file_lost(au.stream);
                self.write_error(&format!("write {}: {e}", au.stream.name()));
            }
        }
    }

    /// Before a sample goes into `stream`'s file: who counts that file's fragments toward
    /// its next sync ([`SyncRole`]). The stream that leads rotation leads the syncs. The
    /// others are led while it has a file open and is giving frames
    /// ([`Engine::leader_leads`]), and count for themselves while it does not (a fault, a
    /// card error, its key frame not yet come, a sensor that went silent a moment ago): one
    /// camera's trouble never leaves the other's file unsynced. When the leader's next
    /// fragment is the one that syncs, it is given the files to sync behind its own
    /// ([`Engine::burst_others`]).
    ///
    /// A file that was led and is not any more had its written fragments waiting for a
    /// burst that will not come: they are synced now, not at its next fragment (up to a
    /// second later). Without this a protected rear clip had up to 3 s unsynced when the
    /// front went silent, where it had 1 s before the bursts: it waited out
    /// [`crate::clip::LED_GRACE`] or the 2 s until the silence is called a fault.
    fn set_sync_role(&mut self, stream: StreamId, leader: StreamId, pts_us: u64) {
        let role = if stream == leader {
            SyncRole::Lead
        } else if self.leader_leads(leader, pts_us) {
            SyncRole::Led
        } else {
            SyncRole::Alone
        };
        let Some(cw) = self.writers.get_mut(&stream).and_then(|w| w.cw.as_mut()) else {
            return;
        };
        let was = std::mem::replace(&mut cw.role, role);
        match role {
            SyncRole::Lead if cw.cut_will_sync(pts_us) => {
                let protected = cw.protected;
                let others = self.burst_others(stream, protected);
                if let Some(cw) = self.writers.get_mut(&stream).and_then(|w| w.cw.as_mut()) {
                    cw.set_burst(others);
                }
            }
            // Unless this very sample cuts a fragment that syncs the file anyway.
            SyncRole::Alone
                if was == SyncRole::Led && cw.unsynced() > 0 && !cw.cut_will_sync(pts_us) =>
            {
                self.counters.leader_silent_syncs += 1;
                if let Err(e) = cw.sync() {
                    self.write_error(&format!("sync {}: {e}", stream.name()));
                }
            }
            _ => {}
        }
    }

    /// Whether `leader`'s bursts can be counted on by a file that gets a sample of time
    /// `pts_us`: it has a file open, and its newest frame is no older than
    /// [`LEADER_SILENT_US`]. A frame that reached its feed counts though the engine has not
    /// come to it yet (as for the liveness check: an engine that is behind is not a stream
    /// that stopped). A leader whose frames come and are dropped at the card writer's queue
    /// still leads by this; its bursts do not come either, and the files it leads fall back
    /// on [`crate::clip::LED_GRACE`].
    fn leader_leads(&self, leader: StreamId, pts_us: u64) -> bool {
        if !self.writers.get(&leader).is_some_and(|w| w.cw.is_some()) {
            return false;
        }
        let newest = self
            .last_au
            .get(&leader)
            .copied()
            .unwrap_or(0)
            .max(crate::runner::arrived_us(leader));
        pts_us.saturating_sub(newest) <= LEADER_SILENT_US
    }

    /// The files the leader's burst syncs behind its own, in the order the card writer
    /// takes them: the other main file, then the low-resolution ones. A file with nothing
    /// handed to the writer since its last sync is left out. A low-resolution companion
    /// keeps the loop's count while its set is protected and the leader syncs every
    /// fragment: it is in every second burst, by the same count it would sync itself on
    /// ([`ClipWriter::sync_every`]). Each file named counts again from here: its
    /// fragments queued so far run before the leader's and are synced by this burst.
    fn burst_others(&mut self, leader: StreamId, protected: bool) -> [u64; BURST_OTHERS] {
        let mut ids = [0; BURST_OTHERS];
        let mut n = 0;
        for s in [
            StreamId::FRONT_MAIN,
            StreamId::REAR_MAIN,
            StreamId::FRONT_LOW,
            StreamId::REAR_LOW,
        ] {
            if s == leader {
                continue;
            }
            let Some(cw) = self.writers.get_mut(&s).and_then(|w| w.cw.as_mut()) else {
                continue;
            };
            let due = if protected && s.kind == StreamKind::Low {
                cw.sync_every()
            } else {
                1
            };
            if cw.unsynced() >= due && n < BURST_OTHERS {
                ids[n] = cw.id;
                n += 1;
                cw.burst_queued();
            }
        }
        ids
    }

    /// A fragment of `stream` is written to the writer's file `id`.
    fn after_write(&mut self, stream: StreamId, id: u64, stat: WriteStat, end_us: u64) {
        if stream.kind == StreamKind::Main && self.card_error.is_some_and(|at| id > at) {
            self.card_error = None;
            eprintln!("recorderd: the card takes writes again");
        }
        self.counters.fragments += 1;
        self.counters.bytes += stat.bytes as u64;
        // The writer timed the write, its sync and the card hook (`Storage::after_write`).
        // A write that waited for the write-back of earlier slices waited for the card, as
        // one that synced did: both are judged by the share of time spent writing, not by
        // how long a single one took.
        let waited = stat.synced || stat.wait_ms > 0.0;
        self.latency.record(stat.latency_ms, self.now, waited);
        let p95 = self.latency.p95();
        self.shared
            .write_latency_us
            .store((p95 * 1000.0) as u64, Ordering::Relaxed);
        self.shared
            .sd_slow
            .store(self.latency.slow(), Ordering::Relaxed);
        if self.latency.slow() && !self.slow_reported {
            self.slow_reported = true;
            self.counters.slow_reports += 1;
            self.bus.send(Push::Event(EventKind::Storage {
                level: "warning".into(),
                reason: "slow_writes".into(),
                free_bytes: None,
            }));
        } else if !self.latency.slow() {
            self.slow_reported = false;
        }
        // Bit rate over all streams, for the loop's headroom.
        match self.last_rate {
            Some((t0, b0)) if self.now > t0 + 5_000_000 => {
                let rate = (self.counters.bytes - b0) as f64 / ((self.now - t0) as f64 / 1e6);
                self.bytes_per_s = if self.bytes_per_s == 0.0 {
                    rate
                } else {
                    0.7 * self.bytes_per_s + 0.3 * rate
                };
                self.last_rate = Some((self.now, self.counters.bytes));
            }
            None => self.last_rate = Some((self.now, self.counters.bytes)),
            _ => {}
        }
        if stream == self.leader() {
            self.leader_written_us = end_us;
            self.complete_windows();
        }
    }

    /// A write or sync of `stream`'s open file failed. The card writer takes nothing more for
    /// that file until it is closed, so for a main stream the next clip set is brought
    /// forward to the leader's next key frame: every stream's file is closed and opened
    /// again there, as at any seam. At most once per [`LOST_FILE_RETRY_US`], so a dead card
    /// does not start a clip set at every key frame; a failure within that time brings the
    /// next set forward to its end.
    fn file_lost(&mut self, stream: StreamId) {
        if stream.kind != StreamKind::Main {
            return;
        }
        let at = self
            .lost_file_us
            .map_or(self.now, |t| self.now.max(t + LOST_FILE_RETRY_US));
        if self.rotate_at.is_some_and(|t| at < t) {
            self.rotate_at = Some(at);
            self.lost_file_us = Some(at);
        }
    }

    /// A card error. Recording goes on (the next set or fragment retries); an error is also
    /// an activity `fault` entry, so the log shows why clips are missing, but not each one
    /// of a card that keeps failing ([`FAULT_ENTRY_EVERY_US`]).
    fn write_error(&mut self, msg: &str) {
        self.counters.write_errors += 1;
        eprintln!("recorderd: {msg}");
        if ["open", "write", "sync"].iter().any(|w| msg.starts_with(w)) {
            self.card_error = Some(self.io.next_id());
        }
        if self
            .fault_entry_us
            .is_none_or(|t| self.now.saturating_sub(t) >= FAULT_ENTRY_EVERY_US)
        {
            self.fault_entry_us = Some(self.now);
            self.activity("fault", "recorderd", json!({"sd": "error", "message": msg}));
        }
        self.bus.send(Push::Event(EventKind::Storage {
            level: "critical".into(),
            reason: "write_error".into(),
            free_bytes: None,
        }));
        self.bus.send(Push::Event(EventKind::RecordingError {
            message: msg.to_owned(),
        }));
    }

    /// Starts a clip set at `pts`. False if there is no room.
    fn new_set(&mut self, pts: u64) -> bool {
        let t = Instant::now();
        // A new set is when the loop looks toward the reserve again.
        self.loop_state.reserve_waits = false;
        self.shares.dirty = true;
        if !self.ensure_space(true) {
            return false;
        }
        self.check_device_key();
        if let Some(prev) = self.sets.back_mut()
            && prev.end_us.is_none()
        {
            prev.end_us = Some(pts);
        }
        self.emit_saved();
        let clip_us = u64::from(self.settings.clip_length_s) * 1_000_000;
        self.rotate_at = Some(pts + clip_us);
        let utc_s = self.utc_at(pts).div_euclid(1_000_000);
        let local = unix_to_local(utc_s + self.persist.utc_offset_s);
        // Protected from the start if a pending window reaches into it, and not before: a
        // moment may be marked for a time to come.
        let reaches = move |w: &Window| w.to_us >= pts as i64 && w.from_us < (pts + clip_us) as i64;
        let covering = self
            .windows
            .iter()
            .filter(|w| reaches(w))
            .min_by_key(|w| matches!(w.kind, WindowKind::Moment(_)));
        let (category, type_code, reason) = match (covering, self.parking) {
            (Some(w), _) => (Category::Event, "EV".to_owned(), Some(w.reason.clone())),
            (None, true) if !self.kept_full(Category::Parking) => {
                (Category::Parking, "PA".to_owned(), None)
            }
            (None, _) => (Category::Normal, "NO".to_owned(), None),
        };
        let set = SetRec {
            index: self.next_index,
            local,
            start_us: pts,
            end_us: None,
            category,
            type_code,
            reason,
            files: Vec::new(),
            saved_sent: false,
        };
        self.next_index = (self.next_index + 1) % 1_000_000;
        let id = set.id();
        for w in self.windows.iter_mut().filter(|w| reaches(w)) {
            w.clip_ids.insert(id.clone());
        }
        self.sets.push_back(set);
        while self.sets.len() > 6 {
            self.sets.pop_front();
        }
        self.counters.sets += 1;
        let root = self.cfg.sd_root.clone();
        self.io.run("gps log", move |w| {
            if w.gps.is_none() {
                w.gps = GpsLog::create(&root).ok();
            }
        });
        self.step("new_set", t);
        true
    }

    /// Signs with camweb's device key: a factory reset replaces `device.json`, and the phone
    /// that is paired after it knows the new key only. One `stat` at each clip set's start.
    /// Manifests begun before are finished with the key they name ([`Hasher::set_key`]).
    fn check_device_key(&mut self) {
        let stamp = crate::identity::stamp(&self.cfg.data_dir);
        // While there is no file the reset is not done.
        if stamp.is_none() || stamp == self.key_stamp {
            return;
        }
        self.key_stamp = stamp;
        let id = match crate::identity::reload(&self.cfg.data_dir) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("recorderd: device key: {e}; signing with the one before");
                return;
            }
        };
        self.camera_id = id.camera_id;
        if id.device_key.key_id() == self.key.key_id() {
            return;
        }
        self.key = Arc::new(id.device_key);
        self.hasher.set_key(self.key.clone());
        eprintln!("recorderd: new device key {}", self.key.key_id());
        // The activity log's checkpoints are one key's in one file, as at a start.
        let (at, valid) = (self.now_str(), self.clock.valid());
        let res = self.log.rotate_if_due(&at, valid, &self.key);
        self.log_result(res.map(|_| String::new()));
    }

    fn set_mut(&mut self, index: u32) -> Option<&mut SetRec> {
        self.sets.iter_mut().find(|s| s.index == index)
    }

    fn open_writer(
        &mut self,
        stream: StreamId,
        set_index: u32,
        pts: u64,
        at: &str,
    ) -> io::Result<()> {
        let t = Instant::now();
        let set = self
            .sets
            .iter()
            .find(|s| s.index == set_index)
            .cloned()
            .ok_or(io::ErrorKind::NotFound)?;
        let base = set.base();
        let rel = rel_of(
            set.category,
            folder_kind(stream),
            stream.camera,
            &base,
            "mp4",
        );
        let abs = self.cfg.sd_root.join(&rel);
        let (ps, sps) = self.writers[&stream]
            .params
            .clone()
            .ok_or(io::ErrorKind::InvalidData)?;
        // Protected from its first byte: every fragment goes to the hasher as it is written.
        let hash = (set.protected() && stream.kind == StreamKind::Main)
            .then(|| self.live_hash(&set, stream, &rel));
        let audio = self.cfg.audio.clone().filter(|_| self.settings.audio);
        let mut writer_cfg = self.cfg.writer;
        writer_cfg.fps = self.writers[&stream].info.fps;
        let mut cw = ClipWriter::create_with(
            self.io.clone(),
            stream,
            &abs,
            &rel,
            ps,
            sps,
            audio,
            writer_cfg,
            pts,
            hash,
            at,
        )?;
        cw.protected = set.protected();
        if stream.kind == StreamKind::Main {
            // The picture of this moment, encoded off this thread and off the card writer;
            // its bytes are queued for the card when they come ([`Engine::poll_thumbs`]).
            self.thumbs.ask(set_index, stream.camera);
        }
        if let Some(s) = self.set_mut(set_index) {
            s.files.push(FileRec {
                stream,
                rel: rel.clone(),
                spans: Vec::new(),
                open: true,
            });
        }
        let w = self.writers.get_mut(&stream).expect("writer");
        w.cw = Some(cw);
        w.set = Some(set_index);
        w.idle = Skip::NoFile;
        if stream.kind == StreamKind::Main && self.ready_file.is_some() {
            // The boot-to-recording mark (README "Boot to recording").
            self.mark_ready("first clip open", &format!(" ({rel})"));
        }
        self.step("open_writer", t);
        Ok(())
    }

    fn clock_info(&self) -> ClockInfo {
        let now_utc = self.utc_at(self.now);
        let gps = self
            .gps
            .utc_s
            .zip(self.gps.utc_mono_us)
            .filter(|(_, at)| self.now.saturating_sub(*at) < 5_000_000);
        let gps_now_us = gps.map(|(utc, at)| utc * 1_000_000 + (self.now - at) as i64);
        ClockInfo {
            camera_utc: rfc3339_us(now_utc),
            camera_valid: self.clock.valid(),
            camera_source: self.persist.time_source.clone(),
            gps_utc: gps_now_us.map(rfc3339_us),
            camera_minus_gps_ms: gps_now_us.map(|g| (now_utc - g) / 1000),
        }
    }

    /// A new hasher job for the main file `rel` of a protected set: its id, where its journal
    /// and manifest go and what they say about the clip.
    fn live_hash(&mut self, set: &SetRec, stream: StreamId, rel: &str) -> LiveHash {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let dir = self
            .cfg
            .sd_root
            .join(set.category.folder())
            .join(camera_folder(FolderKind::Hashes, stream.camera));
        let manifest = (
            dir.join(format!("{name}.manifest.json")),
            dir.join(format!("{name}.manifest.sig")),
        );
        let journal = journal_path(&manifest.0);
        let header = JournalHeader {
            v: 1,
            camera_id: self.camera_id.clone(),
            device_key_id: self.key.key_id(),
            clip_id: set.id(),
            reason: set.reason.clone().unwrap_or_else(|| "manual".into()),
            path: rel.to_owned(),
            time_valid: self.clock.valid(),
            started_at: rfc3339_us(self.utc_at(set.start_us)),
            clock: Some(self.clock_info()),
        };
        // The journal itself is created by the card writer when the job starts: after the
        // clip's create, or after a protect's renames queued before it.
        let job = self.next_job;
        self.next_job += 1;
        LiveHash {
            job,
            journal,
            manifest,
            header,
        }
    }

    fn close_writer(&mut self, stream: StreamId, cw: ClipWriter) {
        let t = Instant::now();
        let at = self.now_str();
        let rel = cw.rel.clone();
        let protected = cw.protected;
        let id = cw.id;
        let job = cw.hash.as_ref().map(|h| h.job);
        let set_index = self.writers.get(&stream).and_then(|w| w.set);
        let mut spans = Vec::new();
        match cw.close(&at) {
            Ok(c) => {
                let (hash, stat) = (c.hash, c.stat);
                spans = c.spans;
                self.counters.files_closed += 1;
                if c.frames.missing() > 1 {
                    let f = &c.frames;
                    eprintln!(
                        "recorderd: clip {rel}: {} of {} frames written ({} missing, {} gaps, longest {} ms)",
                        f.written,
                        f.expected,
                        f.missing(),
                        f.gaps,
                        f.longest_gap_ms
                    );
                }
                self.last_clips.insert(stream, (rel.clone(), c.frames));
                if let Some(s) = stat {
                    self.after_write(stream, id, s, self.now);
                }
                if let Some(h) = hash {
                    // After the close on the writer: the hasher finishes what it has not
                    // hashed yet from the card, then signs.
                    self.io.to_hasher(Job::Finish {
                        id: h.job,
                        journal: h.journal,
                        manifest: h.manifest,
                        header: Box::new(h.header),
                        closed_at: at,
                    });
                }
            }
            Err(e) => {
                // No manifest now: the journal on the card completes it at the next start.
                if let Some(job) = job {
                    self.hasher.send(Job::Cancel(job));
                }
                self.write_error(&format!("close {rel}: {e}"));
            }
        }
        if let Some(i) = set_index
            && let Some(s) = self.set_mut(i)
            && let Some(f) = s.files.iter_mut().find(|f| f.rel == rel)
        {
            f.open = false;
            f.spans = spans;
        }
        if let Some(w) = self.writers.get_mut(&stream) {
            w.set = None;
        }
        if protected {
            // Its final size is on the card with the close.
            self.protected_dirty = true;
        }
        self.emit_saved();
        self.step("close_writer", t);
    }

    /// `clip_saved` for protected sets whose files are all closed.
    fn emit_saved(&mut self) {
        let mut out = Vec::new();
        for s in self.sets.iter_mut() {
            if s.protected()
                && !s.saved_sent
                && s.end_us.is_some()
                && !s.files.is_empty()
                && s.files.iter().all(|f| !f.open)
            {
                s.saved_sent = true;
                out.push((s.id(), s.category.folder().to_owned()));
            }
        }
        for (clip_id, category) in out {
            self.bus
                .send(Push::Event(EventKind::ClipSaved { clip_id, category }));
        }
    }

    // ---- space ------------------------------------------------------------------------

    /// The card's space without `statvfs` on the engine thread: the last reading taken on
    /// the card writer (a loop pass's, or a read queued for the engine), less what the
    /// recording wrote since. `None` until the first reading (the start, another card, an
    /// error), and a read is queued then. On FAT, `statvfs` waits for the lock a deletion
    /// holds, and the first one after a mount counts the whole FAT (1.1 to 2.6 s on the
    /// camera): the engine read it at every clip set start and in every status reply, and
    /// the first clip set start after a boot took 1.07 to 1.2 s (22 Dec). A reading older
    /// than [`SPACE_FRESH_US`] is read again on the card writer, and serves until then.
    fn space_estimate(&mut self) -> Option<Space> {
        // Until then, the preflight's reading of the boot card (its own thread, at the
        // start), so status does not leave the space out while the first one is counted. Not
        // with a quota: the preflight reads the whole card.
        if self.space_known.is_none()
            && self.space_card == 0
            && self.storage.quota().is_none()
            && let Some(sp) = self.preflight_space()
        {
            self.space_known = Some((sp, self.now));
            self.space_seed = true;
        }
        let fresh = match self.space_known {
            None => true,
            Some((_, at)) => self.space_seed || self.now.saturating_sub(at) >= SPACE_FRESH_US,
        };
        if fresh && self.sd_present && !self.space_pending && !self.room_pending {
            self.space_pending = true;
            self.counters.space_writer_reads += 1;
            let storage = self.storage.clone();
            let card = self.space_card;
            self.io.run(SPACE_OP, move |w| {
                w.emit(IoEvent::Space(
                    card,
                    storage.space().map_err(|e| e.to_string()),
                ));
            });
        }
        let (sp, at) = self.space_known?;
        let written = if self.recording {
            (self.bytes_per_s * self.now.saturating_sub(at) as f64 / 1e6) as u64
        } else {
            0
        };
        Some(Space {
            total_bytes: sp.total_bytes,
            free_bytes: sp.free_bytes.saturating_sub(written),
        })
    }

    /// The card's space as the preflight read it at the start, once it has.
    fn preflight_space(&self) -> Option<Space> {
        let report = self.preflight.as_ref()?.lock().ok()?;
        let card = report.as_ref()?.get("card")?;
        Some(Space {
            total_bytes: card.get("total_bytes")?.as_u64()?,
            free_bytes: card.get("free_bytes")?.as_u64()?,
        })
    }

    fn open_paths(&self) -> HashSet<String> {
        self.writers
            .values()
            .filter_map(|w| w.cw.as_ref().map(|c| c.rel.clone()))
            .collect()
    }

    /// Frees space for the loop. `starting`: before a new clip set. False when recording must
    /// stop (free space below the floor and nothing deletable).
    ///
    /// The pass itself ([`crate::storage::make_room`]: one `statvfs`, and only when space
    /// is short a listing of names and the deletions) runs on the card writer; its result
    /// comes back as an event. Only at the floor does a new set wait for it.
    ///
    /// The pass also works toward the reserve (5 % of the card), one clip set at a time,
    /// and only while that leaves ten minutes of closed loop footage on the card
    /// ([`crate::storage::reserve_keeps`]). After a pass that found nothing it may delete
    /// for the reserve, the passes ask for `need` only until the next set starts: a card
    /// full of protected clips is not listed every 10 s for space the recording does not
    /// need.
    fn ensure_space(&mut self, starting: bool) -> bool {
        let t = Instant::now();
        self.last_space_check = self.now;
        let policy = LoopPolicy {
            floor_bytes: FLOOR_BYTES,
            clip_us: u64::from(self.settings.clip_length_s) * 1_000_000,
        };
        let need = policy.need(self.bytes_per_s);
        self.loop_state.need_bytes = need;
        if !self.room_pending {
            self.room_pending = true;
            let open = self.open_paths();
            let storage = self.storage.clone();
            // Toward the reserve too, but never into the loop's last minutes.
            let keep = crate::storage::reserve_keeps(policy.clip_us);
            self.loop_state.keep_sets = keep;
            let reserve = (!self.loop_state.reserve_waits).then_some(keep);
            let card = self.space_card;
            let shares = self.settings.card_shares();
            let newest = self.sets_in_memory();
            let before_job = self.next_job;
            self.io.run(LOOP_OP, move |w| {
                // Files the writer has open now count too (the engine's list is older).
                let mut open = open;
                open.extend(w.open_rels());
                let r = crate::storage::make_room_beside(
                    storage.as_ref(),
                    need,
                    reserve,
                    &open,
                    shares.parking.is_set(),
                )
                .and_then(|mut out| {
                    // Nothing normal is left: what the owner lets be overwritten goes before
                    // the recording stops.
                    if !out.ok && shares.any() {
                        let at = crate::cardspace::Look {
                            root: storage.root(),
                            shares,
                            total_bytes: out.total_bytes,
                            set_bytes: 0,
                            open: &open,
                            newest: &newest,
                        };
                        let mut delete =
                            |s: &ClipSet| delete_share(w, storage.root(), s, before_job);
                        crate::cardspace::squeeze(
                            storage.as_ref(),
                            need,
                            &at,
                            &mut out,
                            &mut delete,
                        )?;
                    }
                    Ok(out)
                })
                .map_err(|e| e.to_string());
                w.emit(IoEvent::Room(card, r));
            });
        }
        self.poll_io();
        let mut ok = true;
        if starting {
            // Nothing known yet (the start): the set starts, and the pass queued above,
            // ahead of its files on the card writer, stops the recording if the card is full
            // of what it may not delete ([`Engine::apply_room`]).
            match self.space_estimate() {
                Some(sp) if sp.free_bytes < FLOOR_BYTES => {
                    if self.room_pending {
                        // At the floor: the pass decides whether a set may start, and its
                        // reading is the one judged.
                        self.io.barrier();
                        self.poll_io();
                    }
                    let free = self.space_estimate().map_or(0, |s| s.free_bytes);
                    if free < FLOOR_BYTES {
                        self.sd_full = true;
                        if self.recording {
                            self.stop_recording_full();
                        }
                        ok = false;
                    }
                }
                _ => {}
            }
        }
        self.step("loop", t);
        ok && self.recording
    }

    /// The clip sets still in memory, by their name without the type code.
    fn sets_in_memory(&self) -> HashSet<String> {
        self.sets
            .iter()
            .filter_map(|s| s.base().get(2..).map(str::to_owned))
            .collect()
    }

    /// Queues a look at the owner's shares ([`crate::cardspace::look`]) if one is due. None
    /// without a share, while a card is checked after the start or formatted, and before its
    /// size is known.
    fn look_at_shares(&mut self) {
        let shares = self.settings.card_shares();
        if !shares.any() {
            self.shares.last = None;
            self.shares.told = false;
            return;
        }
        if !self.shares.dirty
            || self.shares.pending
            || !self.sd_present
            || self.formatting.is_some()
            || self.recovery.is_some()
        {
            return;
        }
        let Some((space, _)) = self.space_known else {
            return;
        };
        self.shares.dirty = false;
        self.shares.pending = true;
        let total_bytes = space.total_bytes;
        let set_bytes = (self.bytes_per_s * f64::from(self.settings.clip_length_s)) as u64;
        let (root, open) = (self.cfg.sd_root.clone(), self.open_paths());
        let (newest, sizes) = (self.sets_in_memory(), self.shares.sizes.clone());
        let (card, before_job) = (self.space_card, self.next_job);
        self.io.run("card shares", move |w| {
            let mut open = open;
            open.extend(w.open_rels());
            let at = crate::cardspace::Look {
                root: &root,
                shares,
                total_bytes,
                set_bytes,
                open: &open,
                newest: &newest,
            };
            let mut sizes = sizes.lock().unwrap_or_else(|e| e.into_inner());
            let mut delete = |s: &ClipSet| delete_share(w, &root, s, before_job);
            let out = crate::cardspace::look(&at, &mut sizes, &mut delete);
            w.emit(IoEvent::Shares(card, total_bytes, out));
        });
    }

    /// The result of a look at the shares.
    fn apply_shares(&mut self, card: u32, total: u64, out: crate::cardspace::Outcome) {
        self.shares.pending = false;
        if card != self.space_card {
            self.shares.dirty = true;
            return;
        }
        self.shares.dirty |= out.more;
        if !out.deleted.is_empty() {
            self.protected_dirty = true;
            self.activity(
                "delete",
                "recorderd",
                json!({"card_space": true, "ids": out.deleted}),
            );
        }
        if out.complete {
            self.shares.total_bytes = total;
            self.shares.last = Some(out);
        }
        let full = self.kept_full(Category::Event);
        if full && !self.shares.told {
            self.bus.send(Push::Event(EventKind::Storage {
                level: "warning".into(),
                reason: "event_space_full".into(),
                free_bytes: None,
            }));
        }
        self.shares.told = full;
    }

    /// Whether new clips of `category` are saved as normal ones: its old ones are kept, and
    /// its share is full or the normal clips are down to the minutes the loop keeps.
    fn kept_full(&self, category: Category) -> bool {
        let share = self.settings.card_shares().of(category);
        let used = self.shares.last.as_ref().map(|o| match category {
            Category::Event => o.event,
            _ => o.parking,
        });
        share.is_set()
            && share.keep
            && (used.is_some_and(|u| u.full) || self.loop_state.reserve_held)
    }

    /// Status `pipeline.card_space`: `null` without a share.
    fn shares_json(&self) -> Value {
        let shares = self.settings.card_shares();
        if !shares.any() {
            return Value::Null;
        }
        let kind = |c: Category, used: fn(&crate::cardspace::Outcome) -> crate::cardspace::Used| {
            let share = shares.of(c);
            let last = self.shares.last.as_ref();
            share.is_set().then(|| {
                json!({
                    "limit_bytes": last.map(|_| share.limit(self.shares.total_bytes)),
                    "used_bytes": last.map(|o| used(o).bytes),
                    "keep": share.keep,
                    "saved_as_normal": self.kept_full(c),
                })
            })
        };
        json!({
            "event": kind(Category::Event, |o| o.event),
            "parking": kind(Category::Parking, |o| o.parking),
        })
    }

    /// Another card, or this one emptied: what the loop knew of its reserve is void, and
    /// if it is held short of it again that is written down again.
    fn loop_card_changed(&mut self) {
        self.space_known = None;
        self.space_seed = false;
        self.space_card = self.space_card.wrapping_add(1);
        self.card_error = None;
        self.loop_state.reserve_waits = false;
        self.loop_state.reserve_held = false;
        self.loop_state.held_logged = false;
        self.shares.last = None;
        self.shares.dirty = true;
    }

    /// The result of a loop pass.
    fn apply_room(&mut self, card: u32, r: Result<LoopOutcome, String>) {
        self.room_pending = false;
        let out = match r {
            Ok(o) => o,
            Err(e) => {
                self.space_known = None;
                self.write_error(&format!("space: {e}"));
                return;
            }
        };
        if card == self.space_card {
            self.space_seed = false;
            self.space_known = Some((
                Space {
                    total_bytes: out.total_bytes,
                    free_bytes: out.free_bytes,
                },
                self.now,
            ));
        }
        self.counters.loop_passes += 1;
        self.counters.loop_listings += u64::from(out.listed);
        self.counters.loop_deleted += out.deleted.len() as u64;
        self.counters.loop_deleted_for_reserve += u64::from(out.for_reserve);
        self.loop_state.reserve_bytes = out.reserve_bytes;
        self.loop_state.free_bytes = out.free_bytes;
        if out.reserve_blocked {
            self.loop_state.reserve_waits = true;
            self.loop_state.reserve_held = true;
            self.loop_state.loop_sets = out.loop_sets;
        } else if out.for_reserve > 0 || out.free_bytes >= out.reserve_bytes {
            self.loop_state.reserve_held = false;
        }
        if out.reserve_blocked && !self.loop_state.held_logged {
            // Once for a card: after this it is the card's ordinary state, clip set after
            // clip set. Recording is not affected, so it is no event for the app.
            self.loop_state.held_logged = true;
            let keep = self.loop_state.keep_sets;
            eprintln!(
                "recorderd: loop: {} MB free of a reserve of {} MB, and {} closed loop clip sets on the card: the reserve leaves the newest {keep}, so the card stays short of it",
                out.free_bytes >> 20,
                out.reserve_bytes >> 20,
                out.loop_sets
            );
            self.activity(
                "loop",
                "recorderd",
                json!({"reserve": "held", "loop_sets": out.loop_sets, "keep_sets": keep,
                       "free_bytes": out.free_bytes, "reserve_bytes": out.reserve_bytes}),
            );
        }
        if !out.deleted.is_empty() {
            // Loop deletions are routine: one activity entry per pass, not per clip.
            let mut detail = json!({"loop": true, "ids": out.deleted, "freed_bytes": out.freed});
            if out.for_reserve > 0 {
                detail["for_reserve"] = json!(out.for_reserve);
            }
            self.activity("delete", "recorderd", detail);
        }
        // Everything below is judged against `need` alone: the reserve is spare room, and
        // a card that cannot give it is neither low on space nor a reason to stop.
        let was_ok = self.loop_ok;
        self.loop_ok = out.ok;
        if !out.ok && was_ok {
            self.bus.send(Push::Event(EventKind::Storage {
                level: if out.free_bytes < FLOOR_BYTES {
                    "critical"
                } else {
                    "warning"
                }
                .into(),
                reason: "low_space".into(),
                free_bytes: Some(out.free_bytes),
            }));
        }
        let below_floor = out.free_bytes < FLOOR_BYTES;
        self.sd_full = below_floor;
        if below_floor && out.exhausted && self.recording {
            self.stop_recording_full();
        } else if !below_floor
            && self.stopped_full
            && card == self.space_card
            && self.sd_present
            && self.formatting.is_none()
        {
            eprintln!(
                "recorderd: the card has room again ({} MB free): recording resumes",
                out.free_bytes >> 20
            );
            self.resume_recording();
            self.activity(
                "record",
                "recorderd",
                json!({"state": "start", "reason": "sd_room"}),
            );
        }
    }

    // ---- events -----------------------------------------------------------------------

    fn on_impact(&mut self, i: Impact) {
        self.counters.impacts += 1;
        // A performance run's launches and stops are not collisions: only a harder pulse
        // protects meanwhile. Marks still protect.
        if !i.parking
            && i.g_peak < crate::perfcard::PERF_RUN_IMPACT_G
            && crate::perfcard::PERF_RUN.load(Ordering::Relaxed)
        {
            self.counters.impacts_in_perf_run += 1;
            self.period_perf_impacts += 1;
            return;
        }
        // No space left for event clips, and the old ones are kept: the clips stay normal ones,
        // and the event says that none was saved.
        if self.kept_full(Category::Event) {
            self.counters.impacts_unsaved += 1;
            self.bus.send(Push::Event(EventKind::Gsensor {
                g_peak: f64::from((i.g_peak * 100.0).round() / 100.0),
                parking: i.parking,
                clip_ids: Vec::new(),
            }));
            return;
        }
        let pre = u64::from(self.settings.event_pre_s) * 1_000_000;
        let post = u64::from(self.settings.event_post_s) * 1_000_000;
        let reason = if i.parking { "parking" } else { "gsensor" };
        self.add_window(Window {
            from_us: i.at_us as i64 - pre as i64,
            to_us: (i.at_us + post) as i64,
            reason: reason.into(),
            kind: WindowKind::Impact(i),
            clip_ids: BTreeSet::new(),
            on_card: None,
        });
    }

    fn add_window(&mut self, mut w: Window) {
        let open_end = self
            .rotate_at
            .map_or(i64::MAX, |t| t as i64 + LATE_KEY_US as i64);
        let hits: Vec<u32> = self
            .sets
            .iter()
            .filter(|s| s.overlaps(w.from_us, w.to_us))
            // The set being recorded ends at its rotation, give or take a key frame.
            .filter(|s| s.end_us.is_some() || w.from_us < open_end)
            .map(|s| s.index)
            .collect();
        for idx in hits {
            if let Some(id) = self.protect(idx, &w.reason) {
                w.clip_ids.insert(id);
            }
        }
        self.windows.push(w);
        self.complete_windows();
    }

    /// Windows whose post part has been written: emit their event.
    fn complete_windows(&mut self) {
        let (done_at, all) = (self.leader_written_us as i64, !self.recording);
        self.complete_if(|w| w.to_us <= done_at || all);
    }

    /// Emits the events of the windows `done` is true of, but of none the card writer still
    /// looks for clips of.
    fn complete_if(&mut self, done: impl Fn(&Window) -> bool) {
        let (done, keep): (Vec<Window>, Vec<Window>) = self
            .windows
            .drain(..)
            .partition(|w| w.on_card.is_none() && done(w));
        self.windows = keep;
        for w in done {
            // Final ids: sets renamed after the window started carry their current id.
            let ids: Vec<String> = self
                .sets
                .iter()
                .filter(|s| s.overlaps(w.from_us, w.to_us) && s.protected())
                .map(SetRec::id)
                .chain(
                    w.clip_ids
                        .iter()
                        .filter(|id| id.starts_with("Event/"))
                        .cloned(),
                )
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            match w.kind {
                WindowKind::Impact(i) => self.bus.send(Push::Event(EventKind::Gsensor {
                    g_peak: f64::from((i.g_peak * 100.0).round() / 100.0),
                    parking: i.parking,
                    clip_ids: ids,
                })),
                WindowKind::Moment(id) => {
                    if let Some(m) = self.moments.iter_mut().find(|m| m.moment_id == id) {
                        m.state = "saved".into();
                        m.clip_ids = ids.clone();
                    }
                    self.bus.send(Push::Event(EventKind::MomentMarked {
                        moment_id: id,
                        clip_ids: ids,
                    }));
                }
            }
        }
    }

    /// Moves a set into `Event` as `EV` and starts hashing its main files. Returns the new clip
    /// id. Marked moments are `EV` on the card too, as cardv's locked clips: stock cardv counts
    /// only its own prefixes as recordings, so an `MK` file would be one of its "other files"
    /// (CAMERA-ISSUES R16). `reason` (`gsensor`, `parking`, `marked`) goes into the manifest
    /// and the activity log. A set already in `Event` keeps its reason (API.md §9.1).
    fn protect(&mut self, index: u32, reason: &str) -> Option<String> {
        let set = self.sets.iter().find(|s| s.index == index)?.clone();
        if set.protected() {
            return Some(set.id());
        }
        let old_id = set.id();
        let mut new = set.clone();
        new.category = Category::Event;
        new.type_code = "EV".to_owned();
        new.reason = Some(reason.to_owned());
        let new_base = new.base();
        let root = self.cfg.sd_root.clone();
        let t = Instant::now();
        // The moves run on the card writer, after everything queued for these files (a clip
        // still being created is created first); the engine's names change now.
        let mut thumbs = Vec::new();
        for cam in [Camera::Front, Camera::Rear] {
            let from = rel_of(set.category, FolderKind::Thumbnail, cam, &set.base(), "jpg");
            let to = rel_of(
                Category::Event,
                FolderKind::Thumbnail,
                cam,
                &new_base,
                "jpg",
            );
            thumbs.push((from, to));
        }
        let mut moves = Vec::new();
        for f in new.files.iter_mut() {
            let to = rel_of(
                Category::Event,
                folder_kind(f.stream),
                f.stream.camera,
                &new_base,
                "mp4",
            );
            if let Some(w) = self.writers.get_mut(&f.stream)
                && let Some(cw) = &mut w.cw
                && cw.rel == f.rel
            {
                cw.rel = to.clone();
                cw.abs = root.join(&to);
                cw.protected = true;
            }
            moves.push((f.rel.clone(), to.clone()));
            f.rel = to;
        }
        {
            let root = root.clone();
            self.io.run("protect", move |w| {
                for (from, to) in thumbs {
                    if root.join(&from).exists() {
                        crate::writer::rename_on(w, &root, &from, &to);
                    }
                }
                let mut dirs = HashSet::new();
                for (from, to) in moves {
                    if crate::writer::rename_on(w, &root, &from, &to) {
                        for p in [&from, &to] {
                            if let Some(d) = root.join(p).parent() {
                                dirs.insert(d.to_owned());
                            }
                        }
                    }
                }
                for d in &dirs {
                    crate::sys::sync_dir(d);
                }
            });
        }
        self.protected_dirty = true;
        *self.set_mut(index)? = new.clone();
        // Hashing: open main files from memory from now on (what is written already is read
        // back), closed ones wholly by read-back. All of it behind the moves above.
        for f in new.files.clone() {
            if f.stream.kind != StreamKind::Main {
                continue;
            }
            let hash = self.live_hash(&new, f.stream, &f.rel);
            let open_writer = self
                .writers
                .get_mut(&f.stream)
                .and_then(|w| w.cw.as_mut())
                .filter(|cw| cw.rel == f.rel);
            match open_writer {
                Some(cw) => cw.start_hash(hash),
                None => self.hash_closed(hash, &f.rel, &f.spans, self.now_str()),
            }
        }
        let id = new.id();
        self.step("protect", t);
        self.activity(
            "protect",
            "recorderd",
            json!({"from": old_id, "to": id, "reason": reason}),
        );
        Some(id)
    }

    /// Hashes the closed clip `rel` by read-back, `spans` being its init segment and its
    /// fragments, and signs its manifest.
    fn hash_closed(&self, hash: LiveHash, rel: &str, spans: &[(u64, u64)], closed_at: String) {
        let abs = self.cfg.sd_root.join(rel);
        let spans = spans
            .iter()
            .enumerate()
            .map(|(i, (o, l))| (i as u64, *o, *l))
            .collect();
        self.io.journal(JournalOp::Open {
            job: hash.job,
            path: hash.journal.clone(),
            header: Box::new(hash.header.clone()),
            media: abs.clone(),
            clip: None,
        });
        self.io.to_hasher(Job::Start {
            id: hash.job,
            file: abs,
            clip: None,
            spans,
        });
        self.io.to_hasher(Job::Finish {
            id: hash.job,
            journal: hash.journal,
            manifest: hash.manifest,
            header: Box::new(hash.header),
            closed_at,
        });
    }

    /// Has the card writer protect the clips of marked moment `moment` that are not in
    /// memory: of the time `from` to `to` (Unix seconds), before the oldest set there, or
    /// before this start.
    fn look_on_card(&mut self, moment: u64, from: i64, to: i64) {
        let known: HashSet<String> = self
            .sets
            .iter()
            .filter_map(|s| s.base().get(2..).map(str::to_owned))
            .collect();
        let offset = self.persist.utc_offset_s;
        let local = (from.saturating_add(offset), to.saturating_add(offset));
        let clip_s = i64::from(self.settings.clip_length_s);
        let (root, found) = (self.cfg.sd_root.clone(), self.card_found.clone());
        self.card_tasks += 1;
        self.io.run("find clips", move |w| {
            let sets = lock_on_card(w, &root, local, (clip_s, offset), &known);
            found_on_card(&found).push(CardFound::Locked { moment, sets });
        });
    }

    /// The card writer has protected `sets` for `moment`: their hashing, their events, and
    /// the answer to who asked.
    fn locked_on_card(&mut self, moment: u64, sets: Vec<CardSet>) {
        let mut ids = Vec::new();
        for c in sets {
            let id = c.set.id();
            ids.push(id.clone());
            let Some(from) = c.from else {
                continue;
            };
            self.protected_dirty = true;
            self.activity(
                "protect",
                "recorderd",
                json!({"from": from, "to": id, "reason": "marked"}),
            );
            self.bus.send(Push::Event(EventKind::ClipSaved {
                clip_id: id,
                category: c.set.category.folder().to_owned(),
            }));
            // One clip at a time, so that the recording's writes go between.
            for f in &c.set.files {
                let (root, found) = (self.cfg.sd_root.clone(), self.card_found.clone());
                let (set, f, started_s) = (c.set.clone(), f.clone(), c.started_s);
                self.card_more = true;
                self.card_tasks += 1;
                self.io.run("read clip", move |_| {
                    let (spans, last_s) = closed_spans(&root.join(&f.rel)).unwrap_or_default();
                    found_on_card(&found).push(CardFound::Spans {
                        set,
                        stream: f.stream,
                        rel: f.rel,
                        started_s,
                        spans,
                        last_s,
                    });
                });
            }
        }
        let Some(at) = self
            .windows
            .iter()
            .position(|w| matches!(w.kind, WindowKind::Moment(m) if m == moment))
        else {
            return;
        };
        let w = &mut self.windows[at];
        w.clip_ids.extend(ids);
        let asked = w.on_card.take().and_then(|l| l.reply);
        let reply = if w.clip_ids.is_empty() && w.to_us <= self.now as i64 {
            self.windows.remove(at);
            self.moments.retain(|m| m.moment_id != moment);
            err("not_found", NO_CLIP)
        } else {
            marked(moment)
        };
        if let Some(r) = asked {
            let _ = r.send(reply);
        }
        self.complete_windows();
    }

    // ---- requests to the card writer ----------------------------------------------------

    /// Takes a request and gives the first steps to the card writer. The command's reply goes
    /// out when the request is done; a caller without one (tests) gets it from here, and
    /// waits.
    fn request(&mut self, mut r: CardRequest) -> Value {
        let (reply, answer) = self.answer_later();
        r.reply = Some(reply);
        self.requests.push_back(r);
        self.run_requests();
        self.answer(answer)
    }

    /// Takes the reply of the command being handled, to answer it later. If it was not asked
    /// for with one: another, and where that comes out.
    fn answer_later(&mut self) -> (mpsc::Sender<Value>, Option<mpsc::Receiver<Value>>) {
        match self.reply.take() {
            Some(r) => (r, None),
            None => {
                let (tx, rx) = mpsc::channel();
                (tx, Some(rx))
            }
        }
    }

    /// What a command returns whose reply was taken ([`Engine::answer_later`]).
    fn answer(&mut self, answer: Option<mpsc::Receiver<Value>>) -> Value {
        let Some(rx) = answer else {
            // Nobody reads it.
            return Value::Null;
        };
        self.writer_barrier();
        rx.try_recv()
            .unwrap_or_else(|_| err("unavailable", "The card writer stopped."))
    }

    /// Gives the card writer the next step of the oldest request, if it has none, and answers
    /// a request that is done. With every input, so between two steps the writer takes what
    /// the recording queued meanwhile: 500 clips in one task would hold it for minutes.
    ///
    /// One step at a time also keeps the order of the requests: a mark's lookup never sees a
    /// clip that an older Not an event has yet to release.
    fn run_requests(&mut self) {
        loop {
            // Without the writer's thread a step's result is there at once.
            self.poll_card();
            if self.card_tasks > 0 {
                return;
            }
            let Some(r) = self.requests.front_mut() else {
                return;
            };
            if let Some(look) = r.look.take() {
                self.card_tasks += 1;
                self.io.run("find clips", look);
            } else if let Some(clip) = r.clips.pop_front() {
                let (request, delete) = (r.id, matches!(r.ask, Ask::Delete));
                self.change_clip(request, clip, delete);
            } else if let Some(r) = self.requests.pop_front() {
                self.request_done(r);
            }
        }
    }

    /// One step of a request: `clip` is deleted, or goes back to `Normal`.
    fn change_clip(&mut self, request: u64, mut clip: CardClip, delete: bool) {
        let (root, found) = (self.cfg.sd_root.clone(), self.card_found.clone());
        let before_job = self.next_job;
        self.card_tasks += 1;
        let name = if delete { "delete" } else { "not an event" };
        self.io.run(name, move |w| {
            let done = if delete {
                delete_on_card(w, &root, &mut clip, before_job)
            } else {
                all_moved(&unprotect_on_card(w, &root, &clip.files, before_job))
            };
            found_on_card(&found).push(CardFound::Clip {
                request,
                clip,
                done,
                stayed: Vec::new(),
                windows: Vec::new(),
            });
        });
    }

    /// The card writer has done a clip of a request, or could not.
    fn clip_done(&mut self, request: u64, clip: CardClip, done: Result<u64, Value>) {
        self.protected_dirty = true;
        let Some(r) = self.requests.iter_mut().find(|r| r.id == request) else {
            return;
        };
        let bytes = match done {
            Ok(b) => b,
            Err(e) => {
                r.failed.insert(clip.key, e);
                return;
            }
        };
        let (kind, data) = if matches!(r.ask, Ask::Delete) {
            r.deleted.push(clip.key.clone());
            let data = json!({"target": clip.key, "files": clip.files, "bytes": bytes,
                              "protected": clip.protected});
            ("delete", data)
        } else {
            let to = format!("Normal/NO{}", clip.key.get(8..).unwrap_or(""));
            r.moved.insert(clip.key.clone(), json!(to));
            ("not_event", json!({"from": clip.key, "to": to}))
        };
        let by = r.by.clone();
        self.activity(kind, &by, data);
    }

    /// Every clip of a request is done: the event, the loop's look at the room, the answer.
    fn request_done(&mut self, r: CardRequest) {
        self.shares.dirty = true;
        let v = match r.ask {
            Ask::Mark { moment, from, to } => return self.look_on_card(moment, from, to),
            Ask::NotEvent => {
                if !r.moved.is_empty() {
                    let moved = r
                        .moved
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
                        .collect();
                    self.bus.send(Push::Event(EventKind::NotEvent { moved }));
                    self.room_was_made();
                }
                json!({"moved": r.moved, "failed": r.failed})
            }
            Ask::Delete => {
                if !r.deleted.is_empty() {
                    self.room_was_made();
                }
                json!({"deleted": r.deleted, "failed": r.failed})
            }
        };
        if let Some(reply) = r.reply {
            let _ = reply.send(ok(v));
        }
    }

    /// No further step of any request: the card is gone or about to be emptied. What was done
    /// stays in the answers, the rest has failed with `code`.
    fn refuse_requests(&mut self, code: &str, message: &str) {
        let mut marks = Vec::new();
        for r in &mut self.requests {
            r.look = None;
            for c in r.clips.drain(..) {
                r.failed.insert(c.key, failure(code, message));
            }
            if let Ask::Mark { moment, .. } = r.ask {
                marks.push(moment);
            }
        }
        self.requests.retain(|r| !matches!(r.ask, Ask::Mark { .. }));
        for moment in marks {
            self.locked_on_card(moment, Vec::new());
        }
        self.run_requests();
    }

    // ---- GPS and PMU ------------------------------------------------------------------

    /// Clock discipline (docs/CONTRACTS.md "Camera clock"): a fix sets a clock that was never
    /// set, and steps one more than [`dtt_core::clock::GPS_STEP_S`] off once a second fix agrees
    /// (a single bad sentence never moves a set clock). The first fix of a run that agrees with
    /// the clock makes GPS its source, without a step. `t` is when the fix's sentence arrived.
    fn gps_discipline(&mut self, t: u64, utc: i64) {
        let clock_s = self.clock.utc_us_at(t).div_euclid(1_000_000);
        if !dtt_core::clock::gps_step(clock_s, utc) {
            self.gps_step_seen = None;
            // Not a receiver whose own time is years out, which never steps the clock either.
            let agrees = (utc - clock_s).abs() <= dtt_core::clock::GPS_STEP_S;
            if agrees && !self.gps_agrees {
                self.gps_agrees = true;
                if self.persist.time_source != "gps" {
                    self.persist.time_source = "gps".into();
                    self.save_persist();
                }
            }
            return;
        }
        let d = utc - clock_s;
        let set = !self.clock.valid();
        if !set && !self.gps_step_seen.is_some_and(|p| (p - d).abs() <= 1) {
            self.gps_step_seen = Some(d);
            return;
        }
        self.gps_step_seen = None;
        if !self.clock.set_utc_us(t, utc * 1_000_000) {
            return;
        }
        self.gps_sets += 1;
        self.persist.time_source = "gps".into();
        self.save_persist();
        let mut data = json!({"source": "gps", "utc": rfc3339_us(utc * 1_000_000)});
        if !set {
            data["step_s"] = json!(d);
        }
        self.activity("time", "recorderd", data);
        self.bus.send(Push::Clock {
            utc: rfc3339_us(utc * 1_000_000),
            source: "gps".into(),
        });
    }

    fn on_gps(&mut self, t: u64, line: &str) {
        let rmc = self.gps.apply(t, line);
        self.post_speed();
        if !rmc {
            return;
        }
        let (Some(utc), Some(lat), Some(lon)) = (self.gps.utc_s, self.gps.lat, self.gps.lon) else {
            return;
        };
        self.gps_discipline(t, utc);
        if utc != self.last_gps_log_s {
            self.last_gps_log_s = utc;
            let clip = self
                .writers
                .get(&self.leader())
                .and_then(|w| w.cw.as_ref())
                .map(|c| c.rel.rsplit('/').next().unwrap_or("").to_owned())
                .unwrap_or_default();
            let line = crate::gps::log_line(
                utc,
                lat,
                lon,
                self.gps.speed_mps.unwrap_or(0.0),
                self.gps.heading_deg.unwrap_or(0.0),
                self.detector.take_log_sample(),
                &clip,
            );
            self.io.run("gps log", move |w| {
                if let Some(log) = &mut w.gps {
                    let _ = log.append(&line);
                }
            });
        }
    }

    /// Gives the burn-in the speed of every fix, not only at the tick (the performance card
    /// moves at the GNSS rate, and the stamp's speed should keep up with it). Only when the
    /// text the stamp shows changes: a steady speed posts nothing, and the backend redraws
    /// just the speed's cell.
    fn post_speed(&mut self) {
        if !self.recording {
            return;
        }
        let speed = self.gps.speed_mps.filter(|_| self.gps.has_fix());
        let text = self.settings.burnin().speed_text(speed);
        if text == self.stamp_speed {
            return;
        }
        let shown = !text.is_empty();
        self.stamp_speed = text;
        if shown {
            self.encoder.overlay_speed(speed);
        }
    }

    fn on_pmu(&mut self, ev: PmuEvent) {
        let power = |change: &str| {
            Push::Event(EventKind::Power {
                change: change.into(),
                parking_in_s: None,
                shutdown_in_s: None,
            })
        };
        match ev {
            PmuEvent::AccOn => {
                self.acc = Some(true);
                self.bus.send(power("acc_on"));
            }
            PmuEvent::AccOff => {
                self.acc = Some(false);
                self.bus.send(power("acc_off"));
            }
            PmuEvent::ParkingStart | PmuEvent::ParkingEnd => {
                let parking = ev == PmuEvent::ParkingStart;
                if self.parking != parking {
                    self.parking = parking;
                    self.detector.parking = parking;
                    self.detector.threshold_g = if parking {
                        self.settings.parking_threshold()
                    } else {
                        self.settings.driving_threshold()
                    };
                    self.force_rotate = true;
                    self.apply_rates();
                    self.bus.send(power(if parking {
                        "parking_start"
                    } else {
                        "parking_end"
                    }));
                }
            }
            PmuEvent::PowerLossWarning => {
                self.bus.send(Push::Event(EventKind::Power {
                    change: "shutdown_pending".into(),
                    parking_in_s: None,
                    shutdown_in_s: Some(0),
                }));
                self.whole_camera_stop("power_loss");
            }
            PmuEvent::BatteryLow(mv) => {
                let _ = mv;
                self.bus.send(power("battery_low"));
            }
            // While a format runs, the card is unmounted and mounted again on purpose; the
            // format's own end mounts it ([`Engine::poll_format`]). An event that is out of
            // date by the time it is handled (the card is back) changes nothing.
            PmuEvent::SdRemoved if self.formatting.is_some() || self.storage.mounted() => {}
            PmuEvent::SdInserted if self.formatting.is_some() || self.sd_present => {}
            PmuEvent::SdRemoved => {
                self.close_all();
                self.sd_present = false;
                self.space_known = None;
                self.space_seed = false;
                self.space_card = self.space_card.wrapping_add(1);
                self.refuse_requests("sd_missing", CARD_OUT);
                self.bus.send(Push::Event(EventKind::Storage {
                    level: "critical".into(),
                    reason: "card_removed".into(),
                    free_bytes: None,
                }));
            }
            PmuEvent::SdInserted => {
                let mounted = self.mount();
                self.rotate_at = None;
                // Another card, or this one after it was changed elsewhere. The clip sets
                // known from before may not be on it, and on an empty card the numbers start
                // again: a set of the old card with the number of a new one would keep every
                // stream of the new one from opening its file.
                self.sets.clear();
                self.sd_full = false;
                self.protected_dirty = true;
                self.loop_card_changed();
                if self.stopped_full {
                    self.resume_when_card();
                }
                if let Err(e) = mounted {
                    self.write_error(&format!("mount: {e}"));
                }
            }
        }
    }

    /// A whole-camera stop (power loss, powerd's shutdown): front and rear stop together
    /// (D18), every file is flushed, synced and closed, and the activity log checkpointed.
    /// Incident manifests still being hashed are completed at the next start from their
    /// journals, so this does not wait for the hasher's reading back or its manifests; only,
    /// and for a bounded time, for the hashes of the fragments written last
    /// ([`Engine::last_hashes_to_card`]).
    fn whole_camera_stop(&mut self, reason: &str) {
        let was = self.recording;
        self.stopped_full = false;
        // No thumbnail goes to the card from here on, encoded or still being encoded: with
        // the power going the card writer's time is the clips'. First of all, since each
        // of the stop's barriers would queue what has been encoded by then.
        self.thumbs.forget();
        self.flush_all();
        self.stop_recording_quiet();
        self.mark_clean();
        self.last_hashes_to_card();
        // The clips are safe. Now what the owner asked for before the stop, and its answers.
        self.writer_barrier();
        if was {
            let at = self.now_str();
            let valid = self.clock.valid();
            self.activity("stop", "recorderd", json!({"reason": reason}));
            let _ = self.log.checkpoint(&at, valid, &self.key);
        }
    }

    /// The journal lines of the fragments written last, at a whole-camera stop. The hasher
    /// is given up to [`HasherConfig::stop_wait`] to finish the fragments it was handed with
    /// their bytes (it has had the stop's syncs and closes for them already), then the card
    /// writer writes their lines. Without this they were hashed after the stop's last
    /// barrier, their lines stayed in memory, and when the power went the next start hashed
    /// those fragments from the card as it found them: the seconds around an impact that is
    /// followed by a power loss. Reading back and the manifests are not waited for; a line
    /// the hasher sends later goes to the card when it comes, since no clip is open
    /// ([`crate::writer`]).
    fn last_hashes_to_card(&mut self) {
        if !self.sd_present {
            return;
        }
        let t = Instant::now();
        self.hasher.caught_up_within(self.cfg.hasher.stop_wait);
        self.step("hasher wait", t);
        self.wait_writer();
    }

    /// Every clip is closed and synced: the next start need not scan any of them
    /// ([`crate::recovery::CleanMark`]). If the background recovery has not finished, the
    /// snapshot's clips are repaired here first: the new mark would otherwise name this run's
    /// sets and hide a clip the last cut left open.
    fn mark_clean(&mut self) {
        if !self.sd_present {
            return;
        }
        // Every close queued so far is synced before the mark says so.
        self.wait_writer();
        self.poll_recovery();
        if let Some(p) = self.recovery.take() {
            let mut r = crate::recovery::Report::default();
            if let Err(e) = crate::recovery::repair(
                &self.cfg.sd_root,
                &p.snapshot,
                &crate::recovery::Scope::OpenAtCut(p.mark),
                &mut r,
            ) {
                // No mark: the next start checks again.
                eprintln!("recorderd: card recovery at stop: {e}; no clean-stop mark");
                let _ = std::fs::remove_file(self.cfg.data_dir.join(crate::recovery::CLEAN_MARK));
                return;
            }
            eprintln!(
                "recorderd: card recovery finished at stop: {} clips checked, {} cut back, {} deleted",
                r.scanned,
                r.truncated.len(),
                r.deleted.len()
            );
            let all = crate::recovery::Report {
                moved: p.prepared.moved,
                temp_removed: p.prepared.temp_removed,
                ..r
            };
            self.log_recovery(&all, &[]);
        }
        if let Err(e) = crate::recovery::write_clean_mark(&self.cfg.data_dir, &self.cfg.sd_root) {
            eprintln!("recorderd: clean-stop mark: {e}");
        }
    }

    /// Writes pending samples of every file and syncs (power-loss warning).
    fn flush_all(&mut self) {
        let at = self.now_str();
        let ids: Vec<StreamId> = self.writers.keys().copied().collect();
        for s in ids {
            let res = self
                .writers
                .get_mut(&s)
                .and_then(|w| w.cw.as_mut())
                .map(|cw| {
                    let r = cw.flush(None, &at);
                    let _ = cw.sync();
                    (cw.id, r)
                });
            if let Some((id, Ok(Some(stat)))) = res {
                self.after_write(s, id, stat, self.now);
            }
        }
        // On the card before the reply (power-loss warning, powerd's shutdown).
        self.wait_writer();
    }

    fn close_all(&mut self) {
        let ids: Vec<StreamId> = self.writers.keys().copied().collect();
        for s in ids {
            if let Some(cw) = self.writers.get_mut(&s).and_then(|w| w.cw.take()) {
                self.close_writer(s, cw);
            }
            // Recording again later starts every stream at its key frame.
            if let Some(w) = self.writers.get_mut(&s) {
                w.idle = Skip::NoFile;
            }
        }
        if let Some(prev) = self.sets.back_mut()
            && prev.end_us.is_none()
        {
            prev.end_us = Some(self.now);
        }
        self.rotate_at = None;
        self.emit_saved();
        self.io.run("gps log", |w| {
            if let Some(l) = &mut w.gps {
                let _ = l.sync();
            }
        });
    }

    fn stop_recording_quiet(&mut self) {
        self.close_all();
        if self.sd_present {
            self.wait_writer();
        }
        self.recording = false;
        // The barrier may have brought a loop pass that found the card full and stopped the
        // recording as such: this stop is the one that counts.
        self.stopped_full = false;
        self.shared.recording.store(false, Ordering::Relaxed);
        self.complete_windows();
    }

    /// Recording stops on a full card, until there is room again ([`Engine::apply_room`]). The
    /// stop goes to the activity log as a `stop` entry and to the app as a recording error.
    /// Never silent (CAMERA-ISSUES R17).
    fn stop_recording_full(&mut self) {
        let why = "SD card full: only protected clips are left";
        let was = self.recording;
        self.stop_recording_quiet();
        self.stopped_full = true;
        self.rec_error = Some(why.to_owned());
        if was {
            eprintln!("recorderd: recording stopped: {why}");
            self.activity(
                "stop",
                "recorderd",
                json!({"reason": "sd_full", "message": why}),
            );
        }
        self.bus.send(Push::Event(EventKind::RecordingError {
            message: why.to_owned(),
        }));
    }

    /// Clean stop: closes every file, waits for the hasher (and, for at most
    /// [`THUMB_STOP_WAIT`], for a thumbnail still being encoded), checkpoints the activity
    /// log.
    ///
    /// On the camera ([`Config::background_recovery`]) the hasher is waited for as at a
    /// whole-camera stop only ([`Engine::last_hashes_to_card`]): what it still has to read
    /// back can take minutes, the supervisor kills a recorder that has not stopped by then,
    /// and the next start signs those clips from their journals.
    pub fn shutdown(&mut self) {
        self.stopped_full = false;
        self.stop_recording_quiet();
        self.mark_clean();
        self.thumb_barrier(THUMB_STOP_WAIT);
        if self.cfg.background_recovery {
            self.last_hashes_to_card();
            // What the owner asked for before the stop, now that the clips are safe.
            self.writer_barrier();
        } else {
            self.writer_barrier();
            self.hasher_barrier();
        }
        self.report_ledger(true);
        let at = self.now_str();
        let valid = self.clock.valid();
        self.activity("stop", "recorderd", json!({"reason": "shutdown"}));
        let _ = self.log.checkpoint(&at, valid, &self.key);
        self.live.end_all("unavailable");
    }

    /// Whether there is a card, once more, [`CARD_CHECK_US`] after the first tick. The card
    /// watcher reports changes from when it starts, which is after the engine has looked: a
    /// card put in or taken out in between is reported by nobody.
    fn check_card(&mut self) {
        let due = *self.card_check_us.get_or_insert(self.now + CARD_CHECK_US);
        if self.now < due || due == u64::MAX || self.formatting.is_some() {
            return;
        }
        self.card_check_us = Some(u64::MAX);
        let mounted = self.storage.mounted();
        if mounted != self.sd_present {
            let ev = if mounted {
                PmuEvent::SdInserted
            } else {
                PmuEvent::SdRemoved
            };
            eprintln!("recorderd: card {ev:?} (found after the start)");
            self.on_pmu(ev);
        }
    }

    // ---- tick and status ----------------------------------------------------------------

    fn on_tick(&mut self) {
        self.poll_recovery();
        self.poll_format();
        self.check_card();
        self.check_streams();
        if self.recording {
            let has_fix = self.gps.has_fix();
            let frame = crate::hal::OverlayFrame {
                burnin: self.settings.burnin(),
                local_s: self.clock.valid().then(|| {
                    self.clock.utc_us_at(self.now).div_euclid(1_000_000) + self.persist.utc_offset_s
                }),
                speed_mps: self.gps.speed_mps.filter(|_| has_fix),
                position: self.gps.lat.zip(self.gps.lon).filter(|_| has_fix),
            };
            self.encoder.overlay(&frame);
        }
        if self.recording && self.now.saturating_sub(self.last_space_check) >= 10_000_000 {
            self.ensure_space(false);
        }
        self.look_at_shares();
        if self.now.saturating_sub(self.last_retention) >= 3_600_000_000 || self.last_retention == 0
        {
            self.last_retention = self.now.max(1);
            if self.settings.gps_log_days > 0 {
                let (root, days) = (self.cfg.sd_root.clone(), self.settings.gps_log_days);
                self.io.run("gps retention", move |w| {
                    let keep = w
                        .gps
                        .as_ref()
                        .map(|l| l.path().to_owned())
                        .unwrap_or_default();
                    let removed = crate::gps::apply_retention(
                        &root,
                        days,
                        std::time::SystemTime::now(),
                        &keep,
                    );
                    if !removed.is_empty() {
                        w.emit(IoEvent::Activity(
                            "delete",
                            json!({"gps_retention": removed}),
                        ));
                    }
                });
                self.poll_io();
            }
        }
        self.report_pipeline();
        self.report_ledger(false);
        let st = self.status();
        let mut changed = Status::default();
        let mut any = false;
        macro_rules! diff {
            ($($f:ident),*) => {$(
                if st.$f != self.last_status.$f {
                    changed.$f = st.$f.clone();
                    any = true;
                }
            )*};
        }
        diff!(recording, cameras, sd, gps, power);
        if any {
            self.last_status = st;
            self.bus.send(Push::State(Box::new(changed)));
        }
    }

    /// The screen's video layer for `status` (not an API.md section): the layout the shell
    /// asked for and, when recorderd drives the display, the path's state and its last stall
    /// (CAMERA-ISSUES R18).
    pub fn display_status(&self) -> Value {
        json!({
            "layout": self.video_layout,
            "out": self.video_out.as_ref().and_then(|o| o.health()),
        })
    }

    /// The sections recorderd owns: `recording`, `cameras`, `sd`, `gps`, `power` (acc and
    /// parking only; battery and source come from powerd).
    pub fn status(&mut self) -> Status {
        let since = if self.recording {
            self.rec_since
                .get_or_insert_with(|| rfc3339_us(self.clock.utc_us_at(self.now)))
                .clone()
        } else {
            self.rec_since = None;
            String::new()
        };
        let mut cams = CamerasSection::default();
        for cam in [Camera::Front, Camera::Rear] {
            let main = self.writers.get(&StreamId {
                camera: cam,
                kind: StreamKind::Main,
            });
            let unplugged = cam == Camera::Rear && self.rear.state() == Rear::NotConnected;
            let sec = match main {
                // Not configured, or nothing on the cable: the API's `absent` ("not
                // connected" on the screen and in the app).
                None => CameraSection {
                    state: Some("absent".into()),
                    ..CameraSection::default()
                },
                Some(_) if unplugged => CameraSection {
                    state: Some("absent".into()),
                    ..CameraSection::default()
                },
                Some(w) => CameraSection {
                    state: Some(
                        if self.faults.contains_key(&StreamId {
                            camera: cam,
                            kind: StreamKind::Main,
                        }) || w.params.is_none()
                        {
                            "no_signal"
                        } else {
                            "ok"
                        }
                        .into(),
                    ),
                    resolution: w
                        .params
                        .as_ref()
                        .map(|p| format!("{}x{}", p.1.width, p.1.height)),
                    fps: Some(w.info.fps),
                    codec: Some("h265".into()),
                },
            };
            match cam {
                Camera::Front => cams.front = Some(sec),
                Camera::Rear => cams.rear = Some(sec),
            }
        }
        // Left out until the card writer has read it once (the first second or so).
        let space = self.space_estimate();
        let free = space.map(|sp| match self.free_reported {
            Some(p) if p.abs_diff(sp.free_bytes) < FLOOR_BYTES => p,
            _ => sp.free_bytes,
        });
        if free.is_some() {
            self.free_reported = free;
        }
        let sd_state = if self.formatting.is_some() {
            "formatting"
        } else if !self.sd_present {
            "missing"
        } else if self.sd_full {
            "full"
        } else if self.latency.slow() {
            "slow"
        } else if self.card_error.is_some() {
            "error"
        } else {
            "ok"
        };
        let protected = if self.sd_present {
            self.refresh_protected_bytes();
            self.protected_bytes
        } else {
            0
        };
        Status {
            recording: Some(RecordingSection {
                state: Some(
                    if self.recording {
                        "recording"
                    } else if self.rec_error.is_some() {
                        "error"
                    } else {
                        "stopped"
                    }
                    .into(),
                ),
                mode: Some(if self.parking { "parking" } else { "normal" }.into()),
                audio: Some(self.settings.audio && self.cfg.audio.is_some()),
                since: (!since.is_empty()).then_some(since),
                event_active: Some(
                    !self.windows.is_empty()
                        || self
                            .writers
                            .values()
                            .any(|w| w.cw.as_ref().is_some_and(|c| c.protected)),
                ),
            }),
            cameras: Some(cams),
            sd: Some(SdSection {
                state: Some(sd_state.into()),
                total_bytes: space.map(|sp| sp.total_bytes),
                free_bytes: free,
                protected_bytes: Some(protected),
                write_latency_ms: Some((self.latency.p95() * 10.0).round() / 10.0),
                loop_ok: Some(self.loop_ok),
            }),
            gps: Some(self.gps.section()),
            // `power` and `thermal` belong to powerd (CONTRACTS "Local services").
            ..Status::default()
        }
    }

    /// Asks the writer to size the protected clips again (a listing of the card and a `stat`
    /// per protected file, once a second before R20 on the engine thread): after a change to
    /// them (a clip protected or released, a protected file closed, a manifest signed, a
    /// deletion, a photo, a format, a card put in, the start-up check's result), and
    /// otherwise every [`PROTECTED_EVERY_US`] for the protected clip that is growing.
    fn refresh_protected_bytes(&mut self) {
        let signed = self.manifests_signed();
        if signed != self.protected_signed {
            self.protected_signed = signed;
            self.protected_dirty = true;
        }
        let due = !self.protected_pending
            && (self.protected_dirty
                || self.now.saturating_sub(self.protected_at) >= PROTECTED_EVERY_US);
        if !due {
            return;
        }
        self.counters.protected_scans += 1;
        self.protected_pending = true;
        self.protected_dirty = false;
        self.protected_at = self.now;
        let root = self.cfg.sd_root.clone();
        self.io.run("protected bytes", move |w| {
            w.emit(IoEvent::ProtectedBytes(crate::storage::protected_bytes_on(
                &root,
            )));
        });
        self.poll_io();
    }

    /// Drops, stalls and the queues, the card's `write` and `fdatasync` times and the frame
    /// ledger's equation per stream (status `pipeline`). Built for every status poll, so it
    /// stays small: the tables are [`Engine::pipeline_detail`]'s.
    pub fn pipeline_status(&self) -> Value {
        self.pipeline_json(false)
    }

    /// [`Engine::pipeline_status`] with the instruments' tables (status with `detail`, the
    /// diagnostics bundle's `recorderd.json`, the bench report): the writer's histograms, its
    /// slowest op of each kind and its `writev` counters, the engine's steps each with its
    /// own times, the ledger by reason with the files' continuity, the feeds' counters, what
    /// the live streams' feeds published, the switches of the CPU work, per-thread CPU and the
    /// preflight.
    pub fn pipeline_detail(&self) -> Value {
        self.pipeline_json(true)
    }

    fn pipeline_json(&self, detail: bool) -> Value {
        let q = QUEUE_DROPS.snapshot();
        let w = self.writer_drops.snapshot();
        let total: u64 = q.iter().chain(w.iter()).map(|d| d.0).sum();
        let (w_all, w_recent) = self.io.slowest();
        // The writer's `write` and `fdatasync` apart.
        let mut writer = self.io.timing_json(detail);
        for (k, v) in [
            ("thread", json!(!self.io.is_direct())),
            ("bytes", json!(self.io.queued_bytes())),
            ("max_bytes", json!(self.io.max_queued_bytes())),
            ("budget_bytes", json!(self.cfg.writer_bytes)),
            ("ops", json!(self.io.ops())),
            ("slow_ops", json!(self.io.slow_ops())),
            ("slowest", w_all.json()),
            ("recent_slowest", w_recent.json()),
        ] {
            writer[k] = v;
        }
        // What `sd.state: slow` is judged by: the share of the last 10 s the card writer
        // spent writing fragments, the line it is slow above (by who paces the write-back)
        // and how often the card began to count as slow.
        writer["busy"] = json!({
            "share": (self.latency.busy_share() * 1000.0).round() / 1000.0,
            "slow_above": self.latency.slow_above(),
            "slow_reports": self.counters.slow_reports,
        });
        // Beside the bursts: the syncs the engine asked for at once because the leader
        // had fallen silent.
        writer["bursts"]["leader_silent"] = json!(self.counters.leader_silent_syncs);
        // Beside who paces the write-back: the kernel's dirty limits as they are now (the
        // preflight has them as they were at the start), so a comparison run names both of
        // its settings in one place.
        if detail {
            writer["vm"] = crate::preflight::vm_json(&crate::preflight::read_vm());
        }
        let queue_high = crate::runner::PERIOD_MAX_QUEUED_BYTES.load(Ordering::Relaxed);
        let clips: serde_json::Map<String, Value> = self
            .last_clips
            .iter()
            .map(|(s, (rel, f))| {
                let mut v = f.json();
                v["file"] = json!(rel);
                (s.name().replace('-', "_"), v)
            })
            .collect();
        let mut v = json!({
            "dropped_aus": total,
            "dropped": crate::pipeline::drops_json(&q, &w),
            "queue": {
                "bytes": crate::runner::QUEUED_BYTES.load(Ordering::Relaxed),
                "max_bytes": crate::runner::MAX_QUEUED_BYTES.load(Ordering::Relaxed),
                "recent_max_bytes": queue_high,
                "budget_bytes": crate::runner::QUEUE_BYTES,
            },
            "writer": writer,
            "stage": crate::stage::global().map(|s| s.json()),
            "engine": {
                "slowest": self.stall.0.json(),
                "recent_slowest": self.stall.1.json(),
                "slow_inputs": self.counters.slow_inputs,
                "slow_input_ms": SLOW_INPUT_MS,
            },
            "hasher": self.hasher.status(),
            // The loop's last pass: what the recording needs free, the reserve it works
            // toward, and how often a pass had to list the card.
            "loop": {
                "need_bytes": self.loop_state.need_bytes,
                "reserve_bytes": self.loop_state.reserve_bytes,
                "free_bytes": self.loop_state.free_bytes,
                "passes": self.counters.loop_passes,
                "listings": self.counters.loop_listings,
                "deleted": self.counters.loop_deleted,
                "deleted_for_reserve": self.counters.loop_deleted_for_reserve,
                "reserve_waits": self.loop_state.reserve_waits,
                // Held short of the reserve by what is not the loop's to delete: the
                // reserve leaves `keep_sets` closed loop sets, and `loop_sets` were left.
                "reserve_held": self.loop_state.reserve_held,
                "keep_sets": self.loop_state.keep_sets,
                "loop_sets": self.loop_state.loop_sets,
                // The card's space as the engine knows it: read on the card writer by the
                // passes and by `space_writer_reads` reads queued for the engine.
                "space_writer_reads": self.counters.space_writer_reads,
            },
            "card_space": self.shares_json(),
            "impacts_in_perf_run": self.counters.impacts_in_perf_run,
            "impacts_unsaved": self.counters.impacts_unsaved,
            "last_report": self.last_report,
            "activity_error": self.log_error,
            "last_clips": clips,
            "ledger": self.ledger_status(detail),
            "feed_errors": crate::ledger::feed_errors_json(&self.feed_failures()),
        });
        if detail {
            // Each named step's own times: `fragment` is one access unit into its clip (with
            // the cut when one is due), `cut` the cut alone.
            v["engine"]["steps"] = self.steps.json();
            // The feeds' counters are process-wide: only an engine fed by them shows them.
            v["feeds"] = if self.ledger.feeds {
                crate::ledger::feeds_json()
            } else {
                json!({})
            };
            let last: serde_json::Map<String, Value> = self
                .feed_last_error
                .iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    Some((feed_slot_name(i).replace('-', "_"), json!(e.as_ref()?)))
                })
                .collect();
            v["feed_last_errors"] = Value::Object(last);
            // What the live streams' feeds converted and published (counters only).
            v["live"] = self.live.status();
            // The thumbnail helper: what it encoded, and its longest encode.
            v["thumbs"] = self.thumbs.status();
            // The switches of the CPU work as they are now, and what they count.
            v["tune"] = crate::tune::TUNE.status();
            v["threads"] = json!(*self.shared.threads.lock().expect("threads"));
            v["preflight"] = json!(
                self.preflight
                    .as_ref()
                    .and_then(|p| p.lock().expect("preflight").clone())
            );
        }
        v
    }

    /// Per feed slot, the failures its feed met and went on from (`None`: no such feed). The
    /// counters are process-wide: only an engine fed by feed threads has any.
    fn feed_failures(&self) -> [Option<u64>; FEED_SLOTS] {
        if self.ledger.feeds {
            crate::ledger::feed_failures()
        } else {
            [None; FEED_SLOTS]
        }
    }

    /// One stream's ledger row now. With feed threads the queue's drop count is read before
    /// `fed` ([`crate::ledger::FeedCounters::flow`]); without them what the engine received
    /// is what was fed.
    fn ledger_row(&self, i: usize) -> Row {
        let stream = VIDEO_STREAMS[i];
        let l = &self.ledger.streams[i];
        let (queue_drops, kept, unrecorded, fed) = if self.ledger.feeds {
            let dropped = QUEUE_DROPS.snapshot()[i].0;
            let kept = FEEDS[i].kept_frames();
            let (unrecorded, fed) = FEEDS[i].flow();
            (dropped, kept, unrecorded, fed)
        } else {
            (0, 0, 0, l.received)
        };
        let f = self.io.frames(stream);
        Row {
            fed,
            queue_drops,
            unrecorded,
            kept,
            received: l.received,
            skipped: l.skipped,
            admitted: l.admitted,
            pending: self
                .writers
                .get(&stream)
                .and_then(|w| w.cw.as_ref())
                .map_or(0, ClipWriter::pending_frames),
            submitted: f.submitted,
            clip_lost: f.clip_lost,
            written: f.written,
            write_failed: f.failed,
            params_changed: l.params_changed,
        }
    }

    /// The continuity counts of one stream since the start.
    fn ledger_gaps(&self, i: usize) -> Gaps {
        let file = &self.ledger.streams[i].file_pts.counts;
        Gaps {
            encoder: if self.ledger.feeds {
                FEEDS[i].encoder_missing()
            } else {
                0
            },
            file: file.gaps,
            seam: file.seam_gaps,
        }
    }

    /// The ledger since the last line, and the gap counts it was made from.
    fn ledger_period(&self, at_stop: bool) -> (Period, [Gaps; AUDIO_SLOT]) {
        let mut streams = [None; AUDIO_SLOT];
        let mut gaps = [Gaps::default(); AUDIO_SLOT];
        let totals: [Gaps; AUDIO_SLOT] = std::array::from_fn(|i| self.ledger_gaps(i));
        for i in 0..AUDIO_SLOT {
            let row = self.ledger_row(i);
            if !self.writers.contains_key(&VIDEO_STREAMS[i]) && row.fed == 0 {
                continue;
            }
            streams[i] = Some((row, self.ledger.then[i]));
            let then = self.ledger.gaps_then[i];
            gaps[i] = Gaps {
                encoder: totals[i].encoder.saturating_sub(then.encoder),
                file: totals[i].file.saturating_sub(then.file),
                seam: totals[i].seam.saturating_sub(then.seam),
            };
        }
        let received = self.ledger.audio_received;
        let audio = if self.ledger.feeds {
            let dropped = QUEUE_DROPS.snapshot()[AUDIO_SLOT].0;
            (FEEDS[AUDIO_SLOT].flow().1, dropped, received)
        } else {
            (received, 0, received)
        };
        let period = Period {
            streams,
            gaps,
            judge_gaps: !self.ledger.rate_lowered && self.heat_step == 0 && !self.parking,
            audio,
            at_stop,
            lost_before: self.ledger.lost,
        };
        (period, totals)
    }

    /// The frame ledger for status (`pipeline.ledger`): whether anything was lost, per
    /// stream the equation every access unit satisfies, and the last line. With `detail`
    /// each stream also says where its access units are and why, and gives the continuity
    /// of what went into its files.
    pub fn ledger_status(&self, detail: bool) -> Value {
        let (p, _) = self.ledger_period(false);
        let mut streams = serde_json::Map::new();
        for (i, s) in p.streams.iter().enumerate() {
            let Some((now, _)) = s else { continue };
            let mut v = now.json(detail);
            if detail {
                v["file_pts"] = self.ledger.streams[i].file_pts.counts.json();
            }
            streams.insert(slot_name(i).replace('-', "_"), v);
        }
        let lost = self.ledger.lost + p.lost();
        json!({
            "ok": lost == 0 && self.ledger.lost_lines == 0 && p.ok(),
            "lost": lost,
            "lost_lines": self.ledger.lost_lines,
            "every_s": LEDGER_EVERY_US / 1_000_000,
            "from_feeds": self.ledger.feeds,
            "streams": streams,
            "audio": {"fed": p.audio.0, "queue_drops": p.audio.1, "received": p.audio.2},
            "last_line": self.ledger.line,
        })
    }

    /// The ledger line, every [`LEDGER_EVERY_US`] and at the stop (stderr, so the log store
    /// keeps it): `recorderd: frames ok uptime 150-180 s: …` when nothing was lost since the
    /// line before, `recorderd: frames LOST: …` otherwise. Every 30 s, so a drive that ends in
    /// a power cut leaves at most that much unreported. At the stop the writer has finished
    /// first: nothing may be left on the way to the card.
    fn report_ledger(&mut self, at_stop: bool) {
        if !at_stop && self.now.saturating_sub(self.ledger.at_us) < LEDGER_EVERY_US {
            return;
        }
        if at_stop {
            self.io.barrier();
        }
        self.ledger.at_us = self.now;
        let (p, totals) = self.ledger_period(at_stop);
        let up = crate::sys::uptime();
        let from = std::mem::replace(&mut self.ledger.uptime, up.clone());
        let span = if at_stop {
            format!("at stop, uptime {from}-{up} s")
        } else {
            format!("uptime {from}-{up} s")
        };
        let line = p.line(&span);
        self.ledger.lost += p.lost();
        self.ledger.lost_lines += u64::from(line.is_some() && !p.ok());
        for (i, s) in p.streams.iter().enumerate() {
            if let Some((now, _)) = s {
                self.ledger.then[i] = *now;
            }
        }
        self.ledger.gaps_then = totals;
        self.ledger.rate_lowered = self.heat_step > 0 || self.parking;
        if let Some(line) = line {
            let line = format!("recorderd: {line}");
            eprintln!("{line}");
            self.ledger.line = Some(line);
        }
    }

    /// The pipeline report, at most every [`REPORT_EVERY_US`] (stderr, so the log store
    /// keeps it): one line when access units were dropped, an input took the engine
    /// [`SLOW_INPUT_MS`] or more, impacts went unprotected in a performance run, or a feed's
    /// source returned errors. It names the uptime span, the streams and GOPs dropped, the
    /// slowest engine step and card-writer op of the period (a write includes its fsync),
    /// the queues' high-water marks, and the feeds that met errors with how many and the
    /// newest one's text (the feed threads themselves print nothing).
    fn report_pipeline(&mut self) {
        if self.now.saturating_sub(self.last_report_us) < REPORT_EVERY_US {
            return;
        }
        self.last_report_us = self.now;
        let q = QUEUE_DROPS.snapshot();
        let w = self.writer_drops.snapshot();
        let drops = crate::pipeline::drops_text(
            &crate::pipeline::delta(&q, &self.reported.0),
            &crate::pipeline::delta(&w, &self.reported.1),
        );
        let (writer, writer_slow, writer_high) = self.io.take_period();
        let queue_high = crate::runner::PERIOD_MAX_QUEUED_BYTES.swap(
            crate::runner::QUEUED_BYTES.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        let engine = std::mem::take(&mut self.stall.1);
        let slow = std::mem::take(&mut self.period_slow_inputs);
        let perf = std::mem::take(&mut self.period_perf_impacts);
        let failures = self.feed_failures().map(|f| f.unwrap_or(0));
        let feed_errors = crate::pipeline::feed_errors_text(
            &std::array::from_fn(|i| failures[i].saturating_sub(self.feed_reported[i])),
            &self.feed_last_error,
        );
        self.feed_reported = failures;
        let up = crate::sys::uptime();
        let from = std::mem::replace(&mut self.report_uptime, up.clone());
        self.reported = (q, w);
        if drops.is_none() && slow == 0 && perf == 0 && feed_errors.is_none() {
            return;
        }
        let dash = |s: &str| {
            if s.is_empty() {
                "-".to_owned()
            } else {
                s.to_owned()
            }
        };
        let mut line = format!(
            "recorderd: pipeline uptime {from}-{up} s: {}; {slow} engine inputs over {SLOW_INPUT_MS:.0} ms, slowest {:.0} ms in {}; card writer: {writer_slow} ops over {:.0} ms, slowest {:.0} ms in {}; high water: queue {} KiB, writer {} KiB",
            drops.unwrap_or_else(|| "no access units dropped".into()),
            engine.ms,
            dash(&engine.what),
            crate::writer::SLOW_OP_MS,
            writer.ms,
            dash(&writer.what),
            queue_high >> 10,
            writer_high >> 10,
        );
        if perf > 0 {
            line.push_str(&format!(
                "; {perf} impacts under {} g not protected (performance run)",
                crate::perfcard::PERF_RUN_IMPACT_G
            ));
        }
        if let Some(f) = feed_errors {
            line.push_str(&format!("; {f}"));
        }
        eprintln!("{line}");
        self.last_report = Some(line);
    }

    fn save_persist(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(&self.persist) {
            let _ = crate::sys::write_atomic(&self.cfg.data_dir.join("recorderd-state.json"), &b);
        }
    }

    // ---- commands ---------------------------------------------------------------------

    /// Runs one socket command and returns the reply.
    pub fn command(&mut self, c: Command) -> Value {
        if self.formatting.is_some()
            && matches!(
                c,
                Command::Mark { .. } | Command::Delete { .. } | Command::NotEvent { .. }
            )
        {
            return err("sd_busy", "The card is being formatted.");
        }
        match c {
            Command::Status { detail } => {
                let t = Instant::now();
                let st = self.status();
                let mut st = serde_json::to_value(st).unwrap_or_else(|_| json!({}));
                // Not an API.md section: camweb passes only its own sections on, and the
                // diagnostics bundle (which asks for the detail) keeps all of it
                // (`recorderd.json`).
                st["pipeline"] = if detail {
                    self.pipeline_detail()
                } else {
                    self.pipeline_status()
                };
                // A number and not a `thermal` section, which is powerd's.
                st["heat_step"] = json!(self.heat_step);
                self.step("status", t);
                ok(json!({"status": st, "display": self.display_status()}))
            }
            Command::Mark {
                at,
                pre_s,
                post_s,
                by,
            } => {
                if pre_s > 60 || !(10..=60).contains(&post_s) {
                    return err("invalid_value", "pre_s 0–60, post_s 10–60");
                }
                if self.kept_full(Category::Event) {
                    return err("event_space_full", EVENT_SPACE_FULL);
                }
                let now_utc = self.utc_at(self.now);
                let at_s = at.unwrap_or(now_utc.div_euclid(1_000_000));
                // Compared in seconds: what comes in may be any number (milliseconds, say),
                // and a window far ahead would protect every clip until then.
                if at_s > now_utc.div_euclid(1_000_000) + MARK_AHEAD_S {
                    return err("invalid_value", "`at` (Unix seconds) is in the future");
                }
                let mono_at = at_s
                    .saturating_mul(1_000_000)
                    .saturating_sub(now_utc)
                    .saturating_add(self.now as i64);
                let from_us = mono_at.saturating_sub(i64::from(pre_s) * 1_000_000);
                let to_us = mono_at.saturating_add(i64::from(post_s) * 1_000_000);
                let known =
                    to_us > self.now as i64 || self.sets.iter().any(|s| s.overlaps(from_us, to_us));
                // The last few clip sets are in memory; older ones are looked for on the card.
                let look = self.sd_present
                    && self
                        .sets
                        .front()
                        .is_none_or(|s| from_us < s.start_us as i64);
                if !known && !look {
                    return err("not_found", NO_CLIP);
                }
                let on_card = look.then(|| Lookup {
                    // Only the card can say whether there is one.
                    reply: if known { None } else { self.reply.take() },
                });
                let id = self.persist.next_moment.max(1);
                self.persist.next_moment = id + 1;
                self.save_persist();
                self.moments.push(Moment {
                    moment_id: id,
                    at: at_s,
                    pre_s,
                    post_s,
                    created_at: self.now_str(),
                    state: "pending".into(),
                    clip_ids: Vec::new(),
                });
                self.activity(
                    "mark",
                    by.as_deref().unwrap_or("camweb"),
                    json!({"moment_id": id, "at": at_s, "pre_s": pre_s, "post_s": post_s}),
                );
                self.add_window(Window {
                    from_us,
                    to_us,
                    reason: "marked".into(),
                    kind: WindowKind::Moment(id),
                    clip_ids: BTreeSet::new(),
                    on_card,
                });
                if look {
                    let (pre, post) = (i64::from(pre_s), i64::from(post_s));
                    let r = self.card_request(
                        Ask::Mark {
                            moment: id,
                            from: at_s.saturating_sub(pre),
                            to: at_s.saturating_add(post),
                        },
                        "",
                    );
                    self.requests.push_back(r);
                    self.run_requests();
                    if !self.moments.iter().any(|m| m.moment_id == id) {
                        return err("not_found", NO_CLIP);
                    }
                }
                marked(id)
            }
            Command::Moments => {
                let mut m = self.moments.clone();
                m.reverse();
                ok(json!({"items": m}))
            }
            Command::NotEvent { ids, by } => self.not_event(ids, by.as_deref().unwrap_or("camweb")),
            Command::Delete {
                paths,
                ids,
                include_protected,
                by,
            } => self.delete(
                paths,
                ids,
                include_protected,
                by.as_deref().unwrap_or("camweb"),
            ),
            Command::OpenFiles => {
                ok(json!({"open": self.open_paths().into_iter().collect::<Vec<_>>()}))
            }
            Command::SettingsGet => {
                ok(json!({"schema": crate::settings::schema(), "values": self.settings.values()}))
            }
            Command::SettingsPatch { values, by } => match self.settings.patch(&values) {
                Ok(changed) => {
                    // Before the save: a setting that could not be saved counts all the same.
                    crate::runner::set_sound_recorded(self.settings.audio);
                    if let Err(e) = self
                        .settings
                        .save(&self.cfg.data_dir.join("recorderd.json"))
                    {
                        return err("unavailable", &e.to_string());
                    }
                    self.shared
                        .speaker_volume
                        .store(self.settings.speaker_volume, Ordering::Relaxed);
                    self.detector.threshold_g = if self.parking {
                        self.settings.parking_threshold()
                    } else {
                        self.settings.driving_threshold()
                    };
                    if !changed.is_empty() {
                        self.activity(
                            "settings",
                            by.as_deref().unwrap_or("camweb"),
                            json!({"changed": changed}),
                        );
                    }
                    let mut failed = Vec::new();
                    let tuned = changed.keys().any(|k| crate::settings::is_camera_tuning(k));
                    if tuned {
                        failed = self.apply_tuning();
                    }
                    // The heat policy's rates again when a ceiling moved: a picture setting
                    // never touches an encoder (no new parameter sets, no new clip). And while
                    // they are lowered, after any tuning: one that writes an encoder's rate
                    // control (a key-frame interval, or whatever follows a failed change)
                    // writes the owner's bit rate. A rate that runs already is not written.
                    if changed
                        .keys()
                        .any(|k| matches!(k.as_str(), "front_bitrate_mbps" | "rear_bitrate_mbps"))
                        || (tuned && (self.heat_step > 0 || self.parking))
                    {
                        self.apply_rates();
                    }
                    if !changed.is_empty() {
                        self.check_quota();
                        self.shares.dirty = true;
                    }
                    let mut applied: serde_json::Map<String, Value> = changed
                        .keys()
                        .chain(values.keys())
                        .map(|k| {
                            (
                                k.clone(),
                                json!(crate::settings::apply_kind(k).unwrap_or("live")),
                            )
                        })
                        .collect();
                    for (id, _) in &failed {
                        if applied.contains_key(id) {
                            applied.insert(id.clone(), json!("failed"));
                        }
                    }
                    let failed: serde_json::Map<String, Value> =
                        failed.into_iter().map(|(k, v)| (k, json!(v))).collect();
                    ok(json!({"applied": applied, "failed": failed}))
                }
                Err(errors) => {
                    let code = if errors.values().any(|v| v == "unknown_setting") {
                        "unknown_setting"
                    } else {
                        "invalid_value"
                    };
                    let mut e = err(code, "Settings were not changed.");
                    e["error"]["details"] = json!({"errors": errors});
                    e
                }
            },
            Command::Action { name, by } => self.action(&name, by.as_deref().unwrap_or("camweb")),
            Command::Time {
                utc_offset_s,
                source,
                by,
            } => {
                if !(-14 * 3600..=14 * 3600).contains(&utc_offset_s) {
                    return err("invalid_value", "utc_offset_s");
                }
                let old = (self.persist.utc_offset_s, self.persist.time_source.clone());
                self.persist.utc_offset_s = utc_offset_s;
                self.persist.time_source = source.clone();
                self.save_persist();
                self.activity(
                    "time",
                    by.as_deref().unwrap_or("camweb"),
                    json!({"utc_offset_s": [old.0, utc_offset_s], "source": [old.1, source]}),
                );
                ok(json!({}))
            }
            Command::Heat { step } => {
                self.set_heat(step);
                ok(json!({"step": self.heat_step}))
            }
            Command::Video { layout } => {
                match &mut self.video_out {
                    Some(out) => {
                        if let Err(e) = out.show(layout) {
                            let code = if e.kind() == std::io::ErrorKind::Unsupported {
                                "unsupported"
                            } else {
                                "unavailable"
                            };
                            return err(code, &format!("display: {e}"));
                        }
                    }
                    // No display to drive (bench runs, a display that did not start): a
                    // picture cannot be shown, so the shell draws opaque views instead.
                    None if layout.picture() => {
                        return err("unsupported", "no display in this run");
                    }
                    None => {}
                }
                self.video_layout = Some(layout);
                ok(json!({"layout": layout}))
            }
            Command::PrepareShutdown { reason } => {
                self.whole_camera_stop(&reason);
                ok(json!({"closed": true}))
            }
            Command::Clock => {
                let mut v = serde_json::to_value(self.clock_info()).unwrap_or_default();
                v["gps_sets"] = json!(self.gps_sets);
                v["gps_agrees"] = json!(self.gps_agrees);
                ok(v)
            }
            Command::ActivityVerify => {
                let v = crate::activity::verify_file(self.log.path(), Some(&self.key.public_key()));
                match v {
                    Ok(v) => ok(json!({"verification": v, "device_key_id": self.key.key_id()})),
                    Err(e) => err("unavailable", &e.to_string()),
                }
            }
        }
    }

    /// A new, empty request.
    fn card_request(&mut self, ask: Ask, by: &str) -> CardRequest {
        self.next_request += 1;
        CardRequest {
            id: self.next_request,
            ask,
            by: by.to_owned(),
            reply: None,
            look: None,
            clips: VecDeque::new(),
            moved: Default::default(),
            deleted: Vec::new(),
            failed: Default::default(),
        }
    }

    fn not_event(&mut self, ids: Vec<String>, by: &str) -> Value {
        if ids.len() > 500 {
            return err("too_large", "At most 500 entries.");
        }
        let mut r = self.card_request(Ask::NotEvent, by);
        let mut look = Vec::new();
        for id in ids {
            let Some(base) = id.strip_prefix("Event/") else {
                let e = failure("invalid_value", "Not an Event clip.");
                r.failed.insert(id, e);
                continue;
            };
            if !(base.starts_with("EV") || base.starts_with("MK")) {
                let e = failure("invalid_value", "Only EV and MK clips.");
                r.failed.insert(id, e);
                continue;
            }
            // By its files: of a set that could not be moved some may be left in Event.
            let held = self.sets.iter().position(|s| {
                s.files.iter().any(|f| {
                    split_rel(&f.rel).is_some_and(|(cat, _, name)| {
                        cat == "Event"
                            && name.len() == base.len() + "F.mp4".len()
                            && name.starts_with(base)
                    })
                })
            });
            let known = |s: &SetRec| s.base().get(2..) == base.get(2..);
            match held {
                Some(at) => self.unprotect(at, id, r.id),
                // Not in Event any more, or not by this name. A look at the card would come
                // after a mark that may protect it meanwhile, and release it behind the
                // engine's back.
                None if self.sets.iter().any(known) => {
                    r.failed.insert(id, failure("not_found", "No such clip."));
                }
                None => look.push(id),
            }
        }
        if !look.is_empty() {
            r.clips = look.iter().map(|id| asked_for(id)).collect();
            let (request, root, found) = (r.id, self.cfg.sd_root.clone(), self.card_found.clone());
            r.look = Some(Box::new(move |_| {
                let sets = crate::storage::scan_names(&root);
                let mut clips = VecDeque::<CardClip>::new();
                let mut failed = serde_json::Map::new();
                for id in look {
                    let set = sets.iter().find(|s| s.is(&id));
                    match set.filter(|_| clips.iter().all(|c| c.key != id)) {
                        None => {
                            failed.insert(id, failure("not_found", "No such clip."));
                        }
                        // Moving one of two names over the other would free the clusters of
                        // both.
                        Some(s) if !crate::storage::second_names(&sets, &s.files).is_empty() => {
                            let e = failure("unavailable", "Also in Normal after a power cut.");
                            failed.insert(id, e);
                        }
                        Some(s) => clips.push_back(CardClip {
                            files: s.files.clone(),
                            protected: true,
                            ..asked_for(&id)
                        }),
                    }
                }
                found_on_card(&found).push(CardFound::Clips {
                    request,
                    clips,
                    failed,
                });
            }));
        }
        self.request(r)
    }

    /// Not an event for the set at `at` in memory, whose files may be open. The names change
    /// here and now, as with [`Engine::protect`], and the moves are queued at once: what the
    /// recording queues from here on, and a mark that protects the set again, comes behind
    /// them. A file the card writer could not move gets its name back
    /// ([`Engine::names_stayed`]).
    fn unprotect(&mut self, at: usize, id: String, request: u64) {
        let root = self.cfg.sd_root.clone();
        let s = &self.sets[at];
        let (from, to) = (s.start_us as i64, s.end_us.map_or(i64::MAX, |e| e as i64));
        let of_set = move |w: &Window| w.from_us <= to && w.to_us >= from;
        // A moment or impact that is over is announced first, with this set's name: the card
        // may be behind with it.
        let now = self.now as i64;
        self.complete_if(|w| of_set(w) && w.to_us <= now);
        let mut names = Vec::new();
        let mut jobs = Vec::new();
        let s = &mut self.sets[at];
        for f in s.files.iter_mut() {
            let to = in_normal(&f.rel);
            if let Some(cw) = self
                .writers
                .get_mut(&f.stream)
                .and_then(|w| w.cw.as_mut())
                .filter(|cw| cw.rel == f.rel)
            {
                jobs.extend(cw.hash.take().map(|h| h.job));
                cw.protected = false;
                cw.rel = to.clone();
                cw.abs = root.join(&to);
            }
            names.push((std::mem::replace(&mut f.rel, to.clone()), to));
        }
        s.category = Category::Normal;
        s.type_code = "NO".into();
        s.reason = None;
        // Its windows no longer protect new sets. (A mark that waits for the card keeps its
        // own: the answer goes by it.)
        let (windows, keep) = self
            .windows
            .drain(..)
            .partition(|w| w.on_card.is_none() && of_set(w));
        self.windows = keep;
        let (found, before_job) = (self.card_found.clone(), self.next_job);
        self.card_tasks += 1;
        self.io.run("not an event", move |w| {
            let sets = crate::storage::scan_names_in(&root, Category::Event);
            let (done, stayed, windows) = match sets.iter().find(|s| s.is(&id)) {
                Some(s) => {
                    let stayed = unprotect_on_card(w, &root, &s.files, before_job);
                    (all_moved(&stayed), stayed, Vec::new())
                }
                None => (Err(failure("not_found", "No such clip.")), names, windows),
            };
            found_on_card(&found).push(CardFound::Clip {
                request,
                clip: asked_for(&id),
                done,
                stayed,
                windows,
            });
        });
        // Behind the fragments that were queued for it.
        for job in jobs {
            self.io.to_hasher(Job::Cancel(job));
        }
    }

    /// Files of a set in memory that Not an event could not move: they go by their first name
    /// again, unless a protect has given it back already.
    fn names_stayed(&mut self, stayed: &[(String, String)]) {
        for (from, to) in stayed {
            for f in self.sets.iter_mut().flat_map(|s| s.files.iter_mut()) {
                if f.rel == *to {
                    f.rel = from.clone();
                }
            }
            for cw in self.writers.values_mut().filter_map(|w| w.cw.as_mut()) {
                if cw.rel == *to {
                    cw.rel = from.clone();
                    cw.abs = self.cfg.sd_root.join(from);
                }
            }
        }
    }

    fn delete(
        &mut self,
        paths: Vec<String>,
        ids: Vec<String>,
        include_protected: bool,
        by: &str,
    ) -> Value {
        if paths.len() + ids.len() > 500 {
            return err("too_large", "At most 500 entries.");
        }
        let mut r = self.card_request(Ask::Delete, by);
        r.clips = paths.iter().chain(&ids).map(|k| asked_for(k)).collect();
        let (request, root, found) = (r.id, self.cfg.sd_root.clone(), self.card_found.clone());
        let mut open = self.open_paths();
        let mut in_use = failure("file_in_use", "The file is still being recorded.");
        in_use["retry_after_s"] = json!(self.settings.clip_length_s);
        r.look = Some(Box::new(move |w| {
            open.extend(w.open_rels());
            let sets = crate::storage::scan_names(&root);
            let mut clips = VecDeque::new();
            let mut failed = serde_json::Map::new();
            // Of all cameras, or of the one with the letter `camera`.
            let mut add =
                |key: String, set: Result<&crate::storage::ClipSet, &str>, camera: Option<char>| {
                    let set = match set {
                        Ok(s) => s,
                        Err(why) => {
                            failed.insert(key, failure("not_found", why));
                            return;
                        }
                    };
                    let of_camera = |s: &crate::storage::ClipSet| {
                        let of = |f: &&String| {
                            let name = f.rsplit('/').next().and_then(|n| n.get(s.base.len()..));
                            name.is_some_and(|n| camera.is_none_or(|c| n.starts_with(c)))
                        };
                        s.files.iter().filter(of).cloned().collect::<Vec<_>>()
                    };
                    let mut files = of_camera(set);
                    // A clip with a second name in Event is the protected one, whichever of its
                    // names it was asked for by: deleting either frees the clusters of both. All
                    // of it goes: what only Event has would list as a clip without its video.
                    let twins = !crate::storage::second_names(&sets, &files).is_empty();
                    if twins {
                        let same = |s: &&crate::storage::ClipSet| {
                            s.base.get(2..) == set.base.get(2..)
                                && (s.category == Category::Event || s.loopable())
                        };
                        files = sets.iter().filter(same).flat_map(of_camera).collect();
                    }
                    let protected = twins || !set.loopable();
                    if files.iter().any(|f| open.contains(f)) {
                        failed.insert(key, in_use.clone());
                    } else if protected && !include_protected {
                        failed.insert(key, failure("protected", "Protected clip."));
                    } else {
                        clips.push_back(CardClip {
                            key,
                            files,
                            protected,
                        });
                    }
                };
            for p in paths {
                let Some(name) = p.rsplit('/').next().and_then(|n| ClipName::parse(n).ok()) else {
                    add(p, Err("Not a recording."), None);
                    continue;
                };
                // The file and its companions for the same camera.
                let set = sets.iter().find(|s| s.files.contains(&p));
                add(p, set.ok_or("No such file."), Some(name.camera.letter()));
            }
            for id in ids {
                let set = sets.iter().find(|s| s.is(&id));
                add(id, set.ok_or("No such clip."), None);
            }
            found_on_card(&found).push(CardFound::Clips {
                request,
                clips,
                failed,
            });
        }));
        self.request(r)
    }

    /// The card writer has the pictures of a photo on the card, if `saved`: the reply.
    fn photo_done(&mut self, saved: bool, clip_id: String) -> Value {
        if !saved {
            return err("camera_unavailable", NO_PICTURE);
        }
        self.protected_dirty = true;
        self.bus.send(Push::Event(EventKind::ClipSaved {
            clip_id: clip_id.clone(),
            category: "Photo".into(),
        }));
        ok(json!({"clip_id": clip_id}))
    }

    fn action(&mut self, name: &str, by: &str) -> Value {
        if let Some(f) = &mut self.formatting {
            match name {
                // Applied once the card is back.
                "record_start" | "record_stop" => {
                    let start = name == "record_start";
                    if f.resume != start {
                        f.resume = start;
                        let state = if start { "start" } else { "stop" };
                        self.activity("record", by, json!({"state": state}));
                    }
                    return ok(json!({}));
                }
                "format_sd" => return ok(json!({"formatting": true})),
                "photo" => return err("sd_busy", "The card is being formatted."),
                _ => {}
            }
        }
        match name {
            "record_start" => {
                if !self.recording {
                    self.resume_recording();
                    self.activity("record", by, json!({"state": "start"}));
                }
                ok(json!({}))
            }
            "record_stop" => {
                // The owner's stop holds, also over one the full card had made.
                self.stopped_full = false;
                if self.recording {
                    self.stop_recording_quiet();
                    self.activity("record", by, json!({"state": "stop"}));
                }
                ok(json!({}))
            }
            "photo" => {
                let utc_s = self.utc_at(self.now).div_euclid(1_000_000);
                let local = unix_to_local(utc_s + self.persist.utc_offset_s);
                let index = self.next_index;
                self.next_index = (self.next_index + 1) % 1_000_000;
                let base = ClipName {
                    type_code: "PH".into(),
                    local_time: local,
                    index,
                    camera: Camera::Front,
                    ext: "jpg".into(),
                }
                .base();
                let mut shots = Vec::new();
                for cam in [Camera::Front, Camera::Rear] {
                    if !self.writers.contains_key(&StreamId {
                        camera: cam,
                        kind: StreamKind::Main,
                    }) || (cam == Camera::Rear && !self.rear.records())
                    {
                        continue;
                    }
                    let Ok(jpg) = self.jpeg.lock().expect("jpeg").encode(cam, JpegSize::Photo)
                    else {
                        continue;
                    };
                    let rel = rel_of(Category::Photo, FolderKind::Recording, cam, &base, "jpg");
                    shots.push((self.cfg.sd_root.join(rel), jpg));
                }
                if shots.is_empty() {
                    return err("camera_unavailable", NO_PICTURE);
                }
                let (reply, answer) = self.answer_later();
                let found = self.card_found.clone();
                self.card_tasks += 1;
                self.io.run("photo", move |_| {
                    let mut saved = false;
                    for (path, jpg) in shots {
                        saved |= crate::sys::write_atomic(&path, &jpg).is_ok();
                    }
                    found_on_card(&found).push(CardFound::Photo {
                        saved,
                        clip_id: format!("Photo/{base}"),
                        reply,
                    });
                });
                // Without the writer's thread it is saved by now.
                self.poll_card();
                self.answer(answer)
            }
            "format_sd" => {
                // The start-up check still reads the card on its thread.
                if self.recovery.as_ref().is_some_and(|p| p.done.is_some()) {
                    return err(
                        "sd_busy",
                        "The card is still being checked after the start. Try again in a minute.",
                    );
                }
                let root = self.cfg.sd_root.clone();
                // Recording that only the full card had stopped goes on on the empty one. From
                // here the format carries that ([`PendingFormat::resume`]).
                let was = self.recording || std::mem::take(&mut self.stopped_full);
                self.stop_recording_quiet();
                self.wait_writer();
                self.refuse_requests("sd_busy", "The card is being formatted.");
                let before = crate::storage::scan(&root);
                // Clips that are about to go are not read back to be signed first: that is
                // minutes for a card with a few of them. If the format fails their journals
                // are still there, and the next start completes them.
                for f in unsigned(&before) {
                    self.hasher.cancel_file(&root.join(f), self.next_job);
                }
                // The card's queue, then the hasher, then the journal lines it made: after
                // this the hasher has no work and no file of the card open, so the unmount
                // is not refused and no manifest or journal line comes after the format.
                self.hasher_barrier();
                // The whole card when the recording folder is its mount point; a folder on a
                // card (a lab run) only loses recorderd's folders.
                let whole = self.sd_present && self.storage.whole_card();
                self.activity(
                    "format",
                    by,
                    json!({"clips": before.len(), "protected_clips": before.iter().filter(|s| !s.loopable()).count(),
                           "bytes": before.iter().map(|s| s.bytes).sum::<u64>(), "whole_card": whole}),
                );
                if whole {
                    return self.start_format(was);
                }
                for cat in Category::ALL {
                    let _ = std::fs::remove_dir_all(root.join(cat.folder()));
                }
                if let Ok(rd) = std::fs::read_dir(&root) {
                    for e in rd.flatten() {
                        if dtt_core::media::is_gps_log_name(&e.file_name().to_string_lossy()) {
                            let _ = std::fs::remove_file(e.path());
                        }
                    }
                }
                self.io.run("gps log", |w| {
                    w.gps = None;
                    w.forget_journals();
                });
                self.wait_writer();
                self.protected_dirty = true;
                self.next_index = 1;
                self.sets.clear();
                self.loop_card_changed();
                self.sd_full = false;
                if was {
                    self.resume_when_card();
                }
                ok(json!({}))
            }
            // Factory reset (camweb's `factory_reset` with recorderd as the recorder): every
            // setting back to its default, applied as a patch would be.
            "reset_settings" => {
                let old = self.settings.values();
                self.settings = Settings::default();
                // Before the save: a setting that could not be saved counts all the same.
                crate::runner::set_sound_recorded(self.settings.audio);
                if let Err(e) = self
                    .settings
                    .save(&self.cfg.data_dir.join("recorderd.json"))
                {
                    return err("unavailable", &e.to_string());
                }
                self.shared
                    .speaker_volume
                    .store(self.settings.speaker_volume, Ordering::Relaxed);
                self.detector.threshold_g = if self.parking {
                    self.settings.parking_threshold()
                } else {
                    self.settings.driving_threshold()
                };
                let failed = self.apply_tuning();
                self.apply_rates();
                let new = self.settings.values();
                let changed: Vec<&String> = new
                    .as_object()
                    .map(|n| {
                        n.iter()
                            .filter(|(k, v)| old.get(*k) != Some(v))
                            .map(|(k, _)| k)
                            .collect()
                    })
                    .unwrap_or_default();
                self.activity("settings", by, json!({"reset": true, "changed": changed}));
                self.check_quota();
                let failed: serde_json::Map<String, Value> =
                    failed.into_iter().map(|(k, v)| (k, json!(v))).collect();
                ok(json!({"failed": failed}))
            }
            _ => err("not_supported", "Unknown action."),
        }
    }
}

/// Checks a media path against the protected rule (for tests and camweb's reference).
pub fn is_protected_type(code: &str) -> bool {
    matches!(code, "EV" | "MK")
}
