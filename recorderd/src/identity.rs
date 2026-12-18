//! The camera identity shared with camweb: `/data/device.json` (`{"v":1,"camera_id",
//! "device_key"}`, the format of camweb's `store.rs`).
//!
//! recorderd and camweb can both start first. Creation here is race-free: the new file is
//! written under a temp name and published with `link()`, which fails if `device.json` already
//! exists; the loser reads the winner's file. camweb's current code publishes with `rename()`
//! (which overwrites), so the report proposes moving this function into dtt-core and using it
//! from both.

use std::io;
use std::path::Path;

use dtt_core::encoding::{hex, is_lower_hex, random_id, unhex_lower};
use dtt_core::incident::DeviceKey;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize as _, Zeroizing};

/// File name.
pub const DEVICE_FILE: &str = "device.json";

#[derive(Serialize, Deserialize)]
struct DeviceFile {
    v: u32,
    camera_id: String,
    device_key: String,
}

/// `camera_id` and device key.
pub struct Identity {
    /// 16 hex.
    pub camera_id: String,
    /// Ed25519 device key.
    pub device_key: DeviceKey,
}

fn read(path: &Path) -> io::Result<Identity> {
    let bytes = Zeroizing::new(std::fs::read(path)?);
    let mut f: DeviceFile = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    let seed = Zeroizing::new(unhex_lower::<32>(&f.device_key).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "device.json: bad device_key")
    })?);
    f.device_key.zeroize();
    if !is_lower_hex(&f.camera_id, 16) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "device.json: bad camera_id",
        ));
    }
    Ok(Identity {
        camera_id: f.camera_id,
        device_key: DeviceKey::from_seed(&seed),
    })
}

/// Loads an existing identity (`NotFound` if the camera has none yet).
pub fn load(data_dir: &Path) -> io::Result<Identity> {
    read(&data_dir.join(DEVICE_FILE))
}

/// Loads the identity, creating it if absent.
pub fn load_or_create(data_dir: &Path) -> io::Result<Identity> {
    let path = data_dir.join(DEVICE_FILE);
    match read(&path) {
        Ok(id) => return Ok(id),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) => {}
    }
    let key = DeviceKey::generate();
    let f = DeviceFile {
        v: 1,
        camera_id: random_id(),
        device_key: hex(&*key.seed()),
    };
    let mut f = f;
    let bytes = Zeroizing::new(serde_json::to_vec_pretty(&f).map_err(io::Error::other)?);
    f.device_key.zeroize();
    let tmp = data_dir.join(format!(".device.json.{}.tmp", random_id()));
    let res = (|| {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::hard_link(&tmp, &path)
    })();
    let _ = std::fs::remove_file(&tmp);
    match res {
        Ok(()) => {
            crate::sys::sync_dir(data_dir);
            read(&path)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read(&path),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_once_then_read_same() {
        let dir = std::env::temp_dir().join(format!("ident-{}", random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = load_or_create(&dir).unwrap();
        let b = load_or_create(&dir).unwrap();
        assert_eq!(a.camera_id, b.camera_id);
        assert_eq!(a.device_key.public_key(), b.device_key.public_key());
        // Concurrent first starts agree on one identity.
        let dir2 = std::env::temp_dir().join(format!("ident-{}", random_id()));
        std::fs::create_dir_all(&dir2).unwrap();
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let d = dir2.clone();
                std::thread::spawn(move || load_or_create(&d).unwrap().device_key.public_key())
            })
            .collect();
        let keys: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(keys.windows(2).all(|w| w[0] == w[1]));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }
}
