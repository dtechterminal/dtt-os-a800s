//! API v1 (docs/API.md, the normative contract), on top of `dtt-core`. camweb does no
//! signing, pairing cryptography, event sequencing, clip-name or GPS parsing of its own: it
//! maps HTTP onto `dtt_core::{auth, pairing, events, media, incident}`.
//!
//! Request pipeline ([`dispatch`]): `Host`/`Origin`/`X-Camweb` checks (in `server`), route
//! lookup, the pairing-window gate (503 `pairing_mode`), body read (≤ 64 KiB, hashed),
//! authentication (HMAC through `dtt_core::auth::Verifier`, or the browser session cookie),
//! then the handler. Every response gets `Dtt-Time` and `Dtt-Epoch`.
//!
//! Phase 1 (stock `cardv`) reports only what it can do in `hello.features`; endpoints of
//! absent features answer 501 `not_supported`. Mock mode simulates `recorderd`, `netd`
//! and the updater so clients can be developed against every feature ([`mockrec`]).

pub mod auth;
pub mod control;
pub mod diagnostics;
pub mod events;
pub mod files;
pub mod http;
pub mod language;
pub mod listing;
pub mod mains;
pub mod mockrec;
pub mod nav;
pub mod pairing;
pub mod performance;
pub mod recorder;
pub mod screen;
pub mod speedcams;
pub mod startpic;
pub mod store;
pub mod update;
pub mod updater;
pub mod voice;
pub mod watermark;
pub mod ws;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dtt_core::auth::{AuthError, KeyLookup, Verifier, header as dtt_header};
use dtt_core::encoding::random_id;
use dtt_core::events::{DeviceSection, EventKind, Status};
use dtt_core::pairing::{PairingServer, WindowState};
use dtt_core::time::format_rfc3339;
use hyper::body::Incoming;
use hyper::header::{self, HeaderName};
use hyper::{Method, Request};
use serde_json::{Value, json};
use tokio::sync::watch;
use zeroize::Zeroizing;

use self::http::{ApiError, HResult, put};
use self::store::{ClientRec, Identity, Prefs, Store};
use crate::device::Device;
use crate::hotspot::{HotspotFlags, HotspotInfo, HotspotSource, NetdHotspot, StaticHotspot};
use crate::httputil::{Query, Resp};
use crate::live::LiveManager;
use crate::logx::log;
use crate::router::{Handler, Match, Req, Router};
use crate::server::App;
use crate::state::AppState;

pub const API_REVISION: &str = "1.1";
pub const PRODUCT: &str = "dtt-os-a800s";
pub const MODEL: &str = "A800S";
/// JSON request bodies (API.md §2.1).
pub const MAX_JSON_BODY: usize = 64 * 1024;
/// Browser sessions per camera (CONTRACTS "Client limits").
pub const MAX_BROWSER_SESSIONS: usize = 8;
/// `Max-Age` of the session cookie.
pub const SESSION_LIFETIME_S: i64 = 30 * 86_400;
/// Default hotspot address (CONTRACTS "Camera address").
pub const HOTSPOT_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);
/// mDNS name on home Wi-Fi.
pub const MDNS_HOST: &str = "dashcam.local";

/// Features Phase 1 (stock `cardv`, no `recorderd`, `netd` or updater yet) can provide.
pub const FEATURES_PHASE1: &[&str] = &[
    "events",
    "live",
    "files",
    "gps",
    "settings",
    "actions",
    "time",
    "clients",
    "speedcams",
    "diagnostics",
    "start_picture",
    "screen_language",
    "nav",
];
/// Every v1 feature (mock mode simulates the ones Phase 1 lacks).
pub const FEATURES_ALL: &[&str] = &[
    "events",
    "still",
    "live",
    "files",
    "gps",
    "thumbs",
    "clip_index",
    "moments",
    "not_event",
    "incident",
    "settings",
    "actions",
    "time",
    "network",
    "clients",
    "update",
    "voice",
    "performance",
    "telemetry",
    "speedcams",
    "diagnostics",
    "start_picture",
    "screen_language",
    "nav",
];

/// How v1 is set up for this process.
#[derive(Debug, Clone)]
pub struct V1Config {
    pub mock: bool,
    /// `hello.features`.
    pub features: Vec<&'static str>,
    /// Address of the hotspot interface: requests to it are "on the hotspot".
    pub hotspot_ip: IpAddr,
    /// Persistent data directory (`/data`).
    pub data_dir: PathBuf,
    /// Display state for `shell` (see [`pairing`]); `None` disables the file.
    pub display_file: Option<PathBuf>,
    /// Staging directory for update packages (`None`: on the SD card).
    pub update_dir: Option<PathBuf>,
    /// `dtt-updater serve` (`None`: no updater; mock mode simulates one). See [`update`].
    pub updater: Option<updater::UpdaterCfg>,
    /// The firmware's built-in voice pack (`/customer/.dtt/voice/en.dttvoice` on the camera;
    /// `None`: there is none, as in mock mode). See [`voice`].
    pub voice_builtin: Option<PathBuf>,
    /// Hotspot details given on the command line (see [`crate::hotspot`]).
    pub hotspot: HotspotFlags,
    /// Where the hotspot details come from (`None`: [`StaticHotspot`] from `hotspot`, the
    /// stock configuration or the mock). `netd` plugs in here.
    pub hotspot_source: Option<Arc<dyn HotspotSource>>,
    /// netd's socket (`None`: do not ask netd; always `None` in mock mode). Used only when
    /// `hotspot_source` is `None`.
    pub netd_socket: Option<PathBuf>,
    /// perfd (`None`: no Performance mode and no telemetry; see [`performance`]).
    pub perfd: Option<performance::PerfdCfg>,
    /// recorderd's socket when it is the recorder (`None`: cardv; see [`recorder`]).
    pub recorderd: Option<PathBuf>,
    /// The speed-camera directory ([`speedcams`]; `/data/speedcams` on the camera).
    pub speedcams_dir: PathBuf,
    /// Locked while a clip is sent: powerd keeps the clock up meanwhile (`powerd::clock`).
    pub download_lock: Option<PathBuf>,
    /// The camera screen's settings ([`screen`]): the shell's socket on the camera, in memory
    /// in mock mode.
    pub screen: screen::Link,
    /// Where `GET /api/v1/diagnostics` finds the logs and the rest ([`diagnostics`]).
    pub diag: diagnostics::DiagCfg,
    /// The route file and the GPS mux of the maps ([`nav`]).
    pub nav: nav::Cfg,
}

