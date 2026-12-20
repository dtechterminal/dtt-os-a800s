//! The recorder switch (supervisor/README.md "Recorder switch", docs/RECORDERD-VALIDATION.md
//! G6): which services file runs this boot. cardv's (the file named by `--config`) unless the
//! switch file on /data selects recorderd and recorderd has not failed to settle in
//! `max_attempts` boots in a row.
//!
//! Each boot that picks recorderd counts one attempt in the `attempts` file before any service
//! starts. The file is removed as soon as recorderd reports recording (its `ready` file, the
//! first clip open) or has run for its `stable_s`, whichever comes first, so a power cut after
//! that (engine start, unplugging) is not a failure. If recorderd then exits on its own before
//! its `stable_s` (a crash; its service reboots the camera, `reboot_on_exit`), the count is
//! written back first, so a crash loop after recording starts still ends on cardv. A recorderd
//! that crashes, hangs the board or loses power before it records is tried `max_attempts` times,
//! then cardv records until someone removes the attempts file. Anything unexpected (switch
//! unreadable, the other file missing or invalid, the count cannot be written) means cardv: the
//! camera must record.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::config::Config;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Switch {
    /// `key=value` lines on /data; `recorder=recorderd` selects `config`. Absent (a fresh
    /// camera, or /data not mounted): cardv.
    pub file: PathBuf,
    /// The services file that runs recorderd in place of cardv (made at build time by
    /// os/board/a800s/recorder-services).
    pub config: PathBuf,
    /// Boots in a row that picked recorderd and did not see it settle (a number).
    pub attempts: PathBuf,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// The service in `config` whose `stable_s` of running clears `attempts`.
    #[serde(default = "default_service")]
    pub service: String,
    /// The file the service creates once it records (`/tmp/recorderd_rec`, on tmpfs so it is
    /// new every boot). Seen while the service runs, it clears `attempts` before `stable_s`.
    #[serde(default)]
    pub ready: Option<PathBuf>,
}

fn default_max_attempts() -> u32 {
    2
}
fn default_service() -> String {
    "recorderd".into()
}

/// What [`choose`] decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    /// The `--config` file (cardv). `Some` says why when recorderd was selected.
    Stock(Option<String>),
    /// recorderd's file; this boot is attempt `n` (from 1).
    Recorderd(u32),
}

/// The value of `key` in `key=value` lines (`#` comments, blanks and spaces around ignored).
pub fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
}

/// The decision from the switch file's and the attempts file's contents (`None`: absent).
pub fn choose(switch: Option<&str>, attempts: Option<&str>, max_attempts: u32) -> Choice {
    if switch.and_then(|t| value(t, "recorder")) != Some("recorderd") {
        return Choice::Stock(None);
    }
    // A count that does not parse is treated as used up: cardv is the safe side.
    let n = attempts.map_or(Some(0), |t| t.trim().parse::<u32>().ok());
    match n {
        Some(n) if n < max_attempts => Choice::Recorderd(n + 1),
        Some(n) => Choice::Stock(Some(format!(
            "recorderd did not settle in {n} boots in a row"
        ))),
        None => Choice::Stock(Some("the attempts count is unreadable".into())),
    }
}

/// While recorderd runs: clears the attempts file once the service records or has settled, and
/// counts this boot again if it exits on its own before it settled.
#[derive(Debug)]
pub struct Watch {
    pub attempts: PathBuf,
    pub service: String,
    /// The service's `stable_s`, in ms.
    pub stable_ms: u64,
    /// The service's "recording" file ([`Switch::ready`]).
    pub ready: Option<PathBuf>,
    /// This boot's attempt number, as written to `attempts` at start.
    pub attempt: u32,
    /// The service has been seen running.
    seen: bool,
    /// `attempts` was removed this boot.
    cleared: bool,
}

/// How often the watch looks for the ready file while it waits for it (ms).
const READY_POLL_MS: u64 = 1000;

