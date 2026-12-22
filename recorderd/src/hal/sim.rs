//! Simulation backends: ffmpeg-made H.265/AAC/JPEG files replayed with timestamps, scripted
//! GPS, G-sensor and PMU traces, a size-limited SD card with injectable write latency, and a
//! settable clock.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use dtt_core::media::Camera;

use super::{
    AccessUnit, AudioCodec, AudioConfig, AudioFrame, AudioSource, Clock, EncoderControl, GpsPort,
    JpegEncoder, JpegSize, MotionSample, MotionSensor, OverlayFrame, Pmu, PmuEvent, Space, Storage,
    StreamId, StreamInfo, VideoLayout, VideoOut, VideoSource,
};
use crate::h265;
use crate::nalus::NalUnits;

/// ffmpeg used to make test media (`FFMPEG` overrides).
pub fn ffmpeg() -> PathBuf {
    std::env::var_os("FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/homebrew/bin/ffmpeg"))
}

/// ffprobe next to ffmpeg (`FFPROBE` overrides).
pub fn ffprobe() -> PathBuf {
    std::env::var_os("FFPROBE")
        .map(PathBuf::from)
        .unwrap_or_else(|| ffmpeg().with_file_name("ffprobe"))
}

// ---- clock ------------------------------------------------------------------------------

/// A clock driven by the simulation: `mono_us` is the time of the input being handled.
pub struct SimClock {
    now: AtomicU64,
    utc_minus_mono: AtomicI64,
    valid: AtomicBool,
    /// Clock steps made with [`Clock::set_utc_us`] (GPS).
    steps: AtomicU64,
}

impl SimClock {
    /// Wall clock `start_utc_s` at monotonic 0.
    pub fn new(start_utc_s: i64, valid: bool) -> Self {
        Self {
            now: AtomicU64::new(0),
            utc_minus_mono: AtomicI64::new(start_utc_s * 1_000_000),
            valid: AtomicBool::new(valid),
            steps: AtomicU64::new(0),
        }
    }

    /// How often the clock was stepped.
    pub fn steps(&self) -> u64 {
        self.steps.load(Ordering::Relaxed)
    }

    /// Advances monotonic time (never backwards).
    pub fn advance_to(&self, mono_us: u64) {
        self.now.fetch_max(mono_us, Ordering::Relaxed);
    }
}

impl Clock for SimClock {
    fn mono_us(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }

    fn utc_us_at(&self, mono_us: u64) -> i64 {
        self.utc_minus_mono.load(Ordering::Relaxed) + mono_us as i64
    }

    fn valid(&self) -> bool {
        self.valid.load(Ordering::Relaxed)
    }

    fn set_utc_us(&self, mono_us: u64, utc_us: i64) -> bool {
        self.utc_minus_mono
            .store(utc_us - mono_us as i64, Ordering::Relaxed);
        self.valid.store(true, Ordering::Relaxed);
        self.steps.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// The system clocks (`CLOCK_MONOTONIC` and the system clock, which holds UTC: docs/CONTRACTS.md
/// "Camera clock"); for the real camera.
pub struct SystemClock {
    start: std::time::Instant,
    /// The RTC [`Clock::set_utc_us`] writes too (`None`: only the system clock).
    rtc: Option<PathBuf>,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            start: std::time::Instant::now(),
            rtc: None,
        }
    }
}

impl SystemClock {
    /// A clock whose steps also write `rtc` (`/dev/rtc0` on the camera).
    pub fn with_rtc(rtc: PathBuf) -> Self {
        Self {
            rtc: Some(rtc),
            ..Self::default()
        }
    }
}

impl Clock for SystemClock {
    fn mono_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    fn utc_us_at(&self, mono_us: u64) -> i64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_micros() as i64);
        now - (self.mono_us() as i64 - mono_us as i64)
    }

    fn valid(&self) -> bool {
        self.utc_us_at(self.mono_us()) > dtt_core::clock::VALID_AFTER_S * 1_000_000
    }

    fn set_utc_us(&self, mono_us: u64, utc_us: i64) -> bool {
        // The instant `mono_us` is `utc_us`: now is that plus what has passed since.
        let now = utc_us + (self.mono_us() as i64 - mono_us as i64);
        let Some(rtc) = &self.rtc else {
            return false;
        };
        match crate::sys::set_system_utc(now, rtc) {
            Ok(None) => true,
            Ok(Some(e)) => {
                eprintln!("recorderd: clock set; RTC {}: {e}", rtc.display());
                true
            }
            Err(e) => {
                eprintln!("recorderd: cannot set the clock: {e}");
                false
            }
        }
    }
}

