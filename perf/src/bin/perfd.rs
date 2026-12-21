//! `perfd`: the Performance daemon (perf/README.md).
//!
//! ```text
//! perfd run [--sd DIR] [--socket P] [--gps-socket P] [--recorder-socket P|none]
//!             [--powerd-socket P|none] [--settings F|none] [--socket-mode 660 --socket-group G]
//!             [--accel on|off] [--sidecars on|off] [--clock-offset-s N] [--zone-file P|none] [--idle-exit-s N]
//!                                             the daemon; `run` is required: a bare `perfd`
//!                                             prints usage (it once started the daemon against
//!                                             cardv's mux when only a check was meant).
//!                                             --idle-exit-s: exit 0 after N s with no hold,
//!                                             test or lap session (on demand; subscribed
//!                                             clients alone do not keep it)
//! perfd ctl [--socket P] COMMAND...          sends one command (CONTRACTS "perfd socket") to
//!                                             a running perfd, prints its reply line; exit 1
//!                                             when perfd is not there or says `ok: false`
//! perfd sim [--gps-socket P] [--speed X]     a simulated chip and mux (host development)
//! perfd gps [--gps-socket P] [--rate 2|5|10|20|25] [--seconds N]
//!           [--mode M | --alternate M1,M2 --every S] [--log FILE.csv] [--pcas BODY]...
//!                                             fix rate, satellites and validity once a second;
//!                                             cycles constellation modes and logs a CSV row a
//!                                             second for comparing them on a drive; 20 and
//!                                             25 are the mux's GPS-only high-rate profile
//!                                             (`rate N gps`), put back when perfd exits
//! perfd mux [--uart /dev/ttyS3] [--gps-socket P] [--seconds N]
//!                                             a GPS mux of its own on the plain UART, for checks
//!                                             while cardv is stopped: the chip to 115200 baud,
//!                                             serves the socket, puts back 2 Hz, cardv's
//!                                             sentences and the chip's mode at the end (at most
//!                                             --seconds, default 150: a stopped cardv resets the
//!                                             board after 300 s)
//! perfd accel [--rate HZ] [--seconds N]      MC3413 read rate: distinct samples a second,
//!                                             transfer time, errors (read only)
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
        "usage: perfd run|ctl|sim|gps|mux|accel [--uart P] [--sd D] [--socket P] [--gps-socket P] [--recorder-socket P|none] [--powerd-socket P|none] [--socket-mode OCT] [--socket-group G] [--accel on|off] [--sidecars on|off] [--clock-offset-s N] [--zone-file P|none] [--idle-exit-s N] [--speed X] [--rate HZ] [--seconds N] [--mode M] [--alternate M1,M2] [--every S] [--log F] [--pcas BODY]"
    );
    ExitCode::from(2)
}

// pub(crate): dtt/ (the camera's multi-call binary) includes this file as a module.
pub(crate) fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Opts::default();
    let mut pos = Vec::new();
    let mut speed = 1.0;
    let mut rate = 0u32;
    let mut seconds = 10u64;
    let mut modes = Vec::new();
    let mut every = 60u64;
    let mut log = None;
    let mut pcas = Vec::new();
    let mut uart = PathBuf::from("/dev/ttyS3");
    let mut seconds_given = false;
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
            "socket-mode" => match u32::from_str_radix(v, 8) {
                Ok(m) => o.socket_mode = m,
                Err(_) => return usage(),
            },
            "socket-group" => o.socket_group = Some(v.clone()),
            "zone-file" => o.zone_file = (v != "none").then(|| PathBuf::from(v)),
            "clock-offset-s" => match v.parse() {
                Ok(n) => o.clock_offset_s = n,
                Err(_) => return usage(),
            },
            "idle-exit-s" => match v.parse() {
                Ok(n) => o.idle_exit_s = n,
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
                Ok(n) => {
                    seconds = n;
                    seconds_given = true;
                }
                Err(_) => return usage(),
            },
            "uart" => uart = v.into(),
            "mode" => modes = vec![v.clone()],
            "alternate" => modes = v.split(',').map(str::to_string).collect(),
            "every" => match v.parse() {
                Ok(n) => every = n,
                Err(_) => return usage(),
            },
            "log" => log = Some(PathBuf::from(v)),
            "pcas" => pcas.push(v.clone()),
            _ => return usage(),
        }
        i += 2;
    }
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(sig, on_stop as *const () as libc::sighandler_t) };
    }
    let Some(cmd) = pos.first() else {
        return usage();
    };
    match cmd.as_str() {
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
        "ctl" if pos.len() > 1 => ctl(&o.socket, &pos[1..].join(" ")),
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
        "accel" => accel(rate, seconds),
        "mux" => mux(
            uart,
            o.gps_socket,
            if seconds_given { seconds } else { 150 },
        ),
        "gps" => gps(
            &o.gps_socket,
            &GpsOpts {
                rate,
                seconds,
                modes,
                every,
                log,
                pcas,
            },
        ),
        _ => usage(),
    }
}

