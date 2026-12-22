//! One clip file being written: fragmenting, writing, fsync policy, write latency, and handing
//! each fragment of a flagged clip to the hasher.
//!
//! Power-safety rules kept here:
//! - The file is append-only. Bytes once written are never rewritten (no `moov` patching, no
//!   `mfra`), so a cut can only damage the tail, and Incident hashes of earlier fragments stay
//!   valid.
//! - The init segment is written and synced with its directory entry when the file is
//!   created, so a file that exists after a cut always starts with a complete init segment
//!   unless the cut hit those first milliseconds (recovery deletes such files).
//! - Each fragment is one append of `moof`+`mdat` (one `writev`, or one per
//!   [`crate::writer::WRITEV_BUFFERS`] buffers), followed by `fdatasync` every
//!   [`FsyncPolicy::every_fragments`] fragments (every fragment while protected or after a
//!   power-loss warning). The loss window after a cut is therefore the unsynced fragments plus
//!   the one being collected, plus (camera) what waits in the card writer's queue (bounded by
//!   [`crate::writer::Writeback::writer_bytes`], empty while the card keeps up). Media in RAM
//!   was the same budget as before the writer existed, where it waited in the engine queue;
//!   paced write-back has twice it ([`crate::writer::PACED_WRITER_BYTES`]).
//! - Who counts the fragments is the file's [`SyncRole`]. The file of the stream that leads
//!   its clip set counts its own, and its fragment that is due takes the set's other files
//!   along in one burst ([`crate::writer::SyncAfter::Burst`]): the card commits once for the
//!   set, not once per stream at unrelated moments. A file that is led does not sync by its
//!   own count. At the leader's sync it has written at most as many fragments since the last
//!   one as the leader has, give or take the one in flight, so its loss window is the
//!   leader's plus at most one fragment: with 1 s fragments and a sync every second one, up
//!   to 2 written fragments and the one being collected, where a file on its own count has
//!   up to 1 written and the one being collected. A leader that gives no frames for a
//!   quarter of a second leads no more: the engine has the files it led synced at once and
//!   they count for themselves ([`crate::engine::LEADER_SILENT_US`]), long before the
//!   silence is called a fault. If no burst comes though the leader's frames do (they are
//!   being dropped at the card writer's queue), the led file syncs itself once it is
//!   [`LED_GRACE`] fragments past its own count.
//! - The low-resolution companion of a protected set keeps the loop's count
//!   ([`ClipWriter::sync_every`]): it is in every second burst, so a cut can cost it 2
//!   written fragments and the one being collected. Until S08 it was synced with every
//!   fragment while its set was protected (1 written fragment less at a cut). It carries no
//!   Incident hashes; the main files, which do, are in every burst.
//!
//! The I/O itself goes through [`Io`] ([`crate::writer`]): on the camera the card writer
//! thread does it in order, so this type only builds fragments and keeps the file's layout.
//!
//! No sample is copied here (the engine thread). A pending sample is a reference into the
//! buffer the encoder read made ([`NalUnits::sample`]; until S21 a copy), and at the fragment
//! cut [`ClipWriter::flush`] builds the `moof` and the `mdat` header, about 0.5 kB, and those
//! buffers go to the card writer behind it as they are ([`Parts`]). Until S14 every recorded byte
//! was copied twice more there, into two new buffers of a fragment's size.
//!
//! No SHA-256 runs here either: a flagged clip queues a hasher job behind each fragment's
//! write, with the same buffers ([`crate::incident`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::h265::{self, ParamSets, SpsInfo};
use crate::hal::{AudioCodec, AudioConfig, AudioFrame, StreamId, StreamKind};
use crate::incident::{FragmentBytes, Job, JournalOp, LiveHash};
use crate::mp4::VIDEO_TIMESCALE;
use crate::mp4::write::{
    HevcEntry, Parts, Run, Sample, TrackParts, TrackSpec, aligned_init, aligned_parts,
};
use crate::nalus::{NalUnits, SampleBytes};
use crate::pipeline::FrameCount;
use crate::writer::{BURST_OTHERS, Io, Op, SyncAfter, WorkerEnv};

