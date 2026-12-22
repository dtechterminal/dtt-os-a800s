//! The camera identity shared with camweb: `device.json` (`{"v":1,"camera_id",
//! "device_key"}`, the format of camweb's `store.rs`).
//!
//! It is camweb's file, `<data>/camweb/device.json`: the phone gets its device key from camweb
//! when it is paired, and an Incident manifest signed with another key does not verify there.
//! Without camweb's directory (a bench run, a simulation) it is `<data>/device.json`.
//!
//! recorderd and camweb can both start first. Creation here is race-free: the new file is
//! written under a temp name and published with `link()`, which fails if `device.json` already
//! exists; the loser reads the winner's file. recorderd runs as root and camweb does not, so a
//! file made here belongs to the owner of the directory it is in. camweb publishes with
//! `rename()` (which overwrites): of two first starts at the same moment camweb's file stays.
//!
//! A damaged or unreadable file never keeps the recorder from starting, and is never
//! overwritten: `<data>/device.json` takes its place, and at the very last a key for this run
//! only ([`Identity::problem`]).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use dtt_core::encoding::{hex, is_lower_hex, random_id, unhex_lower};
use dtt_core::incident::DeviceKey;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize as _, Zeroizing};

/// File name.
pub const DEVICE_FILE: &str = "device.json";
/// camweb's own directory in the data directory.
pub const CAMWEB_DIR: &str = "camweb";
/// `device.json` is about 150 bytes.
const DEVICE_FILE_MAX: usize = 4096;

/// Reads a file from a directory that a service without root owns. That service can put
/// anything there: a link to another file is not followed, a FIFO does not block, a device is
/// not read, and more than `max` bytes are an error.
pub(crate) fn read_bounded(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let bad = |why| io::Error::new(io::ErrorKind::InvalidData, why);
    if !file.metadata()?.is_file() {
        return Err(bad("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(bad("file too large"));
    }
    Ok(bytes)
}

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
    /// Why this is not the identity the phone knows, if it is not.
    pub problem: Option<String>,
}

fn read(path: &Path) -> io::Result<Identity> {
    let bytes = Zeroizing::new(read_bounded(path, DEVICE_FILE_MAX)?);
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
        problem: None,
    })
}

/// The directory `device.json` is in: camweb's, if it has one.
fn home(data_dir: &Path) -> PathBuf {
    let camweb = data_dir.join(CAMWEB_DIR);
    if camweb.is_dir() {
        camweb
    } else {
        data_dir.to_owned()
    }
}

/// What changes when `device.json` is written again: inode, time of change, length. `None`
/// while there is no such file.
pub type Stamp = Option<(u64, i64, i64, u64)>;

/// The [`Stamp`] of the `device.json` in use, for one `stat`: camweb replaces the file at a
/// factory reset.
pub fn stamp(data_dir: &Path) -> Stamp {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::symlink_metadata(home(data_dir).join(DEVICE_FILE)).ok()?;
    Some((m.ino(), m.ctime(), m.ctime_nsec(), m.len()))
}

/// Reads the `device.json` that [`stamp`] is of, and no other.
pub fn reload(data_dir: &Path) -> io::Result<Identity> {
    read(&home(data_dir).join(DEVICE_FILE))
}

/// Loads an existing identity (`NotFound` if the camera has none yet).
pub fn load(data_dir: &Path) -> io::Result<Identity> {
    read(&home(data_dir).join(DEVICE_FILE)).or_else(|_| read(&data_dir.join(DEVICE_FILE)))
}

/// Loads the identity, creating it if absent. There is always one: see the module's text.
pub fn load_or_create(data_dir: &Path) -> Identity {
    let home = home(data_dir);
    let mut problem = match load_or_create_in(&home) {
        Ok(id) => return id,
        Err(e) => format!("{}: {e}", home.join(DEVICE_FILE).display()),
    };
    if home != data_dir {
        match load_or_create_in(data_dir) {
            Ok(id) => {
                return Identity {
                    problem: Some(problem),
                    ..id
                };
            }
            Err(e) => problem = format!("{problem}; {}: {e}", data_dir.join(DEVICE_FILE).display()),
        }
    }
    Identity {
        camera_id: random_id(),
        device_key: DeviceKey::generate(),
        problem: Some(problem),
    }
}

