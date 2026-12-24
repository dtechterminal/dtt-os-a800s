//! camweb: the local web app and API of the 70mai A800S dash cam, served by
//! the camera itself. It talks to the firmware the way the vendor CGI does:
//! nvconf for settings, /tmp/cardv_fifo for recorder commands, the SD card
//! for recordings and live555 RTSP for live view. It makes no outbound
//! network connections.
//!
//! Layout: [`server`] (HTTP, Host/Origin/CSRF checks) dispatches `/api/v1/*` through
//! [`router`] to [`v1`] (the API of docs/API.md, on `dtt-core`) and everything else to the
//! static web UI. Handlers get the shared [`state::AppState`]; there is no global state.
//! [`ctl`] is the local control socket for the display service.

pub mod cli;
pub mod ctl;
pub mod device;
pub mod files;
pub mod hotspot;
pub mod httputil;
pub mod lengths;
pub mod live;
pub mod logx;
pub mod mapstore;
pub mod rearfix;
pub mod router;
pub mod serve_content;
pub mod server;
pub mod settings;
pub mod state;
pub mod static_files;
pub mod sys;
pub mod v1;

use std::net::{SocketAddr, ToSocketAddrs as _};
use std::path::PathBuf;
use std::sync::Arc;

use device::Device;
use device::mock::MockDevice;
use device::real::RealDevice;
use live::LiveManager;
use state::AppState;
use v1::{FEATURES_ALL, FEATURES_PHASE1, V1Config};

/// Default paths of the local display mechanisms (mock mode uses the temp dir).
pub fn local_paths(cfg: &cli::Config) -> (PathBuf, PathBuf) {
    let tmp = if cfg.mock {
        std::env::temp_dir()
    } else {
        PathBuf::from("/tmp")
    };
    let pick = |flag: &str, name: &str| {
        if flag.is_empty() {
            tmp.join(name)
        } else {
            PathBuf::from(flag)
        }
    };
    (
        pick(&cfg.ctl_socket, "camweb.ctl"),
        pick(&cfg.display_file, "camweb-display.json"),
    )
}

/// dtt-supervisor's control socket (`-supervisor-socket`).
fn supervisor_socket(cfg: &cli::Config) -> PathBuf {
    PathBuf::from(match cfg.supervisor_socket.as_str() {
        "" => v1::performance::SUPERVISOR_SOCKET,
        p => p,
    })
}

