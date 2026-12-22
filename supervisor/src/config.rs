//! `/etc/dtt/services.toml` (os/board/a800s/rootfs_overlay/etc/dtt/services.toml).

use std::path::PathBuf;

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub supervisor: SupervisorConfig,
    #[serde(rename = "service", default)]
    pub services: Vec<ServiceSpec>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorConfig {
    /// Control socket (supervisor/README.md "Control socket").
    pub socket: PathBuf,
    /// Group allowed to use the socket (mode 0660).
    #[serde(default)]
    pub socket_group: Option<String>,
    /// Hardware watchdog device; absent: no hardware watchdog (PHASE0: whether the
    /// stock kernel has one is unknown, PHASE0.md step 7 "Watchdog").
    #[serde(default)]
    pub watchdog: Option<PathBuf>,
    #[serde(default = "default_watchdog_interval")]
    pub watchdog_interval_s: u64,
    /// Stop petting the watchdog (so the hardware resets the camera) when a
    /// critical service has been down this long. 0 disables.
    #[serde(default = "default_critical_down")]
    pub critical_down_reset_s: u64,
    /// Where service overrides installed by dtt-updater live: `<pkg_dir>/<slot>/bin/<name>`.
    #[serde(default)]
    pub pkg_dir: Option<PathBuf>,
    /// Kernel command line (for `dtt.slot=`).
    #[serde(default = "default_cmdline")]
    pub cmdline: PathBuf,
    /// Who may change state over the socket (supervisor/README.md "Control
    /// socket"). Key: user name; value: allowed requests, each `op` (any
    /// service) or `op:service`. Ops: restart, start, stop, reboot, shutdown.
    /// `status` is open to every socket user; root and the supervisor's own
    /// user may do everything.
    #[serde(default)]
    pub control: std::collections::BTreeMap<String, Vec<String>>,
    /// The recorder switch (supervisor/README.md "Recorder switch"): which services file runs
    /// this boot, cardv's (this one) or recorderd's. Only read from the file named by
    /// `--config`; ignored in the file it selects.
    #[serde(default)]
    pub recorder: Option<crate::recorder::Switch>,
    /// The supervisor's own `/proc/self/oom_score_adj`, set at start (-1000: the kernel's OOM
    /// killer never picks it; supervisor/README.md "OOM priorities"). Absent: unchanged.
    #[serde(default)]
    pub oom_score_adj: Option<i32>,
    /// The persistent log (supervisor/README.md "Logs"; [`crate::journal`]): every service's
    /// output, the supervisor's own and the kernel's warnings, kept for the last boots. Absent:
    /// services write to the supervisor's stdout and stderr, as before.
    #[serde(default)]
    pub log: Option<LogConfig>,
}

/// `[supervisor.log]`: the log store (supervisor/README.md "Logs").
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogConfig {
    /// The current boot in RAM (`current.log`, tmpfs) and the writer's state; camweb reads it.
    pub ram_dir: PathBuf,
    /// `current.log` keeps at most this much (the oldest half goes when it is full).
    #[serde(default = "default_ram_kb")]
    pub ram_kb: u64,
    /// Group that may read the logs (directories 0750, files 0640); absent: root only.
    #[serde(default)]
    pub group: Option<String>,
    /// Every line is also written here, never blocking (dropped when the device is busy):
    /// what the services wrote to the console before. `stderr`: the supervisor's own stderr
    /// as init (or a debug image's dtt-sdlog) gave it. Absent: no copy.
    #[serde(default)]
    pub console: Option<PathBuf>,
    /// Kernel messages of level warning or worse, from `/dev/kmsg`.
    #[serde(default)]
    pub kmsg: bool,
    /// Boots kept in each store (the current one included).
    #[serde(default = "default_keep_boots")]
    pub keep_boots: u32,
    /// A store after the first is used only when the ones before it were not available for
    /// this long after the supervisor started (the SD card is mounted by the recorder's
    /// bring-up), or failed.
    #[serde(default = "default_fallback_after")]
    pub fallback_after_s: u64,
    /// Files whose secrets (passphrases, network names) are learned and redacted from every
    /// line before it is written anywhere (dtt_core::redact).
    #[serde(default)]
    pub secret_files: Vec<PathBuf>,
    /// `fw_env.config`: at start the supervisor (root) reads the U-Boot `PackTime` and `dtt_*`
    /// variables (only those) into `<ram_dir>/versions.json` for the diagnostics bundle.
    #[serde(default)]
    pub fw_env: Option<PathBuf>,
    /// Per-service line budget: a burst of this many lines, refilled at `lines_per_s`.
    #[serde(default = "default_burst")]
    pub burst_lines: u32,
    #[serde(default = "default_lines_per_s")]
    pub lines_per_s: u32,
    /// Persistent stores, most wanted first.
    #[serde(default, rename = "store")]
    pub stores: Vec<StoreConfig>,
}

