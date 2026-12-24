//! The display controller: navigation, key handling, redraw policy and the interfaces to the
//! rest of the camera (all behind traits, so the simulator drives the same code).
//!
//! What it draws is the Two dots design ([`crate::dots`]); `views` turns the state into those
//! screens. The car decides how much the screen shows (`Dots-Notes`): moving, the view chosen
//! under Device › Screen (or in the app) and every key saves the moment; stopped for 3 s, the trip,
//! card, heat and key words; parked, the parked screen. Events (SAVED, HOT) are banners over
//! the screen; states that stop the camera's work (not recording, shutdown) take the whole screen.

mod remote;
mod views;

use std::io;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::gfx::{Canvas, H, Rect, W};
use crate::i18n::{self, Lang, tr, trn, tx};
use crate::input::{Gesture, Gestures};
use crate::model::{Approval, DisplayFile, DrivingView, Key, Settings, SpeedUnit, Status};
use crate::widget::Compositor;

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
    /// dtt-supervisor's control socket (`/run/dtt/supervisor.sock`, supervisor/README.md
    /// "Control socket"): JSON requests such as `{"op":"start","name":"perfd"}`.
    Supervisor,
}

/// One-line commands with one JSON line back.
pub trait Ctl {
    /// Sends `cmd` to `to` and returns the reply.
    fn send(&mut self, to: Service, cmd: &str) -> io::Result<Value>;
    /// [`Ctl::send`] for a question that can be asked again later: gives up early, so a busy
    /// service does not hold up the keys and the clock.
    fn ask(&mut self, to: Service, cmd: &str) -> io::Result<Value> {
        self.send(to, cmd)
    }
}

/// The frame buffer and panel.
pub trait Display {
    /// Shows the scene; only `damage` changed since the last call.
    fn present(&mut self, scene: &Canvas, damage: &[Rect]) -> io::Result<()>;
    /// Panel on or off (screen-off timeout, parking, the Off view).
    fn set_power(&mut self, on: bool) -> io::Result<()>;
    /// Dimmed backlight (heat action `screen_dim`).
    fn set_dim(&mut self, dim: bool) -> io::Result<()>;
}

/// What the hardware video layer should show (recorderd owns it; PLAN §7 rule 1). Display only:
/// recording is never affected (D18).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoLayout {
    /// Front full screen, the rear picture at [`crate::dots::REAR_INSET`] (Live view, moving).
    FrontRear,
    /// Front full screen, the rear picture at [`crate::dots::REAR_INSET_STOPPED`], above the
    /// key row (Live view, stopped).
    FrontRearHigh,
    /// Front only.
    Front,
    /// Rear only (Aim).
    Rear,
    /// Video layer off (Speed, Clock and Off views, menus, signals).
    Off,
    /// The panel is off: the video layer off, and recorderd feeds the display a few frames a
    /// second instead of 30 (nobody sees them; recorderd `hal::panel`).
    Sleep,
}

impl VideoLayout {
    fn cmd(self) -> &'static str {
        match self {
            VideoLayout::FrontRear => "video front+rear",
            VideoLayout::FrontRearHigh => "video front+rear-high",
            VideoLayout::Front => "video front",
            VideoLayout::Rear => "video rear",
            VideoLayout::Off => "video off",
            VideoLayout::Sleep => "video sleep",
        }
    }

    /// A camera picture shows (not `off` or `sleep`).
    pub fn picture(self) -> bool {
        !matches!(self, VideoLayout::Off | VideoLayout::Sleep)
    }
}

/// How much the home screen shows: the car decides (`Dots-Notes`, "The car decides").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The start check, once after the boot screen (`Dots-StartCheck`).
    Start,
    /// Faster than walking pace: the chosen view, every key saves the moment.
    Moving,
    /// Standing still for 3 s, or no GPS speed: trip, card, heat, Photo · Save · Mic · Menu.
    Stopped,
    /// powerd says parked: Guard · Menu.
    Parked,
}

/// Column menus ("three choices and a way back", `Dots-Menu`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    /// Camera · Phone · Device · Close.
    Root,
    /// Front · Rear · More · Back.
    Camera,
    /// The front camera's resolution (`Dots-Setting`).
    Front,
    /// Clip · Video · Parking · Back.
    CameraMore,
    /// On the video: Logo · Speed · Timing (recorderd only) · Back (what the recorder burns
    /// into the clips).
    OnVideo,
    /// Guard · Start · More · Back (powerd settings).
    Parking,
    /// Limit · Wire · Back.
    ParkingMore,
    /// Pair · Wi-Fi · More · Back.
    Phone,
    /// Phones · Browser · Hold · Back.
    PhoneMore,
    /// Card · Screen · More · Back.
    Device,
    /// View · Sleep · Unit · Back (shell settings).
    Display,
    /// Power · Timing · More · Back.
    DeviceMore,
    /// Aim · About · Back.
    DeviceTools,
}

/// Pages of facts with one way back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Info {
    /// The card.
    Card,
    /// Power and heat.
    Power,
    /// About.
    About,
}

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

/// A result or a failure: a word in capitals, a line and quieter lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Msg {
    /// `PAIRED`, `NOT SAVED`.
    pub word: String,
    /// The line under it.
    pub line: String,
    /// Quieter lines.
    pub body: Vec<String>,
}

