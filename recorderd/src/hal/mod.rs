//! Hardware abstraction layer: everything recorderd needs from the camera, as traits.
//!
//! Two backends implement it:
//! - [`sim`]: replay of ffmpeg-made H.265/AAC files and scripted GPS, G-sensor and PMU traces,
//!   on a simulated SD card. Used by the tests and `recorderd sim`.
//! - `sigmastar` (feature `sigmastar`): the SigmaStar MI libraries. A stub until the SDK
//!   headers are available (README, "SigmaStar integration").
//!
//! All timestamps are microseconds on one monotonic clock (`mono_us`). On the camera that is
//! `CLOCK_MONOTONIC`, which MI_SYS stamps encoder output with once `MI_SYS_InitPtsBase` /
//! `MI_SYS_SyncPts` have been called. Wall time comes from [`Clock`] only.

use std::io;
use std::path::Path;
use std::time::Duration;

use dtt_core::media::Camera;

use crate::nalus::{LayoutStat, NalUnits};

#[cfg(unix)]
pub mod devices;
pub mod panel;
pub mod sim;

#[cfg(feature = "sigmastar")]
pub mod sigmastar;

/// Which encoder output of a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StreamKind {
    /// The recording stream: front 4K H.265, rear 1080p H.265.
    Main,
    /// The low-resolution stream: `.s_` companions and live view.
    Low,
}

/// One encoder output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StreamId {
    /// Camera.
    pub camera: Camera,
    /// Main or low-resolution.
    pub kind: StreamKind,
}

impl StreamId {
    /// Front main (4K).
    pub const FRONT_MAIN: Self = Self {
        camera: Camera::Front,
        kind: StreamKind::Main,
    };
    /// Front low-resolution.
    pub const FRONT_LOW: Self = Self {
        camera: Camera::Front,
        kind: StreamKind::Low,
    };
    /// Rear main (1080p).
    pub const REAR_MAIN: Self = Self {
        camera: Camera::Rear,
        kind: StreamKind::Main,
    };
    /// Rear low-resolution (only if Phase 2 finds VENC room, API.md Q7).
    pub const REAR_LOW: Self = Self {
        camera: Camera::Rear,
        kind: StreamKind::Low,
    };

    /// Short name for logs: `front-main`, `rear-low`.
    pub fn name(self) -> String {
        format!(
            "{}-{}",
            self.camera.api_name(),
            match self.kind {
                StreamKind::Main => "main",
                StreamKind::Low => "low",
            }
        )
    }
}

/// One encoded H.265 access unit. Key frames carry VPS, SPS and PPS in front of the IRAP
/// slice.
#[derive(Debug, Clone)]
pub struct AccessUnit {
    /// Which stream.
    pub stream: StreamId,
    /// Presentation time (no B-frames: also the decode time).
    pub pts_us: u64,
    /// IRAP picture (IDR/CRA/BLA): a clip or a live viewer may start here.
    pub key: bool,
    /// The NAL units, in the one buffer the clip and live view share.
    pub data: NalUnits,
}

/// Static facts of a video stream.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    /// Which stream.
    pub stream: StreamId,
    /// Nominal frame rate (the sample duration used for the last sample of a file).
    pub fps: f64,
    /// Width (informational; the muxer reads the SPS).
    pub width: u32,
    /// Height.
    pub height: u32,
}

/// Audio coding of [`AudioFrame`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioCodec {
    /// AAC-LC raw frames (no ADTS header), 1024 samples each, with the 2-byte
    /// AudioSpecificConfig. MP4 sample entry `mp4a`.
    Aac {
        /// AudioSpecificConfig.
        asc: Vec<u8>,
    },
    /// Signed 16-bit little-endian PCM, as `MI_AI_GetFrame` returns it. MP4 sample entry
    /// `sowt`. Needs no encoder (see README, "Audio").
    PcmS16le,
}

