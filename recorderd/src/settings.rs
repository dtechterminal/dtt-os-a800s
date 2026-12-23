//! recorderd's settings (API.md §10.1: from Phase 2 the recorder defines its own ids and
//! camweb serves them in the schema). Stored in `/data/recorderd.json`; every change is
//! written to the activity log.
//!
//! Every id is declared once in [`SPECS`]: group, label, type, allowed values and how it
//! applies (`live`, or `restart` = from the next recorderd start). [`schema`] and
//! [`Settings::patch`] are both driven by that table.
//!
//! D18: no setting can switch the rear camera off or below the policy floors. The rear has
//! tuning ids only (bit rate with a floor, rate control, key-frame interval, mirror).

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cardspace::{MAX_SUM, Share, Shares};
use crate::gsensor::Sensitivity;
use crate::hal::{
    AntiFlicker, Background, BurnIn, CameraTuning, DateStyle, EncoderTuning, PictureTuning,
    RateControl, StreamId,
};

/// Settings values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Clip length, seconds (60, 120, 180).
    pub clip_length_s: u32,
    /// Record audio.
    pub audio: bool,
    /// G-sensor sensitivity while driving.
    pub gsensor_sensitivity: String,
    /// G-sensor sensitivity while parked.
    pub gsensor_parking_sensitivity: String,
    /// Seconds before an impact that are protected.
    pub event_pre_s: u32,
    /// Seconds after an impact that are protected.
    pub event_post_s: u32,
    /// Keep GPS logs this many days (0 = keep until the loop needs space) (S12).
    pub gps_log_days: u32,
    /// The card's share for event clips, percent (0: no limit, and none is ever deleted), and
    /// what happens when it is full: `overwrite` or `keep` ([`crate::cardspace`]).
    pub card_event_percent: u32,
    pub card_event_full: String,
    /// The same for parking clips (0: shared with normal recording).
    pub card_parking_percent: u32,
    pub card_parking_full: String,
    /// S7: encrypt recordings (only with the `encryption` feature; off by default).
    pub encryption: bool,
    /// Speaker volume: 0 (off), 40, 70 or 100, the stock Off/Low/Medium/High
    /// (`Camera.Menu.ApkGetVol` OFF/VOL4/VOL7/VOL10). Caps what other services play through
    /// the audio socket (speedcam/README.md "recorderd audio socket").
    pub speaker_volume: u32,

    // ---- video: front --------------------------------------------------------------------
    /// Front sensor mode: `2160p30` (default) or `1440p30` (1080p60 hidden while R11 is open).
    pub front_mode: String,
    /// Front main stream bit rate, Mbit/s.
    pub front_bitrate_mbps: u32,
    /// Front rate control: `vbr`, `cbr`, `avbr`.
    pub front_rate_control: String,
    /// Front key-frame interval, frames.
    pub front_gop: u32,
    /// Front lowest QP (higher quality ceiling when lower).
    pub front_qp_min: u32,
    /// Front highest QP (worst quality the encoder may fall to).
    pub front_qp_max: u32,
    /// Mirror the front picture.
    pub front_mirror: bool,
    /// Turn the front picture upside down.
    pub front_flip: bool,

    // ---- video: rear (tuning only, D18) -------------------------------------------------
    /// Rear main stream bit rate, Mbit/s (floor 2).
    pub rear_bitrate_mbps: u32,
    /// Rear rate control.
    pub rear_rate_control: String,
    /// Rear key-frame interval, frames.
    pub rear_gop: u32,
    /// Mirror the rear picture (on: like a rear-view mirror).
    pub rear_mirror: bool,

    // ---- picture (front ISP) -------------------------------------------------------------
    /// `stock`, `sharper`, `night` or `custom` (only `custom` uses the values below).
    pub picture_preset: String,
    /// 0–100, 50 = the IQ file.
    pub sharpness: u32,
    /// 0–100, 50 = the IQ file.
    pub saturation: u32,
    /// 0–100, 50 = the IQ file.
    pub contrast: u32,
    /// 0–100, 50 = the IQ file.
    pub brightness: u32,
    /// 0–100, 50 = the IQ file.
    pub denoise_temporal: u32,
    /// −6 to 6, in 1/3 EV.
    pub ev_comp: i32,
    /// `off`, `50`, `60`.
    pub anti_flicker: String,
    /// Longest shutter, µs (0 = the IQ file's limit).
    pub ae_max_shutter_us: u32,
    /// Highest gain, × (0 = the IQ file's limit).
    pub ae_max_gain: u32,

    // ---- burn-in (hardware OSD) -------------------------------------------------------------
    /// DTT logo.
    pub burnin_logo: bool,
    /// Date and time.
    pub burnin_datetime: bool,
    /// Speed.
    pub burnin_speed: bool,
    /// GPS coordinates.
    pub burnin_gps: bool,
    /// `translucent`, `solid` or `none` (text with a thin dark outline).
    pub burnin_background: String,
    /// `text` (Sat 19 Dec 2026), `ymd` (2026-12-19), `dmy` (19/12/2026) or `mdy`.
    pub burnin_date_format: String,
    /// `24h` (21:24:36) or `12h` (9:24:36 PM).
    pub burnin_time_format: String,
    /// `kmh` or `mph`.
    pub burnin_speed_unit: String,
    /// The performance card (speed, test, timer, result, laps) while perfd times a test or a
    /// lap session (README "Performance card").
    pub burnin_performance: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            clip_length_s: 60,
            audio: true,
            gsensor_sensitivity: "mid".into(),
            gsensor_parking_sensitivity: "low".into(),
            event_pre_s: 10,
            event_post_s: 10,
            gps_log_days: 30,
            card_event_percent: 0,
            card_event_full: "keep".into(),
            card_parking_percent: 0,
            card_parking_full: "overwrite".into(),
            encryption: false,
            speaker_volume: 70,
            front_mode: "2160p30".into(),
            front_bitrate_mbps: 45,
            front_rate_control: "vbr".into(),
            front_gop: 30,
            front_qp_min: 20,
            front_qp_max: 44,
            front_mirror: false,
            front_flip: false,
            rear_bitrate_mbps: 12,
            rear_rate_control: "vbr".into(),
            rear_gop: 25,
            rear_mirror: true,
            picture_preset: "stock".into(),
            sharpness: 40,
            saturation: 50,
            contrast: 50,
            brightness: 50,
            denoise_temporal: 50,
            ev_comp: 0,
            // Most of the world's mains (India included); the phone's country sets 60 where
            // that is the mains (camweb, API.md §10.3).
            anti_flicker: "50".into(),
            ae_max_shutter_us: 0,
            ae_max_gain: 0,
            burnin_logo: true,
            burnin_datetime: true,
            burnin_speed: false,
            burnin_gps: false,
            burnin_background: "translucent".into(),
            burnin_date_format: "text".into(),
            burnin_time_format: "24h".into(),
            burnin_speed_unit: "kmh".into(),
            burnin_performance: true,
        }
    }
}

