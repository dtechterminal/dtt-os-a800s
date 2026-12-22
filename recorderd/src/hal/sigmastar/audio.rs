//! The microphone through MI_AI: 16 kHz mono 16-bit PCM, recorded as `sowt` (no AAC: the
//! stock encoder is fdk-aac, whose licence rules it out; README "Audio").
//!
//! The device attributes are cardv's own, read live with `mi-probe` (`MI_AI_GetPubAttr` on
//! device 0: 16000 Hz, 16 bit, I2S master, mono, 16 frames of 1024 samples, one channel).
//!
//! The frame structure `MI_AI_GetFrame` fills is not yet measured on the camera. It is read
//! from a buffer far larger than any candidate layout, and the layout is chosen by the one
//! field whose value is known in advance: the first channel's length, 2048 bytes (1024
//! samples × 2). Candidates are divinus's Infinity6 layout (16-channel arrays) and a 2-channel
//! variant; a frame that matches neither stops audio with a dump of its first bytes, and the
//! video records on. cardv's own frame reader takes the length at offset 84 (`ApkAudioTestGetFrame`,
//! `ldr r2, [r4, #84]`), the divinus layout, which is tried first.
//!
//! With `mic_idle` ([`crate::tune`]) the feed does not call this source while sound recording
//! is off ([`crate::runner`]). The device stays on: MI_AI calls on a disabled one crashed the
//! library. So up to [`BUF_DEPTH`] old frames wait when it is read again ([`Resume`]).

use std::ffi::c_void;
use std::io;

use super::api::{Api, check};
use super::types::{AiAttr, ChnPort, module};
use crate::hal::{AudioCodec, AudioConfig, AudioFrame, AudioSource, Clock};

/// Device and channel.
const DEV: u32 = 0;
const CHN: u32 = 0;
/// Samples per frame (cardv's value).
const SAMPLES: u32 = 1024;
/// Sample rate.
pub const RATE: u32 = 16_000;
/// Bytes the frame buffers hold (the largest candidate layout needs 284).
const FRAME_BUF: usize = 2048;
/// Frames MI_SYS keeps for `MI_AI_GetFrame` and in all (64 ms each: 256 ms of slack). Without
/// a user depth the device reads nothing (run18: `usrDepth 0`, `TotalReadFrmCnt 0`).
const USER_DEPTH: u32 = 4;
const BUF_DEPTH: u32 = 8;
/// The capture gain cardv sets (`MI_AI_SetVqeVolume(0, 0, 12)` right after `MI_AI_Enable`,
/// MI trace trace1). Without it the switch boot's microphone was about 25 dB quieter than in
/// runs where cardv had set it earlier in the boot (sw1: 1.2 LSB RMS in a quiet room; run31,
/// after cardv: -61 dB).
const GAIN: i32 = 12;

/// cardv's AI device attributes.
fn attr() -> AiAttr {
    AiAttr {
        rate: RATE,
        bit_width: 0,
        intf: 0,
        sound: 0,
        frames: 16,
        samples_per_frame: SAMPLES,
        codec_chns: 0,
        chns: 1,
        i2s: [0; 3],
    }
}

/// Where a frame's first data pointer, first length and timestamp sit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    addr: usize,
    len: usize,
    pts: usize,
}

/// divinus i6 (`void *addr[16]`, `u64 ts`, `u32 seq`, `u32 len[16]`), then a 2-channel form.
const LAYOUTS: [Layout; 2] = [
    Layout {
        addr: 8,
        len: 84,
        pts: 72,
    },
    Layout {
        addr: 8,
        len: 28,
        pts: 16,
    },
];

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes(b[o..o + 4].try_into().unwrap_or_default())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_ne_bytes(b[o..o + 8].try_into().unwrap_or_default())
}

/// The layout whose first length is the expected `bytes` and whose pointer is set.
fn pick_layout(frame: &[u8], bytes: u32) -> Option<Layout> {
    LAYOUTS
        .into_iter()
        .find(|l| u32_at(frame, l.len) == bytes && u32_at(frame, l.addr) != 0)
}

