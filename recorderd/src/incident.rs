//! Incident hashing on the camera (API.md §9.3): per-fragment SHA-256 as fragments are
//! written, catch-up hashing of what was written before the trigger, a journal that survives a
//! power cut, and the signed manifest.
//!
//! Who does what:
//! - The engine hashes each fragment of a flagged file as it writes it ([`LiveHash`]); for a
//!   file flagged from its first byte it also keeps the whole-file SHA-256 running, so closing
//!   it needs no re-read.
//! - The [`Hasher`] thread does everything that reads the card: catch-up of fragments written
//!   before the trigger (read once, straight away), the rest of the whole-file hash for a file
//!   flagged mid-way (read once more at close, from where catch-up stopped), and signing.
//! - Every fragment hash is appended to `.h_<Camera>/<name>.manifest.partial` (JSON lines)
//!   when it is computed. After a power cut, [`complete_pending`] finishes and signs the
//!   manifest at the next boot, re-hashing only what the journal does not have; `signed_at`
//!   then shows the delay.
//!
//! The manifest is dtt-core's `dtt-incident-manifest-v1` with one additive field, `clock`: the
//! GPS time next to the camera clock at the trigger (S11). Unknown fields are ignored by
//! `dtt_core::incident::verify`, and the signature covers the exact bytes, so verifiers that do
//! not know `clock` still verify the manifest (tested).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use dtt_core::encoding::hex;
use dtt_core::incident::{DeviceKey, Fragment, HASH_ALG, MANIFEST_FORMAT, Manifest, ManifestFile};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::hal::Clock;
use crate::timefmt::rfc3339_us;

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

fn append_line(path: &Path, value: &impl Serialize) -> io::Result<()> {
    append_journal(path, &json_line(value)?)
}

/// Appends one journal line and syncs it (the card writer does this after the fragment the
/// line describes is written: [`crate::writer`]).
pub fn append_journal(path: &Path, line: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(line)?;
    f.sync_data()
}

/// Creates a journal with its header.
pub fn create_journal(path: &Path, header: &JournalHeader) -> io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let _ = std::fs::remove_file(path);
    append_line(path, header)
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

/// Live hashing state of one open, flagged file (owned by its writer).
pub struct LiveHash {
    /// Hasher job id.
    pub job: u64,
    /// Journal path.
    pub journal: PathBuf,
    /// Manifest paths (json, sig).
    pub manifest: (PathBuf, PathBuf),
    /// Header.
    pub header: JournalHeader,
    /// Fragments hashed live.
    pub records: Vec<Fragment>,
    /// Whole-file hash, when hashing started at byte 0.
    pub whole: Option<Sha256>,
}

impl LiveHash {
    /// Hashes one fragment as it is written and journals it.
    pub fn add(&mut self, i: u64, offset: u64, bytes: &[u8], at: &str) -> io::Result<()> {
        let line = self.record(i, offset, bytes, at)?;
        append_journal(&self.journal, &line)
    }

    /// Hashes one fragment and returns its journal line, for the caller to append once the
    /// fragment is on the card ([`append_journal`]).
    pub fn record(&mut self, i: u64, offset: u64, bytes: &[u8], at: &str) -> io::Result<Vec<u8>> {
        if let Some(w) = &mut self.whole {
            w.update(bytes);
        }
        let f = fragment(
            i,
            offset,
            hex(&Sha256::digest(bytes)),
            bytes.len() as u64,
            "live",
            at,
        );
        let line = json_line(&f)?;
        self.records.push(f);
        Ok(line)
    }
}

/// Work for the hasher thread.
pub enum Job {
    /// Hash fragments already on the card (`spans`: index, offset, length), straight away.
    CatchUp {
        /// Job id.
        id: u64,
        /// Media file.
        file: PathBuf,
        /// Fragments to hash.
        spans: Vec<(u64, u64, u64)>,
        /// Journal.
        journal: PathBuf,
    },
    /// The file is closed: finish the whole-file hash, write and sign the manifest.
    Finish {
        /// Job id.
        id: u64,
        /// Media file.
        file: PathBuf,
        /// Journal.
        journal: PathBuf,
        /// Manifest paths (json, sig).
        manifest: (PathBuf, PathBuf),
        /// Header (boxed: it is most of the job's size).
        header: Box<JournalHeader>,
        /// Live fragment records.
        live: Vec<Fragment>,
        /// Whole-file SHA-256 if the writer had it from byte 0.
        whole: Option<String>,
        /// Close time.
        closed_at: String,
    },
    /// Forget a job (Not an event); its files are removed by the engine.
    Cancel(u64),
    /// Replies once every earlier job is done.
    Barrier(mpsc::Sender<()>),
}

struct CatchState {
    records: Vec<Fragment>,
    whole: Sha256,
    next: u64,
}

/// Counters for status and tests.
#[derive(Debug, Default)]
pub struct HasherStats {
    /// Manifests signed.
    pub signed: std::sync::atomic::AtomicU64,
    /// Bytes read back from the card.
    pub bytes_read: std::sync::atomic::AtomicU64,
    /// Failures (logged).
    pub failed: std::sync::atomic::AtomicU64,
}

/// The hasher thread.
pub struct Hasher {
    tx: mpsc::Sender<Job>,
    /// Counters.
    pub stats: Arc<HasherStats>,
    cancelled: Arc<Mutex<Cancelled>>,
}

