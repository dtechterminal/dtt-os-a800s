//! `stockbridge`: Phase 1 only. Serves the local feeds `shell` reads (recorderd, powerd and the
//! proposed netd feed, CONTRACTS.md "Local services") from what the camera has in Phase 1: the
//! stock recorder `cardv` (`/tmp/rec_status`, the nvconf store, its command FIFO, the SD card and
//! its GPS log), the IP6303 battery driver's sysfs, and netd's own socket. It goes away when
//! recorderd and powerd run (Phase 2/3). See README.md.
//!
//! With `--system-jobs` (lab images, when shell replaces the stock UI) it also does the two
//! system jobs the stock UI does: feed the IP6303 software watchdog every 5 s, and power off
//! when the NTC reads above 84 °C for more than 10 checks (the stock rule, powerd's
//! `heat::Heat::shutdown_due`).

pub mod server;
pub mod sources;

use std::collections::BTreeSet;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use powerd::heat::{Heat, HeatConfig};
use powerd::hw::{InitPowerOff, PmuWatchdog, PowerControl, Watchdog};
use serde_json::{Value, json};

use server::Server;
use sources::Paths;

/// Options (`stockbridge --help`).
#[derive(Clone, Debug)]
pub struct Config {
    /// Root of the camera file system (`/`; a fake tree in tests).
    pub root: PathBuf,
    /// recorderd feed to serve.
    pub recorderd: PathBuf,
    /// powerd feed to serve.
    pub powerd: PathBuf,
    /// netd feed to serve (shell's proposed `wifi` feed).
    pub netd_feed: PathBuf,
    /// netd's own socket (read: `status`, `hotspot`).
    pub netd: PathBuf,
    /// nvconf binary (only to change the microphone setting).
    pub nvconf: PathBuf,
    /// `iw` binary (station count while the hotspot is up).
    pub iw: PathBuf,
    /// Library path for the vendor tools (glibc from the vendor image).
    pub vendor_libs: String,
    /// Feed the IP6303 watchdog and run the heat power-off.
    pub system_jobs: bool,
    /// Value written to `SWWDOG` (stock: 87654321).
    pub pmu_feed: String,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            root: "/".into(),
            recorderd: "/tmp/recorderd.sock".into(),
            powerd: "/tmp/powerd.sock".into(),
            netd_feed: "/tmp/netd.sock".into(),
            netd: "/run/netd/netd.sock".into(),
            nvconf: "/customer/wifi/nvconf".into(),
            iw: "/customer/wifi/iw".into(),
            vendor_libs: "/customer/.vendor/lib:/customer/wifi/lib".into(),
            system_jobs: false,
            pmu_feed: "87654321".into(),
        }
    }
}

/// Parses command-line flags into a [`Config`].
pub fn parse_args(args: &[String]) -> Result<Config, String> {
    if args.first().map(String::as_str) == Some("query") {
        return Err("query is not a bridge option".into());
    }
    let mut c = Config::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--system-jobs" {
            c.system_jobs = true;
            i += 1;
            continue;
        }
        let v = args.get(i + 1).ok_or(format!("{a} needs a value"))?;
        match a {
            "--root" => c.root = v.into(),
            "--recorderd" => c.recorderd = v.into(),
            "--powerd" => c.powerd = v.into(),
            "--netd-feed" => c.netd_feed = v.into(),
            "--netd" => c.netd = v.into(),
            "--nvconf" => c.nvconf = v.into(),
            "--iw" => c.iw = v.into(),
            "--pmu-feed" => c.pmu_feed = v.clone(),
            _ => return Err(format!("unknown option {a}")),
        }
        i += 2;
    }
    Ok(c)
}

/// Usage text.
pub const USAGE: &str = "stockbridge query SOCKET COMMAND [SECONDS] | stockbridge [--root DIR] [--recorderd SOCK] [--powerd SOCK] [--netd-feed SOCK] \
[--netd SOCK] [--nvconf PATH] [--iw PATH] [--system-jobs] [--pmu-feed VALUE]";

