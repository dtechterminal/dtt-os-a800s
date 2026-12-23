//! SHA-256 of Incident clips off the engine thread (restructure S04).
//!
//! The engine used to hash every fragment of a flagged clip itself, twice over (the fragment
//! and the running whole-file hash): an estimated 430 to 640 ms of every second at 4K. Now a
//! flagged clip queues a hasher job behind each fragment's write, sharing the fragment's
//! bytes; the `hasher` thread does all the hashing and sends the journal lines to the card
//! writer.
//!
//! What is checked here:
//! - the engine does not wait for a slow hasher, and nothing is left out of a manifest;
//! - the bytes the hasher holds never pass its budget, a fragment that does not fit is read
//!   back from the card (`catch_up`), and the fragments after it are hashed from memory again;
//! - a fragment larger than the whole budget (a front second from about 68 Mbit/s) is hashed
//!   from memory when the hasher holds nothing, and is then the only thing it holds;
//! - after `cancel_file` returns, neither the hasher nor the card writer writes a journal
//!   line or a manifest for that file, and a line that comes late never makes a journal
//!   (Not an event, delete, a finished job); a job cancelled before its journal was made
//!   makes none;
//! - a clip protected again after Not an event is hashed again.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use common::{Wall, tempdir, tempdir_in_ram, wait_for};
use dtt_core::incident::DeviceKey;
use recorderd::engine::{Command, Engine};
use recorderd::hal::StreamId;
use recorderd::incident::{
    FragmentBytes, HELD_BYTES, Hasher, HasherConfig, Job, JournalHeader, JournalOp, SLICE_BYTES,
    link,
};
use recorderd::mp4::write::Parts;
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use recorderd::writer::{Io, Op, WorkerEnv};
use serde_json::Value;

const MIB: usize = 1 << 20;

/// A card writer on its thread with a hasher behind it, as the engine makes them.
struct Rig {
    dir: PathBuf,
    io: Io,
    hasher: Hasher,
    key: Arc<DeviceKey>,
}

impl Rig {
    fn new(tag: &str, cfg: HasherConfig) -> Self {
        let dir = tempdir(tag);
        let key = Arc::new(DeviceKey::generate());
        let (link, jobs) = link(cfg);
        let (io, _events) = Io::thread(WorkerEnv {
            storage: None,
            hasher: Some(link.clone()),
            ..WorkerEnv::default()
        })
        .unwrap();
        let clock = Arc::new(Wall(Instant::now()));
        let hasher = Hasher::start(link, jobs, io.clone(), key.clone(), clock, cfg);
        Self {
            dir,
            io,
            hasher,
            key,
        }
    }

    /// Writer, hasher, writer: everything queued is done and the journal lines are written.
    fn barrier(&self) {
        self.io.barrier();
        self.hasher.barrier();
        self.io.barrier();
    }

    /// The card writer has run every op queued so far. Not a barrier: nothing is written
    /// that would not have been written anyway.
    fn writer_idle(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.io.run("test mark", move |_| {
            let _ = tx.send(());
        });
        rx.recv().unwrap();
    }

    fn paths(&self, name: &str) -> Paths {
        let h = self.dir.join("Event/.h_Front");
        Paths {
            media: self.dir.join("Event/Front").join(name),
            journal: h.join(format!("{name}.manifest.partial")),
            json: h.join(format!("{name}.manifest.json")),
            sig: h.join(format!("{name}.manifest.sig")),
        }
    }

    fn header(&self, name: &str) -> Box<JournalHeader> {
        Box::new(JournalHeader {
            v: 1,
            camera_id: "0123456789abcdef".into(),
            device_key_id: self.key.key_id(),
            clip_id: "Event/EV20261218-090000-000001".into(),
            reason: "gsensor".into(),
            path: format!("Event/Front/{name}"),
            time_valid: true,
            started_at: "2026-12-18T09:00:00.000000Z".into(),
            clock: None,
        })
    }

    /// A flagged clip open on the writer, hashed from its first byte: the create, the
    /// journal, the job and the init segment as fragment 0. Returns the writer's file id.
    fn open_clip(&self, p: &Paths, name: &str, job: u64, init: Vec<u8>) -> u64 {
        let id = self.io.next_id();
        let first = Arc::new(Parts::from(init.clone()));
        self.io
            .submit(Op::Create {
                id,
                stream: StreamId::FRONT_MAIN,
                abs: p.media.clone(),
                rel: format!("Event/Front/{name}"),
                init,
            })
            .unwrap();
        self.io.journal(JournalOp::Open {
            job,
            path: p.journal.clone(),
            header: self.header(name),
            media: p.media.clone(),
            clip: Some(id),
        });
        self.io.to_hasher(Job::Start {
            id: job,
            file: p.media.clone(),
            clip: Some(id),
            spans: Vec::new(),
        });
        self.io.to_hasher(Job::Fragment {
            id: job,
            clip: id,
            i: 0,
            offset: 0,
            len: first.len() as u64,
            bytes: Some(FragmentBytes::new(first)),
            at: "t0".into(),
        });
        id
    }

