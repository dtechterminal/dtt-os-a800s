//! Shared test helpers: temp dirs, the media cache, ffprobe, the card writer's step log.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use recorderd::hal::sim::{VideoSpec, ffprobe};
use recorderd::hal::{CardStep, Clock};
use recorderd::simulation::SimSpec;

/// The clock of a run on the camera's path (`run_threads`, real time): what the paced
/// sources deliver against, as the encoders stamp with the camera's monotonic clock.
pub struct Wall(pub Instant);

impl Clock for Wall {
    fn mono_us(&self) -> u64 {
        self.0.elapsed().as_micros() as u64
    }

    fn utc_us_at(&self, mono_us: u64) -> i64 {
        1_780_000_000_000_000 + mono_us as i64
    }

    fn valid(&self) -> bool {
        true
    }

    fn set_utc_us(&self, _mono_us: u64, _utc_us: i64) -> bool {
        false
    }
}

/// Sleeps until `pts_us` after `t0`: a paced source hands an access unit out when its time
/// has come, at once if that is past (as an encoder's ring does for a reader that is late).
pub fn wait_until(t0: Instant, pts_us: u64) {
    if let Some(w) = (t0 + Duration::from_micros(pts_us)).checked_duration_since(Instant::now()) {
        std::thread::sleep(w);
    }
}

