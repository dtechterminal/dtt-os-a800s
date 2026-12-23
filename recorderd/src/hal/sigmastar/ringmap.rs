//! Reading an encoder's ring through a cached mapping ([`crate::hal::RingRead::Cached`]).
//!
//! `MI_VENC_GetStream` hands every pack out through a mapping that is not cached, and a copy
//! from it runs at about 30 MB/s: 209 s of copying in a run of 1800 s for the 4K stream,
//! 11.6 % of a core (ACCEPT of 21 Dec 2026 on 8b3a38a). The same memory mapped cached is read
//! at the speed of ordinary memory. This module makes that second mapping and says when a
//! byte may be read through it. A stale cache line would put wrong bytes into a clip without
//! any error, so the rules are narrow and everything else is read the way it was.
//!
//! # What the camera's libraries do
//!
//! No SDK header is in the tree or on the build machine. What follows was read from the
//! camera's own code, firmware 2.2.31ww (`libmi_sys.so`, `libmi_venc.so`, `libmi_rgn.so`,
//! `mi_sys.ko`, `mi_venc.ko` and the kernel image, by disassembly: where each function
//! takes its arguments and what it does with them). That is the only source: no header was
//! at hand to compare with. Nothing of it has run on the camera through this module yet.
//!
//! - `MI_VENC_GetStream` maps a channel's whole ring once, with
//!   `MI_SYS_Mmap(base, size, &va, 0)`, and keeps that mapping until the ring changes. Every
//!   pack gets `data = va + (phys - base)`: a pack is one unbroken piece of the ring, and an
//!   access unit that wraps comes as more than one pack. The pack's `offset` is always 0.
//! - `MI_SYS_Mmap(phys: u64, size: u32, va: *mut *mut c_void, cache: u8)`. The kernel wants
//!   `phys` on a 4 KiB boundary, rounds the size up to pages, and takes a range that lies
//!   wholly inside one media heap. It maps the pages into the calling process at once, for
//!   reading and writing. With `cache` 0 the pages are normal memory that is not cached
//!   (write-combining). With `cache` 1 they have the kernel's ordinary protection for user
//!   memory: normal, write-back cached, shared, the attributes of every other cached mapping
//!   of RAM on this SMP kernel. The address is only valid when the call returns 0.
//! - `MI_SYS_FlushInvCache(va: *mut c_void, size: u32)`: for every cache line the range
//!   touches, clean and invalidate by address (`DCCIMVAC`), then a barrier. It asks for no
//!   alignment. The range must be mapped in the caller: the kernel runs the operation on the
//!   caller's address without a fault handler.
//! - `MI_SYS_Munmap(va: *mut c_void, size: u32)`.
//! - The three are not new to the camera. `MI_RGN_GetCanvasInfo` maps a region's canvas
//!   with `MI_SYS_Mmap(phys, size, &va, 1)`, and `MI_RGN_UpdateCanvas` calls
//!   `MI_SYS_FlushInvCache(va, size)` and `MI_SYS_Munmap(va, size)` on it: the burn-in
//!   ([`super::rgn`]) goes through that pair for every stamp it draws, so a cached mapping
//!   of media memory and the flush on its address run in every recorder boot. New here is
//!   the memory (an encoder's ring) and that the mapping is read.
//! - The kernel has a cached mapping of every ring too (`mi_sys` maps each ring pool with
//!   the cache on), and `mi_venc` gives the encoder driver calls to write through it and to
//!   flush. Whether that driver writes a key frame's parameter sets that way, in front of
//!   what the hardware writes, was not established. The rules below hold either way.
//!
//! # The rules
//!
//! A pack of `len` bytes at `phys`, between `MI_VENC_GetStream` and `MI_VENC_ReleaseStream`:
//!
//! 1. Only cache lines that lie wholly inside the pack are touched through the cached
//!    mapping. The bytes before the first such line (up to 63) are copied the direct way.
//! 2. The last [`GUARD`] bytes of whole lines, and what follows them, are copied the direct
//!    way as well: the cached read stops sixteen lines before the last whole line.
//! 3. Before the cached read, `MI_SYS_FlushInvCache` on the pack's whole lines. After it,
//!    and before the pack is released, the same call again.
//! 4. Nothing is ever written through the cached mapping: this module only makes `&[u8]`
//!    from it.
//! 5. A pack whose cached part would be under [`MIN_CACHED`] bytes is copied the direct way,
//!    and so is every pack when a mapping or the first invalidate fails
//!    ([`MapStats::fallbacks`]). After [`GIVE_UP`] such failures in a row, or one invalidate
//!    after the read that fails twice, the source reads the direct way for good.
//!    A pack is also copied the direct way, and counted so, when its two addresses do not
//!    agree: `phys` is 0, or `data` and `phys` differ within the page. The library's
//!    mapping begins on a page boundary as ours does (`MI_SYS_Mmap` takes nothing else),
//!    so a pack for which that does not hold is not what this module takes it for.
//! 6. Of every pack read this way, the first and the last cached line are read the direct
//!    way too and compared (128 bytes: about 4 µs at 30 MB/s). If they differ, the pack is
//!    taken from the direct mapping, the difference is counted and logged
//!    ([`MapStats::mismatches`]), and the source reads the direct way for good. This proves
//!    nothing about the lines between. It is there for the two ways this module could be
//!    wrong as a whole: a mapping that is not the pack's memory, and an invalidate that
//!    drops nothing (the second pass over the ring would then read the first pass's bytes).
//!
//! # Why that is enough
//!
//! The encoder hardware writes the ring behind the processor's back, and today's reader
//! sees its bytes through a mapping that is not cached. So when `MI_VENC_GetStream` returns
//! a pack, memory holds the pack's final bytes; and the ring gives a pack's space to the
//! encoder again only after its release. Both are what the direct read rests on already.
//!
//! *Our read.* The Cortex-A7's data caches are indexed and tagged by physical address, so a
//! line is one line whatever mapping reached it, and `DCCIMVAC` on our address drops that
//! line for every mapping, on both cores (the kernel maps user memory shareable on this
//! SMP system, and for such memory the operation reaches every core). After the first call
//! of rule 3 no cache holds a line of the pack. Whatever loads one again after that, our
//! copy, a prefetch running ahead of it or the kernel through its own mapping, loads it
//! from memory, where the bytes are final. This is the recipe ARM gives for memory with
//! mappings of different cacheability: invalidate, then read.
//!
//! *Everyone else.* A line we loaded stays in the cache after the copy, and from the
//! release on the encoder may write new bytes under it. Our next read of that memory
//! invalidates first, so we would never see the stale line. Kernel code storing into part
//! of that line through its own cached mapping would: the store finds the stale line in the
//! cache instead of fetching it, and the driver's flush then writes the whole stale line
//! over what the encoder had put into memory. With the direct read no line of the ring was
//! left in a cache, so that code may never have needed to invalidate before it writes.
//! Hence rule 3's second call, before the release: when the encoder gets the space back, no
//! line of it is cached through us. Hence rules 1 and 2 as well. The line a pack ends in
//! also holds the first bytes of the next frame, which the encoder may be writing while we
//! copy; and a copy loads lines past the last one it reads. The camera's `memcpy` (glibc
//! 2.30, read from its code) asks for lines up to 292 bytes ahead of its read (`pld`), and
//! the Cortex-A7's own prefetcher has at most three line fills under way: under 550 bytes
//! together. With the read ending sixteen whole lines (1024 bytes) early, every line the
//! cache holds through us lies wholly inside a pack we still hold, where nobody writes,
//! and is dropped by the second call. Nothing is loaded before the first line read: the
//! cached part starts on a line boundary and the copy runs upwards. `DCCIMVAC` also
//! cleans, which on such a line has nothing to write: a line can only be dirty there if the
//! kernel wrote this pack's own bytes through its cached mapping and left the flush out,
//! and then cleaning it is right.
//!
//! *The mapping.* A window spans the whole pages from the lowest to the highest pack that
//! was handed out through one descriptor: the ring's pages. Only the bytes of a pack in
//! hand are ever read through it, and it is found by the pack's physical address, so what
//! is read is that pack's memory whatever else the window spans. A source unmaps its
//! windows when it gives its descriptor up (a channel restart, an MI error) and when it is
//! dropped.
//!
//! # What is assumed, not proven here
//!
//! - That the three functions do on the camera what their code says; the signatures were
//!   read, not run. Rule 6 catches a failure of the whole, and
//!   [`crate::hal::RingRead::Verify`] is for the rest: it reads every cached byte again the
//!   direct way and counts the packs that differ.
//! - That prefetching stays inside [`GUARD`]: the `memcpy` figure is from the camera's
//!   library as shipped, the prefetcher's from ARM's description of the core. If a line
//!   past a pack were loaded, it could stay cached, and the kernel-side risk above would be
//!   back for that line.
//! - That the core loads nothing on a path it then abandons (the Cortex-A7 executes in
//!   order; ARM lists it as not open to the speculation attacks). Such a load would be the
//!   copy's own, a few instructions ahead of it, so inside the guard as well.
//! - That no kernel code reads the ring through a cached mapping without invalidating
//!   first. Such code would see its own stale lines without us as well.
//! - That no call of another thread keeps `MI_SYS`'s lock for longer than the ring has
//!   room (the next section).
//!
//! # The `MI_SYS` lock
//!
//! The two invalidates are calls into `MI_SYS`, made with the pack in hand; the direct read
//! makes none. `mi_sys.ko` serves every call under one mutex: each of its `MI_SYS_IOCTL_*`
//! handlers takes the same lock and keeps it until the call is done (read from the module
//! of 2.2.31ww). Who else takes it in a recorder boot:
//!
//! - The burn-in for every stamp (`libmi_rgn`: `Mmap`, `FlushInvCache`, `Munmap`), the
//!   microphone's reads (`libmi_ai`: `ChnOutputPortGetBuf`, `ChnOutputPortPutBuf`), the
//!   encoder library when it maps a ring, and a bind (`MI_SYS_BindChnPort2`), which edits
//!   the bind lists. No wait for anything else was found in these.
//! - An unbind (`MI_SYS_UnBindChnPort`). It waits under the lock until the tasks of the
//!   port it unbinds are finished: it sleeps 10 ms, looks again, and nothing in the code
//!   ends that wait. recorderd unbinds when it restarts a camera's chain
//!   ([`crate::hal::EncoderControl::restart`]: every bind of that camera, and its preview),
//!   when the panel goes to `sleep` and when it comes back (one unbind and one bind each),
//!   when a preview is built again after a display stall, and when a stream's frame rate
//!   changes.
//!
//! So while one camera's chain is restarted, a feed of the other camera can wait in
//! `MI_SYS_FlushInvCache` for as long as an unbind takes, with a pack held, up to twice a
//! pack. The encoder goes on filling the ring meanwhile, and the 4K ring is estimated to
//! hold 0.4 to 0.7 s of its stream. A wait longer than that makes the encoder leave frames
//! out: the feed's `pts.missing`, not a drop of the recorder. How long an unbind keeps the
//! lock on the camera is not known. A chain that works should finish its tasks within a
//! frame or two; one that is stuck, which is what a restart is for, may not.
//! [`MapStats::inv_max_ns`] is the longest call, and RECORDERD-VALIDATION V26 D restarts
//! each camera and switches the panel while the other camera's feeds are judged. Nothing
//! here limits the wait. Should D show a long one, the cached read is to be left out while
//! a restart or a switch is under way, or for a pack whose first invalidate waited.
//!
//! # What it costs
//!
//! Two system calls a pack and two passes of `DCCIMVAC` over its lines, timed apart from
//! the copy ([`MapStats::inv_ns`]), and up to 1,150 bytes a pack still read the slow way,
//! with the 128 of rule 6 read a second time. A window grows by being mapped again around
//! the packs seen so far, so a channel's first pass round its ring costs a mapping for
//! nearly every access unit (about thirty for the 4K ring) and none after that.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::io;
use std::time::Instant;