// ---- media generation -------------------------------------------------------------------

/// One stream to generate.
#[derive(Debug, Clone)]
pub struct VideoSpec {
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// Frame rate.
    pub fps: u32,
    /// Seconds of video (replayed in a loop).
    pub seconds: u32,
    /// lavfi source, e.g. `testsrc2`.
    pub pattern: String,
}

fn run_ffmpeg(args: &[&str]) -> io::Result<()> {
    let out = Command::new(ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

/// Encodes an Annex-B H.265 elementary stream like the VENC output: 1 s GOP, no B-frames,
/// parameter sets repeated before every key frame, every key frame an IDR (closed GOPs: with
/// open GOPs the key frames are CRAs whose POC runs on, and a dropped GOP across the looped
/// file's start reads as a duplicate POC to a decoder).
pub fn make_h265(spec: &VideoSpec, out: &Path) -> io::Result<()> {
    if out.exists() {
        return Ok(());
    }
    let src = format!(
        "{}=size={}x{}:rate={}",
        spec.pattern, spec.width, spec.height, spec.fps
    );
    let params = format!(
        "keyint={0}:min-keyint={0}:bframes=0:repeat-headers=1:scenecut=0:open-gop=0:log-level=error",
        spec.fps
    );
    let tmp = out.with_extension(format!("{}.tmp.h265", dtt_core::encoding::random_id()));
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &src,
        "-t",
        &spec.seconds.to_string(),
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-x265-params",
        &params,
        "-pix_fmt",
        "yuv420p",
        "-f",
        "hevc",
        tmp.to_str().unwrap_or_default(),
    ])?;
    std::fs::rename(tmp, out)
}

/// AAC-LC in ADTS, mono, `rate` Hz.
pub fn make_aac(seconds: u32, rate: u32, out: &Path) -> io::Result<()> {
    if out.exists() {
        return Ok(());
    }
    let tmp = out.with_extension(format!("{}.tmp.aac", dtt_core::encoding::random_id()));
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=440:sample_rate={rate}"),
        "-t",
        &seconds.to_string(),
        "-ac",
        "1",
        "-c:a",
        "aac",
        "-b:a",
        "48k",
        "-f",
        "adts",
        tmp.to_str().unwrap_or_default(),
    ])?;
    std::fs::rename(tmp, out)
}

/// Raw s16le mono PCM.
pub fn make_pcm(seconds: u32, rate: u32, out: &Path) -> io::Result<()> {
    if out.exists() {
        return Ok(());
    }
    let tmp = out.with_extension(format!("{}.tmp.pcm", dtt_core::encoding::random_id()));
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=440:sample_rate={rate}"),
        "-t",
        &seconds.to_string(),
        "-ac",
        "1",
        "-f",
        "s16le",
        tmp.to_str().unwrap_or_default(),
    ])?;
    std::fs::rename(tmp, out)
}

/// A few JPEG frames of a pattern at a size (stand-in for the hardware JPEG encoder).
pub fn make_jpegs(
    pattern: &str,
    width: u32,
    height: u32,
    n: u32,
    dir: &Path,
) -> io::Result<Vec<PathBuf>> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let first = dir.join("f001.jpg");
    if !first.exists() {
        // Made in a private directory and renamed, so parallel tests do not see half a set.
        let tmp = dir.with_extension(format!("{}.tmp", dtt_core::encoding::random_id()));
        std::fs::create_dir_all(&tmp)?;
        run_ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("{pattern}=size={width}x{height}:rate=1"),
            "-frames:v",
            &n.to_string(),
            "-q:v",
            "5",
            tmp.join("f%03d.jpg").to_str().unwrap_or_default(),
        ])?;
        let _ = std::fs::remove_dir(dir);
        if std::fs::rename(&tmp, dir).is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jpg"))
        .collect();
    v.sort();
    Ok(v)
}

