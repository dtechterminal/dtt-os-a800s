//! The owner's own 70mai file: checked, and looked for in the usual places. It is only read;
//! nothing of it leaves the computer (D9).

use fwpack::sdcard::{self, StockInfo};
use std::path::{Path, PathBuf};

/// The camera's whole flash; no 70mai file is larger.
const MAX_BYTES: u64 = 128 << 20;
/// Smaller files are not looked at in [`find`].
const MIN_BYTES: u64 = 8 << 20;

pub struct Stock {
    pub path: PathBuf,
    pub info: StockInfo,
    pub bytes: Vec<u8>,
}

pub fn load(path: &Path) -> Result<Stock, String> {
    let name = path.display();
    let m = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("There is no file {name}."),
        _ => format!("{name} can't be opened: {e}"),
    })?;
    if m.is_dir() {
        return Err(format!(
            "{name} is a folder. Give the 70mai firmware file itself (it ends in .bin)."
        ));
    }
    if m.len() > MAX_BYTES {
        return Err(format!(
            "{name} is too large to be the 70mai A800S firmware file."
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{name} can't be read: {e}"))?;
    if bytes.starts_with(b"PK\x03\x04") {
        return Err(format!(
            "{name} is a ZIP file. Unpack it first, then give the .bin file that was inside."
        ));
    }
    match sdcard::identify_stock(&bytes) {
        Ok((info, _)) => Ok(Stock {
            path: path.into(),
            info,
            bytes,
        }),
        // The library's texts also go to the web installer, whose tests know them by the old
        // name; people here see the product's.
        Err(e) => Err(format!(
            "{name} can't be used: {}.",
            e.replace("DTT OS", "DTT Dashcam")
        )),
    }
}

/// A supported 70mai file in one of `dirs` (not in their subfolders), whatever its name:
/// the 70mai app and people name it differently.
pub fn find(dirs: &[PathBuf]) -> Option<Stock> {
    dirs.iter().find_map(|d| {
        let mut files: Vec<PathBuf> = std::fs::read_dir(d)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bin"))
                    && std::fs::metadata(p).is_ok_and(|m| {
                        let min = if cfg!(feature = "test-stock") {
                            1
                        } else {
                            MIN_BYTES
                        };
                        m.is_file() && (min..=MAX_BYTES).contains(&m.len())
                    })
            })
            .collect();
        files.sort();
        files.into_iter().take(20).find_map(|p| load(&p).ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_wrong_file_has_its_own_message() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.bin");
        let e = |b: &[u8]| {
            std::fs::write(&p, b).unwrap();
            load(&p).err().unwrap()
        };
        assert!(e(b"PK\x03\x04zip").contains("ZIP file"));
        assert!(e(b"\xff\xd8 a picture").contains("not a 70mai A800S firmware file"));
        let mut s = fwpack::synth::stock();
        if !cfg!(feature = "test-stock") {
            let m = e(&s);
            assert!(m.contains("not one DTT Dashcam has been tested"), "{m}");
        }
        s[0x5000] ^= 1;
        assert!(e(&s).contains("damaged or incomplete"));
        assert!(load(d.path()).err().unwrap().contains("is a folder"));
        let gone = load(&d.path().join("gone")).err().unwrap();
        assert!(gone.contains("There is no file"));
        assert!(find(&[d.path().into()]).is_none());
    }
}
