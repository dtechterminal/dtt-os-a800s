//! `dtt-updater`: the camera side of the updater (updater/README.md).
//!
//! ```text
//! dtt-updater [--layout FILE] verify PACKAGE
//! dtt-updater [--layout FILE] install PACKAGE [--no-reboot]
//! dtt-updater [--layout FILE] status
//! dtt-updater [--layout FILE] boot-check
//! dtt-updater [--layout FILE] confirm
//! dtt-updater [--layout FILE] arm --slot-a-len N --slot-a-sha256 HEX [--mtdparts S] [--extra ARGS]
//! dtt-updater [--layout FILE] boot-script          print the U-Boot variables `arm` writes
//! dtt-updater [--layout FILE] serve [--idle-exit-s N]   the socket camweb uses (supervised,
//!                                                       on demand: exits 0 after N s idle)
//! dtt-updater [--layout FILE] mtd-perms            mdev helper (env MDEV, ACTION)
//! ```
//! Output is one JSON object per line; exit status 0 on success, 1 on failure,
//! 2 on a usage error.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dtt_updater::control::{ServiceControl, SupervisorClient};
use dtt_updater::env::FwEnvTool;
use dtt_updater::error::{Code, Result, UpdateError, err};
use dtt_updater::flash::{MtdFlash, sysfs_partition};
use dtt_updater::guard;
use dtt_updater::install::{BootReport, Outcome, Updater};
use dtt_updater::keys::Keyring;
use dtt_updater::layout::Layout;
use dtt_updater::slots;
use dtt_updater::state::{FileState, ReleaseInfo, StateStore};
use serde_json::json;

/// A trial boot must have every critical service up this long before it is confirmed.
const CONFIRM_UPTIME_S: u64 = 60;
/// If that has not happened this long after boot, reboot (uses up a try).
const CONFIRM_DEADLINE_S: u64 = 300;

struct Ctx {
    layout: Layout,
    flash: MtdFlash,
    env: FwEnvTool,
    state: FileState,
    services: SupervisorClient,
    release: ReleaseInfo,
    cmdline: String,
}

impl Ctx {
    fn load(layout_path: &Path) -> Result<Ctx> {
        let layout = Layout::load(layout_path)?;
        let release: ReleaseInfo =
            serde_json::from_slice(&std::fs::read(&layout.paths.release)?)
                .map_err(|e| UpdateError::new(Code::Io, format!("release.json: {e}")))?;
        let cmdline = std::fs::read_to_string(&layout.paths.cmdline).unwrap_or_default();
        Ok(Ctx {
            state: FileState {
                path: layout.paths.state.clone(),
            },
            layout,
            flash: MtdFlash::default(),
            env: FwEnvTool::default(),
            services: SupervisorClient::default(),
            release,
            cmdline,
        })
    }

    fn updater(&mut self) -> Updater<'_> {
        Updater {
            layout: self.layout.clone(),
            keyring: Keyring::built_in(),
            flash: &mut self.flash,
            env: &mut self.env,
            state: &mut self.state,
            services: &mut self.services,
            release: self.release.clone(),
            cmdline: self.cmdline.clone(),
            max_window: dtt_updater::delta::DEFAULT_MAX_WINDOW,
        }
    }
}

// pub(crate): dtt/ (the camera's multi-call binary) includes this file as a module.
pub(crate) fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut layout = PathBuf::from("/etc/dtt/layout.toml");
    if args.first().map(String::as_str) == Some("--layout") && args.len() >= 2 {
        layout = PathBuf::from(&args[1]);
        args.drain(..2);
    }
    let Some(cmd) = args.first().cloned() else {
        usage()
    };
    let rest = &args[1..];
    let result = match cmd.as_str() {
        "mtd-perms" => mtd_perms(&layout),
        "boot-script" => Layout::load(&layout).map(|l| {
            for (k, v) in slots::boot_script(&l) {
                println!("{k}={v}");
            }
        }),
        _ => Ctx::load(&layout).and_then(|mut ctx| run(&mut ctx, &cmd, rest)),
    };
    if let Err(e) = result {
        println!(
            "{}",
            json!({"ok": false, "code": e.code.as_str(), "error": e.message})
        );
        std::process::exit(1);
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: dtt-updater [--layout FILE] verify|install|status|boot-check|confirm|arm|boot-script|serve|mtd-perms ..."
    );
    std::process::exit(2)
}

fn flag(rest: &[String], name: &str) -> Option<String> {
    rest.iter()
        .position(|a| a == name)
        .and_then(|i| rest.get(i + 1))
        .cloned()
}

