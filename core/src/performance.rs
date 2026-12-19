//! Performance mode, API.md §17: test setups and presets, the live sample pushed on the events
//! socket, saved results and laps. The state section is [`crate::events::PerformanceSection`].
//!
//! Units are in the field names (API.md §2.1): speeds in m/s (`_mps`), distances in metres
//! (`_m`), times in seconds (`_s`), accelerations in m/s² (`_mps2`) or g (`_g`). Enum-like
//! values are strings so a new value never breaks a client.

use serde::{Deserialize, Serialize};

/// km/h → m/s.
pub const KMH: f64 = 1.0 / 3.6;
/// mph → m/s (exact: 1 mph = 0.44704 m/s).
pub const MPH: f64 = 0.44704;
/// One foot of rollout (drag-strip convention), metres.
pub const ROLLOUT_M: f64 = 0.3048;
/// Standard gravity, m/s².
pub const G: f64 = 9.80665;
/// Highest speed a test may name (300 km/h).
pub const MAX_TEST_SPEED_MPS: f64 = 300.0 * KMH;
/// One mile, metres (exact).
pub const MILE_M: f64 = 1609.344;
/// Shortest and longest distance a distance test may name (`end_distance_m`).
pub const DISTANCE_TEST_M: (f64, f64) = (10.0, 3000.0);

/// `test.kind`.
pub mod kind {
    /// Acceleration from a lower to a higher speed.
    pub const ACCEL: &str = "accel";
    /// Deceleration (braking) from a higher to a lower speed.
    pub const DECEL: &str = "decel";
    /// A lap-timing session (results only).
    pub const LAP: &str = "lap";
}

/// What starts a deceleration test (`test.trigger`).
pub mod trigger {
    /// The speed crossing the start speed (speed-to-speed method).
    pub const SPEED: &str = "speed";
    /// The accelerometer's longitudinal deceleration passing `accel_trigger_g` (needs a
    /// learned mounting; API.md §17.3).
    pub const ACCEL: &str = "accel";
}

/// A test setup (`PUT /api/v1/performance/test`, `performance.test`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TestSetup {
    /// `accel` or `decel` (may be left out with a preset).
    #[serde(default)]
    pub kind: String,
    /// Preset id (`0_100_kmh`, …) or `custom`; filled in by the camera. With a preset the
    /// speeds and kind come from the preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Start speed. 0 is a standing start.
    #[serde(default)]
    pub start_speed_mps: f64,
    /// End speed. 0 ends a deceleration test at a stop.
    #[serde(default)]
    pub end_speed_mps: f64,
    /// Standing acceleration starts only: time starts after the first foot travelled.
    #[serde(default)]
    pub rollout: bool,
    /// Deceleration tests: `speed` (default) or `accel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// Deceleration threshold for `trigger: accel`, in g (default 0.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accel_trigger_g: Option<f64>,
    /// Display unit the preset was named in (`kmh` or `mph`); results are always in SI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Distance tests (standing acceleration only): the test ends when this many metres have
    /// been covered since the start (after rollout, if on), not at `end_speed_mps`, which is
    /// then ignored. The result's `trap_speed_mps` is the speed at the line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_distance_m: Option<f64>,
}

