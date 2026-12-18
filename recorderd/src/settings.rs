//! recorderd's settings (API.md §10.1: from Phase 2 the recorder defines its own ids and
//! camweb serves them in the schema). Stored in `/data/recorderd.json`; every change is
//! written to the activity log.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gsensor::Sensitivity;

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
    /// S7: encrypt recordings (only with the `encryption` feature; off by default).
    pub encryption: bool,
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
            encryption: false,
        }
    }
}

/// The schema served to clients.
pub fn schema() -> Value {
    let sens = json!([
        {"value": "off", "label": "Off"}, {"value": "low", "label": "Low"},
        {"value": "mid", "label": "Medium"}, {"value": "high", "label": "High"}
    ]);
    let mut v = vec![
        json!({"id": "clip_length_s", "group": "Recording", "label": "Clip length", "type": "enum",
               "options": [{"value": 60, "label": "1 minute"}, {"value": 120, "label": "2 minutes"}, {"value": 180, "label": "3 minutes"}],
               "apply": "live", "help": "Takes effect from the next clip."}),
        json!({"id": "audio", "group": "Recording", "label": "Record sound", "type": "bool", "apply": "live",
               "help": "Takes effect from the next clip."}),
        json!({"id": "gsensor_sensitivity", "group": "Events", "label": "Impact sensitivity while driving", "type": "enum",
               "options": sens, "apply": "live"}),
        json!({"id": "gsensor_parking_sensitivity", "group": "Events", "label": "Impact sensitivity while parked", "type": "enum",
               "options": sens, "apply": "live"}),
        json!({"id": "event_pre_s", "group": "Events", "label": "Protect before an impact", "type": "int", "min": 0, "max": 30, "unit": "s", "apply": "live"}),
        json!({"id": "event_post_s", "group": "Events", "label": "Protect after an impact", "type": "int", "min": 5, "max": 30, "unit": "s", "apply": "live"}),
        json!({"id": "gps_log_days", "group": "Privacy", "label": "Keep GPS logs", "type": "enum",
               "options": [{"value": 0, "label": "Until space is needed"}, {"value": 7, "label": "7 days"}, {"value": 30, "label": "30 days"}, {"value": 90, "label": "90 days"}],
               "apply": "live"}),
    ];
    if cfg!(feature = "encryption") {
        v.push(json!({"id": "encryption", "group": "Privacy", "label": "Encrypt recordings", "type": "bool", "apply": "restart",
                      "help": "Prototype (S7). Encrypted clips can only be played through the app."}));
    }
    Value::Array(v)
}

/// Why a value was refused.
pub type Errors = BTreeMap<String, String>;

impl Settings {
    /// Loads from the data directory (defaults if absent).
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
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
    /// Returns the changed ids with `[old, new]`.
    pub fn patch(
        &mut self,
        values: &serde_json::Map<String, Value>,
    ) -> Result<BTreeMap<String, Value>, Errors> {
        let mut next = self.clone();
        let mut errors = Errors::new();
        for (k, v) in values {
            let bad = |e: &mut Errors, why: &str| {
                e.insert(k.clone(), why.to_owned());
            };
            match k.as_str() {
                "clip_length_s" => match v.as_u64() {
                    Some(n @ (60 | 120 | 180)) => next.clip_length_s = n as u32,
                    _ => bad(&mut errors, "one of 60, 120, 180"),
                },
                "audio" => match v.as_bool() {
                    Some(b) => next.audio = b,
                    None => bad(&mut errors, "true or false"),
                },
                "gsensor_sensitivity" | "gsensor_parking_sensitivity" => {
                    match v.as_str().and_then(Sensitivity::parse) {
                        Some(s) if k == "gsensor_sensitivity" => {
                            next.gsensor_sensitivity = s.name().into()
                        }
                        Some(s) => next.gsensor_parking_sensitivity = s.name().into(),
                        None => bad(&mut errors, "off, low, mid or high"),
                    }
                }
                "event_pre_s" => match v.as_u64() {
                    Some(n) if n <= 30 => next.event_pre_s = n as u32,
                    _ => bad(&mut errors, "0 to 30"),
                },
                "event_post_s" => match v.as_u64() {
                    Some(n) if (5..=30).contains(&n) => next.event_post_s = n as u32,
                    _ => bad(&mut errors, "5 to 30"),
                },
                "gps_log_days" => match v.as_u64() {
                    Some(n @ (0 | 7 | 30 | 90)) => next.gps_log_days = n as u32,
                    _ => bad(&mut errors, "one of 0, 7, 30, 90"),
                },
                "encryption" if cfg!(feature = "encryption") => match v.as_bool() {
                    Some(b) => next.encryption = b,
                    None => bad(&mut errors, "true or false"),
                },
                _ => {
                    errors.insert(k.clone(), "unknown_setting".into());
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let old = self.values();
        let new = next.values();
        let mut changed = BTreeMap::new();
        for k in values.keys() {
            if old.get(k) != new.get(k) {
                changed.insert(k.clone(), json!([old.get(k), new.get(k)]));
            }
        }
        *self = next;
        Ok(changed)
    }

    /// Driving threshold (g).
    pub fn driving_threshold(&self) -> Option<f32> {
        Sensitivity::parse(&self.gsensor_sensitivity).and_then(Sensitivity::driving_g)
    }

    /// Parking threshold (g).
    pub fn parking_threshold(&self) -> Option<f32> {
        Sensitivity::parse(&self.gsensor_parking_sensitivity).and_then(Sensitivity::parking_g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