/// Allowed values of one id.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Bool,
    Int(i64, i64),
    IntSet(&'static [(i64, &'static str)]),
    StrSet(&'static [(&'static str, &'static str)]),
}

/// One setting.
#[derive(Debug, Clone, Copy)]
struct Spec {
    id: &'static str,
    group: &'static str,
    label: &'static str,
    kind: Kind,
    unit: Option<&'static str>,
    /// `live` or `restart`.
    apply: &'static str,
    help: Option<&'static str>,
}

const fn spec(id: &'static str, group: &'static str, label: &'static str, kind: Kind) -> Spec {
    Spec {
        id,
        group,
        label,
        kind,
        unit: None,
        apply: "live",
        help: None,
    }
}

const SENS: &[(&str, &str)] = &[
    ("off", "Off"),
    ("low", "Low"),
    ("mid", "Medium"),
    ("high", "High"),
];
const RC: &[(&str, &str)] = &[
    ("vbr", "Variable (capped)"),
    ("avbr", "Adaptive variable"),
    ("cbr", "Constant"),
];
const FULL: &[(&str, &str)] = &[
    ("overwrite", "Overwrite the oldest"),
    ("keep", "Keep them, save new ones as normal clips"),
];
const PRESETS: &[(&str, &str)] = &[
    ("stock", "Stock tuning"),
    ("sharper", "Sharper"),
    ("night", "Night"),
    ("custom", "Custom"),
];

/// Picture ids that only take effect with `picture_preset = custom`; setting one of them
/// without naming a preset switches the preset to `custom`.
const PICTURE_KNOBS: &[&str] = &[
    "sharpness",
    "saturation",
    "contrast",
    "brightness",
    "denoise_temporal",
    "ev_comp",
    "ae_max_shutter_us",
    "ae_max_gain",
];

