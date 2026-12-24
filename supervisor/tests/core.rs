//! State machine tests with a fake spawner, watchdog and clock.

use dtt_supervisor::config::{Config, ServiceSpec};
use dtt_supervisor::core::{
    After, Exit, Request, Spawner, State, Supervisor, System, Watchdog, slot_from_cmdline,
};

#[derive(Default)]
struct FakeSpawner {
    next_pid: u32,
    spawned: Vec<(String, Vec<String>, u32)>,
    signals: Vec<(u32, i32)>,
    fail: Vec<String>,
}

impl Spawner for FakeSpawner {
    fn spawn(&mut self, spec: &ServiceSpec, exec: &[String]) -> Result<u32, String> {
        if self.fail.contains(&spec.name) {
            return Err("exec failed".into());
        }
        self.next_pid += 1;
        let pid = 100 + self.next_pid;
        self.spawned.push((spec.name.clone(), exec.to_vec(), pid));
        Ok(pid)
    }
    fn signal(&mut self, pid: u32, sig: i32) {
        self.signals.push((pid, sig));
    }
}

#[derive(Default)]
struct FakeWatchdog(Vec<u64>, u64);
impl Watchdog for FakeWatchdog {
    fn pet(&mut self) {
        let t = self.1;
        self.0.push(t);
    }
}

#[derive(Default)]
struct FakeSystem(u32);
impl System for FakeSystem {
    fn reboot(&mut self) {
        self.0 += 1;
    }
}

const CONF: &str = r#"
[supervisor]
socket = "/run/dtt/supervisor.sock"
watchdog = "/dev/watchdog"
watchdog_interval_s = 5
critical_down_reset_s = 300

[[service]]
name = "setup"
exec = ["/bin/setup"]
oneshot = true
restart = "on-failure"

[[service]]
name = "cardv"
exec = ["/usr/bin/cardv-wrapper"]
critical = true
after = ["setup"]
stop_timeout_s = 10

[[service]]
name = "netd"
exec = ["/usr/bin/netd"]
user = "netd"
capabilities = ["CAP_NET_ADMIN", "CAP_NET_RAW"]
critical = true
after = ["setup"]

[[service]]
name = "camweb"
exec = ["/usr/bin/camweb"]
user = "camweb"
after = ["cardv", "netd"]
pkg_override = true
max_failures = 3
backoff_min_ms = 500
backoff_max_ms = 4000
"#;

fn sup() -> (Supervisor, FakeSpawner, FakeWatchdog) {
    (
        Supervisor::new(Config::parse(CONF).unwrap(), "a", 0),
        FakeSpawner::default(),
        FakeWatchdog::default(),
    )
}

fn pid_of(s: &Supervisor, name: &str) -> Option<u32> {
    s.services
        .iter()
        .find(|x| x.spec.name == name)
        .and_then(|x| match x.state {
            State::Running { pid, .. } | State::Stopping { pid, .. } => Some(pid),
            _ => None,
        })
}

fn state(s: &Supervisor, name: &str) -> State {
    s.services
        .iter()
        .find(|x| x.spec.name == name)
        .unwrap()
        .state
}

#[test]
fn starts_in_dependency_order() {
    let (mut s, mut sp, mut wd) = sup();
    s.tick(0, &mut sp, &mut wd);
    assert_eq!(
        sp.spawned.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
        ["setup"]
    );
    // The oneshot finishes: cardv and netd start, then camweb.
    s.on_exit(pid_of(&s, "setup").unwrap(), Exit::Code(0), 100);
    assert_eq!(state(&s, "setup"), State::Done);
    s.tick(100, &mut sp, &mut wd);
    let names: Vec<_> = sp.spawned.iter().map(|x| x.0.as_str()).collect();
    assert_eq!(names, ["setup", "cardv", "netd", "camweb"]);
}

#[test]
fn failed_oneshot_holds_back_its_dependents() {
    let (mut s, mut sp, mut wd) = sup();
    s.tick(0, &mut sp, &mut wd);
    s.on_exit(pid_of(&s, "setup").unwrap(), Exit::Code(1), 10);
    assert!(matches!(state(&s, "setup"), State::Backoff { .. }));
    s.tick(20, &mut sp, &mut wd);
    assert_eq!(sp.spawned.len(), 1, "nothing else starts");
    s.tick(10_000, &mut sp, &mut wd);
    assert_eq!(sp.spawned.len(), 2, "setup retried after backoff");
}

fn running(s: &mut Supervisor, sp: &mut FakeSpawner, wd: &mut FakeWatchdog) {
    s.tick(0, sp, wd);
    s.on_exit(pid_of(s, "setup").unwrap(), Exit::Code(0), 0);
    s.tick(0, sp, wd);
}

