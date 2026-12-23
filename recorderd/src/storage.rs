//! SD-card layout, the clip index, loop deletion and write-latency monitoring.
//!
//! Folders are CONTRACTS "Storage": `<Category>/<Front|Back>`, low-resolution companions in
//! `.s_<Camera>`, thumbnails in `.t_<Camera>`, Incident hashes in `.h_<Camera>`. Names come
//! from `dtt_core::media::ClipName`.
//!
//! Loop rule: before each clip set and every 10 s, while free space is below
//! [`LoopPolicy::need`] (a 64 MB floor plus room for the next clip set at the measured bit
//! rate), the oldest deletable clip set goes, with all its companions. Deletable means a loop
//! category (`Normal`, `Parking`, `Lapse`), no file of the set open, and not protected. Event
//! (`EV`, and `MK` from an earlier version) and Photo are never deleted by the loop; when only they are left, `loop_ok`
//! turns false and recording stops at the floor instead of overwriting evidence.
//!
//! The reserve: beyond `need` the loop works toward 5 % of the card free ([`reserve_of`]),
//! one clip set a pass (the owner's decision, 21 Dec 2026). With only `need` free a 119 GB
//! card ran about 99.6 % full: a new clip has only the gaps the last deleted ones left to go
//! into. What the reserve gains on that card is still to be measured. The reserve is a wish,
//! not a limit: `loop_ok`, the `low_space` event and the stop at the floor are judged against
//! `need` alone, so a card whose protected clips leave less than 5 % free records on.
//!
//! The reserve never takes the loop's last minutes. A set goes for it only while at least
//! [`RESERVE_KEEPS_US`] of closed loop footage stays behind, counted in clip sets from the
//! listing the pass has anyway ([`reserve_keeps`]). Without that rule a card whose Event
//! clips, photos and other files leave less than 5 % free lost every loop clip set as soon
//! as it closed (the review's example: 5 GB left to the loop on a 119 GB card, where the
//! loop with `need` alone had some 4.5 GB of footage). It held at most one closed set, and
//! after a power cut the next start deleted the minutes before the cut, a set every 10 s.
//! On such a card the loop now holds its ten minutes and stays short of the reserve; the
//! pass says so ([`LoopOutcome::reserve_blocked`]) and the engine writes it down once.
//!
//! A pass ([`make_room`]) reads the card's space and, only when something is to delete, lists
//! the clip folders by name. It sizes no file: on FAT a `stat` is a linear search of the
//! file's folder, on the order of a second cold for the 1,300 clips of a full card, and
//! every fragment queued for the card waits behind a pass (one took 10.9 s while another
//! process wrote to the card, ACCEPT run of 21 Dec 2026; the listing's share of that was not
//! measured). What a deletion freed is read from the card's free space instead. It opens a
//! file only where ownership decides: the first bytes of a clip in `Parking` or `Lapse`
//! ([`set_is_own`]), never of one in `Normal`.
//!
//! Stock cardv writes the same names into the same folders. Its clips (anything that is not
//! recorderd's own fMP4, [`set_is_own`]) are loop footage only in `Normal`, where the loop
//! deletes them oldest first as cardv does; in every other folder they are never deleted
//! (CAMERA-ISSUES R12).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dtt_core::media::{Camera, Category, ClipName, FolderKind, camera_folder};

use crate::hal::{Space, Storage};
use crate::writer::Writeback;

/// The floor below which nothing new is started (also the `sd.free_bytes` push step, API.md
/// §5.1).
pub const FLOOR_BYTES: u64 = 64 << 20;

/// SD write latency above which the card counts as slow (camweb's `SD_LATENCY_LIMIT_MS`),
/// for writes that do not sync. A write that syncs waits for everything since the last sync
/// (2 s of 4K, about 11 MB) and is judged by the share of time spent writing instead
/// ([`busy_slow`]); so is one that waited for the card between its slices (paced
/// write-back).
pub const SLOW_MS: f64 = 200.0;

/// Share of the last [`BUSY_WINDOW_US`] spent writing above which the card counts as slow
/// while the write-back is left to the kernel ([`Writeback::Kernel`]): it no longer keeps up
/// with comfortable headroom (sw1 at 4K: one sync of about 600 ms every 2 s read as "slow"
/// by the p95 alone, a false `slow_writes` warning in every 4K boot).
///
/// The card writer waits for the card only in an `fdatasync` there. What the kernel wrote
/// out by itself between two syncs (dirty pages above its background limit) it never waits
/// for, so in a loop clip, which syncs every second fragment, the share can be less than
/// the time the card needs. While every fragment syncs (a protected clip set) it is all of
/// that time, and one half is then a card twice as fast as the recording needs. The ACCEPT
/// run of 21 Dec 2026 without load (front only, 35 Mbit/s, no frame dropped by the
/// recorder) had such a card: over the two windows in which every fragment synced the card
/// writer was busy 0.47 and 0.55 of the time, and the four statuses taken there said
/// `slow`; the two taken with no Event clip open said `ok`. This arm is the recorder of
/// before S15 and is left as it was.
pub const BUSY_SLOW: f64 = 0.5;

/// The same line while the card writer paces the write-back ([`Writeback::Paced`]).
///
/// There every fragment's `write` waits for the card to take the megabytes before it,
/// whether it syncs or not, so the share of time spent writing is the share of time the
/// card needs for the recording, its duty, in a loop clip too. [`BUSY_SLOW`] would call a
/// card slow that is twice as fast as the recording needs, in every clip. The card of the
/// run above (119 GB, 98 % full) is about that: 4.43 MB/s took 0.47 to 0.55 of the card
/// writer's time and no frame was dropped. Estimates with every stream at its default
/// ceiling all the time (45 and 12 Mbit/s and 1 Mbit/s for each low-resolution stream,
/// 7.4 MB/s), not measurements: 0.8 to 0.9 on that card if its time goes with the bytes
/// (less if part of it goes with the syncs, of which a loop clip has half as many), and
/// 0.6 on a card that takes 12.5 MB/s.
///
/// Nine tenths is where the card stops keeping up with any headroom: less than a tenth of
/// its time is to spare, what a stall left in the card writer's queue drains nine times
/// slower than it came, and at 1.0 the queue only grows until GOPs are dropped. The line
/// is not higher because a card writer that is behind does other card work too (the loop's
/// pass, a new clip set's files, journal lines), which is not in the share: it reads a few
/// hundredths under 1 then. A stall the card needs most of the window to make up for reads
/// as slow until the backlog is gone (by the model in the tests: 5 s at a duty of 0.6, and
/// already 1 s at 0.8, where each second of stall takes four more to drain).
pub const PACED_BUSY_SLOW: f64 = 0.9;

