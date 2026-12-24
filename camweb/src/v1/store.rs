//! Camera-side persistent state (API.md §4.5): `camera_id` and the Ed25519 device key, the
//! client table (phone keys and browser sessions), camweb's own preferences and the event
//! history. Everything lives in one data directory (`/data` on the camera, a temp dir in
//! mock mode). The directory is mode 0700 and every file 0600, written atomically: write a
//! temp file, fsync, rename over the old one, fsync the directory.
//!
//! | File | Contents |
//! |---|---|
//! | `device.json` | `camera_id`, device key seed (hex) |
//! | `clients.json` | phone keys (hex) and browser sessions (SHA-256 of the token) |
//! | `camweb.json` | time-zone offset, time source, `web_on_home_wifi`, network settings |
//! | `history.jsonl` | stored events, one JSON object per line, last 500 kept |

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use dtt_core::encoding::{hex, random_id, unhex_lower};
use dtt_core::incident::DeviceKey;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::{Zeroize as _, Zeroizing};

/// Events kept in history (API.md §5.4).
pub const HISTORY_MAX: usize = 500;

/// Writes `bytes` to `path` atomically with mode 0600. Each write uses its own temp file,
/// so concurrent writers of the same file cannot rename each other's.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{}.{n}.tmp", name.unwrap_or_default()));
    let res = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res?;
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// The data directory.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Opens (creating it with mode 0700) the data directory.
    pub fn open(dir: &Path) -> io::Result<Store> {
        std::fs::create_dir_all(dir)?;
        // Only change the mode when it is wrong: on a full /data a metadata write can fail
        // with ENOSPC, and camweb (the phone's recovery path) must still start and serve
        // what it can read.
        let mode = std::fs::metadata(dir)?.permissions().mode() & 0o7777;
        if mode != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Store {
            dir: dir.to_path_buf(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn read_json<T: DeserializeOwned>(&self, name: &str) -> io::Result<Option<T>> {
        match std::fs::read(self.path(name)) {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{name}: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn write_bytes(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        write_atomic(&self.path(name), bytes)
    }

    /// Appends one line (creating the file with mode 0600).
    pub fn append_line(&self, name: &str, line: &str) -> io::Result<()> {
        let mut f = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(self.path(name))?;
        f.write_all(format!("{line}\n").as_bytes())?;
        f.sync_data()
    }

    /// Factory reset: removes every file camweb keeps here.
    pub fn erase(&self) -> io::Result<()> {
        // The keys first: a power cut after that leaves a camera to pair again, not old keys.
        for name in [CLIENTS_FILE, DEVICE_FILE, PREFS_FILE, HISTORY_FILE] {
            match std::fs::remove_file(self.path(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

pub const DEVICE_FILE: &str = "device.json";
pub const CLIENTS_FILE: &str = "clients.json";
pub const PREFS_FILE: &str = "camweb.json";
pub const HISTORY_FILE: &str = "history.jsonl";

#[derive(Serialize, Deserialize)]
struct DeviceFile {
    v: u32,
    camera_id: String,
    /// Ed25519 seed, 64 hex.
    device_key: String,
}

/// The camera's identity: `camera_id` and device key.
pub struct Identity {
    pub camera_id: String,
    pub device_key: DeviceKey,
}

/// Loads the identity, creating it at first start.
pub fn load_identity(store: &Store) -> io::Result<Identity> {
    if let Some(f) = store.read_json::<DeviceFile>(DEVICE_FILE)? {
        let seed = unhex_lower::<32>(&f.device_key).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "device.json: bad device_key")
        })?;
        if !dtt_core::encoding::is_lower_hex(&f.camera_id, 16) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "device.json: bad camera_id",
            ));
        }
        return Ok(Identity {
            camera_id: f.camera_id,
            device_key: DeviceKey::from_seed(&seed),
        });
    }
    let id = Identity {
        camera_id: random_id(),
        device_key: DeviceKey::generate(),
    };
    let mut f = DeviceFile {
        v: 1,
        camera_id: id.camera_id.clone(),
        device_key: hex(&*id.device_key.seed()),
    };
    let bytes = Zeroizing::new(serde_json::to_vec_pretty(&f).unwrap_or_default());
    f.device_key.zeroize();
    store.write_bytes(DEVICE_FILE, &bytes).map(|()| id)
}

/// One paired phone or signed-in browser.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ClientRec {
    pub kid: String,
    /// `phone` or `browser` (or another non-browser kind a client sent at pairing).
    pub kind: String,
    pub name: String,
    /// Camera Unix seconds.
    pub created_at: i64,
    pub last_seen_at: i64,
    /// Phones: the 32-byte API key, hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Browsers: SHA-256 of the session token, hex. The token itself is never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_sha256: Option<String>,
    /// Browsers: camera Unix seconds after which the session is expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl ClientRec {
    pub fn is_browser(&self) -> bool {
        self.kind == "browser"
    }

    pub fn api_key(&self) -> Option<[u8; 32]> {
        unhex_lower::<32>(self.key.as_deref()?)
    }
}

#[derive(Serialize, Deserialize, Default)]
struct ClientsFile {
    v: u32,
    clients: Vec<ClientRec>,
}

pub fn load_clients(store: &Store) -> io::Result<Vec<ClientRec>> {
    Ok(store
        .read_json::<ClientsFile>(CLIENTS_FILE)?
        .map(|f| f.clients)
        .unwrap_or_default())
}

/// Serialises the client table (the caller writes it outside its lock).
pub fn clients_bytes(clients: &[ClientRec]) -> Vec<u8> {
    serde_json::to_vec_pretty(&ClientsFile {
        v: 1,
        clients: clients.to_vec(),
    })
    .unwrap_or_default()
}

/// camweb's own settings and state that survive a restart.
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Prefs {
    /// Time-zone offset (seconds east of UTC); the zone file `utc_offset_s` beside this file is
    /// the copy everything else reads (CONTRACTS "Camera clock"). The system clock holds UTC.
    #[serde(default)]
    pub utc_offset_s: i64,
    /// `phone`/`gps`/`ntp` once the time was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_source: Option<String>,
    /// Kernel boot id when the time was set: the clock stays valid until the next boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_boot_id: Option<String>,
    /// The country the phone last gave with the time (ISO 3166-1 alpha-2): the anti-flicker
    /// follows its mains ([`super::mains`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Someone chose the anti-flicker (a settings change from a client): the country no longer
    /// sets it.
    #[serde(default)]
    pub flicker_by_user: bool,
    /// Browser sessions also on home Wi-Fi (API.md §4.6, Q2).
    #[serde(default)]
    pub web_on_home_wifi: bool,
    /// The camera follows a route the phone sends (API.md §20.4). Off until the owner wants it.
    #[serde(default)]
    pub route_guidance: bool,
    /// Hotspot passphrase (mock mode only; `netd` owns it on the camera).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotspot_passphrase: Option<String>,
    /// Home Wi-Fi network, stored for `netd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_ssid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_passphrase: Option<String>,
    /// Installed DTT OS version and anti-rollback counter (mock updater).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(default)]
    pub update_counter: u64,
}

pub fn load_prefs(store: &Store) -> io::Result<Prefs> {
    Ok(store.read_json::<Prefs>(PREFS_FILE)?.unwrap_or_default())
}

pub fn prefs_bytes(p: &Prefs) -> Vec<u8> {
    serde_json::to_vec_pretty(p).unwrap_or_default()
}

/// Stored events, oldest first, at most [`HISTORY_MAX`]. Unparsable lines are skipped.
pub fn load_history(store: &Store) -> io::Result<VecDeque<Value>> {
    let f = match File::open(store.path(HISTORY_FILE)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(VecDeque::new()),
        Err(e) => return Err(e),
    };
    let mut items: Vec<Value> = BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
        .filter(|v| v["history_id"].as_u64().is_some())
        .collect();
    items.sort_by_key(|v| v["history_id"].as_u64());
    items.dedup_by_key(|v| v["history_id"].as_u64());
    let skip = items.len().saturating_sub(HISTORY_MAX);
    Ok(items.into_iter().skip(skip).collect())
}

/// Rewrites the history file with exactly `items` (compaction).
pub fn rewrite_history(store: &Store, items: &VecDeque<Value>) -> io::Result<()> {
    let mut out = Vec::new();
    for v in items {
        out.extend_from_slice(v.to_string().as_bytes());
        out.push(b'\n');
    }
    store.write_bytes(HISTORY_FILE, &out)
}

/// Lines in the history file (to decide when to compact).
pub fn history_lines(store: &Store) -> usize {
    std::fs::read(store.path(HISTORY_FILE))
        .map(|b| b.iter().filter(|c| **c == b'\n').count())
        .unwrap_or(0)
}