impl V1Config {
    pub fn new(mock: bool, data_dir: PathBuf) -> V1Config {
        V1Config {
            mock,
            features: if mock {
                FEATURES_ALL.to_vec()
            } else {
                FEATURES_PHASE1.to_vec()
            },
            hotspot_ip: IpAddr::V4(HOTSPOT_IP),
            display_file: None,
            update_dir: None,
            updater: None,
            voice_builtin: None,
            hotspot: HotspotFlags::default(),
            hotspot_source: None,
            netd_socket: None,
            perfd: None,
            recorderd: None,
            speedcams_dir: data_dir.join("speedcams"),
            download_lock: None,
            diag: if mock {
                diagnostics::DiagCfg::under(&data_dir)
            } else {
                diagnostics::DiagCfg::camera()
            },
            nav: if mock {
                nav::Cfg::under(&data_dir)
            } else {
                nav::Cfg::camera()
            },
            screen: if mock {
                screen::Link::Memory
            } else {
                screen::Link::Off
            },
            data_dir,
        }
        .without_performance()
    }

    fn without_performance(mut self) -> V1Config {
        self.features.retain(|f| !performance::FEATURES.contains(f));
        self
    }

    /// recorderd is the recorder (adds the features it serves, [`recorder::FEATURES`]).
    pub fn enable_recorderd(&mut self, socket: PathBuf) {
        self.recorderd = Some(socket);
        let mut want = self.features.clone();
        want.extend(recorder::FEATURES);
        self.features = FEATURES_ALL
            .iter()
            .copied()
            .filter(|f| want.contains(f))
            .collect();
    }

    /// Updates go to `dtt-updater serve` (adds the `update` feature; API.md §11).
    pub fn enable_updater(&mut self, cfg: updater::UpdaterCfg) {
        self.updater = Some(cfg);
        let mut want = self.features.clone();
        want.push("update");
        self.features = FEATURES_ALL
            .iter()
            .copied()
            .filter(|f| want.contains(f))
            .collect();
    }

    /// Serves Performance mode and telemetry from `perfd` (adds both features). A perfd
    /// started on demand ([`performance::PerfdCfg::supervisor`]) writes no telemetry sidecars,
    /// so only `performance` is added then.
    pub fn enable_performance(&mut self, perfd: performance::PerfdCfg) {
        let on_demand = perfd.supervisor.is_some();
        self.perfd = Some(perfd);
        let mut want = self.features.clone();
        want.extend(
            performance::FEATURES
                .iter()
                .filter(|f| !on_demand || **f == "performance"),
        );
        self.features = FEATURES_ALL
            .iter()
            .copied()
            .filter(|f| want.contains(f))
            .collect();
    }
}

/// The connection a request arrived on.
#[derive(Debug, Clone, Copy)]
pub struct ConnInfo {
    pub local: SocketAddr,
    pub peer: SocketAddr,
}

/// Who made a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Auth {
    pub kid: String,
    /// Authenticated by the session cookie (a browser) rather than an HMAC signature.
    pub cookie: bool,
}

/// Per-request context handed to handlers (`Req::ctx` or the request extensions).
#[derive(Debug, Clone, Default)]
pub struct Ctx {
    pub auth: Option<Auth>,
    pub on_hotspot: bool,
    pub conn: Option<ConnInfo>,
    /// Set for HMAC requests whose body is streamed: call `check_body` before committing.
    pub verified: Option<dtt_core::auth::Verified>,
    pub origin_present: bool,
}

impl Ctx {
    pub fn kid(&self) -> &str {
        self.auth.as_ref().map(|a| a.kid.as_str()).unwrap_or("")
    }
}

/// The verifier's key table: active phone keys, plus the one issued but unconfirmed key
/// while `pair/confirm` is being checked.
#[derive(Default)]
pub struct Keys {
    active: HashMap<String, Zeroizing<[u8; 32]>>,
    pending: Option<(String, Zeroizing<[u8; 32]>)>,
}

impl KeyLookup for Keys {
    fn api_key(&self, key_id: &str) -> Option<Zeroizing<[u8; 32]>> {
        if let Some((k, v)) = &self.pending
            && k == key_id
        {
            return Some(v.clone());
        }
        self.active.get(key_id).cloned()
    }
}

/// The browser sign-in window (API.md §4.6): a separate 6-digit code, valid 2:00,
/// single-use, at most 5 failures and 1 attempt per second.
pub struct LoginWindow {
    pub code: Zeroizing<String>,
    pub expires: Instant,
    pub failures: u8,
    pub last_attempt: Option<Instant>,
}

/// Mutable v1 state, behind one lock. Never held across `.await` or slow I/O: files are
/// serialised under the lock and written after it is released.
pub struct Inner {
    pub identity: Identity,
    pub verifier: Verifier<Keys>,
    pub pairing: PairingServer,
    /// Back-off for sources that keep sending bad signatures (API.md §4, S5).
    pub limiter: auth::SourceLimiter,
    pub login: Option<LoginWindow>,
    pub clients: Vec<ClientRec>,
    pub prefs: Prefs,
    pub hub: events::Hub,
    pub update: update::UpdateState,
    pub mock: mockrec::MockState,
    /// `wall − monotonic` at the last epoch decision (clock-step watch).
    clock_base: Option<f64>,
    /// Ask recorderd whether GPS set the clock now (at start and after a clock jump; besides
    /// that the sampler asks every 30 s until the clock has a source).
    pub clock_check: bool,
    /// recorderd's count of GPS clock sets already taken as `time_source: gps`.
    gps_sets_seen: u64,
    /// powerd's heat step as recorderd last reported it (0 in cardv boots, where nothing
    /// tells camweb).
    pub heat_step: u8,
    clients_gen: u64,
    prefs_gen: u64,
    last_seen_dirty: bool,
    display_last: String,
}

