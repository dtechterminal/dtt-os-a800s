//! `netd` command line. See README.md.

use std::io::Write as _;
use std::net::Ipv4Addr;
#[cfg(feature = "stopgap")]
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use netd::caps::{Capabilities, DriverCaps, HostapdCaps, ProbePaths};
use netd::daemon::{Config, Netd};
use netd::firewall::{self, Policy, Role};
use netd::hostapd::{self, HotspotParams, HotspotPrefs};
use netd::identity::Mac;
use netd::passphrase::Passphrase;
#[cfg(feature = "stopgap")]
use netd::stopgap;
use netd::sys::{RealSys, Sys};
use netd::{dhcp, ipc};
use serde_json::{Value, json};

const USAGE: &str = "\
netd: DTT OS network daemon for the 70mai A800S

  netd run [OPTIONS]                    run the daemon (hotspot, home Wi-Fi, mDNS, firewall, socket)
  netd ctl [--socket PATH] CMD|JSON     send one request, e.g. `netd ctl hotspot` or
                                        `netd ctl '{\"v\":1,\"cmd\":\"rotate\",\"apply_in_s\":0}'`
  netd caps [--hostapd P] [--wpa-supplicant P] [--iw P]   detected capabilities as JSON
  netd render [--iw-list FILE] [--sae] [--pmf] [--conntrack]   print generated configs (example identity)
  netd passphrase                       print a new passphrase (CONTRACTS format)

run options: --data DIR (/data/netd) --run DIR (/run/netd) --socket PATH (<run>/netd.sock)
  --socket-mode OCTAL (600) --hotspot-iface IF (wlan0) --home-iface IF (wlan1; = hotspot iface
  without AP+station support) --hotspot-ip IP (192.168.1.1) --port N (8080) --channel N (36)
  --fallback-channel N (6) --country CC --no-wpa3 --no-firewall --tool-dir DIR
  --hostapd P --wpa-supplicant P --iw P --ip P --udhcpd P --udhcpc P --udhcpc-script P

Exit status: 0 ok, 1 failure, 2 usage error.";

/// Shown after [`USAGE`] by a build that has the command.
const USAGE_STOPGAP: &str = if cfg!(feature = "stopgap") {
    "\n\n  netd stopgap [--sd DIR] [--data DIR] [--log FILE]   Phase 1 stopgap on the stock firmware"
} else {
    ""
};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn usage(msg: &str) -> ExitCode {
    eprintln!("netd: {msg}\n\n{USAGE}{USAGE_STOPGAP}");
    ExitCode::from(2)
}

/// `--name value` pairs and flags; positionals in order.
struct Args {
    opts: Vec<(String, Option<String>)>,
    pos: Vec<String>,
}

const FLAGS: [&str; 6] = [
    "--no-wpa3",
    "--no-firewall",
    "--sae",
    "--pmf",
    "--conntrack",
    "--help",
];

impl Args {
    fn parse(v: &[String]) -> Result<Args, String> {
        let mut a = Args {
            opts: Vec::new(),
            pos: Vec::new(),
        };
        let mut it = v.iter();
        while let Some(x) = it.next() {
            if FLAGS.contains(&x.as_str()) {
                a.opts.push((x.clone(), None));
            } else if x.starts_with("--") {
                let val = it.next().ok_or(format!("{x} needs a value"))?;
                a.opts.push((x.clone(), Some(val.clone())));
            } else {
                a.pos.push(x.clone());
            }
        }
        Ok(a)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.opts
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.as_deref())
    }

    fn flag(&self, name: &str) -> bool {
        self.opts.iter().any(|(k, _)| k == name)
    }

    fn check(&self, allowed: &[&str], max_pos: usize) -> Result<(), String> {
        for (k, _) in &self.opts {
            if !allowed.contains(&k.as_str()) {
                return Err(format!("unknown option {k}"));
            }
        }
        if self.pos.len() > max_pos {
            return Err(format!("unexpected argument {}", self.pos[max_pos]));
        }
        Ok(())
    }

    fn path(&self, name: &str, default: &str) -> PathBuf {
        PathBuf::from(self.get(name).unwrap_or(default))
    }
}

