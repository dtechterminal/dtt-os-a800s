//! SD-card layout, the clip index, loop deletion and write-latency monitoring.
//!
//! Folders are CONTRACTS "Storage": `<Category>/<Front|Back>`, low-resolution companions in
//! `.s_<Camera>`, thumbnails in `.t_<Camera>`, Incident hashes in `.h_<Camera>`. Names come
//! from `dtt_core::media::ClipName`.
//!
//! Loop rule: before each clip set and after every fragment batch, while free space is below
//! [`LoopPolicy::need`] (a 64 MB floor plus room for the next clip set at the measured bit
//! rate), the oldest deletable clip set goes, with all its companions. Deletable means a loop
//! category (`Normal`, `Parking`, `Lapse`), no file of the set open, and not protected. Event
//! (`EV`, and `MK` from an earlier version) and Photo are never deleted by the loop; when only they are left, `loop_ok`
//! turns false and recording stops at the floor instead of overwriting evidence.
//!
//! Stock cardv writes the same names into the same folders. Its clips (anything that is not
//! recorderd's own fMP4, [`set_is_own`]) are loop footage only in `Normal`, where the loop
//! deletes them oldest first as cardv does; in every other folder they are never deleted
//! (CAMERA-ISSUES R12).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};

use dtt_core::media::{Camera, Category, ClipName, FolderKind, camera_folder};

use crate::hal::{Space, Storage};

/// The floor below which nothing new is started (also the `sd.free_bytes` push step, API.md
/// §5.1).
pub const FLOOR_BYTES: u64 = 64 << 20;

/// SD write latency above which the card counts as slow (camweb's `SD_LATENCY_LIMIT_MS`),
/// for writes that do not sync. A write that syncs waits for everything since the last sync
/// (2 s of 4K, about 11 MB) and is judged by [`BUSY_SLOW`] instead.
pub const SLOW_MS: f64 = 200.0;

/// Share of the last [`BUSY_WINDOW_US`] spent writing above which the card counts as slow: it
/// no longer keeps up with comfortable headroom (sw1 at 4K: one sync of about 600 ms every 2 s
/// read as "slow" by the p95 alone, a false `slow_writes` warning in every 4K boot).
pub const BUSY_SLOW: f64 = 0.5;
/// The busy-share window.
pub const BUSY_WINDOW_US: u64 = 10_000_000;

/// Every folder kind under a category, for each camera.
pub fn camera_dirs() -> Vec<String> {
    let mut v = Vec::new();
    for cam in [Camera::Front, Camera::Rear] {
        for k in [
            FolderKind::Recording,
            FolderKind::LowRes,
            FolderKind::Thumbnail,
            FolderKind::Hashes,
        ] {
            v.push(camera_folder(k, cam));
        }
    }
    v
}

/// One clip set on the card: every file sharing a base name in one category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSet {
    /// Category folder.
    pub category: Category,
    /// Name without camera letter and extension.
    pub base: String,
    /// Index.
    pub index: u32,
    /// Type code.
    pub type_code: String,
    /// Files, relative to the SD root.
    pub files: Vec<String>,
    /// Total bytes.
    pub bytes: u64,
}

impl ClipSet {
    /// Clip id.
    pub fn id(&self) -> String {
        format!("{}/{}", self.category.folder(), self.base)
    }

    /// Whether the loop may delete it, if it is recorderd's own.
    pub fn loopable(&self) -> bool {
        matches!(
            self.category,
            Category::Normal | Category::Parking | Category::Lapse
        ) && !matches!(self.type_code.as_str(), "EV" | "MK")
    }

    /// Whether the loop may delete it, given whether it is recorderd's own: another
    /// recorder's clips go only from the `Normal` loop folders.
    pub fn deletable(&self, own: bool) -> bool {
        self.loopable() && (own || self.category == Category::Normal)
    }
}

/// Whether a clip set is recorderd's own: it holds at least one `.mp4` and every `.mp4` of it
/// starts with recorderd's `ftyp` ([`crate::recovery::is_own_clip`]). A set of sidecars or
/// pictures only counts as foreign.
pub fn set_is_own(root: &Path, set: &ClipSet) -> bool {
    let mut mp4s = set
        .files
        .iter()
        .filter(|f| f.to_ascii_lowercase().ends_with(".mp4"))
        .peekable();
    mp4s.peek().is_some() && mp4s.all(|f| crate::recovery::is_own_clip(&root.join(f)))
}

