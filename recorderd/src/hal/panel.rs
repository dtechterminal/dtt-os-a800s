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
//! 5 s watchdog). Any other layout, `off` included (the menus reach the panel with the video
//! frames), binds it back at its own rate before it answers. A pace call that fails builds the
//! preview again at the full rate, so VDISP is never left without a source.
//!
//! That rate is a switch ([`Tune`]): `display_fps` for the layouts with a picture,
//! `display_off_fps` for `off`, both [`FULL_FPS`] unless set. Only a change of the rate makes a
//! call, so with the two equal a layout change still makes none. [`follow`] applies a switch
//! set while recording at once. The rear preview's own feed (below) follows `display_fps` too,
//! and never a layout: VDISP keeps up to three rear pictures and shows the oldest first (read
//! from mi_vdisp.ko), so it must not be given more of them than it puts out.
//!
//! The switches are given up for the full rate, with one log line and `rate_error` in `status`,
//! when a bind at a lower rate failed where the full rate worked, or when the display stalls
//! while its preview is fed slower than the full rate, `sleep` apart. During a stall nothing is
//! bound again but a sleeping preview, as before the switches: an unbind waits for the stuck
//! chain's tasks under MI_SYS's lock. The next change of either switch tries again.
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
use crate::tune::Tune;

/// The preview's full rate: every picture of the 30 fps camera.
pub const FULL_FPS: u32 = 30;
/// The preview's rate while the panel is off (`sleep`): a frame every 200 ms keeps VDISP, DIVP
/// 15 and 14 and DISP moving, far inside MI's 5 s watchdog, for a sixth of the work.
pub const SLEEP_FPS: u32 = 5;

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
    /// The preview: DIVP 12 made, VPE port 1 → DIVP 12 (at `fps`) → VDISP bound.
    fn start_preview(&mut self, fps: u32) -> io::Result<()>;
    /// VPE port 1 → DIVP 12 bound at a rate, or unbound (`None`), around a front restart.
    fn feed(&mut self, fps: Option<u32>) -> io::Result<()>;
    /// VPE port 1 → DIVP 12 bound again at `fps`: unbind, then bind. An error may leave the
    /// preview unbound.
    fn pace(&mut self, fps: u32) -> io::Result<()>;
    /// Unbinds and destroys the preview (errors ignored).
    fn stop_preview(&mut self);
    /// Tears the base down in reverse (errors ignored).
    fn stop_base(&mut self);
    /// The rear preview: DIVP 13 made, rear DIVP 1 → DIVP 13 (at `fps`, every picture if the
    /// rear camera has no more) → VDISP input channel 16 bound, channel 16's attributes set
    /// (the whole canvas). Channel 16 stays disabled (hidden).
    fn start_rear(&mut self, fps: u32) -> io::Result<()>;
    /// VDISP input channel 16 enabled (`true`, the rear covers the front) or disabled.
    fn rear_visible(&mut self, on: bool) -> io::Result<()>;
    /// Rear DIVP 1 → DIVP 13 bound at a rate, or unbound (`None`), around a rear restart.
    fn rear_feed(&mut self, fps: Option<u32>) -> io::Result<()>;
    /// Rear DIVP 1 → DIVP 13 bound again at `fps`: unbind, then bind. An error may leave the
    /// rear preview unbound.
    fn rear_pace(&mut self, fps: u32) -> io::Result<()>;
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
    /// Times the preview was slowed down for `sleep` since the display started.
    pub sleeps: u32,
    /// Pictures a second the front preview is bound at; 0 while it is not fed.
    pub fps: u32,
    /// The same of the rear preview (at most what the rear camera gives).
    pub rear_fps: u32,
    /// Why `display_fps` and `display_off_fps` are left aside for the full rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_error: Option<String>,
}

/// The switches were given up for the full rate.
struct GaveUp {
    /// `display_fps` and `display_off_fps` then: another value of either is tried again.
    rates: (u32, u32),
    why: String,
}

