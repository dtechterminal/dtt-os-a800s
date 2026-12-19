//! `recorderd` command line.
//!
//! ```text
//! recorderd run [--sd /mnt/mmc] [--data /data] [--socket /tmp/recorderd.sock]
//!               [--powerd /tmp/powerd.sock]
//! recorderd sim --sd DIR --data DIR [--media DIR] [--seconds N] [--speed X] [--socket PATH]
//!               [--powerd PATH] [--audio aac|pcm|none] [--capacity-mb N]
//!               [--impact SECONDS:G]... [--power-loss SECONDS]
//! recorderd recover --sd DIR
//! recorderd verify-log --data DIR
//! recorderd mi-probe [--lib DIR] [--sys-init]      (feature `sigmastar`, read-only)
//! recorderd hw-test [--seconds N] [--out DIR] [--lib DIR] [--no-iq]   (feature `sigmastar`)
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use recorderd::hal::PmuEvent;
use recorderd::ipc::{Ctx, Server, StillCache};
use recorderd::runner::{SimOptions, queue, run_merged};
use recorderd::simulation::{SimAudio, SimSpec, build};

fn usage() -> ExitCode {
    eprintln!(
        "usage: recorderd run|sim|recover|verify-log [options]\n\
         run         record on the camera (needs the SigmaStar backend)\n\
         sim         simulate the camera with ffmpeg-made media: --sd DIR --data DIR [--media DIR]\n\
                     [--seconds N] [--speed X] [--socket PATH] [--powerd PATH]\n\
                     [--audio aac|pcm|none]\n\
                     [--capacity-mb N] [--impact SECONDS:G]... [--power-loss SECONDS]\n\
         recover     run the boot-time recovery on a card: --sd DIR\n\
         verify-log  check the activity log: --data DIR\n\
         mi-probe    (sigmastar builds) read-only check of the MI structures: [--lib DIR]\n\
         hw-test     (sigmastar builds) bench capture of every stream, cardv stopped:\n\
                     [--seconds N] [--out DIR] [--no-iq]"
    );
    ExitCode::from(2)
}

struct Args(Vec<String>);

impl Args {
    fn value(&self, flag: &str) -> Option<String> {
        self.0
            .iter()
            .position(|a| a == flag)
            .and_then(|i| self.0.get(i + 1))
            .cloned()
    }
    fn values(&self, flag: &str) -> Vec<String> {
        self.0
            .windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].clone())
            .collect()
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first().cloned() else {
        return usage();
    };
    let a = Args(argv[1..].to_vec());
    let res = match cmd.as_str() {
        "run" => Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this build has no camera backend: the SigmaStar MI layer needs the SDK headers (README, \"SigmaStar integration\"); use `recorderd sim`",
        )),
        "sim" => sim(&a),
        #[cfg(feature = "sigmastar")]
        "mi-probe" => {
            let lib = a
                .value("--lib")
                .unwrap_or_else(|| recorderd::hal::sigmastar::dl::DEFAULT_LIB_DIR.into());
            recorderd::hal::sigmastar::probe::run(
                std::path::Path::new(&lib),
                a.0.iter().any(|x| x == "--sys-init"),
            )
            .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()))
        }
        #[cfg(feature = "sigmastar")]
        "hw-test" => {
            let mut cfg = recorderd::hal::sigmastar::BackendConfig::default();
            if let Some(l) = a.value("--lib") {
                cfg.lib_dir = l.into();
            }
            if a.0.iter().any(|x| x == "--no-iq") {
                cfg.front.iq_file = None;
            }
            let secs = a
                .value("--seconds")
                .and_then(|s| s.parse().ok())
                .unwrap_or(10);
            let out = a.value("--out").unwrap_or_else(|| "/tmp/hw-test".into());
            recorderd::hal::sigmastar::hwtest::run(cfg, secs, std::path::Path::new(&out))
                .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()))
        }
        "recover" => match a.value("--sd") {
            Some(sd) => recorderd::recovery::recover_card(&PathBuf::from(sd))
                .map(|r| println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default())),
            None => return usage(),
        },
        "verify-log" => match a.value("--data") {
            Some(d) => {
                let data = PathBuf::from(d);
                // Read-only: without a device key the signed checkpoints are not checked.
                let key = recorderd::identity::load(&data)
                    .ok()
                    .map(|i| i.device_key.public_key());
                recorderd::activity::verify_file(&data.join("activity.jsonl"), key.as_ref()).map(
                    |v| {
                        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    },
                )
            }
            None => return usage(),
        },
        _ => return usage(),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("recorderd: {e}");
            ExitCode::FAILURE
        }
    }
}