/// Files whose hashing was cancelled (Not an event): `(media path, last job id it covers)`.
/// The lock is held while a job writes to the card, so after [`Hasher::cancel_file`]
/// returns no job will write a journal line or manifest for that file again.
#[derive(Default)]
struct Cancelled(Vec<(PathBuf, u64)>);

impl Cancelled {
    fn covers(&self, file: &Path, job: u64) -> bool {
        self.0.iter().any(|(p, upto)| p == file && job <= *upto)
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
    /// Starts the thread.
    pub fn start(key: Arc<DeviceKey>, clock: Arc<dyn Clock>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let stats = Arc::new(HasherStats::default());
        let st = stats.clone();
        let cancelled: Arc<Mutex<Cancelled>> = Arc::default();
        let cx = cancelled.clone();
        thread::Builder::new()
            .name("hasher".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                crate::sys::set_io_priority(crate::sys::IoPriority::BestEffortLow);
                // SHA-256 of a mid-way protected 4K clip is up to ~250 MB read back and
                // hashed in software: below the engine, writer and feeds for the CPU too.
                crate::sys::set_thread_nice(10);
                let mut state: HashMap<u64, CatchState> = HashMap::new();
                for job in rx {
                    if let Err(e) = run_job(job, &mut state, &key, clock.as_ref(), &st, &cx) {
                        st.failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        eprintln!("recorderd: hasher: {e}");
                    }
                }
            })
            .expect("spawn hasher");
        Self {
            tx,
            stats,
            cancelled,
        }
    }

    /// Stops all hashing of `file` by jobs up to `upto_job` (later jobs, for a clip
    /// protected again, are unaffected). On return, no such job is writing and none will:
    /// the caller can remove the journal and any manifest already written.
    pub fn cancel_file(&self, file: &Path, upto_job: u64) {
        let mut c = self.cancelled.lock().expect("cancelled");
        c.0.push((file.to_owned(), upto_job));
        if c.0.len() > 64 {
            c.0.remove(0);
        }
    }

    /// The job queue (the card writer passes jobs on in order: [`crate::writer::Op::Hash`]).
    pub fn sender(&self) -> mpsc::Sender<Job> {
        self.tx.clone()
    }

    /// Queues a job.
    pub fn send(&self, job: Job) {
        let _ = self.tx.send(job);
    }

    /// Waits until every queued job is done.
    pub fn barrier(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Job::Barrier(tx));
        let _ = rx.recv();
    }
}

fn run_job(
    job: Job,
    state: &mut HashMap<u64, CatchState>,
    key: &DeviceKey,
    clock: &dyn Clock,
    stats: &HasherStats,
    cancelled: &Mutex<Cancelled>,
) -> io::Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    let now = || rfc3339_us(clock.utc_us_at(clock.mono_us()));
    match job {
        Job::CatchUp {
            id,
            file,
            spans,
            journal,
        } => {
            let mut f = File::open(&file)?;
            let mut cs = CatchState {
                records: Vec::new(),
                whole: Sha256::new(),
                next: 0,
            };
            for (i, off, len) in spans {
                if off != cs.next {
                    return Err(io::Error::other("catch-up spans not contiguous"));
                }
                let mut h = Sha256::new();
                read_range(&mut f, off, len, &mut [&mut h, &mut cs.whole])?;
                stats.bytes_read.fetch_add(len, Relaxed);
                let rec = fragment(i, off, hex(&h.finalize()), len, "catch_up", &now());
                // Checked under the lock, held only for the journal write.
                let guard = cancelled.lock().expect("cancelled");
                if guard.covers(&file, id) {
                    return Ok(());
                }
                append_line(&journal, &rec)?;
                drop(guard);
                cs.records.push(rec);
                cs.next = off + len;
            }
            state.insert(id, cs);
        }
        Job::Finish {
            id,
            file,
            journal,
            manifest,
            header,
            live,
            whole,
            closed_at,
        } => {
            let cs = state.remove(&id);
            if cancelled.lock().expect("cancelled").covers(&file, id) {
                return Ok(());
            }
            let size = std::fs::metadata(&file)?.len();
            let (mut records, whole) = match (whole, cs) {
                (Some(w), cs) => (cs.map(|c| c.records).unwrap_or_default(), w),
                (None, Some(mut cs)) => {
                    let mut f = File::open(&file)?;
                    let rest = size - cs.next;
                    read_range(&mut f, cs.next, rest, &mut [&mut cs.whole])?;
                    stats.bytes_read.fetch_add(rest, Relaxed);
                    (cs.records, hex(&cs.whole.finalize()))
                }
                (None, None) => {
                    let mut f = File::open(&file)?;
                    let mut w = Sha256::new();
                    read_range(&mut f, 0, size, &mut [&mut w])?;
                    stats.bytes_read.fetch_add(size, Relaxed);
                    (Vec::new(), hex(&w.finalize()))
                }
            };
            records.extend(live);
            let m = build_manifest(&header, records, size, whole, &closed_at, &now());
            let guard = cancelled.lock().expect("cancelled");
            if guard.covers(&file, id) {
                return Ok(());
            }
            write_signed(&m, key, &manifest, Some(&journal))?;
            drop(guard);
            stats.signed.fetch_add(1, Relaxed);
        }
        Job::Cancel(id) => {
            state.remove(&id);
        }
        Job::Barrier(tx) => {
            let _ = tx.send(());
        }
    }
    Ok(())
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
