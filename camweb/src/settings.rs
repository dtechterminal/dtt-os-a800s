//! User-facing camera settings.
//!
//! Values and property names come from the official app's DR2800 ("Mai2800
//! Mstar") configuration and the camera firmware: the app sends
//! `action=set&property=<Prop>&value=<v>` to Config.cgi, which stores
//! `Camera.Menu.<Store>=<v>` in nvconf and writes `MenuSet <Prop>=<v>` to the
//! cardv FIFO. camweb does the same two steps directly. `prop` (the cardv
//! property name) and `store` (the nvconf key suffix) differ for a few
//! settings, e.g. ApkSetMic / ApkGetMic.

use serde::Serialize;

#[derive(Serialize, Clone, Copy)]
pub struct Opt {
    pub value: &'static str,
    pub label: &'static str,
}

#[derive(Serialize)]
pub struct Setting {
    pub group: &'static str,
    /// Property name sent to cardv (MenuSet).
    pub prop: &'static str,
    /// nvconf key suffix after "Camera.Menu.".
    pub store: &'static str,
    pub label: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub help: &'static str,
    pub options: Vec<Opt>,
}

impl Setting {
    pub fn allows(&self, v: &str) -> bool {
        self.options.iter().any(|o| o.value == v)
    }
}

fn opts(pairs: &[&'static str]) -> Vec<Opt> {
    pairs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[value, label]| Opt { value, label })
        .collect()
}

fn on_off() -> Vec<Opt> {
    opts(&["ON", "On", "OFF", "Off"])
}

fn time_zones() -> Vec<Opt> {
    [
        "GMT-12:00",
        "GMT-11:00",
        "GMT-10:00",
        "GMT-9:00",
        "GMT-8:00",
        "GMT-7:00",
        "GMT-6:00",
        "GMT-5:00",
        "GMT-4:00",
        "GMT-3:00",
        "GMT-2:00",
        "GMT-1:00",
        "GMT+00",
        "GMT+1:00",
        "GMT+2:00",
        "GMT+3:00",
        "GMT+3:30",
        "GMT+4:00",
        "GMT+5:00",
        "GMT+5:30",
        "GMT+6:00",
        "GMT+7:00",
        "GMT+8:00",
        "GMT+9:00",
        "GMT+10:00",
        "GMT+11:00",
        "GMT+12:00",
        "GMT+13:00",
        "GMT+14:00",
    ]
    .into_iter()
    .map(|z| Opt { value: z, label: z })
    .collect()
}

fn s(
    group: &'static str,
    prop: &'static str,
    store: &'static str,
    label: &'static str,
    help: &'static str,
    options: Vec<Opt>,
) -> Setting {
    Setting {
        group,
        prop,
        store,
        label,
        help,
        options,
    }
}

