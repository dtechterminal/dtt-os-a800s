//! Reading encoded frames: `MI_VENC_GetFd` + `poll`, then `Query`, `GetStream`,
//! `ReleaseStream`. One [`VencSource`] per channel, each read from its own feeder thread.
//!
//! A read that gets no frame never comes back at once for ever, so a feed thread cannot spin
//! on a channel that is gone or stuck (it would starve the engine and the card writer once
//! the feeds run at a higher priority):
//!
//! | What the read found | Descriptor | The caller gets | The wait |
//! |---|---|---|---|
//! | no descriptor: `GetFd` failed, the channel is not there | none | `Ok(None)` | 20 ms in the first second after a loss, then the caller's time |
//! | `poll` timed out | kept | `Ok(None)` | the caller's time, in `poll` |
//! | `poll` reported an error or a hang-up, or `Query` failed: the channel was destroyed (a restart) | closed, asked for again by the next read | `Ok(None)` | as without a descriptor |
//! | readable, but `Query` has no packs | kept | `Ok(None)` | none the first two times in a row, then 5 ms |
//! | `GetStream` failed | closed | an error | the caller's: a feed waits [`crate::runner::RETRY_MS`], a still ends |
//! | `ReleaseStream` failed | closed | a feed: the access unit, which was copied before; [`VencSource::read`]: an error | none: an access unit was delivered |
//! | a feed got the access unit before again (the ring kept it: its release failed) | as its own release left it | nothing; from the third in a row an error | 20 ms; from the third the feed's [`crate::runner::RETRY_MS`] |
//!
//! A restart ([`crate::hal::EncoderControl::restart`]) destroys the camera's channels and
//! creates them again: the source finds that out from `poll` or `Query`, gives its descriptor
//! up and asks for the new channel's every 20 ms.
//!
//! "A loss" in the table is the moment a descriptor that had been held was given up, every
//! time: also when no frame came since the loss before (a channel that came back without a
//! picture and is restarted again). A descriptor that fails as soon as it is handed out
//! (within 20 ms) is no new loss, as a `GetFd` that fails is none: a channel that stays
//! broken is asked at the caller's pace once its second is over.
//!
//! # The copy
//!
//! Between `GetStream` and `ReleaseStream` every pack is copied out of the encoder's ring.
//! The mapping the library hands out is not cached, and the copy from it ran at 30 MB/s on
//! the camera. A source made with [`VencSource::reading`] copies the middle of every large
//! pack through a cached mapping of its own instead ([`super::ringmap`]: the rules, and why
//! they are safe), and gives that mapping up with the descriptor: on every row of the table
//! that says "closed", and when the source is dropped. The stills and the bench tools read
//! the direct way.
//!
//! # The NAL units
//!
//! A feed's read ([`VideoSource::next_au`]) hands the copied bytes and what the encoder said
//! of each pack to [`crate::nalus`], which finds the NAL units and writes their lengths over
//! the start codes. [`VencSource::read`] does not: a JPEG, `hw-test`'s and `ab-test`'s
//! `.h265` files are the encoder's own bytes ([`RawUnit`]).

use std::io;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::api::{Api, check};
use super::ringmap::{MapCalls, RingMap};
use super::types::{VencPack, VencStat, VencStream};
use crate::h265::is_key_type;
use crate::hal::{AccessUnit, RingRead, RingStat, StreamId, StreamInfo, VideoSource};
use crate::nalus::{Bytes, Layout, LayoutMode, NalNote, PACK_INFO, PackNote};
use crate::stage::{Fill, Frame, Stage};

/// Poll interval of `next_au`. It never gives up on a silent channel: a rear camera without
/// signal is a D18 fault the engine reports and recovers from (it sees no frames for 2 s),
/// and frames must flow again through the same source when the signal returns.
const POLL_MS: i32 = 500;

/// How often a source that lost its descriptor asks for the channel's new one, for
/// [`REOPEN_FAST`] after the loss. A restart stops and starts the camera's chain (the
/// bring-up was measured at 540 to 670 ms), and the 4K ring is estimated to hold 0.4 to 0.7 s
/// of the stream at its full rate: a channel that is back must not wait [`POLL_MS`] for its
/// reader.
const REOPEN_MS: u64 = 20;

/// For how long after a loss the descriptor is asked for every [`REOPEN_MS`]; after that at
/// the caller's pace (a feed: twice a second), so a channel that stays away costs nothing.
/// Every descriptor that was held and then lost starts this time again
/// ([`VencSource::lose`]).
const REOPEN_FAST: Duration = Duration::from_secs(1);

/// Wake-ups in a row without a frame that are answered at once (the frame may be a moment
/// behind its wake-up); every further one waits [`EMPTY_WAKE_MS`].
const EMPTY_FREE: u32 = 2;

/// The wait after a wake-up that brought no frame, past the first [`EMPTY_FREE`]: a channel
/// that stays readable with nothing to take wakes its reader at most 200 times a second.
const EMPTY_WAKE_MS: u64 = 5;

/// How many times in a row the feed's read leaves a repeat of the access unit before out and
/// reads again by itself, after [`REOPEN_MS`] each time. From the next repeat on the read
/// returns an error: the feed loop counts it, tells the engine and waits
/// [`crate::runner::RETRY_MS`], so a ring that keeps one access unit (a release that fails
/// every time) is read at most 20 times a second, and the feed still notices a closed queue.
const REPEATS_WAITED: u32 = 2;

/// Frames the encoder may hold for a feed before it leaves the next one out. The driver's own
/// limit is 3 (`MI_VENC_CreateChn`): 100 ms at 30 fps, however much of the ring is free, so
/// every longer wait of a feed cost frames. The ring's records end at 32. At 45 Mbit/s the
/// 4K ring is full first, after some 0.5 s; the driver leaves a frame out then as well.
const FRAMES_HELD: u32 = 24;

