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
        // `head`: a service that writes while the daemon copies. While the file `late`
        // exists, every copy (each runs one `head`) is preceded by one more line in
        // svc.out, numbered and noted in `appended`; `late` holds how many are left
        // (`always`: no end).
        rig.stub(
            "head",
            "if [ -f \"$CALLS/late\" ]; then\n\
             \tread -r left < \"$CALLS/late\"\n\
             \tn=$(($(wc -l < \"$CALLS/appended\" 2>/dev/null || echo 0) + 1))\n\
             \techo \"written during copy $n\" >> \"$CALLS/appended\"\n\
             \techo \"written during copy $n\" >> \"$STATE/svc.out\"\n\
             \tcase $left in\n\
             \talways) ;;\n\
             \t1) rm -f \"$CALLS/late\" ;;\n\
             \t*) echo $((left - 1)) > \"$CALLS/late\" ;;\n\
             \tesac\n\
             fi\n\
             PATH=$REAL_PATH exec head \"$@\"\n",
        );
        rig
    }

    /// From now on a service writes a line during each of the next `n` copies (`always`:
    /// during every copy until [`Rig::rest`]).
    fn write_during_copies(&self, n: &str) {
        std::fs::write(self.dir.path().join("late"), format!("{n}\n")).unwrap();
    }

    /// Shell for: the service stops writing.
    fn rest(&self) -> String {
        format!("rm -f '{}'\n", self.dir.path().join("late").display())
    }

    /// The lines the service wrote during copies, in order.
    fn written_during_copies(&self) -> Vec<String> {
        self.calls("appended")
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

/// The lines of the card log that came from the services, without their stamp.
fn svc_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter_map(|l| l.strip_prefix("[    12.34 svc] "))
        .collect()
}

/// The sizes are read once at the start of a pass, and the copy takes its time. What a
/// service wrote in between used to be cut off with the rest when the stream was emptied
/// after its copy: it was never in the log. Now the size is read again before the stream is
/// emptied and what came since is copied first.
#[test]
fn what_the_services_write_during_the_copy_is_not_cut_off_with_the_stream() {
    let r = Rig::new();
    let st = r.state();
    let line = "x".repeat(1023);
    let big: String = (0..300).map(|_| format!("{line}\n")).collect();
    std::fs::write(st.join("svc.out"), &big).unwrap();
    r.write_during_copies("1");
    r.sh(&format!(
        "copy_pass\n{}copy_pass\n",
        append(&st.join("svc.out"), "after the cut\n")
    ));
    let log = std::fs::read_to_string(r.log()).unwrap();
    let svc = svc_lines(&log);
    assert_eq!(
        svc.len(),
        302,
        "300 lines, the one written meanwhile, one after"
    );
    assert_eq!(svc[300..], ["written during copy 1", "after the cut"]);
    // Emptied in the first pass, once all of it was on the card.
    assert_eq!(
        std::fs::read_to_string(st.join("svc.out")).unwrap(),
        "after the cut\n"
    );
    // The first pass: its `ls`, one that found the new line, one that found nothing new.
    assert_eq!(r.calls("ls").len(), 3 + 1);
}

/// A stream that is written during every copy is not emptied while that goes on: it is left
/// for the next pass, and no line is lost or copied twice. Once the services rest, it is
/// emptied.
#[test]
fn a_stream_that_is_written_all_the_time_is_emptied_when_it_rests() {
    let r = Rig::new();
    let st = r.state();
    let line = "x".repeat(1023);
    let big: String = (0..300).map(|_| format!("{line}\n")).collect();
    std::fs::write(st.join("svc.out"), &big).unwrap();
    r.write_during_copies("always");
    let out = r.sh(&format!(
        "copy_pass; echo rc=$?; wc -c < '{svc}'\ncopy_pass; echo rc=$?\n{rest}copy_pass; echo rc=$?; wc -c < '{svc}'\n",
        svc = st.join("svc.out").display(),
        rest = r.rest()
    ));
    let out: Vec<&str> = out.lines().map(str::trim).collect();
    assert_eq!(out.len(), 5, "{out:?}");
    assert_eq!((out[0], out[2], out[3]), ("rc=0", "rc=0", "rc=0"));
    assert!(
        out[1].parse::<u64>().unwrap() > 300 * 1024,
        "emptied while it was written: {out:?}"
    );
    assert_eq!(out[4], "0", "not emptied once it rested: {out:?}");
    let wrote = r.written_during_copies();
    assert!(wrote.len() >= 6, "{wrote:?}");
    let log = std::fs::read_to_string(r.log()).unwrap();
    let svc = svc_lines(&log);
    assert_eq!(svc.len(), 300 + wrote.len());
    assert_eq!(svc[300..], wrote[..], "every line once, in order");
}

/// The stream lives in RAM: one that is written all the time is emptied all the same once
/// it is past 1 MiB, and the log says so.
#[test]
fn a_stream_written_all_the_time_is_emptied_past_1_mib_and_the_log_says_so() {
    let r = Rig::new();
    let st = r.state();
    let line = "x".repeat(1023);
    let big: String = (0..1100).map(|_| format!("{line}\n")).collect();
    std::fs::write(st.join("svc.out"), &big).unwrap();
    r.write_during_copies("always");
    let out = r.sh(&format!(
        "copy_pass; echo rc=$?; wc -c < '{svc}'\n{rest}copy_pass; echo rc=$?\n",
        svc = st.join("svc.out").display(),
        rest = r.rest()
    ));
    let out: Vec<&str> = out.lines().map(str::trim).collect();
    assert_eq!(out, ["rc=0", "0", "rc=0"]);
    let log = std::fs::read_to_string(r.log()).unwrap();
    let wrote = r.written_during_copies();
    let svc = svc_lines(&log);
    // Every line but the one written during the last copy, which the stream was emptied
    // with: the log names the loss.
    assert_eq!(svc.len(), 1100 + wrote.len() - 1);
    assert_eq!(svc[1100..], wrote[..wrote.len() - 1]);
    let note = log
        .lines()
        .find_map(|l| l.strip_prefix("[    12.34 log] dtt-sdlog: svc.out emptied "))
        .unwrap_or_else(|| panic!("no note in the log: {}", &log[log.len() - 300..]));
    let lost = wrote.last().unwrap().len() + 1;
    assert!(
        note.contains("while it was being written")
            && note.contains(&format!("its last {lost} bytes or more")),
        "{note}"
    );
}
