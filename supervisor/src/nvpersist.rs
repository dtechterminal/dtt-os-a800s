//! Phase 1: saves the stock settings store from RAM to flash (docs/CAMERA-ISSUES.md A43).
//!
//! `nvconf set` and cardv edit only the RAM copy, `/tmp/cgi_config.bin`; the camera starts from
//! the persisted copy, `/config/cgi_config.bin` (CONTRACTS "Stock recorder status"). The stock
//! `nvconf` has a save step (`cp -f /tmp/cgi_config.bin /config/`), but nothing in DTT OS ran it,
//! so a setting changed from the phone was gone after the next power cycle. cardv-wrapper (root,
//! the only DTT OS process that may write `/config`) watches the RAM copy and saves it once it
//! has stopped changing and is a complete store, by writing a temporary file next to the
//! persisted one, syncing it and renaming it over, so a power cut leaves the old or the new
//! copy, never half of one.

use std::io::{self, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

/// The nvconf store's first bytes: magic 0x12345678, little-endian.
const MAGIC: [u8; 4] = [0x78, 0x56, 0x34, 0x12];

/// Whether `b` is a complete nvconf store: the magic, a body length (offset 8, little-endian)
/// that matches the file (it counts the bytes after the 16-byte header, `HDR\n` included in
/// the header), `HDR\n`, and a last line that ends in `;;\n`. A copy taken while nvconf was
/// still writing fails the length or the ending.
pub fn complete_store(b: &[u8]) -> bool {
    if b.len() < 16 || b[..4] != MAGIC || &b[12..16] != b"HDR\n" {
        return false;
    }
    let body = u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize;
    body == b.len() - 16 && b.ends_with(b";;\n")
}

/// Writes `bytes` to `dst` through `dst`'s directory: a temporary file, fsync, rename, then
/// fsync of the directory. Mode `mode`.
pub fn write_atomic(dst: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let dir = dst.parent().unwrap_or(Path::new("."));
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.dtt-tmp"));
    let res = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dst)?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// One RAM store and its persisted copy.
pub struct Persist {
    pub live: PathBuf,
    pub persisted: PathBuf,
    /// The live copy's (size, mtime ns) at the previous check.
    seen: Option<(u64, i128)>,
}

impl Persist {
    pub fn new(live: impl Into<PathBuf>, persisted: impl Into<PathBuf>) -> Persist {
        Persist {
            live: live.into(),
            persisted: persisted.into(),
            seen: None,
        }
    }

    /// `--persist SRC:DST`.
    pub fn parse(arg: &str) -> Option<Persist> {
        let (src, dst) = arg.split_once(':')?;
        (!src.is_empty() && !dst.is_empty()).then(|| Persist::new(src, dst))
    }

    /// Called about once a second. Saves the live copy when it was the same at the previous
    /// check (nobody is writing it), is complete and differs from the persisted one. Returns
    /// whether it saved.
    pub fn check(&mut self) -> io::Result<bool> {
        let m = match std::fs::metadata(&self.live) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.seen = None;
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        let now = (
            m.len(),
            m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
        );
        let stable = self.seen == Some(now);
        self.seen = Some(now);
        if !stable {
            return Ok(false);
        }
        let live = std::fs::read(&self.live)?;
        if !complete_store(&live)
            || std::fs::read(&self.persisted).ok().as_deref() == Some(&live[..])
        {
            return Ok(false);
        }
        // The stock copies are 0755 root; keep the persisted copy's mode.
        let mode = std::fs::metadata(&self.persisted)
            .map(|m| m.mode() & 0o7777)
            .unwrap_or(0o644);
        write_atomic(&self.persisted, &live, mode)?;
        Ok(true)
    }
}
