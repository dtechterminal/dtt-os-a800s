//! A simulated camera for development and tests: an SD-card directory filled
//! with ffmpeg-generated clips, an in-memory nvconf, a FIFO log and fake RTSP
//! servers (H.264 front, H.265 rear).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use super::nvconf::valid_nv_token;
use super::{DevResult, Device};
use crate::live::h26x::Codec;
use crate::live::rtspfake::{FakeRtspConfig, FakeRtspServer, split_access_units};
use crate::logx::log;
use crate::sys::{days_from_civil, local_now};

struct Inner {
    nv: [BTreeMap<String, String>; 2],
    fifo: Vec<String>,
    rec: bool,
    photos: u32,
}

pub struct MockDevice {
    sd: PathBuf,
    /// Simulated clock offset from the host clock (set_clock, clock jumps).
    shift: AtomicI64,
    /// The card is "in" (tests take it out: [`MockDevice::set_sd_mounted`]).
    sd_in: AtomicBool,
    inner: Mutex<Inner>,
    rtsp: HashMap<String, String>,
    _servers: Vec<FakeRtspServer>,
}

const MOCK_DEFAULTS: &[(&str, &str)] = &[
    ("Camera.Menu.VideoRes", "3840x2160P30"),
    ("Camera.Menu.EnCodingFormat", "H265"),
    ("Camera.Menu.Flicker", "50HZ"),
    ("Camera.Menu.VideoClipTime", "1MIN"),
    ("Camera.Menu.ApkGetMic", "OFF"),
    ("Camera.Menu.Timelapse", "OFF"),
    ("Camera.Menu.ParkMonitoring", "OFF"),
    ("Camera.Menu.PowerOffDelay", "OFF"),
    ("Camera.Menu.GSensor", "LEVEL4"),
    ("Camera.Menu.ADAS", "OFF"),
    ("Camera.Menu.LDWS", "ON"),
    ("Camera.Menu.FCWS", "ON"),
    ("Camera.Menu.SAG", "ON"),
    ("Camera.Menu.AdasMark", "OFF"),
    ("Camera.Menu.SpeedCamAlert", "OFF"),
    ("Camera.Menu.SpeedStamp", "ON"),
    ("Camera.Menu.GpsStamp", "ON"),
    ("Camera.Menu.SpeedUnit", "km/h"),
    ("Camera.Menu.DateTimeFormat", "0"),
    ("Camera.Menu.LCDPower", "OFF"),
    ("Camera.Menu.ApkGetVol", "VOL10"),
    ("Camera.Menu.VoiceSwitch", "ON"),
    ("Camera.Menu.ApkGetSpeechSens", "OFF"),
    ("Camera.Menu.BootMusic", "ON"),
    ("Camera.Menu.ApkLanguage", "English"),
    ("Camera.Menu.TimeZone", "GMT"),
    ("Camera.Menu.ApkPwrOnWifi", "ON"),
    ("Camera.Menu.WifiPasswd", "12345678"),
    ("Camera.Menu.FWversion", "2.2.31ww"),
    ("RearCamStatus", "CONNECT"),
    ("ExistNewParkingVideo", "NO"),
];

impl MockDevice {
    /// Takes the simulated SD card out (`false`) or puts it back (tests).
    pub fn set_sd_mounted(&self, mounted: bool) {
        self.sd_in.store(mounted, Ordering::Relaxed);
    }