/// Picks the services file for this boot (see the module docs) and logs why. On recorderd,
/// the attempt is counted before this returns.
pub fn select(primary: Config) -> (Config, Option<Watch>) {
    let Some(sw) = primary.supervisor.recorder.clone() else {
        return (primary, None);
    };
    let read = |p: &Path| std::fs::read_to_string(p).ok();
    let switch = read(&sw.file);
    let attempt = match choose(
        switch.as_deref(),
        read(&sw.attempts).as_deref(),
        sw.max_attempts,
    ) {
        Choice::Stock(None) => return (primary, None),
        Choice::Stock(Some(why)) => {
            eprintln!(
                "dtt-supervisor: recorder switch: {why}; cardv records (remove {} to try recorderd again)",
                sw.attempts.display()
            );
            return (primary, None);
        }
        Choice::Recorderd(n) => n,
    };
    let alt = match Config::load(&sw.config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dtt-supervisor: recorder switch: {e}; cardv records");
            return (primary, None);
        }
    };
    let Some(spec) = alt.services.iter().find(|s| s.name == sw.service) else {
        eprintln!(
            "dtt-supervisor: recorder switch: {} has no service {}; cardv records",
            sw.config.display(),
            sw.service
        );
        return (primary, None);
    };
    let stable_ms = spec.stable_s * 1000;
    if let Err(e) = write_synced(&sw.attempts, &format!("{attempt}\n")) {
        // Without the count a crash loop would never end: stay on cardv.
        eprintln!(
            "dtt-supervisor: recorder switch: cannot write {}: {e}; cardv records",
            sw.attempts.display()
        );
        return (primary, None);
    }
    eprintln!(
        "dtt-supervisor: recorder switch: recorderd ({}), attempt {attempt} of {}",
        sw.config.display(),
        sw.max_attempts
    );
    let watch = Watch::new(sw.attempts, sw.service, stable_ms, sw.ready, attempt);
    (alt, Some(watch))
}

/// Writes `text` to `path` through a temporary file, synced before and after the rename, so a
/// power cut leaves the old count or the new one.
fn write_synced(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    if let Some(d) = path.parent() {
        std::fs::File::open(d)?.sync_all()?;
    }
    Ok(())
}

impl Watch {
    pub fn new(
        attempts: PathBuf,
        service: String,
        stable_ms: u64,
        ready: Option<PathBuf>,
        attempt: u32,
    ) -> Watch {
        Watch {
            attempts,
            service,
            stable_ms,
            ready,
            attempt,
            seen: false,
            cleared: false,
        }
    }

    /// Call after every tick with how long the service has been running (`None`: not running)
    /// and whether the supervisor is shutting down. Removes the attempts file once the service
    /// records (ready file) or has run `stable_ms`; writes this boot's count back if the service
    /// exits before `stable_ms` other than by a shutdown. Returns true when the watch is over.
    /// `wake` is lowered to when it next needs a look.
    pub fn check(
        &mut self,
        running_for: Option<u64>,
        shutting_down: bool,
        now: u64,
        wake: &mut u64,
    ) -> bool {
        match running_for {
            Some(ms) => {
                self.seen = true;
                if ms >= self.stable_ms {
                    if !self.cleared {
                        self.clear("settled");
                    }
                    return true;
                }
                if !self.cleared {
                    if self.ready.as_deref().is_some_and(Path::exists) {
                        self.clear("records");
                    } else if self.ready.is_some() {
                        *wake = (*wake).min(now + READY_POLL_MS);
                    }
                }
                *wake = (*wake).min(now + (self.stable_ms - ms));
                false
            }
            None if self.seen && !shutting_down => {
                // Exited on its own before it settled (its service reboots the camera). The count
                // this boot wrote is still there unless it recorded first: then write it back.
                if self.cleared {
                    match write_synced(&self.attempts, &format!("{}\n", self.attempt)) {
                        Ok(()) => eprintln!(
                            "dtt-supervisor: recorder switch: {} exited before it settled, attempt {} counts",
                            self.service, self.attempt
                        ),
                        Err(e) => eprintln!(
                            "dtt-supervisor: recorder switch: cannot write {}: {e}",
                            self.attempts.display()
                        ),
                    }
                }
                true
            }
            None => shutting_down,
        }
    }

    fn clear(&mut self, why: &str) {
        self.cleared = true;
        match std::fs::remove_file(&self.attempts) {
            Ok(()) => eprintln!(
                "dtt-supervisor: recorder switch: {} {why}, attempts cleared",
                self.service
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!(
                "dtt-supervisor: recorder switch: cannot remove {}: {e}",
                self.attempts.display()
            ),
        }
        // The removal must survive a power cut right after it.
        if let Some(d) = self.attempts.parent()
            && let Ok(f) = std::fs::File::open(d)
        {
            let _ = f.sync_all();
        }
    }
}
