//! Reading the stock sources and turning them into API.md §5.2 sections. Parsing is pure (and
//! tested); the readers take a root directory so tests run against a fake tree.
//!
//! Every value here was checked on the camera (lab4 image, 19 Dec 2026); see the README table.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Map, Value, json};

/// Paths under the root (`/` on the camera).
#[derive(Clone, Debug)]
pub struct Paths {
    root: PathBuf,
}

impl Paths {
    /// Paths relative to `root`.
    pub fn new(root: impl Into<PathBuf>) -> Paths {
        Paths { root: root.into() }
    }

    /// `rel` (written without the leading `/`) under the root.
    pub fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel.trim_start_matches('/'))
    }

    /// The root.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// cardv's recording flag: `1` recording, `0` stopped; its mtime is the last change.
pub const REC_STATUS: &str = "tmp/rec_status";
/// cardv's command FIFO.
pub const CARDV_FIFO: &str = "tmp/cardv_fifo";
/// The stock settings store (nvconf type 0): `key=value;;` lines after a binary header.
/// nvconf edits the RAM copy in `/tmp`; `/config` is the persisted one (camera: after
/// `nvconf set` only `/tmp/cgi_config.bin` changed). Read the RAM copy, else `/config`.
pub const NV_STORES: [&str; 2] = ["tmp/cgi_config.bin", "config/cgi_config.bin"];
/// SD card mount point.
pub const SD: &str = "mnt/mmc";
/// IP6303 attributes (powerd/README.md "Hardware paths").
pub const IP6303: &str = "sys/class/power_supply/battery/subsystem/battery/device/ip6303";
/// The battery driver's own charge estimate.
pub const CAPACITY: &str = "sys/class/power_supply/battery/capacity";

// ------------------------------------------------------------------ time

/// RFC 3339 UTC (`2026-12-19T01:30:32Z`) for Unix seconds.
pub fn rfc3339(unix: i64) -> String {
    let (days, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

fn unix_of(t: SystemTime) -> Option<i64> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

// ------------------------------------------------------------------ nvconf store

/// Parses the nvconf store (`key=value;;` lines; the header and NULs are skipped).
pub fn parse_nv_store(b: &[u8]) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in b.split(|&c| c == b'\n') {
        let s = String::from_utf8_lossy(line);
        let s = s.trim_matches(|c: char| c == '\0' || c == '\r' || c.is_whitespace());
        let Some(s) = s.strip_suffix(";;") else {
            continue;
        };
        // The header shares the first line: keep the part after the last NUL or control byte.
        let s = s.rsplit(|c: char| c.is_control()).next().unwrap_or(s);
        if let Some((k, v)) = s.split_once('=')
            && !k.is_empty()
        {
            m.insert(k.to_string(), v.to_string());
        }
    }
    m
}

/// `3840x2160P30` → (`2160p`, 30).
pub fn video_res(v: &str) -> Option<(String, u32)> {
    let (wh, fps) = v.split_once(['P', 'p'])?;
    let (_, h) = wh.split_once('x')?;
    let h: u32 = h.parse().ok()?;
    Some((format!("{h}p"), fps.parse().ok()?))
}

// ------------------------------------------------------------------ recorder sections

/// What the recorder sources said in one round.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecInput {
    /// `rec_status` content (`None`: file missing).
    pub rec_status: Option<String>,
    /// `rec_status` mtime (Unix seconds).
    pub rec_changed: Option<i64>,
    /// The nvconf store (empty when unreadable).
    pub nv: BTreeMap<String, String>,
}

/// cardv's recording flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecFlag {
    /// `0`.
    Stopped,
    /// `1`.
    Recording,
    /// `2`: recording a locked (event) clip; camera: `2` for the 30 s after `lock 1`.
    Event,
}

impl RecFlag {
    /// Recording in either form.
    pub fn recording(self) -> bool {
        self != RecFlag::Stopped
    }
}