/// Audio format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioConfig {
    /// Coding.
    pub codec: AudioCodec,
    /// Sample rate (Hz).
    pub sample_rate: u32,
    /// Channels (the A800S has one microphone).
    pub channels: u16,
}

/// One audio frame.
#[derive(Debug, Clone)]
pub struct AudioFrame {
    /// Time of the first sample.
    pub pts_us: u64,
    /// Coded bytes (one AAC frame, or interleaved PCM).
    pub data: Vec<u8>,
}

/// JPEG sizes the hardware encoder is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JpegSize {
    /// Home still `small`, about 640×360 (API.md §6).
    Small,
    /// Home still `large`, about 1280×720.
    Large,
    /// Clip thumbnail (written at clip start, API.md §8.3), about 320×180.
    Thumb,
    /// Photo action: full resolution of the main stream.
    Photo,
}

impl JpegSize {
    /// API name (`small`/`large`) or `thumb`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Large => "large",
            Self::Thumb => "thumb",
            Self::Photo => "photo",
        }
    }
}

/// One accelerometer (and optional gyro) reading. `comGsnr.ko` reports through input
/// events (`GsensorHandler(input_event*)` in `cardv`), from an SC7A20 or MC3413/MC3416.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionSample {
    /// Time.
    pub mono_us: u64,
    /// Acceleration in g, sensor axes.
    pub accel_g: [f32; 3],
    /// Angular rate in °/s, if a gyro is read (`libmi_gyro`).
    pub gyro_dps: Option<[f32; 3]>,
}

/// Power events from the IP6303 PMU (and powerd from Phase 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmuEvent {
    /// Ignition (ACC) on.
    AccOn,
    /// Ignition off: parking mode follows after the configured delay (powerd's decision).
    AccOff,
    /// Parking mode starts (recorderd switches to parking recording).
    ParkingStart,
    /// Parking mode ends.
    ParkingEnd,
    /// Power will be lost soon (supply gone, running on the battery or the hold-up
    /// capacitor): flush everything now.
    PowerLossWarning,
    /// Battery voltage low (millivolts).
    BatteryLow(u32),
    /// SD card removed (`ip6303/SDINSERT` in stock).
    SdRemoved,
    /// SD card inserted.
    SdInserted,
}

/// SD card space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Space {
    /// Card size.
    pub total_bytes: u64,
    /// Free bytes.
    pub free_bytes: u64,
}

/// How a source copies an access unit out of the encoder's ring (`recorderd run --venc-read`,
/// `venc_read=` in `/data/recorder`). On the camera the mapping `MI_VENC_GetStream` hands
/// out is not cached and a copy from it runs at about 30 MB/s (11.6 % of a core for the 4K
/// stream, 21 Dec 2026); `hal::sigmastar::ringmap` says what the cached read does and why
/// it is safe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RingRead {
    /// From the mapping `MI_VENC_GetStream` gives: a source that is not told (the stills, the
    /// bench tools).
    #[default]
    Direct,
    /// The middle of every pack that is large enough through a cached mapping of the same
    /// memory, its cache lines dropped before and after; the rest as [`RingRead::Direct`].
    /// Two lines of every such pack are compared with the direct read.
    Cached,
    /// As [`RingRead::Cached`], and the same bytes read again the direct way and compared.
    /// The direct bytes are the ones delivered. For a check on the camera: it costs both
    /// copies.
    Verify,
}

impl RingRead {
    /// `cached`, `direct` or `verify`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cached" => Some(Self::Cached),
            "direct" => Some(Self::Direct),
            "verify" => Some(Self::Verify),
            _ => None,
        }
    }

    /// What `recorderd run` reads with: what `--venc-read` asked for, and the cached read
    /// without the option, since its check on the camera (RECORDERD-VALIDATION V26, 22 Dec
    /// 2026). `venc_read=direct` in `/data/recorder` goes back.
    pub fn for_run(asked: Option<Self>) -> Self {
        asked.unwrap_or(Self::Cached)
    }

    /// The name status and the command line use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Cached => "cached",
            Self::Verify => "verify",
        }
    }
}

