//! The memory card, or a plain folder to copy to one: what may be written there, writing it
//! and reading it back. Only `FW_DR2800.bin` is ever written (through a temporary file of
//! ours beside it), and only over another DTT Dashcam image.

use crate::volumes::{self, Volume};
use fwpack::sdcard::{self, CARD_IMAGE, FORCE_FILE};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

const TEMP: &str = "DTTINST.TMP";
const CHUNK: usize = 1 << 20;

#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub dir: PathBuf,
    /// The top folder of a drive; otherwise a folder whose file the owner copies to the card.
    pub is_card: bool,
    /// A DTT Dashcam image from before is there and will be replaced.
    pub replaces: bool,
}

/// The real path of `p`, on Windows without the `\\?\` that `canonicalize` adds.
pub fn canonical(p: &Path) -> io::Result<PathBuf> {
    // `E:` alone means the current folder on E:, not its top folder.
    let s = p.to_string_lossy();
    let drive_only = cfg!(windows) && s.len() == 2 && s.ends_with(':');
    let c = if drive_only {
        fs::canonicalize(format!("{s}\\"))?
    } else {
        fs::canonicalize(p)?
    };
    if cfg!(windows)
        && let Some(s) = c.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && !s.starts_with("UNC")
    {
        return Ok(s.into());
    }
    Ok(c)
}

/// Files that change how the camera's bootloader treats an update (docs/PLAN.md §8).
fn changes_updates(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n == FORCE_FILE.to_ascii_uppercase()
        || ["EUIAUTH", "SKIPMD5", "UPDPWROFF", "UPDWAIT"]
            .iter()
            .any(|p| n.starts_with(p))
        || n.strip_prefix("FW_DR2800")
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether `dir` may get the image, and what is there already.
pub fn inspect(path: &Path, all: &[Volume]) -> Result<Target, String> {
    let shown = path.display();
    let dir = canonical(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => format!("There is no card or folder {shown}. Is the card in?"),
        _ => format!("{shown} can't be opened: {e}"),
    })?;
    if !dir.is_dir() {
        return Err(format!(
            "{shown} is a file. Give the memory card itself, or a folder."
        ));
    }
    let entries: Vec<(String, bool)> = fs::read_dir(&dir)
        .map_err(|e| format!("{shown} can't be read: {e}"))?
        .flatten()
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                e.path().is_dir(),
            )
        })
        .collect();
    const COMPUTER: [&str; 11] = [
        "applications",
        "desktop",
        "documents",
        "downloads",
        "etc",
        "library",
        "program files",
        "system",
        "users",
        "usr",
        "windows",
    ];
    let folders = entries
        .iter()
        .filter(|(n, d)| *d && COMPUTER.contains(&n.to_ascii_lowercase().as_str()));
    if folders.count() >= 2 {
        return Err(format!(
            "{shown} looks like this computer's own disk or home folder, not the memory card."
        ));
    }
    let volume = volumes::volume_of(&dir, all);
    let is_card = volume.is_some_and(|v| v.path == dir);
    if let Some(v) = volume {
        if v.card_like && !is_card {
            return Err(format!(
                "{shown} is a folder on the card. The camera looks only at the top of the card: give {} instead.",
                v.path.display()
            ));
        }
        if is_card && v.is_fat() == Some(false) {
            return Err(format!(
                "{shown} is formatted as {}. The camera starts an update only from a FAT32 card.\n\
                 Format the card in the camera's own menu (this erases it), then start again.",
                v
            ));
        }
    }
    let triggers: Vec<&str> = entries
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| changes_updates(n))
        .collect();
    if !triggers.is_empty() {
        return Err(format!(
            "{shown} has files that change how the camera updates: {}.\n\
             Delete them or move them to the computer, then start again.",
            triggers.join(", ")
        ));
    }
    let old = entries
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(CARD_IMAGE));
    let replaces = match old {
        None => false,
        Some((n, is_dir)) => {
            let ours =
                !is_dir && fs::read(dir.join(n)).is_ok_and(|b| sdcard::check_ours(&b).is_ok());
            if !ours {
                return Err(format!(
                    "{shown} already has another {n}, for example 70mai's own. It is not replaced: \
                     you need that file to go back.\nMove it to the computer, then start again."
                ));
            }
            true
        }
    };
    Ok(Target {
        dir,
        is_card,
        replaces,
    })
}

fn explain(what: &str, e: &io::Error) -> String {
    match e.kind() {
        ErrorKind::StorageFull => {
            "The card is full. Free about 50 MB on it, then start again.".into()
        }
        ErrorKind::ReadOnlyFilesystem => "The card is write-protected. Slide the small lock \
             switch on the card adapter the other way, then start again."
            .into(),
        ErrorKind::PermissionDenied => format!(
            "This computer does not let the program write there ({e}). Allow it when the \
             computer asks, or check the lock switch on the card adapter."
        ),
        ErrorKind::NotFound => format!("The card is gone ({e}). Put it back and start again."),
        _ => format!("{what} failed: {e}. The card may be faulty; try another one."),
    }
}

