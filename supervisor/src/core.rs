//! The supervisor's state machine, free of I/O: the runtime feeds it process
//! exits, control requests and the clock; it answers with spawns, signals and
//! watchdog pets through traits. Tests drive it with fakes.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{
    Config, Restart, RestartOnKernel, ServiceSpec, SupervisorConfig, signal_number,
};

pub trait Spawner {
    /// Starts `exec` for service `spec`; returns the pid (also its process group).
    fn spawn(&mut self, spec: &ServiceSpec, exec: &[String]) -> Result<u32, String>;
    /// Sends `sig` to the service's whole process group.
    fn signal(&mut self, pid: u32, sig: i32);
}

pub trait Watchdog {
    fn pet(&mut self);
}

pub trait System {
    /// Clean reboot through init (busybox init: SIGTERM to PID 1 runs the
    /// `::shutdown:` actions, which stop us, then reboots).
    fn reboot(&mut self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not started yet (or asked to start): starts when its `after` list is up, and for a
    /// first start also its `wait_for_file` and `start_delay_s` (see [`Service`]).
    Waiting,
    Running {
        pid: u32,
        since: u64,
    },
    Backoff {
        until: u64,
    },
    Stopping {
        pid: u32,
        deadline: u64,
        restart: bool,
        killed: bool,
    },
    /// Stopped on request, or `restart = never` and it exited, or an `on_demand`
    /// service nobody has asked for yet.
    Stopped,
    /// A oneshot that finished successfully.
    Done,
    /// Gave up (non-critical, too many failures in a row).
    Failed,
}

impl State {
    pub fn name(&self) -> &'static str {
        match self {
            State::Waiting => "waiting",
            State::Running { .. } => "running",
            State::Backoff { .. } => "backoff",
            State::Stopping { .. } => "stopping",
            State::Stopped => "stopped",
            State::Done => "done",
            State::Failed => "failed",
        }
    }
}

/// Counts the kernel messages that mean a service's driver has died (`restart_on_kernel`) and
/// says when to load it again: at once the first time, then not more often than after 1, 2, 4 …
/// 60 minutes, so a broken chip does not keep the camera busy. An hour without one starts over.
/// The trouble is remembered over that wait: a dead driver can fall silent (CAMERA-ISSUES A61).
#[derive(Debug, Default)]
pub struct KernelTrouble {
    seen: Vec<u64>,
    due: bool,
    /// The last run asked for by this, and the wait after it.
    last: Option<u64>,
    gap: u64,
    /// The service's driver was loaded (its oneshot was done) at this time.
    loaded: u64,
}

/// Messages this soon after the driver was loaded are the old one's last.
const KERNEL_SETTLE_MS: u64 = 2_000;
const KERNEL_GAP_MS: (u64, u64) = (60_000, 3_600_000);

impl KernelTrouble {
    fn message(&mut self, spec: &RestartOnKernel, now: u64) {
        if now < self.loaded + KERNEL_SETTLE_MS {
            return;
        }
        self.seen.retain(|t| now - t <= spec.within_s * 1000);
        self.seen.push(now);
        self.due |= self.seen.len() >= spec.count;
    }

    /// When the driver is to be loaded again; `None`: nothing is wrong.
    fn at(&self) -> Option<u64> {
        self.due
            .then(|| self.last.map_or(0, |l| l.saturating_add(self.gap)))
    }

    fn restarting(&mut self, now: u64) {
        let (least, most) = KERNEL_GAP_MS;
        let again = self.last.is_some_and(|l| now - l < most + self.gap);
        self.gap = if again {
            (self.gap * 2).min(most)
        } else {
            least
        };
        self.last = Some(now);
        self.due = false;
        self.seen.clear();
    }

    fn loaded(&mut self, now: u64) {
        self.loaded = now;
        self.due = false;
        self.seen.clear();
    }
}