/// The recording flag: cardv writes `1\0`, `0\0` or `2\0` (camera).
pub fn rec_flag(i: &RecInput) -> Option<RecFlag> {
    match i
        .rec_status
        .as_deref()?
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
    {
        "0" => Some(RecFlag::Stopped),
        "1" => Some(RecFlag::Recording),
        "2" => Some(RecFlag::Event),
        _ => None,
    }
}

/// `recording` section. `since` is the start of the current recording: the caller keeps it
/// across `1` ↔ `2`, since cardv rewrites the file (and its mtime) at each change. `since` is the mtime of `rec_status`, which cardv rewrites when the
/// state changes (camera: mtime 01:30:32 = the `rec 0` at 74.66 s uptime; 01:32:39 = resume).
pub fn recording_section(i: &RecInput, since: Option<i64>) -> Value {
    let flag = rec_flag(i);
    let state = match flag {
        Some(f) if f.recording() => "recording",
        Some(_) => "stopped",
        None => "unknown",
    };
    let mut m = Map::new();
    m.insert("state".into(), json!(state));
    if state == "recording"
        && let Some(t) = since
    {
        m.insert("since".into(), json!(rfc3339(t)));
    }
    if let Some(f) = flag {
        m.insert("event_active".into(), json!(f == RecFlag::Event));
    }
    if let Some(t) = i.nv.get("Camera.Menu.Timelapse") {
        m.insert(
            "mode".into(),
            json!(if t == "OFF" { "normal" } else { "lapse" }),
        );
    }
    match i.nv.get("Camera.Menu.ApkGetMic").map(String::as_str) {
        Some("ON") => _ = m.insert("audio".into(), json!(true)),
        Some("OFF") => _ = m.insert("audio".into(), json!(false)),
        _ => {}
    }
    Value::Object(m)
}

/// `cameras` section. Front is `ok` while cardv records (it records from the front sensor);
/// otherwise its state is left out (unknown). Rear: nvconf `RearCamStatus`
/// (`CONNECT`/`DISCONNECT`, written by cardv). D18: nothing here can turn a camera off.
pub fn cameras_section(i: &RecInput) -> Value {
    let mut front = Map::new();
    if rec_flag(i).is_some_and(RecFlag::recording) {
        front.insert("state".into(), json!("ok"));
    }
    if let Some((res, fps)) = i.nv.get("Camera.Menu.VideoRes").and_then(|v| video_res(v)) {
        front.insert("resolution".into(), json!(res));
        front.insert("fps".into(), json!(fps));
    }
    if let Some(c) = i.nv.get("Camera.Menu.EnCodingFormat") {
        front.insert("codec".into(), json!(c.to_ascii_lowercase()));
    }
    let mut rear = Map::new();
    match i.nv.get("RearCamStatus").map(String::as_str) {
        Some("CONNECT") => _ = rear.insert("state".into(), json!("ok")),
        Some("DISCONNECT") => _ = rear.insert("state".into(), json!("absent")),
        _ => {}
    }
    json!({"front": front, "rear": rear})
}

/// SD card facts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SdInput {
    /// `/mnt/mmc` is in `/proc/mounts`.
    pub mounted: bool,
    /// IP6303 `SDINSERT` (card detect), if readable.
    pub inserted: Option<bool>,
    /// (total, free) bytes from statvfs.
    pub space: Option<(u64, u64)>,
}

/// `sd` section.
pub fn sd_section(i: &SdInput) -> Value {
    if !i.mounted {
        let state = match i.inserted {
            Some(true) => "error",
            Some(false) => "missing",
            None => "missing",
        };
        return json!({"state": state});
    }
    let mut m = Map::new();
    m.insert("state".into(), json!("ok"));
    if let Some((total, free)) = i.space {
        m.insert("total_bytes".into(), json!(total));
        m.insert("free_bytes".into(), json!(free));
    }
    Value::Object(m)
}