#[test]
fn backoff_doubles_resets_after_stable_and_gives_up_for_non_critical() {
    let (mut s, mut sp, mut wd) = sup();
    running(&mut s, &mut sp, &mut wd);
    let mut t = 0;
    let mut waits = vec![];
    for _ in 0..3 {
        s.on_exit(pid_of(&s, "camweb").unwrap(), Exit::Code(1), t);
        match state(&s, "camweb") {
            State::Backoff { until } => {
                waits.push(until - t);
                t = until;
                s.tick(t, &mut sp, &mut wd);
            }
            State::Failed => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(waits, [500, 1000]);
    assert_eq!(state(&s, "camweb"), State::Failed, "max_failures = 3");

    // Running long enough resets the count.
    let (mut s, mut sp, mut wd) = sup();
    running(&mut s, &mut sp, &mut wd);
    s.on_exit(pid_of(&s, "camweb").unwrap(), Exit::Code(1), 0);
    s.tick(500, &mut sp, &mut wd);
    s.on_exit(pid_of(&s, "camweb").unwrap(), Exit::Code(1), 500 + 31_000);
    assert_eq!(s.services[3].failures, 1);
    assert_eq!(
        state(&s, "camweb"),
        State::Backoff {
            until: 500 + 31_000 + 500
        }
    );
}

#[test]
fn critical_services_never_give_up_and_backoff_is_capped() {
    let (mut s, mut sp, mut wd) = sup();
    running(&mut s, &mut sp, &mut wd);
    let mut t = 0;
    for _ in 0..30 {
        s.on_exit(pid_of(&s, "netd").unwrap(), Exit::Signal(11), t);
        let State::Backoff { until } = state(&s, "netd") else {
            panic!()
        };
        assert!(until - t <= 60_000);
        t = until;
        s.tick(t, &mut sp, &mut wd);
    }
    assert!(matches!(state(&s, "netd"), State::Running { .. }));
    assert_eq!(s.services[2].restarts, 30);
}

#[test]
fn spawn_failure_counts_as_failure() {
    let (mut s, mut sp, mut wd) = sup();
    sp.fail.push("setup".into());
    s.tick(0, &mut sp, &mut wd);
    assert!(matches!(state(&s, "setup"), State::Backoff { .. }));
}

#[test]
fn watchdog_is_petted_and_stops_when_a_critical_service_stays_down() {
    let (mut s, mut sp, mut wd) = sup();
    running(&mut s, &mut sp, &mut wd);
    for t in (0..=20_000).step_by(1000) {
        wd.1 = t;
        s.tick(t, &mut sp, &mut wd);
    }
    assert_eq!(wd.0, [0, 5000, 10_000, 15_000, 20_000]);
    // cardv keeps failing to start: after 300 s down, no more pets.
    sp.fail.push("cardv".into());
    s.on_exit(pid_of(&s, "cardv").unwrap(), Exit::Code(1), 20_000);
    let mut t = 20_000;
    while t < 400_000 {
        t += 1000;
        wd.1 = t;
        s.tick(t, &mut sp, &mut wd);
    }
    let last = *wd.0.last().unwrap();
    assert!((320_000..=325_000).contains(&last), "last pet {last}");
    assert!(!s.watchdog_ok(t));
}

#[test]
fn restart_request_stops_then_starts_again() {
    let (mut s, mut sp, mut wd) = sup();
    let mut sys = FakeSystem::default();
    running(&mut s, &mut sp, &mut wd);
    let old = pid_of(&s, "camweb").unwrap();
    assert_eq!(
        s.request(
            r#"{"op":"restart","name":"camweb"}"#,
            1000,
            &mut sp,
            &mut sys
        ),
        After::Reply(r#"{"ok":true}"#.into())
    );
    assert_eq!(sp.signals.last(), Some(&(old, libc::SIGTERM)));
    s.on_exit(old, Exit::Signal(15), 1100);
    s.tick(1100, &mut sp, &mut wd);
    let new = pid_of(&s, "camweb").unwrap();
    assert_ne!(old, new);
    assert_eq!(
        s.services[3].failures, 0,
        "a requested restart is not a failure"
    );
    let st = s.status(1100);
    assert_eq!(st["services"][3]["restarts"], 1);

    // Unknown names and ops.
    let After::Reply(r) = s.request(r#"{"op":"restart","name":"nope"}"#, 0, &mut sp, &mut sys)
    else {
        panic!()
    };
    assert!(r.contains("unknown service"));
    let After::Reply(r) = s.request("garbage", 0, &mut sp, &mut sys) else {
        panic!()
    };
    assert!(r.contains("bad request"));
    s.request(r#"{"op":"reboot"}"#, 0, &mut sp, &mut sys);
    assert_eq!(sys.0, 1);
}

/// A `stop` request with a reason shows in `status` while the service is stopped, with its
/// age; `start` clears it (the screen's "Test running · Recording paused" card reads it).
#[test]
fn stop_request_and_reason_show_in_status_until_started() {
    let (mut s, mut sp, mut wd) = sup();
    let mut sys = FakeSystem::default();
    running(&mut s, &mut sp, &mut wd);
    let pid = pid_of(&s, "camweb").unwrap();
    let long = "x".repeat(200);
    let req = format!(r#"{{"op":"stop","name":"camweb","reason":"bench test\n{long}"}}"#);
    assert_eq!(
        s.request(&req, 1000, &mut sp, &mut sys),
        After::Reply(r#"{"ok":true}"#.into())
    );
    let st = s.status(2000);
    let svc = &st["services"][3];
    assert_eq!(svc["state"], "stopping");
    assert_eq!(svc["stop_request"]["since_s"], 1);
    let reason = svc["stop_request"]["reason"].as_str().unwrap();
    assert!(reason.starts_with("bench testx"), "{reason}");
    assert_eq!(reason.chars().count(), 80);
    s.on_exit(pid, Exit::Signal(15), 2100);
    s.tick(2100, &mut sp, &mut wd);
    let st = s.status(46_000);
    assert_eq!(st["services"][3]["state"], "stopped");
    assert_eq!(st["services"][3]["stop_request"]["since_s"], 45);
    // Without a reason: null. A service that runs never has the field.
    s.request(
        r#"{"op":"start","name":"camweb"}"#,
        46_000,
        &mut sp,
        &mut sys,
    );
    s.tick(46_000, &mut sp, &mut wd);
    assert!(
        s.status(46_000)["services"][3]
            .get("stop_request")
            .is_none()
    );
    let pid = pid_of(&s, "camweb").unwrap();
    s.request(
        r#"{"op":"stop","name":"camweb"}"#,
        50_000,
        &mut sp,
        &mut sys,
    );
    s.on_exit(pid, Exit::Signal(15), 50_100);
    assert!(s.status(51_000)["services"][3]["stop_request"]["reason"].is_null());
}

#[test]
fn shutdown_stops_in_reverse_order_one_at_a_time_and_kills_after_timeout() {
    let (mut s, mut sp, mut wd) = sup();
    let mut sys = FakeSystem::default();
    running(&mut s, &mut sp, &mut wd);
    let (camweb, netd, cardv) = (
        pid_of(&s, "camweb").unwrap(),
        pid_of(&s, "netd").unwrap(),
        pid_of(&s, "cardv").unwrap(),
    );
    assert_eq!(
        s.request(r#"{"op":"shutdown"}"#, 1000, &mut sp, &mut sys),
        After::ReplyWhenStopped
    );
    assert_eq!(sp.signals, [(camweb, libc::SIGTERM)]);
    s.on_exit(camweb, Exit::Code(0), 1200);
    s.tick(1200, &mut sp, &mut wd);
    assert_eq!(sp.signals.last(), Some(&(netd, libc::SIGTERM)));
    s.on_exit(netd, Exit::Code(0), 1300);
    s.tick(1300, &mut sp, &mut wd);
    assert_eq!(sp.signals.last(), Some(&(cardv, libc::SIGTERM)));
    // cardv ignores SIGTERM: killed after its stop_timeout_s (10 s).
    s.tick(5000, &mut sp, &mut wd);
    assert_eq!(sp.signals.len(), 3);
    s.tick(11_300, &mut sp, &mut wd);
    assert_eq!(sp.signals.last(), Some(&(cardv, libc::SIGKILL)));
    assert!(!s.shutdown_complete());
    s.on_exit(cardv, Exit::Signal(9), 11_400);
    s.tick(11_400, &mut sp, &mut wd);
    assert!(s.shutdown_complete());
    // Nothing restarts during shutdown.
    assert_eq!(sp.spawned.len(), 4);
}

#[test]
fn updater_overrides_replace_the_binary_for_the_running_slot_only() {
    let dir = std::env::temp_dir().join(format!("dtt-sup-pkg-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("b/bin")).unwrap();
    std::fs::write(dir.join("b/bin/camweb"), b"x").unwrap();
    let conf = CONF.replace(
        "critical_down_reset_s = 300",
        &format!(
            "critical_down_reset_s = 300\npkg_dir = \"{}\"",
            dir.display()
        ),
    );
    let s = Supervisor::new(Config::parse(&conf).unwrap(), "a", 0);
    assert_eq!(s.exec_for(&s.services[3].spec)[0], "/usr/bin/camweb");
    let s = Supervisor::new(Config::parse(&conf).unwrap(), "b", 0);
    assert_eq!(
        s.exec_for(&s.services[3].spec)[0],
        dir.join("b/bin/camweb").to_str().unwrap()
    );
    // Services without pkg_override never use one.
    std::fs::write(dir.join("b/bin/netd"), b"x").unwrap();
    assert_eq!(s.exec_for(&s.services[2].spec)[0], "/usr/bin/netd");
}

#[test]
fn config_validation() {
    let bad = [
        CONF.replace("\"CAP_NET_RAW\"", "\"CAP_NOPE\""),
        CONF.replace("exec = [\"/usr/bin/netd\"]", "exec = [\"netd\"]"),
        CONF.replace("after = [\"cardv\", \"netd\"]", "after = [\"later\"]"),
        CONF.replace("user = \"netd\"\n", ""), // root with capabilities
        CONF.replace("name = \"camweb\"", "name = \"netd\""),
        CONF.replace(
            "stop_timeout_s = 10",
            "stop_timeout_s = 10\nstop_signal = \"BOGUS\"",
        ),
        CONF.replace("backoff_max_ms = 4000", "backoff_max_ms = 100"),
        CONF.replace(
            "[[service]]\nname = \"setup\"",
            "[[service]]\nname = \"setup\"\nbogus = 1",
        ),
    ];
    for b in bad {
        assert!(Config::parse(&b).is_err(), "{b}");
    }
    // `after` may only name earlier services (no cycles possible).
    let fwd = CONF.replace(
        "after = [\"setup\"]\nstop_timeout_s",
        "after = [\"camweb\"]\nstop_timeout_s",
    );
    assert!(Config::parse(&fwd).is_err());
}

#[test]
fn slot_from_kernel_command_line() {
    assert_eq!(slot_from_cmdline("console=ttyS0 dtt.slot=b panic=5"), "b");
    assert_eq!(slot_from_cmdline("console=ttyS0"), "a");
    assert_eq!(slot_from_cmdline("dtt.slot=../x"), "a");
}

#[test]
fn shipped_phase1_services_file_parses() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/etc/dtt/services.toml"
    ))
    .unwrap();
    let c = Config::parse(&text).unwrap();
    let names: Vec<_> = c.services.iter().map(|s| s.name.as_str()).collect();
    for n in ["cardv", "netd", "camweb", "updater"] {
        assert!(names.contains(&n), "{n}");
    }
    for s in &c.services {
        if ["camweb", "netd", "updater"].contains(&s.name.as_str()) {
            assert!(
                s.user.as_deref().is_some_and(|u| u != "root"),
                "{} must not run as root",
                s.name
            );
        }
    }
    // netd's children (hostapd, wpa_supplicant) parse radio frames from strangers: no access to
    // the control sockets of group dtt-ctl, recorderd's among them.
    let netd = c.services.iter().find(|s| s.name == "netd").unwrap();
    assert!(netd.supplementary_groups.is_empty(), "{netd:?}");
    // Its orphans go with it; nobody else's group is touched, a recorder's least of all.
    for s in &c.services {
        assert_eq!(s.kill_group_on_exit, s.name == "netd", "{}", s.name);
    }
    let users = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/users.table"
    ))
    .unwrap();
    let line = users.lines().find(|l| l.starts_with("netd ")).unwrap();
    assert_eq!(line.split_whitespace().nth(7), Some("-"), "{line}");
    // The log store (supervisor/README.md "Logs"): the card first, only while mounted, then
    // /data with a smaller write budget; camweb's group may read them.
    let log = c.supervisor.log.as_ref().expect("[supervisor.log]");
    assert_eq!(log.group.as_deref(), Some("dtt-ctl"));
    assert_eq!(log.ram_dir.to_str(), Some("/run/dtt/log"));
    let card = &log.stores[0];
    assert_eq!(
        card.mount.as_ref().and_then(|m| m.to_str()),
        Some("/mnt/mmc")
    );
    assert!(card.dir.starts_with("/mnt/mmc/"));
    let data = &log.stores[1];
    assert!(data.dir.starts_with("/data/") && data.mount.is_none());
    assert!(
        data.hour_kb <= 128 && data.flush_s >= 300,
        "NAND write budget"
    );
    assert!(
        card.total_kb <= 8192,
        "cardv refuses a card with too many other files"
    );
}

/// The DTT_LAB_RECORDER=1 lab image (os/board/a800s/recorder-services --lab):
/// recorderd in place of cardv, stockbridge for the Wi-Fi feed only, no rearfix, no switch, and
/// a file the supervisor accepts.
#[test]
fn lab_recorder_services_file_parses() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let mut text =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/etc/dtt/services.toml")).unwrap();
    text += &std::fs::read_to_string(format!("{os}/debug-sdlog/services-lab.toml")).unwrap();
    let dir = std::env::temp_dir().join(format!("lab-recorder-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("services.toml");
    std::fs::write(&input, text).unwrap();
    let out = std::process::Command::new("sh")
        .arg(format!("{os}/recorder-services"))
        .arg("--lab")
        .arg(&input)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let c = Config::parse(&String::from_utf8(out.stdout).unwrap()).unwrap();
    let names: Vec<_> = c.services.iter().map(|s| s.name.as_str()).collect();
    for n in ["recorderd", "ui", "netd", "camweb", "updater", "debug-sshd"] {
        assert!(names.contains(&n), "{n}");
    }
    for n in ["cardv", "rearfix"] {
        assert!(!names.contains(&n), "{n}");
    }
    let rec = c.services.iter().find(|s| s.name == "recorderd").unwrap();
    assert_eq!(rec.oom_score_adj, Some(-1000));
    let sb = c.services.iter().find(|s| s.name == "stockbridge").unwrap();
    assert!(sb.exec.iter().any(|a| a == "--netd-only"));
    let rec = c.services.iter().find(|s| s.name == "recorderd").unwrap();
    assert!(!rec.critical);
    assert!(!rec.reboot_on_exit);
    assert_eq!(rec.exec, ["/bin/sh", "/usr/sbin/dtt-lab-recorderd"]);
    assert!(c.supervisor.recorder.is_none());
    // The log store stays in the recorderd file.
    assert_eq!(c.supervisor.log.as_ref().map(|l| l.stores.len()), Some(2));
    // Restarting recorderd would be a second MI start in the boot (R5).
    assert!(
        c.supervisor
            .control
            .values()
            .flatten()
            .all(|r| !r.contains("cardv") && r != "restart:recorderd")
    );
    let web = c.services.iter().find(|s| s.name == "camweb").unwrap();
    assert_eq!(
        &web.exec[..3],
        ["/usr/bin/camweb", "-recorderd-live", "/tmp/recorderd.sock"]
    );
    let rearfix = c.services.iter().find(|s| s.name == "rearfix");
    assert!(rearfix.is_none_or(|s| !s.exec.iter().any(|a| a == "-recorderd-live")));
    assert!(
        c.services
            .iter()
            .all(|s| !s.after.iter().any(|a| a == "cardv" || a == "stockbridge"))
    );
}

/// Lab image with DTT_LAB_MI_TRACE=1: post-build.sh's sed on the cardv service must match the
/// overlay, and the result must still parse, with the shipping GPS mux kept.
#[test]
fn lab_mi_trace_edits_cardv_and_keeps_the_gps_mux() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let text =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/etc/dtt/services.toml")).unwrap();
    let post = std::fs::read_to_string(format!("{os}/post-build.sh")).unwrap();
    let (from, to) = (
        r#""--", "/bootconfig/bin/cardv","#,
        r#""--", "/bin/sh", "/usr/sbin/dtt-lab-mitrace", "/bootconfig/bin/cardv","#,
    );
    // The same expressions as post-build.sh's (sed escapes only the bracket).
    assert!(post.contains(&from.replace('[', r"\[")), "{from}");
    assert!(post.contains(to), "{to}");
    assert_eq!(text.matches(from).count(), 1, "{from}");
    assert!(
        !post.contains("DTT_LAB_GPS_MUX"),
        "the lab GPS mux switch is gone"
    );
    let out = text.replace(from, to);
    let c = Config::parse(&out).unwrap();
    let cardv = c.services.iter().find(|s| s.name == "cardv").unwrap();
    assert_eq!(
        cardv.exec[..4],
        [
            "/bin/sh",
            "/usr/sbin/dtt-watermark",
            "/usr/bin/cardv-wrapper",
            "--gps-mux"
        ]
    );
    // The tracer starts cardv itself, after the wrapper's bring-up has loaded the SD driver.
    let dashes = cardv.exec.iter().position(|a| a == "--").unwrap();
    assert_eq!(
        cardv.exec[dashes + 1..dashes + 4],
        [
            "/bin/sh",
            "/usr/sbin/dtt-lab-mitrace",
            "/bootconfig/bin/cardv"
        ]
    );
}

/// The images take our kernel modules as they are in the repository (os/README.md "Our kernel
/// modules"): each carries the id of the source it was built from, and post-build.sh compares.
/// No launcher or service loads `dtt_i2c_sleep`, which is for lab images only; `dtt_vstage` is
/// in every image, and dtt-recorderd loads it unless the switch file says otherwise.
#[test]
fn kernel_module_is_built_from_its_source() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let post = std::fs::read_to_string(format!("{os}/post-build.sh")).unwrap();
    for name in ["dtt_i2c_sleep", "dtt_vstage"] {
        module_is_built_from_its_source(os, name);
        assert!(post.contains(&format!("MOD_DIR=$(dirname \"$0\")/modules/{name}\n")));
    }
    assert!(post.contains("dtt_src=$(sh \"$MOD_DIR/source-id\")"));
    for f in [
        "rootfs_overlay/etc/dtt/services.toml",
        "rootfs_overlay/etc/init.d/rcS",
        "rootfs_overlay/usr/sbin/dtt-recorderd",
        "debug-sdlog/services-lab.toml",
        "debug-sdlog/dtt-debug-lab",
        "debug-sdlog/dtt-lab-recorderd",
    ] {
        let text = std::fs::read_to_string(format!("{os}/{f}")).unwrap();
        assert!(
            !text.contains("i2c-sleep") && !text.contains("i2c_sleep"),
            "{f}"
        );
    }
}

fn module_is_built_from_its_source(os: &str, name: &str) {
    let module = format!("{os}/modules/{name}");
    let o = std::process::Command::new("sh")
        .arg(format!("{module}/source-id"))
        .output()
        .unwrap();
    let id = String::from_utf8(o.stdout).unwrap();
    assert_eq!(id.trim().len(), 16, "source-id: {id:?}");
    let ko = std::fs::read(format!("{module}/{name}.ko")).unwrap();
    let has = |s: &str| ko.windows(s.len()).any(|w| w == s.as_bytes());
    assert!(
        has(&format!("dtt_src={}\0", id.trim())),
        "{name}.ko is older than its source: run {module}/build.sh"
    );
    assert!(has(
        "vermagic=4.9.84 SMP preempt mod_unload ARMv7 thumb2 p2v8 \0"
    ));
    assert!(has("license=GPL\0"));
}

/// post-build.sh 4c (every image): runs that section of the script against services.toml as
/// shipped (passes), as a lab image with recorderd makes it (passes: no cardv line), and with
/// each part of Performance changed (fails).
#[test]
fn post_build_checks_the_shipping_performance_lines() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let shipped =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/etc/dtt/services.toml")).unwrap();
    let post = std::fs::read_to_string(format!("{os}/post-build.sh")).unwrap();
    let start = post.find("# 4d.").expect("section 4d");
    let end = post[start..].find("\n# 5.").expect("section 5") + start;
    let dir = std::env::temp_dir().join(format!("post-build-4d-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("t/etc/dtt")).unwrap();
    std::fs::create_dir_all(dir.join("t/usr/bin")).unwrap();
    std::fs::write(dir.join("t/usr/bin/dtt"), "").unwrap();
    std::os::unix::fs::symlink("dtt", dir.join("t/usr/bin/perfd")).unwrap();
    let script = dir.join("4d.sh");
    std::fs::write(
        &script,
        format!(
            "set -eu\nTARGET_DIR=$1\nfail() {{ echo \"post-build: $*\" >&2; exit 1; }}\n{}",
            &post[start..end]
        ),
    )
    .unwrap();
    // `toml` as services.toml, `switch` (if any) as the recorder switch's
    // services-recorderd.toml (post-build 4c makes it).
    let run_with = |toml: &str, switch: Option<&str>| {
        std::fs::write(dir.join("t/etc/dtt/services.toml"), toml).unwrap();
        let sw = dir.join("t/etc/dtt/services-recorderd.toml");
        match switch {
            Some(t) => std::fs::write(&sw, t).unwrap(),
            None => {
                let _ = std::fs::remove_file(&sw);
            }
        }
        let o = std::process::Command::new("sh")
            .arg(&script)
            .arg(dir.join("t"))
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let run = |toml: &str| run_with(toml, None);
    let (ok, err) = run(&shipped);
    assert!(ok, "shipped services.toml refused: {err}");
    // The recorder switch's file (G6): recorderd in place of cardv, perfd's lines unchanged,
    // perfd after recorderd. recorderd serves /tmp/gps.sock itself there.
    let recorder_services = |args: &[&std::path::Path]| {
        let o = std::process::Command::new("sh")
            .arg(format!("{os}/recorder-services"))
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    std::fs::write(dir.join("shipped.toml"), &shipped).unwrap();
    let switch = recorder_services(&[&dir.join("shipped.toml")]);
    let (ok, err) = run_with(&shipped, Some(&switch));
    assert!(ok, "services-recorderd.toml refused: {err}");
    for (from, to, what) in [
        (
            r#"name = "perfd""#,
            r#"name = "perf""#,
            "switch file without perfd",
        ),
        (
            r#", "start:perfd""#,
            "",
            "switch file without the control rule",
        ),
        (
            r#", "-perfd-on-demand""#,
            "",
            "switch file's camweb not on demand",
        ),
    ] {
        assert_eq!(switch.matches(from).count(), 1, "{what}: {from}");
        let (ok, _) = run_with(&shipped, Some(&switch.replacen(from, to, 1)));
        assert!(!ok, "{what}: accepted");
    }
    let perfd_block = &switch[switch.find(r#"name = "perfd""#).unwrap()..];
    let perfd_block = &perfd_block[..perfd_block.find("[[service]]").unwrap_or(perfd_block.len())];
    let (ok, _) = run_with(
        &shipped,
        Some(&switch.replacen(
            perfd_block,
            &perfd_block.replace(r#"after = ["recorderd"]"#, r#"after = ["cardv"]"#),
            1,
        )),
    );
    assert!(!ok, "switch file with perfd after cardv: accepted");
    // A lab image with recorderd in place of cardv.
    let lab = format!(
        "{shipped}{}",
        std::fs::read_to_string(format!("{os}/debug-sdlog/services-lab.toml")).unwrap()
    );
    std::fs::write(dir.join("lab.toml"), &lab).unwrap();
    let rec = std::process::Command::new("sh")
        .arg(format!("{os}/recorder-services"))
        .arg("--lab")
        .arg(dir.join("lab.toml"))
        .output()
        .unwrap();
    assert!(rec.status.success());
    let (ok, err) = run(&String::from_utf8(rec.stdout).unwrap());
    assert!(ok, "lab recorderd services.toml refused: {err}");
    let bad = [
        (r#""--gps-mux", "#, "", "no GPS mux"),
        (
            r#""--gps-mux", "--bringup""#,
            r#""--gps-mux", "--gps-uart", "/dev/ttyS1", "--bringup""#,
            "other mux arguments",
        ),
        (
            "on_demand = true\nmax_failures = 3\n",
            "max_failures = 3\n",
            "perfd at boot",
        ),
        (
            "on_demand = true\nmax_failures = 3\n",
            "on_demand = true\nmax_failures = 3\ncritical = true\n",
            "critical perfd",
        ),
        (r#""--sidecars", "off", "#, "", "sidecars on"),
        (r#", "-perfd-on-demand""#, "", "camweb not on demand"),
        (r#", "start:perfd""#, "", "no control rule"),
        (r#"name = "perfd""#, r#"name = "perf""#, "no perfd service"),
    ];
    for (from, to, what) in bad {
        assert_eq!(shipped.matches(from).count(), 1, "{what}: {from}");
        let (ok, _) = run(&shipped.replacen(from, to, 1));
        assert!(!ok, "{what}: accepted");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn control_rules_limit_unprivileged_callers() {
    let cfg = Config::parse(
        r#"
[supervisor]
socket = "/run/x.sock"
[supervisor.control]
camweb = ["reboot", "restart:cardv"]
updater = ["restart"]

[[service]]
name = "cardv"
exec = ["/bin/cardv"]
[[service]]
name = "camweb"
exec = ["/bin/camweb"]
"#,
    )
    .unwrap();
    let sup = Supervisor::new(cfg, "a", 0);
    let req = |op: &str, name: Option<&str>| Request {
        op: op.into(),
        name: name.map(Into::into),
        reason: None,
    };
    assert!(sup.permitted("netd", &req("status", None)));
    assert!(!sup.permitted("netd", &req("restart", Some("cardv"))));
    assert!(sup.permitted("camweb", &req("restart", Some("cardv"))));
    assert!(!sup.permitted("camweb", &req("stop", Some("cardv"))));
    assert!(!sup.permitted("camweb", &req("restart", Some("camweb"))));
    assert!(sup.permitted("camweb", &req("reboot", None)));
    assert!(!sup.permitted("camweb", &req("shutdown", None)));
    assert!(sup.permitted("updater", &req("restart", Some("camweb"))));
    assert!(!sup.permitted("updater", &req("reboot", None)));
    assert!(!sup.permitted("?", &req("stop", Some("cardv"))));

    // Unprivileged callers are refused before anything happens.
    let mut sup = sup;
    let (mut sp, mut sys) = (FakeSpawner::default(), FakeSystem(0));
    match sup.request_as(Some("netd"), r#"{"op":"reboot"}"#, 0, &mut sp, &mut sys) {
        After::Reply(r) => assert!(r.contains("not permitted"), "{r}"),
        _ => panic!("expected a reply"),
    }
    assert_eq!(sys.0, 0);

    for bad in [
        "[supervisor.control]\nx = [\"format\"]",
        "[supervisor.control]\nx = [\"restart:nope\"]",
        "[supervisor.control]\nx = [\"reboot:cardv\"]",
    ] {
        let text = format!(
            "[supervisor]\nsocket = \"/s\"\n{bad}\n[[service]]\nname = \"cardv\"\nexec = [\"/bin/cardv\"]\n"
        );
        assert!(Config::parse(&text).is_err(), "{bad}");
    }
}

// ---------------------------------------------------------------------------
// Boot tiers: first-start gates (`wait_for_file`, `wait_for_timeout_s`,
// `start_delay_s`) and on-demand services (`on_demand`, `boot_if_file`).

const TIERS: &str = r#"
[supervisor]
socket = "/run/dtt/supervisor.sock"
watchdog = "/dev/watchdog"
watchdog_interval_s = 5
critical_down_reset_s = 300

[[service]]
name = "cardv"
exec = ["/usr/bin/cardv-wrapper"]
critical = true

[[service]]
name = "wifi-driver"
exec = ["/bin/sh", "/usr/sbin/dtt-wifi-driver"]
oneshot = true
restart = "on-failure"
max_failures = 2
wait_for_file = "/tmp/cardv_rec"
wait_for_timeout_s = 20
start_delay_s = 2

[[service]]
name = "netd"
exec = ["/usr/bin/netd"]
critical = true
after = ["wifi-driver"]

[[service]]
name = "camweb"
exec = ["/usr/bin/camweb"]
critical = true
after = ["cardv"]
wait_for_file = "/tmp/cardv_rec"
wait_for_timeout_s = 20
start_delay_s = 2

[[service]]
name = "rearfix"
exec = ["/usr/bin/camweb", "rearfix", "--once"]
oneshot = true
restart = "never"
after = ["cardv"]
wait_for_file = "/tmp/cardv_rec"
start_delay_s = 120

[[service]]
name = "updater"
exec = ["/usr/bin/dtt-updater", "serve"]
restart = "on-failure"
after = ["camweb"]
on_demand = true
boot_if_file = "/data/updater/pending"
wait_for_file = "/tmp/cardv_rec"
wait_for_timeout_s = 20
start_delay_s = 2
"#;

type Files = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

fn tiers(files: &[&str]) -> (Supervisor, FakeSpawner, FakeWatchdog, Files) {
    let f: Files = std::rc::Rc::new(std::cell::RefCell::new(
        files.iter().map(|s| s.to_string()).collect(),
    ));
    let probe = f.clone();
    let s = Supervisor::with_probe(
        Config::parse(TIERS).unwrap(),
        "a",
        0,
        Box::new(move |p| probe.borrow().iter().any(|x| p == std::path::Path::new(x))),
    );
    (s, FakeSpawner::default(), FakeWatchdog::default(), f)
}

fn spawned(sp: &FakeSpawner) -> Vec<&str> {
    sp.spawned.iter().map(|x| x.0.as_str()).collect()
}

fn status_of(s: &Supervisor, now: u64, name: &str) -> serde_json::Value {
    s.status(now)["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == name)
        .unwrap()
        .clone()
}

#[test]
fn delayed_services_wait_for_the_recording_file_then_the_delay() {
    let (mut s, mut sp, mut wd, files) = tiers(&[]);
    let next = s.tick(0, &mut sp, &mut wd);
    // Recording first, nothing else: Wi-Fi and camweb wait, the updater is on demand.
    assert_eq!(spawned(&sp), ["cardv"]);
    assert!(next <= 200, "the gate polls its file: next {next}");
    assert_eq!(status_of(&s, 0, "camweb")["waiting_for"], "/tmp/cardv_rec");
    assert_eq!(status_of(&s, 0, "updater")["state"], "stopped");
    assert_eq!(status_of(&s, 0, "updater")["on_demand"], true);

    s.tick(5000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv"]);

    // cardv records at 6 s: the delay (2 s) starts.
    files.borrow_mut().push("/tmp/cardv_rec".into());
    let next = s.tick(6000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv"]);
    assert_eq!(next, 8000);
    assert!(status_of(&s, 6000, "camweb").get("waiting_for").is_none());
    s.tick(7999, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv"]);
    s.tick(8000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv", "wifi-driver", "camweb"]);

    // netd follows the driver at once (no gate of its own).
    let drv = pid_of(&s, "wifi-driver").unwrap();
    s.on_exit(drv, Exit::Code(0), 11_000);
    s.tick(11_000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv", "wifi-driver", "camweb", "netd"]);

    // rearfix: once, 120 s after recording was confirmed.
    s.tick(125_999, &mut sp, &mut wd);
    assert!(!spawned(&sp).contains(&"rearfix"));
    s.tick(126_000, &mut sp, &mut wd);
    assert!(spawned(&sp).contains(&"rearfix"));
    s.on_exit(pid_of(&s, "rearfix").unwrap(), Exit::Code(0), 130_000);
    assert_eq!(state(&s, "rearfix"), State::Done);
    s.tick(400_000, &mut sp, &mut wd);
    assert_eq!(
        spawned(&sp).iter().filter(|n| **n == "rearfix").count(),
        1,
        "once per boot"
    );
    assert!(!spawned(&sp).contains(&"updater"), "never asked for");
}

#[test]
fn restarts_do_not_wait_for_the_gate_again() {
    let (mut s, mut sp, mut wd, files) = tiers(&["/tmp/cardv_rec"]);
    s.tick(0, &mut sp, &mut wd);
    s.tick(2000, &mut sp, &mut wd);
    assert!(spawned(&sp).contains(&"camweb"));
    // cardv stops writing the file later (a full card): camweb's restart is not held back.
    files.borrow_mut().clear();
    s.on_exit(pid_of(&s, "camweb").unwrap(), Exit::Code(1), 50_000);
    s.tick(50_500, &mut sp, &mut wd);
    assert_eq!(spawned(&sp).iter().filter(|n| **n == "camweb").count(), 2);
}

#[test]
fn without_the_file_the_gate_times_out_and_starts_anyway() {
    // No SD card: cardv never writes /tmp/cardv_rec. Wi-Fi still comes up, so the phone can
    // see why, 20 s after the supervisor started plus the delay.
    let (mut s, mut sp, mut wd, _) = tiers(&[]);
    let mut next = s.tick(0, &mut sp, &mut wd);
    let mut t = 0;
    while !spawned(&sp).contains(&"camweb") {
        assert!(next > t && next - t <= 200, "polls: {t} -> {next}");
        t = next;
        next = s.tick(t, &mut sp, &mut wd);
    }
    assert_eq!(t, 22_000);
    assert_eq!(spawned(&sp), ["cardv", "wifi-driver", "camweb"]);
}

#[test]
fn a_gated_or_on_demand_service_is_not_down_for_the_watchdog() {
    // A critical service waiting for its gate, or for a dependency that gave up, never stops
    // the watchdog: resetting the board would cut the recording for the sake of Wi-Fi.
    let text = TIERS.replace(
        "wait_for_timeout_s = 20\nstart_delay_s = 2\n\n[[service]]\nname = \"rearfix\"",
        "start_delay_s = 2\n\n[[service]]\nname = \"rearfix\"",
    );
    let mut s = Supervisor::with_probe(Config::parse(&text).unwrap(), "a", 0, Box::new(|_| false));
    let (mut sp, mut wd) = (FakeSpawner::default(), FakeWatchdog::default());
    sp.fail.push("wifi-driver".into()); // driver missing: netd can never start
    let mut t = 0;
    while t <= 1_000_000 {
        wd.1 = t;
        s.tick(t, &mut sp, &mut wd);
        t += 1000;
    }
    assert_eq!(state(&s, "wifi-driver"), State::Failed);
    assert_eq!(state(&s, "netd"), State::Waiting);
    assert_eq!(state(&s, "camweb"), State::Waiting, "no file, no timeout");
    assert!(s.watchdog_ok(t));
    assert!(*wd.0.last().unwrap() >= 995_000, "still petting");
}

#[test]
fn a_critical_service_that_cannot_start_once_due_still_resets_the_board() {
    let (mut s, mut sp, mut wd, _) = tiers(&["/tmp/cardv_rec"]);
    sp.fail.push("camweb".into());
    let mut t = 0;
    while t <= 400_000 {
        wd.1 = t;
        s.tick(t, &mut sp, &mut wd);
        t += 1000;
    }
    // Due at 2 s (the delay), down from then: no pets after 2 s + 300 s.
    let last = *wd.0.last().unwrap();
    assert!((300_000..=305_000).contains(&last), "last pet {last}");
    assert!(!s.watchdog_ok(t));
}

#[test]
fn an_explicit_start_skips_the_gate() {
    let (mut s, mut sp, mut wd, _) = tiers(&[]);
    let mut sys = FakeSystem::default();
    s.tick(0, &mut sp, &mut wd);
    assert_eq!(
        s.request(r#"{"op":"start","name":"camweb"}"#, 100, &mut sp, &mut sys),
        After::Reply(r#"{"ok":true}"#.into())
    );
    s.tick(100, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv", "camweb"]);
}

#[test]
fn on_demand_services_start_only_when_asked_and_may_exit_when_idle() {
    let (mut s, mut sp, mut wd, _) = tiers(&["/tmp/cardv_rec"]);
    let mut sys = FakeSystem::default();
    for t in (0..=60_000).step_by(1000) {
        s.tick(t, &mut sp, &mut wd);
    }
    assert!(!spawned(&sp).contains(&"updater"));
    // camweb (a permitted caller in the shipped file) asks for it.
    s.request(
        r#"{"op":"start","name":"updater"}"#,
        60_000,
        &mut sp,
        &mut sys,
    );
    s.tick(60_000, &mut sp, &mut wd);
    assert!(spawned(&sp).contains(&"updater"));
    // Idle exit (status 0, restart on-failure): stopped, not restarted, not a failure.
    s.on_exit(pid_of(&s, "updater").unwrap(), Exit::Code(0), 200_000);
    assert_eq!(state(&s, "updater"), State::Stopped);
    s.tick(300_000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp).iter().filter(|n| **n == "updater").count(), 1);
    // Asked again later: starts again.
    s.request(
        r#"{"op":"start","name":"updater"}"#,
        400_000,
        &mut sp,
        &mut sys,
    );
    s.tick(400_000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp).iter().filter(|n| **n == "updater").count(), 2);
}

/// An add-on (`pkg_override`, no program in the image) that is not installed: the asker hears it,
/// and nothing counts as a failure or keeps being tried.
#[test]
fn an_add_on_that_is_not_installed_says_so() {
    let dir = std::env::temp_dir().join(format!("dtt-sup-addon-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("a/bin")).unwrap();
    let conf = CONF.replace(
        "critical_down_reset_s = 300",
        &format!(
            "critical_down_reset_s = 300\npkg_dir = \"{}\"",
            dir.display()
        ),
    ) + "\n[[service]]\nname = \"navd\"\nexec = [\"/usr/bin/navd\"]\non_demand = true\npkg_override = true\n";
    let mut s = Supervisor::new(Config::parse(&conf).unwrap(), "a", 0);
    let (mut sp, mut sys) = (FakeSpawner::default(), FakeSystem::default());
    let mut start = |s: &mut Supervisor| {
        let r = s.request(r#"{"op":"start","name":"navd"}"#, 0, &mut sp, &mut sys);
        format!("{r:?}")
    };
    assert!(start(&mut s).contains("not installed"));
    assert_eq!(state(&s, "navd"), State::Stopped);
    std::fs::write(dir.join("a/bin/navd"), b"x").unwrap();
    assert!(!start(&mut s).contains("not installed"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn boot_if_file_starts_an_on_demand_service_at_boot() {
    // A slot install waits for its trial boot: the updater must run to confirm it.
    let (mut s, mut sp, mut wd, _) = tiers(&["/tmp/cardv_rec", "/data/updater/pending"]);
    s.tick(0, &mut sp, &mut wd);
    s.tick(2000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv", "wifi-driver", "camweb"]);
    // Ordered after camweb, then its own 2 s gate delay (a quiet start, like the rest).
    s.tick(3999, &mut sp, &mut wd);
    assert_eq!(count(&sp, "updater"), 0);
    s.tick(4000, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv", "wifi-driver", "camweb", "updater"]);
}

#[test]
fn boot_tier_config_validation() {
    let bad = [
        // a timeout without a file
        TIERS.replace(
            "name = \"netd\"\nexec = [\"/usr/bin/netd\"]",
            "name = \"netd\"\nexec = [\"/usr/bin/netd\"]\nwait_for_timeout_s = 5",
        ),
        // relative paths
        TIERS.replace(
            "wait_for_file = \"/tmp/cardv_rec\"\nstart_delay_s = 120",
            "wait_for_file = \"cardv_rec\"\nstart_delay_s = 120",
        ),
        TIERS.replace(
            "boot_if_file = \"/data/updater/pending\"",
            "boot_if_file = \"pending\"",
        ),
        // boot_if_file without on_demand
        TIERS.replace("on_demand = true\n", ""),
        // on_demand with a gate but no boot_if_file (an explicit start means now), or critical
        TIERS.replace(
            "on_demand = true\nboot_if_file = \"/data/updater/pending\"\n",
            "on_demand = true\nstart_delay_s = 3\n",
        ),
        // requires: unknown, later, or on-demand services
        TIERS.replace("after = [\"wifi-driver\"]", "requires = [\"nope\"]"),
        TIERS.replace("after = [\"wifi-driver\"]", "requires = [\"camweb\"]"),
        format!(
            "{TIERS}\n[[service]]\nname = \"x\"\nexec = [\"/bin/x\"]\nrequires = [\"updater\"]\n"
        ),
        TIERS.replace("on_demand = true\n", "on_demand = true\ncritical = true\n"),
        // a service that depends on an on-demand one could never start at boot
        format!("{TIERS}\n[[service]]\nname = \"x\"\nexec = [\"/bin/x\"]\nafter = [\"updater\"]\n"),
    ];
    for b in bad {
        assert!(Config::parse(&b).is_err(), "{b}");
    }
}

#[test]
fn shipped_boot_tiers() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/etc/dtt/services.toml"
    ))
    .unwrap();
    let c = Config::parse(&text).unwrap();
    let svc = |n: &str| c.services.iter().find(|s| s.name == n).unwrap();
    // Always at boot, waiting for nothing: power, recorder.
    for n in ["powerd", "cardv"] {
        let s = svc(n);
        assert!(
            s.after.is_empty() && s.wait_for_file.is_none() && s.start_delay_s == 0 && !s.on_demand,
            "{n} must start at once"
        );
    }
    // Recording never waits on Wi-Fi: nothing cardv needs comes after the Wi-Fi tier.
    // Wi-Fi and camweb: first start gated on the recording file, with a timeout.
    for n in ["wifi-driver", "camweb"] {
        let s = svc(n);
        assert_eq!(
            s.wait_for_file.as_deref(),
            Some(std::path::Path::new("/tmp/cardv_rec")),
            "{n}"
        );
        assert!(
            s.wait_for_timeout_s > 0 && s.wait_for_timeout_s <= 30,
            "{n}"
        );
        assert!(s.start_delay_s <= 5, "{n}: keep the phone's wait short");
    }
    assert_eq!(svc("netd").after, ["wifi-driver"]);
    // On demand: the updater (at boot only for a pending trial), rearfix once per boot.
    let u = svc("updater");
    assert!(u.on_demand && u.boot_if_file.is_some());
    assert!(u.exec.iter().any(|a| a == "--idle-exit-s"));
    let r = svc("rearfix");
    assert!(r.oneshot && r.exec.iter().any(|a| a == "--once"));
    assert!(r.wait_for_file.is_some() && r.start_delay_s >= 60);
    // Hard dependencies only where they are real: stockbridge reads cardv's files. Phone
    // access, Wi-Fi, the updater and the screen never require cardv to be running.
    for svc_ in &c.services {
        let want: &[&str] = if svc_.name == "stockbridge" {
            &["cardv"]
        } else {
            &[]
        };
        assert_eq!(svc_.requires, want, "{}: requires", svc_.name);
    }
    assert!(
        u.wait_for_file.is_some() && u.wait_for_timeout_s > 0,
        "trial boot start gated"
    );
    // perfd (Performance) on demand: never at boot, never critical (it must not reset the
    // board), exits when idle and then stays stopped until camweb asks again; no sidecars
    // (they would need it always on).
    let p = svc("perfd");
    assert!(p.on_demand && p.boot_if_file.is_none() && !p.critical);
    assert_eq!(p.restart, dtt_supervisor::config::Restart::OnFailure);
    assert!(p.exec.windows(2).any(|w| w == ["--idle-exit-s", "120"]));
    assert!(p.exec.windows(2).any(|w| w == ["--sidecars", "off"]));
    assert!(
        p.exec
            .windows(2)
            .any(|w| w == ["--socket", "/tmp/perfd.sock"])
    );
    let cw = svc("camweb");
    assert!(
        cw.exec
            .windows(2)
            .any(|w| w == ["-perfd-socket", "/tmp/perfd.sock"])
    );
    assert!(cw.exec.iter().any(|a| a == "-perfd-on-demand"));
    // Updates (API.md §11) through the updater's socket, started on demand.
    assert!(
        cw.exec
            .windows(2)
            .any(|w| w == ["-updater-socket", "/run/dtt/updater.sock"])
    );
    assert!(cw.exec.iter().any(|a| a == "-updater-on-demand"));
    // The GPS mux is cardv-wrapper's, set up before cardv starts.
    let cv = svc("cardv");
    let dashes = cv.exec.iter().position(|a| a == "--").unwrap();
    assert!(cv.exec[..dashes].iter().any(|a| a == "--gps-mux"));
    // camweb may start the updater and perfd; nothing new may touch cardv (R4).
    let rules = &c.supervisor.control;
    assert!(rules["camweb"].iter().any(|r| r == "start:updater"));
    assert!(rules["camweb"].iter().any(|r| r == "start:perfd"));
    assert!(
        !rules["updater"]
            .iter()
            .any(|r| r.ends_with(":cardv") || r == "restart")
    );
}

// ---------------------------------------------------------------------------
// `after` is first-start ordering; `requires` is a hard dependency. Phone access and
// updates are the recovery path when the recorder is down, so neither waits on cardv's
// state once their first start is behind them.

/// Stops `name` through the control socket (as root), and checks the reply.
fn stop_svc(s: &mut Supervisor, sp: &mut FakeSpawner, name: &str, now: u64) {
    let mut sys = FakeSystem::default();
    let req = format!(r#"{{"op":"stop","name":"{name}"}}"#);
    assert_eq!(
        s.request(&req, now, sp, &mut sys),
        After::Reply(r#"{"ok":true}"#.into())
    );
}

fn count(sp: &FakeSpawner, name: &str) -> usize {
    sp.spawned.iter().filter(|x| x.0 == name).count()
}

#[test]
fn camweb_starts_and_restarts_with_cardv_stopped() {
    // cardv stopped before camweb's first start (the emulator's third boot): camweb still
    // starts, on the 20 s fallback, and comes back after an exit while cardv stays stopped.
    let (mut s, mut sp, mut wd, _) = tiers(&[]);
    s.tick(0, &mut sp, &mut wd);
    let cardv = pid_of(&s, "cardv").unwrap();
    stop_svc(&mut s, &mut sp, "cardv", 1000);
    s.on_exit(cardv, Exit::Signal(15), 1500);
    assert_eq!(state(&s, "cardv"), State::Stopped);
    let mut t = 1500;
    while t <= 22_000 {
        s.tick(t, &mut sp, &mut wd);
        t += 100;
    }
    assert_eq!(state(&s, "camweb").name(), "running");
    s.on_exit(pid_of(&s, "camweb").unwrap(), Exit::Code(1), 30_000);
    s.tick(30_500, &mut sp, &mut wd);
    assert_eq!(count(&sp, "camweb"), 2, "restarted without cardv");
    // A restart request works too.
    let mut sys = FakeSystem::default();
    s.request(
        r#"{"op":"restart","name":"camweb"}"#,
        40_000,
        &mut sp,
        &mut sys,
    );
    s.on_exit(pid_of(&s, "camweb").unwrap(), Exit::Signal(15), 40_100);
    s.tick(40_100, &mut sp, &mut wd);
    assert_eq!(count(&sp, "camweb"), 3);
    // Nothing of this restarts cardv (R4).
    s.tick(400_000, &mut sp, &mut wd);
    assert_eq!(count(&sp, "cardv"), 1);
    assert_eq!(state(&s, "cardv"), State::Stopped);
}

#[test]
fn a_recorder_that_never_starts_does_not_hold_back_phone_access() {
    // cardv cannot even be spawned: camweb's `after` wait ends with its gate's timeout.
    let (mut s, mut sp, mut wd, _) = tiers(&[]);
    sp.fail.push("cardv".into());
    let mut next = s.tick(0, &mut sp, &mut wd);
    let st = status_of(&s, 0, "camweb");
    assert_eq!(st["waiting_on"], serde_json::json!(["cardv"]));
    assert!(
        st.get("waiting_for").is_none(),
        "waits on cardv, not the file: {st}"
    );
    let mut t = 0;
    while count(&sp, "camweb") == 0 {
        assert!(t < 30_000, "camweb never started");
        t = next;
        next = s.tick(t, &mut sp, &mut wd);
    }
    assert_eq!(t, 22_000, "20 s timeout, then the 2 s delay");
    assert_eq!(count(&sp, "cardv"), 0);
}

#[test]
fn the_updater_starts_with_cardv_stopped() {
    // Asked for explicitly: no ordering, no gate; cardv stopped and camweb never up.
    let (mut s, mut sp, mut wd, _) = tiers(&[]);
    let mut sys = FakeSystem::default();
    s.tick(0, &mut sp, &mut wd);
    let cardv = pid_of(&s, "cardv").unwrap();
    stop_svc(&mut s, &mut sp, "cardv", 500);
    s.on_exit(cardv, Exit::Signal(15), 600);
    assert_eq!(count(&sp, "camweb"), 0);
    s.request(
        r#"{"op":"start","name":"updater"}"#,
        1000,
        &mut sp,
        &mut sys,
    );
    s.tick(1000, &mut sp, &mut wd);
    assert_eq!(state(&s, "updater").name(), "running");
    assert_eq!(count(&sp, "cardv"), 1, "cardv is not started again");
}

#[test]
fn a_pending_trial_starts_the_updater_even_if_camweb_never_comes_up() {
    // boot_if_file start: ordering after camweb and the recording gate, both ending at 20 s,
    // so the updater can still confirm or roll back the trial.
    let (mut s, mut sp, mut wd, _) = tiers(&["/data/updater/pending"]);
    sp.fail.push("camweb".into());
    let mut t = 0;
    while t <= 30_000 {
        s.tick(t, &mut sp, &mut wd);
        t += 100;
    }
    assert_eq!(state(&s, "updater").name(), "running");
}

const REQUIRES: &str = r#"
[supervisor]
socket = "/run/dtt/supervisor.sock"

[[service]]
name = "cardv"
exec = ["/usr/bin/cardv-wrapper"]
critical = true

[[service]]
name = "stockbridge"
exec = ["/usr/bin/shell", "stockbridge"]
requires = ["cardv"]
"#;

#[test]
fn requires_holds_starts_and_restarts_until_the_dependency_runs() {
    let mut s = Supervisor::new(Config::parse(REQUIRES).unwrap(), "a", 0);
    let (mut sp, mut wd) = (FakeSpawner::default(), FakeWatchdog::default());
    let mut sys = FakeSystem::default();
    s.tick(0, &mut sp, &mut wd);
    assert_eq!(spawned(&sp), ["cardv", "stockbridge"]);
    // cardv stops; stockbridge exits: it is not restarted while cardv is down.
    let cardv = pid_of(&s, "cardv").unwrap();
    stop_svc(&mut s, &mut sp, "cardv", 1000);
    s.on_exit(cardv, Exit::Signal(15), 1100);
    s.on_exit(pid_of(&s, "stockbridge").unwrap(), Exit::Code(1), 1200);
    // Its backoff ends at 1,700 ms; from then on it waits for cardv, not for the clock.
    let (mut t, mut ticks) = (1200, 0);
    while t < 60_000 {
        t = s.tick(t, &mut sp, &mut wd);
        ticks += 1;
    }
    assert!(ticks <= 3, "{ticks} ticks in 60 s");
    s.tick(60_000, &mut sp, &mut wd);
    assert_eq!(count(&sp, "stockbridge"), 1);
    assert_eq!(
        status_of(&s, 60_000, "stockbridge")["waiting_on"],
        serde_json::json!(["cardv"])
    );
    // Even an explicit start waits for a requirement.
    s.request(
        r#"{"op":"start","name":"stockbridge"}"#,
        61_000,
        &mut sp,
        &mut sys,
    );
    s.tick(61_000, &mut sp, &mut wd);
    assert_eq!(count(&sp, "stockbridge"), 1);
    // cardv back (root's start): stockbridge follows.
    s.request(
        r#"{"op":"start","name":"cardv"}"#,
        62_000,
        &mut sp,
        &mut sys,
    );
    s.tick(62_000, &mut sp, &mut wd);
    assert_eq!(count(&sp, "stockbridge"), 2);
}

#[test]
fn status_names_the_dependency_not_the_file() {
    // netd waits on wifi-driver, which waits for the recording file.
    let (mut s, mut sp, mut wd, _) = tiers(&[]);
    s.tick(0, &mut sp, &mut wd);
    let netd = status_of(&s, 0, "netd");
    assert_eq!(netd["waiting_on"], serde_json::json!(["wifi-driver"]));
    assert!(netd.get("waiting_for").is_none());
    let drv = status_of(&s, 0, "wifi-driver");
    assert_eq!(drv["waiting_for"], "/tmp/cardv_rec");
    assert!(drv.get("waiting_on").is_none());
}

/// speedcamd (speedcam/README.md) in the shipped file and in the recorder switch's: its own
/// user with no capabilities, not critical, cardv's FIFO in cardv boots and recorderd's audio
/// socket in switch boots; never a bench run (`--sim-track`, `--volume-min`) from a service.
/// The user exists in users.table with exactly the groups the service names.
#[test]
fn speedcamd_runs_unprivileged_in_both_boot_types() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let shipped = format!("{os}/rootfs_overlay/etc/dtt/services.toml");
    let text = std::fs::read_to_string(&shipped).unwrap();
    let switch = std::process::Command::new("sh")
        .arg(format!("{os}/recorder-services"))
        .arg(&shipped)
        .output()
        .unwrap();
    assert!(switch.status.success());
    let switch = String::from_utf8(switch.stdout).unwrap();
    let groups = ["gps", "cardv-ctl", "dtt-audio", "dtt-nav"];
    for (file, args, after) in [
        (&text, &["run"][..], "cardv"),
        (&switch, &["run", "--audio", "recorderd"][..], "recorderd"),
    ] {
        let c = Config::parse(file).unwrap();
        let s = c.services.iter().find(|s| s.name == "speedcamd").unwrap();
        assert_eq!(s.exec[0], "/usr/bin/speedcamd");
        assert_eq!(&s.exec[1..], args);
        assert!(
            !s.exec
                .iter()
                .any(|a| a == "--sim-track" || a == "--volume-min")
        );
        assert_eq!(s.user.as_deref(), Some("speedcam"));
        assert_eq!(s.supplementary_groups, groups);
        assert!(s.capabilities.is_empty());
        assert!(!s.critical);
        assert_eq!(s.after, [after]);
    }
    let users = std::fs::read_to_string(format!("{os}/users.table")).unwrap();
    let line = users
        .lines()
        .find(|l| l.split_whitespace().next() == Some("speedcam"))
        .expect("speedcam in users.table");
    let f: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(f[7].split(',').collect::<Vec<_>>(), groups, "{line}");
    let rcs = std::fs::read_to_string(format!("{os}/rootfs_overlay/etc/init.d/rcS")).unwrap();
    assert!(
        rcs.contains("chown -R camweb:speedcam /data/speedcams && step chmod 2750 /data/speedcams")
    );
}

/// dtt-watermark (root) with files camweb left in place of its settings: cardv still starts, with
/// the default watermark and UTC. The good files still count.
#[test]
fn cardv_start_does_not_wait_for_planted_files() {
    let script = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/usr/sbin/dtt-watermark"
    ))
    .unwrap();
    let d = std::env::temp_dir().join(format!("dtt-wm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("data")).unwrap();
    let script = script
        .replace("/data/camweb", d.join("data").to_str().unwrap())
        .replace("/run/dtt", d.join("run").to_str().unwrap());
    let (mark, zone) = (d.join("data/watermark"), d.join("data/utc_offset_s"));
    let run = || {
        use std::io::Read;
        let mut c = std::process::Command::new("sh")
            .args(["-c", &script, "sh", "sh", "-c", "echo \"$TZ\""])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        for _ in 0..100 {
            if c.try_wait().unwrap().is_some() {
                let mut tz = String::new();
                c.stdout.take().unwrap().read_to_string(&mut tz).unwrap();
                let set = std::fs::read_link(d.join("run/watermark")).unwrap();
                return (tz.trim().to_string(), set.ends_with("off"));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        c.kill().unwrap();
        let _ = c.wait();
        panic!("dtt-watermark waits");
    };
    std::fs::write(&mark, "off\n").unwrap();
    std::fs::write(&zone, "19800\n").unwrap();
    assert_eq!(run(), ("DTT-5:30".into(), true));
    for f in [&mark, &zone] {
        std::fs::rename(f, f.with_extension("real")).unwrap();
        std::os::unix::fs::symlink(f.with_extension("real"), f).unwrap();
    }
    assert_eq!(run(), ("DTT0".into(), false), "links");
    for f in [&mark, &zone] {
        std::fs::remove_file(f).unwrap();
        let made = std::process::Command::new("mkfifo").arg(f).status();
        assert!(made.unwrap().success());
    }
    assert_eq!(run(), ("DTT0".into(), false), "FIFOs");
    std::fs::remove_dir_all(&d).unwrap();
}

// ---------------------------------------------------------------------------
// `restart_on_kernel`: the Wi-Fi driver is loaded again when the kernel says it died.

/// What the driver said when it died (owner's camera, 23 Dec 2026, CAMERA-ISSUES A61).
const DIED: &str = "SSV6XXX_SDIO mmc1:0001:1: sdio burst-read reg write address failed (-110)";

/// The shipped services with the Wi-Fi driver loaded at 10 s and netd up.
fn wifi_up() -> (Supervisor, FakeSpawner, FakeWatchdog) {
    let text = TIERS
        .replace(
            "critical_down_reset_s = 300\n",
            "critical_down_reset_s = 300\n[supervisor.log]\nram_dir = \"/run/dtt/log\"\nkmsg = true\n",
        )
        .replace(
            "max_failures = 2\n",
            "restart_on_kernel = { all = [\"SSV6XXX_SDIO\", \" failed (-\"], count = 2, within_s = 60, arg = \"reload\" }\n",
        );
    let mut s = Supervisor::with_probe(Config::parse(&text).unwrap(), "a", 0, Box::new(|_| true));
    let (mut sp, mut wd) = (FakeSpawner::default(), FakeWatchdog::default());
    s.tick(0, &mut sp, &mut wd);
    s.tick(2_000, &mut sp, &mut wd);
    done(&mut s, &mut sp, &mut wd, 10_000);
    assert!(pid_of(&s, "netd").is_some());
    sp.spawned.clear();
    (s, sp, wd)
}

/// The driver script ends well at `now`.
fn done(s: &mut Supervisor, sp: &mut FakeSpawner, wd: &mut FakeWatchdog, now: u64) {
    let pid = pid_of(s, "wifi-driver").expect("the script runs");
    s.on_exit(pid, Exit::Code(0), now);
    s.tick(now, sp, wd);
    assert_eq!(state(s, "wifi-driver"), State::Done);
}

/// The driver script's starts since [`wifi_up`].
fn loads(sp: &FakeSpawner) -> Vec<&[String]> {
    let it = sp.spawned.iter().filter(|x| x.0 == "wifi-driver");
    it.map(|x| x.1.as_slice()).collect()
}

fn die(s: &mut Supervisor, now: u64) {
    s.on_kernel(DIED, now);
    s.on_kernel(DIED, now + 1_270);
}

#[test]
fn a_dead_driver_is_loaded_again_at_once() {
    let (mut s, mut sp, mut wd) = wifi_up();
    s.on_kernel(DIED, 482_000);
    s.tick(482_000, &mut sp, &mut wd);
    assert!(loads(&sp).is_empty(), "one missed answer may be only that");
    s.on_kernel(DIED, 483_270);
    s.tick(483_270, &mut sp, &mut wd);
    assert_eq!(loads(&sp).len(), 1);
    assert_eq!(loads(&sp)[0].last().unwrap(), "reload");
    // The old driver's last words while it is taken down ask for nothing more.
    die(&mut s, 484_000);
    done(&mut s, &mut sp, &mut wd, 491_000);
    die(&mut s, 491_100);
    s.tick(700_000, &mut sp, &mut wd);
    assert_eq!(loads(&sp).len(), 1);
}

#[test]
fn a_failed_reload_is_tried_again_as_a_reload() {
    let (mut s, mut sp, mut wd) = wifi_up();
    die(&mut s, 100_000);
    s.tick(102_000, &mut sp, &mut wd);
    let pid = pid_of(&s, "wifi-driver").unwrap();
    s.on_exit(pid, Exit::Code(1), 130_000);
    s.tick(131_000, &mut sp, &mut wd);
    assert_eq!(loads(&sp).len(), 2);
    assert_eq!(loads(&sp)[1].last().unwrap(), "reload");
}

#[test]
fn a_driver_that_keeps_dying_is_loaded_less_and_less_often() {
    let (mut s, mut sp, mut wd) = wifi_up();
    let mut now = 100_000;
    let mut waits = Vec::new();
    for _ in 0..9 {
        die(&mut s, now);
        now += 1_270;
        let from = now;
        // It says no more after that; the wait must not forget it.
        while !matches!(state(&s, "wifi-driver"), State::Running { .. }) {
            now = s.tick(now, &mut sp, &mut wd).min(now + 5_000);
        }
        waits.push((now - from) / 60_000);
        done(&mut s, &mut sp, &mut wd, now + 8_000);
        now += 11_000;
    }
    assert_eq!(waits, [0, 0, 1, 3, 7, 15, 31, 59, 59]);
    // Quiet for long enough: at once again.
    now += 3 * 3_600_000;
    die(&mut s, now);
    s.tick(now + 1_270, &mut sp, &mut wd);
    assert_eq!(loads(&sp).len(), 10);
}

#[test]
fn errors_far_apart_are_no_dead_driver() {
    let (mut s, mut sp, mut wd) = wifi_up();
    for i in 1..20 {
        s.on_kernel(DIED, i * 100_000);
        s.tick(i * 100_000, &mut sp, &mut wd);
    }
    assert!(loads(&sp).is_empty());
}

#[test]
fn restart_on_kernel_config_validation() {
    let ok = "[supervisor]\nsocket = \"/s\"\n[supervisor.log]\nram_dir = \"/r\"\nkmsg = true\n[[service]]\nname = \"w\"\nexec = [\"/w\"]\noneshot = true\nrestart_on_kernel = { all = [\"x\"], count = 2, within_s = 60, arg = \"reload\" }\n";
    Config::parse(ok).unwrap();
    for (a, b) in [
        ("kmsg = true\n", ""),
        ("oneshot = true\n", ""),
        ("all = [\"x\"]", "all = []"),
        ("all = [\"x\"]", "all = [\"\"]"),
        ("count = 2", "count = 0"),
    ] {
        assert!(Config::parse(&ok.replace(a, b)).is_err(), "{a} -> {b}");
    }
}

/// The shipped rule on what the kernel really says.
#[test]
fn the_shipped_rule_knows_a_dead_driver_from_a_healthy_one() {
    let c = Config::parse(include_str!(
        "../../os/board/a800s/rootfs_overlay/etc/dtt/services.toml"
    ))
    .unwrap();
    let w = c.services.iter().find(|s| s.name == "wifi-driver").unwrap();
    let k = w.restart_on_kernel.as_ref().unwrap();
    // The driver has given the chip up, and says so once or twice.
    assert!(k.matches("MAX SDIO Error"));
    assert_eq!(k.count, 1);
    // Single errors, which it gets over, and what every healthy boot has.
    for well in [
        DIED,
        "SSV6XXX_SDIO mmc1:0001:1: sdio write failed (-1)",
        "SSV6XXX_SDIO mmc1:0001:1: vendor = 0x3030 device = 0x3030",
        "SSV6XXX_SDIO mmc1:0001:1: dataIOPort 0x10000 regIOPort 0x10020",
        ">> [sdmmc_1] Err: #Cmd_52 (0x80000C08)=>(E: 0x0010)(S: 0xFFFFFFFF)__(L:920)",
        "HW scan complete",
    ] {
        assert!(!k.matches(well), "{well}");
    }
}
