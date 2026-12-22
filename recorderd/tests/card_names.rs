//! What a power cut can leave of the card's names: Incident journals whose clip is torn,
//! gone, unreadable or another camera's, and renames cut half way. The clips' own bytes are
//! power_cut.rs's (and that file's tests need the host's processors to themselves).

mod common;

use std::path::{Path, PathBuf};

use common::tempdir;
use recorderd::clip::{ClipWriter, FsyncPolicy, WriterConfig, key_params};
use recorderd::hal::sim::{FileVideoSource, VideoSpec, make_h265};
use recorderd::hal::{StreamId, VideoSource as _};
use recorderd::mp4::parse::scan_bytes;
use recorderd::mp4::write::HevcEntry;

/// A 3 s clip of 320x180 without sound, with 0.5 s fragments.
fn make_clip(dir: &Path) -> (PathBuf, Vec<u8>) {
    let media = common::media();
    std::fs::create_dir_all(&media).unwrap();
    let spec = VideoSpec {
        width: 320,
        height: 180,
        fps: 30,
        seconds: 4,
        pattern: "testsrc2".into(),
    };
    let h265 = media.join("pc-320x180.h265");
    make_h265(&spec, &h265).unwrap();
    let mut v = FileVideoSource::open(&h265, StreamId::FRONT_MAIN, 30.0, 0, 3_000_000).unwrap();
    let cfg = WriterConfig {
        fragment_us: 500_000,
        entry: HevcEntry::Hvc1,
        fps: 30.0,
        fsync: FsyncPolicy::default(),
    };
    let first = v.next_au().unwrap().unwrap();
    let (ps, sps) = key_params(&first.data).unwrap();
    let path = dir.join("made.mp4");
    let mut w = ClipWriter::create(&path, "x", ps, sps, None, cfg, 0, None, "t").unwrap();
    let mut au = Some(first);
    while let Some(x) = au {
        w.push_video(x.pts_us, x.key, &x.data, "t").unwrap();
        au = v.next_au().unwrap();
    }
    w.close("t").unwrap();
    let bytes = std::fs::read(&path).unwrap();
    (path, bytes)
}

/// An Event clip `name` (front) with its journal, both as a cut between two fragments leaves
/// them; the journal has no line yet. Returns the card, the journal and the clip's bytes.
fn event_clip(dir: &Path, name: &str, key_id: &str) -> (PathBuf, PathBuf, Vec<u8>) {
    let sd = dir.join("sd");
    let (made, bytes) = make_clip(dir);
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

    /// Of the files `fat` has under two names, no name is gone from the folder `to`: removing
    /// one frees the clusters of the other.
    fn shared_names_stay(fat: &Fat, i: usize, sd: &Path, to: &Path) {
        for f in fat.on_card.values().flatten() {
            let names = fat.names_of(f);
            if names.len() > 1 {
                for n in names {
                    let n = to.join(n.strip_prefix(sd).unwrap());
                    assert!(n.exists(), "card {i}: {} removed", n.display());
                }
            }
        }
    }

    /// The next start after power went after any step of `ops`: the leftover temp files go,
    /// and none of them is a second name of a finished file.
    fn temp_files_go_alone(sd: &Path, ops: &[FsOp]) -> usize {
        let all = cuts(ops);
        let last = all.last().expect("steps").clone();
        let to = sd.with_extension("cut");
        let mut removed = 0;
        for (i, fat) in all.iter().enumerate() {
            lay_out(fat, &last, sd, &to);
            let r = recorderd::recovery::recover_at_start(&to, &to.join("data")).unwrap();
            removed += r.temp_removed;
            shared_names_stay(fat, i, sd, &to);
        }
        let _ = std::fs::remove_dir_all(&to);
        removed as usize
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
            }
            shared_names_stay(fat, i, sd, &to);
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
        // The trace is of this thread's steps.
        spec.writer_thread = false;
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
        let (clip, bytes) = make_clip(&dir);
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
        // The temp file of each is there before the rename and until the folder's sync.
        assert_eq!(temp_files_go_alone(&sd, &ops), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Save photo writes the picture under a temp name first.
    #[test]
    fn a_cut_at_any_step_of_an_atomic_write_never_shares_its_clusters_with_the_temp_file() {
        let dir = tempdir("rename-photo");
        let sd = dir.join("sd");
        let photo = sd.join("Photo/Front/PH20261218-090000-000003F.jpg");
        trace::start();
        recorderd::sys::write_atomic(&photo, b"a picture").unwrap();
        let ops = trace::take();
        assert_eq!(temp_files_go_alone(&sd, &ops), 2);
        // Done: the picture is on the card whole, and the temp name is not.
        let last = cuts(&ops).pop().unwrap();
        assert_eq!(last.on_card.keys().collect::<Vec<_>>(), [&photo]);
        assert!(last.on_card[&photo].is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
