//! Fragments written with `writev` from the buffers they were collected in (restructure S14):
//! the files and the Incident digests are the bytes they were before.
//!
//! Until S14 every recorded byte was copied twice more at the fragment cut: each track's
//! samples into one buffer, and those behind the `moof` into one buffer per fragment, which
//! then went to the card with one `write`. Now the sample buffers themselves go to the card
//! writer, behind a small head (`moof` and the `mdat` header), and the hasher walks the same
//! buffers.
//!
//! [`OldClip`] is the clip writer from before S14, its fragment cut and its `fragment()` kept
//! here as they were. It was run against that code first (commit 2bfec56): its output was the
//! file that code wrote, byte for byte, for every case below, and each case carries the
//! SHA-256 of the file that code wrote ([`Case::sha256`]), so the reference cannot drift from
//! it. What is checked now, at 30 fps and 60 fps, without audio and with PCM and AAC:
//! - `mp4::write::fragment_parts` (the head and the buffers behind it) and `fragment` (one
//!   buffer, live view) are the old `fragment()` byte for byte, over random runs;
//! - the file is the reference's, with the card work in line and on the card writer's thread;
//! - a fragment of more buffers than one `writev` takes (60 fps with audio: 77) is written
//!   whole, in two calls, and one of fewer in one call;
//! - the hasher's digests are the reference's: every journal line and the whole-file hash of
//!   a clip hashed from its first byte (from memory), and of one protected mid-way (the part
//!   before from the card), and the signed manifest verifies against the file.
//!
//! One test is a measurement and is not run by default: what the cut costs on the host, the
//! old way and the new.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use common::{Wall, tempdir};
use dtt_core::encoding::hex;
use dtt_core::incident::DeviceKey;
use recorderd::clip::{ClipWriter, FsyncPolicy, WriterConfig};
use recorderd::h265::{self, ParamSets, SpsInfo};
use recorderd::hal::{AudioCodec, AudioConfig, AudioFrame, StreamId};
use recorderd::incident::{Hasher, HasherConfig, Job, JournalHeader, LiveHash, link, read_journal};
use recorderd::mp4::parse::scan_bytes;
use recorderd::mp4::write::{
    HevcEntry, Run, Sample, TrackParts, TrackRun, TrackSpec, bx, fbx, fragment, fragment_parts,
    hevc_sample, init_segment,
};
use recorderd::mp4::{FLAGS_NON_SYNC, FLAGS_SYNC, VIDEO_TIMESCALE};
use recorderd::nalus::{Bytes, Layout, LayoutMode, NalUnits};
use recorderd::stage::{self, Fill, Stage};
use recorderd::writer::{Event, Io, SLICE_BYTES, WRITEV_BUFFERS, WorkerEnv, Writeback};
use sha2::{Digest as _, Sha256};

// ---- the reference: the clip writer before S14 -----------------------------------------------

/// `moof` + `mdat` as `mp4::write::fragment` built them until S14: the `moof` built twice
/// (the first time for its length), then every track's bytes copied behind it.
fn old_fragment(seq: u32, tracks: &[TrackRun]) -> Vec<u8> {
    let be32 = |v: u32| v.to_be_bytes();
    let build = |moof_len: u32| -> Vec<u8> {
        let mut trafs: Vec<Vec<u8>> = Vec::new();
        let mut data_off = moof_len + 8; // past the mdat header
        for t in tracks {
            let (tfhd, trun) = match &t.run {
                Run::Samples(samples) => {
                    let mut body = Vec::with_capacity(8 + samples.len() * 12);
                    body.extend_from_slice(&be32(samples.len() as u32));
                    body.extend_from_slice(&be32(data_off));
                    for s in samples {
                        body.extend_from_slice(&be32(s.duration));
                        body.extend_from_slice(&be32(s.size));
                        body.extend_from_slice(&be32(if s.sync {
                            FLAGS_SYNC
                        } else {
                            FLAGS_NON_SYNC
                        }));
                    }
                    (
                        fbx(b"tfhd", 0, 0x02_0000, &[&be32(t.track_id)]),
                        fbx(b"trun", 0, 0x00_0701, &[&body]),
                    )
                }
                Run::Uniform { count, size } => (
                    fbx(
                        b"tfhd",
                        0,
                        0x02_0038,
                        &[&be32(t.track_id), &be32(1), &be32(*size), &be32(FLAGS_SYNC)],
                    ),
                    fbx(b"trun", 0, 0x00_0001, &[&be32(*count), &be32(data_off)]),
                ),
            };
            let tfdt = fbx(b"tfdt", 1, 0, &[&t.base_decode_time.to_be_bytes()]);
            trafs.push(bx(b"traf", &[&tfhd, &tfdt, &trun]));
            data_off += t.data.len() as u32;
        }
        let mfhd = fbx(b"mfhd", 0, 0, &[&be32(seq)]);
        let mut parts: Vec<&[u8]> = vec![&mfhd];
        parts.extend(trafs.iter().map(Vec::as_slice));
        bx(b"moof", &parts)
    };
    let moof = build(build(0).len() as u32);
    let data_len: usize = tracks.iter().map(|t| t.data.len()).sum();
    let mut out = Vec::with_capacity(moof.len() + 8 + data_len);
    out.extend_from_slice(&moof);
    out.extend_from_slice(&be32((8 + data_len) as u32));
    out.extend_from_slice(b"mdat");
    for t in tracks {
        out.extend_from_slice(&t.data);
    }
    out
}

fn dt90k(us: u64) -> u64 {
    us * u64::from(VIDEO_TIMESCALE) / 1_000_000
}

