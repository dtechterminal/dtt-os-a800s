//! Clip lengths for the listing (API.md §8.2). recorderd's clips do not say how long they are
//! ([`crate::files::mp4_duration`]: a read per fragment, 60 for a one-minute clip), so a
//! request never waits for one: the listing gives the lengths known here, asks for the others
//! ([`Lengths::want`]), and a later listing has them.
//!
//! They are read on one thread, a clip at a time with a pause in between, at the lowest CPU
//! and idle I/O priority: the recorder writes to the same card. The thread exists only while
//! something is asked for; nothing starts it but a listing. It waits while the recorder says the
//! card is slow, and has no file open while the card is formatted ([`Lengths::card_state`],
//! [`Lengths::close_for_format`]). Lengths are kept in memory (not on the flash or the card), by
//! path, size and modification time.

use std::collections::{BTreeSet, HashMap};
use std::fs::{File, Metadata};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::files::{clip_length, is_bad_file};

/// Clips that wait to be read at most: two of the longest pages. Past it the oldest are
/// dropped; the next listing they are in asks again.
pub const MAX_WAITING: usize = 400;
/// Lengths kept at most (a 128 GB card holds about 2,000 clip sets).
const MAX_KEPT: usize = 8192;
/// The card's time for the recorder between two clips.
const PAUSE: Duration = Duration::from_millis(100);
/// How often a slow card is looked at again, and how long it is waited for before everything
/// that waits is dropped (as a paused download, API.md §8.4).
const SLOW_POLL: Duration = Duration::from_millis(250);
const SLOW_MAX: Duration = Duration::from_secs(30);
/// `slow` is the recorder's word for its last writes. It counts for this long after it was last
/// said: a recorder that is gone does not take it back.
const SLOW_KEPT: Duration = Duration::from_secs(30);
/// No clip is opened for this long after a format was asked for. The recorder answers before it
/// unmounts the card and tries that for 3 s; by the end of this its status says how it went.
const FORMAT_TIME: Duration = Duration::from_secs(30);
/// How long a format waits for the clips being read to be closed: a read or two of a slow card.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// A file modified this recently may still grow: its length is not read for the listing.
const SETTLED: Duration = Duration::from_secs(10);

/// What tells a file from an earlier or later state of itself.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    size: u64,
    mtime: SystemTime,
}

impl Stamp {
    fn of(md: &Metadata) -> Stamp {
        Stamp {
            size: md.len(),
            mtime: md.modified().unwrap_or(UNIX_EPOCH),
        }
    }

    /// Not written for a while. A date further ahead than that is a closed file from before
    /// the clock was corrected backwards (as `v1::files::growing`).
    fn settled(&self) -> bool {
        let away = match SystemTime::now().duration_since(self.mtime) {
            Ok(age) => age,
            Err(ahead) => ahead.duration(),
        };
        away >= SETTLED
    }
}

/// What is known of a clip's length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    /// Seconds.
    Known(f64),
    /// Read, and it has none (damaged, or not an MP4). Not read again until it changes.
    Missing,
    /// Not read yet.
    Unread,
    /// Still being written, or just closed.
    Growing,
}

/// What the card's state allows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Card {
    Free,
    /// The recorder's writes are slow: what waits goes on waiting.
    Slow,
    /// Being formatted, missing or failing: nothing is opened, and what waits is dropped.
    Away,
}

#[derive(Default)]
struct Inner {
    kept: HashMap<PathBuf, (Stamp, Option<f64>)>,
    /// (start time and index from the clip's name, path): the last is the newest.
    waiting: BTreeSet<(String, PathBuf)>,
    /// The thread runs. Changed only under the lock, with `waiting` empty when it ends.
    running: bool,
    /// As last said, and when ([`Inner::card`]).
    said: Option<(Card, Instant)>,
    /// A format was asked for ([`FORMAT_TIME`]).
    closed_until: Option<Instant>,
    /// Clips open now.
    open: usize,
}