/// The settings schema, in display order.
pub fn schema() -> Vec<Setting> {
    vec![
        // Recording
        s(
            "Recording",
            "VideoRes",
            "VideoRes",
            "Video resolution",
            "",
            opts(&[
                "3840x2160P30",
                "4K 2160p",
                "2848x1600P30",
                "1600p",
                "1920x1080P30",
                "1080p",
            ]),
        ),
        s(
            "Recording",
            "EnCodingFormat",
            "EnCodingFormat",
            "Video codec",
            "H.265 gives smaller files; H.264 plays on more devices.",
            opts(&[
                "H265",
                "H.265 (high compression)",
                "H264",
                "H.264 (low compression)",
            ]),
        ),
        s(
            "Recording",
            "Flicker",
            "Flicker",
            "Light frequency (anti-flicker)",
            "",
            opts(&["50HZ", "50 Hz", "55HZ", "55 Hz", "60HZ", "60 Hz"]),
        ),
        s(
            "Recording",
            "VideoClipTime",
            "VideoClipTime",
            "Clip length",
            "",
            opts(&["1MIN", "1 minute", "2MIN", "2 minutes", "3MIN", "3 minutes"]),
        ),
        s(
            "Recording",
            "ApkSetMic",
            "ApkGetMic",
            "Record audio",
            "",
            on_off(),
        ),
        s(
            "Recording",
            "Timelapse",
            "Timelapse",
            "Time-lapse recording",
            "",
            on_off(),
        ),
        // Parking
        s(
            "Parking",
            "ParkMonitoring",
            "ParkMonitoring",
            "Parking monitor",
            "",
            opts(&[
                "HIGH",
                "On, high sensitivity",
                "LOW",
                "On, low sensitivity",
                "OFF",
                "Off",
            ]),
        ),
        s(
            "Parking",
            "PowerOffDelay",
            "PowerOffDelay",
            "Enter parking mode after",
            "",
            opts(&[
                "5MIN",
                "5 minutes",
                "10MIN",
                "10 minutes",
                "20MIN",
                "20 minutes",
                "OFF",
                "Never",
            ]),
        ),
        s(
            "Parking",
            "ParkingLimitHours",
            "ParkingLimitHours",
            "Parking recording limit",
            "Only on firmware that supports it.",
            opts(&[
                "2",
                "2 hours",
                "4",
                "4 hours",
                "8",
                "8 hours",
                "12",
                "12 hours",
                "24",
                "24 hours",
                "0",
                "Unlimited",
            ]),
        ),
        // Safety
        s(
            "Safety",
            "GSensor",
            "GSensor",
            "Collision sensitivity (G-sensor)",
            "",
            opts(&[
                "LEVEL4", "High", "LEVEL2", "Medium", "LEVEL0", "Low", "OFF", "Off",
            ]),
        ),
        s(
            "Safety",
            "ADAS",
            "ADAS",
            "Driver assistance (ADAS)",
            "Calibrate from the camera menu first.",
            on_off(),
        ),
        s(
            "Safety",
            "LDWS",
            "LDWS",
            "Lane departure warning",
            "",
            on_off(),
        ),
        s(
            "Safety",
            "FCWS",
            "FCWS",
            "Forward collision warning",
            "",
            on_off(),
        ),
        s(
            "Safety",
            "SAG",
            "SAG",
            "Car-ahead-moved alert",
            "",
            on_off(),
        ),
        s(
            "Safety",
            "SpeedCamAlert",
            "SpeedCamAlert",
            "Speed camera alerts",
            "",
            on_off(),
        ),
        // Watermark
        s(
            "Watermark",
            "SpeedStamp",
            "SpeedStamp",
            "Speed watermark",
            "",
            on_off(),
        ),
        s(
            "Watermark",
            "GpsStamp",
            "GpsStamp",
            "GPS coordinates watermark",
            "",
            on_off(),
        ),
        s(
            "Watermark",
            "SpeedUnit",
            "SpeedUnit",
            "Speed unit",
            "",
            opts(&["km/h", "km/h", "mph", "mph"]),
        ),
        s(
            "Watermark",
            "DateTimeFormat",
            "DateTimeFormat",
            "Date format",
            "",
            opts(&["0", "YYYY-MM-DD", "1", "MM-DD-YYYY", "2", "DD-MM-YYYY"]),
        ),
        // Device
        s(
            "Device",
            "LCDPower",
            "LCDPower",
            "Screen off after",
            "",
            opts(&[
                "30SEC",
                "30 seconds",
                "1MIN",
                "1 minute",
                "OFF",
                "Always on",
            ]),
        ),
        s(
            "Device",
            "ApkSetVol",
            "ApkGetVol",
            "Speaker volume",
            "",
            opts(&[
                "VOL10", "High", "VOL7", "Medium", "VOL4", "Low", "OFF", "Off",
            ]),
        ),
        s(
            "Device",
            "VoiceSwitch",
            "VoiceSwitch",
            "Voice prompts",
            "",
            on_off(),
        ),
        s(
            "Device",
            "ApkGetSpeechSens",
            "ApkGetSpeechSens",
            "Voice control",
            "",
            on_off(),
        ),
        s(
            "Device",
            "BootMusic",
            "BootMusic",
            "Startup sound",
            "",
            on_off(),
        ),
        s(
            "Device",
            "ApkSetLanguage",
            "ApkLanguage",
            "Camera language",
            "",
            opts(&[
                "English",
                "English",
                "Russian",
                "Русский",
                "Japanese",
                "日本語",
                "Korean",
                "한국어",
                "Spanish",
                "Español",
                "Portuguese",
                "Português",
                "SChinese",
                "简体中文",
                "TChinese",
                "繁體中文",
                "Polish",
                "Polski",
                "Ukrainian",
                "Українська",
                "Thai",
                "ไทย",
                "Turkish",
                "Türkçe",
            ]),
        ),
        s(
            "Device",
            "TimeZone",
            "TimeZone",
            "Time zone",
            "",
            time_zones(),
        ),
        s(
            "Device",
            "ApkPwrOnWifi",
            "ApkPwrOnWifi",
            "Wi-Fi on at startup",
            "",
            on_off(),
        ),
    ]
}

pub fn find(schema: &[Setting], prop: &str) -> Option<usize> {
    schema.iter().position(|s| s.prop == prop)
}
