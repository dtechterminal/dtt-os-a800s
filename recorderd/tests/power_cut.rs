//! Power-cut tests: a clip cut at every class of byte offset (inside the init segment, inside a
//! box header, inside `moof`, inside `mdat`, exactly between fragments, one byte either side)
//! and with a zero-filled tail (a FAT size update that reached the card before the data) is
//! repaired by the recovery pass to the last complete fragment, parses cleanly and plays
//! (ffprobe decodes every kept frame without an error). Then the same through the engine: a
//! protected clip cut mid-fragment gets its Incident manifest completed and signed at boot.
//!
//! Since the hasher and the card writer share the Incident journal (restructure S04): an
//! Event clip is cut at every step of the card writer, with what a cut keeps for certain (the
//! synced bytes) and with a torn tail, and at each step every journal line must name bytes
//! that were synced before it; the next start completes and signs the manifest every time.
//! And a journal that is lines short because the hasher was behind is completed the same way.
//!
//! Since the clip set syncs in one burst (restructure S08): the front's fragment that is due
//! syncs the front's file, then the rear's, then the low-resolution file, and only then are
//! the journal lines of all of them appended. A cut at any step of a burst loses no stream
//! more than two written fragments, and the rear's Event clip, which the front's bursts
//! sync, is cut at every step like the front's. The low-resolution file of a protected set
//! is in every second burst and never syncs for itself, whichever of the front's two
//! streams the engine hears first.

mod common;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{CardEvent, StepLog, probe, tempdir};
use recorderd::clip::{ClipWriter, FsyncPolicy, WriterConfig, key_params};
use recorderd::hal::sim::{
    AdtsAudioSource, FileVideoSource, PcmAudioSource, make_aac, make_h265, make_pcm,
};
use recorderd::hal::{AudioSource, CardStep, StreamId, VideoSource};
use recorderd::mp4::parse::{Layout, scan_bytes};
use recorderd::mp4::write::HevcEntry;
use recorderd::recovery::{FileOutcome, recover_file, recover_tail};

#[derive(Clone, Copy, PartialEq)]
enum Audio {
    None,
    Aac,
    Pcm,
}

/// A 3 s clip of 320×180 at 30 fps with 0.5 s fragments.
fn make_clip(dir: &Path, audio: Audio, entry: HevcEntry) -> (PathBuf, Vec<u8>) {
    let media = common::media();
    std::fs::create_dir_all(&media).unwrap();
    let spec = recorderd::hal::sim::VideoSpec {
        width: 320,
        height: 180,
        fps: 30,
        seconds: 4,
        pattern: "testsrc2".into(),
    };
    let h265 = media.join("pc-320x180.h265");
    make_h265(&spec, &h265).unwrap();
    let mut v = FileVideoSource::open(&h265, StreamId::FRONT_MAIN, 30.0, 0, 3_000_000).unwrap();
    let mut a: Option<Box<dyn AudioSource>> = match audio {
        Audio::None => None,
        Audio::Aac => {
            let p = media.join("audio-16k-10s.aac");
            make_aac(10, 16_000, &p).unwrap();
            Some(Box::new(AdtsAudioSource::open(&p, 3_000_000).unwrap()))
        }
        Audio::Pcm => {
            let p = media.join("audio-16k-10s.pcm");
            make_pcm(10, 16_000, &p).unwrap();
            Some(Box::new(
                PcmAudioSource::open(&p, 16_000, 3_000_000).unwrap(),
            ))
        }
    };
    let cfg = WriterConfig {
        fragment_us: 500_000,
        entry,
        fps: 30.0,
        fsync: FsyncPolicy::default(),
    };
    let first = v.next_au().unwrap().unwrap();
    let (ps, sps) = key_params(&first.data).unwrap();
    let path = dir.join("NO20261218-090000-000001F.mp4");
    let mut w = ClipWriter::create(
        &path,
        "x",
        ps,
        sps,
        a.as_ref().map(|a| a.config()),
        cfg,
        0,
        None,
        "t",
    )
    .unwrap();
    let mut next_audio = a.as_mut().and_then(|a| a.next_frame().unwrap());
    let mut au = Some(first);
    while let Some(x) = au {
        while let Some(f) = next_audio.take() {
            if f.pts_us > x.pts_us {
                next_audio = Some(f);
                break;
            }
            w.push_audio(&f);
            next_audio = a.as_mut().and_then(|a| a.next_frame().unwrap());
        }
        w.push_video(x.pts_us, x.key, &x.data, "t").unwrap();
        au = v.next_au().unwrap();
    }
    if let Some(f) = next_audio {
        w.push_audio(&f);
    }
    let closed = w.close("t").unwrap();
    let bytes = std::fs::read(&path).unwrap();
    // The spans the writer reports on close are the file's own layout (the engine uses them
    // instead of reading the clip back: CAMERA-ISSUES R13).
    let l = scan_bytes(&bytes);
    assert!(l.problem.is_none(), "{:?}", l.problem);
    let mut want = vec![(0, l.init_len)];
    want.extend(l.fragments.iter().map(|f| (f.offset, f.len)));
    assert_eq!(closed.spans, want);
    assert_eq!(closed.len, bytes.len() as u64);
    (path, bytes)
}

/// Every box boundary of a clean layout.
fn boundaries(full: &[u8], l: &Layout) -> Vec<u64> {
    let ftyp = u64::from(u32::from_be_bytes(full[0..4].try_into().unwrap()));
    let mut b = vec![0, 8, ftyp, ftyp + 8, l.init_len];
    for f in &l.fragments {
        let moof = u64::from(u32::from_be_bytes(
            full[f.offset as usize..f.offset as usize + 4]
                .try_into()
                .unwrap(),
        ));
        b.extend([
            f.offset,
            f.offset + 8,
            f.offset + moof,
            f.offset + moof + 8,
            f.offset + f.len,
        ]);
    }
    b
}

/// Length recovery must keep for a cut at `off`: the last complete fragment end, or 0
/// (deleted) inside the init segment.
fn expected_keep(l: &Layout, off: u64) -> u64 {
    if off < l.init_len {
        return 0;
    }
    l.fragments
        .iter()
        .map(|f| f.offset + f.len)
        .filter(|end| *end <= off)
        .max()
        .unwrap_or(l.init_len)
}

fn video_samples_up_to(l: &Layout, keep: u64) -> u64 {
    l.fragments
        .iter()
        .filter(|f| f.offset + f.len <= keep)
        .flat_map(|f| &f.moof.trafs)
        .filter(|t| t.track_id == 1)
        .map(|t| t.samples.len() as u64)
        .sum()
}

fn cut_and_recover(
    dir: &Path,
    full: &[u8],
    off: u64,
    tail: Option<&[u8]>,
) -> (FileOutcome, Option<Vec<u8>>) {
    let p = dir.join(format!("cut-{off}.mp4"));
    let mut b = full[..off as usize].to_vec();
    if let Some(t) = tail {
        b.extend_from_slice(t);
    }
    // The start-up pass, which reads the media of the last fragments only, finds the same.
    std::fs::write(&p, &b).unwrap();
    let (tail_out, layout) = recover_tail(&p).unwrap();
    let tail_after = std::fs::read(&p).ok();
    std::fs::write(&p, &b).unwrap();
    let out = recover_file(&p).unwrap();
    let after = std::fs::read(&p).ok();
    assert_eq!(out, tail_out, "cut at {off}");
    assert!(after == tail_after, "cut at {off}");
    assert_eq!(
        layout.map(|l| l.valid_len),
        after.as_ref().map(|a| a.len() as u64)
    );
    let _ = std::fs::remove_file(&p);
    (out, after)
}