// ---- video ------------------------------------------------------------------------------

/// True when a VCL NAL starts a new picture (`first_slice_segment_in_pic_flag`).
fn first_slice(n: &[u8]) -> bool {
    h265::is_vcl(n) && n.get(2).is_some_and(|b| b & 0x80 != 0)
}

/// Splits an Annex-B stream into access units: `(key, bytes with start codes)`.
pub fn access_units(stream: &[u8]) -> Vec<(bool, Vec<u8>)> {
    let mut out: Vec<(bool, Vec<u8>)> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut key = false;
    let mut has_vcl = false;
    for n in h265::split_annex_b(stream) {
        let t = h265::nal_type(n).unwrap_or(0xff);
        let starts_au =
            (has_vcl && (first_slice(n) || (32..=35).contains(&t) || t == 39)) || cur.is_empty();
        if starts_au && has_vcl {
            out.push((key, std::mem::take(&mut cur)));
            key = false;
            has_vcl = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(n);
        if h265::is_vcl(n) {
            has_vcl = true;
            key |= h265::is_irap(n);
        }
    }
    if has_vcl {
        out.push((key, cur));
    }
    out
}

/// Replays an H.265 file in a loop with timestamps at the nominal frame rate.
pub struct FileVideoSource {
    info: StreamInfo,
    aus: Vec<(bool, NalUnits)>,
    i: usize,
    frame: u64,
    end_us: u64,
    start_us: u64,
    /// Intervals in which no access units come out (signal loss), `[from, to)`.
    pub gaps: Vec<(u64, u64)>,
}

impl FileVideoSource {
    /// Loads `path`; plays for `duration_us`, starting at `start_us`.
    pub fn open(
        path: &Path,
        stream: StreamId,
        fps: f64,
        start_us: u64,
        duration_us: u64,
    ) -> io::Result<Self> {
        let bytes = std::fs::read(path)?;
        let aus: Vec<(bool, NalUnits)> = access_units(&bytes)
            .into_iter()
            .map(|(key, data)| (key, data.into()))
            .collect();
        let (width, height) = aus
            .iter()
            .find(|a| a.0)
            .and_then(|a| crate::clip::key_params(&a.1))
            .map(|(_, s)| (s.width, s.height))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "no key frame with parameter sets",
                )
            })?;
        Ok(Self {
            info: StreamInfo {
                stream,
                fps,
                width,
                height,
            },
            aus,
            i: 0,
            frame: 0,
            end_us: start_us + duration_us,
            start_us,
            gaps: Vec::new(),
        })
    }
}

impl VideoSource for FileVideoSource {
    fn info(&self) -> StreamInfo {
        self.info.clone()
    }

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        loop {
            let pts = self.start_us + (self.frame as f64 * 1e6 / self.info.fps) as u64;
            if pts >= self.end_us || self.aus.is_empty() {
                return Ok(None);
            }
            let (key, data) = &self.aus[self.i];
            self.i = (self.i + 1) % self.aus.len();
            self.frame += 1;
            if self.gaps.iter().any(|(a, b)| pts >= *a && pts < *b) {
                continue;
            }
            return Ok(Some(AccessUnit {
                stream: self.info.stream,
                pts_us: pts,
                key: *key,
                data: data.clone(),
            }));
        }
    }
}

// ---- audio ------------------------------------------------------------------------------

/// Replays an ADTS AAC file as raw AAC frames.
pub struct AdtsAudioSource {
    config: AudioConfig,
    frames: Vec<Vec<u8>>,
    n: u64,
    end_us: u64,
}

