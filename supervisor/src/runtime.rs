//! The real loop: signals through a self-pipe, `poll(2)` on the pipe and the
//! control socket, `waitpid(2)` for exits. Portable to macOS so the integration
//! test runs real processes on the development machine.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::caps;
use crate::config::{Config, RestartOnKernel, ServiceSpec};
use crate::core::{After, Exit, Spawner, Supervisor, System, Watchdog};
use crate::journal::{Journal, OnKernel};

/// What one control request may take in all, from accept to its last byte. The main loop waits
/// for it, and with it restarts and the watchdog. Not shorter: at the camera's load a real client
/// can wait hundreds of milliseconds between its connect and its write.
const REQUEST_TIME: Duration = Duration::from_secs(1);
/// What a reply may take when the client does not read it.
const REPLY_TIME: Duration = Duration::from_millis(500);

static PIPE_W: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(sig: libc::c_int) {
    let fd = PIPE_W.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = sig as u8;
        // SAFETY: write(2) is async-signal-safe; the pipe is non-blocking.
        unsafe { libc::write(fd, &b as *const u8 as *const libc::c_void, 1) };
    }
}

pub struct RealSpawner {
    passwd: String,
    group: String,
    /// The log store: each service's stdout and stderr go to it (supervisor/README.md "Logs").
    journal: Option<Arc<Journal>>,
}

impl RealSpawner {
    pub fn new() -> RealSpawner {
        RealSpawner {
            passwd: std::fs::read_to_string("/etc/passwd").unwrap_or_default(),
            group: std::fs::read_to_string("/etc/group").unwrap_or_default(),
            journal: None,
        }
    }

    /// Services write to the log store instead of the supervisor's own stdout and stderr.
    pub fn with_journal(mut self, journal: Option<Arc<Journal>>) -> RealSpawner {
        self.journal = journal;
        self
    }

    fn drop_for(&self, spec: &ServiceSpec) -> Result<caps::Drop, String> {
        let mut d = caps::Drop {
            nice: spec.nice,
            oom_score_adj: spec.oom_score_adj.unwrap_or(0),
            ..Default::default()
        };
        let Some(user) = spec.user.as_deref().filter(|u| *u != "root") else {
            return Ok(d);
        };
        let (uid, pgid) =
            caps::lookup_user(&self.passwd, user).ok_or(format!("unknown user {user}"))?;
        let gid = match &spec.group {
            Some(g) => caps::lookup_group(&self.group, g).ok_or(format!("unknown group {g}"))?,
            None => pgid,
        };
        d.uid = Some(uid);
        d.gid = Some(gid);
        d.groups =
            std::iter::once(Ok(gid))
                .chain(spec.supplementary_groups.iter().map(|g| {
                    caps::lookup_group(&self.group, g).ok_or(format!("unknown group {g}"))
                }))
                .collect::<Result<_, _>>()?;
        d.caps = spec
            .capabilities
            .iter()
            .filter_map(|c| caps::number(c))
            .collect();
        Ok(d)
    }
}

impl Default for RealSpawner {
    fn default() -> Self {
        Self::new()
    }
}

impl Spawner for RealSpawner {
    fn spawn(&mut self, spec: &ServiceSpec, exec: &[String]) -> Result<u32, String> {
        let drop = self.drop_for(spec)?;
        let mut cmd = Command::new(&exec[0]);
        cmd.args(&exec[1..])
            .stdin(Stdio::null())
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        for kv in &spec.env {
            if let Some((k, v)) = kv.split_once('=') {
                cmd.env(k, v);
            }
        }
        if let Some(d) = &spec.working_dir {
            cmd.current_dir(d);
        }
        if let Some((out, err)) = self.journal.as_ref().and_then(|j| j.attach(&spec.name)) {
            cmd.stdout(Stdio::from(out)).stderr(Stdio::from(err));
        }
        // SAFETY: apply_in_child only makes async-signal-safe syscalls and does not allocate.
        unsafe { cmd.pre_exec(move || caps::apply_in_child(&drop)) };
        let child = cmd.spawn().map_err(|e| format!("{}: {e}", exec[0]))?;
        // We reap with waitpid(-1); std's Child does not wait on drop.
        Ok(child.id())
    }

