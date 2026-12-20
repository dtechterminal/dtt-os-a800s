//! SigmaStar MI backend (feature `sigmastar`): the A800S's front IMX415 and rear TP9950
//! through the camera's own MI libraries, opened at run time (README, "SigmaStar integration").
//!
//! | Part | What |
//! |---|---|
//! | [`dl`] | `dlopen` of `/customer/.vendor/lib/libmi_*.so`, `libcus3a.so`, `libispalgo.so` |
//! | [`types`] | `#[repr(C)]` declarations, written with reference to OpenIPC divinus (MIT), checked on the camera |
//! | [`api`] | the MI functions, resolved once |
//! | [`probe`] | `recorderd mi-probe`: read-only check of the declarations against cardv |
//! | [`pipeline`] | SNR → VIF → VPE/DIVP → VENC bring-up, live rate and orientation changes |
//! | [`venc`] | `MI_VENC_GetFd` + `poll` → [`VideoSource`] |
//!
//! [`Backend`] owns the pipelines. Its [`VencControl`] is the engine's [`EncoderControl`]:
//! rate changes are live; there is no way to stop a camera (D18), only to restart a faulted
//! one.

use std::io;
use std::sync::{Arc, Mutex};

use dtt_core::media::Camera;

use crate::hal::{
    CameraTuning, Clock, EncoderControl, EncoderTuning, OverlayFrame, StreamId, StreamKind,
    VideoSource,
};

pub mod ab;
pub mod api;
pub mod audio;
pub mod display;
pub mod dl;
pub mod hwtest;
pub mod isp;
pub mod jpeg;
pub mod osd;
pub mod pipeline;
pub mod probe;
pub mod rgn;
pub mod sound;
pub mod types;
pub mod venc;

pub use audio::AiSource;
pub use jpeg::VencJpeg;
pub use pipeline::{FrontConfig, Rate, RearConfig};
pub use venc::VencSource;

/// What to bring up.
#[derive(Debug, Clone)]
pub struct BackendConfig {
    /// Library directory (default [`dl::DEFAULT_LIB_DIR`]).
    pub lib_dir: std::path::PathBuf,
    /// Front camera.
    pub front: FrontConfig,
    /// Rear camera (always brought up with the front, D18).
    pub rear: RearConfig,
    /// Burn-in through MI_RGN (`hw-test --no-osd` turns it off for fault isolation).
    pub osd: bool,
    /// perfd's socket for the performance card (`None`: no card, perfd never contacted).
    pub perfd_socket: Option<std::path::PathBuf>,
    /// Start the microphone, before the video pipelines ([`Backend::mic`]).
    pub mic: bool,
    /// Drive the panel's video layer ([`display`], G2): `run` in a recorder switch boot,
    /// where no cardv shows the screen. Off for the bench tools.
    pub display: bool,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            lib_dir: dl::DEFAULT_LIB_DIR.into(),
            front: FrontConfig::default(),
            rear: RearConfig::default(),
            osd: true,
            perfd_socket: Some("/tmp/perfd.sock".into()),
            mic: true,
            display: false,
        }
    }
}

/// The running pipelines.
pub struct Backend {
    api: &'static api::Api,
    cfg: Mutex<BackendConfig>,
    /// Error of the last rear bring-up (a rear fault, D18: reported, retried, never a stop).
    pub rear_error: Mutex<Option<String>>,
    /// Result of the front IQ load: `Ok(attempts)` or the error (the front records with the
    /// driver's default tuning if it fails).
    pub iq: Mutex<Option<Result<u32, String>>>,
    /// The ISP tables as the IQ file set them (read once the IQ load has finished).
    pristine: Mutex<Option<isp::Pristine>>,
    /// The last tuning asked for (re-applied once the ISP tables are known).
    tuning: Mutex<Option<CameraTuning>>,
    /// The burn-in (`None` if MI_RGN could not start: the video is then recorded clean).
    pub osd: Option<rgn::Osd>,
    /// The microphone start: `None` if not asked for, else `Ok` or the error. Started in
    /// cardv's order, after MI_SYS and before any VPE/VENC channel (CAMERA-ISSUES R9: started
    /// after the video, MI_AI delivered nothing until a restart of the video pipelines).
    pub mic: Option<Result<(), String>>,
    /// The panel's video layer, if asked for and it started (`None`: the panel keeps showing
    /// the power-on logo layer; fb0 is not seen).
    pub display: Option<Arc<Mutex<display::Display>>>,
}