static SPECS: &[Spec] = &[
    Spec {
        apply: "live",
        help: Some("Takes effect from the next clip."),
        ..spec(
            "clip_length_s",
            "Recording",
            "Clip length",
            Kind::IntSet(&[(60, "1 minute"), (120, "2 minutes"), (180, "3 minutes")]),
        )
    },
    Spec {
        help: Some("Takes effect from the next clip."),
        ..spec("audio", "Recording", "Record sound", Kind::Bool)
    },
    spec(
        "gsensor_sensitivity",
        "Events",
        "Impact sensitivity while driving",
        Kind::StrSet(SENS),
    ),
    spec(
        "gsensor_parking_sensitivity",
        "Events",
        "Impact sensitivity while parked",
        Kind::StrSet(SENS),
    ),
    Spec {
        unit: Some("s"),
        ..spec(
            "event_pre_s",
            "Events",
            "Protect before an impact",
            Kind::Int(0, 30),
        )
    },
    Spec {
        unit: Some("s"),
        ..spec(
            "event_post_s",
            "Events",
            "Protect after an impact",
            Kind::Int(5, 30),
        )
    },
    spec(
        "gps_log_days",
        "Privacy",
        "Keep GPS logs",
        Kind::IntSet(&[
            (0, "Until space is needed"),
            (7, "7 days"),
            (30, "30 days"),
            (90, "90 days"),
        ]),
    ),
    // The card's shares (cardspace.rs; the percentages are its `PERCENTS`).
    Spec {
        help: Some(
            "Impacts, also while parked, and moments you save. Normal recording gets the rest.",
        ),
        ..spec(
            "card_event_percent",
            "Card space",
            "Space for event clips",
            Kind::IntSet(&[
                (0, "No limit, never deleted"),
                (5, "5 %"),
                (10, "10 %"),
                (15, "15 %"),
                (20, "20 %"),
                (30, "30 %"),
                (40, "40 %"),
                (50, "50 %"),
            ]),
        )
    },
    spec(
        "card_event_full",
        "Card space",
        "When the space for event clips is full",
        Kind::StrSet(FULL),
    ),
    Spec {
        help: Some("With space of their own, driving never overwrites parking clips."),
        ..spec(
            "card_parking_percent",
            "Card space",
            "Space for parking clips",
            Kind::IntSet(&[
                (0, "Shared with normal recording"),
                (5, "5 %"),
                (10, "10 %"),
                (15, "15 %"),
                (20, "20 %"),
                (30, "30 %"),
                (40, "40 %"),
                (50, "50 %"),
            ]),
        )
    },
    spec(
        "card_parking_full",
        "Card space",
        "When the space for parking clips is full",
        Kind::StrSet(FULL),
    ),
    Spec {
        help: Some("Speed-camera alerts and other sounds play at this level or lower."),
        ..spec(
            "speaker_volume",
            "Sound",
            "Speaker volume",
            Kind::IntSet(&[(0, "Off"), (40, "Low"), (70, "Medium"), (100, "High")]),
        )
    },
    // Video: front.
    Spec {
        apply: "restart",
        help: Some(
            "Resolution and frame rate of the front camera. Applies when the recorder next \
             starts its pipeline. 4K reads plates further away.",
        ),
        // 1080p60 is not offered: it records at 30 fps on the camera (CAMERA-ISSUES R11).
        // The pipeline keeps the mode for bench runs (`run --lab-front-mode 1080p60`).
        ..spec(
            "front_mode",
            "Video",
            "Front resolution",
            Kind::StrSet(&[("2160p30", "4K, 30 fps"), ("1440p30", "1440p, 30 fps")]),
        )
    },
    Spec {
        unit: Some("Mbit/s"),
        help: Some(
            "Upper limit, as the 4K value: 1440p uses 24/45 of it and 1080p60 20/45 \
             (45 gives 24 and 20 Mbit/s). Heat lowers it further (both cameras).",
        ),
        ..spec(
            "front_bitrate_mbps",
            "Video",
            "Front bit rate",
            Kind::Int(8, 80),
        )
    },
    spec(
        "front_rate_control",
        "Video",
        "Front rate control",
        Kind::StrSet(RC),
    ),
    Spec {
        help: Some(
            "The same time in every mode (frames are counted at 30 fps; 1080p60 doubles them).",
        ),
        ..spec(
            "front_gop",
            "Video",
            "Front key-frame interval",
            Kind::IntSet(&[(15, "0.5 s"), (30, "1 s"), (60, "2 s")]),
        )
    },
    spec(
        "front_qp_min",
        "Video",
        "Front best quality (lowest QP)",
        Kind::Int(10, 40),
    ),
    spec(
        "front_qp_max",
        "Video",
        "Front worst quality (highest QP)",
        Kind::Int(30, 51),
    ),
    spec("front_mirror", "Video", "Mirror front picture", Kind::Bool),
    spec(
        "front_flip",
        "Video",
        "Front picture upside down",
        Kind::Bool,
    ),
    // Video: rear (tuning only; D18 keeps it recording).
    Spec {
        unit: Some("Mbit/s"),
        ..spec(
            "rear_bitrate_mbps",
            "Video",
            "Rear bit rate",
            Kind::Int(2, 16),
        )
    },
    spec(
        "rear_rate_control",
        "Video",
        "Rear rate control",
        Kind::StrSet(RC),
    ),
    spec(
        "rear_gop",
        "Video",
        "Rear key-frame interval",
        Kind::IntSet(&[(25, "1 s"), (50, "2 s")]),
    ),
    spec("rear_mirror", "Video", "Mirror rear picture", Kind::Bool),
    // Picture (front ISP).
    Spec {
        help: Some(
            "Stock is the camera's tuning with less sharpening (fewer halos round text). \
             Night keeps the camera's exposure. Custom uses the values below.",
        ),
        ..spec(
            "picture_preset",
            "Picture",
            "Picture style",
            Kind::StrSet(PRESETS),
        )
    },
    spec("sharpness", "Picture", "Sharpness", Kind::Int(0, 100)),
    spec("saturation", "Picture", "Colour", Kind::Int(0, 100)),
    spec("contrast", "Picture", "Contrast", Kind::Int(0, 100)),
    spec("brightness", "Picture", "Brightness", Kind::Int(0, 100)),
    // The VPE 3DNR level is set only when the front pipeline starts: changed on the running
    // camera it stopped the front video for about 2 s (README "Picture quality"). Every preset
    // uses the same level, so only this custom value waits for a restart.
    Spec {
        apply: "restart",
        help: Some("Applies when the recorder next starts. Above 50 smears text and plates."),
        ..spec(
            "denoise_temporal",
            "Picture",
            "Noise reduction",
            Kind::Int(0, 100),
        )
    },
    Spec {
        unit: Some("1/3 EV"),
        ..spec(
            "ev_comp",
            "Picture",
            "Exposure compensation",
            Kind::Int(-6, 6),
        )
    },
    spec(
        "anti_flicker",
        "Picture",
        "Anti-flicker",
        Kind::StrSet(&[("off", "Off"), ("50", "50 Hz"), ("60", "60 Hz")]),
    ),
    Spec {
        help: Some("Shorter keeps moving things sharper at night but makes the picture darker."),
        ..spec(
            "ae_max_shutter_us",
            "Picture",
            "Longest exposure",
            Kind::IntSet(&[
                (0, "Camera default"),
                (33_333, "1/30 s"),
                (20_000, "1/50 s"),
                (16_667, "1/60 s"),
                (10_000, "1/100 s"),
                (8_333, "1/120 s"),
                (4_000, "1/250 s"),
            ]),
        )
    },
    spec(
        "ae_max_gain",
        "Picture",
        "Highest gain",
        Kind::IntSet(&[
            (0, "Camera default"),
            (8, "8×"),
            (16, "16×"),
            (32, "32×"),
            (64, "64×"),
        ]),
    ),
    // Burn-in.
    spec("burnin_logo", "Burn-in", "DTT logo", Kind::Bool),
    spec("burnin_datetime", "Burn-in", "Date and time", Kind::Bool),
    spec("burnin_speed", "Burn-in", "Speed", Kind::Bool),
    spec("burnin_gps", "Burn-in", "GPS coordinates", Kind::Bool),
    spec(
        "burnin_background",
        "Burn-in",
        "Background",
        Kind::StrSet(&[
            ("translucent", "Translucent"),
            ("solid", "Solid"),
            ("none", "None (outlined text)"),
        ]),
    ),
    spec(
        "burnin_date_format",
        "Burn-in",
        "Date format",
        Kind::StrSet(&[
            ("text", "Sat 19 Dec 2026"),
            ("ymd", "2026-12-19"),
            ("dmy", "19/12/2026"),
            ("mdy", "12/19/2026"),
        ]),
    ),
    spec(
        "burnin_time_format",
        "Burn-in",
        "Time format",
        Kind::StrSet(&[("24h", "21:24:36"), ("12h", "9:24:36 PM")]),
    ),
    spec(
        "burnin_speed_unit",
        "Burn-in",
        "Speed unit",
        Kind::StrSet(&[("kmh", "km/h"), ("mph", "mph")]),
    ),
    Spec {
        help: Some(
            "While a Performance test is armed or timing, for 10 s after its result, and \
             during lap timing: speed, timer, result and laps on the front video.",
        ),
        ..spec(
            "burnin_performance",
            "Burn-in",
            "Performance timing",
            Kind::Bool,
        )
    },
];