use super::api::{Api, mi_group};

/// A cache line as the rules count it. The Cortex-A7's is 64 bytes; the kernel's loop reads
/// the real size from the processor, so a shorter line would only mean more is left to the
/// direct read than has to be.
pub(super) const LINE: usize = 64;

/// How far before the last whole line of a pack the cached read stops (rule 2): sixteen
/// lines. The camera's `memcpy` prefetches up to 292 bytes ahead and the Cortex-A7's
/// prefetcher has at most three line fills under way (module docs): about half of this.
pub(super) const GUARD: usize = 16 * LINE;

/// The smallest cached part worth its two system calls, in bytes. Under it the whole pack
/// is copied the direct way, which at 30 MB/s takes about as long as the calls would
/// (reasoned: 33 µs a KiB against two calls of some tens of microseconds; not measured).
/// Packs up to about 5 KiB are therefore read as before.
pub(super) const MIN_CACHED: usize = 4096;

/// The page size `MI_SYS_Mmap` wants its address on.
const PAGE: u64 = 4096;

/// Windows a source keeps. One is expected: every pack of a channel lies in its one ring.
/// More only if the packs come from places further apart than a window may span.
const WINDOWS: usize = 4;

/// Failed attempts in a row after which a source stops trying (rule 5). Every failed
/// `ioctl` is a line on the console from the library, so a camera where the calls do not
/// work must not make one for every pack.
pub(super) const GIVE_UP: u32 = 8;

/// Mismatches a [`crate::hal::RingRead::Verify`] source describes in the log; the rest are
/// only counted.
const MISMATCHES_SAID: u32 = 5;

mi_group! {
    /// `MI_SYS_Mmap`, `MI_SYS_Munmap` and `MI_SYS_FlushInvCache` of `libmi_sys.so` (module
    /// docs: where the signatures come from). Resolved apart from [`Api`]: a library
    /// without them costs only the cached read.
    struct SysMap {
        MI_SYS_Mmap(u64, u32, *mut *mut c_void, u8);
        MI_SYS_Munmap(*mut c_void, u32);
        MI_SYS_FlushInvCache(*mut c_void, u32);
    }
}

/// The three calls, copied out of the library so the tests can put their own in.
#[derive(Clone, Copy)]
pub(super) struct MapCalls {
    mmap: unsafe extern "C" fn(u64, u32, *mut *mut c_void, u8) -> i32,
    munmap: unsafe extern "C" fn(*mut c_void, u32) -> i32,
    flush: unsafe extern "C" fn(*mut c_void, u32) -> i32,
}

impl MapCalls {
    /// The camera's.
    pub(super) fn of(a: &Api) -> io::Result<Self> {
        let s = SysMap::resolve(a)?;
        Ok(Self {
            mmap: s.MI_SYS_Mmap,
            munmap: s.MI_SYS_Munmap,
            flush: s.MI_SYS_FlushInvCache,
        })
    }
}

/// How a pack is cut for the cached read (rules 1 and 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Split {
    /// Bytes before the first whole cache line: copied the direct way.
    pub head: usize,
    /// Bytes read through the cached mapping, from `head` on: whole lines.
    pub cached: usize,
    /// Bytes of whole lines inside the pack, from `head` on: what is invalidated. The cached
    /// part and [`GUARD`].
    pub lines: usize,
}

/// The cut of a pack of `len` bytes at `phys`, or `None` if its cached part would be under
/// [`MIN_CACHED`] (rule 5).
pub(super) fn split(phys: u64, len: usize) -> Option<Split> {
    let line = LINE as u64;
    let end = phys.checked_add(len as u64)?;
    let first = phys.checked_next_multiple_of(line)?;
    let last = end - end % line;
    let lines = usize::try_from(last.checked_sub(first)?).ok()?;
    let cached = lines.checked_sub(GUARD)?;
    (cached >= MIN_CACHED).then_some(Split {
        head: (first - phys) as usize,
        cached,
        lines,
    })
}