/// One line of the stock GPS log, `GPSData*.txt`:
/// `unix,status,lat,lon,heading×100,speed cm/s,gx,gy,gz,clip,0,0,0`.
/// Columns 5 and 6 were checked against 2265 moving one-second fix pairs of a drive log on
/// the camera (13 Dec): column 5 follows the bearing between fixes (110° ↔ 10980), column 6 is
/// 27.78 × km/h (= cm/s). CONTRACTS.md had them as "speed,heading", units unknown.
#[derive(Clone, Debug, PartialEq)]
pub struct GpsLine {
    /// Unix seconds.
    pub unix: i64,
    /// `A` (valid) or `V`.
    pub valid: bool,
    /// Degrees.
    pub lat: f64,
    /// Degrees.
    pub lon: f64,
    /// Degrees.
    pub heading_deg: f64,
    /// m/s.
    pub speed_mps: f64,
}

/// Parses one GPS log line.
pub fn parse_gps_line(l: &str) -> Option<GpsLine> {
    let f: Vec<&str> = l.trim().split(',').collect();
    if f.len() < 10 {
        return None;
    }
    Some(GpsLine {
        unix: f[0].parse().ok()?,
        valid: f[1] == "A",
        lat: f[2].parse().ok()?,
        lon: f[3].parse().ok()?,
        heading_deg: f[4].parse::<f64>().ok()? / 100.0,
        speed_mps: f[5].parse::<f64>().ok()? / 100.0,
    })
}

/// The last complete line in a log tail.
pub fn last_gps_line(tail: &str) -> Option<GpsLine> {
    let complete = &tail[..tail.rfind('\n')?];
    complete.lines().rev().find_map(parse_gps_line)
}

/// `gps` section. The stock log has no fix type or satellite count: a valid (`A`) fix is
/// reported as `2d`, the least the API can say; satellites and hdop are left out. cardv flushes
/// the log about every 4 s (camera: the last line is 1–5 s old), so speed lags by that much. A
/// line older than 10 s (log not written, for example while not recording) counts as no fix.
pub fn gps_section(l: Option<&GpsLine>, now: i64) -> Value {
    match l {
        Some(g) if g.valid && (now - g.unix).abs() <= 10 => json!({
            "fix": "2d",
            "lat": g.lat,
            "lon": g.lon,
            "speed_mps": g.speed_mps,
            "heading_deg": g.heading_deg,
        }),
        _ => json!({"fix": "none"}),
    }
}

// ------------------------------------------------------------------ power sections

/// IP6303 and battery facts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PowerInput {
    /// External power (`DC`).
    pub dc: Option<bool>,
    /// Ignition (`ACC`).
    pub acc: Option<bool>,
    /// `VBAT`, mV.
    pub vbat_mv: Option<u32>,
    /// `CHG`.
    pub charging: Option<bool>,
    /// Driver estimate, %.
    pub pct: Option<u8>,
    /// Pending software heat shutdown (system jobs), seconds.
    pub shutdown_in_s: Option<u32>,
}

/// `power` section. `parking` is left out: in Phase 1 cardv runs parking on its own and does
/// not say whether it is in it.
pub fn power_section(i: &PowerInput) -> Value {
    let mut m = Map::new();
    let source = match (i.dc, i.acc) {
        (Some(true), Some(true)) => Some("acc"),
        (Some(true), _) => Some("usb"),
        (Some(false), _) => Some("battery"),
        (None, _) => None,
    };
    if let Some(s) = source {
        m.insert("source".into(), json!(s));
    }
    if let Some(a) = i.acc {
        m.insert("acc".into(), json!(a));
    }
    let mut b = Map::new();
    if let Some(v) = i.vbat_mv {
        b.insert("mv".into(), json!(v));
    }
    if let Some(c) = i.charging {
        b.insert("charging".into(), json!(c));
    }
    if let Some(p) = i.pct {
        b.insert("pct".into(), json!(p));
    }
    m.insert("battery".into(), Value::Object(b));
    if let Some(s) = i.shutdown_in_s {
        m.insert("shutdown_in_s".into(), json!(s));
        m.insert("shutdown_reason".into(), json!("heat"));
    }
    Value::Object(m)
}

