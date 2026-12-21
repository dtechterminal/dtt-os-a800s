//! `perfd`: the Performance daemon (perf/README.md, CONTRACTS "perfd socket").
//!
//! One thread, one `poll` loop, no busy waiting:
//! - GPS from the mux socket (`/tmp/gps.sock`, [`crate::muxd`]): NMEA lines → fixes → the
//!   [`Engine`]. It holds a 10 Hz lease only while performance mode is wanted (a client's
//!   `hold`, an armed or running test, a lap session), else the chip stays at its 2 Hz.
//! - The MC3413 (read only) at its own output rate, 32 Hz, for as long as perfd runs.
//! - Telemetry sidecars for the recorder's clips ([`Sidecars`], [`Watcher`]).
//! - Results to `DTT/Performance` ([`Store`]); after a test (and a new best lap) it asks the
//!   recorder to lock the current clip (`mark` on `/tmp/recorderd.sock`; in Phase 1
//!   stockbridge answers it with cardv's `lock 1`), unless `--recorder-socket none`.
//! - Socket `/tmp/perfd.sock` (mode 0600): CONTRACTS local-service protocol; commands in
//!   [`Daemon::command`]. `subscribe live` also gets `{"type":"sample","data":LiveSample}` for
//!   every fix while performance mode is active.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dtt_core::events::EventKind;
use dtt_core::performance::{LapLine, ResultSummary, TestSetup, kind};
use dtt_core::telemetry::{AccelInfo, Mark};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{self, CmdError, Engine, Out, Saved};
use crate::nmea::Assembler;
use crate::sidecar::Sidecars;
use crate::store::Store;
use crate::watch::Watcher;

const MAX_CLIENTS: usize = 16;
const MAX_LINE: usize = 256;
const MAX_OUT: usize = 128 * 1024;
/// Without a line from the GPS for this long, its last fix no longer counts (the chip sends at
/// least twice a second).
const GPS_LOST: Duration = Duration::from_secs(2);

/// Daemon options.
#[derive(Debug, Clone)]
pub struct Opts {
    /// SD root (`/mnt/mmc`).
    pub sd: PathBuf,
    /// Our socket.
    pub socket: PathBuf,
    /// The GPS mux socket.
    pub gps_socket: PathBuf,
    /// The recorder socket for `mark` (None: never lock clips).
    pub recorder_socket: Option<PathBuf>,
    /// Use the accelerometer.
    pub accel: bool,
    /// Write telemetry sidecars (off once the recorder writes them itself).
    pub sidecars: bool,
    /// Added to the system clock to get camera local time, besides the zone file's offset
    /// (bench runs).
    pub clock_offset_s: i64,
    /// The zone file camweb keeps (docs/CONTRACTS.md "Camera clock": the system clock holds
    /// UTC; local time is it plus this offset). Read every 10 s; missing: UTC.
    pub zone_file: Option<PathBuf>,
    /// GPS receiver name for sidecar headers.
    pub receiver: Option<String>,
    /// A clock to use instead of the system clock (camera local ms; the simulator's).
    pub clock: Option<std::sync::Arc<std::sync::atomic::AtomicI64>>,
    /// Settings file (`/data/perfd.json`; None: not kept).
    pub settings: Option<PathBuf>,
    /// powerd's socket for the heat step (None: no heat rules).
    pub powerd_socket: Option<PathBuf>,
    /// Our socket's mode (0600; 0660 with `socket_group` lets camweb in).
    pub socket_mode: u32,
    /// Group given to our socket (from `/etc/group`), e.g. `dtt-ctl`.
    pub socket_group: Option<String>,
    /// On demand (supervisor `start:perfd`): [`Daemon::run`] returns once nothing has needed
    /// perfd for this many seconds ([`Daemon::busy`]): no hold, no armed or running test, no
    /// lap session. Subscribed clients alone do not keep it. 0: never.
    pub idle_exit_s: u64,
}

/// perfd's settings.
#[derive(Debug, Clone, PartialEq, serde::Serialize, Deserialize)]
pub struct Settings {
    /// Constellation mode name ([`crate::mux::MODES`]) or `chip`.
    #[serde(default = "chip")]
    pub gps_mode: String,
    /// GPS rate while performance mode holds the chip: 10, or 20/25 for the mux's "GPS only,
    /// high rate" profile (`rate N gps`; GPS only while held, `gps_mode` again afterwards).
    #[serde(default = "ten")]
    pub gps_rate_hz: u32,
}

fn chip() -> String {
    "chip".into()
}

fn ten() -> u32 {
    10
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            gps_mode: chip(),
            gps_rate_hz: ten(),
        }
    }
}

impl Settings {
    /// The lease line for the mux (`rate 10`, `rate 20 gps`).
    pub fn lease(&self) -> String {
        if crate::mux::is_high_rate(self.gps_rate_hz) {
            format!("rate {} gps", self.gps_rate_hz)
        } else {
            "rate 10".into()
        }
    }
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            sd: "/mnt/mmc".into(),
            socket: "/tmp/perfd.sock".into(),
            gps_socket: "/tmp/gps.sock".into(),
            recorder_socket: Some("/tmp/recorderd.sock".into()),
            accel: true,
            sidecars: true,
            clock_offset_s: 0,
            zone_file: Some(dtt_core::clock::ZONE_FILE.into()),
            receiver: None,
            clock: None,
            settings: Some("/data/perfd.json".into()),
            powerd_socket: Some("/tmp/powerd.sock".into()),
            socket_mode: 0o600,
            socket_group: None,
            idle_exit_s: 0,
        }
    }
}

struct Client {
    stream: UnixStream,
    inbuf: Vec<u8>,
    out: Vec<u8>,
    subscribed: bool,
    live: bool,
    dead: bool,
}

impl Client {
    fn send(&mut self, v: &Value) {
        let s = v.to_string();
        if self.out.len() + s.len() > MAX_OUT {
            self.dead = true;
            return;
        }
        self.out.extend_from_slice(s.as_bytes());
        self.out.push(b'\n');
    }
}

