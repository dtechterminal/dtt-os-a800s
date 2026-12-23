//! Video from the encoder to the card without the processor (README "Direct card writing").
//!
//! The encoder leaves every access unit in its ring, which holds about a second. Until this
//! module the feed copied it out with the processor, and the card writer handed it to the
//! page cache, which copied it again. Here the chip's copy engine moves it into a block of
//! this module's memory ([`Stage::frame`]), and the card writer has the engine join the
//! fragment in one of its two output blocks ([`Gather`]), from which the card controller
//! takes it (`O_DIRECT`). The processor writes the few bytes that are its own: the NAL
//! lengths, the `moof`, the audio.
//!
//! The memory is [`BLOCK`]-sized blocks that are contiguous for the engine. A stream fills
//! one block at a time; a block is free again when nobody holds a frame of it (the queue, the
//! fragment on its way to the card, a live viewer's GOP). Frames are not moved and never wait:
//! without a free block the feed copies as before, into memory of its own ([`Stat::full`]).
//!
//! The device is the kernel module `dtt_vstage` (`os/board/a800s/modules/dtt_vstage`); the
//! tests have a stand-in.

use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use serde_json::{Value, json};

#[cfg(target_os = "linux")]
pub mod dev;

/// Size of a block.
pub const BLOCK: usize = 1 << 20;
/// What the direct writes are aligned to, in the file and in memory, and so the length of
/// the init segment and of every fragment of a file written that way.
pub const ALIGN: usize = 4096;
/// Kept free at both ends of a block: the engine's copies need not begin or end on a cache
/// line, and the module wants room beside those that do not.
const MARGIN: usize = 256;
/// Blocks for the card writer's output, at the front.
const OUT_BLOCKS: usize = 2;
/// Bytes joined for one write to the card.
pub const CHUNK: usize = BLOCK - 2 * ALIGN;
/// Below this the processor copies: a call to the engine costs more.
const SMALL: usize = 16 << 10;
/// Clusters asked for at a time.
pub const AHEAD: usize = 32 << 20;
/// Copies in a row that went wrong before the stage is not used any more.
const GIVE_UP: u32 = 3;

/// A file's sizes as the file system has them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sizes {
    /// The file's length.
    pub size: u64,
    /// Up to where a direct write is allowed.
    pub mapped: u64,
    /// Up to where it has clusters.
    pub allocated: u64,
}

/// What the kernel module does.
pub trait Dev: Send + Sync {
    /// The blocks, one behind the other, and how many there are.
    fn memory(&self) -> (*mut u8, usize);
    /// Copies `len` bytes of media memory at `phys` into a block.
    fn copy_media(&self, phys: u64, block: usize, off: usize, len: usize) -> io::Result<()>;
    /// Copies between two different blocks.
    fn copy(&self, from: (usize, usize), to: (usize, usize), len: usize) -> io::Result<()>;
    /// Whether direct writes behind the end of a file work in this directory. Makes and
    /// removes a file of its own.
    fn check_dir(&self, dir: &Path) -> io::Result<()>;
    /// The file at `path`, which exists, for direct writes.
    fn open_direct(&self, path: &Path) -> io::Result<File>;
    /// Clusters for `len` more bytes behind the end; the size stays.
    fn prealloc(&self, file: &File, len: usize) -> io::Result<Sizes>;
    /// Allows one direct write that ends at `upto`.
    fn raise(&self, file: &File, upto: u64) -> io::Result<Sizes>;
}

/// Counters (`pipeline.stage` in status).
#[derive(Debug, Default)]
pub struct Stat {
    frames: AtomicU64,
    bytes: AtomicU64,
    /// Frames that found no free block.
    full: AtomicU64,
    /// Frames too long for a block.
    long: AtomicU64,
    /// Copies the engine refused, or whose bytes were not the encoder's.
    bad: AtomicU64,
    /// Fragments and bytes written directly.
    writes: AtomicU64,
    write_bytes: AtomicU64,
    /// Files that went back to the page cache.
    left: AtomicU64,
    /// Fewest free blocks seen.
    min_free: AtomicU32,
}

/// The memory and who uses it.
pub struct Stage {
    dev: Box<dyn Dev>,
    base: *mut u8,
    blocks: usize,
    /// Per block: how many frames of it are held, and one more while a stream fills it.
    held: Vec<AtomicU32>,
    out_taken: AtomicBool,
    bad_in_row: AtomicU32,
    off: AtomicBool,
    /// Counters.
    pub stat: Stat,
}