/// Parses a sidecar or media name back to its clip name: `X.mp4`, `XF.jpg` (thumbnail),
/// `X.mp4.manifest.json`/`.sig`/`.partial`.
fn clip_of(name: &str) -> Option<ClipName> {
    let n = name
        .strip_suffix(".manifest.json")
        .or_else(|| name.strip_suffix(".manifest.sig"))
        .or_else(|| name.strip_suffix(".manifest.partial"))
        .unwrap_or(name);
    ClipName::parse(n).ok()
}

/// Lists every clip set on the card, oldest index first, with sizes.
pub fn scan(root: &Path) -> Vec<ClipSet> {
    scan_inner(root, true)
}

/// [`scan`] without sizes (`bytes` 0): directory listings only, no `stat` per file. On the
/// card's FAT every `stat` is a linear search of its folder, so a full [`scan`] of about 1,300
/// clips costs on the order of a second cold; this is what the start-up path uses (the next
/// clip index, the recovery snapshot).
pub fn scan_names(root: &Path) -> Vec<ClipSet> {
    scan_inner(root, false)
}

/// Bytes held by protected clips, as [`protected_bytes`] of a [`scan`], but sizing only the
/// files of protected sets (the loop folders, nearly all of the card, are only listed).
pub fn protected_bytes_on(root: &Path) -> u64 {
    scan_names(root)
        .iter()
        .filter(|s| !s.loopable())
        .flat_map(|s| s.files.iter())
        .filter_map(|f| std::fs::metadata(root.join(f)).ok())
        .map(|m| m.len())
        .sum()
}

fn scan_inner(root: &Path, sizes: bool) -> Vec<ClipSet> {
    let mut sets: BTreeMap<(String, String), ClipSet> = BTreeMap::new();
    for cat in Category::ALL {
        for dir in camera_dirs() {
            let Ok(rd) = std::fs::read_dir(root.join(cat.folder()).join(&dir)) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Some(c) = clip_of(&name) else { continue };
                let bytes = if sizes {
                    e.metadata().map(|m| m.len()).unwrap_or(0)
                } else {
                    0
                };
                let base = c.base();
                let s = sets
                    .entry((cat.folder().to_owned(), base.clone()))
                    .or_insert_with(|| ClipSet {
                        category: cat,
                        base,
                        index: c.index,
                        type_code: c.type_code.clone(),
                        files: Vec::new(),
                        bytes: 0,
                    });
                s.files.push(format!("{}/{dir}/{name}", cat.folder()));
                s.bytes += bytes;
            }
        }
    }
    let mut v: Vec<ClipSet> = sets.into_values().collect();
    v.sort_by_key(|s| s.index);
    v
}

/// The next clip index: one past the highest on the card (0 after 999999).
pub fn next_index(sets: &[ClipSet]) -> u32 {
    sets.iter()
        .map(|s| s.index)
        .max()
        .map_or(1, |i| (i + 1) % 1_000_000)
}

/// Bytes held by protected clips (`sd.protected_bytes`).
pub fn protected_bytes(sets: &[ClipSet]) -> u64 {
    sets.iter().filter(|s| !s.loopable()).map(|s| s.bytes).sum()
}

/// Loop settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopPolicy {
    /// Floor (64 MB).
    pub floor_bytes: u64,
    /// Clip length.
    pub clip_us: u64,
}

impl LoopPolicy {
    /// Free space wanted before writing on: the floor plus 1.5 clip sets at `bytes_per_s`.
    pub fn need(&self, bytes_per_s: f64) -> u64 {
        self.floor_bytes + (bytes_per_s * self.clip_us as f64 / 1e6 * 1.5) as u64
    }
}

/// What a loop pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopOutcome {
    /// Clip ids deleted.
    pub deleted: Vec<String>,
    /// Bytes freed.
    pub freed: u64,
    /// Free space afterwards.
    pub free_bytes: u64,
    /// The target was reached.
    pub ok: bool,
    /// Nothing deletable was left (only protected clips or open files).
    pub exhausted: bool,
}

