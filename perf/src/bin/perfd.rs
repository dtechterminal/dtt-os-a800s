//! `perfd`: the Performance daemon (perf/README.md).
//!
//! ```text
//! perfd [run] [--sd DIR] [--socket P] [--gps-socket P] [--recorder-socket P|none]
//!             [--powerd-socket P|none] [--settings F|none]
//!             [--accel on|off] [--sidecars on|off] [--clock-offset-s N]
//! perfd sim [--gps-socket P] [--speed X]     a simulated chip and mux (host development)
//! perfd gps [--gps-socket P] [--rate 2|5|10] [--seconds N]
//!           [--mode M | --alternate M1,M2 --every S] [--log FILE.csv]
//!                                             fix rate, satellites and validity once a second;
//!                                             cycles constellation modes and logs a CSV row a
//!                                             second for comparing them on a drive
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
        "usage: perfd [run|sim|gps] [--sd D] [--socket P] [--gps-socket P] [--recorder-socket P|none] [--powerd-socket P|none] [--accel on|off] [--sidecars on|off] [--clock-offset-s N] [--speed X] [--rate HZ] [--seconds N] [--mode M] [--alternate M1,M2] [--every S] [--log F]"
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
    let mut modes = Vec::new();
    let mut every = 60u64;
    let mut log = None;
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
            "settings" => o.settings = (v != "none").then(|| PathBuf::from(v)),
            "powerd-socket" => o.powerd_socket = (v != "none").then(|| PathBuf::from(v)),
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
            "mode" => modes = vec![v.clone()],
            "alternate" => modes = v.split(',').map(str::to_string).collect(),
            "every" => match v.parse() {
                Ok(n) => every = n,
                Err(_) => return usage(),
            },
            "log" => log = Some(PathBuf::from(v)),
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
        "gps" => gps(
            &o.gps_socket,
            &GpsOpts {
                rate,
                seconds,
                modes,
                every,
                log,
            },
        ),
        _ => usage(),
    }
}

/// `perfd gps` options.
struct GpsOpts {
    rate: u32,
    seconds: u64,
    /// Constellation modes to cycle through (`chip`, a name from `perf::mux::MODES` or 1–7);
    /// empty leaves the mode alone.
    modes: Vec<String>,
    /// Seconds per mode when cycling.
    every: u64,
    /// CSV log (one row a second) for comparing modes on a drive.
    log: Option<PathBuf>,
}

/// The argument `mode` takes on the GPS socket for a name, a number or `chip`.
fn mux_mode_arg(m: &str) -> Option<String> {
    if m == "chip" {
        return Some("chip".into());
    }
    perf::mux::mode_number(m)
        .or_else(|| m.parse().ok().filter(|n| (1..=7).contains(n)))
        .map(|n| n.to_string())
}

/// The mux's current constellation mode number from `status`, when one was set.
fn mux_constellation(s: &mut UnixStream) -> Option<String> {
    s.write_all(b"status\n").ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut l = String::new();
    BufReader::new(&*s).read_line(&mut l).ok()?;
    let v: serde_json::Value = serde_json::from_str(&l).ok()?;
    v["data"]["constellation"].as_u64().map(|n| n.to_string())
}

const SYSTEMS: [(usize, &str); 4] = [(1, "gps"), (2, "glo"), (3, "gal"), (4, "bds")];