#[derive(Debug)]
pub struct Service {
    pub spec: ServiceSpec,
    pub state: State,
    /// Failures in a row (reset after `stable_s` of running).
    pub failures: u32,
    /// Times it was started again after the first start.
    pub restarts: u32,
    started_once: bool,
    /// A oneshot that has finished with status 0 this boot (an `after` dependency counts
    /// from then on, also once it is restarted).
    done_once: bool,
    /// The first start is behind it (it has started before, or a `start`/`restart` request
    /// asked for it): no more `after` ordering, `wait_for_file` or `start_delay_s`.
    gate_open: bool,
    /// When its `after` list was first up with `wait_for_file` there (or timed out):
    /// `start_delay_s` counts from here.
    ready_since: Option<u64>,
    /// Since when it has been due to run and not running. `None` while it waits for its
    /// `after` list, its first-start gate or a `start` request: a delayed or on-demand
    /// service is not "down", so it never counts towards `critical_down_reset_s`.
    pub down_since: Option<u64>,
    /// A `stop` request holds it: when (ms) and the reason given, if any. Cleared by
    /// `start` and `restart`. `status` reports it, so the screen can say why recording paused.
    pub stop_request: Option<(u64, Option<String>)>,
    kernel: KernelTrouble,
    /// Run with `restart_on_kernel.arg` until it succeeds.
    reload: bool,
}

/// How often a first-start gate looks for its `wait_for_file` (ms).
pub const GATE_POLL_MS: u64 = 200;

/// Whether a path exists (the runtime's is [`Path::exists`]; tests pass a fake).
pub type Probe = Box<dyn Fn(&Path) -> bool>;

pub struct Supervisor {
    pub cfg: SupervisorConfig,
    pub services: Vec<Service>,
    pub shutting_down: bool,
    last_pet: Option<u64>,
    /// `a` or `b`: which slot's service overrides apply.
    pub slot: String,
    /// When the supervisor started (`wait_for_timeout_s` counts from here).
    booted_at: u64,
    probe: Probe,
    /// A `reboot_on_exit` service exited on its own: the runtime reboots ([`Supervisor::take_reboot`]).
    reboot_due: bool,
}

#[derive(Debug, Deserialize)]
pub struct Request {
    pub op: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Why (`stop`; shown on the screen, at most [`REASON_MAX`] characters kept).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Longest `stop` reason kept.
pub const REASON_MAX: usize = 80;

/// What the runtime must do after a request.
#[derive(Debug, PartialEq, Eq)]
pub enum After {
    Reply(String),
    /// Reply once shutdown has finished (the `ctl shutdown` client waits).
    ReplyWhenStopped,
}

impl Supervisor {
    pub fn new(config: Config, slot: &str, now: u64) -> Supervisor {
        Supervisor::with_probe(config, slot, now, Box::new(|p: &Path| p.exists()))
    }

    /// As [`Supervisor::new`], with `probe` answering whether a `wait_for_file` or
    /// `boot_if_file` exists.
    pub fn with_probe(config: Config, slot: &str, now: u64, probe: Probe) -> Supervisor {
        let services = config
            .services
            .into_iter()
            .map(|spec| {
                // On-demand: stopped until asked for, unless its boot file is there now.
                let boot = spec.boot_if_file.as_deref().is_some_and(&probe);
                if boot {
                    eprintln!(
                        "dtt-supervisor: {}: {} exists, starting it at boot",
                        spec.name,
                        spec.boot_if_file
                            .as_deref()
                            .unwrap_or(Path::new(""))
                            .display()
                    );
                }
                Service {
                    state: if spec.on_demand && !boot {
                        State::Stopped
                    } else {
                        State::Waiting
                    },
                    // An explicit start opens it; a boot_if_file start goes through it.
                    gate_open: false,
                    spec,
                    failures: 0,
                    restarts: 0,
                    started_once: false,
                    done_once: false,
                    ready_since: None,
                    down_since: None,
                    stop_request: None,
                    kernel: KernelTrouble::default(),
                    reload: false,
                }
            })
            .collect();
        Supervisor {
            cfg: config.supervisor,
            services,
            shutting_down: false,
            last_pet: None,
            slot: slot.into(),
            booted_at: now,
            probe,
            reboot_due: false,
        }
    }