impl TestSetup {
    /// Checks a setup a client sent; returns the API `invalid_value` message on failure.
    pub fn validate(&self) -> Result<(), String> {
        let ok_speed = |v: f64| v.is_finite() && (0.0..=MAX_TEST_SPEED_MPS).contains(&v);
        if !ok_speed(self.start_speed_mps) || !ok_speed(self.end_speed_mps) {
            return Err("speeds must be between 0 and 300 km/h".into());
        }
        if let Some(d) = self.end_distance_m {
            if self.kind != kind::ACCEL || self.start_speed_mps > 0.0 {
                return Err("a distance test is a standing acceleration test".into());
            }
            if !(d.is_finite() && (DISTANCE_TEST_M.0..=DISTANCE_TEST_M.1).contains(&d)) {
                return Err("end_distance_m must be between 10 and 3000".into());
            }
        }
        match self.kind.as_str() {
            kind::ACCEL => {
                if self.end_distance_m.is_none()
                    && self.end_speed_mps < self.start_speed_mps + 5.0 * KMH
                {
                    return Err("an acceleration test ends at least 5 km/h above its start".into());
                }
                if self.trigger.as_deref().is_some_and(|t| t != trigger::SPEED) {
                    return Err("acceleration tests start on speed only".into());
                }
            }
            kind::DECEL => {
                if self.start_speed_mps < self.end_speed_mps + 5.0 * KMH {
                    return Err("a deceleration test starts at least 5 km/h above its end".into());
                }
                if self.start_speed_mps < 10.0 * KMH {
                    return Err("a deceleration test starts at 10 km/h or more".into());
                }
                if self.rollout {
                    return Err("rollout applies to standing acceleration starts only".into());
                }
                match self.trigger.as_deref() {
                    None | Some(trigger::SPEED) | Some(trigger::ACCEL) => {}
                    Some(t) => return Err(format!("unknown trigger {t}")),
                }
                if let Some(g) = self.accel_trigger_g
                    && !(g.is_finite() && (0.1..=1.5).contains(&g))
                {
                    return Err("accel_trigger_g must be between 0.1 and 1.5".into());
                }
            }
            k => return Err(format!("unknown test kind {k}")),
        }
        if self.rollout && self.start_speed_mps > 0.0 {
            return Err("rollout applies to standing starts only".into());
        }
        if let Some(u) = &self.unit
            && u != "kmh"
            && u != "mph"
        {
            return Err("unit must be kmh or mph".into());
        }
        Ok(())
    }

    /// The trigger in effect (`speed` unless `accel` was asked for).
    pub fn trigger(&self) -> &str {
        self.trigger.as_deref().unwrap_or(trigger::SPEED)
    }

    /// Deceleration threshold in g for the accelerometer trigger.
    pub fn accel_trigger_g(&self) -> f64 {
        self.accel_trigger_g.unwrap_or(0.3)
    }

    /// Short label in the setup's own unit, e.g. `0–100 km/h`, `1/4 mile`, `0–400 m`.
    pub fn label(&self) -> String {
        if let Some(d) = self.end_distance_m {
            return distance_label(d);
        }
        let (f, u) = if self.unit.as_deref() == Some("mph") {
            (MPH, "mph")
        } else {
            (KMH, "km/h")
        };
        let a = (self.start_speed_mps / f).round() as i64;
        let b = (self.end_speed_mps / f).round() as i64;
        format!("{a}–{b} {u}")
    }
}

/// The name of a test distance: the drag-strip fractions of a mile and 60 ft by name, anything
/// else in metres.
pub fn distance_label(d: f64) -> String {
    const NAMED: [(f64, &str); 6] = [
        (18.288, "60 ft"),
        (MILE_M / 8.0, "1/8 mile"),
        (304.8, "1000 ft"),
        (MILE_M / 4.0, "1/4 mile"),
        (MILE_M / 2.0, "1/2 mile"),
        (MILE_M, "1 mile"),
    ];
    match NAMED.iter().find(|(m, _)| (d - m).abs() < 0.01) {
        Some((_, n)) => (*n).into(),
        None => format!("0–{} m", d.round() as i64),
    }
}

/// A preset (`GET /api/v1/performance/presets`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Preset {
    /// Stable id.
    pub id: String,
    /// Display label.
    pub label: String,
    /// The setup it stands for.
    pub test: TestSetup,
}

fn preset(id: &str, kind: &str, from: f64, to: f64, unit: &str) -> Preset {
    let f = if unit == "mph" { MPH } else { KMH };
    let test = TestSetup {
        kind: kind.into(),
        preset: Some(id.into()),
        start_speed_mps: from * f,
        end_speed_mps: to * f,
        rollout: false,
        trigger: (kind == kind::DECEL).then(|| trigger::SPEED.into()),
        accel_trigger_g: None,
        unit: Some(unit.into()),
        end_distance_m: None,
    };
    Preset {
        id: id.into(),
        label: test.label(),
        test,
    }
}

