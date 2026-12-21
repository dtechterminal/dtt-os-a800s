//! `/data` is full: the activity log cannot take another entry. The recorder starts and
//! records all the same, says so in the status, and the log goes on without a break once
//! there is room.
//!
//! The full volume is a limit on the size of files this process may write (`RLIMIT_FSIZE`),
//! which stops a write in the middle of a line. It counts for the whole process: one test.

mod common;

use common::{mp4s, tempdir};
use recorderd::activity::{ActivityLog, verify_file};
use recorderd::engine::Command;
use recorderd::runner::{SimOptions, queue, run_merged};
use serde_json::json;

fn limit_file_size(bytes: Option<u64>) {
    // SAFETY: plain calls with a zeroed struct of their own; the signal is ignored so that a
    // write past the limit fails with EFBIG.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let mut l: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut l), 0);
        l.rlim_cur = bytes.map_or(l.rlim_max, |b| b as libc::rlim_t);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &l), 0);
    }
}

#[test]
fn a_full_data_volume_does_not_keep_the_recorder_from_recording() {
    let dir = tempdir("log-full");
    // The media is made on the first use of a target directory, and the limit counts for the
    // ffmpeg that makes it too: a recorder before it, on directories of its own.
    drop(
        recorderd::simulation::build(&common::spec(5), &dir.join("sd0"), &dir.join("data0"))
            .unwrap(),
    );
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    std::fs::create_dir_all(&data).unwrap();
    let path = data.join("activity.jsonl");
    let (mut log, _) = ActivityLog::open(&path);
    for i in 0..200 {
        log.append(
            "2026-12-18T08:00:00Z",
            true,
            None,
            "delete",
            "recorderd",
            json!({"i": i}),
        )
        .unwrap();
    }
    drop(log);
    let before = std::fs::read(&path).unwrap();

    // Room for part of an entry.
    limit_file_size(Some(before.len() as u64 + 40));
    let env = recorderd::simulation::build(&common::spec(5), &sd, &data);
    let after = std::fs::read(&path).unwrap();
    limit_file_size(None);
    let env = env.expect("the recorder starts");
    assert!(after == before, "no part of an entry stays behind");

    let mut engine = env.engine;
    let st = engine.command(Command::Status { detail: true })["status"].clone();
    assert_eq!(st["recording"]["state"], "recording", "{st}");
    assert!(st["pipeline"]["activity_error"].is_string(), "{st}");
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    let key = engine.device_public_key();
    engine.shutdown();
    let st = engine.command(Command::Status { detail: true })["status"].clone();
    assert!(st["pipeline"]["activity_error"].is_null(), "{st}");
    assert_eq!(mp4s(&sd.join("Normal/Front")).len(), 1);
    let v = verify_file(&path, Some(&key)).unwrap();
    assert!(v.ok() && v.entries > 200, "{v:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
