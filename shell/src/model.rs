//! What the display shows: status sections (API.md §5.2 shapes, from the local service
//! sockets), camweb's display file, and the shell's own settings.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::i18n::{Lang, tx};

/// `recording` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Recording {
    /// `recording`/`stopped`/`starting`/`error`/`unknown`.
    pub state: String,
    /// `normal`/`parking`/`lapse`.
    pub mode: String,
    /// Microphone on; `None` when the recorder does not say.
    pub audio: Option<bool>,
    /// RFC 3339 start of the current recording.
    pub since: Option<String>,
    /// An event or marked clip is being written.
    pub event_active: bool,
}

/// One camera in the `cameras` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Camera {
    /// `ok`/`absent`/`no_signal`/`error`.
    pub state: String,
    /// For example `2160p`.
    pub resolution: Option<String>,
    /// Frames per second (recorderd reports it, as a number that may have a fraction; the
    /// Phase 1 bridge may not).
    pub fps: Option<f64>,
}

/// `cameras` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Cameras {
    /// Front camera.
    pub front: Camera,
    /// Rear camera.
    pub rear: Camera,
}

/// `sd` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Sd {
    /// `ok`/`missing`/`error`/`full`/`formatting`/`slow`/`needs_format`.
    pub state: String,
    /// Card size.
    pub total_bytes: u64,
    /// Free space.
    pub free_bytes: u64,
    /// Recent p95 write latency. A fraction of a millisecond in recorderd's section, always
    /// there; an integer here would drop the whole section, the card's state with it.
    pub write_latency_ms: Option<f64>,
}

/// `gps` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Gps {
    /// `none`/`2d`/`3d`.
    pub fix: String,
    /// Satellites in use, when the receiver says (the Phase 1 GPS log does not).
    pub satellites: Option<u32>,
    /// Ground speed.
    pub speed_mps: Option<f64>,
    /// Latitude, degrees (navigation screens).
    pub lat: Option<f64>,
    /// Longitude, degrees.
    pub lon: Option<f64>,
    /// Course over ground, degrees clockwise from north.
    pub heading_deg: Option<f64>,
}

/// `nav` section: guidance along a route. `null` or absent: no route.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NavFeed {
    /// `on`, `off` (looking for a way back) or `arrived`.
    pub state: String,
    /// The next manoeuvre.
    pub turn: String,
    /// The roundabout exit, 0 unknown.
    pub exit: u8,
    /// Metres to the manoeuvre.
    pub dist_m: f64,
    /// The road it leads into.
    pub road: String,
    /// Metres left.
    pub left_m: f64,
    /// Seconds left.
    pub left_s: u32,
    /// The route's number.
    pub route: u64,
}

/// `thermal` section (powerd).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Thermal {
    /// Heat step 0–3.
    pub step: u8,
    /// `normal`/`warm`/`hot`/`critical`.
    pub step_name: String,
    /// Chip temperature.
    pub soc_c: Option<f64>,
    /// Battery thermistor (NTC) temperature.
    pub battery_c: Option<f64>,
    /// Actions in force.
    pub actions: Vec<String>,
}

/// Battery part of the `power` section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Battery {
    /// Millivolts.
    pub mv: u32,
    /// Charging.
    pub charging: bool,
    /// Percentage, when known.
    pub pct: Option<u8>,
}

/// `power` section (powerd).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Power {
    /// `acc`/`usb`/`battery`.
    pub source: String,
    /// Ignition on.
    pub acc: bool,
    /// Parking mode active; `None` when unknown (Phase 1: cardv does not say).
    pub parking: Option<bool>,
    /// Battery.
    pub battery: Battery,
    /// Seconds until a pending shutdown.
    pub shutdown_in_s: Option<u32>,
    /// powerd addition (proposed for API.md §5.2): why a shutdown is pending.
    pub shutdown_reason: Option<String>,
}

/// The camera's own access point inside `wifi` (addition to API.md §5.2, from netd `status`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Hotspot {
    /// SSID.
    pub ssid: Option<String>,
    /// `up`/`down`.
    pub state: Option<String>,
}

