//! End to end over the real socket: a recorderd stand-in subscribes, registers as a shutdown
//! participant, sees the power loss, closes its files and says `ready`; only then does powerd
//! sync and power off.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use powerd::daemon::{Daemon, PowerConfig, Sample};
use powerd::heat::HeatConfig;
use powerd::hw::{NoWatchdog, Sensors};
use powerd::run::{Parts, run};
use powerd::settings::Settings;
use powerd::sim::FakePower;
use serde_json::Value;

/// External power present until `cut` has passed, then gone.
struct Cut {
    cut: Instant,
}

impl Sensors for Cut {
    fn read(&mut self, thermal: bool) -> Sample {
        let dc = Instant::now() < self.cut;
        Sample {
            thermal,
            ntc_c: thermal.then_some(45.0),
            soc_c: None,
            vbat_mv: thermal.then_some(4000),
            charging: thermal.then_some(dc),
            dc: Some(dc),
            acc: Some(dc),
            pct: None,
        }
    }
}

#[test]
fn power_loss_waits_for_recorderd_then_powers_off() {
    let dir = std::env::temp_dir().join(format!("powerd-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("powerd.sock");
    let sock2 = sock.clone();
    let client = std::thread::spawn(move || {
        let s = loop {
            if let Ok(s) = UnixStream::connect(&sock2) {
                break s;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut w = s.try_clone().unwrap();
        w.write_all(b"participate recorderd\nsubscribe\n").unwrap();
        let mut r = BufReader::new(s);
        let mut seen = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            if r.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["type"] == "prepare_shutdown" {
                seen.push(format!("prepare:{}", v["reason"].as_str().unwrap()));
                // Close fragments here, then:
                w.write_all(b"ready\n").unwrap();
            } else if v["type"] == "event" {
                seen.push(format!(
                    "event:{}",
                    v["data"]["change"].as_str().unwrap_or("")
                ));
            } else if v["type"] == "snapshot" {
                seen.push("snapshot".into());
            }
            if seen.iter().any(|s| s.starts_with("prepare")) && line.contains("\"ok\":true") {
                break;
            }
        }
        seen
    });
    let power = FakePower::default();
    let parts = Parts {
        daemon: Daemon::new(
            Settings::default(),
            HeatConfig::default(),
            PowerConfig::default(),
        ),
        sensors: Box::new(Cut {
            cut: Instant::now() + Duration::from_millis(600),
        }),
        watchdogs: vec![Box::new(NoWatchdog)],
        clock: None,
        power: Box::new(power.clone()),
        socket: sock.clone(),
        settings_path: None,
        exit_after_off: true,
    };
    let t0 = Instant::now();
    run(parts).unwrap();
    let took = t0.elapsed();
    assert_eq!(*power.0.borrow(), vec!["sync", "power_off"]);
    // 0.6 s of power, 2 s grace, then the participant answered at once (well under the 3 s deadline).
    assert!(took < Duration::from_millis(4_500), "{took:?}");
    let seen = client.join().unwrap();
    assert_eq!(seen[0], "snapshot", "{seen:?}");
    assert!(
        seen.contains(&"event:shutdown_pending".to_string()),
        "{seen:?}"
    );
    assert!(seen.contains(&"prepare:power_loss".to_string()), "{seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
