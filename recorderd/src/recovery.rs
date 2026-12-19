//! Boot-time recovery after a power cut.
//!
//! 1. Every `.mp4` in a recording or low-resolution folder is scanned
//!    ([`crate::mp4::parse::scan`]). A file with a complete init segment and a damaged or
//!    partial tail is cut back to its last complete, checked fragment (`ftruncate` + sync).
//!    A file without a complete init segment holds no playable video and is deleted.
//!    Only recorderd's own clips are touched: a file that does not start with recorderd's
//!    `ftyp` (or a prefix of it, a cut during create) is left alone and counted as foreign.
//!    Stock cardv writes the same names into the same folders, and its clips (`isom` `ftyp`,
//!    then `free`, `mdat`, `moov`) would otherwise read as having no init segment and be
//!    deleted (CAMERA-ISSUES R12).
//! 2. Leftover temp files (`.*.tmp`) from interrupted atomic writes are removed.
//! 3. Clip sets caught half-way through a move into `Event` (front moved, rear not) are
//!    completed.
//! 4. Incident journals are completed and signed ([`crate::incident::complete_pending`],
//!    called by the engine with the device key).
//!
//! Because clips are append-only fMP4, "finalising" needs nothing beyond the cut: there is no
//! index to rebuild.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use dtt_core::media::{Category, ClipName, FolderKind};
use serde::Serialize;

use crate::mp4::parse;

/// What happened to one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum FileOutcome {
    /// Already clean.
    Clean,
    /// Cut back from `from` to `to` bytes.
    Truncated {
        /// Old length.
        from: u64,
        /// New length.
        to: u64,
        /// Why the scan stopped.
        problem: String,
    },
    /// No complete init segment: deleted.
    Deleted,
    /// Not a recorderd clip (another recorder's file under the same name): left alone.
    Foreign,
}

/// Whether `f` starts with recorderd's `ftyp`, or with a prefix of it (a file cut while it
/// was being created, down to an empty one).
fn is_ours(f: &mut File) -> io::Result<bool> {
    let want = crate::mp4::write::ftyp();
    let mut head = Vec::with_capacity(want.len());
    f.by_ref().take(want.len() as u64).read_to_end(&mut head)?;
    Ok(want.starts_with(&head))
}

/// Recovers one file in place.
pub fn recover_file(path: &Path) -> io::Result<FileOutcome> {
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    if !is_ours(&mut f)? {
        return Ok(FileOutcome::Foreign);
    }
    let layout = parse::scan(&mut f)?;
    if layout.init_len == 0 {
        drop(f);
        std::fs::remove_file(path)?;
        return Ok(FileOutcome::Deleted);
    }
    if layout.is_clean() {
        return Ok(FileOutcome::Clean);
    }
    f.set_len(layout.valid_len)?;
    f.sync_all()?;
    Ok(FileOutcome::Truncated {
        from: layout.file_len,
        to: layout.valid_len,
        problem: layout.problem.unwrap_or_default(),
    })
}

/// Report of a card pass.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// Files scanned.
    pub scanned: u64,
    /// Files cut back: (path, from, to).
    pub truncated: Vec<(String, u64, u64)>,
    /// Files deleted (no init segment).
    pub deleted: Vec<String>,
    /// Files left alone because they are not recorderd clips (stock cardv clips).
    pub foreign: u64,
    /// Temp files removed.
    pub temp_removed: u64,
    /// Files moved to complete a half-done move into Event: (from, to).
    pub moved: Vec<(String, String)>,
}

