//! `cardv-wrapper`: runs the stock recorder (`cardv`) under dtt-supervisor in
//! Phase 1 (PLAN §9: stock `cardv` still records). Replaced by `recorderd` in Phase 2.
//!
//! ```text
//! cardv-wrapper [--bringup SCRIPT] [--marker FILE] [--fifo PATH --stop-cmd TEXT]
//!               [--grace-s N] -- /path/to/cardv ARGS...
//! ```
//!
//! 1. Vendor bring-up, once per boot: runs `SCRIPT` with `/bin/sh` (kernel modules,
//!    device nodes, ISP paths) unless `--marker` exists, then creates the marker.
//!    The script is generated from the owner's own firmware when the vendor
//!    image is built (os/README.md "Vendor image"); it is not in this repo.
//! 2. Starts cardv in its own process group, so the supervisor's stop signal
//!    reaches only this wrapper, which then stops cardv in order: the FIFO
//!    stop command (if configured), `--grace-s` seconds, SIGTERM, 3 s, SIGKILL.
//! 3. Exits with cardv's status when cardv exits; the supervisor restarts it.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

struct Opts {
    bringup: Option<PathBuf>,
    marker: PathBuf,
    fifo: Option<PathBuf>,
    stop_cmd: Option<String>,
    grace_s: u64,
    cmd: Vec<String>,
}

fn parse() -> Result<Opts, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let sep = args
        .iter()
        .position(|a| a == "--")
        .ok_or("missing -- before the cardv command")?;
    let (opts, cmd) = (&args[..sep], args[sep + 1..].to_vec());
    let get = |n: &str| {
        opts.iter()
            .position(|a| a == n)
            .and_then(|i| opts.get(i + 1))
            .cloned()
    };
    if cmd.is_empty() {
        return Err("no cardv command".into());
    }
    Ok(Opts {
        bringup: get("--bringup").map(PathBuf::from),
        marker: get("--marker")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/run/dtt/vendor-bringup.done".into()),
        fifo: get("--fifo").map(PathBuf::from),
        stop_cmd: get("--stop-cmd"),
        grace_s: get("--grace-s").and_then(|v| v.parse().ok()).unwrap_or(5),
        cmd,
    })
}

fn main() {
    let o = match parse() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("cardv-wrapper: {e}");
            std::process::exit(2);
        }
    };
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(sig, on_stop as *const () as libc::sighandler_t) };
    }

    if let Some(script) = &o.bringup
        && !o.marker.exists()
    {
        eprintln!("cardv-wrapper: vendor bring-up {}", script.display());
        match Command::new("/bin/sh").arg(script).status() {
            Ok(s) if s.success() => {
                if let Some(d) = o.marker.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(&o.marker, b"");
            }
            other => {
                eprintln!("cardv-wrapper: bring-up failed: {other:?}");
                std::process::exit(1);
            }
        }
    }
    if STOP.load(Ordering::Relaxed) {
        std::process::exit(0);
    }

    let mut cmd = Command::new(&o.cmd[0]);
    cmd.args(&o.cmd[1..]);
    // SAFETY: setpgid and prctl are async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            #[cfg(target_os = "linux")]
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGTERM as libc::c_ulong,
                0,
                0,
                0,
            );
            Ok(())
        });
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cardv-wrapper: {}: {e}", o.cmd[0]);
            std::process::exit(1);
        }
    };
    let pid = child.id() as libc::pid_t;

    let mut stop_started: Option<Instant> = None;
    let mut termed = false;
    loop {
        let mut status = 0;
        // SAFETY: waitpid on our child.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            let code = if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                128 + libc::WTERMSIG(status)
            };
            eprintln!("cardv-wrapper: cardv exited ({code})");
            std::process::exit(if stop_started.is_some() {
                0
            } else {
                code.max(1)
            });
        }
        if STOP.load(Ordering::Relaxed) {
            let started = *stop_started.get_or_insert_with(|| {
                eprintln!("cardv-wrapper: stopping cardv");
                if let (Some(f), Some(c)) = (&o.fifo, &o.stop_cmd) {
                    send_fifo(f, c);
                } else {
                    // SAFETY: signal our child's group.
                    unsafe { libc::kill(-pid, libc::SIGTERM) };
                }
                Instant::now()
            });
            let waited = started.elapsed();
            if !termed && waited > Duration::from_secs(o.grace_s) {
                // SAFETY: signal our child's group.
                unsafe { libc::kill(-pid, libc::SIGTERM) };
                termed = true;
            }
            if waited > Duration::from_secs(o.grace_s + 3) {
                // SAFETY: signal our child's group.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Writes one command line to the stock control FIFO without blocking if
/// nobody reads it (CONTRACTS "Stock control FIFO").
fn send_fifo(path: &std::path::Path, text: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(mut f) => {
            let _ = writeln!(f, "{text}");
        }
        Err(e) => eprintln!("cardv-wrapper: {}: {e}", path.display()),
    }
}
