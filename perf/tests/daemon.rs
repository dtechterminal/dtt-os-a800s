//! perfd end to end on the host: the simulated chip and mux, the daemon, a socket client.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use perf::daemon::{Daemon, Opts};
use serde_json::Value;

struct Rig {
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    clock: Arc<std::sync::atomic::AtomicI64>,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// A stand-in for powerd's socket.
    powerd: std::os::unix::net::UnixListener,
}

impl Rig {
    fn new(tag: &str, speed: f64) -> Rig {
        Rig::with_idle_exit(tag, speed, 0)
    }

    /// With `perfd run --idle-exit-s idle_exit_s` (on demand).
    fn with_idle_exit(tag: &str, speed: f64, idle_exit_s: u64) -> Rig {
        let dir = std::env::temp_dir().join(format!("perfd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sd/Normal/Front")).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let sim = perf::sim::spawn(&dir.join("gps.sock"), speed, stop.clone()).unwrap();
        let clock = sim.gps_ms.clone();
        let powerd = std::os::unix::net::UnixListener::bind(dir.join("powerd.sock")).unwrap();
        let opts = Opts {
            sd: dir.join("sd"),
            socket: dir.join("perfd.sock"),
            gps_socket: dir.join("gps.sock"),
            recorder_socket: None,
            accel: false,
            sidecars: true,
            clock_offset_s: 0,
            zone_file: None,
            receiver: None,
            clock: Some(clock.clone()),
            settings: Some(dir.join("perfd.json")),
            powerd_socket: Some(dir.join("powerd.sock")),
            socket_mode: 0o600,
            socket_group: None,
            idle_exit_s,
        };
        let s2 = stop.clone();
        let d = std::thread::spawn(move || {
            let mut d = Daemon::new(opts).unwrap();
            d.run(&s2);
        });
        let r = Rig {
            dir,
            stop,
            threads: vec![sim.thread, d],
            clock,
            powerd,
        };
        let end = Instant::now() + Duration::from_secs(5);
        // The file is there from `bind`, a moment before `listen`: connecting is what counts.
        while UnixStream::connect(r.dir.join("perfd.sock")).is_err() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        r
    }

    /// The daemon thread has returned ([`Daemon::run`] ended).
    fn daemon_exited(&self) -> bool {
        self.threads[1].is_finished()
    }

    /// Waits up to `secs` for the daemon to exit; whether it did.
    fn wait_exit(&self, secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if self.daemon_exited() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.daemon_exited()
    }

    fn sd(&self) -> PathBuf {
        self.dir.join("sd")
    }