/// Screens on the navigation stack.
#[derive(Clone, Debug, PartialEq)]
pub enum Screen {
    /// The home screen: start check, moving, stopped or parked ([`Mode`]).
    Home,
    /// A column menu.
    Menu(Menu),
    /// Pairing window (`Dots-Pair`).
    Pairing {
        /// The code (the board), else the QR code.
        show_code: bool,
    },
    /// Browser sign-in code.
    Login,
    /// The hotspot.
    Wifi {
        /// The password is on the screen.
        show_password: bool,
    },
    /// Paired phones, one at a time.
    Phones {
        /// Clients.
        items: Vec<Client>,
        /// The one shown.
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
    /// A slow command is being carried out: no keys, the next screen comes with its answer.
    Wait,
    /// Facts.
    Info(Info),
    /// Aim (`Dots-Aim`).
    Aim {
        /// Showing the rear camera.
        rear: bool,
    },
    /// Performance mode ([`crate::perf`]).
    Performance(crate::perf::View),
    /// Navigation: compass, map, guidance ([`crate::navui`]).
    Nav(crate::navui::View),
    /// The rear camera full screen, from the Stopped screen in one press (hold PHOTO); any key
    /// goes back to the front.
    Rear,
}

/// What a menu column does.
#[derive(Clone, Debug, PartialEq)]
enum Act {
    None,
    Back,
    Close,
    Open(Menu),
    Info(Info),
    Setting(&'static str, &'static str),
    CycleSetting(&'static str, &'static [&'static str]),
    PowerdBool(&'static str),
    PowerdCycle(&'static str, &'static [i64]),
    AccWired,
    PairOpen,
    Wifi,
    Phones,
    LoginOpen,
    ToggleS10,
    CycleView,
    CycleScreenOff,
    ToggleUnit,
    Aim,
    /// The DTT OS logo on the clips on or off (camweb `watermark`; at the next camera start).
    Watermark,
    /// Performance mode (perfd).
    Performance,
    /// Off → Speed → Speed + place → Place (camweb `SpeedStamp`, `GpsStamp`).
    CycleStamp,
    /// The language of the camera's screens: English and back to the phone's pack; at once.
    CycleLanguage,
    /// A recorderd on/off setting (camweb `setting <id> ON|OFF`), applied at once.
    ToggleCam(&'static str),
}

/// The speed and place stamps cardv burns into the clips, in the order the key cycles them:
/// the label and (`SpeedStamp`, `GpsStamp`).
const STAMPS: [(&str, (bool, bool)); 4] = [
    (tx("Off"), (false, false)),
    (tx("Speed"), (true, false)),
    (tx("Speed + place"), (true, true)),
    (tx("Place"), (false, true)),
];

/// What was saved (the SAVED signal and the trip tape).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Saved {
    /// A key or the app marked the moment.
    Mark,
    /// The G-sensor (recorderd `gsensor`).
    Impact,
    /// The recorder saved an event clip (stockbridge `clip_saved` `Event`).
    Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    Saved { at: i64, what: Saved },
    Heat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Overlay {
    Shutdown,
    Approval,
    Boot,
    NotRecording(&'static str),
    /// cardv stopped by `dtt-supervisor ctl stop` (a bench test): recording paused on purpose.
    Paused,
    Hold(u32),
}

/// The recorder as the supervisor reports it (`dtt-supervisor` `status`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecorderInfo {
    /// cardv was stopped on request (`ctl stop cardv [REASON]`) and is not running.
    pub paused: Option<Paused>,
    /// A G6 switch boot: the supervisor runs recorderd and no cardv. recorderd then drives
    /// the video layer itself (`run --display`, G2); if it cannot (`video` answers an error),
    /// the views stay opaque ([`Shell::live_off`]).
    pub switch_boot: bool,
    /// Seconds since boot (`/proc/uptime`), when known.
    pub uptime_s: Option<u64>,
}

/// cardv stopped on request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paused {
    /// The reason given with the stop, if any.
    pub reason: Option<String>,
    /// When it was stopped, on the shell's clock (before the shell started: negative).
    pub since_ms: i64,
}

impl RecorderInfo {
    /// From a supervisor `status` reply; `uptime_s` from `/proc/uptime`.
    pub fn from_status(st: &Value, uptime_s: Option<u64>, now_ms: u64) -> RecorderInfo {
        let services = st["services"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let find = |n: &str| services.iter().find(|s| s["name"] == n);
        let cardv = find("cardv");
        let paused = cardv.and_then(|c| {
            let req = c.get("stop_request")?;
            let since_s = req["since_s"].as_u64().unwrap_or(0);
            Some(Paused {
                reason: req["reason"]
                    .as_str()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_owned),
                since_ms: now_ms as i64 - (since_s as i64).saturating_mul(1000),
            })
        });
        RecorderInfo {
            paused,
            switch_boot: cardv.is_none() && find("recorderd").is_some(),
            uptime_s,
        }
    }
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
/// The hazard screen's reason for `sd.state` `error`.
const CARD_ERROR: &str = tx("Card error");
/// Seconds the power key is held to switch the camera off (powerd `shutdown`).
const POWER_OFF_HOLD_S: u32 = 3;
/// Results such as "Paired with …".
const RESULT_MS: u64 = 4_000;
/// perfd runs on demand: what the shell asks the supervisor when perfd does not answer.
const START_PERFD: &str = r#"{"op":"start","name":"perfd"}"#;
/// Ask the supervisor again after this long if perfd still does not answer.
const PERF_START_RETRY_MS: u64 = 10_000;
/// A failed Performance `hold` is tried again after this long (perfd starting).
const PERF_HOLD_RETRY_MS: u64 = 1_000;
/// A Performance result keeps its screen through the driving rules this long (time to slow
/// down and read it); then, still moving, the driving view and its screen-off timer take over.
const PERF_RESULT_KEEP_MS: u64 = 60_000;
/// The boot screen stays at least this long, so it never just flashes by.
const BOOT_MIN_MS: u64 = 2_500;
/// The owner's start picture stands alone this long; a start that takes longer says at the
/// bottom what it waits for.
const BOOT_PICTURE_MS: u64 = 8_000;
/// "Ready" stays this long before the start check.
const BOOT_READY_MS: u64 = 1_000;
/// Wi-Fi gets this long to report before the boot screen stops waiting for it.
const BOOT_WIFI_MS: u64 = 12_000;
/// The boot screen gives up after this long (no card, a service that never answers).
const BOOT_MAX_MS: u64 = 30_000;
/// The start check stays this long unless a key or the car ends it.
const START_MS: u64 = 10_000;
/// Faster than this is moving (7.2 km/h, walking pace; `Dots-Notes` asks to tune it).
const MOVING_MPS: f64 = 2.0;
/// Standing still this long is stopped.
const STOP_MS: u64 = 3_000;
/// The white SAVED banner.
const SAVED_MS: u64 = 2_000;
/// The amber HOT banner.
const HEAT_MS: u64 = 4_000;
/// A key's feedback line (`taking`, `saved`).
const NOTE_MS: u64 = 3_000;
/// The `moment_marked` for a mark made here arrives later. stockbridge gives no id and polls
/// every 5 s: one this soon is the key's own. recorderd names the moment in its reply
/// ([`Shell::pending_marks`]).
const MARK_ECHO_MS: u64 = 10_000;
/// How many clip ids of saved moments are remembered ([`Shell::moment_clips`]).
const MOMENT_CLIPS: usize = 32;
/// An event clip this soon after a saved moment is that moment's clip (30 s after the mark).
const EVENT_ECHO_S: i64 = 90;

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
    /// The second [`Shell::on_second`] last ran for; only [`Shell::on_timer`] writes it.
    last_second: Option<u64>,
    shown_speed: Option<f64>,
    moving: bool,
    slow_since: Option<u64>,
    start_until: Option<u64>,
    signal: Option<(Signal, u64)>,
    saved: Vec<(i64, Saved)>,
    /// When a key last marked a moment, if the recorder gave no id for it (stockbridge).
    last_mark_ms: Option<u64>,
    /// Moments marked here whose `moment_marked` has not come: recorderd sends it once the 30 s
    /// after the mark are written.
    pending_marks: Vec<u64>,
    /// Clips of moments already shown as saved: their `clip_saved` is not another one.
    moment_clips: Vec<String>,
    heat_step: u8,
    /// Why nothing was being recorded at the last status ([`Shell::not_recording`]).
    fault: Option<&'static str>,
    /// The hazard screen a key closed; it comes back for a new `fault`.
    dismissed: Option<&'static str>,
    photo_note: Option<(&'static str, u64)>,
    hold_s: Option<u32>,
    /// This hold of the power key has sent `shutdown`.
    power_off_sent: bool,
    last_input: u64,
    swallow: Option<Key>,
    /// The time now, also while a control call holds up the loop ([`Shell::set_clock`]).
    clock_ms: Option<Box<dyn Fn() -> u64>>,
    /// A key pressed before this was meant for the screen shown then ([`Shell::forget_all`]).
    keys_from: u64,
    force_off: bool,
    screen_on: bool,
    dimmed: bool,
    video: Option<VideoLayout>,
    video_ok: bool,
    /// In a switch boot, recorderd refused a picture ([`Shell::no_picture`]).
    picture_failed: bool,
    /// The recorder answered `unsupported` to `video rear` (recorderd until the rear is
    /// traced): the rear viewer is not offered again until the recorder changes.
    rear_unsupported: bool,
    /// The recorder answered `unsupported` to the inset layouts: the front alone instead.
    inset_unsupported: bool,
    /// Why the rear viewer did not open or closed, under the PHOTO key for a moment.
    rear_note: Option<(&'static str, u64)>,
    /// What the supervisor says about the recorder ([`Shell::on_supervisor`]).
    recorder: RecorderInfo,
    powerd_settings: Value,
    cam_settings: Value,
    /// The DTT OS logo on clips (camweb `watermark`); `None` until camweb answers.
    watermark: Option<bool>,
    /// Logo or stamps changed since this start: cardv takes them at the next camera start.
    video_changed: bool,
    /// Performance mode data (perfd's feed).
    pub perf: crate::perf::Model,
    /// The navigation add-on is on this camera ([`Shell::set_navigation`]).
    navigation: bool,
    /// Navigation screens' data ([`crate::navui`]).
    pub nav: crate::navui::Model,
    /// The map screen's state.
    pub map: crate::navui::MapUi,
    /// The map view held pictures at the last render.
    map_open: bool,
    /// When the last `hold` went to perfd (monotonic ms) while a Performance screen shows.
    perf_hold_at: Option<u64>,
    /// A `hold` failed (perfd not running): the next try, not before (monotonic ms).
    perf_hold_retry: Option<u64>,
    /// When the supervisor was last asked to start perfd (monotonic ms).
    perf_start_at: Option<u64>,
    /// A Performance note in the top bar (error or confirmation) and until when (monotonic ms).
    perf_note: Option<(&'static str, u64)>,
    /// When the newest Performance result came (monotonic ms; [`PERF_RESULT_KEEP_MS`]).
    perf_result_at: Option<u64>,
    /// The car started moving while Performance was busy and its screens stayed
    /// ([`Shell::perf_busy`]); they close once it is not, if the car still moves.
    perf_kept: bool,
    passphrase: Option<String>,
    pair_code: Option<String>,
    pair_ssid: Option<String>,
    pair_cancelled: bool,
    clock: Option<String>,
    /// The zone camweb keeps (seconds east of UTC; CONTRACTS "Camera clock"): the clock holds
    /// UTC, and every time the screen shows is local, this much later.
    utc_offset_s: i64,
    boot: Option<Boot>,
    /// Lines describing what happened (simulator trace).
    pub log: Vec<String>,
}

fn ok(v: io::Result<Value>) -> Result<Value, String> {
    match v {
        Ok(v) if v["ok"] == true => Ok(v),
        // camweb and stockbridge answer `"error": "code"`, recorderd
        // `"error": {"code": …, "message": …}`.
        Ok(v) => Err(v["error"]
            .as_str()
            .or_else(|| v["error"]["code"].as_str())
            .unwrap_or("refused")
            .to_string()),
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
        let mut shell = Shell {
            status: Status::default(),
            df: DisplayFile::default(),
            settings,
            settings_path,
            stack: vec![Screen::Home],
            gestures: Gestures::default(),
            comp: Compositor::default(),
            canvas: Canvas::new(W, H),
            display,
            ctl,
            now: Now::default(),
            last_second: None,
            shown_speed: None,
            moving: false,
            slow_since: None,
            start_until: None,
            signal: None,
            saved: Vec::new(),
            last_mark_ms: None,
            pending_marks: Vec::new(),
            moment_clips: Vec::new(),
            heat_step: 0,
            fault: None,
            dismissed: None,
            photo_note: None,
            rear_note: None,
            rear_unsupported: false,
            inset_unsupported: false,
            hold_s: None,
            power_off_sent: false,
            last_input: 0,
            swallow: None,
            clock_ms: None,
            keys_from: 0,
            force_off: false,
            screen_on: false,
            dimmed: false,
            video: None,
            video_ok: false,
            picture_failed: false,
            recorder: RecorderInfo::default(),
            powerd_settings: Value::Null,
            cam_settings: Value::Null,
            watermark: None,
            video_changed: false,
            perf: crate::perf::Model::default(),
            navigation: true,
            nav: crate::navui::Model::default(),
            map: crate::navui::MapUi::default(),
            map_open: false,
            perf_hold_at: None,
            perf_hold_retry: None,
            perf_start_at: None,
            perf_note: None,
            perf_result_at: None,
            perf_kept: false,
            passphrase: None,
            pair_code: None,
            pair_ssid: None,
            pair_cancelled: false,
            clock: None,
            utc_offset_s: 0,
            boot: None,
            log: Vec::new(),
        };
        shell.use_language();
        shell
    }

    /// Puts the texts into the language of the settings.
    fn use_language(&mut self) {
        let lang = self.settings.language;
        if i18n::lang() != lang {
            // A message keeps the words it was made with, and their glyphs go with the language.
            self.stack.retain(|s| !matches!(s, Screen::Message { .. }));
        }
        if !i18n::set(lang) {
            self.note(format!(
                "language {}: no good pack, using English",
                lang.code()
            ));
        }
    }

    /// Reads the language pack camweb keeps, at the start and after it changed. Without a good
    /// one a language on the screen stays there until the next start.
    pub fn reload_language(&mut self) -> Result<(), &'static str> {
        let lang = self.settings.language;
        let r = i18n::reload(lang);
        let what = match &r {
            Ok(o) => format!("{} {:08x}, {} missing", o.lang.code(), o.id, o.missing),
            Err(why) => (*why).to_string(),
        };
        self.note(format!("language pack: {what}"));
        if r.is_ok_and(|o| o.lang == lang) {
            // A message keeps the words it was made with.
            self.stack.retain(|s| !matches!(s, Screen::Message { .. }));
            self.render();
        }
        r.map(|_| ())
    }

    /// Shows the DTT OS boot screen until the camera is recording (the camera binary calls this
    /// once at start; the simulator's `boot` step too). The start check follows it.
    pub fn show_boot(&mut self, now: Now) {
        self.now = now;
        self.boot = Some(Boot {
            since: now.mono_ms,
            ready_at: None,
        });
        self.note("boot screen".into());
        self.render();
    }

    /// The owner's start picture, shown instead of the boot screen. Before
    /// [`Shell::show_boot`]; it is dropped when the boot screen ends.
    pub fn set_start_picture(&mut self, p: Option<crate::startpic::StartPicture>) {
        self.comp.set_picture(p);
    }

    /// Whether the boot screen is up.
    pub fn booting(&self) -> bool {
        self.boot.is_some()
    }

    /// How long the boot screen has been up.
    fn boot_elapsed(&self) -> u64 {
        self.boot
            .map_or(0, |b| self.now.mono_ms.saturating_sub(b.since))
    }

    /// The boot steps, the progress line (0..1), the caption and whether the camera is ready.
    fn boot_view(
        &self,
    ) -> (
        [(crate::assets::Icon, crate::screens::Step); 8],
        f32,
        &'static str,
        bool,
    ) {
        use crate::screens::Step;
        let st = &self.status;
        let elapsed = self.boot_elapsed();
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
        let mut steps = crate::screens::BOOT_ICONS.map(|i| (i, Step::Later));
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

    /// Ends the boot screen once ready (after its minimum time), or at the time limit; the
    /// start check follows.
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
            self.begin_start_check();
        } else {
            self.boot = Some(Boot { ready_at, ..b });
        }
    }

    fn begin_start_check(&mut self) {
        self.start_until = Some(self.now.mono_ms + START_MS);
        self.refresh_powerd_settings();
        self.wake();
    }

    /// The top screen.
    pub fn screen(&self) -> &Screen {
        self.stack.last().unwrap_or(&Screen::Home)
    }

    /// How much the home screen shows now.
    pub fn mode(&self) -> Mode {
        if self.status.power.as_ref().and_then(|p| p.parking) == Some(true) {
            Mode::Parked
        } else if self.moving {
            Mode::Moving
        } else if self.start_until.is_some_and(|t| self.now.mono_ms < t) {
            Mode::Start
        } else {
            Mode::Stopped
        }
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

    /// The clock behind [`Now::mono_ms`], read when a slow control call returns. Without one
    /// (the simulator) calls take no time.
    pub fn set_clock(&mut self, ms: impl Fn() -> u64 + 'static) {
        self.clock_ms = Some(Box::new(ms));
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

    fn push(&mut self, s: Screen) {
        self.stack.push(s);
    }

    fn pop(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        }
    }

    fn set_top(&mut self, s: Screen) {
        if let Some(t) = self.stack.last_mut() {
            *t = s;
        }
    }

    fn message(&mut self, word: &str, line: &str, body: &[&str], auto_ms: Option<u64>) {
        let until = auto_ms.map(|ms| self.now.mono_ms + ms);
        self.push(Screen::Message {
            msg: Msg {
                word: word.into(),
                line: line.into(),
                body: body.iter().map(|s| s.to_string()).collect(),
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
            self.note(format!("settings save {}: {e}", p.display()));
            self.message(
                tr("NOT SAVED"),
                tr("The setting could not be saved."),
                &[],
                Some(RESULT_MS),
            );
        }
    }

    fn signal(&mut self, s: Signal, ms: u64) {
        self.signal = Some((s, self.now.mono_ms + ms));
        self.wake();
    }

    // ------------------------------------------------------------ inputs

    /// A key went down (`pressed`) or up.
    pub fn on_key(&mut self, key: Key, pressed: bool, now: Now) {
        self.on_key_at(key, pressed, now.mono_ms, now);
    }

    /// [`Shell::on_key`] for an event read late: the key moved at `at_ms`, not after `now`. How
    /// long it was held goes by that time, everything else by `now`. Else a tap during a slow
    /// control call becomes a long press, and a power tap the hold that switches off.
    pub fn on_key_at(&mut self, key: Key, pressed: bool, at_ms: u64, now: Now) {
        self.now = now;
        // Its release then finds no key down.
        if pressed && at_ms < self.keys_from {
            self.note(format!("key {key:?} pressed too early: ignored"));
            return;
        }
        // While moving every key saves the moment, even with the panel off (the Off view).
        let saves = self.overlay().is_none()
            && *self.screen() == Screen::Home
            && self.mode() == Mode::Moving
            && key != Key::Power;
        if pressed && !self.screen_on && !saves {
            // The first press only wakes the screen.
            self.wake();
            self.swallow = Some(key);
            self.render();
            return;
        }
        if !pressed && self.swallow == Some(key) {
            self.swallow = None;
            return;
        }
        self.last_input = now.mono_ms;
        for g in self.gestures.key(key, pressed, at_ms.min(now.mono_ms)) {
            self.on_gesture(g);
        }
        self.render();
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
        let was_parked = self.mode() == Mode::Parked;
        let was_done = self.perf.done();
        self.status.merge(data);
        self.perf.merge(data);
        self.nav_gps();
        if self.perf.done() && !was_done && !self.perf_result_fresh() {
            // The result as perfd's state says it (its event may have been missed).
            self.perf_result_at = Some(now.mono_ms);
        }
        if !before_shutdown && self.overlay() == Some(Overlay::Shutdown) {
            self.wake();
        }
        // A heat step up is the amber HOT banner for 4 s.
        let step = self.status.thermal.as_ref().map_or(0, |t| t.step);
        if step > self.heat_step && step >= 1 {
            self.note(format!("heat step {step}"));
            self.signal(Signal::Heat, HEAT_MS);
        }
        self.heat_step = step;
        let fault = self.not_recording();
        // recorderd says `slow` in place of `error` while both hold: not the end of the fault.
        let slow = fault.is_none()
            && self.fault == Some(CARD_ERROR)
            && self.status.sd.as_ref().is_some_and(|s| s.state == "slow");
        if fault != self.fault && !slow {
            self.fault = fault;
            self.dismissed = None;
            if fault.is_some() {
                // A new fault lights a dark panel.
                self.wake();
            }
        }
        if !was_parked && self.mode() == Mode::Parked {
            self.refresh_powerd_settings();
            self.wake();
        }
        self.boot_tick();
        self.render();
    }

    /// The supervisor's `status` (polled by the camera loop every few seconds): whether cardv
    /// was stopped for a test, and whether there is a live picture at all.
    pub fn on_supervisor(&mut self, st: &Value, uptime_s: Option<u64>, now: Now) {
        self.now = now;
        let mut info = RecorderInfo::from_status(st, uptime_s, now.mono_ms);
        // Keep the first sighting's time: the reply's age is rounded to seconds.
        if let (Some(old), Some(new)) = (&self.recorder.paused, &mut info.paused)
            && old.reason == new.reason
        {
            new.since_ms = old.since_ms;
        }
        if info.paused.is_some() != self.recorder.paused.is_some() {
            self.note(format!(
                "recorder {}",
                if info.paused.is_some() {
                    "paused (cardv stopped on request)"
                } else {
                    "back"
                }
            ));
            self.wake();
        }
        if info.switch_boot != self.recorder.switch_boot {
            // Another recorder: ask it for the picture again.
            self.video = None;
            self.picture_failed = false;
            self.rear_unsupported = false;
            self.inset_unsupported = false;
            self.note(format!(
                "live picture: {}",
                if info.switch_boot {
                    "recorderd"
                } else {
                    "cardv"
                }
            ));
        }
        self.recorder = info;
        self.recheck_picture();
        self.render();
    }

    /// A switch boot showing a picture asks recorderd for it again at each supervisor poll
    /// (quietly; recorderd makes no MI call for it). recorderd refuses a picture while its
    /// display reports a stall or has lost the preview (CAMERA-ISSUES R18); the views then go
    /// opaque, so the shell stays readable over a frozen picture and the menus keep working.
    fn recheck_picture(&mut self) {
        let Some(v) = self.video else { return };
        if !self.recorder.switch_boot
            || self.picture_failed
            || !self.video_ok
            || !self.screen_on
            || !v.picture()
        {
            return;
        }
        // Only recorderd's own refusal counts: a slow or lost reply (socket timeout) is tried
        // again at the next poll rather than taking the picture away for the rest of the boot.
        if let Ok(r) = self.ctl.ask(Service::Recorderd, v.cmd())
            && r["ok"] != true
        {
            // recorderd answers `{"error": {"code", "message"}}`.
            let code = r["error"]["code"]
                .as_str()
                .or_else(|| r["error"].as_str())
                .unwrap_or("refused");
            // The rear or the inset alone: `render` asks again and falls back to the front, as
            // at a layout change; only a refused front latches "no picture". The rear full
            // screen is refused for reasons of its own too (recorderd `--display-rear`: the
            // rear camera restarting, its preview failed), so any refusal of it counts here;
            // a display stall then refuses the front as well.
            if v == VideoLayout::Rear
                || code == "unsupported"
                    && matches!(v, VideoLayout::FrontRear | VideoLayout::FrontRearHigh)
            {
                self.video = None;
                return;
            }
            self.note(format!(
                "live picture: recorderd answered {} ({}) to {:?}; opaque views",
                code,
                r["error"]["message"]
                    .as_str()
                    .or_else(|| r["message"].as_str())
                    .unwrap_or(""),
                v.cmd()
            ));
            self.picture_failed = true;
            // `render` asks for `off` now that the views are opaque.
        }
    }

    /// A live Performance sample from perfd's feed. On the Live, Test and Laps views the speed
    /// and the running timer or lap clock are redrawn at once (only their widgets: the
    /// compositor sends just the changed rectangles); everywhere else samples wait for the
    /// second, as speed does on every other screen (PLAN §7 rule 2).
    pub fn on_perf_sample(&mut self, sample: &Value, now: Now) {
        self.now = now;
        if self.perf.on_sample(sample) && self.perf_realtime() {
            self.render();
        }
    }

    /// Whether the top screen shows Performance values in real time.
    fn perf_realtime(&self) -> bool {
        use crate::perf::View;
        self.screen_on
            && matches!(
                self.screen(),
                Screen::Performance(View::Live | View::Test | View::Laps)
            )
    }

    /// A feed went away: forget its section, so no stale value stays on screen.
    pub fn forget(&mut self, section: &str) {
        self.status.clear(section);
        if section == "performance" {
            self.perf.forget();
        }
        if section == "gps" {
            self.nav.forget();
        }
        if section == "nav" {
            self.map.guide = None;
        }
    }

    /// An event from a local service (API §5.3 `data`).
    pub fn on_event(&mut self, ev: &Value, now: Now) {
        self.now = now;
        if self.perf.on_event(ev) {
            self.perf_result_at = Some(now.mono_ms);
            if matches!(self.screen(), Screen::Performance(_)) {
                self.wake();
            }
        }
        let echo = self
            .last_mark_ms
            .is_some_and(|t| now.mono_ms.saturating_sub(t) < MARK_ECHO_MS);
        let kind = ev["kind"].as_str().unwrap_or("");
        if matches!(kind, "gsensor" | "moment_marked") {
            self.remember_clips(&ev["clip_ids"]);
        }
        match kind {
            // recorderd names the clips it saved; none: the owner's share of the card is full.
            "gsensor" if ev["clip_ids"].as_array().is_some_and(Vec::is_empty) => {
                self.no_event_space();
            }
            "gsensor" => self.saved_signal(Saved::Impact),
            // A mark made here comes back from the recorder; a mark from the app is new.
            "moment_marked" => {
                let own = ev["moment_id"]
                    .as_u64()
                    .and_then(|id| self.pending_marks.iter().position(|p| *p == id));
                if let Some(i) = own {
                    self.pending_marks.remove(i);
                } else if !echo {
                    self.saved_signal(Saved::Mark);
                }
            }
            "clip_saved" if ev["category"] == "Photo" => {
                self.photo_note = Some((tx("saved"), now.mono_ms + NOTE_MS));
            }
            "clip_saved" if ev["category"] == "Event" => {
                let recent = self
                    .saved
                    .last()
                    .is_some_and(|(t, _)| now.unix_s - t < EVENT_ECHO_S);
                let known = self.moment_clips.iter().any(|c| ev["clip_id"] == **c);
                if !recent && !known {
                    self.saved_signal(Saved::Event);
                }
            }
            "power" if ev["change"] == "battery_low" => {
                self.message(
                    tr("BATTERY LOW"),
                    tr("The camera battery is low."),
                    &[],
                    Some(RESULT_MS),
                );
            }
            // `heat` and `storage` have nothing of their own to show, so they do not light the
            // panel: a heat step up and a card fault do, from the status (`on_status`).
            _ => {}
        }
        self.render();
    }

    /// camweb rewrote its display file.
    /// The zone file's offset (`None`: no file yet, a camera never set by a phone: UTC). The
    /// clock shows it at once.
    pub fn set_utc_offset(&mut self, offset_s: Option<i64>) {
        let off = offset_s.unwrap_or(0);
        if off != self.utc_offset_s {
            self.utc_offset_s = off;
            self.clock = clock_text(self.local_s(self.now.unix_s));
        }
    }

    /// Local wall time (Unix seconds shifted by the zone) of the UTC instant `utc_s`.
    fn local_s(&self, utc_s: i64) -> i64 {
        utc_s + self.utc_offset_s
    }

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
            self.push(Screen::Pairing { show_code: true });
            self.wake();
        }
        if self.df.pairing.state == "closing"
            && was_state == "open"
            && final_state(&approval).is_none()
        {
            // camweb without the approval step: closing means a phone confirmed.
            self.close_pairing_screens();
            self.message(
                tr("PAIRED"),
                tr("The phone can now use the camera."),
                &[],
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
                    tr("CLOSED"),
                    tr("Pairing closed."),
                    &[tr("The code expired or there were too many tries.")],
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
            self.stack.push(Screen::Home);
        }
        self.stack.len() != n
    }

    fn pairing_result(&mut self, a: &Approval) {
        let name = views::name(&a.client_name);
        match a.state.as_str() {
            "approved" => self.message(
                tr("PAIRED"),
                &format!("“{name}”"),
                &[tr("The phone can now use the camera.")],
                Some(RESULT_MS),
            ),
            "denied" => self.message(
                tr("NOT PAIRED"),
                &format!("“{name}”"),
                &[tr("It was not allowed.")],
                Some(RESULT_MS),
            ),
            _ => self.message(
                tr("TIMED OUT"),
                tr("Nobody pressed a key in time."),
                &[tr("Pair again from the phone.")],
                Some(RESULT_MS),
            ),
        }
    }

    /// Advances timers (gestures, signals, messages); call at [`Shell::next_deadline`].
    pub fn on_timer(&mut self, now: Now) {
        // Not judged by `self.now`: a key, a feed line or the supervisor's reply handled in the
        // same pass has moved it into this second already.
        let second = Some(now.mono_ms / 1000);
        let new_second = second != self.last_second;
        self.last_second = second;
        self.now = now;
        for g in self.gestures.tick(now.mono_ms) {
            self.on_gesture(g);
        }
        if new_second {
            self.on_second();
        }
        if self.signal.is_some_and(|(_, t)| now.mono_ms >= t) {
            self.signal = None;
        }
        if self.photo_note.is_some_and(|(_, t)| now.mono_ms >= t) {
            self.photo_note = None;
        }
        if self.rear_note.is_some_and(|(_, t)| now.mono_ms >= t) {
            self.rear_note = None;
        }
        if self.perf_note.is_some_and(|(_, t)| now.mono_ms >= t) {
            self.perf_note = None;
        }
        if self.start_until.is_some_and(|t| now.mono_ms >= t) {
            self.start_until = None;
        }
        if let Some(Screen::Message { until: Some(t), .. }) = self.stack.last()
            && now.mono_ms >= *t
        {
            self.pop();
        }
        self.boot_tick();
        self.render();
    }

    /// Once a second: clock and speed are sampled here only (PLAN §7 rule 2), and the car's
    /// state follows the speed.
    fn on_second(&mut self) {
        self.shown_speed = self
            .status
            .gps
            .as_ref()
            .filter(|g| g.fix == "2d" || g.fix == "3d")
            .and_then(|g| g.speed_mps);
        self.clock = clock_text(self.local_s(self.now.unix_s));
        let fast = self.shown_speed.is_some_and(|v| v > MOVING_MPS);
        if fast {
            self.slow_since = None;
            if !self.moving {
                self.moving = true;
                self.start_until = None;
                self.note("moving".into());
                // Detail goes away while moving; windows camweb opened stay, and so does
                // Performance while a test or lap session runs (a 0–100 run starts by moving).
                let perf = self.perf_busy();
                // Navigation is for driving: its screens stay.
                self.stack.retain(|s| {
                    matches!(
                        s,
                        Screen::Home | Screen::Pairing { .. } | Screen::Login | Screen::Nav(_)
                    ) || (perf && matches!(s, Screen::Performance(_)))
                });
                if perf && self.perf_shown() {
                    self.perf_kept = true;
                    self.note("moving: Performance stays (test or lap session)".into());
                }
            }
        } else if self.moving {
            let since = *self.slow_since.get_or_insert(self.now.mono_ms);
            if self.now.mono_ms.saturating_sub(since) >= STOP_MS {
                self.moving = false;
                self.slow_since = None;
                self.note("stopped".into());
                self.wake();
            }
        }
        self.perf_release_if_idle();
        self.perf.second();
        self.perf_hold();
    }

    /// A Performance screen is open (on top, or under a message).
    fn perf_shown(&self) -> bool {
        self.stack
            .iter()
            .any(|s| matches!(s, Screen::Performance(_)))
    }

    /// The newest Performance result is younger than [`PERF_RESULT_KEEP_MS`].
    fn perf_result_fresh(&self) -> bool {
        self.perf_result_at
            .is_some_and(|t| self.now.mono_ms.saturating_sub(t) < PERF_RESULT_KEEP_MS)
    }

    /// Performance is busy: a test armed, waiting or timing, a lap session open, or a fresh
    /// result. Its screens then stay through the driving rules: the car moving does not close
    /// them, so neither the driving view's screen-off timer nor the Off view takes the panel
    /// (a Performance screen keeps the panel on, [`Shell::wanted_on`]).
    fn perf_busy(&self) -> bool {
        self.perf.active() || self.perf_result_fresh()
    }

    /// Performance screens kept through a moving start close once Performance is not busy and
    /// the car still moves, as they would have when it started moving: the driving view and its
    /// screen-off timer take over. A test still set up is cancelled, as Back would.
    fn perf_release_if_idle(&mut self) {
        if !self.perf_kept {
            return;
        }
        if !self.moving || !self.perf_shown() {
            // Stopped (the driving rules no longer close screens) or the owner left.
            self.perf_kept = false;
            return;
        }
        if self.perf_busy() {
            return;
        }
        self.perf_kept = false;
        self.note("Performance idle while moving: the driving view".into());
        let test = self
            .stack
            .contains(&Screen::Performance(crate::perf::View::Test));
        if test && self.perf.test_armed() {
            let _ = self.call(Service::Perfd, "cancel");
        }
        self.stack.retain(|s| !matches!(s, Screen::Performance(_)));
    }

    /// While a Performance screen shows, perfd keeps the GPS at 10 Hz (`hold`, renewed every
    /// 10 s for 30 s); leaving lets it go back to the recorder's rate. The hold is also what
    /// keeps an on-demand perfd running (services.toml: it exits 120 s after the last hold,
    /// test or lap session). When perfd does not answer, the supervisor is asked to start it
    /// (`start:perfd`; the shell runs as root, which the supervisor lets do anything), at most
    /// every [`PERF_START_RETRY_MS`], and the hold is tried again every [`PERF_HOLD_RETRY_MS`].
    fn perf_hold(&mut self) {
        let on = matches!(self.screen(), Screen::Performance(_)) && self.screen_on;
        let now = self.now.mono_ms;
        match (on, self.perf_hold_at) {
            (true, Some(t)) if now.saturating_sub(t) < 10_000 => {}
            (true, _) => {
                if self.perf_hold_retry.is_some_and(|r| now < r) {
                    return;
                }
                if self.call(Service::Perfd, "hold shell 30").is_ok() {
                    self.perf_hold_at = Some(now);
                    self.perf_hold_retry = None;
                    return;
                }
                self.perf_hold_at = None;
                self.perf_hold_retry = Some(now + PERF_HOLD_RETRY_MS);
                if self
                    .perf_start_at
                    .is_none_or(|t| now.saturating_sub(t) >= PERF_START_RETRY_MS)
                {
                    self.perf_start_at = Some(now);
                    let _ = self.call(Service::Supervisor, START_PERFD);
                }
            }
            (false, Some(_)) => {
                self.perf_hold_at = None;
                let _ = self.call(Service::Perfd, "release shell");
            }
            (false, None) => self.perf_hold_retry = None,
        }
    }

    /// Carries out what a Performance key asked for.
    fn perf_effects(&mut self, effects: Vec<crate::perf::Effect>) {
        use crate::perf::{Effect, View};
        let until = self.now.mono_ms + NOTE_MS;
        for e in effects {
            match e {
                Effect::Send { cmd, ok } => match self.call(Service::Perfd, &cmd) {
                    Ok(_) => {
                        if let Some(n) = ok {
                            self.perf_note = Some((n, until));
                        }
                    }
                    Err(code) => {
                        self.perf_note = Some((crate::perf::error_text(&code), until));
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
                        self.perf_note = Some((crate::perf::error_text(&code), until));
                    }
                },
            }
        }
        self.perf_hold();
    }

    /// The next time [`Shell::on_timer`] must run (monotonic ms).
    pub fn next_deadline(&self) -> u64 {
        let next_second = (self.now.mono_ms / 1000 + 1) * 1000;
        [
            self.gestures.next_deadline(),
            self.signal.map(|s| s.1),
            self.photo_note.map(|n| n.1),
            self.rear_note.map(|n| n.1),
            self.perf_note.map(|n| n.1),
            self.start_until,
            // A map picture is being drawn: look for it soon.
            self.map.pending().then_some(self.now.mono_ms + 40),
        ]
        .into_iter()
        .flatten()
        .filter(|t| *t > self.now.mono_ms)
        .fold(next_second, u64::min)
    }

    // ------------------------------------------------------------ gestures

    /// Why nothing is being recorded, when that is so (the hazard screen).
    fn not_recording(&self) -> Option<&'static str> {
        if self.boot.is_some() {
            return None;
        }
        match self.status.sd.as_ref().map(|s| s.state.as_str()) {
            Some("missing") => return Some(tx("No card")),
            Some("error") => return Some(CARD_ERROR),
            Some("full") => return Some(tx("Card full")),
            Some("needs_format") => return Some(tx("Card needs formatting")),
            _ => {}
        }
        // Parked, the recorder may rest on purpose (parking guard).
        if self.mode() == Mode::Parked {
            return None;
        }
        match self.status.recording.as_ref().map(|r| r.state.as_str()) {
            Some("stopped") => Some(tx("Recording stopped")),
            Some("error") => Some(tx("Recorder error")),
            _ => None,
        }
    }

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
        if self.recorder.paused.is_some() {
            return Some(Overlay::Paused);
        }
        if let Some(r) = self.not_recording()
            && self.dismissed != Some(r)
        {
            return Some(Overlay::NotRecording(r));
        }
        if let Some(s) = self.hold_s
            && *self.screen() == Screen::Home
        {
            return Some(Overlay::Hold(s));
        }
        None
    }

    /// The event shown as a banner over the screen (SAVED, HOT): not under a whole-screen
    /// overlay, and only until its time is up. The screen under it keeps its keys and picture.
    fn banner(&self) -> Option<Signal> {
        let (s, t) = self.signal?;
        (self.now.mono_ms < t && self.overlay().is_none()).then_some(s)
    }

    fn on_gesture(&mut self, g: Gesture) {
        self.note(format!("gesture {g:?}"));
        // Holding the power key switches the camera off through powerd, on any screen (the stock
        // UI switched off on a press of it; a short press here only turns the screen off).
        // The first report at or past 3 s counts: a slow control call can skip the third second.
        match g {
            Gesture::Holding(Key::Power, s) if s >= POWER_OFF_HOLD_S && !self.power_off_sent => {
                self.power_off_sent = true;
                let _ = self.call(Service::Powerd, "shutdown");
                return;
            }
            Gesture::Released(Key::Power) => self.power_off_sent = false,
            _ => {}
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
                self.begin_start_check();
                return;
            }
            Some(Overlay::Paused) => {
                // Stays while cardv is stopped: no recorder to take a photo or a mark. Only
                // the power key (screen off) does anything.
                if g != Gesture::Short(Key::Power) {
                    return;
                }
            }
            Some(Overlay::NotRecording(r)) => {
                // Until a key press (`Dots-NotRecording`); it comes back for a new reason.
                if let Gesture::Short(k) = g {
                    self.dismissed = Some(r);
                    if k != Key::Power {
                        return;
                    }
                    // The power key also puts the panel out (below), now: not after a banner
                    // that waited under the hazard. The recorder may still record (`error`), so
                    // the hazard is closed, not hidden: on the dark panel the next key while
                    // moving saves the moment.
                    self.signal = None;
                }
            }
            Some(Overlay::Hold(_)) | None => {}
        }
        // A key clears an event banner and does what it does on the screen under it.
        if self.banner().is_some()
            && let Gesture::Short(k) = g
            && k != Key::Power
        {
            self.signal = None;
        }
        if let Gesture::Short(Key::Power) = g {
            self.force_off = true;
            return;
        }
        let k = match g {
            Gesture::Short(k) => Some(k),
            _ => None,
        };
        match self.screen().clone() {
            Screen::Home => self.home_gesture(g),
            Screen::Menu(m) => {
                if let Some(i) = k.and_then(key_index) {
                    let act = self.menu(m).cols[i].as_ref().map(|c| c.1.clone());
                    if let Some(a) = act {
                        self.act(a);
                    }
                }
            }
            Screen::Pairing { show_code } => match k {
                Some(Key::K1) if self.df.pairing.qr.is_some() || !show_code => {
                    if show_code && self.passphrase.is_none() {
                        self.fetch_passphrase();
                    }
                    self.set_top(Screen::Pairing {
                        show_code: !show_code,
                    });
                }
                Some(Key::K4) => {
                    self.pair_cancelled = true;
                    let _ = self.call(Service::Camweb, "pair-close");
                    self.close_pairing_screens();
                }
                _ => {}
            },
            Screen::Login => {
                if k == Some(Key::K4) {
                    let _ = self.call(Service::Camweb, "login-close");
                    self.stack.retain(|s| *s != Screen::Login);
                }
            }
            Screen::Wifi { show_password } => match k {
                Some(Key::K1) => {
                    if !show_password {
                        // Asked each time: a factory reset from the app changes it.
                        self.fetch_passphrase();
                    }
                    self.set_top(Screen::Wifi {
                        show_password: !show_password,
                    });
                }
                Some(Key::K2) => self.act(Act::LoginOpen),
                Some(Key::K4) => {
                    self.passphrase = None;
                    self.pop();
                }
                _ => {}
            },
            Screen::Phones { items, sel } => match k {
                Some(Key::K1) if items.len() > 1 => self.set_top(Screen::Phones {
                    sel: (sel + 1) % items.len(),
                    items,
                }),
                Some(Key::K2) => {
                    if let Some(c) = items.get(sel) {
                        self.push(Screen::Confirm(Confirm::Revoke(c.clone())));
                    }
                }
                Some(Key::K3) => self.push(Screen::Confirm(Confirm::ForgetAll)),
                Some(Key::K4) => self.pop(),
                _ => {}
            },
            Screen::Confirm(c) => match k {
                Some(Key::K1) => self.pop(),
                Some(Key::K4) => {
                    self.pop();
                    match c {
                        Confirm::Revoke(cl) => self.revoke(&cl),
                        Confirm::ForgetAll => self.forget_all(),
                    }
                }
                _ => {}
            },
            Screen::Message { .. } | Screen::Info(_) => {
                if k == Some(Key::K4) {
                    self.pop();
                }
            }
            Screen::Wait => {}
            Screen::Performance(v) => {
                let unit = self.settings.speed_unit;
                let e = match g {
                    Gesture::Short(k) => crate::perf::on_key(&v, k, false, &self.perf, unit),
                    Gesture::Long(k) => crate::perf::on_key(&v, k, true, &self.perf, unit),
                    _ => Vec::new(),
                };
                self.perf_effects(e);
            }
            Screen::Nav(v) => {
                let e = match g {
                    Gesture::Short(k) => crate::navui::on_key(v, k, false),
                    Gesture::Long(k) => crate::navui::on_key(v, k, true),
                    _ => Vec::new(),
                };
                self.nav_effects(e);
            }
            // Any key goes back to the front (a hold too; its release is not a key).
            Screen::Rear => {
                if matches!(g, Gesture::Short(_) | Gesture::Long(_)) {
                    self.pop();
                }
            }
            Screen::Aim { rear } => match k {
                Some(Key::K1) if rear => self.set_top(Screen::Aim { rear: false }),
                Some(Key::K2) if !rear && self.rear_offered() && self.video_ok => {
                    self.set_top(Screen::Aim { rear: true })
                }
                Some(Key::K4) => self.pop(),
                _ => {}
            },
        }
    }

    fn home_gesture(&mut self, g: Gesture) {
        let s10 = self.settings.forget_all_hold;
        let s10_key = self.settings.forget_all_key;
        match g {
            Gesture::Holding(k, s) if s10 && k == s10_key => self.hold_s = Some(s),
            Gesture::Released(_) => self.hold_s = None,
            Gesture::Hold10(k) if s10 && k == s10_key => {
                self.hold_s = None;
                self.forget_all();
            }
            // The rear viewer: hold PHOTO (unless S10 holds that key).
            Gesture::Long(Key::K1)
                if self.mode() == Mode::Stopped && !(s10 && s10_key == Key::K1) =>
            {
                self.open_rear();
            }
            // Navigation in one press: hold MENU.
            Gesture::Long(Key::K4) if self.mode() == Mode::Stopped && self.navigation => {
                self.open_nav()
            }
            Gesture::Short(k) => match (self.mode(), k) {
                // Any key goes on to the driving screen.
                (Mode::Start, _) => self.start_until = None,
                (Mode::Moving, _) => self.save_moment(),
                (Mode::Stopped, Key::K1) => self.photo(),
                (Mode::Stopped, Key::K2) => self.save_moment(),
                (Mode::Stopped, Key::K3) => self.toggle_mic(),
                (Mode::Stopped | Mode::Parked, Key::K4) => self.open_menu(),
                (Mode::Parked, Key::K3) if !self.powerd_settings.is_null() => {
                    self.act(Act::PowerdBool("parking.enabled"))
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Opens navigation over the driving screen (menus under it close).
    fn open_nav(&mut self) {
        self.stack
            .retain(|s| !matches!(s, Screen::Menu(_) | Screen::Nav(_)));
        self.push(Screen::Nav(crate::navui::View::Map));
    }

    /// Whether the navigation add-on is on the camera (docs/NAVIGATION.md "An add-on"). Without
    /// it nothing of navigation shows: no hint at the key, no screens.
    pub fn set_navigation(&mut self, on: bool) {
        if self.navigation == on {
            return;
        }
        self.navigation = on;
        if !on {
            self.stack.retain(|s| !matches!(s, Screen::Nav(_)));
        }
    }

    /// Gives the map screen its drawer (the camera: a thread that asks navd).
    pub fn set_map_engine(&mut self, e: crate::mapview::Engine) {
        self.map.set_engine(e);
    }

    /// Whether the map view is what the panel shows.
    fn map_shown(&self) -> bool {
        self.overlay().is_none() && matches!(self.screen(), Screen::Nav(crate::navui::View::Map))
    }

    /// Keeps the map picture going while it shows; frees it when it does not.
    fn map_tick(&mut self, panel_on: bool) {
        if panel_on && self.map_shown() {
            let night = self.night();
            self.map
                .tick(&self.nav, night, self.now.mono_ms, &mut self.comp);
            self.map_open = true;
        } else if self.map_open {
            self.map_open = false;
            self.map.close(&mut self.comp);
        }
    }

    /// The `gps` section as the navigation screens use it.
    fn nav_gps(&mut self) {
        match &self.status.gps {
            Some(g) => {
                let fix = (g.fix == "2d" || g.fix == "3d") && g.lat.is_some();
                let pos = g
                    .lat
                    .zip(g.lon)
                    .map(|(lat, lon)| dtt_nav::geo::Pt::from_deg(lat, lon));
                self.nav.on_gps(fix, pos, g.speed_mps, g.heading_deg);
            }
            None => self.nav.forget(),
        }
        self.map.guide = self.status.nav.as_ref().map(|n| crate::navui::Guide {
            state: n.state.clone(),
            turn: n.turn.clone(),
            exit: n.exit,
            dist_m: n.dist_m,
            road: dtt_nav::format::Name::parse(&n.road)
                .pick(|c| crate::mapview::label_size(c.encode_utf8(&mut [0; 4]), 0).is_some())
                .to_string(),
            left_m: n.left_m,
            left_s: n.left_s,
            route: n.route,
        });
    }

    /// Carries out what a navigation key asked for.
    fn nav_effects(&mut self, effects: Vec<crate::navui::Effect>) {
        use crate::navui::Effect;
        for e in effects {
            match e {
                Effect::Show(v) => self.set_top(Screen::Nav(v)),
                Effect::Close => self.stack.retain(|s| !matches!(s, Screen::Nav(_))),
                Effect::Zoom(closer) => self.map.step_zoom(closer),
                Effect::AutoZoom => self.map.zoom = None,
                Effect::ToggleNorth => self.map.north_up = !self.map.north_up,
            }
        }
    }

    fn open_menu(&mut self) {
        self.refresh_powerd_settings();
        self.refresh_cam_settings();
        self.push(Screen::Menu(Menu::Root));
    }

    fn rear_ok(&self) -> bool {
        self.status
            .cameras
            .as_ref()
            .is_some_and(|c| c.rear.state == "ok")
    }

    /// The rear picture can be asked for: a rear signal, and the recorder did not say it cannot
    /// show one.
    fn rear_offered(&self) -> bool {
        self.rear_ok() && !self.rear_unsupported
    }

    /// Why the rear viewer cannot show now, if it cannot (the PHOTO key's note).
    fn rear_refusal(&self) -> Option<&'static str> {
        if !self.rear_ok() {
            Some(tx("no rear signal"))
        } else if self.rear_unsupported {
            Some(tx("not available yet"))
        } else if self.no_picture() {
            Some(tx("no live picture"))
        } else if self.live_off() {
            Some(tx("off for heat"))
        } else {
            None
        }
    }

    /// Hold PHOTO on the Stopped screen: the rear camera full screen, or a note under the key
    /// saying why not (no video layout is asked for then).
    fn open_rear(&mut self) {
        match self.rear_refusal() {
            Some(why) => self.rear_note = Some((why, self.now.mono_ms + NOTE_MS)),
            None => {
                self.rear_note = None;
                self.push(Screen::Rear);
            }
        }
        self.wake();
    }

    /// The rear viewer closes when it cannot stay: the car moves (the driving view chosen takes
    /// over, as `driving_view` and `driving_keys` say), parking, the rear signal lost, heat
    /// taking the live picture away. A signal on top only covers it for a while.
    fn close_rear_if_unfit(&mut self) {
        if *self.screen() != Screen::Rear {
            return;
        }
        let why = if self.mode() != Mode::Stopped {
            None
        } else if let Some(why) = self.rear_refusal() {
            Some(why)
        } else {
            return;
        };
        self.stack.retain(|s| *s != Screen::Rear);
        if let Some(why) = why {
            self.rear_note = Some((why, self.now.mono_ms + NOTE_MS));
        }
    }

    /// The recorder refused the rear picture: back to the front, a note why; `unsupported`
    /// (recorderd until the rear is traced) is remembered for this recorder, and never stands
    /// for "no picture at all" ([`Shell::no_picture`]).
    fn rear_refused(&mut self, e: &str) {
        if e == "unsupported" {
            if !self.rear_unsupported {
                self.note("rear picture: the recorder cannot show it yet".into());
            }
            self.rear_unsupported = true;
        }
        self.stack.retain(|s| *s != Screen::Rear);
        if let Some(Screen::Aim { rear: true }) = self.stack.last() {
            self.set_top(Screen::Aim { rear: false });
        }
        let why = if e == "unsupported" {
            tx("not available yet")
        } else {
            tx("no picture")
        };
        self.rear_note = Some((why, self.now.mono_ms + NOTE_MS));
    }

    fn no_event_space(&mut self) {
        self.message(
            tr("NOT SAVED"),
            tr("No space left for event clips."),
            &[tr("Recording goes on as before.")],
            Some(RESULT_MS),
        );
    }

    /// Mark this moment: the white SAVED banner when the recorder took it.
    fn save_moment(&mut self) {
        match self.call(Service::Recorderd, "mark") {
            Ok(v) => {
                match v["moment_id"].as_u64() {
                    Some(id) => self.pending_marks.push(id),
                    None => self.last_mark_ms = Some(self.now.mono_ms),
                }
                self.saved_signal(Saved::Mark);
            }
            // The owner keeps old event clips, and their share of the card is full.
            Err(e) if e == "event_space_full" => self.no_event_space(),
            Err(_) => self.message(
                tr("NOT SAVED"),
                tr("The recorder did not answer."),
                &[tr("Recording goes on as before.")],
                Some(RESULT_MS),
            ),
        }
    }

    /// Keeps the clip ids of a saved moment, the newest [`MOMENT_CLIPS`] of them: the last of
    /// its clips can close minutes after it.
    fn remember_clips(&mut self, ids: &Value) {
        for id in ids.as_array().into_iter().flatten() {
            if let Some(id) = id.as_str() {
                self.moment_clips.push(id.to_owned());
            }
        }
        let old = self.moment_clips.len().saturating_sub(MOMENT_CLIPS);
        self.moment_clips.drain(..old);
    }

    fn saved_signal(&mut self, what: Saved) {
        let at = self.now.unix_s;
        self.saved.push((at, what));
        if self.saved.len() > 200 {
            self.saved.remove(0);
        }
        self.signal(Signal::Saved { at, what }, SAVED_MS);
    }

    fn photo(&mut self) {
        let note = match self.call(Service::Recorderd, "photo") {
            Ok(_) => tx("taking"),
            Err(_) => tx("failed"),
        };
        self.photo_note = Some((note, self.now.mono_ms + NOTE_MS));
    }

    fn toggle_mic(&mut self) {
        let on = self.mic() == Some(true);
        let cmd = if on { "mic off" } else { "mic on" };
        if self.call(Service::Recorderd, cmd).is_err() {
            self.message(
                tr("NOT CHANGED"),
                tr("The recorder did not answer."),
                &[],
                Some(RESULT_MS),
            );
        }
    }

    /// The microphone: the recorder's word, else camweb's setting.
    fn mic(&self) -> Option<bool> {
        self.status
            .recording
            .as_ref()
            .and_then(|r| r.audio)
            .or_else(|| match self.cam_settings["ApkSetMic"].as_str() {
                Some("ON") => Some(true),
                Some("OFF") => Some(false),
                _ => None,
            })
    }

    /// camweb can take seconds to answer (it asks netd). Until then the screen says so, and what
    /// was pressed meanwhile does not close the page with the answer before it is read.
    fn forget_all(&mut self) {
        self.push(Screen::Wait);
        self.wake();
        self.render();
        let answer = self.call(Service::Camweb, "forget-all");
        self.pop();
        self.passphrase = None;
        match answer {
            Ok(v) => {
                let n = v["revoked"].as_u64().unwrap_or(0);
                let line = trn(
                    n,
                    "{0} phone or browser signed out.",
                    "{0} phones and browsers signed out.",
                    &[],
                );
                self.stack.retain(|s| !matches!(s, Screen::Phones { .. }));
                let wifi: &[&str] = if v["rotated"] == true {
                    &[
                        tr("The Wi-Fi password changed."),
                        tr("Pair each phone again."),
                    ]
                } else {
                    &[
                        tr("The Wi-Fi password did not change."),
                        tr("To change it, do Forget all again."),
                    ]
                };
                self.message(tr("FORGOTTEN"), &line, wifi, None);
            }
            Err(e) => {
                let e = views::untrusted(&e);
                self.message(
                    tr("FAILED"),
                    tr("Forget all did not finish. Try again."),
                    &[tr("The Wi-Fi password may not have changed."), &e],
                    None,
                )
            }
        }
        self.render();
        self.keys_from = self.clock_ms.as_ref().map_or(self.now.mono_ms, |ms| ms());
    }

    fn revoke(&mut self, c: &Client) {
        let name = views::name(&c.name);
        match self.call(Service::Camweb, &format!("revoke {}", c.kid)) {
            Ok(_) => {
                self.refresh_clients();
                self.message(
                    tr("REMOVED"),
                    &format!("“{name}”"),
                    &[tr("It can no longer use the camera.")],
                    Some(RESULT_MS),
                );
            }
            Err(e) => {
                let e = views::untrusted(&e);
                self.message(tr("FAILED"), tr("It could not be removed."), &[&e], None)
            }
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
                if let Screen::Phones { items: old, sel } = s {
                    *sel = (*sel).min(items.len().saturating_sub(1));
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
            .and_then(|v| v["passphrase"].as_str().map(str::to_string));
    }

    fn refresh_powerd_settings(&mut self) {
        self.powerd_settings = self
            .call(Service::Powerd, "settings")
            .map(|v| v["settings"].clone())
            .unwrap_or(Value::Null);
    }

    /// camweb's camera settings (`settings`: nvconf values such as `VideoClipTime`).
    fn refresh_cam_settings(&mut self) {
        self.cam_settings = self
            .call(Service::Camweb, "settings")
            .map(|v| v["values"].clone())
            .unwrap_or(Value::Null);
    }

    fn act(&mut self, a: Act) {
        match a {
            Act::None => {}
            Act::Back => self.pop(),
            Act::Close => self.stack.truncate(1),
            Act::Open(m) => {
                if matches!(m, Menu::Parking | Menu::CameraMore | Menu::Root) {
                    self.refresh_powerd_settings();
                }
                if matches!(
                    m,
                    Menu::Camera | Menu::CameraMore | Menu::Front | Menu::OnVideo
                ) {
                    self.refresh_cam_settings();
                }
                if m == Menu::OnVideo {
                    self.watermark = self
                        .call(Service::Camweb, "watermark")
                        .ok()
                        .and_then(|v| v["on"].as_bool());
                }
                self.push(Screen::Menu(m));
            }
            Act::Info(i) => self.push(Screen::Info(i)),
            Act::Setting(id, v) => self.cam_set(id, v),
            Act::CycleSetting(id, values) => {
                // Options as text: cardv's strings, recorderd's numbers (clip_length_s).
                let cur = match &self.cam_settings[id] {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    v => v.to_string(),
                };
                let i = values
                    .iter()
                    .position(|v| **v == cur)
                    .map_or(0, |i| (i + 1) % values.len());
                self.cam_set(id, values[i]);
            }
            Act::Watermark => match self.logo_on() {
                // recorderd draws the burn-in itself and applies it at once.
                Some(on) if self.recorderd_settings() => {
                    self.cam_set("burnin_logo", if on { "OFF" } else { "ON" });
                }
                Some(on) => self.set_watermark(!on),
                None => {}
            },
            Act::ToggleCam(id) => {
                if let Some(on) = self.cam_settings[id].as_bool() {
                    self.cam_set(id, if on { "OFF" } else { "ON" });
                }
            }
            Act::Performance => {
                self.push(Screen::Performance(crate::perf::View::Live));
                self.perf_hold();
            }
            Act::CycleStamp => {
                if let Some(i) = self.stamp() {
                    let (speed, place) = STAMPS[(i + 1) % STAMPS.len()].1;
                    let word = |on: bool| if on { "ON" } else { "OFF" };
                    let (speed_id, place_id) = self.stamp_ids();
                    match self.call(
                        Service::Camweb,
                        &format!("setting {speed_id} {}", word(speed)),
                    ) {
                        Ok(_) => {
                            // cardv takes the stamps at its next start; recorderd at once.
                            self.video_changed |= !self.recorderd_settings();
                            self.cam_set(place_id, word(place));
                        }
                        Err(e) => self.not_changed(&e),
                    }
                    self.refresh_cam_settings();
                }
            }
            Act::PowerdBool(id) => {
                let cur = self.powerd_settings[id].as_bool().unwrap_or(false);
                self.powerd_set(id, json!(!cur));
            }
            Act::PowerdCycle(id, steps) => {
                let cur = self.powerd_settings[id].as_i64().unwrap_or(steps[0]);
                let i = steps
                    .iter()
                    .position(|s| *s == cur)
                    .map_or(0, |i| (i + 1) % steps.len());
                self.powerd_set(id, json!(steps[i]));
            }
            Act::AccWired => {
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
            Act::PairOpen => match self.call(Service::Camweb, "pair-open") {
                Ok(v) => {
                    self.pair_code = v["code"].as_str().map(str::to_string);
                    // camweb's reply carries the network for the code view (camweb ctl.rs).
                    self.pair_ssid = v["ssid"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    self.passphrase = v["passphrase"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    self.pair_cancelled = false;
                    if !self
                        .stack
                        .iter()
                        .any(|s| matches!(s, Screen::Pairing { .. }))
                    {
                        self.push(Screen::Pairing { show_code: true });
                    }
                }
                Err(e) => {
                    let e = views::untrusted(&e);
                    self.message(
                        tr("NOT AVAILABLE"),
                        tr("Pairing did not open."),
                        &[&e],
                        None,
                    )
                }
            },
            Act::Wifi => self.push(Screen::Wifi {
                show_password: false,
            }),
            Act::Phones => match self.fetch_clients() {
                Some(items) => self.push(Screen::Phones { items, sel: 0 }),
                None => self.message(tr("NOT AVAILABLE"), tr("camweb did not answer."), &[], None),
            },
            Act::LoginOpen => match self.call(Service::Camweb, "login-open") {
                Ok(_) => {
                    if !self.stack.contains(&Screen::Login) {
                        self.push(Screen::Login);
                    }
                }
                Err(e) => {
                    let e = views::untrusted(&e);
                    self.message(
                        tr("NOT AVAILABLE"),
                        tr("Browser sign-in did not open."),
                        &[&e],
                        None,
                    )
                }
            },
            Act::ToggleS10 => {
                self.settings.forget_all_hold = !self.settings.forget_all_hold;
                self.save_settings();
            }
            Act::CycleView => {
                let all = DrivingView::ALL;
                let i = all
                    .iter()
                    .position(|v| *v == self.settings.driving_view)
                    .unwrap_or(0);
                self.settings.driving_view = all[(i + 1) % all.len()];
                self.save_settings();
            }
            Act::CycleLanguage => {
                let other = i18n::offer().map(|o| o.lang);
                self.settings.language = match i18n::lang() {
                    Lang::En => other.unwrap_or_default(),
                    _ => Lang::En,
                };
                self.use_language();
                self.save_settings();
            }
            Act::CycleScreenOff => {
                const STEPS: [u32; 5] = [0, 30, 60, 180, 600];
                let i = STEPS
                    .iter()
                    .position(|s| *s == self.settings.screen_off_s)
                    .unwrap_or(0);
                self.settings.screen_off_s = STEPS[(i + 1) % STEPS.len()];
                self.save_settings();
            }
            Act::ToggleUnit => {
                self.settings.speed_unit = match self.settings.speed_unit {
                    SpeedUnit::Kmh => SpeedUnit::Mph,
                    SpeedUnit::Mph => SpeedUnit::Kmh,
                };
                self.save_settings();
            }
            Act::Aim => self.push(Screen::Aim { rear: false }),
        }
    }

    /// The speed and place burn-in ids: recorderd's in a recorder switch boot, else cardv's.
    fn stamp_ids(&self) -> (&'static str, &'static str) {
        if self.recorderd_settings() {
            ("burnin_speed", "burnin_gps")
        } else {
            ("SpeedStamp", "GpsStamp")
        }
    }

    /// Which of [`STAMPS`] is in force, from camweb's `SpeedStamp` and `GpsStamp` (recorderd:
    /// `burnin_speed` and `burnin_gps`).
    fn stamp(&self) -> Option<usize> {
        let on = |id: &str| match &self.cam_settings[id] {
            Value::Bool(b) => Some(*b),
            Value::String(s) if s == "ON" => Some(true),
            Value::String(s) if s == "OFF" => Some(false),
            _ => None,
        };
        let (speed_id, place_id) = self.stamp_ids();
        let now = (on(speed_id)?, on(place_id)?);
        STAMPS.iter().position(|(_, v)| *v == now)
    }

    /// camweb stores the choice; cardv reads the logo only when it starts, so it shows from the
    /// next camera start. Nothing here restarts the recorder (R4).
    fn set_watermark(&mut self, on: bool) {
        let cmd = if on { "watermark on" } else { "watermark off" };
        match self.call(Service::Camweb, cmd) {
            Ok(v) => {
                self.watermark = v["on"].as_bool();
                self.video_changed = true;
            }
            Err(e) => self.not_changed(&e),
        }
    }

    fn not_changed(&mut self, e: &str) {
        let e = views::untrusted(e);
        self.message(
            tr("NOT CHANGED"),
            tr("The camera did not take the setting."),
            &[&e],
            None,
        )
    }

    fn cam_set(&mut self, id: &str, v: &str) {
        match self.call(Service::Camweb, &format!("setting {id} {v}")) {
            Ok(_) => self.refresh_cam_settings(),
            Err(e) => self.not_changed(&e),
        }
    }

    fn powerd_set(&mut self, id: &str, v: Value) {
        if self
            .call(Service::Powerd, &format!("set {id} {v}"))
            .is_err()
        {
            self.message(
                tr("NOT AVAILABLE"),
                tr("The power service did not answer."),
                &[],
                Some(RESULT_MS),
            );
        }
        self.refresh_powerd_settings();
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

    // ------------------------------------------------------------ output

    fn wanted_on(&self) -> bool {
        let idle = self.now.mono_ms.saturating_sub(self.last_input);
        match self.overlay() {
            // States that may last: the power key puts them out, and a parked camera does not
            // light the car for one. A new fault wakes the panel (`on_status`).
            Some(Overlay::NotRecording(_) | Overlay::Paused) if self.force_off => return false,
            Some(Overlay::NotRecording(_))
                if self.mode() == Mode::Parked && idle >= PARK_WAKE_MS =>
            {
                return false;
            }
            Some(_) => return true,
            None => {}
        }
        if self.banner().is_some() {
            return true;
        }
        if self.force_off {
            return false;
        }
        if *self.screen() != Screen::Home {
            return true;
        }
        match self.mode() {
            Mode::Moving if self.settings.driving_view == DrivingView::Off => return false,
            Mode::Parked if idle >= PARK_WAKE_MS => return false,
            Mode::Start => return true,
            _ => {}
        }
        let off = self.settings.screen_off_s as u64 * 1000;
        !(off > 0 && idle >= off)
    }

    /// No live picture: heat took it away (powerd `live_off`), or there is none (a switch boot
    /// whose recorderd answered a picture request with an error). Live view shows as the
    /// Clock view.
    fn live_off(&self) -> bool {
        self.no_picture()
            || self
                .status
                .thermal
                .as_ref()
                .is_some_and(|t| t.actions.iter().any(|a| a == "live_off"))
    }

    /// The rear inset is on screen where the shell frames it. Off until the rear picture is
    /// checked in the car (RECORDERD-VALIDATION V17): cardv's own picture-in-picture
    /// (`disp switch 2`, Phase 1) sits where cardv puts it, and recorderd shows the front
    /// alone for the inset layouts until the rear is traced (G2). A frame around nothing would
    /// mislead.
    fn inset_shown(&self) -> bool {
        const REAR_INSET_CHECKED: bool = false;
        REAR_INSET_CHECKED && self.video_ok
    }

    /// A switch boot without a picture: recorderd could not show one (no display).
    fn no_picture(&self) -> bool {
        self.recorder.switch_boot && self.picture_failed
    }

    fn wanted_video(&self, on: bool) -> VideoLayout {
        if !on {
            return VideoLayout::Sleep;
        }
        if self.overlay().is_some() {
            return VideoLayout::Off;
        }
        let live = self.settings.driving_view == DrivingView::Live && !self.live_off();
        // The inset layouts only when the recorder did not refuse them.
        let inset = self.rear_ok() && !self.inset_unsupported;
        match (self.screen(), self.mode()) {
            (Screen::Rear, Mode::Stopped) => VideoLayout::Rear,
            (Screen::Aim { rear: true }, _) => VideoLayout::Rear,
            (Screen::Aim { rear: false }, _) => VideoLayout::Front,
            (Screen::Home, Mode::Moving) if live => {
                if inset && self.moving_keys_shown() {
                    // The key row is where the low corner would be: the rear picture goes up,
                    // as on the Stopped screen.
                    VideoLayout::FrontRearHigh
                } else if inset {
                    VideoLayout::FrontRear
                } else {
                    VideoLayout::Front
                }
            }
            (Screen::Home, Mode::Stopped) if live => {
                if inset {
                    VideoLayout::FrontRearHigh
                } else {
                    VideoLayout::Front
                }
            }
            _ => VideoLayout::Off,
        }
    }

    /// Applies panel, video and dimming state, then redraws what changed.
    pub fn render(&mut self) {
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
        self.close_rear_if_unfit();
        let video = self.wanted_video(on);
        if self.video != Some(video) {
            self.video = Some(video);
            // Phase 1: stockbridge turns it into cardv's `disp switch N` (cardv's own live
            // view); in a switch boot recorderd shows it (G2).
            let mut r = self.call(Service::Recorderd, video.cmd());
            // The rear and the inset are refused on their own (recorderd answers
            // `unsupported` until the rear is traced): the front instead, never "no picture
            // for the rest of the boot".
            let retry = match (&r, video) {
                (Err(e), VideoLayout::Rear) => {
                    let e = e.clone();
                    self.rear_refused(&e);
                    true
                }
                (Err(e), VideoLayout::FrontRear | VideoLayout::FrontRearHigh)
                    if e == "unsupported" =>
                {
                    self.note("rear inset: the recorder cannot show it; the front alone".into());
                    self.inset_unsupported = true;
                    true
                }
                _ => false,
            };
            let mut video = video;
            if retry {
                video = self.wanted_video(on);
                self.video = Some(video);
                r = self.call(Service::Recorderd, video.cmd());
            }
            self.video_ok = r.is_ok();
            if !self.video_ok && video.picture() && self.recorder.switch_boot {
                // Nothing would show under a see-through view but the power-on logo.
                if !self.picture_failed {
                    self.note("live picture: recorderd cannot show it; opaque views".into());
                }
                self.picture_failed = true;
                // Now the views are opaque: the video layer goes off.
                let off = self.wanted_video(on);
                self.video = Some(off);
                self.video_ok = self.call(Service::Recorderd, off.cmd()).is_ok();
            }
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
        self.map_tick(on);
        if !on {
            return;
        }
        let (widgets, bg, full) = self.build();
        if self.boot.is_none() {
            self.comp.set_picture(None);
        }
        let damage = self.comp.compose(&mut self.canvas, bg, widgets, full);
        if !damage.is_empty()
            && let Err(e) = self.display.present(&self.canvas, &damage)
        {
            self.note(format!("present: {e}"));
        }
    }
}

/// Column index of a key under the screen.
fn key_index(k: Key) -> Option<usize> {
    match k {
        Key::K1 => Some(0),
        Key::K2 => Some(1),
        Key::K3 => Some(2),
        Key::K4 => Some(3),
        Key::Power => None,
    }
}

/// `HH:MM` of local wall time `local_s` (UTC plus the zone, [`Shell::set_utc_offset`]); `None`
/// before 2024 (clock never set).
fn clock_text(local_s: i64) -> Option<String> {
    (local_s >= 1_704_067_200).then(|| {
        let s = local_s.rem_euclid(86_400);
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    })
}

#[cfg(test)]
mod language_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod nav_tests;