fn sim(a: &Args) -> std::io::Result<()> {
    let (Some(sd), Some(data)) = (a.value("--sd"), a.value("--data")) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "--sd and --data are required",
        ));
    };
    let media = a
        .value("--media")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("recorderd-sim-media"));
    let seconds: u64 = a
        .value("--seconds")
        .and_then(|s| s.parse().ok())
        .unwrap_or(150);
    let mut spec = SimSpec::small(&media, seconds);
    spec.audio = match a.value("--audio").as_deref() {
        Some("pcm") => SimAudio::Pcm,
        Some("none") => SimAudio::None,
        _ => SimAudio::Aac,
    };
    if let Some(mb) = a.value("--capacity-mb").and_then(|s| s.parse::<u64>().ok()) {
        spec.capacity = mb << 20;
    }
    for imp in a.values("--impact") {
        if let Some((t, g)) = imp.split_once(':')
            && let (Ok(t), Ok(g)) = (t.parse::<f64>(), g.parse::<f32>())
        {
            spec.impacts.push(((t * 1e6) as u64, g));
        }
    }
    if let Some(t) = a.value("--power-loss").and_then(|s| s.parse::<f64>().ok()) {
        spec.pmu
            .push(((t * 1e6) as u64, PmuEvent::PowerLossWarning));
    }
    let speed = a.value("--speed").and_then(|s| s.parse().ok());
    let wall = Instant::now();
    let mut env = build(&spec, &PathBuf::from(&sd), &PathBuf::from(&data))?;
    let (tx, rx) = queue();
    if let Some(p) = a.value("--powerd") {
        let clock: std::sync::Arc<dyn recorderd::hal::Clock> = env.clock.clone();
        recorderd::powerd::spawn(PathBuf::from(p), tx.clone(), clock);
    }
    let _server = match a.value("--socket") {
        Some(path) => {
            let stills = std::sync::Arc::new(StillCache::new(
                env.engine.jpeg(),
                env.engine.clock(),
                env.engine.shared.clone(),
            ));
            Some(Server::start(
                &PathBuf::from(path),
                Ctx {
                    tx,
                    bus: env.engine.bus.clone(),
                    live: env.engine.live.clone(),
                    stills,
                },
            )?)
        }
        None => {
            drop(tx);
            None
        }
    };
    let before = recorderd::sys::usage();
    let t0 = Instant::now();
    run_merged(
        &mut env.engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            speed,
            ..SimOptions::default()
        },
    )?;
    env.engine.shutdown();
    let after = recorderd::sys::usage();
    let run_s = t0.elapsed().as_secs_f64();
    let cpu = (after.user_s - before.user_s) + (after.sys_s - before.sys_s);
    let report = serde_json::json!({
        "simulated_s": seconds,
        "wall_s": (wall.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        "engine_wall_s": (run_s * 100.0).round() / 100.0,
        "engine_cpu_s": (cpu * 100.0).round() / 100.0,
        "cpu_per_simulated_s_pct": (cpu / seconds as f64 * 1e4).round() / 100.0,
        "max_rss_mib": (after.max_rss_bytes as f64 / 1048576.0 * 10.0).round() / 10.0,
        "counters": env.engine.counters,
        "manifests_signed": env.engine.manifests_signed(),
        "status": env.engine.status(),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_default()
    );
    Ok(())
}