const ENCRYPTION: Spec = Spec {
    apply: "restart",
    help: Some("Prototype (S7). Encrypted clips can only be played through the app."),
    ..spec("encryption", "Privacy", "Encrypt recordings", Kind::Bool)
};

fn specs() -> impl Iterator<Item = &'static Spec> {
    SPECS
        .iter()
        .chain(cfg!(feature = "encryption").then_some(&ENCRYPTION))
}

fn find(id: &str) -> Option<&'static Spec> {
    specs().find(|s| s.id == id)
}

/// How a setting applies: `live` or `restart`. Unknown ids: `None`.
pub fn apply_kind(id: &str) -> Option<&'static str> {
    find(id).map(|s| s.apply)
}

/// Whether a changed id has to be pushed to the camera hardware ([`Settings::tuning`]).
pub fn is_camera_tuning(id: &str) -> bool {
    id.starts_with("front_")
        || id.starts_with("rear_")
        || id == "picture_preset"
        || PICTURE_KNOBS.contains(&id)
        || id == "anti_flicker"
}

/// The schema served to clients.
pub fn schema() -> Value {
    Value::Array(
        specs()
            .map(|s| {
                let mut v =
                    json!({"id": s.id, "group": s.group, "label": s.label, "apply": s.apply});
                match s.kind {
                    Kind::Bool => v["type"] = json!("bool"),
                    Kind::Int(min, max) => {
                        v["type"] = json!("int");
                        v["min"] = json!(min);
                        v["max"] = json!(max);
                    }
                    Kind::IntSet(o) => {
                        v["type"] = json!("enum");
                        v["options"] = o
                            .iter()
                            .map(|(val, l)| json!({"value": val, "label": l}))
                            .collect();
                    }
                    Kind::StrSet(o) => {
                        v["type"] = json!("enum");
                        v["options"] = o
                            .iter()
                            .map(|(val, l)| json!({"value": val, "label": l}))
                            .collect();
                    }
                }
                if let Some(u) = s.unit {
                    v["unit"] = json!(u);
                }
                if let Some(h) = s.help {
                    v["help"] = json!(h);
                }
                v
            })
            .collect(),
    )
}

