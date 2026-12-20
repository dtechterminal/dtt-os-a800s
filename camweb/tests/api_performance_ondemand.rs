//! The camera's on-demand perfd (services.toml `perfd`, camweb `-perfd-on-demand`) through
//! dtt-core's client, with a stand-in for dtt-supervisor. Its own test binary: whether
//! Performance was used lately is process-wide state in camweb.

mod common;

use std::time::{Duration, Instant};

use common::{Opts, test_server_opts};

/// The camera's on-demand perfd (services.toml): nothing runs until Performance is used; then
/// camweb asks the supervisor `start:perfd`, and the request is answered by the perfd that
/// starts. After perfd exits (idle), the next command starts it again. Only `performance` is
/// offered: an on-demand perfd writes no telemetry sidecars.
#[test]
fn on_demand_perfd_is_started_through_the_supervisor() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let dir = std::env::temp_dir().join(format!("camweb-ondemand-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sd")).unwrap();
    let perfd_sock = dir.join("perfd.sock");
    let sup_sock = dir.join("supervisor.sock");
    let starts = Arc::new(AtomicUsize::new(0));
    // The running perfd's stop flag (None: stopped).
    let running: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::default();
    let sim_stop = Arc::new(AtomicBool::new(false));
    let sim = perf::sim::spawn(&dir.join("gps.sock"), 1.0, sim_stop.clone()).unwrap();
    // A stand-in for dtt-supervisor: `start perfd` starts the daemon unless it runs.
    let listener = UnixListener::bind(&sup_sock).unwrap();
    {
        let (starts, running, dir) = (starts.clone(), running.clone(), dir.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut line = String::new();
                if BufReader::new(c.try_clone().unwrap())
                    .read_line(&mut line)
                    .is_err()
                {
                    continue;
                }
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(v["op"], "start");
                assert_eq!(v["name"], "perfd");
                starts.fetch_add(1, Ordering::SeqCst);
                let mut r = running.lock().unwrap();
                if r.as_ref().is_none_or(|s| s.load(Ordering::SeqCst)) {
                    let stop = Arc::new(AtomicBool::new(false));
                    let opts = perf::daemon::Opts {
                        sd: dir.join("sd"),
                        socket: dir.join("perfd.sock"),
                        gps_socket: dir.join("gps.sock"),
                        recorder_socket: None,
                        accel: false,
                        sidecars: false,
                        settings: None,
                        powerd_socket: None,
                        idle_exit_s: 0,
                        ..perf::daemon::Opts::default()
                    };
                    let s2 = stop.clone();
                    std::thread::spawn(move || {
                        let mut d = perf::daemon::Daemon::new(opts).unwrap();
                        d.run(&s2);
                    });
                    *r = Some(stop);
                }
                let _ = c.write_all(b"{\"ok\":true}\n");
            }
        });
    }
    let ts = test_server_opts(Opts {
        perfd: Some(camweb::v1::performance::PerfdCfg {
            socket: perfd_sock.clone(),
            mock_speed: None,
            supervisor: Some(sup_sock.clone()),
        }),
        ..Opts::default()
    });
    let phone = ts.pair("phone");
    let c = &phone.client;
    let h = c.hello().unwrap();
    assert!(h.features.iter().any(|f| f == "performance"));
    assert!(
        !h.features.iter().any(|f| f == "telemetry"),
        "{:?}",
        h.features
    );
    // Nobody has looked at Performance: perfd is not started, the section says `inactive`.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        starts.load(Ordering::SeqCst),
        0,
        "started with nobody looking"
    );
    let st = c.status().unwrap();
    assert_eq!(
        st.performance.and_then(|p| p.state).as_deref(),
        Some("inactive")
    );

    // The first look starts perfd, and answers with perfd's own section.
    let mut p = c.performance().unwrap();
    assert!(starts.load(Ordering::SeqCst) >= 1, "start:perfd asked");
    // perfd's first answer can come before its GPS section is filled in (seen under a loaded
    // workspace run): look again for up to 3 s.
    for _ in 0..30 {
        if p.gps.as_ref().and_then(|g| g.mode.as_deref()).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        p = c.performance().unwrap();
    }
    assert_ne!(p.state.as_deref(), Some("unavailable"), "{p:?}");
    assert_eq!(p.gps.and_then(|g| g.mode).as_deref(), Some("chip"));
    c.set_performance_gps_mode("gps_bds").unwrap();

    // perfd goes away (as after its idle time); the next command starts it again.
    let stop = running.lock().unwrap().clone().unwrap();
    stop.store(true, Ordering::SeqCst);
    let end = Instant::now() + Duration::from_secs(5);
    while perfd_sock.exists() {
        assert!(Instant::now() < end, "perfd did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
    let before = starts.load(Ordering::SeqCst);
    c.performance_cancel().unwrap();
    assert!(starts.load(Ordering::SeqCst) > before, "started again");

    if let Some(s) = running.lock().unwrap().take() {
        s.store(true, Ordering::SeqCst);
    }
    sim_stop.store(true, Ordering::SeqCst);
    let _ = sim.thread.join();
    let _ = std::fs::remove_dir_all(&dir);
}