    fn signal(&mut self, pid: u32, sig: i32) {
        // SAFETY: kill(2) on the service's process group (it called setsid).
        unsafe { libc::kill(-(pid as i32), sig) };
    }
}

pub struct DevWatchdog {
    file: Option<std::fs::File>,
}

impl DevWatchdog {
    pub fn open(path: Option<&std::path::Path>) -> DevWatchdog {
        let file = path.and_then(|p| match std::fs::OpenOptions::new().write(true).open(p) {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!(
                    "dtt-supervisor: watchdog {}: {e} (running without)",
                    p.display()
                );
                None
            }
        });
        DevWatchdog { file }
    }
}

impl Watchdog for DevWatchdog {
    fn pet(&mut self) {
        if let Some(f) = &mut self.file {
            let _ = f.write_all(b"1");
        }
    }
}

pub struct InitSystem;

impl System for InitSystem {
    fn reboot(&mut self) {
        eprintln!("dtt-supervisor: reboot requested");
        // SAFETY: busybox init reboots on SIGTERM (after its ::shutdown: actions).
        unsafe { libc::kill(1, libc::SIGTERM) };
    }
}

fn now_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

fn reap(sup: &mut Supervisor, now: u64, journal: Option<&Journal>, sp: &mut dyn Spawner) {
    loop {
        let mut status = 0;
        // SAFETY: waitpid with WNOHANG on any child.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid <= 0 {
            return;
        }
        let exit = if libc::WIFEXITED(status) {
            Exit::Code(libc::WEXITSTATUS(status))
        } else {
            Exit::Signal(libc::WTERMSIG(status))
        };
        if exit != Exit::Code(0)
            && let Some(j) = journal
        {
            // A crash: its last lines should reach the store soon.
            j.urgent();
        }
        if sup.on_exit(pid as u32, exit, now) {
            // The number stays this group's while a process is in it; none left: ESRCH.
            sp.signal(pid as u32, libc::SIGKILL);
        }
    }
}

fn bind_socket(cfg: &crate::config::SupervisorConfig) -> std::io::Result<UnixListener> {
    if let Some(d) = cfg.socket.parent() {
        std::fs::create_dir_all(d)?;
    }
    let _ = std::fs::remove_file(&cfg.socket);
    let l = UnixListener::bind(&cfg.socket)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&cfg.socket, std::fs::Permissions::from_mode(0o660))?;
    if let Some(g) = &cfg.socket_group
        && let Some(gid) = caps::lookup_group(
            &std::fs::read_to_string("/etc/group").unwrap_or_default(),
            g,
        )
    {
        let c = std::ffi::CString::new(cfg.socket.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: chown(2) on the socket we just created.
        unsafe { libc::chown(c.as_ptr(), u32::MAX as libc::uid_t, gid) };
    }
    l.set_nonblocking(true)?;
    Ok(l)
}

