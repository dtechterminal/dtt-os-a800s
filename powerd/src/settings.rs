//! User settings owned by powerd (API.md §10: from Phase 2 each service defines its own ids).
//! Stored in `/data/powerd.json`, written atomically.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// powerd's settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `parking.enabled`: go to parking mode after the ignition goes off.
    #[serde(rename = "parking.enabled")]
    pub parking_enabled: bool,
    /// `parking.delay_s`: seconds between ignition off and parking mode.
    #[serde(rename = "parking.delay_s")]
    pub parking_delay_s: u64,
    /// `parking.max_h`: switch off after this many hours in parking mode.
    #[serde(rename = "parking.max_h")]
    pub parking_max_h: u64,
    /// `power.acc_wired`: `auto` (ACC seen on since boot, or the camera restarted while parked:
    /// `Daemon::parked_marker`), `yes` (hardwire kit) or `no` (USB).
    #[serde(rename = "power.acc_wired")]
    pub acc_wired: String,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            parking_enabled: true,
            parking_delay_s: 300,
            parking_max_h: 24,
            acc_wired: "auto".into(),
        }
    }
}

/// Schema for clients (shell, camweb), API.md §10 style.
pub fn schema() -> Value {
    json!([
        {"id": "parking.enabled", "type": "bool", "label": "Parking mode"},
        {"id": "parking.delay_s", "type": "int", "min": 0, "max": 3600, "unit": "s", "label": "Start after ignition off"},
        {"id": "parking.max_h", "type": "int", "min": 1, "max": 168, "unit": "h", "label": "Switch off after"},
        {"id": "power.acc_wired", "type": "enum", "values": ["auto", "yes", "no"], "label": "Ignition wire"}
    ])
}

impl Settings {
    /// Loads; defaults for a missing or bad file.
    pub fn load(path: &std::path::Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Writes atomically (temp file, fsync, rename).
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

    /// As a JSON object keyed by id.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Sets one id from a JSON value, validating type and range.
    pub fn set(&mut self, id: &str, v: &Value) -> Result<(), String> {
        let int = |min: u64, max: u64| {
            v.as_u64()
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| format!("{id}: integer {min}..{max}"))
        };
        match id {
            "parking.enabled" => {
                self.parking_enabled = v.as_bool().ok_or("parking.enabled: bool")?
            }
            "parking.delay_s" => self.parking_delay_s = int(0, 3600)?,
            "parking.max_h" => self.parking_max_h = int(1, 168)?,
            "power.acc_wired" => match v.as_str() {
                Some(s @ ("auto" | "yes" | "no")) => self.acc_wired = s.to_string(),
                _ => return Err("power.acc_wired: auto, yes or no".into()),
            },
            _ => return Err(format!("unknown setting {id}")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_validates() {
        let mut s = Settings::default();
        assert!(s.set("parking.delay_s", &json!(60)).is_ok());
        assert_eq!(s.parking_delay_s, 60);
        assert!(s.set("parking.delay_s", &json!(-1)).is_err());
        assert!(s.set("parking.max_h", &json!(0)).is_err());
        assert!(s.set("power.acc_wired", &json!("maybe")).is_err());
        assert!(
            s.set("rear.enabled", &json!(false)).is_err(),
            "D18: no rear switch here"
        );
        assert_eq!(s.to_value()["parking.delay_s"], 60);
    }
}
