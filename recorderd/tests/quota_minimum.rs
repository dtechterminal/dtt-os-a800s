//! A test quota (`--sd-quota-mb`) smaller than the loop needs is raised to 2.5 clip sets at the
//! current mode's bit rates plus the floor, at the start and when a setting changes, and the
//! change is logged (CAMERA-ISSUES R17: a 300 MB quota with 270 MB 4K sets stopped recording
//! without a word).

mod common;

use common::tempdir;
use recorderd::engine::Command;
use recorderd::hal::Storage;
use recorderd::storage::{FLOOR_BYTES, min_quota};
use serde_json::{Value, json};

/// Bytes of one clip set at the default settings (front 45, low 1, rear 12 Mbit/s) and `clip_s`.
fn set_bytes(clip_s: u64) -> u64 {
    (45 + 1 + 12) * 1_000_000 / 8 * clip_s
}

fn quota_entries(data: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(data.join("activity.jsonl"))
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(_, j)| serde_json::from_str::<Value>(j).unwrap())
        .filter(|e| e["kind"] == "settings" && e["data"]["sd_quota_mb"].is_object())
        .collect()
}

fn patch(engine: &mut recorderd::engine::Engine, v: Value) {
    let values = v.as_object().unwrap().clone();
    let r = engine.command(Command::SettingsPatch { values, by: None });
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn a_small_quota_is_raised_to_the_loop_minimum() {
    let dir = tempdir("quota-min");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(1);
    spec.sd_quota = Some(300 << 20);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;

    // At the start: 300 MB is below 2.5 sets of about 435 MB.
    let min60 = min_quota(set_bytes(60));
    assert_eq!(min60, FLOOR_BYTES + 1_087_500_000);
    assert_eq!(env.storage.quota(), Some(min60));
    let space = env.storage.space().unwrap();
    assert!(space.total_bytes == min60, "{space:?}");
    let q = quota_entries(&data);
    assert_eq!(q.len(), 1, "{q:?}");
    assert_eq!(q[0]["by"], "recorderd");
    assert_eq!(q[0]["data"]["sd_quota_mb"]["from"], 300);
    assert_eq!(
        q[0]["data"]["sd_quota_mb"]["to"],
        json!(min60.div_ceil(1 << 20))
    );
    assert_eq!(q[0]["data"]["reason"], "below_loop_minimum");

    // Longer clips need more: raised again.
    patch(&mut engine, json!({"clip_length_s": 180}));
    let min180 = min_quota(set_bytes(180));
    assert_eq!(env.storage.quota(), Some(min180));
    assert_eq!(quota_entries(&data).len(), 2);

    // A lower bit rate never lowers the quota, and logs nothing.
    patch(
        &mut engine,
        json!({"front_bitrate_mbps": 8, "clip_length_s": 60}),
    );
    assert_eq!(env.storage.quota(), Some(min180));
    assert_eq!(quota_entries(&data).len(), 2);
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_minimum_follows_the_front_mode() {
    let dir = tempdir("quota-mode");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("recorderd.json"),
        r#"{"front_mode": "1440p30", "clip_length_s": 60}"#,
    )
    .unwrap();
    let mut spec = common::spec(1);
    spec.sd_quota = Some(600 << 20);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    // 1440p records the front at 24/45 of the ceiling: 24 + 1 + 12 Mbit/s.
    let min = min_quota(37_000_000 / 8 * 60);
    assert_eq!(env.storage.quota(), Some(min));
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_large_enough_quota_or_none_is_left_alone() {
    for quota in [None, Some(3u64 << 30)] {
        let dir = tempdir("quota-ok");
        let (sd, data) = (dir.join("sd"), dir.join("data"));
        let mut spec = common::spec(1);
        spec.sd_quota = quota;
        let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
        let mut engine = env.engine;
        patch(&mut engine, json!({"clip_length_s": 120}));
        assert_eq!(env.storage.quota(), quota);
        assert!(quota_entries(&data).is_empty());
        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