fn run(ctx: &mut Ctx, cmd: &str, rest: &[String]) -> Result<()> {
    match cmd {
        "verify" => {
            let path = rest
                .first()
                .ok_or_else(|| UpdateError::new(Code::Io, "verify PACKAGE"))?;
            let mut f = std::fs::File::open(path)?;
            let v = ctx.updater().verify(&mut f)?;
            let m = &v.package.manifest;
            println!(
                "{}",
                json!({"ok": true, "state": "verified", "version": m.version, "counter": m.counter,
                "key_id": v.package.key_id, "components": m.components.iter().map(|c| &c.name).collect::<Vec<_>>()})
            );
            Ok(())
        }
        "install" => {
            let path = rest
                .first()
                .ok_or_else(|| UpdateError::new(Code::Io, "install PACKAGE"))?;
            let no_reboot = rest.iter().any(|a| a == "--no-reboot");
            let mut f = std::fs::File::open(path)?;
            let outcome = ctx.updater().install(&mut f, &mut |s, p| {
                println!(
                    "{}",
                    json!({"event": "progress", "state": s, "progress_pct": p})
                );
            })?;
            report_outcome(ctx, outcome, no_reboot)
        }
        "status" => {
            println!("{}", status_json(ctx)?);
            Ok(())
        }
        "boot-check" => {
            let r = ctx.updater().boot_check()?;
            println!("{}", json!({"ok": true, "boot": format!("{r:?}")}));
            Ok(())
        }
        "confirm" => {
            let done = ctx.updater().confirm()?;
            println!("{}", json!({"ok": true, "confirmed": done}));
            Ok(())
        }
        "arm" => {
            let len = flag(rest, "--slot-a-len")
                .and_then(|v| parse_num(&v))
                .ok_or_else(|| UpdateError::new(Code::Io, "--slot-a-len N"))?;
            let sha = flag(rest, "--slot-a-sha256")
                .ok_or_else(|| UpdateError::new(Code::Io, "--slot-a-sha256 HEX"))?;
            let mtdparts = flag(rest, "--mtdparts");
            let extra = flag(rest, "--extra").unwrap_or_else(|| "panic=5".into());
            let changed = ctx.updater().arm(len, &sha, mtdparts.as_deref(), &extra)?;
            println!("{}", json!({"ok": true, "armed": true, "changed": changed}));
            Ok(())
        }
        "serve" => {
            let idle = match flag(rest, "--idle-exit-s") {
                Some(v) => v
                    .parse()
                    .map_err(|_| UpdateError::new(Code::Io, "--idle-exit-s N"))?,
                None => 0,
            };
            serve(ctx, idle)
        }
        _ => usage(),
    }
}

