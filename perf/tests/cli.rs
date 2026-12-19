//! The `perfd` command line.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// No subcommand prints usage and exits 2; it never starts the daemon (which would take over a
/// GPS lease and write telemetry sidecars on the card). Options point at a temporary directory so
/// a regression stays harmless.
#[test]
fn no_subcommand_prints_usage() {
    let dir = std::env::temp_dir().join(format!("perfd-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("perfd.sock");
    let mut child = Command::new(env!("CARGO_BIN_EXE_perfd"))
        .arg("--socket")
        .arg(&sock)
        .arg("--gps-socket")
        .arg(dir.join("gps.sock"))
        .arg("--sd")
        .arg(&dir)
        .args([
            "--settings",
            "none",
            "--recorder-socket",
            "none",
            "--powerd-socket",
            "none",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&dir);
            panic!("perfd with no subcommand is still running after 5 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let err = std::io::read_to_string(child.stderr.take().unwrap()).unwrap();
    let started = sock.exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(status.code(), Some(2), "stderr: {err}");
    assert!(err.starts_with("usage: perfd run|"), "stderr: {err}");
    assert!(!started, "the daemon made its socket");
}
