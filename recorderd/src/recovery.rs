//! Boot-time recovery after a power cut.
//!
//! 1. The `.mp4`s in the recording and low-resolution folders that can have been open at a
//!    cut are scanned: every box, and the media of the last fragments, the only ones a cut can
//!    have left unsynced ([`crate::mp4::parse::scan_tail`]). The `recover` command scans every
//!    clip ([`Scope`]) and reads all of it ([`crate::mp4::parse::scan`]). Clips are closed and
//!    synced at every rotation, so only the newest own clip set of each category can hold a
//!    damaged tail, and none after a clean stop ([`CleanMark`]). A full pass reads every clip
//!    on the card, which took 11–19 s before the first frame on the camera and would take
//!    minutes on a full card (CAMERA-ISSUES R12). A file with a complete init segment and a
//!    damaged, unreadable or partial tail is cut back to its last complete, checked fragment
//!    (`ftruncate` + sync). One with a read error further up is left alone.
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
//! On the camera (`run`) the pass is split so that it costs no recording time: a [`Snapshot`]
//! (directory listings only) and [`prepare`] (steps 2 and 3, renames only) run before the first
//! clip opens; [`repair`] (step 1) and step 4 run on a thread while recording, limited to the
//! files of the snapshot, so they never touch a clip or journal this run creates. A clean stop
//! before that thread has finished repairs the snapshot's clips itself before it writes the
//! [`CleanMark`], so a clip a cut left open is never hidden by the mark (README "Card recovery").
//!
//! Because clips are append-only fMP4, "finalising" needs nothing beyond the cut: there is no
//! index to rebuild.

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use dtt_core::media::{Category, ClipName, FolderKind};
use serde::{Deserialize, Serialize};

use crate::storage::ClipSet;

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

/// Whether the file at `path` is one of recorderd's clips ([`is_ours`]); false when it cannot
/// be read.
pub fn is_own_clip(path: &Path) -> bool {
    File::open(path)
        .and_then(|mut f| is_ours(&mut f))
        .unwrap_or(false)
}

/// Recovers one file in place, checking all of it ([`parse::scan`]). A file with a read error
/// ahead of its last fragments is left as it is, and the error returned.
pub fn recover_file(path: &Path) -> io::Result<FileOutcome> {
    recover_with(path, parse::scan).map(|(o, _)| o)
}

/// [`recover_file`] for a clip that a cut can have left open: checks the media of its last
/// fragments only ([`parse::scan_tail`]). With the layout the file now has; `None` for a file
/// that is not recorderd's or was deleted.
pub fn recover_tail(path: &Path) -> io::Result<(FileOutcome, Option<parse::Layout>)> {
    recover_with(path, parse::scan_tail)
}

fn recover_with(
    path: &Path,
    scan: fn(&mut File) -> io::Result<parse::Layout>,
) -> io::Result<(FileOutcome, Option<parse::Layout>)> {
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    if !is_ours(&mut f)? {
        return Ok((FileOutcome::Foreign, None));
    }
    let layout = scan(&mut f)?;
    if layout.init_len == 0 {
        drop(f);
        std::fs::remove_file(path)?;
        return Ok((FileOutcome::Deleted, None));
    }
    if layout.is_clean() {
        // A file that was written directly has clusters behind its end until it is closed
        // ([`crate::stage`]); a cut leaves them there. Setting the size it has frees them,
        // and changes nothing in any other file.
        let modified = f.metadata()?.modified()?;
        f.set_len(layout.file_len)?;
        f.set_modified(modified)?;
        return Ok((FileOutcome::Clean, Some(layout)));
    }
    f.set_len(layout.valid_len)?;
    f.sync_all()?;
    let outcome = FileOutcome::Truncated {
        from: layout.file_len,
        to: layout.valid_len,
        problem: layout.problem.clone().unwrap_or_default(),
    };
    Ok((outcome, Some(layout)))
}

/// Report of a card pass.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// Files scanned.
    pub scanned: u64,
    /// Clip files not scanned because they cannot have been open at a cut.
    pub skipped: u64,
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

/// Which clips a pass scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Every clip (the `recover` command).
    All,
    /// Only the clips that can have been open at a cut: per category, the newest own clip set
    /// by index and the own set holding the most recently modified clip, unless the category's
    /// newest set is the one the clean-stop mark names.
    OpenAtCut(Option<CleanMark>),
}

/// Written when recorderd stops with every clip closed and synced: the newest own clip set
/// per category at that moment. A category whose newest set is still that one has nothing
/// that can have been open at a cut; a new set (recorderd ran again, or another card) means
/// it is checked. The camera clock may be unset, so this goes by names, not times.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanMark {
    /// Category folder → base name of its newest own set.
    pub newest: BTreeMap<String, String>,
}