// SAFETY: `base` is memory that lives as long as `dev`; which part of it may be written is
// decided by `held` (a frame's bytes only while it is not shared) and `out_taken`.
unsafe impl Send for Stage {}
// SAFETY: as above.
unsafe impl Sync for Stage {}

static GLOBAL: OnceLock<Arc<Stage>> = OnceLock::new();

/// The stage on the kernel module's device.
pub fn open() -> io::Result<Arc<Stage>> {
    #[cfg(target_os = "linux")]
    return Stage::new(Box::new(dev::Module::open()?));
    #[cfg(not(target_os = "linux"))]
    Err(io::ErrorKind::Unsupported.into())
}

/// The stage of this run, if [`install`] was called.
pub fn global() -> Option<Arc<Stage>> {
    GLOBAL.get().cloned()
}

/// Makes `stage` the one the card writer and the encoder feeds use. Before they start.
pub fn install(stage: Arc<Stage>) {
    let _ = GLOBAL.set(stage);
}

impl Stage {
    /// A stage on `dev`; an error if it has too few blocks.
    pub fn new(dev: Box<dyn Dev>) -> io::Result<Arc<Self>> {
        let (base, blocks) = dev.memory();
        if blocks < OUT_BLOCKS + 4 {
            return Err(io::Error::other(format!("only {blocks} blocks")));
        }
        Ok(Arc::new(Self {
            dev,
            base,
            blocks,
            held: (0..blocks).map(|_| AtomicU32::new(0)).collect(),
            out_taken: AtomicBool::new(false),
            bad_in_row: AtomicU32::new(0),
            off: AtomicBool::new(false),
            stat: Stat {
                min_free: AtomicU32::new((blocks - OUT_BLOCKS) as u32),
                ..Stat::default()
            },
        }))
    }

    /// The device.
    pub fn dev(&self) -> &dyn Dev {
        &*self.dev
    }

    /// Whether frames still go through it.
    pub fn active(&self) -> bool {
        !self.off.load(Ordering::Relaxed)
    }

    fn at(&self, block: usize, off: usize) -> *mut u8 {
        debug_assert!(block < self.blocks && off <= BLOCK);
        // SAFETY: inside the mapping.
        unsafe { self.base.add(block * BLOCK + off) }
    }

    fn free_blocks(&self) -> u32 {
        let free = |h: &&AtomicU32| h.load(Ordering::Relaxed) == 0;
        self.held[OUT_BLOCKS..].iter().filter(free).count() as u32
    }