/// What a source knows about its encoder's ring buffer at its last read, for the feed's
/// counters ([`crate::ledger`]). The source only keeps these; whoever feeds the engine counts
/// them, so reads that are not the feed's (stills, bench captures) never reach the ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingStat {
    /// The frame number the encoder gave the access unit (`MI_VENC_GetStream`); it may never
    /// advance.
    pub seq: u32,
    /// Bytes waiting in the ring when the access unit was taken (it included).
    pub left_bytes: u32,
    /// Frames waiting in the ring then.
    pub left_frames: u32,
    /// The ring's size in bytes.
    pub capacity_bytes: u32,
    /// Failed `MI_VENC_GetStream` calls of this source so far.
    pub get_errors: u32,
    /// Failed `MI_VENC_ReleaseStream` calls of this source so far.
    pub release_errors: u32,
    /// Times this source got a new descriptor after it had lost one (a channel restart, an MI
    /// error).
    pub reopens: u32,
    /// Access units this source left out because the encoder handed the one before out again
    /// (the same time and size; after a failed release).
    pub duplicates: u32,
    /// Wake-ups that brought no frame: the descriptor was readable, the channel had nothing.
    pub empty_wakes: u32,
    /// Bytes copied out of the encoder's ring so far.
    pub copied_bytes: u64,
    /// Time spent copying them, ns (the ring is the encoder's memory, maybe uncached).
    pub copy_ns: u64,
    /// Time spent finding the NAL units in what was copied and writing their lengths, the
    /// scans that check the layout included ([`crate::nalus`]), ns.
    pub scan_ns: u64,
    /// Where the NAL units came from, and what the checks found.
    pub layout: LayoutStat,
    /// How the source was asked to copy ([`RingRead`]).
    pub read: RingRead,
    /// Whether it reads through the cached mapping now: asked for, the three `MI_SYS`
    /// functions found, and not given up after failures.
    pub cached: bool,
    /// Of [`RingStat::copied_bytes`], the bytes that came through the cached mapping.
    pub cached_bytes: u64,
    /// Packs copied the direct way because the mapping or a call to drop its cache lines
    /// failed. Packs too small for the cached read are not among them.
    pub fallbacks: u32,
    /// Time spent in the calls that drop cache lines, ns. Not part of
    /// [`RingStat::copy_ns`].
    pub inv_ns: u64,
    /// The longest of those calls, ns.
    pub inv_max_ns: u64,
    /// Cached mappings made so far (`MI_SYS_Mmap` calls that worked).
    pub maps: u32,
    /// Bytes of the ring mapped cached now.
    pub mapped_bytes: u64,
    /// [`RingRead::Verify`]: time spent reading the cached bytes again the direct way and
    /// comparing, ns. Not part of [`RingStat::copy_ns`].
    pub verify_ns: u64,
    /// Packs whose cached bytes differed from the direct ones: in the two cache lines of
    /// every pack that are compared, or anywhere with [`RingRead::Verify`]. Any is a fault:
    /// the cached read then ends for the source (but with `Verify`, which goes on counting).
    pub mismatches: u32,
}

/// A source of encoded video, one per stream.
pub trait VideoSource: Send {
    /// Stream facts.
    fn info(&self) -> StreamInfo;
    /// The next access unit (blocking); `None` at the end (simulation only). An error does
    /// not end the source: whoever feeds the engine counts it, waits and calls again
    /// ([`crate::runner::RETRY_MS`]), so the call after an error must work like any other.
    fn next_au(&mut self) -> io::Result<Option<AccessUnit>>;
    /// The encoder's ring as the last [`VideoSource::next_au`] found it; `None` where there
    /// is no ring to look at (the simulation). Before the first call it says what the source
    /// knows of itself: how it reads the ring ([`RingStat::read`], [`RingStat::cached`]) and
    /// the ring's size. A feed publishes that when it starts.
    fn ring(&self) -> Option<RingStat> {
        None
    }
    /// How long the next calls may leave access units in the ring once it has been emptied
    /// (`feed_batch_ms`; zero: each is handed out as it comes). A source without a ring has
    /// nothing to leave there.
    fn batch(&mut self, _limit: Duration) {}
}