fn parse_num(s: &str) -> Option<u64> {
    match s.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

fn report_outcome(ctx: &mut Ctx, outcome: Outcome, no_reboot: bool) -> Result<()> {
    match outcome {
        Outcome::Restarted(names) => {
            println!(
                "{}",
                json!({"ok": true, "state": "idle", "restarted": names})
            );
            Ok(())
        }
        Outcome::RebootRequired(slot) => {
            println!(
                "{}",
                json!({"ok": true, "state": "restarting", "trial_slot": slot.letter()})
            );
            if !no_reboot {
                ctx.services.reboot()?;
            }
            Ok(())
        }
    }
}

fn status_json(ctx: &mut Ctx) -> Result<serde_json::Value> {
    let mut u = ctx.updater();
    let (counter, floor, env, st) = u.counters()?;
    let bs = slots::BootStatus::read(&env, &u.cmdline);
    let addons: serde_json::Map<_, _> = u
        .addons()?
        .into_iter()
        .map(|(n, v)| (n, v.into()))
        .collect();
    Ok(json!({"ok": true,
        "current": {"version": if st.version.is_empty() { u.release.version.clone() } else { st.version.clone() }, "counter": counter},
        "floor": floor, "armed": bs.armed, "running_slot": bs.running.letter(), "confirmed_slot": bs.confirmed.letter(),
        "trial": bs.trial.map(|(s, n)| format!("{}{n}", s.letter())), "pending": st.pending, "addons": addons, "code": st.last_error}))
}

// ---------------------------------------------------------------------------
// serve: one JSON request per line on the socket, for camweb (API.md §11).
// {"op":"status"} | {"op":"verify","path":P} | {"op":"install","path":P} | {"op":"confirm"}
// | {"op":"remove_addon","name":N}
// install streams {"event":"progress",...} lines, then one result line.

/// `idle_exit_s` > 0: exit 0 once no trial waits for confirmation and no request has come in
/// for that long (the supervisor runs the updater on demand; updater/README.md "On demand").
fn serve(ctx: &mut Ctx, idle_exit_s: u64) -> Result<()> {
    // Boot check first, then confirm a trial in the background of the loop.
    let report = ctx.updater().boot_check()?;
    eprintln!("dtt-updater: boot check: {report:?}");
    let trial = matches!(report, BootReport::Trial(_));
    if !trial {
        // A marker left without a pending install (a cut between the two writes) would
        // start the updater on every boot.
        let st = ctx.state.load()?;
        ctx.state.sync_marker(&st)?;
    }
    let booted = Instant::now();
    let mut last_activity = Instant::now();

    let sock = ctx.layout.paths.socket.clone();
    if let Some(d) = sock.parent() {
        std::fs::create_dir_all(d)?;
    }
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    restrict_socket(&sock)?;
    listener.set_nonblocking(true)?;
    let mut confirmed = !trial;
    loop {
        if !confirmed {
            if ctx
                .services
                .critical_healthy(CONFIRM_UPTIME_S)
                .unwrap_or(false)
            {
                confirmed = ctx.updater().confirm().is_ok();
                eprintln!("dtt-updater: trial slot confirmed: {confirmed}");
                last_activity = Instant::now();
            } else if booted.elapsed() > Duration::from_secs(CONFIRM_DEADLINE_S) {
                eprintln!("dtt-updater: trial slot not healthy in time, rebooting");
                let _ = ctx.services.reboot();
                confirmed = true; // stop asking; the supervisor reboots us
            }
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = handle(ctx, stream);
                last_activity = Instant::now();
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if confirmed
                    && idle_exit_s > 0
                    && last_activity.elapsed() >= Duration::from_secs(idle_exit_s)
                {
                    // Clients that find no socket ask the supervisor to start us again.
                    let _ = std::fs::remove_file(&sock);
                    eprintln!("dtt-updater: idle for {idle_exit_s} s, exiting");
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(500))
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn restrict_socket(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    if let Some(gid) = group_id("dtt-update") {
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: plain chown(2) on a path we just created; uid -1 keeps the owner.
        unsafe { libc::chown(c.as_ptr(), u32::MAX as libc::uid_t, gid) };
    }
    Ok(())
}

fn handle(ctx: &mut Ctx, stream: UnixStream) -> Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut line = String::new();
    BufReader::new((&stream).take(4096)).read_line(&mut line)?;
    let mut out = &stream;
    let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
    let reply = match req["op"].as_str() {
        Some("status") => status_json(ctx),
        Some("confirm") => ctx
            .updater()
            .confirm()
            .map(|d| json!({"ok": true, "confirmed": d})),
        Some("remove_addon") => ctx
            .updater()
            .remove_addon(req["name"].as_str().unwrap_or(""))
            .map(|()| json!({"ok": true})),
        Some(op @ ("verify" | "install")) => staged_path(ctx, req["path"].as_str()).and_then(|p| {
            let mut f = std::fs::File::open(&p)?;
            if op == "verify" {
                let v = ctx.updater().verify(&mut f)?;
                Ok(json!({"ok": true, "state": "verified", "version": v.package.manifest.version}))
            } else {
                let outcome = ctx.updater().install(&mut f, &mut |s, pct| {
                    let _ = writeln!(
                        out,
                        "{}",
                        json!({"event": "progress", "state": s, "progress_pct": pct})
                    );
                })?;
                match outcome {
                    Outcome::Restarted(n) => {
                        Ok(json!({"ok": true, "state": "idle", "restarted": n}))
                    }
                    Outcome::RebootRequired(s) => {
                        let _ = writeln!(
                            out,
                            "{}",
                            json!({"ok": true, "state": "restarting", "trial_slot": s.letter()})
                        );
                        ctx.services.reboot()?;
                        Ok(serde_json::Value::Null)
                    }
                }
            }
        }),
        _ => err(Code::BadManifest, "unknown op"),
    };
    let v = match reply {
        Ok(serde_json::Value::Null) => return Ok(()),
        Ok(v) => v,
        Err(e) => json!({"ok": false, "code": e.code.as_str(), "error": e.message}),
    };
    writeln!(out, "{v}")?;
    Ok(())
}

/// A package path is accepted only inside a staging directory (no `..`, no
/// symlink out): camweb cannot make the updater read anything else.
fn staged_path(ctx: &Ctx, p: Option<&str>) -> Result<PathBuf> {
    let p = p.ok_or_else(|| UpdateError::new(Code::BadManifest, "path missing"))?;
    let real = std::fs::canonicalize(p)?;
    for dir in &ctx.layout.paths.staging {
        if let Ok(d) = std::fs::canonicalize(dir)
            && real.starts_with(&d)
            && real.is_file()
        {
            return Ok(real);
        }
    }
    err(Code::Refused, "package is not in a staging directory")
}

fn group_id(name: &str) -> Option<libc::gid_t> {
    let text = std::fs::read_to_string("/etc/group").ok()?;
    text.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next()? == name).then_some(())?;
        f.nth(1)?.parse().ok()
    })
}

// ---------------------------------------------------------------------------
// mtd-perms: mdev runs this for every mtdN / mtdblockN node (os/board/a800s/
// rootfs_overlay/etc/mdev.conf). Decides by the partition's sysfs name.

