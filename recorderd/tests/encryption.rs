//! S7 prototype: per-fragment ChaCha20-Poly1305. A sealed clip opens to the same bytes and
//! plays; a cut file opens to a playable prefix; tampering is detected at the record.
#![cfg(feature = "encryption")]

mod common;

use common::{probe, tempdir};
use recorderd::crypto::{HEADER_LEN, Sealer, Stop, open};
use recorderd::mp4::parse::scan_bytes;
use recorderd::runner::{SimOptions, queue, run_merged};

fn plain_clip() -> Vec<u8> {
    let dir = tempdir("enc-src");
    let env =
        recorderd::simulation::build(&common::spec(6), &dir.join("sd"), &dir.join("data")).unwrap();
    let mut e = env.engine;
    let (_tx, rx) = queue();
    run_merged(&mut e, &env.clock, env.sources, &rx, SimOptions::default()).unwrap();
    e.shutdown();
    let b = std::fs::read(dir.join("sd/Normal/Front/NO20261218-090000-000001F.mp4")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    b
}

#[test]
fn seal_open_cut_tamper() {
    let plain = plain_clip();
    let l = scan_bytes(&plain);
    assert!(l.is_clean());
    let key = [7u8; 32];
    let key_id = *b"rk-00001";
    let mut s = Sealer::new(&key, &key_id);
    let mut file = s.header().to_vec();
    let mut ends = vec![file.len()];
    file.extend(s.seal(&plain[..l.init_len as usize]));
    ends.push(file.len());
    for f in &l.fragments {
        file.extend(s.seal(&plain[f.offset as usize..(f.offset + f.len) as usize]));
        ends.push(file.len());
    }

    // Round trip.
    let (recs, stop) = open(&key, &key_id, &file);
    assert_eq!(stop, Stop::End);
    assert_eq!(recs.concat(), plain);
    let dir = tempdir("enc");
    let out = dir.join("export.mp4");
    std::fs::write(&out, recs.concat()).unwrap();
    assert!(probe(&out).video_frames > 0);

    // Cut anywhere: a prefix of whole records, which is a playable fMP4 prefix.
    for cut in (HEADER_LEN..file.len())
        .step_by(997)
        .chain(ends.iter().copied())
    {
        let (recs, stop) = open(&key, &key_id, &file[..cut]);
        let whole = ends.iter().filter(|e| **e <= cut).count() - 1;
        assert_eq!(recs.len(), whole, "cut {cut}");
        assert_eq!(
            stop,
            if ends.contains(&cut) {
                Stop::End
            } else {
                Stop::Truncated
            },
            "cut {cut}"
        );
        if whole >= 1 {
            assert!(scan_bytes(&recs.concat()).is_clean(), "cut {cut}");
        }
    }

    // One flipped bit in record 3: records 0–2 open, then Bad(3).
    let mut t = file.clone();
    t[ends[3] + 20] ^= 1;
    let (recs, stop) = open(&key, &key_id, &t);
    assert_eq!((recs.len(), stop), (3, Stop::Bad(3)));
    // Records swapped: index check fails.
    let mut sw = file[..ends[1]].to_vec();
    sw.extend_from_slice(&file[ends[2]..ends[3]]);
    sw.extend_from_slice(&file[ends[1]..ends[2]]);
    assert_eq!(open(&key, &key_id, &sw).1, Stop::Bad(1));
    // A record from another file with the same key does not open here.
    let mut other = Sealer::new(&key, &key_id);
    let mut mixed = file[..ends[1]].to_vec();
    let _ = other.seal(b"x");
    mixed.extend(other.seal(
        &plain
            [l.fragments[0].offset as usize..(l.fragments[0].offset + l.fragments[0].len) as usize],
    ));
    assert_eq!(open(&key, &key_id, &mixed).1, Stop::Bad(1));
    // Wrong key, wrong key id.
    assert_eq!(open(&[8u8; 32], &key_id, &file).1, Stop::Bad(0));
    assert_eq!(open(&key, b"rk-00002", &file).1, Stop::BadHeader);
    let _ = std::fs::remove_dir_all(&dir);
}