/// `[[supervisor.log.store]]`: one place that keeps the last boots.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    pub dir: PathBuf,
    /// Use the store only while this is a mount point (the SD card).
    #[serde(default)]
    pub mount: Option<PathBuf>,
    /// Kept per boot: the first part and the newest ones, `boot_kb / 4` each.
    pub boot_kb: u64,
    /// The whole store; the oldest boots go first.
    pub total_kb: u64,
    /// Write budget: at most this much per hour (a token bucket that starts full). What does
    /// not fit waits in RAM, up to `boot_kb`, and the oldest goes beyond that.
    pub hour_kb: u64,
    /// Write every this many seconds (one append, one fsync, the file closed again).
    pub flush_s: u64,
    /// After a service failed, write within this many seconds instead.
    #[serde(default = "default_urgent")]
    pub urgent_s: u64,
}

fn default_ram_kb() -> u64 {
    512
}
fn default_keep_boots() -> u32 {
    8
}
fn default_fallback_after() -> u64 {
    120
}
fn default_burst() -> u32 {
    2000
}
fn default_lines_per_s() -> u32 {
    20
}
fn default_urgent() -> u64 {
    10
}

/// The kernel's range for `/proc/<pid>/oom_score_adj` (OOM_SCORE_ADJ_MIN..=MAX).
pub const OOM_SCORE_ADJ: std::ops::RangeInclusive<i32> = -1000..=1000;

fn default_watchdog_interval() -> u64 {
    5
}
fn default_critical_down() -> u64 {
    300
}
fn default_cmdline() -> PathBuf {
    "/proc/cmdline".into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    Always,
    OnFailure,
    Never,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSpec {
    pub name: String,
    /// argv; `exec[0]` is an absolute path.
    pub exec: Vec<String>,
    /// User to run as; `root` or absent keeps root (supervisor/README.md lists why).
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub supplementary_groups: Vec<String>,
    /// Ambient capabilities for a non-root service (`CAP_NET_ADMIN`, ...).
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default = "default_restart")]
    pub restart: Restart,
    /// Runs to completion (setup step); dependents wait for its success.
    #[serde(default)]
    pub oneshot: bool,
    /// Counts for the watchdog and for the updater's trial-boot confirmation.
    #[serde(default)]
    pub critical: bool,
    /// First-start ordering: the first start waits until each of these has come up once this
    /// boot (started; a oneshot: finished with status 0), or until `wait_for_timeout_s`.
    /// After that the service starts and restarts whatever their state is. Only earlier
    /// services. (Shutdown order is the reverse file order.)
    #[serde(default)]
    pub after: Vec<String>,
    /// Hard dependency: every start and restart waits until each of these is up right now
    /// (running; a oneshot: done). For a service that cannot work without it (stockbridge
    /// reads cardv's files). Implies the ordering of `after`. Only earlier services.
    #[serde(default)]
    pub requires: Vec<String>,
    /// First start waits until this file exists (a readiness file, e.g. the recorder's
    /// `/tmp/cardv_rec`), or until `wait_for_timeout_s` after the supervisor started.
    /// Restarts and explicit `start`/`restart` requests do not wait for it.
    #[serde(default)]
    pub wait_for_file: Option<PathBuf>,
    /// Give up waiting for `wait_for_file` this long after the supervisor started and
    /// start anyway (0: wait as long as it takes).
    #[serde(default)]
    pub wait_for_timeout_s: u64,
    /// First start waits this long after its `after` list is up and `wait_for_file`
    /// has appeared (or timed out). Restarts do not wait again.
    #[serde(default)]
    pub start_delay_s: u64,
    /// Not started at boot: only by `ctl start`/`restart` (from a caller with a
    /// `[supervisor.control]` rule), or at boot when `boot_if_file` exists then.
    #[serde(default)]
    pub on_demand: bool,
    /// For `on_demand` services: start at boot after all when this file exists when the
    /// supervisor starts (dtt-updater: a slot install waiting for its trial boot).
    #[serde(default)]
    pub boot_if_file: Option<PathBuf>,
    #[serde(default = "default_stop_signal")]
    pub stop_signal: String,
    #[serde(default = "default_stop_timeout")]
    pub stop_timeout_s: u64,
    #[serde(default = "default_backoff_min")]
    pub backoff_min_ms: u64,
    #[serde(default = "default_backoff_max")]
    pub backoff_max_ms: u64,
    /// Running this long resets the failure count.
    #[serde(default = "default_stable")]
    pub stable_s: u64,
    /// Non-critical services stop being restarted after this many failures in a
    /// row (state `failed`); critical ones keep retrying at `backoff_max_ms`.
    #[serde(default = "default_max_failures")]
    pub max_failures: u32,
    /// Use `<pkg_dir>/<slot>/bin/<basename of exec[0]>` when dtt-updater installed one.
    #[serde(default)]
    pub pkg_override: bool,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    #[serde(default)]
    pub nice: i32,
    /// The child's `/proc/self/oom_score_adj` (-1000..=1000), written at spawn before the
    /// privilege drop. Absent: 0, the kernel default, so a service never inherits the
    /// supervisor's own -1000 (supervisor/README.md "OOM priorities").
    #[serde(default)]
    pub oom_score_adj: Option<i32>,
    /// Starts once per boot, and any exit the supervisor did not ask for reboots the camera
    /// cleanly (recorderd: a second MI start in one boot is not known to be safe,
    /// docs/CAMERA-ISSUES.md R5). Needs `restart = "never"`; `start`/`restart` requests are
    /// refused once it has started.
    #[serde(default)]
    pub reboot_on_exit: bool,
    /// An exit the supervisor did not ask for also ends (SIGKILL) what the service left in its
    /// process group, before it is started again (netd: hostapd, udhcpd, wpa_supplicant). Never
    /// for a recorder: its group holds what the vendor bring-up started, once per boot.
    #[serde(default)]
    pub kill_group_on_exit: bool,
    /// For a oneshot that loads a driver: kernel messages that mean the driver has died. The
    /// oneshot then runs again with `arg` appended ([`crate::core::KernelTrouble`]). Needs
    /// `[supervisor.log] kmsg`, whose reader sees the messages.
    #[serde(default)]
    pub restart_on_kernel: Option<RestartOnKernel>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestartOnKernel {
    /// A message counts when it has all of these in it.
    pub all: Vec<String>,
    /// This many messages ...
    pub count: usize,
    /// ... within this many seconds.
    pub within_s: u64,
    /// Appended to `exec` for that run and its retries.
    pub arg: String,
}

