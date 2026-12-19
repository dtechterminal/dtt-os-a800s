//! Power-cut tests: a clip cut at every class of byte offset (inside the init segment, inside a
//! box header, inside `moof`, inside `mdat`, exactly between fragments, one byte either side)
//! and with a zero-filled tail (a FAT size update that reached the card before the data) is
//! repaired by the recovery pass to the last complete fragment, parses cleanly and plays
//! (ffprobe decodes every kept frame without an error). Then the same through the engine: a
//! protected clip cut mid-fragment gets its Incident manifest completed and signed at boot.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use common::{probe, tempdir};
use recorderd::clip::{ClipWriter, FsyncPolicy, WriterConfig, key_params};
use recorderd::hal::sim::{
    AdtsAudioSource, FileVideoSource, PcmAudioSource, make_aac, make_h265, make_pcm,
};
use recorderd::hal::{AudioSource, StreamId, VideoSource};
use recorderd::mp4::parse::{Layout, scan_bytes};
use recorderd::mp4::write::HevcEntry;
use recorderd::recovery::{FileOutcome, recover_file};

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
    std::fs::write(&p, &b).unwrap();
    let out = recover_file(&p).unwrap();
    let after = std::fs::read(&p).ok();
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
