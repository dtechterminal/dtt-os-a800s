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
}

/// The DTT_LAB_RECORDER=1 lab image (os/board/a800s/debug-sdlog/lab-recorder-services):
/// recorderd in place of cardv, no stockbridge, and a file the supervisor accepts.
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
        .arg(format!("{os}/debug-sdlog/lab-recorder-services"))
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
    for n in ["cardv", "stockbridge"] {
        assert!(!names.contains(&n), "{n}");
    }
    let rec = c.services.iter().find(|s| s.name == "recorderd").unwrap();
    assert!(!rec.critical);
    assert_eq!(rec.exec, ["/bin/sh", "/usr/sbin/dtt-lab-recorderd"]);
    assert!(
        c.services
            .iter()
            .all(|s| !s.after.iter().any(|a| a == "cardv" || a == "stockbridge"))
    );
}

/// Lab image A (DTT_LAB_MI_TRACE=1 with DTT_LAB_GPS_MUX=1): post-build.sh's two seds on the
/// cardv service must both match the overlay, and the result must still parse.
#[test]
fn lab_mi_trace_and_gps_mux_edit_cardv() {
    let os = concat!(env!("CARGO_MANIFEST_DIR"), "/../os/board/a800s");
    let text =
        std::fs::read_to_string(format!("{os}/rootfs_overlay/etc/dtt/services.toml")).unwrap();
    let post = std::fs::read_to_string(format!("{os}/post-build.sh")).unwrap();
    let edits = [
        (
            r#"exec = ["/bin/sh", "/usr/sbin/dtt-watermark","#,
            r#"exec = ["/bin/sh", "/usr/sbin/dtt-lab-mitrace", "/bin/sh", "/usr/sbin/dtt-watermark","#,
        ),
        (
            r#""/usr/bin/cardv-wrapper", "--bringup""#,
            r#""/usr/bin/cardv-wrapper", "--gps-mux", "--bringup""#,
        ),
    ];
    let mut out = text.clone();
    for (from, to) in edits {
        // The same expressions as post-build.sh's (sed escapes only the bracket).
        assert!(post.contains(&from.replace('[', r"\[")), "{from}");
        assert!(post.contains(to), "{to}");
        assert_eq!(text.matches(from).count(), 1, "{from}");
        out = out.replace(from, to);
    }
    let c = Config::parse(&out).unwrap();
    let cardv = c.services.iter().find(|s| s.name == "cardv").unwrap();
    assert_eq!(
        cardv.exec[..5],
        [
            "/bin/sh",
            "/usr/sbin/dtt-lab-mitrace",
            "/bin/sh",
            "/usr/sbin/dtt-watermark",
            "/usr/bin/cardv-wrapper"
        ]
    );
    assert_eq!(cardv.exec[5], "--gps-mux");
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