    /// `exec` with `exec[0]` replaced by an installed override, if any.
    pub fn exec_for(&self, spec: &ServiceSpec) -> Vec<String> {
        let mut exec = spec.exec.clone();
        if spec.pkg_override
            && let Some(dir) = &self.cfg.pkg_dir
        {
            let base = Path::new(&exec[0])
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_default();
            let o = dir.join(&self.slot).join("bin").join(base);
            if o.is_file() {
                exec[0] = o.to_string_lossy().into_owned();
            }
        }
        exec
    }

    fn index(&self, name: &str) -> Option<usize> {
        self.services.iter().position(|s| s.spec.name == name)
    }

    /// Dependency `d` is up right now (`requires`) or has come up once this boot (`after`).
    fn dep_ok(&self, d: &str, now_up: bool) -> bool {
        self.index(d).is_some_and(|j| {
            let s = &self.services[j];
            match (s.spec.oneshot, now_up) {
                (true, true) => s.state == State::Done,
                (false, true) => matches!(s.state, State::Running { .. }),
                (true, false) => s.done_once,
                (false, false) => s.started_once,
            }
        })
    }

    /// While its first start is ahead and before `wait_for_timeout_s`, a service waits for
    /// its `after` list; the timeout ends that wait too, so a recorder that never starts
    /// cannot keep phone access (camweb) and updates down.
    fn ordering_applies(&self, i: usize, now: u64) -> bool {
        let s = &self.services[i];
        let limit = s.spec.wait_for_timeout_s * 1000;
        !s.gate_open && (limit == 0 || now < self.booted_at + limit)
    }

    /// The services service `i` waits for now: `requires` that are not up, and while
    /// [`Supervisor::ordering_applies`], `after` that have not come up once.
    fn blocked_on(&self, i: usize, now: u64) -> Vec<&str> {
        let spec = &self.services[i].spec;
        let order = self.ordering_applies(i, now);
        spec.requires
            .iter()
            .filter(|d| !self.dep_ok(d, true))
            .chain(
                spec.after
                    .iter()
                    .filter(|d| order && !spec.requires.contains(d) && !self.dep_ok(d, false)),
            )
            .map(String::as_str)
            .collect()
    }

    fn deps_up(&self, i: usize, now: u64) -> bool {
        self.blocked_on(i, now).is_empty()
    }

    /// The first-start gate of service `i`, whose dependencies are up: `Ok` when it may
    /// start now, else `Err(time to look again)`.
    fn gate(&mut self, i: usize, now: u64) -> Result<(), u64> {
        let booted = self.booted_at;
        let s = &self.services[i];
        if s.gate_open {
            return Ok(());
        }
        if s.ready_since.is_none() {
            if let Some(p) = &s.spec.wait_for_file
                && !(self.probe)(p)
            {
                let limit = s.spec.wait_for_timeout_s * 1000;
                if limit == 0 || now < booted + limit {
                    let poll = now + GATE_POLL_MS;
                    return Err(if limit > 0 {
                        poll.min(booted + limit)
                    } else {
                        poll
                    });
                }
                eprintln!(
                    "dtt-supervisor: {}: no {} after {} s, starting anyway",
                    s.spec.name,
                    p.display(),
                    s.spec.wait_for_timeout_s
                );
            }
            self.services[i].ready_since = Some(now);
        }
        let s = &mut self.services[i];
        let at = s.ready_since.unwrap_or(now) + s.spec.start_delay_s * 1000;
        if now < at {
            return Err(at);
        }
        s.gate_open = true;
        Ok(())
    }