/// A source of encoded or PCM audio.
pub trait AudioSource: Send {
    /// Format.
    fn config(&self) -> AudioConfig;
    /// The next frame (blocking); `None` at the end. An error is retried like a video
    /// source's ([`VideoSource::next_au`]).
    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>>;
    /// The feed left the source unread for a while (sound recording off, `mic_idle`) and
    /// reads on: what has waited in it since is old sound, not to be handed out.
    fn resumed(&mut self) {}
}

/// The hardware JPEG encoder (on the I6E: an `MI_VENC` channel in JPEG mode fed from a VPE
/// port of the low-resolution path).
pub trait JpegEncoder: Send {
    /// Encodes the camera's current low-resolution frame at `size`.
    fn encode(&mut self, camera: Camera, size: JpegSize) -> io::Result<Vec<u8>>;
}

/// Encoder rate control and channel recovery (`MI_VENC_SetRcParam` / `SetChnAttr` frame-rate
/// control; channel restart = stop, destroy and re-create the VIF→VPE→VENC path of one camera).
///
/// There is deliberately no way to switch a camera off here (D18: the rear camera never
/// turns off on its own; heat lowers bitrate and frame rate on both channels).
pub trait EncoderControl: Send {
    /// Sets the VBR bitrate cap and the encoded frame rate of a stream.
    fn set_rate(&mut self, stream: StreamId, max_bitrate_bps: u32, fps: u32) -> io::Result<()>;
    /// Re-initialises a stream whose output stopped (a fault, never a policy choice). It is
    /// the one call that tears a chain down while the recorder runs: on the camera the
    /// burn-in regions of the stream's camera are destroyed, the whole chain of that camera
    /// is stopped and started (every encoder channel of it is destroyed and created again),
    /// and the regions are made again; the other camera is not touched. That camera encodes
    /// nothing meanwhile, and its sources read the new channels afterwards
    /// ([`VideoSource::next_au`] never ends on what a read returns in between).
    fn restart(&mut self, stream: StreamId) -> io::Result<()>;
    /// Applies the picture and encoder settings that can change while recording. Returns
    /// the items that could not be applied as `(setting id, reason)`; the rest took effect.
    /// The default (simulation) accepts everything.
    fn tune(&mut self, _t: &CameraTuning) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Updates the burned-in overlay (called once a second while recording). The default
    /// (simulation) draws nothing.
    fn overlay(&mut self, _f: &OverlayFrame) {}
    /// A new speed for the overlay between two [`EncoderControl::overlay`] frames: the last
    /// frame again with `speed_mps` (called on a GPS fix whose speed reads differently on the
    /// stamp, [`BurnIn::speed_text`]). The default (simulation) draws nothing.
    fn overlay_speed(&mut self, _speed_mps: Option<f64>) {}
}

/// Background of the burned-in elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    /// Black at about 10/15 alpha (Dots).
    Translucent,
    /// Opaque black.
    Solid,
    /// No card: text with a thin dark outline.
    None,
}

/// Date style of the stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DateStyle {
    /// 2026-12-19
    Ymd,
    /// 19/12/2026
    Dmy,
    /// 12/19/2026
    Mdy,
    /// Sat 19 Dec 2026 (the Dots render)
    Text,
}

/// What is burned into the main streams (each element its own setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct BurnIn {
    /// DTT logo.
    pub logo: bool,
    /// Date and time.
    pub datetime: bool,
    /// Speed.
    pub speed: bool,
    /// GPS coordinates.
    pub gps: bool,
    /// Card style.
    pub background: Background,
    /// Date style.
    pub date: DateStyle,
    /// 12-hour clock with AM/PM.
    pub time_12h: bool,
    /// Miles per hour instead of km/h.
    pub mph: bool,
    /// The performance card (`burnin_performance`, [`crate::perfcard`]).
    pub performance: bool,
}

