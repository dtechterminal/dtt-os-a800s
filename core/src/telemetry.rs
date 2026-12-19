//! Per-clip telemetry sidecar (CONTRACTS "Storage", API.md §8.7): GPS fixes at the GPS rate
//! with the camera clock, and the accelerometer, keyed to a clip id. The format is the same
//! whichever recorder made the clip: in Phase 1 `perfd` writes it next to cardv's clips, later
//! `recorderd` writes it itself. Readers: camweb (`/telemetry`, `.srt`), the app's overlays.
//!
//! File: `<Category>/.tlm/<clip base>.jsonl` (one file per clip, both cameras). JSON Lines:
//! - line 1, the header object (`"format": "dtt-telemetry"`);
//! - records: JSON arrays in the header's `fields` order (new fields are only ever appended;
//!   readers map by name and ignore ones they do not know);
//! - marks: objects with `"mark"` (test start/end, lap), at any point after the header;
//! - fused samples: `{"f":[t_ms,speed_mps,g_long,g_lat]}` at the accelerometer's rate, once
//!   the writer's accelerometer axis is learned.
//!
//! Unknown objects and malformed lines (a power cut can cut the last line) are skipped.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::media::{Category, ClipName, LocalTime};

/// The header's `format`.
pub const FORMAT: &str = "dtt-telemetry";
/// The header's `version`.
pub const VERSION: u32 = 1;
/// The sidecar folder inside a category folder.
pub const DIR: &str = ".tlm";
/// The sidecar extension.
pub const EXT: &str = "jsonl";
/// Record fields of version 1, in order.
pub const FIELDS: [&str; 16] = [
    "t_ms",
    "offset_ms",
    "lat",
    "lon",
    "speed_mps",
    "heading_deg",
    "alt_m",
    "fix",
    "sats",
    "hdop",
    "acc_m",
    "ax",
    "ay",
    "az",
    "g_long",
    "g_lat",
];

/// The sidecar path of a clip, relative to the SD root: `<Category>/.tlm/<base>.jsonl`.
pub fn sidecar_path(cat: Category, base: &str) -> String {
    format!("{}/{DIR}/{base}.{EXT}", cat.folder())
}

/// The sidecar path of a clip id (`<Category>/<base>`).
pub fn sidecar_path_for_id(clip_id: &str) -> Option<String> {
    let (cat, base) = clip_id.split_once('/')?;
    let cat = Category::from_folder(cat)?;
    let probe = format!("{base}F.mp4");
    ClipName::parse(&probe).ok()?;
    Some(sidecar_path(cat, base))
}

/// The time-and-index key of a clip base (`20261217-101500-000101`, the base without its type
/// code): the recorder may move a clip to another category (lock) and change its type code.
pub fn clip_key(base: &str) -> Option<&str> {
    base.get(2..).filter(|k| k.len() == 22)
}

/// Finds the sidecar of a clip id under `sd`: at its own path, or (when the clip moved to
/// another category) at the path of the same time and index in another category.
pub fn find_sidecar(sd: &Path, clip_id: &str) -> Option<PathBuf> {
    let own = sd.join(sidecar_path_for_id(clip_id)?);
    if own.is_file() {
        return Some(own);
    }
    let key = clip_key(clip_id.split_once('/')?.1)?;
    for cat in Category::ALL {
        let dir = sd.join(cat.folder()).join(DIR);
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if let Some(b) = n.strip_suffix(".jsonl")
                && clip_key(b) == Some(key)
            {
                return Some(e.path());
            }
        }
    }
    None
}

/// Camera wall-clock time as milliseconds of a "local Unix" timeline (the local date and time
/// read as if it were UTC), the clock clip names use.
pub fn local_ms(t: &LocalTime) -> i64 {
    let days = days_from_civil(i64::from(t.year), u32::from(t.month), u32::from(t.day));
    (days * 86_400 + i64::from(t.hour) * 3600 + i64::from(t.minute) * 60 + i64::from(t.second))
        * 1000
}