struct Gps {
    stream: UnixStream,
    inbuf: Vec<u8>,
    lease: u32,
}

/// A `subscribe` connection to powerd, for `thermal`.
struct Power {
    stream: UnixStream,
    inbuf: Vec<u8>,
}

/// Heat step from which watching alone no longer raises the GPS to 10 Hz (powerd step 2,
/// `hot`; API.md §5.2 `thermal`).
pub const HEAT_NO_WATCH: u8 = 2;
/// Heat step from which tests and lap sessions end and are refused (step 3, `critical`).
pub const HEAT_NO_TESTS: u8 = 3;

#[cfg(target_os = "linux")]
type Chip = crate::accel::i2c::Chip;

/// The daemon.
pub struct Daemon {
    opts: Opts,
    engine: Engine,
    store: Store,
    sidecars: Option<Sidecars>,
    watcher: Option<Watcher>,
    listener: UnixListener,
    clients: Vec<Client>,
    gps: Option<Gps>,
    gps_retry: Option<Instant>,
    power: Option<Power>,
    power_retry: Option<Instant>,
    heat_step: u8,
    shutdown_pending: bool,
    asm: Assembler,
    last_line: Option<Instant>,
    holds: HashMap<String, Instant>,
    settings: Settings,
    session_id: Option<String>,
    /// The lap session's last save failed: the card does not have all of its laps.
    lap_unsaved: bool,
    best_lap: Option<f64>,
    pending_lap: Option<(i64, u32, f64, String, bool)>,
    last_state: Value,
    last_state_sent: Option<Instant>,
    next_tick: Instant,
    next_cleanup: Instant,
    started: Instant,
    /// The zone file's offset and when it was read.
    zone: std::cell::Cell<(Option<Instant>, i64)>,
    #[cfg(target_os = "linux")]
    chip: Option<Chip>,
    chip_errors: u32,
    chip_retry: Option<Instant>,
    next_accel: Instant,
    accel_hz: f64,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    last_sample: Option<[f64; 3]>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    accel_dups: u64,
}

/// The gid of `name` in an `/etc/group` text.
pub fn group_id(etc_group: &str, name: &str) -> Option<u32> {
    etc_group.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next()? == name).then_some(())?;
        f.nth(1)?.parse().ok()
    })
}

fn realtime_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// `poll`'s timeout for `d`, rounded up to the millisecond: rounded down, the last part of a
/// millisecond before a deadline was a busy loop of timeouts of 0.
fn poll_ms(d: Duration) -> libc::c_int {
    d.as_micros().div_ceil(1000) as libc::c_int
}

/// The accelerometer's next read after the one due at `due` and made at `now`: a period after
/// `due`, so that late wake-ups do not add up to a lower rate than the chip's. More than one
/// period late, the count starts again from `now`: the missed samples are gone.
fn next_read(due: Instant, now: Instant, period: Duration) -> Instant {
    if now > due + period {
        now + period
    } else {
        due + period
    }
}

fn fail(e: CmdError) -> Value {
    json!({"ok": false, "error": e.code, "message": e.message})
}

