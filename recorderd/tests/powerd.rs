//! recorderd as powerd's client, against a stand-in powerd speaking the protocol of
//! powerd/README.md: heat steps lower both channels (never the rear alone, D18), parking
//! comes from powerd, and `prepare_shutdown` is answered with `ready` only after every file
//! is closed, synced and playable.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};

use common::{mp4s, probe, tempdir};
use recorderd::hal::StreamId;
use recorderd::mp4::parse::scan_bytes;
use recorderd::runner::{SimOptions, queue, run_merged};

#[test]
fn heat_parking_and_shutdown_handshake() {
    let dir = tempdir("powerd");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let sock =
        std::env::temp_dir().join(format!("pd-{}.sock", &dtt_core::encoding::random_id()[..8]));
    let listener = UnixListener::bind(&sock).unwrap();

    let env = recorderd::simulation::build(&common::spec(30), &sd, &data).unwrap();
    let mut engine = env.engine;
    let (tx, rx) = queue();
    let clock: std::sync::Arc<dyn recorderd::hal::Clock> = env.clock.clone();
    recorderd::powerd::spawn(sock.clone(), tx, clock);
    let (clock, sources) = (env.clock.clone(), env.sources);
    let encoder = env.encoder.clone();
    let runner = std::thread::spawn(move || {
        run_merged(
            &mut engine,
            &clock,
            sources,
            &rx,
            SimOptions {
                speed: Some(2.0),
                ..Default::default()
            },
        )
        .unwrap();
        engine.shutdown();
        engine
    });

    // The stand-in powerd.
    let (conn, _) = listener.accept().unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut r = BufReader::new(conn.try_clone().unwrap());
    let mut w = conn;
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    assert_eq!(line, "participate recorderd\n");
    w.write_all(b"{\"ok\":true}\n").unwrap();
    line.clear();
    r.read_line(&mut line).unwrap();
    assert_eq!(line, "subscribe\n");
    w.write_all(br#"{"type":"snapshot","data":{"thermal":{"step":1,"actions":["screen_dim"]},"power":{"source":"acc","acc":true,"parking":false}}}"#).unwrap();
    w.write_all(b"\n").unwrap();
    std::thread::sleep(Duration::from_millis(2000));
    w.write_all(br#"{"type":"state","data":{"thermal":{"step":3,"actions":["screen_dim","live_off","downloads_paused","fps_reduced"]}}}"#).unwrap();
    w.write_all(b"\n").unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    w.write_all(br#"{"type":"state","data":{"power":{"acc":false,"parking":true}}}"#)
        .unwrap();
    w.write_all(b"\n").unwrap();
    std::thread::sleep(Duration::from_millis(3000));

    // Shutdown: `ready` within the deadline, and by then every clip is complete.
    let t0 = Instant::now();
    w.write_all(b"{\"type\":\"prepare_shutdown\",\"reason\":\"acc_off\",\"deadline_ms\":3000}\n")
        .unwrap();
    line.clear();
    r.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    assert!(t0.elapsed() < Duration::from_secs(3));
    let files = mp4s(&sd);
    assert!(files.len() >= 6, "{files:?}");
    for f in &files {
        let l = scan_bytes(&std::fs::read(f).unwrap());
        assert!(l.is_clean(), "{}: {:?}", f.display(), l.problem);
    }
    let sizes: Vec<u64> = files.iter().map(|f| f.metadata().unwrap().len()).collect();

    let engine = runner.join().unwrap();
    // Nothing more was written after `ready` (recording stays stopped until power-off).
    let after: Vec<u64> = files.iter().map(|f| f.metadata().unwrap().len()).collect();
    assert_eq!(sizes, after);
    for f in &files {
        probe(f);
    }
    // Rates: start (step 0), step 1, step 3, parking. Every change sets both channels and
    // the rear stays on.
    let rates = encoder.rates.lock().unwrap().clone();
    let rear: Vec<_> = rates
        .iter()
        .filter(|r| r.0 == StreamId::REAR_MAIN)
        .collect();
    let front: Vec<_> = rates
        .iter()
        .filter(|r| r.0 == StreamId::FRONT_MAIN)
        .collect();
    assert_eq!(front.len(), 4, "{rates:?}");
    assert_eq!(rear.len(), 4, "{rates:?}");
    assert!(rear.iter().all(|r| r.1 > 0 && r.2 >= 15), "{rear:?}");
    // Parking set: rear and front both recorded.
    assert_eq!(
        mp4s(&sd.join("Parking/Front")).len(),
        mp4s(&sd.join("Parking/Back")).len()
    );
    assert!(!mp4s(&sd.join("Parking/Back")).is_empty());
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(log.contains(r#""reason":"acc_off""#), "{log}");
    assert_eq!(engine.counters.faults, 0);
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_dir_all(&dir);
}
