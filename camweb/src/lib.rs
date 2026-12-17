//! camweb: the local web app and API of the 70mai A800S dash cam, served by
//! the camera itself. It talks to the firmware the way the vendor CGI does:
//! nvconf for settings, /tmp/cardv_fifo for recorder commands, the SD card
//! for recordings and live555 RTSP for live view. It makes no outbound
//! network connections.
//!
//! Layout: [`server`] (HTTP, middleware) dispatches through [`router`] to the
//! handlers in [`api`] (today's routes, Go-compatible). Handlers get the
//! shared [`state::AppState`]; there is no global application state, so a
//! v1 API module can add its routes to the same router.

pub mod api;
pub mod cli;
pub mod configtxt;
pub mod device;
pub mod files;
pub mod firmware;
pub mod for_core;
pub mod gojson;
pub mod gps;
pub mod httputil;
pub mod live;
pub mod logx;
pub mod router;
pub mod serve_content;
pub mod server;
pub mod settings;
pub mod state;
pub mod static_files;
pub mod sys;

use std::net::{SocketAddr, ToSocketAddrs as _};
use std::sync::Arc;

use device::Device;
use device::mock::MockDevice;
use device::real::RealDevice;
use live::LiveManager;
use state::AppState;

/// Builds the application state from the flags (starts the mock camera in
/// `-mock` mode). Must run inside the tokio runtime.
pub fn build_state(cfg: &cli::Config) -> Result<Arc<AppState>, String> {
    let (dev, mock): (Arc<dyn Device>, Option<Arc<MockDevice>>) = if cfg.mock {
        let md = Arc::new(MockDevice::new(&cfg.mock_dir).map_err(|e| format!("mock: {e}"))?);
        logx::log(&format!("mock camera: SD at {}", md.sd_root().display()));
        (md.clone(), Some(md))
    } else {
        (Arc::new(RealDevice::new(&cfg.sd, &cfg.rtsp)), None)
    };
    let mut password = cfg.password.clone();
    if password.is_empty()
        && let Ok(b) = std::fs::read(dev.sd_root().join("config.txt"))
    {
        let vals = configtxt::values(&configtxt::parse(&String::from_utf8_lossy(&b)));
        password = vals.get("camweb_password").cloned().unwrap_or_default();
    }
    let max_viewers = usize::try_from(cfg.max_viewers).unwrap_or(0);
    let live = LiveManager::new(dev.clone(), cfg.rtsp_control && !cfg.mock, max_viewers);
    Ok(Arc::new(AppState::new(dev, mock, live, password)))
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