/// Deletes oldest loopable clip sets until `need` bytes are free. `open` holds the paths
/// (relative) of files being written; a set containing one is skipped.
pub fn make_room(
    storage: &dyn Storage,
    need: u64,
    open: &HashSet<String>,
) -> io::Result<LoopOutcome> {
    let mut out = LoopOutcome::default();
    let mut space = storage.space()?;
    if space.free_bytes >= need {
        out.ok = true;
        out.free_bytes = space.free_bytes;
        return Ok(out);
    }
    let root = storage.root().to_owned();
    for set in scan(&root) {
        if space.free_bytes >= need {
            break;
        }
        if !set.loopable() || set.files.iter().any(|f| open.contains(f)) {
            continue;
        }
        // Ownership is read only where it decides (a file header per clip).
        if set.category != Category::Normal && !set.deletable(set_is_own(&root, &set)) {
            continue;
        }
        let mut dirs = HashSet::new();
        for f in &set.files {
            let p = root.join(f);
            if std::fs::remove_file(&p).is_ok()
                && let Some(d) = p.parent()
            {
                dirs.insert(d.to_owned());
            }
        }
        for d in dirs {
            crate::sys::sync_dir(&d);
        }
        out.freed += set.bytes;
        out.deleted.push(set.id());
        space = storage.space()?;
    }
    out.free_bytes = space.free_bytes;
    out.ok = space.free_bytes >= need;
    out.exhausted = !out.ok;
    Ok(out)
}

/// Rolling p95 of fragment write latency (`sd.write_latency_ms`), and the share of time spent
/// writing (what decides `slow`).
#[derive(Debug, Clone)]
pub struct LatencyMonitor {
    samples: VecDeque<f64>,
    cap: usize,
    /// `(at_us, ms, synced)` over the last [`BUSY_WINDOW_US`].
    busy: VecDeque<(u64, f64, bool)>,
}

impl Default for LatencyMonitor {
    fn default() -> Self {
        Self::new(64)
    }
}

impl LatencyMonitor {
    /// Keeps the last `cap` samples.
    pub fn new(cap: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(cap),
            cap,
            busy: VecDeque::new(),
        }
    }

    /// Adds one write's latency.
    pub fn push(&mut self, ms: f64) {
        if self.samples.len() == self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(ms);
    }

    /// p95 (nearest rank), 0 with no samples.
    pub fn p95(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mut v: Vec<f64> = self.samples.iter().copied().collect();
        v.sort_by(f64::total_cmp);
        let rank = ((0.95 * v.len() as f64).ceil() as usize).clamp(1, v.len());
        v[rank - 1]
    }

    /// Adds one write that took `ms` and ended at `at_us`; `synced` if it waited for a sync.
    pub fn record(&mut self, ms: f64, at_us: u64, synced: bool) {
        self.push(ms);
        self.busy.push_back((at_us, ms, synced));
        while self
            .busy
            .front()
            .is_some_and(|&(t, _, _)| t + BUSY_WINDOW_US < at_us)
        {
            self.busy.pop_front();
        }
    }

    /// Share of the window spent writing (0 before a full second of samples).
    pub fn busy_share(&self) -> f64 {
        let (Some(first), Some(last)) = (self.busy.front(), self.busy.back()) else {
            return 0.0;
        };
        let span_us = last.0.saturating_sub(first.0).max(1_000_000);
        let ms: f64 = self.busy.iter().map(|b| b.1).sum();
        ms * 1000.0 / span_us as f64
    }

    /// The card is slow: writes took more than [`BUSY_SLOW`] of the recent time, or writes
    /// that do not sync are slow themselves (p95 above [`SLOW_MS`]). With only [`push`]ed
    /// samples (no times), the p95 of all decides.
    ///
    /// [`push`]: LatencyMonitor::push
    pub fn slow(&self) -> bool {
        if self.busy.is_empty() {
            return self.p95() > SLOW_MS;
        }
        let mut plain: Vec<f64> = self.busy.iter().filter(|b| !b.2).map(|b| b.1).collect();
        plain.sort_by(f64::total_cmp);
        let p95 = plain
            .get(((0.95 * plain.len() as f64).ceil() as usize).saturating_sub(1))
            .copied()
            .unwrap_or(0.0);
        self.busy_share() > BUSY_SLOW || p95 > SLOW_MS
    }
}