impl Inner {
    fn card(&self) -> Card {
        match self.said {
            Some((Card::Slow, at)) if at.elapsed() >= SLOW_KEPT => Card::Free,
            Some((card, _)) => card,
            None => Card::Free,
        }
    }

    /// No clip may be open.
    fn closed(&self) -> bool {
        self.card() == Card::Away || self.closed_until.is_some_and(|t| Instant::now() < t)
    }
}

/// The lengths read so far and the clips waiting to be read.
#[derive(Default)]
pub struct Lengths {
    inner: Mutex<Inner>,
    /// A clip was closed.
    clip_closed: Condvar,
    #[cfg(test)]
    reads: AtomicUsize,
}

/// A clip is open; dropped after its file.
pub(crate) struct Open<'a>(&'a Lengths);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.lock().open -= 1;
        self.0.clip_closed.notify_all();
    }
}

impl Lengths {
    /// The card's state as the status has it (`sd.state`, API.md §5.2), at every sample.
    pub fn card_state(&self, state: &str) {
        let mut g = self.lock();
        let card = match state {
            "ok" | "full" => Card::Free,
            "slow" => Card::Slow,
            _ => Card::Away,
        };
        g.said = Some((card, Instant::now()));
        if card == Card::Away {
            g.waiting.clear();
        }
    }

    /// Before the card is formatted: drops what waits, has the clips being read closed (at the
    /// next read of each) and opens none for [`FORMAT_TIME`].
    pub fn close_for_format(&self) {
        let mut g = self.lock();
        g.closed_until = Some(Instant::now() + FORMAT_TIME);
        g.waiting.clear();
        let _ = self
            .clip_closed
            .wait_timeout_while(g, CLOSE_WAIT, |g| g.open > 0);
    }

    /// Whether clips are read now: the card is neither slow nor away, and no format is due.
    pub fn reading(&self) -> bool {
        let g = self.lock();
        g.card() == Card::Free && !g.closed()
    }

    /// Whether a clip a phone waits for may be read: the card is there and no format is due.
    pub fn usable(&self) -> bool {
        let g = self.lock();
        matches!(g.card(), Card::Free | Card::Slow) && !g.closed()
    }

    /// Whether the thread that reads lengths runs.
    pub fn busy(&self) -> bool {
        self.lock().running
    }

    /// Announces a clip about to be opened; `None` when none may be.
    pub(crate) fn open(&self) -> Option<Open<'_>> {
        let mut g = self.lock();
        if g.closed() {
            return None;
        }
        g.open += 1;
        Some(Open(self))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What is known without touching the card; `md` is the file's state now.
    pub fn known(&self, path: &Path, md: &Metadata) -> Length {
        let stamp = Stamp::of(md);
        if let Some((s, d)) = self.lock().kept.get(path)
            && *s == stamp
        {
            return d.map_or(Length::Missing, Length::Known);
        }
        if stamp.settled() {
            Length::Unread
        } else {
            Length::Growing
        }
    }

    /// The length, read now if it is not known (a request for one clip).
    pub fn read(&self, path: &Path) -> Option<f64> {
        self.read_with(path, || {})
    }

    /// [`Lengths::read`]; `before` is called before each read of the file.
    fn read_with(&self, path: &Path, mut before: impl FnMut()) -> Option<f64> {
        let _open = self.open()?;
        // One open file from here on: its state and its contents belong together.
        let f = File::open(path).ok()?;
        let md = f.metadata().ok()?;
        match self.known(path, &md) {
            Length::Known(d) => return Some(d),
            Length::Missing => return None,
            Length::Unread | Length::Growing => {}
        }
        random_access(&f);
        #[cfg(test)]
        self.reads.fetch_add(1, Ordering::Relaxed);
        let go = || {
            before();
            !self.lock().closed()
        };
        let d = match clip_length(&f, go) {
            Ok(d) => Some(d),
            Err(e) if is_bad_file(&e) => None,
            // The card's fault, or stopped for a format: the next listing asks again.
            Err(_) => return None,
        };
        let stamp = Stamp::of(&md);
        // Not kept if it was written to meanwhile.
        if stamp.settled() && f.metadata().is_ok_and(|now| Stamp::of(&now) == stamp) {
            let mut g = self.lock();
            if g.kept.len() >= MAX_KEPT {
                g.kept.clear();
            }
            g.kept.insert(path.to_path_buf(), (stamp, d));
        }
        d
    }