    /// Room for a frame of `len` bytes in the block `fill` fills, or in the next free one.
    /// Its bytes are whatever was there before.
    pub fn frame(self: &Arc<Self>, fill: &mut Fill, len: usize) -> Option<Frame> {
        if !self.active() || len == 0 {
            return None;
        }
        if len > BLOCK - 2 * MARGIN {
            self.stat.long.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        if let Some((b, at)) = &mut fill.block {
            if self.held[*b].load(Ordering::Acquire) == 1 {
                // Nobody has a frame of it any more: from the front again.
                *at = MARGIN;
            }
            if *at + len > BLOCK - MARGIN {
                self.release(*b);
                fill.block = None;
            }
        }
        if fill.block.is_none() {
            let taken = (OUT_BLOCKS..self.blocks).find(|b| {
                self.held[*b]
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            });
            let Some(b) = taken else {
                self.stat.full.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            fill.block = Some((b, MARGIN));
            fill.stage = Some(self.clone());
            let free = self.free_blocks();
            self.stat.min_free.fetch_min(free, Ordering::Relaxed);
        }
        let (block, at) = fill.block.as_mut()?;
        let (block, off) = (*block, *at);
        *at = (off + len).next_multiple_of(64);
        self.held[block].fetch_add(1, Ordering::Relaxed);
        Some(Frame {
            stage: self.clone(),
            block,
            off,
            len,
        })
    }

    fn release(&self, block: usize) {
        self.held[block].fetch_sub(1, Ordering::Release);
    }

    /// Counts a frame that came through the engine (`good`) or did not. After three in a row
    /// that did not, no more are tried.
    pub fn frame_done(&self, len: usize, good: bool) {
        if good {
            self.bad_in_row.store(0, Ordering::Relaxed);
            self.stat.frames.fetch_add(1, Ordering::Relaxed);
            self.stat.bytes.fetch_add(len as u64, Ordering::Relaxed);
            return;
        }
        self.stat.bad.fetch_add(1, Ordering::Relaxed);
        if self.bad_in_row.fetch_add(1, Ordering::Relaxed) + 1 >= GIVE_UP
            && !self.off.swap(true, Ordering::Relaxed)
        {
            eprintln!(
                "recorderd: stage: {GIVE_UP} copies in a row went wrong; the feeds copy \
                 themselves from here on"
            );
        }
    }

    /// Counts a fragment written directly.
    pub fn wrote(&self, bytes: usize) {
        self.stat.writes.fetch_add(1, Ordering::Relaxed);
        let n = &self.stat.write_bytes;
        n.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Counts a file that goes back to the page cache.
    pub fn left(&self) {
        self.stat.left.fetch_add(1, Ordering::Relaxed);
    }

    /// Status.
    pub fn json(&self) -> Value {
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let s = &self.stat;
        json!({
            "active": self.active(),
            "blocks": self.blocks - OUT_BLOCKS,
            "free": self.free_blocks(),
            "min_free": s.min_free.load(Ordering::Relaxed),
            "frames": n(&s.frames),
            "bytes": n(&s.bytes),
            "full": n(&s.full),
            "long": n(&s.long),
            "bad": n(&s.bad),
            "writes": n(&s.writes),
            "write_bytes": n(&s.write_bytes),
            "left": n(&s.left),
        })
    }
}

/// The block a stream fills. One per feed.
#[derive(Default)]
pub struct Fill {
    stage: Option<Arc<Stage>>,
    block: Option<(usize, usize)>,
}

impl Drop for Fill {
    fn drop(&mut self) {
        if let (Some(s), Some((b, _))) = (&self.stage, self.block) {
            s.release(b);
        }
    }
}

/// A frame's bytes in a block. Written by its owner alone, before it is shared.
pub struct Frame {
    stage: Arc<Stage>,
    block: usize,
    off: usize,
    len: usize,
}

impl Frame {
    /// Has the engine copy media memory to `at` in this frame.
    pub fn copy_media(&mut self, phys: u64, at: usize, len: usize) -> io::Result<()> {
        if at + len > self.len {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (b, o) = (self.block, self.off + at);
        self.stage.dev.copy_media(phys, b, o, len)
    }

    /// Block and offset of a slice of a frame of `stage`.
    fn place(stage: &Stage, b: &[u8]) -> Option<(usize, usize)> {
        let at = (b.as_ptr() as usize).checked_sub(stage.base as usize)?;
        (at + b.len() <= stage.blocks * BLOCK).then_some((at / BLOCK, at % BLOCK))
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.stage.release(self.block);
    }
}

impl Deref for Frame {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: inside the block, which is not handed out again while this frame holds it.
        unsafe { std::slice::from_raw_parts(self.stage.at(self.block, self.off), self.len) }
    }
}

impl DerefMut for Frame {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and frames do not overlap; `&mut self` is the only way to write.
        unsafe { std::slice::from_raw_parts_mut(self.stage.at(self.block, self.off), self.len) }
    }
}

/// The card writer's output blocks: joins the pieces of a fragment in file order into chunks
/// of [`CHUNK`] bytes, page aligned.
pub struct Gather {
    stage: Arc<Stage>,
    block: usize,
    len: usize,
}

impl Gather {
    /// The output of `stage`; `None` if somebody has it.
    pub fn new(stage: Arc<Stage>) -> Option<Self> {
        (!stage.out_taken.swap(true, Ordering::AcqRel)).then_some(Self {
            stage,
            block: 0,
            len: 0,
        })
    }

    /// The stage.
    pub fn stage(&self) -> &Arc<Stage> {
        &self.stage
    }

    /// Joins `parts` and hands every full chunk, and what is left at the end, to `out`.
    pub fn join<'a>(
        &mut self,
        parts: impl Iterator<Item = &'a [u8]>,
        mut out: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        self.len = 0;
        for mut p in parts {
            while !p.is_empty() {
                let n = p.len().min(CHUNK - self.len);
                self.put(&p[..n]);
                p = &p[n..];
                if self.len == CHUNK {
                    out(self.chunk())?;
                    self.next();
                }
            }
        }
        if self.len > 0 {
            out(self.chunk())?;
            self.next();
        }
        Ok(())
    }

    fn next(&mut self) {
        self.block = (self.block + 1) % OUT_BLOCKS;
        self.len = 0;
    }

    fn chunk(&self) -> &[u8] {
        // SAFETY: an output block, written only by `put`.
        unsafe { std::slice::from_raw_parts(self.stage.at(self.block, ALIGN), self.len) }
    }

    fn put(&mut self, b: &[u8]) {
        let to = (self.block, ALIGN + self.len);
        let by_engine = b.len() >= SMALL
            && Frame::place(&self.stage, b)
                .is_some_and(|from| self.stage.dev.copy(from, to, b.len()).is_ok());
        if !by_engine {
            // SAFETY: `len + b.len() <= CHUNK`, so inside the output block; `b` is no output.
            unsafe {
                self.stage
                    .at(to.0, to.1)
                    .copy_from_nonoverlapping(b.as_ptr(), b.len())
            };
        }
        self.len += b.len();
    }
}

impl Drop for Gather {
    fn drop(&mut self) {
        self.stage.out_taken.store(false, Ordering::Release);
    }
}

/// A device in ordinary memory, for tests: the media memory is the process's own.
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    /// What the stand-in does wrong, and what it was asked.
    #[derive(Default)]
    pub struct Script {
        /// Copies out of the media memory leave the last byte as it was.
        pub short: AtomicBool,
        /// Every copy is refused.
        pub refuse: AtomicBool,
        /// [`Dev::prealloc`] fails.
        pub no_clusters: AtomicBool,
        /// [`Dev::check_dir`] fails.
        pub no_dir: AtomicBool,
        /// [`Dev::raise`] fails after so many calls (0: never).
        pub raises: AtomicU64,
        /// What to add to a physical address for the process's own (wrapping).
        pub media: AtomicU64,
        /// Copies between blocks.
        pub copies: AtomicU64,
        /// Per call to [`Dev::raise`]: the size before and the end allowed.
        pub raised: Mutex<Vec<(u64, u64)>>,
    }

