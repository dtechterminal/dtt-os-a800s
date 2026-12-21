//! The panel's video path, apart from the MI calls that build it (CAMERA-ISSUES R18).
//!
//! The chain (`hal::sigmastar::display`): front VPE port 1 → DIVP 12 (the preview) → VDISP →
//! DIVP 15 → DIVP 14 → DISP. VDISP makes an output frame only once its enabled input has
//! delivered one, so the chain must never be left without a source: when `video off` unbound
//! and destroyed the preview (car test boot 139), VDISP's output task stayed unfinished
//! (`vdisp0_P0_ASYN mod[14] … output not finished`), nothing reached DISP and the panel stopped
//! changing, the shell's frame buffer included, while recording went on.
//!
//! So [`PanelVideo`] builds the whole chain once, preview included (as cardv's `disp start`
//! does), and keeps it fed for as long as the display runs. A layout change, `off` included,
//! makes no MI call at all: the shell draws opaque views over the picture when it asks for
//! `off`, so the picture may keep flowing under them. The only binding that ever changes while
//! the display runs is VPE port 1 → DIVP 12: around a front restart (a fault path, where VPE is
//! destroyed and made again), and for `sleep`.
//!
//! `sleep` is the shell's `off` with the panel blanked: nobody sees the picture or the frame
//! buffer, yet a full-rate chain costs the display modules about 8 % of a core (DIVP, VDISP,
//! DISP and VPE's preview port; camera, 21 Dec 2026). So `sleep` binds VPE port 1 → DIVP 12
//! again at a few frames a second ([`PanelChain::pace`]): one unbind and one bind, the preview,
//! VDISP's source and every other bind stay, so VDISP keeps getting frames (well inside MI's
//! 5 s watchdog). Any other layout, `off` included (the menus need the frame buffer at the full
//! rate), binds it back at the full rate before it answers. A pace call that fails builds the
//! preview again at the full rate, so VDISP is never left without a source.
//!
//! The rear full screen (`video rear`, opt-in: `run --display-rear`) follows the same rule. The
//! rear preview, rear DIVP 1 → DIVP 13 → VDISP input channel 16 (cardv's picture-in-picture
//! channel, the overlay VDISP draws over channel 0), is built once and stays bound. Channel 16
//! covers the whole canvas; showing the rear enables it and leaving the rear disables it
//! (`MI_VDISP_EnableInputChannel` / `DisableInputChannel` on channel 16 only). Channel 0 is never
//! touched, so the front keeps feeding VDISP whatever shows, and switching front ↔ rear makes
//! no bind or unbind call. A rear restart (a fault path) hides the rear, unfeeds DIVP 13 around
//! it and feeds it again. A failed rear call hides the rear and leaves it failed (`video rear`
//! refused) until a rear restart builds it again. A stall hides the rear at the next `video`
//! request (the shell asks again at each supervisor poll, every 3 s) and refuses every picture
//! while it lasts, so the shell goes back to the front and then opaque.
//!
//! [`StallWatch`] turns MI's own watchdog reports in the kernel log (`output not finished`,
//! `no wakeup event`) about the display modules into a status entry and one log line per stall.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;

use super::{VideoLayout, VideoOut};

/// MI module ids of the display chain (`mod[N]` in MI's messages; `hal::sigmastar::types`).
const MOD_DIVP: u32 = 12;
const MOD_VDISP: u32 = 14;
const MOD_DISP: u32 = 15;
/// The display's DIVP channels (the preview, the rear preview, the panel crop, the rotation);
/// the rear camera's DIVP (channel 1) records and is not the display's.
const DISPLAY_DIVPS: [u32; 4] = [12, 13, 14, 15];

/// A stall report keeps the display "stalled" this long (MI repeats it about every 5 s while
/// a task is stuck, though not always: bench boot 98 logged one report in a 35 s stall).
pub const ACTIVE_MS: u64 = 30_000;
/// Reports further apart than this belong to separate stalls.
pub const EPISODE_GAP_MS: u64 = 60_000;
/// Reports this soon after a front restart are the restart's (VDISP has no source while VPE is
/// rebuilt), not a fault.
pub const RESTART_GRACE_MS: u64 = 15_000;

/// One MI watchdog report about a display module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// `vdisp`, `disp` or `divp`.
    pub module: &'static str,
    /// How long the task has been stuck, when MI says (`output not finished more than N ms`).
    pub stuck_ms: Option<u64>,
}