/// `ClipWriter` before S14, writing into memory: the same cut, the same sample tables, each
/// track's samples joined into one buffer and the fragment into another.
struct OldClip {
    out: Vec<u8>,
    spans: Vec<(u64, u64)>,
    cfg: WriterConfig,
    seq: u32,
    first_pts_us: u64,
    last_pts_us: u64,
    video: Vec<(u64, bool, Vec<u8>)>,
    frag_start_us: u64,
    audio: Option<AudioConfig>,
    frames: Vec<AudioFrame>,
    next_dt: Option<u64>,
}

impl OldClip {
    fn create(
        ps: &ParamSets,
        sps: &SpsInfo,
        audio: Option<AudioConfig>,
        cfg: WriterConfig,
        first_pts_us: u64,
    ) -> Self {
        let mut tracks = vec![TrackSpec::Video {
            ps: ps.clone(),
            sps: sps.clone(),
            entry: cfg.entry,
        }];
        if let Some(a) = &audio {
            tracks.push(TrackSpec::Audio(a.clone()));
        }
        let out = init_segment(&tracks);
        Self {
            spans: vec![(0, out.len() as u64)],
            out,
            cfg,
            seq: 0,
            first_pts_us,
            last_pts_us: first_pts_us,
            video: Vec::new(),
            frag_start_us: first_pts_us,
            audio,
            frames: Vec::new(),
            next_dt: None,
        }
    }

    fn push_video(&mut self, pts_us: u64, key: bool, annexb: &[u8]) {
        let pts_us = pts_us.max(self.last_pts_us);
        if !self.video.is_empty()
            && pts_us.saturating_sub(self.frag_start_us) >= self.cfg.fragment_us
        {
            self.flush(Some(pts_us));
        }
        if self.video.is_empty() {
            self.frag_start_us = pts_us;
        }
        let nals = h265::split_annex_b(annexb);
        self.video
            .push((pts_us, key, hevc_sample(&nals, self.cfg.entry)));
        self.last_pts_us = pts_us;
    }

    fn push_audio(&mut self, f: &AudioFrame) {
        if f.pts_us >= self.first_pts_us && self.audio.is_some() {
            self.frames.push(f.clone());
        }
    }

    fn flush(&mut self, end_us: Option<u64>) {
        if self.video.is_empty() && self.frames.is_empty() {
            return;
        }
        let mut runs = Vec::new();
        if !self.video.is_empty() {
            let nominal = (1_000_000.0 / self.cfg.fps.max(1.0)) as u64;
            let base = dt90k(self.video[0].0 - self.first_pts_us);
            let mut samples = Vec::with_capacity(self.video.len());
            let mut data = Vec::new();
            for (i, (pts, key, sample)) in self.video.iter().enumerate() {
                let next = self
                    .video
                    .get(i + 1)
                    .map(|n| n.0)
                    .or(end_us)
                    .unwrap_or(pts + nominal);
                let d = dt90k(next - self.first_pts_us) - dt90k(pts - self.first_pts_us);
                samples.push(Sample {
                    duration: d.max(1) as u32,
                    size: sample.len() as u32,
                    sync: *key,
                });
                data.extend_from_slice(sample);
            }
            runs.push(TrackRun {
                track_id: 1,
                base_decode_time: base,
                run: Run::Samples(samples),
                data,
            });
        }
        if let Some(a) = &self.audio {
            let cut = end_us.unwrap_or(u64::MAX);
            let n = self.frames.iter().take_while(|f| f.pts_us < cut).count();
            if n > 0 {
                let frames: Vec<AudioFrame> = self.frames.drain(..n).collect();
                let rate = u64::from(a.sample_rate);
                let from_pts = (frames[0].pts_us - self.first_pts_us) * rate / 1_000_000;
                let base = match self.next_dt {
                    Some(n) if n.abs_diff(from_pts) <= 2 * 1024 => n,
                    _ => from_pts,
                };
                let mut data = Vec::new();
                let mut total = 0u64;
                let run = match a.codec {
                    AudioCodec::Aac { .. } => {
                        let mut s = Vec::with_capacity(frames.len());
                        for f in &frames {
                            s.push(Sample {
                                duration: 1024,
                                size: f.data.len() as u32,
                                sync: true,
                            });
                            data.extend_from_slice(&f.data);
                            total += 1024;
                        }
                        Run::Samples(s)
                    }
                    AudioCodec::PcmS16le => {
                        for f in &frames {
                            data.extend_from_slice(&f.data);
                            total += (f.data.len() / (2 * usize::from(a.channels.max(1)))) as u64;
                        }
                        Run::Uniform {
                            count: total as u32,
                            size: 2 * u32::from(a.channels.max(1)),
                        }
                    }
                };
                self.next_dt = Some(base + total);
                runs.push(TrackRun {
                    track_id: 2,
                    base_decode_time: base,
                    run,
                    data,
                });
            }
        }
        self.video.clear();
        if runs.is_empty() {
            return;
        }
        self.seq += 1;
        let bytes = old_fragment(self.seq, &runs);
        self.spans.push((self.out.len() as u64, bytes.len() as u64));
        self.out.extend_from_slice(&bytes);
    }

    fn close(mut self) -> (Vec<u8>, Vec<(u64, u64)>) {
        self.flush(None);
        (self.out, self.spans)
    }
}

// ---- a made-up stream ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    /// `n` bytes, none of them zero (no start code inside a NAL unit).
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() % 255) as u8 + 1).collect()
    }
}

/// One NAL unit behind a start code: a two-byte header of type `typ`, then the payload.
fn nal(out: &mut Vec<u8>, typ: u8, payload: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1, typ << 1, 1]);
    out.extend_from_slice(payload);
}

