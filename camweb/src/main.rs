//! camweb entry point: flags, logging, runtime, server.

use std::process::ExitCode;

use camweb::cli::{self, CliError};
use camweb::logx::log;
use camweb::server::{App, serve};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let prog = args.first().cloned().unwrap_or_else(|| "camweb".into());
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
        log(&format!(
            "camweb listening on {} (auth: {})",
            cfg.listen,
            !state.password.is_empty()
        ));
        serve(listener, App::new(state)).await;
        ExitCode::SUCCESS
    })
}