/// The number right after `key` in `s` (`mod[14]` → 14 for key `mod[`).
fn number_after(s: &str, key: &str) -> Option<u64> {
    let rest = &s[s.find(key)? + key.len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Reads one kernel log line: a stall report about the display chain, or `None`.
///
/// - `_MI_SYS_Try_DequeueOutputTaskNoLock: [thread:vdisp0_P0_ASYN] mod[14] dev[0] pass[0]
///   chn[0] output not finished more than 45600ms`
/// - `mi_sys_internal_main_worker_thread: [vdisp0_P0_MAIN]ROOT mod14 pass0 … no wakeup event
///   for more than 5 seconds!`
pub fn parse(line: &str) -> Option<Report> {
    // Our own log line quotes MI's (and service output can reach the kernel log).
    if line.contains("recorderd") {
        return None;
    }
    let (module, chn, stuck_ms) = if line.contains("output not finished") {
        (
            number_after(line, "mod[")?,
            number_after(line, "chn["),
            number_after(line, "more than "),
        )
    } else if line.contains("no wakeup event") {
        (number_after(line, "ROOT mod")?, None, None)
    } else {
        return None;
    };
    let module = match u32::try_from(module).ok()? {
        MOD_VDISP => "vdisp",
        MOD_DISP => "disp",
        MOD_DIVP if chn.is_some_and(|c| DISPLAY_DIVPS.iter().any(|&d| u64::from(d) == c)) => "divp",
        _ => return None,
    };
    Some(Report { module, stuck_ms })
}

/// One stall: consecutive reports.
#[derive(Debug, Clone)]
struct Episode {
    module: &'static str,
    /// When the stuck task started (now minus MI's count, or the first report).
    since_ms: u64,
    last_ms: u64,
    stuck_ms: u64,
    reports: u32,
    line: String,
}

/// The last stall, as `status` shows it (`display.out.stall`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StallInfo {
    /// A report came within [`ACTIVE_MS`]: the picture is most likely frozen now.
    pub active: bool,
    /// `vdisp`, `disp` or `divp`.
    pub module: &'static str,
    /// Longest stuck time MI reported, ms.
    pub stuck_ms: u64,
    /// Seconds since the stuck task started.
    pub since_s_ago: u64,
    /// Seconds since the last report.
    pub last_report_s_ago: u64,
    /// Reports in this stall.
    pub reports: u32,
    /// The last report, as MI wrote it.
    pub line: String,
}

/// Stall reports, turned into one log line per stall and a status entry.
#[derive(Debug, Default)]
pub struct StallWatch {
    /// Reports are a front restart's until then.
    quiet_until_ms: u64,
    /// A front restart is under way.
    quiet: bool,
    episode: Option<Episode>,
    /// Stalls since the display started.
    stalls: u32,
    /// Reports ignored during front restarts.
    ignored: u32,
}

impl StallWatch {
    /// A front restart starts (`true`) or has ended (`false`).
    pub fn restarting(&mut self, on: bool, now_ms: u64) {
        self.quiet = on;
        if !on {
            self.quiet_until_ms = now_ms + RESTART_GRACE_MS;
        }
    }

    /// Feeds one kernel log line. Returns the line to log when a new stall starts.
    pub fn line(&mut self, now_ms: u64, line: &str) -> Option<String> {
        let r = parse(line)?;
        if self.quiet || now_ms < self.quiet_until_ms {
            self.ignored += 1;
            return None;
        }
        let stuck = r.stuck_ms.unwrap_or(0);
        let since = now_ms.saturating_sub(stuck);
        let line = line.trim().to_owned();
        if let Some(e) = &mut self.episode {
            let same = now_ms.saturating_sub(e.last_ms) <= EPISODE_GAP_MS
                // MI's count went down: the old task finished and a new one is stuck.
                && !(r.module == e.module && r.stuck_ms.is_some_and(|ms| ms < e.stuck_ms));
            if same {
                e.last_ms = now_ms;
                e.stuck_ms = e.stuck_ms.max(stuck);
                e.since_ms = e.since_ms.min(since);
                e.reports += 1;
                e.line = line;
                return None;
            }
        }
        self.stalls += 1;
        let msg = format!(
            "display stalled: {} output not finished{} (MI: {line}); the panel may be frozen, \
             recording goes on",
            r.module,
            r.stuck_ms
                .map(|ms| format!(" for {:.1} s", ms as f64 / 1000.0))
                .unwrap_or_default(),
        );
        self.episode = Some(Episode {
            module: r.module,
            since_ms: since,
            last_ms: now_ms,
            stuck_ms: stuck,
            reports: 1,
            line,
        });
        Some(msg)
    }

    /// Whether a stall is going on now.
    pub fn active(&self, now_ms: u64) -> bool {
        self.episode
            .as_ref()
            .is_some_and(|e| now_ms.saturating_sub(e.last_ms) <= ACTIVE_MS)
    }

    /// The last stall, if there was one.
    pub fn last(&self, now_ms: u64) -> Option<StallInfo> {
        self.episode.as_ref().map(|e| StallInfo {
            active: self.active(now_ms),
            module: e.module,
            stuck_ms: e.stuck_ms,
            since_s_ago: now_ms.saturating_sub(e.since_ms) / 1000,
            last_report_s_ago: now_ms.saturating_sub(e.last_ms) / 1000,
            reports: e.reports,
            line: e.line.clone(),
        })
    }

    /// Stalls since the display started.
    pub fn stalls(&self) -> u32 {
        self.stalls
    }

    /// Reports ignored during front restarts.
    pub fn ignored(&self) -> u32 {
        self.ignored
    }
}

/// The MI side of the chain ([`PanelVideo`] decides when; the backend does the calls).
pub trait PanelChain: Send {
    /// DISP on, VDISP canvas, DIVP 15 and 14, their binds (cardv's `disp start`).
    fn start_base(&mut self) -> io::Result<()>;
    /// The preview: DIVP 12 made, VPE port 1 → DIVP 12 → VDISP bound.
    fn start_preview(&mut self) -> io::Result<()>;
    /// VPE port 1 → DIVP 12 bound (`true`, at the full rate) or unbound (`false`), around a
    /// front restart.
    fn feed(&mut self, on: bool) -> io::Result<()>;
    /// VPE port 1 → DIVP 12 bound again at a few frames a second (`slow`, the panel is off) or
    /// at the full rate: unbind, then bind. An error may leave the preview unbound.
    fn pace(&mut self, slow: bool) -> io::Result<()>;
    /// Unbinds and destroys the preview (errors ignored).
    fn stop_preview(&mut self);
    /// Tears the base down in reverse (errors ignored).
    fn stop_base(&mut self);
    /// The rear preview: DIVP 13 made, rear DIVP 1 → DIVP 13 → VDISP input channel 16 bound,
    /// channel 16's attributes set (the whole canvas). Channel 16 stays disabled (hidden).
    fn start_rear(&mut self) -> io::Result<()>;
    /// VDISP input channel 16 enabled (`true`, the rear covers the front) or disabled.
    fn rear_visible(&mut self, on: bool) -> io::Result<()>;
    /// Rear DIVP 1 → DIVP 13 bound (`true`) or unbound (`false`), around a rear restart.
    fn rear_feed(&mut self, on: bool) -> io::Result<()>;
    /// Unbinds and destroys the rear preview, channel 16 disabled (errors ignored).
    fn stop_rear(&mut self);
}

/// Where the rear preview stands (`display.out.rear` in `status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RearPreview {
    /// Not asked for (`run` without `--display-rear`): `video rear` answers `unsupported`.
    Off,
    /// Asked for, not built yet (the rear camera is not running).
    Waiting,
    /// Built and fed; `shown` while VDISP channel 16 is enabled.
    Ready {
        /// Channel 16 enabled: the rear covers the front.
        shown: bool,
    },
    /// Unfed while the rear pipeline restarts.
    Suspended,
    /// A rear call failed: hidden until a rear restart builds it again.
    Failed(String),
}

