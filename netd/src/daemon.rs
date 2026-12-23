//! The netd daemon: owns the hotspot (hostapd + udhcpd), the home link (wpa_supplicant +
//! udhcpc + mDNS) and the firewall, and answers camweb on the local socket ([`crate::ipc`]).
//!
//! All state changes go through one mutex. [`Netd::tick`] runs once a second: it applies a
//! pending rotation when due, restarts hostapd if it died (falling back to the next channel or
//! to 2.4 GHz after 3 failures in a row), moves the hotspot to the home network's channel in
//! concurrent mode ([`Netd::follow_home`]), and follows the home address for mDNS.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::caps::{Capabilities, ProbePaths};
use crate::dhcp::{self, DhcpParams};
use crate::firewall::{self, Policy, Role};
use crate::hostapd::{self, Band, ChannelBlock, HotspotParams, HotspotPrefs, Plan, Security};
use crate::identity::Mac;
use crate::mdns;
use crate::passphrase::Passphrase;
use crate::scan::{self, Bss, Link};
use crate::state::{self, Mode, Origin, State};
use crate::supplicant::{self, HomeNetwork};
use crate::sys::{Cmd, Sys};

/// Programs netd runs.
#[derive(Debug, Clone)]
pub struct Bins {
    pub hostapd: PathBuf,
    pub wpa_supplicant: PathBuf,
    pub udhcpd: PathBuf,
    pub udhcpc: PathBuf,
    pub udhcpc_script: PathBuf,
    pub iw: PathBuf,
    pub ip: PathBuf,
}

impl Default for Bins {
    fn default() -> Self {
        Bins {
            hostapd: "/usr/sbin/hostapd".into(),
            wpa_supplicant: "/usr/sbin/wpa_supplicant".into(),
            udhcpd: "/usr/sbin/udhcpd".into(),
            udhcpc: "/sbin/udhcpc".into(),
            udhcpc_script: "/usr/share/udhcpc/default.script".into(),
            iw: "/usr/sbin/iw".into(),
            ip: "/sbin/ip".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub run_dir: PathBuf,
    pub socket: PathBuf,
    pub hotspot_iface: String,
    /// Same as `hotspot_iface` when the driver cannot run AP and station at once.
    pub home_iface: String,
    pub hotspot_ip: Ipv4Addr,
    pub camweb_port: u16,
    pub prefs: HotspotPrefs,
    pub firewall: bool,
    pub bins: Bins,
    /// Extra places to look for iptables tools.
    pub tool_dirs: Vec<PathBuf>,
    /// How long hostapd must stay up after start to count as started.
    pub start_wait: Duration,
    /// Default delay of a rotation (API.md §10.4 `apply_in_s`).
    pub apply_delay_s: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            data_dir: "/data/netd".into(),
            run_dir: "/run/netd".into(),
            socket: "/run/netd/netd.sock".into(),
            hotspot_iface: "wlan0".into(),
            home_iface: "wlan1".into(),
            hotspot_ip: Ipv4Addr::new(192, 168, 1, 1),
            camweb_port: 8080,
            prefs: HotspotPrefs::default(),
            firewall: true,
            bins: Bins::default(),
            tool_dirs: Vec::new(),
            start_wait: Duration::from_secs(2),
            apply_delay_s: 10,
        }
    }
}

/// Hotspot run state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotspotState {
    Up,
    Down,
}

impl HotspotState {
    fn api(self) -> &'static str {
        match self {
            HotspotState::Up => "up",
            HotspotState::Down => "down",
        }
    }
}

/// Timers of the concurrent-mode channel follower, in seconds (README "Concurrent home Wi-Fi").
pub mod follow {
    /// How often the station's link is checked (`iw dev wlan1 link`).
    pub const LINK_EVERY_S: u64 = 10;
    /// The station must have been unconnected this long before the first scan.
    pub const GRACE_S: u64 = 20;
    /// At most one scan for the home network per this many seconds.
    pub const SCAN_EVERY_S: u64 = 60;
    /// netd scans other channels itself (`iw dev wlan1 scan`) only once no station has been on
    /// the hotspot for this long (and `iw dev wlan0 station dump` can be read). Each channel
    /// visited takes the radio off the hotspot's channel for a moment, which stalls a phone's
    /// live video (CAMERA-ISSUES A57). Otherwise netd reads only the kernel's scan cache, which
    /// wpa_supplicant fills from the hotspot's frequency alone (`scan_freq`).
    pub const QUIET_S: u64 = 60;
    /// At most one hotspot move per this many seconds.
    pub const MOVE_EVERY_S: u64 = 300;
    /// With a phone on the hotspot (or when that is unknown), the station must have been
    /// failing this long before the hotspot moves.
    pub const PHONE_WAIT_S: u64 = 600;
    /// A channel hostapd failed on is not followed again for this long.
    pub const FAILED_BACKOFF_S: u64 = 1800;
    /// The home network is on the hotspot's channel but the station has not joined for this
    /// long: wpa_supplicant is restarted (stale BSS, temporary disable) ...
    pub const STUCK_S: u64 = 120;
    /// ... at most once per this many seconds.
    pub const KICK_EVERY_S: u64 = 300;
    /// A BSS on the hotspot's channel this close (dB) to the strongest one keeps the hotspot
    /// where it is (two access points of one network on different channels).
    pub const STAY_MARGIN_DB: f32 = 10.0;
}

/// Why the hotspot does not follow the home network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Blocked {
    band: Band,
    channel: u8,
    reason: &'static str,
}

/// State of the concurrent-mode channel follower.
#[derive(Debug, Default)]
struct Follow {
    /// The home network's band and channel, from the link or the last scan.
    home: Option<(Band, u8)>,
    blocked: Option<Blocked>,
    next_link: u64,
    next_scan: u64,
    /// Since when the station has not been connected.
    down_since: Option<u64>,
    last_move: Option<u64>,
    last_kick: Option<u64>,
    /// A channel hostapd failed on and when it may be tried again.
    failed: Option<(Band, u8, u64)>,
    /// The last deferral logged, so it is logged once.
    note: Option<String>,
    /// Whether the last scan found the home network (logged on change).
    seen: Option<bool>,
    /// When a station (or an unreadable station list) was last seen on the hotspot, or netd's
    /// first look if none has been seen since.
    busy_at: Option<u64>,
    /// Why netd may or may not scan other channels (logged on change), see
    /// [`follow::QUIET_S`].
    scan_mode: Option<&'static str>,
    /// The hotspot's operating frequency when it differs from its planned channel (logged on
    /// change).
    moved_to: Option<u32>,
}

