//! The owner's shares of the card (settings `card_event_*`, `card_parking_*`,
//! `recorderd::cardspace`): a kind that overwrites loses its oldest, a kind that keeps loses
//! nothing and its new clips become normal ones, the stock recorder's clips are never touched,
//! and the recording goes on whatever is set.

mod common;

use std::collections::HashSet;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use common::tempdir;
use dtt_core::events::EventKind;
use recorderd::cardspace::{
    DELETED_A_LOOK, Look, SIZED_A_LOOK, Share, Shares, Sizes, look, squeeze,
};
use recorderd::engine::{Command, Engine, Push};
use recorderd::hal::sim::SimStorage;
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use recorderd::settings::Settings;
use recorderd::storage::{ClipSet, make_room, make_room_beside, scan_names};
use serde_json::{Value, json};

const MIB: u64 = 1 << 20;

const OVERWRITE_10: Share = Share {
    percent: 10,
    keep: false,
};
const KEEP_10: Share = Share {
    percent: 10,
    keep: true,
};

fn head(own: bool) -> Vec<u8> {
    if own {
        recorderd::mp4::write::ftyp().to_vec()
    } else {
        b"\0\0\0\x1cftypisom\0\0\x02\0isomiso2mp41".to_vec()
    }
}

/// A clip set of `bytes` (two files, sparse). Returns its id.
fn set(sd: &Path, folder: &str, code: &str, index: u32, bytes: u64, own: bool) -> String {
    let base = format!(
        "{code}20261201-{:02}{:02}00-{index:06}",
        index / 60,
        index % 60
    );
    for (dir, name, len) in [
        ("Front", format!("{base}F.mp4"), bytes - 4096),
        (".s_Front", format!("{base}F.mp4"), 4096),
    ] {
        let p = sd.join(folder).join(dir).join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, head(own)).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.set_len(len).unwrap();
    }
    format!("{folder}/{base}")
}

fn ids(sd: &Path, folder: &str) -> Vec<String> {
    scan_names(sd)
        .iter()
        .map(ClipSet::id)
        .filter(|i| i.starts_with(folder))
        .collect()
}

fn remover(sd: &Path) -> impl FnMut(&ClipSet) -> bool + '_ {
    move |s| {
        s.files
            .iter()
            .all(|f| std::fs::remove_file(sd.join(f)).is_ok())
    }
}