/// The busy-share window.
pub const BUSY_WINDOW_US: u64 = 10_000_000;

/// The share of the last [`BUSY_WINDOW_US`] spent writing above which the card counts as
/// slow, by who paces the write-back: [`PACED_BUSY_SLOW`] or [`BUSY_SLOW`].
pub fn busy_slow(writeback: Writeback) -> f64 {
    match writeback {
        Writeback::Paced => PACED_BUSY_SLOW,
        Writeback::Kernel => BUSY_SLOW,
    }
}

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

    /// Whether `id` is its [`ClipSet::id`].
    pub fn is(&self, id: &str) -> bool {
        id.split_once('/') == Some((self.category.folder(), &self.base))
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
    mp4s.peek().is_some()
        && mp4s.all(|f| {
            HEADS.with(|n| n.set(n.get() + 1));
            crate::recovery::is_own_clip(&root.join(f))
        })
}

/// The Event set the loop set `s` was moved to, or is being moved to: the same index and time.
pub fn event_set<'a>(sets: &'a [ClipSet], s: &ClipSet) -> Option<&'a ClipSet> {
    sets.iter()
        .find(|e| e.category == Category::Event && e.index == s.index && e.base[2..] == s.base[2..])
}

/// Whether Event holds a file with content for the loop set `s`. A power cut in the middle of
/// a move leaves a file with two names on the same clusters ([`crate::sys::sync_renamed`]), and
/// removing or cutting either one frees the clusters of both. The loop leaves such a set alone:
/// it holds no space of its own.
pub fn moved_to_event(root: &Path, sets: &[ClipSet], s: &ClipSet) -> bool {
    s.loopable()
        && event_set(sets, s).is_some_and(|e| {
            e.files
                .iter()
                .any(|f| size_of(std::fs::metadata(root.join(f))) != Some(0))
        })
}