/// udhcpd or udhcpc. Neither ends by itself; if one dies (killed for memory), phones join the
/// hotspot and get no address, or home Wi-Fi loses its own at the next lease. [`Netd::keep`]
/// starts it again.
#[derive(Debug, Default)]
struct Dhcp {
    pid: Option<u32>,
    /// The next start, not before this; a process that lives until then has recovered.
    next: u64,
    /// The wait after the last start by [`Netd::keep`]; 0 while it runs as it should.
    wait_s: u64,
}

/// How long `rotate` and `home_clear` wait while netd is busy (starting hostapd takes 2 s a
/// channel) before they answer `busy` with nothing changed. Shorter than camweb waits for the
/// answer, so a request camweb gave up on is not carried out behind its back.
pub const BUSY_AFTER: Duration = Duration::from_secs(4);

/// A DHCP process that dies again is started after 5 s, doubling to a minute.
const DHCP_WAIT_S: (u64, u64) = (5, 60);

struct Inner {
    /// The state netd runs with. Saved as is, except a home network set with `persist: false`
    /// ([`Inner::kept_home`]).
    st: State,
    /// `Some` while `st.home` was set with `persist: false` (debug images: the lab access
    /// point): the home network state.json keeps meanwhile, which every save writes in place
    /// of `st.home`, so the lab network never reaches the file and a later image cannot join it.
    kept_home: Option<Option<HomeNetwork>>,
    caps: Capabilities,
    security: Security,
    pmf: bool,
    /// Channel plans from the preferences and the driver.
    base_plans: Vec<Plan>,
    /// What hostapd tries: `base_plans`, led by the home network's channel once followed.
    plans: Vec<Plan>,
    plan_idx: usize,
    hotspot: HotspotState,
    hostapd: Option<u32>,
    udhcpd: Dhcp,
    failures: u32,
    /// Unix time a rotation is applied at.
    pending: Option<u64>,
    /// When the link to a home network already forgotten is dropped ([`Netd::home_clear`]).
    home_off: Option<u64>,
    /// Unix time of the next attempt after every plan failed.
    retry_at: Option<u64>,
    supplicant: Option<u32>,
    /// The `freq_list` and `scan_freq` wpa_supplicant was started with.
    supplicant_freq: Option<u32>,
    udhcpc: Dhcp,
    follow: Follow,
    home_ip: Option<(Ipv4Addr, u8)>,
    mdns: Option<mdns::Responder>,
    firewall: firewall::Status,
    log: Vec<String>,
}

/// See the module documentation.
pub struct Netd {
    sys: Arc<dyn Sys>,
    cfg: Config,
    inner: Mutex<Inner>,
    subs: Mutex<Vec<SyncSender<String>>>,
    /// Test hook: bind mDNS on loopback instead of 0.0.0.0:5353.
    mdns_bind: Mutex<Option<SocketAddrV4>>,
}