/// Formats local milliseconds as `YYYY-MM-DDTHH:MM:SS.mmm`.
pub fn format_local_ms(ms: i64) -> String {
    let s = crate::time::format_rfc3339(ms.div_euclid(1000));
    format!("{}.{:03}", s.trim_end_matches('Z'), ms.rem_euclid(1000))
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.mmm]` local time into local milliseconds.
pub fn parse_local_ms(s: &str) -> Option<i64> {
    let t = LocalTime::parse(s.get(..19)?)?;
    let frac = match s.get(19..)? {
        "" => 0,
        f => {
            let d = f.strip_prefix('.')?;
            if d.is_empty() || d.len() > 3 || !d.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            d.parse::<i64>().ok()? * 10_i64.pow(3 - d.len() as u32)
        }
    };
    Some(local_ms(&t) + frac)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The GPS receiver of a sidecar.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GpsInfo {
    /// Receiver, e.g. `URANUS5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<String>,
    /// Fix rate when the clip started (it may change during the clip; records carry times).
    pub rate_hz: f64,
}

/// The accelerometer of a sidecar.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AccelInfo {
    /// Chip, e.g. `MC3413`.
    pub chip: String,
    /// Full scale, ± g.
    pub range_g: f64,
    /// Output data rate, Hz.
    pub rate_hz: f64,
    /// `ax`/`ay`/`az` frame: `chip` (the chip's own axes, as mounted).
    pub axes: String,
}

/// The first line of a sidecar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Header {
    /// Always [`FORMAT`].
    pub format: String,
    /// [`VERSION`].
    pub version: u32,
    /// Clip id when the file was started (the clip may move category later).
    pub clip_id: String,
    /// Camera wall-clock time of the clip's first frame, `YYYY-MM-DDTHH:MM:SS.mmm`.
    pub clip_start_local: String,
    /// How `clip_start_local` was found: `recorder` (the recorder knows it), `created` (the
    /// clip file appeared then) or `name` (the second in the clip name).
    pub clip_start_source: String,
    /// Writer, e.g. `perfd` or `recorderd`.
    pub writer: String,
    /// GPS.
    pub gps: GpsInfo,
    /// Accelerometer (absent when there is none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accel: Option<AccelInfo>,
    /// Record field names, in order.
    pub fields: Vec<String>,
}

impl Header {
    /// A version-1 header.
    pub fn new(
        clip_id: &str,
        clip_start_local_ms: i64,
        source: &str,
        writer: &str,
        gps: GpsInfo,
        accel: Option<AccelInfo>,
    ) -> Header {
        Header {
            format: FORMAT.into(),
            version: VERSION,
            clip_id: clip_id.into(),
            clip_start_local: format_local_ms(clip_start_local_ms),
            clip_start_source: source.into(),
            writer: writer.into(),
            gps,
            accel,
            fields: FIELDS.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// `clip_start_local` in local milliseconds.
    pub fn clip_start_ms(&self) -> Option<i64> {
        parse_local_ms(&self.clip_start_local)
    }
}

/// One fix.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Record {
    /// GPS time, UTC Unix milliseconds.
    pub t_ms: i64,
    /// Camera clock minus GPS time, ms (camera local ms = `t_ms + offset_ms`).
    pub offset_ms: i64,
    /// Degrees (WGS 84).
    pub lat: Option<f64>,
    /// Degrees.
    pub lon: Option<f64>,
    /// m/s.
    pub speed_mps: Option<f64>,
    /// Degrees from north (course over ground).
    pub heading_deg: Option<f64>,
    /// m above mean sea level.
    pub alt_m: Option<f64>,
    /// 0 no fix, 2 2D, 3 3D.
    pub fix: u8,
    /// Satellites used.
    pub sats: Option<u32>,
    /// HDOP.
    pub hdop: Option<f64>,
    /// Horizontal accuracy (1σ, m) when the receiver reports it (`GST`).
    pub acc_m: Option<f64>,
    /// Accelerometer, g, chip axes (mean since the previous record).
    pub ax: Option<f64>,
    /// g.
    pub ay: Option<f64>,
    /// g.
    pub az: Option<f64>,
    /// Longitudinal g in the vehicle frame (forward positive) once the axis is known.
    pub g_long: Option<f64>,
    /// Lateral g (left positive).
    pub g_lat: Option<f64>,
}

impl Record {
    /// Camera local milliseconds of this fix.
    pub fn local_ms(&self) -> i64 {
        self.t_ms + self.offset_ms
    }