/// Whether the file holds exactly `img`.
fn same(path: &Path, img: &[u8]) -> io::Result<bool> {
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; CHUNK];
    let mut at = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(at == img.len());
        }
        if img.get(at..at + n) != Some(&buf[..n]) {
            return Ok(false);
        }
        at += n;
    }
}

/// Writes `img` as `FW_DR2800.bin` and reads it back. A write that fails leaves no
/// half-written update behind.
pub fn write(
    target: &Target,
    img: &[u8],
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, String> {
    // The last gate: only an image with the tested set-up goes on a card.
    sdcard::check_install(img)?;
    let temp = target.dir.join(TEMP);
    let out = target.dir.join(CARD_IMAGE);
    let put = |progress: &mut dyn FnMut(u64, u64)| -> io::Result<()> {
        let mut f = File::create(&temp)?;
        let mut done = 0;
        for c in img.chunks(CHUNK) {
            f.write_all(c)?;
            done += c.len() as u64;
            progress(done, img.len() as u64);
        }
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, &out)
    };
    if let Err(e) = put(progress) {
        let _ = fs::remove_file(&temp);
        return Err(explain("Writing", &e));
    }
    // macOS puts a `._` file beside a file with attributes on a FAT card; not ours to leave.
    if cfg!(target_os = "macos") {
        for n in [TEMP, CARD_IMAGE] {
            let _ = fs::remove_file(target.dir.join(format!("._{n}")));
        }
    }
    match same(&out, img) {
        Ok(true) => Ok(out),
        Ok(false) => {
            let _ = fs::remove_file(&out);
            Err(
                "What is on the card is not what was written, so it was removed again. \
                 The card or the reader is faulty: try another one."
                    .into(),
            )
        }
        Err(e) => {
            let _ = fs::remove_file(&out);
            Err(explain("Reading the file back", &e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fwpack::synth;

    fn image() -> Vec<u8> {
        sdcard::build_install(
            &synth::stock(),
            &synth::slot(),
            &synth::misc_pictures(),
            "20261219120000",
            &mut |_, _| {},
        )
        .unwrap()
        .image
    }

    fn volume(d: &Path, fs: &str) -> Vec<Volume> {
        vec![Volume {
            path: canonical(d).unwrap(),
            fs: fs.into(),
            card_like: true,
        }]
    }

    #[test]
    fn writes_reads_back_and_replaces_only_our_own_image() {
        let d = tempfile::tempdir().unwrap();
        let card = volume(d.path(), "vfat");
        let t = inspect(d.path(), &card).unwrap();
        assert!(t.is_card && !t.replaces);
        let img = image();
        let out = write(&t, &img, &mut |_, _| {}).unwrap();
        assert_eq!(fs::read(&out).unwrap(), img);
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1, "one file only");
        assert!(inspect(d.path(), &card).unwrap().replaces);

        fs::write(&out, synth::stock()).unwrap();
        let e = inspect(d.path(), &card).unwrap_err();
        assert!(e.contains("already has another FW_DR2800.bin"), "{e}");
        // 70mai's own image is never written, whatever asks for it.
        assert!(write(&t, &synth::stock(), &mut |_, _| {}).is_err());
    }

    #[test]
    fn each_wrong_place_has_its_own_message() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        let err = |p: &Path, v: &[Volume]| inspect(p, v).unwrap_err();
        assert!(err(p, &volume(p, "exfat")).contains("FAT32"));
        assert!(err(&p.join("gone"), &[]).contains("Is the card in?"));
        fs::write(p.join("file"), b"x").unwrap();
        assert!(err(&p.join("file"), &[]).contains("is a file"));
        fs::create_dir(p.join("DCIM")).unwrap();
        let e = err(&p.join("DCIM"), &volume(p, "vfat"));
        assert!(e.contains("top of the card"), "{e}");
        // A folder on the computer is fine, and is not called a card.
        assert!(!inspect(&p.join("DCIM"), &[]).unwrap().is_card);
        for n in [
            "forceupd.txt",
            "EUIAUTH.txt",
            "FW_DR28001.bin",
            "SKIPMD5.txt",
        ] {
            fs::write(p.join(n), b"").unwrap();
            assert!(err(p, &volume(p, "vfat")).contains(n), "{n}");
            fs::remove_file(p.join(n)).unwrap();
        }
        inspect(p, &volume(p, "vfat")).unwrap();
        fs::create_dir(p.join("Users")).unwrap();
        fs::create_dir(p.join("Windows")).unwrap();
        assert!(err(p, &volume(p, "vfat")).contains("own disk"));
    }
}