#[test]
fn the_oldest_of_a_kind_that_overwrites_goes() {
    let dir = tempdir("share-overwrite");
    let sd = dir.join("sd");
    // The stock recorder's, older than all: not counted, not deleted.
    set(&sd, "Event", "EV", 1, 50 * MIB, false);
    // Own, in Normal under a second name too (a power cut in the middle of a move).
    let twin = set(&sd, "Event", "EV", 2, MIB, true);
    set(&sd, "Normal", "NO", 2, MIB, true);
    let own: Vec<String> = (3..=16)
        .map(|i| set(&sd, "Event", "EV", i, MIB, true))
        .collect();
    let open = HashSet::from([format!("Event/Front/{}F.mp4", &own[0][6..])]);
    let newest = HashSet::from([own[13][8..].to_owned()]);
    // 10 % of 100 MiB: 10 of the 15, one of them the next one.
    let at = Look {
        root: &sd,
        shares: Shares {
            event: OVERWRITE_10,
            ..Shares::default()
        },
        total_bytes: 100 * MIB,
        set_bytes: MIB,
        open: &open,
        newest: &newest,
    };
    let mut sizes = Sizes::default();
    let mut delete = remover(&sd);
    let mut gone = Vec::new();
    let mut looks = 0;
    loop {
        let out = look(&at, &mut sizes, &mut delete);
        assert!(
            out.deleted.len() <= DELETED_A_LOOK && out.complete,
            "{out:?}"
        );
        gone.extend(out.deleted);
        looks += 1;
        if !out.more {
            assert_eq!(out.event.bytes, 9 * MIB, "room for the next one");
            assert!(!out.event.full);
            assert_eq!(out.parking.bytes, 0, "no share, not counted");
            break;
        }
    }
    // The oldest that may go: not the twin, not the open one.
    assert_eq!(gone, own[1..=6]);
    assert_eq!(looks, 3);
    let left = ids(&sd, "Event");
    assert!(left.contains(&twin) && left.contains(&own[0]) && left.contains(&own[13]));
    assert_eq!(left.len(), 16 - gone.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_kept_kind_loses_nothing_and_says_it_is_full() {
    let dir = tempdir("share-keep");
    let sd = dir.join("sd");
    let n = SIZED_A_LOOK as u32 + 10;
    for i in 1..=n {
        set(&sd, "Parking", "PA", i, MIB, true);
    }
    let (open, newest) = (HashSet::new(), HashSet::new());
    let mut at = Look {
        root: &sd,
        shares: Shares {
            event: KEEP_10,
            parking: KEEP_10,
        },
        total_bytes: u64::from(n) * 10 * MIB,
        set_bytes: MIB,
        open: &open,
        newest: &newest,
    };
    let mut sizes = Sizes::default();
    let mut delete = |_: &ClipSet| panic!("kept clips are never deleted");
    // A full card is counted over several looks; until then nothing counts as full.
    let out = look(&at, &mut sizes, &mut delete);
    assert!(out.more && !out.complete && !out.parking.full, "{out:?}");
    let out = look(&at, &mut sizes, &mut delete);
    assert!(out.complete && !out.more, "{out:?}");
    assert_eq!(out.parking.bytes, u64::from(n) * MIB);
    assert!(out.parking.full && !out.event.full);
    // Room again after the owner deleted some.
    for s in scan_names(&sd).iter().take(5) {
        remover(&sd)(s);
    }
    assert!(!look(&at, &mut sizes, &mut delete).parking.full);
    // A clip set longer than the room left does not fit.
    at.set_bytes = 6 * MIB;
    assert!(look(&at, &mut sizes, &mut delete).parking.full);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn driving_leaves_parking_clips_alone_until_the_recording_would_stop() {
    let dir = tempdir("share-loop");
    let sd = dir.join("sd");
    let parking: Vec<String> = (1..=5)
        .map(|i| set(&sd, "Parking", "PA", i, MIB, true))
        .collect();
    let stock = set(&sd, "Parking", "PA", 6, MIB, false);
    let events: Vec<String> = (7..=9)
        .map(|i| set(&sd, "Event", "EV", i, MIB, true))
        .collect();
    let normal: Vec<String> = (10..=13)
        .map(|i| set(&sd, "Normal", "NO", i, MIB, true))
        .collect();
    let card = SimStorage::new(&sd, 20 * MIB); // 7 MiB free
    let none = HashSet::new();
    // Its own share: the oldest normal clip goes, not the older parking clips.
    let out = make_room_beside(&card, 8 * MIB, None, &none, true).unwrap();
    assert_eq!(out.deleted, normal[..1]);
    // Shared (the default): the oldest of both.
    let out = make_room(&card, 9 * MIB, None, &none).unwrap();
    assert_eq!(out.deleted, parking[..1]);
    // Nothing normal is left: parking clips go, then event clips, both the oldest first.
    let mut out = make_room_beside(&card, 18 * MIB, None, &none, true).unwrap();
    assert!(!out.ok && out.exhausted, "{out:?}");
    assert_eq!(out.deleted, normal[1..]);
    let mut at = Look {
        root: &sd,
        shares: Shares {
            event: KEEP_10,
            parking: KEEP_10,
        },
        total_bytes: 20 * MIB,
        set_bytes: 0,
        open: &none,
        newest: &none,
    };
    let mut delete = remover(&sd);
    squeeze(&card, 18 * MIB, &at, &mut out, &mut delete).unwrap();
    assert_eq!(out.deleted.len(), 3, "kept clips stay");
    at.shares = Shares {
        event: OVERWRITE_10,
        parking: OVERWRITE_10,
    };
    squeeze(&card, 18 * MIB, &at, &mut out, &mut delete).unwrap();
    assert!(out.ok && !out.exhausted, "{out:?}");
    assert_eq!(out.deleted[3..7], parking[1..]);
    assert_eq!(out.deleted[7..], events[..2]);
    assert_eq!(out.free_bytes, 18 * MIB);
    assert_eq!(ids(&sd, "Parking"), [stock]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shares_leave_normal_recording_a_part() {
    let patch = |s: &mut Settings, v: Value| s.patch(v.as_object().unwrap());
    let mut s = Settings::default();
    assert!(!s.card_shares().any(), "the default is the loop's own rule");
    patch(
        &mut s,
        json!({"card_event_percent": 50, "card_parking_percent": 30}),
    )
    .unwrap();
    let e = patch(&mut s, json!({"card_parking_percent": 40})).unwrap_err();
    assert!(e["card_parking_percent"].contains("80 %"), "{e:?}");
    assert_eq!(s.card_parking_percent, 30, "nothing changed");
    // Event clips without a limit and parking clips that are never deleted would fill it.
    patch(&mut s, json!({"card_parking_full": "keep"})).unwrap();
    let e = patch(&mut s, json!({"card_event_percent": 0})).unwrap_err();
    assert!(e.contains_key("card_event_percent"), "{e:?}");
    assert!(patch(&mut s, json!({"card_event_percent": 7})).is_err());
    // Every share the settings offer is one of cardspace's.
    let schema = recorderd::settings::schema();
    for id in ["card_event_percent", "card_parking_percent"] {
        let spec = schema.as_array().unwrap().iter().find(|s| s["id"] == id);
        let offered: Vec<u64> = spec.unwrap()["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_u64().unwrap())
            .collect();
        assert_eq!(offered, recorderd::cardspace::PERCENTS.map(u64::from));
    }
}

/// Drives ten minutes with an impact in every one, event clips limited to `5 %` of a card on
/// which that is about two clip sets. Returns the engine's announcements and the card.
fn drive(tag: &str, full: &str) -> (Vec<Push>, Vec<String>, String, Value) {
    let dir = tempdir(tag);
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    std::fs::create_dir_all(&data).unwrap();
    let mut s = Settings::default();
    s.patch(
        json!({"card_event_percent": 5, "card_event_full": full})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    s.save(&data.join("recorderd.json")).unwrap();
    let mut spec = common::spec(600);
    spec.capacity = 400 * MIB;
    spec.impacts = (0..10)
        .map(|m| (m * 60_000_000 + 30_000_000, 3.0))
        .collect();
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    // Emptied as the drive goes: the engine drops a subscriber that lags.
    let events = Arc::new((Mutex::new(engine.bus.subscribe()), Mutex::new(Vec::new())));
    let take = |e: &(Mutex<Receiver<Push>>, Mutex<Vec<Push>>)| {
        e.1.lock().unwrap().extend(e.0.lock().unwrap().try_iter());
    };
    let full = full.to_owned();
    let hooks: Vec<Hook> = (1..60)
        .map(|t| -> Hook {
            let (full, events) = (full.clone(), events.clone());
            (
                t * 10_000_000,
                Box::new(move |e: &mut Engine| {
                    e.writer_barrier();
                    take(&events);
                    let st = serde_json::to_value(e.status()).unwrap();
                    assert_eq!(st["recording"]["state"], "recording", "{st}");
                    if t == 58 {
                        let r = e.command(Command::Mark {
                            at: None,
                            pre_s: 5,
                            post_s: 10,
                            by: None,
                        });
                        if full == "keep" {
                            assert_eq!(r["error"]["code"], "event_space_full", "{r}");
                        } else {
                            assert_eq!(r["ok"], true, "{r}");
                        }
                    }
                }),
            )
        })
        .collect();
    let (_tx, rx) = queue();
    let options = SimOptions {
        hooks,
        ..Default::default()
    };
    run_merged(&mut engine, &env.clock, env.sources, &rx, options).unwrap();
    engine.writer_barrier();
    engine.hasher_barrier();
    let state = engine.pipeline_status()["card_space"].clone();
    engine.shutdown();
    let all = scan_names(&sd).iter().map(ClipSet::id).collect();
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    take(&events);
    let pushes = std::mem::take(&mut *events.1.lock().unwrap());
    (pushes, all, log, state)
}

fn impacts(pushes: &[Push]) -> Vec<usize> {
    pushes
        .iter()
        .filter_map(|p| match p {
            Push::Event(EventKind::Gsensor { clip_ids, .. }) => Some(clip_ids.len()),
            _ => None,
        })
        .collect()
}

#[test]
fn with_old_event_clips_kept_new_ones_are_normal_clips() {
    let (pushes, all, log, state) = drive("share-drive-keep", "keep");
    let n = impacts(&pushes);
    assert_eq!(n.len(), 10, "every impact is announced: {n:?}");
    let saved = n.iter().take_while(|&&c| c > 0).count();
    assert!((1..9).contains(&saved), "{n:?}");
    assert!(n[saved..].iter().all(|&c| c == 0), "{n:?}");
    // Nothing went unrecorded: ten minutes, each a set, and the first events are all there.
    let events = all.iter().filter(|i| i.starts_with("Event/")).count();
    assert_eq!(events, saved, "{all:?}");
    assert!(all.len() >= 10, "{all:?}");
    assert!(!log.contains(r#""card_space":true"#), "nothing deleted");
    let told = pushes.iter().filter(|p| matches!(p, Push::Event(EventKind::Storage { reason, .. }) if reason == "event_space_full"));
    assert_eq!(told.count(), 1);
    assert_eq!(state["event"]["saved_as_normal"], true, "{state}");
    assert_eq!(state["event"]["limit_bytes"], 20 * MIB);
    assert_eq!(state["parking"], Value::Null);
}

#[test]
fn with_overwriting_the_newest_event_clips_stay() {
    let (pushes, all, log, state) = drive("share-drive-overwrite", "overwrite");
    let n = impacts(&pushes);
    assert_eq!(n.len(), 10, "{n:?} {all:?}");
    assert!(n.iter().all(|&c| c > 0), "all were saved: {n:?}");
    let events: Vec<&String> = all.iter().filter(|i| i.starts_with("Event/")).collect();
    assert!((1..10).contains(&events.len()), "{all:?}");
    assert!(events.last().unwrap().ends_with("-000010"), "{events:?}");
    assert!(!events[0].ends_with("-000001"), "{events:?}");
    assert!(log.contains(r#""card_space":true"#), "in the activity log");
    assert_eq!(state["event"]["saved_as_normal"], false, "{state}");
}