impl BurnIn {
    /// The stamp's speed as it reads: whole numbers in the burn-in's unit, rounded as the
    /// performance card rounds its speed ([`crate::perfcard::speed_text`], the same GPS speed
    /// from the same receiver, so the two agree), `--` without a fix, empty while the speed is
    /// off.
    pub fn speed_text(&self, speed_mps: Option<f64>) -> String {
        match speed_mps {
            _ if !self.speed => String::new(),
            Some(v) => crate::perfcard::speed_text(v, self.mph),
            None => "--".into(),
        }
    }
}

/// One second of overlay content.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct OverlayFrame {
    /// Elements and styles.
    pub burnin: BurnIn,
    /// Local wall time, Unix seconds already shifted by the UTC offset; `None` while the
    /// clock is not set (the stamp then shows no date rather than a wrong one).
    pub local_s: Option<i64>,
    /// Ground speed, m/s (`None` without a fix).
    pub speed_mps: Option<f64>,
    /// Latitude, longitude in degrees (`None` without a fix).
    pub position: Option<(f64, f64)>,
}

/// Encoder settings of one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct EncoderTuning {
    /// Bit-rate cap (VBR/AVBR) or target (CBR), bit/s.
    pub bitrate_bps: u32,
    /// Rate control.
    pub rc: RateControl,
    /// Key-frame interval, frames.
    pub gop: u32,
    /// QP range (`min`, `max`) for VBR and AVBR.
    pub qp: (u32, u32),
}

/// Encoder rate control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RateControl {
    /// Variable bit rate, capped.
    Vbr,
    /// Constant bit rate.
    Cbr,
    /// Adaptive VBR (bit rate follows scene complexity under the cap).
    Avbr,
}

/// Mains anti-flicker for the auto exposure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum AntiFlicker {
    /// None.
    Off,
    /// 50 Hz mains.
    Hz50,
    /// 60 Hz mains.
    Hz60,
}

/// Front ISP settings. Strength values are 0–100 with 50 meaning "as the IQ file has it";
/// the backend scales the IQ file's own per-gain tables, so the ISP keeps adapting to light.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct PictureTuning {
    /// Edge enhancement.
    pub sharpness: u8,
    /// Colour saturation.
    pub saturation: u8,
    /// Contrast.
    pub contrast: u8,
    /// Brightness.
    pub brightness: u8,
    /// Temporal noise reduction (3DNR).
    pub denoise_temporal: u8,
    /// Exposure compensation in 1/3 EV steps (−6 to 6).
    pub ev_comp_thirds: i8,
    /// Anti-flicker.
    pub anti_flicker: AntiFlicker,
    /// Longest shutter the auto exposure may use, µs (shorter = less motion blur, darker).
    pub ae_max_shutter_us: u32,
    /// Highest total gain the auto exposure may use, ×1 = 1024 (more = brighter, noisier).
    pub ae_max_gain_x1024: u32,
}

/// Everything [`EncoderControl::tune`] applies.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct CameraTuning {
    /// Front main stream.
    pub front: EncoderTuning,
    /// Rear main stream.
    pub rear: EncoderTuning,
    /// Front picture.
    pub picture: PictureTuning,
    /// Front mirror (left-right).
    pub front_mirror: bool,
    /// Front flip (upside down, for a camera mounted the other way).
    pub front_flip: bool,
    /// Rear mirror (a rear camera shows a mirror image by default, like a mirror does).
    pub rear_mirror: bool,
}

/// NMEA lines from the GPS receiver (`/dev/ttyS3`).
pub trait GpsPort: Send {
    /// The next line with its arrival time; `None` at the end. An error is retried like a
    /// video source's ([`VideoSource::next_au`]).
    fn next_line(&mut self) -> io::Result<Option<(u64, String)>>;
}