/// API v1 state of one camweb process.
pub struct V1 {
    pub cfg: V1Config,
    pub dev: Arc<dyn Device>,
    pub live: Arc<LiveManager>,
    /// Hotspot SSID, BSSID, passphrase and security (the mock's passphrase is in the prefs, see
    /// [`control::hotspot`]).
    pub hotspot: Arc<dyn HotspotSource>,
    pub store: Store,
    /// The active and built-in voice packs (§10.6).
    pub voice: voice::Voice,
    /// recorderd, when it is the recorder ([`recorder`]).
    pub rec: Option<recorder::Recorder>,
    /// The speed-camera list, its voice pack and settings (§18).
    pub speedcams: speedcams::Speedcams,
    /// The camera screen's settings, owned by the shell ([`screen`]).
    pub screen: screen::Screen,
    /// Map packs and the route (§20).
    pub nav: nav::Nav,
    inner: Mutex<Inner>,
    cancels: Mutex<HashMap<String, watch::Sender<bool>>>,
    /// Downloads being sent (API.md §8.4: at most 2).
    pub downloads: AtomicUsize,
    /// One of them ended.
    pub slot_freed: tokio::sync::Notify,
    /// Downloads paused now because the SD card is slow.
    pub paused: AtomicUsize,
    /// Held while a clip's fragments are looked up (§8.8): one clip at a time.
    pub index_walk: Arc<tokio::sync::Mutex<()>>,
    /// recorderd's last status said that it does not record ([`V1::open_file_age`]).
    pub(crate) rec_stopped: AtomicBool,
    /// Simulated recorder SD write latency (mock). recorderd's own word for a slow card is in
    /// `lengths` ([`crate::lengths::Lengths::slow`]).
    pub sd_latency_ms: AtomicU64,
    /// When the status sampler last ran, and the readers' way to ask for a round.
    pub sampling: events::Sampling,
    /// The clip lengths known so far, for the listing (§8.2).
    pub lengths: Arc<crate::lengths::Lengths>,
    /// The link to perfd ([`performance`]).
    pub perf_link: performance::Link,
    /// Treat loopback connections as hotspot connections (tests turn this off).
    pub loopback_is_hotspot: AtomicBool,
    /// [`auth::BODY_WAIT`] in milliseconds (tests shorten it).
    pub body_wait_ms: AtomicU64,
    pub started: Instant,
    pub boot_id: String,
    fw_version: String,
    save_lock: Mutex<HashMap<&'static str, u64>>,
    /// Held from reading the display state to renaming the display file into place, so the
    /// file always ends up with the latest state ([`V1::refresh_display`]).
    display_write: Mutex<()>,
}

/// SD write latency above which downloads pause (API.md §8.4).
pub const SD_LATENCY_LIMIT_MS: u64 = 200;

/// The zone file's name in camweb's data directory (`/data/camweb/utc_offset_s`,
/// [`dtt_core::clock::ZONE_FILE`]).
pub const ZONE_FILE_NAME: &str = "utc_offset_s";

fn read_boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(random_id)
}

impl V1 {
    /// Opens the data directory and loads (or creates) the identity, clients and prefs.
    pub fn new(cfg: V1Config, dev: Arc<dyn Device>, live: Arc<LiveManager>) -> Result<V1, String> {
        let store = Store::open(&cfg.data_dir)
            .map_err(|e| format!("data dir {}: {e}", cfg.data_dir.display()))?;
        let identity = store::load_identity(&store).map_err(|e| format!("identity: {e}"))?;
        let clients = store::load_clients(&store).map_err(|e| format!("clients: {e}"))?;
        let mut prefs = store::load_prefs(&store).map_err(|e| format!("prefs: {e}"))?;
        // The zone file is the offset everything else reads (CONTRACTS "Camera clock"): it wins
        // over camweb's copy; a camera updated from an image without it gets it from the prefs.
        let zone_file = cfg.data_dir.join(ZONE_FILE_NAME);
        match dtt_core::clock::read_offset(&zone_file) {
            Some(off) => prefs.utc_offset_s = off,
            None if prefs.utc_offset_s != 0 => {
                if let Err(e) = dtt_core::clock::write_offset(&zone_file, prefs.utc_offset_s) {
                    log(&format!("zone file {}: {e}", zone_file.display()));
                }
            }
            None => {}
        }
        if cfg.mock && prefs.hotspot_passphrase.is_none() {
            prefs.hotspot_passphrase = Some(control::new_passphrase());
        }
        let history = store::load_history(&store).map_err(|e| format!("history: {e}"))?;
        let mut keys = Keys::default();
        for c in &clients {
            if let Some(k) = c.api_key() {
                keys.active.insert(c.kid.clone(), Zeroizing::new(k));
            }
        }
        let pairing = PairingServer::new(identity.camera_id.clone());
        let fw_version = dev.fw_version();
        let hotspot: Arc<dyn HotspotSource> = match &cfg.hotspot_source {
            Some(h) => h.clone(),
            None => {
                let fixed = StaticHotspot::resolve(
                    &cfg.hotspot,
                    dev.as_ref(),
                    cfg.mock,
                    &identity.camera_id,
                )?;
                match (&cfg.netd_socket, cfg.mock) {
                    (Some(sock), false) => {
                        Arc::new(NetdHotspot::start(sock.clone(), cfg.hotspot.clone(), fixed))
                    }
                    _ => Arc::new(fixed),
                }
            }
        };
        let voice = voice::Voice::new(&cfg.data_dir, cfg.voice_builtin.clone());
        let rec = cfg.recorderd.clone().map(recorder::Recorder::new);
        let v1 = V1 {
            boot_id: read_boot_id(),
            voice,
            rec,
            speedcams: speedcams::Speedcams::new(cfg.speedcams_dir.clone()),
            screen: screen::Screen::new(cfg.screen.clone(), cfg.data_dir.clone()),
            nav: nav::Nav::default(),
            inner: Mutex::new(Inner {
                verifier: Verifier::new(keys, random_id()),
                pairing,
                limiter: auth::SourceLimiter::default(),
                identity,
                login: None,
                clients,
                prefs,
                hub: events::Hub::new(history),
                update: update::UpdateState::new(cfg.updater.is_some()),
                mock: mockrec::MockState::default(),
                clock_base: None,
                clock_check: true,
                gps_sets_seen: 0,
                heat_step: 0,
                clients_gen: 0,
                prefs_gen: 0,
                last_seen_dirty: false,
                display_last: String::new(),
            }),
            cfg,
            dev,
            live,
            hotspot,
            store,
            cancels: Mutex::new(HashMap::new()),
            downloads: AtomicUsize::new(0),
            slot_freed: tokio::sync::Notify::new(),
            paused: AtomicUsize::new(0),
            index_walk: Arc::default(),
            rec_stopped: AtomicBool::new(false),
            sd_latency_ms: AtomicU64::new(0),
            sampling: events::Sampling::default(),
            lengths: Arc::default(),
            perf_link: performance::Link::default(),
            loopback_is_hotspot: AtomicBool::new(true),
            body_wait_ms: AtomicU64::new(auth::BODY_WAIT.as_millis() as u64),
            started: Instant::now(),
            fw_version,
            save_lock: Mutex::new(HashMap::new()),
            display_write: Mutex::new(()),
        };
        {
            let mut g = v1.lock();
            g.clock_base = Some(v1.wall_minus_mono());
            let dev = v1.device_section(&g);
            let t = v1.now_str(&g);
            g.hub.set_sections(
                Status {
                    device: Some(dev),
                    ..Status::default()
                },
                &t,
                false,
            );
        }
        Ok(v1)
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A file written to less than this ago may still be open in the recorder; zero when
    /// nothing records (API.md §8.2).
    ///
    /// The stock recorder says at once whether it records. recorderd's word is up to a few
    /// seconds old (the sampler), and counts as "recording" while it does not answer.
    pub fn open_file_age(&self) -> Duration {
        let recording = match self.rec {
            None => self.dev.recording().0,
            Some(_) if self.rec_stopped.load(Ordering::Relaxed) => return files::JUST_STOPPED,
            Some(_) => true,
        };
        if recording {
            files::IN_USE_WINDOW
        } else {
            Duration::ZERO
        }
    }

    pub fn has(&self, feature: &str) -> bool {
        self.cfg.features.contains(&feature)
    }

    /// 501 `not_supported` unless the feature is present.
    pub fn need(&self, feature: &str) -> Result<(), ApiError> {
        if self.has(feature) {
            Ok(())
        } else {
            Err(http::not_supported(feature))
        }
    }

    // ------------------------------------------------------------------ clock

    /// The system clock as the camera sees it (mock mode can shift it), in seconds.
    fn sys_now_f64(&self) -> f64 {
        let t = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs_f64(),
            Err(e) => -e.duration().as_secs_f64(),
        };
        t + self.dev.clock_shift_s() as f64
    }

