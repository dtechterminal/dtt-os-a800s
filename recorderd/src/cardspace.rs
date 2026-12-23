//! The owner's shares of the card: how much event clips and parking clips may take, and what
//! happens when a share is full (settings `card_event_*` and `card_parking_*`).
//!
//! Without a share (the default) nothing here runs and the rules are the loop's own
//! ([`crate::storage`]): event clips are never deleted, parking clips go with the normal ones.
//! With a share a kind has room of its own:
//!
//! - **overwrite**: when the next clip set would not fit in the share, the oldest of that kind
//!   goes ([`look`], a few a pass);
//! - **keep**: none of that kind is ever deleted; while the share is full, or the normal clips
//!   are down to the last minutes the loop keeps, new ones are saved as normal clips.
//!
//! Recording never stops for a share. The two together take at most [`MAX_SUM`] percent, a
//! kept kind stops growing before the loop has nothing left, and before the recording would
//! stop for want of space the oldest parking and event clips of an *overwrite* share go too
//! ([`squeeze`]).
//!
//! Only recorderd's own clips count and only they are deleted: the stock recorder's event and
//! parking clips stay (CAMERA-ISSUES R12). A set with a second name in another folder is left
//! alone ([`has_second_name`]), and so are open sets and the newest few, which the engine
//! still has in memory.
//!
//! Sizes: a closed set is sized once and remembered (a `stat` is a linear search of its folder
//! on FAT), at most [`SIZED_A_LOOK`] sets in one look, so the first count of a full card does
//! not hold up the recording's writes.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use dtt_core::media::Category;

use crate::hal::Storage;
use crate::storage::{ClipSet, LoopOutcome, scan_names_in, set_is_own};

/// The most the two shares may take together, percent. Normal recording has the rest.
pub const MAX_SUM: u32 = 80;

/// The shares offered, percent; 0 is none.
pub const PERCENTS: [u32; 8] = [0, 5, 10, 15, 20, 30, 40, 50];

/// Sets deleted in one look: a share made smaller is reached over several looks, with the
/// recording's writes between them.
pub const DELETED_A_LOOK: usize = 2;

/// Sets sized for the first time in one look.
pub const SIZED_A_LOOK: usize = 40;

/// One kind's share.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Share {
    /// Of the card; 0: no share.
    pub percent: u32,
    /// Keep the old ones when it is full (else the oldest is overwritten).
    pub keep: bool,
}

impl Share {
    /// Whether the kind has a share.
    pub fn is_set(&self) -> bool {
        self.percent > 0
    }

    /// Whether the oldest go for new ones.
    pub fn overwrites(&self) -> bool {
        self.is_set() && !self.keep
    }

    /// Bytes on a card of `total` bytes.
    pub fn limit(&self, total: u64) -> u64 {
        total / 100 * u64::from(self.percent)
    }
}

/// Both shares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shares {
    /// Event clips (impacts, also while parked, and marked moments).
    pub event: Share,
    /// Parking clips.
    pub parking: Share,
}

impl Shares {
    /// Whether any kind has a share.
    pub fn any(&self) -> bool {
        self.event.is_set() || self.parking.is_set()
    }

    /// Why the settings can't be taken: the id and the reason.
    pub fn check(&self) -> Result<(), (&'static str, String)> {
        if self.event.percent + self.parking.percent > MAX_SUM {
            return Err((
                "card_parking_percent",
                format!("event and parking clips together at most {MAX_SUM} %"),
            ));
        }
        // Event clips without a limit fill what is left of the card and stop the recording
        // when nothing may be deleted. Kept parking clips would bring that day forward.
        if self.parking.is_set() && self.parking.keep && !self.event.is_set() {
            return Err((
                "card_event_percent",
                "needed while old parking clips are kept".to_owned(),
            ));
        }
        Ok(())
    }

    /// The share of the clips in `category`.
    pub fn of(&self, category: Category) -> Share {
        match category {
            Category::Event => self.event,
            Category::Parking => self.parking,
            _ => Share::default(),
        }
    }
}

/// What is known of a closed set.
#[derive(Debug, Clone, Copy)]
struct Known {
    /// How many files it had: another number means it has changed.
    files: usize,
    bytes: u64,
    own: bool,
}

/// The closed sets sized so far, by id. About 100 bytes a set.
#[derive(Debug, Default)]
pub struct Sizes(HashMap<String, Known>);

/// What a look found of one kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Used {
    /// Bytes of recorderd's own clips.
    pub bytes: u64,
    /// The next clip set does not fit in the share.
    pub full: bool,
}

/// What a look at the shares found and did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Event clips.
    pub event: Used,
    /// Parking clips.
    pub parking: Used,
    /// Ids of the deleted sets.
    pub deleted: Vec<String>,
    /// Another look is due at once: not every set is sized yet, or a share is still over.
    pub more: bool,
    /// Every set is sized. Before that nothing is deleted and no share counts as full.
    pub complete: bool,
}

/// What a look needs to know.
pub struct Look<'a> {
    /// The card's root.
    pub root: &'a Path,
    /// The owner's shares.
    pub shares: Shares,
    /// The card's size.
    pub total_bytes: u64,
    /// What a clip set takes at the measured bit rate: a share is full when one more does
    /// not fit.
    pub set_bytes: u64,
    /// Files being written, relative to the root.
    pub open: &'a HashSet<String>,
    /// Sets the engine has in memory, by their name without the type code.
    pub newest: &'a HashSet<String>,
}