impl AdtsAudioSource {
    /// Loads an ADTS file.
    pub fn open(path: &Path, duration_us: u64) -> io::Result<Self> {
        let b = std::fs::read(path)?;
        let mut frames = Vec::new();
        let mut i = 0;
        let mut asc = None;
        let mut rate = 0;
        let mut channels = 1;
        while i + 7 <= b.len() {
            if b[i] != 0xff || b[i + 1] & 0xf0 != 0xf0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "not ADTS"));
            }
            let protection_absent = b[i + 1] & 1 == 1;
            let profile = (b[i + 2] >> 6) + 1; // object type
            let sf = (b[i + 2] >> 2) & 0xf;
            let ch = ((b[i + 2] & 1) << 2) | (b[i + 3] >> 6);
            let len = (usize::from(b[i + 3] & 3) << 11)
                | (usize::from(b[i + 4]) << 3)
                | usize::from(b[i + 5] >> 5);
            let hdr = if protection_absent { 7 } else { 9 };
            if len < hdr || i + len > b.len() {
                break;
            }
            asc.get_or_insert_with(|| {
                vec![(profile << 3) | (sf >> 1), ((sf & 1) << 7) | (ch << 3)]
            });
            rate = [
                96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000,
                7350,
            ]
            .get(usize::from(sf))
            .copied()
            .unwrap_or(0);
            channels = u16::from(ch.max(1));
            frames.push(b[i + hdr..i + len].to_vec());
            i += len;
        }
        let asc = asc.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty ADTS"))?;
        Ok(Self {
            config: AudioConfig {
                codec: AudioCodec::Aac { asc },
                sample_rate: rate,
                channels,
            },
            frames,
            n: 0,
            end_us: duration_us,
        })
    }
}

impl AudioSource for AdtsAudioSource {
    fn config(&self) -> AudioConfig {
        self.config.clone()
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        let pts = self.n * 1024 * 1_000_000 / u64::from(self.config.sample_rate);
        if pts >= self.end_us || self.frames.is_empty() {
            return Ok(None);
        }
        let data = self.frames[(self.n as usize) % self.frames.len()].clone();
        self.n += 1;
        Ok(Some(AudioFrame { pts_us: pts, data }))
    }
}

/// Replays raw s16le PCM in blocks of 1024 samples (as `MI_AI_GetFrame` periods).
pub struct PcmAudioSource {
    config: AudioConfig,
    pcm: Vec<u8>,
    n: u64,
    end_us: u64,
}

impl PcmAudioSource {
    /// Loads a raw PCM file.
    pub fn open(path: &Path, rate: u32, duration_us: u64) -> io::Result<Self> {
        Ok(Self {
            config: AudioConfig {
                codec: AudioCodec::PcmS16le,
                sample_rate: rate,
                channels: 1,
            },
            pcm: std::fs::read(path)?,
            n: 0,
            end_us: duration_us,
        })
    }
}

impl AudioSource for PcmAudioSource {
    fn config(&self) -> AudioConfig {
        self.config.clone()
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        let pts = self.n * 1024 * 1_000_000 / u64::from(self.config.sample_rate);
        let blocks = self.pcm.len() / 2048;
        if pts >= self.end_us || blocks == 0 {
            return Ok(None);
        }
        let b = (self.n as usize) % blocks;
        self.n += 1;
        Ok(Some(AudioFrame {
            pts_us: pts,
            data: self.pcm[b * 2048..(b + 1) * 2048].to_vec(),
        }))
    }
}

// ---- JPEG -------------------------------------------------------------------------------

/// Cycles through prepared JPEG files per camera and size.
pub struct FileJpegEncoder {
    files: std::collections::HashMap<(Camera, JpegSize), Vec<Vec<u8>>>,
    n: u64,
    /// Encodes so far (tests check the once-a-second sharing).
    pub count: Arc<AtomicU64>,
}