/// Polls `done` every 10 ms; panics with `what` after `limit`.
pub fn wait_for(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let end = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Sets the flag when it goes: the thread that is to stop `run_threads` does so also when it
/// gives up (its wait panicked), and the test fails with that thread's words instead of
/// running for ever.
pub struct StopAtEnd(pub Arc<AtomicBool>);

impl Drop for StopAtEnd {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// One step of the card writer by the file it touched: `F` the front's main file, `B` the
/// rear's, `L` the front's low-resolution file. Or a mark a test put between two steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardEvent {
    /// A clip was created (and its first bytes synced).
    Created(char),
    /// A fragment was written.
    Written(char),
    /// `fdatasync` returned.
    Synced(char),
    /// The clip was closed.
    Closed(char),
    /// An Incident journal was started.
    JournalCreated,
    /// Lines were appended to an Incident journal.
    JournalLines,
    /// The test's own mark, with its time in seconds.
    Mark(u64),
}

/// The card writer's steps in the order it took them (`SimStorage::on_step`): which file
/// was written and which synced, and so who synced whom.
#[derive(Debug, Default)]
pub struct StepLog {
    files: HashMap<u64, char>,
    /// The steps.
    pub events: Vec<CardEvent>,
    /// The paced write-back the writer did between them.
    pub paced: PacedLog,
}

/// What the card writer's paced write-back did, from its `WritebackStarted` and
/// `WritebackDone` steps: they are kept out of `events`, which is about what the card
/// holds for certain.
#[derive(Debug, Default)]
pub struct PacedLog {
    /// Ranges started and not yet waited for, oldest first: clip, from, to.
    open: Vec<(u64, u64, u64)>,
    /// Bytes in `open` now.
    pub held: u64,
    /// The most `held` ever was.
    pub max_held: u64,
    /// Ranges started.
    pub started: u64,
    /// Ranges waited for.
    pub done: u64,
    /// What went against the rules, in words: a range that is not whole pages, a wait for
    /// a range that was not the oldest one.
    pub wrong: Vec<String>,
}

impl PacedLog {
    fn started(&mut self, clip: u64, from: u64, to: u64) {
        if from >= to || !from.is_multiple_of(4096) || !to.is_multiple_of(4096) {
            self.wrong.push(format!(
                "clip {clip}: range {from}..{to} is not whole pages"
            ));
        }
        self.open.push((clip, from, to));
        self.held += to - from;
        self.max_held = self.max_held.max(self.held);
        self.started += 1;
    }

    fn done(&mut self, clip: u64, from: u64, to: u64) {
        if self.open.first() != Some(&(clip, from, to)) {
            self.wrong.push(format!(
                "clip {clip}: waited for {from}..{to}, the oldest was {:?}",
                self.open.first()
            ));
        }
        self.open.retain(|r| *r != (clip, from, to));
        self.held = self.open.iter().map(|r| r.2 - r.1).sum();
        self.done += 1;
    }

    /// A sync or a close of `clip`: the writer forgets its ranges, they are on the card.
    fn forget(&mut self, clip: u64) {
        self.open.retain(|r| r.0 != clip);
        self.held = self.open.iter().map(|r| r.2 - r.1).sum();
    }
}

impl StepLog {
    /// Takes one step down.
    pub fn step(&mut self, step: &CardStep<'_>) {
        let of = |files: &HashMap<u64, char>, id: &u64| files.get(id).copied().unwrap_or('?');
        let e = match step {
            CardStep::Created { clip, path, .. } => {
                let p = path.to_string_lossy();
                let c = if p.contains("/.s_") {
                    'L'
                } else if p.contains("/Back/") {
                    'B'
                } else {
                    'F'
                };
                self.files.insert(*clip, c);
                CardEvent::Created(c)
            }
            CardStep::Written { clip, .. } => CardEvent::Written(of(&self.files, clip)),
            CardStep::Synced { clip, .. } => {
                self.paced.forget(*clip);
                CardEvent::Synced(of(&self.files, clip))
            }
            CardStep::Closed { clip } => {
                self.paced.forget(*clip);
                CardEvent::Closed(of(&self.files, clip))
            }
            CardStep::JournalCreated { .. } => CardEvent::JournalCreated,
            CardStep::JournalLines { .. } => CardEvent::JournalLines,
            CardStep::WritebackStarted { clip, from, to } => {
                self.paced.started(*clip, *from, *to);
                return;
            }
            CardStep::WritebackDone { clip, from, to } => {
                self.paced.done(*clip, *from, *to);
                return;
            }
        };
        self.events.push(e);
    }

    /// The most fragments a file of `which` ever had written and not synced: what a power
    /// cut at the worst step costs it on the card.
    pub fn most_unsynced(&self, which: char) -> u32 {
        let (mut n, mut most) = (0, 0);
        for e in &self.events {
            match e {
                CardEvent::Written(c) if *c == which => {
                    n += 1;
                    most = most.max(n);
                }
                CardEvent::Created(c) | CardEvent::Synced(c) if *c == which => n = 0,
                _ => {}
            }
        }
        most
    }

    /// The sync bursts in `events`: for each fragment of the front that synced its file,
    /// the files synced right behind it, in order (`"F"`, `"FB"`, `"FBL"` and so on). A
    /// close's own sync is not part of a burst.
    pub fn bursts(events: &[CardEvent]) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < events.len() {
            if events[i] == CardEvent::Written('F') && events[i + 1] == CardEvent::Synced('F') {
                let mut b = String::new();
                let mut k = i + 1;
                while let Some(CardEvent::Synced(c)) = events.get(k) {
                    if events.get(k + 1) == Some(&CardEvent::Closed(*c)) {
                        break;
                    }
                    b.push(*c);
                    k += 1;
                }
                out.push(b);
                i = k;
            } else {
                i += 1;
            }
        }
        out
    }

    /// Syncs of `which` that were neither part of a burst (right behind another file's
    /// sync) nor its close's own: the file synced on its own count. Their positions.
    pub fn own_syncs(events: &[CardEvent], which: char) -> Vec<usize> {
        (0..events.len())
            .filter(|&i| {
                events[i] == CardEvent::Synced(which)
                    && !matches!(
                        i.checked_sub(1).map(|p| events[p]),
                        Some(CardEvent::Synced(_))
                    )
                    && events.get(i + 1) != Some(&CardEvent::Closed(which))
            })
            .collect()
    }
}

/// A fresh directory under the target's temp dir.
pub fn tempdir(tag: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{tag}-{}", dtt_core::encoding::random_id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A fresh directory in memory where the host has one (`/dev/shm`), else as [`tempdir`]: for
/// a test that judges how long the card or the engine took. On the host's disk it would judge
/// that one too: with other work on it a single `fdatasync` took more than 600 ms.
pub fn tempdir_in_ram(tag: &str) -> PathBuf {
    let d = Path::new("/dev/shm").join(format!("dtt-{tag}-{}", dtt_core::encoding::random_id()));
    match std::fs::create_dir(&d) {
        Ok(()) => d,
        Err(_) => tempdir(tag),
    }
}

/// Generated media, shared by all tests (cached across runs).
pub fn media() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("media")
}

