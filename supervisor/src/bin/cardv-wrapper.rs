//! `cardv-wrapper`: runs the stock recorder (`cardv`) under dtt-supervisor in
//! Phase 1 (PLAN §9: stock `cardv` still records). Replaced by `recorderd` in Phase 2.
//!
//! ```text
//! cardv-wrapper [--bringup SCRIPT] [--marker FILE] [--fifo PATH --stop-cmd TEXT]
//!               [--grace-s N] [--share-group NAME [--share PATH]... [--share-ro PATH]...]
//!               [--gps-mux [--gps-uart /dev/ttyS3] [--gps-socket /tmp/gps.sock]]
//!               [--persist RAM_STORE:FLASH_STORE]...
//!               -- /path/to/cardv ARGS...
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
//! 4. `--share`: cardv (root) creates its control FIFO, the nvconf semaphore and
//!    the RAM settings stores with mode 0600 or 0644, after it starts. Every
//!    second, each listed path that exists, is owned by root and is a regular
//!    file or FIFO gets group `--share-group` and group read and write.
//!    `--share-ro` paths (the battery chip's NTC attribute) get group read and
//!    lose group write. Symbolic links are skipped. The paths are in sticky
//!    directories (/tmp, /dev/shm) or sysfs, so once a root-owned file is seen
//!    nobody but root can swap it before the change (docs/CAMERA-ISSUES.md A4, A5).
//! 5. `--gps-mux` (proposed, DECISIONS D20): before cardv starts, the GPS UART is
//!    moved aside and cardv gets a pty at its path, fed by a mux thread that also
//!    serves `/tmp/gps.sock` to the Performance daemon (perf::muxd). If the setup
//!    fails, cardv gets the real UART as before. The UART node is put back when
//!    the wrapper exits.
//! 6. `--persist`: saves the stock settings store from RAM to flash once it has stopped
//!    changing (about a second) and is complete, by temporary file and rename, so a setting
//!    changed from the phone survives a power cycle (`dtt_supervisor::nvpersist`, A43).

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);
static MUX_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

struct Opts {
    bringup: Option<PathBuf>,
    marker: PathBuf,
    fifo: Option<PathBuf>,
    stop_cmd: Option<String>,
    grace_s: u64,
    share_gid: Option<u32>,
    share: Vec<PathBuf>,
    share_ro: Vec<PathBuf>,
    gps: Option<perf::muxd::Config>,
    persist: Vec<String>,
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
    let all = |n: &str| -> Vec<PathBuf> {
        opts.windows(2)
            .filter(|w| w[0] == n)
            .map(|w| PathBuf::from(&w[1]))
            .collect()
    };
    if cmd.is_empty() {
        return Err("no cardv command".into());
    }
    let (share, share_ro) = (all("--share"), all("--share-ro"));
    let share_gid = match get("--share-group") {
        Some(g) => Some(group_id(&g).ok_or_else(|| format!("no group {g}"))?),
        None if share.is_empty() && share_ro.is_empty() => None,
        None => return Err("--share needs --share-group".into()),
    };
    Ok(Opts {
        bringup: get("--bringup").map(PathBuf::from),
        marker: get("--marker")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/run/dtt/vendor-bringup.done".into()),
        fifo: get("--fifo").map(PathBuf::from),
        stop_cmd: get("--stop-cmd"),
        grace_s: get("--grace-s").and_then(|v| v.parse().ok()).unwrap_or(5),
        share_gid,
        share,
        share_ro,
        persist: opts
            .windows(2)
            .filter(|w| w[0] == "--persist")
            .map(|w| w[1].clone())
            .collect(),
        gps: opts.iter().any(|a| a == "--gps-mux").then(|| {
            let mut c = perf::muxd::Config::default();
            if let Some(u) = get("--gps-uart") {
                c.moved = PathBuf::from(format!("{u}.dtt-uart"));
                c.uart = u.into();
            }
            if let Some(s) = get("--gps-socket") {
                c.socket = s.into();
            }
            c
        }),
        cmd,
    })
}

/// Shares the GPS with cardv (module documentation, step 5).
fn start_mux(cfg: &perf::muxd::Config) -> Option<JoinHandle<()>> {
    match perf::muxd::setup(cfg) {
        perf::muxd::Mode::Pty(p) => {
            eprintln!(
                "cardv-wrapper: GPS mux: {} -> {}",
                cfg.uart.display(),
                p.slave_path.display()
            );
            match perf::muxd::Mux::from_pty(p, &cfg.socket) {
                Ok(mut m) => Some(std::thread::spawn(move || m.run(&MUX_STOP))),
                Err(e) => {
                    eprintln!("cardv-wrapper: GPS mux socket: {e}; cardv gets the UART");
                    perf::muxd::restore(cfg);
                    None
                }
            }
        }
        perf::muxd::Mode::Direct(why) => {
            eprintln!("cardv-wrapper: GPS mux off ({why}); cardv gets the UART");
            None
        }
    }
}

