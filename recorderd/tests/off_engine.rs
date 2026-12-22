//! Not an event, delete, a photo and a mark of an older time are the card writer's work, one
//! clip set at a time: the engine, which takes the encoder's frames, does not wait for it.
//! (On the camera "Not an event" for about 30 clips held the engine up to 6.4 s and lost 500
//! to 2,600 frames in every run.)
//!
//! The tests hold the simulated card still ([`Gate`]) while the engine takes the commands and
//! goes on recording. Nothing here depends on how fast the host is: a command that waits for
//! the card finds the gate given up after [`GIVE_UP`], and the test fails on that.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use common::{gop_chain, mp4s, probe, tempdir, wait_for};
use dtt_core::events::EventKind;
use recorderd::engine::{Command, Engine, Input, Push};
use recorderd::hal::PmuEvent;
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use recorderd::simulation::{SimEnv, SimSpec};
use serde_json::{Value, json};

/// How long the card writer stands at a shut gate that nobody opens.
const GIVE_UP: Duration = Duration::from_secs(60);

/// The simulated card: while the gate is shut the card writer stands still at its next step.
#[derive(Default)]
struct Gate {
    state: Mutex<State>,
    moved: Condvar,
    /// Whether the card is in its slot.
    present: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    shut: bool,
    /// The card writer stands at the gate.
    held: bool,
    gave_up: bool,
}

impl Gate {
    fn on(env: &SimEnv) -> Arc<Self> {
        let gate = Arc::new(Self {
            present: env.storage.present.clone(),
            ..Self::default()
        });
        let g = gate.clone();
        *env.storage.on_step.lock().unwrap() = Some(Box::new(move |_| g.pass()));
        gate
    }

    fn pass(&self) {
        let mut s = self.state.lock().unwrap();
        s.held = s.shut;
        while s.shut {
            let (next, late) = self.moved.wait_timeout(s, GIVE_UP).unwrap();
            s = next;
            if late.timed_out() && s.shut {
                s.shut = false;
                s.gave_up = true;
            }
        }
        s.held = false;
    }

    fn shut(&self) {
        self.state.lock().unwrap().shut = true;
    }

    fn open(&self) {
        self.state.lock().unwrap().shut = false;
        self.moved.notify_all();
    }

    fn held(&self) -> bool {
        self.state.lock().unwrap().held
    }

    /// Waits until the card writer stands at the gate.
    fn wait(&self) {
        wait_for("the card writer never came", GIVE_UP, || self.held());
    }
}

/// Sends a command as the socket does. The card is held still: the engine is back while it is,
/// and there is no answer yet.
fn send(e: &mut Engine, gate: &Gate, c: Command) -> Receiver<Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    let what = format!("{c:?}");
    assert!(gate.held(), "{what}");
    e.handle(Input::Command(c, tx));
    assert!(gate.held(), "the engine waited for the card: {what}");
    assert!(
        matches!(rx.try_recv(), Err(TryRecvError::Empty)),
        "answered before the card had done it: {what}"
    );
    rx
}

fn not_event(ids: &[String]) -> Command {
    Command::NotEvent {
        ids: ids.to_vec(),
        by: Some("owner".into()),
    }
}

fn delete(ids: &[String], include_protected: bool) -> Command {
    Command::Delete {
        paths: vec![],
        ids: ids.to_vec(),
        include_protected,
        by: Some("owner".into()),
    }
}

fn mark() -> Command {
    Command::Mark {
        at: None,
        pre_s: 2,
        post_s: 10,
        by: Some("owner".into()),
    }
}

fn action(name: &str) -> Command {
    Command::Action {
        name: name.into(),
        by: Some("owner".into()),
    }
}

/// The base name of old clip set `index`, of the days before the run.
fn old_base(code: &str, index: u32) -> String {
    format!(
        "{code}20261201-{:02}{:02}00-{index:06}",
        index / 60,
        index % 60
    )
}