/// The v1 configuration from the flags.
pub fn v1_config(cfg: &cli::Config) -> Result<V1Config, String> {
    let data = match (cfg.data.as_str(), cfg.mock) {
        ("", true) => std::env::temp_dir().join("camweb-mock-data"),
        ("", false) => PathBuf::from("/data"),
        (d, _) => PathBuf::from(d),
    };
    let mut v = V1Config::new(cfg.mock, data);
    if cfg.mock && cfg.mock_phase1 {
        v.features = FEATURES_PHASE1.to_vec();
    }
    if !cfg.features.is_empty() {
        if cfg.mock {
            return Err("-features is for the camera; with -mock use -mock-phase1".into());
        }
        v.features = features_from_flag(&cfg.features)?;
    }
    v.hotspot_ip = cfg
        .hotspot_ip
        .parse()
        .map_err(|_| format!("bad -hotspot-ip {:?}", cfg.hotspot_ip))?;
    let (ctl, display) = local_paths(cfg);
    v.display_file = Some(display);
    v.download_lock = (!cfg.mock).then(|| ctl.with_file_name("download.lock"));
    v.voice_builtin = match (cfg.voice_builtin.as_str(), cfg.mock) {
        ("", true) => None,
        ("", false) => Some(PathBuf::from(BUILTIN_VOICE)),
        (p, _) => Some(PathBuf::from(p)),
    };
    v.speedcams_dir = match (cfg.speedcams_dir.as_str(), cfg.mock) {
        ("", true) => v.data_dir.join("speedcams"),
        ("", false) => PathBuf::from(v1::speedcams::DEFAULT_DIR),
        (p, _) => PathBuf::from(p),
    };
    v.screen = match (cfg.shell_socket.as_str(), cfg.mock) {
        ("none", _) => v1::screen::Link::Off,
        ("", true) => v1::screen::Link::Memory,
        ("", false) => v1::screen::Link::Socket(PathBuf::from(v1::screen::SHELL_SOCKET)),
        (p, _) => v1::screen::Link::Socket(PathBuf::from(p)),
    };
    if matches!(v.screen, v1::screen::Link::Off) {
        v.features.retain(|f| *f != "screen_language");
    }
    v.netd_socket = match (cfg.netd_socket.as_str(), cfg.mock) {
        (_, true) | ("none", _) => None,
        ("", false) => Some(PathBuf::from(hotspot::NETD_SOCKET)),
        (p, false) => Some(PathBuf::from(p)),
    };
    // On demand (services.toml): the supervisor starts perfd when camweb asks.
    let supervisor = (cfg.perfd_on_demand && !cfg.mock).then(|| supervisor_socket(cfg));
    match (cfg.perfd_socket.as_str(), cfg.mock) {
        ("none", _) => {}
        ("", false) if supervisor.is_none() => {}
        ("", true) if cfg.mock_phase1 => {}
        ("", true) => v.enable_performance(v1::performance::PerfdCfg {
            socket: v.data_dir.join("perfd.sock"),
            mock_speed: Some(1.0),
            supervisor: None,
        }),
        (p, _) => v.enable_performance(v1::performance::PerfdCfg {
            socket: PathBuf::from(if p.is_empty() {
                v1::performance::PERFD_SOCKET
            } else {
                p
            }),
            mock_speed: None,
            supervisor,
        }),
    }
    if !cfg.recorderd.is_empty() && !cfg.mock {
        v.enable_recorderd(PathBuf::from(&cfg.recorderd));
    }
    // The updater (API.md §11): on the camera only with its socket; -mock simulates one.
    if !cfg.updater_socket.is_empty() && cfg.updater_socket != "none" {
        let sup = cfg.updater_on_demand.then(|| supervisor_socket(cfg));
        v.enable_updater(v1::updater::UpdaterCfg {
            socket: PathBuf::from(&cfg.updater_socket),
            supervisor: sup,
            ram_staging: (!cfg.mock).then(|| PathBuf::from(v1::updater::RAM_STAGING)),
            data_staging: match cfg.update_data_dir.as_str() {
                "none" => None,
                "" => Some(PathBuf::from(v1::updater::DATA_STAGING)),
                p => Some(PathBuf::from(p)),
            },
        });
    }
    v.hotspot = hotspot::HotspotFlags {
        ssid: cfg.hotspot_ssid.clone(),
        bssid: cfg.hotspot_bssid.clone(),
        security: cfg.hotspot_security.clone(),
        passphrase_file: cfg.hotspot_passphrase_file.clone(),
    };
    Ok(v)
}

/// Features the real camera may offer besides [`FEATURES_PHASE1`]: `voice` stores and serves
/// voice packs (API.md §10.6) without anything else on the camera. Nothing plays them until
/// `recorderd` (Phase 2).
pub const FEATURES_REAL_EXTRA: &[&str] = &["voice"];

/// `hello.features` from `-features` (comma-separated, spaces allowed). Each name must be a
/// Phase 1 feature or in [`FEATURES_REAL_EXTRA`]; the features that need `recorderd`, `netd`
/// or the updater are refused, because the real camera cannot serve them. The result is in
/// the API's order, without duplicates. Leaving a feature out makes its endpoints answer
/// 501 `not_supported`, as for any absent feature.
pub fn features_from_flag(list: &str) -> Result<Vec<&'static str>, String> {
    let mut want = Vec::new();
    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !FEATURES_PHASE1.contains(&name) && !FEATURES_REAL_EXTRA.contains(&name) {
            return Err(format!(
                "-features: {name:?} is not available on this camera (allowed: {}, {})",
                FEATURES_PHASE1.join(", "),
                FEATURES_REAL_EXTRA.join(", ")
            ));
        }
        want.push(name);
    }
    if want.is_empty() {
        return Err("-features: no feature named".into());
    }
    Ok(FEATURES_ALL
        .iter()
        .copied()
        .filter(|f| want.contains(f))
        .collect())
}

