//! The `powerd` command line, shared by the `powerd` binary and the camera's multicall
//! `shell powerd …` (shell feature `powerd`, which keeps the slot under the stock bootcmd read).
//!
//! ```text
//! powerd [run] [--socket PATH] [--settings PATH] [--config PATH] [--root DIR]
//!              [--watchdog PATH|none] [--pmu-watchdog VALUE]
//! powerd probe [--root DIR] [--watch]   print every sensor value, read-only (Phase 0)
//! powerd sim SCRIPT                     run a scenario through the decision core
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use crate::clock::{Clock, DOWNLOAD_LOCK};
use crate::daemon::{Daemon, PowerConfig};
use crate::heat::HeatConfig;
use crate::hw::{self, DevWatchdog, InitPowerOff, PmuWatchdog, SysfsSensors, Watchdog};
use crate::run::{Parts, run};
use crate::settings::Settings;

/// `--config` file: thresholds and timing (JSON).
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

/// Runs the command line `args` (without the program name).
pub fn main(args: &[String]) -> ExitCode {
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
            match crate::sim::run_script(&text, Settings::default()) {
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
            eprintln!(
                "powerd: heat power-off above {} °C (NTC) for more than {} checks{}",
                cfg.heat.shutdown_c,
                cfg.heat.shutdown_samples,
                match (cfg.power.stock_recorder, cfg.power.stock_power_off) {
                    (true, false) => {
                        "; stock recorder (Phase 1): no parking, ignition or power-loss shutdown"
                    }
                    (true, true) => {
                        "; stock recorder (Phase 1): power-off on power loss, low battery and ignition off, no parking"
                    }
                    _ =>
                        "; recorderd: parking, ignition and power-loss shutdown (prepare_shutdown first)",
                }
            );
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
                clock: Some(Clock::new(&root, DOWNLOAD_LOCK)),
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