impl RearPreview {
    fn name(&self) -> &'static str {
        match self {
            RearPreview::Off => "off",
            RearPreview::Waiting => "waiting",
            RearPreview::Ready { shown: true } => "shown",
            RearPreview::Ready { shown: false } => "ready",
            RearPreview::Suspended => "suspended",
            RearPreview::Failed(_) => "failed",
        }
    }
}

/// Where the preview stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    /// Bound and fed.
    Running,
    /// Unfed while the front pipeline restarts.
    Suspended,
    /// Could not be built or fed again.
    Failed(String),
}

/// What `status` reports about the panel's video path (`display.out`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DisplayHealth {
    /// The chain runs (DISP, VDISP and the panel DIVPs bound).
    pub running: bool,
    /// The preview: `running`, `suspended` (front restart) or `failed`.
    pub preview: &'static str,
    /// Why the preview failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_error: Option<String>,
    /// The last stall MI reported, if any ([`StallWatch`]).
    pub stall: Option<StallInfo>,
    /// Stalls since the display started.
    pub stalls: u32,
    /// Stall reports ignored because a front restart was under way.
    pub restart_reports: u32,
    /// The rear preview: `off` (not asked for), `waiting`, `ready`, `shown`, `suspended`,
    /// `failed`.
    pub rear: &'static str,
    /// Why the rear preview failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rear_error: Option<String>,
    /// Rear show/hide calls made since the display started (each one VDISP channel 16 call).
    pub rear_switches: u32,
    /// The panel is off (`sleep`) and the preview is fed at a few frames a second.
    pub slow: bool,
    /// Times the preview was slowed down since the display started.
    pub sleeps: u32,
}

/// The panel's video path: built once, kept fed; layouts are bookkeeping (module docs).
pub struct PanelVideo<C: PanelChain> {
    chain: C,
    up: bool,
    preview: Preview,
    rear: RearPreview,
    rear_switches: u32,
    layout: VideoLayout,
    /// The preview is fed at a few frames a second (`sleep`).
    slow: bool,
    sleeps: u32,
    watch: Arc<Mutex<StallWatch>>,
    t0: Instant,
}

impl<C: PanelChain> PanelVideo<C> {
    /// Builds the chain and the preview. A base failure undoes the base and fails; a preview
    /// failure is reported ([`DisplayHealth::preview`]) and the base stays, since without DISP
    /// the panel shows the power-on logo instead of the shell (CAMERA-ISSUES U18).
    pub fn start(mut chain: C) -> io::Result<Self> {
        if let Err(e) = chain.start_base() {
            chain.stop_base();
            return Err(e);
        }
        let preview = match chain.start_preview() {
            Ok(()) => Preview::Running,
            Err(e) => {
                chain.stop_preview();
                eprintln!("recorderd: display: front preview: {e}");
                Preview::Failed(e.to_string())
            }
        };
        Ok(Self {
            chain,
            up: true,
            preview,
            rear: RearPreview::Off,
            rear_switches: 0,
            layout: VideoLayout::Off,
            slow: false,
            sleeps: 0,
            watch: Arc::new(Mutex::new(StallWatch::default())),
            t0: Instant::now(),
        })
    }

    /// The stall watch, for the kernel-log reader ([`PanelVideo::now_ms`] is its clock).
    pub fn watch(&self) -> Arc<Mutex<StallWatch>> {
        self.watch.clone()
    }

    /// Milliseconds since the display started: the stall watch's clock.
    pub fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    /// The start instant of [`PanelVideo::now_ms`].
    pub fn epoch(&self) -> Instant {
        self.t0
    }

    /// The layout asked for last.
    pub fn layout(&self) -> VideoLayout {
        self.layout
    }

    /// The rear preview is wanted (`run --display-rear`): built now if the rear camera runs
    /// (`rear_running`), else at the rear's next successful restart ([`Self::resume_rear`]).
    pub fn enable_rear(&mut self, rear_running: bool) {
        if !self.up || self.rear != RearPreview::Off {
            return;
        }
        self.rear = RearPreview::Waiting;
        if rear_running {
            self.build_rear();
        }
    }

    fn build_rear(&mut self) {
        self.rear = match self.chain.start_rear() {
            Ok(()) => {
                eprintln!("recorderd: display: rear preview bound (DIVP 13 → VDISP channel 16)");
                RearPreview::Ready { shown: false }
            }
            Err(e) => {
                eprintln!("recorderd: display: rear preview: {e}");
                self.chain.stop_rear();
                RearPreview::Failed(e.to_string())
            }
        };
    }

    /// Shows or hides the rear (VDISP channel 16) if that changes anything. A failed call
    /// leaves the rear failed and tries to hide it, so the front shows.
    fn set_rear_shown(&mut self, on: bool) -> io::Result<()> {
        if self.rear != (RearPreview::Ready { shown: !on }) {
            return Ok(());
        }
        self.rear_switches += 1;
        match self.chain.rear_visible(on) {
            Ok(()) => {
                self.rear = RearPreview::Ready { shown: on };
                Ok(())
            }
            Err(e) => {
                eprintln!(
                    "recorderd: display: rear {}: {e}; the front shows",
                    if on { "show" } else { "hide" }
                );
                let _ = self.chain.rear_visible(false);
                self.rear = RearPreview::Failed(e.to_string());
                Err(e)
            }
        }
    }

