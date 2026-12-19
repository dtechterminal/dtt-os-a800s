//! The overlay is cleared on every way the screen UI ends (device::guard_overlay), which lets
//! dtt-ui `exec` the shell: an error return, a panic, a fatal signal, and a stop signal.
//! A regular file stands in for /dev/fb0: cleared means every byte is 0 and the size is kept.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CHILD: &str = "SHELL_OVERLAY_CHILD";
const FB: &str = "SHELL_OVERLAY_FB";
const SIZE: usize = 896 * 512 * 2 * 2;

fn fake_fb(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("shell-overlay-{}-{tag}", std::process::id()));
    std::fs::write(&p, vec![0xffu8; SIZE]).unwrap();
    p
}

fn cleared(p: &Path) -> bool {
    let b = std::fs::read(p).unwrap();
    b.len() == SIZE && b.iter().all(|x| *x == 0)
}

/// In a child process (this test binary again): guards the overlay, then ends as `mode` says.
#[test]
fn child_ends_the_way_it_is_told() {
    let Ok(mode) = std::env::var(CHILD) else {
        return;
    };
    let fb = PathBuf::from(std::env::var(FB).unwrap());
    shell::device::guard_overlay(&fb);
    match mode.as_str() {
        "panic" => panic!("a panic in the screen UI"),
        "abort" => std::process::abort(),
        // SAFETY: signals to this (child) process.
        "segv" => unsafe {
            libc::raise(libc::SIGSEGV);
        },
        "term" => {
            // SAFETY: a signal to this (child) process.
            unsafe { libc::raise(libc::SIGTERM) };
            assert!(
                shell::device::stop_requested(),
                "SIGTERM asks the loop to stop"
            );
            // What `shell run` does once its loop returns: clear, then end by the signal.
            shell::device::clear_overlay(&fb, "stop signal");
            shell::device::end_by_stop_signal();
            unreachable!("still running after SIGTERM");
        }
        _ => unreachable!(),
    }
    unreachable!("{mode} did not end the process");
}

#[test]
fn overlay_cleared_on_panic_fatal_signals_and_stop() {
    if std::env::var(CHILD).is_ok() {
        return;
    }
    for mode in ["panic", "abort", "segv", "term"] {
        let fb = fake_fb(mode);
        let st = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_ends_the_way_it_is_told",
                "--test-threads",
                "1",
            ])
            .env(CHILD, mode)
            .env(FB, &fb)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        // Every one is still an exit the supervisor counts (SIGTERM as before: by the signal).
        assert!(!st.success(), "{mode}: {st:?}");
        if mode == "term" {
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(st.signal(), Some(libc::SIGTERM), "{st:?}");
        }
        assert!(cleared(&fb), "{mode}: overlay not cleared");
        let _ = std::fs::remove_file(&fb);
    }
}

/// `shell run` that cannot use its frame buffer returns an error: cleared on the way out too.
#[test]
fn shell_run_clears_the_overlay_on_an_error_exit() {
    let fb = fake_fb("run");
    let dir = std::env::temp_dir().join(format!("shell-overlay-run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_shell"))
        .arg("run")
        .arg("--fb")
        .arg(&fb)
        .arg("--settings")
        .arg(dir.join("shell.json"))
        .arg("--supervisor")
        .arg(dir.join("none.sock"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(cleared(&fb), "{err}");
    assert!(err.contains("overlay cleared"), "{err}");
    let _ = std::fs::remove_file(&fb);
    let _ = std::fs::remove_dir_all(&dir);
}