impl RestartOnKernel {
    pub fn matches(&self, text: &str) -> bool {
        self.all.iter().all(|w| text.contains(w.as_str()))
    }
}

fn default_restart() -> Restart {
    Restart::Always
}
fn default_stop_signal() -> String {
    "TERM".into()
}
fn default_stop_timeout() -> u64 {
    10
}
fn default_backoff_min() -> u64 {
    500
}
fn default_backoff_max() -> u64 {
    60_000
}
fn default_stable() -> u64 {
    30
}
fn default_max_failures() -> u32 {
    10
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| format!("services.toml: {e}"))?;
        c.check()?;
        Ok(c)
    }

    pub fn load(path: &std::path::Path) -> Result<Config, String> {
        Config::parse(
            &std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?,
        )
    }

    fn check(&self) -> Result<(), String> {
        let names: Vec<&str> = self.services.iter().map(|s| s.name.as_str()).collect();
        if let Some(l) = &self.supervisor.log {
            if !l.ram_dir.is_absolute() || l.stores.iter().any(|s| !s.dir.is_absolute()) {
                return Err("supervisor.log: directories must be absolute".into());
            }
            if l.keep_boots == 0 || l.ram_kb < 16 || l.lines_per_s == 0 {
                return Err(
                    "supervisor.log: keep_boots, ram_kb (>= 16) and lines_per_s must be set".into(),
                );
            }
            for s in &l.stores {
                if s.boot_kb < 16 || s.total_kb < s.boot_kb || s.hour_kb == 0 || s.flush_s == 0 {
                    return Err(format!(
                        "supervisor.log.store {}: needs boot_kb >= 16, total_kb >= boot_kb, hour_kb and flush_s",
                        s.dir.display()
                    ));
                }
            }
        }
        if self
            .supervisor
            .oom_score_adj
            .is_some_and(|v| !OOM_SCORE_ADJ.contains(&v))
        {
            return Err("supervisor: oom_score_adj must be -1000 to 1000".into());
        }
        for (user, rules) in &self.supervisor.control {
            for r in rules {
                let (op, svc) = r
                    .split_once(':')
                    .map_or((r.as_str(), None), |(o, s)| (o, Some(s)));
                let ok = match op {
                    "restart" | "start" | "stop" => svc.is_none_or(|s| names.contains(&s)),
                    "reboot" | "shutdown" => svc.is_none(),
                    _ => false,
                };
                if !ok {
                    return Err(format!("control.{user}: bad rule {r:?}"));
                }
            }
        }
        for (i, s) in self.services.iter().enumerate() {
            if s.name.is_empty()
                || !s
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(format!("bad service name {:?}", s.name));
            }
            if names[..i].contains(&s.name.as_str()) {
                return Err(format!("service {} defined twice", s.name));
            }
            if s.exec.first().is_none_or(|p| !p.starts_with('/')) {
                return Err(format!("{}: exec[0] must be an absolute path", s.name));
            }
            for a in s.after.iter().chain(&s.requires) {
                if !names.contains(&a.as_str()) {
                    return Err(format!("{}: after unknown service {a}", s.name));
                }
                // Only earlier services: keeps start order a simple list, no cycles.
                if !names[..i].contains(&a.as_str()) {
                    return Err(format!(
                        "{}: `after` must name a service defined earlier ({a})",
                        s.name
                    ));
                }
            }
            if s.oom_score_adj.is_some_and(|v| !OOM_SCORE_ADJ.contains(&v)) {
                return Err(format!("{}: oom_score_adj must be -1000 to 1000", s.name));
            }
            if signal_number(&s.stop_signal).is_none() {
                return Err(format!("{}: unknown stop_signal {}", s.name, s.stop_signal));
            }
            for c in &s.capabilities {
                if crate::caps::number(c).is_none() {
                    return Err(format!("{}: unknown capability {c}", s.name));
                }
            }
            let root = s.user.as_deref().is_none_or(|u| u == "root");
            if root && !s.capabilities.is_empty() {
                return Err(format!(
                    "{}: capabilities only apply to non-root services",
                    s.name
                ));
            }
            if s.backoff_min_ms == 0 || s.backoff_max_ms < s.backoff_min_ms {
                return Err(format!("{}: bad backoff", s.name));
            }
            if s.wait_for_timeout_s > 0 && s.wait_for_file.is_none() {
                return Err(format!(
                    "{}: wait_for_timeout_s needs wait_for_file",
                    s.name
                ));
            }
            if s.wait_for_file.as_ref().is_some_and(|p| !p.is_absolute())
                || s.boot_if_file.as_ref().is_some_and(|p| !p.is_absolute())
            {
                return Err(format!("{}: file paths must be absolute", s.name));
            }
            if s.reboot_on_exit && (s.restart != Restart::Never || s.oneshot || s.on_demand) {
                return Err(format!(
                    "{}: reboot_on_exit needs restart = \"never\", and no oneshot or on_demand",
                    s.name
                ));
            }
            if let Some(k) = &s.restart_on_kernel {
                if !s.oneshot
                    || k.all.is_empty()
                    || k.all.iter().any(String::is_empty)
                    || k.count == 0
                    || k.within_s == 0
                {
                    return Err(format!(
                        "{}: restart_on_kernel needs a oneshot, words in `all`, count and within_s",
                        s.name
                    ));
                }
                if !self.supervisor.log.as_ref().is_some_and(|l| l.kmsg) {
                    return Err(format!(
                        "{}: restart_on_kernel needs [supervisor.log] kmsg = true",
                        s.name
                    ));
                }
            }
            if s.boot_if_file.is_some() && !s.on_demand {
                return Err(format!("{}: boot_if_file needs on_demand", s.name));
            }
            if s.on_demand
                && s.boot_if_file.is_none()
                && (s.wait_for_file.is_some() || s.start_delay_s > 0)
            {
                // An explicit start means now: a gate only applies to a boot_if_file start.
                return Err(format!(
                    "{}: an on_demand service without boot_if_file takes no wait_for_file or start_delay_s",
                    s.name
                ));
            }
            if s.on_demand && s.critical {
                // A critical service that is not running counts against the watchdog.
                return Err(format!(
                    "{}: an on_demand service cannot be critical",
                    s.name
                ));
            }
            for a in s.after.iter().chain(&s.requires) {
                if self.services.iter().any(|o| &o.name == a && o.on_demand) {
                    return Err(format!(
                        "{}: `after`/`requires` names on_demand service {a}, which may never start",
                        s.name
                    ));
                }
            }
        }
        Ok(())
    }
}

pub fn signal_number(name: &str) -> Option<i32> {
    Some(match name.trim_start_matches("SIG") {
        "TERM" => libc::SIGTERM,
        "INT" => libc::SIGINT,
        "HUP" => libc::SIGHUP,
        "QUIT" => libc::SIGQUIT,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        "KILL" => libc::SIGKILL,
        _ => return None,
    })
}