/// Runs steps 1–3 on the card.
pub fn recover_card(root: &Path) -> io::Result<Report> {
    let mut r = Report::default();
    for cat in Category::ALL {
        for dir in crate::storage::camera_dirs() {
            let d = root.join(cat.folder()).join(&dir);
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut touched = false;
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let p = e.path();
                if name.starts_with('.') && name.ends_with(".tmp") {
                    if std::fs::remove_file(&p).is_ok() {
                        r.temp_removed += 1;
                        touched = true;
                    }
                    continue;
                }
                let media = dir.starts_with(".s_") || !dir.starts_with('.');
                if !media || !name.to_ascii_lowercase().ends_with(".mp4") {
                    continue;
                }
                r.scanned += 1;
                let rel = format!("{}/{dir}/{name}", cat.folder());
                match recover_file(&p)? {
                    FileOutcome::Clean => {}
                    FileOutcome::Foreign => r.foreign += 1,
                    FileOutcome::Truncated { from, to, .. } => r.truncated.push((rel, from, to)),
                    FileOutcome::Deleted => {
                        r.deleted.push(rel);
                        touched = true;
                    }
                }
            }
            if touched {
                crate::sys::sync_dir(&d);
            }
        }
    }
    complete_moves(root, &mut r)?;
    Ok(r)
}

/// Step 3: a clip index present in `Event` and also in a loop folder is moved to `Event`
/// with the type code already used there.
fn complete_moves(root: &Path, r: &mut Report) -> io::Result<()> {
    let sets = crate::storage::scan(root);
    let events: Vec<&crate::storage::ClipSet> = sets
        .iter()
        .filter(|s| s.category == Category::Event)
        .collect();
    for s in sets.iter().filter(|s| s.loopable()) {
        let Some(ev) = events
            .iter()
            .find(|e| e.index == s.index && e.base[2..] == s.base[2..])
        else {
            continue;
        };
        for f in &s.files {
            let (dir, name) = f.rsplit_once('/').expect("cat/dir/name");
            let dir = dir.split_once('/').map(|x| x.1).unwrap_or("");
            let new_name = format!("{}{}", ev.type_code, &name[2..]);
            let to = format!("Event/{dir}/{new_name}");
            if let Some(parent) = root.join(&to).parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(root.join(f), root.join(&to))?;
            r.moved.push((f.clone(), to));
        }
    }
    Ok(())
}

/// Whether a relative path is a clip file recorderd writes (`.mp4` in a recording or
/// low-resolution folder).
pub fn is_clip_path(rel: &str) -> bool {
    matches!(
        dtt_core::media::MediaPath::parse(rel),
        Some(dtt_core::media::MediaPath::Recording { kind: FolderKind::Recording | FolderKind::LowRes, ref name, .. })
            if ClipName::parse(name).is_ok()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The head of a stock cardv clip: `isom` `ftyp`, then `free` and `mdat` (its `moov`
    /// comes last).
    fn stock_clip() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&[0, 0, 0, 0x1c]);
        b.extend_from_slice(b"ftypisom");
        b.extend_from_slice(&[0, 0, 2, 0]);
        b.extend_from_slice(b"isomiso2mp41");
        b.extend_from_slice(&[0, 0, 0, 16]);
        b.extend_from_slice(b"free");
        b.extend_from_slice(&[0; 8]);
        b.extend_from_slice(&[0, 0, 0, 24]);
        b.extend_from_slice(b"mdat");
        b.extend_from_slice(&[0x5a; 16]);
        b
    }

    fn tempdir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("recovery-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn stock_cardv_clips_are_left_alone() {
        let root = tempdir("stock");
        let dir = root.join("Normal/Front");
        std::fs::create_dir_all(&dir).unwrap();
        let stock = dir.join("NO20261219-120833-082750F.mp4");
        std::fs::write(&stock, stock_clip()).unwrap();
        assert_eq!(recover_file(&stock).unwrap(), FileOutcome::Foreign);
        let r = recover_card(&root).unwrap();
        assert_eq!((r.scanned, r.foreign), (1, 1));
        assert!(r.deleted.is_empty() && r.truncated.is_empty());
        assert_eq!(std::fs::read(&stock).unwrap(), stock_clip());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn own_clips_cut_during_create_are_still_deleted() {
        let root = tempdir("own");
        let ftyp = crate::mp4::write::ftyp();
        for n in [0, 1, 8, ftyp.len()] {
            let p = root.join(format!("cut-{n}.mp4"));
            std::fs::write(&p, &ftyp[..n]).unwrap();
            assert_eq!(
                recover_file(&p).unwrap(),
                FileOutcome::Deleted,
                "cut at {n}"
            );
            assert!(!p.exists());
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