impl FileJpegEncoder {
    /// Empty encoder (every request fails until frames are added).
    pub fn new() -> Self {
        Self {
            files: Default::default(),
            n: 0,
            count: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Adds frames for a camera and size.
    pub fn add(&mut self, camera: Camera, size: JpegSize, frames: &[PathBuf]) -> io::Result<()> {
        let v = frames
            .iter()
            .map(std::fs::read)
            .collect::<io::Result<Vec<_>>>()?;
        self.files.insert((camera, size), v);
        Ok(())
    }
}

impl Default for FileJpegEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl JpegEncoder for FileJpegEncoder {
    fn encode(&mut self, camera: Camera, size: JpegSize) -> io::Result<Vec<u8>> {
        let v = self
            .files
            .get(&(camera, size))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no frames"))?;
        self.n += 1;
        self.count.fetch_add(1, Ordering::Relaxed);
        Ok(v[(self.n as usize) % v.len()].clone())
    }
}

// ---- traces -----------------------------------------------------------------------------

fn nmea(body: &str) -> String {
    let s = body.bytes().fold(0u8, |a, b| a ^ b);
    format!("${body}*{s:02X}")
}

/// A synthetic GPS receiver: a fix after `fix_after_s`, driving east at `speed_mps`, one
/// GGA/GSA/RMC burst per second.
pub struct GpsTrace {
    lines: VecDeque<(u64, String)>,
}

impl GpsTrace {
    /// Builds the trace.
    pub fn synthetic(
        start_utc_s: i64,
        seconds: u64,
        fix_after_s: u64,
        lat: f64,
        lon: f64,
        speed_mps: f64,
    ) -> Self {
        let mut lines = VecDeque::new();
        for s in 0..seconds {
            let t = s * 1_000_000 + 200_000;
            let lt = crate::timefmt::unix_to_local(start_utc_s + s as i64);
            let hms = format!("{:02}{:02}{:02}.00", lt.hour, lt.minute, lt.second);
            let dmy = format!("{:02}{:02}{:02}", lt.day, lt.month, lt.year % 100);
            if s < fix_after_s {
                lines.push_back((t, nmea(&format!("GPRMC,{hms},V,,,,,,,{dmy},,,N"))));
                continue;
            }
            let lon_now = lon + speed_mps * s as f64 / (111_320.0 * lat.to_radians().cos());
            let dm = |v: f64, w: usize| {
                let d = v.abs().trunc();
                format!("{:0w$}{:07.4}", d as u32, (v.abs() - d) * 60.0, w = w)
            };
            let (la, lo) = (dm(lat, 2), dm(lon_now, 3));
            let (ns, ew) = (
                if lat >= 0.0 { "N" } else { "S" },
                if lon_now >= 0.0 { "E" } else { "W" },
            );
            lines.push_back((
                t,
                nmea(&format!(
                    "GPGGA,{hms},{la},{ns},{lo},{ew},1,09,0.9,40.0,M,0.0,M,,"
                )),
            ));
            lines.push_back((
                t + 1000,
                nmea("GPGSA,A,3,01,02,03,04,05,06,07,08,09,,,,1.5,0.9,1.2"),
            ));
            lines.push_back((
                t + 2000,
                nmea(&format!(
                    "GPRMC,{hms},A,{la},{ns},{lo},{ew},{:.1},90.0,{dmy},,,A",
                    speed_mps / 0.514_444
                )),
            ));
        }
        Self { lines }
    }
}

impl GpsPort for GpsTrace {
    fn next_line(&mut self) -> io::Result<Option<(u64, String)>> {
        Ok(self.lines.pop_front())
    }
}

/// A synthetic G-sensor at 100 Hz: gravity on z with a little road noise, plus impacts
/// `(time_us, peak_g)` lasting 40 ms on x.
pub struct MotionTrace {
    t: u64,
    end: u64,
    impacts: Vec<(u64, f32)>,
}

impl MotionTrace {
    /// Builds the trace.
    pub fn synthetic(seconds: u64, impacts: Vec<(u64, f32)>) -> Self {
        Self {
            t: 0,
            end: seconds * 1_000_000,
            impacts,
        }
    }
}

impl MotionSensor for MotionTrace {
    fn next_sample(&mut self) -> io::Result<Option<MotionSample>> {
        if self.t >= self.end {
            return Ok(None);
        }
        let t = self.t;
        self.t += 10_000;
        let noise = (((t / 10_000) * 7919 % 13) as f32 - 6.0) * 0.01;
        let hit = self
            .impacts
            .iter()
            .find(|(at, _)| t >= *at && t < at + 40_000)
            .map_or(0.0, |(_, g)| *g);
        Ok(Some(MotionSample {
            mono_us: t,
            accel_g: [noise + hit, -noise, 1.0 + noise],
            gyro_dps: None,
        }))
    }
}

/// Scripted PMU events.
pub struct PmuTrace(pub VecDeque<(u64, PmuEvent)>);

impl Pmu for PmuTrace {
    fn next_event(&mut self) -> io::Result<Option<(u64, PmuEvent)>> {
        Ok(self.0.pop_front())
    }
}

// ---- storage ----------------------------------------------------------------------------

/// A card of `capacity` bytes on a host directory, with optional extra write latency.
pub struct SimStorage {
    root: PathBuf,
    capacity: u64,
    /// Added to each fragment write (milliseconds).
    pub latency_ms: Arc<AtomicU64>,
    /// When false the card reports not mounted.
    pub present: Arc<AtomicBool>,
    /// A test quota, as `--sd-quota-mb` gives the real card.
    pub quota: Arc<crate::storage::Quota>,
    /// Whether `format_sd` formats the whole card (the camera's `/mnt/mmc`); off: a folder
    /// on a card, as in a lab run.
    pub whole_card: Arc<AtomicBool>,
    /// What the next format does: `None` succeeds, `Some(msg)` fails with `msg`, the card
    /// left as it was.
    pub format_error: Arc<Mutex<Option<String>>>,
    /// The volume labels of the formats so far.
    pub formats: Arc<Mutex<Vec<String>>>,
    /// Told every step of the card writer ([`Storage::card_step`]), on the thread that does
    /// the card I/O: a test models a power cut with it.
    pub on_step: Arc<Mutex<Option<StepHook>>>,
    /// The names of the threads that asked for the card's space, in order (`statvfs` on
    /// the camera, which waits for the FAT: only the card writer may ask).
    pub space_readers: Arc<Mutex<Vec<String>>>,
}

/// What [`SimStorage::on_step`] calls.
pub type StepHook = Box<dyn FnMut(&super::CardStep<'_>) + Send>;

/// The regular files this process has open under `root`: what makes the camera's unmount
/// before a format fail with `EBUSY` (it is not lazy).
pub fn open_files_under(root: &Path) -> Vec<PathBuf> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let mut open = Vec::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let dir = if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        let fds: Vec<i32> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_string_lossy().parse().ok())
            .collect();
        for fd in fds {
            // SAFETY: fstat only writes the zeroed struct it is given; a descriptor that has
            // been closed since the listing gives an error.
            let regular = unsafe {
                let mut st: libc::stat = std::mem::zeroed();
                libc::fstat(fd, &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
            };
            if !regular {
                continue;
            }
            #[cfg(target_os = "linux")]
            let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
            #[cfg(target_os = "macos")]
            let path = {
                let mut buf = [0u8; libc::PATH_MAX as usize];
                // SAFETY: F_GETPATH writes at most PATH_MAX bytes, NUL-terminated, into buf.
                let ok = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == 0;
                let len = buf.iter().position(|b| *b == 0).unwrap_or(0);
                ok.then(|| PathBuf::from(String::from_utf8_lossy(&buf[..len]).into_owned()))
            };
            if let Some(p) = path.filter(|p| p.starts_with(&root)) {
                open.push(p);
            }
        }
    }
    open
}

impl SimStorage {
    /// New card.
    pub fn new(root: &Path, capacity: u64) -> Self {
        Self {
            root: root.to_owned(),
            capacity,
            latency_ms: Arc::new(AtomicU64::new(0)),
            present: Arc::new(AtomicBool::new(true)),
            quota: Arc::default(),
            whole_card: Arc::default(),
            format_error: Arc::default(),
            formats: Arc::default(),
            on_step: Arc::default(),
            space_readers: Arc::default(),
        }
    }