/// The whole pages around `len` bytes at `phys`: start and end.
fn pages(phys: u64, len: usize) -> Option<(u64, u64)> {
    let end = phys.checked_add(len as u64)?;
    Some((phys - phys % PAGE, end.checked_next_multiple_of(PAGE)?))
}

/// One cached mapping: `len` bytes of physical memory from `phys` on, at `va`.
struct Window {
    phys: u64,
    len: usize,
    va: *mut u8,
    /// When it was last read through ([`RingMap::tick`]).
    used: u64,
}

impl Window {
    fn end(&self) -> u64 {
        self.phys + self.len as u64
    }

    fn holds(&self, phys: u64, end: u64) -> bool {
        self.phys <= phys && end <= self.end()
    }
}

/// What a source's cached read did so far, for [`crate::hal::RingStat`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct MapStats {
    /// Bytes copied through the cached mapping.
    pub cached_bytes: u64,
    /// Packs copied the direct way because a mapping or an invalidate failed.
    pub fallbacks: u32,
    /// Time inside `MI_SYS_FlushInvCache`, ns.
    pub inv_ns: u64,
    /// The longest such call, ns.
    pub inv_max_ns: u64,
    /// `MI_SYS_Mmap` calls that worked.
    pub maps: u32,
    /// Bytes mapped now.
    pub mapped_bytes: u64,
    /// Time spent comparing every byte ([`crate::hal::RingRead::Verify`]), ns.
    pub verify_ns: u64,
    /// Packs whose cached bytes were not the direct ones: in the two lines every pack is
    /// compared in (rule 6), or anywhere ([`crate::hal::RingRead::Verify`]).
    pub mismatches: u32,
}

/// A source's cached windows on its channel's ring, and the read through them.
pub(super) struct RingMap {
    calls: MapCalls,
    /// The channel, for the log.
    chn: u32,
    /// [`crate::hal::RingRead::Verify`].
    verify: bool,
    windows: Vec<Window>,
    /// The most one window may span: twice the ring the channel was created with, so that
    /// any two packs of one ring share a window, and packs of two places far apart do not
    /// make one window over everything between them.
    span_max: u64,
    tick: u64,
    /// Failed attempts in a row.
    fails: u32,
    gave_up: bool,
    /// A cached read worked (said once in the log).
    worked: bool,
    stats: MapStats,
}

// SAFETY: the windows are mappings of this process, valid in every thread; a `RingMap` is
// used by the one thread that owns its source.
unsafe impl Send for RingMap {}

impl RingMap {
    /// For channel `chn`, whose ring was asked for with `capacity` bytes.
    pub(super) fn new(calls: MapCalls, chn: u32, capacity: u32, verify: bool) -> Self {
        Self {
            calls,
            chn,
            verify,
            windows: Vec::new(),
            span_max: (2 * u64::from(capacity)).max(1 << 20),
            tick: 0,
            fails: 0,
            gave_up: false,
            worked: false,
            stats: MapStats::default(),
        }
    }

    /// The counters.
    pub(super) fn stats(&self) -> MapStats {
        self.stats
    }

    /// Whether packs still go through the cached mapping (rule 5).
    pub(super) fn active(&self) -> bool {
        !self.gave_up
    }