    /// Seconds into the clip.
    pub fn clip_time_s(&self, clip_start_ms: i64) -> f64 {
        (self.local_ms() - clip_start_ms) as f64 / 1000.0
    }

    /// The compact JSON array line (no newline).
    pub fn to_line(&self) -> String {
        let mut s = String::with_capacity(112);
        let _ = write!(s, "[{},{}", self.t_ms, self.offset_ms);
        let num = |s: &mut String, v: Option<f64>, dp: usize| match v.filter(|x| x.is_finite()) {
            Some(x) => {
                let _ = write!(s, ",{x:.dp$}");
                // Trim trailing zeros to keep lines short.
                if dp > 0 {
                    while s.ends_with('0') {
                        s.pop();
                    }
                    if s.ends_with('.') {
                        s.pop();
                    }
                }
            }
            None => s.push_str(",null"),
        };
        num(&mut s, self.lat, 7);
        num(&mut s, self.lon, 7);
        num(&mut s, self.speed_mps, 2);
        num(&mut s, self.heading_deg, 1);
        num(&mut s, self.alt_m, 1);
        let _ = write!(s, ",{}", self.fix);
        match self.sats {
            Some(n) => {
                let _ = write!(s, ",{n}");
            }
            None => s.push_str(",null"),
        }
        num(&mut s, self.hdop, 1);
        num(&mut s, self.acc_m, 1);
        num(&mut s, self.ax, 3);
        num(&mut s, self.ay, 3);
        num(&mut s, self.az, 3);
        num(&mut s, self.g_long, 3);
        num(&mut s, self.g_lat, 3);
        s.push(']');
        s
    }

    /// Reads an array with the given field names.
    pub fn from_values(fields: &[String], v: &[Value]) -> Option<Record> {
        let mut r = Record::default();
        let mut have_t = false;
        for (name, x) in fields.iter().zip(v) {
            let f = x.as_f64();
            match name.as_str() {
                "t_ms" => {
                    r.t_ms = x.as_i64()?;
                    have_t = true;
                }
                "offset_ms" => r.offset_ms = x.as_i64().unwrap_or(0),
                "lat" => r.lat = f,
                "lon" => r.lon = f,
                "speed_mps" => r.speed_mps = f,
                "heading_deg" => r.heading_deg = f,
                "alt_m" => r.alt_m = f,
                "fix" => r.fix = x.as_u64().unwrap_or(0).min(3) as u8,
                "sats" => r.sats = x.as_u64().map(|n| n as u32),
                "hdop" => r.hdop = f,
                "acc_m" => r.acc_m = f,
                "ax" => r.ax = f,
                "ay" => r.ay = f,
                "az" => r.az = f,
                "g_long" => r.g_long = f,
                "g_lat" => r.g_lat = f,
                _ => {}
            }
        }
        have_t.then_some(r)
    }
}

/// A fused sample (GPS + accelerometer, at the accelerometer's rate): the line
/// `{"f":[t_ms,speed_mps,g_long,g_lat]}`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Fused {
    /// GPS time, UTC Unix milliseconds.
    pub t_ms: i64,
    /// Speed, m/s.
    pub speed_mps: f64,
    /// Longitudinal g (forward positive).
    pub g_long: f64,
    /// Lateral g (left positive).
    pub g_lat: f64,
}

impl Fused {
    /// The line (no newline).
    pub fn to_line(&self) -> String {
        format!(
            "{{\"f\":[{},{:.3},{:.3},{:.3}]}}",
            self.t_ms, self.speed_mps, self.g_long, self.g_lat
        )
    }
}

/// A marker: a test or lap event at a GPS time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Mark {
    /// `test_start`, `test_end`, `lap` (more may be added; readers skip unknown kinds).
    pub mark: String,
    /// GPS time, UTC Unix milliseconds.
    pub t_ms: i64,
    /// Performance result id, when the mark belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_id: Option<String>,
    /// Lap number for `lap` (the lap that ended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lap: Option<u32>,
    /// Elapsed seconds (`test_end`: the test time; `lap`: the lap time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_s: Option<f64>,
    /// Short label, e.g. `0–100 km/h`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A parsed sidecar.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Telemetry {
    /// Header (None when the first line is missing or not a header).
    pub header: Option<Header>,
    /// Records in file order.
    pub records: Vec<Record>,
    /// Marks.
    pub marks: Vec<Mark>,
    /// Fused samples (present once the accelerometer axis is learned).
    pub fused: Vec<Fused>,
}

