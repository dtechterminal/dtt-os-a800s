//! The netd daemon: owns the hotspot (hostapd + udhcpd), the home link (wpa_supplicant +
//! udhcpc + mDNS) and the firewall, and answers camweb on the local socket ([`crate::ipc`]).
//!
//! All state changes go through one mutex. [`Netd::tick`] runs once a second: it applies a
//! pending rotation when due, restarts hostapd if it died (falling back to the next channel or
//! to 2.4 GHz after 3 failures in a row), and follows the home address for mDNS.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};

use crate::caps::{Capabilities, ProbePaths};
use crate::dhcp::{self, DhcpParams};
use crate::firewall::{self, Policy, Role};
use crate::hostapd::{self, HotspotParams, HotspotPrefs, Plan, Security};
use crate::identity::Mac;
use crate::mdns;
use crate::passphrase::Passphrase;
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

struct Inner {
    st: State,
    caps: Capabilities,
    security: Security,
    pmf: bool,
    plans: Vec<Plan>,
    plan_idx: usize,
    hotspot: HotspotState,
    hostapd: Option<u32>,
    udhcpd: Option<u32>,
    failures: u32,
    /// Unix time a rotation is applied at.
    pending: Option<u64>,
    /// Unix time of the next attempt after every plan failed.
    retry_at: Option<u64>,
    supplicant: Option<u32>,
    udhcpc: Option<u32>,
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
                caps,
                security,
                pmf,
                plans,
                plan_idx: 0,
                hotspot: HotspotState::Down,
                hostapd: None,
                udhcpd: None,
                failures: 0,
                pending: None,
                retry_at: None,
                supplicant: None,
                udhcpc: None,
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

    fn stop_hotspot(&self, g: &mut Inner) {
        for pid in [g.hostapd.take(), g.udhcpd.take()].into_iter().flatten() {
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
        let dconf = self.cfg.run_dir.join("udhcpd.conf");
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
            .spawn(
                &Cmd::new(self.cfg.bins.udhcpd.display().to_string())
                    .arg("-f")
                    .arg(dconf.display().to_string()),
            )
            .map_err(|e| format!("udhcpd: {e}"))?;
        g.udhcpd = Some(dpid);
        g.hotspot = HotspotState::Up;
        Ok(())
    }

    /// Tries the plans from `from` on. Never leaves an open or half-configured hotspot: on
    /// failure everything is stopped.
    fn bring_up_hotspot(&self, g: &mut Inner, from: usize) {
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
        g.retry_at = Some(self.sys().now_unix() + 60);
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
            v["applies_in_s"] = json!(due.saturating_sub(self.sys().now_unix()));
        }
        v
    }

    /// The hotspot with its passphrase (socket command `hotspot`).
    pub fn hotspot(&self) -> Value {
        let g = self.lock();
        let mut v = self.public_hotspot(&g);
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
            let mut g = self.lock();
            let p = Passphrase::new(self.sys()).map_err(|e| ("unavailable", e.to_string()))?;
            let mut st = g.st.clone();
            st.passphrase = p.as_str().to_string();
            st.generation += 1;
            state::save(self.sys(), &self.cfg.data_dir.join("state.json"), &st).map_err(|e| {
                (
                    "unavailable",
                    format!("state not saved, nothing changed: {e}"),
                )
            })?;
            g.st = st;
            g.pending = Some(self.sys().now_unix() + apply_in_s);
            let generation = g.st.generation;
            g.log.push(format!(
                "hotspot: passphrase rotated ({reason}), generation {generation}, applied in {apply_in_s} s"
            ));
            self.emit_hotspot(&g, "rotated");
        }
        if apply_in_s == 0 {
            self.tick();
        }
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
        let text = supplicant::render(&home, &g.caps, None);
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
        let dh = Cmd::new(self.cfg.bins.udhcpc.display().to_string()).args([
            "-f",
            "-i",
            ifc.as_str(),
            "-s",
            &self.cfg.bins.udhcpc_script.display().to_string(),
        ]);
        g.supplicant = self.sys().spawn(&sup).ok();
        g.udhcpc = self.sys().spawn(&dh).ok();
        g.log
            .push(format!("home: joining {:?} on {ifc}", home.ssid));
    }

    fn stop_home(&self, g: &mut Inner) {
        g.mdns = None;
        let was = g.supplicant.is_some();
        for pid in [g.supplicant.take(), g.udhcpc.take()].into_iter().flatten() {
            self.sys().terminate(pid);
        }
        if was {
            let ifc = self.cfg.home_iface.clone();
            self.ip(&["addr", "flush", "dev", &ifc]);
        }
        g.home_ip = None;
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

    pub fn home_set(&self, ssid: &str, passphrase: &str) -> Result<Value, ApiError> {
        let home = HomeNetwork::new(ssid, passphrase).map_err(|e| ("invalid_value", e))?;
        let mut g = self.lock();
        let mut st = g.st.clone();
        st.home = Some(home);
        state::save(self.sys(), &self.cfg.data_dir.join("state.json"), &st)
            .map_err(|e| ("unavailable", e.to_string()))?;
        g.st = st;
        self.stop_home(&mut g);
        if g.st.mode == Mode::Home || self.concurrent(&g) {
            self.start_home(&mut g);
        }
        let v = self.home_value(&g);
        self.emit(&json!({"v": 1, "event": "home", "home": v}));
        Ok(v)
    }

    pub fn home_clear(&self) -> Result<Value, ApiError> {
        let mut g = self.lock();
        let mut st = g.st.clone();
        st.home = None;
        if st.mode == Mode::Home {
            st.mode = Mode::Hotspot;
        }
        state::save(self.sys(), &self.cfg.data_dir.join("state.json"), &st)
            .map_err(|e| ("unavailable", e.to_string()))?;
        let back_to_hotspot = g.st.mode == Mode::Home;
        g.st = st;
        self.stop_home(&mut g);
        if back_to_hotspot {
            self.bring_up_hotspot(&mut g, 0);
        }
        let v = self.home_value(&g);
        self.emit(&json!({"v": 1, "event": "home", "home": v}));
        Ok(v)
    }

    /// `hotspot` or `home`. Home stops the hotspot unless the driver runs both.
    pub fn set_mode(&self, mode: Mode) -> Result<Value, ApiError> {
        let mut g = self.lock();
        if mode == Mode::Home && g.st.home.is_none() {
            return Err(("invalid_value", "no home network configured".into()));
        }
        let mut st = g.st.clone();
        st.mode = mode;
        state::save(self.sys(), &self.cfg.data_dir.join("state.json"), &st)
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
                "netfilter": g.caps.netfilter.ip_tables,
            },
        })
    }

    // ------------------------------------------------------------------ timer

    /// Once a second.
    pub fn tick(&self) {
        let mut g = self.lock();
        let now = self.sys().now_unix();
        if let Some(due) = g.pending
            && now >= due
        {
            g.pending = None;
            if g.st.mode == Mode::Hotspot || self.concurrent(&g) {
                let from = g.plan_idx;
                self.bring_up_hotspot(&mut g, from);
            }
            self.emit_hotspot(&g, "applied");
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
        }
        // Nothing worked: try every plan again once a minute.
        if g.hotspot == HotspotState::Down
            && g.hostapd.is_none()
            && (g.st.mode == Mode::Hotspot || self.concurrent(&g))
            && g.retry_at.is_some_and(|t| now >= t)
        {
            self.bring_up_hotspot(&mut g, 0);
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
