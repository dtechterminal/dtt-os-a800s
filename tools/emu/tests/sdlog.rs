//! The copy pass of the debug image's SD log daemon (`os/board/a800s/debug-sdlog/dtt-sdlog`),
//! run in `sh` on a directory in place of the card, with a counting `fsync` and a counting `ls`
//! on `PATH`: a pass with nothing new must not make the card flush, and a pass costs one `ls`.
//! `dtt-emu verify` checks the daemon as a whole on an emulated debug image (README step 5a).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The copy functions, cut from the script between its markers.
fn copy_pass() -> String {
    let p = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../os/board/a800s/debug-sdlog/dtt-sdlog"
    );
    let s = std::fs::read_to_string(p).unwrap();
    let a = s.find("# BEGIN copy_pass").unwrap();
    let b = s.find("# END copy_pass\n").unwrap();
    s[a..b].to_string()
}

/// A RAM state directory, a log file where the card would be, and the two stubs.
struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in ["state", "card", "bin"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        let rig = Self { dir };
        // `fsync FILE`: one line per call. `ls`: one line per call, then the real one.
        rig.stub("fsync", "echo \"$*\" >> \"$CALLS/fsync\"\n");
        rig.stub(
            "ls",
            "echo ls >> \"$CALLS/ls\"\nPATH=$REAL_PATH exec ls \"$@\"\n",
        );
        rig
    }

    fn stub(&self, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let p = self.dir.path().join("bin").join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("card/boot-1.txt")
    }

    fn calls(&self, what: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join(what))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Runs `body` in one shell after the copy functions (the offsets live in the shell, as
    /// in the daemon); returns what it printed. The uptime is fixed at 12.34 s.
    fn sh(&self, body: &str) -> String {
        let real = std::env::var("PATH").unwrap();
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!(
                "n_pass=0\nn_copy=0\n{}\nnow() {{ upf=12.34; up=12; }}\n{body}",
                copy_pass()
            ))
            .env("STATE", self.state())
            .env("LOG", self.log())
            .env("CALLS", self.dir.path())
            .env("REAL_PATH", &real)
            .env(
                "PATH",
                format!("{}:{real}", self.dir.path().join("bin").display()),
            )
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "sh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

fn append(p: &Path, s: &str) -> String {
    format!("printf '%s' '{s}' >> '{}'\n", p.display())
}

#[test]
fn a_pass_with_nothing_new_runs_no_fsync_and_one_ls() {
    let r = Rig::new();
    let st = r.state();
    // No stream exists yet, then one line, then three passes with nothing new.
    let out = r.sh(&format!(
        "copy_pass; echo rc=$?\n{}copy_pass; echo rc=$?\ncopy_pass; copy_pass; copy_pass; echo rc=$?\n\
         echo passes=$n_pass copies=$n_copy\n",
        append(&st.join("svc.out"), "camweb listening\n")
    ));
    assert_eq!(out, "rc=0\nrc=0\nrc=0\npasses=5 copies=1\n");
    // One fsync, of the log file, for the one pass that appended; one `ls` for each pass.
    assert_eq!(r.calls("fsync"), [r.log().display().to_string()]);
    assert_eq!(r.calls("ls").len(), 5);
    assert_eq!(
        std::fs::read_to_string(r.log()).unwrap(),
        "[    12.34 svc] camweb listening\n"
    );
}

#[test]
fn new_bytes_are_copied_once_stamped_with_their_source() {
    let r = Rig::new();
    let st = r.state();
    let out = r.sh(&format!(
        "{}{}{}copy_pass; echo rc=$?\n{}copy_pass; echo rc=$?\n",
        append(&st.join("log.out"), "dtt-sdlog: started\n"),
        append(&st.join("rcS.out"), "rcS: [0] mdev -s\r\n"),
        append(&st.join("svc.out"), "one\ntwo\n"),
        append(&st.join("svc.out"), "three\n"),
    ));
    assert_eq!(out, "rc=0\nrc=0\n");
    // Our own stream first, then rcS, then the services; \r removed; only the new bytes the
    // second time.
    assert_eq!(
        std::fs::read_to_string(r.log()).unwrap(),
        "[    12.34 log] dtt-sdlog: started\n[    12.34 rcS] rcS: [0] mdev -s\n\
         [    12.34 svc] one\n[    12.34 svc] two\n[    12.34 svc] three\n"
    );
    assert_eq!(r.calls("fsync").len(), 2);
    // The daemon's own stream is emptied once copied; the others are kept.
    assert_eq!(std::fs::read(st.join("log.out")).unwrap(), b"");
    assert_eq!(
        std::fs::read_to_string(st.join("svc.out")).unwrap(),
        "one\ntwo\nthree\n"
    );
}

#[test]
fn known_passphrases_never_reach_the_card() {
    let r = Rig::new();
    let st = r.state();
    std::fs::write(st.join("secrets"), "hunter2-lab-psk\nabc\n").unwrap();
    r.sh(&format!(
        "{}copy_pass\n",
        append(
            &st.join("svc.out"),
            "netd ctl home_set hunter2-lab-psk twice hunter2-lab-psk abc\n"
        )
    ));
    // A secret under 4 characters is not one (it would blank ordinary words).
    assert_eq!(
        std::fs::read_to_string(r.log()).unwrap(),
        "[    12.34 svc] netd ctl home_set [redacted] twice [redacted] abc\n"
    );
}

#[test]
fn a_failed_card_write_fails_the_pass_and_the_bytes_go_out_later() {
    let r = Rig::new();
    let st = r.state();
    let gone = r.dir.path().join("no-card/boot-1.txt");
    let out = r.sh(&format!(
        "{}good=$LOG\nLOG='{}'\ncopy_pass 2>/dev/null; echo rc=$?\nLOG=$good\ncopy_pass; echo rc=$?\n",
        append(&st.join("svc.out"), "kept\n"),
        gone.display()
    ));
    assert_eq!(out, "rc=1\nrc=0\n");
    assert_eq!(
        std::fs::read_to_string(r.log()).unwrap(),
        "[    12.34 svc] kept\n"
    );
    // No fsync for the pass that wrote nothing.
    assert_eq!(r.calls("fsync").len(), 1);
}

#[test]
fn the_services_stream_is_cut_back_after_256_kib() {
    let r = Rig::new();
    let st = r.state();
    let line = "x".repeat(1023);
    let big: String = (0..300).map(|_| format!("{line}\n")).collect();
    std::fs::write(st.join("svc.out"), &big).unwrap();
    r.sh(&format!(
        "copy_pass\n{}copy_pass\n",
        append(&st.join("svc.out"), "after the cut\n")
    ));
    let log = std::fs::read_to_string(r.log()).unwrap();
    assert_eq!(log.lines().count(), 301);
    assert!(log.ends_with("[    12.34 svc] after the cut\n"));
    assert_eq!(
        std::fs::read_to_string(st.join("svc.out")).unwrap(),
        "after the cut\n"
    );
}