/// The other names of `files` (all of one set): the file of the same camera folder, index and
/// time in Event for one in a loop folder, and the other way round. A cut in the middle of a
/// move leaves both, on the same clusters ([`moved_to_event`]), so a delete has to treat them
/// as one protected file: both names go, with nothing written in between, or neither.
pub fn second_names(sets: &[ClipSet], files: &[String]) -> Vec<String> {
    // "Event", then "Front" and the name after its type code.
    fn parts(f: &str) -> Option<(bool, &str, &str)> {
        let (cat, rest) = f.split_once('/')?;
        let (dir, name) = rest.split_once('/')?;
        Some((cat == "Event", dir, name.get(2..)?))
    }
    let of: Vec<_> = files.iter().filter_map(|f| parts(f)).collect();
    // The index and time of all of them: up to 500 sets are asked about in one go.
    let time = of.first().map_or("", |f| f.2);
    sets.iter()
        .filter(|s| s.loopable() || s.category == Category::Event)
        .filter(|s| s.base.get(2..).is_some_and(|b| time.starts_with(b)))
        .flat_map(|s| &s.files)
        .filter(|f| {
            parts(f).is_some_and(|(event, dir, name)| {
                of.iter()
                    .any(|(e, d, n)| *e != event && *d == dir && *n == name)
            })
        })
        .cloned()
        .collect()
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

thread_local! {
    /// Files this module sized on this thread ([`files_sized_here`]).
    static SIZED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Files this module opened on this thread to read their first bytes
    /// ([`heads_read_here`]).
    static HEADS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// One `stat`, counted: the only way this module sizes a file.
fn size_of(meta: io::Result<std::fs::Metadata>) -> Option<u64> {
    SIZED.with(|n| n.set(n.get() + 1));
    meta.ok().map(|m| m.len())
}

/// How many files this module has sized on the calling thread (one `stat` each) so far.
/// The loop pass must add none: a test reads this before and after a pass on its own
/// thread. It counts the module's own sizing ([`scan`], [`protected_bytes_on`]); a `stat`
/// written into the pass some other way is not seen here.
pub fn files_sized_here() -> u64 {
    SIZED.with(std::cell::Cell::get)
}

/// How many files this module has opened on the calling thread to read their first bytes
/// ([`set_is_own`], one per `.mp4` looked at). The loop pass reads none for a set in
/// `Normal`.
pub fn heads_read_here() -> u64 {
    HEADS.with(std::cell::Cell::get)
}

/// Lists every clip set on the card, oldest index first, with sizes: one `stat` per file.
/// For the commands that need sizes (delete, format's summary, tests); never for the loop.
pub fn scan(root: &Path) -> Vec<ClipSet> {
    scan_inner(root, &Category::ALL, true)
}

/// [`scan`] without sizes (`bytes` 0): directory listings only, no `stat` per file. On the
/// card's FAT every `stat` is a linear search of its folder, so a full [`scan`] of about 1,300
/// clips costs on the order of a second cold; this is what the start-up path uses (the next
/// clip index, the recovery snapshot).
pub fn scan_names(root: &Path) -> Vec<ClipSet> {
    scan_inner(root, &Category::ALL, false)
}

/// [`scan_names`] of one category folder.
pub fn scan_names_in(root: &Path, category: Category) -> Vec<ClipSet> {
    scan_inner(root, &[category], false)
}

/// Bytes held by protected clips, as [`protected_bytes`] of a [`scan`], but sizing only the
/// files of protected sets (the loop folders, nearly all of the card, are only listed).
pub fn protected_bytes_on(root: &Path) -> u64 {
    scan_names(root)
        .iter()
        .filter(|s| !s.loopable())
        .flat_map(|s| s.files.iter())
        .filter_map(|f| size_of(std::fs::metadata(root.join(f))))
        .sum()
}

fn scan_inner(root: &Path, categories: &[Category], sizes: bool) -> Vec<ClipSet> {
    let mut sets: BTreeMap<(String, String), ClipSet> = BTreeMap::new();
    for &cat in categories {
        for dir in camera_dirs() {
            let Ok(rd) = std::fs::read_dir(root.join(cat.folder()).join(&dir)) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Some(c) = clip_of(&name) else { continue };
                let bytes = if sizes {
                    size_of(e.metadata()).unwrap_or(0)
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

/// The part of the card the loop tries to keep free beyond [`LoopPolicy::need`]: one
/// twentieth, 5 %.
pub const RESERVE_DIVISOR: u64 = 20;

/// The loop's reserve on a card of `total_bytes` (with a test quota: of the quota, which is
/// what [`Storage::space`] then reports as the total).
pub fn reserve_of(total_bytes: u64) -> u64 {
    total_bytes / RESERVE_DIVISOR
}

/// How much closed loop footage a deletion for the reserve leaves on the card: ten minutes.
/// A default until the owner sets the figure (review of S08, 21 Dec 2026). Deletions for
/// `need` are not held by it: the recording itself comes first, as before.
pub const RESERVE_KEEPS_US: u64 = 600_000_000;

/// [`RESERVE_KEEPS_US`] in clip sets of `clip_us` each, rounded up: 10 sets of 60 s clips,
/// 5 of 120 s, 4 of 180 s. Counted in sets because the listing gives names and no lengths;
/// a set cut short (a fault, a restart) counts as a whole one.
pub fn reserve_keeps(clip_us: u64) -> u32 {
    u32::try_from(RESERVE_KEEPS_US.div_ceil(clip_us.max(1))).unwrap_or(u32::MAX)
}

/// What a loop pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopOutcome {
    /// Clip ids deleted.
    pub deleted: Vec<String>,
    /// Bytes freed: the card's free space after the deletions less what it was before them.
    pub freed: u64,
    /// Free space afterwards.
    pub free_bytes: u64,
    /// The card's size, as the pass read it.
    pub total_bytes: u64,
    /// `need` was reached. The reserve does not count here.
    pub ok: bool,
    /// `need` was not reached and nothing deletable was left (only protected clips or open
    /// files).
    pub exhausted: bool,
    /// The pass listed the card (it had something to delete for; a pass that finds enough
    /// free space reads only the card's space).
    pub listed: bool,
    /// The card's reserve ([`reserve_of`]), whether or not this pass worked toward it.
    pub reserve_bytes: u64,
    /// Of `deleted`, the sets that went for the reserve alone (`need` was already free): at
    /// most one a pass.
    pub for_reserve: u32,
    /// The pass was to work toward the reserve, the card is still short of it, and no set
    /// may go for it now: none is deletable, or the closed loop sets are down to what a
    /// deletion for the reserve must leave. Listing the card again changes nothing until a
    /// clip set closes.
    pub reserve_blocked: bool,
    /// With `reserve_blocked`: the closed loop clip sets on the card after this pass.
    pub loop_sets: u32,
}

/// Whether the loop may delete `set`, one of its closed loop sets. Ownership is read only
/// where it decides (a file header per clip): never for a set in `Normal`.
fn may_delete(root: &Path, set: &ClipSet) -> bool {
    set.category == Category::Normal || set.deletable(set_is_own(root, set))
}

/// How many of `sets` (closed loop sets) the loop may delete, counted only as far as
/// `enough`. Those in `Normal` are counted by name. Only if they are too few are the
/// others' headers read, the newest first: recorderd's own `Parking` clips are the newest
/// on a card that was parked, and another recorder's the oldest.
fn deletable_among(root: &Path, sets: &[&ClipSet], enough: usize) -> usize {
    let mut n = sets
        .iter()
        .filter(|s| s.category == Category::Normal)
        .count();
    for set in sets.iter().rev().filter(|s| s.category != Category::Normal) {
        if n >= enough {
            break;
        }
        n += usize::from(may_delete(root, set));
    }
    n
}

/// Removes every file of `set`, syncs the folders they were in, and reads from the card
/// what that freed.
fn delete_set(
    storage: &dyn Storage,
    set: &ClipSet,
    space: &mut Space,
    out: &mut LoopOutcome,
) -> io::Result<()> {
    let mut dirs = HashSet::new();
    for f in &set.files {
        let p = storage.root().join(f);
        if std::fs::remove_file(&p).is_ok()
            && let Some(d) = p.parent()
        {
            dirs.insert(d.to_owned());
        }
    }
    for d in dirs {
        crate::sys::sync_dir(&d);
    }
    let before = space.free_bytes;
    *space = storage.space()?;
    out.freed += space.free_bytes.saturating_sub(before);
    out.deleted.push(set.id());
    Ok(())
}

/// One loop pass: deletes the oldest loopable clip sets until `need` bytes are free, however
/// many that takes. With `reserve` it then deletes at most one more toward the card's
/// reserve ([`reserve_of`]): a card that was run full reaches the reserve over many passes,
/// each a short job for the card writer, not in one burst of deletions that fragments wait
/// behind. `reserve` is the number of closed loop sets such a deletion must leave on the
/// card ([`reserve_keeps`]); a set that would leave fewer stays, and the pass reports
/// [`LoopOutcome::reserve_blocked`]. `open` holds the paths (relative) of files being
/// written; a set containing one is skipped, and does not count as closed. So is a set that
/// is in Event as well ([`moved_to_event`]).
///
/// The card is listed by name only ([`scan_names`], no `stat`), and only when there is
/// something to delete for. `freed` comes from the card's free space, read after each set.
pub fn make_room(
    storage: &dyn Storage,
    need: u64,
    reserve: Option<u32>,
    open: &HashSet<String>,
) -> io::Result<LoopOutcome> {
    make_room_beside(storage, need, reserve, open, false)
}

/// [`make_room`]; with `parking_apart` the parking clips have a share of their own
/// ([`crate::cardspace`]) and are not the loop's.
pub fn make_room_beside(
    storage: &dyn Storage,
    need: u64,
    reserve: Option<u32>,
    open: &HashSet<String>,
    parking_apart: bool,
) -> io::Result<LoopOutcome> {
    let mut out = LoopOutcome::default();
    let mut space = storage.space()?;
    out.total_bytes = space.total_bytes;
    out.reserve_bytes = reserve_of(space.total_bytes);
    let target = match reserve {
        Some(_) => need.max(out.reserve_bytes),
        None => need,
    };
    if space.free_bytes < target {
        out.listed = true;
        let root = storage.root();
        let sets = scan_names(root);
        // Loop footage with no file open and not in Event as well, oldest first: all a pass
        // may look at.
        let closed: Vec<&ClipSet> = sets
            .iter()
            .filter(|s| s.loopable() && !s.files.iter().any(|f| open.contains(f)))
            .filter(|s| !(parking_apart && s.category == Category::Parking))
            .filter(|s| !moved_to_event(root, &sets, s))
            .collect();
        // What the recording needs: as many sets as that takes.
        let mut next = 0;
        while space.free_bytes < need && next < closed.len() {
            let set = closed[next];
            next += 1;
            if may_delete(root, set) {
                delete_set(storage, set, &mut space, &mut out)?;
            }
        }
        if let Some(keep) = reserve
            && space.free_bytes < out.reserve_bytes
        {
            let keep = keep as usize;
            // The oldest set that may go, and how many closed loop sets would stay behind
            // it: counted up to one more than must stay, which says whether the pass after
            // this one could delete again.
            // (Short of `need` still, the sets ran out above and none is left to find.)
            let oldest = (next..closed.len()).find(|&i| may_delete(root, closed[i]));
            let behind = match oldest {
                Some(i) => deletable_among(root, &closed[i + 1..], keep + 1),
                None => 0,
            };
            let mut left = behind + usize::from(oldest.is_some());
            if let Some(i) = oldest
                && behind >= keep
            {
                delete_set(storage, closed[i], &mut space, &mut out)?;
                out.for_reserve = 1;
                left = behind;
            }
            // Still short, and what is left is no more than must stay (or nothing is).
            if space.free_bytes < out.reserve_bytes && left <= keep {
                out.reserve_blocked = true;
                out.loop_sets = u32::try_from(left).unwrap_or(u32::MAX);
            }
        }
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
    /// `(at_us, ms, waited)` over the last [`BUSY_WINDOW_US`].
    busy: VecDeque<(u64, f64, bool)>,
    /// Who paces the write-back: what the busy share means, and the line it is slow above.
    writeback: Writeback,
}

impl Default for LatencyMonitor {
    fn default() -> Self {
        Self::new(64)
    }
}

impl LatencyMonitor {
    /// Keeps the last `cap` samples; the write-back left to the kernel ([`BUSY_SLOW`]).
    pub fn new(cap: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(cap),
            cap,
            busy: VecDeque::new(),
            writeback: Writeback::Kernel,
        }
    }

    /// The monitor of a recorder whose write-back `writeback` paces: the busy share means
    /// another thing with each, and so does the line above which it is slow ([`busy_slow`]).
    pub fn for_writeback(writeback: Writeback) -> Self {
        Self {
            writeback,
            ..Self::default()
        }
    }

    /// The busy share above which the card counts as slow.
    pub fn slow_above(&self) -> f64 {
        busy_slow(self.writeback)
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

    /// Adds one write that took `ms` and ended at `at_us`; `waited` if it waited for the
    /// card: for a sync, or between its slices for the write-back of the ones before
    /// (paced write-back, [`Writeback::Paced`]).
    pub fn record(&mut self, ms: f64, at_us: u64, waited: bool) {
        self.push(ms);
        self.busy.push_back((at_us, ms, waited));
        while self
            .busy
            .front()
            .is_some_and(|&(t, _, _)| t + BUSY_WINDOW_US < at_us)
        {
            self.busy.pop_front();
        }
    }

    /// Share of the last [`BUSY_WINDOW_US`] spent writing.
    ///
    /// With the kernel's write-back the figure is the one from before S15: the time of the
    /// writes that ended in the window, each counted whole, over the time from the first of
    /// them to the last (at least a second). The first write ended where that time begins,
    /// so the share reads up to one write high (about 0.06 with a sync of 600 ms), and
    /// higher over the first seconds of a recording.
    ///
    /// Paced, the share is judged as the card's duty against a line near 1
    /// ([`PACED_BUSY_SLOW`]) and has to be that: the time spent in writes during the
    /// window's 10 s up to the last write's end, a write that began before them counted
    /// from where they begin. Until a recording is 10 s old it reads low, never high.
    pub fn busy_share(&self) -> f64 {
        let (Some(first), Some(last)) = (self.busy.front(), self.busy.back()) else {
            return 0.0;
        };
        match self.writeback {
            Writeback::Kernel => {
                let span_us = last.0.saturating_sub(first.0).max(1_000_000);
                let ms: f64 = self.busy.iter().map(|b| b.1).sum();
                ms * 1000.0 / span_us as f64
            }
            Writeback::Paced => {
                let from_us = last.0.saturating_sub(BUSY_WINDOW_US);
                let us: f64 = self
                    .busy
                    .iter()
                    .map(|&(at_us, ms, _)| (ms * 1000.0).min(at_us.saturating_sub(from_us) as f64))
                    .sum();
                us / BUSY_WINDOW_US as f64
            }
        }
    }

    /// The card is slow: writes took more than [`LatencyMonitor::slow_above`] of the recent
    /// time, or writes that did not wait for the card are slow themselves (p95 above
    /// [`SLOW_MS`]). With only [`push`]ed samples (no times), the p95 of all decides.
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
        self.busy_share() > self.slow_above() || p95 > SLOW_MS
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

/// A card stall on request, for bench runs only (`recorderd run --lab-card-stall`, which the
/// lab launcher and a run by hand pass; README "Card stall on request"). The card writer
/// holds its next fragment write for the time asked, as a card that stops answering holds
/// it: the writer's queue fills, and past its budget the engine drops whole GOPs. A `dd`
/// beside the recorder stalls the card for a time nobody chose; this stalls the writer for
/// a known one, so a run can say how long a stall is ridden through without a lost frame.
#[derive(Default)]
pub struct LabStall {
    /// Milliseconds the next fragment write is held for; 0: none asked.
    pending_ms: AtomicU64,
    /// Stalls taken so far.
    done: AtomicU64,
    /// Their sum in milliseconds, as slept.
    held_ms: AtomicU64,
}

impl LabStall {
    /// The longest stall taken. Past the writer's budget a longer one only drops more GOPs.
    pub const MAX_MS: u64 = 10_000;

    /// Asks for the next fragment write to be held for `ms` (1 to [`Self::MAX_MS`]). A stall
    /// asked for and not yet taken is replaced, not added to.
    pub fn arm(&self, ms: u64) -> Result<(), String> {
        if !(1..=Self::MAX_MS).contains(&ms) {
            return Err(format!("ms must be 1 to {}", Self::MAX_MS));
        }
        self.pending_ms.store(ms, Ordering::Relaxed);
        Ok(())
    }

    /// The card writer's side ([`Storage::after_write`]): sleeps out a stall that was asked
    /// for, once, and returns the milliseconds it held the write.
    pub fn hold(&self) -> u64 {
        let ms = self.pending_ms.swap(0, Ordering::Relaxed);
        if ms == 0 {
            return 0;
        }
        let t = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(ms));
        let held = t.elapsed().as_millis() as u64;
        self.done.fetch_add(1, Ordering::Relaxed);
        self.held_ms.fetch_add(held, Ordering::Relaxed);
        held
    }

    /// For the socket reply: `pending_ms` (asked for, not yet taken), `stalls` and `held_ms`
    /// (taken since the start).
    pub fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "pending_ms": self.pending_ms.load(Ordering::Relaxed),
            "stalls": self.done.load(Ordering::Relaxed),
            "held_ms": self.held_ms.load(Ordering::Relaxed),
        })
    }
}

/// `--lab-card-stall`'s value: `on` (stalls only when the socket asks) or a list of stalls to
/// take by themselves, `MS@S[,MS@S…]`: `MS` milliseconds, `S` seconds after the start. Sorted
/// by time.
pub fn parse_lab_stalls(v: &str) -> Result<Vec<(u64, u64)>, String> {
    if v == "on" {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in v.split(',') {
        let bad = || format!("--lab-card-stall: `{item}` is not MS@S (or `on`)");
        let (ms, at) = item.split_once('@').ok_or_else(bad)?;
        let ms: u64 = ms.parse().map_err(|_| bad())?;
        let at: u64 = at.parse().map_err(|_| bad())?;
        if !(1..=LabStall::MAX_MS).contains(&ms) {
            return Err(format!(
                "--lab-card-stall: {ms} ms is not 1 to {}",
                LabStall::MAX_MS
            ));
        }
        out.push((ms, at));
    }
    out.sort_by_key(|&(_, at)| at);
    Ok(out)
}

/// The real card: statvfs on the mount point, optionally capped by a quota.
pub struct CardStorage {
    root: PathBuf,
    quota: Quota,
    /// Bench runs only: stalls on request.
    stall: Option<Arc<LabStall>>,
}

impl CardStorage {
    /// `/mnt/mmc` on the camera.
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            quota: Quota::default(),
            stall: None,
        }
    }

    /// Bench runs only (`--lab-card-stall`): the card writer takes the stalls asked of `stall`.
    pub fn with_lab_stall(mut self, stall: Arc<LabStall>) -> Self {
        self.stall = Some(stall);
        self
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

    /// Nothing on the real card, but for a stall a bench run asked for ([`LabStall`]).
    fn after_write(&self, _bytes: usize) {
        if let Some(s) = &self.stall {
            s.hold();
        }
    }

    fn mounted(&self) -> bool {
        match std::fs::read_to_string("/proc/mounts") {
            Ok(m) => mounted_in(&m, &self.root),
            Err(_) => self.root.is_dir(),
        }
    }

    fn whole_card(&self) -> bool {
        std::fs::read_to_string("/proc/mounts")
            .is_ok_and(|m| card_mount(&parse_mounts(&m), &self.root).is_some())
    }

    fn format(&self, label: &str) -> io::Result<()> {
        let mounts = parse_mounts(&std::fs::read_to_string("/proc/mounts")?);
        let card = card_mount(&mounts, &self.root)
            .ok_or_else(|| io::Error::other("the recording folder is not a card's mount point"))?
            .clone();
        format_card(&card, &mounts, label)?;
        // The card is good without them: only 70mai's recorder needs these.
        if let Err(e) = make_stock_layout(&self.root) {
            eprintln!("recorderd: the 70mai recorder's marks on the card: {e}");
        }
        Ok(())
    }

    fn stock_layout(&self) -> io::Result<()> {
        if self.whole_card() {
            make_stock_layout(&self.root)?;
        }
        Ok(())
    }
}

/// What 70mai's recorder (cardv, our fallback) looks for on a card, else it takes the card for
/// a new one ("SD card first use", `SD0=NEEDFORMAT`), unmounts it and records nothing: the
/// empty file `.formated`, and in each of its folders an empty `.sstar.format` and the four
/// folders of the two cameras (docs/CAMERA-ISSUES.md R26).
const STOCK_FOLDERS: [&str; 5] = ["Normal", "Event", "Parking", "Photo", "Lapse"];
const STOCK_SUBFOLDERS: [&str; 4] = ["Front", "Back", ".s_Front", ".s_Back"];

/// Makes what is missing of it under `root`; nothing that is there is changed.
fn make_stock_layout(root: &Path) -> io::Result<()> {
    let empty_file = |p: PathBuf| match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(p)
    {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    };
    for folder in STOCK_FOLDERS {
        for sub in STOCK_SUBFOLDERS {
            std::fs::create_dir_all(root.join(folder).join(sub))?;
        }
        empty_file(root.join(folder).join(".sstar.format"))?;
    }
    // Last: with it cardv trusts the rest to be there.
    empty_file(root.join(".formated"))
}

/// The volume label `format_sd` gives the card.
pub const CARD_LABEL: &str = "DTTOS";

/// One line of `/proc/mounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    pub dev: String,
    pub dir: PathBuf,
    pub fstype: String,
    /// Options as listed, comma-separated.
    pub options: String,
}

/// `/proc/mounts` as entries (octal escapes such as `\040` decoded).
pub fn parse_mounts(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split(' ');
            Some(MountEntry {
                dev: unescape_mount(f.next()?),
                dir: PathBuf::from(unescape_mount(f.next()?)),
                fstype: f.next()?.to_owned(),
                options: f.next()?.to_owned(),
            })
        })
        .collect()
}