    fn connect(&self) -> (UnixStream, BufReader<UnixStream>) {
        let s = UnixStream::connect(self.dir.join("perfd.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let r = BufReader::new(s.try_clone().unwrap());
        (s, r)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn call(s: &mut UnixStream, r: &mut BufReader<UnixStream>, cmd: &str) -> Value {
    writeln!(s, "{cmd}").unwrap();
    let mut l = String::new();
    r.read_line(&mut l).unwrap();
    serde_json::from_str(&l).unwrap()
}

/// Reads subscription lines until `f` says done (or the time runs out).
fn until(r: &mut BufReader<UnixStream>, secs: u64, mut f: impl FnMut(&Value) -> bool) -> Value {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        assert!(Instant::now() < end, "timed out");
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        let v: Value = serde_json::from_str(&l).unwrap();
        if f(&v) {
            return v;
        }
    }
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn accel_test_result_sidecar_and_laps() {
    let rig = Rig::new("e2e", 20.0);
    let (mut c, mut cr) = rig.connect();
    let (mut sub, mut sr) = rig.connect();
    writeln!(sub, "subscribe live").unwrap();
    let snap = until(&mut sr, 5, |v| v["type"] == "snapshot");
    assert_eq!(snap["data"]["performance"]["state"], "inactive");
    // A clip starts while the drive runs (the recorder's new file).
    let now_local = perf::engine::fmt_local(rig.clock.load(Ordering::Relaxed).div_euclid(1000));
    let name = format!(
        "NO{}{}{}-{}{}{}-000001F.mp4",
        &now_local[0..4],
        &now_local[5..7],
        &now_local[8..10],
        &now_local[11..13],
        &now_local[14..16],
        &now_local[17..19]
    );
    let clip = rig.sd().join("Normal/Front").join(&name);
    std::fs::write(&clip, b"growing").unwrap();
    // Keep it growing like a recording.
    let grow_stop = rig.stop.clone();
    std::thread::spawn(move || {
        while !grow_stop.load(Ordering::Relaxed) {
            if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&clip) {
                let _ = f.write_all(b"x");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let sc = rig
        .sd()
        .join("Normal/.tlm")
        .join(name.replace("F.mp4", ".jsonl"));
    let end = Instant::now() + Duration::from_secs(5);
    while !sc.exists() {
        assert!(Instant::now() < end, "no sidecar");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(call(&mut c, &mut cr, "hold test 120")["ok"], true);
    let r = call(&mut c, &mut cr, r#"setup {"preset":"0_100_kmh"}"#);
    assert_eq!(r["test"]["kind"], "accel", "{r}");
    assert_eq!(call(&mut c, &mut cr, "arm")["ok"], true);
    // Live samples flow at the raised rate.
    let s = until(&mut sr, 10, |v| v["type"] == "sample");
    assert!(s["data"]["satellites"] == 14, "{s}");
    let ev = until(&mut sr, 60, |v| {
        v["type"] == "event" && v["data"]["kind"] == "performance_result"
    });
    let id = ev["data"]["result_id"].as_str().unwrap().to_string();
    let t = ev["data"]["time_s"].as_f64().unwrap();
    // 0 → 100 km/h at 4.5 m/s² is 6.17 s.
    assert!((t - 100.0 / 3.6 / 4.5).abs() < 0.05, "{ev}");
    assert_eq!(ev["data"]["quality"], "good");
    let st = perf::store::Store::new(&rig.sd());
    let (d, _, rows) = st.load(&id).unwrap();
    assert!(rows.len() > 60);
    assert!(d.summary.rate_hz > 8.0, "{:?}", d.summary);
    assert!(
        !d.summary.clips.is_empty(),
        "result overlaps the clip: {:?}",
        d.summary
    );
    // The sidecar has records at 10 Hz and the test marks.
    let tl = dtt_core::telemetry::parse(&std::fs::read_to_string(&sc).unwrap());
    assert!(tl.records.len() > 50);
    assert!(
        tl.marks.iter().any(|m| m.mark == "test_end"),
        "{:?}",
        tl.marks
    );
    // Laps: set the line once the car circles, then time laps.
    until(&mut sr, 60, |v| {
        v["type"] == "sample"
            && v["data"]["speed_mps"].as_f64().unwrap_or(0.0) > 19.9
            && v["data"]["heading_deg"]
                .as_f64()
                .is_some_and(|h| (h - 90.0).abs() > 5.0)
    });
    let r = call(&mut c, &mut cr, "line set");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(call(&mut c, &mut cr, "lap start")["ok"], true);
    let lap = until(&mut sr, 60, |v| {
        v["type"] == "state" && v["data"]["performance"]["lap"]["laps"].as_u64() >= Some(2)
    });
    let best = lap["data"]["performance"]["lap"]["best_lap_s"]
        .as_f64()
        .unwrap();
    let want = std::f64::consts::TAU * 80.0 / 20.0;
    assert!((best - want).abs() < 0.3, "{best} vs {want}");
    let r = call(&mut c, &mut cr, "lap stop");
    let sid = r["result_id"].as_str().unwrap().to_string();
    assert!(sid.ends_with("-l"), "{r}");
    let (d, _, _) = st.load(&sid).unwrap();
    assert!(d.laps_list.len() >= 2);
    assert!(files(st.dir()).len() >= 4);
    // The newest results, for the camera's history screen.
    let r = call(&mut c, &mut cr, "results 5");
    assert!(!r["items"].as_array().unwrap().is_empty(), "{r}");
    // Constellation setting: kept in the settings file and shown in the section.
    assert_eq!(
        call(&mut c, &mut cr, "gps mode gps_bds_glonass")["ok"],
        true
    );
    assert_eq!(call(&mut c, &mut cr, "gps mode galileo")["ok"], false);
    let st = call(&mut c, &mut cr, "status");
    assert_eq!(st["data"]["performance"]["gps"]["mode"], "gps_bds_glonass");
    let saved = std::fs::read_to_string(rig.dir.join("perfd.json")).unwrap();
    assert!(saved.contains("gps_bds_glonass"));
    // GPS only, high rate: an explicit setting; GPS only only while held, the mode stays saved.
    assert_eq!(call(&mut c, &mut cr, "gps rate 15")["ok"], false);
    assert_eq!(call(&mut c, &mut cr, "gps rate 20")["ok"], true);
    assert_eq!(call(&mut c, &mut cr, "hold test 30")["ok"], true);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let g = call(&mut c, &mut cr, "status")["data"]["performance"]["gps"].clone();
        if g["mode"] == "gps" && g["rate_hz"].as_f64().unwrap_or(0.0) >= 15.0 {
            break;
        }
        assert!(Instant::now() < end, "{g}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(call(&mut c, &mut cr, "release test")["ok"], true);
    assert_eq!(call(&mut c, &mut cr, "gps rate 10")["ok"], true);
    let st = call(&mut c, &mut cr, "status");
    assert_eq!(st["data"]["performance"]["gps"]["mode"], "gps_bds_glonass");
    let saved = std::fs::read_to_string(rig.dir.join("perfd.json")).unwrap();
    assert!(saved.contains("\"gps_rate_hz\":10"), "{saved}");
    // Delete.
    assert_eq!(call(&mut c, &mut cr, &format!("delete {sid}"))["ok"], true);
    assert_eq!(
        call(&mut c, &mut cr, &format!("delete {sid}"))["error"],
        "not_found"
    );
}

/// powerd's heat step: step 3 ends an armed test and refuses new ones; step 2 stops a watcher's
/// hold from keeping performance mode on; cooling down lifts both.
#[test]
fn heat_rules() {
    let rig = Rig::new("heat", 1.0);
    // perfd subscribes to powerd at start.
    let (mut p, _) = rig.powerd.accept().unwrap();
    let mut line = String::new();
    BufReader::new(p.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "subscribe");
    let (mut c, mut cr) = rig.connect();
    let state = |c: &mut UnixStream, cr: &mut BufReader<UnixStream>| {
        call(c, cr, "status")["data"]["performance"]["state"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let wait_state = |c: &mut UnixStream, cr: &mut BufReader<UnixStream>, want: &str| {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let s = state(c, cr);
            if s == want {
                return;
            }
            assert!(Instant::now() < end, "state {s}, want {want}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    assert_eq!(call(&mut c, &mut cr, "arm")["ok"], true);
    assert_ne!(state(&mut c, &mut cr), "inactive");
    writeln!(
        p,
        r#"{{"type":"snapshot","data":{{"thermal":{{"step":3,"step_name":"critical","actions":["screen_dim","live_off","downloads_paused","fps_reduced"]}}}}}}"#
    )
    .unwrap();
    wait_state(&mut c, &mut cr, "inactive");
    let r = call(&mut c, &mut cr, "arm");
    assert_eq!(r["error"], "heat", "{r}");
    // Step 2: tests are allowed, but a hold alone no longer keeps performance mode on.
    writeln!(
        p,
        r#"{{"type":"state","data":{{"thermal":{{"step":2,"actions":[]}}}}}}"#
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while call(&mut c, &mut cr, "hold test 30")["ok"] == true
        && state(&mut c, &mut cr) != "inactive"
    {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(state(&mut c, &mut cr), "inactive");
    assert_eq!(call(&mut c, &mut cr, "arm")["ok"], true);
    assert_ne!(state(&mut c, &mut cr), "inactive");
    // Cool again: the hold counts.
    assert_eq!(call(&mut c, &mut cr, "cancel")["ok"], true);
    writeln!(
        p,
        r#"{{"type":"state","data":{{"thermal":{{"step":0,"actions":[]}}}}}}"#
    )
    .unwrap();
    wait_state(&mut c, &mut cr, "idle");
}

/// On demand (`--idle-exit-s`): a subscription alone (the screen's feed, which stays connected
/// and reconnects every 2 s) does not keep perfd running; a hold does, until it is released.
#[test]
fn idle_exit_ignores_subscribers_but_not_holds() {
    let rig = Rig::with_idle_exit("idle-sub", 1.0, 1);
    let (mut sub, mut sr) = rig.connect();
    writeln!(sub, "subscribe live").unwrap();
    let snap = until(&mut sr, 5, |v| v["type"] == "snapshot");
    assert_eq!(snap["data"]["performance"]["state"], "inactive");
    assert!(
        rig.wait_exit(6),
        "a subscribed-only client kept perfd running"
    );
    assert!(
        !rig.dir.join("perfd.sock").exists(),
        "the socket goes with it"
    );
    // The subscriber sees the end of the feed (it reconnects later, quietly).
    let mut l = String::new();
    assert_eq!(sr.read_line(&mut l).unwrap_or(0), 0, "{l}");

    let rig = Rig::with_idle_exit("idle-hold", 1.0, 1);
    let (mut sub, mut sr) = rig.connect();
    writeln!(sub, "subscribe live").unwrap();
    until(&mut sr, 5, |v| v["type"] == "snapshot");
    let (mut c, mut cr) = rig.connect();
    assert_eq!(call(&mut c, &mut cr, "hold shell 30")["ok"], true);
    drop((c, cr));
    // Well past the idle time: the hold keeps it.
    std::thread::sleep(Duration::from_millis(3500));
    assert!(!rig.daemon_exited(), "a hold must keep perfd running");
    let (mut c, mut cr) = rig.connect();
    assert_eq!(call(&mut c, &mut cr, "release shell")["ok"], true);
    drop((c, cr));
    assert!(
        rig.wait_exit(6),
        "released and only subscribed: perfd exits"
    );
}

/// The GPS goes quiet with the connection still open: within a few seconds the section says so,
/// and a start line is refused.
#[test]
fn a_silent_gps_is_no_fix() {
    let dir = std::env::temp_dir().join(format!("perfd-quiet-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sd")).unwrap();
    let mux = std::os::unix::net::UnixListener::bind(dir.join("gps.sock")).unwrap();
    let mut d = Daemon::new(Opts {
        sd: dir.join("sd"),
        socket: dir.join("perfd.sock"),
        gps_socket: dir.join("gps.sock"),
        recorder_socket: None,
        accel: false,
        sidecars: false,
        zone_file: None,
        settings: None,
        powerd_socket: None,
        ..Opts::default()
    })
    .unwrap();
    assert_eq!(d.command("hold test 60")["ok"], true);
    d.step(0);
    let (mut chip, _) = mux.accept().unwrap();
    let mut drive = perf::sim::Drive::default();
    for i in 0..100 {
        // Up to speed first (100 Hz steps), then ten fixes a second.
        for _ in 0..10 {
            drive.step(0.01);
        }
        for l in drive.nmea(1_797_584_400_000 + i * 100) {
            writeln!(chip, "{l}").unwrap();
        }
        d.step(0);
    }
    let gps = |d: &mut Daemon| d.command("status")["data"]["performance"]["gps"].clone();
    assert_eq!(gps(&mut d)["fix"], "3d", "{}", gps(&mut d));
    assert_eq!(gps(&mut d)["quality"], "good");
    let end = Instant::now() + Duration::from_secs(8);
    while gps(&mut d)["fix"] != "none" {
        assert!(Instant::now() < end, "{}", gps(&mut d));
        d.step(200);
    }
    assert_eq!(gps(&mut d)["rate_hz"], 0.0);
    assert_eq!(d.command("line set")["error"], "no_fix");
    drop(chip);
    let _ = std::fs::remove_dir_all(&dir);
}
