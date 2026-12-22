//! The main loop: sample, decide, publish, kick the watchdog, shut down cleanly.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::clock::Clock;
use crate::daemon::{Daemon, MARKER_USES, Out};
use crate::hw::{PowerControl, Sensors, Watchdog};
use crate::server::Server;

/// Sampling of external power and ignition (fast, for power loss).
pub const FAST_MS: u64 = 250;
/// Temperature and battery sampling.
pub const THERMAL_MS: u64 = 1_000;
/// Watchdog kick interval (the SoC watchdog's timeout must be longer; to confirm in Phase 0).
pub const KICK_MS: u64 = 5_000;
/// After asking init to power off, keep kicking this long, then let the watchdog reset a
/// shutdown that hangs.
pub const KICK_AFTER_OFF_MS: u64 = 30_000;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// The pieces the loop drives.
pub struct Parts {
    /// Decisions.
    pub daemon: Daemon,
    /// Sensors.
    pub sensors: Box<dyn Sensors>,
    /// Watchdogs (SoC, optionally the PMU's).
    pub watchdogs: Vec<Box<dyn Watchdog>>,
    /// The processor's clock (`None`: left alone).
    pub clock: Option<Clock>,
    /// Power off.
    pub power: Box<dyn PowerControl>,
    /// Socket path.
    pub socket: PathBuf,
    /// Settings file.
    pub settings_path: Option<PathBuf>,
    /// Return right after power-off (tests); on the camera init ends powerd.
    pub exit_after_off: bool,
}

/// Extension of the "parked" marker, beside the settings file (`/data/powerd.parked`): as
/// many bytes long as restarts have used it ([`Daemon::parked_marker`]).
pub const MARKER_EXT: &str = "parked";

/// The marker file, written and removed when the daemon's word on it changes.
struct Marker {
    path: Option<PathBuf>,
    now: Option<u8>,
}

impl Marker {
    /// Looks for the marker of an earlier run and tells the daemon.
    fn load(settings: Option<&PathBuf>, d: &mut Daemon) -> Marker {
        let path = settings.map(|p| p.with_extension(MARKER_EXT));
        let now = path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len().min(MARKER_USES.into()) as u8);
        if let Some(used) = now {
            log("stopped while the car stood with the ignition off");
            d.resume_parked(used);
        }
        Marker { path, now }
    }

    fn follow(&mut self, d: &Daemon) {
        let want = d.parked_marker();
        let Some(p) = self.path.as_ref().filter(|_| want != self.now) else {
            return;
        };
        // One try per change: without the file only a restart while parked is not noticed.
        self.now = want;
        let r = match want {
            Some(used) => std::fs::File::create(p).and_then(|f| {
                f.set_len(used.into())?;
                f.sync_all()
            }),
            None => std::fs::remove_file(p),
        };
        if let Err(e) = r {
            log(&format!("{}: {e}", p.display()));
        }
    }
}

fn log(s: &str) {
    eprintln!("powerd: {s}");
}

