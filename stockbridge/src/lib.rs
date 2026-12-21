//! `stockbridge`: Phase 1 only. Serves the local feeds `shell` reads (recorderd and the proposed
//! netd feed, CONTRACTS.md "Local services") from what the camera has in Phase 1: the stock
//! recorder `cardv` (`/tmp/rec_status`, the nvconf store, its command FIFO, the SD card and its
//! GPS log), the IP6303 battery driver's SD-card flag, and netd's own socket. It goes away when
//! recorderd runs (Phase 2). See README.md.
//!
//! The powerd feed, the IP6303 watchdog and the heat power-off are powerd's own: powerd runs in
//! every image (powerd/README.md "Phase 1").

pub mod server;
pub mod sources;

use std::collections::BTreeSet;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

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
    /// netd feed to serve (shell's proposed `wifi` feed).
    pub netd_feed: PathBuf,
    /// netd's own socket (read: `status`, `hotspot`).
    pub netd: PathBuf,
    /// nvconf binary (only to change the microphone setting).
    pub nvconf: PathBuf,
    /// `iw` binary (station count while the hotspot is up): ours, from the image.
    pub iw: PathBuf,
    /// `--netd-only`: the netd feed alone (a recorder switch boot, where recorderd serves its
    /// own socket and there is no cardv to read): the shell's Wi-Fi status.
    pub netd_only: bool,
    /// Library path for the vendor tools (glibc from the vendor image).
    pub vendor_libs: String,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            root: "/".into(),
            recorderd: "/tmp/recorderd.sock".into(),
            netd_feed: "/tmp/netd.sock".into(),
            netd: "/run/netd/netd.sock".into(),
            nvconf: "/customer/wifi/nvconf".into(),
            iw: "/usr/sbin/iw".into(),
            netd_only: false,
            vendor_libs: "/customer/.vendor/lib".into(),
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
        if a == "--netd-only" {
            c.netd_only = true;
            i += 1;
            continue;
        }
        let v = args.get(i + 1).ok_or(format!("{a} needs a value"))?;
        match a {
            "--root" => c.root = v.into(),
            "--recorderd" => c.recorderd = v.into(),
            "--netd-feed" => c.netd_feed = v.into(),
            "--netd" => c.netd = v.into(),
            "--nvconf" => c.nvconf = v.into(),
            "--iw" => c.iw = v.into(),
            _ => return Err(format!("unknown option {a}")),
        }
        i += 2;
    }
    Ok(c)
}

/// Usage text.
pub const USAGE: &str = "stockbridge query SOCKET COMMAND [SECONDS] | stockbridge [--root DIR] [--recorderd SOCK] [--netd-feed SOCK] \
[--netd SOCK] [--nvconf PATH] [--iw PATH] [--netd-only]";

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

    /// Names that appeared since the last call (none on the first call that finds the
    /// directory). A missing directory (no card yet, or the card out) resets the watch, so the
    /// files already on a card that is mounted later are not reported as new.
    fn poll(&mut self) -> Vec<String> {
        let m = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        if m.is_some() && m == self.mtime {
            return Vec::new();
        }
        self.mtime = m;
        let Ok(rd) = std::fs::read_dir(&self.path) else {
            self.mtime = None;
            self.names = None;
            return Vec::new();
        };
        let now: BTreeSet<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let new = match &self.names {
            Some(old) => now.difference(old).cloned().collect(),
            None => Vec::new(),
        };
        self.names = Some(now);
        new
    }
}

/// The newest clip names of cardv's Normal and Event folders, front and back (for
/// [`sources::rear_recording`]); each folder is listed again only when its mtime changes.
struct ClipFolders {
    dirs: Vec<(PathBuf, bool, Option<SystemTime>, Vec<String>)>,
}

impl ClipFolders {
    fn new(paths: &Paths) -> ClipFolders {
        let dirs = [
            ("mnt/mmc/Normal/Front", true),
            ("mnt/mmc/Normal/Back", false),
            ("mnt/mmc/Event/Front", true),
            ("mnt/mmc/Event/Back", false),
        ]
        .into_iter()
        .map(|(d, front)| (paths.at(d), front, None, Vec::new()))
        .collect();
        ClipFolders { dirs }
    }