    /// Appends the `len` bytes of a pack to `out`: its middle through the cached mapping
    /// where the rules allow, everything else from `data`.
    ///
    /// # Safety
    ///
    /// `data` must point at `len` readable bytes that stay as they are until this returns:
    /// a pack between `MI_VENC_GetStream` and `MI_VENC_ReleaseStream`, with `phys` its
    /// physical address as the library gave it.
    pub(super) unsafe fn read(
        &mut self,
        phys: u64,
        data: *const u8,
        len: usize,
        out: &mut Vec<u8>,
    ) {
        // SAFETY: the caller's contract.
        let direct = unsafe { std::slice::from_raw_parts(data, len) };
        let cut = if self.gave_up { None } else { split(phys, len) };
        let Some(cut) = cut else {
            out.extend_from_slice(direct);
            return;
        };
        // Rule 5: `data` and `phys` are one place in two mappings that both begin on a page
        // boundary. Where they are not, nothing is mapped on the word of `phys`.
        if phys == 0 || (phys ^ data as usize as u64) & (PAGE - 1) != 0 {
            if self.fails == 0 {
                eprintln!(
                    "recorderd: VENC channel {}: a pack at {phys:#x} is handed out at {data:p}: \
                     the two do not agree within the page; it is copied the direct way",
                    self.chn
                );
            }
            self.failed();
            out.extend_from_slice(direct);
            return;
        }
        let Some(lines) = self.lines(phys, len, &cut) else {
            self.failed();
            out.extend_from_slice(direct);
            return;
        };
        out.extend_from_slice(&direct[..cut.head]);
        let at = out.len();
        // SAFETY: `lines` is the address of `cut.lines` mapped bytes inside a window
        // (`RingMap::lines`), of which the first `cut.cached` are read. They are the pack's
        // own bytes, which nobody writes before the release (the caller's contract).
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(lines, cut.cached) });
        // The tests' model of the memory is told of the read here: that it lies between the
        // two invalidates is rule 3, and no `MI_SYS` call shows where a read was.
        #[cfg(test)]
        model::read(lines, cut.cached);
        out.extend_from_slice(&direct[cut.head + cut.cached..]);
        // Rule 3, second call: no line of the pack stays cached past its release.
        if !self.invalidate(lines, cut.lines) && !self.invalidate(lines, cut.lines) {
            eprintln!(
                "recorderd: VENC channel {}: MI_SYS_FlushInvCache failed after a cached read; \
                 packs are copied the direct way from here on",
                self.chn
            );
            self.give_up();
        }
        self.fails = 0;
        self.stats.cached_bytes += cut.cached as u64;
        let want = &direct[cut.head..cut.head + cut.cached];
        let got = &mut out[at..at + cut.cached];
        if self.verify {
            let t = Instant::now();
            if *got != *want {
                self.mismatch(phys, got, want, cut.head);
                got.copy_from_slice(want);
            }
            self.stats.verify_ns += t.elapsed().as_nanos() as u64;
        } else {
            // Rule 6: the first and the last cached line against the direct read.
            let last = cut.cached - LINE;
            if got[..LINE] != want[..LINE] || got[last..] != want[last..] {
                self.mismatch(phys, got, want, cut.head);
                got.copy_from_slice(want);
                eprintln!(
                    "recorderd: VENC channel {}: the cached read is not the ring's bytes; \
                     packs are copied the direct way from here on",
                    self.chn
                );
                self.give_up();
            }
        }
        if self.active() && !std::mem::replace(&mut self.worked, true) {
            eprintln!(
                "recorderd: VENC channel {}: packs are read through a cached mapping{}",
                self.chn,
                if self.verify {
                    ", and compared with the direct read"
                } else {
                    ""
                }
            );
        }
    }

    /// The address of the pack's whole lines in a window, invalidated (rule 3, first call).
    /// `None`: no window could be mapped, or the invalidate failed.
    fn lines(&mut self, phys: u64, len: usize, cut: &Split) -> Option<*const u8> {
        let va = self.view(phys, len)?;
        // SAFETY: the window holds the whole pack, so `head` bytes on is inside it.
        let lines = unsafe { va.add(cut.head) };
        if self.invalidate(lines, cut.lines) {
            Some(lines)
        } else {
            if self.fails == 0 {
                eprintln!(
                    "recorderd: VENC channel {}: MI_SYS_FlushInvCache failed; the pack is \
                     copied the direct way",
                    self.chn
                );
            }
            None
        }
    }

    /// The address of physical `phys` in a window that holds `len` bytes from there, mapping
    /// or growing one as needed.
    fn view(&mut self, phys: u64, len: usize) -> Option<*const u8> {
        let end = phys.checked_add(len as u64)?;
        self.tick += 1;
        if let Some(w) = self.windows.iter_mut().find(|w| w.holds(phys, end)) {
            w.used = self.tick;
            // SAFETY: inside the window.
            return Some(unsafe { w.va.add((phys - w.phys) as usize) });
        }
        let (lo, hi) = pages(phys, len)?;
        // A window that grows to take the pack in: the ring's extent is learned this way.
        // The nearest one, the window whose growth spans least, is the same ring's.
        let span = |w: &Window| hi.max(w.end()) - lo.min(w.phys);
        let grown = (0..self.windows.len())
            .filter(|&i| span(&self.windows[i]) <= self.span_max)
            .min_by_key(|&i| span(&self.windows[i]));
        if let Some(i) = grown {
            let (wlo, whi) = (lo.min(self.windows[i].phys), hi.max(self.windows[i].end()));
            // The new mapping first: if it is refused, the old window is still there.
            if let Some(va) = self.map(wlo, whi) {
                let new = Window {
                    phys: wlo,
                    len: (whi - wlo) as usize,
                    va,
                    used: self.tick,
                };
                let old = std::mem::replace(&mut self.windows[i], new);
                self.unmap(old);
                // SAFETY: inside the new window.
                return Some(unsafe { va.add((phys - wlo) as usize) });
            }
        }
        // The pack's own pages: always inside the ring.
        let va = self.map(lo, hi)?;
        if self.windows.len() >= WINDOWS {
            let oldest = (0..self.windows.len()).min_by_key(|&i| self.windows[i].used)?;
            let old = self.windows.swap_remove(oldest);
            self.unmap(old);
        }
        self.windows.push(Window {
            phys: lo,
            len: (hi - lo) as usize,
            va,
            used: self.tick,
        });
        // SAFETY: inside the new window.
        Some(unsafe { va.add((phys - lo) as usize) })
    }

    /// Maps physical `lo..hi` (whole pages) cached.
    fn map(&mut self, lo: u64, hi: u64) -> Option<*mut u8> {
        let size = u32::try_from(hi - lo).ok()?;
        let mut va: *mut c_void = std::ptr::null_mut();
        // SAFETY: `MI_SYS_Mmap` as the module docs give it; `va` is a valid place for the
        // address, which is only used when the call says it worked.
        let ret = unsafe { (self.calls.mmap)(lo, size, &mut va, 1) };
        if ret != 0 || va.is_null() {
            if self.fails == 0 {
                eprintln!(
                    "recorderd: VENC channel {}: MI_SYS_Mmap of {size} bytes at {lo:#x} failed \
                     ({:#010x})",
                    self.chn, ret as u32
                );
            }
            return None;
        }
        self.stats.maps += 1;
        self.stats.mapped_bytes += u64::from(size);
        Some(va.cast())
    }

    fn unmap(&mut self, w: Window) {
        self.stats.mapped_bytes = self.stats.mapped_bytes.saturating_sub(w.len as u64);
        // SAFETY: a mapping `MI_SYS_Mmap` made, of this length, that nothing reads any more.
        let ret = unsafe { (self.calls.munmap)(w.va.cast(), w.len as u32) };
        if ret != 0 {
            eprintln!(
                "recorderd: VENC channel {}: MI_SYS_Munmap of {} bytes failed ({:#010x})",
                self.chn, w.len, ret as u32
            );
        }
    }

    /// Drops the cache lines of `len` mapped bytes at `va`; whether the call worked.
    fn invalidate(&mut self, va: *const u8, len: usize) -> bool {
        let t = Instant::now();
        // SAFETY: `MI_SYS_FlushInvCache` as the module docs give it, on bytes inside a
        // window (the kernel needs the range mapped). It writes nothing through the
        // pointer: the cast only meets the C signature.
        let ret = unsafe { (self.calls.flush)(va.cast_mut().cast(), len as u32) };
        let ns = t.elapsed().as_nanos() as u64;
        self.stats.inv_ns += ns;
        self.stats.inv_max_ns = self.stats.inv_max_ns.max(ns);
        ret == 0
    }

    /// A pack went the direct way because a call failed (rule 5).
    fn failed(&mut self) {
        self.stats.fallbacks += 1;
        self.fails += 1;
        if self.fails >= GIVE_UP {
            eprintln!(
                "recorderd: VENC channel {}: the cached read failed {} times in a row; packs \
                 are copied the direct way from here on",
                self.chn, self.fails
            );
            self.give_up();
        }
    }

    fn give_up(&mut self) {
        self.gave_up = true;
        self.clear();
    }

    fn mismatch(&mut self, phys: u64, got: &[u8], want: &[u8], head: usize) {
        self.stats.mismatches += 1;
        if self.stats.mismatches <= MISMATCHES_SAID {
            let differ = got.iter().zip(want).filter(|(a, b)| a != b).count();
            let first = got.iter().zip(want).position(|(a, b)| a != b).unwrap_or(0);
            eprintln!(
                "recorderd: VENC channel {}: CACHED READ MISMATCH: pack at {phys:#x}, {differ} of \
                 {} cached bytes differ from the direct read, the first at {:#x}; the direct \
                 bytes are used",
                self.chn,
                got.len(),
                phys + (head + first) as u64
            );
        }
    }

    /// Unmaps every window: the source gave its descriptor up, or goes away.
    pub(super) fn clear(&mut self) {
        while let Some(w) = self.windows.pop() {
            self.unmap(w);
        }
    }
}

impl Drop for RingMap {
    fn drop(&mut self) {
        self.clear();
    }
}

/// A stand-in for the memory a ring lies in and for the three `MI_SYS` calls, for the tests
/// here and in [`super::venc`].
#[cfg(test)]
pub(super) mod model {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{LINE, MapCalls};

