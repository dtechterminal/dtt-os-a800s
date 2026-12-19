//! `speedcamd run [--dir D] [--gps-socket S] [--audio cardv|recorderd] [--fifo F]
//! [--ring-dir R] [--stock-store F] [--audio-socket S] [--feed-socket S|none]
//! [--sim-track FILE|bench [--volume-min]]` (speedcam/README.md).
//! On the camera: an applet of `dtt`, started by the supervisor. `--sim-track` and
//! `--volume-min` are for a bench test by hand only (speedcam/README.md "Bench test").

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use speedcam::daemon::{Opts, run, wake_from_signal};
use speedcam::player::{Output, RECORDERD_AUDIO};

const USAGE: &str = "usage: speedcamd run [--dir /data/speedcams] [--gps-socket /tmp/gps.sock] \
[--audio cardv|recorderd] [--fifo /tmp/cardv_fifo] [--ring-dir /tmp/dtt-speedcam] \
[--stock-store /tmp/cgi_config.bin] [--audio-socket /tmp/recorderd-audio.sock] \
[--feed-socket /tmp/speedcam.sock|none] [--sim-track FILE|bench [--volume-min]]";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
    wake_from_signal();
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    match it.next().map(String::as_str) {
        Some("run") => {}
        _ => return Err(USAGE.into()),
    }
    let (mut fifo, mut ring, mut store) = (
        "/tmp/cardv_fifo".to_string(),
        None,
        speedcam::player::STOCK_STORE.to_string(),
    );
    let mut socket = RECORDERD_AUDIO.to_string();
    let mut audio = "cardv".to_string();
    let mut track = None;
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--dir" => o.dir = val()?.into(),
            "--gps-socket" => o.gps_socket = val()?.into(),
            "--audio" => audio = val()?,
            "--fifo" => fifo = val()?,
            "--ring-dir" => ring = Some(val()?),
            "--stock-store" => store = val()?,
            "--audio-socket" => socket = val()?,
            "--feed-socket" => {
                let v = val()?;
                o.feed_socket = (v != "none").then(|| v.into());
            }
            "--sim-track" => track = Some(val()?),
            "--volume-min" => o.volume_min = true,
            _ => return Err(format!("unknown argument {a}\n{USAGE}")),
        }
    }
    // A bench run by hand (as root) keeps out of the service's ring directory, which belongs
    // to user speedcam.
    let ring = ring.unwrap_or_else(|| {
        if track.is_some() {
            "/tmp/dtt-speedcam-bench".into()
        } else {
            "/tmp/dtt-speedcam".into()
        }
    });
    o.output = match audio.as_str() {
        "cardv" => Output::Cardv {
            fifo: fifo.into(),
            ring: ring.into(),
            stock_store: Some(store.into()),
        },
        "recorderd" => Output::Recorderd {
            socket: socket.into(),
        },
        _ => return Err(format!("--audio cardv|recorderd\n{USAGE}")),
    };
    if o.volume_min && track.is_none() {
        return Err("--volume-min is for a bench run only (with --sim-track)".into());
    }
    if let Some(t) = track {
        let text = if t == "bench" {
            speedcam::sim::bench_track()
        } else {
            std::fs::read_to_string(&t).map_err(|e| format!("{t}: {e}"))?
        };
        o.sim = Some(speedcam::sim::parse(&text).map_err(|e| format!("{t}: {e}"))?);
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
    // SAFETY: the handler stores to an atomic and makes one write(2).
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    eprintln!("speedcamd: started ({})", opts.output.name());
    match run(opts, &STOP) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("speedcamd: {e}");
            ExitCode::FAILURE
        }
    }
}
