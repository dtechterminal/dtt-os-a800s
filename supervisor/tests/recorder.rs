//! The recorder switch (supervisor/README.md "Recorder switch") and `reboot_on_exit`.

use std::path::{Path, PathBuf};

use dtt_supervisor::config::{Config, ServiceSpec};
use dtt_supervisor::core::{After, Exit, Spawner, State, Supervisor, System, Watchdog};
use dtt_supervisor::recorder::{Choice, choose, select, value};

#[derive(Default)]
struct Fake {
    next: u32,
    spawned: Vec<String>,
}
impl Spawner for Fake {
    fn spawn(&mut self, spec: &ServiceSpec, _exec: &[String]) -> Result<u32, String> {
        self.next += 1;
        self.spawned.push(spec.name.clone());
        Ok(100 + self.next)
    }
    fn signal(&mut self, _pid: u32, _sig: i32) {}
}
impl Watchdog for Fake {
    fn pet(&mut self) {}
}
#[derive(Default)]
struct Reboots(u32);
impl System for Reboots {
    fn reboot(&mut self) {
        self.0 += 1;
    }
}

const ONCE: &str = r#"
[supervisor]
socket = "/run/x.sock"

[[service]]
name = "recorderd"
exec = ["/bin/sh", "/usr/sbin/dtt-recorderd"]
critical = true
restart = "never"
reboot_on_exit = true
stable_s = 120

[[service]]
name = "camweb"
exec = ["/usr/bin/camweb"]
"#;

fn pid(s: &Supervisor, name: &str) -> u32 {
    match s
        .services
        .iter()
        .find(|x| x.spec.name == name)
        .unwrap()
        .state
    {
        State::Running { pid, .. } | State::Stopping { pid, .. } => pid,
        st => panic!("{name} is {st:?}"),
    }
}

#[test]
fn switch_values_and_choices() {
    let text = "# lab\n recorder = recorderd \nsd=/mnt/mmc/dtt-test/v16\n";
    assert_eq!(value(text, "recorder"), Some("recorderd"));
    assert_eq!(value(text, "sd"), Some("/mnt/mmc/dtt-test/v16"));
    assert_eq!(value("#recorder=recorderd", "recorder"), None);

    let on = Some("recorder=recorderd\n");
    let asked = |sw, attempts| choose(sw, false, attempts, None, 2);
    assert_eq!(asked(None, None), Choice::Stock(None));
    assert_eq!(asked(Some("recorder=cardv"), None), Choice::Stock(None));
    assert_eq!(asked(Some(""), Some("0")), Choice::Stock(None));
    assert_eq!(asked(on, None), Choice::Recorderd(1));
    assert_eq!(asked(on, Some("1\n")), Choice::Recorderd(2));
    assert!(matches!(asked(on, Some("2")), Choice::Stock(Some(_))));
    // An unreadable count is the safe side: cardv.
    assert!(matches!(asked(on, Some("x")), Choice::Stock(Some(_))));
    assert!(matches!(asked(on, Some("")), Choice::Stock(Some(_))));

    // recorderd by default: only a `recorder=` line that names something else means cardv.
    let ours = |sw, attempts| choose(sw, true, attempts, None, 2);
    for sw in [None, Some(""), Some("sd=/mnt/mmc\n#recorder=cardv\n"), on] {
        assert_eq!(ours(sw, None), Choice::Recorderd(1), "{sw:?}");
        assert!(matches!(ours(sw, Some("2")), Choice::Stock(Some(_))));
    }
    for sw in ["recorder=cardv\n", "recorder=\n", "recorder=recorded\n"] {
        assert_eq!(ours(Some(sw), None), Choice::Stock(None), "{sw:?}");
    }

    // The count is this image's only if it says so; one that does not parse is used up.
    let v = |attempts| choose(None, true, attempts, Some("1.2.0"), 2);
    assert_eq!(v(Some("1 1.2.0\n")), Choice::Recorderd(2));
    assert!(matches!(v(Some("2 1.2.0\n")), Choice::Stock(Some(_))));
    assert_eq!(v(Some("2 1.1.0\n")), Choice::Recorderd(1));
    assert_eq!(v(Some("2\n")), Choice::Recorderd(1));
    assert!(matches!(v(Some("x 1.1.0")), Choice::Stock(Some(_))));
}