    fn wall_minus_mono(&self) -> f64 {
        self.sys_now_f64() - self.started.elapsed().as_secs_f64()
    }

    /// Camera time (UTC Unix seconds): the system clock holds UTC (CONTRACTS "Camera clock").
    pub fn camera_now_in(&self, _g: &Inner) -> i64 {
        self.sys_now_f64().floor() as i64
    }

    pub fn camera_now(&self) -> i64 {
        let g = self.lock();
        self.camera_now_in(&g)
    }

    /// Converts a system-clock instant (a file mtime) to camera UTC time.
    pub fn sys_to_utc(&self, sys_secs: i64) -> i64 {
        sys_secs + self.dev.clock_shift_s()
    }

    /// The zone file (CONTRACTS "Camera clock"): camweb's data directory, `utc_offset_s`.
    pub fn zone_file(&self) -> PathBuf {
        self.cfg.data_dir.join(ZONE_FILE_NAME)
    }

    /// Sets the time-zone offset: camweb's prefs and the zone file the shell, recorderd and
    /// cardv's start read (written at once and synced: a power cut keeps it). The caller holds
    /// the lock and saves the prefs.
    pub fn set_zone(&self, g: &mut Inner, offset_s: i64) {
        g.prefs.utc_offset_s = offset_s;
        if let Err(e) = dtt_core::clock::write_offset(&self.zone_file(), offset_s) {
            log(&format!("zone file {}: {e}", self.zone_file().display()));
        }
    }

    /// recorderd stepped the clock from GPS since camweb last asked (`clock` op, counted per
    /// run): the clock is GPS-disciplined in this boot (API.md §10.3). So it is when a fix
    /// agrees with the clock as the RTC gave it, but only while nothing has set it in this
    /// boot: a phone's setting is not relabelled.
    pub fn learn_gps_clock(&self) {
        let Some(r) = &self.rec else { return };
        let Some((sets, agrees)) = recorder::gps_clock(r) else {
            // Not reachable now: ask again at the next sample.
            self.lock().clock_check = true;
            return;
        };
        let snap = {
            let mut g = self.lock();
            let stepped = sets > g.gps_sets_seen;
            if !stepped && !(agrees && !self.time_valid(&g)) {
                return;
            }
            g.gps_sets_seen = sets;
            g.prefs.time_source = Some("gps".into());
            g.prefs.time_boot_id = Some(self.boot_id.clone());
            log(if stepped {
                "the clock was set from GPS"
            } else {
                "the clock agrees with GPS"
            });
            let dev = self.device_section(&g);
            let t = self.now_str(&g);
            g.hub.set_sections(
                Status {
                    device: Some(dev),
                    ..Status::default()
                },
                &t,
                true,
            );
            self.prefs_snapshot(&mut g)
        };
        self.save(store::PREFS_FILE, snap);
    }

    pub fn now_str(&self, g: &Inner) -> String {
        format_rfc3339(self.camera_now_in(g))
    }

    pub fn time_valid(&self, g: &Inner) -> bool {
        g.prefs.time_source.is_some() && g.prefs.time_boot_id.as_deref() == Some(&self.boot_id)
    }

    /// `Dtt-Time` and `Dtt-Epoch` for a response.
    pub fn time_and_epoch(&self) -> (i64, String) {
        let g = self.lock();
        (self.camera_now_in(&g), g.verifier.epoch().to_owned())
    }

    /// Picks a new epoch (API.md §4.3) and announces it. The caller holds the lock.
    pub fn rotate_epoch(&self, g: &mut Inner, reason: &str) {
        let epoch = random_id();
        g.verifier.set_epoch(epoch.clone());
        g.clock_base = Some(self.wall_minus_mono());
        let t = self.now_str(g);
        g.hub.push_event(
            EventKind::EpochChanged {
                epoch,
                reason: reason.to_owned(),
            },
            &t,
        );
        let dev = self.device_section(g);
        g.hub.set_sections(
            Status {
                device: Some(dev),
                ..Status::default()
            },
            &t,
            true,
        );
    }

    /// The clock-step watch: a new epoch when wall-minus-monotonic moves by more than 2 s.
    pub fn check_clock(&self) {
        let mut g = self.lock();
        let now = self.wall_minus_mono();
        match g.clock_base {
            Some(base) if (now - base).abs() > 2.0 => {
                log(&format!("clock stepped by {:.1} s: new epoch", now - base));
                self.rotate_epoch(&mut g, "clock_jump");
                // GPS (recorderd) may have set it: the sampler asks.
                g.clock_check = true;
            }
            None => g.clock_base = Some(now),
            _ => {}
        }
    }

    pub fn uptime_s(&self) -> u64 {
        std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .map(|f| f as u64)
            .unwrap_or_else(|| self.started.elapsed().as_secs())
    }