/// Home Wi-Fi inside `wifi`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct HomeWifi {
    /// A home network is set.
    pub configured: Option<bool>,
    /// Joined.
    pub connected: Option<bool>,
    /// Its SSID.
    pub ssid: Option<String>,
    /// The camera's address there (addition to API.md §5.2).
    pub ip: Option<String>,
}

/// `wifi` section (netd; in Phase 1 through stockbridge).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Wifi {
    /// `hotspot`/`home`/`pairing`/`off`.
    pub mode: Option<String>,
    /// `5ghz`/`2.4ghz` while the hotspot is up.
    pub band: Option<String>,
    /// Channel while the hotspot is up.
    pub channel: Option<u32>,
    /// Stations on the hotspot, when known.
    pub clients: Option<u32>,
    /// The camera's access point.
    pub hotspot: Hotspot,
    /// Home Wi-Fi.
    pub home: HomeWifi,
}

/// The camera ahead in `speedcam` (speedcamd's feed, speedcam/README.md).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct SpeedcamAlert {
    /// Distance, metres (rounded to 10).
    pub distance_m: u32,
    /// `speed_fixed`, `red_light`, `average_speed`, `mobile`, `other`.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// The limit there, when the list has one.
    #[serde(default)]
    pub limit_kmh: Option<u32>,
    /// The car is over that limit by more than the set tolerance.
    #[serde(default)]
    pub over: bool,
}

/// `speedcam` section (speedcamd, `/tmp/speedcam.sock`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Speedcam {
    /// Alerts on and a list loaded.
    pub enabled: bool,
    /// The nearest camera ahead within 1 km, while one is.
    pub alert: Option<SpeedcamAlert>,
    /// Minutes driven, while the rest reminder is to be shown.
    pub rest_min: Option<u32>,
}

/// Every status section the display uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Recorder state.
    pub recording: Option<Recording>,
    /// Cameras.
    pub cameras: Option<Cameras>,
    /// SD card.
    pub sd: Option<Sd>,
    /// GPS.
    pub gps: Option<Gps>,
    /// Heat.
    pub thermal: Option<Thermal>,
    /// Power.
    pub power: Option<Power>,
    /// Wi-Fi.
    pub wifi: Option<Wifi>,
    /// Speed-camera alerts.
    pub speedcam: Option<Speedcam>,
    /// Guidance along a route (docs/NAVIGATION.md "The `nav` section").
    pub nav: Option<NavFeed>,
}

fn section<T: for<'de> Deserialize<'de>>(v: &Value) -> Option<T> {
    serde_json::from_value(v.clone()).ok()
}

impl Status {
    /// Replaces every section present in `data` (an API §5.1 `snapshot` or `state` payload).
    /// Unknown sections are ignored; a malformed section is ignored too.
    pub fn merge(&mut self, data: &Value) {
        let Some(m) = data.as_object() else { return };
        for (k, v) in m {
            match k.as_str() {
                "recording" => self.recording = section(v).or(self.recording.take()),
                "cameras" => self.cameras = section(v).or(self.cameras.take()),
                "sd" => self.sd = section(v).or(self.sd.take()),
                "gps" => self.gps = section(v).or(self.gps.take()),
                "thermal" => self.thermal = section(v).or(self.thermal.take()),
                "power" => self.power = section(v).or(self.power.take()),
                "wifi" => self.wifi = section(v).or(self.wifi.take()),
                "speedcam" => self.speedcam = section(v).or(self.speedcam.take()),
                "nav" => self.nav = section(v),
                _ => {}
            }
        }
    }
}

impl Status {
    /// Forgets a section (its service went away, so the value is no longer true).
    pub fn clear(&mut self, key: &str) {
        match key {
            "recording" => self.recording = None,
            "cameras" => self.cameras = None,
            "sd" => self.sd = None,
            "gps" => self.gps = None,
            "thermal" => self.thermal = None,
            "power" => self.power = None,
            "wifi" => self.wifi = None,
            "speedcam" => self.speedcam = None,
            "nav" => self.nav = None,
            _ => {}
        }
    }
}

/// Pairing approval inside the display file (UI-12).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Approval {
    /// `pending`/`approved`/`denied`/`timeout`.
    pub state: String,
    /// The name the phone sent (untrusted).
    pub client_name: String,
    /// Short code the phone also shows.
    pub check_code: String,
}