/// The G-sensor (and gyro).
pub trait MotionSensor: Send {
    /// The next reading; `None` at the end. An error is retried like a video source's
    /// ([`VideoSource::next_au`]).
    fn next_sample(&mut self) -> io::Result<Option<MotionSample>>;
}

/// PMU and power events.
pub trait Pmu: Send {
    /// The next event with its time; `None` at the end. An error is retried like a video
    /// source's ([`VideoSource::next_au`]).
    fn next_event(&mut self) -> io::Result<Option<(u64, PmuEvent)>>;
}

/// The SD card.
pub trait Storage: Send + Sync {
    /// Mount point (`/mnt/mmc`).
    fn root(&self) -> &Path;
    /// Space (statvfs on the camera).
    fn space(&self) -> io::Result<Space>;
    /// Whether a card is mounted.
    fn mounted(&self) -> bool;
    /// Called right after each fragment write; time spent here counts as part of that
    /// write's latency, so a simulation can inject a slow card (the real card needs nothing).
    fn after_write(&self, _bytes: usize) {}
    /// The test quota in bytes (`--sd-quota-mb`), if the card has one.
    fn quota(&self) -> Option<u64> {
        None
    }
    /// Raises the quota to `bytes` (never lowers it; nothing without a quota): a quota smaller
    /// than the loop needs would end recording ([`crate::storage::min_quota`]).
    fn raise_quota(&self, _bytes: u64) {}
    /// Whether [`Storage::format`] can format the whole card: the root is the card's own
    /// mount point. A folder on a card (a lab run in `/mnt/mmc/dtt-test/<run>`) cannot, and
    /// `format_sd` then only clears recorderd's folders there.
    fn whole_card(&self) -> bool {
        false
    }
    /// Formats the whole card again (FAT32, volume `label`) and mounts it where it was.
    /// Takes seconds: the engine runs it on its own thread, with no file open on the card.
    fn format(&self, _label: &str) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this storage cannot be formatted",
        ))
    }
    /// Makes what 70mai's recorder needs to accept the card, where it is missing, so that a
    /// start with it as the fallback records. Only on a card that is wholly recorderd's.
    fn stock_layout(&self) -> io::Result<()> {
        Ok(())
    }
    /// Told after each step of the card writer that changes what is on the card for certain,
    /// so a test can model a power cut at every step and check the order of the writes, and
    /// after each step of its paced write-back, which changes nothing that is certain. The
    /// real card needs nothing.
    fn card_step(&self, _step: &CardStep<'_>) {}
}

/// A step of the card writer ([`Storage::card_step`]): what is true of the card once it is
/// done. A power cut keeps what was synced; anything written since may or may not be there,
/// whether its write-back has ended or not.
#[derive(Debug)]
pub enum CardStep<'a> {
    /// A clip was created: its `len` bytes (the init segment) and its name are synced.
    Created {
        /// The writer's id of the clip.
        clip: u64,
        /// Its path.
        path: &'a Path,
        /// Bytes on the card.
        len: u64,
    },
    /// A fragment was written; the clip is `len` bytes long, not all of them synced.
    Written {
        /// The writer's id of the clip.
        clip: u64,
        /// Bytes written so far.
        len: u64,
    },
    /// `fdatasync` returned: `len` bytes of the clip are on the card.
    Synced {
        /// The writer's id of the clip.
        clip: u64,
        /// Bytes on the card.
        len: u64,
    },
    /// The clip was closed, all of it synced.
    Closed {
        /// The writer's id of the clip.
        clip: u64,
    },
    /// Paced write-back ([`crate::writer::Writeback::Paced`]): the card was asked to take the
    /// clip's bytes `from..to`, and the card writer went on without waiting.
    WritebackStarted {
        /// The writer's id of the clip.
        clip: u64,
        /// First byte of the range.
        from: u64,
        /// The byte after its last.
        to: u64,
    },
    /// Paced write-back: the card writer waited until the card had taken the clip's bytes
    /// `from..to`. They are not synced: the file's length and clusters are on the card only
    /// with its next `fdatasync`, so a power cut can still lose them.
    WritebackDone {
        /// The writer's id of the clip.
        clip: u64,
        /// First byte of the range.
        from: u64,
        /// The byte after its last.
        to: u64,
    },
    /// An Incident journal was created with its header, synced.
    JournalCreated {
        /// The journal.
        journal: &'a Path,
        /// The media file its lines will name.
        media: &'a Path,
        /// The writer's id of that file while it is open.
        clip: Option<u64>,
    },
    /// Lines were appended to a journal and synced. Each names bytes of `media` that must
    /// have been synced before.
    JournalLines {
        /// The journal.
        journal: &'a Path,
        /// The media file the lines name.
        media: &'a Path,
        /// The writer's id of that file while it is open (`None`: closed, all of it synced).
        clip: Option<u64>,
        /// The lines (JSON, one per fragment).
        lines: &'a [u8],
    },
}