/// The panel's video path: built once, kept fed; layouts are bookkeeping (module docs).
pub struct PanelVideo<C: PanelChain> {
    chain: C,
    up: bool,
    preview: Preview,
    rear: RearPreview,
    rear_switches: u32,
    layout: VideoLayout,
    /// The layout asked for last, also a refused one: it decides the rate. A picture until the
    /// first request.
    asked: VideoLayout,
    tune: &'static Tune,
    /// What the preview was bound at last.
    fps: u32,
    /// What the rear preview was bound at last.
    rear_fps: u32,
    gave_up: Option<GaveUp>,
    /// The preview is fed at a few frames a second (`sleep`).
    slow: bool,
    sleeps: u32,
    watch: Arc<Mutex<StallWatch>>,
    t0: Instant,
}

impl<C: PanelChain> PanelVideo<C> {
    /// Builds the chain and the preview. A base failure undoes the base and fails; a preview
    /// failure is reported ([`DisplayHealth::preview`]) and the base stays, since without DISP
    /// the panel shows the power-on logo instead of the shell (CAMERA-ISSUES U18). `tune` has
    /// the preview's rates; [`follow`] makes later changes of them count at once.
    pub fn start(mut chain: C, tune: &'static Tune) -> io::Result<Self> {
        if let Err(e) = chain.start_base() {
            chain.stop_base();
            return Err(e);
        }
        let mut p = Self {
            chain,
            up: true,
            preview: Preview::Suspended,
            rear: RearPreview::Off,
            rear_switches: 0,
            layout: VideoLayout::Off,
            asked: VideoLayout::Front,
            tune,
            fps: FULL_FPS,
            rear_fps: FULL_FPS,
            gave_up: None,
            slow: false,
            sleeps: 0,
            watch: Arc::new(Mutex::new(StallWatch::default())),
            t0: Instant::now(),
        };
        p.bring_up(PanelChain::start_preview, "front preview");
        Ok(p)
    }

    /// Feeds the preview at the rate the layout asks for, with `call` (made or bound again). If
    /// that fails at a lower rate the preview is built at the full one.
    fn bring_up(&mut self, call: impl FnOnce(&mut C, u32) -> io::Result<()>, what: &str) {
        let fps = self.wanted();
        let mut r = call(&mut self.chain, fps);
        self.fps = fps;
        if let Err(e) = &r
            && fps < FULL_FPS
        {
            let why = format!("{what} at {fps} fps: {e}");
            r = self.rebuild_full(why);
        }
        self.preview = match r {
            Ok(()) => Preview::Running,
            Err(e) => {
                eprintln!("recorderd: display: {what}: {e}");
                self.chain.stop_preview();
                Preview::Failed(e.to_string())
            }
        };
        self.note_slow();
    }

    /// Builds the preview again at the full rate after a call at another rate failed (`why`).
    /// If that works the switches are given up; if not, the rate was not what was wrong.
    fn rebuild_full(&mut self, why: String) -> io::Result<()> {
        self.chain.stop_preview();
        self.fps = FULL_FPS;
        self.chain.start_preview(FULL_FPS)?;
        eprintln!("recorderd: display: {why}; built again at {FULL_FPS} fps");
        self.give_up(why);
        Ok(())
    }

    /// `display_fps` and `display_off_fps`.
    fn rates(&self) -> (u32, u32) {
        (self.tune.display_fps(), self.tune.display_off_fps())
    }

    /// Leaves the switches aside for the full rate until one of them changes, if they ask for
    /// less. Said once.
    fn give_up(&mut self, why: String) {
        let rates = self.rates();
        if self.gave_up.is_some() || rates == (FULL_FPS, FULL_FPS) {
            return;
        }
        eprintln!(
            "recorderd: display: display_fps={} and display_off_fps={} are left aside for \
             {FULL_FPS} fps until one of them is changed: {why}",
            rates.0, rates.1
        );
        self.gave_up = Some(GaveUp { rates, why });
    }

    /// The rate for a layout with a picture, and for the rear preview.
    fn view_fps(&self) -> u32 {
        match self.gave_up {
            Some(_) => FULL_FPS,
            None => self.tune.display_fps(),
        }
    }