/// Linux's MTD character device major (include/uapi/linux/major.h): mtdN is minor 2N,
/// its read-only twin mtdNro is 2N+1.
const MTD_CHAR_MAJOR: u32 = 90;

/// Sets the block layer's read-only flag on a block device node (BLKROSET, then
/// BLKROGET to confirm). Writes through it then fail with EPERM, even for root.
#[cfg(target_os = "linux")]
fn block_set_read_only(node: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // include/uapi/linux/fs.h: _IO(0x12, 93) and _IO(0x12, 94).
    const BLKROSET: libc::c_ulong = 0x125D;
    const BLKROGET: libc::c_ulong = 0x125E;
    let f = std::fs::File::open(node)?;
    let on: libc::c_int = 1;
    // SAFETY: BLKROSET reads one int from the pointer, which outlives the call.
    if unsafe { libc::ioctl(f.as_raw_fd(), BLKROSET as _, &on) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut ro: libc::c_int = 0;
    // SAFETY: BLKROGET writes one int through the pointer, which outlives the call.
    if unsafe { libc::ioctl(f.as_raw_fd(), BLKROGET as _, &mut ro) } != 0 || ro != 1 {
        return Err(std::io::Error::other("BLKROGET does not report read-only"));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn block_set_read_only(_node: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("BLKROSET is Linux-only"))
}

fn mtd_perms(layout_path: &Path) -> Result<()> {
    let dev = std::env::var("MDEV").map_err(|_| UpdateError::new(Code::Io, "MDEV not set"))?;
    if std::env::var("ACTION").as_deref() == Ok("remove") {
        return Ok(());
    }
    let (index, block) = if let Some(n) = dev.strip_prefix("mtdblock") {
        (n.parse::<u32>().ok(), true)
    } else if let Some(n) = dev.strip_prefix("mtd") {
        (n.parse::<u32>().ok(), false)
    } else {
        (None, false)
    };
    let Some(index) = index else { return Ok(()) };
    let info = sysfs_partition(Path::new("/sys/class/mtd"), index)?;
    let node = Path::new("/dev").join(&dev);
    let env = guard::is_env_partition(&info);
    let protected = guard::is_forbidden_name(&info.name) && !env
        || info
            .offset
            .is_some_and(|o| guard::overlaps_boot_chain(o, info.size));
    if protected {
        // No writable node for the boot chain or KEY_CUST, but the stock vendor code
        // keeps the read access it has on stock firmware (the stock UI reads KEY_CUST
        // through /dev/mtdblock9; camera, 19 Dec 2026).
        // Block node: kept, root-only, with the block layer's read-only flag
        // (BLKROSET), so the kernel refuses every write through it with EPERM. If the
        // flag cannot be set, the node goes.
        if block {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o400))?;
            if let Err(e) = block_set_read_only(&node) {
                std::fs::remove_file(&node)?;
                eprintln!(
                    "mtd-perms: removed {} ({}): cannot make it read-only: {e}",
                    node.display(),
                    info.name
                );
                return Ok(());
            }
            eprintln!("mtd-perms: {} is read-only ({})", node.display(), info.name);
            return Ok(());
        }
        // Char node: replaced by the partition's read-only minor (mtdNro, 2N+1) at the
        // same path, root-only; the kernel refuses any write through it, even for root.
        std::fs::remove_file(&node)?;
        let c = std::ffi::CString::new(node.as_os_str().as_encoded_bytes()).expect("path");
        // `as _`: makedev takes u32 on Linux and i32 on the macOS host the tests run on.
        let dev = libc::makedev(MTD_CHAR_MAJOR as _, (2 * index + 1) as _);
        // SAFETY: mknod(2) of a char device at a path we just removed; we run as root here.
        if unsafe { libc::mknod(c.as_ptr(), libc::S_IFCHR | 0o400, dev) } != 0 {
            return Err(UpdateError::new(
                Code::Io,
                format!(
                    "mknod {}: {}",
                    node.display(),
                    std::io::Error::last_os_error()
                ),
            ));
        }
        eprintln!("mtd-perms: {} is read-only ({})", node.display(), info.name);
        return Ok(());
    }
    let writable: Vec<String> = match Layout::load(layout_path) {
        Ok(l) => l
            .writable_partitions()
            .iter()
            .map(|s| s.to_string())
            .collect(),
        Err(_) => vec![],
    };
    if !block
        && (env || writable.contains(&info.name))
        && let Some(gid) = group_id("mtdw")
    {
        let c = std::ffi::CString::new(node.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: chown(2) on a device node mdev just created; we run as root here.
        unsafe { libc::chown(c.as_ptr(), 0, gid) };
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o660))?;
    }
    Ok(())
}