    fn start(&mut self, i: usize, now: u64, sp: &mut dyn Spawner) {
        let mut exec = self.exec_for(&self.services[i].spec);
        let s = &mut self.services[i];
        if s.reload
            && let Some(k) = &s.spec.restart_on_kernel
        {
            exec.push(k.arg.clone());
        }
        // Due to run from now on: a spawn failure keeps it down from here.
        s.down_since.get_or_insert(now);
        match sp.spawn(&s.spec, &exec) {
            Ok(pid) => {
                if s.started_once {
                    s.restarts += 1;
                }
                s.started_once = true;
                s.gate_open = true;
                s.state = State::Running { pid, since: now };
                s.down_since = None;
            }
            Err(e) => {
                eprintln!("dtt-supervisor: {}: cannot start: {e}", s.spec.name);
                s.failures += 1;
                s.state = Self::after_failure(s, now);
            }
        }
    }

    fn backoff_ms(spec: &ServiceSpec, failures: u32) -> u64 {
        let shift = failures.saturating_sub(1).min(20);
        spec.backoff_min_ms
            .saturating_mul(1u64 << shift)
            .min(spec.backoff_max_ms)
    }

    fn after_failure(s: &Service, now: u64) -> State {
        if !s.spec.critical && s.failures >= s.spec.max_failures {
            eprintln!(
                "dtt-supervisor: {}: giving up after {} failures",
                s.spec.name, s.failures
            );
            State::Failed
        } else {
            State::Backoff {
                until: now + Self::backoff_ms(&s.spec, s.failures),
            }
        }
    }

    /// A child exited (reaped by the runtime). Unknown pids are ignored. True: the runtime kills
    /// what is left of its process group (`kill_group_on_exit`).
    pub fn on_exit(&mut self, pid: u32, exit: Exit, now: u64) -> bool {
        let shutting_down = self.shutting_down;
        let Some(s) = self.services.iter_mut().find(|s| match s.state {
            State::Running { pid: p, .. } | State::Stopping { pid: p, .. } => p == pid,
            _ => false,
        }) else {
            return false;
        };
        let critical = s.spec.critical;
        let mut reboot = false;
        // A stop has signalled the whole group already.
        let kill_group = s.spec.kill_group_on_exit && matches!(s.state, State::Running { .. });
        match s.state {
            State::Stopping { restart, .. } => {
                s.state = if restart && !shutting_down {
                    State::Waiting
                } else {
                    State::Stopped
                };
            }
            State::Running { since, .. } => {
                if now.saturating_sub(since) >= s.spec.stable_s * 1000 {
                    s.failures = 0;
                }
                if s.spec.reboot_on_exit && !shutting_down {
                    eprintln!(
                        "dtt-supervisor: {} exited ({exit:?}) and starts once per boot: rebooting",
                        s.spec.name
                    );
                    reboot = true;
                }
                let success = exit == Exit::Code(0);
                if !success {
                    s.failures += 1;
                    eprintln!("dtt-supervisor: {} exited: {exit:?}", s.spec.name);
                }
                let again = !shutting_down
                    && match s.spec.restart {
                        Restart::Always => !(s.spec.oneshot && success),
                        Restart::OnFailure => !success,
                        Restart::Never => false,
                    };
                s.state = if again {
                    Self::after_failure(s, now)
                } else if success && s.spec.oneshot {
                    s.done_once = true;
                    s.reload = false;
                    s.kernel.loaded(now);
                    State::Done
                } else {
                    State::Stopped
                };
            }
            _ => {}
        }
        if critical
            && s.state != State::Done
            && !matches!(s.state, State::Running { .. })
            && s.down_since.is_none()
        {
            s.down_since = Some(now);
        }
        self.reboot_due |= reboot;
        kill_group
    }

    /// Whether a `reboot_on_exit` service has exited on its own since the last call.
    pub fn take_reboot(&mut self) -> bool {
        std::mem::take(&mut self.reboot_due)
    }

    /// How long service `name` has been running now (ms), if it is.
    pub fn running_for(&self, name: &str, now: u64) -> Option<u64> {
        let s = &self.services[self.index(name)?];
        match s.state {
            State::Running { since, .. } => Some(now.saturating_sub(since)),
            _ => None,
        }
    }