    /// Whether cardv writes rear clips now.
    fn rear_recording(&mut self) -> bool {
        for (dir, _, mtime, names) in &mut self.dirs {
            let m = std::fs::metadata(&*dir).and_then(|m| m.modified()).ok();
            if m.is_some() && m == *mtime {
                continue;
            }
            *mtime = m;
            *names = std::fs::read_dir(&*dir)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
        }
        let pick = |front: bool| {
            self.dirs
                .iter()
                .filter(move |d| d.1 == front)
                .flat_map(|d| d.3.iter().map(String::as_str))
        };
        sources::rear_recording(pick(true), pick(false))
    }
}

/// Everything except the sockets.
pub struct Bridge {
    cfg: Config,
    paths: Paths,
    gps_log: Option<PathBuf>,
    photos: DirWatch,
    events: DirWatch,
    clips: ClipFolders,
    mark_until: Option<Instant>,
    last_1s: Option<Instant>,
    last_5s: Option<Instant>,
    netd_down_logged: bool,
    start: Instant,
    rec_since: Option<i64>,
    was_recording: bool,
    /// Wall clock minus monotonic seconds at the last 1 s tick (to see the clock being set).
    clock_offset: Option<i64>,
    /// The preview cardv was last told to show (`disp switch N`); cardv starts on the front.
    preview: u8,
}

/// cardv's preview index for a shell `video` layout (`disp switch N`): 0 front, 1 rear, 2 both
/// (the stock UI's camera modes; with a rear signal only, to be checked in the car with the rear
/// camera, RECORDERD-VALIDATION V17). `Some(None)` for `off`, which needs no command; `None` for
/// an unknown layout.
pub fn preview_index(layout: &str) -> Option<Option<u8>> {
    match layout {
        "off" | "sleep" => Some(None),
        "front" => Some(Some(0)),
        "rear" => Some(Some(1)),
        "front+rear" | "front+rear-high" => Some(Some(2)),
        _ => None,
    }
}

/// How far the wall clock was set between two samples of `wall - monotonic` (seconds), if it
/// moved more than 2 s: a phone or GPS setting a clock that was off (API.md §2.2; the clock
/// holds UTC, CONTRACTS "Camera clock").
pub fn clock_jump(prev: Option<i64>, offset: i64) -> Option<i64> {
    prev.map(|p| offset - p).filter(|d| d.abs() > 2)
}