/// The smallest quota the loop works in: the floor plus 2.5 clip sets of `set_bytes` (one set
/// being written, one closed, room for the next). Below it the loop has nothing to delete
/// before the card is full and recording stops (CAMERA-ISSUES R17).
pub fn min_quota(set_bytes: u64) -> u64 {
    FLOOR_BYTES + set_bytes.saturating_mul(5) / 2
}

/// A quota in bytes shared between threads; 0 is none.
#[derive(Debug, Default)]
pub struct Quota(std::sync::atomic::AtomicU64);

impl Quota {
    /// A quota of `bytes` (`None`: no quota).
    pub fn new(bytes: Option<u64>) -> Self {
        Self(std::sync::atomic::AtomicU64::new(bytes.unwrap_or(0)))
    }

    /// The quota, if any.
    pub fn get(&self) -> Option<u64> {
        match self.0.load(std::sync::atomic::Ordering::Relaxed) {
            0 => None,
            q => Some(q),
        }
    }

    /// Raises a quota to at least `bytes`; no quota stays none.
    pub fn raise(&self, bytes: u64) {
        // Set once at the start, never cleared: no quota stays none.
        if self.get().is_some() {
            self.0
                .fetch_max(bytes, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// `space` capped by the quota, `used` being what the root holds (asked only with a quota).
    pub fn cap(&self, space: Space, used: impl FnOnce() -> u64) -> Space {
        match self.get() {
            Some(q) => quota_space(space, q, used()),
            None => space,
        }
    }
}

/// The real card: statvfs on the mount point, optionally capped by a quota.
pub struct CardStorage {
    root: PathBuf,
    quota: Quota,
}

impl CardStorage {
    /// `/mnt/mmc` on the camera.
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            quota: Quota::default(),
        }
    }

    /// Reports at most `bytes` of capacity, counting what is under the root as used: the loop
    /// then works on a nearly full test folder (`/mnt/mmc/dtt-test/<run>`) without filling the
    /// owner's card (docs/RECORDERD-VALIDATION.md, `--sd-quota-mb`).
    pub fn with_quota(mut self, bytes: u64) -> Self {
        self.quota = Quota::new(Some(bytes));
        self
    }
}

/// `space` capped by a quota of which `used` bytes are taken.
fn quota_space(space: Space, quota: u64, used: u64) -> Space {
    Space {
        total_bytes: space.total_bytes.min(quota),
        free_bytes: space.free_bytes.min(quota.saturating_sub(used)),
    }
}

impl Storage for CardStorage {
    fn root(&self) -> &Path {
        &self.root
    }

    fn space(&self) -> io::Result<Space> {
        let (total_bytes, free_bytes) = crate::sys::statvfs(&self.root)?;
        let space = Space {
            total_bytes,
            free_bytes,
        };
        Ok(self.quota.cap(space, || dir_bytes(&self.root)))
    }

    fn quota(&self) -> Option<u64> {
        self.quota.get()
    }

    fn raise_quota(&self, bytes: u64) {
        self.quota.raise(bytes);
    }

    fn mounted(&self) -> bool {
        match std::fs::read_to_string("/proc/mounts") {
            Ok(m) => mounted_in(&m, &self.root),
            Err(_) => self.root.is_dir(),
        }
    }
}

/// The card's mount, watched once a second: a card mounted after the start (the mdev hook in a
/// recorder switch boot, G8) becomes [`crate::hal::PmuEvent::SdInserted`], an unmount
/// `SdRemoved`. `mounted` is asked, `send` told of each change; returns when `stop` is set or
/// `send` fails (the engine has gone).
pub fn watch_card(
    mut mounted: impl FnMut() -> bool,
    mut send: impl FnMut(crate::hal::PmuEvent) -> bool,
    stop: &std::sync::atomic::AtomicBool,
    every: std::time::Duration,
) {
    let mut was = mounted();
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        std::thread::sleep(every);
        let now = mounted();
        if now != was {
            let e = if now {
                crate::hal::PmuEvent::SdInserted
            } else {
                crate::hal::PmuEvent::SdRemoved
            };
            if !send(e) {
                return;
            }
            was = now;
        }
    }
}

/// Whether `root` is a mount point other than `/`, or a directory inside one: the lab runs
/// record into `/mnt/mmc/dtt-test/<run>` on the owner's card, never the card root.
fn mounted_in(mounts: &str, root: &Path) -> bool {
    let mount = mounts
        .lines()
        .filter_map(|l| l.split(' ').nth(1))
        .map(Path::new)
        .filter(|m| root.starts_with(m))
        .max_by_key(|m| m.components().count());
    match mount {
        Some(m) if m == root => true,
        Some(m) if m != Path::new("/") => root.is_dir(),
        _ => false,
    }
}