/// Parses a sidecar, skipping what it does not understand.
pub fn parse(text: &str) -> Telemetry {
    let mut out = Telemetry::default();
    let mut fields: Vec<String> = FIELDS.iter().map(|s| s.to_string()).collect();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v {
            Value::Array(a) => {
                if let Some(r) = Record::from_values(&fields, &a) {
                    out.records.push(r);
                }
            }
            Value::Object(ref o) if o.get("format").and_then(Value::as_str) == Some(FORMAT) => {
                if let Ok(h) = serde_json::from_value::<Header>(v.clone()) {
                    fields.clone_from(&h.fields);
                    out.header.get_or_insert(h);
                }
            }
            Value::Object(ref o) if o.contains_key("f") => {
                if let Some(a) = o["f"].as_array()
                    && let (Some(t), Some(v), Some(gl), Some(gt)) = (
                        a.first().and_then(Value::as_i64),
                        a.get(1).and_then(Value::as_f64),
                        a.get(2).and_then(Value::as_f64),
                        a.get(3).and_then(Value::as_f64),
                    )
                {
                    out.fused.push(Fused {
                        t_ms: t,
                        speed_mps: v,
                        g_long: gl,
                        g_lat: gt,
                    });
                }
            }
            Value::Object(ref o) if o.contains_key("mark") => {
                if let Ok(m) = serde_json::from_value::<Mark>(v.clone()) {
                    out.marks.push(m);
                }
            }
            _ => {}
        }
    }
    out
}

/// Speed unit for the SubRip text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SpeedUnit {
    /// km/h.
    Kmh,
    /// mph.
    Mph,
}