    /// Advances timers; returns the time of the next deadline (ms).
    /// A kernel message of level warning or worse. Only a loaded driver can die: what the
    /// kernel says while the oneshot runs is its own doing.
    pub fn on_kernel(&mut self, text: &str, now: u64) {
        for s in &mut self.services {
            if let Some(k) = &s.spec.restart_on_kernel
                && s.state == State::Done
                && k.matches(text)
            {
                s.kernel.message(k, now);
            }
        }
    }

    /// Runs the oneshots again whose driver has died; the time of the next one that has to wait.
    fn reload_dead_drivers(&mut self, now: u64) -> Option<u64> {
        let mut next = None;
        for s in &mut self.services {
            let Some(at) = s.kernel.at().filter(|_| s.state == State::Done) else {
                continue;
            };
            if at > now {
                next = Some(next.map_or(at, |n: u64| n.min(at)));
                continue;
            }
            eprintln!(
                "dtt-supervisor: {}: the kernel says its driver died, loading it again",
                s.spec.name
            );
            s.kernel.restarting(now);
            s.reload = true;
            s.failures = 0;
            s.state = State::Waiting;
        }
        next
    }

    pub fn tick(&mut self, now: u64, sp: &mut dyn Spawner, wd: &mut dyn Watchdog) -> u64 {
        let mut next = now + 60_000;
        if self.shutting_down {
            self.shutdown_step(now, sp);
        } else {
            if let Some(at) = self.reload_dead_drivers(now) {
                next = next.min(at);
            }
            for i in 0..self.services.len() {
                let due = match self.services[i].state {
                    State::Waiting => true,
                    State::Backoff { until } => until <= now,
                    _ => false,
                };
                if !due {
                    continue;
                }
                if self.deps_up(i, now) {
                    let first = !self.services[i].gate_open;
                    match self.gate(i, now) {
                        Ok(()) => {
                            let spec = &self.services[i].spec;
                            let missing: Vec<&str> = spec
                                .after
                                .iter()
                                .filter(|d| first && !self.dep_ok(d, false))
                                .map(String::as_str)
                                .collect();
                            if !missing.is_empty() {
                                eprintln!(
                                    "dtt-supervisor: {}: {} not up after {} s, starting anyway",
                                    spec.name,
                                    missing.join(", "),
                                    spec.wait_for_timeout_s
                                );
                            }
                            self.start(i, now, sp)
                        }
                        Err(at) => next = next.min(at),
                    }
                } else if self.ordering_applies(i, now)
                    && self.services[i].spec.wait_for_timeout_s > 0
                {
                    // Wake up when the timeout ends the `after` wait.
                    next =
                        next.min(self.booted_at + self.services[i].spec.wait_for_timeout_s * 1000);
                }
            }
        }
        for s in &mut self.services {
            match &mut s.state {
                State::Stopping {
                    pid,
                    deadline,
                    killed,
                    ..
                } if *deadline <= now && !*killed => {
                    eprintln!(
                        "dtt-supervisor: {} did not stop in time, killing",
                        s.spec.name
                    );
                    sp.signal(*pid, libc::SIGKILL);
                    *killed = true;
                }
                State::Stopping {
                    deadline,
                    killed: false,
                    ..
                } => next = next.min(*deadline),
                // One already due waits for a `requires` service: its start or exit wakes us.
                State::Backoff { until } if *until > now => next = next.min(*until),
                _ => {}
            }
        }
        if self.cfg.watchdog.is_some() {
            let interval = self.cfg.watchdog_interval_s * 1000;
            if self.watchdog_ok(now) && self.last_pet.is_none_or(|t| now >= t + interval) {
                wd.pet();
                self.last_pet = Some(now);
            }
            next = next.min(self.last_pet.unwrap_or(now) + interval);
        }
        next.max(now + 10)
    }