/// The built-in presets, in display order.
pub fn presets() -> Vec<Preset> {
    vec![
        preset("0_100_kmh", kind::ACCEL, 0.0, 100.0, "kmh"),
        preset("0_60_mph", kind::ACCEL, 0.0, 60.0, "mph"),
        preset("100_0_kmh", kind::DECEL, 100.0, 0.0, "kmh"),
        preset("60_0_mph", kind::DECEL, 60.0, 0.0, "mph"),
    ]
}

/// The setup of preset `id`, if it exists.
pub fn preset_setup(id: &str) -> Option<TestSetup> {
    presets().into_iter().find(|p| p.id == id).map(|p| p.test)
}

/// A start/finish line: through a point, perpendicular to a heading (API.md §17.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LapLine {
    /// Latitude of the point, degrees.
    pub lat: f64,
    /// Longitude of the point, degrees.
    pub lon: f64,
    /// Direction of travel across the line, degrees from north.
    pub heading_deg: f64,
    /// Total width of the line (centred on the point).
    pub width_m: f64,
}

impl LapLine {
    /// Checks a line a client sent.
    pub fn validate(&self) -> Result<(), String> {
        if !(self.lat.is_finite() && (-90.0..=90.0).contains(&self.lat))
            || !(self.lon.is_finite() && (-180.0..=180.0).contains(&self.lon))
        {
            return Err("lat/lon out of range".into());
        }
        if !(self.heading_deg.is_finite() && (0.0..360.0).contains(&self.heading_deg)) {
            return Err("heading_deg must be in [0, 360)".into());
        }
        if !(self.width_m.is_finite() && (4.0..=200.0).contains(&self.width_m)) {
            return Err("width_m must be between 4 and 200".into());
        }
        Ok(())
    }
}

/// Live values of a running test inside a [`LiveSample`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RunLive {
    /// Seconds since the test started.
    pub elapsed_s: f64,
    /// Metres since the test started.
    pub distance_m: f64,
}

/// Live values of a lap session inside a [`LiveSample`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LapLive {
    /// Current lap number (1 = the first lap after the first crossing; 0 = before it).
    pub lap: u32,
    /// Seconds into the current lap.
    pub elapsed_s: f64,
    /// Metres into the current lap.
    pub distance_m: f64,
    /// Running delta to the reference lap at the same distance (negative = ahead). Omitted
    /// without a reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_s: Option<f64>,
}

/// One live sample (`type: "performance"` on the events socket, API.md §17.2): one per GPS fix
/// while performance mode is active, at most 10 a second.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LiveSample {
    /// GPS time of the fix, RFC 3339 with milliseconds.
    pub time: String,
    /// The fix is valid (RMC status A).
    pub valid: bool,
    /// Ground speed.
    pub speed_mps: f64,
    /// Course over ground, omitted while standing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading_deg: Option<f64>,
    /// Position, omitted without a fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    /// Position, omitted without a fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    /// Satellites in use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satellites: Option<u32>,
    /// Measured fix rate over the last 2 s.
    pub rate_hz: f64,
    /// Longitudinal acceleration in g (positive = speeding up).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub g_long: Option<f64>,
    /// Lateral acceleration in g, only from the accelerometer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub g_lat: Option<f64>,
    /// Where `g_long` comes from: `accel` or `gps` (speed change between fixes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub g_source: Option<String>,
    /// Highest speed since the last speed reset.
    pub max_speed_mps: f64,
    /// Average moving speed since the last speed reset.
    pub avg_speed_mps: f64,
    /// Distance since the last speed reset.
    pub trip_distance_m: f64,
    /// Moving time since the last speed reset.
    pub trip_time_s: f64,
    /// A running test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunLive>,
    /// A lap session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lap: Option<LapLive>,
}