/// When to `fdatasync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsyncPolicy {
    /// Sync after this many fragments of a loop clip (1 = every fragment).
    pub every_fragments: u32,
    /// Sync after this many fragments of a protected clip.
    pub protected_every: u32,
}

impl Default for FsyncPolicy {
    fn default() -> Self {
        Self {
            every_fragments: 2,
            protected_every: 1,
        }
    }
}

/// Who counts a file's fragments toward its next `fdatasync` (module docs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SyncRole {
    /// The file itself, by [`FsyncPolicy`]: no stream leads its clip set now.
    #[default]
    Alone,
    /// The file itself, and its fragment that is due syncs the set's other files behind it
    /// ([`ClipWriter::set_burst`]).
    Lead,
    /// The leader's bursts. The file syncs itself only when none came for [`LED_GRACE`]
    /// fragments past its own count.
    Led,
}

/// How many fragments past its own count a led file waits for the leader's burst before it
/// syncs itself. The leader's burst normally finds it at its count, or one past it when the
/// two streams' fragments end at nearly the same time; two is past both. A leader that has
/// stopped giving frames is not waited for this long: the engine sees that within a quarter
/// of a second ([`crate::engine::LEADER_SILENT_US`]).
pub const LED_GRACE: u32 = 2;

/// Writer settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WriterConfig {
    /// Target fragment duration.
    pub fragment_us: u64,
    /// `hvc1` or `hev1`.
    pub entry: HevcEntry,
    /// Nominal frame rate (duration of the very last sample).
    pub fps: f64,
    /// fsync policy.
    pub fsync: FsyncPolicy,
}

/// Result of one fragment write (direct I/O at once; the card writer's later, as
/// [`crate::writer::Event::Written`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WriteStat {
    /// Bytes written.
    pub bytes: usize,
    /// Time the whole op took: the `write`, the `fdatasync` if one ran (and those of the
    /// files a burst synced behind it), the card hook and the journal lines that went with
    /// the sync, milliseconds (what `sd.write_latency_ms` is made from).
    pub latency_ms: f64,
    /// Whether it was synced.
    pub synced: bool,
    /// Of that, the `write` itself (with the simulation's slow-card hook), milliseconds. With
    /// paced write-back ([`crate::writer::Writeback::Paced`]) the waits for the card between
    /// its slices are part of it.
    pub write_ms: f64,
    /// Of the `write`, the waits for the write-back of earlier slices, milliseconds (0
    /// unless the write-back is paced, and for a fragment too small to make a wait due). A
    /// fragment written directly ([`crate::stage`]) waits for the card all along.
    pub wait_ms: f64,
    /// The `fdatasync` of the fragment's own file, milliseconds (0 if none ran).
    pub sync_ms: f64,
    /// Incident journal lines appended right after the sync, milliseconds (0 if none were
    /// due).
    pub journal_ms: f64,
}

struct PendingVideo {
    pts_us: u64,
    key: bool,
    data: SampleBytes,
}

struct AudioTrack {
    config: AudioConfig,
    frames: Vec<AudioFrame>,
    next_dt: Option<u64>,
}

impl AudioTrack {
    fn frame_samples(&self, f: &AudioFrame) -> u64 {
        match self.config.codec {
            AudioCodec::Aac { .. } => 1024,
            AudioCodec::PcmS16le => {
                (f.data.len() / (2 * usize::from(self.config.channels.max(1)))) as u64
            }
        }
    }
}

/// A closed clip ([`ClipWriter::close`]).
pub struct Closed {
    /// Final length.
    pub len: u64,
    /// The clip's hasher job, if it is flagged.
    pub hash: Option<LiveHash>,
    /// The last fragment's write, if one was pending.
    pub stat: Option<WriteStat>,
    /// Spans written: index 0 is the init segment, then one per fragment. Taken from the
    /// writer, so closing never reads the clip back (CAMERA-ISSUES R13: re-reading a 270 MB 4K
    /// clip from the card held the engine thread about 15 s at every clip change).
    pub spans: Vec<(u64, u64)>,
    /// Frames written against what the clip's span implies.
    pub frames: FrameCount,
}