/// Whether an Annex-B access unit contains a key NAL unit. The first slice decides: every slice
/// of a picture has the same type, and the parameter sets come before it, so the scan stops
/// there instead of reading the whole frame (29 of 30 frames have no key NAL unit).
pub fn has_key(au: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            let t = (au[i + 3] >> 1) & 0x3f;
            if is_key_type(t) {
                return true;
            }
            if t < 32 {
                // A slice that is not a key picture's.
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// The `MI_VENC` calls a source makes, copied out of [`Api`] so the tests can put their own
/// in.
#[derive(Clone, Copy)]
struct Calls {
    get_fd: unsafe extern "C" fn(u32) -> i32,
    close_fd: unsafe extern "C" fn(u32) -> i32,
    query: unsafe extern "C" fn(u32, *mut VencStat) -> i32,
    get_stream: unsafe extern "C" fn(u32, *mut VencStream, i32) -> i32,
    release_stream: unsafe extern "C" fn(u32, *mut VencStream) -> i32,
    get_max: unsafe extern "C" fn(u32, *mut u32) -> i32,
    set_max: unsafe extern "C" fn(u32, u32) -> i32,
}

impl Calls {
    fn of(a: &Api) -> Self {
        Self {
            get_fd: a.MI_VENC_GetFd,
            close_fd: a.MI_VENC_CloseFd,
            query: a.MI_VENC_Query,
            get_stream: a.MI_VENC_GetStream,
            release_stream: a.MI_VENC_ReleaseStream,
            get_max: a.MI_VENC_GetMaxStreamCnt,
            set_max: a.MI_VENC_SetMaxStreamCnt,
        }
    }
}

/// What an encoder handed out, byte for byte: an Annex-B access unit or a JPEG.
#[derive(Debug, Clone)]
pub struct RawUnit {
    /// Presentation time.
    pub pts_us: u64,
    /// Whether it has a key NAL unit ([`has_key`]).
    pub key: bool,
    /// The bytes.
    pub data: Vec<u8>,
}

/// What the encoder says of the NAL units in `p`, whose bytes lie at `from` in the access
/// unit.
fn note(p: &VencPack, from: usize) -> PackNote {
    let mut n = PackNote {
        from,
        len: p.len as usize,
        offset: p.offset,
        nal_type: p.nal_type,
        nal_count: p.nal_count,
        info: [NalNote::default(); PACK_INFO],
    };
    for (to, i) in n.info.iter_mut().zip(&p.info) {
        *to = NalNote {
            nal_type: i.nal_type,
            offset: i.offset,
            len: i.len,
        };
    }
    n
}

/// One H.265 VENC channel. The descriptor is opened lazily and reopened after a channel
/// restart, so the source outlives a faulted rear camera (D18).
pub struct VencSource {
    calls: Calls,
    chn: u32,
    fd: Option<RawFd>,
    info: StreamInfo,
    packs: Vec<VencPack>,
    /// What the encoder said of the packs of the access unit read last.
    notes: Vec<PackNote>,
    /// Finds the NAL units in it.
    layout: Layout,
    /// The ring as the last read found it, and this source's error counts. Only kept here:
    /// the feed thread counts them ([`VideoSource::ring`]), so the reads of the still
    /// encoder and the bench captures through [`VencSource::read`] never reach the ledger.
    ring: RingStat,
    /// Whether this source ever had a descriptor: the next one is a reopen.
    opened: bool,
    /// Since when the descriptor it has now is held.
    held_since: Option<Instant>,
    /// When a descriptor that had been held was last given up ([`VencSource::lose`]);
    /// cleared by the next frame.
    lost: Option<Instant>,
    /// Wake-ups in a row that brought no frame.
    empty: u32,
    /// Time and size of the access unit [`VideoSource::next_au`] returned last.
    last: Option<(u64, usize)>,
    /// How many times in a row that access unit came again since.
    repeats: u32,
    /// The cached windows on the ring, for a source that reads through them
    /// ([`VencSource::reading`]). `None`: every pack is copied the direct way.
    map: Option<RingMap>,
    /// Where the chip's copy engine puts the access units, if it does ([`crate::stage`]).
    stage: Option<(Arc<Stage>, Fill)>,
    /// The channel behind the descriptor has been told [`FRAMES_HELD`].
    held: bool,
    /// How long access units may collect in the ring ([`VideoSource::batch`]).
    batch: Duration,
    /// The last [`VencSource::take`] brought one: there may be more behind it.
    more: bool,
}

// SAFETY: the pack buffer only holds pointers between GetStream and ReleaseStream inside
// one `take` call; between calls they are stale values never dereferenced.
unsafe impl Send for VencSource {}

impl VencSource {
    /// A source for channel `chn` (which need not run yet). It copies the direct way
    /// ([`RingRead::Direct`]).
    pub fn new(api: &'static Api, chn: u32, info: StreamInfo) -> Self {
        Self::with_calls(Calls::of(api), chn, info)
    }

    /// The same source, copying out of the ring the way `read` says. A library without the
    /// three `MI_SYS` functions the cached read needs leaves the direct read, and the log
    /// says so; status shows it as `"cached": false`.
    pub fn reading(self, api: &'static Api, read: RingRead) -> Self {
        let calls = match read {
            RingRead::Direct => None,
            RingRead::Cached | RingRead::Verify => MapCalls::of(api)
                .inspect_err(|e| {
                    eprintln!(
                        "recorderd: VENC channel {}: no cached read ({e}); packs are copied the \
                         direct way",
                        self.chn
                    );
                })
                .ok(),
        };
        self.with_read(read, calls)
    }

    fn with_read(mut self, read: RingRead, calls: Option<MapCalls>) -> Self {
        self.ring.read = read;
        self.map = calls.filter(|_| read != RingRead::Direct).map(|c| {
            let verify = read == RingRead::Verify;
            RingMap::new(c, self.chn, self.ring.capacity_bytes, verify)
        });
        self.ring.cached = self.map.is_some();
        self
    }

    /// The same source, its access units moved by the chip's copy engine where there is room.
    pub fn staged(mut self, stage: Option<Arc<Stage>>) -> Self {
        self.stage = stage.map(|s| (s, Fill::default()));
        self
    }

    /// The access unit in a block of the stage. `None`: no stage, no room, or a copy that was
    /// refused or whose ends are not the encoder's bytes; it is then copied as ever.
    ///
    /// The engine reports the end of a copy; that the bytes are the right ones is seen at the
    /// first and last 16 of every pack, read through the encoder's own mapping.
    fn stage(stage: &mut (Arc<Stage>, Fill), packs: &[VencPack], total: usize) -> Option<Frame> {
        let (stage, fill) = stage;
        let mut f = stage.frame(fill, total)?;
        let mut at = 0;
        let good = packs.iter().filter(|p| !p.data.is_null()).all(|p| {
            let len = p.len as usize;
            if len == 0 {
                return true;
            }
            let from = at;
            at += len;
            if p.phys == 0 || f.copy_media(p.phys, from, len).is_err() {
                return false;
            }
            // SAFETY: the library maps `len` bytes at `data` until ReleaseStream.
            let theirs = unsafe { std::slice::from_raw_parts(p.data, len) };
            let n = len.min(16);
            f[from..from + n] == theirs[..n] && f[at - n..at] == theirs[len - n..]
        });
        stage.frame_done(total, good);
        good.then_some(f)
    }

    /// The same source, finding the NAL units the way `mode` says ([`crate::nalus`]).
    pub fn layout(mut self, mode: LayoutMode) -> Self {
        self.layout = Layout::new(self.chn, mode);
        self.ring.layout = self.layout.stat();
        self
    }

    fn with_calls(calls: Calls, chn: u32, info: StreamInfo) -> Self {
        Self {
            calls,
            chn,
            fd: None,
            packs: Vec::new(),
            notes: Vec::new(),
            layout: Layout::new(chn, LayoutMode::default()),
            ring: RingStat {
                capacity_bytes: super::pipeline::h265_buf_size(info.width, info.height),
                ..RingStat::default()
            },
            info,
            opened: false,
            held_since: None,
            lost: None,
            empty: 0,
            last: None,
            repeats: 0,
            map: None,
            stage: None,
            held: false,
            batch: Duration::ZERO,
            more: false,
        }
    }

    /// The channel.
    pub fn chn(&self) -> u32 {
        self.chn
    }

    fn fd(&mut self) -> Option<RawFd> {
        if self.fd.is_none() {
            // SAFETY: plain call; a pollable descriptor or a negative error.
            let fd = unsafe { (self.calls.get_fd)(self.chn) };
            if fd >= 0 {
                self.fd = Some(fd);
                self.held_since = Some(Instant::now());
                self.layout.reopened();
                if std::mem::replace(&mut self.opened, true) {
                    self.ring.reopens = self.ring.reopens.wrapping_add(1);
                }
            }
        }
        self.fd
    }

    /// Lets the channel hold [`FRAMES_HELD`] frames. Only once a frame has come: the driver
    /// makes the ring at the channel's start and divides it by this number for the largest
    /// frame it takes, so a higher one before that would refuse the key frames. An error is
    /// logged and leaves the driver's own limit. Asked for once per channel, a restart's new
    /// one included.
    fn hold_more(&mut self) {
        if std::mem::replace(&mut self.held, true) {
            return;
        }
        let mut was = 0;
        // SAFETY: a getter with a valid out pointer and a plain call, on a channel that has
        // just handed out a frame.
        let set = unsafe {
            check(
                "MI_VENC_GetMaxStreamCnt",
                (self.calls.get_max)(self.chn, &mut was),
            )
            .and_then(|()| {
                check(
                    "MI_VENC_SetMaxStreamCnt",
                    (self.calls.set_max)(self.chn, FRAMES_HELD),
                )
            })
        };
        match set {
            Ok(()) => eprintln!(
                "recorderd: VENC channel {} holds up to {FRAMES_HELD} frames (was {was})",
                self.chn
            ),
            Err(e) => eprintln!("recorderd: VENC channel {}: {e}", self.chn),
        }
    }

    /// Gives the descriptor up, and with it the cached windows: the ring they show may be
    /// destroyed next (a restart), and the next channel's may lie elsewhere. The next pack
    /// maps what it needs again.
    fn close(&mut self) {
        self.held_since = None;
        self.held = false;
        if self.fd.take().is_some() {
            // SAFETY: closes the descriptor obtained from GetFd.
            unsafe { (self.calls.close_fd)(self.chn) };
        }
        if let Some(map) = &mut self.map {
            map.clear();
            self.ring.mapped_bytes = 0;
        }
    }

    /// Gives the descriptor up: the next read asks for the channel's current one.
    ///
    /// The loss is timed from now if the descriptor had been held for a while: a restart
    /// took the channel away, and the new channel's descriptor is asked for in the fast
    /// steps, also when no frame came since the loss before. (That time used to be kept
    /// until a frame came, so a second restart of a camera that gave no picture in between
    /// was only looked for twice a second, and the new channel's first frames could be left
    /// out by the encoder.) A descriptor that failed within [`REOPEN_MS`] of being handed
    /// out belongs to the loss before it and leaves that one's time as it is, as a `GetFd`
    /// that fails does.
    fn lose(&mut self) {
        let now = Instant::now();
        let held = self
            .held_since
            .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(REOPEN_MS));
        self.close();
        if held {
            self.lost = Some(now);
        } else {
            self.lost.get_or_insert(now);
        }
    }

    /// How long to wait before the descriptor is asked for again, of the `ms` the caller
    /// gave: [`REOPEN_MS`] while the loss is fresh, all of it otherwise.
    fn reopen_wait(&self, ms: i32) -> Duration {
        let ms = u64::try_from(ms).unwrap_or(0);
        let fresh = self.lost.is_some_and(|t| t.elapsed() < REOPEN_FAST);
        Duration::from_millis(if fresh { ms.min(REOPEN_MS) } else { ms })
    }

    /// One wait of up to `ms` for a frame: its time and bytes as the encoder wrote them
    /// ([`VencSource::notes`] says what of them came in which pack), and what its release
    /// returned.
    /// `Ok(None)`: no frame this time (the module docs list the cases and their waits).
    #[allow(clippy::type_complexity)]
    fn take(&mut self, ms: i32) -> io::Result<Option<((u64, Bytes), io::Result<()>)>> {
        let Some(fd) = self.fd() else {
            std::thread::sleep(self.reopen_wait(ms));
            return Ok(None);
        };
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // With a batch the ring is emptied first, without a wait; then the thread sleeps
        // once for all that comes meanwhile, instead of once for each.
        let drain = std::mem::take(&mut self.more) && !self.batch.is_zero();
        // SAFETY: one valid pollfd.
        let n = unsafe { libc::poll(&mut pfd, 1, if drain { 0 } else { ms }) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(e);
        }
        if n == 0 {
            self.empty = 0;
            if drain {
                std::thread::sleep(self.batch);
            }
            return Ok(None);
        }
        let c = self.calls;
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            // The channel was destroyed (restart): its new descriptor, but not at once.
            self.lose();
            std::thread::sleep(self.reopen_wait(ms));
            return Ok(None);
        }
        let mut st = VencStat::default();
        // SAFETY: getter with a valid out pointer.
        if unsafe { (c.query)(self.chn, &mut st) } != 0 {
            self.lose();
            std::thread::sleep(self.reopen_wait(ms));
            return Ok(None);
        }
        if st.cur_packs == 0 {
            self.ring.empty_wakes = self.ring.empty_wakes.wrapping_add(1);
            self.empty = self.empty.saturating_add(1);
            if self.empty > EMPTY_FREE {
                let ms = u64::try_from(ms).unwrap_or(0);
                std::thread::sleep(Duration::from_millis(ms.min(EMPTY_WAKE_MS)));
            }
            return Ok(None);
        }
        self.empty = 0;
        self.ring.left_bytes = st.left_bytes;
        self.ring.left_frames = st.left_frames;
        let count = st.cur_packs as usize;
        // SAFETY: VencPack is POD; zeroed entries are filled by GetStream.
        self.packs.resize(count, unsafe { std::mem::zeroed() });
        let mut s = VencStream {
            packs: self.packs.as_mut_ptr(),
            count: st.cur_packs,
            seq: 0,
            handle: 0,
            info: [0; 12],
        };
        // SAFETY: `s.packs` points at `count` packs owned by self, alive across the call.
        let got = unsafe { (c.get_stream)(self.chn, &mut s, 40) };
        if let Err(e) = check("MI_VENC_GetStream", got) {
            self.ring.get_errors = self.ring.get_errors.wrapping_add(1);
            // The channel may have gone between Query and here: the descriptor is asked
            // for again, as after a failed Query.
            self.lose();
            return Err(e);
        }
        self.ring.seq = s.seq;
        let packs = &self.packs[..(s.count as usize).min(self.packs.len())];
        let total: usize = packs
            .iter()
            .filter(|p| !p.data.is_null())
            .map(|p| p.len as usize)
            .sum();
        let before = self.map.as_ref().map(RingMap::stats).unwrap_or_default();
        let t0 = Instant::now();
        let staged = self
            .stage
            .as_mut()
            .and_then(|s| Self::stage(s, packs, total));
        let mut data = Vec::with_capacity(if staged.is_some() { 0 } else { total });
        let mut at = 0;
        self.notes.clear();
        let mut pts = 0u64;
        for (i, p) in packs.iter().enumerate() {
            if i == 0 {
                pts = p.pts;
            }
            if !p.data.is_null() && p.len > 0 {
                let len = p.len as usize;
                self.notes.push(note(p, at));
                at += len;
                if staged.is_some() {
                    continue;
                }
                match self.map.as_mut() {
                    // SAFETY: the library maps `len` bytes at `data` until ReleaseStream,
                    // and `phys` is where the pack lies; the release comes after this loop.
                    Some(map) => unsafe { map.read(p.phys, p.data, len, &mut data) },
                    // SAFETY: the library maps `len` bytes at `data` until ReleaseStream.
                    None => {
                        data.extend_from_slice(unsafe { std::slice::from_raw_parts(p.data, len) })
                    }
                }
            }
        }
        let data = staged.map_or_else(|| Bytes::Heap(data), Bytes::Stage);
        let t1 = Instant::now();
        // SAFETY: releases exactly the stream obtained above.
        let rel = unsafe { (c.release_stream)(self.chn, &mut s) };
        let released = check("MI_VENC_ReleaseStream", rel);
        if released.is_err() {
            self.ring.release_errors = self.ring.release_errors.wrapping_add(1);
            self.lose();
        } else {
            self.lost = None;
            self.more = true;
        }
        let r = &mut self.ring;
        // The copy's own time: the calls that drop cache lines and the comparison are
        // counted apart. (A mapping, which is rare, stays in it.)
        let mut copy_ns = (t1 - t0).as_nanos() as u64;
        if let Some(map) = &self.map {
            let s = map.stats();
            copy_ns = copy_ns
                .saturating_sub(s.inv_ns - before.inv_ns)
                .saturating_sub(s.verify_ns - before.verify_ns);
            r.cached = map.active();
            r.cached_bytes = s.cached_bytes;
            r.fallbacks = s.fallbacks;
            r.inv_ns = s.inv_ns;
            r.inv_max_ns = s.inv_max_ns;
            r.maps = s.maps;
            r.mapped_bytes = s.mapped_bytes;
            r.verify_ns = s.verify_ns;
            r.mismatches = s.mismatches;
        }
        r.copied_bytes = r.copied_bytes.wrapping_add(data.len() as u64);
        r.copy_ns = r.copy_ns.wrapping_add(copy_ns);
        Ok(Some(((pts, data), released)))
    }

    /// Runs `f` on the layout and counts its time and what it found.
    fn scanned<R>(&mut self, f: impl FnOnce(&mut Layout, &[PackNote]) -> R) -> R {
        let t = Instant::now();
        let out = f(&mut self.layout, &self.notes);
        self.ring.scan_ns = self
            .ring
            .scan_ns
            .wrapping_add(t.elapsed().as_nanos() as u64);
        self.ring.layout = self.layout.stat();
        out
    }

    /// Waits up to `ms` for a frame; `Ok(None)` if none came. For the readers that are not a
    /// feed (the still encoder, `hw-test`, `ab-test`): a failed `MI_VENC_GetStream` or
    /// `MI_VENC_ReleaseStream` is an error, so a still ends its wait at once and a bench
    /// capture stops. The bytes are the encoder's own. With [`LayoutMode::Verify`]
    /// (`hw-test --venc-layout`) their NAL units are compared and counted.
    pub fn read(&mut self, ms: i32) -> io::Result<Option<RawUnit>> {
        let Some(((pts_us, data), released)) = self.take(ms)? else {
            return Ok(None);
        };
        released?;
        let key = self.scanned(|layout, notes| {
            if layout.mode() == LayoutMode::Verify {
                layout.compare(&data, notes);
            }
            has_key(&data)
        });
        Ok(Some(RawUnit {
            pts_us,
            key,
            data: data.into_vec(),
        }))
    }
}