impl Bridge {
    /// A bridge over `cfg.root`.
    pub fn new(cfg: Config) -> Bridge {
        let paths = Paths::new(&cfg.root);
        Bridge {
            photos: DirWatch::new(paths.at("mnt/mmc/Photo/Front")),
            events: DirWatch::new(paths.at("mnt/mmc/Event/Front")),
            clips: ClipFolders::new(&paths),
            paths,
            gps_log: None,
            mark_until: None,
            last_1s: None,
            last_5s: None,
            netd_down_logged: false,
            start: Instant::now(),
            rec_since: None,
            was_recording: false,
            clock_offset: None,
            preview: 0,
            cfg,
        }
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
            // The shell's view switch (Aim rear, Live layouts) as the stock UI did it:
            // `disp switch N` (libzkgui `SetPreviewCamIdx`); cardv stops and restarts its
            // preview on the camera asked for, and stays on the front with no rear signal (bench:
            // N 1 and 2 restart the front preview). `video off` and `video sleep` need nothing: the shell's
            // opaque views cover cardv's picture. Only a change is sent: each switch restarts
            // the preview (a blink).
            c if c.starts_with("video ") => match preview_index(&c["video ".len()..]) {
                Some(None) => json!({"ok": true}),
                Some(Some(n)) if n == self.preview => json!({"ok": true}),
                Some(Some(n)) => {
                    let res = self.fifo(&format!("disp switch {n}"));
                    if res.is_ok() {
                        self.preview = n;
                    }
                    r(res)
                }
                None => json!({"ok": false, "error": "invalid_value", "message": c}),
            },
            _ => return None,
        })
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
    pub fn tick(&mut self, mut rec: Option<&mut Server>, net: &mut Server) {
        let now = Instant::now();
        let due = |t: Option<Instant>, s: u64| t.is_none_or(|t| now >= t + Duration::from_secs(s));
        if due(self.last_5s, 5) {
            self.last_5s = Some(now);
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
            if let Some(rec) = rec.as_deref_mut() {
                self.tick_5s(rec);
                rec.flush();
            }
        }
        if let Some(rec) = rec {
            self.tick_1s(rec, now);
            rec.flush();
        }
        net.flush();
    }

    /// The recorder feed's 5 s part: the card, new photos and event clips.
    fn tick_5s(&mut self, rec: &mut Server) {
        let now = Instant::now();
        {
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
        }
    }

    /// The recorder feed's 1 s part: recording, cameras, GPS.
    fn tick_1s(&mut self, rec: &mut Server, now: Instant) {
        let due = |t: Option<Instant>, s: u64| t.is_none_or(|t| now >= t + Duration::from_secs(s));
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
            let rear = recording == Some(true) && self.clips.rear_recording();
            rec.publish("cameras", sources::cameras_section(&ri, rear));
            let line = self
                .gps_log
                .as_deref()
                .and_then(sources::tail)
                .and_then(|t| sources::last_gps_line(&t));
            rec.publish("gps", sources::gps_section(line.as_ref(), unix));
        }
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
    let mut rec = if cfg.netd_only {
        None
    } else {
        Some(Server::bind(&cfg.recorderd)?)
    };
    let mut net = Server::bind(&cfg.netd_feed)?;
    log(&format!(
        "serving {}{}",
        rec.as_ref()
            .map(|_| format!("{} ", cfg.recorderd.display()))
            .unwrap_or_default(),
        cfg.netd_feed.display(),
    ));
    let mut b = Bridge::new(cfg);
    loop {
        b.tick(rec.as_mut(), &mut net);
        let mut fds: Vec<libc::pollfd> = rec
            .iter()
            .chain(std::iter::once(&net))
            .flat_map(|s| s.fds())
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: `fds` is a live array of pollfd.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 250) };
        if let Some(rec) = rec.as_mut() {
            rec.poll(&mut |c| b.recorder_cmd(c));
        }
        net.poll(&mut |c| b.netd_cmd(c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_on_a_card_mounted_later_are_not_new() {
        let d = std::env::temp_dir().join(format!("stockbridge-dirwatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut w = DirWatch::new(d.join("Photo/Front"));
        assert!(w.poll().is_empty(), "no card yet");
        std::fs::create_dir_all(d.join("Photo/Front")).unwrap();
        std::fs::write(d.join("Photo/Front/PH1F.jpg"), b"x").unwrap();
        assert!(
            w.poll().is_empty(),
            "the card's existing photos are not new"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(d.join("Photo/Front/PH2F.jpg"), b"x").unwrap();
        // The directory's mtime may not change within its timestamp granularity.
        w.mtime = None;
        assert_eq!(w.poll(), vec!["PH2F.jpg".to_string()]);
        std::fs::remove_dir_all(&d).unwrap();
    }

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
        let a: Vec<String> = ["--root", "/x", "--iw", "/bin/iw"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let c = parse_args(&a).unwrap();
        assert_eq!(c.root, PathBuf::from("/x"));
        assert_eq!(c.iw, PathBuf::from("/bin/iw"));
        assert!(parse_args(&["--bogus".into(), "1".into()]).is_err());
        // powerd owns the watchdog and the heat power-off now.
        assert!(parse_args(&["--system-jobs".into()]).is_err());
        let n = parse_args(&["--netd-only".into(), "--iw".into(), "/bin/iw".into()]).unwrap();
        assert!(n.netd_only);
        assert_eq!(n.iw, PathBuf::from("/bin/iw"));
        assert!(!Config::default().netd_only);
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