/// `pairing` in the display file.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Pairing {
    /// `open`/`closing`/`closed`.
    pub state: String,
    /// QR payload.
    pub qr: Option<String>,
    /// 6-digit fallback code.
    pub code: Option<String>,
    /// Seconds until the code changes.
    pub code_expires_in_s: Option<u32>,
    /// Failed attempts left in this window.
    pub attempts_left: Option<u32>,
    /// Last 4 hex of the SSID.
    pub ssid_suffix: Option<String>,
    /// Approval prompt.
    pub approval: Option<Approval>,
}

/// `web_login` in the display file.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WebLogin {
    /// `open`/`closed`.
    pub state: String,
    /// 6-digit browser sign-in code.
    pub code: Option<String>,
    /// Seconds until the code expires.
    pub code_expires_in_s: Option<u32>,
}

/// camweb's display file, `/tmp/camweb-display.json`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DisplayFile {
    /// Pairing window.
    pub pairing: Pairing,
    /// Browser sign-in window.
    pub web_login: WebLogin,
    /// Hotspot SSID.
    pub ssid: Option<String>,
    /// camweb's uptime when written.
    pub uptime_ms: Option<u64>,
}

impl DisplayFile {
    /// Parses the file; `None` if it is not JSON of the expected shape.
    pub fn parse(text: &str) -> Option<DisplayFile> {
        serde_json::from_str(text).ok()
    }

    /// True while a pairing window is open or closing.
    pub fn pairing_active(&self) -> bool {
        matches!(self.pairing.state.as_str(), "open" | "closing")
    }

    /// The pending approval, if any.
    pub fn pending_approval(&self) -> Option<&Approval> {
        self.pairing
            .approval
            .as_ref()
            .filter(|a| a.state == "pending")
    }
}

/// Soft keys under the screen, left to right, and the power key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Key {
    /// Leftmost key.
    K1,
    /// Second key.
    K2,
    /// Third key.
    K3,
    /// Rightmost key.
    K4,
    /// Power key.
    Power,
}

/// What the screen shows while the car moves (Two dots, "While driving is your choice"; set in
/// the app under Settings › Camera screen, through camweb and the shell socket, and on the
/// camera under Device › Screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DrivingView {
    /// The road ahead with the time, speed and both dots; the rear camera in a corner
    /// (default: what the camera did before). Was `full` (UI-4).
    #[serde(alias = "full")]
    Live,
    /// A large GPS speed with the time and both dots; video off. Was `minimal`.
    #[serde(alias = "minimal")]
    Speed,
    /// The time, with the two dots as its colon; video off.
    Clock,
    /// Nothing, not even the dots: the panel is off until a signal or a key.
    Off,
}

impl DrivingView {
    /// Every choice, in the order the camera cycles them.
    pub const ALL: [DrivingView; 4] = [
        DrivingView::Live,
        DrivingView::Speed,
        DrivingView::Clock,
        DrivingView::Off,
    ];

    /// Its name on the screen (`i18n::tr` it).
    pub fn label(self) -> &'static str {
        match self {
            DrivingView::Live => tx("Live"),
            DrivingView::Speed => tx("Speed"),
            DrivingView::Clock => tx("Clock"),
            DrivingView::Off => tx("Off@view"),
        }
    }
}

/// Whether the driving views show the four key labels (owner, 20 Dec 2026: "the menu buttons
/// should usually hide when the car is moving; give this option in the app"). Set from the app
/// (camweb's `driving_keys`, through the shell socket); the camera's menus do not offer it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DrivingKeys {
    /// No key labels while moving (default: what the camera did before).
    #[default]
    Hidden,
    /// The key row of the Stopped screen, with what each key does while moving (every key
    /// saves the moment).
    Shown,
}

impl DrivingKeys {
    /// Its value in `/data/shell.json` and on the shell socket.
    pub fn name(self) -> &'static str {
        match self {
            DrivingKeys::Hidden => "hidden",
            DrivingKeys::Shown => "shown",
        }
    }
}

impl DrivingView {
    /// Its value in `/data/shell.json` and on the shell socket.
    pub fn name(self) -> &'static str {
        match self {
            DrivingView::Live => "live",
            DrivingView::Speed => "speed",
            DrivingView::Clock => "clock",
            DrivingView::Off => "off",
        }
    }
}