/// `thermal` section: powerd's step logic and thresholds over the same NTC. `actions` lists
/// only what is in force: in Phase 1 nobody lowers bitrate or dims the panel, so it is empty
/// except `shutdown_pending` when the system jobs are about to power off.
pub fn thermal_section(
    step: u8,
    battery_c: Option<f64>,
    soc_c: Option<f64>,
    shutdown_pending: bool,
) -> Value {
    let mut m = Map::new();
    m.insert("step".into(), json!(step));
    m.insert(
        "step_name".into(),
        json!(powerd::heat::STEP_NAMES[step.min(3) as usize]),
    );
    if let Some(c) = battery_c {
        m.insert("battery_c".into(), json!(c));
    }
    if let Some(c) = soc_c {
        m.insert("soc_c".into(), json!(c));
    }
    let actions: Vec<&str> = if shutdown_pending {
        vec!["shutdown_pending"]
    } else {
        Vec::new()
    };
    m.insert("actions".into(), json!(actions));
    Value::Object(m)
}

// ------------------------------------------------------------------ Wi-Fi section

/// `wifi` section from netd's `status` reply (netd/README.md). Additive to API.md §5.2:
/// `hotspot` {`ssid`, `state`} and `home.ip`, so the display can name the networks.
/// `clients` only when the hotspot is up and a station count is known.
pub fn wifi_section(status: &Value, clients: Option<u32>) -> Value {
    if status["ok"] != true {
        return json!({});
    }
    let mut m = Map::new();
    if let Some(mode) = status["mode"].as_str() {
        m.insert("mode".into(), json!(mode));
    }
    let hs = &status["hotspot"];
    if hs["state"] == "up" {
        if let Some(b) = hs["band"].as_str() {
            m.insert("band".into(), json!(b));
        }
        if let Some(c) = hs["channel"].as_u64() {
            m.insert("channel".into(), json!(c));
        }
        if let Some(n) = clients {
            m.insert("clients".into(), json!(n));
        }
    }
    let mut h = Map::new();
    for k in ["ssid", "state"] {
        if let Some(v) = hs[k].as_str() {
            h.insert(k.into(), json!(v));
        }
    }
    m.insert("hotspot".into(), Value::Object(h));
    let home = &status["home"];
    let mut hm = Map::new();
    for k in ["configured", "connected"] {
        if let Some(v) = home[k].as_bool() {
            hm.insert(k.into(), json!(v));
        }
    }
    for k in ["ssid", "ip"] {
        if let Some(v) = home[k].as_str().filter(|s| !s.is_empty()) {
            hm.insert(k.into(), json!(v));
        }
    }
    m.insert("home".into(), Value::Object(hm));
    Value::Object(m)
}

// ------------------------------------------------------------------ readers

/// Reads `rec_status` and the nvconf store.
pub fn read_rec(p: &Paths) -> RecInput {
    let rs = p.at(REC_STATUS);
    RecInput {
        rec_status: std::fs::read_to_string(&rs).ok(),
        rec_changed: std::fs::metadata(&rs)
            .and_then(|m| m.modified())
            .ok()
            .and_then(unix_of),
        nv: NV_STORES
            .iter()
            .find_map(|f| std::fs::read(p.at(f)).ok())
            .map(|b| parse_nv_store(&b))
            .unwrap_or_default(),
    }
}

fn read_flag(p: &Path) -> Option<bool> {
    let s = std::fs::read_to_string(p).ok()?;
    powerd::hw::first_number(&s).map(|v| v != 0.0)
}

/// Whether `mount_point` (absolute, e.g. `/mnt/mmc`) is in `/proc/mounts` under the root.
pub fn mounted(p: &Paths, mount_point: &str) -> bool {
    std::fs::read_to_string(p.at("proc/mounts")).is_ok_and(|m| {
        m.lines()
            .any(|l| l.split_whitespace().nth(1) == Some(mount_point))
    })
}