    /// Asks for the lengths of `paths`, read later in the background, newest clip first.
    pub fn want(self: &Arc<Self>, paths: Vec<PathBuf>) {
        if self.add(paths) {
            let me = self.clone();
            let started = std::thread::Builder::new()
                .name("clip-lengths".into())
                .stack_size(128 << 10)
                .spawn(move || me.work());
            if started.is_err() {
                self.stop();
            }
        }
    }

    /// Queues `paths`. True when the caller has to start the thread.
    fn add(&self, paths: Vec<PathBuf>) -> bool {
        let mut g = self.lock();
        if g.closed() {
            return false;
        }
        for p in paths {
            let when = p
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.get(2..24))
                .unwrap_or_default()
                .to_owned();
            g.waiting.insert((when, p));
            if g.waiting.len() > MAX_WAITING {
                g.waiting.pop_first();
            }
        }
        !g.waiting.is_empty() && !std::mem::replace(&mut g.running, true)
    }

    /// Drops what waits; the thread ends.
    fn stop(&self) {
        let mut g = self.lock();
        g.waiting.clear();
        g.running = false;
    }

    /// The newest waiting clip, or `None` when the thread has nothing left to do.
    fn next(&self) -> Option<PathBuf> {
        let mut g = self.lock();
        let next = g.waiting.pop_last();
        g.running = next.is_some();
        next.map(|(_, p)| p)
    }

    fn work(&self) {
        lowest_priority();
        let _io = crate::v1::files::IdleIo::enter();
        while let Some(p) = self.next() {
            if !self.card_is_free() {
                return self.stop();
            }
            // A clip deleted while it waited does not open, and nothing is kept of it.
            let _ = self.read(&p);
            std::thread::sleep(PAUSE);
        }
    }

    /// Waits while the recorder's writes are slow; false if they stay so, or no clip may be
    /// opened.
    fn card_is_free(&self) -> bool {
        let since = Instant::now();
        while !self.reading() {
            if self.lock().closed() || since.elapsed() >= SLOW_MAX {
                return false;
            }
            std::thread::sleep(SLOW_POLL);
        }
        true
    }
}

/// Tells the kernel not to read ahead: a clip is read in small pieces far apart.
pub(crate) fn random_access(f: &File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: a hint on an open descriptor; it takes integers only.
        unsafe {
            libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = f;
}

/// Nice 19 for the calling thread only (Linux; no-op elsewhere).
fn lowest_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: gettid has no arguments; setpriority takes integers.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 19);
    }
}