/// Runs until shutdown completes. Returns the process exit code.
/// `watch`: the recorder switch picked recorderd ([`crate::recorder::select`]).
pub fn run(config: Config, slot: &str, mut watch: Option<crate::recorder::Watch>) -> i32 {
    let start = Instant::now();
    // The OOM killer must never pick the supervisor (`[supervisor] oom_score_adj = -1000`):
    // without it nothing restarts the recorder. Children reset theirs at spawn.
    if let Some(v) = config.supervisor.oom_score_adj {
        #[cfg(target_os = "linux")]
        if let Err(e) = caps::write_oom_score_adj(v) {
            eprintln!("dtt-supervisor: oom_score_adj {v}: {e}");
        }
        #[cfg(not(target_os = "linux"))]
        let _ = v;
    }
    let mut fds = [0; 2];
    // SAFETY: pipe(2) into a 2-element array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        eprintln!("dtt-supervisor: pipe failed");
        return 1;
    }
    for fd in fds {
        // SAFETY: fcntl on our own pipe fds.
        unsafe {
            libc::fcntl(
                fd,
                libc::F_SETFL,
                libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
            );
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    PIPE_W.store(fds[1], Ordering::Relaxed);
    for sig in [libc::SIGCHLD, libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: installs a handler that only writes to the self-pipe.
        unsafe { libc::signal(sig, on_signal as *const () as libc::sighandler_t) };
    }
    #[cfg(target_os = "linux")]
    // SAFETY: orphaned grandchildren of services are reparented to us and reaped.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    }

    let listener = match bind_socket(&config.supervisor) {
        Ok(l) => Some(l),
        Err(e) => {
            eprintln!(
                "dtt-supervisor: control socket {}: {e}",
                config.supervisor.socket.display()
            );
            None
        }
    };
    // The log store first: from here on the supervisor's own messages go to it too.
    let troubles: Arc<Mutex<Vec<String>>> = Arc::default();
    let on_kernel = kernel_watch(&config, troubles.clone());
    let journal =
        config
            .supervisor
            .log
            .clone()
            .and_then(|c| match Journal::start(c, true, on_kernel) {
                Ok(j) => Some(j),
                Err(e) => {
                    eprintln!("dtt-supervisor: log store: {e} (services write to the console)");
                    None
                }
            });
    let mut wd = DevWatchdog::open(config.supervisor.watchdog.as_deref());
    let mut sp = RealSpawner::new().with_journal(journal.clone());
    let mut sys = InitSystem;
    let mut sup = Supervisor::new(config, slot, 0);
    let users = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    // SAFETY: geteuid(2) cannot fail.
    let own_uid = unsafe { libc::geteuid() };
    let mut waiting_for_stop: Vec<UnixStream> = Vec::new();

    loop {
        let now = now_ms(start);
        reap(&mut sup, now, journal.as_deref(), &mut sp);
        if sup.take_reboot() {
            // The recorder switch counts a recorderd that exited before it settled: written
            // before init is asked to reboot.
            let mut later = u64::MAX;
            if let Some(w) = &mut watch
                && w.check(
                    sup.running_for(&w.service, now),
                    sup.shutting_down,
                    now,
                    &mut later,
                )
            {
                watch = None;
            }
            sys.reboot();
        }
        for m in std::mem::take(&mut *troubles.lock().unwrap_or_else(|e| e.into_inner())) {
            sup.on_kernel(&m, now);
        }
        let mut next = sup.tick(now, &mut sp, &mut wd);
        if let Some(w) = &mut watch
            && w.check(
                sup.running_for(&w.service, now),
                sup.shutting_down,
                now,
                &mut next,
            )
        {
            watch = None;
        }
        if sup.shutdown_complete() {
            for mut s in waiting_for_stop.drain(..) {
                let _ = writeln!(s, "{}", serde_json::json!({"ok": true, "stopped": true}));
            }
            eprintln!("dtt-supervisor: all services stopped");
            if let Some(j) = &journal {
                // At most 5 s: a hung card must not hold up the reboot.
                j.finish(Duration::from_secs(5));
            }
            return 0;
        }
        let timeout = next.saturating_sub(now).min(60_000) as i32;
        let mut pfd = vec![libc::pollfd {
            fd: fds[0],
            events: libc::POLLIN,
            revents: 0,
        }];
        if let Some(l) = &listener {
            pfd.push(libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        // SAFETY: poll on our own fds.
        unsafe { libc::poll(pfd.as_mut_ptr(), pfd.len() as libc::nfds_t, timeout) };
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: draining our non-blocking pipe.
            let n = unsafe { libc::read(fds[0], buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                break;
            }
            for &s in &buf[..n as usize] {
                let s = s as i32;
                if s == libc::SIGTERM || s == libc::SIGINT {
                    sup.begin_shutdown(now_ms(start), &mut sp);
                }
            }
        }
        // One client a turn, so that exits, timers and the watchdog have theirs between two slow
        // ones. poll returns at once while more are waiting.
        if let Some(l) = &listener
            && let Ok((stream, _)) = l.accept()
        {
            let caller = caller_name(&stream, own_uid, &users);
            if let Some(s) = handle(
                &mut sup,
                caller.as_deref(),
                stream,
                now_ms(start),
                &mut sp,
                &mut sys,
            ) {
                waiting_for_stop.push(s);
            }
        }
    }
}

/// Keeps the kernel messages a `restart_on_kernel` asks for in `out` and wakes the main loop;
/// `None` when no service asks. The rest of the kernel's log costs the main loop nothing.
fn kernel_watch(config: &Config, out: Arc<Mutex<Vec<String>>>) -> Option<OnKernel> {
    /// More between two turns of the main loop say nothing new.
    const KEEP: usize = 64;
    let wanted: Vec<RestartOnKernel> = config
        .services
        .iter()
        .filter_map(|s| s.restart_on_kernel.clone())
        .collect();
    if wanted.is_empty() {
        return None;
    }
    Some(Box::new(move |text| {
        if !wanted.iter().any(|k| k.matches(text)) {
            return;
        }
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        if o.len() < KEEP {
            o.push(text.to_owned());
        }
        drop(o);
        // SAFETY: one byte (no signal has number 0) to our own non-blocking pipe; a full pipe
        // already means "wake".
        unsafe {
            libc::write(
                PIPE_W.load(Ordering::Relaxed),
                [0u8].as_ptr() as *const libc::c_void,
                1,
            )
        };
    }))
}

/// The peer of a control connection: `None` when privileged (root or our own
/// uid), else its user name (or uid number if it has none). A peer whose
/// credentials cannot be read gets the name "?" and so only `status`.
fn caller_name(stream: &UnixStream, own_uid: u32, passwd: &str) -> Option<String> {
    let Some(uid) = peer_uid(stream) else {
        return Some("?".into());
    };
    if uid == 0 || uid == own_uid {
        return None;
    }
    Some(
        passwd
            .lines()
            .find_map(|l| {
                let f: Vec<&str> = l.split(':').collect();
                (f.len() >= 3 && f[2].parse() == Ok(uid)).then(|| f[0].to_string())
            })
            .unwrap_or_else(|| uid.to_string()),
    )
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED fills a ucred of the given size.
    let r = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    (r == 0).then_some(cred.uid)
}

#[cfg(not(target_os = "linux"))]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: getpeereid(3) on a connected Unix socket.
    let r = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    (r == 0).then_some(uid)
}

/// The request line, at most 4096 bytes (what it has at the end of the stream, too). `None` when
/// [`REQUEST_TIME`] passes first: the time counts for the whole line, not for each read, so a
/// client that sends a byte now and then cannot hold the loop.
fn read_request(mut stream: &UnixStream) -> Option<String> {
    let end = Instant::now() + REQUEST_TIME;
    let mut buf = [0u8; 4096];
    let mut n = 0;
    while n < buf.len() && !buf[..n].contains(&b'\n') {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let _ = stream.set_read_timeout(Some(left));
        match stream.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let line = buf[..n].split(|&b| b == b'\n').next()?;
    Some(String::from_utf8_lossy(line).into_owned())
}

fn handle(
    sup: &mut Supervisor,
    caller: Option<&str>,
    stream: UnixStream,
    now: u64,
    sp: &mut dyn Spawner,
    sys: &mut dyn System,
) -> Option<UnixStream> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(REPLY_TIME));
    let line = read_request(&stream)?;
    match sup.request_as(caller, line.trim(), now, sp, sys) {
        After::Reply(r) => {
            let mut s = &stream;
            let _ = writeln!(s, "{r}");
            None
        }
        After::ReplyWhenStopped => Some(stream),
    }
}

/// `dtt-supervisor ctl ...`: one request, prints the reply. Exit 0 if `ok`.
pub fn ctl(socket: &std::path::Path, op: &str, name: Option<&str>, reason: Option<&str>) -> i32 {
    let mut req = match name {
        Some(n) => serde_json::json!({"op": op, "name": n}),
        None => serde_json::json!({"op": op}),
    };
    if let Some(r) = reason {
        req["reason"] = serde_json::json!(r);
    }
    let Ok(mut s) = UnixStream::connect(socket) else {
        eprintln!("dtt-supervisor: cannot connect to {}", socket.display());
        return 1;
    };
    let _ = writeln!(s, "{req}");
    let mut line = String::new();
    let _ = BufReader::new(&s).read_line(&mut line);
    print!("{line}");
    let ok = serde_json::from_str::<serde_json::Value>(&line)
        .ok()
        .and_then(|v| v["ok"].as_bool())
        .unwrap_or(false);
    if ok { 0 } else { 1 }
}