fn log(s: &str) {
    eprintln!("stockbridge: {s}");
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Sends one JSON command to netd's socket and reads the reply (1 s timeout).
pub fn netd_request(path: &Path, cmd: &str) -> io::Result<Value> {
    let mut s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    s.set_write_timeout(Some(Duration::from_secs(1)))?;
    s.write_all(format!("{}\n", json!({"v": 1, "cmd": cmd})).as_bytes())?;
    let mut line = String::new();
    BufReader::new(s).take(8192).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(io::Error::other)
}

/// Clip id from a clip file name: `EV20261219-011453-082134F.mp4` → `EV20261219-011453-082134`.
pub fn clip_base(name: &str) -> Option<&str> {
    let stem = name.rsplit_once('.')?.0;
    let base = stem.strip_suffix(['F', 'B'])?;
    (base.len() >= 20).then_some(base)
}

/// New files in a directory, checked only when its mtime changes.
struct DirWatch {
    path: PathBuf,
    mtime: Option<SystemTime>,
    names: Option<BTreeSet<String>>,
}

impl DirWatch {
    fn new(path: PathBuf) -> DirWatch {
        DirWatch {
            path,
            mtime: None,
            names: None,
        }
    }

    /// Names that appeared since the last call (none on the first call).
    fn poll(&mut self) -> Vec<String> {
        let m = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        if m.is_some() && m == self.mtime {
            return Vec::new();
        }
        self.mtime = m;
        let now: BTreeSet<String> = std::fs::read_dir(&self.path)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let new = match &self.names {
            Some(old) => now.difference(old).cloned().collect(),
            None => Vec::new(),
        };
        self.names = Some(now);
        new
    }
}

/// Everything except the sockets.
pub struct Bridge {
    cfg: Config,
    paths: Paths,
    heat: Heat,
    gps_log: Option<PathBuf>,
    photos: DirWatch,
    events: DirWatch,
    mark_until: Option<Instant>,
    pmu: Option<PmuWatchdog>,
    power_off: Box<dyn PowerControl>,
    shutdown_at: Option<Instant>,
    last_1s: Option<Instant>,
    last_5s: Option<Instant>,
    last_feed: Option<Instant>,
    netd_down_logged: bool,
    start: Instant,
    rec_since: Option<i64>,
    was_recording: bool,
    /// Wall clock minus monotonic seconds at the last 1 s tick (to see the clock being set).
    clock_offset: Option<i64>,
}

/// How far the wall clock was set between two samples of `wall - monotonic` (seconds), if it
/// moved more than 2 s. In Phase 1 camweb sets the clock to the phone's local time when a phone
/// connects (API.md §2.2), which moves it by the time-zone offset while cardv records.
pub fn clock_jump(prev: Option<i64>, offset: i64) -> Option<i64> {
    prev.map(|p| offset - p).filter(|d| d.abs() > 2)
}

/// Seconds between the heat power-off decision and the power-off (time for the screen).
const HEAT_GRACE_S: u64 = 5;

impl Bridge {
    /// A bridge over `cfg.root`.
    pub fn new(cfg: Config) -> Bridge {
        let paths = Paths::new(&cfg.root);
        let pmu = cfg
            .system_jobs
            .then(|| PmuWatchdog::new(&cfg.root, &cfg.pmu_feed));
        Bridge {
            photos: DirWatch::new(paths.at("mnt/mmc/Photo/Front")),
            events: DirWatch::new(paths.at("mnt/mmc/Event/Front")),
            paths,
            heat: Heat::new(HeatConfig::default()),
            gps_log: None,
            mark_until: None,
            pmu,
            power_off: Box::new(InitPowerOff),
            shutdown_at: None,
            last_1s: None,
            last_5s: None,
            last_feed: None,
            netd_down_logged: false,
            start: Instant::now(),
            rec_since: None,
            was_recording: false,
            clock_offset: None,
            cfg,
        }
    }

    /// Replaces the power-off action (tests).
    pub fn set_power_off(&mut self, p: Box<dyn PowerControl>) {
        self.power_off = p;
    }

    fn fifo(&self, cmd: &str) -> Result<(), String> {
        let p = self.paths.at(sources::CARDV_FIFO);
        // Non-blocking: fails at once when cardv is not reading the FIFO.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&p)
            .map_err(|e| format!("cardv fifo: {e}"))?;
        f.write_all(format!("{cmd}\n").as_bytes())
            .map_err(|e| format!("cardv fifo: {e}"))?;
        log(&format!("cardv fifo: {cmd}"));
        Ok(())
    }

    fn nvconf_set(&self, key: &str, val: &str) -> Result<(), String> {
        let out = Command::new(&self.cfg.nvconf)
            .args(["set", "0", key, val])
            .env("LD_LIBRARY_PATH", &self.cfg.vendor_libs)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("nvconf: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!("nvconf set {key}: {}", out.status))
        }
    }

    fn unsupported(msg: &str) -> Value {
        json!({"ok": false, "error": "unsupported", "message": msg})
    }

    /// A command on the recorderd feed.
    pub fn recorder_cmd(&mut self, cmd: &str) -> Option<Value> {
        let r = |res: Result<(), String>| match res {
            Ok(()) => json!({"ok": true}),
            Err(e) => json!({"ok": false, "error": "unavailable", "message": e}),
        };
        Some(match cmd {
            // Taken from Config.cgi's use of the FIFO (camweb README).
            "photo" => r(self.fifo("capture")),
            // What cardv logs when the stock lock button is pressed: `>>cardv fifo write:lock 1`,
            // then it moves the current clip to Event (camera boot logs, 19 Dec 2026). Not the
            // 30 s before/after window of recorderd's `mark`: cardv decides the span.
            "mark" => {
                let res = self.fifo("lock 1");
                if res.is_ok() {
                    self.mark_until = Some(Instant::now() + Duration::from_secs(90));
                }
                r(res)
            }
            // The stored setting (what the stock UI and camweb read), then cardv's own command:
            // `audiorec 0` un-mutes, `audiorec 1` mutes (cardv logs `audio un-mute`/`audio
            // mute`; it is what the stock CGI script sends after `MenuSet ApkSetMic`, which
            // cardv ignored once, during a lock: camera, 19 Dec 2026).
            "mic on" | "mic off" => {
                let on = cmd == "mic on";
                let res = self
                    .nvconf_set("Camera.Menu.ApkGetMic", if on { "ON" } else { "OFF" })
                    .and_then(|()| self.fifo(if on { "audiorec 0" } else { "audiorec 1" }));
                r(res)
            }
            c if c.starts_with("video ") => {
                Self::unsupported("the stock recorder owns the video layer in Phase 1")
            }
            _ => return None,
        })
    }

    /// A command on the powerd feed.
    pub fn power_cmd(&mut self, cmd: &str) -> Option<Value> {
        let word = cmd.split_whitespace().next().unwrap_or("");
        match word {
            "settings" | "set" => Some(Self::unsupported(
                "Phase 1: parking and ignition are run by the stock recorder",
            )),
            "participate" | "ready" | "shutdown" => {
                Some(Self::unsupported("Phase 1: no powerd shutdown handshake"))
            }
            _ => None,
        }
    }

    /// A command on the netd feed.
    pub fn netd_cmd(&mut self, cmd: &str) -> Option<Value> {
        match cmd {
            "wifi-details" => Some(match netd_request(&self.cfg.netd, "hotspot") {
                Ok(v) if v["ok"] == true => json!({
                    "ok": true,
                    "ssid": v["hotspot"]["ssid"],
                    "passphrase": v["hotspot"]["passphrase"],
                }),
                Ok(v) => json!({"ok": false, "error": "unavailable", "message": v["error"]}),
                Err(e) => json!({"ok": false, "error": "unavailable", "message": e.to_string()}),
            }),
            _ => None,
        }
    }

    fn station_count(&self) -> Option<u32> {
        let out = Command::new(&self.cfg.iw)
            .args(["dev", "wlan0", "station", "dump"])
            .env("LD_LIBRARY_PATH", &self.cfg.vendor_libs)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| l.starts_with("Station "))
                .count() as u32
        })
    }

    /// Samples what is due and publishes it. Call often (every 250 ms is fine).
    pub fn tick(&mut self, rec: &mut Server, pow: &mut Server, net: &mut Server) {
        let now = Instant::now();
        let due = |t: Option<Instant>, s: u64| t.is_none_or(|t| now >= t + Duration::from_secs(s));

        if self.cfg.system_jobs && due(self.last_feed, 5) {
            self.last_feed = Some(now);
            if let Some(w) = self.pmu.as_mut()
                && let Err(e) = w.kick()
            {
                log(&format!("SWWDOG feed failed: {e}"));
            }
        }

        if due(self.last_5s, 5) {
            self.last_5s = Some(now);
            rec.publish("sd", sources::sd_section(&sources::read_sd(&self.paths)));
            self.gps_log = sources::newest_gps_log(&self.paths);
            for n in self.photos.poll() {
                if let Some(b) = clip_base(&n) {
                    rec.event(json!({"kind": "clip_saved", "clip_id": format!("Photo/{b}"), "category": "Photo"}));
                }
            }
            let new: Vec<String> = self
                .events
                .poll()
                .iter()
                .filter_map(|n| clip_base(n).map(|b| format!("Event/{b}")))
                .collect();
            if !new.is_empty() {
                if self.mark_until.is_some_and(|t| now < t) {
                    self.mark_until = None;
                    rec.event(json!({"kind": "moment_marked", "clip_ids": new}));
                } else {
                    for id in new {
                        rec.event(
                            json!({"kind": "clip_saved", "clip_id": id, "category": "Event"}),
                        );
                    }
                }
            }
            match netd_request(&self.cfg.netd, "status") {
                Ok(st) => {
                    self.netd_down_logged = false;
                    let clients = (st["hotspot"]["state"] == "up")
                        .then(|| self.station_count())
                        .flatten();
                    net.publish("wifi", sources::wifi_section(&st, clients));
                }
                Err(e) => {
                    if !self.netd_down_logged {
                        log(&format!("netd: {e}"));
                        self.netd_down_logged = true;
                    }
                    net.publish("wifi", json!({}));
                }
            }
        }
        if due(self.last_1s, 1) {
            self.last_1s = Some(now);
            let unix = unix_now();
            let offset = unix - now.duration_since(self.start).as_secs() as i64;
            if let Some(d) = clock_jump(self.clock_offset, offset) {
                log(&format!(
                    "the clock was set by {d} s; recording since follows it"
                ));
                self.rec_since = self.rec_since.map(|t| t + d);
            }
            self.clock_offset = Some(offset);
            let ri = sources::read_rec(&self.paths);
            // `since`: kept while cardv records (1 ↔ 2 rewrites the file); new when recording
            // starts; at our own start the file's mtime is the best there is.
            let recording = sources::rec_flag(&ri).map(sources::RecFlag::recording);
            self.rec_since = match (recording, self.rec_since) {
                (Some(true), Some(t)) if self.was_recording => Some(t),
                (Some(true), _) => ri.rec_changed,
                _ => None,
            };
            self.was_recording = recording == Some(true);
            rec.publish("recording", sources::recording_section(&ri, self.rec_since));
            rec.publish("cameras", sources::cameras_section(&ri));
            let line = self
                .gps_log
                .as_deref()
                .and_then(sources::tail)
                .and_then(|t| sources::last_gps_line(&t));
            rec.publish("gps", sources::gps_section(line.as_ref(), unix));

            let (ntc, soc) = sources::read_temps(&self.paths);
            self.heat
                .sample(now.duration_since(self.start).as_secs(), ntc, soc);
            if self.cfg.system_jobs && self.shutdown_at.is_none() && self.heat.shutdown_due() {
                log(&format!(
                    "NTC {ntc:?} °C above 84 for more than 10 checks: power off in {HEAT_GRACE_S} s"
                ));
                self.shutdown_at = Some(now + Duration::from_secs(HEAT_GRACE_S));
            }
            let mut pi = sources::read_power(&self.paths);
            pi.shutdown_in_s = self
                .shutdown_at
                .map(|t| t.saturating_duration_since(now).as_secs() as u32);
            pow.publish(
                "thermal",
                sources::thermal_section(
                    self.heat.step(),
                    self.heat.ntc_c,
                    self.heat.soc_c,
                    self.shutdown_at.is_some(),
                ),
            );
            pow.publish("power", sources::power_section(&pi));
            if let Some(t) = self.shutdown_at
                && now >= t
            {
                log("heat power-off now");
                pow.flush();
                self.power_off.sync();
                if let Err(e) = self.power_off.power_off() {
                    log(&format!("power off failed: {e}"));
                }
                self.shutdown_at = None;
            }
        }

        rec.flush();
        pow.flush();
        net.flush();
    }
}