fn srt_ts(ms: i64) -> String {
    let ms = ms.max(0);
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// SubRip subtitles for plain players: one cue per half second at most, from the clip's first
/// frame. Text: camera local date and time, position, speed, heading and satellites.
pub fn srt(t: &Telemetry, unit: SpeedUnit) -> String {
    let Some(start) = t.header.as_ref().and_then(Header::clip_start_ms) else {
        return String::new();
    };
    let mut cues: Vec<(i64, &Record)> = Vec::new();
    for r in &t.records {
        let at = r.local_ms() - start;
        if at < 0 {
            continue;
        }
        if cues.last().is_none_or(|(p, _)| at - p >= 450) {
            cues.push((at, r));
        }
    }
    let mut s = String::new();
    for (i, (at, r)) in cues.iter().enumerate() {
        let end = cues.get(i + 1).map_or(at + 1000, |(n, _)| *n);
        let when = format_local_ms(r.local_ms());
        let _ = write!(
            s,
            "{}\r\n{} --> {}\r\n{} {}",
            i + 1,
            srt_ts(*at),
            srt_ts(end),
            &when[..10],
            &when[11..19]
        );
        match (r.lat, r.lon, r.fix) {
            (Some(lat), Some(lon), f) if f > 0 => {
                let _ = write!(
                    s,
                    "  {:.5}°{} {:.5}°{}",
                    lat.abs(),
                    if lat >= 0.0 { 'N' } else { 'S' },
                    lon.abs(),
                    if lon >= 0.0 { 'E' } else { 'W' }
                );
            }
            _ => s.push_str("  no GPS fix"),
        }
        s.push_str("\r\n");
        if let Some(v) = r.speed_mps.filter(|_| r.fix > 0) {
            let (x, u) = match unit {
                SpeedUnit::Kmh => (v * 3.6, "km/h"),
                SpeedUnit::Mph => (v / 0.44704, "mph"),
            };
            let _ = write!(s, "{x:.0} {u}");
            if let Some(h) = r.heading_deg.filter(|_| v > 1.0) {
                let _ = write!(s, "  {h:.0}°");
            }
            s.push_str("  ");
        }
        if let Some(n) = r.sats {
            let _ = write!(s, "{n} sats");
        }
        s.push_str("\r\n\r\n");
    }
    s
}

/// Writes sidecars: one open file at a time, appended with a short buffer (flushed every
/// second by the caller's [`Writer::flush`], so a power cut loses at most that much).
pub struct Writer {
    sd: PathBuf,
    cur: Option<Open>,
}

struct Open {
    rel: String,
    out: BufWriter<File>,
}

impl Writer {
    /// A writer under the SD root `sd`.
    pub fn new(sd: impl Into<PathBuf>) -> Writer {
        Writer {
            sd: sd.into(),
            cur: None,
        }
    }

    /// The current sidecar's path relative to the SD root.
    pub fn current(&self) -> Option<&str> {
        self.cur.as_ref().map(|o| o.rel.as_str())
    }

    /// Starts the sidecar of a new clip (closes the previous one) and writes `header` and the
    /// records that belong before the first live one (e.g. a short backlog).
    pub fn start(&mut self, header: &Header, backlog: &[Record]) -> io::Result<()> {
        self.close()?;
        let rel = sidecar_path_for_id(&header.clip_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad clip id"))?;
        let path = self.sd.join(&rel);
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&path)?;
        let mut out = BufWriter::with_capacity(8192, f);
        serde_json::to_writer(&mut out, header).map_err(io::Error::other)?;
        out.write_all(b"\n")?;
        for r in backlog {
            out.write_all(r.to_line().as_bytes())?;
            out.write_all(b"\n")?;
        }
        self.cur = Some(Open { rel, out });
        Ok(())
    }

    /// Appends a record to the current sidecar (nothing when none is open).
    pub fn push(&mut self, r: &Record) -> io::Result<()> {
        if let Some(o) = self.cur.as_mut() {
            o.out.write_all(r.to_line().as_bytes())?;
            o.out.write_all(b"\n")?;
        }
        Ok(())
    }

    /// Appends a fused sample to the current sidecar.
    pub fn push_fused(&mut self, f: &Fused) -> io::Result<()> {
        if let Some(o) = self.cur.as_mut() {
            o.out.write_all(f.to_line().as_bytes())?;
            o.out.write_all(b"\n")?;
        }
        Ok(())
    }

    /// Appends a mark to the sidecar at `rel` (the current one or an earlier one), written
    /// out at once.
    pub fn mark(&mut self, rel: &str, m: &Mark) -> io::Result<()> {
        let line = serde_json::to_string(m).map_err(io::Error::other)? + "\n";
        match self.cur.as_mut() {
            Some(o) if o.rel == rel => {
                o.out.write_all(line.as_bytes())?;
                o.out.flush()
            }
            _ => OpenOptions::new()
                .append(true)
                .open(self.sd.join(rel))?
                .write_all(line.as_bytes()),
        }
    }

    /// Moves the current sidecar when its clip moved (e.g. locked into `Event`).
    pub fn retarget(&mut self, new_clip_id: &str) -> io::Result<()> {
        let Some(o) = self.cur.as_mut() else {
            return Ok(());
        };
        let rel = sidecar_path_for_id(new_clip_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad clip id"))?;
        if rel == o.rel {
            return Ok(());
        }
        o.out.flush()?;
        let to = self.sd.join(&rel);
        if let Some(d) = to.parent() {
            fs::create_dir_all(d)?;
        }
        fs::rename(self.sd.join(&o.rel), &to)?;
        o.rel = rel;
        Ok(())
    }

    /// Flushes the buffer to the file.
    pub fn flush(&mut self) -> io::Result<()> {
        match self.cur.as_mut() {
            Some(o) => o.out.flush(),
            None => Ok(()),
        }
    }

    /// Flushes, syncs and closes the current sidecar.
    pub fn close(&mut self) -> io::Result<()> {
        if let Some(mut o) = self.cur.take() {
            o.out.flush()?;
            o.out.get_ref().sync_data()?;
        }
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(t_ms: i64) -> Record {
        Record {
            t_ms,
            offset_ms: 3_600_000,
            lat: Some(52.52),
            lon: Some(-13.405),
            speed_mps: Some(10.0),
            heading_deg: Some(270.04),
            alt_m: Some(40.0),
            fix: 3,
            sats: Some(12),
            hdop: Some(0.7),
            acc_m: None,
            ax: Some(0.0123),
            ay: Some(-0.03),
            az: Some(1.0),
            g_long: None,
            g_lat: None,
        }
    }

    #[test]
    fn paths_and_keys() {
        assert_eq!(
            sidecar_path_for_id("Normal/NO20261217-101500-000101").as_deref(),
            Some("Normal/.tlm/NO20261217-101500-000101.jsonl")
        );
        assert_eq!(sidecar_path_for_id("Normal/../x"), None);
        assert_eq!(sidecar_path_for_id("Nope/NO20261217-101500-000101"), None);
        assert_eq!(
            clip_key("EV20261217-101500-000101"),
            Some("20261217-101500-000101")
        );
    }

    #[test]
    fn local_times() {
        let ms = parse_local_ms("2026-12-17T10:15:00.12").unwrap();
        assert_eq!(format_local_ms(ms), "2026-12-17T10:15:00.120");
        assert_eq!(parse_local_ms("2026-12-17T10:15:00"), Some(ms - 120));
        assert_eq!(parse_local_ms("2026-12-17T10:15:00."), None);
        assert_eq!(
            local_ms(&LocalTime::parse("1970-01-02T00:00:00").unwrap()),
            86_400_000
        );
    }

    #[test]
    fn record_line_round_trip() {
        let r = rec(1_797_584_400_250);
        let l = r.to_line();
        assert_eq!(
            l,
            "[1797584400250,3600000,52.52,-13.405,10,270,40,3,12,0.7,null,0.012,-0.03,1,null,null]"
        );
        let t = parse(&l);
        let mut want = r;
        want.heading_deg = Some(270.0);
        want.ax = Some(0.012);
        assert_eq!(t.records, vec![want]);
    }

    #[test]
    fn write_parse_move_and_srt() {
        let dir = std::env::temp_dir().join(format!("dtt-tlm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut w = Writer::new(&dir);
        let start = parse_local_ms("2026-12-18T10:00:00.100").unwrap();
        let h = Header::new(
            "Normal/NO20261218-100000-000007",
            start,
            "created",
            "test",
            GpsInfo {
                receiver: None,
                rate_hz: 2.0,
            },
            None,
        );
        let t0 = start - 3_600_000; // GPS ms at the first frame.
        w.start(&h, &[rec(t0 - 400)]).unwrap();
        for i in 0..5 {
            w.push(&rec(t0 + 100 + i * 500)).unwrap();
        }
        w.push_fused(&Fused {
            t_ms: t0 + 130,
            speed_mps: 10.25,
            g_long: 0.31,
            g_lat: -0.05,
        })
        .unwrap();
        w.flush().unwrap();
        w.retarget("Event/EV20261218-100000-000007").unwrap();
        w.mark(
            w.current().unwrap().to_string().as_str(),
            &Mark {
                mark: "lap".into(),
                t_ms: t0 + 1000,
                result_id: None,
                lap: Some(1),
                time_s: Some(61.2),
                label: None,
            },
        )
        .unwrap();
        w.close().unwrap();
        assert!(find_sidecar(&dir, "Normal/NO20261218-100000-000007").is_some());
        let p = find_sidecar(&dir, "Event/EV20261218-100000-000007").unwrap();
        let mut text = fs::read_to_string(&p).unwrap();
        text.push_str("{\"other\":1}\n[1797584400250,0,52.5"); // cut line
        let t = parse(&text);
        assert_eq!(t.header.as_ref().unwrap().clip_id, h.clip_id);
        assert_eq!(t.records.len(), 6);
        assert_eq!(t.marks.len(), 1);
        assert_eq!(t.fused.len(), 1);
        assert_eq!(t.fused[0].speed_mps, 10.25);
        assert_eq!(t.records[1].clip_time_s(start), 0.1);
        let s = srt(&t, SpeedUnit::Kmh);
        assert!(s.starts_with(
            "1\r\n00:00:00,100 --> 00:00:00,600\r\n2026-12-18 10:00:00  52.52000°N 13.40500°W\r\n36 km/h  270°  12 sats\r\n\r\n2\r\n"
        ), "{s}");
        assert_eq!(s.matches(" --> ").count(), 5);
        let _ = fs::remove_dir_all(&dir);
    }
}