fn params() -> (ParamSets, SpsInfo) {
    let mut r = Rng(0x5eed_0001);
    let unit = |typ: u8, r: &mut Rng| {
        let mut n = vec![typ << 1, 1];
        n.extend(r.bytes(20));
        n
    };
    let ps = ParamSets {
        vps: unit(h265::nal::VPS, &mut r),
        sps: unit(h265::nal::SPS, &mut r),
        pps: unit(h265::nal::PPS, &mut r),
    };
    let sps = SpsInfo {
        width: 3840,
        height: 2160,
        ptl: [1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 153],
        chroma_format: 1,
        bit_depth_luma: 8,
        bit_depth_chroma: 8,
        codec: "hvc1.1.6.L153.90".into(),
    };
    (ps, sps)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Audio {
    None,
    Pcm,
    Aac,
}

/// What a case feeds its clip writers, in order.
enum Input {
    Video {
        pts_us: u64,
        key: bool,
        annexb: Vec<u8>,
    },
    Audio(AudioFrame),
}

#[derive(Clone, Copy, Debug)]
struct Case {
    name: &'static str,
    fps: u64,
    seconds: u64,
    audio: Audio,
    entry: HevcEntry,
    /// SHA-256 of the file `ClipWriter` wrote of this case's stream before S14 (commit
    /// 2bfec56, one `write` of a joined fragment).
    sha256: &'static str,
}

impl Case {
    fn audio_config(&self) -> Option<AudioConfig> {
        let codec = match self.audio {
            Audio::None => return None,
            Audio::Pcm => AudioCodec::PcmS16le,
            Audio::Aac => AudioCodec::Aac {
                asc: vec![0x14, 0x08],
            },
        };
        Some(AudioConfig {
            codec,
            sample_rate: 16_000,
            channels: 1,
        })
    }

    fn config(&self) -> WriterConfig {
        WriterConfig {
            // The camera's: one fragment a second.
            fragment_us: 1_000_000,
            entry: self.entry,
            fps: self.fps as f64,
            fsync: FsyncPolicy::default(),
        }
    }

    /// The stream: a key frame with parameter sets every second and small frames between
    /// them, of sizes from a few bytes to hundreds of kilobytes, with a little jitter in
    /// their times; audio frames of 1024 samples at 16 kHz (the camera's microphone), each
    /// before the first video frame that is not older.
    fn inputs(&self, ps: &ParamSets) -> Vec<Input> {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15 ^ (self.fps << 8) ^ self.audio as u64);
        let mut out = Vec::new();
        let first = 5_000_000u64;
        let audio_us = 64_000u64;
        let mut next_audio = 0u64;
        for i in 0..self.fps * self.seconds {
            // Key frames on the second, so every fragment is one second's frames.
            let key = i % self.fps == 0;
            let jitter = if key { 0 } else { r.range(0, 300) };
            let pts_us = first + i * 1_000_000 / self.fps + jitter;
            if self.audio != Audio::None {
                // The first frames are older than the clip: the writer leaves them out.
                while first - 100_000 + next_audio * audio_us <= pts_us {
                    let data = match self.audio {
                        Audio::Pcm => r.bytes(2048),
                        _ => {
                            let n = r.range(40, 400) as usize;
                            r.bytes(n)
                        }
                    };
                    out.push(Input::Audio(AudioFrame {
                        pts_us: first - 100_000 + next_audio * audio_us,
                        data,
                    }));
                    next_audio += 1;
                }
            }
            let mut annexb = Vec::new();
            nal(&mut annexb, h265::nal::AUD, &[0x50]);
            if key {
                nal(&mut annexb, h265::nal::VPS, &ps.vps[2..]);
                nal(&mut annexb, h265::nal::SPS, &ps.sps[2..]);
                nal(&mut annexb, h265::nal::PPS, &ps.pps[2..]);
            }
            let size = match (key, r.range(0, 9)) {
                (true, _) => r.range(150_000, 400_000),
                (false, 0) => r.range(1, 16),
                (false, 1) => r.range(60_000, 130_000),
                (false, _) => r.range(500, 20_000),
            };
            // IDR_W_RADL, or TRAIL_R.
            nal(
                &mut annexb,
                if key { 19 } else { 1 },
                &r.bytes(size as usize),
            );
            out.push(Input::Video {
                pts_us,
                key,
                annexb,
            });
        }
        out
    }
}

const CASES: [Case; 6] = [
    Case {
        name: "30 fps, no audio",
        fps: 30,
        seconds: 4,
        audio: Audio::None,
        entry: HevcEntry::Hvc1,
        sha256: "664a76adeb2de9f00f672145fbe30f881ec377c64c4704151dbc6d4a2ceb2930",
    },
    Case {
        name: "30 fps, PCM",
        fps: 30,
        seconds: 4,
        audio: Audio::Pcm,
        entry: HevcEntry::Hvc1,
        sha256: "a36a754c9a1501fcd2b412c6e3dd78b5a85b18adc5b4398b5b35391a25e2ef8e",
    },
    Case {
        name: "30 fps, AAC",
        fps: 30,
        seconds: 4,
        audio: Audio::Aac,
        entry: HevcEntry::Hvc1,
        sha256: "4b2f3c9f2394dffca6c3ec10f8ff7b1852d0b107e9d336a71a7963c1cf1119d8",
    },
    Case {
        name: "60 fps, no audio",
        fps: 60,
        seconds: 3,
        audio: Audio::None,
        entry: HevcEntry::Hvc1,
        sha256: "9f5cb3a5823a75e4d71da89685b2c0bc5ba4b285afc7399371b5a83d6459d4ba",
    },
    Case {
        name: "60 fps, PCM",
        fps: 60,
        seconds: 3,
        audio: Audio::Pcm,
        entry: HevcEntry::Hvc1,
        sha256: "aa7464ad524aabb3a4adfb101e6531cb72541b91e67da17b4fd97c5ab5a74344",
    },
    Case {
        name: "60 fps, AAC, hev1",
        fps: 60,
        seconds: 3,
        audio: Audio::Aac,
        entry: HevcEntry::Hev1,
        sha256: "04a84b78aa971fac5ba61aea6c0e0883b614a992a170512b986eda93beb4d84a",
    },
];

