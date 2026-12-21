//! A whole simulated camera: ffmpeg-made streams for front (main and low) and rear, audio,
//! stills, GPS, G-sensor and PMU traces, on a size-limited card. Used by `recorderd sim` and
//! the tests.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dtt_core::media::Camera;

use crate::engine::{Config, Engine, default_writer};
use crate::hal::sim::{
    AdtsAudioSource, FileJpegEncoder, FileVideoSource, GpsTrace, MotionTrace, PcmAudioSource,
    PmuTrace, SimClock, SimEncoderControl, SimStorage, VideoSpec, make_aac, make_h265, make_jpegs,
    make_pcm,
};
use crate::hal::{AudioSource, JpegSize, PmuEvent, StreamId, VideoSource};
use crate::runner::Sources;

/// Audio of the simulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimAudio {
    /// No microphone.
    None,
    /// AAC-LC from ffmpeg.
    Aac,
    /// Raw PCM (what MI_AI delivers).
    Pcm,
}

/// What to simulate.
#[derive(Debug, Clone)]
pub struct SimSpec {
    /// Where generated media is cached.
    pub media_dir: PathBuf,
    /// Simulated seconds.
    pub seconds: u64,
    /// Front main stream (stands in for 4K).
    pub front: VideoSpec,
    /// Front low-resolution stream.
    pub front_low: Option<VideoSpec>,
    /// Rear stream.
    pub rear: Option<VideoSpec>,
    /// Audio.
    pub audio: SimAudio,
    /// Impacts `(time_us, g)`.
    pub impacts: Vec<(u64, f32)>,
    /// PMU events.
    pub pmu: Vec<(u64, PmuEvent)>,
    /// Wall clock at start.
    pub start_utc_s: i64,
    /// Clock valid at start (otherwise GPS sets it).
    pub clock_valid: bool,
    /// Card size.
    pub capacity: u64,
    /// A test quota on the card (`--sd-quota-mb`).
    pub sd_quota: Option<u64>,
    /// GPS fix after this many seconds.
    pub gps_fix_after_s: u64,
    /// Rear signal-loss intervals `[from, to)` (D18 fault tests).
    pub rear_gaps: Vec<(u64, u64)>,
    /// The same for the front sensor: neither of its streams delivers.
    pub front_gaps: Vec<(u64, u64)>,
    /// Card recovery on a thread while recording, as `run` does on the camera
    /// ([`crate::engine::Config::background_recovery`]); off: before the engine opens.
    pub background_recovery: bool,
    /// Card I/O on the writer thread, as `run` does ([`Config::writer_thread`]).
    pub writer_thread: bool,
    /// The writer's media budget ([`Config::writer_bytes`]).
    pub writer_bytes: u64,
    /// Who paces the write-back ([`Config::writeback`]).
    pub writeback: crate::writer::Writeback,
    /// The Incident hasher's budget, and a pace for tests ([`Config::hasher`]).
    pub hasher: crate::incident::HasherConfig,
    /// When clips are synced (the default policy unless a test sets another).
    pub fsync: crate::clip::FsyncPolicy,
}

impl SimSpec {
    /// Small defaults: 1280×720 front, 640×360 low, 1280×720 rear, 30 fps, AAC.
    pub fn small(media_dir: &Path, seconds: u64) -> Self {
        let v = |w, h, pattern: &str| VideoSpec {
            width: w,
            height: h,
            fps: 30,
            seconds: 6,
            pattern: pattern.into(),
        };
        Self {
            media_dir: media_dir.to_owned(),
            seconds,
            front: v(1280, 720, "testsrc2"),
            front_low: Some(v(640, 360, "testsrc2")),
            rear: Some(v(1280, 720, "testsrc")),
            audio: SimAudio::Aac,
            impacts: Vec::new(),
            pmu: Vec::new(),
            start_utc_s: 1_797_584_400, // 2026-12-18T09:00:00Z
            clock_valid: true,
            capacity: 8 << 30,
            sd_quota: None,
            gps_fix_after_s: 3,
            rear_gaps: Vec::new(),
            front_gaps: Vec::new(),
            background_recovery: false,
            writer_thread: writer_thread_from_env(),
            writer_bytes: if writer_thread_from_env() {
                // Unpaced sims feed far faster than real time: a budget that never drops, so
                // the same assertions hold in both modes (slow_card sets its own).
                1 << 30
            } else {
                writeback_from_env().writer_bytes()
            },
            writeback: writeback_from_env(),
            hasher: Default::default(),
            fsync: Default::default(),
        }
    }
}