    struct Fake(Box<[u64]>, usize, Arc<Script>);

    /// A stage of `blocks` blocks of ordinary memory.
    pub fn stage(blocks: usize, script: Arc<Script>) -> Arc<Stage> {
        // Page aligned, as the module's is.
        let words = vec![0u64; (blocks * BLOCK + ALIGN) / 8].into_boxed_slice();
        Stage::new(Box::new(Fake(words, blocks, script))).expect("blocks")
    }

    impl Dev for Fake {
        fn memory(&self) -> (*mut u8, usize) {
            let p = self.0.as_ptr() as usize;
            (p.next_multiple_of(ALIGN) as *mut u8, self.1)
        }
        fn copy_media(&self, phys: u64, block: usize, off: usize, len: usize) -> io::Result<()> {
            if self.2.refuse.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let len = len - usize::from(self.2.short.load(Ordering::Relaxed));
            // SAFETY: a test's address of `len` bytes; the target is a frame it owns.
            unsafe {
                let to = self.memory().0.add(block * BLOCK + off);
                let from = phys.wrapping_add(self.2.media.load(Ordering::Relaxed));
                to.copy_from_nonoverlapping(from as usize as *const u8, len);
            }
            Ok(())
        }
        fn copy(&self, from: (usize, usize), to: (usize, usize), len: usize) -> io::Result<()> {
            let ok =
                |(b, o): (usize, usize)| b < self.1 && o >= MARGIN && o + len <= BLOCK - MARGIN;
            assert!(
                ok(from) && ok(to) && from.0 != to.0,
                "{from:?} {to:?} {len}"
            );
            self.2.copies.fetch_add(1, Ordering::Relaxed);
            if self.2.refuse.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let base = self.memory().0;
            // SAFETY: both inside the memory, in different blocks.
            unsafe {
                let to = base.add(to.0 * BLOCK + to.1);
                to.copy_from_nonoverlapping(base.add(from.0 * BLOCK + from.1), len);
            }
            Ok(())
        }
        fn check_dir(&self, _: &Path) -> io::Result<()> {
            match self.2.no_dir.load(Ordering::Relaxed) {
                true => Err(io::Error::other("not this file system")),
                false => Ok(()),
            }
        }
        fn open_direct(&self, path: &Path) -> io::Result<File> {
            File::options().write(true).open(path)
        }
        fn prealloc(&self, file: &File, len: usize) -> io::Result<Sizes> {
            if self.2.no_clusters.load(Ordering::Relaxed) {
                return Err(io::Error::from_raw_os_error(libc::ENOSPC));
            }
            let size = file.metadata()?.len();
            Ok(Sizes {
                size,
                mapped: size,
                allocated: size + len as u64,
            })
        }
        fn raise(&self, file: &File, upto: u64) -> io::Result<Sizes> {
            let size = file.metadata()?.len();
            let mut raised = self.2.raised.lock().unwrap();
            let most = self.2.raises.load(Ordering::Relaxed);
            if most > 0 && raised.len() as u64 >= most {
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
            raised.push((size, upto));
            Ok(Sizes {
                size,
                mapped: upto,
                allocated: upto,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Script, stage};
    use super::*;

    fn fill(f: &mut Frame, seed: u8) {
        for (i, b) in f.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(31) ^ seed;
        }
    }

    #[test]
    fn frames_keep_their_bytes_until_the_last_holder_is_gone() {
        let s = stage(6, Arc::default());
        let mut front = Fill::default();
        let mut rear = Fill::default();
        // Four blocks: six frames of 400 kB fit for one stream (two a block) while the other
        // has its own block.
        let mut held: Vec<(Frame, u8)> = Vec::new();
        for i in 0..6 {
            let mut f = s.frame(&mut front, 400_000).expect("room");
            fill(&mut f, i);
            held.push((f, i));
        }
        let mut r = s.frame(&mut rear, 100_000).expect("a block of its own");
        fill(&mut r, 99);
        assert!(s.frame(&mut front, 400_000).is_none(), "full");
        assert_eq!(s.json()["full"], 1);
        for (f, seed) in held.iter_mut() {
            let want: Vec<u8> = (0..f.len())
                .map(|i| (i as u8).wrapping_mul(31) ^ *seed)
                .collect();
            assert!(**f == want[..], "frame {seed}");
        }
        // The oldest block comes back only with both of its frames.
        held.remove(0);
        assert!(s.frame(&mut front, 400_000).is_none());
        held.remove(0);
        assert!(s.frame(&mut front, 400_000).is_some());
        drop((held, r));
        drop((front, rear));
        assert_eq!(s.free_blocks(), 4);
    }

    #[test]
    fn a_stream_whose_frames_are_gone_stays_in_its_block() {
        let s = stage(6, Arc::default());
        let mut f = Fill::default();
        for _ in 0..100 {
            assert!(s.frame(&mut f, 700_000).is_some());
        }
        assert_eq!(s.json()["min_free"], 3);
        assert!(s.frame(&mut f, BLOCK).is_none());
        assert_eq!(s.json()["long"], 1);
    }

    #[test]
    fn a_fragment_is_joined_in_order_whatever_its_pieces() {
        let script: Arc<Script> = Arc::default();
        let s = stage(8, script.clone());
        let mut fl = Fill::default();
        let mut g = Gather::new(s.clone()).unwrap();
        assert!(Gather::new(s.clone()).is_none(), "one user");
        let mut frames = Vec::new();
        for (i, len) in [150_001, 7, 900_000, 16_384, 333_333, 64]
            .into_iter()
            .enumerate()
        {
            let mut f = s.frame(&mut fl, len).unwrap();
            fill(&mut f, i as u8);
            frames.push(f);
        }
        let head = vec![0xaa; 1234];
        let own = vec![0xbb; 1_500_000]; // memory that is not the stage's
        let parts = || {
            std::iter::once(&head[..])
                .chain(frames.iter().map(|f| &f[3..]))
                .chain([&own[..], &head[..5]])
        };
        for refuse in [false, true] {
            script.refuse.store(refuse, Ordering::Relaxed);
            let (mut got, mut sizes) = (Vec::new(), Vec::new());
            g.join(parts(), |c| {
                assert_eq!(c.as_ptr() as usize % ALIGN, 0);
                got.extend_from_slice(c);
                sizes.push(c.len());
                Ok(())
            })
            .unwrap();
            assert!(got == parts().collect::<Vec<_>>().concat());
            assert!(
                sizes[..sizes.len() - 1].iter().all(|n| *n == CHUNK),
                "{sizes:?}"
            );
        }
        // The three long pieces, each time; what a chunk's end leaves of one is short.
        assert_eq!(script.copies.load(Ordering::Relaxed), 6);
        drop(g);
        assert!(Gather::new(s).is_some());
    }

    #[test]
    fn three_bad_copies_in_a_row_end_it() {
        let s = stage(6, Arc::default());
        let mut f = Fill::default();
        for good in [false, false, true, false, false] {
            s.frame_done(1, good);
        }
        assert!(s.frame(&mut f, 100).is_some());
        s.frame_done(1, false);
        assert!(!s.active() && s.frame(&mut f, 100).is_none());
    }
}