/// A clip file being written.
pub struct ClipWriter {
    /// Path relative to the SD root (e.g. `Normal/Front/NO…F.mp4`).
    pub rel: String,
    /// Absolute path.
    pub abs: PathBuf,
    /// Stream (for the writer's events).
    pub stream: StreamId,
    /// File id at the writer.
    pub id: u64,
    io: Io,
    offset: u64,
    /// Intervals between video samples (µs), for [`FrameCount`].
    intervals: Vec<u32>,
    /// Spans written: index 0 is the init segment, then one per fragment.
    pub spans: Vec<(u64, u64)>,
    seq: u32,
    first_pts_us: u64,
    last_pts_us: u64,
    video: Vec<PendingVideo>,
    frag_start_us: u64,
    audio: Option<AudioTrack>,
    unsynced: u32,
    /// Who counts this file's fragments toward its next sync. The engine sets it before
    /// each sample: it knows which stream leads and whether that stream has a file open.
    pub role: SyncRole,
    /// The files the next syncing fragment takes along ([`ClipWriter::set_burst`]).
    burst: [u64; BURST_OTHERS],
    cfg: WriterConfig,
    /// Protected (Event/marked): a main file syncs every fragment ([`ClipWriter::sync_every`]).
    pub protected: bool,
    /// The hasher job its fragments go to, while flagged ([`ClipWriter::start_hash`]).
    pub hash: Option<LiveHash>,
    /// Parameter sets of this file (a change starts a new file).
    pub ps: ParamSets,
    /// What the newest fragment cut in [`ClipWriter::push_video`] took, until it is taken.
    cut_ms: Option<f64>,
}

fn dt90k(us: u64) -> u64 {
    us * u64::from(VIDEO_TIMESCALE) / 1_000_000
}

