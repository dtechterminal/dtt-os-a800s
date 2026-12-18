//! Updater state on the UBI `data` volume (`/data/updater/state.json`, PLAN §11 S6).
//!
//! The anti-rollback values live in three places and the camera uses the highest
//! of each, so wiping `/data` cannot lower them:
//! - the running image's own `/etc/dtt/release.json` (`counter`);
//! - this file (`counter`, `floor`);
//! - the U-Boot environment (`dtt_counter`, `dtt_floor`, written with each slot
//!   confirmation, no extra write).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Code, Result, UpdateError};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Counter of the newest confirmed install (slot or service).
    pub counter: u64,
    /// Lowest counter this camera still accepts (raised by `min_counter`).
    pub floor: u64,
    /// Version string of the newest confirmed install.
    #[serde(default)]
    pub version: String,
    /// A slot install waiting for its trial boot to be confirmed.
    #[serde(default)]
    pub pending: Option<Pending>,
    /// Last failure, for `GET /api/v1/update` (`code`).
    #[serde(default)]
    pub last_error: Option<String>,
    /// Installed service overrides, by component name.
    #[serde(default)]
    pub services: BTreeMap<String, ServiceRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub slot: String,
    pub version: String,
    pub counter: u64,
    pub min_counter: u64,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRecord {
    pub slot: String,
    pub sha256: String,
    pub version: String,
}

/// What the running image says about itself (`/etc/dtt/release.json`, written by
/// os/board/a800s/post-build.sh).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub product: String,
    pub version: String,
    pub counter: u64,
}

pub trait StateStore {
    fn load(&mut self) -> Result<State>;
    fn save(&mut self, s: &State) -> Result<()>;
}

/// JSON file, replaced atomically (write, fsync, rename, fsync the directory).
pub struct FileState {
    pub path: PathBuf,
}

impl StateStore for FileState {
    fn load(&mut self) -> Result<State> {
        match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| UpdateError::new(Code::Io, format!("state: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&mut self, s: &State) -> Result<()> {
        write_atomic(
            &self.path,
            &serde_json::to_vec_pretty(s).expect("serialise"),
        )
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}