    /// Shows `layout`. The front layouts and `off` make no MI call: the picture keeps flowing
    /// whatever the layout (module docs). `sleep` slows the preview down and any other layout
    /// brings the full rate back (one unbind and one bind each, only when it changes; never
    /// while the preview is down, nor slowed during a stall). `rear` enables VDISP channel 16
    /// and a front layout disables it again (one call each, only when it changes; never a
    /// bind); `off` and `sleep` leave it as it is. The inset layouts show the front alone (the
    /// inset is not built). `rear` answers `unsupported` unless the rear preview was asked for
    /// ([`Self::enable_rear`]). A layout with a picture answers an error while the preview is
    /// down or a stall is going on, so the shell draws opaque views; a stall also hides the
    /// rear.
    pub fn show(&mut self, layout: VideoLayout) -> io::Result<()> {
        if !self.up {
            return Err(io::Error::other("display not running"));
        }
        let now = self.now_ms();
        let stalled = {
            let w = self.watch.lock().expect("stall watch");
            w.active(now)
                .then(|| w.last(now).map(|s| s.module).unwrap_or("display"))
        };
        // First, so even a refused layout leaves the panel's picture at the full rate.
        self.set_slow(layout == VideoLayout::Sleep && stalled.is_none());
        if layout == VideoLayout::Rear {
            match &self.rear {
                RearPreview::Off => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "rear preview not enabled (run --display-rear); the front keeps showing",
                    ));
                }
                RearPreview::Waiting | RearPreview::Suspended => {
                    return Err(io::Error::other(
                        "rear preview not running (rear camera down); the front keeps showing",
                    ));
                }
                RearPreview::Failed(e) => {
                    return Err(io::Error::other(format!(
                        "rear preview failed: {e}; the front keeps showing"
                    )));
                }
                RearPreview::Ready { .. } => {}
            }
        }
        if let Some(what) = stalled {
            // A stall is no time to show the rear: back to the front, and the shell goes opaque.
            if self.rear == (RearPreview::Ready { shown: true }) {
                let _ = self.set_rear_shown(false);
            }
            // Not shown again by a rear restart: the shell asks for it again if it wants it.
            if self.layout == VideoLayout::Rear {
                self.layout = VideoLayout::Front;
            }
            if layout.picture() {
                if layout != VideoLayout::Rear {
                    self.layout = layout;
                }
                return Err(io::Error::other(format!(
                    "display stalled ({what} output not finished)"
                )));
            }
        }
        match layout {
            VideoLayout::Off | VideoLayout::Sleep => {}
            VideoLayout::Rear => self.set_rear_shown(true)?,
            _ => self.set_rear_shown(false)?,
        }
        self.layout = layout;
        if !layout.picture() || layout == VideoLayout::Rear {
            return Ok(());
        }
        if let Preview::Failed(e) = &self.preview {
            return Err(io::Error::other(format!("front preview not running: {e}")));
        }
        Ok(())
    }

    /// Feeds the preview slowly (`slow`) or at the full rate, if that changes anything and the
    /// preview runs. A failed call builds the preview again at the full rate (module docs).
    fn set_slow(&mut self, slow: bool) {
        if slow == self.slow || self.preview != Preview::Running {
            return;
        }
        match self.chain.pace(slow) {
            Ok(()) => {
                self.slow = slow;
                if slow {
                    self.sleeps += 1;
                }
            }
            Err(e) => {
                eprintln!(
                    "recorderd: display: preview {}: {e}; built again at the full rate",
                    if slow {
                        "slowed down"
                    } else {
                        "back to the full rate"
                    }
                );
                self.slow = false;
                self.chain.stop_preview();
                self.preview = match self.chain.start_preview() {
                    Ok(()) => Preview::Running,
                    Err(e) => {
                        eprintln!("recorderd: display: front preview: {e}");
                        self.chain.stop_preview();
                        Preview::Failed(e.to_string())
                    }
                };
            }
        }
    }

    /// Before the rear pipeline stops (a rear restart): the rear is hidden and DIVP 13 lets go
    /// of the rear DIVP, so the rear's channels can be destroyed.
    pub fn suspend_rear(&mut self) {
        if let RearPreview::Ready { shown } = self.rear {
            if shown && let Err(e) = self.chain.rear_visible(false) {
                eprintln!("recorderd: display: hiding the rear: {e}");
            }
            if let Err(e) = self.chain.rear_feed(false) {
                eprintln!("recorderd: display: unbinding the rear preview: {e}");
            }
            self.rear = RearPreview::Suspended;
        }
    }

    /// After a rear restart: `ok` when the rear runs again. The preview is fed again (or built,
    /// if it was waiting or had failed), and shown again if the layout is `rear`.
    pub fn resume_rear(&mut self, ok: bool) {
        if !self.up || self.rear == RearPreview::Off {
            return;
        }
        if !ok {
            // Still unfed; a later restart tries again.
            if matches!(self.rear, RearPreview::Ready { .. }) {
                self.rear = RearPreview::Suspended;
            }
            return;
        }
        match &self.rear {
            RearPreview::Suspended => {
                self.rear = match self.chain.rear_feed(true) {
                    Ok(()) => RearPreview::Ready { shown: false },
                    Err(e) => {
                        eprintln!("recorderd: display: rear preview after a restart: {e}");
                        self.chain.stop_rear();
                        RearPreview::Failed(e.to_string())
                    }
                };
            }
            RearPreview::Waiting | RearPreview::Failed(_) => {
                self.chain.stop_rear();
                self.build_rear();
            }
            RearPreview::Ready { .. } | RearPreview::Off => {}
        }
        if self.layout == VideoLayout::Rear && self.set_rear_shown(true).is_err() {
            self.layout = VideoLayout::Front;
        }
    }

    /// Before the front pipeline stops (a front restart): the preview lets go of VPE port 1.
    pub fn suspend_front(&mut self) {
        let now = self.now_ms();
        self.watch
            .lock()
            .expect("stall watch")
            .restarting(true, now);
        if self.preview == Preview::Running {
            if let Err(e) = self.chain.feed(false) {
                eprintln!("recorderd: display: unbinding the preview: {e}");
            }
            self.preview = Preview::Suspended;
        }
    }

    /// After the front pipeline runs again: the preview is fed again (or built again, if it
    /// had failed), at the full rate, then slowed down again if the panel is still off.
    pub fn resume_front(&mut self) {
        self.slow = false;
        let r = match &self.preview {
            Preview::Running => Ok(()),
            Preview::Suspended => self.chain.feed(true),
            Preview::Failed(_) => {
                self.chain.stop_preview();
                self.chain.start_preview()
            }
        };
        self.preview = match r {
            Ok(()) => Preview::Running,
            Err(e) => {
                eprintln!("recorderd: display: front preview after a restart: {e}");
                self.chain.stop_preview();
                Preview::Failed(e.to_string())
            }
        };
        let now = self.now_ms();
        self.watch
            .lock()
            .expect("stall watch")
            .restarting(false, now);
        if self.layout == VideoLayout::Sleep {
            self.set_slow(true);
        }
    }

    /// Tears everything down (process exit); the panel goes back to its logo layer.
    pub fn stop(&mut self) {
        if !std::mem::take(&mut self.up) {
            return;
        }
        if self.rear != RearPreview::Off {
            self.chain.stop_rear();
        }
        self.chain.stop_preview();
        self.chain.stop_base();
    }

    /// For `status`.
    pub fn health(&self) -> DisplayHealth {
        let now = self.now_ms();
        let w = self.watch.lock().expect("stall watch");
        let (preview, preview_error) = match &self.preview {
            Preview::Running => ("running", None),
            Preview::Suspended => ("suspended", None),
            Preview::Failed(e) => ("failed", Some(e.clone())),
        };
        DisplayHealth {
            running: self.up,
            preview,
            preview_error,
            stall: w.last(now),
            stalls: w.stalls(),
            restart_reports: w.ignored(),
            rear: self.rear.name(),
            rear_error: match &self.rear {
                RearPreview::Failed(e) => Some(e.clone()),
                _ => None,
            },
            rear_switches: self.rear_switches,
            slow: self.slow,
            sleeps: self.sleeps,
        }
    }
}