/// The file the old clip writer made of a case's stream, and its spans.
fn reference(case: &Case, inputs: &[Input]) -> (Vec<u8>, Vec<(u64, u64)>) {
    let (ps, sps) = params();
    let mut old = None;
    for input in inputs {
        match input {
            Input::Video {
                pts_us,
                key,
                annexb,
            } => old
                .get_or_insert_with(|| {
                    OldClip::create(&ps, &sps, case.audio_config(), case.config(), *pts_us)
                })
                .push_video(*pts_us, *key, annexb),
            Input::Audio(f) => {
                if let Some(o) = &mut old {
                    o.push_audio(f);
                }
            }
        }
    }
    let (file, spans) = old.expect("a video frame").close();
    // The reference is the file the code before S14 wrote.
    assert_eq!(sha(&file), case.sha256, "{}", case.name);
    // And a clean clip of the fragments it says.
    let l = scan_bytes(&file);
    assert!(l.is_clean(), "{}: {:?}", case.name, l.problem);
    assert_eq!(l.fragments.len() + 1, spans.len(), "{}", case.name);
    assert_eq!(l.fragments.len() as u64, case.seconds, "{}", case.name);
    (file, spans)
}

/// Feeds a case's stream to a [`ClipWriter`] on `io` and closes it. `protect_at`: the video
/// frame before which the clip is protected and its hashing starts (0: from its first byte,
/// with `hash` given to the create).
fn record(
    case: &Case,
    inputs: &[Input],
    io: &Io,
    abs: &Path,
    hash: Option<LiveHash>,
    protect_at: Option<usize>,
) -> recorderd::clip::Closed {
    record_as(case, inputs, io, abs, hash, protect_at, &mut |b| {
        b.to_vec().into()
    })
}

/// [`record`], with the access units in the memory `unit` puts them in.
fn record_as(
    case: &Case,
    inputs: &[Input],
    io: &Io,
    abs: &Path,
    hash: Option<LiveHash>,
    protect_at: Option<usize>,
    unit: &mut dyn FnMut(&[u8]) -> NalUnits,
) -> recorderd::clip::Closed {
    let (ps, sps) = params();
    let mut hash = hash;
    let mut w: Option<ClipWriter> = None;
    let mut frames = 0usize;
    for input in inputs {
        match input {
            Input::Video {
                pts_us,
                key,
                annexb,
            } => {
                if w.is_none() {
                    let from_start = hash.take_if(|_| protect_at == Some(0));
                    let protected = from_start.is_some();
                    let mut cw = ClipWriter::create_with(
                        io.clone(),
                        StreamId::FRONT_MAIN,
                        abs,
                        "Event/Front/clip.mp4",
                        ps.clone(),
                        sps.clone(),
                        case.audio_config(),
                        case.config(),
                        *pts_us,
                        from_start,
                        "t0",
                    )
                    .unwrap();
                    cw.protected = protected;
                    w = Some(cw);
                }
                let cw = w.as_mut().unwrap();
                if protect_at == Some(frames)
                    && let Some(h) = hash.take()
                {
                    cw.protected = true;
                    cw.start_hash(h);
                }
                cw.push_video(*pts_us, *key, &unit(annexb), "t").unwrap();
                frames += 1;
            }
            Input::Audio(f) => {
                if let Some(cw) = &mut w {
                    cw.push_audio(f);
                }
            }
        }
    }
    w.expect("a video frame").close("t").unwrap()
}

