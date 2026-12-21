//! Which clips a marked moment protects (API.md §9.1): those of its own time and no others,
//! wherever the time lies. A time far ahead (milliseconds sent for seconds) is refused, one a
//! little ahead protects nothing before it comes, and one no clip is of is `not_found`.

mod common;

use std::path::Path;

use common::{mp4s, tempdir};
use recorderd::engine::{Command, Engine};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};
use serde_json::Value;

/// The simulation's start: 2026-12-18T09:00:00Z.
const T0: i64 = 1_797_584_400;

fn mark(at: i64) -> Command {
    Command::Mark {
        at: Some(at),
        pre_s: 10,
        post_s: 20,
        by: Some("owner".into()),
    }
}

/// The names of the front clips in `folder`.
fn front(sd: &Path, folder: &str) -> Vec<String> {
    mp4s(&sd.join(folder).join("Front"))
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn run(sd: &Path, data: &Path, seconds: u64, start: i64, hooks: Vec<Hook>) -> Engine {
    let mut spec = common::spec(seconds);
    spec.start_utc_s = start;
    let env = recorderd::simulation::build(&spec, sd, data).unwrap();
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
    engine
}

fn moments(e: &mut Engine) -> Vec<Value> {
    e.command(Command::Moments)["items"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn a_moment_to_come_protects_its_own_clip_and_one_far_ahead_is_refused() {
    let dir = tempdir("mark-ahead");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let hooks: Vec<Hook> = vec![(
        10_000_000,
        Box::new(|e: &mut Engine| {
            for at in [
                (T0 + 10) * 1000,
                T0 + 10 + 301,
                i64::MAX,
                i64::MAX / 1_000_000,
            ] {
                let r = e.command(mark(at));
                assert_eq!(r["error"]["code"], "invalid_value", "{at}: {r}");
            }
            for at in [T0 - 100, 0, i64::MIN, i64::MIN / 1_000_000] {
                let r = e.command(mark(at));
                assert_eq!(r["error"]["code"], "not_found", "{at}: {r}");
            }
            assert!(moments(e).is_empty());
            // 09:02:10 to 09:02:40.
            assert_eq!(e.command(mark(T0 + 140))["ok"], true);
        }),
    )];
    let mut engine = run(&sd, &data, 200, T0, hooks);
    let m = moments(&mut engine);
    engine.shutdown();
    let clip = "EV20261218-090200-000003";
    assert_eq!(m.len(), 1, "{m:?}");
    assert_eq!(m[0]["state"], "saved");
    assert_eq!(
        m[0]["clip_ids"],
        serde_json::json!([format!("Event/{clip}")])
    );
    assert_eq!(front(&sd, "Event"), [format!("{clip}F.mp4")]);
    assert_eq!(front(&sd, "Normal").len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}
