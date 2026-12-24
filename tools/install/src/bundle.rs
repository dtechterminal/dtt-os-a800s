//! The DTT Dashcam files beside the program: a signed `dtt-sdcard-set-v1` folder, the same
//! set the web installer serves (`fwpack::sdset`). Nothing in it is used before the
//! manifest's signature and the file's size and SHA-256 have been checked.

use fwpack::sdset::{self, SetManifest};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The folder's name in the archives (tools/release/package-installers.py).
pub const FOLDER: &str = "dtt-dashcam";

/// The release keys the cameras trust, built in.
const RELEASE_KEYS: &str = include_str!("../../../updater/keys/release-pubkeys.txt");

pub struct Bundle {
    pub manifest: SetManifest,
    pub slot: Vec<u8>,
    pub misc: BTreeMap<String, Vec<u8>>,
}

fn parse_keys(text: &str) -> Result<Vec<[u8; 32]>, String> {
    let words: Vec<&str> = text
        .lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .flat_map(|l| l.split([',', ' ', '\t']))
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .collect();
    sdset::parse_keys(&words)
}

/// The trusted keys. A test build takes them from the file `DTT_INSTALL_TEST_KEYS` names.
pub fn keys() -> Result<Vec<[u8; 32]>, String> {
    #[cfg(feature = "test-stock")]
    if let Ok(p) = std::env::var("DTT_INSTALL_TEST_KEYS") {
        return parse_keys(&std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))?);
    }
    parse_keys(RELEASE_KEYS)
}

/// The folder given with `--files`, or the one beside the program.
pub fn folder(given: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(d) = given {
        return Ok(d);
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(FOLDER)))
        .ok_or("this program cannot tell where it is; give the files with --files FOLDER")?;
    if beside.join("manifest.json").is_file() {
        return Ok(beside);
    }
    Err(format!(
        "The DTT Dashcam files are missing: there is no \"{FOLDER}\" folder next to this program.\n\
         Unpack the whole download into a folder first, then start the program from there."
    ))
}

pub fn load(dir: &Path, keys: &[[u8; 32]]) -> Result<Bundle, String> {
    let bad = |why: String| {
        format!(
            "The DTT Dashcam files are damaged or are not ours, so nothing was written. \
             Download the installer again.\nDetails: {why}"
        )
    };
    let read = |name: &str, max: u64| -> Result<Vec<u8>, String> {
        let p = dir.join(name);
        let n = std::fs::metadata(&p)
            .map_err(|e| bad(format!("{name}: {e}")))?
            .len();
        if n > max {
            return Err(bad(format!("{name}: {n} bytes, at most {max} expected")));
        }
        std::fs::read(&p).map_err(|e| bad(format!("{name}: {e}")))
    };
    let manifest = read("manifest.json", sdset::MAX_MANIFEST_BYTES as u64)?;
    let sig = read("manifest.sig", 64)?;
    let m = sdset::verify(&manifest, &sig, keys).map_err(bad)?;
    let file = |name: &str, size: u64, sha: &str| -> Result<Vec<u8>, String> {
        let d = read(name, size)?;
        sdset::check_file(name, size, sha, &d).map_err(bad)?;
        Ok(d)
    };
    let slot = file(&m.slot.file, m.slot.size_bytes, &m.slot.sha256)?;
    let mut misc = BTreeMap::new();
    for f in &m.misc {
        misc.insert(f.name.clone(), file(&f.file, f.size_bytes, &f.sha256)?);
    }
    Ok(Bundle {
        manifest: m,
        slot,
        misc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_committed_release_key_is_built_in() {
        let k = parse_keys(RELEASE_KEYS).unwrap();
        assert!(k.iter().any(|k| sdset::key_id(k) == "b5b793aaa3814bcc"));
    }

    #[test]
    fn a_missing_folder_or_file_is_a_plain_refusal() {
        let d = tempfile::tempdir().unwrap();
        let e = load(d.path(), &[]).err().unwrap();
        assert!(e.contains("Download the installer again"), "{e}");
        // The test program's own folder has no bundle.
        let e = folder(None).unwrap_err();
        assert!(e.contains("Unpack the whole download"), "{e}");
    }
}