/// The clean-stop mark's file in the data directory.
pub const CLEAN_MARK: &str = "recorderd-clean.json";

/// The newest own clip set of each category by index (`sets` oldest index first, as
/// [`crate::storage::scan`] returns them).
fn newest_own_by_index<'a>(root: &Path, sets: &'a [ClipSet]) -> BTreeMap<String, &'a ClipSet> {
    let mut out = BTreeMap::new();
    for cat in Category::ALL {
        if let Some(s) = sets
            .iter()
            .rev()
            .filter(|s| s.category == cat)
            .find(|s| crate::storage::set_is_own(root, s))
        {
            out.insert(cat.folder().to_owned(), s);
        }
    }
    out
}

/// The mark for the card as it is now.
pub fn clean_mark_now(root: &Path) -> CleanMark {
    let sets = crate::storage::scan_names(root);
    CleanMark {
        newest: newest_own_by_index(root, &sets)
            .into_iter()
            .map(|(c, s)| (c, s.base.clone()))
            .collect(),
    }
}

/// Writes the clean-stop mark (atomically) for the card at `root`.
pub fn write_clean_mark(data_dir: &Path, root: &Path) -> io::Result<()> {
    let b = serde_json::to_vec(&clean_mark_now(root)).map_err(io::Error::other)?;
    let tmp = data_dir.join(format!(".{CLEAN_MARK}.tmp"));
    std::fs::write(&tmp, b)?;
    File::open(&tmp)?.sync_all()?;
    std::fs::rename(&tmp, data_dir.join(CLEAN_MARK))?;
    crate::sys::sync_dir(data_dir);
    Ok(())
}

/// Reads the clean-stop mark, `None` when there is none (the last stop was a cut or a crash).
pub fn read_clean_mark(data_dir: &Path) -> Option<CleanMark> {
    serde_json::from_slice(&std::fs::read(data_dir.join(CLEAN_MARK)).ok()?).ok()
}

/// The start-up pass: [`Scope::OpenAtCut`] with the data directory's clean-stop mark.
pub fn recover_at_start(root: &Path, data_dir: &Path) -> io::Result<Report> {
    recover_card_scoped(root, &Scope::OpenAtCut(read_clean_mark(data_dir)))
}

/// What is on the card before this run writes anything: the clip sets (names only, no sizes)
/// and the leftover temp files. Every later step of a recovery pass works from it, so a pass
/// that runs while recording never touches a file this run creates (README "Card recovery").
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Clip sets, oldest index first ([`crate::storage::scan_names`]).
    pub sets: Vec<ClipSet>,
    /// Leftover temp files (`.*.tmp`) in the clip folders, relative to the card root.
    pub temps: Vec<String>,
}

impl Snapshot {
    /// Lists the card: directory listings only, no `stat` and no file opened.
    pub fn take(root: &Path) -> Self {
        let mut temps = Vec::new();
        for cat in Category::ALL {
            for dir in crate::storage::camera_dirs() {
                let Ok(rd) = std::fs::read_dir(root.join(cat.folder()).join(&dir)) else {
                    continue;
                };
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') && name.ends_with(".tmp") {
                        temps.push(format!("{}/{dir}/{name}", cat.folder()));
                    }
                }
            }
        }
        Self {
            sets: crate::storage::scan_names(root),
            temps,
        }
    }

    /// The Incident journals (`.partial`) in the snapshot, relative to the card root.
    pub fn journals(&self) -> HashSet<String> {
        self.sets
            .iter()
            .flat_map(|s| s.files.iter())
            .filter(|f| f.ends_with(".partial"))
            .cloned()
            .collect()
    }
}

/// The quick part of a pass, run before recording starts: removes the snapshot's temp files
/// and completes half-done moves into `Event` (step 3; renames only). Returns the snapshot as
/// it is afterwards (taken again if anything moved).
pub fn prepare(root: &Path, snap: Snapshot, r: &mut Report) -> io::Result<Snapshot> {
    let mut dirs = HashSet::new();
    for t in &snap.temps {
        let p = root.join(t);
        if std::fs::remove_file(&p).is_ok() {
            r.temp_removed += 1;
            if let Some(d) = p.parent() {
                dirs.insert(d.to_owned());
            }
        }
    }
    for d in dirs {
        crate::sys::sync_dir(&d);
    }
    let moved = r.moved.len();
    complete_moves(root, &snap.sets, r);
    Ok(if r.moved.len() == moved {
        Snapshot {
            temps: Vec::new(),
            ..snap
        }
    } else {
        Snapshot {
            temps: Vec::new(),
            ..Snapshot::take(root)
        }
    })
}