/// The engine's view of a shared [`PanelVideo`] (the backend's front restarts share it).
pub struct PanelOut<C: PanelChain>(pub Arc<Mutex<PanelVideo<C>>>);

impl<C: PanelChain> VideoOut for PanelOut<C> {
    fn show(&mut self, layout: VideoLayout) -> io::Result<()> {
        self.0.lock().expect("display").show(layout)
    }

    fn health(&self) -> Option<DisplayHealth> {
        Some(self.0.lock().expect("display").health())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Boot 139's lines (car test, 20 Dec), as the kernel log has them.
    const NOT_FINISHED: &str = "\x1b[1;33m[MI WRN ]: _MI_SYS_Try_DequeueOutputTaskNoLock[10537]:  \
        [thread:vdisp0_P0_ASYN] mod[14] dev[0] pass[0] chn[0] output not finished more than 45600ms";
    const NO_WAKEUP: &str = "[MI WRN ]: mi_sys_internal_main_worker_thread[10255]: \
        [vdisp0_P0_MAIN]ROOT mod14 pass0 s64CurTimeInNS[335870157206] \
        s64TimeToSleepInNS[100000000] no wakeup event for more than 5 seconds!";
    const FENCE: &str =
        "[MI WRN ]: _MI_SYS_Debug_DumpOutputTaskFence[10315]: [2:c31c4240   (null)] fence65535";

    fn not_finished(module: u32, chn: u32, ms: u64) -> String {
        format!(
            "[MI WRN ]: _MI_SYS_Try_DequeueOutputTaskNoLock[10537]:  [thread:x] mod[{module}] \
             dev[0] pass[0] chn[{chn}] output not finished more than {ms}ms"
        )
    }

    #[test]
    fn reads_mis_stall_reports_about_the_display_only() {
        assert_eq!(
            parse(NOT_FINISHED),
            Some(Report {
                module: "vdisp",
                stuck_ms: Some(45_600)
            })
        );
        assert_eq!(
            parse(NO_WAKEUP),
            Some(Report {
                module: "vdisp",
                stuck_ms: None
            })
        );
        assert_eq!(parse(&not_finished(15, 0, 6000)).unwrap().module, "disp");
        assert_eq!(parse(&not_finished(12, 14, 6000)).unwrap().module, "divp");
        // The rear camera's DIVP and the encoders are recording, not the display.
        assert_eq!(parse(&not_finished(12, 1, 6000)), None);
        assert_eq!(parse(&not_finished(2, 0, 6000)), None);
        assert_eq!(parse(FENCE), None);
        assert_eq!(parse("Completion err!"), None);
        // recorderd's own log line quotes MI's.
        assert_eq!(
            parse(&format!(
                "recorderd: display stalled: vdisp (MI: {NOT_FINISHED})"
            )),
            None
        );
    }

    #[test]
    fn one_log_line_per_stall_and_status_while_it_lasts() {
        let mut w = StallWatch::default();
        assert!(!w.active(0) && w.last(0).is_none());
        let t = 309_300;
        let msg = w.line(t, NOT_FINISHED).expect("logged once");
        assert!(msg.contains("vdisp") && msg.contains("45.6 s"), "{msg}");
        // MI repeats itself every ~5 s: no more log lines.
        for i in 1..30u64 {
            let ms = 45_600 + i * 5_060;
            assert_eq!(w.line(t + i * 5_060, &not_finished(14, 0, ms)), None);
            assert_eq!(w.line(t + i * 5_060 + 10, NO_WAKEUP), None);
        }
        let now = t + 29 * 5_060 + 1_000;
        assert!(w.active(now));
        let s = w.last(now).unwrap();
        assert_eq!(
            (s.module, s.stuck_ms, s.reports),
            ("vdisp", 45_600 + 29 * 5_060, 59)
        );
        assert_eq!(s.since_s_ago, (now - (t - 45_600)) / 1000);
        assert_eq!(w.stalls(), 1);
        // Reports stop: no longer active, the last stall stays in status.
        assert!(!w.active(now + ACTIVE_MS + 1));
        assert!(!w.last(now + ACTIVE_MS + 1).unwrap().active);
        // A new stall later is logged again.
        assert!(w.line(now + EPISODE_GAP_MS + 1, NOT_FINISHED).is_some());
        assert_eq!(w.stalls(), 2);
    }

    #[test]
    fn a_count_that_starts_again_is_a_new_stall() {
        let mut w = StallWatch::default();
        assert!(w.line(10_000, &not_finished(14, 0, 20_000)).is_some());
        assert!(w.line(15_000, &not_finished(14, 0, 25_000)).is_none());
        assert!(w.line(20_000, &not_finished(14, 0, 5_000)).is_some());
        assert_eq!(w.stalls(), 2);
    }

    #[test]
    fn reports_during_a_front_restart_are_not_stalls() {
        let mut w = StallWatch::default();
        w.restarting(true, 1_000);
        assert_eq!(w.line(7_000, &not_finished(14, 0, 5_000)), None);
        w.restarting(false, 8_000);
        assert_eq!(w.line(12_000, &not_finished(14, 0, 9_000)), None);
        assert!(!w.active(12_000));
        assert_eq!(w.ignored(), 2);
        assert!(w.line(8_000 + RESTART_GRACE_MS + 1, NOT_FINISHED).is_some());
    }

    /// Records the MI-level calls.
    #[derive(Default, Clone)]
    struct Fake {
        calls: Arc<Mutex<Vec<&'static str>>>,
        fail_preview: bool,
        fail_feed: bool,
        fail_pace: bool,
        fail_rear: bool,
        fail_visible: bool,
    }

    impl Fake {
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
        fn log(&self, c: &'static str) {
            self.calls.lock().unwrap().push(c);
        }
    }

    impl PanelChain for Fake {
        fn start_base(&mut self) -> io::Result<()> {
            self.log("start_base");
            Ok(())
        }
        fn start_preview(&mut self) -> io::Result<()> {
            self.log("start_preview");
            if self.fail_preview {
                Err(io::Error::other("DIVP 12 failed"))
            } else {
                Ok(())
            }
        }
        fn feed(&mut self, on: bool) -> io::Result<()> {
            self.log(if on { "feed on" } else { "feed off" });
            if on && self.fail_feed {
                Err(io::Error::other("bind failed"))
            } else {
                Ok(())
            }
        }
        fn pace(&mut self, slow: bool) -> io::Result<()> {
            self.log(if slow { "pace slow" } else { "pace full" });
            if self.fail_pace {
                Err(io::Error::other("bind failed"))
            } else {
                Ok(())
            }
        }
        fn stop_preview(&mut self) {
            self.log("stop_preview");
        }
        fn stop_base(&mut self) {
            self.log("stop_base");
        }
        fn start_rear(&mut self) -> io::Result<()> {
            self.log("start_rear");
            if self.fail_rear {
                Err(io::Error::other("DIVP 13 failed"))
            } else {
                Ok(())
            }
        }
        fn rear_visible(&mut self, on: bool) -> io::Result<()> {
            self.log(if on { "rear show" } else { "rear hide" });
            if on && self.fail_visible {
                Err(io::Error::other("enable channel 16 failed"))
            } else {
                Ok(())
            }
        }
        fn rear_feed(&mut self, on: bool) -> io::Result<()> {
            self.log(if on { "rear feed on" } else { "rear feed off" });
            Ok(())
        }
        fn stop_rear(&mut self) {
            self.log("stop_rear");
        }
    }

    /// Calls that bind, unbind, create or destroy anything.
    fn chain_calls(calls: &[&str]) -> usize {
        calls
            .iter()
            .filter(|c| !matches!(**c, "rear show" | "rear hide"))
            .count()
    }

    fn with_rear() -> (Fake, PanelVideo<Fake>) {
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.enable_rear(true);
        assert_eq!(fake.calls(), ["start_base", "start_preview", "start_rear"]);
        assert_eq!(p.health().rear, "ready");
        (fake, p)
    }

    /// The rear full screen: 1000 scrambled layout changes and menu toggles, and 50 front ↔
    /// rear toggles, make no bind, unbind, create or destroy call; only VDISP channel 16 is
    /// enabled for `rear` and disabled for a front layout, once per change; `off` keeps it.
    #[test]
    fn the_rear_switches_only_the_overlay_channel() {
        let (fake, mut p) = with_rear();
        let mut x = 12_345u32;
        for _ in 0..1000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let l = ALL[(x >> 16) as usize % ALL.len()];
            p.show(l).unwrap();
            p.show(VideoLayout::Off).unwrap();
            assert_eq!(p.health().rear == "shown", l == VideoLayout::Rear, "{l:?}");
            p.show(VideoLayout::FrontRearHigh).unwrap();
            assert_eq!(p.health().rear, "ready");
        }
        let calls = fake.calls();
        assert_eq!(chain_calls(&calls), 3, "{calls:?}");
        // The shell's 50 front ↔ rear toggles (hold PHOTO, any key back).
        let n = calls.len();
        for _ in 0..50 {
            p.show(VideoLayout::Rear).unwrap();
            p.show(VideoLayout::Rear).unwrap();
            p.show(VideoLayout::Front).unwrap();
            p.show(VideoLayout::Front).unwrap();
        }
        let calls = fake.calls();
        assert_eq!(&calls[n..n + 2], ["rear show", "rear hide"]);
        assert_eq!(calls.len() - n, 100);
        assert_eq!(chain_calls(&calls), 3);
        assert_eq!(p.layout(), VideoLayout::Front);
        p.stop();
        assert_eq!(
            &fake.calls()[calls.len()..],
            ["stop_rear", "stop_preview", "stop_base"]
        );
    }