/// Processes other than this one that have an MI device (`/dev/mi_*`) open, as
/// `(pid, command)`. MI objects are global: a second media process (cardv) would share them,
/// and tearing down its objects crashed the kernel's `mi_rgn` once (README, "SigmaStar
/// integration"), so recorderd refuses to start while one exists.
pub fn other_mi_users() -> Vec<(u32, String)> {
    let me = std::process::id();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
            continue;
        };
        let uses = fds.flatten().any(|f| {
            std::fs::read_link(f.path()).is_ok_and(|t| t.to_string_lossy().starts_with("/dev/mi_"))
        });
        if uses {
            let comm = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
            out.push((pid, comm.trim().to_owned()));
        }
    }
    out
}

impl Backend {
    /// Initialises MI, syncs its PTS base with `clock`, brings up the front (required) and
    /// the rear (a failure is kept in `rear_error` and retried by [`EncoderControl::restart`]).
    /// Refuses to start while another process uses MI ([`other_mi_users`]).
    pub fn start(cfg: BackendConfig, clock: &dyn Clock) -> io::Result<Arc<Self>> {
        let others = other_mi_users();
        if !others.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!("another process uses the MI devices (stop it first): {others:?}"),
            ));
        }
        let a = api::api(&cfg.lib_dir)?;
        // SAFETY: plain calls; MI_SYS_InitPtsBase takes the PTS (µs) the system clock reads
        // now, so encoder timestamps are on recorderd's monotonic clock.
        unsafe {
            api::check("MI_SYS_Init", (a.MI_SYS_Init)())?;
            api::check(
                "MI_SYS_InitPtsBase",
                (a.MI_SYS_InitPtsBase)(clock.mono_us()),
            )?;
        }
        pipeline::map_vif_pads(a)?;
        // The microphone before the video (cardv: sensor and VIF, then MI_AI, then VPE,
        // DIVP and VENC). A failure records without sound.
        let mic = cfg.mic.then(|| audio::start(a).map_err(|e| e.to_string()));
        // Front first: its real-time VIF device must get VIF pipe 0 (with the rear first,
        // "_mi_vif_GetFreePipeId: chn0, need use pipe 0").
        if let Err(e) = pipeline::start_front(a, &cfg.front) {
            audio::stop(a);
            return Err(e);
        }
        let rear_error = pipeline::start_rear(a, &cfg.rear)
            .err()
            .map(|e| e.to_string());
        if let Some(e) = &rear_error {
            eprintln!("recorderd: rear camera: {e}");
        }
        let osd = if cfg.osd {
            rgn::Osd::start(
                a,
                rgn::front_target(cfg.front.width, cfg.front.height),
                rear_error.is_none().then(|| rear_target(&cfg.rear)),
                cfg.perfd_socket.clone(),
            )
            .map_err(|e| eprintln!("recorderd: burn-in unavailable: {e}"))
            .ok()
        } else {
            None
        };
        // The screen after the pipelines: the preview reads VPE port 1.
        let display = if cfg.display {
            match display::Display::start(a) {
                Ok(d) => Some(Arc::new(Mutex::new(d))),
                Err(e) => {
                    eprintln!("recorderd: display unavailable: {e}");
                    None
                }
            }
        } else {
            None
        };
        let b = Arc::new(Self {
            api: a,
            cfg: Mutex::new(cfg),
            rear_error: Mutex::new(rear_error),
            iq: Mutex::new(None),
            pristine: Mutex::new(None),
            tuning: Mutex::new(None),
            osd,
            mic,
            display,
        });
        b.load_picture();
        Ok(b)
    }

    /// Loads the IQ file in the background once the ISP runs, then applies the picture
    /// settings ([`Self::picture_ready`]). At the bring-up and after every front restart:
    /// destroying the VPE channel drops both (CAMERA-ISSUES R14: after a restart without
    /// them the front stayed almost black, mean luma 6/255 instead of 77).
    fn load_picture(self: &Arc<Self>) {
        let iq_file = self.cfg.lock().expect("config").front.iq_file.clone();
        if let Some(path) = iq_file {
            let b2 = self.clone();
            std::thread::spawn(move || {
                let r = pipeline::load_iq_when_ready(b2.api, &path).map_err(|e| e.to_string());
                if let Err(e) = &r {
                    eprintln!("recorderd: IQ file {}: {e}", path.display());
                }
                *b2.iq.lock().expect("iq") = Some(r);
                b2.picture_ready();
            });
        } else {
            self.picture_ready();
        }
    }

    /// Reads the ISP tables the picture settings scale from, then applies the picture part
    /// of the last tuning. Called once the IQ load has finished (or was skipped).
    fn picture_ready(&self) {
        match isp::read_pristine(self.api) {
            Ok(p) => {
                let t = *self.tuning.lock().expect("tuning");
                if let Some(t) = t {
                    for (id, why) in isp::apply(self.api, &p, &t.picture) {
                        eprintln!("recorderd: setting {id} not applied: {why}");
                    }
                }
                *self.pristine.lock().expect("pristine") = Some(p);
            }
            Err(e) => eprintln!("recorderd: ISP tables: {e}"),
        }
    }

    /// The ISP tables the picture settings scale from, once known (`ab-test`).
    pub fn pristine_dump(&self) -> Option<serde_json::Value> {
        self.pristine
            .lock()
            .expect("pristine")
            .as_ref()
            .map(isp::Pristine::dump)
    }

    /// The MI functions.
    pub fn api(&self) -> &'static api::Api {
        self.api
    }

    /// The current configuration.
    pub fn config(&self) -> BackendConfig {
        self.cfg.lock().expect("config").clone()
    }

    /// One source per configured stream: front main, front low (if configured), rear main.
    /// The rear source exists even while the rear is faulted (D18); it delivers frames once
    /// the channel runs again.
    pub fn venc_sources(&self) -> Vec<VencSource> {
        let c = self.config();
        let f = &c.front;
        let mut v = vec![VencSource::new(
            self.api,
            pipeline::chn::FRONT_MAIN,
            venc::info(StreamId::FRONT_MAIN, f.width, f.height, f.main.fps),
        )];
        if let Some((w, h, r)) = f.low {
            v.push(VencSource::new(
                self.api,
                pipeline::chn::FRONT_LOW,
                venc::info(StreamId::FRONT_LOW, w, h, r.fps),
            ));
        }
        v.push(VencSource::new(
            self.api,
            pipeline::chn::REAR_MAIN,
            venc::info(
                StreamId::REAR_MAIN,
                c.rear.width,
                c.rear.height,
                c.rear.main.fps,
            ),
        ));
        v
    }

    /// [`Backend::venc_sources`] as HAL sources.
    pub fn video_sources(&self) -> Vec<Box<dyn VideoSource>> {
        self.venc_sources()
            .into_iter()
            .map(|s| Box::new(s) as Box<dyn VideoSource>)
            .collect()
    }

    /// The engine's JPEG encoder (stills, thumbnails, photos).
    pub fn jpeg(self: &Arc<Self>) -> VencJpeg {
        VencJpeg(self.clone())
    }

    /// The engine's display output, if the display runs.
    pub fn video_out(&self) -> Option<Box<dyn crate::hal::VideoOut>> {
        self.display
            .clone()
            .map(|d| Box::new(display::DisplayOut(d)) as Box<dyn crate::hal::VideoOut>)
    }

    /// The engine's encoder control.
    pub fn control(self: &Arc<Self>) -> VencControl {
        VencControl(self.clone())
    }

    /// Stops everything (process exit, `prepare_shutdown`): front and rear together.
    pub fn stop(&self) {
        // The screen first: its preview reads the front's VPE port 1.
        if let Some(d) = &self.display {
            d.lock().expect("display").stop();
        }
        // Regions go before the channels they sit on (CAMERA-ISSUES R5: mi_rgn).
        if let Some(o) = &self.osd {
            o.stop();
        }
        pipeline::trace("backend stop: rear");
        pipeline::stop_rear(self.api);
        pipeline::trace("backend stop: front");
        pipeline::stop_front(self.api);
        // The microphone, if this process started it (a no-op otherwise).
        audio::stop(self.api);
        pipeline::trace("MI_SYS_Exit");
        // SAFETY: plain call, after every channel is gone.
        unsafe { (self.api.MI_SYS_Exit)() };
        pipeline::trace("backend stopped");
    }
}

