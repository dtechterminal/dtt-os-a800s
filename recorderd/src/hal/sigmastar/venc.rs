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

use std::io;
use std::os::fd::RawFd;
use std::time::{Duration, Instant};

use super::api::{Api, check};
use super::types::{VencPack, VencStat, VencStream};
use crate::hal::{AccessUnit, RingStat, StreamId, StreamInfo, VideoSource};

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

/// H.265 NAL types that start a decodable picture (BLA, IDR, CRA: 16–21) or carry a VPS.
fn is_key_nal(t: u8) -> bool {
    (16..=21).contains(&t) || t == 32
}

/// Whether an Annex-B access unit contains a key NAL unit. The first slice decides: every slice
/// of a picture has the same type, and the parameter sets come before it, so the scan stops
/// there instead of reading the whole frame (29 of 30 frames have no key NAL unit).
pub fn has_key(au: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            let t = (au[i + 3] >> 1) & 0x3f;
            if is_key_nal(t) {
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
}

impl Calls {
    fn of(a: &Api) -> Self {
        Self {
            get_fd: a.MI_VENC_GetFd,
            close_fd: a.MI_VENC_CloseFd,
            query: a.MI_VENC_Query,
            get_stream: a.MI_VENC_GetStream,
            release_stream: a.MI_VENC_ReleaseStream,
        }
    }
}

/// One H.265 VENC channel. The descriptor is opened lazily and reopened after a channel
/// restart, so the source outlives a faulted rear camera (D18).
pub struct VencSource {
    calls: Calls,
    chn: u32,
    fd: Option<RawFd>,
    info: StreamInfo,
    packs: Vec<VencPack>,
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
}

// SAFETY: the pack buffer only holds pointers between GetStream and ReleaseStream inside
// one `take` call; between calls they are stale values never dereferenced.
unsafe impl Send for VencSource {}

impl VencSource {
    /// A source for channel `chn` (which need not run yet).
    pub fn new(api: &'static Api, chn: u32, info: StreamInfo) -> Self {
        Self::with_calls(Calls::of(api), chn, info)
    }

    fn with_calls(calls: Calls, chn: u32, info: StreamInfo) -> Self {
        Self {
            calls,
            chn,
            fd: None,
            packs: Vec::new(),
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
                if std::mem::replace(&mut self.opened, true) {
                    self.ring.reopens = self.ring.reopens.wrapping_add(1);
                }
            }
        }
        self.fd
    }

    fn close(&mut self) {
        self.held_since = None;
        if self.fd.take().is_some() {
            // SAFETY: closes the descriptor obtained from GetFd.
            unsafe { (self.calls.close_fd)(self.chn) };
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

    /// One wait of up to `ms` for a frame: the access unit and what its release returned.
    /// `Ok(None)`: no frame this time (the module docs list the cases and their waits).
    fn take(&mut self, ms: i32) -> io::Result<Option<(AccessUnit, io::Result<()>)>> {
        let Some(fd) = self.fd() else {
            std::thread::sleep(self.reopen_wait(ms));
            return Ok(None);
        };
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let n = unsafe { libc::poll(&mut pfd, 1, ms) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(e);
        }
        if n == 0 {
            self.empty = 0;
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
        let t0 = Instant::now();
        let mut data = Vec::with_capacity(total);
        let mut pts = 0u64;
        for (i, p) in packs.iter().enumerate() {
            if i == 0 {
                pts = p.pts;
            }
            if !p.data.is_null() && p.len > 0 {
                // SAFETY: the library maps `len` bytes at `data` until ReleaseStream.
                data.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(p.data, p.len as usize)
                });
            }
        }
        let t1 = Instant::now();
        // SAFETY: releases exactly the stream obtained above.
        let rel = unsafe { (c.release_stream)(self.chn, &mut s) };
        let released = check("MI_VENC_ReleaseStream", rel);
        if released.is_err() {
            self.ring.release_errors = self.ring.release_errors.wrapping_add(1);
            self.lose();
        } else {
            self.lost = None;
        }
        let t2 = Instant::now();
        let key = has_key(&data);
        let r = &mut self.ring;
        r.copied_bytes = r.copied_bytes.wrapping_add(data.len() as u64);
        r.copy_ns = r.copy_ns.wrapping_add((t1 - t0).as_nanos() as u64);
        r.scan_ns = r.scan_ns.wrapping_add(t2.elapsed().as_nanos() as u64);
        let au = AccessUnit {
            stream: self.info.stream,
            pts_us: pts,
            key,
            data,
        };
        Ok(Some((au, released)))
    }

    /// Waits up to `ms` for a frame; `Ok(None)` if none came. For the readers that are not a
    /// feed (the still encoder, `hw-test`, `ab-test`): a failed `MI_VENC_GetStream` or
    /// `MI_VENC_ReleaseStream` is an error, so a still ends its wait at once and a bench
    /// capture stops.
    pub fn read(&mut self, ms: i32) -> io::Result<Option<AccessUnit>> {
        match self.take(ms)? {
            Some((au, released)) => released.map(|()| Some(au)),
            None => Ok(None),
        }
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
            let Some((au, released)) = self.take(POLL_MS)? else {
                continue;
            };
            let id = (au.pts_us, au.data.len());
            if self.last != Some(id) {
                self.last = Some(id);
                self.repeats = 0;
                return Ok(Some(au));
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
        get_fd: u32,
        close_fd: u32,
        query: u32,
        get_stream: u32,
        release: u32,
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

    unsafe extern "C" fn query(chn: u32, st: *mut VencStat) -> i32 {
        chan(chn, |c| {
            c.query += 1;
            if c.query_fails {
                return -1;
            }
            // SAFETY: the source passes a valid VencStat.
            let st = unsafe { &mut *st };
            st.cur_packs = u32::from(!c.frames.is_empty());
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
            let Some((pts, data)) = c.frames.front_mut() else {
                return -1;
            };
            // SAFETY: the source passes a stream with room for the one pack Query reported.
            // The bytes stay in the ring (the map) until a release takes the frame off.
            unsafe {
                let s = &mut *s;
                let p = &mut *s.packs;
                p.data = data.as_mut_ptr();
                p.len = data.len() as u32;
                p.pts = *pts;
                s.count = 1;
                s.seq = seq;
            }
            0
        })
    }

    unsafe extern "C" fn release_stream(chn: u32, _s: *mut VencStream) -> i32 {
        chan(chn, |c| {
            c.release += 1;
            match c.release_codes.pop_front() {
                Some(code) if code != 0 => code,
                _ => {
                    c.frames.pop_front();
                    0
                }
            }
        })
    }

    const STUBS: Calls = Calls {
        get_fd,
        close_fd,
        query,
        get_stream,
        release_stream,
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
        assert_eq!((au.pts_us, au.data.as_slice()), (1000, &[7u8; 64][..]));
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
}
