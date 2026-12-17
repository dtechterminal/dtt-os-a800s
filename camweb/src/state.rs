//! Shared application state, passed to every handler (no globals).

use std::sync::Arc;
use std::time::Instant;

use crate::device::Device;
use crate::device::mock::MockDevice;
use crate::live::LiveManager;
use crate::settings::{Setting, schema};
use crate::v1::{V1, V1Config};

pub struct AppState {
    pub dev: Arc<dyn Device>,
    /// Set in `-mock` mode (enables the debug endpoints).
    pub mock: Option<Arc<MockDevice>>,
    pub live: Arc<LiveManager>,
    pub started: Instant,
    pub settings: Vec<Setting>,
    /// API v1 state (identity, clients, events, pairing).
    pub v1: Arc<V1>,
}

impl AppState {
    pub fn new(
        dev: Arc<dyn Device>,
        mock: Option<Arc<MockDevice>>,
        live: Arc<LiveManager>,
        cfg: V1Config,
    ) -> Result<AppState, String> {
        let v1 = Arc::new(V1::new(cfg, dev.clone(), live.clone())?);
        Ok(AppState {
            dev,
            mock,
            live,
            started: Instant::now(),
            settings: schema(),
            v1,
        })
    }
}