/// What the camera's own screen shows on the hardware video layer (shell asks with `video …`;
/// CONTRACTS "Rear picture-in-picture"). Display only: recording is not affected (D18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VideoLayout {
    /// Front full screen, the rear picture in the bottom-right corner (Live view while moving).
    #[serde(rename = "front+rear")]
    FrontRear,
    /// Front full screen, the rear picture above the key row (Live view while stopped).
    #[serde(rename = "front+rear-high")]
    FrontRearHigh,
    /// Front only.
    #[serde(rename = "front")]
    Front,
    /// Rear only (aiming the rear camera).
    #[serde(rename = "rear")]
    Rear,
    /// Video layer off: the shell's opaque views cover the picture (menus, the Speed and Clock
    /// views). The picture keeps flowing (`tune.rs` `display_off_fps`), since the shell's frame
    /// buffer reaches the panel only with the video frames.
    #[serde(rename = "off")]
    Off,
    /// The panel is off (blanked): video layer off and the preview fed at a few frames a second
    /// (`hal::panel`). Any other layout brings its own rate back.
    #[serde(rename = "sleep")]
    Sleep,
}

impl VideoLayout {
    /// The layout shows a camera picture (not `off` or `sleep`).
    pub fn picture(self) -> bool {
        !matches!(self, VideoLayout::Off | VideoLayout::Sleep)
    }
}

/// The display's video layer (SigmaStar DISP; the simulation records the calls).
pub trait VideoOut: Send {
    /// Shows `layout`.
    fn show(&mut self, layout: VideoLayout) -> io::Result<()>;
    /// The video path's state for `status` (preview, stalls); `None` if not known.
    fn health(&self) -> Option<panel::DisplayHealth> {
        None
    }
}

/// The speaker (SigmaStar MI_AO and the amplifier; tests use a recorder of the calls).
pub trait SoundOut: Send {
    /// Plays 16 kHz mono PCM at `db` (0 = as recorded, negative = quieter; at most 0) and
    /// returns once it has been played out.
    fn play(&mut self, pcm: &[i16], db: i32) -> io::Result<()>;
}

/// Wall clock. The system clock holds UTC in every boot type (docs/CONTRACTS.md "Camera
/// clock"): the RTC's at boot, then whatever the phone (camweb) or GPS (recorderd) set. Local time
/// is UTC plus the zone file's offset, added only where local time is shown or named.
pub trait Clock: Send + Sync {
    /// Current monotonic time.
    fn mono_us(&self) -> u64;
    /// UTC Unix microseconds at monotonic time `mono_us`.
    fn utc_us_at(&self, mono_us: u64) -> i64;
    /// Whether the wall clock has been set (phone, GPS or NTP).
    fn valid(&self) -> bool;
    /// Steps the wall clock so that monotonic `mono_us` is `utc_us` (GPS discipline), and the
    /// RTC with it if the clock was far off. Returns false if not permitted.
    fn set_utc_us(&self, mono_us: u64, utc_us: i64) -> bool;
}
