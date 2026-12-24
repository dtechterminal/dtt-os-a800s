//! `navd`: the navigation add-on's program (README.md). The supervisor runs it on demand.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dtt_navd::server::{Cfg, serve};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn main() {
    let mut socket = PathBuf::from(dtt_navd::SOCKET);
    let mut maps = PathBuf::from(dtt_navd::MAPS);
    let mut busy = PathBuf::from("/tmp/nav/route.bin");
    let mut idle = 0u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let v = args.next();
        match (a.as_str(), v) {
            ("--socket", Some(v)) => socket = v.into(),
            ("--maps", Some(v)) => maps = v.into(),
            ("--busy-file", Some(v)) => busy = v.into(),
            ("--idle-exit-s", Some(v)) if v.parse::<u64>().is_ok() => idle = v.parse().unwrap(),
            _ => {
                eprintln!(
                    "usage: navd [--socket S] [--maps DIR] [--busy-file F] [--idle-exit-s N]"
                );
                std::process::exit(2);
            }
        }
    }
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(sig, on_signal as *const () as libc::sighandler_t) };
    }
    let idle = (idle > 0).then(|| Duration::from_secs(idle));
    if let Err(e) = serve(&socket, &Cfg::new(maps), idle, &busy, &STOP) {
        eprintln!("navd: {}: {e}", socket.display());
        std::process::exit(1);
    }
}