    pub fn device_section(&self, g: &Inner) -> DeviceSection {
        DeviceSection {
            camera_id: Some(g.identity.camera_id.clone()),
            model: Some(MODEL.into()),
            os_version: Some(
                g.prefs
                    .os_version
                    .clone()
                    .unwrap_or_else(|| self.os_version()),
            ),
            api_revision: Some(API_REVISION.into()),
            uptime_s: Some(self.uptime_s()),
            time: Some(self.now_str(g)),
            time_valid: Some(self.time_valid(g)),
            time_source: Some(
                if self.time_valid(g) {
                    g.prefs.time_source.clone()
                } else {
                    None
                }
                .unwrap_or_else(|| "unset".into()),
            ),
            utc_offset_s: Some(g.prefs.utc_offset_s),
            // `""` until a phone gives one: the app tells it from an older camera (no field).
            country: Some(g.prefs.country.clone().unwrap_or_default()),
            epoch: Some(g.verifier.epoch().to_owned()),
        }
    }

    /// The OS version shown in `status.device`: camweb's version plus the stock firmware.
    pub fn os_version(&self) -> String {
        let v = format!("camweb {}", env!("CARGO_PKG_VERSION"));
        if self.fw_version.is_empty() {
            v
        } else {
            format!("{v} (recorder {})", self.fw_version)
        }
    }

    // ---------------------------------------------------------------- network

    /// True when the request arrived on the hotspot interface: it is addressed to the camera's
    /// hotspot address and comes from the hotspot's own network. The address alone is not
    /// enough, because Linux takes a packet for any of its addresses on any interface: a device
    /// on the home network can route the hotspot's address through the camera's. One that
    /// claims a hotspot address instead gets no answers, they leave through the hotspot.
    pub fn on_hotspot(&self, conn: Option<&ConnInfo>) -> bool {
        let Some(c) = conn else { return false };
        let ip = canonical_ip(c.local.ip());
        (ip == self.cfg.hotspot_ip && same_24(ip, canonical_ip(c.peer.ip())))
            || (ip.is_loopback() && self.loopback_is_hotspot.load(Ordering::Relaxed))
    }

    /// How long a request body may stand still ([`auth::BODY_WAIT`]).
    pub fn body_wait(&self) -> Duration {
        Duration::from_millis(self.body_wait_ms.load(Ordering::Relaxed))
    }

    // ------------------------------------------------------------- revocation

    /// A receiver that becomes `true` when `kid` is revoked.
    pub fn cancel_rx(&self, kid: &str) -> watch::Receiver<bool> {
        let mut m = self.cancels.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(kid.to_owned())
            .or_insert_with(|| watch::channel(false).0)
            .subscribe()
    }

    /// Ends the event socket (4002), live streams and downloads of `kid`.
    pub fn cancel_kid(&self, g: &mut Inner, kid: &str) {
        if let Some(tx) = self
            .cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(kid)
        {
            let _ = tx.send(true);
        }
        g.hub.close_kid(kid, dtt_core::events::close_code::REVOKED);
    }

    // ------------------------------------------------------------ persistence

    /// Serialises the client table now; write it with [`V1::save`] after unlocking.
    pub fn clients_snapshot(&self, g: &mut Inner) -> (u64, Vec<u8>) {
        g.clients_gen += 1;
        g.last_seen_dirty = false;
        (g.clients_gen, store::clients_bytes(&g.clients))
    }

    pub fn prefs_snapshot(&self, g: &mut Inner) -> (u64, Vec<u8>) {
        g.prefs_gen += 1;
        (g.prefs_gen, store::prefs_bytes(&g.prefs))
    }

    /// Writes a snapshot unless a newer one was already written. A client table that could not
    /// be written is tried again by [`V1::flush_last_seen`]: a revoked key must not come back
    /// with the next start. Returns whether the file holds this snapshot or a newer one.
    pub fn save(&self, name: &'static str, snap: (u64, Vec<u8>)) -> bool {
        let mut written = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let last = written.get(name).copied().unwrap_or(0);
        if snap.0 <= last {
            return true;
        }
        let bytes = Zeroizing::new(snap.1);
        match self.store.write_bytes(name, &bytes) {
            Ok(()) => {
                written.insert(name, snap.0);
                true
            }
            Err(e) => {
                log(&format!("save {name}: {e}"));
                if name == store::CLIENTS_FILE {
                    self.lock().last_seen_dirty = true;
                }
                false
            }
        }
    }

    /// Writes the client table as it is now; returns whether that worked.
    pub fn save_clients(&self) -> bool {
        let snap = self.clients_snapshot(&mut self.lock());
        self.save(store::CLIENTS_FILE, snap)
    }

    pub fn save_prefs(&self) {
        let snap = self.prefs_snapshot(&mut self.lock());
        self.save(store::PREFS_FILE, snap);
    }

    /// Persists the client table when a `last_seen_at` changed or an earlier write failed
    /// (called rarely, to spare the flash). Returns false when that write failed.
    pub fn flush_last_seen(&self) -> bool {
        let snap = {
            let mut g = self.lock();
            if !g.last_seen_dirty {
                return true;
            }
            self.clients_snapshot(&mut g)
        };
        self.save(store::CLIENTS_FILE, snap)
    }

    pub fn touch(&self, g: &mut Inner, kid: &str) {
        let now = self.camera_now_in(g);
        if let Some(c) = g.clients.iter_mut().find(|c| c.kid == kid)
            && now - c.last_seen_at >= 60
        {
            c.last_seen_at = now;
            g.last_seen_dirty = true;
        }
    }

    // ----------------------------------------------------------------- events

    /// Publishes an event; stored kinds also go to the history file.
    pub fn emit(&self, kind: EventKind) {
        let line = {
            let mut g = self.lock();
            let t = self.now_str(&g);
            g.hub.push_event(kind, &t)
        };
        if let Some(v) = line {
            self.append_history(&v);
        }
    }

    /// Like [`V1::emit`] with the lock held; returns the history line to append after
    /// unlocking.
    pub fn emit_locked(&self, g: &mut Inner, kind: EventKind) -> Option<Value> {
        let t = self.now_str(g);
        g.hub.push_event(kind, &t)
    }

    pub fn append_history(&self, v: &Value) {
        let _w = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = self.store.append_line(store::HISTORY_FILE, &v.to_string()) {
            log(&format!("history: {e}"));
            return;
        }
        if store::history_lines(&self.store) > 2 * store::HISTORY_MAX {
            let items = self.lock().hub.history.clone();
            if let Err(e) = store::rewrite_history(&self.store, &items) {
                log(&format!("history compaction: {e}"));
            }
        }
    }

