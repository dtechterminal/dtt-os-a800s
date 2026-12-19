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

/// On demand (services.toml): `perfd run --idle-exit-s N` answers `perfd ctl`, stays while a
/// client is connected, and exits 0 once nothing has needed it for N seconds, so the
/// supervisor (`restart = "on-failure"`) leaves it stopped until camweb asks again.
#[test]
fn idle_exit_and_ctl() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let dir = std::env::temp_dir().join(format!("perfd-idle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("perfd.sock");
    let exe = env!("CARGO_BIN_EXE_perfd");
    let mut child = Command::new(exe)
        .arg("run")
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
            "--accel",
            "off",
            "--sidecars",
            "off",
            "--idle-exit-s",
            "2",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < end, "no socket");
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = Command::new(exe)
        .args(["ctl", "--socket"])
        .arg(&sock)
        .arg("status")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains(r#""ok":true"#) && out.contains("performance"),
        "{out}"
    );
    let o = Command::new(exe)
        .args(["ctl", "--socket"])
        .arg(&sock)
        .args(["hold", "x", "0"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "an error reply exits 1");
    // A hold keeps it running past the idle time; a subscriber alone does not (the screen's
    // feed stays subscribed for as long as the shell runs).
    let o = Command::new(exe)
        .args(["ctl", "--socket"])
        .arg(&sock)
        .args(["hold", "x", "30"])
        .output()
        .unwrap();
    assert!(o.status.success());
    let mut s = UnixStream::connect(&sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    writeln!(s, "subscribe").unwrap();
    let mut line = String::new();
    BufReader::new(s.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("snapshot"), "{line}");
    std::thread::sleep(Duration::from_secs(4));
    assert!(child.try_wait().unwrap().is_none(), "exited with a hold");
    let o = Command::new(exe)
        .args(["ctl", "--socket"])
        .arg(&sock)
        .args(["release", "x"])
        .output()
        .unwrap();
    assert!(o.status.success());
    let end = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() > end {
            let _ = child.kill();
            panic!("still running 8 s after its hold was released (subscriber still there)");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(s);
    let err = std::io::read_to_string(child.stderr.take().unwrap()).unwrap();
    assert!(status.success(), "{err}");
    assert!(err.contains("idle for 2 s, exiting"), "{err}");
    assert!(!sock.exists(), "socket removed on exit");
    let o = Command::new(exe)
        .args(["ctl", "--socket"])
        .arg(&sock)
        .arg("status")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}
