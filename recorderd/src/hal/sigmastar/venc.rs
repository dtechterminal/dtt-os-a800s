//! Reading encoded frames: `MI_VENC_GetFd` + `poll`, then `Query`, `GetStream`,
//! `ReleaseStream`. One [`VencSource`] per channel, each read from its own feeder thread.

use std::io;
use std::os::fd::RawFd;

use super::api::{Api, check};
use super::types::{VencPack, VencStat, VencStream};
use crate::hal::{AccessUnit, RingStat, StreamId, StreamInfo, VideoSource};

/// Poll interval of `next_au`. It never gives up on a silent channel: a rear camera without
/// signal is a D18 fault the engine reports and recovers from (it sees no frames for 2 s),
/// and frames must flow again through the same source when the signal returns.
const POLL_MS: i32 = 500;

/// H.265 NAL types that start a decodable picture (BLA, IDR, CRA: 16–21) or carry a VPS.
fn is_key_nal(t: u8) -> bool {
    (16..=21).contains(&t) || t == 32
}

/// Whether an Annex-B access unit contains a key NAL unit.
pub fn has_key(au: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            let t = (au[i + 3] >> 1) & 0x3f;
            if is_key_nal(t) {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// One H.265 VENC channel. The descriptor is opened lazily and reopened after a channel
/// restart, so the source outlives a faulted rear camera (D18).
pub struct VencSource {
    api: &'static Api,
    chn: u32,
    fd: Option<RawFd>,
    info: StreamInfo,
    packs: Vec<VencPack>,
    /// The ring as the last read found it, and this source's error counts. Only kept here:
    /// the feed thread counts them ([`VideoSource::ring`]), so the reads of the still
    /// encoder and the bench captures through [`VencSource::read`] never reach the ledger.
    ring: RingStat,
}

// SAFETY: the pack buffer only holds pointers between GetStream and ReleaseStream inside
// one `read` call; between calls they are stale values never dereferenced.
unsafe impl Send for VencSource {}

impl VencSource {
    /// A source for channel `chn` (which need not run yet).
    pub fn new(api: &'static Api, chn: u32, info: StreamInfo) -> Self {
        Self {
            api,
            chn,
            fd: None,
            packs: Vec::new(),
            ring: RingStat {
                capacity_bytes: super::pipeline::h265_buf_size(info.width, info.height),
                ..RingStat::default()
            },
            info,
        }
    }

    /// The channel.
    pub fn chn(&self) -> u32 {
        self.chn
    }

    fn fd(&mut self) -> Option<RawFd> {
        if self.fd.is_none() {
            // SAFETY: plain call; a pollable descriptor or a negative error.
            let fd = unsafe { (self.api.MI_VENC_GetFd)(self.chn) };
            self.fd = (fd >= 0).then_some(fd);
        }
        self.fd
    }

    fn close(&mut self) {
        if self.fd.take().is_some() {
            // SAFETY: closes the descriptor obtained from GetFd.
            unsafe { (self.api.MI_VENC_CloseFd)(self.chn) };
        }
    }

    /// Waits up to `ms` for a frame. `Ok(None)` on timeout.
    pub fn read(&mut self, ms: i32) -> io::Result<Option<AccessUnit>> {
        let Some(fd) = self.fd() else {
            std::thread::sleep(std::time::Duration::from_millis(ms as u64));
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
            return Ok(None);
        }
        let a = self.api;
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            // The channel was destroyed (restart): reopen next time.
            self.close();
            return Ok(None);
        }
        let mut st = VencStat::default();
        // SAFETY: getter with a valid out pointer.
        if unsafe { (a.MI_VENC_Query)(self.chn, &mut st) } != 0 {
            self.close();
            return Ok(None);
        }
        if st.cur_packs == 0 {
            return Ok(None);
        }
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
        let got = unsafe { (a.MI_VENC_GetStream)(self.chn, &mut s, 40) };
        if got != 0 {
            self.ring.get_errors = self.ring.get_errors.wrapping_add(1);
        }
        check("MI_VENC_GetStream", got)?;
        self.ring.seq = s.seq;
        let mut data = Vec::new();
        let mut pts = 0u64;
        for (i, p) in self.packs.iter().take(s.count as usize).enumerate() {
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
        // SAFETY: releases exactly the stream obtained above.
        let rel = unsafe { (a.MI_VENC_ReleaseStream)(self.chn, &mut s) };
        if rel != 0 {
            self.ring.release_errors = self.ring.release_errors.wrapping_add(1);
        }
        check("MI_VENC_ReleaseStream", rel)?;
        Ok(Some(AccessUnit {
            stream: self.info.stream,
            pts_us: pts,
            key: has_key(&data),
            data,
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

    fn next_au(&mut self) -> io::Result<Option<AccessUnit>> {
        loop {
            if let Some(au) = self.read(POLL_MS)? {
                return Ok(Some(au));
            }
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
    use super::has_key;

    #[test]
    fn key_detection() {
        // VPS (32) then IDR_W_RADL (19).
        assert!(has_key(&[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x26, 1]));
        // TRAIL_R (1) only.
        assert!(!has_key(&[0, 0, 0, 1, 0x02, 1, 0xaa]));
        // CRA (21).
        assert!(has_key(&[0, 0, 1, 0x2a, 1]));
    }
}