fn log(line: &str) {
    let t = RealSys::new().now_unix();
    eprintln!("[{t}] {line}");
}

// pub(crate): dtt/ (the camera's multi-call binary) includes this file as a module.
pub(crate) fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first() else {
        return usage("a command is required");
    };
    if cmd == "-h" || cmd == "--help" {
        println!("{USAGE}{USAGE_STOPGAP}");
        return ExitCode::SUCCESS;
    }
    let args = match Args::parse(&argv[1..]) {
        Ok(a) => a,
        Err(e) => return usage(&e),
    };
    let r = match cmd.as_str() {
        "run" => cmd_run(&args),
        "ctl" => cmd_ctl(&args),
        "caps" => cmd_caps(&args),
        "render" => cmd_render(&args),
        "passphrase" => args.check(&[], 0).map(|()| {
            let p = Passphrase::new(&RealSys::new()).expect("random");
            println!("{}", p.as_str());
            ExitCode::SUCCESS
        }),
        #[cfg(feature = "stopgap")]
        "stopgap" => cmd_stopgap(&args),
        other => Err(format!("unknown command {other}")),
    };
    r.unwrap_or_else(|e| usage(&e))
}

fn cmd_run(a: &Args) -> Result<ExitCode, String> {
    a.check(
        &[
            "--data",
            "--run",
            "--socket",
            "--socket-mode",
            "--hotspot-iface",
            "--home-iface",
            "--hotspot-ip",
            "--port",
            "--channel",
            "--fallback-channel",
            "--country",
            "--no-wpa3",
            "--no-firewall",
            "--tool-dir",
            "--hostapd",
            "--wpa-supplicant",
            "--iw",
            "--ip",
            "--udhcpd",
            "--udhcpc",
            "--udhcpc-script",
        ],
        0,
    )?;
    let mut c = Config::default();
    c.data_dir = a.path("--data", "/data/netd");
    c.run_dir = a.path("--run", "/run/netd");
    c.socket = a
        .get("--socket")
        .map_or_else(|| c.run_dir.join("netd.sock"), PathBuf::from);
    if let Some(i) = a.get("--hotspot-iface") {
        c.hotspot_iface = i.into();
    }
    if let Some(i) = a.get("--home-iface") {
        c.home_iface = i.into();
    }
    for i in [&c.hotspot_iface, &c.home_iface] {
        if !firewall::valid_iface(i) {
            return Err(format!("bad interface name {i:?}"));
        }
    }
    if let Some(ip) = a.get("--hotspot-ip") {
        c.hotspot_ip = ip
            .parse::<Ipv4Addr>()
            .map_err(|_| "bad --hotspot-ip".to_string())?;
    }
    if let Some(p) = a.get("--port") {
        c.camweb_port = p.parse().map_err(|_| "bad --port".to_string())?;
    }
    if let Some(ch) = a.get("--channel") {
        c.prefs.channel_5ghz = ch.parse().map_err(|_| "bad --channel".to_string())?;
    }
    if let Some(ch) = a.get("--fallback-channel") {
        c.prefs.channel_24ghz = ch
            .parse()
            .map_err(|_| "bad --fallback-channel".to_string())?;
    }
    if let Some(cc) = a.get("--country") {
        if cc.len() != 2 || !cc.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err("--country must be two upper-case letters".into());
        }
        c.prefs.country = Some(cc.into());
    }
    c.prefs.allow_wpa3 = !a.flag("--no-wpa3");
    c.firewall = !a.flag("--no-firewall");
    if let Some(d) = a.get("--tool-dir") {
        c.tool_dirs.push(d.into());
    }
    for (flag, slot) in [
        ("--hostapd", &mut c.bins.hostapd),
        ("--wpa-supplicant", &mut c.bins.wpa_supplicant),
        ("--iw", &mut c.bins.iw),
        ("--ip", &mut c.bins.ip),
        ("--udhcpd", &mut c.bins.udhcpd),
        ("--udhcpc", &mut c.bins.udhcpc),
        ("--udhcpc-script", &mut c.bins.udhcpc_script),
    ] {
        if let Some(p) = a.get(flag) {
            *slot = p.into();
        }
    }
    let mode = u32::from_str_radix(a.get("--socket-mode").unwrap_or("600"), 8)
        .map_err(|_| "bad --socket-mode".to_string())?;
    let socket = c.socket.clone();
    let netd = Arc::new(Netd::new(Arc::new(RealSys::new()), c)?);
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    #[allow(unsafe_code)]
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    let listener = ipc::bind(&socket, mode).map_err(|e| format!("{}: {e}", socket.display()))?;
    netd.start();
    for l in netd.take_log() {
        log(&l);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (n, s) = (netd.clone(), stop.clone());
    std::thread::spawn(move || ipc::serve(n, listener, s));
    log(&format!("listening on {}", socket.display()));
    while !STOP.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(1));
        // The supervisor stops the whole group: hostapd is gone too, and a tick now would
        // start another one.
        if STOP.load(Ordering::SeqCst) {
            break;
        }
        netd.tick();
        for l in netd.take_log() {
            log(&l);
        }
    }
    stop.store(true, Ordering::SeqCst);
    netd.shutdown();
    let _ = std::fs::remove_file(&socket);
    log("stopped");
    Ok(ExitCode::SUCCESS)
}