fn unescape_mount(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mount whose mount point is `root` itself, of a block device (`/dev/...`): only then is
/// the whole card recorderd's to format. The last such line wins (the one in effect).
pub fn card_mount<'a>(mounts: &'a [MountEntry], root: &Path) -> Option<&'a MountEntry> {
    mounts
        .iter()
        .rev()
        .find(|m| m.dir == root && m.dev.starts_with("/dev/"))
}

/// A mount's options as the flags `mount(2)` takes and the file system's own options.
pub fn split_mount_options(options: &str) -> (crate::sys::MountFlags, String) {
    let mut f = crate::sys::MountFlags::default();
    let mut data = Vec::new();
    for o in options.split(',').filter(|o| !o.is_empty()) {
        match o {
            "rw" => {}
            "ro" => f.read_only = true,
            "nosuid" => f.nosuid = true,
            "nodev" => f.nodev = true,
            "noexec" => f.noexec = true,
            "sync" => f.sync = true,
            "dirsync" => f.dirsync = true,
            "noatime" => f.noatime = true,
            "nodiratime" => f.nodiratime = true,
            "relatime" => f.relatime = true,
            other => data.push(other),
        }
    }
    (f, data.join(","))
}

/// Where busybox keeps `mkdosfs` (it always makes FAT32; the cluster size follows the card's).
const MKFS: &[&str] = &[
    "/sbin/mkdosfs",
    "/sbin/mkfs.vfat",
    "/usr/sbin/mkdosfs",
    "/usr/sbin/mkfs.vfat",
];