    /// With a quota of `bytes` (capacity still caps it).
    pub fn with_quota(mut self, bytes: u64) -> Self {
        self.quota = Arc::new(crate::storage::Quota::new(Some(bytes)));
        self
    }
}

impl Storage for SimStorage {
    fn root(&self) -> &Path {
        &self.root
    }

    fn space(&self) -> io::Result<Space> {
        let name = std::thread::current().name().unwrap_or("?").to_owned();
        self.space_readers.lock().expect("space readers").push(name);
        let used = crate::storage::dir_bytes(&self.root);
        let space = Space {
            total_bytes: self.capacity,
            free_bytes: self.capacity.saturating_sub(used),
        };
        Ok(self.quota.cap(space, || used))
    }

    fn quota(&self) -> Option<u64> {
        self.quota.get()
    }

    fn raise_quota(&self, bytes: u64) {
        self.quota.raise(bytes);
    }

    fn mounted(&self) -> bool {
        self.present.load(Ordering::Relaxed)
    }

    fn whole_card(&self) -> bool {
        self.whole_card.load(Ordering::Relaxed)
    }

    /// As on the camera: the card goes away for a moment, comes back empty. And as there, a
    /// file still open on it makes the unmount, and with it the format, fail.
    fn format(&self, label: &str) -> io::Result<()> {
        let open = open_files_under(&self.root);
        if !open.is_empty() {
            return Err(io::Error::other(format!(
                "umount: Device or resource busy ({} open: {})",
                open.len(),
                open[0].display()
            )));
        }
        self.present.store(false, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let failed = self.format_error.lock().unwrap().take();
        if failed.is_none() {
            for e in std::fs::read_dir(&self.root)?.flatten() {
                let p = e.path();
                if p.is_dir() {
                    std::fs::remove_dir_all(&p)?;
                } else {
                    std::fs::remove_file(&p)?;
                }
            }
            self.formats.lock().unwrap().push(label.to_owned());
        }
        self.present.store(true, Ordering::Relaxed);
        match failed {
            Some(msg) => Err(io::Error::other(msg)),
            None => Ok(()),
        }
    }

    fn after_write(&self, _bytes: usize) {
        let ms = self.latency_ms.load(Ordering::Relaxed);
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }

    fn card_step(&self, step: &super::CardStep<'_>) {
        if let Some(hook) = self.on_step.lock().unwrap().as_mut() {
            hook(step);
        }
    }
}

// ---- encoder control --------------------------------------------------------------------

/// Records rate changes and restarts (tests assert on them).
#[derive(Clone, Default)]
pub struct SimEncoderControl {
    /// `set_rate` calls: (stream, bitrate, fps).
    pub rates: Arc<Mutex<Vec<(StreamId, u32, u32)>>>,
    /// `restart` calls.
    pub restarts: Arc<Mutex<Vec<StreamId>>>,
    /// `tune` calls.
    pub tunes: Arc<Mutex<Vec<super::CameraTuning>>>,
    /// What the next `tune` fails with (setting id, reason).
    pub tune_fails: Arc<Mutex<Option<(String, String)>>>,
    /// `overlay` frames.
    pub overlays: Arc<Mutex<Vec<OverlayFrame>>>,
    /// `overlay_speed` calls.
    pub speeds: Arc<Mutex<Vec<Option<f64>>>>,
}

impl EncoderControl for SimEncoderControl {
    fn set_rate(&mut self, stream: StreamId, max_bitrate_bps: u32, fps: u32) -> io::Result<()> {
        self.rates
            .lock()
            .expect("rates")
            .push((stream, max_bitrate_bps, fps));
        Ok(())
    }