/// Recursive size of a directory.
pub fn dir_bytes(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            _ => e.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_caps_the_reported_space() {
        let card = Space {
            total_bytes: 64 << 30,
            free_bytes: 10 << 30,
        };
        let s = quota_space(card, 1 << 30, 900 << 20);
        assert_eq!((s.total_bytes, s.free_bytes), (1 << 30, 124 << 20));
        // Over the quota: nothing free.
        assert_eq!(quota_space(card, 1 << 30, 2 << 30).free_bytes, 0);
        // A card fuller than the quota allows: the card's own free space.
        let full = Space {
            total_bytes: 64 << 30,
            free_bytes: 10 << 20,
        };
        assert_eq!(quota_space(full, 1 << 30, 0).free_bytes, 10 << 20);
    }

    #[test]
    fn a_card_mounted_or_unmounted_later_is_reported_once_each_way() {
        use crate::hal::PmuEvent;
        use std::sync::atomic::AtomicBool;
        let states = std::cell::RefCell::new(vec![false, false, true, true, false].into_iter());
        let stop = AtomicBool::new(false);
        let mut seen = Vec::new();
        watch_card(
            || match states.borrow_mut().next() {
                Some(m) => m,
                None => {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    false
                }
            },
            |e| {
                seen.push(e);
                true
            },
            &stop,
            std::time::Duration::ZERO,
        );
        assert_eq!(seen, vec![PmuEvent::SdInserted, PmuEvent::SdRemoved]);
    }

    #[test]
    fn card_subdirectories_count_as_mounted() {
        let mounts = "ubi0:rootfs / ubifs rw 0 0\n/dev/mmcblk0p1 /mnt/mmc vfat rw 0 0\n";
        assert!(mounted_in(mounts, Path::new("/mnt/mmc")));
        // A directory of the root file system is not a card, even below /mnt.
        assert!(!mounted_in(mounts, Path::new("/mnt/other")));
        assert!(!mounted_in(
            "ubi0:rootfs / ubifs rw 0 0\n",
            Path::new("/mnt/mmc")
        ));
        // Inside the card: mounted when the directory exists.
        let tmp = std::env::temp_dir();
        let m = format!("/dev/x {} tmpfs rw 0 0\n", tmp.display());
        assert!(mounted_in(&m, &tmp.join(".")));
        assert!(!mounted_in(&m, &tmp.join("no-such-dir-recorderd")));
    }

    #[test]
    fn p95() {
        let mut m = LatencyMonitor::new(20);
        for i in 1..=20 {
            m.push(f64::from(i));
        }
        assert_eq!(m.p95(), 19.0);
        m.push(500.0);
        assert_eq!(m.p95(), 20.0);
        for _ in 0..5 {
            m.push(500.0);
        }
        assert!(m.slow());
    }

    #[test]
    fn a_sync_every_2_s_is_not_slow_but_a_busy_card_is() {
        // sw1 at 4K: three streams write 1 s fragments, the front syncs every second one in
        // about 600 ms, the others in a few ms. p95 600 ms, yet the card keeps up easily.
        let mut m = LatencyMonitor::default();
        let mut t = 0;
        for s in 0..30u64 {
            t = s * 1_000_000;
            m.record(if s % 2 == 1 { 600.0 } else { 15.0 }, t, s % 2 == 1);
            m.record(3.0, t + 10_000, false);
            m.record(4.0, t + 20_000, false);
        }
        assert!(m.p95() > SLOW_MS);
        assert!(m.busy_share() < 0.4, "{}", m.busy_share());
        assert!(!m.slow());
        // Writes that do not sync, slow themselves.
        let mut slow_plain = m.clone();
        for k in 0..20 {
            slow_plain.record(250.0, t + 1_000_000 + k * 100_000, false);
        }
        assert!(slow_plain.slow());
        // Writing most of the time.
        for s in 31..45u64 {
            m.record(800.0, s * 1_000_000, true);
        }
        assert!(m.busy_share() > BUSY_SLOW);
        assert!(m.slow());
    }
}