    /// False when a critical service has been down longer than
    /// `critical_down_reset_s`: we stop petting and the hardware resets us.
    pub fn watchdog_ok(&self, now: u64) -> bool {
        let limit = self.cfg.critical_down_reset_s * 1000;
        if limit == 0 || self.shutting_down {
            return true;
        }
        !self
            .services
            .iter()
            .any(|s| s.spec.critical && s.down_since.is_some_and(|d| now.saturating_sub(d) > limit))
    }

    fn stop(&mut self, i: usize, now: u64, restart: bool, sp: &mut dyn Spawner) {
        let s = &mut self.services[i];
        match s.state {
            State::Running { pid, .. } => {
                let sig = signal_number(&s.spec.stop_signal).unwrap_or(libc::SIGTERM);
                sp.signal(pid, sig);
                s.state = State::Stopping {
                    pid,
                    deadline: now + s.spec.stop_timeout_s * 1000,
                    restart,
                    killed: false,
                };
            }
            State::Stopping {
                pid,
                deadline,
                killed,
                ..
            } => {
                s.state = State::Stopping {
                    pid,
                    deadline,
                    restart,
                    killed,
                };
            }
            _ => {
                s.state = if restart {
                    State::Waiting
                } else {
                    State::Stopped
                };
                if restart {
                    s.failures = 0;
                }
            }
        }
    }

    /// Stops services one at a time, last started first (cardv after camweb and
    /// netd in the Phase 1 order, so the recorder closes its clip with nothing
    /// else competing for the SD card).
    fn shutdown_step(&mut self, now: u64, sp: &mut dyn Spawner) {
        if self
            .services
            .iter()
            .any(|s| matches!(s.state, State::Stopping { .. }))
        {
            return;
        }
        for s in &mut self.services {
            if matches!(s.state, State::Waiting | State::Backoff { .. }) {
                s.state = State::Stopped;
            }
        }
        if let Some(i) = self
            .services
            .iter()
            .rposition(|s| matches!(s.state, State::Running { .. }))
        {
            self.stop(i, now, false, sp);
        }
    }

    pub fn begin_shutdown(&mut self, now: u64, sp: &mut dyn Spawner) {
        if !self.shutting_down {
            eprintln!("dtt-supervisor: stopping all services");
            self.shutting_down = true;
        }
        self.shutdown_step(now, sp);
    }

    pub fn shutdown_complete(&self) -> bool {
        self.shutting_down
            && self
                .services
                .iter()
                .all(|s| !matches!(s.state, State::Running { .. } | State::Stopping { .. }))
    }