    /// One `MI_SYS` call, as the stand-ins saw it. Addresses are offsets into the memory.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Call {
        /// `MI_SYS_Mmap`: offset, size, whether it worked.
        Mmap(usize, usize, bool),
        /// `MI_SYS_Munmap`: offset, size.
        Munmap(usize, usize),
        /// `MI_SYS_FlushInvCache`: offset, size, whether it worked.
        Flush(usize, usize, bool),
        /// No call: bytes were copied through the cached mapping (offset, length), noted by
        /// [`super::RingMap::read`] right after its copy ([`read`]).
        Read(usize, usize),
        /// Put in by a test (the encoder stand-in's release).
        Mark,
    }

    /// How far past the last byte it reads a copy may load cache lines: the camera's
    /// `memcpy` asks for lines up to 292 bytes ahead and the core's prefetcher has at most
    /// three line fills under way (the module docs of [`super`]).
    const AHEAD: usize = 292 + 3 * LINE;

    /// Bytes that begin on a page boundary, as a mapping does.
    struct Pages {
        buf: Vec<u8>,
        skip: usize,
    }

    impl Pages {
        fn new(len: usize, fill: u8) -> Self {
            let buf = vec![fill; len + 4096];
            let skip = buf.as_ptr().align_offset(4096);
            Self { buf, skip }
        }
    }

    impl std::ops::Deref for Pages {
        type Target = [u8];
        fn deref(&self) -> &[u8] {
            &self.buf[self.skip..self.skip + self.buf.len() - 4096]
        }
    }

    impl std::ops::DerefMut for Pages {
        fn deref_mut(&mut self) -> &mut [u8] {
            let len = self.buf.len() - 4096;
            &mut self.buf[self.skip..self.skip + len]
        }
    }

    /// A stretch of physical memory.
    ///
    /// `ram` is what the encoder wrote, and what the mapping that is not cached shows.
    /// `seen` is what a read through the cached mapping gives: it keeps what it showed until
    /// the lines are dropped (`MI_SYS_FlushInvCache`), and only then takes `ram`'s bytes.
    /// So a reader that does not invalidate every line it reads gets old bytes.
    struct Mem {
        base: u64,
        ram: Pages,
        seen: Pages,
        /// Where the cached mapping shows every byte inverted (offsets): a test then sees
        /// which bytes of its output came through it.
        invert: Vec<(usize, usize)>,
        /// Where `MI_SYS_Mmap` works: offsets (the media heap, or the ring).
        mappable: (usize, usize),
        /// `MI_SYS_Mmap` calls to fail next.
        fail_mmap: u32,
        /// The `MI_SYS_FlushInvCache` calls that fail, counted from the first one.
        fail_flush: Vec<usize>,
        /// `MI_SYS_FlushInvCache` says it worked and drops nothing.
        deaf: bool,
        flushes: usize,
        live: Vec<(usize, usize)>,
        /// Per cache line: loaded through the cached mapping and not dropped since. A read
        /// loads the lines it touches and those a copy may load ahead of it ([`AHEAD`]);
        /// only an `MI_SYS_FlushInvCache` that works drops one. A line that is still loaded
        /// when its pack is released is the stale line rule 3's second call is there for.
        loaded: Vec<bool>,
        /// The most lines that were loaded at a release ([`Ram::mark`]).
        kept: usize,
        log: Vec<Call>,
    }

    static MEMS: Mutex<Vec<Mem>> = Mutex::new(Vec::new());
    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// A handle on one memory of the model: its physical base.
    #[derive(Clone, Copy)]
    pub struct Ram(pub u64);

    fn with<R>(base: u64, f: impl FnOnce(&mut Mem) -> R) -> R {
        let mut mems = MEMS.lock().unwrap_or_else(|e| e.into_inner());
        f(mems
            .iter_mut()
            .find(|m| m.base == base)
            .expect("the memory"))
    }

    impl Ram {
        /// `len` bytes of memory of its own, all of it mappable, at a base no other test
        /// has. Memory and cached view start out different, as after a boot.
        pub fn new(len: usize) -> Self {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let base = 0x2000_0000 + n * 0x0400_0000;
            assert!(len <= 0x0400_0000 && len.is_multiple_of(4096));
            MEMS.lock().unwrap_or_else(|e| e.into_inner()).push(Mem {
                base,
                ram: Pages::new(len, 0x11),
                seen: Pages::new(len, 0xee),
                invert: Vec::new(),
                mappable: (0, len),
                fail_mmap: 0,
                fail_flush: Vec::new(),
                deaf: false,
                flushes: 0,
                live: Vec::new(),
                loaded: vec![false; len / LINE],
                kept: 0,
                log: Vec::new(),
            });
            Self(base)
        }

        /// The encoder writes `bytes` at offset `at`: into memory, past every cache.
        pub fn write(self, at: usize, bytes: &[u8]) {
            with(self.0, |m| {
                m.ram[at..at + bytes.len()].copy_from_slice(bytes)
            });
        }

        /// The address of offset `at` in the mapping that is not cached.
        pub fn direct(self, at: usize) -> *mut u8 {
            with(self.0, |m| m.ram[at..].as_mut_ptr())
        }

        /// The physical address of offset `at`.
        pub fn phys(self, at: usize) -> u64 {
            self.0 + at as u64
        }

        /// The cached mapping shows other bytes than memory holds, everywhere.
        pub fn invert(self) {
            with(self.0, |m| m.invert = vec![(0, m.ram.len())]);
        }

        /// The same in these stretches only (offsets, from and to).
        pub fn invert_in(self, stretches: &[(usize, usize)]) {
            with(self.0, |m| m.invert = stretches.to_vec());
        }

        pub fn mappable(self, from: usize, to: usize) {
            with(self.0, |m| m.mappable = (from, to));
        }

        pub fn fail_mmap(self, calls: u32) {
            with(self.0, |m| m.fail_mmap = calls);
        }

        /// Of the `MI_SYS_FlushInvCache` calls to come, those at `nth` fail (0: the next).
        pub fn fail_flush(self, nth: &[usize]) {
            with(self.0, |m| {
                m.fail_flush = nth.iter().map(|n| m.flushes + n).collect()
            });
        }

        /// From here on `MI_SYS_FlushInvCache` returns 0 and drops no line.
        pub fn deaf(self) {
            with(self.0, |m| m.deaf = true);
        }

        /// The encoder stand-in releases a pack: from here on its space may be written
        /// again. Noted in the calls, and how many lines are loaded at this moment.
        pub fn mark(self) {
            with(self.0, |m| {
                m.kept = m.kept.max(m.loaded.iter().filter(|l| **l).count());
                m.log.push(Call::Mark);
            });
        }

        /// Cache lines loaded through the cached mapping and not dropped since.
        pub fn loaded(self) -> usize {
            with(self.0, |m| m.loaded.iter().filter(|l| **l).count())
        }

        /// The most lines that were loaded at a release ([`Ram::mark`]) so far. Not 0: a
        /// line stayed cached through us past its pack's release.
        pub fn kept(self) -> usize {
            with(self.0, |m| m.kept)
        }

        /// The calls so far, taken out.
        pub fn calls(self) -> Vec<Call> {
            with(self.0, |m| std::mem::take(&mut m.log))
        }

        /// Mappings that are not unmapped: offset and size.
        pub fn live(self) -> Vec<(usize, usize)> {
            with(self.0, |m| m.live.clone())
        }
    }

    unsafe extern "C" fn mmap(phys: u64, size: u32, va: *mut *mut c_void, cache: u8) -> i32 {
        assert_eq!(cache, 1, "the cached mapping is asked for");
        let size = size as usize;
        let mut mems = MEMS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(m) = mems
            .iter_mut()
            .find(|m| m.base <= phys && phys < m.base + m.ram.len() as u64)
        else {
            return -1;
        };
        let at = (phys - m.base) as usize;
        // The kernel's checks: a page boundary, inside the heap.
        let ok = phys.is_multiple_of(4096)
            && size > 0
            && m.mappable.0 <= at
            && at + size <= m.mappable.1
            && size.is_multiple_of(4096)
            && m.fail_mmap == 0;
        m.fail_mmap = m.fail_mmap.saturating_sub(1);
        m.log.push(Call::Mmap(at, size, ok));
        if !ok {
            return 0xa009_2003_u32 as i32;
        }
        m.live.push((at, size));
        // SAFETY: the caller passes a valid place for the address.
        unsafe { *va = m.seen[at..].as_mut_ptr().cast() };
        0
    }

    fn find(mems: &mut [Mem], va: *mut c_void) -> Option<(&mut Mem, usize)> {
        let va = va as usize;
        let m = mems.iter_mut().find(|m| {
            let lo = m.seen.as_ptr() as usize;
            lo <= va && va < lo + m.seen.len()
        })?;
        let at = va - m.seen.as_ptr() as usize;
        Some((m, at))
    }

    unsafe extern "C" fn munmap(va: *mut c_void, size: u32) -> i32 {
        let mut mems = MEMS.lock().unwrap_or_else(|e| e.into_inner());
        let Some((m, at)) = find(&mut mems, va) else {
            return -1;
        };
        m.log.push(Call::Munmap(at, size as usize));
        match m.live.iter().position(|&l| l == (at, size as usize)) {
            Some(i) => {
                m.live.swap_remove(i);
                0
            }
            None => -1,
        }
    }

    unsafe extern "C" fn flush(va: *mut c_void, size: u32) -> i32 {
        let size = size as usize;
        let mut mems = MEMS.lock().unwrap_or_else(|e| e.into_inner());
        let Some((m, at)) = find(&mut mems, va) else {
            return -1;
        };
        // The kernel runs the operation on the caller's address: it must be mapped.
        assert!(
            m.live
                .iter()
                .any(|&(lo, len)| lo <= at && at + size <= lo + len),
            "MI_SYS_FlushInvCache outside every mapping: {at:#x}+{size:#x}"
        );
        let ok = !m.fail_flush.contains(&m.flushes);
        m.flushes += 1;
        m.log.push(Call::Flush(at, size, ok));
        if !ok {
            return 0xa009_2003_u32 as i32;
        }
        if m.deaf {
            return 0;
        }
        // Every line the range touches is dropped: the next read of it shows memory.
        let (lo, hi) = (at - at % LINE, (at + size).next_multiple_of(LINE));
        let hi = hi.min(m.ram.len());
        for i in lo..hi {
            let inverted = m.invert.iter().any(|&(from, to)| (from..to).contains(&i));
            m.seen[i] = if inverted { !m.ram[i] } else { m.ram[i] };
        }
        m.loaded[lo / LINE..hi / LINE].fill(false);
        0
    }

    /// [`super::RingMap::read`] copied `len` bytes through the cached mapping at `va`: the
    /// lines it read, and those a copy may load ahead of it ([`AHEAD`]), are in the cache
    /// from here on. An address outside the model's memories is not noted.
    pub fn read(va: *const u8, len: usize) {
        let mut mems = MEMS.lock().unwrap_or_else(|e| e.into_inner());
        let Some((m, at)) = find(&mut mems, va.cast_mut().cast()) else {
            return;
        };
        m.log.push(Call::Read(at, len));
        let end = (at + len + AHEAD).min(m.ram.len());
        m.loaded[at / LINE..end.div_ceil(LINE)].fill(true);
    }

    /// The stand-ins.
    pub const CALLS: MapCalls = MapCalls {
        mmap,
        munmap,
        flush,
    };
}