/// The slow part of a pass (step 1): picks the snapshot's clips `scope` names and repairs
/// them. Safe to run while recording, and more than once at the same time (a repair is
/// idempotent; a file the loop deleted meanwhile is skipped).
///
/// A file that cannot be read or cut back is logged and left alone, and the others are still
/// repaired; the first such error is returned at the end, with everything else in `r`. The
/// clean stop writes no mark then, so the next start looks again.
pub fn repair(root: &Path, snap: &Snapshot, scope: &Scope, r: &mut Report) -> io::Result<()> {
    let check = match scope {
        Scope::All => None,
        Scope::OpenAtCut(mark) => Some(open_at_cut(root, &snap.sets, mark.as_ref())),
    };
    let mut touched = HashSet::new();
    let mut failed = None;
    // A set that is in Event as well is not checked: cutting a file under one of its names
    // back would take the clusters from under the other ([`crate::storage::moved_to_event`]).
    let sets = snap
        .sets
        .iter()
        .filter(|s| !crate::storage::moved_to_event(root, &snap.sets, s));
    for rel in sets.flat_map(|s| s.files.iter()) {
        let mut parts = rel.splitn(3, '/');
        let (Some(_cat), Some(dir), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let media = dir.starts_with(".s_") || !dir.starts_with('.');
        if !media || !name.to_ascii_lowercase().ends_with(".mp4") {
            continue;
        }
        if check.as_ref().is_some_and(|c| !c.contains(rel)) {
            r.skipped += 1;
            continue;
        }
        let p = root.join(rel);
        let outcome = match scope {
            Scope::All => recover_file(&p),
            Scope::OpenAtCut(_) => recover_tail(&p).map(|(o, _)| o),
        };
        let outcome = match outcome {
            Ok(o) => o,
            // Deleted by the loop (or by another pass) since the snapshot.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("recorderd: card recovery: {rel}: {e}");
                failed.get_or_insert(e);
                continue;
            }
        };
        r.scanned += 1;
        match outcome {
            FileOutcome::Clean => {}
            FileOutcome::Foreign => r.foreign += 1,
            FileOutcome::Truncated { from, to, .. } => r.truncated.push((rel.clone(), from, to)),
            FileOutcome::Deleted => {
                r.deleted.push(rel.clone());
                if let Some(d) = p.parent() {
                    touched.insert(d.to_owned());
                }
            }
        }
    }
    for d in touched {
        crate::sys::sync_dir(&d);
    }
    failed.map_or(Ok(()), Err)
}

/// Relative paths of the clips a [`Scope::OpenAtCut`] pass scans, among `sets`.
fn open_at_cut(root: &Path, sets: &[ClipSet], mark: Option<&CleanMark>) -> HashSet<String> {
    let by_index = newest_own_by_index(root, sets);
    let mut out = HashSet::new();
    for cat in Category::ALL {
        let folder = cat.folder();
        let Some(newest) = by_index.get(folder) else {
            continue;
        };
        if mark.and_then(|m| m.newest.get(folder)) == Some(&newest.base) {
            continue;
        }
        let mut pick = vec![*newest];
        // The most recently modified clip's set, in case the index wrapped.
        let latest = sets
            .iter()
            .filter(|s| s.category == cat)
            .flat_map(|s| s.files.iter().map(move |f| (s, f)))
            .filter(|(_, f)| f.to_ascii_lowercase().ends_with(".mp4"))
            .filter_map(|(s, f)| Some((std::fs::metadata(root.join(f)).ok()?.modified().ok()?, s)))
            .max_by_key(|(t, _)| *t)
            .map(|(_, s)| s);
        if let Some(s) = latest
            && s.base != newest.base
            && crate::storage::set_is_own(root, s)
        {
            pick.push(s);
        }
        out.extend(pick.into_iter().flat_map(|s| s.files.iter().cloned()));
    }
    out
}

/// Runs steps 1–3 on the card, scanning every clip.
pub fn recover_card(root: &Path) -> io::Result<Report> {
    recover_card_scoped(root, &Scope::All)
}

/// Runs steps 1–3 on the card, scanning the clips `scope` names ([`prepare`], then [`repair`]).
pub fn recover_card_scoped(root: &Path, scope: &Scope) -> io::Result<Report> {
    let mut r = Report::default();
    let snap = prepare(root, Snapshot::take(root), &mut r)?;
    repair(root, &snap, scope, &mut r)?;
    Ok(r)
}