impl ClipWriter {
    /// Creates the file and writes the init segment (synced, with its directory), with I/O
    /// done at once in this thread.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        abs: &Path,
        rel: &str,
        ps: ParamSets,
        sps: SpsInfo,
        audio: Option<AudioConfig>,
        cfg: WriterConfig,
        first_pts_us: u64,
        hash: Option<LiveHash>,
        at: &str,
    ) -> io::Result<Self> {
        let (io, _) = Io::direct(WorkerEnv::default());
        Self::create_with(
            io,
            StreamId::FRONT_MAIN,
            abs,
            rel,
            ps,
            sps,
            audio,
            cfg,
            first_pts_us,
            hash,
            at,
        )
    }

    /// [`ClipWriter::create`] through `io` (the card writer on the camera: the create is
    /// queued and its failure comes back as an event).
    #[allow(clippy::too_many_arguments)]
    pub fn create_with(
        io: Io,
        stream: StreamId,
        abs: &Path,
        rel: &str,
        ps: ParamSets,
        sps: SpsInfo,
        audio: Option<AudioConfig>,
        cfg: WriterConfig,
        first_pts_us: u64,
        hash: Option<LiveHash>,
        at: &str,
    ) -> io::Result<Self> {
        let mut tracks = vec![TrackSpec::Video {
            ps: ps.clone(),
            sps,
            entry: cfg.entry,
        }];
        if let Some(a) = &audio {
            tracks.push(TrackSpec::Audio(a.clone()));
        }
        // A file that is written directly is a multiple of the card's unit after every op.
        let align = io.align(stream);
        let init = aligned_init(&tracks, align);
        let id = io.next_id();
        let init_len = init.len() as u64;
        // A clip flagged from its first byte: the init segment is its fragment 0 (about 1 kB,
        // copied for the hasher).
        let first = hash.as_ref().map(|_| Arc::new(Parts::from(init.clone())));
        io.submit(Op::Create {
            id,
            stream,
            abs: abs.to_owned(),
            rel: rel.to_owned(),
            init,
        })?;
        if let (Some(h), Some(bytes)) = (&hash, first) {
            open_journal(&io, h, abs, id);
            io.to_hasher(Job::Start {
                id: h.job,
                file: abs.to_owned(),
                clip: Some(id),
                spans: Vec::new(),
            });
            io.to_hasher(Job::Fragment {
                id: h.job,
                clip: id,
                i: 0,
                offset: 0,
                len: init_len,
                bytes: Some(FragmentBytes::new(bytes)),
                at: at.to_owned(),
            });
        }
        let w = Self {
            rel: rel.to_owned(),
            abs: abs.to_owned(),
            stream,
            id,
            io,
            offset: init_len,
            intervals: Vec::new(),
            spans: vec![(0, init_len)],
            seq: 0,
            first_pts_us,
            last_pts_us: first_pts_us,
            video: Vec::new(),
            frag_start_us: first_pts_us,
            audio: audio.map(|config| AudioTrack {
                config,
                frames: Vec::new(),
                next_dt: None,
            }),
            unsynced: 0,
            role: SyncRole::Alone,
            burst: [0; BURST_OTHERS],
            cfg,
            protected: false,
            hash,
            ps,
            cut_ms: None,
        };
        Ok(w)
    }

    /// Starts hashing this file mid-way (a protect): the journal is created after
    /// everything queued so far, what is written by then is read back by the hasher, and
    /// every fragment from now on goes to it with its bytes as it is written.
    pub fn start_hash(&mut self, hash: LiveHash) {
        open_journal(&self.io, &hash, &self.abs, self.id);
        let spans = self
            .spans
            .iter()
            .enumerate()
            .map(|(i, (o, l))| (i as u64, *o, *l))
            .collect();
        self.io.to_hasher(Job::Start {
            id: hash.job,
            file: self.abs.clone(),
            clip: Some(self.id),
            spans,
        });
        self.hash = Some(hash);
    }

    /// Bytes in the file.
    pub fn len(&self) -> u64 {
        self.offset
    }

    /// True before any fragment.
    pub fn is_empty(&self) -> bool {
        self.spans.len() <= 1
    }

    /// Presentation time of the first sample.
    pub fn first_pts_us(&self) -> u64 {
        self.first_pts_us
    }

    /// Presentation time of the newest sample.
    pub fn last_pts_us(&self) -> u64 {
        self.last_pts_us
    }

    /// Video samples collected for the next fragment (the frame ledger's "in a fragment").
    pub fn pending_frames(&self) -> u64 {
        self.video.len() as u64
    }

    /// Fragments handed to the card writer since the last sync of this file was queued: its
    /// own, or a burst's ([`ClipWriter::burst_queued`]).
    pub fn unsynced(&self) -> u32 {
        self.unsynced
    }

    /// Fragments between two syncs of this file on its own count: the policy's count for
    /// a protected clip if it is a protected main file, else the loop's. A low-resolution
    /// file keeps the loop's count while its set is protected (module docs), here and
    /// where the engine puts it into a leader's burst, which asks this: counted by the
    /// protected figure here alone, it reached its own limit one fragment before the
    /// burst that was to take it whenever it cut ahead of the main stream, and synced
    /// alone.
    pub fn sync_every(&self) -> u32 {
        let every = if self.protected && self.stream.kind == StreamKind::Main {
            self.cfg.fsync.protected_every
        } else {
            self.cfg.fsync.every_fragments
        };
        every.max(1)
    }

    /// Whether [`ClipWriter::push_video`] with this time cuts a fragment that syncs on this
    /// file's own count. A leader's engine asks before the push, to name the files that
    /// fragment takes along ([`ClipWriter::set_burst`]).
    pub fn cut_will_sync(&self, pts_us: u64) -> bool {
        let pts_us = pts_us.max(self.last_pts_us);
        self.role != SyncRole::Led
            && !self.video.is_empty()
            && pts_us.saturating_sub(self.frag_start_us) >= self.cfg.fragment_us
            && self.unsynced + 1 >= self.sync_every()
    }

    /// The files (writer ids, 0 for none) this leader's next syncing fragment syncs behind
    /// itself, in this order. Used by that fragment and then forgotten.
    pub fn set_burst(&mut self, others: [u64; BURST_OTHERS]) {
        self.burst = others;
    }

    /// A leader's burst that names this file was queued: it syncs every fragment handed to
    /// the card writer so far, and the count starts again.
    pub fn burst_queued(&mut self) {
        self.unsynced = 0;
    }

    /// Adds one access unit; its buffer is shared, not copied. Cuts a fragment first when the
    /// pending samples span the fragment duration.
    pub fn push_video(
        &mut self,
        pts_us: u64,
        key: bool,
        au: &NalUnits,
        at: &str,
    ) -> io::Result<Option<WriteStat>> {
        let pts_us = pts_us.max(self.last_pts_us);
        if self.seq > 0 || !self.video.is_empty() {
            self.intervals
                .push(u32::try_from(pts_us - self.last_pts_us).unwrap_or(u32::MAX));
        }
        let mut stat = None;
        if !self.video.is_empty()
            && pts_us.saturating_sub(self.frag_start_us) >= self.cfg.fragment_us
        {
            let t = Instant::now();
            stat = self.flush(Some(pts_us), at)?;
            self.cut_ms = Some(t.elapsed().as_secs_f64() * 1000.0);
        }
        if self.video.is_empty() {
            self.frag_start_us = pts_us;
        }
        self.video.push(PendingVideo {
            pts_us,
            key,
            data: au.sample(self.cfg.entry),
        });
        self.last_pts_us = pts_us;
        Ok(stat)
    }

    /// What the fragment cut of the last [`ClipWriter::push_video`] took, milliseconds, if
    /// that call cut one: building the head and handing the fragment to the writer (with the
    /// card work in line, as in a simulation, the write too). The engine's `cut` step.
    pub fn take_cut_ms(&mut self) -> Option<f64> {
        self.cut_ms.take()
    }

    /// Adds one audio frame (frames before the file's first video sample are dropped).
    pub fn push_audio(&mut self, f: &AudioFrame) {
        if f.pts_us < self.first_pts_us {
            return;
        }
        if let Some(a) = &mut self.audio {
            a.frames.push(f.clone());
        }
    }

    /// Writes the pending samples as one fragment. `end_us` is the time of the next video
    /// sample (gives the last sample's duration and which audio frames belong here); `None`
    /// when closing: nominal duration, and all audio.
    ///
    /// Only the `moof` and the `mdat` header are built here. The sample buffers are not
    /// copied: they move into the write as they are, and the hasher job of a flagged clip
    /// shares them.
    pub fn flush(&mut self, end_us: Option<u64>, at: &str) -> io::Result<Option<WriteStat>> {
        if self.video.is_empty() && self.audio.as_ref().is_none_or(|a| a.frames.is_empty()) {
            return Ok(None);
        }
        let mut tracks = Vec::with_capacity(2);
        // From here the pending samples are in `tracks`: the writer counts them written or
        // failed once it has the fragment; lost before that, they are counted here.
        let frames = self.video.len() as u32;
        if !self.video.is_empty() {
            let nominal = (1_000_000.0 / self.cfg.fps.max(1.0)) as u64;
            let base = dt90k(self.video[0].pts_us - self.first_pts_us);
            let mut samples = Vec::with_capacity(self.video.len());
            for (i, v) in self.video.iter().enumerate() {
                let next = self
                    .video
                    .get(i + 1)
                    .map(|n| n.pts_us)
                    .or(end_us)
                    .unwrap_or(v.pts_us + nominal);
                let d = dt90k(next - self.first_pts_us) - dt90k(v.pts_us - self.first_pts_us);
                samples.push(Sample {
                    duration: d.max(1) as u32,
                    size: v.data.len() as u32,
                    sync: v.key,
                });
            }
            tracks.push(TrackParts {
                track_id: 1,
                base_decode_time: base,
                run: Run::Samples(samples),
                data: self.video.drain(..).map(|v| v.data).collect(),
            });
        }
        if let Some(a) = &mut self.audio {
            let cut = end_us.unwrap_or(u64::MAX);
            let n = a.frames.iter().take_while(|f| f.pts_us < cut).count();
            if n > 0 {
                let rate = u64::from(a.config.sample_rate);
                let from_pts = (a.frames[0].pts_us - self.first_pts_us) * rate / 1_000_000;
                // Keep the audio timeline continuous unless the source jumped (gap > 2 frames).
                let base = match a.next_dt {
                    Some(n) if n.abs_diff(from_pts) <= 2 * 1024 => n,
                    _ => from_pts,
                };
                let mut total = 0u64;
                let run = match a.config.codec {
                    AudioCodec::Aac { .. } => {
                        let mut s = Vec::with_capacity(n);
                        for f in &a.frames[..n] {
                            s.push(Sample {
                                duration: 1024,
                                size: f.data.len() as u32,
                                sync: true,
                            });
                            total += 1024;
                        }
                        Run::Samples(s)
                    }
                    AudioCodec::PcmS16le => {
                        for f in &a.frames[..n] {
                            total += a.frame_samples(f);
                        }
                        Run::Uniform {
                            count: total as u32,
                            size: 2 * u32::from(a.config.channels.max(1)),
                        }
                    }
                };
                a.next_dt = Some(base + total);
                tracks.push(TrackParts {
                    track_id: 2,
                    base_decode_time: base,
                    run,
                    data: a.frames.drain(..n).map(|f| f.data.into()).collect(),
                });
            }
        }
        if tracks.is_empty() {
            return Ok(None);
        }
        self.seq += 1;
        // The same buffers for the write and, if the clip is flagged, for the hasher.
        let align = self.io.align(self.stream);
        let bytes = Arc::new(aligned_parts(self.seq, tracks, align));
        self.unsynced += 1;
        let every = self.sync_every();
        let sync = match self.role {
            // The leader's burst syncs this file; past the grace none came, and it syncs
            // itself.
            SyncRole::Led if self.unsynced < every + LED_GRACE => SyncAfter::No,
            _ if self.unsynced < every => SyncAfter::No,
            SyncRole::Lead => SyncAfter::Burst(std::mem::take(&mut self.burst)),
            SyncRole::Alone | SyncRole::Led => SyncAfter::Alone,
        };
        if sync.syncs() {
            self.unsynced = 0;
        }
        let i = self.spans.len() as u64;
        let off = self.offset;
        let len = bytes.len() as u64;
        self.spans.push((off, len));
        self.offset += len;
        let stat = self.io.submit(Op::Write {
            id: self.id,
            stream: self.stream,
            bytes: bytes.clone(),
            offset: off,
            sync,
            end_us,
            frames,
        })?;
        // Behind the write: the card writer passes it on once the fragment is written, so the
        // hasher never reads or journals what is not on the card. Nothing is hashed here.
        if let Some(h) = &self.hash {
            self.io.to_hasher(Job::Fragment {
                id: h.job,
                clip: self.id,
                i,
                offset: off,
                len,
                bytes: Some(FragmentBytes::new(bytes)),
                at: at.to_owned(),
            });
        }
        Ok(stat)
    }

    /// Syncs now (power-loss warning).
    pub fn sync(&mut self) -> io::Result<()> {
        self.unsynced = 0;
        self.io.submit(Op::Sync { id: self.id }).map(|_| ())
    }

    /// Writes what is pending and syncs.
    pub fn close(mut self, at: &str) -> io::Result<Closed> {
        let stat = self.flush(None, at)?;
        self.io.submit(Op::Close {
            id: self.id,
            stream: self.stream,
        })?;
        Ok(Closed {
            len: self.offset,
            hash: self.hash.take(),
            stat,
            spans: std::mem::take(&mut self.spans),
            frames: FrameCount::from_intervals(&self.intervals),
        })
    }
}

impl Drop for ClipWriter {
    /// A file given up with samples pending (its create failed on the writer): the frame
    /// ledger counts them lost. After [`ClipWriter::close`] nothing is pending.
    fn drop(&mut self) {
        if !self.video.is_empty() {
            self.io.frames_lost(self.stream, self.video.len() as u64);
        }
    }
}

/// Queues the creation of a flagged clip's journal, bound to the clip while the writer has it
/// open: a line is appended only once the bytes it names are synced.
fn open_journal(io: &Io, hash: &LiveHash, media: &Path, clip: u64) {
    io.journal(JournalOp::Open {
        job: hash.job,
        path: hash.journal.clone(),
        header: Box::new(hash.header.clone()),
        media: media.to_owned(),
        clip: Some(clip),
    });
}

/// Parameter sets and SPS of a key frame, if it carries them.
pub fn key_params(au: &NalUnits) -> Option<(ParamSets, SpsInfo)> {
    let ps = ParamSets::from_nals(au.nals())?;
    let sps = h265::parse_sps(&ps.sps)?;
    Some((ps, sps))
}