    /// Replaces the given state sections (only changes are pushed).
    pub fn set_status(&self, changed: Status) {
        let mut g = self.lock();
        let t = self.now_str(&g);
        g.hub.set_sections(changed, &t, true);
    }

    /// The full state (`GET /api/v1/status` and snapshots).
    pub fn full_status(&self) -> Status {
        let g = self.lock();
        self.full_status_in(&g)
    }

    pub fn full_status_in(&self, g: &Inner) -> Status {
        let mut s = g.hub.status.clone();
        s.device = Some(self.device_section(g));
        s
    }

    // ---------------------------------------------------------------- windows

    /// Pairing and sign-in state for `shell` (the display file and `ctl status`).
    ///
    /// `pairing`: `{"state": "closed"}`; while open `{"state": "open", "qr", "code",
    /// "code_expires_in_s", "attempts_left", "ssid_suffix", "passphrase"}` (`qr_error` instead
    /// of `qr` when the hotspot details are incomplete; `passphrase` for the typed fallback); while a phone waits for the button `{"state":
    /// "open", "ssid_suffix", "approval": {"state": "pending"|"approved", "client_name",
    /// "check_code", "expires_in_s"}}`; after a confirm, denial or timeout `{"state":
    /// "closing", "closes_in_s", "approval": {…, "state": "approved"|"denied"|"timeout"}}`.
    pub fn display_state(&self, g: &mut Inner) -> Value {
        let now = Instant::now();
        let suffix = dtt_core::pairing_qr::ssid_suffix(&self.hotspot_info(g).ssid);
        let approval = g.pairing.approval(now).map(|a| {
            json!({"state": a.state.as_str(), "client_name": a.client_name,
                   "check_code": a.check_code, "expires_in_s": a.expires_in_s})
        });
        let mut pairing = match g.pairing.state(now) {
            WindowState::Closed => json!({"state": "closed"}),
            WindowState::Open {
                code,
                code_expires_in_s,
                attempts_left,
            } => {
                let mut v = json!({"state": "open", "code": code,
                    "code_expires_in_s": code_expires_in_s, "attempts_left": attempts_left,
                    "ssid_suffix": suffix,
                    "passphrase": self.hotspot_info(g).passphrase});
                match pairing::qr_payload(self, g, now) {
                    Ok(Some(qr)) => v["qr"] = qr.into(),
                    Ok(None) => {}
                    Err(e) => v["qr_error"] = e.into(),
                }
                v
            }
            WindowState::Approval(_) => json!({"state": "open", "ssid_suffix": suffix}),
            WindowState::Closing { in_s } => json!({"state": "closing", "closes_in_s": in_s}),
        };
        if let Some(a) = approval {
            pairing["approval"] = a;
        }
        let login = match pairing::login_state(g, now) {
            Some((code, exp, left)) => json!({"state": "open", "code": code,
                "code_expires_in_s": exp, "attempts_left": left}),
            None => json!({"state": "closed"}),
        };
        json!({"pairing": pairing, "web_login": login,
               "ssid": self.hotspot_info(g).ssid,
               "uptime_ms": crate::sys::mono_ms()})
    }

    /// Rewrites the display file when the windows changed (and every second while one is
    /// open, so its countdown stays current). Also pushes `wifi.mode`.
    pub fn refresh_display(&self) {
        let Some(path) = &self.cfg.display_file else {
            return;
        };
        // Writers take the state and write the file in the same order: otherwise the
        // every-second tick could read the state just before a change, lose the race to the
        // change's own write, and rename its older file over the new one.
        let _w = self.display_write.lock().unwrap_or_else(|e| e.into_inner());
        let text = {
            let mut g = self.lock();
            let v = self.display_state(&mut g);
            let open = v["pairing"]["state"] != "closed" || v["web_login"]["state"] != "closed";
            let summary = format!("{}{}", v["pairing"], v["web_login"]);
            if !open && summary == g.display_last {
                return;
            }
            g.display_last = summary;
            v.to_string()
        };
        if let Err(e) = store::write_atomic(path, text.as_bytes()) {
            log(&format!("display file {}: {e}", path.display()));
        }
    }

    /// Hotspot details for the pairing QR code and bundle, and `GET /network`.
    pub fn hotspot_info(&self, g: &Inner) -> HotspotInfo {
        control::hotspot(self, g)
    }

    /// Every-second housekeeping: window expiry, display file, clock watch.
    pub fn tick(&self) {
        self.check_clock();
        {
            let mut g = self.lock();
            let now = Instant::now();
            let _ = g.pairing.is_open(now);
            pairing::login_state(&mut g, now);
        }
        self.refresh_display();
    }
}

/// IPv4-mapped IPv6 addresses as IPv4.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// Whether two IPv4 addresses are in one /24 (the hotspot's network, netd).
fn same_24(a: IpAddr, b: IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a.octets()[..3] == b.octets()[..3],
        _ => false,
    }
}

// ---------------------------------------------------------------------- routing

/// Who may call a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    /// No authentication; served while the pairing window is open (`hello`, `pair/*`).
    PairingOpen,
    /// No authentication (`web/login`).
    Open,
    /// HMAC with the newly issued key (`pair/confirm`).
    PairConfirm,
    /// HMAC or session cookie.
    Auth,
    /// Mock mode only, loopback only, no authentication (opens the display windows).
    MockLocal,
}

fn access(rel: &str) -> Access {
    match rel {
        "/hello" | "/pair/start" | "/pair/finish" => Access::PairingOpen,
        "/pair/confirm" => Access::PairConfirm,
        "/web/login" => Access::Open,
        "/debug/pairing/open"
        | "/debug/pairing/approve"
        | "/debug/pairing/deny"
        | "/debug/web-login/open" => Access::MockLocal,
        _ => Access::Auth,
    }
}