/// Capture started by this process: [`stop`] touches the device only then (MI_AI calls on a
/// device this process never enabled crashed libmi_ai on the camera: run15/run16).
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Starts capture on device 0, channel 0, in cardv's order (`audioInOpen`,
/// `MI_AudioEncoder::initAudioEncoder`; MI trace trace1): `MI_AI_InitDev(NULL)`, attributes,
/// enable, the gain, the channel's output depth, then the channel. cardv then also turns on
/// MI_AI's voice processing (`MI_AI_SetVqeAttr`, `MI_AI_EnableVqe`); recorderd does not: its
/// structure is only partly traced.
pub fn start(a: &Api) -> io::Result<()> {
    let at = attr();
    let out = ChnPort {
        module: module::AI,
        dev: DEV,
        chn: CHN,
        port: 0,
    };
    // SAFETY: valid structures; NULL is what cardv passes to MI_AI_InitDev; plain calls.
    unsafe {
        check("MI_AI_InitDev", (a.MI_AI_InitDev)(std::ptr::null()))?;
        let undo_dev = || {
            (a.MI_AI_DeInitDev)();
        };
        if let Err(e) = check("MI_AI_SetPubAttr", (a.MI_AI_SetPubAttr)(DEV, &at))
            .and_then(|()| check("MI_AI_Enable", (a.MI_AI_Enable)(DEV)))
        {
            undo_dev();
            return Err(e);
        }
        if let Err(e) = check("MI_AI_SetVqeVolume", (a.MI_AI_SetVqeVolume)(DEV, CHN, GAIN))
            .and_then(|()| {
                check(
                    "MI_SYS_SetChnOutputPortDepth",
                    (a.MI_SYS_SetChnOutputPortDepth)(&out, USER_DEPTH, BUF_DEPTH),
                )
            })
            .and_then(|()| check("MI_AI_EnableChn", (a.MI_AI_EnableChn)(DEV, CHN)))
        {
            (a.MI_AI_Disable)(DEV);
            undo_dev();
            return Err(e);
        }
    }
    STARTED.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

/// Stops capture.
pub fn stop(a: &Api) {
    if !STARTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    // SAFETY: plain calls on the device this process enabled.
    unsafe {
        (a.MI_AI_DisableChn)(DEV, CHN);
        (a.MI_AI_Disable)(DEV);
        (a.MI_AI_DeInitDev)();
    }
}

/// How long the microphone may take to deliver after a pause before `mic_idle` is given up.
const RESUME_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Reading again after a pause (`mic_idle`): what the device kept from the time nobody read
/// is taken and dropped, by its timestamp, so that no old sound lands beside new pictures and
/// no frame from after the pause is lost.
#[derive(Debug)]
struct Resume {
    /// When the pause ended, on the clock the timestamps are on.
    at_us: u64,
    since: std::time::Instant,
    /// Frames that may still be waiting from before.
    left: u32,
    dropped: u32,
    /// The missing sound was reported.
    said: bool,
}

impl Resume {
    fn new(at_us: u64) -> Self {
        Self {
            at_us,
            since: std::time::Instant::now(),
            left: BUF_DEPTH,
            dropped: 0,
            said: false,
        }
    }

    /// Whether the frame stamped `ts`, taken at `now` and `dur` µs long, is one that waited. A
    /// stamp that is not near now is no reason to keep one: a frame that is older than the 2 s
    /// this source trusts has it too.
    fn old(&mut self, ts: u64, now: u64, dur: u64) -> bool {
        if self.left == 0 || (ts.abs_diff(now) < 2_000_000 && ts + dur > self.at_us) {
            return false;
        }
        self.left -= 1;
        self.dropped += 1;
        true
    }
}

/// The two MI_AI calls a source makes, apart from [`Api`] so that the tests can stand in.
#[derive(Clone, Copy)]
struct Calls {
    get: unsafe extern "C" fn(u32, u32, *mut c_void, *mut c_void, i32) -> i32,
    release: unsafe extern "C" fn(u32, u32, *mut c_void, *mut c_void) -> i32,
}

/// PCM frames from MI_AI.
pub struct AiSource {
    calls: Calls,
    clock: std::sync::Arc<dyn Clock>,
    layout: Option<Layout>,
    stop: &'static std::sync::atomic::AtomicBool,
    /// Last `MI_AI_GetFrame` error logged (each new code is logged once).
    last_err: i32,
    /// The unknown frame layout was logged (once: the feed calls again after the error).
    layout_logged: bool,
    /// Since when this source waits for its first frame (logged when it comes: R9).
    waiting_since: Option<std::time::Instant>,
    /// Set by the end of a pause until the first new frame.
    resume: Option<Resume>,
}

impl AiSource {
    /// A source over a started device ([`start`]).
    pub fn new(
        api: &'static Api,
        clock: std::sync::Arc<dyn Clock>,
        stop: &'static std::sync::atomic::AtomicBool,
    ) -> Self {
        let calls = Calls {
            get: api.MI_AI_GetFrame,
            release: api.MI_AI_ReleaseFrame,
        };
        Self::with_calls(calls, clock, stop)
    }

    fn with_calls(
        calls: Calls,
        clock: std::sync::Arc<dyn Clock>,
        stop: &'static std::sync::atomic::AtomicBool,
    ) -> Self {
        Self {
            calls,
            clock,
            layout: None,
            stop,
            last_err: 0,
            layout_logged: false,
            waiting_since: Some(std::time::Instant::now()),
            resume: None,
        }
    }
}

/// 8-byte aligned scratch for a frame structure.
#[repr(C, align(8))]
struct FrameBuf([u8; FRAME_BUF]);

impl AudioSource for AiSource {
    fn config(&self) -> AudioConfig {
        AudioConfig {
            codec: AudioCodec::PcmS16le,
            sample_rate: RATE,
            channels: 1,
        }
    }

    fn resumed(&mut self) {
        self.resume = Some(Resume::new(self.clock.mono_us()));
        // Not read before its first frame came: it is waited for from here.
        if let Some(t) = &mut self.waiting_since {
            *t = std::time::Instant::now();
        }
    }

    fn next_frame(&mut self) -> io::Result<Option<AudioFrame>> {
        let bytes = SAMPLES * 2;
        while !self.stop.load(std::sync::atomic::Ordering::Relaxed) {
            let mut f = Box::new(FrameBuf([0; FRAME_BUF]));
            let fp = f.0.as_mut_ptr().cast::<c_void>();
            // No echo-cancellation reference: AEC is not enabled (run21–run24 passed a buffer
            // here and never got a frame).
            let ap = std::ptr::null_mut::<c_void>();
            // After a pause without waiting, as long as old frames may be there.
            let draining = self.resume.as_ref().is_some_and(|r| r.left > 0);
            let wait_ms = if draining { 0 } else { 200 };
            // SAFETY: the buffer is far larger than the structure the call fills; NULL AEC.
            let r = unsafe { (self.calls.get)(DEV, CHN, fp, ap, wait_ms) };
            if r != 0 {
                if let Some(resume) = &mut self.resume {
                    if std::mem::take(&mut resume.left) > 0 {
                        // No old frame waits any more.
                        continue;
                    }
                    if !resume.said && resume.since.elapsed() >= RESUME_WAIT {
                        resume.said = true;
                        crate::runner::keep_mic_read();
                        eprintln!(
                            "recorderd: microphone: no sound {} ms after a pause (MI_AI_GetFrame {r:#x}); mic_idle is given up, it stays read from now on",
                            resume.since.elapsed().as_millis()
                        );
                    }
                }
                // A timeout (no frame yet) or a transient error: log each new code once, then
                // try again without spinning if the call failed at once.
                if r != self.last_err {
                    eprintln!("recorderd: MI_AI_GetFrame: {r:#x}");
                    self.last_err = r;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            let layout = match self.layout.or_else(|| pick_layout(&f.0, bytes)) {
                Some(l) => l,
                None => {
                    // SAFETY: release what the call handed out before giving up.
                    unsafe { (self.calls.release)(DEV, CHN, fp, ap) };
                    // The feed counts the error and calls again 50 ms later (the next
                    // frame may be one this recognises): the frame's words go to the log
                    // once, not at every call.
                    if !std::mem::replace(&mut self.layout_logged, true) {
                        let hex: Vec<String> = f.0[..128]
                            .chunks(4)
                            .map(|c| {
                                format!(
                                    "{:08x}",
                                    u32::from_ne_bytes(c.try_into().unwrap_or_default())
                                )
                            })
                            .collect();
                        eprintln!(
                            "recorderd: audio: MI_AI frame layout not recognised: {}",
                            hex.join(" ")
                        );
                    }
                    return Err(io::Error::other("MI_AI frame layout not recognised"));
                }
            };
            self.layout = Some(layout);
            if let Some(t) = self.waiting_since.take() {
                eprintln!(
                    "recorderd: microphone: first frame after {} ms",
                    t.elapsed().as_millis()
                );
            }
            // The frame's timestamp is on the MI_SYS PTS base, which the backend synced to
            // the monotonic clock; a value far from now is not trusted.
            let now = self.clock.mono_us();
            let dur = u64::from(SAMPLES) * 1_000_000 / u64::from(RATE);
            let ts = u64_at(&f.0, layout.pts);
            if let Some(resume) = &mut self.resume {
                if resume.old(ts, now, dur) {
                    // SAFETY: the frame this call got.
                    unsafe { (self.calls.release)(DEV, CHN, fp, ap) };
                    continue;
                }
                eprintln!(
                    "recorderd: microphone: read again after a pause: {} old frames dropped, the first new one after {} ms",
                    resume.dropped,
                    resume.since.elapsed().as_millis()
                );
                self.resume = None;
            }
            let addr = u32_at(&f.0, layout.addr) as usize as *const u8;
            let len = u32_at(&f.0, layout.len).min(bytes) as usize;
            // SAFETY: the library hands out `len` readable bytes at `addr` until the frame
            // is released; copied before the release.
            let data = unsafe { std::slice::from_raw_parts(addr, len) }.to_vec();
            // SAFETY: the frame this call got.
            unsafe { (self.calls.release)(DEV, CHN, fp, ap) };
            let pts_us = if ts.abs_diff(now) < 2_000_000 {
                ts
            } else {
                now.saturating_sub(dur)
            };
            return Ok(Some(AudioFrame { pts_us, data }));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_found_by_the_known_length() {
        let mut f = [0u8; FRAME_BUF];
        f[8..12].copy_from_slice(&0xb6f0_1000u32.to_ne_bytes());
        f[84..88].copy_from_slice(&2048u32.to_ne_bytes());
        assert_eq!(pick_layout(&f, 2048), Some(LAYOUTS[0]));
        let mut g = [0u8; FRAME_BUF];
        g[8..12].copy_from_slice(&0xb6f0_1000u32.to_ne_bytes());
        g[28..32].copy_from_slice(&2048u32.to_ne_bytes());
        assert_eq!(pick_layout(&g, 2048), Some(LAYOUTS[1]));
        assert_eq!(pick_layout(&[0u8; FRAME_BUF], 2048), None);
    }

    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    /// The stand-in device: what waits in it (timestamps; `None`: the call fails), the waits
    /// it was asked with, and the frames given back. One test uses it.
    #[derive(Default)]
    struct Device {
        frames: VecDeque<Option<u64>>,
        waits: Vec<i32>,
        out: i32,
        released: u32,
    }

    static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

    unsafe extern "C" fn get(_: u32, _: u32, f: *mut c_void, _: *mut c_void, ms: i32) -> i32 {
        let mut d = DEVICE.lock().unwrap();
        let d = d.as_mut().unwrap();
        d.waits.push(ms);
        let Some(Some(ts)) = d.frames.pop_front() else {
            return -1;
        };
        d.out += 1;
        // A length of 0 once the layout is known: the pointer is 32 bits wide, so a host has
        // no samples to point at.
        let len = if d.released == 0 { SAMPLES * 2 } else { 0u32 };
        // SAFETY: the source passes FRAME_BUF bytes.
        let b = unsafe { std::slice::from_raw_parts_mut(f.cast::<u8>(), FRAME_BUF) };
        b[8..12].copy_from_slice(&0x1000u32.to_ne_bytes());
        b[72..80].copy_from_slice(&ts.to_ne_bytes());
        b[84..88].copy_from_slice(&len.to_ne_bytes());
        0
    }

    unsafe extern "C" fn release(_: u32, _: u32, _: *mut c_void, _: *mut c_void) -> i32 {
        let mut d = DEVICE.lock().unwrap();
        let d = d.as_mut().unwrap();
        d.out -= 1;
        d.released += 1;
        0
    }

    struct At(AtomicU64);

    impl Clock for At {
        fn mono_us(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }
        fn utc_us_at(&self, mono_us: u64) -> i64 {
            mono_us as i64
        }
        fn valid(&self) -> bool {
            true
        }
        fn set_utc_us(&self, _: u64, _: i64) -> bool {
            false
        }
    }

    /// `mic_idle`: after a pause the frames that waited in the device are given back unread,
    /// those too old for their timestamp to be trusted as well, without waiting for any; the
    /// frame being filled when the pause ended is the first that is handed out, and nothing
    /// after it is dropped.
    #[test]
    fn after_a_pause_only_what_waited_is_dropped() {
        const S: u64 = 1_000_000;
        static STOP: AtomicBool = AtomicBool::new(false);
        let clock = Arc::new(At(AtomicU64::new(100 * S)));
        let mut src = AiSource::with_calls(Calls { get, release }, clock.clone(), &STOP);
        let fill = |frames: &[Option<u64>]| {
            *DEVICE.lock().unwrap() = Some(Device {
                frames: frames.iter().copied().collect(),
                ..Device::default()
            });
        };
        let new = 100 * S - 40_000;
        fill(&[
            Some(3 * S),
            Some(3 * S + 64_000),
            Some(100 * S - 128_000),
            Some(new),
            Some(new + 64_000),
        ]);
        src.resumed();
        let first = src.next_frame().unwrap().expect("a frame");
        assert_eq!(first.pts_us, new);
        clock.0.store(100 * S + 30_000, Ordering::Relaxed);
        let next = src.next_frame().unwrap().expect("a frame");
        assert_eq!(next.pts_us, new + 64_000);
        {
            let d = DEVICE.lock().unwrap();
            let d = d.as_ref().unwrap();
            assert_eq!(d.waits, [0, 0, 0, 0, 200]);
            assert_eq!((d.out, d.released), (0, 5));
        }
        // Nothing waits: the source waits for the next frame as it does without a pause. And
        // it never drops more than the device holds.
        let mut old = Resume::new(100 * S);
        assert!((0..BUF_DEPTH).all(|_| old.old(1, 100 * S, 64_000)));
        assert!(!old.old(1, 100 * S, 64_000));
        assert_eq!(old.dropped, BUF_DEPTH);
        fill(&[None, None]);
        DEVICE.lock().unwrap().as_mut().unwrap().released = 1;
        src.resumed();
        std::thread::scope(|s| {
            let got = s.spawn(|| src.next_frame().unwrap());
            while DEVICE.lock().unwrap().as_ref().unwrap().waits.len() < 3 {
                std::thread::yield_now();
            }
            STOP.store(true, Ordering::Relaxed);
            assert!(got.join().unwrap().is_none());
        });
        assert_eq!(
            DEVICE.lock().unwrap().as_ref().unwrap().waits[..3],
            [0, 200, 200]
        );
    }
}