    #[test]
    fn a_rear_restart_hides_unfeeds_and_feeds_the_rear_again() {
        let (fake, mut p) = with_rear();
        p.show(VideoLayout::Rear).unwrap();
        p.suspend_rear();
        assert_eq!(p.health().rear, "suspended");
        // Asked for while the rear restarts: refused, the front shows.
        assert!(p.show(VideoLayout::Rear).is_err());
        p.resume_rear(true);
        assert_eq!(p.health().rear, "shown", "the layout is still rear");
        assert_eq!(
            &fake.calls()[3..],
            [
                "rear show",
                "rear hide",
                "rear feed off",
                "rear feed on",
                "rear show"
            ]
        );
        // A restart that fails leaves it unfed; the next one feeds it again.
        p.suspend_rear();
        p.resume_rear(false);
        assert_eq!(p.health().rear, "suspended");
        p.show(VideoLayout::Front).unwrap();
        p.resume_rear(true);
        assert_eq!(p.health().rear, "ready");
    }

    #[test]
    fn rear_failures_leave_the_front() {
        // DIVP 13 cannot be built: reported, `rear` refused (not `unsupported`), the front fine.
        let fake = Fake {
            fail_rear: true,
            ..Fake::default()
        };
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.enable_rear(true);
        let h = p.health();
        assert_eq!(
            (h.rear, h.rear_error.unwrap().contains("DIVP 13")),
            ("failed", true)
        );
        let e = p.show(VideoLayout::Rear).unwrap_err();
        assert_ne!(e.kind(), io::ErrorKind::Unsupported);
        p.show(VideoLayout::Front).unwrap();
        // Channel 16 cannot be enabled: hidden again, failed, the front shows.
        let fake = Fake {
            fail_visible: true,
            ..Fake::default()
        };
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.enable_rear(true);
        p.show(VideoLayout::Front).unwrap();
        assert!(p.show(VideoLayout::Rear).is_err());
        assert_eq!(p.health().rear, "failed");
        assert_eq!(p.layout(), VideoLayout::Front);
        assert_eq!(&fake.calls()[3..], ["rear show", "rear hide"]);
        p.show(VideoLayout::FrontRearHigh).unwrap();
        assert_eq!(fake.calls().len(), 5, "a failed rear is left alone");
        // The rear camera was down at the start: built at its first good restart.
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.enable_rear(false);
        assert_eq!(p.health().rear, "waiting");
        assert!(p.show(VideoLayout::Rear).is_err());
        p.resume_rear(true);
        assert_eq!(p.health().rear, "ready");
        assert!(fake.calls().contains(&"start_rear"));
    }