    pub fn status(&self, now: u64) -> Value {
        let services: Vec<Value> = self
            .services
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (pid, uptime) = match s.state {
                    State::Running { pid, since } => (Some(pid), Some(now.saturating_sub(since) / 1000)),
                    State::Stopping { pid, .. } => (Some(pid), None),
                    _ => (None, None),
                };
                let mut v = json!({"name": s.spec.name, "state": s.state.name(), "pid": pid, "restarts": s.restarts,
                       "failures": s.failures, "uptime_s": uptime, "critical": s.spec.critical});
                if matches!(s.state, State::Waiting | State::Backoff { .. }) {
                    // What it waits for: services first, then its readiness file.
                    let on = self.blocked_on(i, now);
                    if !on.is_empty() {
                        v["waiting_on"] = json!(on);
                    } else if !s.gate_open
                        && s.ready_since.is_none()
                        && let Some(p) = &s.spec.wait_for_file
                    {
                        v["waiting_for"] = json!(p);
                    }
                }
                if s.spec.on_demand {
                    v["on_demand"] = json!(true);
                }
                if let Some((at, reason)) = &s.stop_request
                    && matches!(s.state, State::Stopping { .. } | State::Stopped)
                {
                    v["stop_request"] =
                        json!({"since_s": now.saturating_sub(*at) / 1000, "reason": reason});
                }
                v
            })
            .collect();
        json!({"ok": true, "slot": self.slot, "shutting_down": self.shutting_down, "watchdog_ok": self.watchdog_ok(now),
               "services": services})
    }

    /// A request from a privileged caller (root or the supervisor's own user).
    pub fn request(
        &mut self,
        line: &str,
        now: u64,
        sp: &mut dyn Spawner,
        sys: &mut dyn System,
    ) -> After {
        self.request_as(None, line, now, sp, sys)
    }

    /// Whether `user` may make this request: `status` always; anything else
    /// only if `[supervisor.control]` lists `op` or `op:name` for the user.
    pub fn permitted(&self, user: &str, req: &Request) -> bool {
        if req.op == "status" {
            return true;
        }
        let rules = self
            .cfg
            .control
            .get(user)
            .map(Vec::as_slice)
            .unwrap_or_default();
        rules
            .iter()
            .any(|r| match (r.split_once(':'), req.name.as_deref()) {
                (None, _) => r == &req.op,
                (Some((op, svc)), Some(name)) => op == req.op && svc == name,
                (Some(_), None) => false,
            })
    }

    /// A request from `caller`: `None` is privileged, `Some(user)` is checked
    /// with [`Supervisor::permitted`] (an unknown uid passes its number).
    pub fn request_as(
        &mut self,
        caller: Option<&str>,
        line: &str,
        now: u64,
        sp: &mut dyn Spawner,
        sys: &mut dyn System,
    ) -> After {
        let fail = |e: &str| After::Reply(json!({"ok": false, "error": e}).to_string());
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return fail("bad request");
        };
        if let Some(user) = caller
            && !self.permitted(user, &req)
        {
            return fail("not permitted");
        }
        let target = req.name.as_deref().and_then(|n| self.index(n));
        match (req.op.as_str(), target) {
            ("status", _) => After::Reply(self.status(now).to_string()),
            ("restart" | "stop" | "start", None) => fail("unknown service"),
            (_, _) if self.shutting_down && req.op != "shutdown" => fail("shutting down"),
            ("restart" | "start", Some(i))
                if self.services[i].spec.reboot_on_exit && self.services[i].started_once =>
            {
                fail("starts once per boot")
            }
            ("restart", Some(i)) => {
                // Asked for explicitly: no first-start gate.
                self.services[i].gate_open = true;
                self.services[i].stop_request = None;
                self.stop(i, now, true, sp);
                After::Reply(json!({"ok": true}).to_string())
            }
            // An add-on that is not installed is no failure of the service: say so instead.
            ("start", Some(i))
                if self.services[i].spec.on_demand
                    && self.services[i].spec.pkg_override
                    && !Path::new(&self.exec_for(&self.services[i].spec)[0]).exists() =>
            {
                fail("not installed")
            }
            ("start", Some(i)) => {
                self.services[i].gate_open = true;
                self.services[i].stop_request = None;
                if !matches!(
                    self.services[i].state,
                    State::Running { .. } | State::Stopping { .. }
                ) {
                    self.services[i].state = State::Waiting;
                    self.services[i].failures = 0;
                }
                After::Reply(json!({"ok": true}).to_string())
            }
            ("stop", Some(i)) => {
                let reason = req.reason.as_deref().map(|r| {
                    r.chars()
                        .filter(|c| !c.is_control())
                        .take(REASON_MAX)
                        .collect()
                });
                self.services[i].stop_request = Some((now, reason));
                self.stop(i, now, false, sp);
                After::Reply(json!({"ok": true}).to_string())
            }
            ("shutdown", _) => {
                self.begin_shutdown(now, sp);
                After::ReplyWhenStopped
            }
            ("reboot", _) => {
                sys.reboot();
                After::Reply(json!({"ok": true}).to_string())
            }
            _ => fail("unknown op"),
        }
    }
}

/// `dtt.slot=` from the kernel command line (a when absent).
pub fn slot_from_cmdline(cmdline: &str) -> String {
    cmdline
        .split_whitespace()
        .find_map(|t| t.strip_prefix("dtt.slot="))
        .filter(|s| *s == "a" || *s == "b")
        .unwrap_or("a")
        .to_string()
}