/// `query SOCKET COMMAND [SECONDS]`: sends one line to a local socket and prints what comes
/// back for SECONDS (default 1). For checking the feeds on the camera, which has no `nc`.
pub fn query(args: &[String]) -> io::Result<()> {
    let (Some(path), Some(cmd)) = (args.first(), args.get(1)) else {
        return Err(io::Error::other("usage: query SOCKET COMMAND [SECONDS]"));
    };
    let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let mut s = UnixStream::connect(path)?;
    s.write_all(format!("{cmd}\n").as_bytes())?;
    let end = Instant::now() + Duration::from_secs(secs);
    let mut r = BufReader::new(s);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        r.get_ref().set_read_timeout(Some(left))?;
        let mut line = String::new();
        match r.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => print!("{line}"),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
}

/// Runs the bridge until killed.
pub fn run(cfg: Config) -> io::Result<()> {
    let mut rec = Server::bind(&cfg.recorderd)?;
    let mut pow = Server::bind(&cfg.powerd)?;
    let mut net = Server::bind(&cfg.netd_feed)?;
    log(&format!(
        "serving {} {} {}{}",
        cfg.recorderd.display(),
        cfg.powerd.display(),
        cfg.netd_feed.display(),
        if cfg.system_jobs {
            "; system jobs on (SWWDOG feed every 5 s, heat power-off)"
        } else {
            ""
        }
    ));
    let mut b = Bridge::new(cfg);
    loop {
        b.tick(&mut rec, &mut pow, &mut net);
        let mut fds: Vec<libc::pollfd> = [&rec, &pow, &net]
            .iter()
            .flat_map(|s| s.fds())
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: `fds` is a live array of pollfd.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 250) };
        rec.poll(&mut |c| b.recorder_cmd(c));
        pow.poll(&mut |c| b.power_cmd(c));
        net.poll(&mut |c| b.netd_cmd(c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_ids() {
        assert_eq!(
            clip_base("EV20261219-011453-082134F.mp4"),
            Some("EV20261219-011453-082134")
        );
        assert_eq!(
            clip_base("PH20261219-011453-082134B.JPG"),
            Some("PH20261219-011453-082134")
        );
        assert_eq!(clip_base("notes.txt"), None);
    }

    #[test]
    fn args() {
        let a: Vec<String> = ["--root", "/x", "--system-jobs"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let c = parse_args(&a).unwrap();
        assert!(c.system_jobs);
        assert_eq!(c.root, PathBuf::from("/x"));
        assert!(parse_args(&["--bogus".into(), "1".into()]).is_err());
    }

    #[test]
    fn clock_set_while_recording() {
        assert_eq!(clock_jump(None, 1_797_646_000), None);
        assert_eq!(clock_jump(Some(100), 101), None);
        // A phone in UTC+5:30 sets the clock (camera, 19 Dec 2026).
        assert_eq!(clock_jump(Some(100), 100 + 19_800), Some(19_800));
        assert_eq!(clock_jump(Some(100), 40), Some(-60));
    }
}