#[cfg(test)]
impl Lengths {
    /// Clips opened and read so far.
    pub(crate) fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }

    /// Waits until everything asked for has been read and the thread is gone.
    pub(crate) fn wait_idle(&self) {
        let until = Instant::now() + Duration::from_secs(60);
        while self.lock().running {
            assert!(Instant::now() < until, "the lengths thread does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    /// An MP4 that says it is `secs` long.
    pub(crate) fn mp4(secs: u32) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&(secs * 1000).to_be_bytes());
        let bx = |typ: &[u8; 4], body: &[u8]| {
            let mut b = (8 + body.len() as u32).to_be_bytes().to_vec();
            b.extend_from_slice(typ);
            b.extend_from_slice(body);
            b
        };
        [bx(b"ftyp", b"isom"), bx(b"moov", &bx(b"mvhd", &mvhd))].concat()
    }

    pub(crate) fn set_age(p: &Path, age: Duration) {
        File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    const OLD: Duration = Duration::from_secs(3600);

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d =
                std::env::temp_dir().join(format!("camweb-lengths-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }

        fn clip(&self, index: u32, secs: u32) -> PathBuf {
            let p = self.0.join(format!("NO20261217-101500-{index:06}F.mp4"));
            std::fs::write(&p, mp4(secs)).unwrap();
            set_age(&p, OLD);
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn known(l: &Lengths, p: &Path) -> Length {
        l.known(p, &std::fs::metadata(p).unwrap())
    }

    #[test]
    fn wanted_lengths_are_read_once_and_the_thread_ends() {
        let d = Dir::new("once");
        let l = Arc::new(Lengths::default());
        let (a, b) = (d.clip(1, 60), d.clip(2, 30));
        assert_eq!(known(&l, &a), Length::Unread);
        // Nothing to do: no thread.
        l.want(Vec::new());
        assert!(!l.lock().running);
        l.want(vec![a.clone(), b.clone()]);
        l.wait_idle();
        assert_eq!(known(&l, &a), Length::Known(60.0));
        assert_eq!(known(&l, &b), Length::Known(30.0));
        // Asked again: known, and not read again.
        l.want(vec![a.clone()]);
        l.wait_idle();
        assert_eq!(l.reads(), 2);
    }

    #[test]
    fn a_changed_file_has_no_stale_length() {
        let d = Dir::new("changed");
        let l = Lengths::default();
        let p = d.clip(1, 60);
        assert_eq!(l.read(&p), Some(60.0));
        // Same size, other time.
        std::fs::write(&p, mp4(20)).unwrap();
        set_age(&p, OLD / 2);
        assert_eq!(known(&l, &p), Length::Unread);
        assert_eq!(l.read(&p), Some(20.0));
        // Same time, other size.
        let mut longer = mp4(40);
        longer.extend_from_slice(&[0, 0, 0, 8, b'f', b'r', b'e', b'e']);
        let at = std::fs::metadata(&p).unwrap().modified().unwrap();
        std::fs::write(&p, longer).unwrap();
        File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(at)
            .unwrap();
        assert_eq!(known(&l, &p), Length::Unread);
    }

    #[test]
    fn a_growing_file_is_not_kept_and_a_date_ahead_is_a_closed_one() {
        let d = Dir::new("growing");
        let l = Lengths::default();
        let p = d.clip(1, 60);
        set_age(&p, Duration::ZERO);
        assert_eq!(known(&l, &p), Length::Growing);
        // A request for this one clip still gets it.
        assert_eq!(l.read(&p), Some(60.0));
        assert!(l.lock().kept.is_empty());
        // The clock was an hour ahead when it was written.
        File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(SystemTime::now() + OLD)
            .unwrap();
        assert_eq!(l.read(&p), Some(60.0));
        assert_eq!(known(&l, &p), Length::Known(60.0));
    }

    #[test]
    fn a_file_without_a_length_is_not_read_again() {
        let d = Dir::new("junk");
        let l = Lengths::default();
        let p = d.clip(1, 60);
        std::fs::write(&p, b"not an mp4 at all").unwrap();
        set_age(&p, OLD);
        assert_eq!(l.read(&p), None);
        assert_eq!(known(&l, &p), Length::Missing);
    }

    #[test]
    fn the_queue_is_bounded_and_goes_from_the_newest_clip() {
        let l = Lengths::default();
        let path = |i: usize| PathBuf::from(format!("/sd/NO20261217-101500-{i:06}F.mp4"));
        assert!(l.add((0..300).map(path).collect()), "starts the thread");
        assert!(
            !l.add((200..MAX_WAITING + 100).map(path).collect()),
            "one thread, and it runs"
        );
        assert_eq!(l.lock().waiting.len(), MAX_WAITING);
        let order: Vec<PathBuf> = std::iter::from_fn(|| l.next()).collect();
        let want: Vec<PathBuf> = (100..MAX_WAITING + 100).rev().map(path).collect();
        assert!(order == want, "the oldest were dropped");
        assert!(!l.lock().running);
        assert!(l.add(vec![path(1)]), "a new thread for new clips");
    }

    #[test]
    fn a_clip_deleted_while_it_waits_is_passed_over() {
        let d = Dir::new("deleted");
        let l = Arc::new(Lengths::default());
        let (a, gone) = (d.clip(1, 60), d.clip(2, 30));
        assert!(l.add(vec![a.clone(), gone.clone()]));
        std::fs::remove_file(&gone).unwrap();
        l.work();
        assert_eq!(known(&l, &a), Length::Known(60.0));
        let g = l.lock();
        assert_eq!(g.kept.len(), 1);
        assert!(!g.running && g.waiting.is_empty());
    }

    #[test]
    fn nothing_is_read_while_the_card_is_slow() {
        let d = Dir::new("slow");
        let l = Arc::new(Lengths::default());
        let a = d.clip(1, 60);
        l.card_state("slow");
        l.want(vec![a.clone()]);
        std::thread::sleep(PAUSE);
        assert_eq!(l.reads(), 0);
        // A full card is read as any other.
        l.card_state("full");
        l.wait_idle();
        assert_eq!(known(&l, &a), Length::Known(60.0));
    }

    #[test]
    fn slow_is_forgotten_when_the_recorder_does_not_say_it_again() {
        let l = Lengths::default();
        let said = |ago| l.lock().said = Some((Card::Slow, Instant::now() - ago));
        said(SLOW_KEPT / 2);
        assert!(l.usable() && !l.reading());
        said(SLOW_KEPT);
        assert!(l.usable() && l.reading());
    }

    #[test]
    fn a_card_that_is_away_ends_the_reading_and_takes_no_new_clips() {
        let d = Dir::new("away");
        let a = d.clip(1, 60);
        for state in ["formatting", "missing", "error", "needs_format"] {
            let l = Arc::new(Lengths::default());
            assert!(l.add(vec![a.clone()]));
            l.card_state(state);
            assert!(l.lock().waiting.is_empty(), "{state}");
            assert!(!l.add(vec![a.clone()]), "{state}");
            // The thread, which had taken the clip already.
            assert!(!l.card_is_free(), "{state}");
            assert_eq!(l.read(&a), None, "{state}");
            assert_eq!(l.next(), None);
            assert_eq!(l.reads(), 0);
            l.card_state("ok");
            l.want(vec![a.clone()]);
            l.wait_idle();
            assert_eq!(known(&l, &a), Length::Known(60.0), "{state}");
        }
    }

    #[test]
    fn a_clip_being_read_is_closed_at_its_next_read() {
        let d = Dir::new("midway");
        let l = Lengths::default();
        // Boxes too far apart for one read: `moov` is the last of ten.
        let far = [(4096u32).to_be_bytes().as_slice(), b"free", &[0; 4088]].concat();
        let p = d.clip(1, 60);
        std::fs::write(&p, [far.repeat(10), mp4(60)].concat()).unwrap();
        set_age(&p, OLD);
        let mut asked = 0;
        let got = l.read_with(&p, || {
            asked += 1;
            if asked == 3 {
                l.card_state("formatting");
            }
        });
        assert_eq!((got, asked), (None, 3));
        assert_eq!(l.lock().open, 0);
        // Nothing wrong is kept of it.
        l.card_state("ok");
        assert_eq!(known(&l, &p), Length::Unread);
        assert_eq!(l.read(&p), Some(60.0));
    }

    #[test]
    fn a_format_waits_until_the_open_clip_is_closed() {
        let d = Dir::new("format");
        let l = Lengths::default();
        let a = d.clip(1, 60);
        assert!(l.add(vec![a.clone()]));
        let open = l.open().unwrap();
        std::thread::scope(|s| {
            let format = s.spawn(|| {
                l.close_for_format();
                l.lock().open
            });
            while l.reading() {
                std::thread::yield_now();
            }
            drop(open);
            assert_eq!(format.join().unwrap(), 0, "went on with a clip open");
        });
        assert!(l.lock().waiting.is_empty());
        // The status may still say `ok`: the format has only been asked for.
        l.card_state("ok");
        assert!(!l.add(vec![a.clone()]));
        assert_eq!(l.read(&a), None);
        assert_eq!(l.reads(), 0);
        // Its time is over.
        l.lock().closed_until = Some(Instant::now());
        assert_eq!(l.read(&a), Some(60.0));
    }
}