impl Drop for VencSource {
    fn drop(&mut self) {
        self.close();
    }
}

impl VideoSource for VencSource {
    fn info(&self) -> StreamInfo {
        self.info.clone()
    }

    /// The feed's read. It waits for ever on a silent channel. An error (a failed
    /// `MI_VENC_GetStream`, a failed `poll`) goes to the feed loop, which counts it and
    /// calls again after its wait. A failed `MI_VENC_ReleaseStream` is counted and the
    /// access unit returned all the same: it was copied before the release. The encoder
    /// may then hand the same access unit out again, so one with the time and the size of
    /// the one before is left out and counted ([`RingStat::duplicates`]): written twice, a
    /// P-frame would be decoded against itself.
    ///
    /// A repeat is never read again at once: the ring may keep that access unit for as
    /// long as its release fails, and a read of it comes back without a wait. The first
    /// [`REPEATS_WAITED`] in a row wait [`REOPEN_MS`] here; every further one is an error
    /// for the feed loop, until an access unit that is not a repeat comes (after the
    /// engine's restart of the channel, if the ring does not recover by itself).
    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        loop {
            let Some(((pts_us, data), released)) = self.take(POLL_MS)? else {
                continue;
            };
            if released.is_ok() {
                self.hold_more();
            }
            let id = (pts_us, data.len());
            if self.last != Some(id) {
                self.last = Some(id);
                self.repeats = 0;
                let (data, key) = self.scanned(|layout, notes| layout.convert(data, notes));
                return Ok(Some(AccessUnit {
                    stream: self.info.stream,
                    pts_us,
                    key,
                    data,
                }));
            }
            self.ring.duplicates = self.ring.duplicates.wrapping_add(1);
            self.repeats = self.repeats.saturating_add(1);
            if self.repeats > REPEATS_WAITED {
                let why = released
                    .err()
                    .map_or_else(String::new, |e| format!(" ({e})"));
                return Err(io::Error::other(format!(
                    "VENC channel {}: the access unit before came again, {} times in a row{why}",
                    self.chn, self.repeats
                )));
            }
            std::thread::sleep(Duration::from_millis(REOPEN_MS));
        }
    }

    fn ring(&self) -> Option<RingStat> {
        Some(self.ring)
    }

    fn batch(&mut self, limit: Duration) {
        self.batch = limit;
    }
}