fn load_or_create_in(dir: &Path) -> io::Result<Identity> {
    let path = dir.join(DEVICE_FILE);
    match read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        res => return res,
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
    let tmp = dir.join(format!(".device.json.{}.tmp", random_id()));
    let res = (|| {
        use std::io::Write as _;
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        // Before the file has its name: camweb must be able to read what it finds there.
        let owner = std::fs::metadata(dir)?;
        std::os::unix::fs::fchown(&file, Some(owner.uid()), Some(owner.gid()))?;
        file.sync_all()?;
        std::fs::hard_link(&tmp, &path)
    })();
    let _ = std::fs::remove_file(&tmp);
    match res {
        Ok(()) => {
            crate::sys::sync_dir(dir);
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
        let a = load_or_create(&dir);
        let b = load_or_create(&dir);
        assert_eq!(a.camera_id, b.camera_id);
        assert_eq!(a.device_key.public_key(), b.device_key.public_key());
        // Concurrent first starts agree on one identity.
        let dir2 = std::env::temp_dir().join(format!("ident-{}", random_id()));
        std::fs::create_dir_all(&dir2).unwrap();
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let d = dir2.clone();
                std::thread::spawn(move || load_or_create(&d).device_key.public_key())
            })
            .collect();
        let keys: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(keys.windows(2).all(|w| w[0] == w[1]));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ident-{tag}-{}", random_id()));
        std::fs::create_dir_all(d.join(CAMWEB_DIR)).unwrap();
        d
    }

    #[test]
    fn the_identity_is_the_one_in_camwebs_directory() {
        use std::os::unix::fs::MetadataExt as _;
        let d = dir("camweb");
        let shared = d.join("camweb/device.json");
        // One from before, beside it: kept, and not used.
        std::fs::write(d.join(DEVICE_FILE), "{}").unwrap();
        let a = load_or_create(&d);
        assert!(a.problem.is_none());
        let m = std::fs::metadata(&shared).unwrap();
        let owner = std::fs::metadata(d.join(CAMWEB_DIR)).unwrap();
        assert_eq!((m.uid(), m.gid()), (owner.uid(), owner.gid()));
        assert_eq!((m.mode() & 0o777, m.nlink()), (0o600, 1));
        assert_eq!(std::fs::read(d.join(DEVICE_FILE)).unwrap(), b"{}");
        let b = load(&d).unwrap();
        assert_eq!(a.device_key.public_key(), b.device_key.public_key());
        assert_eq!(read(&shared).unwrap().camera_id, a.camera_id);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_file_is_kept_and_the_recorder_gets_another_key() {
        let d = dir("damaged");
        let shared = d.join("camweb/device.json");
        std::fs::write(&shared, "{").unwrap();
        let a = load_or_create(&d);
        assert!(a.problem.as_ref().unwrap().contains("camweb/device.json"));
        // The same one at the next start.
        let b = load_or_create(&d);
        assert_eq!(a.device_key.public_key(), b.device_key.public_key());
        assert_eq!(std::fs::read(&shared).unwrap(), b"{");
        // Nothing readable, nothing writable: a key for this run.
        let c = load_or_create(&d.join("nowhere"));
        assert!(c.problem.is_some() && c.camera_id.len() == 16);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_a_short_regular_file_is_read() {
        let d = dir("bounded");
        let p = d.join("f");
        std::fs::write(&p, b"12345").unwrap();
        assert_eq!(read_bounded(&p, 5).unwrap(), b"12345");
        assert!(read_bounded(&p, 4).is_err());
        let link = d.join("link");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(read_bounded(&link, 5).is_err());
        assert!(read_bounded(&d, 5).is_err());
        assert!(read_bounded(Path::new("/dev/zero"), 5).is_err());
        // A FIFO nobody writes to does not block the caller.
        let fifo = d.join("fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(read_bounded(&fifo, 5).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
