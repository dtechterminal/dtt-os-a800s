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
//! | [`pace3a`] | the front's exposure and white balance runs, counted, filtered or paced |
//!
//! [`Backend`] owns the pipelines. Its [`VencControl`] is the engine's [`EncoderControl`]:
//! rate changes are live; there is no way to stop a camera (D18), only to restart a faulted
//! one. A settings change touches only the hardware whose value changed ([`plan_tune`]): a
//! picture setting is ISP tables only, never an encoder or the VPE channel, so it neither
//! interrupts the video nor starts new clips. The temporal noise filter (VPE 3DNR) is set
//! only when the front pipeline starts (README "Picture quality").

use std::io;
use std::sync::{Arc, Mutex};

use dtt_core::media::Camera;

use crate::hal::{
    CameraTuning, Clock, EncoderControl, EncoderTuning, OverlayFrame, StreamId, StreamInfo,
    StreamKind, VideoSource,
};
use crate::tune::TUNE;

pub mod ab;
pub mod api;
pub mod audio;
pub mod display;
pub mod dl;
pub mod hwtest;
pub mod isp;
pub mod jpeg;
pub mod osd;
pub mod osdload;
pub mod pace3a;
pub mod palette;
pub mod pipeline;
pub mod probe;
pub mod rearprobe;
pub mod rgn;
pub mod ringmap;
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
    /// How the stamps' and the card's regions hold their pixels (`--osd-format`,
    /// [`palette`]).
    pub osd_format: palette::Format,
    /// perfd's socket for the performance card (`None`: no card, perfd never contacted).
    pub perfd_socket: Option<std::path::PathBuf>,
    /// Start the microphone, before the video pipelines ([`Backend::mic`]).
    pub mic: bool,
    /// Drive the panel's video layer ([`display`], G2): `run` in a recorder switch boot,
    /// where no cardv shows the screen. Off for the bench tools.
    pub display: bool,
    /// The rear full screen on the panel (`run --display-rear`; [`display`]): the rear preview
    /// bound once at start into VDISP's overlay channel. Off until the camera shows it is safe
    /// (RECORDERD-VALIDATION V8r); without it `video rear` answers `unsupported`.
    pub display_rear: bool,
    /// How the stream sources copy out of the encoders' rings (`run --venc-read`,
    /// [`ringmap`]). The bench tools and the stills read the direct way.
    pub venc_read: crate::hal::RingRead,
    /// How they find the NAL units in what they copied (`run --venc-layout`,
    /// `hw-test --venc-layout`; [`crate::nalus`]).
    pub venc_layout: crate::nalus::LayoutMode,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            lib_dir: dl::DEFAULT_LIB_DIR.into(),
            front: FrontConfig::default(),
            rear: RearConfig::default(),
            osd: true,
            osd_format: palette::Format::Argb4444,
            perfd_socket: Some("/tmp/perfd.sock".into()),
            mic: true,
            display: false,
            display_rear: false,
            venc_read: crate::hal::RingRead::Direct,
            venc_layout: crate::nalus::LayoutMode::Trust,
        }
    }
}