/// A small, fast simulation spec: 640×360 front, 320×180 low, 640×360 rear at 30 fps.
pub fn spec(seconds: u64) -> SimSpec {
    let mut s = SimSpec::small(&media(), seconds);
    let v = |w, h, pattern: &str| VideoSpec {
        width: w,
        height: h,
        fps: 30,
        seconds: 4,
        pattern: pattern.into(),
    };
    s.front = v(640, 360, "testsrc2");
    s.front_low = Some(v(320, 180, "testsrc2"));
    s.rear = Some(v(640, 360, "testsrc"));
    s
}

/// What ffprobe says about a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    /// Codec names per stream (e.g. `hevc`, `aac`).
    pub codecs: Vec<String>,
    /// Decoded video frames (`-count_frames`).
    pub video_frames: u64,
}

/// Runs ffprobe with decoding; panics with its output if it reports any error.
pub fn probe(path: &Path) -> Probe {
    let out = Command::new(ffprobe())
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            "stream=codec_type,codec_name,nb_read_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success() && stderr.trim().is_empty(),
        "ffprobe {}: {stderr}",
        path.display()
    );
    let mut p = Probe {
        codecs: Vec::new(),
        video_frames: 0,
    };
    for line in stdout.lines() {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 3 {
            continue;
        }
        p.codecs.push(f[0].to_owned());
        if f[1] == "video" {
            p.video_frames = f[2].parse().unwrap_or(0);
        }
    }
    p
}

/// Every `.mp4` under a directory.
pub fn mp4s(root: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    fn walk(d: &Path, v: &mut Vec<PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, v);
                } else if p.extension().is_some_and(|x| x == "mp4") {
                    v.push(p);
                }
            }
        }
    }
    walk(root, &mut v);
    v.sort();
    v
}

/// What [`gop_chain`] found in one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chain {
    /// Video samples.
    pub samples: u64,
    /// Places where frames are missing (always right before a key frame when the chain holds).
    pub gaps: u64,
}

/// Checks the reference chain of a clip's video track, test side: the simulation's streams are
/// IPPP with a key frame every `gop` frames at `fps`, so a sample may follow the previous one by
/// exactly one frame, or start a later GOP as a sync sample. Anything else (a P-frame after a
/// hole) is a broken reference. `Err` names the first problem.
pub fn gop_chain(path: &Path, fps: u32, gop: u64) -> Result<Chain, String> {
    use recorderd::mp4::{FLAGS_SYNC, VIDEO_TIMESCALE, parse::scan_bytes};
    let b = std::fs::read(path).map_err(|e| e.to_string())?;
    let l = scan_bytes(&b);
    if let Some(p) = &l.problem {
        return Err(format!("layout: {p}"));
    }
    let video = l
        .tracks
        .iter()
        .find(|t| &t.handler == b"vide")
        .ok_or("no video track")?
        .id;
    let mut c = Chain::default();
    let mut prev: Option<u64> = None;
    for f in &l.fragments {
        for t in f.moof.trafs.iter().filter(|t| t.track_id == video) {
            let mut dt = t.base_decode_time;
            for s in &t.samples {
                let frame =
                    (dt as f64 * f64::from(fps) / f64::from(VIDEO_TIMESCALE)).round() as u64;
                let sync = s.flags == FLAGS_SYNC;
                if sync != frame.is_multiple_of(gop) {
                    return Err(format!("frame {frame}: sync flag {sync}"));
                }
                match prev {
                    None if !sync => return Err(format!("starts at non-key frame {frame}")),
                    Some(p) if frame != p + 1 => {
                        if !sync || frame <= p {
                            return Err(format!(
                                "frame {frame} after frame {p}: missing references"
                            ));
                        }
                        c.gaps += 1;
                    }
                    _ => {}
                }
                prev = Some(frame);
                c.samples += 1;
                dt += u64::from(s.duration);
            }
        }
    }
    Ok(c)
}