/// `perfd ctl`: one command line to perfd's socket, its one reply line to stdout.
fn ctl(socket: &std::path::Path, cmd: &str) -> ExitCode {
    let run = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(socket)?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        writeln!(s, "{cmd}")?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line)?;
        Ok(line)
    };
    match run() {
        Ok(line) => {
            print!("{line}");
            let ok = serde_json::from_str::<serde_json::Value>(&line)
                .is_ok_and(|v| v["ok"] == true || v["type"] == "snapshot");
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("perfd ctl: {}: {e}", socket.display());
            ExitCode::FAILURE
        }
    }
}

/// `perfd mux`: [`perf::muxd::standalone`] until a signal or `seconds`, then
/// [`perf::muxd::Mux::put_back`].
fn mux(uart: PathBuf, socket: PathBuf, seconds: u64) -> ExitCode {
    let cfg = perf::muxd::Config {
        uart,
        socket,
        ..perf::muxd::Config::default()
    };
    let mut m = match perf::muxd::standalone(&cfg) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("perfd mux: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "perfd mux: {} at 115200 baud, serving {} for at most {seconds} s",
        cfg.uart.display(),
        cfg.socket.display()
    );
    let end = Instant::now() + Duration::from_secs(seconds);
    while !STOP.load(Ordering::Relaxed) && Instant::now() < end {
        if m.step(200) {
            std::thread::sleep(perf::muxd::CHIP_BATCH);
        }
    }
    m.put_back();
    ExitCode::SUCCESS
}

/// Measures how fast the MC3413 can be read next to cardv's driver: polls the sample registers
/// at `hz` (default 200) and prints, once a second, reads, distinct samples (new data; the rest
/// are repeats of the chip's last sample), errors and transfer times. Never writes a register.
#[cfg(target_os = "linux")]
fn accel(hz: u32, seconds: u64) -> ExitCode {
    let mut chip = match perf::accel::i2c::Chip::open(perf::accel::BUS, perf::accel::ADDR) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("perfd accel: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "config: ±{} g, {} bits, {} Hz, wake {}",
        chip.cfg.range_g, chip.cfg.bits, chip.cfg.rate_hz, chip.cfg.wake
    );
    let period = Duration::from_secs_f64(1.0 / f64::from(if hz == 0 { 200 } else { hz }));
    let start = Instant::now();
    let mut next = start + Duration::from_secs(1);
    let (mut reads, mut distinct, mut errors) = (0u32, 0u32, 0u32);
    let (mut us_sum, mut us_max) = (0u128, 0u128);
    let mut last = None;
    let (mut tot_reads, mut tot_distinct, mut tot_errors) = (0u64, 0u64, 0u64);
    println!("s reads distinct errors mean_us max_us split");
    while start.elapsed() < Duration::from_secs(seconds) && !STOP.load(Ordering::Relaxed) {
        let t = Instant::now();
        match chip.sample() {
            Ok(a) => {
                let us = t.elapsed().as_micros();
                us_sum += us;
                us_max = us_max.max(us);
                reads += 1;
                if last != Some(a) {
                    distinct += 1;
                    last = Some(a);
                }
            }
            Err(e) => {
                errors += 1;
                if errors <= 3 {
                    eprintln!("read: {e}");
                }
            }
        }
        if Instant::now() >= next {
            println!(
                "{} {reads} {distinct} {errors} {} {us_max} {}",
                start.elapsed().as_secs(),
                us_sum / u128::from(reads.max(1)),
                chip.split
            );
            tot_reads += u64::from(reads);
            tot_distinct += u64::from(distinct);
            tot_errors += u64::from(errors);
            (reads, distinct, errors, us_sum, us_max) = (0, 0, 0, 0, 0);
            next += Duration::from_secs(1);
        }
        std::thread::sleep(period.saturating_sub(t.elapsed()));
    }
    let secs = start.elapsed().as_secs_f64().max(1e-3);
    println!(
        "total: {tot_reads} reads, {:.1} distinct samples/s, {tot_errors} errors",
        tot_distinct as f64 / secs
    );
    ExitCode::SUCCESS
}