/// `RECORDERD_SIM_WRITER_THREAD=1` runs every simulation with card I/O on the writer thread,
/// as on the camera (CI runs the suite in both modes; CAMERA-ISSUES R20).
pub fn writer_thread_from_env() -> bool {
    std::env::var("RECORDERD_SIM_WRITER_THREAD").is_ok_and(|v| v == "1")
}

/// `RECORDERD_SIM_WRITEBACK=kernel` runs every simulation with the write-back left to the
/// kernel, as before S15 ([`crate::writer::Writeback::Kernel`]): the path kept for a
/// comparison on the camera has to pass what the paced one passes. `paced`, or the variable
/// not set, is the card writer's own pacing.
///
/// # Panics
/// On any other value ([`writeback_of`]).
pub fn writeback_from_env() -> crate::writer::Writeback {
    writeback_of(std::env::var_os("RECORDERD_SIM_WRITEBACK").as_deref())
}

/// [`writeback_from_env`] for a value of the variable (`None`: not set).
///
/// # Panics
/// On a value that is neither `paced` nor `kernel`, an empty one included. It used to mean
/// paced: a mistyped value in the CI workflow would have run the paced simulations once
/// more and passed, with the kernel's path never run (the review of S15).
pub fn writeback_of(value: Option<&std::ffi::OsStr>) -> crate::writer::Writeback {
    let Some(v) = value else {
        return crate::writer::Writeback::default();
    };
    v.to_str()
        .and_then(crate::writer::Writeback::parse)
        .unwrap_or_else(|| panic!("RECORDERD_SIM_WRITEBACK={v:?} is neither `paced` nor `kernel`"))
}

/// A built simulation.
pub struct SimEnv {
    /// The engine.
    pub engine: Engine,
    /// The clock.
    pub clock: Arc<SimClock>,
    /// Sources, ready for [`crate::runner::run_merged`].
    pub sources: Sources,
    /// The card.
    pub storage: Arc<SimStorage>,
    /// Encoder control log.
    pub encoder: SimEncoderControl,
}

fn name(spec: &VideoSpec, tag: &str) -> String {
    format!(
        "{tag}-{}x{}-{}fps-{}s-{}-idr.h265",
        spec.width, spec.height, spec.fps, spec.seconds, spec.pattern
    )
}

