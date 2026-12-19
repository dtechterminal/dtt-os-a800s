//! `dtt-supervisor [--config FILE]` runs the services (started by busybox init).
//! `dtt-supervisor [--config FILE] ctl status|restart NAME|start NAME|stop NAME|shutdown|reboot`
//! talks to a running supervisor over its control socket.

use std::path::PathBuf;

use dtt_supervisor::config::Config;
use dtt_supervisor::core::slot_from_cmdline;
use dtt_supervisor::recorder;
use dtt_supervisor::runtime;

// pub(crate): dtt/ (the camera's multi-call binary) includes this file as a module.
pub(crate) fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut path = PathBuf::from("/etc/dtt/services.toml");
    if args.first().map(String::as_str) == Some("--config") && args.len() >= 2 {
        path = PathBuf::from(&args[1]);
        args.drain(..2);
    }
    let config = match Config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dtt-supervisor: {e}");
            std::process::exit(2);
        }
    };
    if args.first().map(String::as_str) == Some("ctl") {
        let Some(op) = args.get(1) else {
            eprintln!(
                "usage: dtt-supervisor ctl status|restart NAME|start NAME|stop NAME [REASON...]|shutdown|reboot"
            );
            std::process::exit(2);
        };
        // `stop NAME REASON...`: the reason the screen shows while it is stopped.
        let reason = (op == "stop" && args.len() > 3).then(|| args[3..].join(" "));
        std::process::exit(runtime::ctl(
            &config.supervisor.socket,
            op,
            args.get(2).map(String::as_str),
            reason.as_deref(),
        ));
    }
    // cardv's file or recorderd's (supervisor/README.md "Recorder switch"); `ctl` above only
    // needs the socket, which both name.
    let (config, watch) = recorder::select(config);
    let cmdline = std::fs::read_to_string(&config.supervisor.cmdline).unwrap_or_default();
    let slot = slot_from_cmdline(&cmdline);
    std::process::exit(runtime::run(config, &slot, watch));
}