#[cfg(not(target_os = "linux"))]
fn accel(_: u32, _: u64) -> ExitCode {
    eprintln!("perfd accel: Linux only (the camera's i2c-dev)");
    ExitCode::FAILURE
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
    /// Probes sent once at the start (`pcas` on the mux socket: `PCAS06,n`, `PCAS04,n`).
    pcas: Vec<String>,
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
    let restore = if o.modes.is_empty() && o.pcas.is_empty() {
        None
    } else {
        mux_constellation(&mut s)
    };
    let mut cmd = String::from("subscribe\n");
    if o.rate > 0 {
        let profile = if perf::mux::is_high_rate(o.rate) {
            " gps"
        } else {
            ""
        };
        cmd.push_str(&format!("rate {}{profile}\n", o.rate));
    }
    for p in &o.pcas {
        cmd.push_str(&format!("pcas {p}\n"));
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
    // RMC sentences a second: the chip's epoch rate, with or without a fix.
    let mut rmc = 0u32;
    let mut last = None;
    // Mode cycling: index into `o.modes`, when it was switched, and the first valid fix after.
    let mut mode_i = None::<usize>;
    let mut switched = start;
    let mut ttf: Option<f64> = None;
    let every = Duration::from_secs(o.every.max(1));
    println!("s mode rmc fixes valid sats hdop acc_m bytes lines");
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
                // Receiver text (identity replies, antenna state) is worth seeing as is.
                if l.get(3..6) == Some("TXT") {
                    eprintln!("{}", l.trim());
                }
                bytes += n + 1;
                lines += 1;
                rmc += u32::from(l.get(3..6) == Some("RMC"));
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
                "{} {mode} {rmc} {fixes} {valid} {sats} {hdop} {acc} {bytes} {lines}",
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
            (fixes, valid, bytes, lines, rmc) = (0, 0, 0, 0, 0);
            next += Duration::from_secs(1);
        }
    }
    // The mux's own view of the run (measured rate, profile, what cardv got), on stderr.
    if w.write_all(b"status\n").is_ok() {
        let end = Instant::now() + Duration::from_secs(1);
        while Instant::now() < end {
            let mut l = String::new();
            if matches!(r.read_line(&mut l), Ok(n) if n > 0) && l.starts_with("{\"data\"") {
                eprintln!("mux: {}", l.trim());
                break;
            }
        }
    }
    // Leave the mux in the mode it was in (`chip` re-sends the power-on mode).
    if !o.modes.is_empty() || !o.pcas.is_empty() {
        let _ = w.write_all(format!("mode {}\n", restore.as_deref().unwrap_or("chip")).as_bytes());
    }
    ExitCode::SUCCESS
}