/// Speed unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeedUnit {
    /// km/h.
    Kmh,
    /// mph.
    Mph,
}

/// The shell's own settings, `/data/shell.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// While moving (Two dots; UI-4).
    pub driving_view: DrivingView,
    /// Key labels while moving (hidden by default).
    pub driving_keys: DrivingKeys,
    /// Screen off after this many seconds without a key press while driving (0 = never).
    pub screen_off_s: u32,
    /// Speed unit.
    pub speed_unit: SpeedUnit,
    /// Language of the screens (English by default, and for a value this version does not know).
    pub language: Lang,
    /// S10: holding `forget_all_key` for 10 s on the driving screen runs *Forget all*.
    /// Off until the owner decides (PLAN §11 S10).
    pub forget_all_hold: bool,
    /// The key that S10 means by "the Wi-Fi button" (to confirm with the owner).
    pub forget_all_key: Key,
    /// evdev key code → key. Defaults from the camera (19 Dec 2026, docs/CAMERA-ISSUES.md U3):
    /// the stock UI's soft keys left to right are 139, 103, 108, 28; 116 is the power key.
    pub keymap: Vec<(u16, Key)>,
    /// Backlight brightness file for `screen_dim` (to confirm in Phase 0: `ls /sys/class/backlight`).
    pub backlight: Option<String>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            driving_view: DrivingView::Live,
            driving_keys: DrivingKeys::Hidden,
            screen_off_s: 0,
            speed_unit: SpeedUnit::Kmh,
            language: Lang::En,
            forget_all_hold: false,
            forget_all_key: Key::K3,
            keymap: vec![
                (139, Key::K1),
                (103, Key::K2),
                (108, Key::K3),
                (28, Key::K4),
                (116, Key::Power),
            ],
            backlight: None,
        }
    }
}

impl Settings {
    /// Loads settings; defaults for a missing or unreadable file.
    pub fn load(path: &std::path::Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Writes settings atomically (temp file, fsync, rename).
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write as _;
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }
}

