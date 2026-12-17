//! Shared application state, passed to every handler (no globals).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use crate::device::Device;
use crate::device::mock::MockDevice;
use crate::live::LiveManager;
use crate::settings::{Setting, schema};

pub struct AppState {
    pub dev: Arc<dyn Device>,
    /// Set in `-mock` mode (enables `GET /api/debug/fifo`).
    pub mock: Option<Arc<MockDevice>>,
    pub live: Arc<LiveManager>,
    /// HTTP Basic password; empty means no authentication.
    pub password: String,
    pub started: Instant,
    /// One firmware upload at a time.
    pub upload_busy: AtomicBool,
    pub settings: Vec<Setting>,
}

impl AppState {
    pub fn new(
        dev: Arc<dyn Device>,
        mock: Option<Arc<MockDevice>>,
        live: Arc<LiveManager>,
        password: String,
    ) -> AppState {
        AppState {
            dev,
            mock,
            live,
            password,
            started: Instant::now(),
            upload_busy: AtomicBool::new(false),
            settings: schema(),
        }
    }
}