fn sha(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

// ---- the tests ----------------------------------------------------------------------------------

/// The plan's property test: over random runs (one to three tracks of either kind: samples
/// of any size with empty ones among them, as video and AAC have them, or PCM frames), the
/// head with the buffers behind it is the old `fragment()` byte for byte, and so is the
/// one-buffer form live view uses.
#[test]
fn head_and_buffers_are_the_old_fragment_byte_for_byte() {
    let mut r = Rng(0x0123_4567_89ab_cdef);
    for round in 0..400u32 {
        let mut joined: Vec<TrackRun> = Vec::new();
        let mut parts: Vec<TrackParts> = Vec::new();
        let tracks = r.range(1, 3);
        for track_id in 1..=tracks as u32 {
            // Decode times past 32 bits too (a 90 kHz clock passes them in 13 hours).
            let base_decode_time = r.next() >> r.range(0, 63);
            let n = r.range(0, 90) as usize;
            let mut data: Vec<Vec<u8>> = Vec::new();
            let run = match r.range(0, 2) {
                // PCM: frames of whole 2-byte samples, of any length.
                0 => {
                    let mut count = 0u32;
                    for _ in 0..n.min(20) {
                        let samples = r.range(0, 1100) as usize;
                        data.push(r.bytes(samples * 2));
                        count += samples as u32;
                    }
                    Run::Uniform { count, size: 2 }
                }
                // Video and AAC: one buffer a sample.
                kind => {
                    let mut samples = Vec::new();
                    for _ in 0..n {
                        let size = match r.range(0, 9) {
                            0 => 0,
                            1 => r.range(1, 5) as usize,
                            2 => r.range(4000, 70_000) as usize,
                            _ => r.range(6, 900) as usize,
                        };
                        data.push(r.bytes(size));
                        samples.push(Sample {
                            duration: r.next() as u32,
                            size: size as u32,
                            sync: kind == 2 || r.range(0, 5) == 0,
                        });
                    }
                    Run::Samples(samples)
                }
            };
            joined.push(TrackRun {
                track_id,
                base_decode_time,
                run: run.clone(),
                data: data.concat(),
            });
            parts.push(TrackParts {
                track_id,
                base_decode_time,
                run,
                data: data.into_iter().map(Into::into).collect(),
            });
        }
        let seq = r.next() as u32;
        let want = old_fragment(seq, &joined);
        assert!(fragment(seq, &joined) == want, "round {round}: fragment()");
        let buffers: usize = parts.iter().map(|t| t.data.len()).sum();
        let got = fragment_parts(seq, parts);
        assert_eq!(got.len(), want.len(), "round {round}");
        assert!(got.to_vec() == want, "round {round}: fragment_parts()");
        // In file order, the head first, nothing empty, nothing left out.
        let bufs: Vec<&[u8]> = got.iter().collect();
        assert!(bufs.concat() == want, "round {round}");
        assert!(bufs.iter().all(|b| !b.is_empty()) && bufs.len() <= 1 + buffers);
        let moof = u32::from_be_bytes(want[..4].try_into().unwrap()) as usize;
        assert_eq!(
            bufs[0].len(),
            moof + 8,
            "round {round}: the head is moof + mdat header"
        );
        assert_eq!(&bufs[0][moof + 4..], b"mdat", "round {round}");
    }
}

/// Both ways a fragment's bytes get to the card: paced by the card writer in slices, and
/// left to the kernel in one go. Every file must be the same either way.
const MODES: [Writeback; 2] = [Writeback::Paced, Writeback::Kernel];

/// The card work in line (the simulations, the power-cut tests): every case's file is the
/// reference's, however its write-back is paced.
#[test]
fn the_file_is_what_the_joined_fragments_were() {
    let dir = tempdir("writev-direct");
    let (ps, _) = params();
    for (case, writeback) in CASES.iter().flat_map(|c| MODES.map(|m| (c, m))) {
        let inputs = case.inputs(&ps);
        let (want, spans) = reference(case, &inputs);
        let (io, _events) = Io::direct(WorkerEnv {
            writeback,
            ..WorkerEnv::default()
        });
        let abs = dir.join(format!(
            "{}-{}.mp4",
            case.name.replace([' ', ','], ""),
            writeback.name()
        ));
        let closed = record(case, &inputs, &io, &abs, None, None);
        let got = std::fs::read(&abs).unwrap();
        assert!(got == want, "{}: the file differs", case.name);
        assert_eq!(closed.spans, spans, "{}", case.name);
        assert_eq!(closed.len, want.len() as u64, "{}", case.name);
        batches(case, &io, &got);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A track's samples in a file: decode time, duration, flags and bytes of each.
type Samples = Vec<(u64, u32, u32, Vec<u8>)>;

/// What a player gets of a file: per track its samples.
fn samples(file: &[u8]) -> Vec<Samples> {
    let l = scan_bytes(file);
    assert!(l.is_clean(), "{:?}", l.problem);
    let mut out = vec![Samples::new(); l.tracks.len()];
    for f in &l.fragments {
        for t in &f.moof.trafs {
            let (mut at, mut dt) = ((f.offset + t.data_offset) as usize, t.base_decode_time);
            for s in &t.samples {
                let bytes = file[at..at + s.size as usize].to_vec();
                out[t.track_id as usize - 1].push((dt, s.duration, s.flags, bytes));
                at += s.size as usize;
                dt += u64::from(s.duration);
            }
        }
    }
    out
}

/// Records a case with a stage behind its frames and its card writer.
fn record_staged(
    case: &Case,
    writeback: Writeback,
    script: &Arc<stage::fake::Script>,
    abs: &Path,
) -> (recorderd::clip::Closed, Arc<Stage>, Vec<u8>) {
    record_queued(case, writeback, script, abs, None)
}

/// The same, or with `behind` on the card writer's thread: with more bytes than that queued a
/// file is not written directly any more.
fn record_queued(
    case: &Case,
    writeback: Writeback,
    script: &Arc<stage::fake::Script>,
    abs: &Path,
    behind: Option<u64>,
) -> (recorderd::clip::Closed, Arc<Stage>, Vec<u8>) {
    let (ps, _) = params();
    let stage = stage::fake::stage(20, script.clone());
    let env = WorkerEnv {
        writeback,
        stage: Some(stage.clone()),
        direct_behind: behind,
        ..WorkerEnv::default()
    };
    let (io, _events) = match behind {
        Some(_) => Io::thread(env).unwrap(),
        None => Io::direct(env),
    };
    let mut fill = Fill::default();
    let mut layout = Layout::new(0, LayoutMode::Scan);
    let mut unit = |b: &[u8]| {
        let data = match stage.frame(&mut fill, b.len()) {
            Some(mut f) => {
                f.copy_from_slice(b);
                Bytes::Stage(f)
            }
            None => Bytes::Heap(b.to_vec()),
        };
        layout.convert(data, &[]).0
    };
    let inputs = case.inputs(&ps);
    let closed = record_as(case, &inputs, &io, abs, None, None, &mut unit);
    io.barrier();
    drop(io);
    drop(fill);
    let file = std::fs::read(abs).unwrap();
    assert_eq!(closed.len, file.len() as u64, "{}", case.name);
    (closed, stage, file)
}

/// Files written directly (recorderd/README.md "Direct card writing") play as those that are
/// not: the same samples at the same times. Every write begins where the last one ended and,
/// like the file after it, is a multiple of the card's unit.
#[test]
fn a_file_written_directly_has_the_same_samples() {
    let dir = tempdir("writev-stage");
    let (ps, _) = params();
    for (n, case) in CASES.iter().enumerate() {
        let (want, _) = reference(case, &case.inputs(&ps));
        let script: Arc<stage::fake::Script> = Arc::default();
        let abs = dir.join(format!("{n}.mp4"));
        let (closed, stage, got) = record_staged(case, MODES[n % 2], &script, &abs);
        assert!(samples(&got) == samples(&want), "{}: samples", case.name);
        assert!(closed.spans.iter().all(|s| s.1 % 4096 == 0));
        let raised = script.raised.lock().unwrap().clone();
        assert_eq!(raised[0].0, closed.spans[0].1, "{}: {raised:?}", case.name);
        assert!(raised.windows(2).all(|w| w[0].1 == w[1].0), "{raised:?}");
        assert_eq!(raised.last().unwrap().1, got.len() as u64);
        let s = stage.json();
        let fragments = closed.spans.len() as u64 - 1;
        assert_eq!((&s["writes"], &s["left"]), (&fragments.into(), &0.into()));
        assert_eq!(s["write_bytes"], got.len() as u64 - closed.spans[0].1);
        assert!(script.copies.load(Ordering::Relaxed) > 0, "{}", case.name);
        assert_eq!(s["free"], s["blocks"], "{}: every block is back", case.name);
        // A start after a cut looks at such a file and leaves it as it is.
        let t = std::fs::metadata(&abs).unwrap().modified().unwrap();
        let outcome = recorderd::recovery::recover_file(&abs).unwrap();
        assert_eq!(outcome, recorderd::recovery::FileOutcome::Clean);
        assert_eq!(std::fs::metadata(&abs).unwrap().modified().unwrap(), t);
        assert!(std::fs::read(&abs).unwrap() == got);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Whatever is refused, from the first or in the middle of a fragment, the file is the same:
/// the rest of it goes through the page cache.
#[test]
fn a_file_that_leaves_the_direct_way_is_the_same_file() {
    let dir = tempdir("writev-stage-left");
    let case = &CASES[4];
    let want = record_staged(case, MODES[0], &Arc::default(), &dir.join("want.mp4")).2;
    let on = Ordering::Relaxed;
    type Fault = (&'static str, fn(&stage::fake::Script), u64);
    let faults: [Fault; 6] = [
        (
            "no direct writes here",
            |s| s.no_dir.store(true, Ordering::Relaxed),
            0,
        ),
        (
            "no clusters",
            |s| s.no_clusters.store(true, Ordering::Relaxed),
            1,
        ),
        (
            "refused in the first fragment",
            |s| s.raises.store(1, Ordering::Relaxed),
            1,
        ),
        ("refused later", |s| s.raises.store(3, Ordering::Relaxed), 1),
        ("refused last", |s| s.raises.store(4, Ordering::Relaxed), 1),
        ("no copies", |s| s.refuse.store(true, Ordering::Relaxed), 0),
    ];
    for (name, fault, left) in faults {
        for writeback in MODES {
            let script: Arc<stage::fake::Script> = Arc::default();
            fault(&script);
            let abs = dir.join(format!("{name} {}.mp4", writeback.name()));
            let (_, stage, got) = record_staged(case, writeback, &script, &abs);
            assert!(got == want, "{name}, {}", writeback.name());
            assert_eq!(stage.json()["left"], left, "{name}");
            let refused = script.raises.load(on);
            let raised = script.raised.lock().unwrap().len() as u64;
            assert!(refused == 0 || raised == refused, "{name}: {raised} raised");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A card writer that is behind: the rest of the file goes through the page cache, and the file
/// is the same. One that keeps up writes all of it directly.
#[test]
fn a_file_leaves_the_direct_way_while_the_writer_is_behind() {
    let dir = tempdir("writev-stage-behind");
    let case = &CASES[4];
    let want = record_staged(case, MODES[0], &Arc::default(), &dir.join("want.mp4")).2;
    for writeback in MODES {
        // The fragment being written counts as queued: with 0 the writer is always behind.
        for (behind, left) in [(0, 1), (u64::MAX, 0)] {
            let abs = dir.join(format!("{behind} {}.mp4", writeback.name()));
            let (_, stage, got) =
                record_queued(case, writeback, &Arc::default(), &abs, Some(behind));
            assert!(got == want, "{behind}, {}", writeback.name());
            let s = stage.json();
            assert_eq!(s["left"], left, "{behind}");
            assert_eq!(s["writes"] == 0, left == 1, "{behind}: {s}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the card writer's counters must say after one clip of a case: every fragment's
/// buffers are its head, its video samples and its audio frames, and each fragment took one
/// `writev` for every [`WRITEV_BUFFERS`] of them, none cut short. That is exact when the
/// kernel paces the write-back. When the card writer does, a fragment is written in slices
/// of [`SLICE_BYTES`] and a call ends where a slice does: every slice takes at least one
/// call, and every slice after a fragment's first at most one more than the buffers alone
/// would have. A buffer cut in two by a slice's end still counts once.
fn batches(case: &Case, io: &Io, file: &[u8]) {
    let l = scan_bytes(file);
    let mut calls = 0u64;
    let mut buffers = 0u64;
    let mut most = 0u64;
    let (mut at_least, mut at_most) = (0u64, 0u64);
    for f in &l.fragments {
        let video = f
            .moof
            .trafs
            .iter()
            .find(|t| t.track_id == 1)
            .map_or(0, |t| t.samples.len() as u64);
        // An AAC frame is one sample of its run; a PCM frame here is 2048 bytes of a run the
        // parser keeps as one entry.
        let audio = f
            .moof
            .trafs
            .iter()
            .find(|t| t.track_id == 2)
            .map_or(0, |t| match case.audio {
                Audio::Pcm => t.data_len() / 2048,
                _ => t.samples.len() as u64,
            });
        let n = 1 + video + audio;
        let by_buffers = n.div_ceil(WRITEV_BUFFERS as u64);
        let slices = f.len.div_ceil(SLICE_BYTES as u64);
        calls += by_buffers;
        at_least += by_buffers.max(slices);
        at_most += by_buffers + slices - 1;
        buffers += n;
        most = most.max(n);
    }
    let w = io.writev();
    assert_eq!(w.fragments, l.fragments.len() as u64, "{}", case.name);
    assert_eq!(
        (w.buffers, w.max_buffers, w.short),
        (buffers, most, 0),
        "{}",
        case.name
    );
    if io.writeback() == Writeback::Paced {
        assert!(
            (at_least..=at_most).contains(&w.calls),
            "{}: {} calls, {at_least} to {at_most} expected",
            case.name,
            w.calls
        );
        // The cases are made so that the slices show: some fragment is past one slice.
        let p = io.paced();
        assert!(p.slice.n >= w.calls.min(at_least), "{}: {p:?}", case.name);
        assert_eq!(p.wait_errors, 0, "{}", case.name);
        return;
    }
    assert_eq!(w.calls, calls, "{}", case.name);
    // 30 fps with the camera's audio is 47 or 48 buffers and one call a fragment; 60 fps
    // with audio is past 64 and takes two.
    let expect = match (case.fps, case.audio) {
        (60, Audio::Pcm | Audio::Aac) => 2,
        _ => 1,
    };
    assert_eq!(w.calls, expect * w.fragments, "{}: {w:?}", case.name);
    if expect == 2 {
        assert!(most > WRITEV_BUFFERS as u64, "{}: {most}", case.name);
    }
}

/// A card writer on its thread with a hasher behind it, as the engine makes them.
struct Rig {
    io: Io,
    events: std::sync::mpsc::Receiver<Event>,
    hasher: Hasher,
    key: Arc<DeviceKey>,
}

impl Rig {
    fn new(writeback: Writeback) -> Self {
        let cfg = HasherConfig::default();
        let key = Arc::new(DeviceKey::generate());
        let (link, jobs) = link(cfg);
        let (io, events) = Io::thread(WorkerEnv {
            storage: None,
            hasher: Some(link.clone()),
            writeback,
            ..WorkerEnv::default()
        })
        .unwrap();
        let clock = Arc::new(Wall(Instant::now()));
        let hasher = Hasher::start(link, jobs, io.clone(), key.clone(), clock, cfg);
        Self {
            io,
            events,
            hasher,
            key,
        }
    }

    /// Writer, hasher, writer: everything queued is done and the journal lines are written.
    fn barrier(&self) {
        self.io.barrier();
        self.hasher.barrier();
        self.io.barrier();
    }

    fn live_hash(&self, dir: &Path, job: u64) -> LiveHash {
        let h = dir.join("Event/.h_Front");
        LiveHash {
            job,
            journal: h.join("clip.mp4.manifest.partial"),
            manifest: (
                h.join("clip.mp4.manifest.json"),
                h.join("clip.mp4.manifest.sig"),
            ),
            header: JournalHeader {
                v: 1,
                camera_id: "0123456789abcdef".into(),
                device_key_id: self.key.key_id(),
                clip_id: "Event/EV20261221-090000-000001".into(),
                reason: "manual".into(),
                path: "Event/Front/clip.mp4".into(),
                time_valid: true,
                started_at: "2026-12-21T09:00:00.000000Z".into(),
                clock: None,
            },
        }
    }
}

/// On the card writer's thread with the hasher behind it (the camera's path): the file is the
/// reference's, and so is every digest. `protect_at` as in [`record`]; `live_from`: the first
/// fragment whose digest must have come from memory.
fn hashed_like_the_reference(case: &Case, protect_at: usize, live_from: usize) {
    for writeback in MODES {
        hashed_in_mode(case, protect_at, live_from, writeback);
    }
}

/// [`hashed_like_the_reference`] one way of pacing the write-back.
fn hashed_in_mode(case: &Case, protect_at: usize, live_from: usize, writeback: Writeback) {
    let dir = tempdir("writev-hash");
    let (ps, _) = params();
    let inputs = case.inputs(&ps);
    let (want, spans) = reference(case, &inputs);
    let rig = Rig::new(writeback);
    let abs = dir.join("Event/Front/clip.mp4");
    let hash = rig.live_hash(&dir, 1);
    let closed = record(
        case,
        &inputs,
        &rig.io,
        &abs,
        Some(hash.clone()),
        Some(protect_at),
    );
    rig.barrier();
    let got = std::fs::read(&abs).unwrap();
    assert!(got == want, "{}: the file differs", case.name);
    assert_eq!(closed.spans, spans, "{}", case.name);
    batches(case, &rig.io, &got);

    // The journal: one line per fragment, each the SHA-256 of the reference's bytes there.
    let (_, lines) = read_journal(&hash.journal).unwrap();
    assert_eq!(lines.len(), spans.len(), "{}", case.name);
    let mut lines = lines;
    lines.sort_by_key(|l| l.i);
    for (i, (line, (off, len))) in lines.iter().zip(&spans).enumerate() {
        let (o, l) = (*off as usize, *len as usize);
        assert_eq!((line.i, line.offset, line.length), (i as u64, *off, *len));
        assert_eq!(
            line.sha256,
            sha(&want[o..o + l]),
            "{}: fragment {i}",
            case.name
        );
        let from = if i >= live_from { "live" } else { "catch_up" };
        assert_eq!(line.hashed, from, "{}: fragment {i}", case.name);
    }

    // The manifest: the whole-file hash is the reference's, and it verifies against the file.
    let h = closed.hash.expect("the clip's hasher job");
    rig.io.to_hasher(Job::Finish {
        id: h.job,
        journal: h.journal.clone(),
        manifest: h.manifest.clone(),
        header: Box::new(h.header),
        closed_at: "2026-12-21T09:00:10.000000Z".into(),
    });
    rig.barrier();
    let (mj, sig) = (
        std::fs::read(&h.manifest.0).unwrap(),
        std::fs::read(&h.manifest.1).unwrap(),
    );
    let v = dtt_core::incident::verify(&mj, &sig, &rig.key.public_key(), &got);
    assert!(v.is_valid(), "{}: {v:?}", case.name);
    let m: serde_json::Value = serde_json::from_slice(&mj).unwrap();
    assert_eq!(m["file"]["sha256"], sha(&want), "{}", case.name);
    assert_eq!(m["file"]["size_bytes"], want.len() as u64, "{}", case.name);
    assert_eq!(
        m["fragments"].as_array().unwrap().len(),
        spans.len(),
        "{}",
        case.name
    );
    let bad: Vec<Event> = rig
        .events
        .try_iter()
        .filter(|e| matches!(e, Event::Failed { .. } | Event::JournalFailed(_)))
        .collect();
    assert!(bad.is_empty(), "{}: {bad:?}", case.name);
    let st = rig.hasher.status();
    assert_eq!(st["failed"], 0, "{}: {st}", case.name);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clip hashed from its first byte: every digest comes from the buffers the write used,
/// walked in file order (the head, then every sample), and is the reference's.
#[test]
fn the_journal_digests_are_what_they_were() {
    for case in &CASES {
        hashed_like_the_reference(case, 0, 0);
    }
}

/// A clip protected mid-way: the fragments from before are read back from the card, the ones
/// after come from memory, and all of them are the reference's.
#[test]
fn a_clip_protected_mid_way_has_the_same_digests_from_card_and_memory() {
    for case in [&CASES[1], &CASES[5]] {
        // Before the first frame of the third second: the init segment and the first
        // fragment are on the card or on their way there, the second is still collected.
        let at = (case.fps * 2) as usize;
        hashed_like_the_reference(case, at, 2);
    }
}

/// A measurement, not a check: what the fragment cut costs the thread that makes it (the
/// engine) on this host, the way it was and the way it is, for a 4K second at the 45 Mbit/s
/// cap with the camera's audio (5.6 MB in 30 samples, 16 PCM frames).
/// `cargo test --release -p recorderd --test fragment_writev -- --ignored --nocapture`
#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn what_the_fragment_cut_costs_on_this_host() {
    const ROUNDS: usize = 40;
    let mut r = Rng(0x0bad_cafe_dead_beef);
    // The buffers of one fragment: a 700 kB key frame, 29 frames of the rest, 16 PCM frames.
    let make = |r: &mut Rng| -> (Vec<Sample>, Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let mut samples = Vec::new();
        let mut video = Vec::new();
        for i in 0..30 {
            let size = if i == 0 { 700_000 } else { 169_000 };
            // The content does not matter to a copy: filled once, cheaply.
            let mut b = vec![(r.next() % 255) as u8 + 1; size];
            b[0] = i as u8;
            samples.push(Sample {
                duration: 3000,
                size: size as u32,
                sync: i == 0,
            });
            video.push(b);
        }
        let audio = (0..16).map(|_| vec![7u8; 2048]).collect();
        (samples, video, audio)
    };
    let pcm = Run::Uniform {
        count: 16 * 1024,
        size: 2,
    };
    let median = |mut us: Vec<f64>| {
        us.sort_by(f64::total_cmp);
        (us[us.len() / 2], us[us.len() - 1])
    };

    // The old cut: each track's samples joined, then joined again behind the moof.
    let mut old_us = Vec::new();
    let mut bytes = 0;
    for seq in 0..ROUNDS as u32 {
        let (samples, video, audio) = make(&mut r);
        let t = Instant::now();
        let mut data = Vec::with_capacity(video.iter().map(Vec::len).sum());
        for v in &video {
            data.extend_from_slice(v);
        }
        let mut pcm_data = Vec::new();
        for a in &audio {
            pcm_data.extend_from_slice(a);
        }
        let runs = [
            TrackRun {
                track_id: 1,
                base_decode_time: 0,
                run: Run::Samples(samples),
                data,
            },
            TrackRun {
                track_id: 2,
                base_decode_time: 0,
                run: pcm.clone(),
                data: pcm_data,
            },
        ];
        let out = old_fragment(seq, &runs);
        drop(runs);
        drop(video);
        old_us.push(t.elapsed().as_secs_f64() * 1e6);
        bytes = out.len();
    }

    // The new cut: the head, and the buffers moved behind it.
    let mut new_us = Vec::new();
    let mut head = 0;
    for seq in 0..ROUNDS as u32 {
        let (samples, video, audio) = make(&mut r);
        let video = video.into_iter().map(Into::into).collect();
        let audio = audio.into_iter().map(Into::into).collect();
        let t = Instant::now();
        let parts = fragment_parts(
            seq,
            vec![
                TrackParts {
                    track_id: 1,
                    base_decode_time: 0,
                    run: Run::Samples(samples),
                    data: video,
                },
                TrackParts {
                    track_id: 2,
                    base_decode_time: 0,
                    run: pcm.clone(),
                    data: audio,
                },
            ],
        );
        new_us.push(t.elapsed().as_secs_f64() * 1e6);
        assert_eq!(parts.len(), bytes);
        head = parts.iter().next().unwrap().len();
    }
    let (old, old_max) = median(old_us);
    let (new, new_max) = median(new_us);
    eprintln!(
        "fragment cut, {bytes} B in 47 buffers: joined {old:.0} us (worst {old_max:.0}), \
         head only {new:.1} us (worst {new_max:.1}), head {head} B"
    );
}
