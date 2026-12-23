//! camweb entry point: flags, logging, runtime, server.

use std::process::ExitCode;

use camweb::cli::{self, CliError};
use camweb::logx::log;
use camweb::server::{App, serve};

// pub(crate): dtt/ (the camera's multi-call binary) includes this file as a module.
pub(crate) fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let prog = args.first().cloned().unwrap_or_else(|| "camweb".into());
    if args.get(1).map(String::as_str) == Some("rearfix") {
        return camweb::rearfix::run(&args[2..]);
    }
    if args.get(1).map(String::as_str) == Some("mapstore") {
        return camweb::mapstore::run(&args[2..]);
    }
    let cfg = match cli::parse(&args[1..]) {
        Ok(c) => c,
        Err(CliError::Help) => {
            eprint!("{}", cli::usage(&prog));
            return ExitCode::SUCCESS;
        }
        Err(CliError::Bad(msg)) => {
            eprint!("{msg}\n{}", cli::usage(&prog));
            return ExitCode::from(2);
        }
    };
    if !cfg.ctl.is_empty() {
        let path = camweb::local_paths(&cfg).0;
        return match camweb::ctl::send(&path, &cfg.ctl) {
            Ok(reply) => {
                match (cfg.ctl.trim(), camweb::ctl::render_pair_open(&reply)) {
                    ("pair-open", Some(text)) => print!("{text}"),
                    _ => print!("{reply}"),
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                ExitCode::FAILURE
            }
        };
    }
    if !cfg.log.is_empty()
        && let Ok(f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&cfg.log)
    {
        camweb::logx::set_output(f);
    }

    // One event-loop thread; SD-card, nvconf and FIFO work goes to a small
    // blocking pool so a slow card never stalls live streams.
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(8)
        .thread_stack_size(256 << 10)
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            log(&format!("runtime: {e}"));
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(async {
        let state = match camweb::build_state(&cfg) {
            Ok(s) => s,
            Err(e) => {
                log(&e);
                return ExitCode::FAILURE;
            }
        };
        let listener = match camweb::bind(&cfg.listen) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("listen tcp {}: {e}", cfg.listen));
                return ExitCode::FAILURE;
            }
        };
        camweb::start_background(&state, &cfg);
        log(&format!(
            "camweb listening on {} (API v1, features: {})",
            cfg.listen,
            state.v1.cfg.features.join(",")
        ));
        let server = serve(listener, App::new(state.clone()));
        let term = async {
            use tokio::signal::unix::{SignalKind, signal};
            let (Ok(mut t), Ok(mut i)) = (
                signal(SignalKind::terminate()),
                signal(SignalKind::interrupt()),
            ) else {
                return std::future::pending().await;
            };
            tokio::select! {
                _ = t.recv() => {}
                _ = i.recv() => {}
            }
        };
        tokio::select! {
            _ = server => {}
            _ = term => {
                // API.md §5: 1001 when camweb restarts.
                state
                    .v1
                    .lock()
                    .hub
                    .close_all(dtt_core::events::close_code::GOING_AWAY);
                let st = state.clone();
                let _ = tokio::task::spawn_blocking(move || st.v1.flush_last_seen()).await;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                log("camweb stopping");
            }
        }
        ExitCode::SUCCESS
    })
}