/// Unmounts the card (also its other mount points, such as the debug logger's), formats it
/// FAT32 with `label` and mounts it again where it was, with the options it had. Refuses
/// rather than force: a file still open on the card makes the unmount fail (`EBUSY`, retried
/// for about 3 s), and nothing is written to the device then. If `mkdosfs` fails, the card is
/// mounted again as it was.
fn format_card(card: &MountEntry, mounts: &[MountEntry], label: &str) -> io::Result<()> {
    let meta = std::fs::metadata(&card.dev)?;
    if !std::os::unix::fs::FileTypeExt::is_block_device(&meta.file_type()) {
        return Err(io::Error::other(format!(
            "{} is not a block device",
            card.dev
        )));
    }
    let mkfs = MKFS
        .iter()
        .find(|p| Path::new(p).exists())
        .ok_or_else(|| io::Error::other("no mkdosfs on this camera"))?;
    crate::sys::sync_all();
    for other in mounts
        .iter()
        .filter(|m| m.dev == card.dev && m.dir != card.dir)
    {
        umount_retrying(&other.dir)?;
    }
    umount_retrying(&card.dir)?;
    let made = std::process::Command::new(mkfs)
        .args(["-n", label, &card.dev])
        .output();
    crate::sys::sync_all();
    let (flags, data) = split_mount_options(&card.options);
    let mounted = crate::sys::mount(&card.dev, &card.dir, &card.fstype, flags, &data);
    match made {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            return Err(io::Error::other(format!(
                "mkdosfs: {} {}",
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            )));
        }
        Err(e) => return Err(io::Error::other(format!("mkdosfs: {e}"))),
    }
    mounted.map_err(|e| io::Error::other(format!("mount after formatting: {e}")))?;
    // Linux counts a fresh FAT's free clusters on the first statfs by reading the whole FAT
    // (it trusts FSInfo only with `usefree`, unsafe after power cuts): about 3.5 s for the
    // 30 MB FAT of a 128 GB card. Paid here, on the format thread; the engine's statvfs then
    // gets the cached count (it froze live view for 3.5 s when the engine paid it, 21 Dec).
    let _ = crate::sys::statvfs(&card.dir);
    Ok(())
}