/// Another recorder's clip sets on the card (the start-up check leaves them alone): a front
/// and a rear clip and a thumbnail each. Returns their ids.
fn old_sets(sd: &Path, folder: &str, code: &str, index: std::ops::Range<u32>) -> Vec<String> {
    let clip = b"\0\0\0\x1cftypisom\0\0\x02\0isomiso2mp41\0\0\0\x10mdat12345678";
    let mut ids = Vec::new();
    for i in index {
        let base = old_base(code, i);
        for f in [
            format!("Front/{base}F.mp4"),
            format!("Back/{base}B.mp4"),
            format!(".t_Front/{base}F.jpg"),
        ] {
            let p = sd.join(folder).join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, clip).unwrap();
        }
        ids.push(format!("{folder}/{base}"));
    }
    ids
}

/// The files on the card whose name holds `part`, as paths on it.
fn files(sd: &Path, part: &str) -> Vec<String> {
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
    let mut all = Vec::new();
    walk(sd, &mut all);
    let mut v: Vec<String> = all
        .iter()
        .map(|p| p.strip_prefix(sd).unwrap().to_string_lossy().into_owned())
        .filter(|p| p.contains(part))
        .collect();
    v.sort();
    v
}

/// A run with the card writer on its thread.
struct Run {
    dir: PathBuf,
    env: Option<SimEnv>,
    gate: Arc<Gate>,
}

impl Run {
    /// `before` puts files on the card first.
    fn new(tag: &str, mut spec: SimSpec, before: impl FnOnce(&Path)) -> Self {
        let dir = tempdir(tag);
        spec.writer_thread = true;
        // The run is not paced: a budget that never drops, as in the suite's thread mode.
        spec.writer_bytes = 1 << 30;
        std::fs::create_dir_all(dir.join("sd")).unwrap();
        before(&dir.join("sd"));
        let env = recorderd::simulation::build(&spec, &dir.join("sd"), &dir.join("data")).unwrap();
        let gate = Gate::on(&env);
        Self {
            dir,
            env: Some(env),
            gate,
        }
    }

    fn sd(&self) -> PathBuf {
        self.dir.join("sd")
    }