impl Look<'_> {
    fn is_open(&self, s: &ClipSet) -> bool {
        s.files.iter().any(|f| self.open.contains(f))
    }

    /// Whether `s`, an own closed set, may go: not one of the newest, and with no second name.
    fn may_go(&self, s: &ClipSet) -> bool {
        !self.newest.contains(s.base.get(2..).unwrap_or("")) && !has_second_name(self.root, s)
    }
}

/// Whether a file of `s` is also in another folder that clips are moved from or to: after a
/// power cut in the middle of a move both names have the same clusters, and removing either
/// frees them ([`crate::storage::moved_to_event`]).
pub fn has_second_name(root: &Path, s: &ClipSet) -> bool {
    let others: &[(&str, &str)] = match s.category {
        Category::Event => &[("Normal", "NO"), ("Parking", "PA"), ("Lapse", "LA")],
        _ => &[("Event", "EV"), ("Event", "MK")],
    };
    s.files.iter().any(|f| {
        let mut parts = f.splitn(3, '/').skip(1);
        let (Some(dir), Some(name)) = (parts.next(), parts.next()) else {
            return false;
        };
        let Some(rest) = name.get(2..) else {
            return false;
        };
        others
            .iter()
            .any(|(folder, code)| root.join(format!("{folder}/{dir}/{code}{rest}")).exists())
    })
}

fn bytes_of(root: &Path, s: &ClipSet) -> u64 {
    s.files
        .iter()
        .filter_map(|f| std::fs::metadata(root.join(f)).ok())
        .map(|m| m.len())
        .sum()
}

/// Counts the clips of the kinds that have a share and deletes the oldest of those that
/// overwrite, with `delete`, which says whether the set is gone. Runs on the card writer.
pub fn look(at: &Look<'_>, sizes: &mut Sizes, delete: &mut dyn FnMut(&ClipSet) -> bool) -> Outcome {
    let mut out = Outcome {
        complete: true,
        ..Outcome::default()
    };
    let mut seen = HashSet::new();
    let mut to_size = SIZED_A_LOOK;
    let mut kinds = Vec::new();
    for category in [Category::Event, Category::Parking] {
        if !at.shares.of(category).is_set() {
            continue;
        }
        let mut own = Vec::new();
        let mut bytes = 0;
        for s in scan_names_in(at.root, category) {
            if at.is_open(&s) {
                // Still growing: sized every time, and never deleted.
                bytes += bytes_of(at.root, &s);
                continue;
            }
            let id = s.id();
            let known = match sizes.0.get(&id).filter(|k| k.files == s.files.len()) {
                Some(k) => *k,
                None if to_size == 0 => {
                    out.complete = false;
                    continue;
                }
                None => {
                    to_size -= 1;
                    let own = set_is_own(at.root, &s);
                    let k = Known {
                        files: s.files.len(),
                        bytes: if own { bytes_of(at.root, &s) } else { 0 },
                        own,
                    };
                    sizes.0.insert(id.clone(), k);
                    k
                }
            };
            seen.insert(id);
            if known.own {
                bytes += known.bytes;
                own.push((s, known.bytes));
            }
        }
        kinds.push((category, bytes, own));
    }
    if !out.complete {
        out.more = true;
        return out;
    }
    sizes.0.retain(|id, _| seen.contains(id));
    let mut left = DELETED_A_LOOK;
    for (category, mut bytes, own) in kinds {
        let share = at.shares.of(category);
        let limit = share.limit(at.total_bytes);
        let over = |bytes: u64| bytes.saturating_add(at.set_bytes) > limit;
        if share.overwrites() {
            for (s, size) in own.iter().filter(|(s, _)| at.may_go(s)) {
                if !over(bytes) {
                    break;
                }
                if left == 0 {
                    out.more = true;
                    break;
                }
                left -= 1;
                if delete(s) {
                    sizes.0.remove(&s.id());
                    bytes -= size;
                    out.deleted.push(s.id());
                }
            }
        }
        let used = Used {
            bytes,
            full: over(bytes),
        };
        match category {
            Category::Event => out.event = used,
            _ => out.parking = used,
        }
    }
    out
}

/// After a loop pass that could not free `need`: the oldest parking clips, then the oldest
/// event clips, of the kinds whose old clips may be overwritten, until it is free. Updates
/// `out` as the pass itself would have. Kept kinds are not touched.
pub fn squeeze(
    storage: &dyn Storage,
    need: u64,
    at: &Look<'_>,
    out: &mut LoopOutcome,
    delete: &mut dyn FnMut(&ClipSet) -> bool,
) -> io::Result<()> {
    for category in [Category::Parking, Category::Event] {
        if out.ok || !at.shares.of(category).overwrites() {
            continue;
        }
        for s in scan_names_in(at.root, category) {
            if out.ok {
                break;
            }
            if at.is_open(&s) || !at.may_go(&s) || !set_is_own(at.root, &s) || !delete(&s) {
                continue;
            }
            let free = storage.space()?.free_bytes;
            out.freed += free.saturating_sub(out.free_bytes);
            out.free_bytes = free;
            out.deleted.push(s.id());
            out.ok = free >= need;
            out.exhausted = !out.ok;
        }
    }
    Ok(())
}