/// statvfs: (total, free for unprivileged writers) bytes.
pub fn space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs fills the struct; `c` is a valid C string.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let f = st.f_frsize as u64;
    Some((st.f_blocks as u64 * f, st.f_bavail as u64 * f))
}

/// Reads the SD card state.
pub fn read_sd(p: &Paths) -> SdInput {
    let m = mounted(p, "/mnt/mmc");
    SdInput {
        mounted: m,
        inserted: read_flag(&p.at(&format!("{IP6303}/SDINSERT"))),
        space: if m { space(&p.at(SD)) } else { None },
    }
}

/// The newest `GPSData*.txt` in the card root (names count up: `GPSData000008.txt`).
pub fn newest_gps_log(p: &Paths) -> Option<PathBuf> {
    let mut v: Vec<String> = std::fs::read_dir(p.at(SD))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("GPSData") && n.ends_with(".txt"))
        .collect();
    v.sort();
    v.pop().map(|n| p.at(SD).join(n))
}

/// The last 1 KiB of a file.
pub fn tail(path: &Path) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(1024))).ok()?;
    let mut b = Vec::new();
    f.take(1024).read_to_end(&mut b).ok()?;
    Some(String::from_utf8_lossy(&b).into_owned())
}

/// Reads the IP6303 power attributes and the driver's charge estimate.
pub fn read_power(p: &Paths) -> PowerInput {
    let num = |a: &str| {
        std::fs::read_to_string(p.at(&format!("{IP6303}/{a}")))
            .ok()
            .as_deref()
            .and_then(powerd::hw::first_number)
    };
    PowerInput {
        dc: num("DC").map(|v| v != 0.0),
        acc: num("ACC").map(|v| v != 0.0),
        vbat_mv: num("VBAT").map(|v| v as u32),
        charging: num("CHG").map(|v| v != 0.0),
        pct: std::fs::read_to_string(p.at(CAPACITY))
            .ok()
            .and_then(|s| s.trim().parse().ok()),
        shutdown_in_s: None,
    }
}