/// The image's settings of the switch: recorderd without a switch file, the count marked with
/// the image's version, and cardv if /data is not a mount or the switch file is unreadable.
#[test]
fn recorderd_by_default_falls_back_until_another_image_is_installed() {
    let (mut primary, dir) = switch_files("default", ONCE);
    let attempts = dir.join("recorder.attempts");
    let release = dir.join("release.json");
    let version = |v: &str| {
        std::fs::write(&release, format!(r#"{{"version": "{v}", "counter": 1}}"#)).unwrap();
    };
    version("1.2.0");
    let sw = primary.supervisor.recorder.as_mut().unwrap();
    sw.by_default = true;
    sw.image = Some(release.clone());
    for want in ["1 1.2.0\n", "2 1.2.0\n"] {
        let (c, _) = select(primary.clone());
        assert_eq!(names(&c), ["recorderd", "camweb"]);
        assert_eq!(read(&attempts).as_deref(), Some(want));
    }
    let (c, _) = select(primary.clone());
    assert_eq!(names(&c), ["cardv"]);
    // An update: tried again. A crash after it had recorded writes the same line back.
    version("1.2.1");
    let ready = dir.join("rec");
    primary.supervisor.recorder.as_mut().unwrap().ready = Some(ready.clone());
    let (_, w) = select(primary.clone());
    let mut w = w.unwrap();
    std::fs::write(&ready, "").unwrap();
    let mut wake = u64::MAX;
    assert!(!w.check(Some(13_000), false, 13_000, &mut wake));
    assert!(read(&attempts).is_none());
    assert!(w.check(None, false, 40_000, &mut wake));
    assert_eq!(read(&attempts).as_deref(), Some("1 1.2.1\n"));

    // The owner's choice.
    std::fs::write(dir.join("recorder"), "recorder=cardv\n").unwrap();
    assert_eq!(names(&select(primary.clone()).0), ["cardv"]);
    std::fs::remove_file(dir.join("recorder")).unwrap();
    // A plain directory is no mount: the count would be in RAM.
    let mut unmounted = primary.clone();
    unmounted.supervisor.recorder.as_mut().unwrap().mount = Some(dir.clone());
    assert_eq!(names(&select(unmounted).0), ["cardv"]);
    // /dev is one, on the build machines too.
    let mut on_mount = primary.clone();
    on_mount.supervisor.recorder.as_mut().unwrap().mount = Some("/dev".into());
    assert_eq!(names(&select(on_mount).0), ["recorderd", "camweb"]);
    // A switch file that cannot be read says nothing about what was asked.
    std::fs::create_dir(dir.join("recorder")).unwrap();
    assert_eq!(names(&select(primary).0), ["cardv"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_exit_of_a_once_per_boot_service_reboots_but_a_requested_stop_does_not() {
    let mut s = Supervisor::new(Config::parse(ONCE).unwrap(), "a", 0);
    let (mut sp, mut wd) = (Fake::default(), Fake::default());
    s.tick(0, &mut sp, &mut wd);
    assert!(!s.take_reboot());
    // A crash: one reboot, and no second start.
    s.on_exit(pid(&s, "recorderd"), Exit::Signal(11), 5_000);
    assert!(s.take_reboot());
    assert!(!s.take_reboot(), "asked once");
    s.tick(100_000, &mut sp, &mut wd);
    assert_eq!(sp.spawned.iter().filter(|n| *n == "recorderd").count(), 1);
    assert_eq!(
        s.services
            .iter()
            .find(|x| x.spec.name == "recorderd")
            .unwrap()
            .state,
        State::Stopped
    );

    // A clean exit 0 counts too: the recorder must run.
    let mut s = Supervisor::new(Config::parse(ONCE).unwrap(), "a", 0);
    s.tick(0, &mut sp, &mut wd);
    s.on_exit(pid(&s, "recorderd"), Exit::Code(0), 5_000);
    assert!(s.take_reboot());

    // Shutdown stops it: no reboot from the supervisor (init is already rebooting).
    let mut s = Supervisor::new(Config::parse(ONCE).unwrap(), "a", 0);
    s.tick(0, &mut sp, &mut wd);
    let p = pid(&s, "camweb");
    s.begin_shutdown(1_000, &mut sp);
    s.on_exit(p, Exit::Signal(15), 1_100);
    s.tick(1_100, &mut sp, &mut wd);
    s.on_exit(pid(&s, "recorderd"), Exit::Signal(15), 1_200);
    assert!(!s.take_reboot());
    assert!(s.shutdown_complete());
}

#[test]
fn a_once_per_boot_service_refuses_start_and_restart_requests() {
    let mut s = Supervisor::new(Config::parse(ONCE).unwrap(), "a", 0);
    let (mut sp, mut wd, mut sys) = (Fake::default(), Fake::default(), Reboots::default());
    s.tick(0, &mut sp, &mut wd);
    for op in ["restart", "start"] {
        let line = format!(r#"{{"op":"{op}","name":"recorderd"}}"#);
        let After::Reply(r) = s.request(&line, 10, &mut sp, &mut sys) else {
            panic!("{op}");
        };
        assert!(r.contains("once per boot"), "{op}: {r}");
    }
    assert_eq!(sp.spawned.iter().filter(|n| *n == "recorderd").count(), 1);
    // Other services restart as before.
    let After::Reply(r) = s.request(r#"{"op":"restart","name":"camweb"}"#, 10, &mut sp, &mut sys)
    else {
        panic!()
    };
    assert!(r.contains("true"), "{r}");
    assert_eq!(sys.0, 0);
}

#[test]
fn reboot_on_exit_needs_restart_never() {
    let bad = ONCE.replace("restart = \"never\"\n", "");
    assert!(Config::parse(&bad).unwrap_err().contains("reboot_on_exit"));
}

/// A switch on files in a temporary directory; returns (primary config, dir).
fn switch_files(tag: &str, alt: &str) -> (Config, PathBuf) {
    let dir = std::env::temp_dir().join(format!("recorder-switch-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("services-recorderd.toml"), alt).unwrap();
    let primary = format!(
        r#"
[supervisor]
socket = "/run/x.sock"
[supervisor.recorder]
file = "{d}/recorder"
config = "{d}/services-recorderd.toml"
attempts = "{d}/recorder.attempts"

[[service]]
name = "cardv"
exec = ["/usr/bin/cardv-wrapper"]
critical = true
"#,
        d = dir.display()
    );
    (Config::parse(&primary).unwrap(), dir)
}

fn names(c: &Config) -> Vec<&str> {
    c.services.iter().map(|s| s.name.as_str()).collect()
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok()
}

#[test]
fn select_counts_attempts_falls_back_and_clears_once_settled() {
    let (primary, dir) = switch_files("count", ONCE);
    let attempts = dir.join("recorder.attempts");

    // No switch file: cardv, nothing written.
    let (c, w) = select(primary.clone());
    assert_eq!(names(&c), ["cardv"]);
    assert!(w.is_none());
    assert!(read(&attempts).is_none());

    std::fs::write(dir.join("recorder"), "recorder=recorderd\n").unwrap();
    let (c, w) = select(primary.clone());
    assert_eq!(names(&c), ["recorderd", "camweb"]);
    assert_eq!(read(&attempts).as_deref(), Some("1\n"));
    let w = w.unwrap();
    assert_eq!(w.service, "recorderd");
    assert_eq!(w.stable_ms, 120_000);

    // Not settled yet: the count stays, and the runtime wakes when it may be.
    let mut w = w;
    let mut wake = u64::MAX;
    assert!(!w.check(None, false, 100_000, &mut wake));
    assert!(!w.check(Some(100_000), false, 200_000, &mut wake));
    assert_eq!(wake, 220_000);
    assert_eq!(read(&attempts).as_deref(), Some("1\n"));

    // The next boot is attempt 2, then cardv until someone removes the count.
    let (c, _) = select(primary.clone());
    assert_eq!(names(&c), ["recorderd", "camweb"]);
    assert_eq!(read(&attempts).as_deref(), Some("2\n"));
    let (c, w) = select(primary.clone());
    assert_eq!(names(&c), ["cardv"]);
    assert!(w.is_none());
    assert_eq!(read(&attempts).as_deref(), Some("2\n"));

    // Settled: the count goes, so the next boot starts from attempt 1 again.
    std::fs::remove_file(&attempts).unwrap();
    let (_, w) = select(primary.clone());
    let mut wake = u64::MAX;
    assert!(w.unwrap().check(Some(120_000), false, 130_000, &mut wake));
    assert!(read(&attempts).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A switch whose recorderd writes a ready file in `dir`.
fn switch_with_ready(tag: &str) -> (Config, PathBuf) {
    let (mut primary, dir) = switch_files(tag, ONCE);
    primary.supervisor.recorder.as_mut().unwrap().ready = Some(dir.join("recorderd_rec"));
    std::fs::write(dir.join("recorder"), "recorder=recorderd\n").unwrap();
    (primary, dir)
}

/// In the car (20 Dec): two boots cut by power 20-30 s in, with recorderd recording since about
/// 13 s, used up both attempts and the camera fell back to cardv. Recording clears the count.
#[test]
fn power_cuts_after_recording_started_never_fall_back_to_cardv() {
    let (primary, dir) = switch_with_ready("cuts");
    let attempts = dir.join("recorder.attempts");
    let ready = dir.join("recorderd_rec");
    for boot in 0..5 {
        let _ = std::fs::remove_file(&ready); // /tmp is new every boot
        let (c, w) = select(primary.clone());
        assert_eq!(names(&c), ["recorderd", "camweb"], "boot {boot}");
        let mut w = w.unwrap();
        assert_eq!(read(&attempts).as_deref(), Some("1\n"));
        // Running, not recording yet: the count stays and the ready file is polled.
        let mut wake = u64::MAX;
        assert!(!w.check(Some(5_000), false, 5_000, &mut wake));
        assert_eq!(wake, 6_000);
        assert_eq!(read(&attempts).as_deref(), Some("1\n"));
        // Recording at 13 s: the count goes.
        std::fs::write(&ready, "").unwrap();
        let mut wake = u64::MAX;
        assert!(!w.check(Some(13_000), false, 13_000, &mut wake));
        assert!(read(&attempts).is_none());
        assert_eq!(wake, 120_000, "only the stable_s deadline is left");
        // Power cut at 25 s: nothing more runs.
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn boots_that_never_record_still_fall_back_to_cardv() {
    let (primary, dir) = switch_with_ready("hang");
    let attempts = dir.join("recorder.attempts");
    // Boot 1: recorderd hangs before recording, then the power is cut.
    let (_, w) = select(primary.clone());
    let mut w = w.unwrap();
    let mut wake = u64::MAX;
    assert!(!w.check(Some(30_000), false, 30_000, &mut wake));
    assert_eq!(read(&attempts).as_deref(), Some("1\n"));
    // Boot 2: recorderd crashes at start (its service reboots the camera).
    let (_, w) = select(primary.clone());
    let mut w = w.unwrap();
    let mut wake = u64::MAX;
    assert!(!w.check(Some(1_000), false, 1_000, &mut wake));
    assert!(w.check(None, false, 2_000, &mut wake));
    assert_eq!(read(&attempts).as_deref(), Some("2\n"));
    // Boot 3: cardv.
    let (c, w) = select(primary.clone());
    assert_eq!(names(&c), ["cardv"]);
    assert!(w.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_crash_loop_after_recording_starts_falls_back_to_cardv() {
    let (primary, dir) = switch_with_ready("loop");
    let attempts = dir.join("recorder.attempts");
    let ready = dir.join("recorderd_rec");
    for n in 1..=2 {
        let _ = std::fs::remove_file(&ready);
        let (_, w) = select(primary.clone());
        let mut w = w.unwrap();
        assert_eq!(w.attempt, n);
        std::fs::write(&ready, "").unwrap();
        let mut wake = u64::MAX;
        assert!(!w.check(Some(13_000), false, 13_000, &mut wake));
        assert!(read(&attempts).is_none());
        // Crashes at 40 s: the count is written back before the reboot.
        assert!(w.check(None, false, 40_000, &mut wake));
        assert_eq!(read(&attempts), Some(format!("{n}\n")));
    }
    let (c, _) = select(primary.clone());
    assert_eq!(names(&c), ["cardv"]);

    // A clean shutdown (powerd, ACC off) after recording is no failure; nor is a crash after
    // stable_s (the next boot tries again, as before).
    std::fs::remove_file(&attempts).unwrap();
    let (_, w) = select(primary.clone());
    let mut w = w.unwrap();
    let mut wake = u64::MAX;
    assert!(!w.check(Some(13_000), false, 13_000, &mut wake));
    assert!(w.check(None, true, 50_000, &mut wake));
    assert!(read(&attempts).is_none());
    let (_, w) = select(primary.clone());
    let mut w = w.unwrap();
    assert!(w.check(Some(120_000), false, 120_000, &mut wake));
    assert!(read(&attempts).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn select_keeps_cardv_when_recorderds_file_is_bad() {
    // Invalid file.
    let (primary, dir) = switch_files("bad", "not toml [");
    std::fs::write(dir.join("recorder"), "recorder=recorderd\n").unwrap();
    let (c, w) = select(primary);
    assert_eq!(names(&c), ["cardv"]);
    assert!(w.is_none());
    assert!(read(&dir.join("recorder.attempts")).is_none());
    let _ = std::fs::remove_dir_all(&dir);

    // A file without the recorderd service.
    let (primary, dir) = switch_files("nosvc", &ONCE.replace("\"recorderd\"", "\"other\""));
    std::fs::write(dir.join("recorder"), "recorder=recorderd\n").unwrap();
    let (c, _) = select(primary);
    assert_eq!(names(&c), ["cardv"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The image's services.toml and the services-recorderd.toml post-build.sh makes from it with
/// os/board/a800s/recorder-services: the switch points at it, and it runs recorderd once per
/// boot in place of cardv, with everything else the same.
#[test]
fn image_switch_file_runs_recorderd_in_place_of_cardv() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let path = format!("{os}/rootfs_overlay/etc/dtt/services.toml");
    let stock = Config::load(Path::new(&path)).unwrap();
    let sw = stock.supervisor.recorder.as_ref().expect("switch");
    assert_eq!(sw.file, Path::new("/data/recorder"));
    assert!(
        sw.by_default,
        "our recorder records unless the file says cardv"
    );
    assert_eq!(sw.mount.as_deref(), Some(Path::new("/data")));
    assert_eq!(
        sw.image.as_deref(),
        Some(Path::new("/etc/dtt/release.json"))
    );
    assert_eq!(sw.config, Path::new("/etc/dtt/services-recorderd.toml"));
    assert_eq!(sw.service, "recorderd");
    assert_eq!(sw.max_attempts, 2);
    assert_eq!(sw.ready.as_deref(), Some(Path::new("/tmp/recorderd_rec")));

    let out = std::process::Command::new("sh")
        .arg(format!("{os}/recorder-services"))
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let c = Config::parse(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert!(c.supervisor.recorder.is_none());
    assert_eq!(c.supervisor.socket, stock.supervisor.socket);
    let rec = c.services.iter().find(|s| s.name == "recorderd").unwrap();
    assert!(rec.critical && rec.reboot_on_exit);
    assert_eq!(rec.exec, ["/bin/sh", "/usr/sbin/dtt-recorderd"]);
    assert_eq!(rec.env, ["LD_LIBRARY_PATH=/customer/.vendor/lib"]);
    assert_eq!(rec.oom_score_adj, Some(-1000), "as cardv's");
    // powerd acts on parking, ignition and power loss for recorderd (CONTRACTS, powerd README).
    let pd = c.services.iter().find(|s| s.name == "powerd").unwrap();
    assert!(
        pd.exec
            .iter()
            .any(|a| a == "/etc/dtt/powerd-recorderd.json"),
        "{:?}",
        pd.exec
    );
    let cfg = std::fs::read_to_string(format!("{os}/rootfs_overlay/etc/dtt/powerd-recorderd.json"))
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&cfg).unwrap();
    assert_eq!(v["power"]["stock_recorder"], false);
    // Same services, same order, with recorderd where cardv was and no rearfix (cardv's
    // rear-clip fault only).
    let want: Vec<&str> = names(&stock)
        .into_iter()
        .filter(|n| *n != "rearfix")
        .map(|n| if n == "cardv" { "recorderd" } else { n })
        .collect();
    assert_eq!(names(&c), want);
    // stockbridge serves the shell's Wi-Fi feed only, whatever the recorder.
    let sb = c.services.iter().find(|s| s.name == "stockbridge").unwrap();
    assert_eq!(sb.exec, ["/usr/bin/shell", "stockbridge", "--netd-only"]);
    assert!(sb.requires.is_empty());
    // What waited for cardv's first clip waits for recorderd's.
    let gated: Vec<_> = c
        .services
        .iter()
        .filter_map(|s| s.wait_for_file.as_ref())
        .collect();
    assert!(!gated.is_empty());
    assert!(
        gated
            .iter()
            .all(|p| p.as_path() == Path::new("/tmp/recorderd_rec"))
    );
    let web = c.services.iter().find(|s| s.name == "camweb").unwrap();
    assert_eq!(
        &web.exec[..3],
        ["/usr/bin/camweb", "-recorderd", "/tmp/recorderd.sock"]
    );
    assert!(
        c.services
            .iter()
            .all(|s| !s.after.iter().chain(&s.requires).any(|a| a == "cardv"))
    );
    let camweb_rules = &c.supervisor.control["camweb"];
    assert!(camweb_rules.contains(&"reboot".to_string()));
    assert!(
        camweb_rules
            .iter()
            .all(|r| !r.contains("cardv") && !r.contains("recorderd"))
    );
}

/// dtt-recorderd records where /data/recorder's `sd=` says, only on the card.
#[test]
fn recorderd_wrapper_records_on_the_card_only() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    // The SD lines of the script, run on their own against a switch file.
    let start = script
        .find("if [ -z \"$SD\" ] && [ -f \"$SWITCH\" ]")
        .unwrap();
    let end = script
        .find("if mountpoint -q /mnt/mmc; then\n\tmkdir")
        .unwrap();
    let part = &script[start..end];
    let dir = std::env::temp_dir().join(format!("recorderd-sd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sw = dir.join("recorder");
    let cases = [
        (None, "", "/mnt/mmc"),
        (Some("recorder=recorderd\n"), "", "/mnt/mmc"),
        (
            Some("recorder=recorderd\nsd = /mnt/mmc/dtt-test/v16\n"),
            "",
            "/mnt/mmc/dtt-test/v16",
        ),
        (Some("sd=/etc\n"), "", "/mnt/mmc"),
        (Some("sd=/mnt/mmc/../etc\n"), "", "/mnt/mmc"),
        (Some("sd=/mnt/mmcblk\n"), "", "/mnt/mmc"),
        (
            Some("sd=/mnt/mmc/x\n"),
            "/mnt/mmc/dtt-test/lab",
            "/mnt/mmc/dtt-test/lab",
        ),
    ];
    for (text, arg, want) in cases {
        let _ = std::fs::remove_file(&sw);
        if let Some(t) = text {
            std::fs::write(&sw, t).unwrap();
        }
        let prog = format!(
            "SD='{arg}'; SWITCH='{}'\n{part}echo \"=$SD\"\n",
            sw.display()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("").trim_start_matches('=');
        assert_eq!(got, want, "{text:?} {arg:?}: {stdout}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// dtt-recorderd passes `sd_quota_mb=` from /data/recorder as `--sd-quota-mb`, only for a
/// folder below the card root and only as a positive whole number.
#[test]
fn recorderd_wrapper_takes_a_folder_quota() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script
        .find("if [ -z \"$SD\" ] && [ -f \"$SWITCH\" ]")
        .unwrap();
    let end = script
        .find("if mountpoint -q /mnt/mmc; then\n\tmkdir")
        .unwrap();
    let part = &script[start..end];
    assert!(script.contains("${QUOTA:+--sd-quota-mb \"$QUOTA\"}"));
    let dir = std::env::temp_dir().join(format!("recorderd-quota-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sw = dir.join("recorder");
    let cases = [
        (
            "recorder=recorderd\nsd=/mnt/mmc/dtt-test/e2e\nsd_quota_mb=768\n",
            "768",
        ),
        ("sd=/mnt/mmc/dtt-test/e2e\nsd_quota_mb = 1024 \n", "1024"),
        ("sd=/mnt/mmc/dtt-test/e2e\n", ""),
        ("sd_quota_mb=768\n", ""), // the card root: never
        ("sd=/mnt/mmc/dtt-test/e2e\nsd_quota_mb=0\n", ""),
        ("sd=/mnt/mmc/dtt-test/e2e\nsd_quota_mb=1G\n", ""),
        ("sd=/mnt/mmc/dtt-test/e2e\nsd_quota_mb=-5\n", ""),
    ];
    for (text, want) in cases {
        std::fs::write(&sw, text).unwrap();
        let prog = format!("SD=''; SWITCH='{}'\n{part}echo \"=$QUOTA\"\n", sw.display());
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("").trim_start_matches('=');
        assert_eq!(got, want, "{text:?}: {stdout}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The card stall on request (recorderd/README.md) is for bench runs: dtt-recorderd passes
/// `--lab-card-stall` on only when its caller gives it (the lab launcher does) or when the
/// switch file of a lab image asks, and the recorder services of every image call
/// dtt-recorderd without it.
#[test]
fn card_stalls_are_asked_for_only_in_lab_images() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    assert!(script.contains("${STALL:+--lab-card-stall \"$STALL\"}\n"));
    // The option loop of the script, run on its own.
    let start = script.find("SD=\nCARD_BIN=\nSTALL=\n").unwrap();
    let end = script
        .find("\necho \"recorderd: [$(up) s] started\"")
        .unwrap();
    let part = &script[start..end];
    let cases: [(&[&str], Option<&str>); 5] = [
        (&[], Some("stall= sd= bin=")),
        (
            &["--sd", "/mnt/mmc/dtt-test/x"],
            Some("stall= sd=/mnt/mmc/dtt-test/x bin="),
        ),
        (
            &[
                "--card-bin",
                "/mnt/mmc/dtt-lab/recorderd",
                "--sd",
                "/mnt/mmc/dtt-test/lab-recorder",
                "--lab-card-stall",
                "on",
            ],
            Some("stall=on sd=/mnt/mmc/dtt-test/lab-recorder bin=/mnt/mmc/dtt-lab/recorderd"),
        ),
        (&["--lab-card-stall"], None),
        (&["--stall", "on"], None),
    ];
    for (args, want) in cases {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "{part}\necho \"stall=$STALL sd=$SD bin=$CARD_BIN\"\n"
            ))
            .arg("dtt-recorderd")
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        match want {
            Some(w) => assert_eq!(stdout.trim(), w, "{args:?}"),
            None => assert_eq!(out.status.code(), Some(2), "{args:?}: {stdout}"),
        }
    }
    // The switch file can ask too, but only in a lab image (the marker file is in no other).
    let start = script
        .find("# lab_card_stall=on in the switch file")
        .unwrap();
    let end = script
        .find("echo \"recorderd: [$(up) s] recording into")
        .unwrap();
    let part = &script[start..end];
    let dir = std::env::temp_dir().join(format!("recorderd-stall-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (sw, mark) = (dir.join("recorder"), dir.join("dtt-debug-lab"));
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(&mark, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&mark, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let none = dir.join("not-a-lab-image");
    let cases = [
        ("recorder=recorderd\nlab_card_stall=on\n", &mark, "", "on"),
        ("lab_card_stall = on \n", &mark, "", "on"),
        ("lab_card_stall=on\nlab_card_stall=off\n", &mark, "", ""),
        ("lab_card_stall=1\n", &mark, "", ""),
        ("recorder=recorderd\n", &mark, "", ""),
        // Not a lab image: the key does nothing.
        ("recorder=recorderd\nlab_card_stall=on\n", &none, "", ""),
        // What the launcher was given stays.
        ("recorder=recorderd\n", &none, "2000@60", "2000@60"),
    ];
    for (text, lab_mark, given, want) in cases {
        std::fs::write(&sw, text).unwrap();
        let prog = format!(
            "STALL='{given}'; SWITCH='{}'; LAB_MARK='{}'\n{part}echo \"=$STALL\"\n",
            sw.display(),
            lab_mark.display()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("").trim_start_matches('=');
        assert_eq!(got, want, "{text:?} {given:?}: {stdout}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(script.contains("LAB_MARK=/usr/sbin/dtt-debug-lab\n"));
    let post = std::fs::read_to_string(format!("{os}/post-build.sh")).unwrap();
    assert!(post.contains("\"$TARGET_DIR/root/.ssh\" \"$TARGET_DIR/usr/sbin/dtt-debug-lab\""));
    let lab = std::fs::read_to_string(format!("{os}/debug-sdlog/dtt-lab-recorderd")).unwrap();
    assert!(lab.contains("--sd \"$SD\" --lab-card-stall on\n"));
    // The services call the launchers bare; post-build.sh fails an image where one does not.
    let services = std::fs::read_to_string(format!("{os}/recorder-services")).unwrap();
    assert!(services.contains("exec = [\\\"/bin/sh\\\", \\\"/usr/sbin/dtt-recorderd\\\"]\\n"));
    assert!(!services.contains("lab-card-stall"));
    assert!(post.contains("grep -q -- '--lab-card-stall' \"$TARGET_DIR\"/etc/dtt/services*.toml"));
}

/// Restarts of a camera's chain on a schedule (recorderd/README.md "Forced restarts") are for
/// bench runs: dtt-recorderd passes `--lab-restart-front` and `--lab-restart-rear` on only
/// when the switch file of a lab image gives a schedule, and no service may ask.
#[test]
fn forced_restarts_are_asked_for_only_in_lab_images() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    assert!(script.contains(
        "${RESTART_FRONT:+--lab-restart-front \"$RESTART_FRONT\"} ${RESTART_REAR:+--lab-restart-rear \"$RESTART_REAR\"} \\\n"
    ));
    // The switch-file lines of the script, run on their own.
    let start = script
        .find("# lab_restart_front=S[,EVERY,COUNT] and lab_restart_rear=")
        .unwrap();
    let end = script
        .find("echo \"recorderd: [$(up) s] recording into")
        .unwrap();
    let part = &script[start..end];
    let dir = std::env::temp_dir().join(format!("recorderd-restart-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (sw, mark) = (dir.join("recorder"), dir.join("dtt-debug-lab"));
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(&mark, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&mark, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let none = dir.join("not-a-lab-image");
    let cases = [
        (
            "lab_restart_front=60,20,20\n",
            &mark,
            "front=60,20,20 rear=",
        ),
        (
            "lab_restart_rear = 60,20,20 \n",
            &mark,
            "front= rear=60,20,20",
        ),
        (
            "recorder=recorderd\nlab_restart_front=125\nlab_restart_rear=30,10,3\n",
            &mark,
            "front=125 rear=30,10,3",
        ),
        // The last line of a key counts; an empty one takes the schedule back.
        (
            "lab_restart_front=60,20,20\nlab_restart_front=\n",
            &mark,
            "front= rear=",
        ),
        // Only S or S,EVERY,COUNT in digits reaches the command line.
        (
            "lab_restart_front=60;reboot\nlab_restart_rear=on\n",
            &mark,
            "front= rear=",
        ),
        ("lab_restart_rear=--sd /mnt/mmc\n", &mark, "front= rear="),
        (
            "lab_restart_front=60,20\nlab_restart_rear=60,20,20,1\n",
            &mark,
            "front= rear=",
        ),
        (
            "lab_restart_front=,20,20\nlab_restart_rear=60,,20\n",
            &mark,
            "front= rear=",
        ),
        (
            "lab_restart_front=60,20,\nlab_restart_rear=0\n",
            &mark,
            "front= rear=0",
        ),
        ("recorder=recorderd\n", &mark, "front= rear="),
        // Not a lab image: the keys do nothing.
        (
            "lab_restart_front=60,20,20\nlab_restart_rear=60,20,20\n",
            &none,
            "front= rear=",
        ),
    ];
    for (text, lab_mark, want) in cases {
        std::fs::write(&sw, text).unwrap();
        let prog = format!(
            "SWITCH='{}'; LAB_MARK='{}'\n{part}echo \"front=$RESTART_FRONT rear=$RESTART_REAR\"\n",
            sw.display(),
            lab_mark.display()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            stdout.lines().last().unwrap_or(""),
            want,
            "{text:?}: {stdout}"
        );
    }
    // No switch file: nothing.
    std::fs::remove_file(&sw).unwrap();
    let prog = format!(
        "SWITCH='{}'; LAB_MARK='{}'\n{part}echo \"front=$RESTART_FRONT rear=$RESTART_REAR\"\n",
        sw.display(),
        mark.display()
    );
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&prog)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "front= rear=");
    let _ = std::fs::remove_dir_all(&dir);
    // Neither launcher nor any service passes a schedule; post-build.sh fails an image
    // where a service does.
    let lab = std::fs::read_to_string(format!("{os}/debug-sdlog/dtt-lab-recorderd")).unwrap();
    let services = std::fs::read_to_string(format!("{os}/recorder-services")).unwrap();
    for (name, text) in [
        ("dtt-lab-recorderd", &lab),
        ("recorder-services", &services),
    ] {
        let code: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect();
        assert!(!code.contains("lab-restart"), "{name}");
    }
    let post = std::fs::read_to_string(format!("{os}/post-build.sh")).unwrap();
    assert!(post.contains("grep -q -- '--lab-restart' \"$TARGET_DIR\"/etc/dtt/services*.toml"));
}

/// dtt-recorderd passes `--display-rear` (the rear full screen) only for `display_rear=on` in
/// /data/recorder: off by default, so a bad rear preview cannot freeze the panel unasked.
#[test]
fn recorderd_wrapper_takes_the_rear_display_switch() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script.find("REAR=\n").unwrap();
    let end = script
        .find("echo \"recorderd: [$(up) s] recording into")
        .unwrap();
    let part = &script[start..end];
    assert!(script.contains("--display $REAR --ready-file"));
    let dir = std::env::temp_dir().join(format!("recorderd-rear-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sw = dir.join("recorder");
    let cases = [
        ("recorder=recorderd\ndisplay_rear=on\n", "--display-rear"),
        ("display_rear = on \n", "--display-rear"),
        ("display_rear=on\ndisplay_rear=off\n", ""),
        ("display_rear=1\n", ""),
        ("recorder=recorderd\n", ""),
    ];
    for (text, want) in cases {
        std::fs::write(&sw, text).unwrap();
        let prog = format!("SWITCH='{}'\n{part}echo \"=$REAR\"\n", sw.display());
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("").trim_start_matches('=');
        assert_eq!(got, want, "{text:?}: {stdout}");
    }
    // No switch file: off.
    let prog = format!("SWITCH='{}/none'\n{part}echo \"=$REAR\"\n", dir.display());
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&prog)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "=");
    let _ = std::fs::remove_dir_all(&dir);
}

/// dtt-recorderd takes `writeback=` and `vm_dirty=` from /data/recorder in every image
/// (recorderd/README.md "Write-back paced by the card writer"): who paces the write-back goes
/// to recorderd as `--writeback`, and the kernel's dirty limits are set to match, so that
/// `writeback=kernel` alone is the recorder of before and every other pair can be asked for.
/// Only `paced` or `kernel`, and only limits in digits, get anywhere.
#[test]
fn recorderd_wrapper_takes_the_write_back_switches() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script.find("WRITEBACK=paced\nVM_DIRTY=\n").unwrap();
    let end = script.find("# --powerd: heat steps").unwrap();
    let part = &script[start..end];
    assert!(script.contains("--writeback \"$WRITEBACK\" "));
    assert!(script.contains("\nVM=/proc/sys/vm\n"));
    // The ratios the launcher goes back to are the ones rcS sets at every boot.
    let rcs = std::fs::read_to_string(format!("{os}/rootfs_overlay/etc/init.d/rcS")).unwrap();
    assert!(rcs.contains("vm/dirty_ratio=20 "));
    assert!(rcs.contains("vm/dirty_background_ratio=5 "));
    assert!(
        part.contains("echo 5 > \"$VM/dirty_background_ratio\" && echo 20 > \"$VM/dirty_ratio\"")
    );

    let dir = std::env::temp_dir().join(format!("recorderd-writeback-{}", std::process::id()));
    let vm = dir.join("vm");
    std::fs::create_dir_all(&vm).unwrap();
    let sw = dir.join("recorder");
    const KEYS: [&str; 4] = [
        "dirty_background_bytes",
        "dirty_bytes",
        "dirty_background_ratio",
        "dirty_ratio",
    ];
    let bytes = |bg_kb: u64, limit_kb: u64| {
        [
            Some((bg_kb * 1024).to_string()),
            Some((limit_kb * 1024).to_string()),
            None,
            None,
        ]
    };
    let ratio = [None, None, Some("5".to_string()), Some("20".to_string())];
    let cases = [
        // Nothing asked: paced, 2 MiB and 6 MiB.
        (None, "paced", bytes(2048, 6144)),
        (Some("recorder=recorderd\n"), "paced", bytes(2048, 6144)),
        (Some("writeback = paced \n"), "paced", bytes(2048, 6144)),
        // The recorder of before with one line: the kernel paces, the stock ratios.
        (
            Some("recorder=recorderd\nwriteback=kernel\n"),
            "kernel",
            ratio.clone(),
        ),
        // The other two pairs of a comparison.
        (
            Some("writeback=kernel\nvm_dirty=bytes\n"),
            "kernel",
            bytes(2048, 6144),
        ),
        (Some("vm_dirty=ratio\n"), "paced", ratio.clone()),
        // Other limits, in KiB.
        (
            Some("vm_dirty = 3072,12288 \n"),
            "paced",
            bytes(3072, 12288),
        ),
        (
            Some("writeback=kernel\nvm_dirty=1024,4096\n"),
            "kernel",
            bytes(1024, 4096),
        ),
        // The last line of a key counts.
        (
            Some("writeback=kernel\nvm_dirty=ratio\nwriteback=paced\nvm_dirty=bytes\n"),
            "paced",
            bytes(2048, 6144),
        ),
        // Anything else is said and the default stays: that of the write-back in force.
        (Some("writeback=fast\n"), "paced", bytes(2048, 6144)),
        (
            Some("writeback=kernel;reboot\n"),
            "paced",
            bytes(2048, 6144),
        ),
        (Some("vm_dirty=12288,3072\n"), "paced", bytes(2048, 6144)),
        (Some("vm_dirty=3072,3072\n"), "paced", bytes(2048, 6144)),
        (Some("vm_dirty=1,512\n"), "paced", bytes(2048, 6144)),
        (Some("vm_dirty=3072\n"), "paced", bytes(2048, 6144)),
        (Some("vm_dirty=3072,12288,1\n"), "paced", bytes(2048, 6144)),
        (Some("vm_dirty=03072,12288\n"), "paced", bytes(2048, 6144)),
        (Some("vm_dirty=0,12288\n"), "paced", bytes(2048, 6144)),
        (Some("vm_dirty=3072,1234567\n"), "paced", bytes(2048, 6144)),
        (
            Some("vm_dirty=$(reboot),12288\n"),
            "paced",
            bytes(2048, 6144),
        ),
        (Some("vm_dirty=3m,12m\n"), "paced", bytes(2048, 6144)),
        (
            Some("writeback=kernel\nvm_dirty=on\n"),
            "kernel",
            ratio.clone(),
        ),
    ];
    for (text, want, limits) in cases {
        let _ = std::fs::remove_file(&sw);
        if let Some(t) = text {
            std::fs::write(&sw, t).unwrap();
        }
        for k in KEYS {
            let _ = std::fs::remove_file(vm.join(k));
        }
        let prog = format!(
            "SWITCH='{}'; VM='{}'\n{part}echo \"=$WRITEBACK\"\n",
            sw.display(),
            vm.display()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("").trim_start_matches('=');
        assert_eq!(got, want, "{text:?}: {stdout}");
        let set = KEYS.map(|k| {
            std::fs::read_to_string(vm.join(k))
                .ok()
                .map(|v| v.trim().to_owned())
        });
        assert_eq!(set, limits, "{text:?}: {stdout}");
        // The log names what is in force, so a run's log tells its settings apart.
        let said = match &limits[0] {
            Some(bg) => format!(
                "recorderd: write-back {want}; vm.dirty_background_bytes {} KiB, vm.dirty_bytes {} KiB",
                bg.parse::<u64>().unwrap() / 1024,
                limits[1].as_ref().unwrap().parse::<u64>().unwrap() / 1024
            ),
            None => format!(
                "recorderd: write-back {want}; vm.dirty_background_ratio 5, vm.dirty_ratio 20"
            ),
        };
        assert!(stdout.lines().any(|l| l == said), "{text:?}: {stdout}");
    }
    // Limits that cannot be set (no such files) are said, and recorderd starts all the same.
    let prog = format!(
        "SWITCH='{}/none'; VM='{}/none'\n{part}echo \"=$WRITEBACK\"\n",
        dir.display(),
        dir.display()
    );
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&prog)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("cannot set vm.dirty_background_bytes and vm.dirty_bytes"),
        "{stdout}"
    );
    assert_eq!(stdout.lines().last(), Some("=paced"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
    // Neither launcher nor any service names a write-back: the switch file decides.
    let lab = std::fs::read_to_string(format!("{os}/debug-sdlog/dtt-lab-recorderd")).unwrap();
    let services = std::fs::read_to_string(format!("{os}/recorder-services")).unwrap();
    assert!(!lab.contains("--writeback") && !services.contains("--writeback"));
}

/// dtt-recorderd takes `writer_mb=` from /data/recorder in every image (recorderd/README.md
/// "Write-back paced by the card writer"): the budget of recorderd's card writer queue goes
/// on as `--writer-mb`, so a comparison can give either write-back the other's budget
/// without a new image. Only a whole number from 16 to 64 in digits gets anywhere; without
/// one recorderd is given no budget and takes the one that goes with its write-back.
#[test]
fn recorderd_wrapper_takes_the_writer_budget_switch() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script.find("\nWRITER_MB=\n").unwrap() + 1;
    let end = script
        .find("# writeback=paced|kernel in the switch file")
        .unwrap();
    assert!(start < end);
    let part = &script[start..end];
    assert!(script.contains(" ${WRITER_MB:+--writer-mb \"$WRITER_MB\"} "));

    let dir = std::env::temp_dir().join(format!("recorderd-writer-mb-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sw = dir.join("recorder");
    let cases = [
        // Nothing asked: nothing passed on, and nothing said.
        (None, ""),
        (Some("recorder=recorderd\nwriteback=kernel\n"), ""),
        (Some("writer_mb=\n"), ""),
        // A budget, in MiB.
        (Some("writer_mb=40\n"), "40"),
        (Some("recorder=recorderd\nwriter_mb = 32 \r\n"), "32"),
        (Some("writer_mb=16\n"), "16"),
        (Some("writer_mb=64\n"), "64"),
        // The last line of the key counts.
        (Some("writer_mb=48\nwriter_mb=24\n"), "24"),
        // Anything else is said and recorderd's own budget stays.
        (Some("writer_mb=15\n"), "bad"),
        (Some("writer_mb=65\n"), "bad"),
        (Some("writer_mb=8\n"), "bad"),
        (Some("writer_mb=0\n"), "bad"),
        (Some("writer_mb=040\n"), "bad"),
        (Some("writer_mb=100\n"), "bad"),
        (Some("writer_mb=32m\n"), "bad"),
        (Some("writer_mb=3.2\n"), "bad"),
        (Some("writer_mb=-32\n"), "bad"),
        (Some("writer_mb=32;reboot\n"), "bad"),
        (Some("writer_mb=$(reboot)\n"), "bad"),
        (Some("writer_mb=40\nwriter_mb=lots\n"), "bad"),
    ];
    for (text, want) in cases {
        let _ = std::fs::remove_file(&sw);
        if let Some(t) = text {
            std::fs::write(&sw, t).unwrap();
        }
        let prog = format!(
            "SWITCH='{}'\n{part}echo \"=${{WRITER_MB:+--writer-mb $WRITER_MB}}\"\n",
            sw.display()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("");
        let refused = stdout
            .lines()
            .any(|l| l.contains("is not a whole number from 16 to 64; recorderd's own budget"));
        match want {
            "" | "bad" => {
                assert_eq!(got, "=", "{text:?}: {stdout}");
                assert_eq!(refused, want == "bad", "{text:?}: {stdout}");
                assert!(!stdout.contains("queue holds"), "{text:?}: {stdout}");
            }
            mb => {
                assert_eq!(got, format!("=--writer-mb {mb}"), "{text:?}: {stdout}");
                assert!(!refused, "{text:?}: {stdout}");
                let said =
                    format!("recorderd: writer_mb={mb}: the card writer's queue holds {mb} MiB");
                assert!(stdout.lines().any(|l| l == said), "{text:?}: {stdout}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    // Neither launcher nor any service names a budget: the switch file decides.
    let lab = std::fs::read_to_string(format!("{os}/debug-sdlog/dtt-lab-recorderd")).unwrap();
    let services = std::fs::read_to_string(format!("{os}/recorder-services")).unwrap();
    assert!(!lab.contains("--writer-mb") && !services.contains("--writer-mb"));
}

/// dtt-recorderd takes `venc_read=` from /data/recorder in every image (recorderd/README.md
/// "Cached ring read"): how recorderd copies the encoded frames out of the encoders' rings
/// goes on as `--venc-read`, so one image can compare the cached read with the direct one.
/// Only `cached`, `direct` or `verify` gets anywhere; without one recorderd is told nothing
/// and reads the direct way.
#[test]
fn recorderd_wrapper_takes_the_ring_read_switch() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script.find("\nVENC_READ=\n").unwrap() + 1;
    let end = script
        .find("# venc_layout=trust|scan|verify in the switch file")
        .unwrap();
    assert!(start < end);
    let part = &script[start..end];
    assert!(script.contains(" ${VENC_READ:+--venc-read \"$VENC_READ\"} "));

    let dir = std::env::temp_dir().join(format!("recorderd-venc-read-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sw = dir.join("recorder");
    let cases = [
        // Nothing asked: nothing passed on, and nothing said.
        (None, ""),
        (Some("recorder=recorderd\nwriteback=kernel\n"), ""),
        (Some("venc_read=\n"), ""),
        // One of the three reads.
        (Some("venc_read=cached\n"), "cached"),
        (Some("venc_read=direct\n"), "direct"),
        (Some("venc_read=verify\n"), "verify"),
        (
            Some("recorder=recorderd\nvenc_read = direct \r\n"),
            "direct",
        ),
        // The last line of the key counts.
        (Some("venc_read=direct\nvenc_read=verify\n"), "verify"),
        // Anything else is said and recorderd's own choice stays.
        (Some("venc_read=on\n"), "bad"),
        (Some("venc_read=Cached\n"), "bad"),
        (Some("venc_read=uncached\n"), "bad"),
        (Some("venc_read=direct,verify\n"), "bad"),
        (Some("venc_read=direct;reboot\n"), "bad"),
        (Some("venc_read=$(reboot)\n"), "bad"),
        (Some("venc_read=*\n"), "bad"),
        (Some("venc_read=direct\nvenc_read=1\n"), "bad"),
    ];
    for (text, want) in cases {
        let _ = std::fs::remove_file(&sw);
        if let Some(t) = text {
            std::fs::write(&sw, t).unwrap();
        }
        let prog = format!(
            "SWITCH='{}'\n{part}echo \"=${{VENC_READ:+--venc-read $VENC_READ}}\"\n",
            sw.display()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .current_dir(&dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("");
        let refused = stdout
            .lines()
            .any(|l| l.contains("is not cached, direct or verify; recorderd's own choice"));
        match want {
            "" | "bad" => {
                assert_eq!(got, "=", "{text:?}: {stdout}");
                assert_eq!(refused, want == "bad", "{text:?}: {stdout}");
                assert!(!stdout.contains("how the encoded"), "{text:?}: {stdout}");
            }
            read => {
                assert_eq!(got, format!("=--venc-read {read}"), "{text:?}: {stdout}");
                assert!(!refused, "{text:?}: {stdout}");
                let said = format!(
                    "recorderd: venc_read={read}: how the encoded frames are copied out of the \
                     encoders"
                );
                assert!(stdout.lines().any(|l| l == said), "{text:?}: {stdout}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    // Neither launcher nor any service names a read: the switch file decides, and without
    // it recorderd.
    let lab = std::fs::read_to_string(format!("{os}/debug-sdlog/dtt-lab-recorderd")).unwrap();
    let services = std::fs::read_to_string(format!("{os}/recorder-services")).unwrap();
    assert!(!lab.contains("--venc-read") && !services.contains("--venc-read"));
}

/// dtt-recorderd takes `card_io=` from /data/recorder (recorderd/README.md "Direct card
/// writing"). `direct` loads our kernel module first; without the module, or if it does not
/// load, recorderd is told nothing and writes as ever.
#[cfg(unix)]
#[test]
fn recorderd_wrapper_takes_the_card_io_switch_and_loads_the_module() {
    use std::os::unix::fs::PermissionsExt as _;
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script.find("\nSTAGE_KO=").unwrap() + 1;
    let end = script.find("\nVENC_READ=\n").unwrap() + 1;
    let part = &script[start..end];
    assert!(script.contains("\t${CARD_IO:+--card-io \"$CARD_IO\"} "));
    assert!(end < script.find("exec \"$BIN\" run").unwrap());

    let dir = std::env::temp_dir().join(format!("recorderd-card-io-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // insmod and mknod that say what they were called with.
    for (tool, does) in [
        ("insmod", "[ ! -e refuse ] && echo 10:57 >sys"),
        ("mknod", "true"),
    ] {
        let p = dir.join(tool);
        std::fs::write(
            &p,
            format!("#!/bin/sh\necho {tool} \"$@\" >>calls\n{does}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let loaded = "insmod ko\nmknod -m 0600 dev c 10 57\n";
    let node = "mknod -m 0600 dev c 10 57\n";
    // The switch file; the image has the module; it is loaded already; it refuses to load.
    // Then what recorderd gets and the calls.
    let cases = [
        (None, true, false, false, "direct", loaded),
        (None, true, false, true, "", "insmod ko\n"),
        (None, false, false, false, "", ""),
        (Some("card_io=\n"), true, true, false, "direct", node),
        (Some("card_io=cached\n"), true, false, false, "cached", ""),
        (
            Some("card_io = direct \r\n"),
            true,
            false,
            false,
            "direct",
            loaded,
        ),
        (Some("card_io=direct\n"), true, true, false, "direct", node),
        (
            Some("card_io=direct\n"),
            true,
            false,
            true,
            "",
            "insmod ko\n",
        ),
        (Some("card_io=direct\n"), false, false, false, "", ""),
        (
            Some("card_io=direct\ncard_io=cached\n"),
            true,
            false,
            false,
            "cached",
            "",
        ),
        (Some("card_io=Direct\n"), true, false, false, "", ""),
        (Some("card_io=direct;reboot\n"), true, false, false, "", ""),
        (Some("card_io=*\n"), true, false, false, "", ""),
    ];
    for (text, ko, there, refuse, want, calls) in cases {
        for f in ["recorder", "ko", "sys", "refuse", "calls"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        let put = |f: &str, t: &str| std::fs::write(dir.join(f), t).unwrap();
        if let Some(t) = text {
            put("recorder", t);
        }
        if ko {
            put("ko", "");
        }
        if there {
            put("sys", "10:57\n");
        }
        if refuse {
            put("refuse", "");
        }
        let part = part
            .replace("STAGE_KO=/usr/lib/dtt_vstage.ko", "STAGE_KO=ko")
            .replace("STAGE_DEV=/dev/dtt_vstage", "STAGE_DEV=dev")
            .replace("STAGE_SYS=/sys/class/misc/dtt_vstage/dev", "STAGE_SYS=sys");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "PATH=.:$PATH; SWITCH=recorder\n{part}echo \"=$CARD_IO\"\n"
            ))
            .current_dir(&dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let got = stdout.lines().last().unwrap_or("");
        assert_eq!(got, format!("={want}"), "{text:?}: {stdout}");
        let done = std::fs::read_to_string(dir.join("calls")).unwrap_or_default();
        assert_eq!(done, calls, "{text:?}");
        assert_eq!(stdout.lines().count(), 2, "{stdout}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// dtt-recorderd takes `venc_layout=` from /data/recorder (recorderd/README.md "NAL units
/// without a scan") and passes it on as `--venc-layout`. `trust` and `scan` work in every
/// image; `verify`, the check that costs a full scan of every frame, only in a lab image.
/// Anything else is said and recorderd is told nothing.
#[cfg(unix)]
#[test]
fn recorderd_wrapper_takes_the_layout_switch_and_verify_only_in_lab_images() {
    use std::os::unix::fs::PermissionsExt as _;
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script.find("\nVENC_LAYOUT=\n").unwrap() + 1;
    let end = script
        .find("# tune=KEY=VALUE[,KEY=VALUE...] in the switch file")
        .unwrap();
    let part = &script[start..end];
    assert!(script.contains("\t${VENC_LAYOUT:+--venc-layout \"$VENC_LAYOUT\"} "));

    let dir = std::env::temp_dir().join(format!("recorderd-venc-layout-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (sw, mark) = (dir.join("recorder"), dir.join("dtt-debug-lab"));
    std::fs::write(&mark, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&mark, std::fs::Permissions::from_mode(0o755)).unwrap();
    let none = dir.join("not-a-lab-image");
    let not_one = "is not trust, scan or verify; recorderd's own choice";
    let not_lab = "venc_layout=verify is for lab images; recorderd's own choice";
    let said = "how the NAL units are found in the encoded frames";
    // The switch file, what recorderd gets in a lab image and in another, and what is said.
    let cases = [
        (None, "", "", ["", ""]),
        (Some("venc_read=verify\n"), "", "", ["", ""]),
        (Some("venc_layout=\n"), "", "", ["", ""]),
        (Some("venc_layout=trust\n"), "trust", "trust", [said, said]),
        (
            Some("recorder=recorderd\nvenc_layout = scan \r\n"),
            "scan",
            "scan",
            [said, said],
        ),
        (Some("venc_layout=verify\n"), "verify", "", [said, not_lab]),
        (
            Some("venc_layout=scan\nvenc_layout=verify\n"),
            "verify",
            "",
            [said, not_lab],
        ),
        (Some("venc_layout=Verify\n"), "", "", [not_one, not_one]),
        (Some("venc_layout=1\n"), "", "", [not_one, not_one]),
        (Some("venc_layout=*\n"), "", "", [not_one, not_one]),
        (
            Some("venc_layout=scan;reboot\n"),
            "",
            "",
            [not_one, not_one],
        ),
        (Some("venc_layout=$(reboot)\n"), "", "", [not_one, not_one]),
    ];
    for (text, lab, other, says) in cases {
        let _ = std::fs::remove_file(&sw);
        if let Some(t) = text {
            std::fs::write(&sw, t).unwrap();
        }
        for ((mark, want), says) in [(&mark, lab), (&none, other)].into_iter().zip(says) {
            let prog = format!(
                "SWITCH='{}'; LAB_MARK='{}'\n{part}echo \"=$VENC_LAYOUT\"\n",
                sw.display(),
                mark.display()
            );
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&prog)
                .current_dir(&dir)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let lines: Vec<&str> = stdout.lines().collect();
            assert_eq!(lines.last(), Some(&&*format!("={want}")), "{text:?}");
            assert_eq!(lines.len(), 1 + usize::from(!says.is_empty()), "{lines:?}");
            assert!(lines[0].contains(says), "{text:?}: {lines:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    // The switch file decides, no launcher or service.
    let lab = std::fs::read_to_string(format!("{os}/debug-sdlog/dtt-lab-recorderd")).unwrap();
    let services = std::fs::read_to_string(format!("{os}/recorder-services")).unwrap();
    assert!(!lab.contains("--venc-layout") && !services.contains("--venc-layout"));
}

/// dtt-recorderd takes `tune=` from /data/recorder in every image (recorderd/README.md
/// "Switches for the CPU work") and passes it on as `--tune`: the whole list, or nothing if
/// any of it is not a switch it knows. Which keys and values it takes is compared with
/// recorderd's own list in recorderd/src/tune.rs.
#[test]
fn recorderd_wrapper_takes_the_cpu_switches_whole_or_not_at_all() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let start = script.find("\ntune_ok() {\n").unwrap() + 1;
    // What the owner's camera drove with on 24 Dec 2026.
    let default = "ae=rest,engine_batch_ms=100,mic_idle=1,feed_batch_ms=100";
    let end = script.find("# writer_mb=N in the switch file").unwrap();
    let part = &script[start..end];
    assert!(script.contains(" ${TUNE:+--tune \"$TUNE\"} \\\n"));

    let dir = std::env::temp_dir().join(format!("recorderd-tune-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sw = dir.join("recorder");
    let all = "ae=pace,display_fps=15,display_off_fps=10,engine_batch_ms=100,mic_idle=1,feed_batch_ms=100";
    let line = format!("recorder=recorderd\ntune={all}\nwriteback=paced\n");
    let cases = [
        // Nothing asked: the default.
        (None, default),
        (Some("recorder=recorderd\nae=pace\n"), default),
        (Some("tune=\n"), default),
        // One switch replaces the whole list: all of it off again.
        (Some("tune=ae=off\n"), "ae=off"),
        (Some("tune=ae=pace\n"), "ae=pace"),
        (Some(line.as_str()), all),
        (
            Some("tune = ae = rest, display_fps = 15 \r\n"),
            "ae=rest,display_fps=15",
        ),
        // The last line counts, and an empty one is the default again.
        (Some("tune=ae=pace\ntune=mic_idle=1\n"), "mic_idle=1"),
        (Some("tune=ae=pace\ntune=\n"), default),
        // One wrong item and the list is not passed on.
        (Some("tune=ae=pace,display_fps=60\n"), "bad"),
        (Some("tune=ae=pace,rear_fps=5\n"), "bad"),
        (Some("tune=ae=pace,ae=off\n"), "bad"),
        (Some("tune=pace\n"), "bad"),
        (Some("tune=ae=pace;reboot\n"), "bad"),
        (Some("tune=ae=$(reboot)\n"), "bad"),
        (Some("tune=*\n"), "bad"),
        (Some("tune=ae=pace\ntune=on\n"), "bad"),
    ];
    for (text, want) in cases {
        let _ = std::fs::remove_file(&sw);
        if let Some(t) = text {
            std::fs::write(&sw, t).unwrap();
        }
        let prog = format!(
            "SWITCH='{}'\n{part}echo \"=${{TUNE:+--tune $TUNE}}\"\n",
            sw.display()
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .current_dir(&dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        let (said, got) = match want {
            "bad" => (
                Some(format!(
                    "recorderd: tune= in {} is not a list of known switches; recorderd's own choice",
                    sw.display()
                )),
                "=".to_owned(),
            ),
            list => (
                Some(format!(
                    "recorderd: tune={list}: the switches of the CPU work"
                )),
                format!("=--tune {list}"),
            ),
        };
        let want: Vec<&str> = said.as_deref().into_iter().chain([got.as_str()]).collect();
        assert_eq!(lines, want, "{text:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    // The switch file decides, no launcher or service.
    let lab = std::fs::read_to_string(format!("{os}/debug-sdlog/dtt-lab-recorderd")).unwrap();
    let services = std::fs::read_to_string(format!("{os}/recorder-services")).unwrap();
    assert!(!lab.contains("--tune") && !services.contains("--tune"));
}

/// dtt-recorderd gives group cardv-ctl (camweb) read-only access to the battery chip's NTC,
/// as cardv-wrapper's `--share-ro` does in cardv boots (CAMERA-ISSUES A51); a link is left
/// alone and a missing node is no error.
#[cfg(unix)]
#[test]
fn recorderd_wrapper_shares_the_battery_temperature_read_only() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let script =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/usr/sbin/dtt-recorderd")).unwrap();
    let ntc = "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC";
    let start = script.find("NTC=").unwrap();
    let end = script.find("# /misc (MISC").unwrap();
    assert!(start < script.find("exec \"$BIN\" run").unwrap());
    let part = &script[start..end];
    assert!(part.contains(&format!("NTC={ntc}\n")) && part.contains("NTC_GROUP=cardv-ctl\n"));

    let dir = std::env::temp_dir().join(format!("recorderd-ntc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let node = dir.join("NTC");
    let link = dir.join("link");
    // The test runs unprivileged: share with our own group instead of cardv-ctl.
    let gid = std::fs::metadata(&dir).unwrap().gid();
    let run = |path: &std::path::Path| {
        let prog = part
            .replace(&format!("NTC={ntc}"), &format!("NTC='{}'", path.display()))
            .replace("NTC_GROUP=cardv-ctl", &format!("NTC_GROUP={gid}"));
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let mode = |p: &std::path::Path| std::fs::symlink_metadata(p).unwrap().mode() & 0o777;

    // Missing: nothing happens.
    assert_eq!(run(&node), "");
    // The node (sysfs: 0644 root:root; here 0620 to see group write go).
    std::fs::write(&node, "47\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o620)).unwrap();
    let out = run(&node);
    assert!(out.contains("readable by"), "{out}");
    assert_eq!(mode(&node), 0o640);
    assert_eq!(std::fs::metadata(&node).unwrap().gid(), gid);
    // A link is not followed.
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&node, &link).unwrap();
    assert_eq!(run(&link), "");
    assert_eq!(mode(&node), 0o600);
    let _ = std::fs::remove_dir_all(&dir);
}
