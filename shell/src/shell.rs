//! The display controller: navigation, key handling, redraw policy and the interfaces to the
//! rest of the camera (all behind traits, so the simulator drives the same code).

use std::io;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::assets::Icon;
use crate::gfx::{Canvas, H, Rect, Rgba, W};
use crate::input::{Gesture, Gestures};
use crate::model::{
    Approval, DisplayFile, DrivingView, Key, Settings, SpeedUnit, Status, parse_rfc3339,
};
use crate::screens::{self, Banner, PairView, PillSpec, Row, Soft, Tile, Tone, soft};
use crate::text;
use crate::widget::{Compositor, Widget};

/// Local services the shell sends commands to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    /// camweb's control socket (`/tmp/camweb.ctl`).
    Camweb,
    /// recorderd's socket (proposed, CONTRACTS.md).
    Recorderd,
    /// powerd's socket (CONTRACTS.md).
    Powerd,
    /// The netd feed (proposed `/tmp/netd.sock`; Phase 1: stockbridge): `wifi-details`.
    Netd,
    /// perfd (`/tmp/perfd.sock`, CONTRACTS "perfd socket"): Performance mode.
    Perfd,
}

/// One-line commands with one JSON line back.
pub trait Ctl {
    /// Sends `cmd` to `to` and returns the reply.
    fn send(&mut self, to: Service, cmd: &str) -> io::Result<Value>;
}

/// The frame buffer and panel.
pub trait Display {
    /// Shows the scene; only `damage` changed since the last call.
    fn present(&mut self, scene: &Canvas, damage: &[Rect]) -> io::Result<()>;
    /// Panel on or off (screen-off timeout, parking).
    fn set_power(&mut self, on: bool) -> io::Result<()>;
    /// Dimmed backlight (heat action `screen_dim`).
    fn set_dim(&mut self, dim: bool) -> io::Result<()>;
}

/// What the hardware video layer should show (recorderd owns it; PLAN §7 rule 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoLayout {
    /// Front full screen with the rear picture-in-picture at [`screens::REAR_PIP`].
    FrontRear,
    /// Front only.
    Front,
    /// Video layer off (menus, screen off).
    Off,
}

impl VideoLayout {
    fn cmd(self) -> &'static str {
        match self {
            VideoLayout::FrontRear => "video front+rear",
            VideoLayout::Front => "video front",
            VideoLayout::Off => "video off",
        }
    }
}

/// Settings pages under the main menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// Recording.
    Recording,
    /// Parking (powerd settings).
    Parking,
    /// Wi-Fi.
    Wifi,
    /// Pair phone.
    Pair,
    /// Storage.
    Storage,
    /// Display (shell settings).
    Display,
    /// Power and heat.
    Power,
    /// About.
    About,
}

const TILES: [(Icon, &str, Page); 8] = [
    (Icon::Videocam, "Recording", Page::Recording),
    (Icon::LocalParking, "Parking", Page::Parking),
    (Icon::Wifi, "Wi-Fi", Page::Wifi),
    (Icon::Smartphone, "Pair phone", Page::Pair),
    (Icon::SdCard, "Storage", Page::Storage),
    (Icon::Monitor, "Display", Page::Display),
    (Icon::BatteryFull, "Power", Page::Power),
    (Icon::Info, "About", Page::About),
];

/// A paired client from `clients`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client {
    /// Key id.
    pub kid: String,
    /// `phone` or `browser`.
    pub kind: String,
    /// Name (untrusted).
    pub name: String,
}

/// Something that needs a second press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// Revoke one client.
    Revoke(Client),
    /// *Forget all*.
    ForgetAll,
}

/// A full-screen message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Msg {
    /// Icon.
    pub icon: Icon,
    /// Tone.
    pub tone: Tone,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
}