/// Runs until SIGTERM or power-off.
pub fn run(mut p: Parts) -> io::Result<()> {
    // SAFETY: installing a handler that only stores an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let mut server = Server::bind(&p.socket, p.settings_path.clone())?;
    let mut marker = Marker::load(p.settings_path.as_ref(), &mut p.daemon);
    let start = Instant::now();
    let ms = || start.elapsed().as_millis() as u64;
    let (mut next_fast, mut next_thermal, mut next_kick) = (0u64, 0u64, 0u64);
    let mut preparing: Option<(u64, &'static str)> = None;
    // Last error per watchdog: logged when it changes, not every kick (the IP6303's SWWDOG
    // exists only once the vendor bring-up has loaded its driver).
    let mut kick_err: Vec<Option<String>> = vec![None; p.watchdogs.len()];
    let mut off_at: Option<u64> = None;
    while !STOP.load(Ordering::SeqCst) {
        let now = ms();
        let next = next_fast.min(next_kick);
        let wait = next.saturating_sub(now).min(FAST_MS) as libc::c_int;
        let mut fds = server.pollfds();
        // SAFETY: `fds` is a live pollfd array.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait) };
        let now = ms();
        let mut outs = server.service(&mut p.daemon, now);
        if now >= next_fast {
            let thermal = now >= next_thermal;
            if thermal {
                next_thermal = now + THERMAL_MS;
            }
            next_fast = now + FAST_MS;
            let s = p.sensors.read(thermal);
            let o = p.daemon.sample(now, s);
            marker.follow(&p.daemon);
            if let Some(c) = &mut p.clock {
                c.follow(p.daemon.step() == 0);
            }
            for x in &o {
                server.broadcast(x);
            }
            outs.extend(o);
            server.flush();
        }
        for o in &outs {
            match o {
                Out::Prepare {
                    reason,
                    deadline_ms,
                } if preparing.is_none() && off_at.is_none() => {
                    log(&format!(
                        "shutdown ({reason}): waiting up to {deadline_ms} ms for {:?}",
                        server.waiting()
                    ));
                    preparing = Some((now + deadline_ms, reason));
                }
                Out::Event(e) => log(&format!("event {e}")),
                _ => {}
            }
        }
        if let Some((until, reason)) = preparing
            && (server.all_ready() || now >= until)
        {
            if !server.all_ready() {
                log(&format!(
                    "shutdown ({reason}): still waiting for {:?}, going ahead",
                    server.waiting()
                ));
            }
            server.flush();
            p.power.sync();
            match p.power.power_off() {
                Ok(()) => log(&format!("power off ({reason})")),
                Err(e) => log(&format!("power off failed: {e}")),
            }
            preparing = None;
            off_at = Some(now);
            if p.exit_after_off {
                return Ok(());
            }
        }
        let kicking = off_at.is_none_or(|t| now < t + KICK_AFTER_OFF_MS);
        if now >= next_kick && kicking {
            next_kick = now + KICK_MS;
            for (i, w) in p.watchdogs.iter_mut().enumerate() {
                let err = w.kick().err().map(|e| e.to_string());
                if err != kick_err[i] {
                    match &err {
                        Some(e) => log(&format!("watchdog {i}: {e}")),
                        None => log(&format!("watchdog {i}: kicked")),
                    }
                    kick_err[i] = err;
                }
            }
        }
    }
    if let Some(c) = &mut p.clock {
        c.release();
    }
    // Stopped by init or by hand: a planned stop, so disarm.
    for w in p.watchdogs.iter_mut() {
        let _ = w.disarm();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{PowerConfig, Sample};
    use crate::heat::HeatConfig;
    use crate::settings::Settings;

    #[test]
    fn the_marker_file_carries_parking_over_a_restart() {
        let dir = std::env::temp_dir().join(format!("powerd-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Some(dir.join("powerd.json"));
        let file = dir.join("powerd.parked");
        let new = || {
            Daemon::new(
                Settings::default(),
                HeatConfig::default(),
                PowerConfig::default(),
            )
        };
        let acc = |on| Sample {
            dc: Some(true),
            acc: Some(on),
            ..Sample::default()
        };
        let mut d = new();
        let mut m = Marker::load(settings.as_ref(), &mut d);
        for (t, on, there) in [(0, true, false), (250, false, true), (500, true, false)] {
            d.sample(t, acc(on));
            m.follow(&d);
            assert_eq!(file.exists(), there, "at {t}");
        }
        d.sample(750, acc(false));
        m.follow(&d);
        // Restarts with the ignition still off: each parks again, and the file counts them.
        for left in [Some(1), Some(2), None] {
            let mut d = new();
            let mut m = Marker::load(settings.as_ref(), &mut d);
            d.sample(0, acc(false));
            m.follow(&d);
            assert_eq!(file.metadata().ok().map(|m| m.len()), left);
            d.sample(300_000, acc(false));
            assert!(d.parking());
        }
        // Without a settings file (tests, a bench run) there is no marker either.
        let mut d = new();
        Marker::load(None, &mut d).follow(&d);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