    fn restart(&mut self, stream: StreamId) -> io::Result<()> {
        self.restarts.lock().expect("restarts").push(stream);
        Ok(())
    }

    fn tune(&mut self, t: &super::CameraTuning) -> Vec<(String, String)> {
        self.tunes.lock().expect("tunes").push(*t);
        self.tune_fails
            .lock()
            .expect("tune fails")
            .take()
            .into_iter()
            .collect()
    }

    fn overlay(&mut self, f: &OverlayFrame) {
        self.overlays.lock().expect("overlays").push(*f);
    }

    fn overlay_speed(&mut self, speed_mps: Option<f64>) {
        self.speeds.lock().expect("speeds").push(speed_mps);
    }
}

// ---- display ----------------------------------------------------------------------------

/// Records video-layer changes.
#[derive(Clone, Default)]
pub struct SimVideoOut {
    /// Layouts shown, in order.
    pub shown: Arc<Mutex<Vec<VideoLayout>>>,
    /// What [`VideoOut::health`] reports (tests set a stall).
    pub health: Arc<Mutex<Option<super::panel::DisplayHealth>>>,
}

impl VideoOut for SimVideoOut {
    fn show(&mut self, layout: VideoLayout) -> io::Result<()> {
        self.shown.lock().expect("shown").push(layout);
        Ok(())
    }

    fn health(&self) -> Option<super::panel::DisplayHealth> {
        self.health.lock().expect("health").clone()
    }
}
