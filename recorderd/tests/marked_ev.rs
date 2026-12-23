//! CAMERA-ISSUES R16: a marked moment's clips go to `Event` as `EV`, as stock cardv's locked
//! clips. cardv counts only its own prefixes (`NO`, `EV`, `PA`, `PH`, `LA`) as recordings, so
//! `MK` files would count as "other files" and cardv would refuse the card. "marked" stays in
//! the manifest, the activity log and the moments list; clip ids stay what `moment_marked`
//! announced; the loop never deletes them.

mod common;

use std::path::{Path, PathBuf};

use common::tempdir;
use dtt_core::events::EventKind;
use recorderd::engine::{Command, Engine, Push};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

fn walk(d: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[test]
fn a_marked_moment_is_an_ev_set_with_reason_marked() {
    let dir = tempdir("marked-ev");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(130);
    // An impact in set 1 (0–60 s); the mark at 70 s covers set 2 (60–120 s).
    spec.impacts = vec![(30_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let hooks: Vec<Hook> = vec![(
        70_000_000,
        Box::new(|e: &mut Engine| {
            let r = e.command(Command::Mark {
                at: None,
                pre_s: 5,
                post_s: 10,
                by: Some("owner".into()),
            });
            assert_eq!(r["ok"], true, "{r}");
        }),
    )];
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions {
            hooks,
            ..Default::default()
        },
    )
    .unwrap();
    // The protect runs on the card writer when its thread is on; wait for it (and the hasher).
    engine.writer_barrier();
    engine.hasher_barrier();
    let moments = engine.command(Command::Moments);
    engine.shutdown();

    let marked = "Event/EV20261218-090100-000002";
    // moment_marked names the EV set.
    let mut announced = None;
    for p in events.try_iter() {
        if let Push::Event(EventKind::MomentMarked { clip_ids, .. }) = p {
            announced = Some(clip_ids);
        }
    }
    assert_eq!(announced.as_deref(), Some(&[marked.to_owned()][..]));
    // The moments list says the same (stable ids), saved.
    let items = moments["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{moments}");
    assert_eq!(items[0]["state"], "saved");
    assert_eq!(items[0]["clip_ids"], serde_json::json!([marked]));

    // On the card: EV files with cardv's name shape, no MK file anywhere.
    let mut files = Vec::new();
    walk(&sd, &mut files);
    let rel = |p: &PathBuf| p.strip_prefix(&sd).unwrap().to_string_lossy().into_owned();
    let all: Vec<String> = files.iter().map(rel).collect();
    assert!(all.iter().all(|f| !f.contains("/MK")), "{all:?}");
    for f in [
        "Event/Front/EV20261218-090100-000002F.mp4",
        "Event/Back/EV20261218-090100-000002B.mp4",
        "Event/.s_Front/EV20261218-090100-000002F.mp4",
    ] {
        assert!(all.iter().any(|a| a == f), "{f} missing: {all:?}");
    }

    // The manifests carry the reason: marked for the mark, gsensor for the impact.
    let reason = |m: &str| -> String {
        let v: Value = serde_json::from_slice(&std::fs::read(sd.join(m)).unwrap()).unwrap();
        v["reason"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        reason("Event/.h_Front/EV20261218-090100-000002F.mp4.manifest.json"),
        "marked"
    );
    assert_eq!(
        reason("Event/.h_Front/EV20261218-090000-000001F.mp4.manifest.json"),
        "gsensor"
    );

    // The activity log has the mark and the protection with its reason.
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(log.contains(r#""kind":"mark""#), "{log}");
    assert!(
        log.lines().any(|l| l.contains(r#""kind":"protect""#)
            && l.contains(marked)
            && l.contains(r#""reason":"marked""#)),
        "{log}"
    );

    // The loop never deletes them: protected, not loopable.
    let sets = recorderd::storage::scan(&sd);
    let set = sets.iter().find(|s| s.id() == marked).expect("marked set");
    assert!(!set.loopable());
    assert!(recorderd::engine::is_protected_type("EV"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Any string may come as a clip id: one with a character of several bytes where the type
/// code would be is refused like every other, and a list without end too.
#[test]
fn not_an_event_refuses_ids_that_are_no_clips() {
    let dir = tempdir("not-event-ids");
    let env =
        recorderd::simulation::build(&common::spec(1), &dir.join("sd"), &dir.join("data")).unwrap();
    let mut engine = env.engine;
    let mut ask = |ids: &[&str]| {
        engine.command(Command::NotEvent {
            ids: ids.iter().map(|s| (*s).to_owned()).collect(),
            by: None,
        })
    };
    for (id, code) in [
        ("Event/a€", "invalid_value"),
        ("Event/aé", "invalid_value"),
        ("Event/€", "invalid_value"),
        ("Event/", "invalid_value"),
        ("Event/E", "invalid_value"),
        ("Normal/NO20261218-090000-000001", "invalid_value"),
        ("Event/EV", "not_found"),
        ("Event/MK€", "not_found"),
    ] {
        let r = ask(&[id]);
        assert_eq!(r["failed"][id]["code"], code, "{id}: {r}");
    }
    let r = ask(&["Event/EV"; 501]);
    assert_eq!(r["error"]["code"], "too_large", "{r}");
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A power cut between the two steps of a move can leave one file under two names, one in
/// `Event` and one in a loop folder. To remove either, or to move one over the other, frees
/// the bytes of both: the clip is a protected one by either name, and Not an event leaves it.
#[test]
fn a_clip_with_two_names_is_a_protected_one_by_either() {
    // A closed clip of a few seconds, as a mark of its time wants it.
    let cal = tempdir("two-names-src");
    let env =
        recorderd::simulation::build(&common::spec(3), &cal.join("sd"), &cal.join("data")).unwrap();
    let mut e = env.engine;
    let (_tx, rx) = queue();
    run_merged(&mut e, &env.clock, env.sources, &rx, SimOptions::default()).unwrap();
    e.shutdown();
    let clip = std::fs::read(cal.join("sd/Normal/Front/NO20261218-090000-000001F.mp4")).unwrap();

    for code in ["EV", "MK"] {
        let dir = tempdir("two-names");
        let sd = dir.join("sd");
        let event = format!("Event/Front/{code}20261217-090000-000001F.mp4");
        let normal = "Normal/Front/NO20261217-090000-000001F.mp4".to_owned();
        for f in [&event, &normal] {
            std::fs::create_dir_all(sd.join(f).parent().unwrap()).unwrap();
            std::fs::write(sd.join(f), &clip).unwrap();
        }
        let there = || {
            [&event, &normal].map(|f| std::fs::read(sd.join(f)).is_ok_and(|bytes| bytes == clip))
        };
        let env = recorderd::simulation::build(&common::spec(1), &sd, &dir.join("data")).unwrap();
        let mut engine = env.engine;
        let ids = [&event, &normal].map(|f| f.replace("Front/", "").replace("F.mp4", ""));

        let manifest = sd.join(format!(
            "Event/.h_Front/{code}20261217-090000-000001F.mp4.manifest.json"
        ));
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(&manifest, "{}").unwrap();
        let r = engine.command(Command::NotEvent {
            ids: vec![ids[0].clone()],
            by: None,
        });
        assert_eq!(r["failed"][&ids[0]]["code"], "unavailable", "{r}");
        assert!(manifest.exists(), "it is still an Event clip");
        assert_eq!(there(), [true, true]);

        // A mark of its time: the Event clip is the marked one, and nothing is moved over it.
        let r = engine.command(Command::Mark {
            at: Some(1_797_584_400 - 86_400 + 1),
            pre_s: 0,
            post_s: 10,
            by: None,
        });
        assert_eq!(r["ok"], true, "{r}");
        engine.writer_barrier();
        assert_eq!(there(), [true, true]);
        let moments = engine.command(Command::Moments);
        assert_eq!(moments["items"][0]["clip_ids"][0], ids[0], "{moments}");

        let mut delete = |paths: &[&String], ids: &[&String], include_protected| {
            let own = |v: &[&String]| v.iter().map(|s| (*s).clone()).collect();
            engine.command(Command::Delete {
                paths: own(paths),
                ids: own(ids),
                include_protected,
                by: None,
            })
        };
        for (paths, ids) in [
            (&[&event][..], &[][..]),
            (&[&normal], &[]),
            (&[], &[&ids[0]]),
            (&[], &[&ids[1]]),
        ] {
            let key = paths.iter().chain(ids).next().unwrap();
            let r = delete(paths, ids, false);
            assert_eq!(r["failed"][key]["code"], "protected", "{r}");
            assert_eq!(there(), [true, true], "{key}");
        }
        // What only Event has of the clip goes too, whichever name is given: left alone it
        // would be a protected clip without its video. A path is for one camera's files.
        let front = [
            format!("Event/.s_Front/{code}20261217-090000-000001F.mp4"),
            format!("Event/.t_Front/{code}20261217-090000-000001F.jpg"),
            format!("Event/.h_Front/{code}20261217-090000-000001F.mp4.manifest.json"),
            format!("Event/.h_Front/{code}20261217-090000-000001F.mp4.manifest.sig"),
        ];
        let rear = format!("Event/Back/{code}20261217-090000-000001B.mp4");
        for (paths, ids) in [
            (&[&event][..], &[][..]),
            (&[&normal], &[]),
            (&[], &[&ids[0]]),
            (&[], &[&ids[1]]),
        ] {
            for f in front.iter().chain([&event, &normal, &rear]) {
                std::fs::create_dir_all(sd.join(f).parent().unwrap()).unwrap();
                std::fs::write(sd.join(f), &clip).unwrap();
            }
            let r = delete(paths, ids, true);
            assert_eq!(r["deleted"].as_array().unwrap().len(), 1, "{r}");
            let mut left = Vec::new();
            walk(&sd, &mut left);
            left.retain(|f| f.to_string_lossy().contains("20261217"));
            let (kept, clips) = if ids.is_empty() {
                (vec![sd.join(&rear)], 5)
            } else {
                (vec![], 6)
            };
            assert_eq!(left, kept, "{paths:?} {ids:?}");
            // The two names have the same bytes, which count once.
            let log = std::fs::read_to_string(dir.join("data/activity.jsonl")).unwrap();
            let line = log.lines().last().unwrap();
            let bytes = format!(r#""bytes":{},"#, clips * clip.len());
            assert!(line.contains(&bytes), "{bytes} {line}");
        }
        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_dir_all(&cal);
}