/// Step 3: a clip index present in `Event` and also in a loop folder is moved to `Event`
/// with the type code already used there. Only recorderd's own sets: another recorder's
/// files are never moved. A file already gone (moved by the recorder itself) is skipped.
///
/// A file that Event has with content already is left where it is: after a cut in the middle
/// of the rename both names are on the same clusters, and a rename over one frees them
/// ([`crate::storage::moved_to_event`]). An empty one there is a rename that did not get far
/// enough. An error is logged and costs that file's move only, never the recording that waits
/// for this step.
fn complete_moves(root: &Path, sets: &[ClipSet], r: &mut Report) {
    for s in sets.iter().filter(|s| s.loopable()) {
        let Some(ev) = crate::storage::event_set(sets, s) else {
            continue;
        };
        // Cut after the thumbnails, which go first: no clip in Event yet to tell by.
        let has_clip = ev.files.iter().any(|f| f.ends_with(".mp4"));
        if !crate::storage::set_is_own(root, s)
            || (has_clip && !crate::storage::set_is_own(root, ev))
        {
            continue;
        }
        for f in &s.files {
            let (dir, name) = f.rsplit_once('/').expect("cat/dir/name");
            let dir = dir.split_once('/').map(|x| x.1).unwrap_or("");
            let new_name = format!("{}{}", ev.type_code, &name[2..]);
            let to = format!("Event/{dir}/{new_name}");
            let (a, b) = (root.join(f), root.join(&to));
            match std::fs::metadata(&b) {
                Ok(m) if m.len() == 0 => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => continue,
            }
            if let Some(parent) = b.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match crate::sys::rename(&a, &b) {
                Ok(()) => {
                    r.moved.push((f.clone(), to));
                    if let Err(e) = crate::sys::sync_renamed(&a, &b) {
                        eprintln!("recorderd: sync {}: {e}", b.display());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("recorderd: move {f}: {e}"),
            }
        }
    }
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

    /// The background pass works from the snapshot: a clip set created after it (this run's,
    /// being written) is never scanned, even when it is the newest on the card; the cut clip
    /// of the snapshot is; a file the loop deleted meanwhile is skipped.
    #[test]
    fn repair_never_touches_files_after_the_snapshot() {
        let root = tempdir("snapshot");
        let dir = root.join("Normal/Front");
        std::fs::create_dir_all(&dir).unwrap();
        let ftyp = crate::mp4::write::ftyp();
        // Last run: set 1 (cut while being created: no init segment) and set 2.
        let old = dir.join("NO20261218-090000-000001F.mp4");
        let cut = dir.join("NO20261218-090100-000002F.mp4");
        std::fs::write(&old, &ftyp[..8]).unwrap();
        std::fs::write(&cut, &ftyp[..8]).unwrap();
        let snap = Snapshot::take(&root);
        assert_eq!(crate::storage::next_index(&snap.sets), 3);
        // This run: set 3 opens (its first bytes on the card), and the loop deletes set 1.
        let new = dir.join("NO20261218-090200-000003F.mp4");
        std::fs::write(&new, &ftyp[..8]).unwrap();
        std::fs::remove_file(&old).unwrap();
        let mut r = Report::default();
        repair(&root, &snap, &Scope::OpenAtCut(None), &mut r).unwrap();
        assert_eq!(r.deleted, ["Normal/Front/NO20261218-090100-000002F.mp4"]);
        assert!(new.exists(), "this run's clip untouched");
        assert_eq!(std::fs::read(&new).unwrap(), &ftyp[..8]);
        // `All` (the recover command) with the old snapshot: still only snapshot files.
        let mut r = Report::default();
        repair(&root, &snap, &Scope::All, &mut r).unwrap();
        assert!(new.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One clip that cannot be read does not keep the others from being repaired, and the pass
    /// still says so at the end: the clean stop then writes no mark.
    #[test]
    fn repair_goes_on_after_a_clip_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempdir("unreadable");
        let ftyp = crate::mp4::write::ftyp();
        // The front has an init segment's first bytes only, the rear as well.
        let [front, back] = [
            "Front/NO20261218-090000-000001F",
            "Back/NO20261218-090000-000001B",
        ]
        .map(|n| root.join(format!("Normal/{n}.mp4")));
        for p in [&front, &back] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, &ftyp[..8]).unwrap();
        }
        let snap = Snapshot::take(&root);
        let first = root.join(&snap.sets[0].files[0]);
        std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o0)).unwrap();
        if File::open(&first).is_ok() {
            return; // root opens it
        }
        let mut r = Report::default();
        let e = repair(&root, &snap, &Scope::All, &mut r).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(r.deleted, [snap.sets[0].files[1].clone()]);
        assert!(first.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The quick steps remove the snapshot's temp files only, never one made after it (an
    /// atomic write of this run).
    #[test]
    fn prepare_removes_only_snapshot_temp_files() {
        let root = tempdir("prepare");
        let dir = root.join("Normal/.t_Front");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".old.jpg.tmp"), b"x").unwrap();
        let snap = Snapshot::take(&root);
        std::fs::write(dir.join(".new.jpg.tmp"), b"y").unwrap();
        let mut r = Report::default();
        prepare(&root, snap, &mut r).unwrap();
        assert_eq!(r.temp_removed, 1);
        assert!(!dir.join(".old.jpg.tmp").exists());
        assert!(dir.join(".new.jpg.tmp").exists());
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
