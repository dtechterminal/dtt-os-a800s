//! The real runtime with real processes (sh, sleep): start order, restart over
//! the control socket, crash backoff, clean shutdown that leaves no process.
//! Also cardv-wrapper's one-time bring-up and ordered stop.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn tmp(tag: &str) -> PathBuf {
    // Short path: Unix socket paths are limited to ~100 bytes on macOS.
    let d = PathBuf::from(format!("/tmp/dsup-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn call(sock: &Path, req: &str) -> serde_json::Value {
    let mut s = UnixStream::connect(sock).unwrap();
    writeln!(s, "{req}").unwrap();
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn wait_for<F: FnMut() -> bool>(what: &str, mut f: F) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until the control socket accepts connections. The file appears at `bind()`, before
/// `listen()`, so `exists()` alone races with a connect (ECONNREFUSED under load).
fn wait_socket(sock: &Path) {
    wait_for("socket listening", || UnixStream::connect(sock).is_ok());
}

fn alive(pid: i64) -> bool {
    // SAFETY: signal 0 only checks existence.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Kills the supervisor (and so, by process group, its children) if a test
/// panics, so a failed run leaves nothing behind.
struct Reap(std::process::Child);
impl Drop for Reap {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            // SAFETY: plain signals to our own child; SIGTERM lets it stop services.
            unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
            std::thread::sleep(Duration::from_millis(1500));
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn svc<'a>(st: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    st["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap()
}

#[test]
fn supervises_real_processes() {
    let d = tmp("rt");
    let sock = d.join("s.sock");
    let log = d.join("order.log");
    let conf = format!(
        r#"
[supervisor]
socket = "{sock}"
cmdline = "/nonexistent"

[[service]]
name = "setup"
exec = ["/bin/sh", "-c", "echo setup >> {log}"]
oneshot = true
restart = "on-failure"

[[service]]
name = "long"
exec = ["/bin/sh", "-c", "echo long >> {log}; exec sleep 60"]
after = ["setup"]
critical = true

[[service]]
name = "crashy"
exec = ["/bin/sh", "-c", "exit 3"]
backoff_min_ms = 100
backoff_max_ms = 200
max_failures = 3

[[service]]
name = "stubborn"
exec = ["/bin/sh", "-c", "trap '' TERM; while ! grep -q long {log}; do sleep 0.05; done; echo stubborn >> {log}; while true; do sleep 1; done"]
after = ["long"]
stop_timeout_s = 1
"#,
        sock = sock.display(),
        log = log.display()
    );
    let cfg = d.join("services.toml");
    std::fs::write(&cfg, conf).unwrap();
    let mut sup = Reap(
        Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
            .arg("--config")
            .arg(&cfg)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    wait_socket(&sock);
    wait_for("all running", || {
        let st = call(&sock, r#"{"op":"status"}"#);
        svc(&st, "long")["state"] == "running" && svc(&st, "stubborn")["state"] == "running"
    });
    // `after` orders spawning, not readiness: a oneshot dependency must have
    // exited 0, a long-running one must be running. "stubborn" waits for the
    // "long" line itself so the log order is deterministic; "long" can only
    // log "long" after "setup" exited, which is what the supervisor guarantees.
    wait_for("start order logged", || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
            == 3
    });
    let order = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        order.lines().collect::<Vec<_>>(),
        ["setup", "long", "stubborn"]
    );

    // Crash loop: gives up after 3 failures (non-critical).
    wait_for("crashy failed", || {
        svc(&call(&sock, r#"{"op":"status"}"#), "crashy")["state"] == "failed"
    });

    // Restart over the socket gives a new pid.
    let st = call(&sock, r#"{"op":"status"}"#);
    let old = svc(&st, "long")["pid"].as_i64().unwrap();
    assert_eq!(call(&sock, r#"{"op":"restart","name":"long"}"#)["ok"], true);
    wait_for("new pid", || {
        let st = call(&sock, r#"{"op":"status"}"#);
        svc(&st, "long")["state"] == "running" && svc(&st, "long")["pid"].as_i64() != Some(old)
    });
    assert!(!alive(old));
    let st = call(&sock, r#"{"op":"status"}"#);
    let (long, stubborn) = (
        svc(&st, "long")["pid"].as_i64().unwrap(),
        svc(&st, "stubborn")["pid"].as_i64().unwrap(),
    );

    // Clean shutdown: replies when everything is stopped (stubborn gets SIGKILL
    // after 1 s), then the supervisor exits 0.
    let t = Instant::now();
    let r = call(&sock, r#"{"op":"shutdown"}"#);
    assert_eq!(r["stopped"], true);
    assert!(
        t.elapsed() >= Duration::from_millis(900),
        "stubborn was given its stop timeout"
    );
    let status = sup.0.wait().unwrap();
    assert!(status.success());
    assert!(!alive(long) && !alive(stubborn), "no service process left");
    let _ = std::fs::remove_dir_all(&d);
}

/// `oom_score_adj` is written in the child at spawn, and a service without one gets 0, not the
/// supervisor's own value (Linux only: /proc). The supervisor's own is 300 here: raising the
/// value needs no privilege and neither does going back down to 0, unless root set a floor above
/// that, so this runs unprivileged in CI; the camera's -1000 needs root and is not tried here.
#[cfg(target_os = "linux")]
#[test]
fn oom_score_adj_is_written_at_spawn() {
    let d = tmp("oom");
    let sock = d.join("s.sock");
    let conf = format!(
        r#"
[supervisor]
socket = "{sock}"
cmdline = "/nonexistent"
oom_score_adj = 300

[[service]]
name = "high"
exec = ["/bin/sh", "-c", "cat /proc/self/oom_score_adj > {d}/high; exec sleep 60"]
oom_score_adj = 700

[[service]]
name = "plain"
exec = ["/bin/sh", "-c", "cat /proc/self/oom_score_adj > {d}/plain; exec sleep 60"]
"#,
        sock = sock.display(),
        d = d.display()
    );
    let cfg = d.join("services.toml");
    std::fs::write(&cfg, conf).unwrap();
    // The floor: what a process of this user may set itself back to. 0 on a normal system, also
    // where the test itself was started with a value above 0 (500 on GitHub's runners).
    let floor = Command::new("/bin/sh")
        .args([
            "-c",
            "echo 300 > /proc/self/oom_score_adj; echo 0 > /proc/self/oom_score_adj; exec cat /proc/self/oom_score_adj",
        ])
        .stderr(Stdio::null())
        .output()
        .unwrap();
    let floor: i32 = String::from_utf8(floor.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let sup = Reap(
        Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
            .arg("--config")
            .arg(&cfg)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let read = |n: &str| {
        std::fs::read_to_string(d.join(n))
            .ok()
            .filter(|t| t.ends_with('\n'))
    };
    wait_for("both report", || {
        read("high").is_some() && read("plain").is_some()
    });
    assert_eq!(read("high").unwrap().trim(), "700");
    assert_eq!(read("plain").unwrap().trim(), floor.to_string());
    // The supervisor kept its own.
    let own = std::fs::read_to_string(format!("/proc/{}/oom_score_adj", sup.0.id())).unwrap();
    assert_eq!(own.trim(), floor.max(300).to_string());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn sigterm_to_the_supervisor_stops_everything() {
    let d = tmp("term");
    let sock = d.join("s.sock");
    let conf = format!(
        "[supervisor]\nsocket = \"{}\"\ncmdline = \"/nonexistent\"\n\n[[service]]\nname = \"a\"\nexec = [\"/bin/sleep\", \"60\"]\n",
        sock.display()
    );
    let cfg = d.join("services.toml");
    std::fs::write(&cfg, conf).unwrap();
    let mut sup = Reap(
        Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
            .arg("--config")
            .arg(&cfg)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_socket(&sock);
    wait_for("running", || {
        svc(&call(&sock, r#"{"op":"status"}"#), "a")["state"] == "running"
    });
    let pid = svc(&call(&sock, r#"{"op":"status"}"#), "a")["pid"]
        .as_i64()
        .unwrap();
    // SAFETY: signal our own child.
    unsafe { libc::kill(sup.0.id() as i32, libc::SIGTERM) };
    assert!(sup.0.wait().unwrap().success());
    assert!(!alive(pid));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cardv_wrapper_brings_up_once_and_stops_in_order() {
    let d = tmp("wrap");
    let marker = d.join("done");
    let count = d.join("count");
    let script = d.join("bringup.sh");
    std::fs::write(&script, format!("echo x >> {}\n", count.display())).unwrap();
    let fake_cardv = d.join("cardv.sh");
    let ready = d.join("ready");
    // "ready" only once the TERM trap is in place: a SIGTERM before that would kill the shell
    // without logging. The wrapper installs its own handler before it spawns cardv, so
    // "ready" also means the wrapper will take SIGTERM as a stop request.
    std::fs::write(
        &fake_cardv,
        format!(
            "trap 'echo stopped >> {}; exit 0' TERM\necho ready >> {}\nwhile true; do sleep 0.1; done\n",
            d.join("log").display(),
            ready.display()
        ),
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_cardv-wrapper"))
            .args([
                "--bringup",
                script.to_str().unwrap(),
                "--marker",
                marker.to_str().unwrap(),
                "--grace-s",
                "1",
                "--",
            ])
            .args(["/bin/sh", fake_cardv.to_str().unwrap()])
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let lines = |p: &Path| {
        std::fs::read_to_string(p)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    };
    for i in 0..2 {
        let mut w = run();
        wait_for("fake cardv ready", || lines(&ready) == i + 1);
        // SAFETY: signal our own child.
        unsafe { libc::kill(w.id() as i32, libc::SIGTERM) };
        let st = w.wait().unwrap();
        assert!(st.success(), "{st:?}");
    }
    assert_eq!(
        std::fs::read_to_string(&count).unwrap().lines().count(),
        1,
        "bring-up ran once"
    );
    assert_eq!(
        std::fs::read_to_string(d.join("log"))
            .unwrap()
            .lines()
            .count(),
        2,
        "cardv got SIGTERM both times"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn control_socket_identifies_the_caller() {
    // Running as one user, the test is the supervisor's own uid: privileged.
    // An unprivileged peer cannot be faked without root; the permission rules
    // themselves are tested in core.rs (control_rules_limit_unprivileged_callers).
    let d = tmp("ctl");
    let sock = d.join("s.sock");
    let conf = format!(
        "[supervisor]\nsocket = \"{}\"\ncmdline = \"/nonexistent\"\n[supervisor.control]\nnobody = [\"reboot\"]\n\n[[service]]\nname = \"a\"\nexec = [\"/bin/sleep\", \"60\"]\n",
        sock.display()
    );
    let cfg = d.join("services.toml");
    std::fs::write(&cfg, conf).unwrap();
    let mut sup = Reap(
        Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
            .arg("--config")
            .arg(&cfg)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_socket(&sock);
    wait_for("running", || {
        svc(&call(&sock, r#"{"op":"status"}"#), "a")["state"] == "running"
    });
    assert_eq!(call(&sock, r#"{"op":"stop","name":"a"}"#)["ok"], true);
    assert_eq!(call(&sock, r#"{"op":"shutdown"}"#)["stopped"], true);
    assert!(sup.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn boot_tiers_with_real_processes() {
    // The recorder writes its readiness file 0.5 s in; the delayed service starts 1 s after
    // that, the on-demand one only when asked for and stays stopped after an idle exit 0.
    let d = tmp("tier");
    let sock = d.join("s.sock");
    let rec = d.join("rec");
    let log = d.join("order.log");
    let conf = format!(
        r#"
[supervisor]
socket = "{sock}"
cmdline = "/nonexistent"

[[service]]
name = "recorder"
exec = ["/bin/sh", "-c", "echo recorder >> {log}; sleep 0.5; touch {rec}; exec sleep 60"]
critical = true

[[service]]
name = "wifi"
exec = ["/bin/sh", "-c", "test -e {rec} && echo wifi >> {log}; exec sleep 60"]
critical = true
after = ["recorder"]
wait_for_file = "{rec}"
wait_for_timeout_s = 30
start_delay_s = 1

[[service]]
name = "updater"
exec = ["/bin/sh", "-c", "echo updater >> {log}; sleep 0.3"]
restart = "on-failure"
on_demand = true
boot_if_file = "{d}/pending"
"#,
        sock = sock.display(),
        log = log.display(),
        rec = rec.display(),
        d = d.display(),
    );
    let cfg = d.join("services.toml");
    std::fs::write(&cfg, conf).unwrap();
    let t0 = Instant::now();
    let mut sup = Reap(
        Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
            .arg("--config")
            .arg(&cfg)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_socket(&sock);
    let st = call(&sock, r#"{"op":"status"}"#);
    if !rec.exists() {
        assert_eq!(svc(&st, "wifi")["state"], "waiting");
        assert_eq!(svc(&st, "wifi")["waiting_for"], rec.display().to_string());
    }
    assert_eq!(svc(&st, "updater")["state"], "stopped");
    wait_for("wifi running", || {
        svc(&call(&sock, r#"{"op":"status"}"#), "wifi")["state"] == "running"
    });
    assert!(
        t0.elapsed() >= Duration::from_millis(1400),
        "file at 0.5 s + 1 s delay: {:?}",
        t0.elapsed()
    );
    assert!(call(&sock, r#"{"op":"status"}"#)["watchdog_ok"] == true);

    // On demand: started over the socket, exits 0, stays stopped.
    assert_eq!(
        call(&sock, r#"{"op":"start","name":"updater"}"#)["ok"],
        true
    );
    wait_for("updater ran and stopped", || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("updater")
            && svc(&call(&sock, r#"{"op":"status"}"#), "updater")["state"] == "stopped"
    });
    std::thread::sleep(Duration::from_millis(500));
    let order = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        order.lines().collect::<Vec<_>>(),
        ["recorder", "wifi", "updater"]
    );

    // The delayed service (after the recorder) with the recorder stopped: it restarts, and the recorder
    // is not started again.
    assert_eq!(
        call(&sock, r#"{"op":"stop","name":"recorder"}"#)["ok"],
        true
    );
    wait_for("recorder stopped", || {
        svc(&call(&sock, r#"{"op":"status"}"#), "recorder")["state"] == "stopped"
    });
    let old = svc(&call(&sock, r#"{"op":"status"}"#), "wifi")["pid"].clone();
    assert_eq!(call(&sock, r#"{"op":"restart","name":"wifi"}"#)["ok"], true);
    wait_for("wifi restarted", || {
        let st = call(&sock, r#"{"op":"status"}"#);
        svc(&st, "wifi")["state"] == "running" && svc(&st, "wifi")["pid"] != old
    });
    assert_eq!(
        svc(&call(&sock, r#"{"op":"status"}"#), "recorder")["state"],
        "stopped"
    );
    assert_eq!(call(&sock, r#"{"op":"shutdown"}"#)["stopped"], true);
    assert!(sup.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&d);
}

/// `kill_group_on_exit` (netd): when the service dies on its own its children go too, before it is
/// started again. Without the flag (a recorder, whose group holds the vendor bring-up's helpers)
/// they stay.
#[test]
fn only_a_flagged_service_takes_its_children_with_it() {
    let d = tmp("orphan");
    let sock = d.join("s.sock");
    let service = |name: &str, flag: &str| {
        format!(
            "[[service]]\nname = \"{name}\"\n\
             exec = [\"/bin/sh\", \"-c\", \"sleep 60 & echo $! >> {}/{name}; wait\"]\n{flag}\n",
            d.display()
        )
    };
    let conf = format!(
        "[supervisor]\nsocket = \"{}\"\ncmdline = \"/nonexistent\"\n\n{}{}",
        sock.display(),
        service("netd", "kill_group_on_exit = true"),
        service("recorder", ""),
    );
    let cfg = d.join("services.toml");
    std::fs::write(&cfg, conf).unwrap();
    let mut sup = Reap(
        Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
            .arg("--config")
            .arg(&cfg)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_socket(&sock);
    let children = |n: &str| -> Vec<i64> {
        std::fs::read_to_string(d.join(n))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse().ok())
            .collect()
    };
    for (name, survives) in [("netd", false), ("recorder", true)] {
        wait_for("first child", || children(name).len() == 1);
        let pid = svc(&call(&sock, r#"{"op":"status"}"#), name)["pid"]
            .as_i64()
            .unwrap();
        // SAFETY: kills the service process alone, not its group.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        wait_for("started again", || children(name).len() == 2);
        let c = children(name);
        // A killed child is gone once reaped: by the supervisor on Linux, by init on macOS.
        if !survives {
            wait_for("old child gone", || !alive(c[0]));
        }
        assert_eq!(alive(c[0]), survives, "{name}");
        assert!(alive(c[1]), "{name}: the new child runs");
    }
    assert_eq!(call(&sock, r#"{"op":"shutdown"}"#)["stopped"], true);
    assert!(sup.0.wait().unwrap().success());
    // SAFETY: the child the recorder left behind.
    unsafe { libc::kill(children("recorder")[0] as i32, libc::SIGKILL) };
    let _ = std::fs::remove_dir_all(&d);
}

/// Slow clients of the control socket cannot stop the main loop: one that sends a byte now and
/// then, and several that connect and send nothing, while the watchdog is petted and a real
/// request is answered.
#[test]
fn slow_clients_do_not_hold_the_loop() {
    let d = tmp("slow");
    let sock = d.join("s.sock");
    let dog = d.join("watchdog");
    std::fs::write(&dog, "").unwrap();
    let cfg = d.join("services.toml");
    std::fs::write(
        &cfg,
        format!(
            "[supervisor]\nsocket = \"{}\"\ncmdline = \"/nonexistent\"\nwatchdog = \"{}\"\nwatchdog_interval_s = 1\n",
            sock.display(),
            dog.display()
        ),
    )
    .unwrap();
    let mut sup = Reap(
        Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
            .arg("--config")
            .arg(&cfg)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_socket(&sock);
    let pets = || std::fs::metadata(&dog).unwrap().len();
    let trickle = {
        let mut s = UnixStream::connect(&sock).unwrap();
        std::thread::spawn(move || {
            for _ in 0..5 {
                if s.write_all(b" ").is_err() {
                    break; // dropped by the supervisor
                }
                std::thread::sleep(Duration::from_millis(900));
            }
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    let before = pets();
    std::thread::sleep(Duration::from_millis(3500));
    assert!(pets() >= before + 2, "{before} pets, then {}", pets());
    trickle.join().unwrap();

    let silent: Vec<_> = (0..4)
        .map(|_| UnixStream::connect(&sock).unwrap())
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    let before = pets();
    std::thread::sleep(Duration::from_millis(3000));
    assert!(pets() >= before + 2, "{before} pets, then {}", pets());
    drop(silent);
    // A request in two parts within the time still counts.
    let mut s = UnixStream::connect(&sock).unwrap();
    s.write_all(b"{\"op\":").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.write_all(b"\"status\"}\n").unwrap();
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).unwrap();
    assert!(line.contains("\"ok\":true"), "{line}");
    assert_eq!(call(&sock, r#"{"op":"shutdown"}"#)["stopped"], true);
    assert!(sup.0.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&d);
}

/// The log store (supervisor/README.md "Logs"): every service's output and the supervisor's
/// own, redacted, in RAM and in the store; a failure is written soon; shutdown writes the rest;
/// each boot has its own files and only `keep_boots` stay; a supervisor started again in the
/// same boot carries on with that boot's files.
#[test]
fn log_store_keeps_service_output() {
    let d = tmp("log");
    let sock = d.join("s.sock");
    let ram = d.join("ram");
    let store = d.join("store");
    let secrets = d.join("hostapd.conf");
    std::fs::write(
        &secrets,
        "interface=wlan0\nwpa_passphrase=k7m2p-9x4qr-ab3cd\n",
    )
    .unwrap();
    // netd could leave a FIFO in its directory: the log writer must not wait for it.
    let fifo = d.join("state.json");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let conf = format!(
        r#"
[supervisor]
socket = "{sock}"
cmdline = "/nonexistent"

[supervisor.log]
ram_dir = "{ram}"
keep_boots = 2
fallback_after_s = 0
secret_files = ["{fifo}", "{secrets}"]

[[supervisor.log.store]]
dir = "{store}"
boot_kb = 64
total_kb = 256
hour_kb = 64
flush_s = 3600
urgent_s = 0

[[service]]
name = "talker"
exec = ["/bin/sh", "-c", "echo 'hello from talker'; echo 'joined with k7m2p-9x4qr-ab3cd'; echo '$GPRMC,081836.00,A,5231.2004,N,01324.2972,E,23.45,084.4,181226,,,A*6C' >&2; exec sleep 60"]

[[service]]
name = "crasher"
exec = ["/bin/sh", "-c", "echo 'about to fail'; exit 3"]
restart = "never"
"#,
        sock = sock.display(),
        ram = ram.display(),
        store = store.display(),
        fifo = fifo.display(),
        secrets = secrets.display(),
    );
    let cfg = d.join("services.toml");
    std::fs::write(&cfg, conf).unwrap();
    // The store files of one boot, in order.
    let boot = |n: usize| {
        let mut v: Vec<_> = std::fs::read_dir(&store)
            .map(|r| {
                r.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.to_string_lossy().contains(&format!("boot-{n:05}-")))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v.iter()
            .map(|p| std::fs::read_to_string(p).unwrap_or_default())
            .collect::<String>()
    };
    let count = |text: &str, what: &str| text.matches(what).count();
    // Runs the supervisor for the `nth` time in boot `n`, and returns that boot's store.
    let run = |n: usize, nth: usize| {
        let mut sup = Reap(
            Command::new(env!("CARGO_BIN_EXE_dtt-supervisor"))
                .arg("--config")
                .arg(&cfg)
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        wait_socket(&sock);
        // The crash is urgent: in the store well before flush_s.
        wait_for("crash in the store", || {
            let s = boot(n);
            count(&s, "crasher: about to fail") == nth && count(&s, "crasher exited") == nth
        });
        wait_for("talker in RAM", || {
            let s = std::fs::read_to_string(ram.join("current.log")).unwrap_or_default();
            count(&s, "talker: hello from talker") == nth
        });
        assert_eq!(call(&sock, r#"{"op":"shutdown"}"#)["stopped"], true);
        assert!(sup.0.wait().unwrap().success());
        let s = boot(n);
        for line in [
            "talker: hello from talker",
            "talker: joined with [secret]",
            "talker: $GPRMC,081836.00,A,,,,,23.45,084.4,181226,,,A*--",
            "supervisor: dtt-supervisor: all services stopped",
        ] {
            assert_eq!(count(&s, line), nth, "{line}: {s}");
        }
        assert!(!s.contains("k7m2p"), "{s}");
        assert_eq!(count(&s, "# dtt-log boot"), 1, "{s}");
        s
    };
    for n in 1..=3 {
        // A new boot has an empty tmpfs. (Linux's boot_id stays the same all through the test:
        // with the RAM files left there, this is a restart in the same boot, below.)
        let _ = std::fs::remove_dir_all(&ram);
        run(n, 1);
    }
    // Three boots, two kept.
    let kept = || {
        let names = std::fs::read_dir(&store).unwrap().flatten();
        let boots: std::collections::BTreeSet<String> = names
            .map(|e| e.file_name().to_string_lossy()[..10].to_owned())
            .collect();
        boots.into_iter().collect::<Vec<_>>()
    };
    assert_eq!(kept(), ["boot-00002", "boot-00003"]);
    // init started the supervisor again: the same boot goes on, with nothing lost of either
    // run. (macOS has no boot_id: every start is a new boot there.)
    if cfg!(target_os = "linux") {
        let before = boot(3);
        let s = run(3, 2);
        assert!(s.starts_with(&before), "{before}\n---\n{s}");
        assert_eq!(count(&s, "supervisor restarted in the same boot"), 1, "{s}");
        assert_eq!(kept(), ["boot-00002", "boot-00003"]);
    }
    let _ = std::fs::remove_dir_all(&d);
}
