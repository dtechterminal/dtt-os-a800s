//! `powerd` on the camera.
//!
//! ```text
//! powerd [run] [--socket PATH] [--settings PATH] [--config PATH] [--root DIR]
//!              [--watchdog PATH|none] [--pmu-watchdog VALUE]
//! powerd probe [--root DIR] [--watch]   print every sensor value, read-only (Phase 0)
//! powerd sim SCRIPT                     run a scenario through the decision core
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use powerd::daemon::{Daemon, PowerConfig};
use powerd::heat::HeatConfig;
use powerd::hw::{self, DevWatchdog, InitPowerOff, PmuWatchdog, SysfsSensors, Watchdog};
use powerd::run::{Parts, run};
use powerd::settings::Settings;

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Config {
    heat: HeatConfig,
    power: PowerConfig,
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: powerd [run|probe [--watch]|sim SCRIPT] [--socket P] [--settings P] [--config P] [--root D] [--watchdog P|none] [--pmu-watchdog V]"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = Vec::new();
    let mut socket = PathBuf::from("/tmp/powerd.sock");
    let mut settings_path = PathBuf::from("/data/powerd.json");
    let mut config: Option<PathBuf> = None;
    let mut root = PathBuf::from("/");
    let mut watchdog = Some(PathBuf::from("/dev/watchdog"));
    let mut pmu: Option<String> = None;
    let mut watch = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--watch" {
            watch = true;
            i += 1;
            continue;
        }
        if let Some(f) = a.strip_prefix("--") {
            let Some(v) = args.get(i + 1) else {
                return usage();
            };
            match f {
                "socket" => socket = v.into(),
                "settings" => settings_path = v.into(),
                "config" => config = Some(v.into()),
                "root" => root = v.into(),
                "watchdog" => watchdog = (v != "none").then(|| v.into()),
                "pmu-watchdog" => pmu = Some(v.clone()),
                _ => return usage(),
            }
            i += 2;
        } else {
            pos.push(a.to_string());
            i += 1;
        }
    }
    match pos.first().map(String::as_str).unwrap_or("run") {
        "probe" => loop {
            print!("{}", hw::probe(&root));
            if !watch {
                return ExitCode::SUCCESS;
            }
            println!();
            std::thread::sleep(std::time::Duration::from_millis(250));
        },
        "sim" => {
            let Some(p) = pos.get(1) else { return usage() };
            let text = match std::fs::read_to_string(p) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{p}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match powerd::sim::run_script(&text, Settings::default()) {
                Ok(lines) => {
                    for l in lines {
                        println!("{l}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "run" => {
            let cfg: Config = match &config {
                Some(p) => match std::fs::read_to_string(p).map(|t| serde_json::from_str(&t)) {
                    Ok(Ok(c)) => c,
                    _ => {
                        eprintln!("powerd: bad config {}", p.display());
                        return ExitCode::FAILURE;
                    }
                },
                None => Config::default(),
            };
            let mut watchdogs: Vec<Box<dyn Watchdog>> = Vec::new();
            if let Some(w) = &watchdog {
                match DevWatchdog::open(w) {
                    Ok(d) => watchdogs.push(Box::new(d)),
                    Err(e) => eprintln!("powerd: watchdog {}: {e}", w.display()),
                }
            }
            if let Some(v) = &pmu {
                watchdogs.push(Box::new(PmuWatchdog::new(&root, v)));
            }
            let parts = Parts {
                daemon: Daemon::new(Settings::load(&settings_path), cfg.heat, cfg.power),
                sensors: Box::new(SysfsSensors::new(&root)),
                watchdogs,
                power: Box::new(InitPowerOff),
                socket,
                settings_path: Some(settings_path),
                exit_after_off: false,
            };
            match run(parts) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("powerd: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => usage(),
    }
}