/// Seconds since the Unix epoch for an RFC 3339 time (`Z` or `±hh:mm`), or `None`.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b't')
        || b[13] != b':'
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while b.get(i).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
        }
    }
    let off = match b.get(i)? {
        b'Z' | b'z' => 0,
        b'+' | b'-' => {
            let sign = if b[i] == b'-' { -1 } else { 1 };
            sign * (n(i + 1..i + 3)? * 3600 + n(i + 4..i + 6)? * 60)
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se - off)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_sections_from_the_contract_vectors() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../contracts/vectors/events.json"
        ))
        .expect("events vectors");
        let v: Value = serde_json::from_str(&text).unwrap();
        let snap = v["messages"]
            .as_array()
            .or_else(|| v.as_array())
            .and_then(|a| a.iter().find(|m| m["type"] == "snapshot"))
            .expect("a snapshot message");
        let mut s = Status::default();
        s.merge(&snap["data"]);
        assert_eq!(s.thermal.as_ref().unwrap().step, 0);
        assert_eq!(s.power.as_ref().unwrap().battery.mv, 4120);
        assert!((s.gps.as_ref().unwrap().speed_mps.unwrap() - 13.9).abs() < 1e-9);
        assert_eq!(s.recording.as_ref().unwrap().state, "recording");
    }

    /// recorderd's own shape (`Engine::status`): the latency has a fraction, and card sizes are
    /// left out until the card was read.
    #[test]
    fn sd_section_as_recorderd_sends_it() {
        let mut s = Status::default();
        s.merge(
            &serde_json::json!({"sd":{"state":"ok","total_bytes":128_000_000_000u64,
            "free_bytes":48_640_000_000u64,"protected_bytes":0,"write_latency_ms":12.3,
            "loop_ok":true}}),
        );
        let sd = s.sd.as_ref().expect("the section is kept");
        assert_eq!((sd.state.as_str(), sd.write_latency_ms), ("ok", Some(12.3)));
        s.merge(
            &serde_json::json!({"sd":{"state":"missing","protected_bytes":0,
            "write_latency_ms":0.0,"loop_ok":true}}),
        );
        assert_eq!(s.sd.as_ref().map(|s| s.state.as_str()), Some("missing"));
    }

    #[test]
    fn speedcam_section() {
        let mut s = Status::default();
        s.merge(
            &serde_json::json!({"speedcam":{"enabled":true,"cameras":12,"voice":"pack",
            "gps":"fix","alert":{"distance_m":350,"type":"speed_fixed","limit_kmh":60}}}),
        );
        let a = s.speedcam.as_ref().unwrap().alert.as_ref().unwrap();
        assert_eq!(
            (a.distance_m, a.kind.as_str(), a.limit_kmh),
            (350, "speed_fixed", Some(60))
        );
        s.merge(&serde_json::json!({"speedcam":{"enabled":true,"alert":null}}));
        assert!(s.speedcam.as_ref().unwrap().alert.is_none());
        s.clear("speedcam");
        assert!(s.speedcam.is_none());
    }

    #[test]
    fn display_file_contract() {
        let t = r#"{"pairing":{"state":"open","qr":"DTT1:x","code":"482913","code_expires_in_s":87,
            "attempts_left":5,"ssid_suffix":"7F2C","approval":{"state":"pending","client_name":"Pixel 8",
            "check_code":"4F2A"}},"web_login":{"state":"closed"},"ssid":"DTT-A800S-7F2C","uptime_ms":5000}"#;
        let d = DisplayFile::parse(t).unwrap();
        assert!(d.pairing_active());
        assert_eq!(d.pending_approval().unwrap().client_name, "Pixel 8");
        assert_eq!(d.pairing.ssid_suffix.as_deref(), Some("7F2C"));
        // Today's camweb file (no qr, no approval) still parses.
        let old = r#"{"pairing":{"state":"closing","closes_in_s":2},"web_login":{"state":"closed"},"ssid":"X","uptime_ms":1}"#;
        assert!(
            DisplayFile::parse(old)
                .unwrap()
                .pending_approval()
                .is_none()
        );
        assert!(DisplayFile::parse("not json").is_none());
    }

    #[test]
    fn rfc3339() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-12-18T09:00:01Z"), Some(1_797_584_401));
        assert_eq!(
            parse_rfc3339("2026-12-18T10:00:01.250+01:00"),
            Some(1_797_584_401)
        );
        assert_eq!(parse_rfc3339("garbage"), None);
    }

    #[test]
    fn settings_defaults_keep_s10_off() {
        let s = Settings::default();
        assert!(!s.forget_all_hold);
        assert_eq!(s.driving_view, DrivingView::Live);
        // Settings files from before Two dots keep working.
        let partial: Settings = serde_json::from_str(r#"{"driving_view":"minimal"}"#).unwrap();
        assert_eq!(partial.driving_view, DrivingView::Speed);
        let full: Settings = serde_json::from_str(r#"{"driving_view":"full"}"#).unwrap();
        assert_eq!(full.driving_view, DrivingView::Live);
        let clock: Settings = serde_json::from_str(r#"{"driving_view":"clock"}"#).unwrap();
        assert_eq!(clock.driving_view, DrivingView::Clock);
        assert!(!partial.forget_all_hold);
    }

    #[test]
    fn driving_keys_default_load_and_save() {
        // Hidden by default, and in files from before the setting.
        assert_eq!(Settings::default().driving_keys, DrivingKeys::Hidden);
        let old: Settings = serde_json::from_str(r#"{"driving_view":"clock"}"#).unwrap();
        assert_eq!(old.driving_keys, DrivingKeys::Hidden);
        let dir = std::env::temp_dir().join(format!("shell-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("shell.json");
        let s = Settings {
            driving_keys: DrivingKeys::Shown,
            ..Settings::default()
        };
        s.save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains(r#""driving_keys": "shown""#), "{text}");
        assert_eq!(Settings::load(&p), s);
        // An unknown value makes the file unreadable as a whole: defaults, as for any damage.
        std::fs::write(&p, r#"{"driving_keys":"sometimes"}"#).unwrap();
        assert_eq!(Settings::load(&p), Settings::default());
        assert_eq!(DrivingKeys::Shown.name(), "shown");
        assert_eq!(DrivingView::Off.name(), "off");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