/// Screens on the navigation stack.
#[derive(Clone, Debug, PartialEq)]
pub enum Screen {
    /// Driving overlay.
    Driving,
    /// Main menu.
    Menu {
        /// Selected tile.
        sel: usize,
    },
    /// Settings page.
    List {
        /// Page.
        page: Page,
        /// Selected row.
        sel: usize,
    },
    /// Pairing window.
    Pairing {
        /// Code and passphrase instead of the QR code.
        show_code: bool,
    },
    /// Browser sign-in code.
    Login,
    /// SSID and passphrase.
    WifiDetails,
    /// Paired phones.
    Clients {
        /// Clients.
        items: Vec<Client>,
        /// Selected row (the last row is *Forget all*).
        sel: usize,
    },
    /// Confirmation.
    Confirm(Confirm),
    /// Message, closed by OK or after `until`.
    Message {
        /// Content.
        msg: Msg,
        /// Auto-close time (monotonic ms).
        until: Option<u64>,
    },
    /// Performance mode ([`crate::perf`]).
    Performance(crate::perf::View),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Overlay {
    Shutdown,
    Approval,
    Boot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowAction {
    None,
    Mic,
    Watermark,
    ToggleView,
    CycleScreenOff,
    ToggleUnit,
    ToggleS10,
    PowerdBool(&'static str),
    PowerdCycle(&'static str, &'static [i64]),
    PowerdAccWired,
    PairOpen,
    Clients,
    ForgetAll,
    LoginOpen,
    WifiDetails,
    Performance,
}

/// Time as the controller sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Now {
    /// Monotonic milliseconds.
    pub mono_ms: u64,
    /// Wall clock, Unix seconds.
    pub unix_s: i64,
}

/// Keep the screen on this long after a key press while parked.
const PARK_WAKE_MS: u64 = 30_000;
/// Seconds the power key is held to switch the camera off (powerd `shutdown`).
const POWER_OFF_HOLD_S: u32 = 3;
/// Minimal view shows soft-key labels this long after a key press.
const LABELS_MS: u64 = 5_000;
/// Toasts.
const TOAST_MS: u64 = 3_000;
/// Results such as "Paired with …".
const RESULT_MS: u64 = 4_000;
/// The boot screen stays at least this long, so it never just flashes by.
const BOOT_MIN_MS: u64 = 2_500;
/// "Ready" stays this long before the driving view.
const BOOT_READY_MS: u64 = 1_000;
/// Wi-Fi gets this long to report before the boot screen stops waiting for it.
const BOOT_WIFI_MS: u64 = 12_000;
/// The boot screen gives up after this long (no card, a service that never answers).
const BOOT_MAX_MS: u64 = 30_000;

/// The boot screen's progress (from [`Shell::show_boot`] until ready, a key or the time limit).
#[derive(Clone, Copy, Debug)]
struct Boot {
    since: u64,
    ready_at: Option<u64>,
}

/// The display controller.
pub struct Shell {
    /// Status sections.
    pub status: Status,
    /// camweb's display file.
    pub df: DisplayFile,
    /// Shell settings.
    pub settings: Settings,
    settings_path: Option<PathBuf>,
    stack: Vec<Screen>,
    gestures: Gestures,
    comp: Compositor,
    canvas: Canvas,
    display: Box<dyn Display>,
    ctl: Box<dyn Ctl>,
    now: Now,
    shown_speed: Option<f64>,
    rec_elapsed: Option<i64>,
    toast: Option<(Banner, u64)>,
    hold_s: Option<u32>,
    last_input: u64,
    labels_until: u64,
    swallow: Option<Key>,
    force_off: bool,
    screen_on: bool,
    dimmed: bool,
    video: Option<VideoLayout>,
    last_banner: Option<Banner>,
    powerd_settings: Value,
    /// The DTT OS logo on clips (camweb `watermark`); `None` until camweb answers.
    watermark: Option<bool>,
    passphrase: Option<String>,
    pair_code: Option<String>,
    pair_ssid: Option<String>,
    pair_cancelled: bool,
    clock: Option<String>,
    boot: Option<Boot>,
    /// Performance mode data (perfd's feed).
    pub perf: crate::perf::Model,
    /// When the last `hold` went to perfd (monotonic ms) while a Performance screen shows.
    perf_hold_at: Option<u64>,
    /// Lines describing what happened (simulator trace).
    pub log: Vec<String>,
}

fn ok(v: io::Result<Value>) -> Result<Value, String> {
    match v {
        Ok(v) if v["ok"] == true => Ok(v),
        Ok(v) => Err(v["error"].as_str().unwrap_or("refused").to_string()),
        Err(e) => Err(e.to_string()),
    }
}

impl Shell {
    /// A controller drawing on `display` and sending commands through `ctl`.
    pub fn new(
        display: Box<dyn Display>,
        ctl: Box<dyn Ctl>,
        settings: Settings,
        settings_path: Option<PathBuf>,
    ) -> Shell {
        Shell {
            status: Status::default(),
            df: DisplayFile::default(),
            settings,
            settings_path,
            stack: vec![Screen::Driving],
            gestures: Gestures::default(),
            comp: Compositor::default(),
            canvas: Canvas::new(W, H),
            display,
            ctl,
            now: Now::default(),
            shown_speed: None,
            rec_elapsed: None,
            toast: None,
            hold_s: None,
            last_input: 0,
            labels_until: 0,
            swallow: None,
            force_off: false,
            screen_on: false,
            dimmed: false,
            video: None,
            last_banner: None,
            powerd_settings: Value::Null,
            watermark: None,
            passphrase: None,
            pair_code: None,
            pair_ssid: None,
            pair_cancelled: false,
            clock: None,
            boot: None,
            perf: crate::perf::Model::default(),
            perf_hold_at: None,
            log: Vec::new(),
        }
    }

    /// Shows the DTT OS boot screen until the camera is recording (the camera binary calls this
    /// once at start; the simulator's `boot` step too).
    pub fn show_boot(&mut self, now: Now) {
        self.now = now;
        self.boot = Some(Boot {
            since: now.mono_ms,
            ready_at: None,
        });
        self.note("boot screen".into());
        self.render();
    }

    /// Whether the boot screen is up.
    pub fn booting(&self) -> bool {
        self.boot.is_some()
    }

    /// The boot steps, the progress line (0..1), the caption and whether the camera is ready.
    fn boot_view(&self) -> ([(Icon, screens::Step); 8], f32, &'static str, bool) {
        use screens::Step;
        let st = &self.status;
        let elapsed = self
            .boot
            .map_or(0, |b| self.now.mono_ms.saturating_sub(b.since));
        let settled = |s: &str| !s.is_empty() && s != "starting";
        let sd = st.sd.is_some();
        let cam = st.cameras.as_ref().is_some_and(|c| settled(&c.front.state));
        let rec = st.recording.as_ref().is_some_and(|r| settled(&r.state));
        let wifi = st.wifi.is_some();
        // The bootloader, kernel and system are done once the shell runs.
        let parts = [
            (true, "Starting bootloader"),
            (true, "Starting kernel"),
            (true, "Starting system"),
            (sd, "Checking the memory card"),
            (cam, "Starting the camera"),
            (rec, "Starting recording"),
            (wifi, "Starting Wi-Fi"),
        ];
        let ready = sd && cam && rec && (wifi || elapsed >= BOOT_WIFI_MS);
        let first = parts.iter().position(|p| !p.0);
        let mut steps = screens::BOOT_ICONS.map(|i| (i, Step::Later));
        for (i, p) in parts.iter().enumerate() {
            steps[i].1 = if p.0 {
                Step::Done
            } else if Some(i) == first {
                Step::Now
            } else {
                Step::Later
            };
        }
        steps[7].1 = if ready {
            Step::Done
        } else if first.is_none() {
            Step::Now
        } else {
            Step::Later
        };
        let done = steps.iter().filter(|s| s.1 == Step::Done).count();
        let caption = if ready {
            "Ready"
        } else {
            first.map_or("Starting", |i| parts[i].1)
        };
        (steps, done as f32 / 8.0, caption, ready)
    }

    /// Ends the boot screen once ready (after its minimum time), or at the time limit.
    fn boot_tick(&mut self) {
        let Some(b) = self.boot else { return };
        let now = self.now.mono_ms;
        let ready = self.boot_view().3;
        let ready_at = b.ready_at.or(ready.then_some(now));
        let done = now.saturating_sub(b.since) >= BOOT_MAX_MS
            || ready_at.is_some_and(|r| now >= (r + BOOT_READY_MS).max(b.since + BOOT_MIN_MS));
        if done {
            self.note(format!(
                "boot screen done after {} ms{}",
                now.saturating_sub(b.since),
                if ready { "" } else { " (not ready)" }
            ));
            self.boot = None;
        } else {
            self.boot = Some(Boot { ready_at, ..b });
        }
    }

    /// The top screen.
    pub fn screen(&self) -> &Screen {
        self.stack.last().unwrap_or(&Screen::Driving)
    }

    /// Redraw counters.
    pub fn stats(&self) -> &crate::widget::Stats {
        &self.comp.stats
    }

    /// The scene buffer (simulator snapshots).
    pub fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    /// Whether the panel is on.
    pub fn screen_on(&self) -> bool {
        self.screen_on
    }

    /// The video layout last requested.
    pub fn video(&self) -> Option<VideoLayout> {
        self.video
    }

    fn note(&mut self, s: String) {
        if self.log.len() < 10_000 {
            self.log.push(format!("{:>8} {s}", self.now.mono_ms));
        }
    }

    fn call(&mut self, to: Service, cmd: &str) -> Result<Value, String> {
        let r = ok(self.ctl.send(to, cmd));
        let shown = match &r {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("error: {e}"),
        };
        self.note(format!("ctl {to:?} {cmd:?} -> {shown}"));
        r
    }

    fn toast(&mut self, tone: Tone, icon: Icon, text: &str) {
        self.toast = Some((
            Banner {
                tone,
                icon,
                text: text.to_string(),
            },
            self.now.mono_ms + TOAST_MS,
        ));
    }

    fn push(&mut self, s: Screen) {
        self.stack.push(s);
    }

    fn pop(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        }
    }

    fn message(&mut self, icon: Icon, tone: Tone, title: &str, body: &str, auto_ms: Option<u64>) {
        let until = auto_ms.map(|ms| self.now.mono_ms + ms);
        self.push(Screen::Message {
            msg: Msg {
                icon,
                tone,
                title: title.into(),
                body: body.into(),
            },
            until,
        });
        self.wake();
    }

    fn wake(&mut self) {
        self.last_input = self.now.mono_ms;
        self.force_off = false;
    }

    fn save_settings(&mut self) {
        if let Some(p) = self.settings_path.clone()
            && let Err(e) = self.settings.save(&p)
        {
            self.toast(Tone::Amber, Icon::Warning, "Could not save the setting");
            self.note(format!("settings save {}: {e}", p.display()));
        }
    }

    // ------------------------------------------------------------ inputs

    /// A key went down (`pressed`) or up.
    pub fn on_key(&mut self, key: Key, pressed: bool, now: Now) {
        self.now = now;
        if pressed && !self.screen_on {
            // The first press only wakes the screen.
            self.wake();
            self.swallow = Some(key);
            self.render();
            return;
        }
        if pressed && self.minimal_labels_hidden() {
            self.labels_until = now.mono_ms + LABELS_MS;
            self.last_input = now.mono_ms;
            self.swallow = Some(key);
            self.render();
            return;
        }
        if !pressed && self.swallow == Some(key) {
            self.swallow = None;
            return;
        }
        self.last_input = now.mono_ms;
        if self.settings.driving_view == DrivingView::Minimal {
            self.labels_until = now.mono_ms + LABELS_MS;
        }
        for g in self.gestures.key(key, pressed, now.mono_ms) {
            self.on_gesture(g);
        }
        self.render();
    }

    fn minimal_labels_hidden(&self) -> bool {
        self.settings.driving_view == DrivingView::Minimal
            && self.overlay().is_none()
            && *self.screen() == Screen::Driving
            && self.now.mono_ms >= self.labels_until
    }

    /// Status sections from a local service (`snapshot` or `state` data).
    pub fn on_status(&mut self, data: &Value, now: Now) {
        self.now = now;
        let before_shutdown = self
            .status
            .power
            .as_ref()
            .and_then(|p| p.shutdown_in_s)
            .is_some();
        self.status.merge(data);
        self.perf.merge(data);
        if !before_shutdown && self.overlay() == Some(Overlay::Shutdown) {
            self.wake();
        }
        self.boot_tick();
        self.render();
    }

    /// A live Performance sample from perfd's feed (drawn at the next second, not now).
    pub fn on_perf_sample(&mut self, sample: &Value, now: Now) {
        self.now = now;
        self.perf.on_sample(sample);
    }

    /// A feed went away: forget its section, so no stale value stays on screen.
    pub fn forget(&mut self, section: &str) {
        self.status.clear(section);
        if section == "performance" {
            self.perf.forget();
        }
    }

    /// An event from a local service (API §5.3 `data`).
    pub fn on_event(&mut self, ev: &Value, now: Now) {
        self.now = now;
        if self.perf.on_event(ev) && matches!(self.screen(), Screen::Performance(_)) {
            self.wake();
        }
        match ev["kind"].as_str().unwrap_or("") {
            "gsensor" => self.toast(Tone::Neutral, Icon::Lock, "Event recorded"),
            "moment_marked" => self.toast(Tone::Neutral, Icon::Lock, "Moment saved"),
            "clip_saved" if ev["category"] == "Photo" => {
                self.toast(Tone::Neutral, Icon::PhotoCamera, "Photo saved")
            }
            "power" if ev["change"] == "battery_low" => {
                self.toast(Tone::Amber, Icon::BatteryFull, "Camera battery low");
                self.wake();
            }
            "heat" | "storage" => self.wake(),
            _ => {}
        }
        self.render();
    }

    /// camweb rewrote its display file.
    pub fn on_display_file(&mut self, df: DisplayFile, now: Now) {
        self.now = now;
        let was_active = self.df.pairing_active();
        let was_state = self.df.pairing.state.clone();
        let prev_approval = self.df.pairing.approval.clone();
        let was_login = self.df.web_login.state == "open";
        self.df = df;
        let active = self.df.pairing_active();
        let approval = self.df.pairing.approval.clone();
        let final_state = |a: &Option<Approval>| {
            a.as_ref()
                .filter(|a| matches!(a.state.as_str(), "approved" | "denied" | "timeout"))
                .cloned()
        };
        if approval.as_ref().map(|a| &a.state) != prev_approval.as_ref().map(|a| &a.state) {
            if approval.as_ref().is_some_and(|a| a.state == "pending") {
                self.note("approval prompt".into());
                self.wake();
            }
            if let Some(a) = final_state(&approval) {
                self.close_pairing_screens();
                self.pairing_result(&a);
            }
        }
        if active
            && !was_active
            && !self
                .stack
                .iter()
                .any(|s| matches!(s, Screen::Pairing { .. }))
        {
            // Opened here or by `camweb -ctl pair-open`.
            self.push(Screen::Pairing { show_code: false });
            self.wake();
        }
        if self.df.pairing.state == "closing"
            && was_state == "open"
            && final_state(&approval).is_none()
        {
            // camweb without the approval step: closing means a phone confirmed.
            self.close_pairing_screens();
            self.message(
                Icon::Check,
                Tone::Neutral,
                "Phone paired",
                "The phone can now use the camera.",
                Some(RESULT_MS),
            );
        }
        if !active && was_active {
            let had_screen = self.close_pairing_screens();
            if had_screen
                && !self.pair_cancelled
                && final_state(&prev_approval).is_none()
                && was_state == "open"
            {
                self.message(
                    Icon::Close,
                    Tone::Amber,
                    "Pairing closed",
                    "The code expired or there were too many attempts.",
                    Some(RESULT_MS),
                );
            }
            self.pair_cancelled = false;
            self.pair_code = None;
        }
        let login = self.df.web_login.state == "open";
        if login && !was_login && !self.stack.contains(&Screen::Login) {
            self.push(Screen::Login);
            self.wake();
        }
        if !login && was_login {
            self.stack.retain(|s| *s != Screen::Login);
        }
        self.render();
    }

    fn close_pairing_screens(&mut self) -> bool {
        let n = self.stack.len();
        self.stack.retain(|s| !matches!(s, Screen::Pairing { .. }));
        if self.stack.is_empty() {
            self.stack.push(Screen::Driving);
        }
        self.stack.len() != n
    }

    fn pairing_result(&mut self, a: &Approval) {
        let name = text::sanitize(&a.client_name, 32);
        match a.state.as_str() {
            "approved" => self.message(
                Icon::Check,
                Tone::Neutral,
                &format!("Paired with “{name}”"),
                "The phone can now use the camera.",
                Some(RESULT_MS),
            ),
            "denied" => self.message(
                Icon::Close,
                Tone::Neutral,
                "Not paired",
                &format!("“{name}” was not allowed."),
                Some(RESULT_MS),
            ),
            _ => self.message(
                Icon::Close,
                Tone::Amber,
                "Approval timed out",
                "Nobody pressed a button in time. Pair again from the phone.",
                Some(RESULT_MS),
            ),
        }
    }

    /// Advances timers (gestures, toasts, messages); call at [`Shell::next_deadline`].
    pub fn on_timer(&mut self, now: Now) {
        let second = now.mono_ms / 1000 != self.now.mono_ms / 1000 || self.now == Now::default();
        self.now = now;
        for g in self.gestures.tick(now.mono_ms) {
            self.on_gesture(g);
        }
        if second {
            self.on_second();
        }
        if self.toast.as_ref().is_some_and(|(_, t)| now.mono_ms >= *t) {
            self.toast = None;
        }
        if let Some(Screen::Message { until: Some(t), .. }) = self.stack.last()
            && now.mono_ms >= *t
        {
            self.pop();
        }
        self.boot_tick();
        self.render();
    }

    /// Once a second: clock and speed are sampled here only (PLAN §7 rule 2).
    fn on_second(&mut self) {
        self.shown_speed = self
            .status
            .gps
            .as_ref()
            .filter(|g| g.fix == "2d" || g.fix == "3d")
            .and_then(|g| g.speed_mps);
        self.rec_elapsed = self
            .status
            .recording
            .as_ref()
            .filter(|r| r.state == "recording")
            .and_then(|r| r.since.as_deref())
            .and_then(parse_rfc3339)
            .map(|s| (self.now.unix_s - s).max(0));
        self.clock = clock_text(self.now.unix_s);
        self.perf.second();
        self.perf_hold();
    }

    /// While a Performance screen shows, perfd keeps the GPS at 10 Hz (`hold`, renewed every
    /// 10 s for 30 s); leaving lets it go back to the recorder's rate.
    fn perf_hold(&mut self) {
        let on = matches!(self.screen(), Screen::Performance(_)) && self.screen_on;
        let now = self.now.mono_ms;
        match (on, self.perf_hold_at) {
            (true, Some(t)) if now.saturating_sub(t) < 10_000 => {}
            (true, _) => {
                self.perf_hold_at = Some(now);
                let _ = self.call(Service::Perfd, "hold shell 30");
            }
            (false, Some(_)) => {
                self.perf_hold_at = None;
                let _ = self.call(Service::Perfd, "release shell");
            }
            (false, None) => {}
        }
    }

    /// Carries out what a Performance key asked for.
    fn perf_effects(&mut self, effects: Vec<crate::perf::Effect>) {
        use crate::perf::{Effect, View};
        for e in effects {
            match e {
                Effect::Send { cmd, ok } => match self.call(Service::Perfd, &cmd) {
                    Ok(_) => {
                        if let Some(n) = ok {
                            self.toast(Tone::Neutral, Icon::Check, n);
                        }
                    }
                    Err(code) => {
                        self.toast(Tone::Amber, Icon::Warning, crate::perf::error_text(&code));
                        return;
                    }
                },
                Effect::Push(v) => self.push(Screen::Performance(v)),
                Effect::Replace(v) => self.set_top(Screen::Performance(v)),
                Effect::Pop => self.pop(),
                Effect::History => match self.call(Service::Perfd, "results 8") {
                    Ok(v) => {
                        let items = v["items"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|i| serde_json::from_value(i.clone()).ok())
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.push(Screen::Performance(View::History { items, sel: 0 }));
                    }
                    Err(code) => {
                        self.toast(Tone::Amber, Icon::Warning, crate::perf::error_text(&code))
                    }
                },
            }
        }
        self.perf_hold();
    }

    /// The next time [`Shell::on_timer`] must run (monotonic ms).
    pub fn next_deadline(&self) -> u64 {
        let next_second = (self.now.mono_ms / 1000 + 1) * 1000;
        self.gestures
            .next_deadline()
            .map_or(next_second, |g| g.min(next_second))
    }

    // ------------------------------------------------------------ gestures

    fn overlay(&self) -> Option<Overlay> {
        if self
            .status
            .power
            .as_ref()
            .and_then(|p| p.shutdown_in_s)
            .is_some()
        {
            return Some(Overlay::Shutdown);
        }
        if self.df.pairing_active() && self.df.pending_approval().is_some() {
            return Some(Overlay::Approval);
        }
        if self.boot.is_some() {
            return Some(Overlay::Boot);
        }
        None
    }

    fn on_gesture(&mut self, g: Gesture) {
        self.note(format!("gesture {g:?}"));
        // Holding the power key switches the camera off through powerd, on any screen (the stock
        // UI switched off on a press of it; a short press here only turns the screen off).
        if g == Gesture::Holding(Key::Power, POWER_OFF_HOLD_S) {
            let _ = self.call(Service::Powerd, "shutdown");
            return;
        }
        match self.overlay() {
            Some(Overlay::Shutdown) => return,
            Some(Overlay::Approval) => {
                match g {
                    Gesture::Short(Key::K1) => {
                        let _ = self.call(Service::Camweb, "pair-deny");
                    }
                    Gesture::Short(Key::K4) => {
                        let _ = self.call(Service::Camweb, "pair-approve");
                    }
                    _ => {}
                }
                return;
            }
            Some(Overlay::Boot) => {
                // Any key skips the boot screen; the key does nothing else.
                self.note("boot screen skipped".into());
                self.boot = None;
                return;
            }
            None => {}
        }
        if let Gesture::Short(Key::Power) = g {
            self.force_off = true;
            return;
        }
        match self.screen().clone() {
            Screen::Driving => self.driving_gesture(g),
            Screen::Performance(v) => {
                let unit = self.settings.speed_unit;
                let e = match g {
                    Gesture::Short(k) => crate::perf::on_key(&v, k, false, &self.perf, unit),
                    Gesture::Long(k) => crate::perf::on_key(&v, k, true, &self.perf, unit),
                    _ => Vec::new(),
                };
                self.perf_effects(e);
            }
            Screen::Menu { sel } => {
                if let Gesture::Short(k) = g {
                    match k {
                        Key::K1 => self.set_top(Screen::Menu {
                            sel: (sel + TILES.len() - 1) % TILES.len(),
                        }),
                        Key::K2 => self.set_top(Screen::Menu {
                            sel: (sel + 1) % TILES.len(),
                        }),
                        Key::K3 => self.open_page(TILES[sel].2),
                        Key::K4 => self.pop(),
                        Key::Power => {}
                    }
                }
            }
            Screen::List { page, sel } => {
                if let Gesture::Short(k) = g {
                    let rows = self.page_rows(page);
                    let n = rows.len().max(1);
                    match k {
                        Key::K1 => self.set_top(Screen::List {
                            page,
                            sel: (sel + n - 1) % n,
                        }),
                        Key::K2 => self.set_top(Screen::List {
                            page,
                            sel: (sel + 1) % n,
                        }),
                        Key::K3 => {
                            if let Some((_, a)) = rows.get(sel) {
                                self.row_action(*a);
                            }
                        }
                        Key::K4 => self.pop(),
                        Key::Power => {}
                    }
                }
            }
            Screen::Pairing { show_code } => match g {
                Gesture::Short(Key::K1) if self.df.pairing.qr.is_some() || !show_code => {
                    if !show_code && self.passphrase.is_none() {
                        self.fetch_passphrase();
                    }
                    self.set_top(Screen::Pairing {
                        show_code: !show_code,
                    });
                }
                Gesture::Short(Key::K4) => {
                    self.pair_cancelled = true;
                    let _ = self.call(Service::Camweb, "pair-close");
                    self.close_pairing_screens();
                }
                _ => {}
            },
            Screen::Login => {
                if let Gesture::Short(Key::K4) = g {
                    let _ = self.call(Service::Camweb, "login-close");
                    self.stack.retain(|s| *s != Screen::Login);
                }
            }
            Screen::WifiDetails => {
                if let Gesture::Short(Key::K4) = g {
                    self.passphrase = None;
                    self.pop();
                }
            }
            Screen::Clients { items, sel } => {
                if let Gesture::Short(k) = g {
                    let n = items.len() + 1;
                    match k {
                        Key::K1 => self.set_top(Screen::Clients {
                            items,
                            sel: (sel + n - 1) % n,
                        }),
                        Key::K2 => self.set_top(Screen::Clients {
                            items,
                            sel: (sel + 1) % n,
                        }),
                        Key::K3 => match items.get(sel) {
                            Some(c) => self.push(Screen::Confirm(Confirm::Revoke(c.clone()))),
                            None => self.push(Screen::Confirm(Confirm::ForgetAll)),
                        },
                        Key::K4 => self.pop(),
                        Key::Power => {}
                    }
                }
            }
            Screen::Confirm(c) => match g {
                Gesture::Short(Key::K1) => self.pop(),
                Gesture::Short(Key::K4) => {
                    self.pop();
                    match c {
                        Confirm::Revoke(cl) => self.revoke(&cl),
                        Confirm::ForgetAll => self.forget_all(),
                    }
                }
                _ => {}
            },
            Screen::Message { .. } => {
                if let Gesture::Short(Key::K4) = g {
                    self.pop();
                }
            }
        }
    }

    fn set_top(&mut self, s: Screen) {
        if let Some(t) = self.stack.last_mut() {
            *t = s;
        }
    }

    fn driving_gesture(&mut self, g: Gesture) {
        let s10 = self.settings.forget_all_hold;
        let s10_key = self.settings.forget_all_key;
        match g {
            Gesture::Short(Key::K1) => match self.call(Service::Recorderd, "photo") {
                Ok(_) => self.toast(Tone::Neutral, Icon::PhotoCamera, "Taking a photo"),
                Err(_) => self.toast(Tone::Amber, Icon::Warning, "Recorder not available"),
            },
            Gesture::Short(Key::K2) => match self.call(Service::Recorderd, "mark") {
                Ok(_) => self.toast(Tone::Neutral, Icon::Lock, "Marking this moment"),
                Err(_) => self.toast(Tone::Amber, Icon::Warning, "Recorder not available"),
            },
            Gesture::Short(Key::K3) => self.toggle_mic(),
            Gesture::Short(Key::K4) => self.push(Screen::Menu { sel: 0 }),
            Gesture::Holding(k, s) if s10 && k == s10_key => self.hold_s = Some(s),
            Gesture::Released(_) => self.hold_s = None,
            Gesture::Hold10(k) if s10 && k == s10_key => {
                self.hold_s = None;
                self.forget_all();
            }
            _ => {}
        }
    }

    fn toggle_mic(&mut self) {
        let on = self.status.recording.as_ref().and_then(|r| r.audio) == Some(true);
        let cmd = if on { "mic off" } else { "mic on" };
        match self.call(Service::Recorderd, cmd) {
            Ok(_) => self.toast(
                Tone::Neutral,
                if on { Icon::MicOff } else { Icon::Mic },
                if on {
                    "Microphone off"
                } else {
                    "Microphone on"
                },
            ),
            Err(_) => self.toast(Tone::Amber, Icon::Warning, "Recorder not available"),
        }
    }

    /// camweb stores the choice and restarts the recorder (cardv reads the logo only when it
    /// starts), so recording stops for a few seconds.
    fn toggle_watermark(&mut self) {
        let Some(on) = self.watermark else {
            self.toast(Tone::Amber, Icon::Warning, "Web service not available");
            return;
        };
        let cmd = if on { "watermark off" } else { "watermark on" };
        match self.call(Service::Camweb, cmd) {
            Ok(v) => {
                self.watermark = v["on"].as_bool();
                self.toast(
                    Tone::Neutral,
                    Icon::DttMark,
                    if on {
                        "Logo off. Recorder restarting"
                    } else {
                        "Logo on. Recorder restarting"
                    },
                );
            }
            Err(_) => self.toast(Tone::Amber, Icon::Warning, "Web service not available"),
        }
    }

    fn forget_all(&mut self) {
        match self.call(Service::Camweb, "forget-all") {
            Ok(v) => {
                let n = v["revoked"].as_u64().unwrap_or(0);
                let body = format!(
                    "{n} {} signed out. The Wi-Fi passphrase changes, so phones must pair again.",
                    if n == 1 {
                        "phone or browser was"
                    } else {
                        "phones and browsers were"
                    }
                );
                self.stack.retain(|s| !matches!(s, Screen::Clients { .. }));
                self.message(
                    Icon::LinkOff,
                    Tone::Neutral,
                    "All phones forgotten",
                    &body,
                    None,
                );
            }
            Err(e) => self.message(Icon::Warning, Tone::Amber, "Forget all failed", &e, None),
        }
    }

    fn revoke(&mut self, c: &Client) {
        let name = text::sanitize(&c.name, 32);
        match self.call(Service::Camweb, &format!("revoke {}", c.kid)) {
            Ok(_) => {
                self.refresh_clients();
                self.message(
                    Icon::LinkOff,
                    Tone::Neutral,
                    &format!("“{name}” removed"),
                    "It can no longer use the camera.",
                    Some(RESULT_MS),
                );
            }
            Err(e) => self.message(Icon::Warning, Tone::Amber, "Could not remove", &e, None),
        }
    }

    fn fetch_clients(&mut self) -> Option<Vec<Client>> {
        let v = self.call(Service::Camweb, "clients").ok()?;
        Some(
            v["clients"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|c| Client {
                            kid: c["kid"].as_str().unwrap_or("").to_string(),
                            kind: c["kind"].as_str().unwrap_or("").to_string(),
                            name: c["name"].as_str().unwrap_or("").to_string(),
                        })
                        .filter(|c| {
                            !c.kid.is_empty() && c.kid.chars().all(|ch| ch.is_ascii_hexdigit())
                        })
                        .collect()
                })
                .unwrap_or_default(),
        )
    }

    fn refresh_clients(&mut self) {
        if let Some(items) = self.fetch_clients() {
            for s in self.stack.iter_mut() {
                if let Screen::Clients { items: old, sel } = s {
                    *sel = (*sel).min(items.len());
                    *old = items.clone();
                }
            }
        }
    }

    fn fetch_passphrase(&mut self) {
        // camweb's ctl command (CONTRACTS.md, "Camera display"); when camweb can't answer, the
        // netd feed's (in Phase 1 stockbridge answers it from netd's `hotspot`).
        self.passphrase = self
            .call(Service::Camweb, "wifi-details")
            .or_else(|_| self.call(Service::Netd, "wifi-details"))
            .ok()
            .and_then(|v| v["passphrase"].as_str().map(str::to_string))
            .or(self.passphrase.take());
    }

    fn open_page(&mut self, page: Page) {
        if page == Page::Parking {
            self.refresh_powerd_settings();
        }
        if page == Page::Recording {
            self.watermark = self
                .call(Service::Camweb, "watermark")
                .ok()
                .and_then(|v| v["on"].as_bool());
        }
        self.push(Screen::List { page, sel: 0 });
    }

    fn refresh_powerd_settings(&mut self) {
        self.powerd_settings = self
            .call(Service::Powerd, "settings")
            .map(|v| v["settings"].clone())
            .unwrap_or(Value::Null);
    }

    fn row_action(&mut self, a: RowAction) {
        match a {
            RowAction::None => {}
            RowAction::Mic => self.toggle_mic(),
            RowAction::Watermark => self.toggle_watermark(),
            RowAction::ToggleView => {
                self.settings.driving_view = match self.settings.driving_view {
                    DrivingView::Full => DrivingView::Minimal,
                    DrivingView::Minimal => DrivingView::Full,
                };
                self.save_settings();
            }
            RowAction::CycleScreenOff => {
                const STEPS: [u32; 5] = [0, 30, 60, 180, 600];
                let i = STEPS
                    .iter()
                    .position(|s| *s == self.settings.screen_off_s)
                    .unwrap_or(0);
                self.settings.screen_off_s = STEPS[(i + 1) % STEPS.len()];
                self.save_settings();
            }
            RowAction::ToggleUnit => {
                self.settings.speed_unit = match self.settings.speed_unit {
                    SpeedUnit::Kmh => SpeedUnit::Mph,
                    SpeedUnit::Mph => SpeedUnit::Kmh,
                };
                self.save_settings();
            }
            RowAction::ToggleS10 => {
                self.settings.forget_all_hold = !self.settings.forget_all_hold;
                self.save_settings();
            }
            RowAction::PowerdBool(id) => {
                let cur = self.powerd_settings[id].as_bool().unwrap_or(false);
                self.powerd_set(id, json!(!cur));
            }
            RowAction::PowerdCycle(id, steps) => {
                let cur = self.powerd_settings[id].as_i64().unwrap_or(steps[0]);
                let i = steps
                    .iter()
                    .position(|s| *s == cur)
                    .map_or(0, |i| (i + 1) % steps.len());
                self.powerd_set(id, json!(steps[i]));
            }
            RowAction::PowerdAccWired => {
                let next = match self.powerd_settings["power.acc_wired"]
                    .as_str()
                    .unwrap_or("auto")
                {
                    "auto" => "yes",
                    "yes" => "no",
                    _ => "auto",
                };
                self.powerd_set("power.acc_wired", json!(next));
            }
            RowAction::PairOpen => match self.call(Service::Camweb, "pair-open") {
                Ok(v) => {
                    self.pair_code = v["code"].as_str().map(str::to_string);
                    // camweb's reply carries the network for the code view (camweb ctl.rs).
                    self.pair_ssid = v["ssid"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if let Some(p) = v["passphrase"].as_str().filter(|s| !s.is_empty()) {
                        self.passphrase = Some(p.to_string());
                    }
                    self.pair_cancelled = false;
                    if !self
                        .stack
                        .iter()
                        .any(|s| matches!(s, Screen::Pairing { .. }))
                    {
                        self.push(Screen::Pairing { show_code: false });
                    }
                }
                Err(e) => self.message(
                    Icon::Warning,
                    Tone::Amber,
                    "Pairing not available",
                    &e,
                    None,
                ),
            },
            RowAction::Clients => match self.fetch_clients() {
                Some(items) => self.push(Screen::Clients { items, sel: 0 }),
                None => self.message(
                    Icon::Warning,
                    Tone::Amber,
                    "Not available",
                    "camweb did not answer.",
                    None,
                ),
            },
            RowAction::ForgetAll => self.push(Screen::Confirm(Confirm::ForgetAll)),
            RowAction::LoginOpen => match self.call(Service::Camweb, "login-open") {
                Ok(_) => {
                    if !self.stack.contains(&Screen::Login) {
                        self.push(Screen::Login);
                    }
                }
                Err(e) => self.message(
                    Icon::Warning,
                    Tone::Amber,
                    "Sign-in not available",
                    &e,
                    None,
                ),
            },
            RowAction::Performance => {
                self.push(Screen::Performance(crate::perf::View::Live));
                self.perf_hold();
            }
            RowAction::WifiDetails => {
                self.fetch_passphrase();
                self.push(Screen::WifiDetails);
            }
        }
    }

    fn powerd_set(&mut self, id: &str, v: Value) {
        if self
            .call(Service::Powerd, &format!("set {id} {v}"))
            .is_err()
        {
            self.toast(Tone::Amber, Icon::Warning, "Power service not available");
        }
        self.refresh_powerd_settings();
    }

    // ------------------------------------------------------------ pages

    fn page_rows(&self, page: Page) -> Vec<(Row, RowAction)> {
        let row = |l: &str, v: String| Row {
            label: l.to_string(),
            value: v,
        };
        let st = &self.status;
        match page {
            Page::Recording => {
                let cam = |c: Option<&crate::model::Camera>| match c {
                    Some(c) if c.state == "ok" => {
                        c.resolution.clone().unwrap_or_else(|| "On".into())
                    }
                    Some(c) if !c.state.is_empty() => human(&c.state),
                    _ => "Unknown".into(),
                };
                let rec = st
                    .recording
                    .as_ref()
                    .map_or("Unknown".into(), |r| human(&r.state));
                let mic = match st.recording.as_ref().and_then(|r| r.audio) {
                    Some(true) => "On",
                    Some(false) => "Off",
                    None => "Unknown",
                };
                vec![
                    (row("Recording", rec), RowAction::None),
                    (row("Microphone", mic.into()), RowAction::Mic),
                    (
                        row("Front camera", cam(st.cameras.as_ref().map(|c| &c.front))),
                        RowAction::None,
                    ),
                    (
                        row("Rear camera", cam(st.cameras.as_ref().map(|c| &c.rear))),
                        RowAction::None,
                    ),
                    (row("Performance", String::new()), RowAction::Performance),
                    (
                        row(
                            "DTT OS logo",
                            match self.watermark {
                                Some(true) => "On",
                                Some(false) => "Off",
                                None => "Unknown",
                            }
                            .into(),
                        ),
                        RowAction::Watermark,
                    ),
                ]
            }
            Page::Parking => {
                let s = &self.powerd_settings;
                if s.is_null() {
                    return vec![(
                        row("Power service not available", String::new()),
                        RowAction::None,
                    )];
                }
                let on = s["parking.enabled"].as_bool().unwrap_or(false);
                let delay = s["parking.delay_s"].as_i64().unwrap_or(0);
                let max = s["parking.max_h"].as_i64().unwrap_or(0);
                vec![
                    (
                        row("Parking mode", if on { "On" } else { "Off" }.into()),
                        RowAction::PowerdBool("parking.enabled"),
                    ),
                    (
                        row("Start after ignition off", dur(delay)),
                        RowAction::PowerdCycle("parking.delay_s", &[60, 300, 600, 1800]),
                    ),
                    (
                        row("Switch off after", format!("{max} h")),
                        RowAction::PowerdCycle("parking.max_h", &[6, 12, 24, 48]),
                    ),
                    (
                        row(
                            "Ignition wire",
                            human(s["power.acc_wired"].as_str().unwrap_or("auto")),
                        ),
                        RowAction::PowerdAccWired,
                    ),
                ]
            }
            Page::Wifi => {
                let w = st.wifi.as_ref();
                let mode = match w.and_then(|w| w.mode.as_deref()) {
                    Some("home") => "Home Wi-Fi".to_string(),
                    Some(m) => human(m),
                    None => "Unknown".into(),
                };
                let hotspot = match (
                    self.hotspot_ssid(),
                    w.and_then(|w| w.hotspot.state.as_deref()),
                ) {
                    (Some(s), Some("up")) => format!("{s}, on"),
                    (Some(s), Some(_)) => format!("{s}, off"),
                    (Some(s), None) => s,
                    (None, _) => "Unknown".into(),
                };
                let home = match w.map(|w| &w.home) {
                    Some(h) if h.configured == Some(false) => "Not set".to_string(),
                    Some(h) if h.ssid.is_some() => format!(
                        "{}, {}",
                        h.ssid.clone().unwrap_or_default(),
                        match h.connected {
                            Some(true) => "connected",
                            Some(false) => "not connected",
                            None => "state unknown",
                        }
                    ),
                    _ => "Unknown".into(),
                };
                let mut rows = vec![
                    (row("Mode", mode), RowAction::None),
                    (row("Hotspot", hotspot), RowAction::None),
                    (row("Home Wi-Fi", home), RowAction::None),
                ];
                if let Some(ip) = w.and_then(|w| w.home.ip.clone()) {
                    rows.push((row("Home address", ip), RowAction::None));
                }
                if let Some(n) = w.and_then(|w| w.clients) {
                    rows.push((row("Phones on the hotspot", n.to_string()), RowAction::None));
                }
                rows.push((row("Wi-Fi details", String::new()), RowAction::WifiDetails));
                rows.push((
                    row("Sign in a browser", String::new()),
                    RowAction::LoginOpen,
                ));
                rows
            }
            Page::Pair => vec![
                (row("Pair a phone", String::new()), RowAction::PairOpen),
                (row("Paired phones", String::new()), RowAction::Clients),
                (row("Forget all", String::new()), RowAction::ForgetAll),
            ],
            Page::Storage => {
                let sd = st.sd.as_ref();
                let gb = |b: u64| format!("{:.1} GB", b as f64 / 1e9);
                vec![
                    (
                        row(
                            "SD card",
                            sd.map_or("Unknown".into(), |s| match s.state.as_str() {
                                "ok" => "OK".into(),
                                st => human(st),
                            }),
                        ),
                        RowAction::None,
                    ),
                    (
                        row(
                            "Free",
                            sd.map_or("–".into(), |s| {
                                format!("{} of {}", gb(s.free_bytes), gb(s.total_bytes))
                            }),
                        ),
                        RowAction::None,
                    ),
                    (
                        row(
                            "Write latency",
                            sd.and_then(|s| s.write_latency_ms)
                                .map_or("–".into(), |m| format!("{m} ms")),
                        ),
                        RowAction::None,
                    ),
                    (row("Format", "In the app".into()), RowAction::None),
                ]
            }
            Page::Display => vec![
                (
                    row(
                        "Driving view",
                        match self.settings.driving_view {
                            DrivingView::Full => "Speed + rear",
                            DrivingView::Minimal => "Minimal",
                        }
                        .into(),
                    ),
                    RowAction::ToggleView,
                ),
                (
                    row(
                        "Screen off",
                        if self.settings.screen_off_s == 0 {
                            "Never".into()
                        } else {
                            dur(self.settings.screen_off_s as i64)
                        },
                    ),
                    RowAction::CycleScreenOff,
                ),
                (
                    row(
                        "Speed unit",
                        match self.settings.speed_unit {
                            SpeedUnit::Kmh => "km/h",
                            SpeedUnit::Mph => "mph",
                        }
                        .into(),
                    ),
                    RowAction::ToggleUnit,
                ),
                (
                    row(
                        "Hold key 10 s: forget all",
                        if self.settings.forget_all_hold {
                            "On"
                        } else {
                            "Off"
                        }
                        .into(),
                    ),
                    RowAction::ToggleS10,
                ),
            ],
            Page::Power => {
                let p = st.power.as_ref();
                let t = st.thermal.as_ref();
                let c = |v: Option<f64>| v.map_or("–".into(), |v| format!("{v:.0} °C"));
                vec![
                    (
                        row(
                            "Power",
                            p.map_or("Unknown".into(), |p| match p.source.as_str() {
                                "acc" => "Ignition".into(),
                                "usb" => "USB".into(),
                                "battery" => "Battery".into(),
                                s => human(s),
                            }),
                        ),
                        RowAction::None,
                    ),
                    (
                        row(
                            "Battery",
                            p.filter(|p| p.battery.mv > 0).map_or("–".into(), |p| {
                                format!(
                                    "{}{:.2} V{}",
                                    p.battery
                                        .pct
                                        .map(|v| format!("{v} %, "))
                                        .unwrap_or_default(),
                                    p.battery.mv as f64 / 1000.0,
                                    if p.battery.charging { ", charging" } else { "" }
                                )
                            }),
                        ),
                        RowAction::None,
                    ),
                    (
                        row(
                            "Parking mode",
                            match p.and_then(|p| p.parking) {
                                Some(true) => "Active".into(),
                                Some(false) => "Off".into(),
                                None => "Unknown".into(),
                            },
                        ),
                        RowAction::None,
                    ),
                    (
                        row("Heat", t.map_or("Unknown".into(), |t| human(&t.step_name))),
                        RowAction::None,
                    ),
                    (
                        row("Battery temperature", c(t.and_then(|t| t.battery_c))),
                        RowAction::None,
                    ),
                    (
                        row("Chip temperature", c(t.and_then(|t| t.soc_c))),
                        RowAction::None,
                    ),
                ]
            }
            Page::About => vec![
                (
                    row(
                        "Software",
                        format!("DTT OS shell {}", env!("CARGO_PKG_VERSION")),
                    ),
                    RowAction::None,
                ),
                (
                    row("Network", self.hotspot_ssid().unwrap_or_else(|| "–".into())),
                    RowAction::None,
                ),
                (
                    row("Fonts and icons", "Roboto, Material Symbols".into()),
                    RowAction::None,
                ),
                (row("Licence", "Apache-2.0".into()), RowAction::None),
            ],
        }
    }

    /// The hotspot SSID: netd's (the owner of the hotspot), else camweb's display file or its
    /// `pair-open` reply.
    fn hotspot_ssid(&self) -> Option<String> {
        let ok = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
        self.status
            .wifi
            .as_ref()
            .and_then(|w| ok(&w.hotspot.ssid))
            .or_else(|| ok(&self.df.ssid))
            .or_else(|| ok(&self.pair_ssid))
    }

    // ------------------------------------------------------------ drawing

    fn banner(&self) -> Option<Banner> {
        if let Some(s) = self.hold_s {
            return Some(Banner {
                tone: Tone::Amber,
                icon: Icon::LinkOff,
                text: format!(
                    "Keep holding to forget all phones: {}",
                    10u32.saturating_sub(s)
                ),
            });
        }
        let sd = self
            .status
            .sd
            .as_ref()
            .map(|s| s.state.as_str())
            .unwrap_or("");
        let red = |icon, t: &str| {
            Some(Banner {
                tone: Tone::Red,
                icon,
                text: t.into(),
            })
        };
        let amber = |icon, t: &str| {
            Some(Banner {
                tone: Tone::Amber,
                icon,
                text: t.into(),
            })
        };
        match sd {
            "missing" => return red(Icon::SdCardAlert, "No SD card: not recording"),
            "error" => return red(Icon::SdCardAlert, "SD card error: not recording"),
            "full" => return red(Icon::SdCardAlert, "SD card full: not recording"),
            "needs_format" => return red(Icon::SdCardAlert, "SD card needs formatting"),
            _ => {}
        }
        // D18: a lost rear feed is a fault, never a mode.
        if let Some(c) = self.status.cameras.as_ref() {
            match c.rear.state.as_str() {
                "no_signal" => return red(Icon::Warning, "Rear camera: no signal"),
                "absent" => return red(Icon::Warning, "Rear camera not connected"),
                "error" => return red(Icon::Warning, "Rear camera error"),
                _ => {}
            }
        }
        if let Some(t) = self.status.thermal.as_ref().filter(|t| t.step >= 1) {
            let temp = t
                .battery_c
                .or(t.soc_c)
                .map(|c| format!(" ({c:.0} °C)"))
                .unwrap_or_default();
            let has = |a: &str| t.actions.iter().any(|x| x == a);
            // D18: the rear camera never turns off on its own; heat lowers rate and bitrate.
            let mut what = Vec::new();
            if has("fps_reduced") {
                what.push("frame rate lowered");
            }
            if has("live_off") {
                what.push("live view off");
            }
            if what.is_empty() && has("screen_dim") {
                what.push("screen dimmed");
            }
            let name = match t.step {
                1 => "Warm",
                2 => "Hot",
                _ => "Too hot",
            };
            let tail = if what.is_empty() {
                String::new()
            } else {
                format!(": {}", what.join(", "))
            };
            return amber(Icon::DeviceThermostat, &format!("{name}{temp}{tail}"));
        }
        match sd {
            "slow" => return amber(Icon::SdCardAlert, "SD card is slow"),
            "formatting" => return amber(Icon::SdCard, "Formatting the SD card"),
            _ => {}
        }
        self.toast.as_ref().map(|(b, _)| b.clone())
    }

    fn driving_keys(&self) -> [Option<Soft>; 4] {
        let mic = self.status.recording.as_ref().and_then(|r| r.audio);
        [
            soft(Icon::PhotoCamera, "Photo"),
            soft(Icon::Lock, "Lock"),
            match mic {
                Some(false) => soft(Icon::MicOff, "Mic off"),
                _ => soft(Icon::Mic, "Mic"),
            },
            soft(Icon::Apps, "Menu"),
        ]
    }

    fn driving_widgets(&self) -> Vec<Widget> {
        let st = &self.status;
        let minimal = self.settings.driving_view == DrivingView::Minimal;
        let rec = match st.recording.as_ref() {
            Some(r) if r.state == "recording" => {
                let t = self
                    .rec_elapsed
                    .map(|s| format!(" {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60))
                    .unwrap_or_default();
                let label = if r.mode == "parking" { "PARK" } else { "REC" };
                PillSpec {
                    dot: Some(screens::RED),
                    icon: None,
                    text: format!("{label}{t}"),
                    bg: screens::PILL,
                    fg: screens::WHITE,
                }
            }
            Some(r) if r.state == "starting" => PillSpec {
                dot: Some(screens::GREY),
                icon: None,
                text: "Starting".into(),
                bg: screens::PILL,
                fg: screens::WHITE,
            },
            _ => PillSpec {
                dot: Some(screens::WHITE),
                icon: None,
                text: "Not recording".into(),
                bg: screens::RED,
                fg: screens::WHITE,
            },
        };
        let res = st.cameras.as_ref().and_then(|c| {
            let f = (c.front.state == "ok").then(|| short_res(c.front.resolution.as_deref()));
            let r = (c.rear.state == "ok").then(|| short_res(c.rear.resolution.as_deref()));
            match (f, r) {
                (Some(f), Some(r)) => Some(format!("{f} · {r}")),
                (Some(f), None) => Some(f),
                (None, Some(r)) => Some(format!("Rear {r}")),
                (None, None) => None,
            }
        });
        let (unit, factor) = match self.settings.speed_unit {
            SpeedUnit::Kmh => ("km/h", 3.6),
            SpeedUnit::Mph => ("mph", 2.236_936),
        };
        let speed = Some((
            self.shown_speed.map_or("--".into(), |v| {
                format!("{:.0}", (v * factor).clamp(0.0, 999.0))
            }),
            unit,
        ));
        let d = screens::Driving {
            rec: Some(rec),
            resolution: res,
            mic: st.recording.as_ref().and_then(|r| r.audio),
            gps: st
                .gps
                .as_ref()
                .is_some_and(|g| g.fix == "2d" || g.fix == "3d"),
            wifi: st.wifi.as_ref().and_then(|w| w.clients).unwrap_or(0) > 0
                || self.df.pairing_active(),
            clock: self.clock.clone(),
            toast: self
                .toast
                .as_ref()
                .map(|(b, _)| b.clone())
                .filter(|t| self.banner().as_ref() != Some(t)),
            temp: st.thermal.as_ref().and_then(|t| {
                t.battery_c
                    .or(t.soc_c)
                    .map(|c| (c.round() as i32, t.step >= 1))
            }),
            speed,
            rear_frame: !minimal && st.cameras.as_ref().is_some_and(|c| c.rear.state == "ok"),
            banner: self.banner(),
            minimal,
        };
        let keys = self.driving_keys();
        let show_keys = !minimal || self.now.mono_ms < self.labels_until;
        screens::driving(&d, show_keys.then_some(&keys))
    }

    fn shutdown_widgets(&self) -> Vec<Widget> {
        let p = self.status.power.as_ref();
        let reason = p
            .and_then(|p| p.shutdown_reason.clone())
            .unwrap_or_else(|| {
                let heat = self
                    .status
                    .thermal
                    .as_ref()
                    .is_some_and(|t| t.actions.iter().any(|a| a == "shutdown_pending"));
                if heat {
                    "heat".into()
                } else if p.is_some_and(|p| p.source == "battery") {
                    "power_loss".into()
                } else {
                    String::new()
                }
            });
        let none = [None, None, None, None];
        match reason.as_str() {
            "heat" => {
                let t = self
                    .status
                    .thermal
                    .as_ref()
                    .and_then(|t| t.battery_c)
                    .map(|c| format!(": {c:.0} °C"))
                    .unwrap_or_default();
                screens::message(
                    Icon::DeviceThermostat,
                    Tone::Amber,
                    &format!("Too hot{t}"),
                    "The camera is switching off to protect itself. The last clip is saved. Let it cool down, then start it again.",
                    &none,
                )
            }
            "power_loss" => screens::message(
                Icon::PowerSettingsNew,
                Tone::Amber,
                "Power lost",
                "Saving the last clip and switching off.",
                &none,
            ),
            "parking_timeout" => screens::message(
                Icon::LocalParking,
                Tone::Neutral,
                "Parking time is over",
                "Switching off to protect the car battery.",
                &none,
            ),
            "low_battery" => screens::message(
                Icon::PowerSettingsNew,
                Tone::Amber,
                "Battery low",
                "Switching off.",
                &none,
            ),
            _ => screens::message(
                Icon::PowerSettingsNew,
                Tone::Neutral,
                "Switching off",
                "Saving the last clip.",
                &none,
            ),
        }
    }

    /// The widgets, background and whether the screen needs whole redraws (tiny-skia shapes).
    fn build(&self) -> (Vec<Widget>, Rgba, bool) {
        match self.overlay() {
            Some(Overlay::Shutdown) => return (self.shutdown_widgets(), screens::BG, true),
            Some(Overlay::Boot) => {
                let (steps, progress, caption, _) = self.boot_view();
                return (
                    screens::boot(&steps, progress, caption),
                    screens::BOOT_BG,
                    true,
                );
            }
            Some(Overlay::Approval) => {
                let a = self.df.pending_approval().cloned().unwrap_or_default();
                return (
                    screens::approval(&a.client_name, &a.check_code),
                    screens::BG,
                    true,
                );
            }
            None => {}
        }
        match self.screen() {
            Screen::Driving => (self.driving_widgets(), Rgba::CLEAR, false),
            Screen::Performance(v) => {
                let note = self.toast.as_ref().map(|(b, _)| b.text.as_str());
                (
                    crate::perf::widgets(
                        v,
                        &self.perf,
                        self.settings.speed_unit,
                        self.clock.as_deref(),
                        note,
                    ),
                    crate::perf::style::BG,
                    true,
                )
            }
            Screen::Menu { sel } => {
                let tiles: Vec<Tile> = TILES
                    .iter()
                    .map(|(i, l, _)| Tile { icon: *i, label: l })
                    .collect();
                (screens::menu(&tiles, *sel), screens::BG, true)
            }
            Screen::List { page, sel } => {
                let rows: Vec<Row> = self.page_rows(*page).into_iter().map(|(r, _)| r).collect();
                let title = TILES.iter().find(|t| t.2 == *page).map_or("", |t| t.1);
                let keys = [
                    soft(Icon::KeyboardArrowUp, "Up"),
                    soft(Icon::KeyboardArrowDown, "Down"),
                    soft(Icon::Check, "OK"),
                    soft(Icon::ArrowBack, "Back"),
                ];
                (screens::list(title, &rows, *sel, &keys), screens::BG, true)
            }
            Screen::Pairing { show_code } => {
                let p = &self.df.pairing;
                let open = self.df.pairing_active();
                let ssid = self
                    .hotspot_ssid()
                    .or_else(|| p.ssid_suffix.as_ref().map(|s| format!("DTT-A800S-{s}")))
                    .unwrap_or_else(|| "DTT-A800S".into());
                let v = PairView {
                    qr: p.qr.clone().filter(|_| open),
                    code: p
                        .code
                        .clone()
                        .filter(|_| open)
                        .or_else(|| self.pair_code.clone()),
                    ssid,
                    expires_in_s: p.code_expires_in_s.filter(|_| open),
                    attempts_left: p.attempts_left.filter(|_| open),
                    passphrase: self.passphrase.clone(),
                    show_code: *show_code,
                };
                (screens::pairing(&v), screens::BG, true)
            }
            Screen::Login => {
                let l = &self.df.web_login;
                (
                    screens::login(l.code.as_deref(), l.code_expires_in_s),
                    screens::BG,
                    true,
                )
            }
            Screen::WifiDetails => {
                let ssid = self.hotspot_ssid().unwrap_or_else(|| "Unknown".into());
                (
                    screens::wifi_details(&ssid, self.passphrase.as_deref()),
                    screens::BG,
                    true,
                )
            }
            Screen::Clients { items, sel } => {
                let mut rows: Vec<Row> = items
                    .iter()
                    .map(|c| Row {
                        label: text::sanitize(&c.name, 32),
                        value: human(&c.kind),
                    })
                    .collect();
                rows.push(Row {
                    label: "Forget all".into(),
                    value: String::new(),
                });
                let title = if items.is_empty() {
                    "No paired phones".to_string()
                } else {
                    "Paired phones".to_string()
                };
                let keys = [
                    soft(Icon::KeyboardArrowUp, "Up"),
                    soft(Icon::KeyboardArrowDown, "Down"),
                    if *sel < items.len() {
                        soft(Icon::Delete, "Remove")
                    } else {
                        soft(Icon::Check, "OK")
                    },
                    soft(Icon::ArrowBack, "Back"),
                ];
                (screens::list(&title, &rows, *sel, &keys), screens::BG, true)
            }
            Screen::Confirm(c) => {
                let (title, body, action) = match c {
                    Confirm::Revoke(cl) => (
                        format!("Remove “{}”?", text::sanitize(&cl.name, 32)),
                        "It will no longer be able to use the camera.".to_string(),
                        "Remove",
                    ),
                    Confirm::ForgetAll => (
                        "Forget all phones?".to_string(),
                        "Every phone and browser is signed out and the Wi-Fi passphrase changes."
                            .to_string(),
                        "Forget all",
                    ),
                };
                let keys = [
                    soft(Icon::Close, "Cancel"),
                    None,
                    None,
                    soft(Icon::Delete, action),
                ];
                (
                    screens::message(Icon::Warning, Tone::Amber, &title, &body, &keys),
                    screens::BG,
                    true,
                )
            }
            Screen::Message { msg, .. } => {
                let keys = [None, None, None, soft(Icon::Check, "OK")];
                (
                    screens::message(msg.icon, msg.tone, &msg.title, &msg.body, &keys),
                    screens::BG,
                    true,
                )
            }
        }
    }

    fn wanted_on(&self) -> bool {
        if self.overlay().is_some() {
            return true;
        }
        if self.force_off {
            return false;
        }
        let idle = self.now.mono_ms.saturating_sub(self.last_input);
        if *self.screen() != Screen::Driving {
            return true;
        }
        if self.status.power.as_ref().and_then(|p| p.parking) == Some(true) && idle >= PARK_WAKE_MS
        {
            return false;
        }
        let off = self.settings.screen_off_s as u64 * 1000;
        !(off > 0 && idle >= off)
    }

    /// Applies panel, video and dimming state, then redraws what changed.
    pub fn render(&mut self) {
        // A new warning wakes the screen.
        let b = self.banner();
        if b.is_some()
            && b != self.last_banner
            && b.as_ref().is_some_and(|b| b.tone != Tone::Neutral)
        {
            self.wake();
        }
        self.last_banner = b;

        let on = self.wanted_on();
        if on != self.screen_on {
            self.note(format!("panel {}", if on { "on" } else { "off" }));
            if let Err(e) = self.display.set_power(on) {
                self.note(format!("panel: {e}"));
            }
            self.screen_on = on;
            if on {
                self.comp.invalidate();
            }
        }
        let video = if !on || self.overlay().is_some() || *self.screen() != Screen::Driving {
            VideoLayout::Off
        } else if self.settings.driving_view == DrivingView::Minimal
            || !self
                .status
                .cameras
                .as_ref()
                .is_some_and(|c| c.rear.state == "ok")
        {
            VideoLayout::Front
        } else {
            VideoLayout::FrontRear
        };
        if self.video != Some(video) {
            self.video = Some(video);
            let _ = self.call(Service::Recorderd, video.cmd());
        }
        let dim = self
            .status
            .thermal
            .as_ref()
            .is_some_and(|t| t.actions.iter().any(|a| a == "screen_dim"));
        if dim != self.dimmed {
            self.dimmed = dim;
            if let Err(e) = self.display.set_dim(dim) {
                self.note(format!("dim: {e}"));
            }
        }
        if !on {
            return;
        }
        let (widgets, bg, full) = self.build();
        let damage = self.comp.compose(&mut self.canvas, bg, widgets, full);
        if !damage.is_empty()
            && let Err(e) = self.display.present(&self.canvas, &damage)
        {
            self.note(format!("present: {e}"));
        }
    }
}

fn human(s: &str) -> String {
    let s = s.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn dur(s: i64) -> String {
    match s {
        s if s < 60 => format!("{s} s"),
        s if s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} min", s / 60),
    }
}

/// `HH:MM` of the camera clock, which holds local wall time (camweb sets it from the phone, as
/// the stock UI shows it); `None` before 2024 (clock never set).
fn clock_text(unix_s: i64) -> Option<String> {
    (unix_s >= 1_704_067_200).then(|| {
        let s = unix_s.rem_euclid(86_400);
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    })
}

fn short_res(r: Option<&str>) -> String {
    match r {
        Some("2160p") => "4K".into(),
        Some("1440p") => "2K".into(),
        Some(r) => r.into(),
        None => "On".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::PixelFormat;
    use crate::sim::Sim;

    const PAGES: [Page; 8] = [
        Page::Recording,
        Page::Parking,
        Page::Wifi,
        Page::Pair,
        Page::Storage,
        Page::Display,
        Page::Power,
        Page::About,
    ];

    /// The sections stockbridge publishes on the camera in Phase 1 (stockbridge tests and the
    /// camera, 19 Dec 2026): what is not known is shown as unknown, never as a default.
    #[test]
    fn phase1_sections_from_stockbridge() {
        let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
        let t = Now {
            mono_ms: 1000,
            unix_s: 1_797_643_900,
        };
        s.shell.on_status(
            &json!({
                "recording": {"state": "recording", "since": "2026-12-19T01:30:32Z", "mode": "normal"},
                "cameras": {"front": {"state": "ok", "resolution": "2160p", "fps": 30}, "rear": {"state": "absent"}},
                "sd": {"state": "ok", "total_bytes": 128_145_489_920u64, "free_bytes": 29_407_051_776u64},
                "gps": {"fix": "2d", "speed_mps": 13.89, "lat": 12.9, "lon": 77.7},
                "thermal": {"step": 0, "step_name": "normal", "battery_c": 46.0, "soc_c": 81.0, "actions": []},
                "power": {"source": "usb", "acc": false, "battery": {"mv": 4070, "charging": false, "pct": 81}},
                "wifi": {"mode": "home", "hotspot": {"ssid": "DTT-A800S-7F2C", "state": "down"},
                         "home": {"configured": true, "connected": true, "ssid": "dtt-lab", "ip": "10.85.62.195"}}
            }),
            t,
        );
        let page = |s: &Sim, p: Page| -> Vec<(String, String)> {
            s.shell
                .page_rows(p)
                .into_iter()
                .map(|(r, _)| (r.label, r.value))
                .collect()
        };
        let rec = page(&s, Page::Recording);
        assert_eq!(rec[1], ("Microphone".into(), "Unknown".into()));
        assert_eq!(rec[2].1, "2160p");
        assert_eq!(rec[3].1, "Absent");
        let pw = page(&s, Page::Power);
        assert_eq!(pw[0].1, "USB");
        assert_eq!(pw[1].1, "81 %, 4.07 V");
        assert_eq!(pw[2].1, "Unknown", "parking is not known in Phase 1");
        assert_eq!(pw[4].1, "46 °C");
        assert_eq!(pw[5].1, "81 °C");
        let wifi = page(&s, Page::Wifi);
        assert_eq!(wifi[0].1, "Home Wi-Fi");
        assert_eq!(wifi[1].1, "DTT-A800S-7F2C, off");
        assert_eq!(wifi[2].1, "dtt-lab, connected");
        assert_eq!(wifi[3], ("Home address".into(), "10.85.62.195".into()));
        assert_eq!(page(&s, Page::About)[1].1, "DTT-A800S-7F2C");
        assert_eq!(page(&s, Page::Storage)[1].1, "29.4 GB of 128.1 GB");
        // Clock and speed are sampled once a second.
        s.shell.on_timer(Now {
            mono_ms: 2000,
            unix_s: 1_797_643_901,
        });
        assert_eq!(s.shell.clock.as_deref(), Some("01:31"));
        assert_eq!(s.shell.rec_elapsed, Some(1_797_643_901 - 1_797_643_832));
        assert!((s.shell.shown_speed.unwrap() - 13.89).abs() < 1e-9);
        // An unset clock shows no time.
        assert_eq!(clock_text(1_000), None);
    }

    /// Recording page: the DTT OS logo row reads camweb's `watermark` when the page opens and
    /// toggles it; camweb restarts the recorder. Without camweb the row says so.
    #[test]
    fn watermark_row_toggles_through_camweb() {
        let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
        let logo = |s: &Sim| {
            let rows = s.shell.page_rows(Page::Recording);
            let (r, a) = rows.last().expect("rows").clone();
            assert_eq!((r.label.as_str(), a), ("DTT OS logo", RowAction::Watermark));
            r.value
        };
        assert_eq!(logo(&s), "Unknown");
        s.shell.open_page(Page::Recording);
        assert_eq!(logo(&s), "On");
        s.shell.row_action(RowAction::Watermark);
        assert_eq!(logo(&s), "Off");
        assert!(!s.fakes.borrow().watermark);
        assert_eq!(
            s.shell.toast.as_ref().map(|t| t.0.text.as_str()),
            Some("Logo off. Recorder restarting")
        );
        s.shell.row_action(RowAction::Watermark);
        assert!(s.fakes.borrow().watermark);
        s.fakes.borrow_mut().down.push(Service::Camweb);
        s.shell.open_page(Page::Recording);
        assert_eq!(logo(&s), "Unknown");
        s.shell.row_action(RowAction::Watermark);
        assert_eq!(
            s.shell.toast.as_ref().map(|t| t.0.text.as_str()),
            Some("Web service not available")
        );
    }

    /// Camera, 19 Dec 2026: with the rear camera absent the fault banner stays up, and the
    /// Photo/Lock/Mic toasts were hidden behind it. They now show under it.
    #[test]
    fn toast_shows_under_a_standing_fault() {
        let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
        let t = Now {
            mono_ms: 1000,
            unix_s: 1_797_643_900,
        };
        s.shell.on_status(
            &json!({"cameras": {"front": {"state": "ok"}, "rear": {"state": "absent"}}}),
            t,
        );
        s.shell
            .toast(Tone::Neutral, Icon::PhotoCamera, "Taking a photo");
        let w = s.shell.driving_widgets();
        let texts: Vec<String> = w
            .iter()
            .filter_map(|w| match &w.kind {
                crate::widget::Kind::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Rear camera not connected")),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("Taking a photo")),
            "{texts:?}"
        );
    }

    fn run(script: &str) -> Sim {
        let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
        s.run(&crate::sim::parse_script(script).unwrap(), |_, _| {});
        s
    }

    const READY: &str = r#"{"sd": {"state": "ok"}, "cameras": {"front": {"state": "ok"}, "rear": {"state": "absent"}}, "recording": {"state": "recording", "mode": "normal"}}"#;

    #[test]
    fn boot_screen_stays_until_recording_then_driving() {
        let s = run("at 0 boot\nat 1000 status {\"sd\": {\"state\": \"ok\"}}");
        assert!(s.shell.booting(), "not ready yet");
        let mut s = run(&format!(
            "at 0 boot\nat 1000 status {READY}\nat 1000 status {{\"wifi\": {{\"mode\": \"hotspot\"}}}}"
        ));
        s.advance(2_000);
        assert!(s.shell.booting(), "shown at least BOOT_MIN_MS");
        s.advance(3_100);
        assert!(!s.shell.booting());
        assert_eq!(*s.shell.screen(), Screen::Driving);
    }

    #[test]
    fn boot_screen_waits_for_wifi_only_so_long() {
        let mut s = run(&format!("at 0 boot\nat 1000 status {READY}"));
        s.advance(11_000);
        assert!(s.shell.booting());
        s.advance(14_100);
        assert!(!s.shell.booting());
    }

    #[test]
    fn boot_screen_gives_up_without_status() {
        let mut s = run("at 0 boot");
        s.advance(29_000);
        assert!(s.shell.booting());
        s.advance(31_000);
        assert!(!s.shell.booting());
        assert!(s.shell.log.iter().any(|l| l.contains("(not ready)")));
    }

    #[test]
    fn a_key_skips_the_boot_screen_and_does_nothing_else() {
        let s = run("at 0 boot\nat 500 key k4");
        assert!(!s.shell.booting());
        assert_eq!(*s.shell.screen(), Screen::Driving, "Menu key not acted on");
    }

    #[test]
    fn boot_steps_follow_the_status() {
        use screens::Step;
        let s = run("at 0 boot\nat 100 status {\"sd\": {\"state\": \"ok\"}}");
        let (steps, progress, caption, ready) = s.shell.boot_view();
        let st: Vec<Step> = steps.iter().map(|s| s.1).collect();
        assert_eq!(
            &st[..5],
            &[Step::Done, Step::Done, Step::Done, Step::Done, Step::Now]
        );
        assert_eq!(st[7], Step::Later);
        assert_eq!(caption, "Starting the camera");
        assert_eq!(progress, 0.5);
        assert!(!ready);
    }

    #[test]
    fn d18_no_rear_off_option_anywhere() {
        let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
        s.shell.refresh_powerd_settings();
        for p in PAGES {
            for (row, action) in s.shell.page_rows(p) {
                let text = format!("{} {}", row.label, row.value).to_lowercase();
                assert!(
                    !(text.contains("rear") && text.contains("off")),
                    "{p:?}: {text}"
                );
                // The only rear-related choice is what the screen shows (UI-4); recording of the
                // rear camera is never a setting here.
                if text.contains("rear") {
                    assert!(
                        matches!(action, RowAction::None | RowAction::ToggleView),
                        "{p:?}: {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn d18_lost_rear_feed_is_a_fault() {
        let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
        for (state, expect) in [
            ("no_signal", "no signal"),
            ("absent", "not connected"),
            ("error", "error"),
        ] {
            let now = Now {
                mono_ms: s.t,
                unix_s: crate::sim::T0_UNIX,
            };
            s.shell.on_status(
                &json!({"cameras": {"front": {"state": "ok"}, "rear": {"state": state}},
                        "thermal": {"step": 3, "step_name": "critical", "battery_c": 82.0,
                                    "actions": ["screen_dim", "live_off", "downloads_paused", "fps_reduced"]}}),
                now,
            );
            let b = s.shell.banner().expect("fault banner");
            assert_eq!(b.tone, Tone::Red);
            assert!(b.text.contains(expect), "{}", b.text);
            assert_eq!(
                s.shell.video(),
                Some(VideoLayout::Front),
                "no rear window without a feed"
            );
        }
        // Heat alone never mentions the rear camera.
        let now = Now {
            mono_ms: s.t,
            unix_s: crate::sim::T0_UNIX,
        };
        s.shell.on_status(
            &json!({"cameras": {"front": {"state": "ok"}, "rear": {"state": "ok"}}}),
            now,
        );
        let b = s.shell.banner().unwrap();
        assert!(
            b.text.starts_with("Too hot") && !b.text.to_lowercase().contains("rear"),
            "{}",
            b.text
        );
    }
}