/// An error for a socket reply: `(code, message)`.
pub type ApiError = (&'static str, String);

impl Netd {
    pub fn new(sys: Arc<dyn Sys>, cfg: Config) -> Result<Netd, String> {
        for (d, mode) in [(&cfg.data_dir, 0o700), (&cfg.run_dir, 0o700)] {
            sys.create_dir_all(d, mode)
                .map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let hw: Option<Mac> = sys
            .read_string(Path::new(&format!(
                "/sys/class/net/{}/address",
                cfg.hotspot_iface
            )))
            .ok()
            .and_then(|s| s.trim().parse().ok());
        let (st, origin) = state::load_or_init(sys.as_ref(), &cfg.data_dir.join("state.json"), hw)
            .map_err(|e| format!("state: {e}"))?;
        let caps = Capabilities::detect(
            sys.as_ref(),
            &ProbePaths {
                hostapd: cfg.bins.hostapd.clone(),
                wpa_supplicant: cfg.bins.wpa_supplicant.clone(),
                iw: cfg.bins.iw.clone(),
                phy_iface: cfg.hotspot_iface.clone(),
                tool_dirs: cfg.tool_dirs.clone(),
            },
        );
        let (security, pmf) = hostapd::security(&caps, &cfg.prefs);
        let plans = hostapd::plans(&caps, &cfg.prefs);
        let mut log = Vec::new();
        match origin {
            Origin::Created => log.push("state: first start, new BSSID record and passphrase".into()),
            Origin::Replaced => log.push(
                "state: state.json was invalid (kept as state.json.corrupt); new passphrase, phones must pair again"
                    .into(),
            ),
            Origin::Loaded => {}
        }
        Ok(Netd {
            sys,
            cfg,
            inner: Mutex::new(Inner {
                st,
                kept_home: None,
                caps,
                security,
                pmf,
                base_plans: plans.clone(),
                plans,
                plan_idx: 0,
                hotspot: HotspotState::Down,
                hostapd: None,
                udhcpd: Dhcp::default(),
                failures: 0,
                pending: None,
                home_off: None,
                retry_at: None,
                supplicant: None,
                supplicant_freq: None,
                udhcpc: Dhcp::default(),
                follow: Follow::default(),
                home_ip: None,
                mdns: None,
                firewall: firewall::Status::NotApplied,
                log,
            }),
            subs: Mutex::new(Vec::new()),
            mdns_bind: Mutex::new(None),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("netd state")
    }

    /// [`Netd::lock`], but `busy` after [`BUSY_AFTER`].
    fn lock_soon(&self) -> Result<MutexGuard<'_, Inner>, ApiError> {
        let end = Instant::now() + BUSY_AFTER;
        loop {
            match self.inner.try_lock() {
                Ok(g) => return Ok(g),
                Err(TryLockError::Poisoned(_)) => panic!("netd state"),
                Err(TryLockError::WouldBlock) if Instant::now() >= end => {
                    return Err(("busy", "netd is busy, nothing changed".into()));
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// Test hook, see the field.
    pub fn set_mdns_bind(&self, a: SocketAddrV4) {
        *self.mdns_bind.lock().expect("mdns bind") = Some(a);
    }

    /// Log lines since the last call (main prints them).
    pub fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().log)
    }

    pub fn capabilities(&self) -> Capabilities {
        self.lock().caps.clone()
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    fn sys(&self) -> &dyn Sys {
        self.sys.as_ref()
    }

    fn concurrent(&self, g: &Inner) -> bool {
        g.caps.driver.ap_and_station && self.cfg.home_iface != self.cfg.hotspot_iface
    }

    /// Firewall, hotspot, home link.
    pub fn start(&self) {
        let mut g = self.lock();
        if self.cfg.firewall {
            self.apply_firewall(&mut g);
        }
        if g.st.mode == Mode::Hotspot {
            self.bring_up_hotspot(&mut g, 0);
        }
        if g.st.home.is_some() && (g.st.mode == Mode::Home || self.concurrent(&g)) {
            self.start_home(&mut g);
        }
    }

    /// Stops every process netd started.
    pub fn shutdown(&self) {
        let mut g = self.lock();
        self.stop_hotspot(&mut g);
        self.stop_home(&mut g);
    }

    fn policy(&self, g: &Inner) -> Policy {
        let mut ifaces = vec![(self.cfg.hotspot_iface.clone(), Role::Hotspot)];
        if self.cfg.home_iface != self.cfg.hotspot_iface {
            ifaces.push((self.cfg.home_iface.clone(), Role::Home));
        } else if g.st.mode == Mode::Home {
            ifaces[0].1 = Role::Home;
        }
        Policy {
            ifaces,
            camweb_port: self.cfg.camweb_port,
            conntrack: g.caps.netfilter.conntrack,
            serve_dns: false,
            mdns: true,
            extra_tcp: Vec::new(),
        }
    }

    fn apply_firewall(&self, g: &mut Inner) {
        let p = self.policy(g);
        g.firewall = firewall::apply(self.sys(), &g.caps.netfilter, &p);
        let msg = format!(
            "firewall: {}",
            serde_json::to_string(&g.firewall).unwrap_or_default()
        );
        g.log.push(msg);
    }

    // ------------------------------------------------------------------ hotspot

    fn ip(&self, args: &[&str]) -> bool {
        let cmd = Cmd::new(self.cfg.bins.ip.display().to_string()).args(args.iter().copied());
        self.sys().run(&cmd).is_ok_and(|o| o.ok())
    }

    fn params(&self, g: &Inner, plan: Plan) -> HotspotParams {
        HotspotParams {
            iface: self.cfg.hotspot_iface.clone(),
            bssid: g.st.bssid(),
            passphrase: g.st.passphrase(),
            plan,
            security: g.security,
            pmf: g.pmf,
            country: self.cfg.prefs.country.clone(),
            max_stations: self.cfg.prefs.max_stations,
            ctrl_dir: None,
        }
    }

    fn udhcpd_conf(&self) -> PathBuf {
        self.cfg.run_dir.join("udhcpd.conf")
    }

    fn udhcpd_cmd(&self) -> Cmd {
        Cmd::new(self.cfg.bins.udhcpd.display().to_string())
            .arg("-f")
            .arg(self.udhcpd_conf().display().to_string())
    }

    fn udhcpc_cmd(&self) -> Cmd {
        Cmd::new(self.cfg.bins.udhcpc.display().to_string()).args([
            "-f",
            "-i",
            self.cfg.home_iface.as_str(),
            "-s",
            &self.cfg.bins.udhcpc_script.display().to_string(),
        ])
    }

    /// Starts a DHCP process that died again; logs the first death and the recovery only.
    fn keep(&self, name: &str, cmd: Cmd, d: &mut Dhcp, log: &mut Vec<String>, now: u64) {
        if d.pid.is_some_and(|p| self.sys().alive(p)) {
            if d.wait_s > 0 && now >= d.next {
                log.push(format!("{name}: running again"));
                d.wait_s = 0;
            }
            return;
        }
        d.pid = None;
        if d.wait_s > 0 && now < d.next {
            return;
        }
        if d.wait_s == 0 {
            log.push(format!("{name}: died; starting it again"));
        }
        d.wait_s = (d.wait_s * 2).clamp(DHCP_WAIT_S.0, DHCP_WAIT_S.1);
        d.next = now + d.wait_s;
        d.pid = self.sys().spawn(&cmd).ok();
    }

    fn stop_hotspot(&self, g: &mut Inner) {
        let dhcp = std::mem::take(&mut g.udhcpd).pid;
        for pid in [g.hostapd.take(), dhcp].into_iter().flatten() {
            self.sys().terminate(pid);
        }
        g.hotspot = HotspotState::Down;
    }

    /// Writes the files, sets the interface and starts hostapd and udhcpd for one plan.
    fn try_plan(&self, g: &mut Inner, plan: Plan) -> Result<(), String> {
        let text = hostapd::render(&self.params(g, plan));
        hostapd::check(&text).map_err(|e| format!("generated config rejected: {e}"))?;
        let conf = self.cfg.run_dir.join("hostapd.conf");
        self.sys()
            .write_atomic(&conf, text.as_bytes(), 0o600)
            .map_err(|e| format!("{}: {e}", conf.display()))?;
        let dconf = self.udhcpd_conf();
        let leases = self.cfg.run_dir.join("udhcpd.leases");
        let d = DhcpParams::hotspot(
            &self.cfg.hotspot_iface,
            self.cfg.hotspot_ip,
            &leases.display().to_string(),
        );
        self.sys()
            .write_atomic(&dconf, dhcp::render(&d).as_bytes(), 0o644)
            .map_err(|e| format!("{}: {e}", dconf.display()))?;
        if !self.sys().exists(&leases) {
            let _ = self.sys().write_atomic(&leases, b"", 0o644);
        }
        self.stop_hotspot(g);
        let ifc = self.cfg.hotspot_iface.as_str();
        let bssid = g.st.bssid().to_string();
        self.ip(&["link", "set", "dev", ifc, "down"]);
        if !self.ip(&["link", "set", "dev", ifc, "address", &bssid]) {
            g.log.push(format!(
                "hotspot: the driver refused MAC {bssid}; relying on hostapd bssid="
            ));
        }
        self.ip(&["link", "set", "dev", ifc, "up"]);
        self.ip(&["addr", "flush", "dev", ifc]);
        let addr = format!("{}/24", self.cfg.hotspot_ip);
        if !self.ip(&["addr", "add", &addr, "dev", ifc]) {
            return Err(format!("could not set {addr} on {ifc}"));
        }
        let pid = self
            .sys()
            .spawn(
                &Cmd::new(self.cfg.bins.hostapd.display().to_string())
                    .arg(conf.display().to_string()),
            )
            .map_err(|e| format!("hostapd: {e}"))?;
        self.sys().sleep(self.cfg.start_wait);
        if !self.sys().alive(pid) {
            return Err(format!(
                "hostapd exited at once ({} channel {})",
                plan.band.api(),
                plan.channel
            ));
        }
        g.hostapd = Some(pid);
        let dpid = self
            .sys()
            .spawn(&self.udhcpd_cmd())
            .map_err(|e| format!("udhcpd: {e}"))?;
        g.udhcpd.pid = Some(dpid);
        g.hotspot = HotspotState::Up;
        Ok(())
    }

    /// Tries the plans from `from` on. Never leaves an open or half-configured hotspot: on
    /// failure everything is stopped.
    fn bring_up_hotspot(&self, g: &mut Inner, from: usize) {
        // One interface for both: a forgotten home network still linked ([`Netd::home_clear`])
        // goes first. Dropped later it would take the hotspot's address with it.
        if g.home_off.is_some() && self.cfg.home_iface == self.cfg.hotspot_iface {
            self.leave_home(g);
            if self.cfg.firewall {
                self.apply_firewall(g);
            }
        }
        let plans = g.plans.clone();
        for (i, plan) in plans.iter().enumerate().skip(from) {
            match self.try_plan(g, *plan) {
                Ok(()) => {
                    g.plan_idx = i;
                    g.failures = 0;
                    g.retry_at = None;
                    g.log.push(format!(
                        "hotspot: up on {} channel {} ({})",
                        plan.band.api(),
                        plan.channel,
                        g.security.api()
                    ));
                    self.emit_hotspot(g, "state");
                    return;
                }
                Err(e) => g.log.push(format!("hotspot: {e}")),
            }
        }
        self.stop_hotspot(g);
        g.plan_idx = 0;
        g.retry_at = Some(self.sys().now_mono() + 60);
        g.log
            .push("hotspot: down (no plan worked); retrying in 60 s".into());
        self.emit_hotspot(g, "state");
    }

    fn public_hotspot(&self, g: &Inner) -> Value {
        let plan = g.plans.get(g.plan_idx).copied();
        let mut v = json!({
            "ssid": g.st.bssid().ssid(),
            "bssid": g.st.bssid,
            "security": g.security.api(),
            "address": self.cfg.hotspot_ip.to_string(),
            "port": self.cfg.camweb_port,
            "generation": g.st.generation,
            "state": g.hotspot.api(),
        });
        if g.hotspot == HotspotState::Up
            && let Some(p) = plan
        {
            v["band"] = json!(p.band.api());
            v["channel"] = json!(p.channel);
        }
        if let Some(due) = g.pending {
            v["applies_in_s"] = json!(due.saturating_sub(self.sys().now_mono()));
        }
        v
    }

    /// The hotspot with its passphrase (socket command `hotspot`).
    pub fn hotspot(&self) -> Value {
        self.full_hotspot(&self.lock())
    }

    fn full_hotspot(&self, g: &Inner) -> Value {
        let mut v = self.public_hotspot(g);
        v["passphrase"] = json!(g.st.passphrase);
        v
    }

    fn emit_hotspot(&self, g: &Inner, reason: &str) {
        self.emit(&json!({"v": 1, "event": "hotspot", "reason": reason, "hotspot": self.public_hotspot(g)}));
    }

    /// New passphrase, saved before it is returned; hostapd restarts after `apply_in_s` so the
    /// reply can still reach the phone over the old network (API.md §10.4).
    pub fn rotate(&self, apply_in_s: u64, reason: &str) -> Result<Value, ApiError> {
        {
            let mut g = self.lock_soon()?;
            let p = Passphrase::new(self.sys()).map_err(|e| ("unavailable", e.to_string()))?;
            let mut st = g.st.clone();
            st.passphrase = p.as_str().to_string();
            st.generation += 1;
            self.save_state(&g, &st).map_err(|e| {
                (
                    "unavailable",
                    format!("state not saved, nothing changed: {e}"),
                )
            })?;
            g.st = st;
            g.pending = Some(self.sys().now_mono() + apply_in_s);
            let generation = g.st.generation;
            g.log.push(format!(
                "hotspot: passphrase rotated ({reason}), generation {generation}, applied in {apply_in_s} s"
            ));
            self.emit_hotspot(&g, "rotated");
            if apply_in_s > 0 {
                // Under the same lock: the next tick may hold it for seconds.
                return Ok(self.full_hotspot(&g));
            }
        }
        self.tick();
        Ok(self.hotspot())
    }

    // ------------------------------------------------------------------ home

    fn home_value(&self, g: &Inner) -> Value {
        let mut v = json!({
            "configured": g.st.home.is_some(),
            "connected": g.home_ip.is_some(),
            "running": g.supplicant.is_some(),
        });
        if let Some(h) = &g.st.home {
            v["ssid"] = json!(h.ssid);
        }
        if let Some((band, ch)) = g.follow.home {
            v["band"] = json!(band.api());
            v["channel"] = json!(ch);
        }
        if let Some((ip, _)) = g.home_ip {
            v["ip"] = json!(ip.to_string());
            v["mdns"] = json!(g.mdns.is_some());
        }
        v
    }

    fn start_home(&self, g: &mut Inner) {
        let Some(home) = g.st.home.clone() else {
            return;
        };
        let ifc = self.cfg.home_iface.clone();
        if ifc != self.cfg.hotspot_iface
            && !self
                .sys()
                .exists(Path::new(&format!("/sys/class/net/{ifc}")))
        {
            let add = Cmd::new(self.cfg.bins.iw.display().to_string()).args([
                "dev",
                self.cfg.hotspot_iface.as_str(),
                "interface",
                "add",
                ifc.as_str(),
                "type",
                "managed",
            ]);
            if !self.sys().run(&add).is_ok_and(|o| o.ok()) {
                g.log.push(format!("home: could not create {ifc}"));
                return;
            }
        }
        let conf = self.cfg.run_dir.join("wpa_supplicant.conf");
        let freq = self.hotspot_freq(g);
        let text = supplicant::render(&home, &g.caps, None, freq);
        if let Err(e) = self.sys().write_atomic(&conf, text.as_bytes(), 0o600) {
            g.log.push(format!("home: {}: {e}", conf.display()));
            return;
        }
        self.ip(&["link", "set", "dev", &ifc, "up"]);
        let sup = Cmd::new(self.cfg.bins.wpa_supplicant.display().to_string()).args([
            "-i",
            ifc.as_str(),
            "-D",
            "nl80211",
            "-c",
            &conf.display().to_string(),
        ]);
        g.supplicant = self.sys().spawn(&sup).ok();
        g.supplicant_freq = freq;
        g.udhcpc.pid = self.sys().spawn(&self.udhcpc_cmd()).ok();
        match freq {
            Some(f) => g.log.push(format!(
                "home: joining {:?} on {ifc} (only at {f} MHz, the hotspot's channel)",
                home.ssid
            )),
            None => g
                .log
                .push(format!("home: joining {:?} on {ifc}", home.ssid)),
        }
    }

    fn stop_home(&self, g: &mut Inner) {
        g.mdns = None;
        let was = g.supplicant.is_some();
        let dhcp = std::mem::take(&mut g.udhcpc).pid;
        for pid in [g.supplicant.take(), dhcp].into_iter().flatten() {
            self.sys().terminate(pid);
        }
        if was {
            let ifc = self.cfg.home_iface.clone();
            self.ip(&["addr", "flush", "dev", &ifc]);
        }
        g.home_ip = None;
        g.supplicant_freq = None;
    }

    /// `inet 192.168.0.50/24` from `ip -4 -o addr show dev IF`.
    fn home_addr(&self) -> Option<(Ipv4Addr, u8)> {
        let o = self
            .sys()
            .run(&Cmd::new(self.cfg.bins.ip.display().to_string()).args([
                "-4",
                "-o",
                "addr",
                "show",
                "dev",
                self.cfg.home_iface.as_str(),
            ]))
            .ok()?;
        let t = o.text();
        let cidr = t.split_whitespace().skip_while(|w| *w != "inet").nth(1)?;
        let (ip, len) = cidr.split_once('/')?;
        Some((
            ip.parse().ok()?,
            len.parse().ok().filter(|l: &u8| *l <= 32)?,
        ))
    }

    /// Saves `st` to state.json, with the saved home network in place of one set with
    /// `persist: false` (and hotspot mode if that leaves no home network to run home mode on).
    fn save_state(&self, g: &Inner, st: &State) -> std::io::Result<()> {
        let path = self.cfg.data_dir.join("state.json");
        match &g.kept_home {
            None => state::save(self.sys(), &path, st),
            Some(kept) => {
                let mut on_disk = st.clone();
                on_disk.home = kept.clone();
                if on_disk.home.is_none() {
                    on_disk.mode = Mode::Hotspot;
                }
                state::save(self.sys(), &path, &on_disk)
            }
        }
    }

    /// Sets the home network. `persist: false` (the debug image's lab access point) runs it
    /// until netd stops without saving it: state.json keeps the home network it had, except
    /// one with the same SSID, which is removed (an older debug image saved it there; a
    /// release image could not tell it from the owner's network).
    pub fn home_set(&self, ssid: &str, passphrase: &str, persist: bool) -> Result<Value, ApiError> {
        let home = HomeNetwork::new(ssid, passphrase).map_err(|e| ("invalid_value", e))?;
        let mut g = self.lock();
        let mut st = g.st.clone();
        let saved = g.kept_home.clone().unwrap_or_else(|| g.st.home.clone());
        let kept_home = if persist {
            None
        } else {
            Some(saved.clone().filter(|h| h.ssid != home.ssid))
        };
        st.home = Some(home);
        let before = std::mem::replace(&mut g.kept_home, kept_home);
        if let Err(e) = self.save_state(&g, &st) {
            g.kept_home = before;
            return Err(("unavailable", e.to_string()));
        }
        if !persist {
            g.log.push(format!(
                "home: {:?} set for this run only (persist: false){}",
                ssid,
                if saved.is_some_and(|h| h.ssid == ssid) {
                    "; the saved copy was removed"
                } else {
                    ""
                }
            ));
        }
        g.st = st;
        g.home_off = None;
        self.stop_home(&mut g);
        Self::reset_follow(&mut g);
        if g.st.mode == Mode::Home || self.concurrent(&g) {
            self.start_home(&mut g);
        }
        let v = self.home_value(&g);
        self.emit(&json!({"v": 1, "event": "home", "home": v}));
        Ok(v)
    }

    /// Forgets the home network (saved at once) and goes back to hotspot mode. The link to it is
    /// dropped after `apply_in_s`, so the reply can still reach a phone that came over it.
    pub fn home_clear(&self, apply_in_s: u64) -> Result<Value, ApiError> {
        let mut g = self.lock_soon()?;
        let mut st = g.st.clone();
        st.home = None;
        if st.mode == Mode::Home {
            st.mode = Mode::Hotspot;
        }
        // Clears the saved home network too.
        let before = g.kept_home.take();
        if let Err(e) = self.save_state(&g, &st) {
            g.kept_home = before;
            return Err(("unavailable", e.to_string()));
        }
        g.st = st;
        if apply_in_s > 0 {
            g.home_off = Some(self.sys().now_mono() + apply_in_s);
            return Ok(self.home_value(&g));
        }
        self.leave_home(&mut g);
        self.start_hotspot_after_home(&mut g);
        Ok(self.home_value(&g))
    }

    /// The home network was forgotten: drops the link to it.
    fn leave_home(&self, g: &mut Inner) {
        g.home_off = None;
        self.stop_home(g);
        Self::reset_follow(g);
        let v = self.home_value(g);
        self.emit(&json!({"v": 1, "event": "home", "home": v}));
    }

    /// Starts the hotspot that home mode kept down. One that is down because no plan worked
    /// (`retry_at`) is tried again by [`Netd::tick`].
    fn start_hotspot_after_home(&self, g: &mut Inner) {
        if g.st.mode == Mode::Hotspot && g.hotspot == HotspotState::Down && g.retry_at.is_none() {
            self.bring_up_hotspot(g, 0);
        }
        // One interface for both: its rules were the home network's.
        if self.cfg.firewall && self.cfg.home_iface == self.cfg.hotspot_iface {
            self.apply_firewall(g);
        }
    }

    /// `hotspot` or `home`. Home stops the hotspot unless the driver runs both.
    pub fn set_mode(&self, mode: Mode) -> Result<Value, ApiError> {
        let mut g = self.lock();
        if mode == Mode::Home && g.st.home.is_none() {
            return Err(("invalid_value", "no home network configured".into()));
        }
        let mut st = g.st.clone();
        st.mode = mode;
        self.save_state(&g, &st)
            .map_err(|e| ("unavailable", e.to_string()))?;
        g.st = st;
        let concurrent = self.concurrent(&g);
        match mode {
            Mode::Home => {
                if !concurrent {
                    self.stop_hotspot(&mut g);
                    self.emit_hotspot(&g, "state");
                }
                if g.supplicant.is_none() {
                    self.start_home(&mut g);
                }
            }
            Mode::Hotspot => {
                if !concurrent {
                    self.stop_home(&mut g);
                }
                if g.hotspot == HotspotState::Down {
                    self.bring_up_hotspot(&mut g, 0);
                }
            }
        }
        if self.cfg.firewall && self.cfg.home_iface == self.cfg.hotspot_iface {
            self.apply_firewall(&mut g);
        }
        Ok(json!({"mode": mode}))
    }

    pub fn status(&self) -> Value {
        let g = self.lock();
        json!({
            "mode": g.st.mode,
            "hotspot": self.public_hotspot(&g),
            "home": self.home_value(&g),
            "firewall": g.firewall,
            "capabilities": {
                "wpa3": g.caps.hotspot_sae(),
                "pmf": g.caps.hotspot_pmf(),
                "concurrent_home": self.concurrent(&g),
                "concurrent_blocked": g.follow.blocked.map(|b| json!({
                    "band": b.band.api(),
                    "channel": b.channel,
                    "reason": b.reason,
                })),
                "netfilter": g.caps.netfilter.ip_tables,
            },
        })
    }

    // ------------------------------------------------------------------ follow

    /// The hotspot's frequency while it runs and shares the radio with home Wi-Fi: the only
    /// frequency the station can join and scan on. Read from the interface
    /// ([`Netd::ap_freq`]), the planned channel only when that gives none.
    fn hotspot_freq(&self, g: &Inner) -> Option<u32> {
        if !self.concurrent(g) || g.hotspot != HotspotState::Up {
            return None;
        }
        let planned = g
            .plans
            .get(g.plan_idx)
            .map(|p| hostapd::freq_mhz(p.band, p.channel))?;
        Some(self.ap_freq().unwrap_or(planned))
    }

    /// Where the hotspot really runs (`iw dev wlan0 info`). hostapd.conf's `channel=` is not
    /// enough: with `[HT40+]` on 36, hostapd 2.7 makes 40 the primary when it sees beacons on 40
    /// and none on 36 ("Switch own primary and secondary channel"), as with a home network on
    /// 40 (CAMERA-ISSUES A57).
    fn ap_freq(&self) -> Option<u32> {
        self.iw(&["dev", self.cfg.hotspot_iface.as_str(), "info"])
            .and_then(|t| scan::parse_info_freq(&t))
            .filter(|f| hostapd::channel_of(*f).is_some())
    }

    /// After netd restarted hostapd: a running wpa_supplicant gets the new frequency at once.
    fn sync_home_freq(&self, g: &mut Inner) {
        if g.supplicant.is_none() {
            return;
        }
        let f = self.hotspot_freq(g);
        if f.is_some() && f != g.supplicant_freq {
            let why = format!(
                "the hotspot is now at {} MHz, wpa_supplicant was set to {}",
                f.unwrap_or_default(),
                g.supplicant_freq
                    .map_or_else(|| "every frequency".into(), |o| format!("{o} MHz"))
            );
            self.restart_home(g, &why);
        }
    }

    /// A new or no home network: start over, but keep the move limit and the phone times.
    fn reset_follow(g: &mut Inner) {
        g.follow = Follow {
            last_move: g.follow.last_move,
            busy_at: g.follow.busy_at,
            moved_to: g.follow.moved_to,
            ..Follow::default()
        };
    }

    fn iw(&self, args: &[&str]) -> Option<String> {
        let cmd = Cmd::new(self.cfg.bins.iw.display().to_string()).args(args.iter().copied());
        self.sys()
            .run(&cmd)
            .ok()
            .filter(|o| o.ok())
            .map(|o| o.text())
    }

    /// Logs a deferral once (until another one, a move or a join).
    fn note(g: &mut Inner, msg: String) {
        if g.follow.note.as_deref() != Some(msg.as_str()) {
            g.log.push(msg.clone());
            g.follow.note = Some(msg);
        }
    }

    fn here(g: &Inner) -> String {
        if let Some((band, ch)) = g.follow.moved_to.and_then(hostapd::channel_of) {
            return format!("{} channel {ch}", band.api());
        }
        g.plans.get(g.plan_idx).map_or_else(
            || "its channel".into(),
            |p| format!("{} channel {}", p.band.api(), p.channel),
        )
    }

    /// Sets the status field, logging only changes.
    fn set_blocked(g: &mut Inner, b: Option<Blocked>) {
        if g.follow.blocked == b {
            return;
        }
        match b {
            Some(b) => {
                let why = match b.reason {
                    "dfs" => "it needs radar detection (DFS), where an access point cannot start",
                    "outside_contract" => {
                        "it is outside the hotspot's channels (5 GHz 36-48, 2.4 GHz 1-11)"
                    }
                    "driver" => {
                        "the driver does not allow an access point there (disabled or no-IR)"
                    }
                    _ => "hostapd failed there; not tried again for 30 min",
                };
                let msg = format!(
                    "hotspot: not following home network to {} channel {}: {why}; the hotspot stays on {}, home Wi-Fi cannot connect",
                    b.band.api(),
                    b.channel,
                    Self::here(g)
                );
                g.log.push(msg);
            }
            None => g
                .log
                .push("hotspot: home network channel no longer blocked".into()),
        }
        g.follow.blocked = b;
    }

    /// A new wpa_supplicant: `freq_list` and `scan_freq` for the hotspot's current frequency, and no stale BSS,
    /// ignore list or temporary disable from failed attempts (netd has no wpa_cli).
    fn restart_home(&self, g: &mut Inner, why: &str) {
        g.log
            .push(format!("home: restarting wpa_supplicant ({why})"));
        self.stop_home(g);
        self.start_home(g);
    }

    /// BSSes of the home network. `full`: a scan of every channel of our own (the kernel's
    /// cache if that fails, for example busy with a scan of wpa_supplicant's). Otherwise only
    /// the cache, which costs no air time: wpa_supplicant fills it from the hotspot's frequency.
    fn scan_home(&self, ifc: &str, ssid: &str, full: bool) -> Vec<Bss> {
        if full && let Some(t) = self.iw(&["dev", ifc, "scan"]) {
            let found = scan::parse_scan(&t, ssid);
            if !found.is_empty() {
                return found;
            }
        }
        self.iw(&["dev", ifc, "scan", "dump"])
            .map(|t| scan::parse_scan(&t, ssid))
            .unwrap_or_default()
    }

    /// Concurrent mode only. The driver runs the hotspot and the station on one channel, so a
    /// home network on another channel can never be joined: move the hotspot to it when an
    /// access point may run there, else report why not. Rules and timers: [`follow`] and README
    /// "Concurrent home Wi-Fi".
    fn follow_home(&self, g: &mut Inner, now: u64) {
        use follow::*;
        let Some(ssid) = g.st.home.as_ref().map(|h| h.ssid.clone()) else {
            return;
        };
        if !self.concurrent(g)
            || g.supplicant.is_none()
            || g.hotspot != HotspotState::Up
            || g.hostapd.is_none()
        {
            g.follow.down_since = None;
            return;
        }
        if now < g.follow.next_link {
            return;
        }
        g.follow.next_link = now + LINK_EVERY_S;
        let Some(planned) = g.plans.get(g.plan_idx).copied() else {
            return;
        };
        // The followed channel was left (hostapd died there 3 times): don't go back soon.
        if g.plans.first() != g.base_plans.first()
            && g.plan_idx != 0
            && let Some(t) = g.plans.first().copied()
            && !g
                .follow
                .failed
                .is_some_and(|(b, c, _)| (b, c) == (t.band, t.channel))
        {
            g.follow.failed = Some((t.band, t.channel, now + FAILED_BACKOFF_S));
        }
        // Where the hotspot really runs, which hostapd may have changed (HT40 primary switch).
        let planned_freq = hostapd::freq_mhz(planned.band, planned.channel);
        let cur_freq = self.ap_freq().unwrap_or(planned_freq);
        let cur = hostapd::channel_of(cur_freq).unwrap_or((planned.band, planned.channel));
        let moved_to = (cur_freq != planned_freq).then_some(cur_freq);
        if g.follow.moved_to != moved_to {
            g.follow.moved_to = moved_to;
            if moved_to.is_some() {
                let msg = format!(
                    "hotspot: runs on channel {} ({cur_freq} MHz), not the configured {} ({planned_freq} MHz); following that",
                    cur.1, planned.channel
                );
                g.log.push(msg);
            }
        }
        let ifc = self.cfg.home_iface.clone();
        let link = self
            .iw(&["dev", &ifc, "link"])
            .and_then(|t| scan::parse_link(&t))
            .unwrap_or(if g.home_ip.is_some() {
                Link::Connected(None)
            } else {
                Link::NotConnected
            });
        if let Link::Connected(freq) = link {
            if let Some(hc) = freq.and_then(hostapd::channel_of) {
                g.follow.home = Some(hc);
            }
            g.follow.down_since = None;
            g.follow.note = None;
            Self::set_blocked(g, None);
            return;
        }
        let since = *g.follow.down_since.get_or_insert(now);
        // The hotspot changed frequency without netd restarting wpa_supplicant (a fallback, or
        // hostapd's HT40 primary switch): wpa_supplicant still looks at the old one.
        if g.supplicant_freq.is_some_and(|f| f != cur_freq) {
            let why = format!(
                "the hotspot is now at {cur_freq} MHz, wpa_supplicant was set to {} MHz",
                g.supplicant_freq.unwrap_or_default()
            );
            self.restart_home(g, &why);
            return;
        }
        // Phones on the hotspot: no scans of other channels while one is there or was there in
        // the last QUIET_S seconds (or when that cannot be read).
        let hs = self.cfg.hotspot_iface.clone();
        let phones = self
            .iw(&["dev", &hs, "station", "dump"])
            .map(|t| scan::count_stations(&t));
        if phones != Some(0) {
            g.follow.busy_at = Some(now);
        }
        let busy_at = *g.follow.busy_at.get_or_insert(now);
        let quiet = phones == Some(0) && now >= busy_at + QUIET_S;
        let mode = match phones {
            _ if quiet => "quiet",
            Some(0) => "settling",
            Some(_) => "phone",
            None => "unknown",
        };
        if g.follow.scan_mode != Some(mode) {
            g.follow.scan_mode = Some(mode);
            if quiet {
                // The phone has gone: look for the home network now, not up to a minute later.
                g.follow.next_scan = now;
            }
            let why = match mode {
                "quiet" => String::new(),
                "phone" => "a phone is connected to it".into(),
                "unknown" => "its station list cannot be read".into(),
                _ => format!("until it has had no phone for {QUIET_S} s"),
            };
            g.log.push(if quiet {
                format!(
                    "home: no phone on the hotspot for {QUIET_S} s; netd may scan every channel for {ssid:?}"
                )
            } else {
                format!("home: scans stay on the hotspot's {cur_freq} MHz ({why})")
            });
        }
        if now < since + GRACE_S || now < g.follow.next_scan {
            return;
        }
        g.follow.next_scan = now + SCAN_EVERY_S;
        let seen: Vec<(Band, u8, f32)> = self
            .scan_home(&ifc, &ssid, quiet)
            .iter()
            .filter_map(|b| hostapd::channel_of(b.freq).map(|(band, ch)| (band, ch, b.signal)))
            .collect();
        let Some(best) = seen.iter().copied().max_by(|a, b| a.2.total_cmp(&b.2)) else {
            if g.follow.seen != Some(false) {
                g.follow.seen = Some(false);
                let msg = format!(
                    "home: {ssid:?} not seen in a scan; the hotspot stays on {}",
                    Self::here(g)
                );
                g.log.push(msg);
            }
            return;
        };
        g.follow.seen = Some(true);
        // A BSS on the hotspot's channel about as strong as the best: stay, the station can
        // join it. If it does not, wpa_supplicant may hold a stale BSS or a temporary disable.
        if seen
            .iter()
            .any(|&(band, ch, sig)| (band, ch) == cur && sig >= best.2 - STAY_MARGIN_DB)
        {
            g.follow.home = Some(cur);
            Self::set_blocked(g, None);
            if now >= since + STUCK_S && g.follow.last_kick.is_none_or(|t| now >= t + KICK_EVERY_S)
            {
                g.follow.last_kick = Some(now);
                let why = format!(
                    "{ssid:?} is on the hotspot's channel {} but the station has not joined for {} s",
                    cur.1,
                    now - since
                );
                self.restart_home(g, &why);
            }
            return;
        }
        // The strongest BSS the hotspot may move to.
        let check = |band: Band, ch: u8| -> Result<Plan, &'static str> {
            if g.follow
                .failed
                .is_some_and(|(b, c, until)| (b, c) == (band, ch) && now < until)
            {
                return Err("hostapd_failed");
            }
            hostapd::plan_for(&g.caps, band, ch).map_err(ChannelBlock::api)
        };
        let target = seen
            .iter()
            .filter_map(|&(band, ch, sig)| check(band, ch).ok().map(|p| (p, sig)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(p, _)| p);
        let best_block = check(best.0, best.1).err();
        let Some(plan) = target else {
            g.follow.home = Some((best.0, best.1));
            Self::set_blocked(
                g,
                best_block.map(|reason| Blocked {
                    band: best.0,
                    channel: best.1,
                    reason,
                }),
            );
            return;
        };
        g.follow.home = Some((plan.band, plan.channel));
        Self::set_blocked(g, None);
        let to = format!("{} channel {}", plan.band.api(), plan.channel);
        if let Some(t) = g.follow.last_move
            && now < t + MOVE_EVERY_S
        {
            Self::note(
                g,
                format!(
                    "hotspot: home network {ssid:?} is on {to}; waiting (at most one move per {MOVE_EVERY_S} s)"
                ),
            );
            return;
        }
        if phones != Some(0) && now < since + PHONE_WAIT_S {
            let who = if phones.is_some() {
                "a phone is on the hotspot"
            } else {
                "phones on the hotspot unknown"
            };
            Self::note(
                g,
                format!(
                    "hotspot: home network {ssid:?} is on {to}; {who}, so the hotspot moves once home Wi-Fi has failed for {PHONE_WAIT_S} s"
                ),
            );
            return;
        }
        g.log.push(format!(
            "hotspot: following home network to channel {} ({}; {ssid:?}, was {})",
            plan.channel,
            plan.band.api(),
            Self::here(g)
        ));
        g.plans = std::iter::once(plan)
            .chain(
                g.base_plans
                    .iter()
                    .copied()
                    .filter(|p| (p.band, p.channel) != (plan.band, plan.channel)),
            )
            .collect();
        g.failures = 0;
        g.follow.last_move = Some(now);
        g.follow.last_kick = Some(now);
        g.follow.note = None;
        // Falls back along the usual order when hostapd will not start there.
        self.bring_up_hotspot(g, 0);
        if g.hotspot != HotspotState::Up || g.plan_idx != 0 {
            g.follow.failed = Some((plan.band, plan.channel, now + FAILED_BACKOFF_S));
            Self::set_blocked(
                g,
                Some(Blocked {
                    band: plan.band,
                    channel: plan.channel,
                    reason: "hostapd_failed",
                }),
            );
        }
        self.restart_home(g, "the hotspot moved");
    }

    // ------------------------------------------------------------------ timer

    /// Once a second.
    pub fn tick(&self) {
        let mut g = self.lock();
        let now = self.sys().now_mono();
        let home_off = g.home_off.is_some_and(|t| now >= t);
        if home_off {
            self.leave_home(&mut g);
        }
        if let Some(due) = g.pending
            && now >= due
        {
            g.pending = None;
            if g.st.mode == Mode::Hotspot || self.concurrent(&g) {
                let from = g.plan_idx;
                self.bring_up_hotspot(&mut g, from);
                self.sync_home_freq(&mut g);
            }
            self.emit_hotspot(&g, "applied");
        }
        if home_off {
            self.start_hotspot_after_home(&mut g);
        }
        if g.hotspot == HotspotState::Up
            && let Some(pid) = g.hostapd
            && !self.sys().alive(pid)
        {
            g.failures += 1;
            let n = g.failures;
            g.log.push(format!("hotspot: hostapd died ({n} in a row)"));
            // After 3 deaths in a row on one plan, fall back to the next one.
            let advance = g.failures >= 3;
            let from = g.plan_idx + usize::from(advance);
            let failures = g.failures;
            self.bring_up_hotspot(&mut g, from);
            if !advance && g.hotspot == HotspotState::Up && g.plan_idx == from {
                g.failures = failures;
            }
            self.sync_home_freq(&mut g);
        }
        // Nothing worked: try every plan again once a minute.
        if g.hotspot == HotspotState::Down
            && g.hostapd.is_none()
            && (g.st.mode == Mode::Hotspot || self.concurrent(&g))
            && g.retry_at.is_some_and(|t| now >= t)
        {
            self.bring_up_hotspot(&mut g, 0);
            self.sync_home_freq(&mut g);
        }
        self.follow_home(&mut g, now);
        {
            // hostapd and wpa_supplicant know nothing of these: the links stay up without them.
            let g = &mut *g;
            if g.hotspot == HotspotState::Up {
                self.keep("udhcpd", self.udhcpd_cmd(), &mut g.udhcpd, &mut g.log, now);
            }
            if g.supplicant.is_some_and(|p| self.sys().alive(p)) {
                self.keep("udhcpc", self.udhcpc_cmd(), &mut g.udhcpc, &mut g.log, now);
            }
        }
        if g.supplicant.is_some() {
            let addr = self.home_addr();
            if addr != g.home_ip {
                g.home_ip = addr;
                g.mdns = None;
                if let Some((ip, prefix)) = addr {
                    let bind = self
                        .mdns_bind
                        .lock()
                        .expect("mdns bind")
                        .unwrap_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, mdns::PORT));
                    let join = bind.port() == mdns::PORT;
                    match mdns::Responder::start(mdns::HOST, ip, prefix, bind, join) {
                        Ok(r) => g.mdns = Some(r),
                        Err(e) => g.log.push(format!("mdns: {e}")),
                    }
                }
                let v = self.home_value(&g);
                self.emit(&json!({"v": 1, "event": "home", "home": v}));
            }
        }
    }

    // ------------------------------------------------------------------ events

    /// A new subscriber; events arrive as JSON lines. Slow subscribers (64 queued) are dropped.
    pub fn subscribe(&self) -> Receiver<String> {
        let (tx, rx) = sync_channel(64);
        self.subs.lock().expect("subs").push(tx);
        rx
    }

    fn emit(&self, v: &Value) {
        let line = v.to_string();
        self.subs
            .lock()
            .expect("subs")
            .retain(|tx| match tx.try_send(line.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
            });
    }

    /// Local address of the mDNS responder, if running (tests).
    pub fn mdns_local(&self) -> Option<std::net::SocketAddr> {
        self.lock().mdns.as_ref().map(|r| r.local)
    }
}