fn bad(msg: &str) -> Value {
    json!({"ok": false, "error": "invalid_value", "message": msg})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nmea::Fix;
    use dtt_core::media::{Camera, Category};

    #[test]
    fn group_lookup() {
        let g = "root:x:0:\ndtt-ctl:x:2001:camweb,netd\nmedia:x:2002:\n";
        assert_eq!(super::group_id(g, "dtt-ctl"), Some(2001));
        assert_eq!(super::group_id(g, "dtt"), None);
    }

    #[test]
    fn poll_waits_until_the_deadline() {
        let us = std::time::Duration::from_micros;
        assert_eq!(super::poll_ms(us(0)), 0);
        assert_eq!(super::poll_ms(us(1)), 1);
        assert_eq!(super::poll_ms(us(31_000)), 31);
        assert_eq!(super::poll_ms(us(31_250)), 32);
    }

    /// 32 Hz reads, each made up to a few milliseconds after it was due: still 32 a second. A
    /// long stall is not followed by a burst.
    #[test]
    fn late_reads_do_not_lower_the_rate() {
        let ms = std::time::Duration::from_millis;
        let period = std::time::Duration::from_secs_f64(1.0 / 32.0);
        let start = std::time::Instant::now();
        let mut due = start;
        for i in 0..320 {
            due = super::next_read(due, due + ms(i % 10), period);
        }
        assert!((due - start).abs_diff(ms(10_000)) < ms(1));
        let now = due + ms(500);
        due = super::next_read(due, now, period);
        assert_eq!(due, now + period);
    }

    /// 2026-12-18T10:00:00Z.
    const T0: f64 = 1_797_588_000.0;

    /// A daemon with a subscribed client (what it is told stays in `out`) and an open session.
    fn lap_daemon(tag: &str) -> (Daemon, PathBuf) {
        let dir = std::env::temp_dir().join(format!("perfd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut d = Daemon::new(Opts {
            sd: dir.join("sd"),
            socket: dir.join("p.sock"),
            gps_socket: dir.join("none.sock"),
            recorder_socket: None,
            accel: false,
            zone_file: None,
            clock: Some(Default::default()),
            settings: None,
            powerd_socket: None,
            ..Opts::default()
        })
        .unwrap();
        d.clients.push(Client {
            stream: UnixStream::pair().unwrap().0,
            inbuf: Vec::new(),
            out: Vec::new(),
            subscribed: true,
            live: false,
            dead: false,
        });
        let line = r#"line set {"lat":52.0,"lon":13.0,"heading_deg":90.0,"width_m":30.0}"#;
        assert_eq!(d.command(line)["ok"], true);
        assert_eq!(d.command("lap start")["ok"], true);
        (d, dir)
    }

    /// Minute `m` at 10 Hz with a new clip: over the line, or somewhere else.
    fn minute(d: &mut Daemon, m: u32, over_line: bool) {
        for i in 0..600 {
            let s = f64::from(m * 60) + f64::from(i) * 0.1;
            let t = T0 + s;
            let ms = (t * 1000.0).round() as i64;
            d.opts.clock.as_ref().unwrap().store(ms, Ordering::Relaxed);
            if i == 0 {
                let l = engine::fmt_local(T0 as i64 + i64::from(m) * 60).replace(['-', ':'], "");
                let name = format!("NO{}-{:06}F.mp4", l.replace('T', "-"), m + 1);
                let sc = d.sidecars.as_mut().unwrap();
                sc.on_file(Category::Normal, Camera::Front, &name, ms, 10.0);
            }
            let f = Fix {
                t_ms: ms,
                dated: true,
                valid: true,
                lat: Some(52.0),
                lon: Some(if over_line {
                    13.0 + (f64::from(i) - 299.5) * 1.5e-5
                } else {
                    13.1
                }),
                speed_mps: 10.0,
                heading_deg: Some(90.0),
                satellites: Some(12),
                hdop: Some(0.7),
                fix_type: Some(3),
                ..Fix::default()
            };
            let outs = d.engine.on_fix(&f, s, Some(ms));
            d.handle(outs);
            d.end_forgotten_lap(s);
        }
    }

    fn results_told(d: &Daemon) -> Vec<Value> {
        String::from_utf8_lossy(&d.clients[0].out)
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|v| v["type"] == "event")
            .collect()
    }

    /// Eight laps at 10 Hz, then an hour of driving on: the end of the session changes nothing
    /// in what was saved after the last lap (all fixes, quality, clips), and tells the clients.
    #[test]
    fn a_forgotten_session_keeps_its_last_save() {
        let (mut d, dir) = lap_daemon("forgotten");
        for m in 0..9 {
            minute(&mut d, m, true);
        }
        let id = d.session_id.clone().unwrap();
        let read = |ext| std::fs::read(d.store.dir().join(format!("{id}.{ext}"))).unwrap();
        let before = (read("json"), read("rows.csv"));
        let (r, _, rows) = d.store.load(&id).unwrap();
        assert_eq!(r.laps_list.len(), 8);
        assert!(rows.len() > 4800, "{}", rows.len());
        assert_eq!(
            (r.summary.quality.as_str(), r.summary.rate_hz),
            ("good", 10.0)
        );
        assert_eq!(r.summary.clips.len(), 9);
        assert!(results_told(&d).is_empty());
        for m in 9..70 {
            minute(&mut d, m, false);
        }
        assert!(!d.engine.wants_sensors(), "never ended");
        assert_eq!(d.session_id, None);
        let (r, _, rows_after) = d.store.load(&id).unwrap();
        assert_eq!(rows_after.len(), rows.len());
        assert_eq!(
            (r.summary.quality.as_str(), r.summary.rate_hz),
            ("good", 10.0)
        );
        let read = |ext| std::fs::read(d.store.dir().join(format!("{id}.{ext}"))).unwrap();
        assert!(before == (read("json"), read("rows.csv")), "saved again");
        let ev = results_told(&d);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0]["data"]["result_id"], id.as_str());
        assert_eq!(ev[0]["data"]["quality"], "good");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The card refused the save after the last lap: the laps are saved at the end after all.
    /// A session deleted while it was open does not come back.
    #[test]
    fn a_forgotten_session_is_saved_when_its_last_save_failed() {
        let (mut d, dir) = lap_daemon("unsaved");
        let results = d.store.dir().to_path_buf();
        std::fs::create_dir_all(results.parent().unwrap()).unwrap();
        std::fs::write(&results, b"in the way").unwrap();
        for m in 0..3 {
            minute(&mut d, m, true);
        }
        let id = d.session_id.clone().unwrap();
        assert!(d.lap_unsaved);
        std::fs::remove_file(&results).unwrap();
        d.end_forgotten_lap(1e5);
        let (r, _, _) = d.store.load(&id).unwrap();
        assert_eq!(r.laps_list.len(), 2);
        assert_eq!(results_told(&d).len(), 1);

        assert_eq!(d.command("lap start")["ok"], true);
        for m in 10..13 {
            minute(&mut d, m, true);
        }
        let id = d.session_id.clone().unwrap();
        assert_eq!(d.command(&format!("delete {id}"))["ok"], true);
        d.end_forgotten_lap(2e5);
        assert!(!d.engine.wants_sensors());
        assert!(d.store.load(&id).is_err());
        assert_eq!(results_told(&d).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[derive(Deserialize)]
struct RefReq {
    result_id: String,
    lap: Option<u32>,
}

impl Daemon {
    /// Binds the socket and opens what is there (GPS and the chip are retried later).
    pub fn new(opts: Opts) -> io::Result<Daemon> {
        let _ = std::fs::remove_file(&opts.socket);
        let listener = UnixListener::bind(&opts.socket)?;
        std::fs::set_permissions(
            &opts.socket,
            std::fs::Permissions::from_mode(opts.socket_mode & 0o770),
        )?;
        if let Some(g) = &opts.socket_group {
            let gid = group_id(
                &std::fs::read_to_string("/etc/group").unwrap_or_default(),
                g,
            )
            .ok_or_else(|| io::Error::other(format!("no group {g}")))?;
            std::os::unix::fs::chown(&opts.socket, None, Some(gid))?;
        }
        listener.set_nonblocking(true)?;
        #[cfg(target_os = "linux")]
        let chip = if opts.accel {
            match Chip::open(crate::accel::BUS, crate::accel::ADDR) {
                Ok(c) => Some(c),
                Err(e) => {
                    eprintln!("perfd: accelerometer: {e}");
                    None
                }
            }
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        let cfg = chip.as_ref().map(|c| c.cfg);
        #[cfg(not(target_os = "linux"))]
        let cfg: Option<crate::accel::ChipConfig> = None;
        let accel_info = cfg.map(|c| AccelInfo {
            chip: "MC3413".into(),
            range_g: c.range_g,
            rate_hz: c.rate_hz,
            axes: "chip".into(),
        });
        let store = Store::new(&opts.sd);
        let settings: Settings = opts
            .settings
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut engine = Engine::new(cfg);
        engine.set_gps_mode(&settings.gps_mode);
        if let Some(id) = store.newest() {
            engine.set_last_result(id);
        }
        let now = Instant::now();
        Ok(Daemon {
            sidecars: opts
                .sidecars
                .then(|| Sidecars::new(&opts.sd, accel_info, opts.receiver.clone())),
            watcher: opts.sidecars.then(|| Watcher::new(&opts.sd)),
            opts,
            engine,
            store,
            listener,
            clients: Vec::new(),
            gps: None,
            gps_retry: None,
            power: None,
            power_retry: None,
            heat_step: 0,
            shutdown_pending: false,
            asm: Assembler::default(),
            last_line: None,
            holds: HashMap::new(),
            settings,
            session_id: None,
            lap_unsaved: false,
            best_lap: None,
            pending_lap: None,
            last_state: Value::Null,
            last_state_sent: None,
            next_tick: now,
            next_cleanup: now + Duration::from_secs(60),
            started: now,
            zone: std::cell::Cell::new((None, 0)),
            #[cfg(target_os = "linux")]
            chip,
            chip_errors: 0,
            chip_retry: None,
            next_accel: now,
            accel_hz: cfg.map_or(32.0, |c| c.rate_hz),
            last_sample: None,
            accel_dups: 0,
        })
    }

    fn mono(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn local_now_ms(&self) -> i64 {
        let base = match &self.opts.clock {
            // The simulator's clock is camera local time already.
            Some(c) => return c.load(Ordering::Relaxed) + self.opts.clock_offset_s * 1000,
            None => realtime_ms(),
        };
        base + (self.opts.clock_offset_s + self.zone_offset_s()) * 1000
    }

    /// The zone file's offset (seconds east of UTC), read at most every 10 s.
    fn zone_offset_s(&self) -> i64 {
        let (at, off) = self.zone.get();
        if at.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return off;
        }
        let off = self
            .opts
            .zone_file
            .as_deref()
            .and_then(dtt_core::clock::read_offset)
            .unwrap_or(0);
        self.zone.set((Some(Instant::now()), off));
        off
    }

    fn has_chip(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.chip.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    fn snapshot(&self) -> Value {
        json!({"performance": self.engine.section()})
    }

    fn broadcast(&mut self, v: &Value, live_only: bool) {
        for c in self
            .clients
            .iter_mut()
            .filter(|c| c.subscribed && (!live_only || c.live))
        {
            c.send(v);
        }
    }

    /// Publishes the section when it changed: at once for the state, test, lap and result
    /// parts, at most once a second for the GPS and accelerometer figures.
    fn publish_state(&mut self, force: bool) {
        let sec = serde_json::to_value(self.engine.section()).unwrap_or(Value::Null);
        if sec == self.last_state {
            return;
        }
        let strip = |v: &Value| {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("gps");
                o.remove("accel");
            }
            v
        };
        let major = strip(&sec) != strip(&self.last_state);
        let due = self
            .last_state_sent
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if major || due || force {
            self.last_state = sec.clone();
            self.last_state_sent = Some(Instant::now());
            self.broadcast(
                &json!({"type": "state", "data": {"performance": sec}}),
                false,
            );
        }
    }

    fn update_active(&mut self) {
        let now = Instant::now();
        self.holds.retain(|_, until| *until > now);
        self.engine
            .set_active(!self.holds.is_empty() && self.heat_step < HEAT_NO_WATCH);
    }

    /// Tests and lap sessions are refused while hot.
    fn too_hot(&self) -> bool {
        self.heat_step >= HEAT_NO_TESTS || self.shutdown_pending
    }

    fn power_connect(&mut self) {
        if self.power.is_some()
            || self
                .power_retry
                .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
        {
            return;
        }
        self.power_retry = Some(Instant::now());
        let Some(p) = &self.opts.powerd_socket else {
            return;
        };
        let Ok(mut st) = UnixStream::connect(p) else {
            return;
        };
        if st.write_all(b"subscribe\n").is_err() || st.set_nonblocking(true).is_err() {
            return;
        }
        self.power = Some(Power {
            stream: st,
            inbuf: Vec::new(),
        });
    }

    fn power_read(&mut self) {
        let Some(p) = self.power.as_mut() else {
            return;
        };
        let mut buf = [0u8; 2048];
        let mut dead = false;
        loop {
            match p.stream.read(&mut buf) {
                Ok(0) => {
                    dead = true;
                    break;
                }
                Ok(n) => p.inbuf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    dead = true;
                    break;
                }
            }
        }
        let mut thermal = None;
        while let Some(i) = p.inbuf.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = p.inbuf.drain(..=i).collect();
            if let Ok(v) = serde_json::from_slice::<Value>(&raw)
                && v["data"]["thermal"].is_object()
            {
                thermal = Some(v["data"]["thermal"].clone());
            }
        }
        if p.inbuf.len() > 64 * 1024 {
            dead = true;
        }
        if dead {
            // Without powerd the last known step stays (powerd restarts quickly).
            self.power = None;
        }
        if let Some(t) = thermal {
            let step = t["step"].as_u64().unwrap_or(0).min(3) as u8;
            let pending = t["actions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == "shutdown_pending"));
            self.on_heat(step, pending);
        }
    }

    /// Applies powerd's heat step: step 2 stops watching from holding 10 Hz, step 3 (or a
    /// pending shutdown) ends tests and lap sessions (a session's laps are saved) and closes
    /// the telemetry sidecar's buffers to the card.
    pub fn on_heat(&mut self, step: u8, shutdown_pending: bool) {
        if step == self.heat_step && shutdown_pending == self.shutdown_pending {
            return;
        }
        eprintln!(
            "perfd: heat step {step}{}",
            if shutdown_pending {
                ", shutdown pending"
            } else {
                ""
            }
        );
        self.heat_step = step;
        self.shutdown_pending = shutdown_pending;
        if self.too_hot() {
            self.engine.cancel();
            self.end_session();
            if let Some(sc) = self.sidecars.as_mut() {
                sc.flush();
            }
        }
        self.update_active();
        self.publish_state(false);
    }

    /// Ends the lap session, if there is one; the id its completed laps are saved under.
    fn end_session(&mut self) -> Option<String> {
        let id = self.engine.lap_stop().map(|s| self.save(s));
        self.session_id = None;
        self.lap_unsaved = false;
        id
    }

    /// Ends the lap session when it was forgotten ([`Engine::lap_forgotten`]). The save after
    /// its last lap stays as it is: since then the drive on has thinned the laps' own fixes and
    /// pushed their clips out of the tracker, so saving again would replace it with less. Only
    /// when that save failed is it made up for now.
    fn end_forgotten_lap(&mut self, mono: f64) {
        if !self.engine.lap_forgotten(mono) {
            return;
        }
        eprintln!("perfd: lap session ended: the line was not crossed for an hour");
        if self.lap_unsaved {
            self.end_session();
            return;
        }
        self.engine.lap_stop();
        // Gone from the card when it was deleted meanwhile: then there is nothing to tell.
        if let Some(id) = self.session_id.take()
            && let Ok(sm) = self.store.summary(&id)
        {
            self.announce(&sm);
        }
    }

    /// Tells the clients about a finished result. The section (with `last_result_id`) goes out
    /// first, so a client acting on the event sees it already.
    fn announce(&mut self, sm: &ResultSummary) {
        self.publish_state(false);
        let ev = EventKind::PerformanceResult {
            result_id: sm.id.clone(),
            result_kind: sm.kind.clone(),
            time_s: sm.time_s,
            quality: sm.quality.clone(),
        };
        self.broadcast(&json!({"type": "event", "data": ev}), false);
    }

    /// Handles one command line; the reply.
    pub fn command(&mut self, line: &str) -> Value {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        let ok = json!({"ok": true});
        match verb {
            "status" => json!({"ok": true, "data": self.snapshot()}),
            "hold" => {
                let (name, secs) = rest.split_once(' ').unwrap_or((rest, "30"));
                match secs.parse::<u64>() {
                    Ok(s) if !name.is_empty() && name.len() <= 32 && (1..=600).contains(&s) => {
                        self.holds
                            .insert(name.into(), Instant::now() + Duration::from_secs(s));
                        ok
                    }
                    _ => bad("hold <name> <1..600 s>"),
                }
            }
            "release" => {
                self.holds.remove(rest);
                ok
            }
            "setup" => match serde_json::from_str::<TestSetup>(rest) {
                Ok(s) => match self.engine.set_setup(s) {
                    Ok(s) => json!({"ok": true, "test": s}),
                    Err(e) => fail(e),
                },
                Err(e) => bad(&e.to_string()),
            },
            "arm" | "lap" if self.too_hot() && (verb == "arm" || rest == "start") => {
                json!({"ok": false, "error": "heat", "message": "the camera is too hot for tests"})
            }
            "arm" => {
                let s = if rest.is_empty() {
                    Ok(None)
                } else {
                    serde_json::from_str::<TestSetup>(rest).map(Some)
                };
                match s {
                    Ok(s) => match self.engine.arm(s) {
                        Ok(()) => ok,
                        Err(e) => fail(e),
                    },
                    Err(e) => bad(&e.to_string()),
                }
            }
            "cancel" => {
                self.engine.cancel();
                ok
            }
            "line" => {
                let (sub, arg) = rest.split_once(' ').unwrap_or((rest, ""));
                match sub {
                    "set" if arg.is_empty() => Self::line_reply(self.engine.line_here(None)),
                    "set" => match serde_json::from_str::<Value>(arg) {
                        Ok(v) if v.get("lat").is_some() => {
                            match serde_json::from_value::<LapLine>(v) {
                                Ok(l) => {
                                    let r = self.engine.set_line(l);
                                    Self::line_reply(r)
                                }
                                Err(e) => bad(&e.to_string()),
                            }
                        }
                        Ok(v) => {
                            let w = v.get("width_m").and_then(Value::as_f64);
                            let r = self.engine.line_here(w);
                            Self::line_reply(r)
                        }
                        Err(e) => bad(&e.to_string()),
                    },
                    "clear" => match self.engine.clear_line() {
                        Ok(()) => ok,
                        Err(e) => fail(e),
                    },
                    _ => bad("line set [json] | line clear"),
                }
            }
            "lap" => match rest {
                "start" => match self.engine.lap_start() {
                    Ok(()) => {
                        self.session_id = None;
                        self.best_lap = None;
                        ok
                    }
                    Err(e) => fail(e),
                },
                "stop" => {
                    let id = self.end_session();
                    json!({"ok": true, "result_id": id})
                }
                _ => bad("lap start | lap stop"),
            },
            "reference" => {
                if rest == "clear" {
                    match self.engine.set_reference(None) {
                        Ok(()) => ok,
                        Err(e) => fail(e),
                    }
                } else {
                    match serde_json::from_str::<RefReq>(rest) {
                        Ok(q) => self.reference(&q),
                        Err(e) => bad(&e.to_string()),
                    }
                }
            }
            "gps" => {
                let (sub, arg) = rest.split_once(' ').unwrap_or((rest, ""));
                match sub {
                    "mode" if arg == "chip" || crate::mux::mode_number(arg).is_some() => {
                        self.settings.gps_mode = arg.into();
                        let high = self
                            .gps
                            .as_ref()
                            .is_some_and(|g| crate::mux::is_high_rate(g.lease));
                        if !high {
                            self.engine.set_gps_mode(arg);
                        }
                        self.save_settings();
                        self.gps_send_mode();
                        ok
                    }
                    "rate" => match arg.parse::<u32>() {
                        Ok(hz) if hz == 10 || crate::mux::is_high_rate(hz) => {
                            self.settings.gps_rate_hz = hz;
                            self.save_settings();
                            // A held lease is sent again at the new rate.
                            if let Some(g) = self.gps.as_mut()
                                && g.lease != 0
                            {
                                g.lease = 1;
                            }
                            self.gps_lease();
                            json!({"ok": true, "rate_hz": hz})
                        }
                        _ => bad("gps rate 10|20|25 (20 and 25: GPS only while held)"),
                    },
                    _ => bad(
                        "gps mode chip|gps|bds|gps_bds|glonass|gps_glonass|bds_glonass|gps_bds_glonass, or gps rate 10|20|25",
                    ),
                }
            }
            "results" => {
                let n = rest.parse::<usize>().unwrap_or(8).clamp(1, 20);
                let page = self.store.list(n, None);
                json!({"ok": true, "items": page.items})
            }
            "speed" if rest == "reset" => {
                self.engine.speed_reset();
                ok
            }
            "delete" => match self.store.delete(rest) {
                Ok(true) => {
                    if self.engine.section().last_result_id.as_deref() == Some(rest)
                        && let Some(n) = self.store.newest()
                    {
                        self.engine.set_last_result(n);
                    }
                    ok
                }
                Ok(false) => {
                    json!({"ok": false, "error": "not_found", "message": "no such result"})
                }
                Err(e) => json!({"ok": false, "error": "unavailable", "message": e.to_string()}),
            },
            _ => json!({"ok": false, "error": "unknown_command", "message": "unknown command"}),
        }
    }

    fn line_reply(r: Result<LapLine, CmdError>) -> Value {
        match r {
            Ok(l) => json!({"ok": true, "line": l}),
            Err(e) => fail(e),
        }
    }

    fn reference(&mut self, q: &RefReq) -> Value {
        let Ok((detail, _, rows)) = self.store.load(&q.result_id) else {
            return json!({"ok": false, "error": "not_found", "message": "no such result"});
        };
        if detail.summary.kind != kind::LAP {
            return bad("not a lap session");
        }
        let n = q.lap.or_else(|| {
            detail
                .laps_list
                .iter()
                .min_by(|a, b| a.time_s.total_cmp(&b.time_s))
                .map(|l| l.n)
        });
        let Some(r) = n.and_then(|n| engine::lap_reference(&detail, &rows, n)) else {
            return json!({"ok": false, "error": "not_found", "message": "no such lap"});
        };
        match self.engine.set_reference(Some(r)) {
            Ok(()) => json!({"ok": true}),
            Err(e) => fail(e),
        }
    }

    /// Stores a result; its id.
    fn save(&mut self, mut s: Saved) -> String {
        let sm = &s.detail.summary;
        let id = match (&self.session_id, sm.kind.as_str()) {
            (Some(id), kind::LAP) => id.clone(),
            _ => self.store.new_id(&sm.kind, s.t0),
        };
        if sm.kind == kind::LAP {
            self.session_id = Some(id.clone());
        }
        s.detail.summary.id = id.clone();
        if let (Some(sc), Some(off)) = (&self.sidecars, self.engine.clock_offset_ms()) {
            let from = s.rows.first().map_or(s.t0, |r| r.t);
            let to = s.rows.last().map_or(s.t0, |r| r.t);
            s.detail.summary.clips = sc.ranges(from, to, s.t0, off, self.local_now_ms());
        }
        let r = self.store.save(&s.detail, s.t0, &s.rows);
        if s.detail.summary.kind == kind::LAP {
            self.lap_unsaved = r.is_err();
        }
        if let Err(e) = r {
            eprintln!("perfd: save {id}: {e}");
            return id;
        }
        self.engine.set_last_result(id.clone());
        let sm = &s.detail.summary;
        if !s.session_open {
            self.announce(sm);
        }
        if sm.kind != kind::LAP {
            let label = sm.test.as_ref().map(TestSetup::label);
            let t0_ms = (s.t0 * 1000.0).round() as i64;
            let end_ms = t0_ms + (sm.time_s.unwrap_or(0.0) * 1000.0).round() as i64;
            self.mark("test_start", t0_ms, &id, None, None, label.clone());
            self.mark("test_end", end_ms, &id, None, sm.time_s, label);
            self.lock_clip();
        }
        id
    }

    fn mark(
        &mut self,
        what: &str,
        t_ms: i64,
        id: &str,
        lap: Option<u32>,
        time_s: Option<f64>,
        label: Option<String>,
    ) {
        if let (Some(sc), Some(off)) = (self.sidecars.as_mut(), self.engine.clock_offset_ms()) {
            sc.mark(
                &Mark {
                    mark: what.into(),
                    t_ms,
                    result_id: Some(id.into()),
                    lap,
                    time_s,
                    label,
                },
                off,
            );
        }
    }

    /// Asks the recorder to lock the current clip (in a short-lived thread: never blocks the
    /// loop).
    fn lock_clip(&self) {
        let Some(p) = self.opts.recorder_socket.clone() else {
            return;
        };
        std::thread::spawn(move || {
            let r = (|| -> io::Result<String> {
                let mut s = UnixStream::connect(&p)?;
                s.set_read_timeout(Some(Duration::from_secs(2)))?;
                s.write_all(b"mark\n")?;
                let mut b = [0u8; 256];
                let n = s.read(&mut b)?;
                Ok(String::from_utf8_lossy(&b[..n]).trim().to_string())
            })();
            match r {
                Ok(reply) if reply.contains("\"ok\":true") => {}
                Ok(reply) => eprintln!("perfd: lock clip: {reply}"),
                Err(e) => eprintln!("perfd: lock clip: {e}"),
            }
        });
    }

    fn handle(&mut self, outs: Vec<Out>) {
        for o in outs {
            match o {
                Out::Sample(s) => {
                    let v = json!({"type": "sample", "data": s});
                    self.broadcast(&v, true);
                }
                Out::Record(r) => {
                    if let Some(sc) = self.sidecars.as_mut() {
                        sc.on_record(&r);
                    }
                }
                Out::LapDone(l) => {
                    let end_ms = engine::parse_time(&l.started_at)
                        .map(|t| ((t + l.time_s) * 1000.0).round() as i64);
                    let new_best = self.best_lap.is_none_or(|b| l.time_s < b);
                    if new_best {
                        self.best_lap = Some(l.time_s);
                    }
                    // The session is saved right after (same id); mark it there.
                    if let Some(t) = end_ms {
                        let id = self.session_id.clone().unwrap_or_default();
                        self.pending_lap = Some((t, l.n, l.time_s, id, new_best));
                    }
                }
                Out::Save(s) => {
                    let id = self.save(*s);
                    if let Some((t, n, time, _, best)) = self.pending_lap.take() {
                        self.mark("lap", t, &id, Some(n), Some(time), None);
                        if best {
                            self.lock_clip();
                        }
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ loop

    fn gps_connect(&mut self) {
        if self.gps.is_some()
            || self
                .gps_retry
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.gps_retry = Some(Instant::now());
        let Ok(mut st) = UnixStream::connect(&self.opts.gps_socket) else {
            return;
        };
        if st.write_all(b"subscribe\n").is_err() || st.set_nonblocking(true).is_err() {
            return;
        }
        self.gps = Some(Gps {
            stream: st,
            inbuf: Vec::new(),
            lease: 0,
        });
        // The chip keeps its own mode unless one is set (the mux remembers it while it runs).
        if self.settings.gps_mode != "chip" {
            self.gps_send_mode();
        }
    }

    fn gps_send_mode(&mut self) {
        let arg = match crate::mux::mode_number(&self.settings.gps_mode) {
            Some(n) => n.to_string(),
            None => "chip".into(),
        };
        if let Some(g) = self.gps.as_mut()
            && g.stream
                .write_all(format!("mode {arg}\n").as_bytes())
                .is_err()
        {
            self.gps = None;
        }
    }

    fn gps_lease(&mut self) {
        let want = if self.engine.wants_sensors() {
            self.settings.gps_rate_hz
        } else {
            0
        };
        if let Some(g) = self.gps.as_mut()
            && g.lease != want
        {
            let line = if want == 0 {
                "rate 0".to_string()
            } else {
                self.settings.lease()
            };
            if g.stream.write_all(format!("{line}\n").as_bytes()).is_ok() {
                g.lease = want;
                // The section shows what the chip runs: GPS only while the high-rate lease holds.
                let shown = if crate::mux::is_high_rate(want) {
                    "gps"
                } else {
                    self.settings.gps_mode.as_str()
                };
                self.engine.set_gps_mode(shown);
            } else {
                self.gps = None;
            }
        }
    }

    fn save_settings(&self) {
        if let Some(p) = &self.opts.settings
            && let Ok(b) = serde_json::to_vec(&self.settings)
        {
            let tmp = p.with_extension("tmp");
            if std::fs::write(&tmp, b)
                .and_then(|()| std::fs::rename(&tmp, p))
                .is_err()
            {
                eprintln!("perfd: cannot save {}", p.display());
            }
        }
    }

    fn gps_read(&mut self) {
        let mut lines = Vec::new();
        let mut dead = false;
        if let Some(g) = self.gps.as_mut() {
            let mut buf = [0u8; 4096];
            loop {
                match g.stream.read(&mut buf) {
                    Ok(0) => {
                        dead = true;
                        break;
                    }
                    Ok(n) => g.inbuf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        dead = true;
                        break;
                    }
                }
            }
            while let Some(p) = g.inbuf.iter().position(|b| *b == b'\n') {
                let l: Vec<u8> = g.inbuf.drain(..=p).collect();
                lines.push(String::from_utf8_lossy(&l).trim().to_string());
            }
            if g.inbuf.len() > 4096 {
                g.inbuf.clear();
            }
        }
        if dead {
            self.gps = None;
        }
        for l in lines {
            if !l.starts_with('$') {
                continue;
            }
            self.last_line = Some(Instant::now());
            if let Some(f) = self.asm.push(&l) {
                self.on_fix(&f);
            }
        }
    }

    fn on_fix(&mut self, f: &crate::nmea::Fix) {
        if !f.dated {
            return;
        }
        let outs = self
            .engine
            .on_fix(f, self.mono(), Some(self.local_now_ms()));
        self.handle(outs);
        self.publish_state(false);
    }

    fn accel_step(&mut self) {
        let now = Instant::now();
        if now < self.next_accel {
            return;
        }
        // At the chip's output rate (cardv's configuration, never changed here); a read that
        // returns the same sample as before means the chip had nothing new.
        let period = Duration::from_secs_f64(1.0 / self.accel_hz.max(1.0));
        self.next_accel = next_read(self.next_accel, now, period);
        #[cfg(target_os = "linux")]
        {
            if self.chip.is_none() {
                if self.opts.accel
                    && self
                        .chip_retry
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
                {
                    self.chip_retry = Some(now);
                    self.chip = Chip::open(crate::accel::BUS, crate::accel::ADDR).ok();
                }
                return;
            }
            let r = self.chip.as_mut().map(Chip::sample);
            match r {
                Some(Ok(a)) => {
                    self.chip_errors = 0;
                    if self.last_sample == Some(a) {
                        self.accel_dups += 1;
                        return;
                    }
                    self.last_sample = Some(a);
                    let m = self.mono();
                    if let Some(p) = self.engine.on_accel(a, m)
                        && let Some(sc) = self.sidecars.as_mut()
                    {
                        sc.on_fused(&p);
                    }
                }
                Some(Err(e)) => {
                    self.chip_errors += 1;
                    if self.chip_errors >= 10 {
                        eprintln!("perfd: accelerometer lost: {e}");
                        self.chip = None;
                        self.chip_retry = Some(now);
                    }
                }
                None => {}
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (&mut self.chip_errors, &mut self.chip_retry);
        }
    }

    fn tick(&mut self) {
        let now_ms = self.local_now_ms();
        if let Some(w) = self.watcher.as_mut() {
            let files = w.tick();
            self.on_files(files);
        }
        if let Some(sc) = self.sidecars.as_mut() {
            sc.tick(now_ms);
        }
        if Instant::now() >= self.next_cleanup {
            self.next_cleanup = Instant::now() + Duration::from_secs(900);
            if let Some(sc) = &self.sidecars {
                let n = sc.cleanup();
                if n > 0 {
                    eprintln!("perfd: removed {n} orphan telemetry sidecars");
                }
            }
        }
        // An epoch whose GGA never came.
        if self
            .last_line
            .is_some_and(|t| t.elapsed() > Duration::from_millis(300))
            && let Some(f) = self.asm.finish()
        {
            self.on_fix(&f);
        }
        if self.last_line.is_some_and(|t| t.elapsed() > GPS_LOST) {
            self.engine.gps_lost();
        }
        self.end_forgotten_lap(self.mono());
        self.publish_state(false);
    }

    fn on_files(&mut self, files: Vec<crate::watch::NewFile>) {
        if files.is_empty() {
            return;
        }
        let now = self.local_now_ms();
        let rate = self.engine.rate_hz();
        if let Some(sc) = self.sidecars.as_mut() {
            for (cat, cam, name) in files {
                sc.on_file(cat, cam, &name, now, rate);
            }
        }
    }

    fn clients_io(&mut self, readable: bool) {
        if readable {
            while let Ok((st, _)) = self.listener.accept() {
                if self.clients.len() >= MAX_CLIENTS || st.set_nonblocking(true).is_err() {
                    continue;
                }
                self.clients.push(Client {
                    stream: st,
                    inbuf: Vec::new(),
                    out: Vec::new(),
                    subscribed: false,
                    live: false,
                    dead: false,
                });
            }
        }
        for i in 0..self.clients.len() {
            let mut buf = [0u8; 1024];
            loop {
                match self.clients[i].stream.read(&mut buf) {
                    Ok(0) => {
                        self.clients[i].dead = true;
                        break;
                    }
                    Ok(n) => self.clients[i].inbuf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.clients[i].dead = true;
                        break;
                    }
                }
                if self.clients[i].inbuf.len() > 4 * MAX_LINE {
                    self.clients[i].dead = true;
                    break;
                }
            }
            while let Some(p) = self.clients[i].inbuf.iter().position(|b| *b == b'\n') {
                let raw: Vec<u8> = self.clients[i].inbuf.drain(..=p).collect();
                let line = String::from_utf8_lossy(&raw).trim().to_string();
                if line.len() > MAX_LINE {
                    self.clients[i].send(&bad("line too long"));
                    continue;
                }
                let reply = match line.as_str() {
                    "subscribe" | "subscribe live" => {
                        self.clients[i].subscribed = true;
                        self.clients[i].live = line.ends_with("live");
                        json!({"type": "snapshot", "data": self.snapshot()})
                    }
                    _ => {
                        let r = self.command(&line);
                        self.update_active();
                        r
                    }
                };
                self.clients[i].send(&reply);
                self.publish_state(false);
            }
        }
        for c in self.clients.iter_mut() {
            while !c.out.is_empty() && !c.dead {
                match c.stream.write(&c.out) {
                    Ok(0) => c.dead = true,
                    Ok(n) => {
                        c.out.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => c.dead = true,
                }
            }
        }
        self.clients.retain(|c| !c.dead);
    }

    /// One loop round, at most `max_ms`.
    pub fn step(&mut self, max_ms: u64) {
        self.gps_connect();
        self.power_connect();
        self.update_active();
        self.gps_lease();
        let now = Instant::now();
        let mut wake = self.next_tick.min(now + Duration::from_millis(max_ms));
        if self.has_chip() {
            wake = wake.min(self.next_accel);
        }
        let timeout = poll_ms(wake.saturating_duration_since(now));
        let mut fds = vec![libc::pollfd {
            fd: self.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        let gps_i = self.gps.as_ref().map(|g| {
            fds.push(libc::pollfd {
                fd: g.stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            fds.len() - 1
        });
        let power_i = self.power.as_ref().map(|p| {
            fds.push(libc::pollfd {
                fd: p.stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            fds.len() - 1
        });
        let watch_i = self.watcher.as_ref().and_then(Watcher::fd).map(|fd| {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            fds.len() - 1
        });
        for c in &self.clients {
            let mut ev = libc::POLLIN;
            if !c.out.is_empty() {
                ev |= libc::POLLOUT;
            }
            fds.push(libc::pollfd {
                fd: c.stream.as_raw_fd(),
                events: ev,
                revents: 0,
            });
        }
        // SAFETY: fds is a valid pollfd array for the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            return;
        }
        if gps_i.is_some_and(|i| fds[i].revents != 0) {
            self.gps_read();
        }
        if power_i.is_some_and(|i| fds[i].revents != 0) {
            self.power_read();
        }
        if watch_i.is_some_and(|i| fds[i].revents != 0)
            && let Some(w) = self.watcher.as_mut()
        {
            let files = w.on_ready();
            self.on_files(files);
        }
        self.accel_step();
        if Instant::now() >= self.next_tick {
            self.next_tick = Instant::now() + Duration::from_secs(1);
            self.tick();
        }
        self.clients_io(fds[0].revents != 0);
    }

    /// Whether anything needs perfd now: a hold, an armed or running test, a lap session, or
    /// a lap waiting to be saved. Connected clients do not count: the screen (shell) stays
    /// subscribed for as long as it runs and reconnects every 2 s, so a subscription alone
    /// would keep an on-demand perfd forever. Whoever shows Performance holds it (`hold`,
    /// renewed every 10 s: camweb while the app looks, the shell while its screen shows).
    pub fn busy(&self) -> bool {
        !self.holds.is_empty() || self.engine.wants_sensors() || self.pending_lap.is_some()
    }

    /// Runs until `stop` is set, or with `idle_exit_s` until [`Daemon::busy`] has been false
    /// that long; closes the open sidecar on the way out.
    pub fn run(&mut self, stop: &AtomicBool) {
        let mut idle_since = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            self.step(1000);
            if self.busy() {
                idle_since = Instant::now();
            } else if self.opts.idle_exit_s > 0
                && idle_since.elapsed() >= Duration::from_secs(self.opts.idle_exit_s)
            {
                eprintln!("perfd: idle for {} s, exiting", self.opts.idle_exit_s);
                break;
            }
        }
        if let Some(sc) = self.sidecars.as_mut() {
            sc.close();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.opts.socket);
    }
}