/// Prints one line a second: fixes, valid, satellites, HDOP, accuracy, bytes and lines, and
/// with `--log` writes a CSV row too, including satellites used and in view per system and
/// the seconds since the last mode switch until the first valid fix (`ttf_s`).
fn gps(sock: &std::path::Path, o: &GpsOpts) -> ExitCode {
    for m in &o.modes {
        if mux_mode_arg(m).is_none() {
            eprintln!("perfd gps: unknown mode {m}");
            return ExitCode::from(2);
        }
    }
    let mut s = match UnixStream::connect(sock) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("perfd gps: {}: {e}", sock.display());
            return ExitCode::FAILURE;
        }
    };
    let mut log = match &o.log {
        Some(p) => match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!("perfd gps: {}: {e}", p.display());
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    if let Some(f) = log.as_mut() {
        let mut h = String::from("unix_s,mode,fixes,valid,sats,hdop,acc_m,ttf_s");
        for (_, n) in SYSTEMS {
            h.push_str(&format!(",used_{n}"));
        }
        for (_, n) in SYSTEMS {
            h.push_str(&format!(",view_{n}"));
        }
        let _ = writeln!(f, "{h}");
    }
    // The mode to restore afterwards: what the mux last sent (`constellation`), else `chip`.
    let restore = if o.modes.is_empty() {
        None
    } else {
        mux_constellation(&mut s)
    };
    let mut cmd = String::from("subscribe\n");
    if o.rate > 0 {
        cmd.push_str(&format!("rate {}\n", o.rate));
    }
    if s.write_all(cmd.as_bytes()).is_err() {
        return ExitCode::FAILURE;
    }
    let mut w = match s.try_clone() {
        Ok(w) => w,
        Err(_) => return ExitCode::FAILURE,
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
    let mut r = BufReader::new(s);
    let mut asm = Assembler::default();
    let start = Instant::now();
    let mut next = start + Duration::from_secs(1);
    let (mut fixes, mut valid, mut bytes, mut lines) = (0u32, 0u32, 0usize, 0u32);
    let mut last = None;
    // Mode cycling: index into `o.modes`, when it was switched, and the first valid fix after.
    let mut mode_i = None::<usize>;
    let mut switched = start;
    let mut ttf: Option<f64> = None;
    let every = Duration::from_secs(o.every.max(1));
    println!("s mode fixes valid sats hdop acc_m bytes lines");
    while start.elapsed() < Duration::from_secs(o.seconds) && !STOP.load(Ordering::Relaxed) {
        if !o.modes.is_empty() && (mode_i.is_none() || switched.elapsed() >= every) {
            let i = mode_i.map_or(0, |i| (i + 1) % o.modes.len());
            if mode_i != Some(i) {
                let arg = mux_mode_arg(&o.modes[i]).unwrap_or_default();
                if w.write_all(format!("mode {arg}\n").as_bytes()).is_err() {
                    return ExitCode::FAILURE;
                }
                ttf = None;
            }
            mode_i = Some(i);
            switched = Instant::now();
        }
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
                    if f.valid && ttf.is_none() {
                        ttf = Some(switched.elapsed().as_secs_f64());
                    }
                    last = Some(f);
                }
            } else if !l.trim().is_empty() {
                eprintln!("{}", l.trim());
            }
        }
        if Instant::now() >= next {
            let f = last.as_ref();
            let mode = mode_i.map_or("-", |i| o.modes[i].as_str());
            let sats = f
                .and_then(|f| f.satellites)
                .map_or("-".into(), |v| v.to_string());
            let hdop = f.and_then(|f| f.hdop).map_or("-".into(), |v| v.to_string());
            let acc = f
                .and_then(|f| f.acc_m)
                .map_or("-".into(), |v| format!("{v:.1}"));
            println!(
                "{} {mode} {fixes} {valid} {sats} {hdop} {acc} {bytes} {lines}",
                start.elapsed().as_secs(),
            );
            if let Some(file) = log.as_mut() {
                let unix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let blank = |v: String| if v == "-" { String::new() } else { v };
                let mut row = format!(
                    "{unix},{mode},{fixes},{valid},{},{},{},{}",
                    blank(sats),
                    blank(hdop),
                    blank(acc),
                    ttf.map_or(String::new(), |t| format!("{t:.1}")),
                );
                for (k, _) in SYSTEMS {
                    row.push_str(&format!(",{}", f.map_or(0, |f| f.used[k])));
                }
                for (k, _) in SYSTEMS {
                    row.push_str(&format!(",{}", f.map_or(0, |f| f.in_view[k])));
                }
                let _ = writeln!(file, "{row}");
            }
            (fixes, valid, bytes, lines) = (0, 0, 0, 0);
            next += Duration::from_secs(1);
        }
    }
    // Leave the mux in the mode it was in (`chip` re-sends the power-on mode).
    if !o.modes.is_empty() {
        let _ = w.write_all(format!("mode {}\n", restore.as_deref().unwrap_or("chip")).as_bytes());
    }
    ExitCode::SUCCESS
}