    #[test]
    fn a_stall_while_the_rear_shows_hides_it() {
        let (fake, mut p) = with_rear();
        p.show(VideoLayout::Rear).unwrap();
        let now = p.now_ms();
        p.watch().lock().unwrap().line(now, NOT_FINISHED);
        let e = p.show(VideoLayout::Rear).unwrap_err();
        assert!(e.to_string().contains("stalled"), "{e}");
        assert_eq!(p.health().rear, "ready");
        assert_eq!(&fake.calls()[3..], ["rear show", "rear hide"]);
        // A rear restart during the stall does not show it again.
        p.suspend_rear();
        p.resume_rear(true);
        assert_eq!(p.health().rear, "ready");
        assert_eq!(p.layout(), VideoLayout::Front);
        p.show(VideoLayout::Off).unwrap();
        assert!(p.show(VideoLayout::Front).is_err());
    }

    const ALL: [VideoLayout; 5] = [
        VideoLayout::Off,
        VideoLayout::FrontRearHigh,
        VideoLayout::FrontRear,
        VideoLayout::Front,
        VideoLayout::Rear,
    ];

    /// The car-test bug: every layout change, `off` included, in any order and any number of
    /// times, leaves the chain alone (no unbind, no destroy), so VDISP is never without a source.
    #[test]
    fn layout_changes_never_touch_the_chain() {
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        assert_eq!(
            fake.calls(),
            ["start_base", "start_preview"],
            "fed from the start"
        );
        // Layouts in a scrambled order (a fixed LCG), plus the menu toggle the shell sends.
        let mut x = 12_345u32;
        for _ in 0..1000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let l = ALL[(x >> 16) as usize % ALL.len()];
            assert_eq!(p.show(l).is_ok(), l != VideoLayout::Rear, "{l:?}");
            p.show(VideoLayout::Off).unwrap();
            p.show(VideoLayout::FrontRearHigh).unwrap();
        }
        assert_eq!(fake.calls(), ["start_base", "start_preview"]);
        let h = p.health();
        assert_eq!(
            (h.running, h.preview, h.stall.clone()),
            (true, "running", None)
        );
        p.stop();
        p.stop();
        assert_eq!(
            fake.calls(),
            ["start_base", "start_preview", "stop_preview", "stop_base"]
        );
        assert!(p.show(VideoLayout::Front).is_err());
    }

    /// Without `--display-rear`, `rear` is refused as before and nothing is built.
    #[test]
    fn rear_is_unsupported_and_keeps_the_last_layout() {
        let mut p = PanelVideo::start(Fake::default()).unwrap();
        p.show(VideoLayout::FrontRear).unwrap();
        let e = p.show(VideoLayout::Rear).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert_eq!(p.layout(), VideoLayout::FrontRear);
    }

    #[test]
    fn a_front_restart_only_unfeeds_and_feeds_the_preview() {
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.show(VideoLayout::Front).unwrap();
        p.suspend_front();
        assert_eq!(p.health().preview, "suspended");
        // The shell may switch while the front restarts.
        p.show(VideoLayout::Off).unwrap();
        p.show(VideoLayout::FrontRearHigh).unwrap();
        // MI's report of the restart's own gap is not a stall.
        let now = p.now_ms();
        assert_eq!(p.watch().lock().unwrap().line(now, NOT_FINISHED), None);
        p.resume_front();
        assert_eq!(
            fake.calls(),
            ["start_base", "start_preview", "feed off", "feed on"]
        );
        let h = p.health();
        assert_eq!(
            (h.preview, h.stall, h.restart_reports),
            ("running", None, 1)
        );
        p.show(VideoLayout::Front).unwrap();
    }

    #[test]
    fn a_preview_that_fails_is_reported_and_rebuilt_at_the_next_restart() {
        let fake = Fake {
            fail_preview: true,
            ..Fake::default()
        };
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        let h = p.health();
        assert_eq!((h.running, h.preview), (true, "failed"));
        assert!(h.preview_error.unwrap().contains("DIVP 12"));
        p.show(VideoLayout::Off).unwrap();
        assert!(p.show(VideoLayout::Front).is_err(), "the shell goes opaque");
        let mut p = PanelVideo::start(Fake {
            fail_feed: true,
            ..Fake::default()
        })
        .unwrap();
        p.suspend_front();
        p.resume_front();
        assert_eq!(p.health().preview, "failed");
        assert!(p.show(VideoLayout::Front).is_err());
    }

    #[test]
    fn a_stall_is_in_status_and_refuses_a_picture() {
        let mut p = PanelVideo::start(Fake::default()).unwrap();
        p.show(VideoLayout::FrontRear).unwrap();
        let now = p.now_ms();
        let msg = p.watch().lock().unwrap().line(now, NOT_FINISHED);
        assert!(msg.is_some());
        let h = p.health();
        let s = h.stall.unwrap();
        assert!(s.active && s.module == "vdisp" && s.stuck_ms == 45_600);
        assert_eq!(h.stalls, 1);
        // Off still works (the menu); a picture is refused, so the shell draws opaque views.
        p.show(VideoLayout::Off).unwrap();
        let e = p.show(VideoLayout::FrontRearHigh).unwrap_err();
        assert!(e.to_string().contains("stalled"), "{e}");
        let j = serde_json::to_value(p.health()).unwrap();
        assert_eq!(j["stall"]["module"], "vdisp");
        assert_eq!(j["preview"], "running");
    }

    /// `sleep` (the panel off) slows the preview down with one pace call and any other layout,
    /// `off` included, brings the full rate back with one; repeats make no call, and nothing
    /// else is ever bound, unbound, made or destroyed (VDISP keeps its source).
    #[test]
    fn sleep_slows_the_preview_and_any_other_layout_restores_it() {
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.show(VideoLayout::Front).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        assert!(p.health().slow);
        p.show(VideoLayout::Off).unwrap();
        assert!(!p.health().slow, "menus need the full rate");
        p.show(VideoLayout::Sleep).unwrap();
        p.show(VideoLayout::FrontRearHigh).unwrap();
        assert_eq!(
            &fake.calls()[2..],
            ["pace slow", "pace full", "pace slow", "pace full"]
        );
        // Scrambled layouts with sleep among them: pace calls alternate, nothing else.
        let mut x = 777u32;
        let mut slow = false;
        for _ in 0..1000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let l =
                [VideoLayout::Sleep, ALL[(x >> 8) as usize % ALL.len()]][(x >> 20) as usize % 2];
            let _ = p.show(l);
            assert_eq!(p.health().slow, l == VideoLayout::Sleep, "{l:?}");
            slow = l == VideoLayout::Sleep;
        }
        let calls = fake.calls();
        assert!(
            calls[2..].iter().all(|c| c.starts_with("pace")),
            "{calls:?}"
        );
        assert!(calls[2..].windows(2).all(|w| w[0] != w[1]), "only changes");
        assert_eq!(
            p.health().sleeps as usize,
            calls[2..].iter().filter(|c| **c == "pace slow").count()
        );
        assert_eq!(p.health().slow, slow);
        // A refused rear while asleep still brings the full rate back (the panel is on).
        p.show(VideoLayout::Sleep).unwrap();
        assert_eq!(
            p.show(VideoLayout::Rear).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert!(!p.health().slow);
        let j = serde_json::to_value(p.health()).unwrap();
        assert_eq!(j["slow"], false);
    }

    /// A pace call that fails may leave the preview unbound: it is built again at the full
    /// rate at once, so VDISP never runs without a source.
    #[test]
    fn a_failed_pace_builds_the_preview_again() {
        let fake = Fake {
            fail_pace: true,
            ..Fake::default()
        };
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        assert_eq!(
            &fake.calls()[2..],
            ["pace slow", "stop_preview", "start_preview"]
        );
        let h = p.health();
        assert_eq!((h.preview, h.slow), ("running", false));
        p.show(VideoLayout::Front).unwrap();
        assert_eq!(fake.calls().len(), 5, "already at the full rate");
    }

    /// A front restart while the panel is off feeds the preview at the full rate, then slows it
    /// down again; `sleep` asked for during the restart waits for it.
    #[test]
    fn a_front_restart_while_asleep_slows_the_preview_again() {
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        p.suspend_front();
        p.resume_front();
        assert_eq!(
            &fake.calls()[2..],
            ["pace slow", "feed off", "feed on", "pace slow"]
        );
        assert!(p.health().slow);
        p.show(VideoLayout::Front).unwrap();
        p.suspend_front();
        p.show(VideoLayout::Sleep).unwrap();
        assert!(!p.health().slow, "nothing to pace while suspended");
        p.resume_front();
        assert_eq!(
            &fake.calls()[6..],
            ["pace full", "feed off", "feed on", "pace slow"]
        );
        assert!(p.health().slow);
    }

    /// No slowing down during a stall; a stall while asleep brings the full rate back at the
    /// next layout, and a picture is still refused.
    #[test]
    fn sleep_during_a_stall_keeps_the_full_rate() {
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        let now = p.now_ms();
        p.watch().lock().unwrap().line(now, NOT_FINISHED);
        p.show(VideoLayout::Sleep).unwrap();
        assert_eq!(fake.calls().len(), 2);
        let fake = Fake::default();
        let mut p = PanelVideo::start(fake.clone()).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        let now = p.now_ms();
        p.watch().lock().unwrap().line(now, NOT_FINISHED);
        assert!(p.show(VideoLayout::Front).is_err());
        assert_eq!(&fake.calls()[2..], ["pace slow", "pace full"]);
    }
}