/// Stops the mux, puts the UART back and exits.
fn finish(code: i32, gps: &Option<perf::muxd::Config>, mux: Option<JoinHandle<()>>) -> ! {
    if let Some(t) = mux {
        MUX_STOP.store(true, Ordering::Relaxed);
        let _ = t.join();
    }
    if let Some(cfg) = gps {
        perf::muxd::restore(cfg);
    }
    std::process::exit(code)
}

// pub(crate): dtt/ (the camera's multi-call binary) includes this file as a module.
pub(crate) fn main() {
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
    let mux = o.gps.as_ref().and_then(start_mux);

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
            finish(1, &o.gps, mux);
        }
    };
    let pid = child.id() as libc::pid_t;
    let mut persist: Vec<dtt_supervisor::nvpersist::Persist> = o
        .persist
        .iter()
        .filter_map(|a| {
            let p = dtt_supervisor::nvpersist::Persist::parse(a);
            if p.is_none() {
                eprintln!("cardv-wrapper: --persist {a}: want RAM_STORE:FLASH_STORE");
            }
            p
        })
        .collect();

    let mut stop_started: Option<Instant> = None;
    let mut termed = false;
    let mut tick = 0u32;
    loop {
        if let Some(gid) = o.share_gid
            && tick.is_multiple_of(10)
        {
            for p in &o.share {
                share(p, gid, true);
            }
            for p in &o.share_ro {
                share(p, gid, false);
            }
        }
        if tick.is_multiple_of(10) && stop_started.is_none() {
            for p in &mut persist {
                match p.check() {
                    Ok(true) => eprintln!(
                        "cardv-wrapper: saved {} to {}",
                        p.live.display(),
                        p.persisted.display()
                    ),
                    Ok(false) => {}
                    Err(e) => eprintln!("cardv-wrapper: saving {}: {e}", p.live.display()),
                }
            }
        }
        tick = tick.wrapping_add(1);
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
            finish(
                if stop_started.is_some() {
                    0
                } else {
                    code.max(1)
                },
                &o.gps,
                mux,
            );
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

/// The gid of `name` in /etc/group.
fn group_id(name: &str) -> Option<u32> {
    group_id_in(&std::fs::read_to_string("/etc/group").ok()?, name)
}

fn group_id_in(table: &str, name: &str) -> Option<u32> {
    table.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() >= 3 && f[0] == name)
            .then(|| f[2].parse().ok())
            .flatten()
    })
}

/// The mode `path` should have: group read (and write with `write`), group
/// write removed without it. Other bits are kept.
fn shared_mode(mode: u32, write: bool) -> u32 {
    if write {
        mode | 0o060
    } else {
        (mode | 0o040) & !0o020
    }
}

/// Gives a root-owned file or FIFO group `gid` (module documentation, step 4).
fn share(path: &std::path::Path, gid: u32, write: bool) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return;
    };
    let ft = m.file_type();
    let fifo = {
        use std::os::unix::fs::FileTypeExt;
        ft.is_fifo()
    };
    if m.uid() != 0 || !(ft.is_file() || fifo) {
        return;
    }
    let perm = m.mode() & 0o7777;
    let want = shared_mode(perm, write);
    if m.gid() == gid && perm == want {
        return;
    }
    if m.gid() != gid
        && let Err(e) = std::os::unix::fs::lchown(path, None, Some(gid))
    {
        eprintln!("cardv-wrapper: chgrp {}: {e}", path.display());
        return;
    }
    if perm != want
        && let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(want))
    {
        eprintln!("cardv-wrapper: chmod {}: {e}", path.display());
        return;
    }
    eprintln!(
        "cardv-wrapper: {} shared with gid {gid} ({want:o})",
        path.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_lookup() {
        let t = "root:x:0:\ncardv-ctl:x:1007:camweb\nnetd-ctl:x:1008:camweb\n";
        assert_eq!(group_id_in(t, "cardv-ctl"), Some(1007));
        assert_eq!(group_id_in(t, "netd-ctl"), Some(1008));
        assert_eq!(group_id_in(t, "cardv"), None);
    }

    #[test]
    fn modes() {
        assert_eq!(shared_mode(0o600, true), 0o660);
        assert_eq!(shared_mode(0o644, true), 0o664);
        assert_eq!(shared_mode(0o660, false), 0o640);
        assert_eq!(shared_mode(0o600, false), 0o640);
        assert_eq!(shared_mode(0o444, false), 0o444);
    }
}