#[cfg(test)]
mod tests {
    use super::model::{CALLS, Call, Ram};
    use super::*;

    const PAGE: usize = 4096;

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 8) as u8)
            .collect()
    }

    /// Reads the pack of `len` bytes at offset `at` as a source would.
    fn read(map: &mut RingMap, ram: Ram, at: usize, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        // SAFETY: `len` bytes of the model's memory, which no test writes during the read.
        unsafe { map.read(ram.phys(at), ram.direct(at), len, &mut out) };
        out
    }

    #[test]
    fn the_cut_keeps_to_whole_lines_and_stops_before_the_end() {
        // A pack on line boundaries: no head, the guard at the end.
        assert_eq!(
            split(0x1000, 0x8000),
            Some(Split {
                head: 0,
                cached: 0x8000 - GUARD,
                lines: 0x8000,
            })
        );
        // It starts and ends inside lines: 63 bytes of head, the last whole line ends 1
        // byte before the pack does.
        let s = split(0x1001, 0x8000).unwrap();
        assert_eq!(
            (s.head, s.lines, s.cached),
            (63, 0x8000 - 64, 0x8000 - 64 - GUARD)
        );
        // Every cut: the head is under a line, the cached part is whole lines inside the
        // pack and ends at least the guard before the pack does.
        for phys in [0u64, 1, 63, 64, 65, 4095, 4096, 0x2fff_ffc1] {
            for len in [
                0usize,
                1,
                63,
                64,
                1087,
                5119,
                5120,
                5183,
                5184,
                5247,
                150_000,
                1 << 20,
            ] {
                let Some(s) = split(phys, len) else {
                    // Too small: whole lines less the guard are under the least.
                    let whole =
                        ((phys + len as u64) / 64 * 64).saturating_sub(phys.next_multiple_of(64));
                    assert!((whole as usize) < GUARD + MIN_CACHED, "{phys:#x}+{len}");
                    continue;
                };
                assert!(s.head < LINE);
                assert_eq!((phys + s.head as u64) % 64, 0);
                assert_eq!(s.cached % LINE, 0);
                assert_eq!(s.lines, s.cached + GUARD);
                assert!(s.cached >= MIN_CACHED);
                assert!(s.head + s.lines <= len);
                assert!(len - (s.head + s.lines) < LINE);
            }
        }
        // An address at the end of the address space is no cut, and no overflow.
        assert_eq!(split(u64::MAX - 100, 1 << 20), None);
        assert_eq!(pages(u64::MAX - 100, 1 << 20), None);
        assert_eq!(pages(0x1001, 0x2000), Some((0x1000, 0x4000)));
        assert_eq!(pages(0x1000, 0x1000), Some((0x1000, 0x2000)));
    }

    /// The bytes come out right although the cached view starts out stale, the first and
    /// the last bytes come the direct way, and the calls are: map the pack's pages,
    /// invalidate its whole lines, and invalidate them again after the copy. The copy lies
    /// between the two (both calls before it would leave every line it loaded in the
    /// cache), and when the read returns no line is loaded through the mapping any more,
    /// those a copy loads ahead of itself included.
    #[test]
    fn a_pack_is_read_between_two_invalidates_of_its_whole_lines() {
        let ram = Ram::new(64 * PAGE);
        let (at, len) = (3 * PAGE + 100, 40_000);
        let frame = pattern(len, 7);
        ram.write(at, &frame);
        let cut = split(ram.phys(at), len).unwrap();
        assert_eq!(cut.head, 28);
        // The model's cached view shows every byte inverted, but for the two lines every
        // pack is compared in: exactly the cached part came through it, the head and the
        // last 1024 bytes and more did not.
        let (first, end) = (at + cut.head, at + cut.head + cut.cached);
        ram.invert_in(&[(0, first), (first + LINE, end - LINE), (end, 64 * PAGE)]);
        let mut map = RingMap::new(CALLS, 0, 1 << 20, false);
        let out = read(&mut map, ram, at, len);
        for (i, (&got, &want)) in out.iter().zip(&frame).enumerate() {
            let cached = (cut.head + LINE..cut.head + cut.cached - LINE).contains(&i);
            assert_eq!(got, if cached { !want } else { want }, "byte {i}");
        }
        assert_eq!(len - cut.head - cut.cached, GUARD + (at + len) % LINE);
        let lines = at + cut.head;
        assert_eq!(
            ram.calls(),
            [
                Call::Mmap(3 * PAGE, 10 * PAGE, true),
                Call::Flush(lines, cut.lines, true),
                Call::Read(lines, cut.cached),
                Call::Flush(lines, cut.lines, true),
            ]
        );
        assert_eq!(ram.loaded(), 0, "a line stayed cached after the read");
        let s = map.stats();
        assert_eq!(
            (s.cached_bytes, s.fallbacks, s.maps),
            (cut.cached as u64, 0, 1)
        );
        assert_eq!(s.mapped_bytes, 10 * PAGE as u64);
        assert!(s.inv_ns >= s.inv_max_ns && s.inv_max_ns > 0);
        assert!(map.active());
    }

    /// The ring is written again and again under the same window: every read gets the new
    /// bytes, because every read invalidates first. (Without the first invalidate the
    /// model's cached view would still show the pass before.)
    #[test]
    fn a_ring_written_again_is_read_fresh_every_time() {
        let ram = Ram::new(64 * PAGE);
        let mut map = RingMap::new(CALLS, 0, 1 << 20, false);
        for pass in 0..4u8 {
            let mut at = 0;
            for n in 0..6u8 {
                let len = 9_000 + usize::from(n) * 2_111;
                let frame = pattern(len, pass.wrapping_mul(40).wrapping_add(n));
                ram.write(at, &frame);
                assert_eq!(read(&mut map, ram, at, len), frame, "pass {pass} frame {n}");
                assert_eq!(ram.loaded(), 0, "pass {pass} frame {n}");
                at += len;
            }
        }
        let s = map.stats();
        // The window grew with the first pass and was mapped no more after it.
        assert_eq!(s.maps, 6);
        assert_eq!(ram.live().len(), 1);
        assert_eq!(s.fallbacks, 0);
        assert_eq!(s.mapped_bytes, ram.live()[0].1 as u64);
    }

    /// The window grows over the packs seen: a new mapping of the union first, then the
    /// old one is unmapped. A pack inside the window maps nothing.
    #[test]
    fn the_window_grows_to_the_ring_and_is_then_kept() {
        let ram = Ram::new(256 * PAGE);
        let mut map = RingMap::new(CALLS, 0, 512 * 1024, false);
        let frame = pattern(20_000, 1);
        for at in [10 * PAGE + 5, 20 * PAGE, 2 * PAGE + 77, 12 * PAGE] {
            ram.write(at, &frame);
            assert_eq!(read(&mut map, ram, at, frame.len()), frame);
        }
        let calls: Vec<Call> = ram
            .calls()
            .into_iter()
            .filter(|c| matches!(c, Call::Mmap(..) | Call::Munmap(..)))
            .collect();
        assert_eq!(
            calls,
            [
                Call::Mmap(10 * PAGE, 5 * PAGE, true),
                Call::Mmap(10 * PAGE, 15 * PAGE, true),
                Call::Munmap(10 * PAGE, 5 * PAGE),
                Call::Mmap(2 * PAGE, 23 * PAGE, true),
                Call::Munmap(10 * PAGE, 15 * PAGE),
            ]
        );
        assert_eq!(ram.live(), [(2 * PAGE, 23 * PAGE)]);
        assert_eq!(map.stats().mapped_bytes, 23 * PAGE as u64);
        // Unmapped when the source gives its descriptor up, mapped again by the next pack.
        map.clear();
        assert!(ram.live().is_empty());
        assert_eq!(map.stats().mapped_bytes, 0);
        assert_eq!(read(&mut map, ram, 20 * PAGE, frame.len()), frame);
        assert_eq!(ram.live(), [(20 * PAGE, 5 * PAGE)]);
        drop(map);
        assert!(ram.live().is_empty(), "a dropped source leaves no mapping");
    }

    /// A union that cannot be mapped (it would reach outside the heap) leaves the old
    /// window in place and maps the pack's own pages. Packs further apart than a window
    /// may span get windows of their own, at most four, the one unused longest going first.
    #[test]
    fn windows_that_cannot_grow_stand_side_by_side() {
        let ram = Ram::new(1280 * PAGE);
        // A ring of 64 KiB: a window spans at most 1 MiB (256 pages).
        let mut map = RingMap::new(CALLS, 0, 64 * 1024, false);
        assert_eq!(map.span_max, 256 * PAGE as u64);
        let frame = pattern(8_000, 3);
        let at_page = |map: &mut RingMap, page: usize| {
            ram.write(page * PAGE, &frame);
            assert_eq!(read(map, ram, page * PAGE, frame.len()), frame);
        };
        for page in [0, 300, 600, 900] {
            at_page(&mut map, page);
        }
        assert_eq!(ram.live().len(), 4);
        // The first window is read again, so the second is the one unused longest.
        at_page(&mut map, 0);
        // A fifth place, too far from every window to grow one: the second window goes.
        at_page(&mut map, 1200);
        let mut live = ram.live();
        live.sort_unstable();
        assert_eq!(
            live,
            [
                (0, 2 * PAGE),
                (600 * PAGE, 2 * PAGE),
                (900 * PAGE, 2 * PAGE),
                (1200 * PAGE, 2 * PAGE)
            ]
        );
        assert_eq!(map.stats().fallbacks, 0);
        // A pack near a window grows that one, the nearest: the window at 600 takes the
        // pack at 700 in and the others stay.
        at_page(&mut map, 700);
        let mut live = ram.live();
        live.sort_unstable();
        assert_eq!(
            live,
            [
                (0, 2 * PAGE),
                (600 * PAGE, 102 * PAGE),
                (900 * PAGE, 2 * PAGE),
                (1200 * PAGE, 2 * PAGE)
            ]
        );
        // The heap ends between two packs that are near enough to share a window: the
        // union is refused, the window stays, the pack gets its own.
        let ram = Ram::new(64 * PAGE);
        let mut map = RingMap::new(CALLS, 0, 1 << 20, false);
        ram.write(0, &frame);
        assert_eq!(read(&mut map, ram, 0, frame.len()), frame);
        ram.mappable(0, 2 * PAGE);
        ram.write(40 * PAGE, &frame);
        ram.calls();
        // Inside no heap at all: this pack goes the direct way.
        assert_eq!(read(&mut map, ram, 40 * PAGE, frame.len()), frame);
        assert_eq!(
            ram.calls(),
            [
                Call::Mmap(0, 42 * PAGE, false),
                Call::Mmap(40 * PAGE, 2 * PAGE, false)
            ]
        );
        assert_eq!((map.stats().fallbacks, ram.live().len()), (1, 1));
        // The first window still serves its packs.
        ram.write(100, &frame);
        assert_eq!(read(&mut map, ram, 100, frame.len()), frame);
        assert_eq!(map.stats().fallbacks, 1);
    }

    /// Small packs never reach `MI_SYS`: they are copied as before and are no fallback.
    #[test]
    fn a_small_pack_is_copied_the_direct_way() {
        let ram = Ram::new(16 * PAGE);
        ram.invert_in(&[(0, PAGE), (PAGE + LINE, PAGE + MIN_CACHED - LINE)]);
        let mut map = RingMap::new(CALLS, 0, 1 << 20, false);
        for len in [1usize, 75, 4096, MIN_CACHED + GUARD - 1] {
            let frame = pattern(len, len as u8);
            ram.write(PAGE, &frame);
            assert_eq!(read(&mut map, ram, PAGE, len), frame, "{len} bytes");
        }
        assert!(ram.calls().is_empty());
        assert_eq!(map.stats(), MapStats::default());
        // One byte more, on a line boundary, is the smallest cached read.
        let len = MIN_CACHED + GUARD;
        let frame = pattern(len, 9);
        ram.write(PAGE, &frame);
        let out = read(&mut map, ram, PAGE, len);
        let inner = LINE..MIN_CACHED - LINE;
        assert_eq!(
            out[inner.clone()],
            frame[inner].iter().map(|b| !b).collect::<Vec<_>>()
        );
        assert_eq!(out[..LINE], frame[..LINE]);
        assert_eq!(out[MIN_CACHED - LINE..], frame[MIN_CACHED - LINE..]);
        assert_eq!(map.stats().cached_bytes, MIN_CACHED as u64);
        assert_eq!(map.stats().mismatches, 0);
    }

    /// A mapping that fails, or an invalidate before the read that fails: the pack is
    /// copied the direct way and counted, and the next pack is tried again. Eight in a row
    /// and the source reads the direct way for good, with nothing left mapped.
    #[test]
    fn failures_fall_back_and_are_given_up_after_eight_in_a_row() {
        let ram = Ram::new(64 * PAGE);
        // The second line shows through the cached mapping: a pack read that way has it.
        ram.invert_in(&[(LINE, 2 * LINE)]);
        let mut map = RingMap::new(CALLS, 3, 1 << 20, false);
        let frame = pattern(30_000, 5);
        ram.write(0, &frame);
        let inverted = |out: &[u8]| out[LINE] == !frame[LINE];

        ram.fail_mmap(1);
        let out = read(&mut map, ram, 0, frame.len());
        assert_eq!(out, frame, "the direct bytes");
        assert_eq!(map.stats().fallbacks, 1);
        // The invalidate before the read fails: nothing is read through the mapping.
        ram.fail_flush(&[0]);
        let out = read(&mut map, ram, 0, frame.len());
        assert_eq!(out, frame);
        assert_eq!(map.stats().fallbacks, 2);
        assert_eq!(map.stats().cached_bytes, 0);
        // The next pack works, and the count of failures in a row starts again.
        assert!(inverted(&read(&mut map, ram, 0, frame.len())));
        assert_eq!(map.fails, 0);
        for n in 1..GIVE_UP {
            ram.fail_flush(&[0]);
            assert_eq!(read(&mut map, ram, 0, frame.len()), frame);
            assert_eq!(map.fails, n);
            assert!(map.active());
        }
        ram.fail_flush(&[0]);
        assert_eq!(read(&mut map, ram, 0, frame.len()), frame);
        assert!(!map.active());
        assert!(ram.live().is_empty(), "given up: nothing stays mapped");
        assert_eq!(map.stats().fallbacks, 2 + GIVE_UP);
        // From here on no call is made, and nothing more is counted as a fallback.
        ram.calls();
        assert_eq!(read(&mut map, ram, 0, frame.len()), frame);
        assert!(ram.calls().is_empty());
        assert_eq!(map.stats().fallbacks, 2 + GIVE_UP);
    }

    /// The invalidate after the read fails: it is tried once more, and if that fails too
    /// the source stops reading through the mapping at once. The pack's bytes were read
    /// after a good invalidate and are delivered.
    #[test]
    fn a_failed_invalidate_after_the_read_ends_the_cached_read() {
        let ram = Ram::new(64 * PAGE);
        let mut map = RingMap::new(CALLS, 4, 1 << 20, false);
        let frame = pattern(30_000, 6);
        ram.write(PAGE, &frame);
        // One failure: the second try works and the source goes on.
        ram.fail_flush(&[1]);
        assert_eq!(read(&mut map, ram, PAGE, frame.len()), frame);
        let calls = ram.calls();
        assert!(
            matches!(
                calls[..],
                [
                    Call::Mmap(..),
                    Call::Flush(_, _, true),
                    Call::Read(..),
                    Call::Flush(_, _, false),
                    Call::Flush(_, _, true)
                ]
            ),
            "{calls:?}"
        );
        assert!(map.active());
        assert_eq!(ram.loaded(), 0, "the second try dropped the lines");
        // Both tries fail.
        ram.fail_flush(&[1, 2]);
        let out = read(&mut map, ram, PAGE, frame.len());
        assert_eq!(out, frame);
        let calls = ram.calls();
        assert!(
            matches!(
                calls[..],
                [
                    Call::Flush(_, _, true),
                    Call::Read(..),
                    Call::Flush(_, _, false),
                    Call::Flush(_, _, false),
                    Call::Munmap(..)
                ]
            ),
            "{calls:?}"
        );
        // What the read loaded is still in the cache: the reason the source stops here.
        assert!(ram.loaded() > 0);
        assert!(!map.active());
        assert!(ram.live().is_empty());
        assert_eq!(map.stats().fallbacks, 0);
    }

    /// A pack whose physical address is 0, or does not agree with where it is handed out
    /// within the page, is not mapped at all: it is copied the direct way and counted.
    #[test]
    fn a_pack_whose_addresses_do_not_agree_is_copied_the_direct_way() {
        let ram = Ram::new(64 * PAGE);
        let frame = pattern(30_000, 4);
        ram.write(PAGE, &frame);
        let mut map = RingMap::new(CALLS, 7, 1 << 20, false);
        for (n, phys) in [0, ram.phys(PAGE) + 8, ram.phys(PAGE) - 1]
            .into_iter()
            .enumerate()
        {
            let mut out = Vec::new();
            // SAFETY: the model's memory, which nothing writes during the read.
            unsafe { map.read(phys, ram.direct(PAGE), frame.len(), &mut out) };
            assert_eq!(out, frame, "{phys:#x}");
            assert_eq!(map.stats().fallbacks, n as u32 + 1, "{phys:#x}");
        }
        assert!(ram.calls().is_empty(), "no MI_SYS call was made");
        assert_eq!(map.stats().cached_bytes, 0);
        // A whole number of pages off is nothing this can see; such a pack is mapped where
        // `phys` says. Here that is another place of the same memory, whose bytes differ,
        // and the compared lines end the cached read.
        ram.write(16 * PAGE, &pattern(30_000, 5));
        let mut out = Vec::new();
        // SAFETY: as above.
        unsafe { map.read(ram.phys(16 * PAGE), ram.direct(PAGE), frame.len(), &mut out) };
        assert_eq!(out, frame);
        assert_eq!(map.stats().mismatches, 1);
        assert!(!map.active());
    }

    /// Rule 6: a cached view that is not the ring's bytes in the first or the last cached
    /// line of a pack ends the cached read. The pack comes out as the ring holds it, and
    /// nothing stays mapped. A difference between those two lines is not seen: that is
    /// what `verify` is for.
    #[test]
    fn a_sampled_line_that_differs_ends_the_cached_read() {
        const AT: usize = PAGE + 9;
        let frame = pattern(30_000, 2);
        // The cut depends on the offset in the line only, which every memory shares.
        let cut = split(AT as u64, frame.len()).unwrap();
        let (first, end) = (AT + cut.head, AT + cut.head + cut.cached);
        for (name, stretch, seen) in [
            ("the first line", (first, first + 1), true),
            ("the last line", (end - 1, end), true),
            ("everything", (0, 64 * PAGE), true),
            ("a byte between", (first + LINE, first + LINE + 1), false),
            ("the byte before", (first - 1, first), false),
            ("the byte after", (end, end + 1), false),
        ] {
            let ram = Ram::new(64 * PAGE);
            assert_eq!(split(ram.phys(AT), frame.len()), Some(cut));
            ram.write(AT, &frame);
            ram.invert_in(&[stretch]);
            let mut map = RingMap::new(CALLS, 6, 1 << 20, false);
            let out = read(&mut map, ram, AT, frame.len());
            let s = map.stats();
            assert_eq!(s.mismatches, u32::from(seen), "{name}");
            assert_eq!(map.active(), !seen, "{name}");
            assert_eq!(ram.live().is_empty(), seen, "{name}");
            assert_eq!(s.fallbacks, 0, "{name}");
            // The lines are dropped before the comparison, whatever it finds.
            assert_eq!(ram.loaded(), 0, "{name}");
            let wrong = out.iter().zip(&frame).filter(|(a, b)| a != b).count();
            // What the two lines do not show stays in the output: one byte, in this model.
            assert_eq!(wrong, usize::from(name == "a byte between"), "{name}");
            if seen {
                // No call from here on.
                ram.calls();
                assert_eq!(read(&mut map, ram, AT, frame.len()), frame);
                assert!(ram.calls().is_empty(), "{name}");
            }
        }
        // An invalidate that returns 0 and drops nothing: the second pass over the same
        // memory would deliver the first pass's bytes. The first line says so.
        let ram = Ram::new(64 * PAGE);
        let mut map = RingMap::new(CALLS, 6, 1 << 20, false);
        ram.write(AT, &frame);
        assert_eq!(read(&mut map, ram, AT, frame.len()), frame);
        ram.deaf();
        let next = pattern(30_000, 3);
        ram.write(AT, &next);
        assert_eq!(read(&mut map, ram, AT, next.len()), next);
        assert_eq!(map.stats().mismatches, 1);
        assert!(!map.active());
    }

    /// `verify`: the cached bytes are compared with the direct read, a difference is
    /// counted and the direct bytes are delivered.
    #[test]
    fn verify_counts_packs_that_differ_and_delivers_the_direct_bytes() {
        let ram = Ram::new(64 * PAGE);
        let mut map = RingMap::new(CALLS, 5, 1 << 20, true);
        let frame = pattern(50_000, 8);
        ram.write(PAGE + 9, &frame);
        assert_eq!(read(&mut map, ram, PAGE + 9, frame.len()), frame);
        let s = map.stats();
        assert_eq!((s.mismatches, s.fallbacks), (0, 0));
        assert!(s.cached_bytes > 0 && s.verify_ns > 0);
        // A cached view that shows other bytes than memory holds.
        ram.invert();
        for n in 1..=7 {
            assert_eq!(read(&mut map, ram, PAGE + 9, frame.len()), frame);
            assert_eq!(map.stats().mismatches, n);
            assert_eq!(ram.loaded(), 0);
        }
        assert!(map.active(), "a mismatch is reported, not acted on");
    }
}