/// One lap of a lap session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Lap {
    /// 1-based lap number.
    pub n: u32,
    /// Lap time.
    pub time_s: f64,
    /// Distance travelled in the lap.
    pub distance_m: f64,
    /// Highest speed.
    pub max_speed_mps: f64,
    /// Lowest speed.
    pub min_speed_mps: f64,
    /// `good`, `fair` or `poor` (§17.4).
    pub quality: String,
    /// GPS time at the start of the lap.
    pub started_at: String,
}

/// A saved result as listed (`GET /api/v1/performance/results`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ResultSummary {
    /// Result id (`YYYYMMDD-HHMMSS-a|d|l`, GPS time; `-n` added on a clash).
    pub id: String,
    /// `accel`, `decel` or `lap`.
    pub kind: String,
    /// The setup (tests only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<TestSetup>,
    /// GPS time of the start (test start, or the lap session's first crossing).
    pub started_at: String,
    /// Camera wall time of the start (clip names use it), when the camera clock was readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_time: Option<String>,
    /// Test time (tests) or best lap (lap sessions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_s: Option<f64>,
    /// Distance covered by the test (deceleration: stopping distance).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_m: Option<f64>,
    /// Speed when the test started (the trigger speed for `trigger: accel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_speed_mps: Option<f64>,
    /// Deceleration tests: mean fully developed deceleration (ECE R13, 0.8·v0 to 0.1·v0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mfdd_mps2: Option<f64>,
    /// Deceleration tests started by the accelerometer: the distance scaled to the nominal
    /// start speed, `distance × (nominal / actual)²`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected_distance_m: Option<f64>,
    /// Peak longitudinal acceleration during the test, g (sign as in the live sample).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_g: Option<f64>,
    /// Distance tests: the speed when the end distance was reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trap_speed_mps: Option<f64>,
    /// Tests: GPS altitude at the end minus at the start (positive = uphill), each the mean of
    /// the fixes within 0.5 s. Omitted without altitudes or when the test covered under 10 m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevation_change_m: Option<f64>,
    /// Tests: `elevation_change_m` over the distance covered, in percent (positive = uphill).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slope_pct: Option<f64>,
    /// `good`, `fair` or `poor` (§17.4).
    pub quality: String,
    /// Why the quality is not `good`: `low_rate`, `gap`, `invalid_fix`, `few_satellites`,
    /// `high_hdop`.
    #[serde(default)]
    pub quality_notes: Vec<String>,
    /// How the times were measured: `gps` (crossings interpolated between fixes) or `fused`
    /// (crossings interpolated on the GPS + accelerometer speed, perf/README.md "Fusion").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<String>,
    /// Mean fix rate during the test.
    pub rate_hz: f64,
    /// Longest time between two valid fixes during the test.
    pub max_gap_s: f64,
    /// Fewest satellites in use during the test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_satellites: Option<u32>,
    /// Highest HDOP during the test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hdop: Option<f64>,
    /// Lap sessions: completed laps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub laps: Option<u32>,
    /// Clips that overlap the result, with the part of each clip it covers (open them with the
    /// files API, §8; their telemetry with §8.7).
    #[serde(default)]
    pub clips: Vec<ClipRange>,
}

/// The part of a clip a result covers. A GPS instant `t` of the result inside this piece is at
/// `clip_from_s + (t − started_at − result_from_s)` seconds into the clip.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ClipRange {
    /// Clip id (`<Category>/<base>`).
    pub clip_id: String,
    /// Seconds into the clip where this piece starts (≥ 0).
    pub clip_from_s: f64,
    /// Seconds into the clip where it ends.
    pub clip_to_s: f64,
    /// Seconds after the result's `started_at` where this piece starts (negative for the lead-in
    /// before a test's start).
    pub result_from_s: f64,
}