/// `denoise_temporal` (0–100, 50 = stock) as a VPE 3DNR level: 50 is cardv's level 1,
/// below 25 is off, above 50 climbs to 7.
pub fn nr3d_level(denoise: u8) -> i32 {
    match denoise {
        0..=24 => 0,
        25..=50 => 1,
        d => 1 + ((i32::from(d.min(100)) - 50) * 6 + 25) / 50,
    }
}

/// The rear main stream's output, for the burn-in.
fn rear_target(r: &RearConfig) -> rgn::Target {
    rgn::rear_target(pipeline::REAR_DIVP, r.width, r.height, r.mirror)
}

/// Rate control and channel restart.
pub struct VencControl(Arc<Backend>);

impl EncoderControl for VencControl {
    fn set_rate(&mut self, stream: StreamId, max_bitrate_bps: u32, fps: u32) -> io::Result<()> {
        let b = &self.0;
        let mut cfg = b.cfg.lock().expect("config");
        // The policy speaks in 4K30 terms: the front's bit rate and frame rate scale to the
        // running mode (1080p60: 45 → 20 Mbit/s, 30 → 60 fps). Never above the source, never
        // below 15 fps or 1 Mbit/s (the D18 floor; policy.rs).
        let (bps, fps) = match (stream.camera, stream.kind) {
            (Camera::Front, StreamKind::Main) => (
                cfg.front.scale_bitrate(max_bitrate_bps),
                cfg.front.scale_fps(fps),
            ),
            (Camera::Front, StreamKind::Low) => {
                // The low stream stays at 30 fps or less in every mode (live view, phone).
                (
                    max_bitrate_bps.max(1_000_000),
                    fps.clamp(15, cfg.front.fps.clamp(15, 30)),
                )
            }
            (Camera::Rear, _) => {
                let source = cfg.rear.fps;
                (
                    max_bitrate_bps.max(1_000_000),
                    (fps * source / 30).clamp(15, source.max(15)),
                )
            }
        };
        let (chn, rate) = match (stream.camera, stream.kind) {
            (Camera::Front, StreamKind::Main) => (pipeline::chn::FRONT_MAIN, &mut cfg.front.main),
            (Camera::Front, StreamKind::Low) => match cfg.front.low.as_mut() {
                Some((_, _, r)) => (pipeline::chn::FRONT_LOW, r),
                None => return Ok(()),
            },
            (Camera::Rear, StreamKind::Main) => (pipeline::chn::REAR_MAIN, &mut cfg.rear.main),
            (Camera::Rear, StreamKind::Low) => return Ok(()),
        };
        rate.bitrate = bps;
        rate.fps = fps;
        let r = *rate;
        drop(cfg);
        pipeline::set_rate(b.api, chn, &r)
    }