/// Generates media (cached) and opens the engine on `sd` / `data`.
pub fn build(spec: &SimSpec, sd: &Path, data: &Path) -> io::Result<SimEnv> {
    std::fs::create_dir_all(&spec.media_dir)?;
    std::fs::create_dir_all(sd)?;
    let dur = spec.seconds * 1_000_000;
    let mut video: Vec<Box<dyn VideoSource>> = Vec::new();
    let mut streams = Vec::new();
    let mut add =
        |v: &VideoSpec, id: StreamId, tag: &str, gaps: Vec<(u64, u64)>| -> io::Result<()> {
            let p = spec.media_dir.join(name(v, tag));
            make_h265(v, &p)?;
            let mut src = FileVideoSource::open(&p, id, f64::from(v.fps), 0, dur)?;
            src.gaps = gaps;
            streams.push(src.info_clone());
            video.push(Box::new(src));
            Ok(())
        };
    add(
        &spec.front,
        StreamId::FRONT_MAIN,
        "front",
        spec.front_gaps.clone(),
    )?;
    if let Some(v) = &spec.front_low {
        add(v, StreamId::FRONT_LOW, "frontlow", spec.front_gaps.clone())?;
    }
    if let Some(v) = &spec.rear {
        add(v, StreamId::REAR_MAIN, "rear", spec.rear_gaps.clone())?;
    }
    let audio: Option<Box<dyn AudioSource>> = match spec.audio {
        SimAudio::None => None,
        SimAudio::Aac => {
            let p = spec.media_dir.join("audio-16k-10s.aac");
            make_aac(10, 16_000, &p)?;
            Some(Box::new(AdtsAudioSource::open(&p, dur)?))
        }
        SimAudio::Pcm => {
            let p = spec.media_dir.join("audio-16k-10s.pcm");
            make_pcm(10, 16_000, &p)?;
            Some(Box::new(PcmAudioSource::open(&p, 16_000, dur)?))
        }
    };
    let mut jpeg = FileJpegEncoder::new();
    for (cam, pattern) in [(Camera::Front, "testsrc2"), (Camera::Rear, "testsrc")] {
        for (size, w, h) in [
            (JpegSize::Small, 640, 360),
            (JpegSize::Large, 1280, 720),
            (JpegSize::Thumb, 320, 180),
            (JpegSize::Photo, 1280, 720),
        ] {
            let dir = spec
                .media_dir
                .join(format!("jpeg-{}-{}", cam.api_name(), size.name()));
            let frames = make_jpegs(pattern, w, h, 4, &dir)?;
            jpeg.add(cam, size, &frames)?;
        }
    }
    let clock = Arc::new(SimClock::new(spec.start_utc_s, spec.clock_valid));
    let mut storage = SimStorage::new(sd, spec.capacity);
    if let Some(q) = spec.sd_quota {
        storage = storage.with_quota(q);
    }
    let storage = Arc::new(storage);
    let encoder = SimEncoderControl::default();
    let fps = f64::from(spec.front.fps);
    let cfg = Config {
        sd_root: sd.to_owned(),
        data_dir: data.to_owned(),
        writer: crate::clip::WriterConfig {
            fsync: spec.fsync,
            ..default_writer(fps)
        },
        streams,
        audio: audio.as_ref().map(|a| a.config()),
        background_recovery: spec.background_recovery,
        writer_thread: spec.writer_thread,
        writer_bytes: spec.writer_bytes,
        writeback: spec.writeback,
        hasher: spec.hasher,
        live: Arc::new(crate::live::LiveHub::new()),
    };
    let engine = Engine::open(
        cfg,
        storage.clone(),
        clock.clone(),
        Box::new(jpeg),
        Box::new(encoder.clone()),
    )?;
    let sources = Sources {
        video,
        audio,
        gps: Some(Box::new(GpsTrace::synthetic(
            spec.start_utc_s,
            spec.seconds,
            spec.gps_fix_after_s,
            52.52,
            13.405,
            13.9,
        ))),
        motion: Some(Box::new(MotionTrace::synthetic(
            spec.seconds,
            spec.impacts.clone(),
        ))),
        pmu: Some(Box::new(PmuTrace(
            spec.pmu.iter().copied().collect::<VecDeque<_>>(),
        ))),
    };
    Ok(SimEnv {
        engine,
        clock,
        sources,
        storage,
        encoder,
    })
}

trait InfoClone {
    fn info_clone(&self) -> crate::hal::StreamInfo;
}

impl InfoClone for FileVideoSource {
    fn info_clone(&self) -> crate::hal::StreamInfo {
        use crate::hal::VideoSource as _;
        self.info()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::writeback_of;
    use crate::writer::Writeback;

    /// `RECORDERD_SIM_WRITEBACK` takes `paced` and `kernel`. Anything else stops the run
    /// instead of meaning paced: the suite that is to run the kernel's path cannot pass
    /// without running it.
    #[test]
    fn the_write_back_variable_takes_two_values_and_stops_at_any_other() {
        assert_eq!(writeback_of(None), Writeback::Paced);
        assert_eq!(writeback_of(Some(OsStr::new("paced"))), Writeback::Paced);
        assert_eq!(writeback_of(Some(OsStr::new("kernel"))), Writeback::Kernel);
        for bad in ["", "Kernel", "kernal", "kernel ", "1", "on", "paced,kernel"] {
            let taken = std::panic::catch_unwind(|| writeback_of(Some(OsStr::new(bad))));
            assert!(taken.is_err(), "{bad:?} was taken as {taken:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let bad = OsStr::from_bytes(b"kern\xffel");
            assert!(std::panic::catch_unwind(|| writeback_of(Some(bad))).is_err());
        }
    }
}
