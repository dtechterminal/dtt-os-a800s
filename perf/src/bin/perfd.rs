//! `perfd`: the Performance daemon (perf/README.md).
//!
//! ```text
//! perfd [run] [--sd DIR] [--socket P] [--gps-socket P] [--recorder-socket P|none]
//!             [--accel on|off] [--sidecars on|off] [--clock-offset-s N]
//! perfd sim [--gps-socket P] [--speed X]     a simulated chip and mux (host development)
//! perfd gps [--gps-socket P] [--rate 2|5|10] [--seconds N]
//!                                             fix rate, satellites and validity once a second
//! ```

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use perf::daemon::{Daemon, Opts};
use perf::nmea::Assembler;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: perfd [run|sim|gps] [--sd D] [--socket P] [--gps-socket P] [--recorder-socket P|none] [--accel on|off] [--sidecars on|off] [--clock-offset-s N] [--speed X] [--rate HZ] [--seconds N]"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Opts::default();
    let mut pos = Vec::new();
    let mut speed = 1.0;
    let mut rate = 0u32;
    let mut seconds = 10u64;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let Some(f) = a.strip_prefix("--") else {
            pos.push(a.to_string());
            i += 1;
            continue;
        };
        let Some(v) = args.get(i + 1) else {
            return usage();
        };
        let on = v == "on";
        match f {
            "sd" => o.sd = v.into(),
            "socket" => o.socket = v.into(),
            "gps-socket" => o.gps_socket = v.into(),
            "recorder-socket" => o.recorder_socket = (v != "none").then(|| PathBuf::from(v)),
            "accel" => o.accel = on,
            "sidecars" => o.sidecars = on,
            "clock-offset-s" => match v.parse() {
                Ok(n) => o.clock_offset_s = n,
                Err(_) => return usage(),
            },
            "speed" => match v.parse() {
                Ok(n) => speed = n,
                Err(_) => return usage(),
            },
            "rate" => match v.parse() {
                Ok(n) => rate = n,
                Err(_) => return usage(),
            },
            "seconds" => match v.parse() {
                Ok(n) => seconds = n,
                Err(_) => return usage(),
            },
            _ => return usage(),
        }
        i += 2;
    }
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(sig, on_stop as *const () as libc::sighandler_t) };
    }
    match pos.first().map(String::as_str).unwrap_or("run") {
        "run" => match Daemon::new(o) {
            Ok(mut d) => {
                d.run(&STOP);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("perfd: {e}");
                ExitCode::FAILURE
            }
        },
        "sim" => {
            let stop = Arc::new(AtomicBool::new(false));
            let sim = match perf::sim::spawn(&o.gps_socket, speed, stop.clone()) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("perfd sim: {e}");
                    return ExitCode::FAILURE;
                }
            };
            eprintln!("perfd sim: serving {} at {speed}x", o.gps_socket.display());
            while !STOP.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(200));
            }
            stop.store(true, Ordering::Relaxed);
            let _ = sim.thread.join();
            ExitCode::SUCCESS
        }
        "gps" => gps(&o.gps_socket, rate, seconds),
        _ => usage(),
    }
}

/// Prints one line a second: fixes, valid, satellites, HDOP, accuracy, bytes and lines.
fn gps(sock: &std::path::Path, rate: u32, seconds: u64) -> ExitCode {
    let mut s = match UnixStream::connect(sock) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("perfd gps: {}: {e}", sock.display());
            return ExitCode::FAILURE;
        }
    };
    let mut cmd = String::from("subscribe\n");
    if rate > 0 {
        cmd.push_str(&format!("rate {rate}\n"));
    }
    if s.write_all(cmd.as_bytes()).is_err() {
        return ExitCode::FAILURE;
    }
    let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
    let mut r = BufReader::new(s);
    let mut asm = Assembler::default();
    let start = Instant::now();
    let mut next = start + Duration::from_secs(1);
    let (mut fixes, mut valid, mut bytes, mut lines) = (0u32, 0u32, 0usize, 0u32);
    let mut last = None;
    println!("s fixes valid sats hdop acc_m bytes lines");
    while start.elapsed() < Duration::from_secs(seconds) && !STOP.load(Ordering::Relaxed) {
        let mut l = String::new();
        if let Ok(n) = r.read_line(&mut l)
            && n > 0
        {
            if l.starts_with('$') {
                bytes += n + 1;
                lines += 1;
                if let Some(f) = asm.push(l.trim()) {
                    fixes += 1;
                    valid += u32::from(f.valid);
                    last = Some(f);
                }
            } else if !l.trim().is_empty() {
                eprintln!("{}", l.trim());
            }
        }
        if Instant::now() >= next {
            let f = last.as_ref();
            println!(
                "{} {fixes} {valid} {} {} {} {bytes} {lines}",
                start.elapsed().as_secs(),
                f.and_then(|f| f.satellites)
                    .map_or("-".into(), |v| v.to_string()),
                f.and_then(|f| f.hdop).map_or("-".into(), |v| v.to_string()),
                f.and_then(|f| f.acc_m)
                    .map_or("-".into(), |v| format!("{v:.1}")),
            );
            (fixes, valid, bytes, lines) = (0, 0, 0, 0);
            next += Duration::from_secs(1);
        }
    }
    ExitCode::SUCCESS
}