    /// The rate for the layout asked for last.
    fn wanted(&self) -> u32 {
        match (self.asked, &self.gave_up) {
            (VideoLayout::Sleep, _) => SLEEP_FPS,
            (VideoLayout::Off, None) => self.tune.display_off_fps(),
            _ => self.view_fps(),
        }
    }

    /// The display module of a stall that is going on.
    fn stalled(&self) -> Option<&'static str> {
        let now = self.now_ms();
        let w = self.watch.lock().expect("stall watch");
        w.active(now)
            .then(|| w.last(now).map_or("display", |s| s.module))
    }

    /// Applies the switches to what runs ([`follow`]). During a stall, or while a camera
    /// restarts, they count from the next `video` request or the end of the restart.
    pub fn retune(&mut self) {
        if self.up {
            self.set_rate(self.stalled().is_some());
        }
    }

    /// Feeds both previews at their rates, where that changes anything (module docs).
    fn set_rate(&mut self, stalled: bool) {
        if stalled {
            if self.slow {
                self.pace(FULL_FPS);
            } else if self.preview == Preview::Running && self.fps < FULL_FPS {
                self.give_up(format!("the display stalled at {} fps", self.fps));
            }
            return;
        }
        let rates = self.rates();
        if self.gave_up.as_ref().is_some_and(|g| g.rates != rates) {
            self.gave_up = None;
        }
        self.pace(self.wanted());
        // After the front's, which may have given the switches up.
        self.pace_rear(self.view_fps());
        if self.gave_up.is_some() {
            self.pace(self.wanted());
        }
    }

    /// Feeds the front preview at `fps`, if it runs and that is a change. A failed call builds
    /// it again at the full rate.
    fn pace(&mut self, fps: u32) {
        if self.preview != Preview::Running {
            return;
        }
        if fps != self.fps {
            if let Err(e) = self.chain.pace(fps) {
                if let Err(e) = self.rebuild_full(format!("preview at {fps} fps: {e}")) {
                    eprintln!("recorderd: display: front preview: {e}");
                    self.chain.stop_preview();
                    self.preview = Preview::Failed(e.to_string());
                }
            } else {
                self.fps = fps;
            }
        }
        self.note_slow();
    }

    /// Whether what runs now is the slow feed of a panel that is off.
    fn note_slow(&mut self) {
        let slow = self.preview == Preview::Running
            && self.asked == VideoLayout::Sleep
            && self.fps == SLEEP_FPS;
        if slow && !self.slow {
            self.sleeps += 1;
        }
        self.slow = slow;
    }

    /// The same for the rear preview. A failed call builds it again, hidden, at the full rate.
    fn pace_rear(&mut self, fps: u32) {
        let RearPreview::Ready { shown } = self.rear else {
            return;
        };
        if fps == self.rear_fps {
            return;
        }
        if let Err(e) = self.chain.rear_pace(fps) {
            self.rebuild_rear_full(format!("rear preview at {fps} fps: {e}"));
            if shown {
                // As after a rear restart.
                let _ = self.set_rear_shown(true);
            }
        } else {
            self.rear_fps = fps;
        }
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

    /// Builds the rear preview at its rate, at the full one if that fails.
    fn build_rear(&mut self) {
        let fps = self.view_fps();
        let r = self.chain.start_rear(fps);
        match r {
            Err(e) if fps < FULL_FPS => {
                self.rebuild_rear_full(format!("rear preview at {fps} fps: {e}"));
            }
            r => self.rear_built(r, fps),
        }
    }

    /// As [`Self::rebuild_full`], for the rear preview.
    fn rebuild_rear_full(&mut self, why: String) {
        self.chain.stop_rear();
        let r = self.chain.start_rear(FULL_FPS);
        if r.is_ok() {
            eprintln!("recorderd: display: {why}; built again at {FULL_FPS} fps");
            self.give_up(why);
        }
        self.rear_built(r, FULL_FPS);
    }

    fn rear_built(&mut self, r: io::Result<()>, fps: u32) {
        self.rear_fps = fps;
        self.rear = match r {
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

    /// Shows `layout`. The preview is bound again only when the layout has another rate than
    /// the one before (module docs; one unbind and one bind, never while the preview is down;
    /// during a stall only to end `sleep`): with the switches at their defaults, for `sleep` and
    /// back. The picture keeps flowing whatever the layout. `rear` enables VDISP channel 16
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
        let stalled = self.stalled();
        // First, so even a refused layout has its rate: the panel is on.
        self.asked = layout;
        self.set_rate(stalled.is_some());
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

    /// Before the rear pipeline stops (a rear restart): the rear is hidden and DIVP 13 lets go
    /// of the rear DIVP, so the rear's channels can be destroyed.
    pub fn suspend_rear(&mut self) {
        if let RearPreview::Ready { shown } = self.rear {
            if shown && let Err(e) = self.chain.rear_visible(false) {
                eprintln!("recorderd: display: hiding the rear: {e}");
            }
            if let Err(e) = self.chain.rear_feed(None) {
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
                let fps = self.view_fps();
                self.rear = match self.chain.rear_feed(Some(fps)) {
                    Ok(()) => {
                        self.rear_fps = fps;
                        RearPreview::Ready { shown: false }
                    }
                    Err(e) if fps < FULL_FPS => {
                        self.rebuild_rear_full(format!("rear preview at {fps} fps: {e}"));
                        self.rear.clone()
                    }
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
            if let Err(e) = self.chain.feed(None) {
                eprintln!("recorderd: display: unbinding the preview: {e}");
            }
            self.preview = Preview::Suspended;
        }
    }

    /// After the front pipeline runs again: the preview is fed again (or built again, if it
    /// had failed), at the rate the layout asks for.
    pub fn resume_front(&mut self) {
        let what = "front preview after a restart";
        match &self.preview {
            Preview::Running => {}
            Preview::Suspended => self.bring_up(|c, fps| c.feed(Some(fps)), what),
            Preview::Failed(_) => {
                self.chain.stop_preview();
                self.bring_up(PanelChain::start_preview, what);
            }
        }
        let now = self.now_ms();
        self.watch
            .lock()
            .expect("stall watch")
            .restarting(false, now);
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
            fps: match self.preview {
                Preview::Running => self.fps,
                _ => 0,
            },
            rear_fps: match self.rear {
                RearPreview::Ready { .. } => self.rear_fps,
                _ => 0,
            },
            rate_error: self.gave_up.as_ref().map(|g| g.why.clone()),
        }
    }
}

/// Applies a change of the switches to the running panel at once, on the setter's thread.
pub fn follow<C: PanelChain + 'static>(tune: &Tune, panel: &Arc<Mutex<PanelVideo<C>>>) {
    let panel = Arc::downgrade(panel);
    tune.on_change("panel", move || {
        if let Some(p) = panel.upgrade() {
            // The switches are read under the lock, so of two changes the later one stays.
            p.lock().expect("display").retune();
        }
    });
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
        calls: Arc<Mutex<Vec<String>>>,
        fail_preview: bool,
        fail_feed: bool,
        fail_pace: bool,
        fail_rear: bool,
        fail_visible: bool,
        /// Every bind below the full rate fails, whichever call makes it.
        fail_below_full: bool,
    }

    impl Fake {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn log(&self, c: impl Into<String>) {
            self.calls.lock().unwrap().push(c.into());
        }
        fn bind(&self, call: &str, fps: u32, fail: bool) -> io::Result<()> {
            // The full rate is what the calls of before had: named without a number.
            self.log(match fps {
                FULL_FPS => call.to_owned(),
                fps => format!("{call} {fps}"),
            });
            if fail || (self.fail_below_full && fps < FULL_FPS) {
                Err(io::Error::other(format!("{call} failed")))
            } else {
                Ok(())
            }
        }
    }

    /// Switches of a test's own, set to `list` (`""`: the defaults).
    fn tune(list: &str) -> &'static Tune {
        let t: &'static Tune = Box::leak(Box::new(Tune::new()));
        if !list.is_empty() {
            t.set(list).unwrap();
        }
        t
    }

    fn start(fake: &Fake, tune: &'static Tune) -> PanelVideo<Fake> {
        PanelVideo::start(fake.clone(), tune).unwrap()
    }

    impl PanelChain for Fake {
        fn start_base(&mut self) -> io::Result<()> {
            self.log("start_base");
            Ok(())
        }
        fn start_preview(&mut self, fps: u32) -> io::Result<()> {
            self.bind("start_preview", fps, self.fail_preview)
        }
        fn feed(&mut self, fps: Option<u32>) -> io::Result<()> {
            match fps {
                Some(fps) => self.bind("feed on", fps, self.fail_feed),
                None => {
                    self.log("feed off");
                    Ok(())
                }
            }
        }
        fn pace(&mut self, fps: u32) -> io::Result<()> {
            self.bind("pace", fps, self.fail_pace)
        }
        fn stop_preview(&mut self) {
            self.log("stop_preview");
        }
        fn stop_base(&mut self) {
            self.log("stop_base");
        }
        fn start_rear(&mut self, fps: u32) -> io::Result<()> {
            self.bind("start_rear", fps, self.fail_rear)
        }
        fn rear_visible(&mut self, on: bool) -> io::Result<()> {
            self.log(if on { "rear show" } else { "rear hide" });
            if on && self.fail_visible {
                Err(io::Error::other("enable channel 16 failed"))
            } else {
                Ok(())
            }
        }
        fn rear_feed(&mut self, fps: Option<u32>) -> io::Result<()> {
            match fps {
                Some(fps) => self.bind("rear feed on", fps, false),
                None => {
                    self.log("rear feed off");
                    Ok(())
                }
            }
        }
        fn rear_pace(&mut self, fps: u32) -> io::Result<()> {
            self.bind("rear pace", fps, self.fail_pace)
        }
        fn stop_rear(&mut self) {
            self.log("stop_rear");
        }
    }

    /// Calls that bind, unbind, create or destroy anything.
    fn chain_calls(calls: &[String]) -> usize {
        calls
            .iter()
            .filter(|c| !matches!(c.as_str(), "rear show" | "rear hide"))
            .count()
    }

    fn with_rear() -> (Fake, PanelVideo<Fake>) {
        let fake = Fake::default();
        let mut p = start(&fake, tune(""));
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
        let mut p = start(&fake, tune(""));
        p.enable_rear(true);
        let h = p.health();
        assert_eq!(
            (h.rear, h.rear_error.unwrap().contains("start_rear")),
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
        let mut p = start(&fake, tune(""));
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
        let mut p = start(&fake, tune(""));
        p.enable_rear(false);
        assert_eq!(p.health().rear, "waiting");
        assert!(p.show(VideoLayout::Rear).is_err());
        p.resume_rear(true);
        assert_eq!(p.health().rear, "ready");
        assert!(fake.calls().contains(&"start_rear".to_owned()));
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
        let mut p = start(&fake, tune(""));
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
        let mut p = start(&Fake::default(), tune(""));
        p.show(VideoLayout::FrontRear).unwrap();
        let e = p.show(VideoLayout::Rear).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert_eq!(p.layout(), VideoLayout::FrontRear);
    }

    #[test]
    fn a_front_restart_only_unfeeds_and_feeds_the_preview() {
        let fake = Fake::default();
        let mut p = start(&fake, tune(""));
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
        let mut p = start(&fake, tune(""));
        let h = p.health();
        assert_eq!((h.running, h.preview), (true, "failed"));
        assert!(h.preview_error.unwrap().contains("start_preview"));
        p.show(VideoLayout::Off).unwrap();
        assert!(p.show(VideoLayout::Front).is_err(), "the shell goes opaque");
        let fake = Fake {
            fail_feed: true,
            ..Fake::default()
        };
        let mut p = start(&fake, tune(""));
        p.suspend_front();
        p.resume_front();
        assert_eq!(p.health().preview, "failed");
        assert!(p.show(VideoLayout::Front).is_err());
    }

    #[test]
    fn a_stall_is_in_status_and_refuses_a_picture() {
        let mut p = start(&Fake::default(), tune(""));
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
        let mut p = start(&fake, tune(""));
        p.show(VideoLayout::Front).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        assert!(p.health().slow);
        p.show(VideoLayout::Off).unwrap();
        assert!(!p.health().slow, "menus need the full rate");
        p.show(VideoLayout::Sleep).unwrap();
        p.show(VideoLayout::FrontRearHigh).unwrap();
        assert_eq!(&fake.calls()[2..], ["pace 5", "pace", "pace 5", "pace"]);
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
            calls[2..].iter().filter(|c| *c == "pace 5").count()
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
        let mut p = start(&fake, tune(""));
        p.show(VideoLayout::Sleep).unwrap();
        assert_eq!(
            &fake.calls()[2..],
            ["pace 5", "stop_preview", "start_preview"]
        );
        let h = p.health();
        assert_eq!((h.preview, h.slow), ("running", false));
        p.show(VideoLayout::Front).unwrap();
        assert_eq!(fake.calls().len(), 5, "already at the full rate");
    }

    /// A front restart while the panel is off feeds the preview slowly again, with no unbind of
    /// its own; `sleep` asked for during the restart waits for it.
    #[test]
    fn a_front_restart_while_asleep_feeds_the_preview_slowly_again() {
        let fake = Fake::default();
        let mut p = start(&fake, tune(""));
        p.show(VideoLayout::Sleep).unwrap();
        p.suspend_front();
        p.resume_front();
        assert_eq!(&fake.calls()[2..], ["pace 5", "feed off", "feed on 5"]);
        assert!(p.health().slow);
        p.show(VideoLayout::Front).unwrap();
        p.suspend_front();
        p.show(VideoLayout::Sleep).unwrap();
        assert!(!p.health().slow, "nothing to pace while suspended");
        p.resume_front();
        assert_eq!(&fake.calls()[5..], ["pace", "feed off", "feed on 5"]);
        assert!(p.health().slow);
    }

    /// No slowing down during a stall; a stall while asleep brings the full rate back at the
    /// next layout, and a picture is still refused.
    #[test]
    fn sleep_during_a_stall_keeps_the_full_rate() {
        let fake = Fake::default();
        let mut p = start(&fake, tune(""));
        let now = p.now_ms();
        p.watch().lock().unwrap().line(now, NOT_FINISHED);
        p.show(VideoLayout::Sleep).unwrap();
        assert_eq!(fake.calls().len(), 2);
        let fake = Fake::default();
        let mut p = start(&fake, tune(""));
        p.show(VideoLayout::Sleep).unwrap();
        let now = p.now_ms();
        p.watch().lock().unwrap().line(now, NOT_FINISHED);
        assert!(p.show(VideoLayout::Front).is_err());
        assert_eq!(&fake.calls()[2..], ["pace 5", "pace"]);
    }

    /// Each layout has its rate; the preview is bound again only when that changes.
    #[test]
    fn each_layout_is_fed_at_its_rate() {
        let fake = Fake::default();
        let mut p = start(&fake, tune("display_fps=15,display_off_fps=10"));
        assert_eq!(fake.calls(), ["start_base", "start_preview 15"]);
        for l in [
            VideoLayout::Front,
            VideoLayout::FrontRear,
            VideoLayout::FrontRearHigh,
        ] {
            p.show(l).unwrap();
        }
        // Refused, but the panel is on.
        assert!(p.show(VideoLayout::Rear).is_err());
        assert_eq!(fake.calls().len(), 2);
        for (l, fps, slow) in [
            (VideoLayout::Off, 10, false),
            (VideoLayout::Off, 10, false),
            (VideoLayout::Sleep, 5, true),
            (VideoLayout::Off, 10, false),
            (VideoLayout::Front, 15, false),
            (VideoLayout::Sleep, 5, true),
            (VideoLayout::Front, 15, false),
        ] {
            p.show(l).unwrap();
            let h = p.health();
            assert_eq!((h.fps, h.slow), (fps, slow), "{l:?}");
        }
        assert_eq!(
            &fake.calls()[2..],
            [
                "pace 10", "pace 5", "pace 10", "pace 15", "pace 5", "pace 15"
            ]
        );
        assert_eq!(p.health().sleeps, 2);
        // The same rate for both: a menu makes no call, as at the defaults.
        let fake = Fake::default();
        let mut p = start(&fake, tune("display_fps=15,display_off_fps=15"));
        for _ in 0..50 {
            p.show(VideoLayout::Off).unwrap();
            p.show(VideoLayout::FrontRearHigh).unwrap();
        }
        assert_eq!(fake.calls().len(), 2);
    }

    /// `sleep` keeps its own rate and its own mark when the switches are as low.
    #[test]
    fn sleep_at_the_rate_of_the_switch_is_still_sleep() {
        let fake = Fake::default();
        let mut p = start(&fake, tune("display_fps=5"));
        p.show(VideoLayout::Front).unwrap();
        assert!(!p.health().slow);
        p.show(VideoLayout::Sleep).unwrap();
        p.show(VideoLayout::Sleep).unwrap();
        let h = p.health();
        assert_eq!((h.slow, h.sleeps, h.fps), (true, 1, 5));
        assert_eq!(fake.calls().len(), 2);
    }

    /// A switch set while recording counts at once for the layout that shows, and nothing is
    /// bound for one that does not concern it.
    #[test]
    fn a_change_of_the_switches_reaches_the_running_panel_at_once() {
        let fake = Fake::default();
        let t = tune("");
        let p = Arc::new(Mutex::new(start(&fake, t)));
        follow(t, &p);
        p.lock().unwrap().show(VideoLayout::Front).unwrap();
        t.set("display_fps=15").unwrap();
        assert_eq!(p.lock().unwrap().health().fps, 15);
        t.set("display_off_fps=10").unwrap();
        t.set("mic_idle=1").unwrap();
        assert_eq!(&fake.calls()[2..], ["pace 15"]);
        p.lock().unwrap().show(VideoLayout::Off).unwrap();
        t.set("display_off_fps=20,display_fps=30").unwrap();
        assert_eq!(&fake.calls()[3..], ["pace 10", "pace 20"]);
        // Asleep: the panel's own rate, until it wakes.
        p.lock().unwrap().show(VideoLayout::Sleep).unwrap();
        t.set("display_fps=12").unwrap();
        assert_eq!(&fake.calls()[5..], ["pace 5"]);
        // While the front restarts: at its end.
        p.lock().unwrap().show(VideoLayout::Front).unwrap();
        p.lock().unwrap().suspend_front();
        assert_eq!(p.lock().unwrap().health().fps, 0);
        t.set("display_fps=15").unwrap();
        p.lock().unwrap().resume_front();
        assert_eq!(&fake.calls()[6..], ["pace 12", "feed off", "feed on 15"]);
        // Stopped, or gone: nothing is called.
        p.lock().unwrap().stop();
        let n = fake.calls().len();
        t.set("display_fps=30").unwrap();
        drop(p);
        t.set("display_fps=15").unwrap();
        assert_eq!(fake.calls().len(), n);
    }

    /// The rear preview takes no more pictures than VDISP puts out: its feed has the rate of
    /// `display_fps`, bound once, whatever the layout.
    #[test]
    fn the_rear_preview_is_fed_at_the_view_rate_whatever_the_layout() {
        let fake = Fake::default();
        let t = tune("display_fps=15,display_off_fps=10");
        let mut p = start(&fake, t);
        p.enable_rear(true);
        assert_eq!(fake.calls()[2], "start_rear 15");
        p.show(VideoLayout::Rear).unwrap();
        let h = p.health();
        assert_eq!((h.rear, h.fps, h.rear_fps), ("shown", 15, 15));
        p.show(VideoLayout::Off).unwrap();
        p.show(VideoLayout::Front).unwrap();
        p.show(VideoLayout::Rear).unwrap();
        assert_eq!(
            &fake.calls()[3..],
            ["rear show", "pace 10", "pace 15", "rear hide", "rear show"]
        );
        // Another rate while it shows, then a rear restart.
        t.set("display_fps=20").unwrap();
        p.retune();
        p.suspend_rear();
        assert_eq!(p.health().rear_fps, 0);
        p.resume_rear(true);
        assert_eq!(
            &fake.calls()[8..],
            [
                "pace 20",
                "rear pace 20",
                "rear hide",
                "rear feed off",
                "rear feed on 20",
                "rear show"
            ]
        );
        assert_eq!((p.health().rear, p.health().rear_fps), ("shown", 20));
    }

    /// A bind that fails at a lower rate leaves the panel as it was before the switches, front
    /// and rear, until a switch is changed; the failure is not repeated at every request.
    #[test]
    fn a_rate_that_cannot_be_bound_is_given_up_for_the_full_one() {
        let fake = Fake {
            fail_below_full: true,
            ..Fake::default()
        };
        let t = tune("display_fps=15,display_off_fps=10");
        let mut p = start(&fake, t);
        assert_eq!(
            fake.calls(),
            [
                "start_base",
                "start_preview 15",
                "stop_preview",
                "start_preview"
            ]
        );
        let h = p.health();
        assert_eq!((h.preview, h.fps), ("running", 30));
        assert!(h.rate_error.unwrap().contains("15 fps"));
        p.enable_rear(true);
        for l in ALL {
            p.show(l).unwrap();
        }
        p.suspend_front();
        p.resume_front();
        assert_eq!(
            &fake.calls()[4..],
            ["start_rear", "rear show", "feed off", "feed on"]
        );
        // Another value is tried, and given up again.
        t.set("display_fps=20").unwrap();
        p.retune();
        p.retune();
        assert_eq!(
            &fake.calls()[8..],
            ["pace 20", "stop_preview", "start_preview"]
        );
        assert!(p.health().rate_error.unwrap().contains("20 fps"));
        t.set("display_fps=30,display_off_fps=30").unwrap();
        p.retune();
        assert_eq!(p.health().rate_error, None);
    }

    /// The same for the rear's own bind: built again at the full rate, and shown as it was.
    #[test]
    fn a_rear_rate_that_cannot_be_bound_is_given_up_too() {
        let (fake, mut p) = with_rear();
        p.show(VideoLayout::Rear).unwrap();
        p.chain.fail_pace = true;
        // Only the rear has a change to make.
        p.fps = 15;
        p.tune.set("display_fps=15").unwrap();
        p.retune();
        assert_eq!(
            &fake.calls()[4..8],
            ["rear pace 15", "stop_rear", "start_rear", "rear show"]
        );
        let h = p.health();
        assert_eq!((h.rear, h.rear_fps), ("shown", 30));
        assert_eq!(h.fps, 30, "and the front with it");
    }

    /// A preview that cannot be built at any rate is not the switch's fault.
    #[test]
    fn a_preview_that_fails_at_the_full_rate_too_keeps_the_switches() {
        let fake = Fake {
            fail_preview: true,
            ..Fake::default()
        };
        let p = start(&fake, tune("display_fps=15"));
        let h = p.health();
        assert_eq!((h.preview, h.fps, h.rate_error), ("failed", 0, None));
    }

    /// A stall at a lower rate: nothing is bound while it lasts, by a layout or by a switch,
    /// and the full rate holds after it.
    #[test]
    fn a_stall_gives_the_lower_rate_up_once_it_is_over() {
        let fake = Fake::default();
        let t = tune("display_fps=15,display_off_fps=10");
        let mut p = start(&fake, t);
        p.show(VideoLayout::Front).unwrap();
        let now = p.now_ms();
        p.watch().lock().unwrap().line(now, NOT_FINISHED);
        assert!(p.show(VideoLayout::Front).is_err());
        p.show(VideoLayout::Off).unwrap();
        p.retune();
        assert_eq!(fake.calls().len(), 2, "no unbind in a stall");
        assert!(p.health().rate_error.unwrap().contains("stalled"));
        *p.watch().lock().unwrap() = StallWatch::default();
        p.show(VideoLayout::Off).unwrap();
        p.show(VideoLayout::Front).unwrap();
        assert_eq!(&fake.calls()[2..], ["pace"]);
        // Set again: tried again.
        t.set("display_fps=20").unwrap();
        p.retune();
        assert_eq!(&fake.calls()[3..], ["pace 20"]);
        assert_eq!(p.health().rate_error, None);
    }
}