    /// Builds the mock camera. `dir` "" means a cached temp directory.
    /// Must be called inside a tokio runtime (it starts the RTSP servers);
    /// populating the SD card runs ffmpeg and blocks.
    pub fn new(dir: &str) -> Result<MockDevice, String> {
        let sd = if dir.is_empty() {
            std::env::temp_dir().join("camweb-mock-sd")
        } else {
            PathBuf::from(dir)
        };
        let nv0 = MOCK_DEFAULTS
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let nv1 = [
            ("wireless.apstaswitch", "AP"),
            ("wireless.ap.ssid", "70mai_A800S"),
            ("wireless.ap.wpa.psk", "12345678"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        populate_mock_sd(&sd)?;
        let mut rtsp = HashMap::new();
        let mut servers = Vec::new();
        for (cam, codec) in [("front", Codec::H264), ("rear", Codec::H265)] {
            match start_mock_rtsp(codec) {
                Ok(srv) => {
                    rtsp.insert(
                        cam.to_string(),
                        format!("rtsp://{}/liveRTSP/av4", srv.addr()),
                    );
                    servers.push(srv);
                }
                Err(e) => log(&format!("mock: live view for {cam} unavailable: {e}")),
            }
        }
        Ok(MockDevice {
            sd,
            shift: AtomicI64::new(0),
            sd_in: AtomicBool::new(true),
            inner: Mutex::new(Inner {
                nv: [nv0, nv1],
                fifo: Vec::new(),
                rec: true,
                photos: 0,
            }),
            rtsp,
            _servers: servers,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log(&self, s: &str) {
        let c = local_now();
        let mut g = self.lock();
        g.fifo
            .push(format!("{:02}:{:02}:{:02} {s}", c.hour, c.min, c.sec));
        if g.fifo.len() > 200 {
            let n = g.fifo.len() - 200;
            g.fifo.drain(..n);
        }
    }

    /// Steps the simulated clock by `by_s` seconds (as GPS or NTP might).
    pub fn shift_clock(&self, by_s: i64) {
        self.shift.fetch_add(by_s, Ordering::AcqRel);
        self.log(&format!("clock stepped by {by_s} s"));
    }

    pub fn clock_shift(&self) -> i64 {
        self.shift.load(Ordering::Acquire)
    }

    /// The FIFO/nvconf command log (`GET /api/debug/fifo`); `None` when empty,
    /// which encodes as `null` like the Go nil slice.
    pub fn fifo_log(&self) -> Option<Vec<String>> {
        let g = self.lock();
        if g.fifo.is_empty() {
            None
        } else {
            Some(g.fifo.clone())
        }
    }
}

impl Device for MockDevice {
    fn nv_get(&self, typ: i64, key: &str) -> DevResult<String> {
        if typ != 0 && typ != 1 {
            return Err("bad type".into());
        }
        Ok(self.lock().nv[typ as usize]
            .get(key)
            .cloned()
            .unwrap_or_default())
    }

    fn nv_set(&self, typ: i64, key: &str, val: &str) -> DevResult<()> {
        if typ != 0 && typ != 1 {
            return Err("bad type".into());
        }
        if !valid_nv_token(key) || (!val.is_empty() && !valid_nv_token(val)) {
            return Err("invalid key/value".into());
        }
        self.lock().nv[typ as usize].insert(key.to_string(), val.to_string());
        self.log(&format!("nvconf set {typ} {key} {val}"));
        Ok(())
    }

    fn nv_dump(&self, typ: i64) -> DevResult<BTreeMap<String, String>> {
        Ok(self.lock().nv[typ.clamp(0, 1) as usize].clone())
    }

    fn fifo(&self, cmd: &str) -> DevResult<()> {
        self.log(&format!("fifo: {cmd}"));
        match cmd {
            "rec 1" => self.lock().rec = true,
            "rec 0" => self.lock().rec = false,
            "capture" => {
                let n = {
                    let mut g = self.lock();
                    g.photos += 1;
                    g.photos
                };
                let dir = self.sd.join("Photo").join("Front");
                if let Ok(b) = std::fs::read(dir.join("PH20261217-101530-000001F.jpg")) {
                    let c = local_now();
                    let name = format!(
                        "PH{:04}{:02}{:02}-{:02}{:02}{:02}-{:06}F.jpg",
                        c.year,
                        c.month,
                        c.day,
                        c.hour,
                        c.min,
                        c.sec,
                        100 + n
                    );
                    let _ = std::fs::write(dir.join(name), b);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn set_clock(&self, unix: i64, display: &str) -> DevResult<()> {
        self.shift
            .store(unix - crate::sys::unix_now(), Ordering::Release);
        self.log(&format!("set clock {display}"));
        Ok(())
    }

    fn reboot(&self) -> DevResult<()> {
        self.log("reboot");
        Ok(())
    }

    fn sd_root(&self) -> &Path {
        &self.sd
    }

    fn sd_mounted(&self) -> bool {
        self.sd_in.load(Ordering::Relaxed)
    }

    fn rtsp_url(&self, cam: &str) -> String {
        self.rtsp
            .get(cam)
            .cloned()
            .unwrap_or_else(|| "rtsp://127.0.0.1:1/unavailable".into())
    }

    fn fw_version(&self) -> String {
        "2.2.31ww (mock)".into()
    }

    fn recording(&self) -> (bool, bool) {
        (self.lock().rec, true)
    }

    fn clock_shift_s(&self) -> i64 {
        self.clock_shift()
    }
}

// ---- mock assets -------------------------------------------------------------

/// Runs ffmpeg quietly; the error carries its output.
pub fn ffmpeg(args: &[&str]) -> Result<(), String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    if !out.status.success() {
        let mut o = out.stdout;
        o.extend_from_slice(&out.stderr);
        return Err(format!(
            "ffmpeg: {}: {}",
            out.status,
            String::from_utf8_lossy(&o).trim()
        ));
    }
    Ok(())
}

pub fn have_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn p(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Fills `dir` with clips, previews, photos and a GPS log, once
/// (a `.camweb-mock` marker skips the work next time).
pub fn populate_mock_sd(dir: &Path) -> Result<(), String> {
    let marker = dir.join(".camweb-mock");
    if marker.exists() {
        return Ok(());
    }
    if !have_ffmpeg() {
        return Err("ffmpeg is required for -mock".into());
    }
    let clips: &[(&str, &str, &str, &str, u32)] = &[
        (
            "Normal",
            "Front",
            "NO20261217-101500-000101F.mp4",
            "testsrc2",
            6,
        ),
        (
            "Normal",
            "Front",
            "NO20261217-101600-000102F.mp4",
            "smptebars",
            6,
        ),
        (
            "Normal",
            "Front",
            "NO20261217-101700-000103F.mp4",
            "testsrc",
            6,
        ),
        (
            "Normal",
            "Back",
            "NO20261217-101500-000101B.mp4",
            "testsrc2",
            6,
        ),
        (
            "Normal",
            "Back",
            "NO20261217-101600-000102B.mp4",
            "smptebars",
            6,
        ),
        (
            "Event",
            "Front",
            "EV20261217-101642-000201F.mp4",
            "testsrc2",
            4,
        ),
        (
            "Event",
            "Back",
            "EV20261217-101642-000201B.mp4",
            "testsrc2",
            4,
        ),
        (
            "Parking",
            "Front",
            "PA20261216-223010-000301F.mp4",
            "smptebars",
            4,
        ),
        (
            "Lapse",
            "Front",
            "TL20261216-230000-000401F.mp4",
            "testsrc",
            4,
        ),
    ];
    let mkdir =
        |d: PathBuf| std::fs::create_dir_all(&d).map_err(|e| format!("mkdir {}: {e}", d.display()));
    for &(cat, cam, name, color, secs) in clips {
        mkdir(dir.join(cat).join(cam))?;
        mkdir(dir.join(cat).join(format!(".s_{cam}")))?;
        let out = p(&dir.join(cat).join(cam).join(name));
        let secs = secs.to_string();
        let src = format!(
            "{color}=size=1280x720:rate=25,drawtext=text='{name}':fontcolor=white:fontsize=40:x=20:y=20"
        );
        let enc = |src: &str| {
            ffmpeg(&[
                "-f",
                "lavfi",
                "-i",
                src,
                "-t",
                &secs,
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
                &out,
            ])
        };
        if enc(&src).is_err() {
            // drawtext needs freetype; retry without the label.
            enc(&format!("{color}=size=1280x720:rate=25"))?;
        }
        if cam == "Front" {
            // the camera only writes preview streams for the front camera
            ffmpeg(&[
                "-i",
                &out,
                "-vf",
                "scale=480:-2",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-movflags",
                "+faststart",
                &p(&dir.join(cat).join(format!(".s_{cam}")).join(name)),
            ])?;
        }
    }
    let _ = std::fs::create_dir_all(dir.join("Photo").join("Front"));
    let _ = std::fs::create_dir_all(dir.join("Photo").join("Back"));
    for (i, src) in ["testsrc2", "smptebars"].iter().enumerate() {
        let name = format!("PH20261217-10153{i}-00000{}F.jpg", i + 1);
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("{src}=size=1920x1080"),
            "-frames:v",
            "1",
            &p(&dir.join("Photo").join("Front").join(name)),
        ])?;
    }
    // A short synthetic GPS log in the A800S's units: column 5 the heading in 0.01° (45°),
    // column 6 the speed in cm/s (1000-1950 cm/s = 36-70.2 km/h).
    let mut sb = String::from("$V02\n");
    let t0 = days_from_civil(2026, 12, 17) * 86400 + 10 * 3600 + 15 * 60;
    for i in 0..300i64 {
        let fi = i as f64;
        let lat = 52.5200 + fi * 0.00012;
        let lon = 13.4050 + fi * 0.00018 + 0.0004 * (i % 40) as f64 / 40.0;
        let _ = writeln!(
            sb,
            "{},A,{lat:.6},{lon:.6},{},{},0.00,0.00,0.00,NO20261217-101500-000101F.mp4,0,0,0",
            t0 + i,
            4500,
            1000 + 50 * (i % 20)
        );
    }
    std::fs::write(dir.join("GPSData000001.txt"), sb).map_err(|e| e.to_string())?;
    set_mtime(&dir.join("GPSData000001.txt"), t0 + 300);
    // Recordings carry the end of their recording time as mtime (camera time is UTC in mock
    // mode), so they read as closed files rather than ones the recorder just wrote.
    for &(cat, cam, name, _, secs) in clips {
        if let Some(t) = name_unix(name) {
            set_mtime(&dir.join(cat).join(cam).join(name), t + i64::from(secs));
            set_mtime(
                &dir.join(cat).join(format!(".s_{cam}")).join(name),
                t + i64::from(secs),
            );
        }
    }
    for e in std::fs::read_dir(dir.join("Photo").join("Front"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if let Some(t) = e.file_name().to_str().and_then(name_unix) {
            set_mtime(&e.path(), t);
        }
    }
    std::fs::write(marker, "ok").map_err(|e| e.to_string())
}

/// Unix time of a media name's local time, read as UTC.
fn name_unix(name: &str) -> Option<i64> {
    let t = dtt_core::media::ClipName::parse(name).ok()?.local_time;
    Some(
        days_from_civil(i64::from(t.year), u32::from(t.month), u32::from(t.day)) * 86400
            + i64::from(t.hour) * 3600
            + i64::from(t.minute) * 60
            + i64::from(t.second),
    )
}

fn set_mtime(path: &Path, unix: i64) {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix.max(0) as u64);
    if let Ok(f) = std::fs::File::options().write(true).open(path) {
        let _ = f.set_modified(t);
    }
}

/// Encodes (once, cached in the temp dir) an 8 s clip and serves it from a
/// fake RTSP server on a random local port.
pub fn start_mock_rtsp(codec: Codec) -> Result<FakeRtspServer, String> {
    let file = std::env::temp_dir().join(format!("camweb-mock-live.{}", codec.as_str()));
    if !file.exists() {
        let f = p(&file);
        let mut args = vec![
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=25",
            "-t",
            "8",
        ];
        match codec {
            Codec::H265 => args.extend([
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-x265-params",
                "aud=1:repeat-headers=1:bframes=0:keyint=25:log-level=error",
                "-f",
                "hevc",
                &f,
            ]),
            Codec::H264 => args.extend([
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-profile:v",
                "main",
                "-pix_fmt",
                "yuv420p",
                "-bf",
                "0",
                "-g",
                "25",
                "-x264-params",
                "aud=1:repeat-headers=1",
                "-f",
                "h264",
                &f,
            ]),
        }
        ffmpeg(&args)?;
    }
    let b = std::fs::read(&file).map_err(|e| e.to_string())?;
    let aus = split_access_units(codec, &b);
    if aus.is_empty() {
        return Err("no frames".into());
    }
    FakeRtspServer::start("127.0.0.1:0", FakeRtspConfig::new(codec, aus, 25))
        .map_err(|e| e.to_string())
}