/// Reads (NTC °C, chip °C). The chip sensor prints `Temperature 81` (camera).
pub fn read_temps(p: &Paths) -> (Option<f64>, Option<f64>) {
    let num = |rel: &str| {
        std::fs::read_to_string(p.at(rel))
            .ok()
            .as_deref()
            .and_then(powerd::hw::first_number)
    };
    (
        num(&format!("{IP6303}/NTC")),
        num("sys/class/mstar/msys/TEMP_R"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_format() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_797_643_832), "2026-12-19T01:30:32Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn nv_store_with_header() {
        let b = b"\x01\x00\x09\x08Camera.Menu.ApkGetMic=OFF;;\nRearCamStatus=DISCONNECT;;\nCamera.Menu.VideoRes=3840x2160P30;;\n\0\0";
        let m = parse_nv_store(b);
        assert_eq!(m["Camera.Menu.ApkGetMic"], "OFF");
        assert_eq!(m["RearCamStatus"], "DISCONNECT");
        assert_eq!(
            video_res(&m["Camera.Menu.VideoRes"]),
            Some(("2160p".into(), 30))
        );
    }

    #[test]
    fn recording_and_cameras() {
        let mut nv = BTreeMap::new();
        nv.insert("Camera.Menu.ApkGetMic".into(), "OFF".into());
        nv.insert("RearCamStatus".into(), "DISCONNECT".into());
        nv.insert("Camera.Menu.Timelapse".into(), "OFF".into());
        nv.insert("Camera.Menu.VideoRes".into(), "3840x2160P30".into());
        let i = RecInput {
            rec_status: Some("1\0".into()),
            rec_changed: Some(1_797_643_832),
            nv,
        };
        assert_eq!(
            recording_section(&i, i.rec_changed),
            json!({"state":"recording","since":"2026-12-19T01:30:32Z","event_active":false,"mode":"normal","audio":false})
        );
        let ev = RecInput {
            rec_status: Some("2\0".into()),
            ..i.clone()
        };
        let r = recording_section(&ev, Some(1_797_643_800));
        assert_eq!(
            (r["state"].as_str(), r["event_active"].as_bool()),
            (Some("recording"), Some(true))
        );
        assert_eq!(cameras_section(&ev)["front"]["state"], "ok");
        let c = cameras_section(&i);
        assert_eq!(c["front"]["state"], "ok");
        assert_eq!(c["front"]["resolution"], "2160p");
        assert_eq!(c["rear"]["state"], "absent");
        // Not recording, store unreadable: nothing is claimed.
        let none = RecInput::default();
        assert_eq!(recording_section(&none, None), json!({"state":"unknown"}));
        assert_eq!(cameras_section(&none), json!({"front":{},"rear":{}}));
    }

    #[test]
    fn gps_columns() {
        // Camera log, 13 Dec drive: heading 109.8°, 2618 cm/s = 94.2 km/h.
        let l = parse_gps_line("1780722632,A,12.971600,77.594600,10980,2618,1.31,2.05,2.60,NO20260606-102649-070189B.mp4,0,0,0").unwrap();
        assert!((l.heading_deg - 109.8).abs() < 1e-9);
        assert!((l.speed_mps * 3.6 - 94.248).abs() < 1e-6);
        let t = "1797643465,A,12.975500,77.606800,26482,0,1.00,2.08,1.98,NO.mp4,0,0,0\n1797643466,A,12.9";
        let g = last_gps_line(t).unwrap();
        assert_eq!(g.unix, 1_797_643_465);
        assert_eq!(gps_section(Some(&g), 1_797_643_467)["fix"], "2d");
        assert_eq!(gps_section(Some(&g), 1_797_643_475)["fix"], "2d");
        assert_eq!(gps_section(Some(&g), 1_797_643_480)["fix"], "none");
        let v = GpsLine { valid: false, ..g };
        assert_eq!(gps_section(Some(&v), 1_797_643_465), json!({"fix":"none"}));
    }

    #[test]
    fn power_and_thermal() {
        let p = PowerInput {
            dc: Some(true),
            acc: Some(false),
            vbat_mv: Some(4070),
            charging: Some(false),
            pct: Some(81),
            shutdown_in_s: None,
        };
        assert_eq!(
            power_section(&p),
            json!({"source":"usb","acc":false,"battery":{"mv":4070,"charging":false,"pct":81}})
        );
        let t = thermal_section(1, Some(71.0), Some(80.0), false);
        assert_eq!(t["step_name"], "warm");
        assert_eq!(t["actions"], json!([]));
        let s = thermal_section(3, Some(86.0), None, true);
        assert_eq!(s["actions"], json!(["shutdown_pending"]));
    }

    #[test]
    fn wifi_from_netd_status() {
        // netd ctl status on the camera, 19 Dec 2026.
        let st: Value = serde_json::from_str(r#"{"capabilities":{"concurrent_home":true},"home":{"configured":true,"connected":true,"ip":"10.85.62.195","mdns":true,"running":true,"ssid":"dtt-lab"},"hotspot":{"address":"192.168.1.1","bssid":"02:3c:7a:91:7f:2c","generation":1,"port":8080,"security":"wpa2-psk","ssid":"DTT-A800S-7F2C","state":"down"},"id":null,"mode":"home","ok":true,"v":1}"#).unwrap();
        assert_eq!(
            wifi_section(&st, Some(2)),
            json!({"mode":"home","hotspot":{"ssid":"DTT-A800S-7F2C","state":"down"},
                   "home":{"configured":true,"connected":true,"ssid":"dtt-lab","ip":"10.85.62.195"}})
        );
        assert_eq!(wifi_section(&json!({"ok":false}), None), json!({}));
    }
}