fn truncation_classes(audio: Audio, entry: HevcEntry) {
    let dir = tempdir("powercut");
    let (_path, full) = make_clip(&dir, audio, entry);
    let l = scan_bytes(&full);
    assert!(l.is_clean(), "{:?}", l.problem);
    assert!(l.fragments.len() >= 6, "{} fragments", l.fragments.len());
    let n = full.len() as u64;

    let mut offsets: BTreeSet<u64> = BTreeSet::new();
    // Exhaustive over the init segment and the first fragment's headers.
    for o in 0..=(l.init_len + 64).min(n) {
        offsets.insert(o);
    }
    // Every boundary, a byte either side, inside each header, and midpoints.
    let b = boundaries(&full, &l);
    for (i, x) in b.iter().enumerate() {
        for d in [-1i64, 0, 1, 4, 7, 9, 15] {
            let o = *x as i64 + d;
            if (0..=n as i64).contains(&o) {
                offsets.insert(o as u64);
            }
        }
        if let Some(y) = b.get(i + 1) {
            offsets.insert((x + y) / 2);
        }
    }
    // Pseudo-random offsets.
    let mut r = 0x2545_f491_4f6c_dd1du64;
    for _ in 0..200 {
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        offsets.insert(r % (n + 1));
    }
    let mut probed: BTreeSet<u64> = BTreeSet::new();
    for off in &offsets {
        let keep = expected_keep(&l, *off);
        let (outcome, after) = cut_and_recover(&dir, &full, *off, None);
        if keep == 0 {
            assert_eq!(outcome, FileOutcome::Deleted, "cut at {off}");
            continue;
        }
        let after = after.unwrap();
        assert_eq!(after.len() as u64, keep, "cut at {off}: {outcome:?}");
        assert_eq!(
            &after[..],
            &full[..keep as usize],
            "recovery only truncates"
        );
        assert!(scan_bytes(&after).is_clean());
        // Play each distinct result once.
        if probed.insert(keep) {
            let p = dir.join(format!("play-{keep}.mp4"));
            std::fs::write(&p, &after).unwrap();
            let pr = probe(&p);
            assert_eq!(
                pr.video_frames,
                video_samples_up_to(&l, keep),
                "cut at {off}"
            );
            assert_eq!(pr.codecs[0], "hevc");
            if audio != Audio::None && keep > l.init_len {
                assert_eq!(pr.codecs.len(), 2, "audio track kept: {:?}", pr.codecs);
            }
        }
    }
    // Every fragment boundary was played.
    assert!(probed.len() > l.fragments.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cut_at_every_offset_class_aac() {
    truncation_classes(Audio::Aac, HevcEntry::Hvc1);
}

#[test]
fn cut_at_every_offset_class_pcm() {
    truncation_classes(Audio::Pcm, HevcEntry::Hvc1);
}

#[test]
fn cut_at_every_offset_class_hev1_video_only() {
    truncation_classes(Audio::None, HevcEntry::Hev1);
}

/// FAT can record a larger file size before the data clusters are written: the tail reads
/// as zeros. Whole zero fragments and a real `moof` whose `mdat` payload is zeros are both
/// cut off.
#[test]
fn zero_filled_tail_is_cut() {
    let dir = tempdir("zerotail");
    let (_p, full) = make_clip(&dir, Audio::Aac, HevcEntry::Hvc1);
    let l = scan_bytes(&full);
    let f2 = &l.fragments[2];
    // Zeros where fragment 2 should be.
    let zeros = vec![0u8; f2.len as usize];
    let (_, after) = cut_and_recover(&dir, &full, f2.offset, Some(&zeros));
    assert_eq!(after.unwrap().len() as u64, f2.offset);
    // Fragment 2's moof and mdat header intact, its payload zeros.
    let moof = u64::from(u32::from_be_bytes(
        full[f2.offset as usize..f2.offset as usize + 4]
            .try_into()
            .unwrap(),
    ));
    let head = f2.offset + moof + 8;
    let payload_zeros = vec![0u8; (f2.offset + f2.len - head) as usize];
    let (_, after) = cut_and_recover(&dir, &full, head, Some(&payload_zeros));
    let after = after.unwrap();
    assert_eq!(after.len() as u64, f2.offset);
    let p = dir.join("z.mp4");
    std::fs::write(&p, &after).unwrap();
    assert_eq!(probe(&p).video_frames, video_samples_up_to(&l, f2.offset));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The engine path: an Event clip being written when power goes. The card keeps a partial
/// last fragment; at the next start recovery cuts it, and the manifest is completed from the
/// journal (catch-up and live hashes) and signed. dtt-core's verifier accepts it.
#[test]
fn engine_power_cut_mid_event_clip() {
    use recorderd::runner::{SimOptions, run_merged};
    let dir = tempdir("enginecut");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(200);
    spec.impacts = vec![(65_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let (_tx, rx) = recorderd::runner::queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            end_us: Some(95_500_000),
            ..Default::default()
        },
    )
    .unwrap();
    engine.hasher_barrier();
    let key = engine.device_public_key();
    drop(engine); // power cut: no shutdown, pending samples lost

    let front = sd.join("Event/Front/EV20261218-090100-000002F.mp4");
    let journal = sd.join("Event/.h_Front/EV20261218-090100-000002F.mp4.manifest.partial");
    assert!(
        front.exists() && journal.exists(),
        "event clip and journal exist"
    );
    // Cut inside the last fragment's mdat.
    let full = std::fs::read(&front).unwrap();
    let l = scan_bytes(&full);
    let last = l.fragments.last().unwrap();
    let cut = last.offset + last.len - 1000;
    std::fs::write(&front, &full[..cut as usize]).unwrap();

    // Next boot.
    let spec2 = common::spec(1);
    let env2 = recorderd::simulation::build(&spec2, &sd, &data).unwrap();
    drop(env2);
    assert!(!journal.exists(), "journal consumed");
    let after = std::fs::read(&front).unwrap();
    assert_eq!(after.len() as u64, last.offset);
    probe(&front);
    let mj = std::fs::read(sd.join("Event/.h_Front/EV20261218-090100-000002F.mp4.manifest.json"))
        .unwrap();
    let sig = std::fs::read(sd.join("Event/.h_Front/EV20261218-090100-000002F.mp4.manifest.sig"))
        .unwrap();
    let v = dtt_core::incident::verify(&mj, &sig, &key, &after);
    assert!(v.is_valid(), "{v:?}");
    let m: serde_json::Value = serde_json::from_slice(&mj).unwrap();
    let hashed: BTreeSet<&str> = m["fragments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["hashed"].as_str().unwrap())
        .collect();
    assert_eq!(hashed, BTreeSet::from(["catch_up", "live"]));
    assert!(
        m["clock"]["gps_utc"].is_string(),
        "GPS time beside the camera clock"
    );
    // The repair is in the activity log, and the log verifies.
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(log.contains("\"kind\":\"recover\""));
    assert!(
        recorderd::activity::verify_file(&data.join("activity.jsonl"), Some(&key))
            .unwrap()
            .ok()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// One clip as the card writer's steps describe it.
#[derive(Default, Clone)]
struct ClipState {
    /// Its media path once it has a journal (the Event name, after a protect's rename).
    media: Option<PathBuf>,
    journal: Option<PathBuf>,
    /// Bytes written, and of those the bytes a power cut keeps for certain.
    written: u64,
    synced: u64,
}

/// What would be on the card for one hashed clip if power went right after a step.
#[derive(Clone, PartialEq, Eq, Hash)]
struct CutPoint {
    media: PathBuf,
    synced: u64,
    written: u64,
    journal: Vec<u8>,
}

/// Follows the card writer step by step (`SimStorage::on_step`).
#[derive(Default)]
struct CardModel {
    clips: HashMap<u64, ClipState>,
    cuts: Vec<CutPoint>,
    /// Journal lines that named bytes not synced when they were appended.
    unsynced_lines: Vec<String>,
    /// Journal appends, and the most lines one of them carried.
    appends: u64,
    most_lines: usize,
}

impl CardModel {
    fn step(&mut self, step: &CardStep<'_>) {
        let touched = match step {
            CardStep::Created { clip, len, .. } => {
                let c = self.clips.entry(*clip).or_default();
                (c.written, c.synced) = (*len, *len);
                Some(*clip)
            }
            CardStep::Written { clip, len } => {
                self.clips.entry(*clip).or_default().written = *len;
                Some(*clip)
            }
            CardStep::Synced { clip, len } => {
                self.clips.entry(*clip).or_default().synced = *len;
                Some(*clip)
            }
            CardStep::Closed { clip } => Some(*clip),
            CardStep::JournalCreated {
                journal,
                media,
                clip,
            } => {
                if let Some(id) = clip {
                    let c = self.clips.entry(*id).or_default();
                    c.media = Some(media.to_path_buf());
                    c.journal = Some(journal.to_path_buf());
                }
                *clip
            }
            CardStep::JournalLines {
                journal,
                media,
                clip,
                lines,
            } => {
                // The rule itself, at the moment of the append: every line names bytes that
                // were synced before. Of a closed file all bytes are.
                let synced = match clip {
                    Some(id) => self.clips.get(id).map_or(0, |c| c.synced),
                    None => std::fs::metadata(media).map_or(0, |m| m.len()),
                };
                let text = String::from_utf8_lossy(lines);
                self.appends += 1;
                self.most_lines = self.most_lines.max(text.lines().count());
                for l in text.lines() {
                    let v: serde_json::Value = serde_json::from_str(l).expect("a journal line");
                    let end = v["offset"].as_u64().unwrap() + v["length"].as_u64().unwrap();
                    if end > synced {
                        self.unsynced_lines.push(format!(
                            "{}: bytes to {end}, synced {synced}",
                            journal.display()
                        ));
                    }
                }
                *clip
            }
            // Paced write-back makes nothing certain: a cut right after it keeps what the
            // last sync kept, which the step before already took down.
            CardStep::WritebackStarted { .. } | CardStep::WritebackDone { .. } => None,
        };
        // The card after this step, for a clip that is being hashed.
        let Some(c) = touched.and_then(|id| self.clips.get(&id)) else {
            return;
        };
        if let (Some(media), Some(journal)) = (&c.media, &c.journal)
            && let Ok(bytes) = std::fs::read(journal)
        {
            self.cuts.push(CutPoint {
                media: media.clone(),
                synced: c.synced,
                written: c.written,
                journal: bytes,
            });
        }
    }
}

/// The camera folder of a clip name: `…B.mp4` is the rear's.
fn camera_folder(name: &str) -> &'static str {
    if name.ends_with("B.mp4") {
        "Back"
    } else {
        "Front"
    }
}

/// The next start on a card that holds one Event clip of `media` bytes and its journal:
/// recovery, then the pending manifest. Returns the clip as recovery left it and the manifest.
fn next_start(
    dir: &Path,
    name: &str,
    media: &[u8],
    journal: &[u8],
    key: &dtt_core::incident::DeviceKey,
) -> (Vec<u8>, serde_json::Value) {
    let _ = std::fs::remove_dir_all(dir);
    let cam = camera_folder(name);
    let clip = dir.join(format!("Event/{cam}")).join(name);
    let partial = dir
        .join(format!("Event/.h_{cam}"))
        .join(format!("{name}.manifest.partial"));
    for p in [&clip, &partial] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    }
    std::fs::write(&clip, media).unwrap();
    std::fs::write(&partial, journal).unwrap();
    recover_file(&clip).unwrap();
    let clock = common::Wall(std::time::Instant::now());
    let done = recorderd::incident::complete_pending(dir, key, &clock).unwrap();
    assert_eq!(done, vec![format!("Event/{cam}/{name}")]);
    assert!(!partial.exists(), "journal consumed");
    let mj = std::fs::read(partial.with_extension("json")).unwrap();
    let sig = std::fs::read(partial.with_extension("sig")).unwrap();
    let after = std::fs::read(&clip).unwrap();
    let v = dtt_core::incident::verify(&mj, &sig, &key.public_key(), &after);
    assert!(v.is_valid(), "{v:?}");
    (after, serde_json::from_slice(&mj).unwrap())
}

/// Runs the simulation with an impact, following the card writer, then cuts the power after
/// every step that touched the Event clip `name` (the front's or the rear's): once with exactly the synced bytes,
/// once with half of what was written since (a torn fragment), and once with the journal's
/// last line torn. Each time the next start must end with a valid, signed manifest that kept
/// the journal's hashes. A protected clip is synced every `sync_every` fragments. Returns the
/// model and the number of cuts tried.
fn cut_at_every_step(
    tag: &str,
    impact_us: u64,
    end_us: u64,
    name: &str,
    sync_every: u32,
) -> (CardModel, usize) {
    use recorderd::runner::{SimOptions, run_merged};
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(end_us / 1_000_000 + 5);
    spec.impacts = vec![(impact_us, 3.0)];
    spec.fsync.protected_every = sync_every;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let model = Arc::new(Mutex::new(CardModel::default()));
    let m = model.clone();
    *env.storage.on_step.lock().unwrap() = Some(Box::new(move |s| m.lock().unwrap().step(s)));
    let mut engine = env.engine;
    let (_tx, rx) = recorderd::runner::queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            end_us: Some(end_us),
            ..Default::default()
        },
    )
    .unwrap();
    engine.hasher_barrier();
    drop(engine); // power cut: the clip is still open
    *env.storage.on_step.lock().unwrap() = None;
    let model = std::mem::take(&mut *model.lock().unwrap());
    let key = recorderd::identity::load_or_create(&data)
        .unwrap()
        .device_key;

    let media = sd.join(format!("Event/{}", camera_folder(name))).join(name);
    let full = std::fs::read(&media).unwrap();
    let cuts: BTreeSet<(u64, u64, Vec<u8>)> = model
        .cuts
        .iter()
        .filter(|c| c.media == media)
        .map(|c| (c.synced, c.written, c.journal.clone()))
        .collect();
    let scratch = dir.join("cut");
    let mut tried = 0;
    for (synced, written, journal) in &cuts {
        // At every step: no line of the journal names bytes a cut would lose.
        let text = String::from_utf8_lossy(journal);
        let lines: Vec<serde_json::Value> = text
            .lines()
            .skip(1)
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        for l in &lines {
            let end = l["offset"].as_u64().unwrap() + l["length"].as_u64().unwrap();
            assert!(end <= *synced, "a line to {end} with {synced} bytes synced");
        }
        let mut variants = vec![(*synced, journal.clone())];
        if written > synced {
            variants.push(((synced + written) / 2, journal.clone()));
        }
        if !lines.is_empty() {
            variants.push((*synced, journal[..journal.len() - 9].to_vec()));
        }
        for (len, journal) in variants {
            let (after, manifest) =
                next_start(&scratch, name, &full[..len as usize], &journal, &key);
            tried += 1;
            assert!(
                after.len() as u64 >= *synced,
                "recovery kept the synced bytes"
            );
            assert_eq!(&after[..], &full[..after.len()], "recovery only truncates");
            // What the journal had is in the manifest as it was recorded; the rest was
            // hashed at this start.
            let whole = String::from_utf8_lossy(&journal);
            let kept: Vec<serde_json::Value> = whole
                .lines()
                .skip(1)
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect();
            let fragments = manifest["fragments"].as_array().unwrap();
            for k in &kept {
                let f = fragments
                    .iter()
                    .find(|f| f["offset"] == k["offset"])
                    .expect("the journal's fragment");
                for field in ["length", "sha256", "hashed", "at"] {
                    assert_eq!(
                        f[field], k[field],
                        "{field} of the fragment at {}",
                        k["offset"]
                    );
                }
            }
            assert!(fragments.len() >= kept.len());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    (model, tried)
}

/// An Event clip protected mid-way (the impact comes 12 s into it), cut at every step of the
/// card writer until 25 s.
#[test]
fn event_clip_protected_mid_way_is_cut_at_every_step() {
    let (model, tried) = cut_at_every_step(
        "cut-steps-mid",
        12_000_000,
        25_500_000,
        "EV20261218-090000-000001F.mp4",
        1,
    );
    assert_eq!(model.unsynced_lines, Vec::<String>::new());
    assert!(tried >= 40, "{tried} cuts");
    // The lines of the fragments written before the impact went to the card together: one
    // append, one sync, for several lines.
    assert!(model.most_lines >= 2, "{} appends", model.appends);
}

/// An Event clip protected from its first byte (the impact comes 5 s before it starts), cut
/// at every step from its create on.
#[test]
fn event_clip_protected_from_its_start_is_cut_at_every_step() {
    let (model, tried) = cut_at_every_step(
        "cut-steps-start",
        55_000_000,
        68_500_000,
        "EV20261218-090100-000002F.mp4",
        1,
    );
    assert_eq!(model.unsynced_lines, Vec::<String>::new());
    assert!(tried >= 20, "{tried} cuts");
}

/// The same with the Event clip synced only every third fragment: the hasher has a fragment's
/// hash before its bytes are synced, and the line waits for the sync. At no step does the
/// journal name bytes a cut would lose, and a cut that tears up to two unsynced fragments
/// still ends with a valid manifest.
#[test]
fn journal_lines_wait_for_the_sync_of_a_clip_synced_every_third_fragment() {
    let (model, tried) = cut_at_every_step(
        "cut-steps-sync3",
        55_000_000,
        72_500_000,
        "EV20261218-090100-000002F.mp4",
        3,
    );
    assert_eq!(model.unsynced_lines, Vec::<String>::new());
    assert!(tried >= 20, "{tried} cuts");
    // Three fragments' lines behind one sync.
    assert!(model.most_lines >= 3, "{} appends", model.appends);
}

/// The rear's Event clip is synced by the front's bursts, never by its own fragments. Cut at
/// every step of the card writer: no journal line of its names bytes a cut would lose, and
/// the next start signs a valid manifest every time.
#[test]
fn the_rear_event_clip_synced_by_the_fronts_bursts_is_cut_at_every_step() {
    let (model, tried) = cut_at_every_step(
        "cut-steps-rear",
        12_000_000,
        25_500_000,
        "EV20261218-090000-000001B.mp4",
        1,
    );
    assert_eq!(model.unsynced_lines, Vec::<String>::new());
    assert!(tried >= 40, "{tried} cuts");
}

/// A clip set in the loop and then protected (the impact comes at 14 s), followed step by
/// step. One burst per syncing fragment of the front: its file, the rear's, the
/// low-resolution file, then the journal lines. No file syncs on its own count, and a cut
/// at any step finds at most two fragments of any file written and not synced.
#[test]
fn a_sync_burst_is_the_front_then_the_rear_then_low_then_the_journal_lines() {
    use recorderd::runner::{SimOptions, run_merged};
    let dir = tempdir("burst-order");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(30);
    spec.impacts = vec![(14_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let seen: Arc<Mutex<(StepLog, CardModel)>> = Arc::default();
    let s = seen.clone();
    *env.storage.on_step.lock().unwrap() = Some(Box::new(move |step| {
        let mut s = s.lock().unwrap();
        s.0.step(step);
        s.1.step(step);
    }));
    let mut engine = env.engine;
    let (_tx, rx) = recorderd::runner::queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            end_us: Some(27_500_000),
            ..Default::default()
        },
    )
    .unwrap();
    engine.hasher_barrier();
    let counted = engine.pipeline_status()["writer"]["bursts"].clone();
    drop(engine); // power cut: the clips are still open
    *env.storage.on_step.lock().unwrap() = None;
    let (log, model) = std::mem::take(&mut *seen.lock().unwrap());
    let events = &log.events;

    // The journal's rule held at every append, for the front's clip and the rear's.
    // (How many appends carry the lines depends on how far behind the hasher is.)
    assert_eq!(model.unsynced_lines, Vec::<String>::new());
    assert!(model.appends >= 1, "{} appends", model.appends);
    // No file synced on its own count: the front's fragment led every sync.
    for which in ['B', 'L'] {
        assert_eq!(
            StepLog::own_syncs(events, which),
            Vec::<usize>::new(),
            "{which}"
        );
    }
    assert_eq!(counted["alone"], 0, "{counted}");
    // Journal lines never came between two syncs of a burst: the step before a file's
    // burst sync is a sync, which `own_syncs` checked. With the card work in line the
    // hasher keeps step, and each burst's lines follow it. (A writer thread in a run that
    // is not paced is far ahead of the hasher: the lines come with the barrier.)
    let after_sync = events
        .windows(2)
        .filter(|w| matches!(w[0], CardEvent::Synced(_)) && w[1] == CardEvent::JournalLines)
        .count();
    assert!(spec.writer_thread || after_sync >= 10, "{after_sync}");

    // In the loop (until the impact's journals): a burst every second fragment of the
    // front, and each takes the rear's file and the low-resolution file along.
    let first_journal = events
        .iter()
        .position(|e| *e == CardEvent::JournalCreated)
        .expect("a journal");
    let last_journal = events
        .iter()
        .rposition(|e| *e == CardEvent::JournalCreated)
        .unwrap();
    let looped = &events[..first_journal];
    let bursts = StepLog::bursts(looped);
    assert!(bursts.len() >= 5, "{bursts:?}");
    assert!(bursts.iter().all(|b| b == "FBL"), "{bursts:?}");
    let fragments = looped
        .iter()
        .filter(|e| **e == CardEvent::Written('F'))
        .count();
    assert!(
        fragments >= 2 * bursts.len() && fragments <= 2 * bursts.len() + 1,
        "{fragments} fragments, {} bursts",
        bursts.len()
    );
    // Protected: a burst with every fragment of the front, the rear's file in each. The
    // low-resolution file keeps the loop's count: in every second burst.
    let protected = &events[last_journal..];
    let bursts = StepLog::bursts(protected);
    let fragments = protected
        .iter()
        .filter(|e| **e == CardEvent::Written('F'))
        .count();
    assert!(fragments >= 10, "{fragments}");
    assert_eq!(bursts.len(), fragments, "{bursts:?}");
    assert!(
        bursts[1..].iter().all(|b| b == "FB" || b == "FBL"),
        "{bursts:?}"
    );
    for pair in bursts[1..].windows(2) {
        assert!(
            (pair[0] == "FBL") != (pair[1] == "FBL"),
            "low in every second burst: {bursts:?}"
        );
    }
    // What a cut at the worst step costs on the card, per file.
    assert!(log.most_unsynced('F') <= 2, "{}", log.most_unsynced('F'));
    assert!(log.most_unsynced('B') <= 2, "{}", log.most_unsynced('B'));
    assert!(log.most_unsynced('L') <= 2, "{}", log.most_unsynced('L'));
    // The writer counted the same bursts.
    let all = StepLog::bursts(events);
    assert_eq!(counted["n"], all.len(), "{counted}");
    assert_eq!(
        counted["files"],
        all.iter().map(String::len).sum::<usize>(),
        "{counted}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The front's main and low-resolution streams carry the same timestamps, so which of the
/// two cuts its fragment first is a matter of which feed thread the engine hears first,
/// and that changes. Here it changes twice while the clip set is protected. The
/// low-resolution file keeps the loop's count (every second fragment) and is taken along
/// by every second burst of the main stream's. It must not reach a limit of its own
/// before the burst that is to take it: until the review of S08 it counted to the
/// protected figure plus the grace, three, got there when it cut ahead of the main
/// stream, and synced alone: one more `fdatasync` at a moment of its own, and a count in
/// `bursts.alone`, which is read as a sign of a stream without a leader.
#[test]
fn the_low_file_of_a_protected_set_never_syncs_alone_whichever_stream_cuts_first() {
    use recorderd::engine::{Command, Input};
    use recorderd::hal::StreamId;
    let dir = tempdir("burst-low-order");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(12);
    spec.rear = None;
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let log: Arc<Mutex<StepLog>> = Arc::default();
    let l = log.clone();
    *env.storage.on_step.lock().unwrap() = Some(Box::new(move |step| l.lock().unwrap().step(step)));
    let mut engine = env.engine;
    let mut video = env.sources.video;
    let low_at = video
        .iter()
        .position(|v| v.info().stream == StreamId::FRONT_LOW)
        .expect("a low-resolution stream");
    let mut low = video.remove(low_at);
    let main_at = video
        .iter()
        .position(|v| v.info().stream == StreamId::FRONT_MAIN)
        .expect("the front's main stream");
    let mut main = video.remove(main_at);
    let mut marked = false;
    while let (Some(m), Some(l)) = (main.next_au().unwrap(), low.next_au().unwrap()) {
        assert_eq!(m.pts_us, l.pts_us, "the two streams share their timestamps");
        let t = m.pts_us;
        env.clock.advance_to(t);
        if !marked && t >= 500_000 {
            marked = true;
            let r = engine.command(Command::Mark {
                at: None,
                pre_s: 5,
                post_s: 30,
                by: None,
            });
            assert_eq!(r["ok"], true, "{r}");
        }
        // The main stream first, as the merged runner has it; from 2.5 s the
        // low-resolution stream first; from 6.5 s the main stream again.
        let low_first = (2_500_000..6_500_000).contains(&t);
        let (first, second) = if low_first { (l, m) } else { (m, l) };
        engine.handle(Input::Video(first));
        engine.handle(Input::Video(second));
    }
    engine.writer_barrier();
    let counted = engine.pipeline_status()["writer"]["bursts"].clone();
    // The stop's own flushes and closes are not part of what is checked here.
    let recorded = log.lock().unwrap().events.len();
    engine.shutdown();
    *env.storage.on_step.lock().unwrap() = None;
    let mut log = std::mem::take(&mut *log.lock().unwrap());
    log.events.truncate(recorded);
    let events = &log.events;

    // Protected from the first second: a burst with every fragment of the main stream.
    assert!(events.contains(&CardEvent::JournalCreated), "{events:?}");
    let bursts = StepLog::bursts(events);
    let fragments = events
        .iter()
        .filter(|e| **e == CardEvent::Written('F'))
        .count();
    assert!(fragments >= 10, "{fragments}");
    assert_eq!(bursts.len(), fragments, "{bursts:?}");
    assert!(bursts.iter().all(|b| b == "F" || b == "FL"), "{bursts:?}");
    // The low-resolution file went with the bursts, about every second one, and never
    // synced for itself: not when it cut behind the main stream, not when it cut ahead.
    let with_low = bursts.iter().filter(|b| *b == "FL").count();
    assert!(with_low >= 4 && with_low <= fragments / 2 + 1, "{bursts:?}");
    assert_eq!(StepLog::own_syncs(events, 'L'), Vec::<usize>::new());
    assert_eq!(counted["alone"], 0, "{counted}");
    // What a cut at the worst step costs it on the card: its two fragments, and a third
    // when it cut ahead of the burst that takes them.
    let most = log.most_unsynced('L');
    assert!((2..=3).contains(&most), "{most}");
    assert!(log.most_unsynced('F') <= 1, "{}", log.most_unsynced('F'));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The hasher far behind when power goes: the journal is many lines short of the fragments on
/// the card. The next start hashes those from the card (`catch_up`), keeps what the journal
/// had, and signs a manifest dtt-core's verifier accepts.
#[test]
fn a_journal_lines_short_is_completed_at_the_next_start() {
    use recorderd::runner::{SimOptions, run_merged};
    let dir = tempdir("cut-short-journal");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(45);
    spec.impacts = vec![(5_000_000, 3.0)];
    // A hasher that gets through about a tenth of the run before the cut.
    spec.hasher.slow_bytes_per_s = Some(256 << 10);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let (_tx, rx) = recorderd::runner::queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            end_us: Some(40_500_000),
            ..Default::default()
        },
    )
    .unwrap();
    // The card has everything queued for it; the hasher is not waited for.
    engine.writer_barrier();
    let key = engine.device_public_key();
    drop(engine); // power cut

    let name = "EV20261218-090000-000001F.mp4";
    let front = sd.join("Event/Front").join(name);
    let journal = sd
        .join("Event/.h_Front")
        .join(format!("{name}.manifest.partial"));
    let (_, lines) = recorderd::incident::read_journal(&journal).unwrap();
    let on_card = scan_bytes(&std::fs::read(&front).unwrap()).fragments.len() + 1;
    assert!(on_card >= 40, "{on_card} fragments on the card");
    assert!(
        lines.len() + 10 <= on_card,
        "the journal is not short: {} lines for {on_card} fragments",
        lines.len()
    );

    // Next boot.
    let env2 = recorderd::simulation::build(&common::spec(1), &sd, &data).unwrap();
    drop(env2);
    assert!(!journal.exists(), "journal consumed");
    let mj = std::fs::read(journal.with_extension("json")).unwrap();
    let sig = std::fs::read(journal.with_extension("sig")).unwrap();
    let after = std::fs::read(&front).unwrap();
    let v = dtt_core::incident::verify(&mj, &sig, &key, &after);
    assert!(v.is_valid(), "{v:?}");
    let m: serde_json::Value = serde_json::from_slice(&mj).unwrap();
    let fragments = m["fragments"].as_array().unwrap();
    assert_eq!(fragments.len(), on_card);
    // The journal's hashes are kept as recorded; the others were made at this start.
    for l in &lines {
        let f = fragments
            .iter()
            .find(|f| f["offset"] == l.offset)
            .expect("the journal's fragment");
        assert_eq!(f["sha256"], l.sha256);
        assert_eq!(f["hashed"], l.hashed);
        assert_eq!(f["at"], l.at);
    }
    let caught_up = fragments
        .iter()
        .filter(|f| f["hashed"] == "catch_up")
        .count();
    assert!(caught_up >= on_card - lines.len(), "{caught_up} catch_up");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An Event clip `name` (front) with its journal, both as a cut between two fragments leaves
/// them; the journal has no line yet. Returns the card, the journal and the clip's bytes.
fn event_clip(dir: &Path, name: &str, key_id: &str) -> (PathBuf, PathBuf, Vec<u8>) {
    let sd = dir.join("sd");
    let (made, bytes) = make_clip(dir, Audio::None, HevcEntry::Hvc1);
    std::fs::remove_file(made).unwrap();
    let journal = add_event_clip(&sd, name, key_id, &bytes);
    (sd, journal, bytes)
}

/// Puts one more Event clip and its journal on the card at `sd`.
fn add_event_clip(sd: &Path, name: &str, key_id: &str, bytes: &[u8]) -> PathBuf {
    let clip = sd.join("Event/Front").join(name);
    std::fs::create_dir_all(clip.parent().unwrap()).unwrap();
    std::fs::write(&clip, bytes).unwrap();
    let journal = sd
        .join("Event/.h_Front")
        .join(format!("{name}.manifest.partial"));
    let header = recorderd::incident::JournalHeader {
        v: 1,
        camera_id: "0123456789abcdef".into(),
        device_key_id: key_id.into(),
        clip_id: format!("Event/{}", name.trim_end_matches("F.mp4")),
        reason: "gsensor".into(),
        path: format!("Event/Front/{name}"),
        time_valid: true,
        started_at: "2026-12-18T09:00:00.000000Z".into(),
        clock: None,
    };
    recorderd::incident::create_journal(&journal, &header).unwrap();
    journal
}

/// The start-up pass over the journals a cut left: each one for itself.
mod journals {
    use super::*;
    use dtt_core::incident::DeviceKey;
    use recorderd::hal::Clock;
    use std::os::unix::fs::PermissionsExt as _;

    const A: &str = "EV20261218-090000-000001F.mp4";
    const B: &str = "EV20261218-090100-000002F.mp4";

    fn complete(sd: &Path, key: &DeviceKey) -> Vec<String> {
        let clock = common::Wall(std::time::Instant::now());
        recorderd::incident::complete_pending(sd, key, &clock).unwrap()
    }

    fn signed(sd: &Path, name: &str, key: &DeviceKey) {
        let at = |ext: &str| {
            std::fs::read(sd.join(format!("Event/.h_Front/{name}.manifest.{ext}"))).unwrap()
        };
        let clip = std::fs::read(sd.join("Event/Front").join(name)).unwrap();
        let v = dtt_core::incident::verify(&at("json"), &at("sig"), &key.public_key(), &clip);
        assert!(v.is_valid(), "{v:?}");
    }

    fn hidden(sd: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(sd.join("Event/.h_Front"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// A clip that cannot be read keeps its journal for a later start and does not keep the
    /// other clip from getting its manifest, whichever the folder lists first.
    #[test]
    fn an_unreadable_clip_costs_neither_its_journal_nor_the_next_manifest() {
        for (bad, good) in [(A, B), (B, A)] {
            let dir = tempdir("journal-unreadable");
            let key = DeviceKey::generate();
            let (sd, _, bytes) = event_clip(&dir, A, &key.key_id());
            add_event_clip(&sd, B, &key.key_id(), &bytes);
            let clip = sd.join("Event/Front").join(bad);
            let mode =
                |m| std::fs::set_permissions(&clip, std::fs::Permissions::from_mode(m)).unwrap();
            mode(0o0);
            if std::fs::File::open(&clip).is_ok() {
                return; // root opens it
            }
            assert_eq!(complete(&sd, &key), [format!("Event/Front/{good}")]);
            signed(&sd, good, &key);
            let mut left = [
                format!("{good}.manifest.json"),
                format!("{good}.manifest.sig"),
                format!("{bad}.manifest.partial"),
            ];
            left.sort();
            assert_eq!(hidden(&sd), left);
            // The error has passed: the next start signs it.
            mode(0o644);
            assert_eq!(complete(&sd, &key), [format!("Event/Front/{bad}")]);
            signed(&sd, bad, &key);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Two cuts, one at the start and one while the engine cranks: the clip of the first is
    /// not in the newest set any more and still has its torn tail when its journal is
    /// completed. The manifest is for the file as it is on the card then.
    #[test]
    fn a_torn_tail_the_repair_did_not_look_at_is_cut_before_signing() {
        let dir = tempdir("journal-torn");
        let key = DeviceKey::generate();
        let (sd, _, bytes) = event_clip(&dir, A, &key.key_id());
        let clip = sd.join("Event/Front").join(A);
        let last = scan_bytes(&bytes).fragments.last().unwrap().offset;
        std::fs::write(&clip, &bytes[..last as usize + 3_000]).unwrap();
        assert_eq!(complete(&sd, &key).len(), 1);
        assert_eq!(std::fs::metadata(&clip).unwrap().len(), last);
        signed(&sd, A, &key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A journal of another camera, one that names a file that is not its own clip, and one
    /// whose clip another recorder wrote: neither signed nor removed.
    #[test]
    fn a_journal_that_is_not_this_cameras_is_left_alone() {
        let dir = tempdir("journal-foreign");
        let (key, other) = (DeviceKey::generate(), DeviceKey::generate());
        let (sd, journal, bytes) = event_clip(&dir, A, &other.key_id());
        let clip = sd.join("Event/Front").join(A);
        std::fs::write(dir.join("outside.mp4"), &bytes).unwrap();
        let ours = std::fs::read_to_string(add_event_clip(&sd, A, &key.key_id(), &bytes)).unwrap();
        let named = |path: &str| ours.replace(&format!("Event/Front/{A}"), path);
        let outside = dir.join("outside.mp4").display().to_string();
        for text in [
            ours.replace(&key.key_id(), &other.key_id()),
            named("../outside.mp4"),
            named(&outside),
            named(&format!("Event/Front/../Front/{A}")),
            named(&format!("Event/Front/{B}")),
        ] {
            assert_ne!(text, ours);
            std::fs::write(&journal, &text).unwrap();
            assert!(complete(&sd, &key).is_empty(), "{text}");
            assert_eq!(std::fs::read_to_string(&journal).unwrap(), text);
            assert_eq!(hidden(&sd), [format!("{A}.manifest.partial")]);
        }
        std::fs::write(&journal, &ours).unwrap();
        std::fs::write(&clip, b"\0\0\0\x18ftypisom and the rest").unwrap();
        assert!(complete(&sd, &key).is_empty());
        assert_eq!(hidden(&sd), [format!("{A}.manifest.partial")]);
        assert!(clip.exists());
        // The same journal over its own clip is signed.
        std::fs::write(&clip, &bytes).unwrap();
        assert_eq!(complete(&sd, &key).len(), 1);
        signed(&sd, A, &key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A journal goes when there is nothing to sign: no clip, a clip cut while it was made,
    /// no header.
    #[test]
    fn a_journal_without_a_clip_or_a_header_is_removed() {
        let dir = tempdir("journal-gone");
        let key = DeviceKey::generate();
        let (sd, _, bytes) = event_clip(&dir, A, &key.key_id());
        let clip = sd.join("Event/Front").join(A);
        for case in 0..4 {
            let journal = add_event_clip(&sd, A, &key.key_id(), &bytes);
            match case {
                0 => std::fs::remove_file(&clip).unwrap(),
                1 => std::fs::write(&clip, &bytes[..20]).unwrap(),
                2 => std::fs::write(&journal, b"").unwrap(),
                _ => std::fs::write(&journal, b"{\"v\":1,\"cam").unwrap(),
            }
            assert!(complete(&sd, &key).is_empty(), "case {case}");
            assert!(hidden(&sd).is_empty(), "case {case}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The owner deletes the clip, or says it is not an event, while the pass reads it: no
    /// manifest appears for a clip that is gone.
    #[test]
    fn a_clip_deleted_while_it_is_hashed_gets_no_manifest() {
        /// Asked for the time once the clip is open: the delete comes in there.
        struct Deletes(Vec<PathBuf>);
        impl Clock for Deletes {
            fn mono_us(&self) -> u64 {
                for p in &self.0 {
                    let _ = std::fs::remove_file(p);
                }
                0
            }
            fn utc_us_at(&self, _mono_us: u64) -> i64 {
                1_780_000_000_000_000
            }
            fn valid(&self) -> bool {
                true
            }
            fn set_utc_us(&self, _mono_us: u64, _utc_us: i64) -> bool {
                false
            }
        }
        let dir = tempdir("journal-deleted");
        let key = DeviceKey::generate();
        let (sd, journal, _) = event_clip(&dir, A, &key.key_id());
        let clock = Deletes(vec![sd.join("Event/Front").join(A), journal]);
        let done = recorderd::incident::complete_pending(&sd, &key, &clock).unwrap();
        assert!(done.is_empty(), "{done:?}");
        assert!(hidden(&sd).is_empty(), "{:?}", hidden(&sd));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Renames on the card. FAT gives the new directory entry its size and first cluster only with
/// the file's inode, so a rename whose folders are synced and whose file is not leaves an
/// empty file under the new name and nothing under the old one. The simulated card is a
/// folder of the host and does not show that, so the steps recorderd takes are kept
/// (`sys::trace`, not in release builds) and played on a model of the card: power goes after
/// every one of them.
///
/// The model holds what is on the card for certain. What the kernel writes back by itself in
/// between is not in it.
#[cfg(debug_assertions)]
mod renames {
    use super::*;
    use recorderd::storage::make_room;
    use recorderd::sys::trace::{self, FsOp};
    use std::collections::BTreeMap;

    /// The card: the files by the name they had first. `None`: an entry without a size.
    #[derive(Default, Clone, PartialEq, Eq)]
    struct Fat {
        on_card: BTreeMap<PathBuf, Option<PathBuf>>,
        /// The kernel's view: name to file.
        names: BTreeMap<PathBuf, PathBuf>,
        /// Folder entries that are not on the card: a new name (true) or an old one gone.
        dirty: Vec<(PathBuf, bool)>,
    }

    impl Fat {
        /// The file `p` names. One not seen before was made and synced before the steps.
        fn file(&mut self, p: &Path) -> PathBuf {
            if let Some(f) = self.names.get(p) {
                return f.clone();
            }
            self.names.insert(p.to_owned(), p.to_owned());
            self.on_card.insert(p.to_owned(), Some(p.to_owned()));
            p.to_owned()
        }

        fn step(&mut self, op: &FsOp) {
            match op {
                FsOp::Renamed(a, b) => {
                    let f = self.file(a);
                    self.names.remove(a);
                    self.names.insert(b.clone(), f);
                    self.dirty.push((b.clone(), true));
                    self.dirty.push((a.clone(), false));
                }
                FsOp::FileSynced(p) => {
                    let f = self.file(p);
                    self.on_card.insert(p.clone(), Some(f));
                    self.dirty.retain(|(d, new)| !(*new && d == p));
                }
                FsOp::DirSynced(dir) => {
                    let (here, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.dirty)
                        .into_iter()
                        .partition(|(p, _)| p.parent() == Some(dir));
                    self.dirty = rest;
                    for (p, new) in here {
                        if new {
                            self.on_card.insert(p, None);
                        } else {
                            self.on_card.remove(&p);
                        }
                    }
                }
                // Its folder may reach the card at any time from here.
                FsOp::Removed(p) => {
                    self.names.remove(p);
                    self.on_card.remove(p);
                }
            }
        }

        /// The names `file` has on the card, complete.
        fn names_of(&self, file: &Path) -> Vec<&PathBuf> {
            self.on_card
                .iter()
                .filter(|(_, f)| f.as_deref() == Some(file))
                .map(|(p, _)| p)
                .collect()
        }
    }

    /// The card after each step, the same one only once.
    fn cuts(ops: &[FsOp]) -> Vec<Fat> {
        let mut fat = Fat::default();
        let mut out = vec![];
        for op in ops {
            fat.step(op);
            out.push(fat.clone());
        }
        out.dedup();
        out
    }

    fn is_clip(p: &Path) -> bool {
        p.extension().is_some_and(|e| e == "mp4")
    }

    fn in_event(p: &Path) -> bool {
        p.components().any(|c| c.as_os_str() == "Event")
    }

    /// Puts `fat` in a folder `to`, as the camera would find it: the files' bytes come from
    /// where the steps left them under `from`. A clip that is not of the moves is there too.
    fn lay_out(fat: &Fat, last: &Fat, from: &Path, to: &Path) -> PathBuf {
        let _ = std::fs::remove_dir_all(to);
        let mut some = Vec::new();
        for (p, f) in &fat.on_card {
            let bytes = match f {
                Some(f) => {
                    let now = last.names.iter().find(|(_, x)| *x == f);
                    std::fs::read(now.map_or(f, |(n, _)| n)).unwrap()
                }
                None => Vec::new(),
            };
            let at = to.join(p.strip_prefix(from).unwrap());
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            if is_clip(p) && !bytes.is_empty() {
                some = bytes.clone();
            }
            std::fs::write(at, bytes).unwrap();
        }
        let other = to.join("Normal/Front/NO20261217-080000-000000F.mp4");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, some).unwrap();
        other
    }

    /// Power goes after every step of `ops` (names under `sd`): every clip is on the card
    /// whole under one of its names at least; and after the next start's recovery and a loop
    /// pass that frees all it may, a clip that has reached Event is there whole, and no name
    /// that shares its clusters has been removed. Returns the number of cards tried.
    fn every_clip_survives(sd: &Path, ops: &[FsOp]) -> usize {
        let all = cuts(ops);
        let last = all.last().expect("steps").clone();
        // The model saw every rename: its names are the ones that are there.
        for p in last.names.keys() {
            assert!(p.exists(), "{}", p.display());
        }
        let clips: Vec<PathBuf> = last
            .names
            .values()
            .filter(|p| is_clip(p))
            .cloned()
            .collect();
        let to = sd.with_extension("cut");
        for (i, fat) in all.iter().enumerate() {
            for c in &clips {
                assert!(
                    !fat.on_card.contains_key(c) && !fat.names.values().any(|f| f == c)
                        || !fat.names_of(c).is_empty(),
                    "card {i}: {} is gone: {:?}",
                    c.display(),
                    fat.on_card
                );
            }
            let other = lay_out(fat, &last, sd, &to);
            recorderd::recovery::recover_at_start(&to, &to.join("data")).unwrap();
            let storage = recorderd::hal::sim::SimStorage::new(&to, 1 << 40);
            make_room(&storage, u64::MAX, None, &Default::default()).unwrap();
            assert!(!other.exists(), "card {i}: the loop still deletes");
            let moved = fat.on_card.keys().any(|p| in_event(p));
            for c in &clips {
                let names = fat.names_of(c);
                let Some(any) = names.first() else { continue };
                let Some(at) = last.names.iter().find(|(_, f)| *f == c).map(|(n, _)| n) else {
                    continue;
                };
                let now = to.join(at.strip_prefix(sd).unwrap());
                if moved {
                    assert_eq!(
                        std::fs::read(&now).ok(),
                        std::fs::read(at).ok(),
                        "card {i}: {} after recovery and the loop",
                        any.display()
                    );
                }
                if names.len() > 1 {
                    for n in names {
                        let n = to.join(n.strip_prefix(sd).unwrap());
                        assert!(n.exists(), "card {i}: {} removed", n.display());
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&to);
        all.len()
    }

    /// An impact shortly after a clip change moves the closed clip set and the open one.
    #[test]
    fn a_cut_at_any_step_of_a_protect_keeps_every_clip() {
        let dir = tempdir("rename-protect");
        let (sd, data) = (dir.join("sd"), dir.join("data"));
        let mut spec = common::spec(70);
        spec.impacts = vec![(65_000_000, 3.0)];
        let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
        let mut engine = env.engine;
        let (_tx, rx) = recorderd::runner::queue();
        trace::start();
        recorderd::runner::run_merged(
            &mut engine,
            &env.clock,
            env.sources,
            &rx,
            recorderd::runner::SimOptions::default(),
        )
        .unwrap();
        engine.shutdown();
        drop(engine);
        // The moves: what the card writer renamed out of Normal, with the syncs around it.
        let ops = trace::take();
        let move_of = |op: &FsOp| matches!(op, FsOp::Renamed(a, b) if !in_event(a) && in_event(b));
        let from = ops.iter().position(move_of).expect("a protect");
        let to = ops.iter().rposition(move_of).unwrap();
        let clips = ops[from..]
            .iter()
            .filter(|o| matches!(o, FsOp::Renamed(a, _) if is_clip(a)))
            .count();
        assert_eq!(clips, 6, "front, rear and low-resolution of two sets");
        // Up to the end of the last move: its file and two folders.
        let tried = every_clip_survives(&sd, &ops[from..to + 4]);
        assert!(tried > 20, "{tried} cards");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The next start completes a move that a cut left half done: the front in Event, the rear
    /// not, the low-resolution file an empty entry there.
    #[test]
    fn a_cut_at_any_step_of_completing_a_move_keeps_every_clip() {
        let dir = tempdir("rename-complete");
        let sd = dir.join("sd");
        std::fs::create_dir_all(&sd).unwrap();
        let (clip, bytes) = make_clip(&dir, Audio::None, HevcEntry::Hvc1);
        std::fs::remove_file(clip).unwrap();
        let put = |rel: &str, b: &[u8]| {
            let p = sd.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b).unwrap();
            p
        };
        put("Event/Front/EV20261218-090100-000002F.mp4", &bytes);
        put("Event/.s_Front/EV20261218-090100-000002F.mp4", b"");
        put("Normal/Back/NO20261218-090100-000002B.mp4", &bytes);
        put("Normal/.s_Front/NO20261218-090100-000002F.mp4", &bytes);
        // Both names on the same clusters: a cut between the two folders.
        let twin = put("Normal/Front/NO20261218-090100-000002F.mp4", &bytes);
        trace::start();
        let r = recorderd::recovery::recover_at_start(&sd, &dir.join("data")).unwrap();
        let ops = trace::take();
        assert_eq!(r.moved.len(), 2, "{r:?}");
        assert!(
            twin.exists(),
            "a rename over the Event clip frees its clusters"
        );
        let first = ops
            .iter()
            .position(|o| matches!(o, FsOp::Renamed(..)))
            .unwrap();
        every_clip_survives(&sd, &ops[first..]);
        for f in [
            "Back/EV20261218-090100-000002B.mp4",
            ".s_Front/EV20261218-090100-000002F.mp4",
        ] {
            assert_eq!(
                std::fs::read(sd.join("Event").join(f)).unwrap(),
                bytes,
                "{f}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Signing: as long as the manifest and its signature are not both whole on the card, the
    /// journal is.
    #[test]
    fn a_cut_at_any_step_of_signing_leaves_the_journal_or_the_manifest() {
        let dir = tempdir("rename-sign");
        let key = dtt_core::incident::DeviceKey::generate();
        let (sd, journal, _) = event_clip(&dir, "EV20261218-090000-000001F.mp4", &key.key_id());
        let clock = common::Wall(std::time::Instant::now());
        trace::start();
        let done = recorderd::incident::complete_pending(&sd, &key, &clock).unwrap();
        let ops = trace::take();
        assert_eq!(done.len(), 1);
        let gone = ops
            .iter()
            .position(|o| *o == FsOp::Removed(journal.clone()))
            .expect("the journal removed");
        let mut fat = Fat::default();
        for (i, op) in ops.iter().enumerate() {
            fat.step(op);
            for ext in ["json", "sig"] {
                let whole = fat.on_card.get(&journal.with_extension(ext));
                assert!(
                    i < gone || whole.is_some_and(Option::is_some),
                    "step {i}: no journal, and the {ext}: {whole:?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