/// The firmware's built-in voice pack: in the read-only vendor image on the customer
/// partition, which `dtt-fwpack vendor --voice` builds (CONTRACTS "Voice prompts"). It is
/// on flash, not in the RAM-backed rootfs, and is the same for both slots.
pub const BUILTIN_VOICE: &str = "/customer/.dtt/voice/en.dttvoice";

/// Builds the application state from the flags (starts the mock camera in
/// `-mock` mode). Must run inside the tokio runtime.
pub fn build_state(cfg: &cli::Config) -> Result<Arc<AppState>, String> {
    let (dev, mock): (Arc<dyn Device>, Option<Arc<MockDevice>>) = if cfg.mock {
        let md = Arc::new(MockDevice::new(&cfg.mock_dir).map_err(|e| format!("mock: {e}"))?);
        logx::log(&format!("mock camera: SD at {}", md.sd_root().display()));
        (md.clone(), Some(md))
    } else {
        let dev = RealDevice::new(&cfg.sd, &cfg.rtsp, supervisor_socket(cfg));
        (Arc::new(dev), None)
    };
    let max_viewers = usize::try_from(cfg.max_viewers).unwrap_or(0);
    // -recorderd implies live view from it; -recorderd-live alone relays only the live view.
    let live_socket = if cfg.recorderd_live.is_empty() {
        cfg.recorderd.as_str()
    } else {
        cfg.recorderd_live.as_str()
    };
    let live = if live_socket.is_empty() || cfg.mock {
        LiveManager::new(dev.clone(), cfg.rtsp_control && !cfg.mock, max_viewers)
    } else {
        logx::log(&format!("live view from recorderd at {live_socket}"));
        LiveManager::from_recorderd(dev.clone(), max_viewers, live_socket.into())
    };
    #[cfg_attr(not(feature = "mock-navd"), allow(unused_mut))]
    let mut v1_cfg = v1_config(cfg)?;
    #[cfg(feature = "mock-navd")]
    if cfg.mock {
        v1_cfg.nav.navd_here(dev.sd_root());
    }
    let state = Arc::new(AppState::new(dev, mock, live, v1_cfg)?);
    v1::mockrec::init(&state.v1);
    logx::log(&format!(
        "data in {}, camera_id {}",
        state.v1.store.dir().display(),
        state.v1.lock().identity.camera_id
    ));
    state.v1.voice.log_builtin();
    if let Some(r) = state.v1.rec.clone() {
        logx::log(&format!(
            "recorderd is the recorder ({})",
            r.socket.display()
        ));
        v1::recorder::start_migration(&state);
    } else {
        // cardv's anti-flicker follows the phone's country (a country given in a recorderd boot).
        v1::mains::apply(&state);
    }
    Ok(state)
}

/// Starts the background tasks: events sampler and ticker, and the control socket.
pub fn start_background(state: &Arc<AppState>, cfg: &cli::Config) {
    v1::events::start(state.clone());
    let path = local_paths(cfg).0;
    let st = state.clone();
    tokio::spawn(async move {
        if let Err(e) = ctl::serve(&path, st).await {
            logx::log(&format!("ctl socket {}: {e}", path.display()));
        }
    });
}

/// Resolves a Go-style listen address (":8080" means every interface).
pub fn listen_addrs(listen: &str) -> Vec<SocketAddr> {
    if let Some(port) = listen.strip_prefix(':') {
        let Ok(port) = port.parse::<u16>() else {
            return Vec::new();
        };
        return vec![
            SocketAddr::from(([0u16; 8], port)),
            SocketAddr::from(([0u8; 4], port)),
        ];
    }
    listen
        .to_socket_addrs()
        .map(|a| a.collect())
        .unwrap_or_default()
}

/// Binds the first address that works (IPv6 dual-stack first for ":port").
pub fn bind(listen: &str) -> std::io::Result<tokio::net::TcpListener> {
    let mut last = std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("bad listen address {listen:?}"),
    );
    for addr in listen_addrs(listen) {
        match std::net::TcpListener::bind(addr) {
            Ok(l) => {
                l.set_nonblocking(true)?;
                return tokio::net::TcpListener::from_std(l);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}