/// Registers every v1 route.
pub fn routes(state: &AppState, r: &mut Router) {
    use Handler::{Async, Blocking};
    let g = Method::GET;
    let p = Method::POST;
    // §3, §4
    r.route(g.clone(), "/api/v1/hello", Blocking(pairing::hello));
    r.route(
        p.clone(),
        "/api/v1/pair/start",
        Blocking(pairing::pair_start),
    );
    r.route(
        p.clone(),
        "/api/v1/pair/finish",
        Blocking(pairing::pair_finish),
    );
    r.route(
        p.clone(),
        "/api/v1/pair/confirm",
        Blocking(pairing::pair_confirm),
    );
    r.route(p.clone(), "/api/v1/web/login", Blocking(pairing::web_login));
    r.route(
        p.clone(),
        "/api/v1/web/logout",
        Blocking(pairing::web_logout),
    );
    // §5
    r.route(g.clone(), "/api/v1/status", Blocking(control::status));
    // §19
    r.route(
        g.clone(),
        "/api/v1/diagnostics",
        Blocking(diagnostics::bundle),
    );
    r.route(g.clone(), "/api/v1/events", Async(events::events));
    r.route(
        g.clone(),
        "/api/v1/events/history",
        Blocking(control::history),
    );
    // §6, §7
    r.route(
        g.clone(),
        "/api/v1/still/{camera}",
        Blocking(mockrec::still),
    );
    r.route(g.clone(), "/api/v1/live/{camera}", Async(control::live));
    // §8
    r.route(g.clone(), "/api/v1/files", Blocking(listing::list));
    r.route(g.clone(), "/api/v1/files/summary", Blocking(files::summary));
    r.route(p.clone(), "/api/v1/files/delete", Blocking(files::delete));
    r.route(g.clone(), "/api/v1/thumb/{path...}", Async(files::thumb));
    r.route(g.clone(), "/api/v1/media/{path...}", Async(files::media));
    r.route(g.clone(), "/api/v1/index/{path...}", Async(files::index));
    r.route(g.clone(), "/api/v1/gps", Blocking(files::gps_list));
    r.route(
        g.clone(),
        "/api/v1/gps/{name}/points",
        Blocking(files::gps_points),
    );
    // §9
    r.route(p.clone(), "/api/v1/moments", Blocking(mockrec::mark));
    r.route(g.clone(), "/api/v1/moments", Blocking(mockrec::moments));
    r.route(
        p.clone(),
        "/api/v1/files/not-event",
        Blocking(mockrec::not_event),
    );
    r.route(
        g.clone(),
        "/api/v1/manifest/{path...}",
        Blocking(files::manifest),
    );
    // §10
    r.route(g.clone(), "/api/v1/settings", Blocking(control::settings));
    r.route(
        Method::PATCH,
        "/api/v1/settings",
        Blocking(control::patch_settings),
    );
    r.route(
        p.clone(),
        "/api/v1/actions/{name}",
        Blocking(control::action),
    );
    r.route(Method::PUT, "/api/v1/time", Blocking(control::set_time));
    r.route(g.clone(), "/api/v1/network", Blocking(control::network));
    r.route(
        Method::PUT,
        "/api/v1/network/home",
        Blocking(control::put_home),
    );
    r.route(
        Method::DELETE,
        "/api/v1/network/home",
        Blocking(control::delete_home),
    );
    r.route(
        p.clone(),
        "/api/v1/network/hotspot/rotate",
        Blocking(control::rotate),
    );
    r.route(g.clone(), "/api/v1/clients", Blocking(control::clients));
    r.route(
        Method::DELETE,
        "/api/v1/clients/{kid}",
        Blocking(control::revoke),
    );
    // §11
    r.route(g.clone(), "/api/v1/update", Blocking(update::status));
    r.route(
        Method::PUT,
        "/api/v1/update/package/{sha256}",
        Async(update::upload),
    );
    r.route(
        g.clone(),
        "/api/v1/update/package/{sha256}",
        Blocking(update::progress),
    );
    r.route(
        Method::DELETE,
        "/api/v1/update/package/{sha256}",
        Blocking(update::cancel),
    );
    r.route(
        p.clone(),
        "/api/v1/update/install",
        Blocking(update::install),
    );
    // §10.6
    r.route(
        g.clone(),
        "/api/v1/performance",
        Blocking(performance::section),
    );
    r.route(
        g.clone(),
        "/api/v1/performance/presets",
        Blocking(performance::get_presets),
    );
    r.route(
        Method::PUT,
        "/api/v1/performance/test",
        Blocking(performance::put_test),
    );
    r.route(
        p.clone(),
        "/api/v1/performance/arm",
        Blocking(performance::arm),
    );
    r.route(
        Method::PUT,
        "/api/v1/performance/gps",
        Blocking(performance::gps_settings),
    );
    r.route(
        p.clone(),
        "/api/v1/performance/cancel",
        Blocking(performance::cancel),
    );
    r.route(
        p.clone(),
        "/api/v1/performance/speed/reset",
        Blocking(performance::speed_reset),
    );
    r.route(
        p.clone(),
        "/api/v1/performance/lap/line",
        Blocking(performance::line_set),
    );
    r.route(
        Method::DELETE,
        "/api/v1/performance/lap/line",
        Blocking(performance::line_clear),
    );
    r.route(
        p.clone(),
        "/api/v1/performance/lap/start",
        Blocking(performance::lap_start),
    );
    r.route(
        p.clone(),
        "/api/v1/performance/lap/stop",
        Blocking(performance::lap_stop),
    );
    r.route(
        Method::PUT,
        "/api/v1/performance/lap/reference",
        Blocking(performance::reference_set),
    );
    r.route(
        Method::DELETE,
        "/api/v1/performance/lap/reference",
        Blocking(performance::reference_clear),
    );
    r.route(
        g.clone(),
        "/api/v1/performance/results",
        Blocking(performance::results),
    );
    r.route(
        g.clone(),
        "/api/v1/performance/results/{id}",
        Blocking(performance::result),
    );
    r.route(
        Method::DELETE,
        "/api/v1/performance/results/{id}",
        Blocking(performance::result_delete),
    );
    r.route(
        g.clone(),
        "/api/v1/performance/results/{id}/export",
        Blocking(performance::export),
    );
    r.route(
        g.clone(),
        "/api/v1/telemetry/{id...}",
        Blocking(performance::telemetry),
    );
    r.route(g.clone(), "/api/v1/voice", Blocking(voice::status));
    r.route(Method::PUT, "/api/v1/voice/pack", Async(voice::install));
    r.route(Method::DELETE, "/api/v1/voice/pack", Blocking(voice::reset));
    const PICTURE: &str = "/api/v1/start-picture";
    r.route(g.clone(), PICTURE, Blocking(startpic::status));
    r.route(Method::PUT, PICTURE, Async(startpic::install));
    r.route(Method::DELETE, PICTURE, Blocking(startpic::reset));
    const LANGUAGE: &str = "/api/v1/screen/language";
    r.route(g.clone(), LANGUAGE, Blocking(language::status));
    r.route(Method::PUT, LANGUAGE, Async(language::install));
    r.route(g.clone(), "/api/v1/speedcams", Blocking(speedcams::status));
    r.route(Method::PUT, "/api/v1/speedcams", Async(speedcams::install));
    r.route(
        g.clone(),
        "/api/v1/speedcams/voice",
        Blocking(speedcams::voice_status),
    );
    r.route(
        Method::PUT,
        "/api/v1/speedcams/voice",
        Async(speedcams::voice_install),
    );
    r.route(g.clone(), "/api/v1/nav", Blocking(nav::status));
    const PACK: &str = "/api/v1/nav/packs/{id}";
    r.route(Method::PUT, PACK, Async(nav::upload));
    r.route(Method::DELETE, PACK, Blocking(nav::remove));
    r.route(Method::PUT, "/api/v1/nav/route", Async(nav::route_put));
    r.route(
        Method::DELETE,
        "/api/v1/nav/route",
        Blocking(nav::route_delete),
    );
    r.route(
        Method::DELETE,
        "/api/v1/nav/addon",
        Blocking(nav::addon_delete),
    );
    if state.mock.is_some() {
        mockrec::debug_routes(r);
    }
}