    fn tune(&mut self, t: &CameraTuning) -> Vec<(String, String)> {
        let b = &self.0;
        *b.tuning.lock().expect("tuning") = Some(*t);
        let mut failed = Vec::new();
        let mut note = |id: &str, r: io::Result<()>| {
            if let Err(e) = r {
                failed.push((id.to_owned(), e.to_string()));
            }
        };
        let (front, rear, rear_up) = {
            let mut cfg = b.cfg.lock().expect("config");
            let set = |r: &mut Rate, e: &EncoderTuning| {
                r.bitrate = e.bitrate_bps.max(1_000_000);
                r.rc = e.rc;
                r.gop = e.gop.max(1);
                r.qp = e.qp;
            };
            // Front bit rate and key-frame interval are set in 4K30 terms (README "D18").
            let front = EncoderTuning {
                bitrate_bps: cfg.front.scale_bitrate(t.front.bitrate_bps),
                gop: cfg.front.scale_gop(t.front.gop),
                ..t.front
            };
            set(&mut cfg.front.main, &front);
            set(&mut cfg.rear.main, &t.rear);
            cfg.front.mirror = t.front_mirror;
            cfg.front.flip = t.front_flip;
            cfg.rear.mirror = t.rear_mirror;
            cfg.front.nr3d = nr3d_level(t.picture.denoise_temporal);
            let up = b.rear_error.lock().expect("rear").is_none();
            (cfg.front.main, cfg.rear.main, up)
        };
        note(
            "front_bitrate_mbps",
            pipeline::set_rate(b.api, pipeline::chn::FRONT_MAIN, &front),
        );
        if rear_up {
            note(
                "rear_bitrate_mbps",
                pipeline::set_rate(b.api, pipeline::chn::REAR_MAIN, &rear),
            );
            let mirrored = pipeline::set_rear_mirror(b.api, t.rear_mirror);
            if let (Some(o), Ok(())) = (&b.osd, &mirrored) {
                // The cards follow the mirror (rgn::Target::mirror).
                o.resume(Camera::Rear, rear_target(&b.config().rear));
            }
            note("rear_mirror", mirrored);
        }
        note(
            "front_mirror",
            pipeline::set_front_orientation(b.api, t.front_mirror, t.front_flip),
        );
        note(
            "denoise_temporal",
            pipeline::set_nr3d(b.api, nr3d_level(t.picture.denoise_temporal)),
        );
        if let Some(p) = b.pristine.lock().expect("pristine").as_ref() {
            failed.extend(isp::apply(b.api, p, &t.picture));
        }
        failed
    }