/// Checks `v` against `kind`; the error names what is allowed.
fn check(kind: Kind, v: &Value) -> Result<Value, String> {
    match kind {
        Kind::Bool => v
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| "true or false".into()),
        Kind::Int(min, max) => match v.as_i64() {
            Some(n) if (min..=max).contains(&n) => Ok(json!(n)),
            _ => Err(format!("{min} to {max}")),
        },
        Kind::IntSet(o) => match v.as_i64() {
            Some(n) if o.iter().any(|(x, _)| *x == n) => Ok(json!(n)),
            _ => Err(format!(
                "one of {}",
                o.iter()
                    .map(|(x, _)| x.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        },
        Kind::StrSet(o) => match v.as_str() {
            Some(s) if o.iter().any(|(x, _)| *x == s) => Ok(json!(s)),
            _ => Err(format!(
                "one of {}",
                o.iter().map(|(x, _)| *x).collect::<Vec<_>>().join(", ")
            )),
        },
    }
}

/// Why a value was refused.
pub type Errors = BTreeMap<String, String>;

/// Picture values of a preset (`None` for `custom`). `stock` and `night` follow the owner's
/// night measurements of 20 Dec 2026 (README "Picture quality"); every preset keeps the
/// temporal noise filter at the camera's level (`denoise_temporal` 25–50 is 3DNR level 1),
/// so switching presets never waits for a restart.
fn preset(name: &str) -> Option<PictureTuning> {
    let stock = PictureTuning {
        // The IQ file's sharpening (50) puts halos round sign text and plates; 35–40 keeps
        // them legible with less speckle.
        sharpness: 40,
        saturation: 50,
        contrast: 50,
        brightness: 50,
        denoise_temporal: 50,
        ev_comp_thirds: 0,
        anti_flicker: AntiFlicker::Off,
        ae_max_shutter_us: 0,
        ae_max_gain_x1024: 0,
    };
    match name {
        "stock" => Some(stock),
        "sharper" => Some(PictureTuning {
            sharpness: 70,
            saturation: 55,
            contrast: 55,
            denoise_temporal: 35,
            ..stock
        }),
        // The camera's own exposure (no EV offset, no shutter or gain cap: each lost to it on
        // lit text and plates), the low end of the legible sharpening, less colour noise.
        "night" => Some(PictureTuning {
            sharpness: 35,
            saturation: 45,
            ..stock
        }),
        _ => None,
    }
}

fn rate_control(s: &str) -> RateControl {
    match s {
        "cbr" => RateControl::Cbr,
        "avbr" => RateControl::Avbr,
        _ => RateControl::Vbr,
    }
}

impl Settings {
    /// Loads from the data directory (defaults if absent).
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice::<Self>(&b)
                .map_err(io::Error::other)
                .map(Self::offered),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// A stored choice the schema no longer offers (1080p60 while R11 is open) goes back to
    /// its default, so the recorder runs, reports and offers only valid values.
    fn offered(self) -> Self {
        let mut v = self.values();
        let d = Self::default().values();
        let mut changed = false;
        for sp in specs() {
            if let Kind::StrSet(opts) = sp.kind
                && let Some(cur) = v.get(sp.id).and_then(Value::as_str)
                && !opts.iter().any(|o| o.0 == cur)
            {
                v[sp.id] = d[sp.id].clone();
                changed = true;
            }
        }
        if !changed {
            return self;
        }
        serde_json::from_value(v).unwrap_or(self)
    }

    /// Saves atomically.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        crate::sys::write_atomic(
            path,
            &serde_json::to_vec_pretty(self).map_err(io::Error::other)?,
        )
    }

    /// Values as a JSON object.
    pub fn values(&self) -> Value {
        let mut v = serde_json::to_value(self).expect("settings serialise");
        if !cfg!(feature = "encryption")
            && let Some(o) = v.as_object_mut()
        {
            o.remove("encryption");
        }
        v
    }

    /// Applies a patch atomically: every value is checked first; on any error nothing changes.
    /// Returns the changed ids with `[old, new]`. Setting a picture value without naming a
    /// preset switches `picture_preset` to `custom`.
    pub fn patch(
        &mut self,
        values: &serde_json::Map<String, Value>,
    ) -> Result<BTreeMap<String, Value>, Errors> {
        let mut errors = Errors::new();
        let mut next = self.values();
        let obj = next.as_object_mut().expect("settings are an object");
        for (k, v) in values {
            match find(k) {
                Some(s) => match check(s.kind, v) {
                    Ok(v) => {
                        obj.insert(k.clone(), v);
                    }
                    Err(why) => {
                        errors.insert(k.clone(), why);
                    }
                },
                None => {
                    errors.insert(k.clone(), "unknown_setting".into());
                }
            }
        }
        if values.keys().any(|k| PICTURE_KNOBS.contains(&k.as_str()))
            && !values.contains_key("picture_preset")
        {
            obj.insert("picture_preset".into(), json!("custom"));
        }
        if errors.is_empty()
            && let (Some(lo), Some(hi)) = (
                obj.get("front_qp_min").and_then(Value::as_i64),
                obj.get("front_qp_max").and_then(Value::as_i64),
            )
            && lo > hi
        {
            errors.insert("front_qp_min".into(), "not above front_qp_max".into());
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut parsed: Self = serde_json::from_value(next.clone()).map_err(|e| {
            let mut m = Errors::new();
            m.insert("settings".into(), e.to_string());
            m
        })?;
        // Normalise names through the parser (one spelling each).
        for s in [
            &mut parsed.gsensor_sensitivity,
            &mut parsed.gsensor_parking_sensitivity,
        ] {
            if let Some(x) = Sensitivity::parse(s) {
                *s = x.name().into();
            }
        }
        // Judged as a whole, whichever of them the patch names.
        if values.keys().any(|k| k.starts_with("card_"))
            && let Err((id, why)) = parsed.card_shares().check()
        {
            return Err(Errors::from([(id.to_owned(), why)]));
        }
        let old = self.values();
        let new = parsed.values();
        let mut changed = BTreeMap::new();
        if let (Some(o), Some(n)) = (old.as_object(), new.as_object()) {
            for (k, nv) in n {
                if o.get(k) != Some(nv) {
                    changed.insert(k.clone(), json!([o.get(k), nv]));
                }
            }
        }
        *self = parsed;
        Ok(changed)
    }

    /// The owner's shares of the card.
    pub fn card_shares(&self) -> Shares {
        Shares {
            event: Share {
                percent: self.card_event_percent.min(MAX_SUM),
                keep: self.card_event_full == "keep",
            },
            parking: Share {
                percent: self.card_parking_percent.min(MAX_SUM),
                keep: self.card_parking_full == "keep",
            },
        }
    }

    /// Driving threshold (g).
    pub fn driving_threshold(&self) -> Option<f32> {
        Sensitivity::parse(&self.gsensor_sensitivity).and_then(Sensitivity::driving_g)
    }

    /// Parking threshold (g).
    pub fn parking_threshold(&self) -> Option<f32> {
        Sensitivity::parse(&self.gsensor_parking_sensitivity).and_then(Sensitivity::parking_g)
    }

    /// The front picture in effect: the preset's values, or the custom ones.
    pub fn picture(&self) -> PictureTuning {
        let flicker = match self.anti_flicker.as_str() {
            "50" => AntiFlicker::Hz50,
            "60" => AntiFlicker::Hz60,
            _ => AntiFlicker::Off,
        };
        let p = preset(&self.picture_preset).unwrap_or(PictureTuning {
            sharpness: self.sharpness.min(100) as u8,
            saturation: self.saturation.min(100) as u8,
            contrast: self.contrast.min(100) as u8,
            brightness: self.brightness.min(100) as u8,
            denoise_temporal: self.denoise_temporal.min(100) as u8,
            ev_comp_thirds: self.ev_comp.clamp(-6, 6) as i8,
            anti_flicker: AntiFlicker::Off,
            ae_max_shutter_us: self.ae_max_shutter_us,
            ae_max_gain_x1024: self.ae_max_gain.saturating_mul(1024),
        });
        // Anti-flicker is about the mains where the car is, not a style: it is never part
        // of a preset.
        PictureTuning {
            anti_flicker: flicker,
            ..p
        }
    }

    /// Everything the camera applies live ([`crate::hal::EncoderControl::tune`]).
    pub fn tuning(&self) -> CameraTuning {
        CameraTuning {
            front: EncoderTuning {
                bitrate_bps: self.front_bitrate_mbps.saturating_mul(1_000_000),
                rc: rate_control(&self.front_rate_control),
                gop: self.front_gop,
                qp: (self.front_qp_min, self.front_qp_max),
            },
            rear: EncoderTuning {
                bitrate_bps: self.rear_bitrate_mbps.max(2).saturating_mul(1_000_000),
                rc: rate_control(&self.rear_rate_control),
                gop: self.rear_gop,
                qp: (20, 44),
            },
            picture: self.picture(),
            front_mirror: self.front_mirror,
            front_flip: self.front_flip,
            rear_mirror: self.rear_mirror,
        }
    }

    /// What is burned into the video.
    pub fn burnin(&self) -> BurnIn {
        BurnIn {
            logo: self.burnin_logo,
            datetime: self.burnin_datetime,
            speed: self.burnin_speed,
            gps: self.burnin_gps,
            background: match self.burnin_background.as_str() {
                "solid" => Background::Solid,
                "none" => Background::None,
                _ => Background::Translucent,
            },
            date: match self.burnin_date_format.as_str() {
                "ymd" => DateStyle::Ymd,
                "dmy" => DateStyle::Dmy,
                "mdy" => DateStyle::Mdy,
                _ => DateStyle::Text,
            },
            time_12h: self.burnin_time_format == "12h",
            mph: self.burnin_speed_unit == "mph",
            performance: self.burnin_performance,
        }
    }

    /// What a stream records at most in the current front mode, in bit/s: the ceiling, with
    /// the front scaled to the mode as the encoder does (1440p 24/45, 1080p60 20/45), and
    /// 1 Mbit/s for a low-resolution stream. The loop's minimum quota is sized from it.
    pub fn recorded_bps(&self, stream: StreamId) -> u64 {
        if stream.kind == crate::hal::StreamKind::Low {
            return 1_000_000;
        }
        let ceiling = u64::from(self.bitrate_ceiling(stream));
        match (stream.camera, self.front_mode.as_str()) {
            (dtt_core::media::Camera::Front, "1440p30") => ceiling * 24 / 45,
            (dtt_core::media::Camera::Front, "1080p60") => ceiling * 20 / 45,
            _ => ceiling,
        }
    }

    /// The user's bit-rate ceiling of a main stream (the heat policy only lowers it).
    pub fn bitrate_ceiling(&self, stream: StreamId) -> u32 {
        let t = self.tuning();
        match stream.camera {
            dtt_core::media::Camera::Front => t.front.bitrate_bps,
            dtt_core::media::Camera::Rear => t.rear.bitrate_bps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1080p60 records at 30 fps on the camera (CAMERA-ISSUES R11): not offered, refused, and
    /// a stored choice of it loads as the 2160p30 default.
    #[test]
    fn front_mode_offers_only_working_modes() {
        let sc = schema();
        let fm = sc
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "front_mode")
            .unwrap();
        let vals: Vec<&str> = fm["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap())
            .collect();
        assert_eq!(vals, ["2160p30", "1440p30"]);
        let mut s = Settings::default();
        assert_eq!(s.front_mode, "2160p30");
        assert!(
            s.patch(json!({"front_mode": "1080p60"}).as_object().unwrap())
                .is_err()
        );
        assert!(
            s.patch(json!({"front_mode": "1440p30"}).as_object().unwrap())
                .is_ok()
        );
        let dir = std::env::temp_dir().join(format!("rd-fm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("recorderd.json");
        std::fs::write(&p, r#"{"front_mode": "1080p60", "audio": false}"#).unwrap();
        let l = Settings::load(&p).unwrap();
        assert_eq!(l.front_mode, "2160p30");
        assert!(!l.audio, "the rest is kept");
        std::fs::write(&p, r#"{"front_mode": "1440p30"}"#).unwrap();
        assert_eq!(Settings::load(&p).unwrap().front_mode, "1440p30");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_is_atomic() {
        let mut s = Settings::default();
        let bad = json!({"audio": false, "clip_length_s": 61});
        assert!(s.patch(bad.as_object().unwrap()).is_err());
        assert!(s.audio);
        let good = json!({"audio": false, "gsensor_sensitivity": "high"});
        let changed = s.patch(good.as_object().unwrap()).unwrap();
        assert_eq!(changed["audio"], json!([true, false]));
        assert_eq!(s.driving_threshold(), Some(1.0));
    }

    #[test]
    fn picture_knob_switches_to_custom() {
        let mut s = Settings::default();
        assert_eq!(s.picture().sharpness, 40);
        let changed = s
            .patch(json!({"sharpness": 80}).as_object().unwrap())
            .unwrap();
        assert_eq!(changed["picture_preset"], json!(["stock", "custom"]));
        assert_eq!(s.picture().sharpness, 80);
        s.patch(json!({"picture_preset": "night"}).as_object().unwrap())
            .unwrap();
        assert_eq!(s.picture().sharpness, 35);
        assert_eq!(s.picture().ae_max_shutter_us, 0);
    }

    /// The owner's night measurements (README "Picture quality"): stock sharpening 40, rear
    /// 12 Mbit/s, a night preset with the camera's exposure and no more noise filtering than
    /// stock; no preset changes the temporal filter, the one setting that waits for a restart.
    #[test]
    fn picture_defaults_follow_the_night_measurements() {
        let d = Settings::default();
        assert_eq!(d.picture_preset, "stock");
        assert_eq!(d.picture().sharpness, 40);
        assert_eq!(d.sharpness, 40, "custom starts where stock is");
        assert_eq!(d.tuning().rear.bitrate_bps, 12_000_000);
        let night = preset("night").unwrap();
        assert!(night.ev_comp_thirds <= 1);
        assert_eq!(night.ae_max_shutter_us, 0, "no hard shutter cap");
        assert!(night.denoise_temporal <= 50);
        assert!((35..=40).contains(&night.sharpness));
        for name in ["stock", "sharper", "night"] {
            let p = preset(name).unwrap();
            assert!(
                (25..=50).contains(&p.denoise_temporal),
                "{name}: 3DNR level 1 like stock"
            );
        }
        assert_eq!(apply_kind("denoise_temporal"), Some("restart"));
        assert_eq!(apply_kind("contrast"), Some("live"));
    }

    #[test]
    fn rear_cannot_go_below_floor_or_off() {
        let mut s = Settings::default();
        for bad in [
            json!({"rear_bitrate_mbps": 0}),
            json!({"rear_bitrate_mbps": 1}),
            json!({"rear_enabled": false}),
        ] {
            assert!(s.patch(bad.as_object().unwrap()).is_err(), "{bad}");
        }
        assert!(s.tuning().rear.bitrate_bps >= 2_000_000);
    }

    #[test]
    fn qp_range_is_checked() {
        let mut s = Settings::default();
        let e = s
            .patch(
                json!({"front_qp_min": 40, "front_qp_max": 30})
                    .as_object()
                    .unwrap(),
            )
            .unwrap_err();
        assert!(e.contains_key("front_qp_min"));
    }

    #[test]
    fn schema_matches_values() {
        let values = Settings::default().values();
        let schema = schema();
        for s in schema.as_array().unwrap() {
            let id = s["id"].as_str().unwrap();
            assert!(values.get(id).is_some(), "{id} has no value");
            assert!(
                check(find(id).unwrap().kind, &values[id]).is_ok(),
                "default of {id} is not allowed by its own spec"
            );
        }
    }
}
