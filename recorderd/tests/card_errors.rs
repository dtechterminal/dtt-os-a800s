//! Failed writes. The card writer takes nothing more for a file whose write or sync failed;
//! the engine starts the next clip set early, so one error costs a stream about a GOP and not
//! the rest of its clip, and a card that fails every write does not start a clip set at every
//! key frame.
//!
//! The error is a real one: the descriptor of the open clip is replaced with one that cannot
//! be written (`dup2`), and the writer's next `write` on it fails.

mod common;

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::{mp4s, probe, tempdir};
use recorderd::engine::{Command, Engine};
use recorderd::hal::CardStep;
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

/// Where descriptor `fd` leads.
fn path_of(fd: i32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    return std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes, NUL-terminated, into buf.
        let ok = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == 0;
        let len = buf.iter().position(|b| *b == 0)?;
        ok.then(|| PathBuf::from(String::from_utf8_lossy(&buf[..len]).into_owned()))
    }
}

/// From here on a write to the open file `path` fails. Whether it was open.
fn break_file(path: &Path) -> bool {
    let path = std::fs::canonicalize(path).unwrap();
    let null = std::fs::File::open("/dev/null").unwrap();
    let mut found = false;
    for fd in 3..1024 {
        if path_of(fd).as_deref() == Some(path.as_path()) {
            // SAFETY: both descriptors are open; the clip's stays owned by the writer's File
            // and now names /dev/null, open for reading only.
            assert!(unsafe { libc::dup2(null.as_raw_fd(), fd) } == fd);
            found = true;
        }
    }
    found
}

fn status(e: &mut Engine) -> Value {
    e.command(Command::Status { detail: true })["status"].clone()
}

fn is_front(p: &Path) -> bool {
    p.to_string_lossy().ends_with("F.mp4") && p.to_string_lossy().contains("Normal/Front/")
}

/// `fault` entries about the card in the activity log.
fn card_faults(data: &Path) -> usize {
    std::fs::read_to_string(data.join("activity.jsonl"))
        .unwrap()
        .lines()
        .filter(|l| l.contains(r#""kind":"fault""#) && l.contains(r#""sd":"error""#))
        .count()
}

/// Runs `seconds`; at 10 s the front clip that is open fails. While `dead` is set at the
/// start, so does every later front clip, until 30 s.
fn run(tag: &str, seconds: u64, writer_thread: bool, dead: bool) -> (PathBuf, Value, Value) {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(seconds);
    spec.writer_thread = writer_thread;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let failing = Arc::new(AtomicBool::new(false));
    if dead {
        let failing = failing.clone();
        *env.storage.on_step.lock().unwrap() = Some(Box::new(move |s: &CardStep<'_>| {
            if let CardStep::Created { path, .. } = s
                && is_front(path)
                && failing.load(Ordering::Relaxed)
            {
                assert!(break_file(path));
            }
        }));
    }
    let mid = Arc::new(std::sync::Mutex::new(Value::Null));
    let seen = mid.clone();
    let (on, off) = (failing.clone(), failing);
    let root = sd.clone();
    let hooks: Vec<Hook> = vec![
        (
            10_000_000,
            Box::new(move |e: &mut Engine| {
                e.writer_barrier();
                on.store(true, Ordering::Relaxed);
                let clips = mp4s(&root.join("Normal/Front"));
                assert!(break_file(clips.iter().find(|p| is_front(p)).unwrap()));
            }),
        ),
        (
            25_000_000,
            Box::new(move |e: &mut Engine| *seen.lock().unwrap() = status(e)),
        ),
        (
            30_000_000,
            Box::new(move |_: &mut Engine| off.store(false, Ordering::Relaxed)),
        ),
    ];
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            hooks,
            speed: writer_thread.then_some(4.0),
            ..Default::default()
        },
    )
    .unwrap();
    let end = status(&mut engine);
    engine.shutdown();
    let mid = mid.lock().unwrap().clone();
    (dir, mid, end)
}

#[test]
fn one_failed_write_costs_a_gop_and_not_the_rest_of_the_clip() {
    for thread in [false, true] {
        let (dir, mid, end) = run(&format!("one-error-{thread}"), 40, thread, false);
        let clips = mp4s(&dir.join("sd/Normal/Front"));
        assert_eq!(clips.len(), 2, "{clips:?}");
        // The rear goes on in the same clip sets.
        assert_eq!(mp4s(&dir.join("sd/Normal/Back")).len(), 2);
        let frames: u64 = clips.iter().map(|c| probe(c).video_frames).sum();
        // 40 s at 30 fps, less the fragment that failed and what came until the next key
        // frame after the engine heard of it (75 frames, and more on a busy host).
        assert!(frames >= 40 * 30 - 200, "{frames} frames ({thread})");
        assert_eq!(end["recording"]["state"], "recording", "{end}");
        // The error is over with the next file, and the log has it once.
        assert_ne!(mid["sd"]["state"], "error", "{mid}");
        assert_ne!(end["sd"]["state"], "error", "{end}");
        assert_eq!(card_faults(&dir.join("data")), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_card_that_fails_every_write_starts_a_clip_set_every_ten_seconds() {
    for thread in [false, true] {
        let (dir, mid, end) = run(&format!("dead-card-{thread}"), 50, thread, true);
        let clips = mp4s(&dir.join("sd/Normal/Front"));
        // Sets at 0 s, about 10 s and 21 s, and one more at about 32 s that is written.
        assert!((4..=5).contains(&clips.len()), "{clips:?}");
        let last = probe(clips.last().unwrap()).video_frames;
        assert!(last >= 15 * 30, "{last} frames in the last clip");
        assert_eq!(end["recording"]["state"], "recording", "{end}");
        // An error while it lasts, though the rear and the low-resolution files are written.
        assert_eq!(mid["sd"]["state"], "error", "{mid}");
        assert_eq!(mid["recording"]["state"], "recording", "{mid}");
        assert_ne!(end["sd"]["state"], "error", "{end}");
        // Several failures within five minutes are one entry.
        assert_eq!(card_faults(&dir.join("data")), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