fn umount_retrying(dir: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match crate::sys::umount(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.raw_os_error() == Some(16) && tries < 15 => {
                // EBUSY: a writer that closes its file soon (the supervisor's log store).
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(e) => {
                let busy = if e.raw_os_error() == Some(16) {
                    " (a file is open on the card)"
                } else {
                    ""
                };
                return Err(io::Error::new(
                    e.kind(),
                    format!("unmount {}: {e}{busy}", dir.display()),
                ));
            }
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
    fn a_lab_stall_holds_one_write_for_the_time_asked() {
        let stall = Arc::new(LabStall::default());
        let card = CardStorage::new(Path::new("/nonexistent")).with_lab_stall(stall.clone());
        // Nothing asked: a write is not held (and a card without the hook never is).
        let t = std::time::Instant::now();
        card.after_write(1);
        CardStorage::new(Path::new("/nonexistent")).after_write(1);
        assert!(t.elapsed() < std::time::Duration::from_millis(40));
        assert_eq!(stall.status()["stalls"], 0);
        // Asked twice before a write: the later request replaces the earlier one.
        stall.arm(5_000).unwrap();
        stall.arm(60).unwrap();
        assert_eq!(stall.status()["pending_ms"], 60);
        let t = std::time::Instant::now();
        card.after_write(1);
        let held = t.elapsed();
        assert!(held >= std::time::Duration::from_millis(60), "{held:?}");
        assert!(held < std::time::Duration::from_millis(2_000), "{held:?}");
        // Once: the next write is not held.
        let t = std::time::Instant::now();
        card.after_write(1);
        assert!(t.elapsed() < std::time::Duration::from_millis(40));
        let st = stall.status();
        assert_eq!((&st["pending_ms"], &st["stalls"]), (&0.into(), &1.into()));
        assert!(st["held_ms"].as_u64().unwrap() >= 60);
        // Out of range: refused, nothing pending.
        assert!(stall.arm(0).is_err() && stall.arm(LabStall::MAX_MS + 1).is_err());
        assert_eq!(stall.status()["pending_ms"], 0);
    }

    #[test]
    fn lab_stall_lists_parse() {
        assert_eq!(parse_lab_stalls("on"), Ok(Vec::new()));
        assert_eq!(
            parse_lab_stalls("2000@900,1000@300,2500@1500"),
            Ok(vec![(1000, 300), (2000, 900), (2500, 1500)])
        );
        for bad in [
            "", "2000", "2000@", "@5", "2s@5", "0@5", "10001@5", "1000@5,",
        ] {
            assert!(parse_lab_stalls(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_stock_recorders_marks_are_made_and_nothing_is_changed() {
        let root = std::env::temp_dir().join(format!(
            "dtt-stock-layout-{}",
            dtt_core::encoding::random_id()
        ));
        let clip = root.join("Normal/Front/NO20261218-090000-000001F.mp4");
        std::fs::create_dir_all(clip.parent().unwrap()).unwrap();
        std::fs::write(&clip, b"clip").unwrap();
        std::fs::write(root.join("Normal/.sstar.format"), b"stock").unwrap();
        for _ in 0..2 {
            make_stock_layout(&root).unwrap();
            assert_eq!(std::fs::read(root.join(".formated")).unwrap(), b"");
            for f in ["Normal", "Event", "Parking", "Photo", "Lapse"] {
                assert!(root.join(f).join(".sstar.format").is_file(), "{f}");
                for sub in ["Front", "Back", ".s_Front", ".s_Back"] {
                    assert!(root.join(f).join(sub).is_dir(), "{f}/{sub}");
                }
            }
        }
        assert_eq!(std::fs::read(&clip).unwrap(), b"clip");
        assert_eq!(
            std::fs::read(root.join("Normal/.sstar.format")).unwrap(),
            b"stock"
        );
        // The marks are no clips.
        assert_eq!(scan(&root).len(), 1);
        // A folder that is not a card's mount point gets none (a lab run).
        let lab = root.join("dtt-test");
        std::fs::create_dir(&lab).unwrap();
        CardStorage::new(&lab).stock_layout().unwrap();
        assert_eq!(std::fs::read_dir(&lab).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_with_two_names_is_found_from_either() {
        let root = std::env::temp_dir().join(format!(
            "dtt-second-names-{}",
            dtt_core::encoding::random_id()
        ));
        let v = |f: &[&str]| f.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let normal = v(&[
            "Normal/.s_Front/NO20261218-090000-000001F.mp4",
            "Normal/Front/NO20261218-090000-000001F.mp4",
        ]);
        let event = v(&[
            "Event/.s_Front/EV20261218-090000-000001F.mp4",
            "Event/Front/EV20261218-090000-000001F.mp4",
        ]);
        let alone = v(&[
            // The rear of the same set, moved; the next set; another time under that index.
            "Event/Back/EV20261218-090000-000001B.mp4",
            "Normal/Front/NO20261218-090100-000002F.mp4",
            "Event/Front/EV20261217-090100-000002F.mp4",
        ]);
        for f in normal.iter().chain(&event).chain(&alone) {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let sets = scan(&root);
        let second = |files: &[String]| {
            let mut n = second_names(&sets, files);
            n.sort();
            n
        };
        assert_eq!(second(&normal), event);
        assert_eq!(second(&event), normal);
        assert_eq!(second(&event[1..]), normal[1..]);
        for f in &alone {
            assert!(second(std::slice::from_ref(f)).is_empty(), "{f}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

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

    /// A recording with every stream at its default ceiling, as a card writer with paced
    /// write-back times it on a card that takes `card` MB/s: every second 5.625 MB of front,
    /// 1.5 MB of rear and two low-resolution fragments of 125 kB come, and are written one
    /// after the other. A fragment of a main stream waits for the card to take the
    /// megabytes before it, synced or not, so its `write` is the card's time for its bytes
    /// (the front's here also for the low ones, which wait for nothing themselves); the
    /// front syncs every second fragment (a loop clip) for 60 ms more. `first` seconds of
    /// video are there when the writing starts (they waited for the files to be made), and
    /// `stall` holds the front's write of one second for so many milliseconds. Each write
    /// goes to every monitor; returns the seconds in which the first of them said slow.
    fn paced_run(
        monitors: &mut [&mut LatencyMonitor],
        seconds: u64,
        card: f64,
        first: u64,
        stall: Option<(u64, f64)>,
    ) -> Vec<u64> {
        let mut slow = Vec::new();
        let mut free_us = 0u64;
        for s in 0..seconds {
            let came_us = s.saturating_sub(first.saturating_sub(1)) * 1_000_000;
            let held = stall.filter(|h| h.0 == s).map_or(0.0, |h| h.1);
            let sync = if s % 2 == 1 { 60.0 } else { 0.0 };
            for (ms, waited) in [
                (5875.0 / card + sync + held, true),
                (1500.0 / card, true),
                (3.0, false),
                (3.0, false),
            ] {
                free_us = free_us.max(came_us) + (ms * 1000.0) as u64;
                for m in monitors.iter_mut() {
                    m.record(ms, free_us, waited);
                }
                if monitors[0].slow() && slow.last() != Some(&s) {
                    slow.push(s);
                }
            }
        }
        slow
    }

    /// The review of S15: with paced write-back the share of time spent writing is the
    /// card's duty, in a loop clip too, and the line drawn for writes that leave their
    /// bytes to the kernel (one half) calls a card slow that keeps up with room to spare.
    /// On a card that takes 12.5 MB/s and on one that takes 9.4 MB/s (the card of 21 Dec
    /// 2026 at its better figure, if its time goes with the bytes) the recording at its
    /// ceilings is not slow at any moment, from its first write on; a card that needs more
    /// time than the recording gives it is.
    #[test]
    fn a_paced_card_is_slow_by_its_duty_not_by_half_the_time() {
        assert_eq!(busy_slow(Writeback::Kernel), BUSY_SLOW);
        assert_eq!(busy_slow(Writeback::Paced), PACED_BUSY_SLOW);
        assert_eq!(LatencyMonitor::default().slow_above(), BUSY_SLOW);
        let kernel = LatencyMonitor::for_writeback(Writeback::Kernel);
        assert_eq!(kernel.slow_above(), BUSY_SLOW);

        // (MB/s, the share at least and at most, seconds of video waiting at the start)
        for (card, low, high, first) in [(12.5, 0.58, 0.68, 3), (9.4, 0.78, 0.86, 2)] {
            let mut paced = LatencyMonitor::for_writeback(Writeback::Paced);
            assert_eq!(paced.slow_above(), PACED_BUSY_SLOW);
            // The line of before S15 on the same writes.
            let mut old = LatencyMonitor::default();
            let slow = paced_run(&mut [&mut paced, &mut old], 60, card, 1, None);
            assert_eq!(slow, Vec::<u64>::new(), "{card} MB/s");
            let share = paced.busy_share();
            assert!(share > low && share < high, "{card} MB/s: {share}");
            // Every main fragment is long by itself, and none of them counts as a slow
            // write: they waited for the card.
            assert!(paced.p95() > SLOW_MS, "{card} MB/s");
            assert!(old.busy_share() > BUSY_SLOW, "{card} MB/s");
            assert!(old.slow(), "{card} MB/s: slow for as long as it records");

            // Video that waited for the files to be made (the start of 21 Dec had 1.4 s
            // of it): written without a pause, as on any card, and not slow for it.
            let mut start = LatencyMonitor::for_writeback(Writeback::Paced);
            let slow = paced_run(&mut [&mut start], 20, card, first, None);
            assert_eq!(slow, Vec::<u64>::new(), "{card} MB/s, the start");
        }

        // A stall the card makes up for in a few seconds is not slow: 2.5 s with the
        // card writer busy 0.6 of the time.
        let mut stalled = LatencyMonitor::for_writeback(Writeback::Paced);
        let slow = paced_run(&mut [&mut stalled], 40, 12.5, 1, Some((20, 2500.0)));
        assert_eq!(slow, Vec::<u64>::new());
        // One it needs most of the window to make up for is said while the backlog
        // drains, and no longer: 5 s on that card, and 1 s on the one that is busy 0.8 of
        // the time (four seconds of draining for each second of stall).
        for (card, held) in [(12.5, 5_000.0), (9.4, 1_000.0)] {
            let mut long = LatencyMonitor::for_writeback(Writeback::Paced);
            let slow = paced_run(&mut [&mut long], 60, card, 1, Some((20, held)));
            assert!(slow.first().is_some_and(|s| *s >= 20), "{card}: {slow:?}");
            assert!(slow.last().is_some_and(|s| *s < 45), "{card}: {slow:?}");
            assert!(!long.slow(), "{card}");
        }

        // A card that takes 7.0 MB/s of the 7.4 MB/s: the writer goes from one fragment
        // to the next without a pause and falls behind. Slow once a window of it has
        // passed, and for as long as it lasts.
        let mut behind = LatencyMonitor::for_writeback(Writeback::Paced);
        let slow = paced_run(&mut [&mut behind], 40, 7.0, 1, None);
        assert!(behind.busy_share() > 0.97, "{}", behind.busy_share());
        assert!(slow.first().is_some_and(|s| *s <= 10), "{slow:?}");
        assert_eq!(slow.last(), Some(&39), "{slow:?}");
        assert_eq!(slow.len() as u64, 40 - slow[0], "{slow:?}");

        // Writes that waited for nothing and are slow themselves still say so.
        let mut plain = LatencyMonitor::for_writeback(Writeback::Paced);
        paced_run(&mut [&mut plain], 12, 12.5, 1, None);
        for k in 0..20u64 {
            plain.record(250.0, 13_000_000 + k * 100_000, false);
        }
        assert!(plain.slow());
    }

    /// The paced share is the time spent writing in the 10 s up to the last write's end,
    /// over those 10 s: low while a recording is younger than that, 1.0 and not more when
    /// the writer never paused, and a write longer than the window counts as the window.
    /// The kernel arm's figure is the one from before S15.
    #[test]
    fn the_paced_share_is_exact_and_the_kernel_one_is_as_it_was() {
        let mut paced = LatencyMonitor::for_writeback(Writeback::Paced);
        let mut kernel = LatencyMonitor::default();
        assert_eq!((paced.busy_share(), kernel.busy_share()), (0.0, 0.0));
        for at in [1_400_000u64, 1_800_000, 2_200_000] {
            paced.record(400.0, at, true);
            kernel.record(400.0, at, true);
        }
        // Three writes without a pause right after a start: 1.2 s of writing in the last
        // 10 s paced; 1.2 s over 1 s as it was.
        assert!(
            (paced.busy_share() - 0.12).abs() < 1e-9,
            "{}",
            paced.busy_share()
        );
        assert!(
            (kernel.busy_share() - 1.2).abs() < 1e-9,
            "{}",
            kernel.busy_share()
        );
        assert!(!paced.slow() && kernel.slow());
        // A full window of them: all the time, and not more than that.
        for k in 0..30u64 {
            let at = 2_600_000 + k * 400_000;
            paced.record(400.0, at, true);
            kernel.record(400.0, at, true);
        }
        assert!(
            (paced.busy_share() - 1.0).abs() < 1e-9,
            "{}",
            paced.busy_share()
        );
        assert!(
            (kernel.busy_share() - 1.04).abs() < 1e-9,
            "{}",
            kernel.busy_share()
        );
        assert!(paced.slow() && kernel.slow());
        // One write of 25 s after a pause: the whole window, no more.
        let mut one = LatencyMonitor::for_writeback(Writeback::Paced);
        one.record(300.0, 1_000_000, true);
        one.record(25_000.0, 60_000_000, true);
        assert!(
            (one.busy_share() - 1.0).abs() < 1e-9,
            "{}",
            one.busy_share()
        );
        assert!(one.slow());
    }

    /// The camera's own `/proc/mounts` (21 Dec 2026), with a debug logger's second mount.
    const CAMERA_MOUNTS: &str = "ubi0:rootfs / ubifs rw,relatime 0 0\n\
        tmpfs /run tmpfs rw,nosuid,nodev 0 0\n\
        /dev/mmcblk0p1 /run/dtt-sdlog vfat rw,nosuid,nodev,noexec,noatime 0 0\n\
        /dev/mmcblk0p1 /mnt/mmc vfat rw,nosuid,nodev,noatime,fmask=0022,dmask=0022,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=remount-ro 0 0\n\
        /dev/sd\\040x /mnt/with\\040space vfat ro 0 0\n";

    #[test]
    fn only_the_cards_own_mount_point_is_a_whole_card() {
        let m = parse_mounts(CAMERA_MOUNTS);
        let card = card_mount(&m, Path::new("/mnt/mmc")).expect("card");
        assert_eq!(card.dev, "/dev/mmcblk0p1");
        assert_eq!(card.fstype, "vfat");
        // A lab folder on the owner's card is never formatted (only its folders cleared).
        assert!(card_mount(&m, Path::new("/mnt/mmc/dtt-test/run")).is_none());
        // Not a block device.
        assert!(card_mount(&m, Path::new("/run")).is_none());
        // Escapes in /proc/mounts are decoded.
        assert_eq!(m[4].dir, Path::new("/mnt/with space"));
        assert_eq!(m[4].dev, "/dev/sd x");
        // The other mount of the same card is found (it is unmounted first).
        let others: Vec<_> = m
            .iter()
            .filter(|e| e.dev == card.dev && e.dir != card.dir)
            .map(|e| e.dir.clone())
            .collect();
        assert_eq!(others, vec![PathBuf::from("/run/dtt-sdlog")]);
    }

    #[test]
    fn a_remount_gets_the_options_the_card_had() {
        let m = parse_mounts(CAMERA_MOUNTS);
        let card = card_mount(&m, Path::new("/mnt/mmc")).unwrap();
        let (f, data) = split_mount_options(&card.options);
        assert_eq!(
            f,
            crate::sys::MountFlags {
                nosuid: true,
                nodev: true,
                noatime: true,
                ..Default::default()
            }
        );
        assert_eq!(
            data,
            "fmask=0022,dmask=0022,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=remount-ro"
        );
        // errors=continue has to outlive a format: with remount-ro the first damaged file
        // that is read ends the recording.
        let card = CAMERA_MOUNTS.replace("errors=remount-ro", "errors=continue");
        let m = parse_mounts(&card);
        let (_, data) =
            split_mount_options(&card_mount(&m, Path::new("/mnt/mmc")).unwrap().options);
        assert_eq!(
            data,
            "fmask=0022,dmask=0022,codepage=437,iocharset=iso8859-1,shortname=mixed,errors=continue"
        );
        let (f, data) = split_mount_options("ro,noexec,sync");
        assert!(f.read_only && f.noexec && f.sync && !f.nosuid);
        assert_eq!(data, "");
    }

    /// Both places that mount the card for recorderd do it alike, and the debug logger, whose
    /// mount comes first in its images, does not bring `errors=remount-ro` back.
    #[test]
    fn the_scripts_mount_the_card_so_that_one_damaged_file_does_not_end_the_recording() {
        let options = |script: &str| {
            let at = script.find("mount -t vfat -o ").expect("a vfat mount") + 17;
            assert_eq!(script.matches("mount -t vfat").count(), 1);
            let opts = script[at..].split_whitespace().next().unwrap();
            split_mount_options(opts).1
        };
        macro_rules! board {
            ($f:literal) => {
                include_str!(concat!("../../os/board/a800s/", $f))
            };
        }
        let launcher = options(board!("rootfs_overlay/usr/sbin/dtt-recorderd"));
        assert_eq!(launcher, "errors=continue,fmask=0022,dmask=0022");
        let hook = board!("rootfs_overlay/usr/sbin/dtt-card-hotplug");
        assert_eq!(options(hook), launcher);
        assert!(hook.contains("\numask 022\n"));
        assert_eq!(options(board!("debug-sdlog/dtt-sdlog")), "errors=continue");
    }

    #[test]
    fn the_label_fits_fat() {
        // FAT volume labels: at most 11 characters, upper case.
        assert!(CARD_LABEL.len() <= 11);
        assert_eq!(CARD_LABEL, CARD_LABEL.to_uppercase());
    }
}