fn cmd_ctl(a: &Args) -> Result<ExitCode, String> {
    a.check(&["--socket"], 1)?;
    let sock = a.path("--socket", "/run/netd/netd.sock");
    let arg = a.pos.first().ok_or("ctl needs a command")?;
    let req: Value = if arg.trim_start().starts_with('{') {
        serde_json::from_str(arg).map_err(|e| format!("bad JSON: {e}"))?
    } else {
        json!({"v": 1, "cmd": arg})
    };
    match ipc::request(&sock, &req) {
        Ok(v) => {
            println!("{v}");
            Ok(if v["ok"] == json!(true) {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        Err(e) => {
            eprintln!("netd: {}: {e}", sock.display());
            Ok(ExitCode::from(1))
        }
    }
}

fn cmd_caps(a: &Args) -> Result<ExitCode, String> {
    a.check(&["--hostapd", "--wpa-supplicant", "--iw", "--tool-dir"], 0)?;
    let caps = Capabilities::detect(
        &RealSys::new(),
        &ProbePaths {
            hostapd: a.path("--hostapd", "/usr/sbin/hostapd"),
            wpa_supplicant: a.path("--wpa-supplicant", "/usr/sbin/wpa_supplicant"),
            iw: a.path("--iw", "/usr/sbin/iw"),
            phy_iface: "wlan0".into(),
            tool_dirs: a.get("--tool-dir").map(PathBuf::from).into_iter().collect(),
        },
    );
    println!(
        "{}",
        serde_json::to_string_pretty(&caps).unwrap_or_default()
    );
    Ok(ExitCode::SUCCESS)
}

fn cmd_render(a: &Args) -> Result<ExitCode, String> {
    a.check(&["--iw-list", "--sae", "--pmf", "--conntrack"], 0)?;
    let sys = RealSys::new();
    let mut caps = Capabilities::default();
    if let Some(f) = a.get("--iw-list") {
        let t = std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?;
        caps.driver = DriverCaps::parse_iw(&t);
    }
    caps.hostapd = HostapdCaps {
        found: true,
        sae: a.flag("--sae"),
        pmf: a.flag("--pmf") || a.flag("--sae"),
        ..HostapdCaps::default()
    };
    let prefs = HotspotPrefs::default();
    let (security, pmf) = hostapd::security(&caps, &prefs);
    let plans = hostapd::plans(&caps, &prefs);
    let p = HotspotParams {
        iface: "wlan0".into(),
        bssid: "02:3c:7a:91:3f:9a".parse::<Mac>().expect("example MAC"),
        passphrase: Passphrase::new(&sys).map_err(|e| e.to_string())?,
        plan: plans[0],
        security,
        pmf,
        country: None,
        max_stations: prefs.max_stations,
        ctrl_dir: None,
    };
    let policy = Policy {
        ifaces: vec![
            ("wlan0".into(), Role::Hotspot),
            ("wlan1".into(), Role::Home),
        ],
        camweb_port: 8080,
        conntrack: a.flag("--conntrack"),
        serve_dns: false,
        mdns: true,
        extra_tcp: Vec::new(),
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "### hostapd.conf (example BSSID; plans: {plans:?})\n{}",
        hostapd::render(&p)
    );
    let d = dhcp::DhcpParams::hotspot(
        "wlan0",
        Ipv4Addr::new(192, 168, 1, 1),
        "/run/netd/udhcpd.leases",
    );
    let _ = writeln!(out, "### udhcpd.conf\n{}", dhcp::render(&d));
    let _ = writeln!(
        out,
        "### iptables-restore\n{}",
        firewall::rules_v4(&policy)?
    );
    let _ = writeln!(
        out,
        "### ip6tables-restore\n{}",
        firewall::rules_v6(&policy)?
    );
    Ok(ExitCode::SUCCESS)
}

/// Appends to the log file, keeping at most about 256 KiB (one `.old` generation).
#[cfg(feature = "stopgap")]
fn append_log(path: &Path, lines: &[String]) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    let t = RealSys::new().now_unix();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        for l in lines {
            let _ = writeln!(f, "[{t}] {l}");
        }
    }
}

#[cfg(feature = "stopgap")]
fn cmd_stopgap(a: &Args) -> Result<ExitCode, String> {
    a.check(&["--sd", "--data", "--log", "--iface"], 0)?;
    let sys = RealSys::new();
    let sd = a.path("--sd", "/mnt/mmc");
    let data = match a.get("--data") {
        Some(d) => PathBuf::from(d),
        None => {
            let d = Path::new("/data/dtt-net");
            let probe = d.join(".probe");
            let ok = sys.create_dir_all(d, 0o700).is_ok()
                && sys.write_atomic(&probe, b"", 0o600).is_ok();
            let _ = sys.remove(&probe);
            if ok {
                d.to_path_buf()
            } else {
                sd.join("dtt-net").join("data")
            }
        }
    };
    let mut c = stopgap::StopgapConfig::new(&sd, &data);
    if let Some(i) = a.get("--iface") {
        if !firewall::valid_iface(i) {
            return Err(format!("bad interface name {i:?}"));
        }
        c.iface = i.into();
    }
    let rep = stopgap::run(&sys, &c);
    let mut lines = vec![format!(
        "stopgap: netd {} (data in {})",
        env!("CARGO_PKG_VERSION"),
        data.display()
    )];
    lines.extend(rep.log.iter().cloned());
    lines.push(format!(
        "S1 firewall: {}",
        serde_json::to_string(&rep.s1).unwrap_or_default()
    ));
    lines.push(format!(
        "S2 passphrase: {}",
        serde_json::to_string(&rep.s2).unwrap_or_default()
    ));
    for l in &lines {
        println!("{l}");
    }
    if let Some(f) = a.get("--log") {
        append_log(Path::new(f), &lines);
    }
    let failed = matches!(rep.s1, stopgap::Outcome::Failed(_))
        || matches!(rep.s2, stopgap::Outcome::Failed(_));
    Ok(if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}