/// One trace point of a saved result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TracePoint {
    /// Seconds since the result's start (negative before it).
    pub t_s: f64,
    /// Speed.
    pub speed_mps: f64,
    /// Metres since the start (negative before it).
    pub distance_m: f64,
    /// Position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    /// Position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    /// Course over ground.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading_deg: Option<f64>,
    /// Longitudinal acceleration, g.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub g_long: Option<f64>,
    /// GPS altitude above mean sea level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_m: Option<f64>,
}

/// A saved result in full (`GET /api/v1/performance/results/{id}`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ResultDetail {
    /// The listing fields.
    #[serde(flatten)]
    pub summary: ResultSummary,
    /// Lap sessions: the laps.
    #[serde(default)]
    pub laps_list: Vec<Lap>,
    /// Lap sessions: the line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<LapLine>,
    /// Trace, at most `?max=` points (default 2000), evenly downsampled.
    #[serde(default)]
    pub trace: Vec<TracePoint>,
}

/// `GET /api/v1/performance/results`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ResultsPage {
    /// Newest first.
    pub items: Vec<ResultSummary>,
    /// Pass as `cursor` for the next page; `null` on the last.
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// True for a result id as the camera makes them (`[0-9a-z-]`, at most 40 bytes, starts with a
/// digit), so ids are safe as file names and path segments.
pub fn is_result_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id.as_bytes()[0].is_ascii_digit()
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_valid_and_labelled() {
        let p = presets();
        assert_eq!(p.len(), 4);
        for x in &p {
            x.test.validate().unwrap();
        }
        assert_eq!(p[0].label, "0–100 km/h");
        assert_eq!(p[1].label, "0–60 mph");
        assert_eq!(p[2].label, "100–0 km/h");
        assert!((p[1].test.end_speed_mps - 26.8224).abs() < 1e-9);
    }

    #[test]
    fn setup_rules() {
        let mut t = preset_setup("0_100_kmh").unwrap();
        t.rollout = true;
        t.validate().unwrap();
        t.start_speed_mps = 80.0 * KMH;
        assert!(t.validate().is_err(), "rollout on a rolling start");
        t.rollout = false;
        t.end_speed_mps = 82.0 * KMH;
        assert!(t.validate().is_err(), "too short");
        let mut d = preset_setup("100_0_kmh").unwrap();
        d.trigger = Some("accel".into());
        d.accel_trigger_g = Some(2.0);
        assert!(d.validate().is_err());
        d.accel_trigger_g = Some(0.4);
        d.validate().unwrap();
        d.kind = "jump".into();
        assert!(d.validate().is_err());
    }

    #[test]
    fn distance_tests() {
        let mut q = preset_setup("0_100_kmh").unwrap();
        q.end_distance_m = Some(MILE_M / 4.0);
        q.end_speed_mps = 0.0;
        q.rollout = true;
        q.validate().unwrap();
        assert_eq!(q.label(), "1/4 mile");
        q.end_distance_m = Some(400.0);
        assert_eq!(q.label(), "0–400 m");
        q.end_distance_m = Some(5.0);
        assert!(q.validate().is_err(), "too short");
        q.end_distance_m = Some(400.0);
        q.start_speed_mps = 50.0 * KMH;
        q.rollout = false;
        assert!(q.validate().is_err(), "rolling distance test");
        let mut d = preset_setup("100_0_kmh").unwrap();
        d.end_distance_m = Some(400.0);
        assert!(d.validate().is_err(), "decel distance test");
        let json = r#"{"preset":"custom","kind":"accel","start_speed_mps":0,"end_speed_mps":0,"end_distance_m":201.168}"#;
        let t: TestSetup = serde_json::from_str(json).unwrap();
        t.validate().unwrap();
        assert_eq!(t.label(), "1/8 mile");
    }

    #[test]
    fn ids() {
        assert!(is_result_id("20261219-101500-a"));
        assert!(is_result_id("20261219-101500-a-2"));
        assert!(!is_result_id("../x"));
        assert!(!is_result_id("A"));
        assert!(!is_result_id(""));
    }
}