/// The running pipelines.
pub struct Backend {
    api: &'static api::Api,
    cfg: Mutex<BackendConfig>,
    /// Error of the last rear bring-up (a rear fault, D18: reported, retried, never a stop).
    pub rear_error: Mutex<Option<String>>,
    /// Held while the rear is torn down and brought up again, and by each presence read
    /// ([`AnadecSignal`]), so the decoder is never asked mid-restart.
    rear_lock: Mutex<()>,
    /// Result of the front IQ load: `Ok(attempts)` or the error (the front records with the
    /// driver's default tuning if it fails).
    pub iq: Mutex<Option<Result<u32, String>>>,
    /// The ISP tables as the IQ file set them (read once the IQ load has finished).
    pristine: Mutex<Option<isp::Pristine>>,
    /// The last tuning asked for (re-applied once the ISP tables are known).
    tuning: Mutex<Option<CameraTuning>>,
    /// The last tuning applied without a failure: what [`plan_tune`] diffs against (`None`
    /// before the first, and after a failure, so the next change applies everything again).
    applied: Mutex<Option<CameraTuning>>,
    /// The exposure and white balance runs (`ae` of [`crate::tune`]).
    pace: &'static pace3a::Pace3a,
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
                cfg.osd_format,
            )
            .map_err(|e| eprintln!("recorderd: burn-in unavailable: {e}"))
            .ok()
        } else {
            None
        };
        // The screen after the pipelines: the preview reads VPE port 1.
        let display = if cfg.display {
            match display::start(a, (cfg.rear.width, cfg.rear.height), cfg.rear.fps) {
                Ok(mut d) => {
                    if cfg.display_rear {
                        d.enable_rear(rear_error.is_none());
                    }
                    let d = Arc::new(Mutex::new(d));
                    crate::hal::panel::follow(&crate::tune::TUNE, &d);
                    Some(d)
                }
                Err(e) => {
                    eprintln!("recorderd: display unavailable: {e}");
                    None
                }
            }
        } else {
            None
        };
        let pace = pace3a::Pace3a::new(&TUNE);
        TUNE.add_counters("ae", move || pace.counters());
        TUNE.on_change("ae", move || pace.mode_changed());
        let b = Arc::new(Self {
            api: a,
            cfg: Mutex::new(cfg),
            rear_error: Mutex::new(rear_error),
            rear_lock: Mutex::new(()),
            iq: Mutex::new(None),
            pristine: Mutex::new(None),
            tuning: Mutex::new(None),
            applied: Mutex::new(None),
            pace,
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
    ///
    /// With `ae` switched on the 3A slots go in first ([`pace3a`]): that starts the vendor's
    /// algorithms anew, so it comes before the settings.
    fn load_picture(self: &Arc<Self>) {
        let (iq_file, fps) = {
            let c = self.cfg.lock().expect("config");
            (c.front.iq_file.clone(), c.front.fps)
        };
        let start = self.pace.begin();
        if iq_file.is_some() || self.pace.wanted() {
            let b2 = self.clone();
            // Named, so its CPU is not the main thread's in the per-thread table.
            std::thread::Builder::new()
                .name("iq-load".into())
                .spawn(move || {
                    // Around the install too: nothing is parked before the settings are in.
                    b2.pace.hold(|| {
                        b2.pace.install(start, fps, || pace3a::open(b2.api));
                        if let Some(path) = iq_file {
                            let r = pipeline::load_iq_when_ready(b2.api, &path)
                                .map_err(|e| e.to_string());
                            if let Err(e) = &r {
                                eprintln!("recorderd: IQ file {}: {e}", path.display());
                            }
                            *b2.iq.lock().expect("iq") = Some(r);
                        }
                        b2.picture_ready();
                    });
                })
                .expect("thread");
        } else {
            self.picture_ready();
        }
    }

    /// Reads the ISP tables the picture settings scale from, then applies the picture part
    /// of the last tuning. Called once the IQ load has finished (or was skipped), in the same
    /// [`pace3a::Pace3a::hold`].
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

    /// The picture part of the last tuning again, for [`pace3a::Pace3a::set`]. The tuning is
    /// read under the lock [`VencControl`] sets the picture under: the newest one stays.
    fn picture_again(&self) {
        let pristine = self.pristine.lock().expect("pristine");
        let t = *self.tuning.lock().expect("tuning");
        if let (Some(p), Some(t)) = (pristine.as_ref(), t) {
            for (id, why) in isp::apply(self.api, p, &t.picture) {
                eprintln!("recorderd: setting {id} not applied: {why}");
                *self.applied.lock().expect("applied") = None;
            }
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
    /// the channel runs again. Each copies out of its ring as
    /// [`BackendConfig::venc_read`] says and finds the NAL units as
    /// [`BackendConfig::venc_layout`] does.
    pub fn venc_sources(&self) -> Vec<VencSource> {
        let c = self.config();
        let f = &c.front;
        let source = |chn, info: StreamInfo| {
            let main = info.stream.kind == StreamKind::Main;
            VencSource::new(self.api, chn, info)
                .reading(self.api, c.venc_read)
                .layout(c.venc_layout)
                // The small streams go through the page cache and stay as they are.
                .staged(crate::stage::global().filter(|_| main))
        };
        let mut v = vec![source(
            pipeline::chn::FRONT_MAIN,
            venc::info(StreamId::FRONT_MAIN, f.width, f.height, f.main.fps),
        )];
        if let Some((w, h, r)) = f.low {
            v.push(source(
                pipeline::chn::FRONT_LOW,
                venc::info(StreamId::FRONT_LOW, w, h, r.fps),
            ));
        }
        v.push(source(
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
            .map(|d| Box::new(crate::hal::panel::PanelOut(d)) as Box<dyn crate::hal::VideoOut>)
    }

    /// The engine's encoder control.
    pub fn control(self: &Arc<Self>) -> VencControl {
        VencControl(self.clone())
    }

    /// The rear decoder's status for [`crate::presence::spawn_poller`].
    pub fn rear_signal(self: &Arc<Self>) -> AnadecSignal {
        AnadecSignal(self.clone())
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
        self.pace.stop();
        pipeline::stop_front(self.api);
        // The microphone, if this process started it (a no-op otherwise).
        audio::stop(self.api);
        pipeline::trace("MI_SYS_Exit");
        // SAFETY: plain call, after every channel is gone.
        unsafe { (self.api.MI_SYS_Exit)() };
        pipeline::trace("backend stopped");
    }
}

/// Puts the owner's settings into the bring-up configuration (encoder rates, mirrors, 3DNR),
/// so the encoders start at them and the engine's first [`VencControl::tune`] has no rate to
/// change: a `MI_VENC_SetChnAttr` just after the first clip opened would split it.
pub fn start_tuned(cfg: &mut BackendConfig, t: &CameraTuning) {
    plan_tune(cfg, None, t);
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

/// What one [`VencControl::tune`] call has to change on the running camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct TunePlan {
    /// Front main rate control (`MI_VENC_SetChnAttr`).
    front_rate: bool,
    /// Rear main rate control.
    rear_rate: bool,
    /// Rear mirror (DIVP attribute).
    rear_mirror: bool,
    /// Front mirror and flip (`MI_SNR_SetOrien`).
    front_orientation: bool,
    /// Picture (ISP tables and AE, [`isp::apply`]).
    picture: bool,
}

/// Plans a tuning change from what runs (`cfg`, updated in place to the new values) and the
/// tuning last applied (`prev`, `None` for none). Only what differs is touched:
///
/// - an encoder's rate control only when the owner's encoder settings for it changed (or on
///   the first call), and then only if the result differs from what the channel runs, so the
///   heat policy's lower rate survives a picture change;
/// - mirror and flip only when they differ from what runs;
/// - the picture only when it changed;
/// - the 3DNR level is never set live: it goes into `cfg` for the next start of the front
///   pipeline. `MI_VPE_SetChannelParam` on the running channel re-initialised the ISP (the
///   SD log's `CUS3A ver` / `Load iq file .../iqfile0.bin` with no restart of ours), dropped
///   the camera's IQ file and stopped the front for 1.6–2.3 s (car test, 20 Dec 2026).
fn plan_tune(cfg: &mut BackendConfig, prev: Option<&CameraTuning>, t: &CameraTuning) -> TunePlan {
    let mut plan = TunePlan::default();
    let set = |r: &mut Rate, e: &EncoderTuning| {
        let old = *r;
        r.bitrate = e.bitrate_bps.max(1_000_000);
        r.rc = e.rc;
        r.gop = e.gop.max(1);
        r.qp = e.qp;
        *r != old
    };
    if prev.is_none_or(|p| p.front != t.front) {
        // Front bit rate and key-frame interval are set in 4K30 terms (README "D18").
        let front = EncoderTuning {
            bitrate_bps: cfg.front.scale_bitrate(t.front.bitrate_bps),
            gop: cfg.front.scale_gop(t.front.gop),
            ..t.front
        };
        plan.front_rate = set(&mut cfg.front.main, &front);
    }
    if prev.is_none_or(|p| p.rear != t.rear) {
        plan.rear_rate = set(&mut cfg.rear.main, &t.rear);
    }
    if (cfg.front.mirror, cfg.front.flip) != (t.front_mirror, t.front_flip) {
        cfg.front.mirror = t.front_mirror;
        cfg.front.flip = t.front_flip;
        plan.front_orientation = true;
    }
    if cfg.rear.mirror != t.rear_mirror {
        cfg.rear.mirror = t.rear_mirror;
        plan.rear_mirror = true;
    }
    cfg.front.nr3d = nr3d_level(t.picture.denoise_temporal);
    plan.picture = prev.is_none_or(|p| p.picture != t.picture);
    plan
}

/// The rear main stream's output, for the burn-in.
fn rear_target(r: &RearConfig) -> rgn::Target {
    rgn::rear_target(pipeline::REAR_DIVP, r.width, r.height, r.mirror)
}

/// The rear decoder's status word, read for [`crate::presence`] (cardv's `vifDetectTask` call).
pub struct AnadecSignal(Arc<Backend>);

impl crate::presence::RearSignal for AnadecSignal {
    fn status(&mut self) -> Option<u32> {
        let b = &self.0;
        let _held = b.rear_lock.lock().expect("rear lock");
        if b.rear_error.lock().expect("rear").is_some() {
            return None;
        }
        let (r, w) = pipeline::anadec(b.api);
        (r == 0).then_some(w[0])
    }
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
        let old = *rate;
        rate.bitrate = bps;
        rate.fps = fps;
        let r = *rate;
        if r == old {
            // Already running: no SetChnAttr (it can make the encoder emit new parameter sets,
            // and new parameter sets start a new clip set).
            return Ok(());
        }
        drop(cfg);
        if !pipeline::is_created(chn) {
            // The camera is down: its next start takes the rate from `cfg`.
            return Ok(());
        }
        let res = pipeline::set_rate(b.api, chn, &r);
        if res.is_err() {
            // What runs is still the old rate: the next request tries again.
            let mut cfg = b.cfg.lock().expect("config");
            match (stream.camera, stream.kind) {
                (Camera::Front, StreamKind::Main) => cfg.front.main = old,
                (Camera::Front, StreamKind::Low) => {
                    if let Some((_, _, r)) = cfg.front.low.as_mut() {
                        *r = old;
                    }
                }
                (Camera::Rear, _) => cfg.rear.main = old,
            }
        }
        res
    }

    fn tune(&mut self, t: &CameraTuning) -> Vec<(String, String)> {
        let b = &self.0;
        *b.tuning.lock().expect("tuning") = Some(*t);
        let prev = *b.applied.lock().expect("applied");
        let (plan, old, new) = {
            let mut cfg = b.cfg.lock().expect("config");
            let old = cfg.clone();
            let plan = plan_tune(&mut cfg, prev.as_ref(), t);
            (plan, old, cfg.clone())
        };
        let rear_up = b.rear_error.lock().expect("rear").is_none();
        let mut failed = Vec::new();
        // A write that failed leaves the old value in `cfg` (what runs), so the next change
        // tries it again.
        let mut revert = |id: &str, r: io::Result<()>, undo: &dyn Fn(&mut BackendConfig)| {
            if let Err(e) = r {
                failed.push((id.to_owned(), e.to_string()));
                undo(&mut b.cfg.lock().expect("config"));
            }
        };
        // A camera that is down has no channel to tune: its next start takes the new values.
        if plan.front_rate && pipeline::is_created(pipeline::chn::FRONT_MAIN) {
            revert(
                "front_bitrate_mbps",
                pipeline::set_rate(b.api, pipeline::chn::FRONT_MAIN, &new.front.main),
                &|c| c.front.main = old.front.main,
            );
        }
        if rear_up && plan.rear_rate && pipeline::is_created(pipeline::chn::REAR_MAIN) {
            revert(
                "rear_bitrate_mbps",
                pipeline::set_rate(b.api, pipeline::chn::REAR_MAIN, &new.rear.main),
                &|c| c.rear.main = old.rear.main,
            );
        }
        if rear_up && plan.rear_mirror {
            let mirrored = pipeline::set_rear_mirror(b.api, t.rear_mirror);
            if let (Some(o), Ok(())) = (&b.osd, &mirrored) {
                // The cards follow the mirror (rgn::Target::mirror).
                o.resume(Camera::Rear, rear_target(&new.rear));
            }
            revert("rear_mirror", mirrored, &|c| {
                c.rear.mirror = old.rear.mirror
            });
        }
        if plan.front_orientation {
            revert(
                "front_mirror",
                pipeline::set_front_orientation(b.api, t.front_mirror, t.front_flip),
                &|c| {
                    c.front.mirror = old.front.mirror;
                    c.front.flip = old.front.flip;
                },
            );
        }
        if plan.picture
            && let Some(p) = b.pristine.lock().expect("pristine").as_ref()
        {
            let b2 = b.clone();
            failed.extend(b.pace.set(
                || isp::apply(b.api, p, &t.picture),
                move || b2.picture_again(),
            ));
        }
        *b.applied.lock().expect("applied") = failed.is_empty().then_some(*t);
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
                b.pace.stop();
                pipeline::stop_front(b.api);
                b.pace.stopped();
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
                let _held = b.rear_lock.lock().expect("rear lock");
                // The rear preview lets go of the rear DIVP before it is destroyed.
                if let Some(d) = &b.display {
                    d.lock().expect("display").suspend_rear();
                }
                pipeline::stop_rear(b.api);
                let r = pipeline::start_rear(b.api, &cfg.rear);
                *b.rear_error.lock().expect("rear") = r.as_ref().err().map(|e| e.to_string());
                if let Some(d) = &b.display {
                    d.lock().expect("display").resume_rear(r.is_ok());
                }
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

    fn overlay_speed(&mut self, speed_mps: Option<f64>) {
        if let Some(o) = &self.0.osd {
            o.post_speed(speed_mps);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use serde_json::json;

    fn patched(v: serde_json::Value) -> CameraTuning {
        let mut s = Settings::default();
        s.patch(v.as_object().unwrap()).unwrap();
        s.tuning()
    }

    /// Item by item, a settings change touches only what changed (car test, 20 Dec 2026:
    /// every change re-sent the rate control of both encoders and the VPE parameters).
    #[test]
    fn tune_touches_only_what_changed() {
        let mut cfg = BackendConfig::default();
        let t0 = Settings::default().tuning();
        // First call: the owner's encoder settings against the bring-up defaults; mirror and
        // flip were set at bring-up from the same settings.
        let p = plan_tune(&mut cfg, None, &t0);
        assert!(!p.front_orientation && !p.rear_mirror, "{p:?}");
        assert!(p.picture);
        assert!(p.rear_rate, "rear 8 → 12 Mbit/s: {p:?}");
        assert_eq!(cfg.rear.main.bitrate, 12_000_000);
        // The same again: nothing.
        assert_eq!(plan_tune(&mut cfg, Some(&t0), &t0), TunePlan::default());
        // A picture setting: the ISP only.
        let t1 = patched(json!({"contrast": 60, "ev_comp": 1, "ae_max_shutter_us": 20_000}));
        assert_eq!(
            plan_tune(&mut cfg, Some(&t0), &t1),
            TunePlan {
                picture: true,
                ..TunePlan::default()
            }
        );
        // The noise filter: nothing live, the level waits for the next start.
        let t2 = patched(json!({"denoise_temporal": 70}));
        let p = plan_tune(&mut cfg, Some(&t1), &t2);
        assert!(!p.front_rate && !p.rear_rate && !p.front_orientation && !p.rear_mirror);
        assert_eq!(cfg.front.nr3d, 3);
        // An encoder setting: that encoder only.
        let t3 = patched(json!({"front_bitrate_mbps": 60}));
        let p = plan_tune(&mut cfg, Some(&t0), &t3);
        assert_eq!(
            (p.front_rate, p.rear_rate, p.picture),
            (true, false, false),
            "{p:?}"
        );
        assert_eq!(cfg.front.main.bitrate, 60_000_000);
        // Mirror: the sensor only.
        let t4 = patched(json!({"front_mirror": true}));
        let p = plan_tune(&mut cfg, Some(&t0), &t4);
        assert!(p.front_orientation && !p.front_rate && !p.picture, "{p:?}");
    }

    /// Started from the settings, the engine's first tune changes no encoder.
    #[test]
    fn a_tuned_start_leaves_the_first_tune_to_the_picture() {
        let mut cfg = BackendConfig::default();
        let t = patched(json!({"rear_bitrate_mbps": 10, "front_gop": 60}));
        start_tuned(&mut cfg, &t);
        assert_eq!(cfg.rear.main.bitrate, 10_000_000);
        assert_eq!(
            plan_tune(&mut cfg, None, &t),
            TunePlan {
                picture: true,
                ..TunePlan::default()
            }
        );
    }

    /// The heat policy's lower rate is not undone by a picture change.
    #[test]
    fn a_picture_change_keeps_the_heat_rate() {
        let mut cfg = BackendConfig::default();
        let t0 = Settings::default().tuning();
        plan_tune(&mut cfg, None, &t0);
        cfg.front.main.bitrate = 30_000_000; // heat step 2 (set_rate)
        let t1 = patched(json!({"sharpness": 35}));
        let p = plan_tune(&mut cfg, Some(&t0), &t1);
        assert!(!p.front_rate);
        assert_eq!(cfg.front.main.bitrate, 30_000_000);
    }

    #[test]
    fn nr3d_levels() {
        use super::nr3d_level;
        assert_eq!(nr3d_level(0), 0);
        assert_eq!(nr3d_level(50), 1);
        assert_eq!(nr3d_level(70), 3);
        assert_eq!(nr3d_level(100), 7);
    }
}