    /// One fragment: its write, and behind it the hasher job with the same bytes.
    fn fragment(&self, clip: u64, job: u64, i: u64, offset: u64, bytes: Vec<u8>, sync: bool) {
        let bytes = Arc::new(Parts::from(bytes));
        self.io
            .submit(Op::Write {
                id: clip,
                stream: StreamId::FRONT_MAIN,
                bytes: bytes.clone(),
                offset,
                sync: sync.into(),
                end_us: None,
                frames: 30,
            })
            .unwrap();
        self.io.to_hasher(Job::Fragment {
            id: job,
            clip,
            i,
            offset,
            len: bytes.len() as u64,
            bytes: Some(FragmentBytes::new(bytes)),
            at: format!("t{i}"),
        });
    }

    fn close_clip(&self, p: &Paths, name: &str, clip: u64, job: u64) {
        self.io
            .submit(Op::Close {
                id: clip,
                stream: StreamId::FRONT_MAIN,
            })
            .unwrap();
        self.finish(p, name, job);
    }

    fn finish(&self, p: &Paths, name: &str, job: u64) {
        self.io.to_hasher(Job::Finish {
            id: job,
            journal: p.journal.clone(),
            manifest: (p.json.clone(), p.sig.clone()),
            header: self.header(name),
            closed_at: "2026-12-18T09:01:00.000000Z".into(),
        });
    }

    /// A closed file of `spans` fragments of `len` bytes, protected after it was written: the
    /// journal, a job that reads all of it back, and the finish.
    fn closed_clip(&self, p: &Paths, name: &str, job: u64, spans: u64, len: usize) {
        let mut all = Vec::new();
        let mut list = Vec::new();
        for i in 0..spans {
            list.push((i, all.len() as u64, len as u64));
            all.extend(noise(len, i));
        }
        std::fs::create_dir_all(p.media.parent().unwrap()).unwrap();
        std::fs::write(&p.media, &all).unwrap();
        self.io.journal(JournalOp::Open {
            job,
            path: p.journal.clone(),
            header: self.header(name),
            media: p.media.clone(),
            clip: None,
        });
        self.io.to_hasher(Job::Start {
            id: job,
            file: p.media.clone(),
            clip: None,
            spans: list,
        });
        self.finish(p, name, job);
    }

    /// The manifest of a clip, checked against the file with the device key.
    fn verified(&self, p: &Paths) -> Value {
        let (mj, sig) = (
            std::fs::read(&p.json).unwrap(),
            std::fs::read(&p.sig).unwrap(),
        );
        let media = std::fs::read(&p.media).unwrap();
        let v = dtt_core::incident::verify(&mj, &sig, &self.key.public_key(), &media);
        assert!(v.is_valid(), "{v:?}");
        serde_json::from_slice(&mj).unwrap()
    }
}

struct Paths {
    media: PathBuf,
    journal: PathBuf,
    json: PathBuf,
    sig: PathBuf,
}

impl Paths {
    /// Nothing of the clip's hashing is on the card.
    fn none_left(&self) -> bool {
        !self.journal.exists() && !self.json.exists() && !self.sig.exists() && !self.temp_left()
    }

    /// A temp file of the manifest or its signature is on the card (the hasher writes them
    /// before it takes the cancel lock, and removes them itself when the job is cancelled).
    fn temp_left(&self) -> bool {
        [&self.json, &self.sig].iter().any(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            p.with_file_name(format!(".{name}.tmp")).exists()
        })
    }
}

/// `len` bytes that differ per `seed`.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn hashed(m: &Value) -> Vec<&str> {
    m["fragments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["hashed"].as_str().unwrap())
        .collect()
}