    fn restart(&mut self, stream: StreamId) -> io::Result<()> {
        let b = &self.0;
        let cfg = b.config();
        if let Some(o) = &b.osd {
            o.suspend(stream.camera);
        }
        let r = match stream.camera {
            Camera::Front => {
                if let Some(d) = &b.display {
                    d.lock().expect("display").suspend_front();
                }
                pipeline::stop_front(b.api);
                let r = pipeline::start_front(b.api, &cfg.front);
                if r.is_ok() {
                    b.load_picture();
                    if let Some(d) = &b.display {
                        d.lock().expect("display").resume_front();
                    }
                }
                r
            }
            Camera::Rear => {
                pipeline::stop_rear(b.api);
                let r = pipeline::start_rear(b.api, &cfg.rear);
                *b.rear_error.lock().expect("rear") = r.as_ref().err().map(|e| e.to_string());
                r
            }
        };
        if let (Some(o), Ok(())) = (&b.osd, &r) {
            let t = match stream.camera {
                Camera::Front => rgn::front_target(cfg.front.width, cfg.front.height),
                Camera::Rear => rear_target(&cfg.rear),
            };
            o.resume(stream.camera, t);
        }
        r
    }

    fn overlay(&mut self, f: &OverlayFrame) {
        if let Some(o) = &self.0.osd {
            o.post(f);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn nr3d_levels() {
        use super::nr3d_level;
        assert_eq!(nr3d_level(0), 0);
        assert_eq!(nr3d_level(50), 1);
        assert_eq!(nr3d_level(70), 3);
        assert_eq!(nr3d_level(100), 7);
    }
}