/// Stream facts for a channel.
pub fn info(stream: StreamId, w: u16, h: u16, fps: u32) -> StreamInfo {
    StreamInfo {
        stream,
        fps: f64::from(fps),
        width: u32::from(w),
        height: u32::from(h),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::io::{PipeReader, PipeWriter, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::sync::Mutex;

    use super::super::ringmap::model::{self, Call, Ram};
    use super::super::ringmap::{GIVE_UP, split};
    use super::*;

    #[test]
    fn key_detection() {
        // VPS (32) then IDR_W_RADL (19).
        assert!(has_key(&[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x26, 1]));
        // TRAIL_R (1) only.
        assert!(!has_key(&[0, 0, 0, 1, 0x02, 1, 0xaa]));
        // CRA (21).
        assert!(has_key(&[0, 0, 1, 0x2a, 1]));
        // The first slice decides: a P slice ends the search, whatever bytes follow it.
        assert!(!has_key(&[0, 0, 0, 1, 0x02, 1, 0xaa, 0, 0, 1, 0x26, 1]));
        // Parameter sets and SEI before an IDR slice: key (VPS already says so).
        assert!(has_key(&[0, 0, 1, 0x4e, 1, 5, 0, 0, 1, 0x26, 1]));
    }

    /// What the stand-in MI functions below answer for one channel number. Every test has a
    /// number of its own, so the tests run side by side.
    #[derive(Default)]
    struct Chan {
        /// What `GetFd` hands out (`None`: the channel is not there).
        fd: Option<RawFd>,
        /// `Query` fails.
        query_fails: bool,
        /// The frames in the ring: time and bytes. `GetStream` hands the first one out, and
        /// only a release that succeeds takes it off, as the vendor's ring may do.
        frames: VecDeque<(u64, Vec<u8>)>,
        /// What the next `GetStream` and `ReleaseStream` calls return (0 once used up).
        get_codes: VecDeque<i32>,
        release_codes: VecDeque<i32>,
        /// The memory the frames are handed out of, with its physical address, as the
        /// camera's ring is ([`model`]). `None`: out of the queue's own bytes, at physical
        /// address 0.
        ram: Option<Ram>,
        /// Where in that memory the first frame of the queue lies.
        at: usize,
        /// The ring's length in that memory: a frame that reaches past it comes as two
        /// packs, the second at the ring's start (0: no end).
        ring_len: usize,
        get_fd: u32,
        close_fd: u32,
        query: u32,
        get_stream: u32,
        release: u32,
        /// The limit set, with the frames handed out before it, each time.
        max: Vec<(u32, u32)>,
    }

    static CHANS: Mutex<BTreeMap<u32, Chan>> = Mutex::new(BTreeMap::new());

    fn chan<R>(chn: u32, f: impl FnOnce(&mut Chan) -> R) -> R {
        f(CHANS.lock().unwrap().entry(chn).or_default())
    }

    unsafe extern "C" fn get_fd(chn: u32) -> i32 {
        chan(chn, |c| {
            c.get_fd += 1;
            c.fd.unwrap_or(-1)
        })
    }

    unsafe extern "C" fn close_fd(chn: u32) -> i32 {
        chan(chn, |c| {
            c.close_fd += 1;
            0
        })
    }

    impl Chan {
        /// The pieces of the ring the first frame of the queue lies in: offset and length.
        /// One, or two for a frame that wraps.
        fn pieces(&self) -> Vec<(usize, usize)> {
            let Some((_, data)) = self.frames.front() else {
                return Vec::new();
            };
            let len = data.len();
            if self.ring_len > 0 && self.at + len > self.ring_len {
                let first = self.ring_len - self.at;
                vec![(self.at, first), (0, len - first)]
            } else {
                vec![(self.at, len)]
            }
        }
    }

    unsafe extern "C" fn query(chn: u32, st: *mut VencStat) -> i32 {
        chan(chn, |c| {
            c.query += 1;
            if c.query_fails {
                return -1;
            }
            // SAFETY: the source passes a valid VencStat.
            let st = unsafe { &mut *st };
            st.cur_packs = c.pieces().len() as u32;
            st.left_frames = c.frames.len() as u32;
            st.left_bytes = c.frames.iter().map(|f| f.1.len() as u32).sum();
            0
        })
    }

    unsafe extern "C" fn get_stream(chn: u32, s: *mut VencStream, _ms: i32) -> i32 {
        chan(chn, |c| {
            c.get_stream += 1;
            if let Some(code) = c.get_codes.pop_front()
                && code != 0
            {
                return code;
            }
            let seq = c.get_stream;
            let (ram, pieces) = (c.ram, c.pieces());
            let Some((pts, data)) = c.frames.front_mut() else {
                return -1;
            };
            // SAFETY: the source passes a stream with room for the packs Query reported.
            // The bytes stay in the ring (the map, or the model's memory) until a release
            // takes the frame off.
            unsafe {
                let s = &mut *s;
                let mut done = 0;
                for (i, &(at, len)) in pieces.iter().enumerate() {
                    let p = &mut *s.packs.add(i);
                    match ram {
                        // The encoder wrote the piece into the ring before the frame is
                        // handed out.
                        Some(ram) => {
                            ram.write(at, &data[done..done + len]);
                            p.phys = ram.phys(at);
                            p.data = ram.direct(at);
                        }
                        None => p.data = data.as_mut_ptr(),
                    }
                    p.len = len as u32;
                    p.pts = *pts;
                    done += len;
                }
                s.count = pieces.len() as u32;
                s.seq = seq;
            }
            0
        })
    }

    unsafe extern "C" fn release_stream(chn: u32, _s: *mut VencStream) -> i32 {
        chan(chn, |c| {
            c.release += 1;
            if let Some(ram) = c.ram {
                ram.mark();
            }
            match c.release_codes.pop_front() {
                Some(code) if code != 0 => code,
                _ => {
                    // The next frame lies behind this one, round the ring.
                    if let Some(&(at, len)) = c.pieces().last() {
                        c.at = at + len;
                    }
                    c.frames.pop_front();
                    0
                }
            }
        })
    }

    unsafe extern "C" fn get_max(_chn: u32, n: *mut u32) -> i32 {
        // SAFETY: the source passes a valid u32.
        unsafe { *n = 3 };
        0
    }

    unsafe extern "C" fn set_max(chn: u32, n: u32) -> i32 {
        chan(chn, |c| c.max.push((n, c.release)));
        0
    }

    const STUBS: Calls = Calls {
        get_fd,
        close_fd,
        query,
        get_stream,
        release_stream,
        get_max,
        set_max,
    };

    fn source(chn: u32) -> VencSource {
        VencSource::with_calls(STUBS, chn, info(StreamId::REAR_MAIN, 1920, 1080, 30))
    }

    /// A descriptor that polls readable for as long as both ends live.
    fn readable() -> (PipeReader, PipeWriter) {
        let (r, mut w) = std::io::pipe().unwrap();
        w.write_all(b"x").unwrap();
        (r, w)
    }

    /// A descriptor that polls hung up: what a destroyed channel's descriptor does.
    fn hung_up() -> PipeReader {
        std::io::pipe().unwrap().0
    }

    fn frame(pts: u64, fill: u8, len: usize) -> (u64, Vec<u8>) {
        (pts, vec![fill; len])
    }

    /// A frame whose bytes differ from place to place and from `seed` to `seed`.
    fn ramp(pts: u64, seed: u8, len: usize) -> (u64, Vec<u8>) {
        let data = (0..len)
            .map(|i| (i as u8).wrapping_mul(29).wrapping_add(seed) ^ (i >> 7) as u8)
            .collect();
        (pts, data)
    }

    /// A source on the stand-in channel `chn` whose frames lie in `ram`, reading as `read`
    /// says through the model's `MI_SYS` calls.
    fn ring_source(chn: u32, ram: Ram, read: RingRead) -> VencSource {
        chan(chn, |c| c.ram = Some(ram));
        source(chn).with_read(read, Some(model::CALLS))
    }

    /// The `MI_SYS` calls of one access unit: what came before its release.
    fn until_release(calls: &[Call]) -> &[Call] {
        let end = calls.iter().position(|c| *c == Call::Mark);
        &calls[..end.expect("a release")]
    }

    /// Access units moved by the copy engine: whole, also those that wrap round the ring's
    /// end, and in the stage's memory. What the engine refuses, or copies short, is copied by
    /// the processor, so nothing else ever comes out; after three in a row it is not asked.
    #[test]
    fn a_staged_source_hands_out_the_encoders_bytes_or_copies_them_itself() {
        use crate::stage::fake;
        use std::sync::atomic::Ordering::Relaxed;
        const CHN: u32 = 977;
        const RING: usize = 32 * 4096;
        let ram = Ram::new(64 * 4096);
        let script: Arc<fake::Script> = Arc::default();
        let to_process = (ram.direct(0) as usize as u64).wrapping_sub(ram.phys(0));
        script.media.store(to_process, Relaxed);
        let stage = fake::stage(8, script.clone());
        let pipe = readable();
        let frames: Vec<(u64, Vec<u8>)> = (0..12u8)
            .map(|n| ramp(1000 + 33_333 * u64::from(n), n.wrapping_mul(37), 50_001))
            .collect();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = frames.clone().into();
            c.at = 100;
            c.ring_len = RING;
        });
        let mut src = ring_source(CHN, ram, RingRead::Direct).staged(Some(stage.clone()));
        let mut wrapped = 0;
        for (n, (pts, bytes)) in frames.iter().enumerate() {
            script.refuse.store(n == 4, Relaxed);
            script.short.store(n >= 7, Relaxed);
            wrapped += u32::from(chan(CHN, |c| c.pieces().len()) == 2);
            let au = src.next_au().unwrap().expect("the frame");
            assert_eq!(au.pts_us, *pts);
            assert!(au.data.bytes() == *bytes, "frame {n}");
        }
        assert!(wrapped >= 2, "{wrapped}");
        let s = stage.json();
        // Frames 0 to 3, 5 and 6; 4 was refused, 7 to 9 came short, 10 and 11 not tried.
        assert_eq!((&s["frames"], &s["bad"]), (&6.into(), &4.into()), "{s}");
        assert_eq!(s["active"], false);
    }

    /// The cached read through a source: every access unit comes out as the encoder wrote
    /// it, although the cached view of the ring is stale until its lines are dropped; the
    /// lines of each pack are dropped before the copy and again after it, before the
    /// release, and only lines that lie wholly inside the pack. At no release is a line
    /// still loaded through the mapping. A frame that wraps comes as two packs and each is
    /// read by the same rules. The second lap over the ring reads the new bytes, and the
    /// window is the ring's by then.
    #[test]
    fn a_cached_source_reads_every_pack_between_two_invalidates_before_its_release() {
        const CHN: u32 = 911;
        const RING: usize = 32 * 4096;
        let ram = Ram::new(64 * 4096);
        let pipe = readable();
        let frames: Vec<(u64, Vec<u8>)> = (0..7u8)
            .map(|n| ramp(1000 + 33_333 * u64::from(n), n.wrapping_mul(37), 50_000))
            .collect();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = frames.clone().into();
            c.at = 100;
            c.ring_len = RING;
        });
        let mut src = ring_source(CHN, ram, RingRead::Cached);
        // How the source reads is known before its first read (the feed publishes it when
        // it starts).
        let ring = src.ring().unwrap();
        assert_eq!((ring.read, ring.cached), (RingRead::Cached, true));
        assert_eq!((ring.capacity_bytes, ring.copied_bytes), (1_036_800, 0));
        let mut cached = 0u64;
        let mut wrapped = 0;
        for (n, (pts, bytes)) in frames.iter().enumerate() {
            let pieces = chan(CHN, |c| c.pieces());
            let au = src.next_au().unwrap().expect("the frame");
            assert_eq!(au.pts_us, *pts);
            assert!(
                au.data.bytes() == *bytes,
                "frame {n} is not what the encoder wrote"
            );
            let calls = ram.calls();
            let before = until_release(&calls);
            assert_eq!(calls.len(), before.len() + 1, "nothing after the release");
            // Per pack: its whole lines dropped, the copy, the lines dropped again. A
            // mapping only before.
            let steps: Vec<Call> = before
                .iter()
                .copied()
                .filter(|c| !matches!(c, Call::Mmap(_, _, true) | Call::Munmap(..)))
                .collect();
            let mut want = Vec::new();
            for &(at, len) in &pieces {
                let cut = split(ram.phys(at), len).expect("a pack large enough");
                assert!(at + cut.head + cut.lines <= at + len);
                let lines = at + cut.head;
                want.extend([
                    Call::Flush(lines, cut.lines, true),
                    Call::Read(lines, cut.cached),
                    Call::Flush(lines, cut.lines, true),
                ]);
                cached += cut.cached as u64;
            }
            assert_eq!(steps, want, "frame {n}");
            wrapped += usize::from(pieces.len() == 2);
        }
        assert_eq!(wrapped, 2, "the frames went round the ring twice");
        assert_eq!(
            ram.kept(),
            0,
            "a line was still cached when its pack was released"
        );
        let ring = src.ring().unwrap();
        assert_eq!((ring.read, ring.cached), (RingRead::Cached, true));
        assert_eq!(ring.copied_bytes, 7 * 50_000);
        assert_eq!(
            (ring.cached_bytes, ring.fallbacks, ring.mismatches),
            (cached, 0, 0)
        );
        assert!(ring.inv_ns > 0 && ring.inv_max_ns > 0 && ring.inv_max_ns <= ring.inv_ns);
        assert_eq!(ring.verify_ns, 0);
        // One window, over the ring's pages, and no mapping in the second lap.
        assert_eq!(ram.live(), [(0, RING)]);
        assert_eq!(ring.mapped_bytes, RING as u64);
        assert_eq!(
            ring.maps, 3,
            "one mapping per frame until the ring was known"
        );
        drop(src);
        assert!(ram.live().is_empty(), "a dropped source leaves no mapping");
    }

    /// The windows go with the descriptor: after a failed `MI_VENC_GetStream`, a failed
    /// release and a channel that was destroyed (a restart) nothing is mapped, and the
    /// next pack maps again.
    #[test]
    fn a_source_that_gives_its_descriptor_up_unmaps_and_maps_again() {
        const CHN: u32 = 912;
        let ram = Ram::new(64 * 4096);
        let pipe = readable();
        let frames: Vec<(u64, Vec<u8>)> = (0..5u8)
            .map(|n| ramp(1000 + 33_333 * u64::from(n), n, 20_000))
            .collect();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = frames.clone().into();
        });
        let mut src = ring_source(CHN, ram, RingRead::Cached);
        let next = |src: &mut VencSource, n: usize| {
            let au = src.next_au().unwrap().expect("the frame");
            assert!(au.data.bytes() == frames[n].1, "frame {n}");
        };
        next(&mut src, 0);
        assert_eq!(ram.live().len(), 1);
        assert_eq!(src.ring().unwrap().mapped_bytes, 5 * 4096);

        // GetStream fails: the descriptor is given up, and the window with it.
        chan(CHN, |c| c.get_codes = [-1].into());
        assert!(src.next_au().is_err());
        assert!(ram.live().is_empty());
        assert_eq!(src.ring().unwrap().mapped_bytes, 0);
        next(&mut src, 1);
        assert_eq!(ram.live().len(), 1);

        // The release fails: the access unit is delivered (it was read between its two
        // invalidates), and the window is gone when the read returns.
        chan(CHN, |c| c.release_codes = [-1].into());
        next(&mut src, 2);
        assert!(ram.live().is_empty());
        // The ring hands that frame out again: left out, the one behind it is delivered.
        next(&mut src, 3);
        assert_eq!(src.ring().unwrap().duplicates, 1);
        assert_eq!(ram.live().len(), 1);

        // A restart: the descriptor hangs up, the new channel's frame comes through a new
        // window.
        let gone = hung_up();
        src.fd = Some(gone.as_raw_fd());
        assert!(src.read(50).unwrap().is_none());
        assert!(
            ram.live().is_empty(),
            "the destroyed channel's ring is unmapped"
        );
        next(&mut src, 4);
        assert_eq!(ram.live().len(), 1);
        let ring = src.ring().unwrap();
        assert_eq!((ring.fallbacks, ring.reopens), (0, 3));
        assert!(ring.cached);
        // Every mapping that was made was unmapped again, but the one that lives.
        let calls = ram.calls();
        let maps = calls.iter().filter(|c| matches!(c, Call::Mmap(..))).count();
        let unmaps = calls
            .iter()
            .filter(|c| matches!(c, Call::Munmap(..)))
            .count();
        assert_eq!(maps, unmaps + 1);
        assert_eq!(maps as u32, ring.maps);
    }

    /// A source that reads the direct way makes no `MI_SYS` call, whatever its packs' size:
    /// the source `new` makes (stills, bench tools), one told `direct`, and one told
    /// `cached` whose library has not the three functions.
    #[test]
    fn a_direct_source_makes_no_mi_sys_call() {
        const CHN: u32 = 913;
        let ram = Ram::new(64 * 4096);
        ram.invert();
        let pipe = readable();
        let frames = [
            ramp(1000, 1, 40_000),
            ramp(34_333, 2, 40_000),
            ramp(67_666, 3, 40_000),
        ];
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = frames.clone().into();
            c.ram = Some(ram);
        });
        let mut src = source(CHN);
        assert_eq!(
            src.next_au().unwrap().expect("the frame").data.bytes(),
            frames[0].1
        );
        let ring = src.ring().unwrap();
        assert_eq!(
            (ring.read, ring.cached, ring.cached_bytes),
            (RingRead::Direct, false, 0)
        );
        drop(src);
        let mut src = source(CHN).with_read(RingRead::Direct, Some(model::CALLS));
        assert_eq!(
            src.next_au().unwrap().expect("the frame").data.bytes(),
            frames[1].1
        );
        assert_eq!(src.ring().unwrap().read, RingRead::Direct);
        drop(src);
        let mut src = source(CHN).with_read(RingRead::Cached, None);
        assert_eq!(
            src.next_au().unwrap().expect("the frame").data.bytes(),
            frames[2].1
        );
        let ring = src.ring().unwrap();
        assert_eq!(
            (ring.read, ring.cached, ring.fallbacks),
            (RingRead::Cached, false, 0)
        );
        assert_eq!(ring.copied_bytes, 40_000);
        drop(src);
        assert_eq!(ram.calls(), [Call::Mark; 3], "only the three releases");
    }

    /// A camera where the mapping is refused: every pack is copied the direct way and
    /// counted, and after eight the source stops asking. No access unit is lost or wrong.
    #[test]
    fn a_source_whose_mapping_fails_falls_back_and_then_gives_up() {
        const CHN: u32 = 914;
        let ram = Ram::new(64 * 4096);
        ram.invert();
        ram.fail_mmap(1000);
        let pipe = readable();
        let frames: Vec<(u64, Vec<u8>)> = (0..12u8)
            .map(|n| ramp(1000 + 33_333 * u64::from(n), n, 12_000))
            .collect();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = frames.clone().into();
        });
        let mut src = ring_source(CHN, ram, RingRead::Cached);
        for (n, (_, bytes)) in frames.iter().enumerate() {
            let au = src.next_au().unwrap().expect("the frame");
            assert!(au.data.bytes() == *bytes, "frame {n}");
            let ring = src.ring().unwrap();
            let failed = (n as u32 + 1).min(GIVE_UP);
            assert_eq!(ring.fallbacks, failed, "frame {n}");
            assert_eq!(ring.cached, failed < GIVE_UP, "frame {n}");
        }
        let ring = src.ring().unwrap();
        assert_eq!((ring.cached_bytes, ring.maps, ring.mapped_bytes), (0, 0, 0));
        assert_eq!(
            ring.read,
            RingRead::Cached,
            "what was asked for stays in status"
        );
        let tried = ram
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::Mmap(..)))
            .count();
        assert_eq!(tried as u32, GIVE_UP, "no call after the source gave up");
    }

    /// `verify` through a source: a cached view that shows other bytes than the ring holds
    /// is counted for every access unit, and the access units are the ring's all the same.
    #[test]
    fn a_verifying_source_counts_what_differs_and_delivers_the_ring_s_bytes() {
        const CHN: u32 = 915;
        let ram = Ram::new(64 * 4096);
        let pipe = readable();
        let frames = [
            ramp(1000, 4, 30_000),
            ramp(34_333, 5, 30_000),
            ramp(67_666, 6, 30_000),
        ];
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = frames.clone().into();
            c.at = 4096 + 17;
        });
        let mut src = ring_source(CHN, ram, RingRead::Verify);
        assert_eq!(
            src.next_au().unwrap().expect("the frame").data.bytes(),
            frames[0].1
        );
        let ring = src.ring().unwrap();
        assert_eq!(
            (ring.read, ring.cached, ring.mismatches),
            (RingRead::Verify, true, 0)
        );
        assert!(ring.cached_bytes > 0 && ring.verify_ns > 0);
        ram.invert();
        assert_eq!(
            src.next_au().unwrap().expect("the frame").data.bytes(),
            frames[1].1
        );
        assert_eq!(
            src.next_au().unwrap().expect("the frame").data.bytes(),
            frames[2].1
        );
        let ring = src.ring().unwrap();
        assert_eq!((ring.mismatches, ring.fallbacks), (2, 0));
        assert!(ring.cached, "a mismatch is reported, not acted on");
    }

    /// A feed raises the driver's limit of three frames once per channel, and only after a
    /// frame has come (the ring is made with the driver's own number). A still leaves it.
    #[test]
    fn a_feed_lets_the_encoder_hold_more_frames_after_the_first() {
        const CHN: u32 = 979;
        let pipe = readable();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = (0..5).map(|n| frame(1000 + n, 1, 40)).collect();
        });
        let mut src = source(CHN);
        src.read(100).unwrap().expect("a still");
        assert!(chan(CHN, |c| c.max.is_empty()));
        src.next_au().unwrap().unwrap();
        src.next_au().unwrap().unwrap();
        assert_eq!(chan(CHN, |c| c.max.clone()), [(FRAMES_HELD, 2)]);
        // A restart's channel starts with the driver's limit again.
        src.lose();
        src.next_au().unwrap().unwrap();
        assert_eq!(
            chan(CHN, |c| c.max.clone()),
            [(FRAMES_HELD, 2), (FRAMES_HELD, 4)]
        );
    }

    /// A failed `MI_VENC_GetStream` stays an error for every reader (a still ends its wait
    /// on it, a feed counts it and waits), and the descriptor is asked for again: the next
    /// read gets the frame.
    #[test]
    fn a_get_stream_error_is_returned_and_the_descriptor_reopened() {
        const CHN: u32 = 901;
        let pipe = readable();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = [frame(1000, 1, 40), frame(34_333, 2, 50)].into();
            c.get_codes = [0xa002_2008_u32 as i32].into();
        });
        let mut src = source(CHN);
        let e = src.read(100).unwrap_err();
        assert_eq!(e.to_string(), "MI_VENC_GetStream failed: 0xa0022008");
        let ring = src.ring().unwrap();
        assert_eq!((ring.get_errors, ring.reopens), (1, 0));
        assert_eq!(chan(CHN, |c| (c.get_fd, c.close_fd)), (1, 1));
        // The next read asks for the descriptor again and gets the frame.
        let au = src.read(100).unwrap().expect("the frame");
        assert_eq!((au.pts_us, au.data.len()), (1000, 40));
        assert_eq!(src.ring().unwrap().reopens, 1);
        assert_eq!(chan(CHN, |c| c.get_fd), 2);
        // The feed's read does not hide it either: the feed loop is where it is counted
        // and waited for.
        chan(CHN, |c| c.get_codes = [-1].into());
        assert!(src.next_au().is_err());
        let au = src.next_au().unwrap().expect("the next frame");
        assert_eq!(au.pts_us, 34_333);
        let ring = src.ring().unwrap();
        assert_eq!(
            (ring.get_errors, ring.reopens, ring.release_errors),
            (2, 2, 0)
        );
    }

    /// A failed `MI_VENC_ReleaseStream`: the feed still gets the access unit, which was
    /// copied before, and when the ring then hands the same one out again it is left out.
    /// The other readers get the error, as before.
    #[test]
    fn a_release_error_keeps_the_access_unit_and_leaves_its_repeat_out() {
        const CHN: u32 = 902;
        let pipe = readable();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = [frame(1000, 7, 64), frame(34_333, 8, 32)].into();
            c.release_codes = [-1].into();
        });
        let mut src = source(CHN);
        let au = src.next_au().unwrap().expect("the copied access unit");
        assert_eq!((au.pts_us, au.data.bytes()), (1000, &[7u8; 64][..]));
        let ring = src.ring().unwrap();
        assert_eq!((ring.release_errors, ring.duplicates), (1, 0));
        assert_eq!(chan(CHN, |c| c.close_fd), 1, "reopened after the error");
        // The ring still holds that frame: it comes again, is left out, and the one after
        // it is delivered.
        let au = src.next_au().unwrap().expect("the next frame");
        assert_eq!((au.pts_us, au.data.len()), (34_333, 32));
        let ring = src.ring().unwrap();
        assert_eq!(
            (ring.release_errors, ring.duplicates, ring.reopens),
            (1, 1, 1)
        );
        assert_eq!(chan(CHN, |c| (c.get_stream, c.release)), (3, 3));

        // `read` (stills, bench captures): an error.
        chan(CHN, |c| {
            c.frames = [frame(70_000, 9, 16)].into();
            c.release_codes = [-1].into();
        });
        let e = src.read(100).unwrap_err();
        assert_eq!(e.to_string(), "MI_VENC_ReleaseStream failed: 0xffffffff");
    }

    /// A ring that keeps the access unit it handed out (every `MI_VENC_ReleaseStream` fails):
    /// the feed's read does not spin on the repeats. It gets the access unit once, waits
    /// after each of the first repeats, and from the next one on returns an error, so the
    /// feed loop counts it, tells the engine and waits before it calls again.
    #[test]
    fn a_ring_that_keeps_its_access_unit_does_not_spin() {
        const CHN: u32 = 906;
        let pipe = readable();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = [frame(1000, 7, 64), frame(34_333, 8, 32)].into();
            // Far more failures than the test's reads can use up: the release never works.
            c.release_codes = vec![-1; 100_000].into();
        });
        let mut src = source(CHN);
        let au = src.next_au().unwrap().expect("the copied access unit");
        assert_eq!((au.pts_us, au.data.len()), (1000, 64));
        assert_eq!(chan(CHN, |c| c.get_stream), 1);

        // The same one comes again and again: an error, after a wait for each repeat that
        // was read again at once.
        let t = Instant::now();
        let e = src
            .next_au()
            .expect_err("an error, not the next frame and not a spin");
        assert!(
            t.elapsed() >= Duration::from_millis(u64::from(REPEATS_WAITED) * REOPEN_MS),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(
            e.to_string(),
            format!(
                "VENC channel 906: the access unit before came again, {} times in a row \
                 (MI_VENC_ReleaseStream failed: 0xffffffff)",
                REPEATS_WAITED + 1
            )
        );
        assert!(e.to_string().len() <= crate::pipeline::FEED_ERROR_CHARS);
        let ring = src.ring().unwrap();
        assert_eq!(ring.duplicates, REPEATS_WAITED + 1);
        assert_eq!(ring.release_errors, REPEATS_WAITED + 2);
        assert_eq!(chan(CHN, |c| c.get_stream), REPEATS_WAITED + 2);

        // The feed loop: it waits RETRY_MS after an error and calls again. While the ring
        // stays as it is, every call is one read and one error.
        let t0 = Instant::now();
        let mut calls = 0u32;
        while t0.elapsed() < Duration::from_millis(300) {
            assert!(src.next_au().is_err());
            calls += 1;
            std::thread::sleep(Duration::from_millis(crate::runner::RETRY_MS));
        }
        let most = 300 / crate::runner::RETRY_MS as u32 + 1;
        assert!((2..=most).contains(&calls), "{calls} calls");
        assert_eq!(chan(CHN, |c| c.get_stream), REPEATS_WAITED + 2 + calls);
        let ring = src.ring().unwrap();
        assert_eq!(ring.duplicates, REPEATS_WAITED + 1 + calls);
        assert_eq!(
            ring.get_errors, 0,
            "the reads worked: only the release fails"
        );

        // The ring works again (a restart made a new channel): the next frame comes, and
        // the count of repeats starts again.
        chan(CHN, |c| {
            c.release_codes.clear();
            c.frames = [frame(900_000, 9, 48), frame(933_333, 9, 16)].into();
        });
        let au = src.next_au().unwrap().expect("the new channel's frame");
        assert_eq!((au.pts_us, au.data.len()), (900_000, 48));
        assert_eq!(src.repeats, 0);
        assert!(src.lost.is_none());
        assert_eq!(src.next_au().unwrap().expect("the next").pts_us, 933_333);
    }

    /// One repeat (a release that failed once) is left out after a short wait, and the frame
    /// behind it comes without an error.
    #[test]
    fn a_single_repeat_is_waited_for_and_is_no_error() {
        const CHN: u32 = 907;
        let pipe = readable();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = [frame(1000, 7, 64), frame(34_333, 8, 32)].into();
            c.release_codes = [-1].into();
        });
        let mut src = source(CHN);
        assert_eq!(src.next_au().unwrap().expect("the first").pts_us, 1000);
        let t = Instant::now();
        let au = src.next_au().unwrap().expect("the frame behind the repeat");
        assert_eq!(au.pts_us, 34_333);
        assert!(
            t.elapsed() >= Duration::from_millis(REOPEN_MS),
            "{:?}",
            t.elapsed()
        );
        let ring = src.ring().unwrap();
        assert_eq!((ring.release_errors, ring.duplicates), (1, 1));
        assert_eq!(src.repeats, 0);
    }

    /// A channel whose descriptor stays readable with nothing to take does not make its
    /// reader spin: past the first wake-ups every read waits.
    #[test]
    fn wake_ups_without_a_frame_do_not_spin() {
        const CHN: u32 = 903;
        let pipe = readable();
        chan(CHN, |c| c.fd = Some(pipe.0.as_raw_fd()));
        let mut src = source(CHN);
        let t0 = Instant::now();
        let mut reads = 0u32;
        while t0.elapsed() < Duration::from_millis(300) {
            assert!(src.read(200).unwrap().is_none());
            reads += 1;
        }
        // 300 ms: the free ones, then one every 5 ms at most (a read that began inside
        // the window may end after it).
        let most = EMPTY_FREE + 300 / EMPTY_WAKE_MS as u32 + 1;
        assert!((EMPTY_FREE + 1..=most).contains(&reads), "{reads} reads");
        assert_eq!(chan(CHN, |c| c.query), reads);
        assert_eq!(src.ring().unwrap().empty_wakes, reads);
        // The descriptor is kept: nothing was lost.
        assert_eq!(chan(CHN, |c| (c.get_fd, c.close_fd)), (1, 0));
        // A frame ends the run of empty wake-ups.
        chan(CHN, |c| c.frames = [frame(5000, 1, 8)].into());
        assert_eq!(src.read(200).unwrap().expect("the frame").pts_us, 5000);
        assert_eq!(src.empty, 0);
        // Without a time to wait (the still encoder's drain) nothing waits.
        let t = Instant::now();
        for _ in 0..20 {
            assert!(src.read(0).unwrap().is_none());
        }
        assert!(t.elapsed() < Duration::from_millis(20 * EMPTY_WAKE_MS));
    }

    /// With a batch the ring is emptied without a wait, then left alone for that long, and
    /// what came meanwhile is handed out together. Without one, or once it is taken back, an
    /// access unit is handed out as it comes.
    #[test]
    fn a_batched_source_empties_the_ring_and_then_leaves_it_alone() {
        use std::io::Read as _;
        const CHN: u32 = 978;
        const BATCH: Duration = Duration::from_millis(200);
        let (mut r, mut w) = readable();
        chan(CHN, |c| {
            c.fd = Some(r.as_raw_fd());
            c.frames = (1..=3).map(|n| frame(n, n as u8, 8)).collect();
        });
        let mut src = source(CHN);
        let next = |src: &mut VencSource| src.next_au().unwrap().expect("a frame").pts_us;
        src.batch(BATCH);
        let t = Instant::now();
        assert_eq!([next(&mut src), next(&mut src), next(&mut src)], [1, 2, 3]);
        assert!(t.elapsed() < BATCH, "{:?}", t.elapsed());
        // The ring is empty. Two frames come 10 ms later: both are there after the batch.
        r.read_exact(&mut [0]).unwrap();
        let mut w2 = w.try_clone().unwrap();
        let encoder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            chan(CHN, |c| c.frames = [frame(4, 4, 8), frame(5, 5, 8)].into());
            w2.write_all(b"x").unwrap();
        });
        let t = Instant::now();
        assert_eq!(next(&mut src), 4);
        assert!(t.elapsed() >= BATCH, "{:?}", t.elapsed());
        encoder.join().unwrap();
        let t = Instant::now();
        assert_eq!(next(&mut src), 5);
        assert!(t.elapsed() < BATCH, "{:?}", t.elapsed());
        // Somebody watches: the next one is not left lying.
        src.batch(Duration::ZERO);
        r.read_exact(&mut [0]).unwrap();
        let late = Duration::from_millis(10);
        let encoder = std::thread::spawn(move || {
            std::thread::sleep(late);
            chan(CHN, |c| c.frames = [frame(6, 6, 8)].into());
            w.write_all(b"x").unwrap();
            w
        });
        let t = Instant::now();
        assert_eq!(next(&mut src), 6);
        assert!(t.elapsed() < BATCH, "{:?}", t.elapsed());
        drop(encoder.join());
        assert_eq!(src.ring().unwrap().empty_wakes, 0);
    }

    /// A destroyed channel (the descriptor hangs up, or `Query` fails): the descriptor is
    /// asked for again every 20 ms in the first second, then at the caller's pace.
    #[test]
    fn a_destroyed_channel_is_asked_for_again_but_not_at_once() {
        const CHN: u32 = 904;
        let gone = hung_up();
        chan(CHN, |c| c.fd = Some(gone.as_raw_fd()));
        let mut src = source(CHN);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(300) {
            assert!(src.read(500).unwrap().is_none());
        }
        let (opened, closed) = chan(CHN, |c| (c.get_fd, c.close_fd));
        let most = 300 / REOPEN_MS as u32 + 1;
        assert!((2..=most).contains(&opened), "{opened} GetFd calls");
        assert_eq!(opened, closed);
        // A descriptor that polls readable while Query fails: the same path.
        let pipe = readable();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.query_fails = true;
        });
        let t = Instant::now();
        assert!(src.read(500).unwrap().is_none());
        assert!(t.elapsed() >= Duration::from_millis(REOPEN_MS));
        assert!(chan(CHN, |c| c.query) >= 1);
        // Past the first second the loss is no longer fresh: the caller's time.
        std::thread::sleep((t0 + REOPEN_FAST + Duration::from_millis(50)) - Instant::now());
        let t = Instant::now();
        assert!(src.read(150).unwrap().is_none());
        assert!(
            t.elapsed() >= Duration::from_millis(150),
            "{:?}",
            t.elapsed()
        );
    }

    /// Two restarts with no frame between them: the channel came back from the first
    /// without a picture, and more than a second later it is restarted again. The second
    /// loss is a loss of its own: the new channel's descriptor is found within the 20 ms
    /// steps, as after the first. (The time of the first loss used to be kept until a frame
    /// came, and the second restart was looked for every 500 ms.)
    #[test]
    fn a_second_restart_without_a_frame_in_between_is_read_again_within_the_fast_steps() {
        const CHN: u32 = 908;
        let first = readable();
        chan(CHN, |c| {
            c.fd = Some(first.0.as_raw_fd());
            c.frames = [frame(1000, 1, 24)].into();
        });
        let mut src = source(CHN);
        assert_eq!(src.next_au().unwrap().expect("a frame").pts_us, 1000);
        // The first restart: the descriptor hangs up. The new channel is there, but silent:
        // its descriptor is held and every poll on it times out.
        let gone = hung_up();
        let (quiet, quiet_end) = std::io::pipe().unwrap();
        src.fd = Some(gone.as_raw_fd());
        chan(CHN, |c| c.fd = Some(quiet.as_raw_fd()));
        let t0 = Instant::now();
        while t0.elapsed() < REOPEN_FAST + Duration::from_millis(100) {
            assert!(src.read(50).unwrap().is_none());
        }
        assert!(src.fd.is_some(), "the silent channel's descriptor is held");
        assert!(src.lost.is_some(), "no frame came since the first loss");
        assert_eq!(src.ring().unwrap().reopens, 1);
        // The second restart: that descriptor hangs up too, and there is none to get until
        // the channel is created again, 200 ms later.
        chan(CHN, |c| c.fd = None);
        drop(quiet_end);
        let new = readable();
        let new_fd = new.0.as_raw_fd();
        let back = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            chan(CHN, |c| {
                c.fd = Some(new_fd);
                c.frames = [frame(900_000, 2, 48)].into();
            });
        });
        let t = Instant::now();
        let au = src.next_au().unwrap().expect("the new channel's frame");
        let took = t.elapsed();
        back.join().unwrap();
        assert_eq!((au.pts_us, au.data.len()), (900_000, 48));
        assert!(
            took >= Duration::from_millis(200) && took < Duration::from_millis(400),
            "{took:?}"
        );
        assert_eq!(src.ring().unwrap().reopens, 2);
        assert!(src.lost.is_none());
    }

    /// A restart: the channel goes and comes back 200 ms later. The feed's read finds the
    /// new channel's descriptor within the 20 ms steps, not after its 500 ms poll time.
    #[test]
    fn a_restarted_channel_is_read_again_within_the_fast_steps() {
        const CHN: u32 = 905;
        let old = readable();
        chan(CHN, |c| {
            c.fd = Some(old.0.as_raw_fd());
            c.frames = [frame(1000, 1, 24)].into();
        });
        let mut src = source(CHN);
        assert_eq!(src.next_au().unwrap().expect("a frame").pts_us, 1000);
        // The restart destroys the channel: its descriptor hangs up, and there is none to
        // get until the channel is created again.
        let gone = hung_up();
        chan(CHN, |c| c.fd = None);
        src.fd = Some(gone.as_raw_fd());
        let new = readable();
        let new_fd = new.0.as_raw_fd();
        let back = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            chan(CHN, |c| {
                c.fd = Some(new_fd);
                c.frames = [frame(900_000, 2, 48)].into();
            });
        });
        let t = Instant::now();
        let au = src.next_au().unwrap().expect("the new channel's frame");
        let took = t.elapsed();
        back.join().unwrap();
        assert_eq!((au.pts_us, au.data.len()), (900_000, 48));
        assert!(
            took >= Duration::from_millis(200) && took < Duration::from_millis(400),
            "{took:?}"
        );
        let ring = src.ring().unwrap();
        assert_eq!((ring.reopens, ring.get_errors, ring.duplicates), (1, 0, 0));
        assert!(src.lost.is_none());
    }

    /// An access unit as the encoder writes it: on a key frame VPS, SPS and PPS, then one
    /// slice of `len` bytes, all behind start codes of four bytes.
    fn annexb(n: u8, key: bool, len: usize) -> Vec<u8> {
        let mut b = Vec::new();
        if key {
            for t in [32u8, 33, 34] {
                b.extend([0, 0, 0, 1, t << 1, 1, 0xaa, n | 1]);
            }
        }
        b.extend([0, 0, 0, 1, if key { 19 << 1 } else { 1 << 1 }, 1]);
        b.extend((0..len).map(|i| (i as u8).wrapping_mul(29).wrapping_add(n) | 1));
        b
    }

    /// The feed's read of real access units, cached and direct, round a ring where frames
    /// come in two packs, one cut inside its parameter sets: the samples are what the old
    /// conversion of the encoder's bytes gives, for both sample entries, and the first 64
    /// access units after every open are checked with a scan. The cache lines are handled as
    /// before: nothing is mapped or read behind the release, where the lengths are written.
    #[test]
    fn a_feed_s_samples_are_the_old_conversion_of_what_the_encoder_wrote() {
        use crate::h265::split_annex_b;
        use crate::mp4::write::{HevcEntry, hevc_sample};
        for (chn, read) in [(920u32, RingRead::Cached), (921, RingRead::Direct)] {
            const RING: usize = 32 * 4096;
            let ram = Ram::new(64 * 4096);
            let pipe = readable();
            let frames: Vec<(u64, Vec<u8>)> = (0..80u8)
                .map(|n| {
                    let au = annexb(n, n % 10 == 0, 9_000 + 531 * usize::from(n));
                    (1000 + 33_333 * u64::from(n), au)
                })
                .collect();
            chan(chn, |c| {
                c.fd = Some(pipe.0.as_raw_fd());
                c.frames = frames.clone().into();
                // The first frame wraps inside its SPS.
                c.at = RING - 13;
                c.ring_len = RING;
            });
            let mut src = ring_source(chn, ram, read);
            let mut wrapped = 0;
            for (n, (pts, bytes)) in frames.iter().enumerate() {
                if n == 70 {
                    // The descriptor is lost and opened again.
                    chan(chn, |c| c.get_codes = [-1].into());
                    assert!(src.next_au().is_err());
                }
                wrapped += usize::from(chan(chn, |c| c.pieces()).len() == 2);
                let au = src.next_au().unwrap().expect("the frame");
                assert_eq!((au.pts_us, au.key), (*pts, n % 10 == 0));
                assert_eq!(au.data.len(), bytes.len(), "what the queues count");
                let nals = split_annex_b(bytes);
                for entry in [HevcEntry::Hvc1, HevcEntry::Hev1] {
                    assert!(
                        *au.data.sample(entry) == hevc_sample(&nals, entry)[..],
                        "{n}"
                    );
                }
                if read == RingRead::Cached {
                    let calls = ram.calls();
                    assert_eq!(calls.len(), until_release(&calls).len() + 1);
                }
            }
            assert!(wrapped > 10, "{wrapped}");
            assert_eq!(ram.kept(), 0);
            let ring = src.ring().unwrap();
            let l = ring.layout;
            assert_eq!((l.fallbacks, l.mismatches, l.rebuilt), (0, 0, 0));
            assert_eq!((l.checked, l.trusted), (64 + 10, 6));
            assert_eq!(
                ring.copied_bytes,
                frames.iter().map(|f| f.1.len() as u64).sum::<u64>()
            );
            assert!(ring.scan_ns > 0);
        }
    }

    /// The other readers get the encoder's own bytes: a JPEG or a `.h265` file has no length
    /// written into it, also with `--venc-layout` (`hw-test`), which only counts.
    #[test]
    fn a_raw_read_keeps_the_encoder_s_bytes_and_verify_only_counts() {
        const CHN: u32 = 922;
        let ram = Ram::new(64 * 4096);
        let pipe = readable();
        let (key, p) = (annexb(1, true, 9000), annexb(2, false, 7000));
        let jpeg = vec![0xff, 0xd8, 0, 0, 0, 1, 0x26, 1, 0xff, 0xd9];
        let all = [key.clone(), p.clone(), jpeg.clone()];
        let queue = || all.iter().cloned().map(|b| (1000, b)).collect();
        chan(CHN, |c| {
            c.fd = Some(pipe.0.as_raw_fd());
            c.frames = queue();
            c.at = 100;
            c.ring_len = 12_000;
        });
        let mut src = ring_source(CHN, ram, RingRead::Direct);
        for b in &all {
            assert_eq!(src.read(100).unwrap().expect("the frame").data, *b);
        }
        assert_eq!(src.ring().unwrap().layout, Default::default());
        drop(src);

        chan(CHN, |c| c.frames = queue());
        let mut src = ring_source(CHN, ram, RingRead::Direct).layout(LayoutMode::Verify);
        for b in &all {
            assert_eq!(src.read(100).unwrap().expect("the frame").data, *b);
        }
        let l = src.ring().unwrap().layout;
        assert_eq!((l.units, l.wrong, l.unproven), (3, 0, 1), "the JPEG");
        drop(src);

        // In a feed: compared, and the samples come from the scan.
        chan(CHN, |c| c.frames = [(1000, key), (2000, p)].into());
        let mut src = ring_source(CHN, ram, RingRead::Direct).layout(LayoutMode::Verify);
        assert!(src.next_au().unwrap().expect("the frame").key);
        assert!(!src.next_au().unwrap().expect("the frame").key);
        let l = src.ring().unwrap().layout;
        assert_eq!((l.units, l.wrong, l.unproven, l.trusted), (2, 0, 0, 0));
        assert_eq!(l.json()["mode"], "verify");
    }
}
