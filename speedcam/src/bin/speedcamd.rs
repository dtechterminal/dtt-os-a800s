//! `speedcamd run [--dir D] [--gps-socket S] [--fifo F] [--ring-dir R] [--stock-store F]
//! [--feed-socket S|none]`
//! (speedcam/README.md). On the camera: an applet of `dtt`, started by the supervisor.

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use speedcam::daemon::{Opts, run};

const USAGE: &str = "usage: speedcamd run [--dir /data/speedcams] [--gps-socket /tmp/gps.sock] \
[--fifo /tmp/cardv_fifo] [--ring-dir /tmp/dtt-speedcam] [--stock-store /tmp/cgi_config.bin] \
[--feed-socket /tmp/speedcam.sock|none]";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    match it.next().map(String::as_str) {
        Some("run") => {}
        _ => return Err(USAGE.into()),
    }
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--dir" => o.dir = val()?.into(),
            "--gps-socket" => o.gps_socket = val()?.into(),
            "--fifo" => o.fifo = val()?.into(),
            "--ring-dir" => o.ring_dir = val()?.into(),
            "--stock-store" => o.stock_store = val()?.into(),
            "--feed-socket" => {
                let v = val()?;
                o.feed_socket = (v != "none").then(|| v.into());
            }
            _ => return Err(format!("unknown argument {a}\n{USAGE}")),
        }
    }
    Ok(o)
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match parse(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !STOP.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            stop.store(true, Ordering::Relaxed);
        })
    };
    eprintln!("speedcamd: started");
    let r = run(opts, stop.clone());
    stop.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("speedcamd: {e}");
            ExitCode::FAILURE
        }
    }
}