/// Runs a v1 request through the gate, authentication and the handler, and adds
/// `Dtt-Time`/`Dtt-Epoch`.
pub async fn dispatch(app: &App, req: Request<Incoming>, conn: Option<ConnInfo>) -> Resp {
    let s = &app.state;
    let mut resp = match dispatch_inner(app, req, conn).await {
        Ok(r) => r,
        Err(e) => e.into_resp(),
    };
    let (t, epoch) = s.v1.time_and_epoch();
    let h = resp.headers_mut();
    put(h, HeaderName::from_static("dtt-time"), &t.to_string());
    put(h, HeaderName::from_static("dtt-epoch"), &epoch);
    if !h.contains_key(header::CACHE_CONTROL) {
        put(h, header::CACHE_CONTROL, "no-store");
    }
    resp
}

async fn dispatch_inner(app: &App, mut req: Request<Incoming>, conn: Option<ConnInfo>) -> HResult {
    let s = &app.state;
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let raw_query = req.uri().query().unwrap_or("").to_owned();
    let (handler, params) = match app.v1_router.lookup(&method, &path, None) {
        Match::Found(h, p) => (h, p),
        Match::NotAllowed(allow) => {
            return Err(ApiError::new(405, "bad_request", "method not allowed")
                .header(header::ALLOW, &allow));
        }
        Match::Redirect(_) | Match::NotFound => return Err(http::not_found("no such endpoint")),
    };
    let rel = &path["/api/v1".len()..];
    let acc = access(rel);
    let on_hotspot = s.v1.on_hotspot(conn.as_ref());
    if acc != Access::PairingOpen && acc != Access::PairConfirm && acc != Access::MockLocal {
        let mut g = s.v1.lock();
        if g.pairing.is_open(Instant::now()) {
            let left = match g.pairing.state(Instant::now()) {
                WindowState::Open {
                    code_expires_in_s, ..
                } => code_expires_in_s,
                WindowState::Approval(a) => a.expires_in_s,
                WindowState::Closing { in_s } => in_s,
                WindowState::Closed => 0,
            };
            return Err(
                ApiError::new(503, "pairing_mode", "the camera is pairing a phone")
                    .retry_after(left.max(1)),
            );
        }
    }
    if acc == Access::MockLocal
        && !(s.v1.cfg.mock && conn.is_some_and(|c| canonical_ip(c.peer.ip()).is_loopback()))
    {
        return Err(http::not_found("no such endpoint"));
    }
    let mut ctx = Ctx {
        auth: None,
        on_hotspot,
        conn,
        verified: None,
        origin_present: req.headers().contains_key(header::ORIGIN),
    };
    match handler {
        Handler::Blocking(f) => {
            let f = *f;
            let (parts, mut body) = req.into_parts();
            let signed = matches!(acc, Access::Auth | Access::PairConfirm);
            let confirm = acc == Access::PairConfirm;
            // A request that cannot pass gets its 401 without its body being read: an unpaired
            // or revoked device must not make camweb hold bodies.
            let body = if !signed || auth::may_pass(&s.v1, confirm, &parts.headers, on_hotspot) {
                auth::read_body(&mut body, MAX_JSON_BODY, s.v1.body_wait()).await?
            } else {
                Vec::new()
            };
            if signed {
                let hash = dtt_core::encoding::sha256(&body);
                ctx.auth = Some(auth::authenticate(
                    s,
                    conn.map(|c| canonical_ip(c.peer.ip())),
                    confirm,
                    &parts.method,
                    &path,
                    &raw_query,
                    &parts.headers,
                    dtt_core::auth::BodyHash::Known(hash),
                    on_hotspot,
                )?);
            }
            let r = Req {
                method: parts.method,
                query: Query::parse(&raw_query),
                raw_query,
                headers: parts.headers,
                params,
                body,
                ctx,
            };
            let st = s.clone();
            match tokio::task::spawn_blocking(move || f(&st, &r)).await {
                Ok(res) => res,
                Err(e) => {
                    log(&format!("handler panicked: {e}"));
                    Err(http::internal("internal error"))
                }
            }
        }
        Handler::Async(f) => {
            if matches!(acc, Access::Auth | Access::PairConfirm) {
                let body = if http::has_body(&req) {
                    dtt_core::auth::BodyHash::Deferred
                } else {
                    dtt_core::auth::BodyHash::Known(dtt_core::encoding::sha256(b""))
                };
                let (a, verified) = auth::authenticate_verified(
                    s,
                    conn.map(|c| canonical_ip(c.peer.ip())),
                    acc == Access::PairConfirm,
                    req.method(),
                    &path,
                    &raw_query,
                    req.headers(),
                    body,
                    on_hotspot,
                )?;
                ctx.auth = Some(a);
                ctx.verified = verified;
            }
            req.extensions_mut().insert(ctx);
            f(s.clone(), req, params).await
        }
    }
}

/// `Ctx` of an async handler's request.
pub fn ctx_of<B>(req: &Request<B>) -> Ctx {
    req.extensions().get::<Ctx>().cloned().unwrap_or_default()
}

/// The authenticated key id, or 401 (async handlers).
pub fn require_auth(ctx: &Ctx) -> Result<Auth, ApiError> {
    ctx.auth
        .clone()
        .ok_or_else(|| AuthError::AuthRequired.into())
}

/// Response header names used by v1.
pub mod hdr {
    pub const TIME: &str = super::dtt_header::TIME;
    pub const EPOCH: &str = super::dtt_header::EPOCH;
}