    /// Runs to the end; the writer has done everything then, but nothing is shut down.
    fn go(&mut self, hooks: Vec<Hook>) -> Engine {
        let env = self.env.take().unwrap();
        let mut engine = env.engine;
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
        engine.writer_barrier();
        assert!(!self.gate.state.lock().unwrap().gave_up, "nobody opened");
        engine
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("data/activity.jsonl")).unwrap()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Every frame the engine was given is in a file, and no file misses one.
fn no_frame_lost(e: &mut Engine, sd: &Path) {
    let st = e.command(Command::Status { detail: true });
    let p = &st["status"]["pipeline"];
    assert_eq!(p["dropped_aus"], 0, "{p}");
    let l = &p["ledger"];
    assert_eq!(l["ok"], true, "{l}");
    assert_eq!(l["lost"], 0, "{l}");
    for (name, s) in l["streams"].as_object().unwrap() {
        assert!(s["written"].as_u64().unwrap() > 0, "{name}: {s}");
        assert_eq!(s["written"], s["fed"], "{name}: {s}");
    }
    for f in mp4s(sd) {
        if f.to_string_lossy().contains("20261201") {
            continue;
        }
        probe(&f);
        let c = gop_chain(&f, 30, 30).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        assert_eq!(c.gaps, 0, "{}", f.display());
    }
}

/// A slot for what a hook leaves for a later one.
fn slot<T>() -> Arc<Mutex<Option<T>>> {
    Arc::new(Mutex::new(None))
}

/// The card stands still from 55 s to 65 s, over the change of clip set at 60 s. Not an event
/// for 30 clips, a delete and a photo cost no frame, and are answered when the card moves.
#[test]
fn a_card_that_stands_still_costs_no_frame_and_the_answers_come_after() {
    let mut old = Vec::new();
    let mut loop_clips = Vec::new();
    let mut run = Run::new("off-engine", common::spec(75), |sd| {
        old = old_sets(sd, "Event", "EV", 1..31);
        loop_clips = old_sets(sd, "Normal", "NO", 31..33);
    });
    let sd = run.sd();
    let answers = slot::<[Receiver<Value>; 3]>();
    let (g, g2, g3) = (run.gate.clone(), run.gate.clone(), run.gate.clone());
    let (put, take) = (answers.clone(), answers.clone());
    let (ids, gone, sd2) = (old.clone(), loop_clips.clone(), sd.clone());
    let hooks: Vec<Hook> = vec![
        (55_000_000, Box::new(move |_: &mut Engine| g.shut())),
        (
            57_500_000,
            Box::new(move |e: &mut Engine| {
                g2.wait();
                let asked = [
                    send(e, &g2, not_event(&ids)),
                    send(e, &g2, delete(&gone, false)),
                    send(e, &g2, action("photo")),
                ];
                assert!(files(&sd2, "Photo/").is_empty());
                assert_eq!(files(&sd2, "20261201").len(), 32 * 3);
                *put.lock().unwrap() = Some(asked);
            }),
        ),
        (
            65_000_000,
            Box::new(move |e: &mut Engine| {
                // Still the same standstill, with a change of clip set in it.
                assert!(g3.held());
                let asked = take.lock().unwrap();
                for rx in asked.as_ref().unwrap() {
                    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
                }
                let st = e.command(Command::Status { detail: true });
                let front = &st["status"]["pipeline"]["ledger"]["streams"]["front_main"];
                assert!(front["fed"].as_u64().unwrap() >= 64 * 30, "{front}");
                g3.open();
            }),
        ),
    ];
    let events = run.env.as_ref().unwrap().engine.bus.subscribe();
    let mut engine = run.go(hooks);

    let answers = answers.lock().unwrap().take().unwrap();
    let [not_event, deleted, photo] = answers.map(|rx| rx.recv_timeout(GIVE_UP).unwrap());
    assert_eq!(not_event["ok"], true, "{not_event}");
    assert_eq!(not_event["failed"], json!({}), "{not_event}");
    let moved = not_event["moved"].as_object().unwrap();
    assert_eq!(moved.len(), 30, "{not_event}");
    for id in &old {
        let base = id.strip_prefix("Event/EV").unwrap();
        assert_eq!(moved[id], format!("Normal/NO{base}"));
        assert_eq!(
            files(&sd, base),
            [
                format!("Normal/.t_Front/NO{base}F.jpg"),
                format!("Normal/Back/NO{base}B.mp4"),
                format!("Normal/Front/NO{base}F.mp4"),
            ]
        );
    }
    assert_eq!(deleted["ok"], true, "{deleted}");
    assert_eq!(deleted["deleted"], json!(loop_clips));
    for id in &loop_clips {
        assert!(files(&sd, id.split_once('/').unwrap().1).is_empty());
    }
    assert_eq!(photo["ok"], true, "{photo}");
    let photo = photo["clip_id"].as_str().unwrap();
    assert_eq!(files(&sd, photo.split_once('/').unwrap().1).len(), 2);

    // One push for the whole request, and one line of the activity log for each clip.
    let mut pushes = Vec::new();
    for p in events.try_iter() {
        if let Push::Event(EventKind::NotEvent { moved }) = p {
            pushes.push(moved.len());
        }
    }
    assert_eq!(pushes, [30]);
    let log = run.log();
    assert_eq!(log.matches(r#""kind":"not_event""#).count(), 30);
    assert_eq!(log.matches(r#""kind":"delete""#).count(), 2);
    engine.shutdown();
    no_frame_lost(&mut engine, &sd);
}

/// Not an event for the clip set being written, while the card stands still. `prepare` is
/// done to the card before, `then` sends what else comes before the card moves.
fn open_set(
    tag: &str,
    prepare: impl FnOnce(&Path) + Send + 'static,
    then: impl FnOnce(&mut Engine, &Gate) + Send + 'static,
) -> (Run, Engine, Value) {
    let mut spec = common::spec(75);
    spec.impacts = vec![(10_000_000, 3.0)];
    let mut run = Run::new(tag, spec, |_| {});
    let (sd, sd2) = (run.sd(), run.sd());
    let answer = slot::<Receiver<Value>>();
    let put = answer.clone();
    let (g, g2, g3) = (run.gate.clone(), run.gate.clone(), run.gate.clone());
    let hooks: Vec<Hook> = vec![
        (
            20_000_000,
            Box::new(move |e: &mut Engine| {
                e.writer_barrier();
                assert_eq!(files(&sd, "Event/Front").len(), 1);
                prepare(&sd);
                g.shut();
            }),
        ),
        (
            23_000_000,
            Box::new(move |e: &mut Engine| {
                g2.wait();
                *put.lock().unwrap() = Some(send(e, &g2, not_event(&[OPEN.into()])));
                then(e, &g2);
            }),
        ),
        (28_000_000, Box::new(move |_: &mut Engine| g3.open())),
        (
            40_000_000,
            Box::new(move |e: &mut Engine| {
                // The open files go by the names they have on the card.
                e.writer_barrier();
                let mut clips = files(&sd2, STEM);
                clips.retain(|f| f.ends_with(".mp4"));
                let mut open = e.command(Command::OpenFiles)["open"].clone();
                open.as_array_mut().unwrap().sort_by_key(Value::to_string);
                assert_eq!(open, json!(clips));
            }),
        ),
    ];
    let mut engine = run.go(hooks);
    let rx = answer.lock().unwrap().take().unwrap();
    let answer = rx.recv_timeout(GIVE_UP).unwrap();
    engine.shutdown();
    no_frame_lost(&mut engine, &run.sd());
    (run, engine, answer)
}

/// The set the impact at 10 s protects, open until 60 s.
const OPEN: &str = "Event/EV20261218-090000-000001";
const STEM: &str = "20261218-090000-000001";

/// Whether the front clip's manifest is there and right.
fn verified(sd: &Path, engine: &Engine) -> Value {
    let name = format!("EV{STEM}F.mp4");
    let read = |f: String| std::fs::read(sd.join(f)).unwrap();
    let m = read(format!("Event/.h_Front/{name}.manifest.json"));
    let v = dtt_core::incident::verify(
        &m,
        &read(format!("Event/.h_Front/{name}.manifest.sig")),
        &engine.device_public_key(),
        &read(format!("Event/Front/{name}")),
    );
    assert!(v.is_valid(), "{v:?}");
    serde_json::from_slice(&m).unwrap()
}

/// The clip set is still being written: what the engine queued under its Event name before,
/// and all that comes after, ends up in one file in Normal, with nothing of its hashing left.
#[test]
fn a_set_that_is_being_written_goes_to_normal_whole() {
    let (run, _, answer) = open_set("off-open", |_| {}, |_, _| {});
    assert_eq!(answer["moved"][OPEN], format!("Normal/NO{STEM}"));
    assert_eq!(answer["failed"], json!({}), "{answer}");
    let left = files(&run.sd(), STEM);
    assert!(left.iter().all(|f| f.starts_with("Normal/")), "{left:?}");
    assert_eq!(
        left.iter().filter(|f| f.ends_with(".mp4")).count(),
        3,
        "{left:?}"
    );
    assert!(files(&run.sd(), "/.h_").is_empty());
}

/// A mark that protects the set again while Not an event for it waits for the card: it comes
/// second, so the set is an Event clip at the end, with a manifest of its own.
#[test]
fn a_mark_after_not_an_event_protects_the_set_again() {
    let (run, engine, answer) = open_set(
        "off-again",
        |_| {},
        |e, gate| {
            let (tx, rx) = std::sync::mpsc::channel();
            e.handle(Input::Command(mark(), tx));
            assert!(gate.held(), "the engine waited for the card");
            assert_eq!(rx.try_recv().unwrap()["ok"], true);
        },
    );
    assert_eq!(answer["moved"][OPEN], format!("Normal/NO{STEM}"));
    let left = files(&run.sd(), STEM);
    assert!(left.iter().all(|f| f.starts_with("Event/")), "{left:?}");
    assert_eq!(verified(&run.sd(), &engine)["reason"], "marked");
}

/// The same for a clip of an earlier drive, which only the card knows: the mark's look at the
/// card is behind the request, so it finds the clip in Normal and takes it out again.
#[test]
fn a_mark_of_an_older_clip_waits_its_turn_behind_not_an_event() {
    let mut spec = common::spec(12);
    spec.start_utc_s += 1200;
    let at = spec.start_utc_s - 1200 + 5;
    let mut run = Run::new("off-older", spec, |sd| {
        let mut first = common::spec(12);
        first.impacts = vec![(2_000_000, 3.0)];
        let env = recorderd::simulation::build(&first, sd, &sd.join("../data")).unwrap();
        let mut e = env.engine;
        let (_tx, rx) = queue();
        run_merged(&mut e, &env.clock, env.sources, &rx, SimOptions::default()).unwrap();
        e.shutdown();
        assert_eq!(files(sd, "Event/Front").len(), 1);
    });
    let answers = slot::<[Receiver<Value>; 2]>();
    let put = answers.clone();
    let (g, g2) = (run.gate.clone(), run.gate.clone());
    let hooks: Vec<Hook> = vec![
        (4_000_000, Box::new(move |_: &mut Engine| g.shut())),
        (
            7_000_000,
            Box::new(move |e: &mut Engine| {
                g2.wait();
                let older = Command::Mark {
                    at: Some(at),
                    pre_s: 1,
                    post_s: 10,
                    by: Some("owner".into()),
                };
                let first = send(e, &g2, not_event(&[OPEN.into()]));
                *put.lock().unwrap() = Some([first, send(e, &g2, older)]);
                g2.open();
            }),
        ),
    ];
    let mut engine = run.go(hooks);
    let answers = answers.lock().unwrap().take().unwrap();
    let [first, marked] = answers.map(|rx| rx.recv_timeout(GIVE_UP).unwrap());
    assert_eq!(first["moved"][OPEN], format!("Normal/NO{STEM}"), "{first}");
    assert_eq!(marked["ok"], true, "{marked}");
    let moments = engine.command(Command::Moments);
    assert_eq!(moments["items"][0]["clip_ids"], json!([OPEN]), "{moments}");
    engine.shutdown();
    let left = files(&run.sd(), STEM);
    assert!(left.iter().all(|f| f.starts_with("Event/")), "{left:?}");
    assert_eq!(verified(&run.sd(), &engine)["reason"], "marked");
    no_frame_lost(&mut engine, &run.sd());
}

/// A second request for the same set finds it gone, as when it is asked for one by one.
#[test]
fn two_requests_for_one_set_are_answered_in_turn() {
    let second = slot::<Receiver<Value>>();
    let put = second.clone();
    let (run, _, first) = open_set(
        "off-twice",
        |_| {},
        move |e, gate| {
            *put.lock().unwrap() = Some(send(e, gate, not_event(&[OPEN.into()])));
        },
    );
    assert_eq!(first["moved"].as_object().unwrap().len(), 1, "{first}");
    let second = second.lock().unwrap().take().unwrap().recv().unwrap();
    assert_eq!(second["moved"], json!({}), "{second}");
    assert_eq!(second["failed"][OPEN]["code"], "not_found", "{second}");
    assert!(files(&run.sd(), "Event/Front").is_empty());
}

/// The request comes twice (camweb gave up on the answer and the owner taps again), then a
/// mark protects the set. The second request stands before the mark: it finds the set gone,
/// and does not release what the mark protected.
#[test]
fn a_request_that_comes_twice_does_not_release_what_a_mark_protects() {
    let second = slot::<Receiver<Value>>();
    let put = second.clone();
    let (run, mut engine, first) = open_set(
        "off-retry",
        |_| {},
        move |e, gate| {
            // The id is in it twice as well.
            let again = not_event(&[OPEN.into(), OPEN.into()]);
            *put.lock().unwrap() = Some(send(e, gate, again));
            let (tx, rx) = std::sync::mpsc::channel();
            e.handle(Input::Command(mark(), tx));
            assert!(gate.held(), "the engine waited for the card");
            assert_eq!(rx.try_recv().unwrap()["ok"], true);
        },
    );
    assert_eq!(first["moved"][OPEN], format!("Normal/NO{STEM}"), "{first}");
    let second = second.lock().unwrap().take().unwrap().recv().unwrap();
    assert_eq!(second["moved"], json!({}), "{second}");
    assert_eq!(second["failed"][OPEN]["code"], "not_found", "{second}");
    let moments = engine.command(Command::Moments);
    assert_eq!(moments["items"][0]["clip_ids"], json!([OPEN]), "{moments}");
    let left = files(&run.sd(), STEM);
    assert!(left.iter().all(|f| f.starts_with("Event/")), "{left:?}");
    assert_eq!(verified(&run.sd(), &engine)["reason"], "marked");
}

/// The front clip cannot be moved. It keeps its name and gets the rest of its frames; the
/// others move, and the answer says so. The next change of clip set goes on as always.
#[test]
fn a_file_that_cannot_be_moved_keeps_its_name_and_its_frames() {
    let (run, mut engine, answer) = open_set(
        "off-stays",
        |sd| {
            // No clip is ever put in the place of what is there.
            std::fs::create_dir_all(sd.join(format!("Normal/Front/NO{STEM}F.mp4"))).unwrap();
        },
        |_, _| {},
    );
    assert_eq!(answer["moved"], json!({}), "{answer}");
    assert_eq!(answer["failed"][OPEN]["code"], "unavailable", "{answer}");
    let clips: Vec<String> = files(&run.sd(), STEM)
        .into_iter()
        .filter(|f| f.ends_with(".mp4"))
        .collect();
    assert_eq!(
        clips,
        [
            format!("Event/Front/EV{STEM}F.mp4"),
            format!("Normal/.s_Front/NO{STEM}F.mp4"),
            format!("Normal/Back/NO{STEM}B.mp4"),
        ]
    );
    let front = probe(&run.sd().join(&clips[0]));
    assert_eq!(front.video_frames, 60 * 30);

    // Asked again once the way is free, it moves too.
    std::fs::remove_dir(run.sd().join(format!("Normal/Front/NO{STEM}F.mp4"))).unwrap();
    let r = engine.command(not_event(&[OPEN.into()]));
    assert_eq!(r["moved"].as_object().unwrap().len(), 1, "{r}");
    assert!(files(&run.sd(), "Event/Front").is_empty());
    assert_eq!(files(&run.sd(), &format!("Normal/Front/NO{STEM}")).len(), 1);
}

/// Sends `ask` for old clips while the card stands still, then calls `stop`, which lets the
/// card go on. Returns the answers and the ids of the clips that were in Event.
fn stopped(
    tag: &str,
    ask: impl Fn(&[String], &[String]) -> Vec<Command> + Send + 'static,
    stop: impl FnOnce(&mut Engine, &Gate) + Send + 'static,
) -> (Run, Vec<Value>, Vec<String>) {
    let mut ids = (Vec::new(), Vec::new());
    let mut run = Run::new(tag, common::spec(12), |sd| {
        ids.0 = old_sets(sd, "Event", "EV", 1..6);
        ids.1 = old_sets(sd, "Normal", "NO", 6..9);
    });
    let old = ids.0.clone();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let put = answers.clone();
    let (g, g2) = (run.gate.clone(), run.gate.clone());
    let hooks: Vec<Hook> = vec![
        (5_000_000, Box::new(move |_: &mut Engine| g.shut())),
        (
            8_000_000,
            Box::new(move |e: &mut Engine| {
                g2.wait();
                for c in ask(&ids.0, &ids.1) {
                    put.lock().unwrap().push(send(e, &g2, c));
                }
                stop(e, &g2);
            }),
        ),
    ];
    let mut engine = run.go(hooks);
    engine.shutdown();
    let answers = std::mem::take(&mut *answers.lock().unwrap());
    let answers = answers.iter().map(|rx| rx.try_recv().unwrap()).collect();
    (run, answers, old)
}

/// The stops wait for what is queued: the answers are there when they return.
#[test]
fn a_stop_finishes_the_requests_before_it() {
    for stop in ["record_stop", "prepare_shutdown", "shutdown"] {
        let (run, answers, old) = stopped(
            &format!("off-{stop}"),
            |old, normal| {
                vec![
                    not_event(old),
                    delete(normal, false),
                    // Behind the first request these are in Normal.
                    not_event(old),
                ]
            },
            move |e, gate| {
                gate.open();
                match stop {
                    "record_stop" => assert_eq!(e.command(action(stop))["ok"], true),
                    "shutdown" => e.shutdown(),
                    _ => {
                        let reason = "test".into();
                        let r = e.command(Command::PrepareShutdown { reason });
                        assert_eq!(r["closed"], true, "{r}");
                    }
                }
            },
        );
        assert_eq!(answers[0]["moved"].as_object().unwrap().len(), 5, "{stop}");
        assert_eq!(answers[1]["deleted"].as_array().unwrap().len(), 3, "{stop}");
        for id in &old {
            assert_eq!(answers[2]["failed"][id]["code"], "not_found", "{stop}");
        }
        assert!(files(&run.sd(), "Event/").is_empty(), "{stop}");
        assert_eq!(files(&run.sd(), "Normal/Front/NO20261201").len(), 5);
    }
}

/// What a format or a card that is pulled leaves undone is answered as failed.
#[test]
fn a_format_and_a_pulled_card_answer_what_is_left() {
    let ask = |old: &[String], normal: &[String]| vec![not_event(old), delete(normal, false)];
    let pulled = |e: &mut Engine, gate: &Gate| {
        gate.present.store(false, Ordering::Relaxed);
        e.handle(Input::Pmu(8_000_000, PmuEvent::SdRemoved));
        assert!(gate.held(), "the engine waited for the card");
        gate.open();
    };
    let format = |e: &mut Engine, gate: &Gate| {
        gate.open();
        assert_eq!(e.command(action("format_sd"))["ok"], true);
    };
    for (tag, code) in [("off-format", "sd_busy"), ("off-pulled", "sd_missing")] {
        let (run, answers, old) = if code == "sd_busy" {
            stopped(tag, ask, format)
        } else {
            stopped(tag, ask, pulled)
        };
        for id in &old {
            assert_eq!(answers[0]["failed"][id]["code"], code, "{}", answers[0]);
        }
        assert_eq!(answers[0]["moved"], json!({}));
        assert_eq!(answers[1]["deleted"], json!([]), "{}", answers[1]);
        assert_eq!(answers[1]["failed"].as_object().unwrap().len(), 3);
        // The pulled card is as it was.
        let kept = files(&run.sd(), "20261201").len();
        assert_eq!(kept, if code == "sd_busy" { 0 } else { 8 * 3 });
    }
}

/// The first clip set of a run on a card whose last clip has number `index`.
fn open_after(index: u32) -> String {
    format!("Normal/NO20261218-090000-{:06}", index + 1)
}

/// Clips whose files are open are not deleted, whenever the request's turn comes.
#[test]
fn a_clip_that_is_being_written_is_not_deleted() {
    let (run, answers, _) = stopped(
        "off-in-use",
        |old, _| {
            let open = open_after(8);
            vec![
                delete(&[old[0].clone(), open.clone()], true),
                delete(&[open], false),
            ]
        },
        |_, gate| gate.open(),
    );
    let open = open_after(8);
    assert_eq!(answers[0]["deleted"].as_array().unwrap().len(), 1);
    for a in &answers {
        let e = &a["failed"][&open];
        assert_eq!(e["code"], "file_in_use", "{a}");
        assert_eq!(e["retry_after_s"], 60, "{a}");
    }
    assert_eq!(files(&run.sd(), &open.replace('/', "/Front/")).len(), 1);
}

/// 60 clips in one request go to the card writer one by one: it is never given more than one
/// before the engine has looked at the frames again.
#[test]
fn the_recording_writes_between_the_clips_of_one_request() {
    let mut old = Vec::new();
    let mut run = Run::new("off-steps", common::spec(12), |sd| {
        old = old_sets(sd, "Event", "EV", 1..61);
    });
    let sd = run.sd();
    let ids = old.clone();
    let (g, g2) = (run.gate.clone(), run.gate.clone());
    let answer = slot::<Receiver<Value>>();
    let put = answer.clone();
    let hooks: Vec<Hook> = vec![
        (4_000_000, Box::new(move |_: &mut Engine| g.shut())),
        (
            7_000_000,
            Box::new(move |e: &mut Engine| {
                g2.wait();
                *put.lock().unwrap() = Some(send(e, &g2, not_event(&ids)));
                g2.open();
                let left = || files(&sd, "Event/Front").len();
                let end = std::time::Instant::now() + GIVE_UP;
                while left() > 0 {
                    // The engine takes nothing meanwhile: the writer has one clip at most.
                    let before = left();
                    std::thread::sleep(Duration::from_millis(5));
                    assert!(before - left() <= 1, "more than one clip in one go");
                    assert!(std::time::Instant::now() < end, "{} left", left());
                    // One input: the engine takes the result and gives the next clip.
                    e.handle(Input::Heat(7_000_000, 0));
                }
            }),
        ),
    ];
    let mut engine = run.go(hooks);
    let answer = answer.lock().unwrap().take().unwrap();
    let answer = answer.recv_timeout(GIVE_UP).unwrap();
    assert_eq!(answer["moved"].as_object().unwrap().len(), 60);
    engine.shutdown();
    no_frame_lost(&mut engine, &run.sd());
}