/// The plan's RAM bound with its real number: 24 MiB of fragments reach a hasher that is far
/// slower than the card. It never holds more than 8 MiB; the fragments that did not fit are
/// read back from the card and are in the manifest as `catch_up`; none is left out.
#[test]
fn the_hasher_never_holds_more_than_its_budget_and_leaves_no_fragment_out() {
    let cfg = HasherConfig {
        held_bytes: HELD_BYTES,
        slow_bytes_per_s: Some(16 << 20),
        ..Default::default()
    };
    let rig = Rig::new("hash-budget", cfg);
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    let clip = rig.open_clip(&p, name, 1, noise(1024, 99));
    let mut offset = 1024u64;
    for i in 1..=24u64 {
        // Not synced one by one: the card takes them far faster than the hasher hashes.
        rig.fragment(clip, 1, i, offset, noise(MIB, i), i == 24);
        offset += MIB as u64;
    }
    rig.close_clip(&p, name, clip, 1);
    rig.barrier();

    let st = rig.hasher.stats();
    let (live, read_back) = (st.live.load(Relaxed), st.read_back.load(Relaxed));
    assert!(
        st.max_held.load(Relaxed) <= HELD_BYTES,
        "held {} bytes",
        st.max_held.load(Relaxed)
    );
    assert!(
        st.max_held.load(Relaxed) >= 4 * MIB as u64,
        "the budget was used"
    );
    assert_eq!(st.held.load(Relaxed), 0, "everything was let go");
    assert_eq!(live + read_back, 25, "the init segment and 24 fragments");
    assert!(
        live >= 2 && read_back >= 8,
        "{live} live, {read_back} read back"
    );
    assert_eq!(
        st.catch_up.load(Relaxed),
        0,
        "nothing was before the trigger"
    );
    assert_eq!(st.failed.load(Relaxed), 0);
    let status = rig.hasher.status();
    assert_eq!(status["budget_bytes"], HELD_BYTES);
    assert_eq!(status["fragments"]["live"], live);
    let share = status["live_share"].as_f64().unwrap();
    assert!((share - live as f64 / 25.0).abs() < 1e-9, "{status}");

    // The manifest: every fragment, contiguous, valid for the file; the labels say which were
    // hashed from memory and which from the card. The journal is gone.
    let m = rig.verified(&p);
    let labels = hashed(&m);
    assert_eq!(labels.len(), 25);
    assert_eq!(labels.iter().filter(|l| **l == "live").count() as u64, live);
    assert_eq!(
        labels.iter().filter(|l| **l == "catch_up").count() as u64,
        read_back
    );
    assert_eq!(labels[0], "live", "the init segment fitted");
    assert!(!p.journal.exists(), "the journal went with the manifest");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// One fragment misses the memory path; the next one is hashed from memory all the same. The
/// whole-file hash, which needs the bytes in file order, is behind by the missed fragment and
/// is brought up from the card; it does not hold up the fragment that came after.
#[test]
fn a_fragment_that_missed_memory_does_not_send_the_rest_of_the_clip_to_the_card() {
    let cfg = HasherConfig {
        held_bytes: 3 * MIB as u64 / 2,
        slow_bytes_per_s: Some(4 << 20),
        ..Default::default()
    };
    let rig = Rig::new("hash-miss", cfg);
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    let clip = rig.open_clip(&p, name, 1, noise(1024, 99));
    // A fits. B does not fit beside A, which is still being hashed when B is written (A
    // takes 0.25 s at this pace, and B is not synced by itself, so it follows A at once): B
    // is passed on without its bytes. It is three turns of read-back long.
    let big = 3 * SLICE_BYTES as usize;
    rig.fragment(clip, 1, 1, 1024, noise(MIB, 1), true);
    rig.fragment(clip, 1, 2, 1024 + MIB as u64, noise(big, 2), false);
    let st = rig.hasher.stats();
    rig.io.barrier();
    wait_for("A is hashed", Duration::from_secs(20), || {
        st.live.load(Relaxed) == 2 && st.held.load(Relaxed) == 0
    });
    // C comes while B is still being read back (B takes 0.75 s at this pace).
    let c_at = 1024 + (MIB + big) as u64;
    rig.fragment(clip, 1, 3, c_at, noise(MIB, 3), true);
    rig.io.barrier();
    wait_for("C is hashed", Duration::from_secs(20), || {
        st.live.load(Relaxed) == 3
    });
    assert_eq!(
        st.read_back.load(Relaxed),
        0,
        "C was hashed from memory before B had been read back"
    );
    rig.close_clip(&p, name, clip, 1);
    rig.barrier();

    assert_eq!(
        (st.live.load(Relaxed), st.read_back.load(Relaxed)),
        (3, 1),
        "the init segment, A and C from memory; B from the card"
    );
    // The whole-file hash took the init segment and A from memory; B and C from the card.
    assert_eq!(st.whole_ram.load(Relaxed), 1024 + MIB as u64);
    assert_eq!(st.bytes_read.load(Relaxed), (big + MIB) as u64);
    let m = rig.verified(&p);
    assert_eq!(hashed(&m), ["live", "live", "catch_up", "live"]);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// A fragment larger than the whole budget is hashed from memory when the hasher holds
/// nothing. A front second is that large from about 68 Mbit/s (the setting goes to 80), and
/// until this was fixed such a fragment never went along with its bytes: every front
/// fragment was read back from the card it had just been written to, and the whole-file
/// hash never came from memory.
#[test]
fn a_fragment_larger_than_the_budget_is_hashed_from_memory_when_nothing_is_held() {
    // One second at 80 Mbit/s.
    const BIG: usize = 10_000_000;
    assert!(BIG as u64 > HELD_BYTES);
    let rig = Rig::new("hash-big", HasherConfig::default());
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    let clip = rig.open_clip(&p, name, 1, noise(1024, 99));
    let st = rig.hasher.stats();
    let mut offset = 1024u64;
    for i in 1..=3u64 {
        // A hasher that keeps up: it is done with the fragment before when the next comes.
        rig.io.barrier();
        wait_for(
            "the hasher is done with what it has",
            Duration::from_secs(60),
            || {
                st.live.load(Relaxed) + st.read_back.load(Relaxed) == i
                    && st.held.load(Relaxed) == 0
            },
        );
        rig.fragment(clip, 1, i, offset, noise(BIG, i), true);
        offset += BIG as u64;
    }
    rig.close_clip(&p, name, clip, 1);
    rig.barrier();

    assert_eq!(
        (
            st.live.load(Relaxed),
            st.read_back.load(Relaxed),
            st.catch_up.load(Relaxed)
        ),
        (4, 0, 0),
        "the init segment and three fragments, all from memory"
    );
    assert_eq!(st.bytes_read.load(Relaxed), 0, "nothing read from the card");
    assert_eq!(
        st.whole_ram.load(Relaxed),
        offset,
        "the whole-file hash too"
    );
    // The most held is one such fragment: more than the budget, and never two.
    assert_eq!(st.max_held.load(Relaxed), BIG as u64);
    assert_eq!(st.held.load(Relaxed), 0);
    assert_eq!(st.failed.load(Relaxed), 0);
    let status = rig.hasher.status();
    assert_eq!(status["live_share"], 1.0, "{status}");
    assert_eq!(status["budget_bytes"], HELD_BYTES);
    assert_eq!(status["max_held_bytes"], BIG as u64);
    let m = rig.verified(&p);
    assert_eq!(hashed(&m), ["live"; 4]);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// A fragment over the budget goes along only when nothing is held, so what the hasher
/// holds stays bounded by the budget or by that one fragment: one that comes while it is
/// held is read back, however small.
#[test]
fn a_fragment_over_the_budget_is_held_alone() {
    let cfg = HasherConfig {
        held_bytes: MIB as u64,
        slow_bytes_per_s: Some(4 << 20),
        ..Default::default()
    };
    let rig = Rig::new("hash-big-alone", cfg);
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    let clip = rig.open_clip(&p, name, 1, noise(1024, 99));
    let st = rig.hasher.stats();
    rig.io.barrier();
    wait_for(
        "the init segment is hashed",
        Duration::from_secs(20),
        || st.live.load(Relaxed) == 1 && st.held.load(Relaxed) == 0,
    );
    // X is one and a half budgets: it goes along, nothing is held. Y comes right behind
    // it (it is not synced by itself), while X is being hashed (0.375 s at this pace), and
    // does not.
    let big = 3 * MIB / 2;
    let small = 64 * 1024;
    rig.fragment(clip, 1, 1, 1024, noise(big, 1), true);
    rig.fragment(clip, 1, 2, (1024 + big) as u64, noise(small, 2), false);
    rig.io.barrier();
    wait_for("X and Y are hashed", Duration::from_secs(20), || {
        st.live.load(Relaxed) + st.read_back.load(Relaxed) == 3 && st.held.load(Relaxed) == 0
    });
    // Z, as large as X, when nothing is held again.
    rig.fragment(clip, 1, 3, (1024 + big + small) as u64, noise(big, 3), true);
    rig.close_clip(&p, name, clip, 1);
    rig.barrier();

    assert_eq!(
        (st.live.load(Relaxed), st.read_back.load(Relaxed)),
        (3, 1),
        "the init segment, X and Z from memory; Y from the card"
    );
    assert_eq!(
        st.max_held.load(Relaxed),
        big as u64,
        "one fragment over the budget, and nothing beside it"
    );
    assert_eq!(st.held.load(Relaxed), 0);
    assert_eq!(st.failed.load(Relaxed), 0);
    let m = rig.verified(&p);
    assert_eq!(hashed(&m), ["live", "live", "catch_up", "live"]);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// The cancel rule across the two threads that write: once `cancel_file` has returned,
/// neither the hasher (manifest) nor the card writer (journal lines) writes for that file,
/// whatever the hasher was doing. The engine then removes the journal and the manifest, and
/// they must stay removed. Tried at many moments of a job, the last ones after it finished.
#[test]
fn after_cancel_no_journal_line_and_no_manifest_is_written() {
    let rig = Rig::new(
        "hash-cancel",
        HasherConfig {
            held_bytes: HELD_BYTES,
            slow_bytes_per_s: Some(4 << 20),
            ..Default::default()
        },
    );
    let mut cancelled_mid_job = 0;
    for round in 0..24u64 {
        let name = format!("EV20261218-0900{round:02}-000001F.mp4");
        let p = rig.paths(&name);
        let job = round + 1;
        // 16 fragments of 16 KiB: 64 ms of hashing at this pace.
        rig.closed_clip(&p, &name, job, 16, 16 * 1024);
        std::thread::sleep(Duration::from_millis(round * 4));
        // What Not an event and delete do: the writer's queue first, then the cancel, then
        // the files.
        rig.io.barrier();
        rig.hasher.cancel_file(&p.media, job + 1);
        if !p.json.exists() {
            cancelled_mid_job += 1;
        }
        // From here nothing may be written. Even rounds leave the journal where it is and
        // compare it; odd rounds remove everything, as the engine does.
        let journal = std::fs::read(&p.journal).ok();
        let manifest = std::fs::read(&p.json).ok();
        if round % 2 == 1 {
            for f in [&p.journal, &p.json, &p.sig] {
                let _ = std::fs::remove_file(f);
            }
        }
        // A line that comes as late as can be, besides the ones the hasher still sends.
        rig.io.journal(JournalOp::Line {
            job,
            end: 16 * 1024,
            line: b"{\"late\":true}\n".to_vec(),
        });
        rig.barrier();
        if round % 2 == 1 {
            assert!(p.none_left(), "round {round}: written after the cancel");
        } else {
            assert_eq!(
                std::fs::read(&p.journal).ok(),
                journal,
                "round {round}: a journal line after the cancel"
            );
            assert_eq!(
                std::fs::read(&p.json).ok(),
                manifest,
                "round {round}: a manifest after the cancel"
            );
            assert!(!p.temp_left(), "round {round}: a temp file was left");
        }
    }
    assert!(
        cancelled_mid_job >= 4,
        "only {cancelled_mid_job} cancels came while the job ran"
    );
    assert_eq!(rig.hasher.stats().failed.load(Relaxed), 0);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// A journal is made by its job's start and by nothing else. Once the manifest is signed and
/// the journal removed, a line for that job does not bring it back; nor does a line for a job
/// the writer never heard of.
#[test]
fn a_late_line_never_makes_a_journal() {
    let rig = Rig::new("hash-late-line", HasherConfig::default());
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    rig.closed_clip(&p, name, 1, 4, 4096);
    rig.barrier();
    rig.verified(&p);
    assert!(!p.journal.exists(), "the journal went with the manifest");
    let before = rig.hasher.stats().journal_dropped.load(Relaxed);
    for job in [1, 7] {
        rig.io.journal(JournalOp::Line {
            job,
            end: 4096,
            line: b"{\"late\":true}\n".to_vec(),
        });
    }
    rig.barrier();
    assert!(!p.journal.exists(), "a late line made the journal again");
    assert_eq!(
        rig.hasher.stats().journal_dropped.load(Relaxed),
        before + 2,
        "both lines were dropped, and counted"
    );
    // The same while a job is open: its journal is removed under it (as a delete does after
    // the cancel), and the lines still to come do not make it again.
    let name = "EV20261218-090100-000002F.mp4";
    let p = rig.paths(name);
    let clip = rig.open_clip(&p, name, 2, noise(512, 1));
    rig.fragment(clip, 2, 1, 512, noise(4096, 2), true);
    rig.barrier();
    let journal = std::fs::read_to_string(&p.journal).unwrap();
    assert_eq!(
        journal.lines().count(),
        3,
        "header, init, fragment: {journal}"
    );
    std::fs::remove_file(&p.journal).unwrap();
    rig.fragment(clip, 2, 2, 512 + 4096, noise(4096, 3), true);
    rig.barrier();
    assert!(!p.journal.exists(), "a line made the journal again");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// A job cancelled before the card writer came to its journal makes none: not the journal,
/// not a line, not a manifest. A later job for the same file is not covered and makes its own.
#[test]
fn a_job_cancelled_before_its_journal_was_made_makes_none() {
    let rig = Rig::new("hash-cancel-first", HasherConfig::default());
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    std::fs::create_dir_all(p.journal.parent().unwrap()).unwrap();
    // Not an event or a delete came first: every job below 2 is cancelled for this file.
    rig.hasher.cancel_file(&p.media, 2);
    rig.closed_clip(&p, name, 1, 4, 4096);
    rig.barrier();
    for f in [&p.journal, &p.json, &p.sig] {
        assert!(!f.exists(), "{} was made after the cancel", f.display());
    }
    assert_eq!(rig.hasher.stats().signed.load(Relaxed), 0);
    // Protected again: job 2.
    rig.closed_clip(&p, name, 2, 4, 4096);
    rig.barrier();
    rig.verified(&p);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// A line waits in memory until the bytes it names are synced, and the lines that are due go
/// to the card in one append with one `fdatasync`.
#[test]
fn journal_lines_wait_for_the_sync_and_go_in_one_append() {
    let rig = Rig::new("hash-journal", HasherConfig::default());
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    let clip = rig.open_clip(&p, name, 1, noise(512, 1));
    rig.barrier();
    let lines = |p: &Paths| std::fs::read_to_string(&p.journal).unwrap().lines().count();
    let st = rig.hasher.stats();
    // The init segment was synced by the create: its line is there.
    assert_eq!(lines(&p), 2, "header and init segment");
    assert_eq!(st.journal_syncs.load(Relaxed), 1);
    // Five fragments written, none synced: all hashed, no line on the card.
    for i in 1..=5u64 {
        rig.fragment(clip, 1, i, 512 + (i - 1) * 4096, noise(4096, i), false);
    }
    rig.barrier();
    assert_eq!(st.live.load(Relaxed), 6);
    assert_eq!(lines(&p), 2, "a line named bytes that were not synced");
    // The sync: five lines, one append.
    rig.io.submit(Op::Sync { id: clip }).unwrap();
    rig.io.barrier();
    assert_eq!(lines(&p), 7);
    assert_eq!(st.journal_lines.load(Relaxed), 6);
    assert_eq!(st.journal_syncs.load(Relaxed), 2);
    // Every line names bytes of the file as it is on the card.
    let (_, records) = recorderd::incident::read_journal(&p.journal).unwrap();
    let size = std::fs::metadata(&p.media).unwrap().len();
    assert_eq!(records.len(), 6);
    assert!(records.iter().all(|r| r.offset + r.length <= size));
    rig.close_clip(&p, name, clip, 1);
    rig.barrier();
    assert_eq!(hashed(&rig.verified(&p)), ["live"; 6]);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// A stop closes every clip and waits for the card writer, not for the hasher: the lines of
/// the fragments hashed last come after the writer's last barrier, and no sync of a clip
/// follows that would take them along. They used to stay in memory until the power went, and
/// the next start hashed those fragments from the card as it found them. With no clip open a
/// line goes to the card when it comes (its file is closed: every byte it names is synced).
/// While a clip is being written the lines of a closed file still wait for the next sync of
/// a clip, so the card flushes once for all of them.
#[test]
fn a_line_that_comes_when_no_clip_is_open_goes_to_the_card_at_once() {
    let rig = Rig::new("hash-stop-lines", HasherConfig::default());
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    let lines = |p: &Paths| std::fs::read_to_string(&p.journal).unwrap().lines().count();
    let st = rig.hasher.stats();
    let clip = rig.open_clip(&p, name, 1, noise(512, 1));
    rig.fragment(clip, 1, 1, 512, noise(4096, 1), true);
    // The stop: the clip is closed and the writer has done everything queued. (No finish:
    // the manifest would take the journal away, and the test could not look at it.)
    rig.io
        .submit(Op::Close {
            id: clip,
            stream: StreamId::FRONT_MAIN,
        })
        .unwrap();
    rig.barrier();
    assert_eq!(lines(&p), 3, "header, init segment, fragment");
    let syncs = st.journal_syncs.load(Relaxed);
    // What the hasher sends for a fragment it finished after that barrier.
    let late = |k: u8| JournalOp::Line {
        job: 1,
        end: 512 + 4096,
        line: format!("{{\"late\":{k}}}\n").into_bytes(),
    };
    rig.io.journal(late(0));
    rig.writer_idle();
    assert_eq!(lines(&p), 4, "the line stayed in memory");
    assert_eq!(st.journal_syncs.load(Relaxed), syncs + 1);
    assert_eq!(st.journal_dropped.load(Relaxed), 0);

    // Another clip is being written: the closed file's lines wait for its next sync and go
    // in one append.
    let other = "EV20261218-090100-000002F.mp4";
    let q = rig.paths(other);
    let clip2 = rig.open_clip(&q, other, 2, noise(512, 2));
    rig.barrier();
    let syncs = st.journal_syncs.load(Relaxed);
    for k in 1..=3 {
        rig.io.journal(late(k));
    }
    rig.writer_idle();
    assert_eq!(lines(&p), 4, "an append of its own while a clip was open");
    assert_eq!(st.journal_syncs.load(Relaxed), syncs);
    rig.io.submit(Op::Sync { id: clip2 }).unwrap();
    rig.writer_idle();
    assert_eq!(lines(&p), 7, "the three went with the sync");
    assert_eq!(st.journal_syncs.load(Relaxed), syncs + 1, "in one append");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// Not an event, then the same clip protected again (an impact right after): the new job has
/// the next id and the same file. The cancel covers the jobs before it only, so the clip is
/// hashed and signed again.
#[test]
fn a_clip_protected_again_after_a_cancel_is_hashed_again() {
    let rig = Rig::new("hash-again", HasherConfig::default());
    let name = "EV20261218-090000-000001F.mp4";
    let p = rig.paths(name);
    rig.closed_clip(&p, name, 5, 4, 4096);
    rig.io.barrier();
    // The engine's next job id at that moment is 6.
    rig.hasher.cancel_file(&p.media, 6);
    for f in [&p.journal, &p.json, &p.sig] {
        let _ = std::fs::remove_file(f);
    }
    rig.barrier();
    assert!(p.none_left());
    rig.closed_clip(&p, name, 6, 4, 4096);
    rig.barrier();
    let m = rig.verified(&p);
    assert_eq!(hashed(&m), ["catch_up"; 4]);
    assert!(!p.journal.exists());
    let _ = std::fs::remove_dir_all(&rig.dir);
}

fn front_manifests(sd: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(sd.join("Event/.h_Front"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// The engine with a hasher far slower than the recording, on the camera's threads. No input
/// waits for a hash; at the end of the run the hasher still has most of its work to do. The
/// budget is small here, so fragments miss memory: they are in the manifests as `catch_up`
/// beside the ones hashed from memory, and every manifest is valid.
#[test]
fn the_engine_does_not_wait_for_a_slow_hasher() {
    let dir = tempdir_in_ram("hash-slow");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(40);
    spec.writer_thread = true;
    // The run is not paced: a writer budget that never drops, as the suite's thread mode has.
    spec.writer_bytes = 1 << 30;
    spec.impacts = vec![(10_000_000, 3.0)];
    // About two front fragments of this simulation, and a hasher that needs several times
    // the run's own time for what the run gives it.
    spec.hasher = HasherConfig {
        held_bytes: 256 << 10,
        slow_bytes_per_s: Some(1 << 20),
        ..Default::default()
    };
    let budget = spec.hasher.held_bytes;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let (_tx, rx) = queue();
    let t = Instant::now();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    // The card writer has passed every job on; the hasher has them all before it.
    engine.writer_barrier();
    let ran = t.elapsed();
    let at_end = engine.pipeline_status();
    let key = engine.device_public_key();
    engine.shutdown();
    let hashed_for = t.elapsed();
    let after = engine.pipeline_status();

    // The run ended with the hasher behind: fragments it had not hashed yet, and the stop
    // waited for them.
    let done = |p: &Value| {
        let f = &p["hasher"]["fragments"];
        ["live", "read_back", "catch_up"]
            .iter()
            .map(|k| f[*k].as_u64().unwrap())
            .sum::<u64>()
    };
    assert!(at_end["hasher"]["files"].as_u64().unwrap() >= 1, "{at_end}");
    assert!(done(&at_end) < done(&after), "{at_end}");
    assert!(
        hashed_for > ran + Duration::from_millis(500),
        "the hasher was not behind: run {ran:?}, with hashing {hashed_for:?}"
    );
    // One input that waited for the hasher would have taken seconds. (Alone the slowest input
    // is a few ms; the margin is for a loaded test host. The files are in memory: the engine's
    // own log is synced too, and the host's disk can take longer than this for it.)
    let worst = at_end["engine"]["slowest"]["ms"].as_f64().unwrap();
    assert!(worst < 250.0, "engine stalled {worst} ms: {at_end}");

    let h = &after["hasher"];
    let n = |k: &str| h["fragments"][k].as_u64().unwrap();
    assert!(n("live") > 0 && n("read_back") > 0, "{h}");
    assert!(
        n("catch_up") >= 10,
        "what was written before the impact: {h}"
    );
    assert!(h["max_held_bytes"].as_u64().unwrap() <= budget, "{h}");
    assert_eq!(h["held_bytes"], 0, "{h}");
    assert_eq!(h["budget_bytes"], budget);
    assert_eq!(h["failed"], 0, "{h}");
    assert_eq!(h["signed"], 2, "front and rear: {h}");
    let share = h["live_share"].as_f64().unwrap();
    assert!(share > 0.0 && share < 1.0, "{h}");
    // Every byte hashed from memory was hashed by the hasher thread: the engine has no SHA.
    assert!(h["ram_bytes"].as_u64().unwrap() > 0, "{h}");

    let manifests = front_manifests(&sd);
    assert_eq!(manifests.len(), 2, "manifest and signature: {manifests:?}");
    let media = sd.join("Event/Front/EV20261218-090000-000001F.mp4");
    let base = sd.join("Event/.h_Front/EV20261218-090000-000001F.mp4.manifest");
    let mj = std::fs::read(base.with_extension("manifest.json")).unwrap();
    let sig = std::fs::read(base.with_extension("manifest.sig")).unwrap();
    let v = dtt_core::incident::verify(&mj, &sig, &key, &std::fs::read(&media).unwrap());
    assert!(v.is_valid(), "{v:?}");
    let m: Value = serde_json::from_slice(&mj).unwrap();
    let labels = hashed(&m);
    assert!(labels.len() >= 40, "the init segment and 40 s: {labels:?}");
    // What was written before the impact at 10 s was read back. After it both kinds: from
    // memory while the budget had room, from the card for the fragments that did not fit.
    let first_live = labels.iter().position(|l| *l == "live");
    let first_live = first_live.expect("a fragment hashed from memory");
    assert!(first_live >= 10, "{labels:?}");
    assert!(labels[first_live..].contains(&"catch_up"), "{labels:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Not an event while the clip is still being written and the hasher is far behind with it:
/// its lines and its manifest would come long after. None does: no journal, no manifest and
/// no signature is on the card at the end, and the clip is back in Normal.
#[test]
fn not_an_event_while_the_hasher_is_behind_leaves_no_journal_or_manifest() {
    let dir = tempdir("hash-not-event");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(45);
    spec.writer_thread = true;
    spec.writer_bytes = 1 << 30;
    spec.impacts = vec![(12_000_000, 3.0)];
    spec.hasher.slow_bytes_per_s = Some(1 << 20);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let journal = sd.join("Event/.h_Front/EV20261218-090000-000001F.mp4.manifest.partial");
    let j = journal.clone();
    let hooks: Vec<Hook> = vec![(
        30_000_000,
        Box::new(move |e: &mut Engine| {
            // The hasher has work left for this clip, and its journal is on the card.
            e.writer_barrier();
            let h = &e.pipeline_status()["hasher"];
            assert!(h["files"].as_u64().unwrap() >= 1, "{h}");
            assert!(j.exists(), "the journal of the open Event clip");
            let r = e.command(Command::NotEvent {
                ids: vec!["Event/EV20261218-090000-000001".into()],
                by: Some("owner".into()),
            });
            assert_eq!(r["ok"], true, "{r}");
            assert!(r["failed"].as_object().is_none_or(|f| f.is_empty()), "{r}");
        }),
    )];
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            hooks,
            ..Default::default()
        },
    )
    .unwrap();
    engine.shutdown();
    let h = engine.pipeline_status()["hasher"].clone();
    assert_eq!(h["signed"], 0, "{h}");
    assert_eq!(h["failed"], 0, "{h}");
    assert_eq!(h["files"], 0, "{h}");
    assert_eq!(h["held_bytes"], 0, "{h}");
    assert!(!journal.exists(), "a late line made the journal again");
    assert_eq!(front_manifests(&sd), Vec::<PathBuf>::new());
    assert!(
        sd.join("Normal/Front/NO20261218-090000-000001F.mp4")
            .exists()
    );
    assert!(!sd.join("Event/Front").exists() || common::mp4s(&sd.join("Event")).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fragments of the card's Event clips that have a `live` hash on the card: in a journal,
/// or in the manifest once that is signed (it is put in place before its journal goes).
fn live_on_card(sd: &Path) -> u64 {
    let mut n = 0;
    for cam in [".h_Front", ".h_Back"] {
        let dir = sd.join("Event").join(cam);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        for name in &names {
            if name.ends_with(".manifest.json") {
                let m: Value = serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap())
                    .expect("a manifest");
                n += hashed(&m).iter().filter(|l| **l == "live").count() as u64;
            } else if let Some(stem) = name.strip_suffix(".manifest.partial")
                && !names.contains(&format!("{stem}.manifest.json"))
                && let Ok((_, lines)) = recorderd::incident::read_journal(&dir.join(name))
            {
                n += lines.iter().filter(|l| l.hashed == "live").count() as u64;
            }
        }
    }
    n
}

/// What a whole-camera stop was like with the hasher behind: how long it took, the `live`
/// hashes on the card when it returned, and the journal appends that came after it by
/// themselves.
struct StopRun {
    dir: PathBuf,
    sd: PathBuf,
    engine: Engine,
    took: Duration,
    live_at_stop: u64,
    appends_after: Arc<std::sync::atomic::AtomicU64>,
}

/// Records 20.4 s with an impact at 5 s and a hasher far slower than the run, then stops
/// the whole camera as powerd's shutdown and a power-loss warning do, with `stop_wait` for
/// the hasher. The clips are open until the stop: its own flush hands the hasher the last
/// fragments.
fn stop_with_the_hasher_behind(tag: &str, pace: u64, stop_wait: Duration) -> StopRun {
    use std::sync::atomic::{AtomicBool, AtomicU64};
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(30);
    spec.writer_thread = true;
    spec.writer_bytes = 1 << 30;
    spec.impacts = vec![(5_000_000, 3.0)];
    spec.hasher = HasherConfig {
        slow_bytes_per_s: Some(pace),
        stop_wait,
        ..Default::default()
    };
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let (stopped, appends_after) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    );
    let (s, a) = (stopped.clone(), appends_after.clone());
    *env.storage.on_step.lock().unwrap() = Some(Box::new(move |step| {
        if s.load(Relaxed) && matches!(step, recorderd::hal::CardStep::JournalLines { .. }) {
            a.fetch_add(1, Relaxed);
        }
    }));
    let mut engine = env.engine;
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            end_us: Some(20_400_000),
            ..Default::default()
        },
    )
    .unwrap();
    let t = Instant::now();
    let r = engine.command(Command::PrepareShutdown {
        reason: "ignition_off".into(),
    });
    let took = t.elapsed();
    stopped.store(true, Relaxed);
    // No barrier here: the card as it is when the stop has returned.
    let live_at_stop = live_on_card(&sd);
    assert_eq!(r["ok"], true, "{r}");
    StopRun {
        dir,
        sd,
        engine,
        took,
        live_at_stop,
        appends_after,
    }
}

/// An impact, and the camera is stopped seconds later (the ignition goes, or the power: a
/// power-loss warning stops it the same way). The hasher was still at the fragments written
/// last when the stop's last barrier had passed: their lines stayed in memory, and the next
/// start hashed those fragments from the card as it found them. Now the stop gives the
/// hasher a bounded time for what it holds, and when it returns every hash made from memory
/// is on the card. (The bound is generous here, so that the test checks what the wait is
/// for and not how fast this host is.)
#[test]
fn a_whole_camera_stop_puts_the_hashes_of_the_last_fragments_on_the_card() {
    let run = stop_with_the_hasher_behind("hash-stop", 512 << 10, Duration::from_secs(300));
    let live = |e: &Engine| {
        e.pipeline_status()["hasher"]["fragments"]["live"]
            .as_u64()
            .unwrap()
    };
    // Every fragment that came with its bytes is hashed when the stop returns, and its hash
    // is on the card.
    let hashed_at_stop = live(&run.engine);
    assert_eq!(run.live_at_stop, hashed_at_stop);
    // What is left is reading back what was written before the impact, and the manifests:
    // not waited for.
    run.engine.hasher_barrier();
    assert_eq!(
        live(&run.engine),
        hashed_at_stop,
        "the stop returned before the hasher had every fragment it was handed"
    );
    assert_eq!(hashed_at_stop, 32, "front and rear, 15 s each");
    let h = run.engine.pipeline_status()["hasher"].clone();
    assert_eq!(h["signed"], 2, "{h}");
    assert_eq!(h["failed"], 0, "{h}");
    assert_eq!(live_on_card(&run.sd), hashed_at_stop, "in the manifests");
    let _ = std::fs::remove_dir_all(&run.dir);
}

/// The wait is bounded: a hasher that needs seconds for what it holds is not waited for
/// (the camera may have no more time than that). What it hashes after the stop still
/// reaches the card, a line when it comes: nothing is open any more, so no sync of a clip
/// is coming that would take the lines along.
#[test]
fn a_whole_camera_stop_does_not_wait_long_for_a_hasher_that_is_far_behind() {
    let run = stop_with_the_hasher_behind("hash-stop-far", 384 << 10, Duration::from_millis(50));
    let fragments = |e: &Engine| {
        let f = e.pipeline_status()["hasher"]["fragments"].clone();
        ["live", "read_back", "catch_up"]
            .iter()
            .map(|k| f[*k].as_u64().unwrap())
            .sum::<u64>()
    };
    let hashed_at_stop = fragments(&run.engine);
    // No barrier and no command from here on: the hasher and the card writer by themselves.
    let rest = Instant::now();
    let after = run.appends_after.clone();
    wait_for(
        "journal lines of fragments hashed after the stop",
        Duration::from_secs(120),
        || after.load(Relaxed) >= 3,
    );
    run.engine.hasher_barrier();
    let rest = rest.elapsed();
    let all = fragments(&run.engine);
    assert!(
        all >= hashed_at_stop + 8,
        "the hasher was not far behind: {hashed_at_stop} of {all} at the stop"
    );
    // The stop took its own card work and the bound, not the seconds the hasher needed.
    assert!(
        run.took < rest / 2,
        "the stop took {:?}, the hasher {rest:?} more",
        run.took
    );
    let h = run.engine.pipeline_status()["hasher"].clone();
    assert_eq!(h["signed"], 2, "{h}");
    assert_eq!(h["failed"], 0, "{h}");
    assert_eq!(h["fragments"]["live"], 32, "front and rear, 15 s each: {h}");
    assert_eq!(live_on_card(&run.sd), 32, "in the manifests");
    let _ = std::fs::remove_dir_all(&run.dir);
}
