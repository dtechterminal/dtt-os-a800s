//! End to end on simulated hardware: loop recording with audio, a G-sensor impact, Mark this
//! moment, Not an event, thumbnails, GPS log, signed Incident manifests that dtt-core
//! verifies, and an activity log that verifies. Every clip plays in ffprobe.

mod common;

use std::path::{Path, PathBuf};

use common::{mp4s, probe, tempdir};
use dtt_core::events::EventKind;
use recorderd::engine::{Command, Engine, Push};
use recorderd::runner::{Hook, SimOptions, queue, run_merged};

fn walk(d: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p);
            }
        }
    }
}

#[test]
fn record_impact_mark_not_event() {
    let dir = tempdir("e2e");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let mut spec = common::spec(130);
    spec.impacts = vec![(30_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let events = engine.bus.subscribe();
    let hooks: Vec<Hook> = vec![
        (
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
        ),
        (
            125_000_000,
            Box::new(|e: &mut Engine| {
                // The marked set (60–120 s) is closed by now; the owner says it was nothing.
                let r = e.command(Command::NotEvent {
                    ids: vec!["Event/EV20261218-090100-000002".into()],
                    by: Some("owner".into()),
                });
                assert_eq!(r["ok"], true, "{r}");
                assert!(r["failed"].as_object().is_none_or(|f| f.is_empty()), "{r}");
            }),
        ),
    ];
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
    engine.shutdown();
    let key = engine.device_public_key();

    // Layout: the impact set is an Event, the marked set went back to Normal, the third set
    // is Normal. Each set has front, rear and front low-res.
    let ev = mp4s(&sd.join("Event"));
    let names: Vec<String> = ev
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(
        names
            .iter()
            .all(|n| n.starts_with("EV20261218-090000-000001")),
        "{names:?}"
    );
    assert!(
        sd.join("Event/Front/EV20261218-090000-000001F.mp4")
            .exists()
    );
    assert!(sd.join("Event/Back/EV20261218-090000-000001B.mp4").exists());
    assert!(
        sd.join("Normal/Front/NO20261218-090100-000002F.mp4")
            .exists(),
        "not-event moved it back"
    );
    assert!(
        sd.join("Normal/Back/NO20261218-090100-000002B.mp4")
            .exists()
    );
    assert!(
        sd.join("Normal/Front/NO20261218-090200-000003F.mp4")
            .exists()
    );
    assert!(
        mp4s(&sd.join("Event"))
            .iter()
            .all(|p| !p.to_string_lossy().contains("000002"))
    );

    // Every clip plays, with video and audio on the front.
    let all = mp4s(&sd);
    assert!(all.len() >= 9, "{all:?}");
    for f in &all {
        let p = probe(f);
        assert_eq!(p.codecs[0], "hevc", "{}", f.display());
        assert!(p.video_frames > 0);
    }
    let f1 = probe(&sd.join("Event/Front/EV20261218-090000-000001F.mp4"));
    assert_eq!(f1.codecs, ["hevc", "aac"]);
    assert!(
        (1790..=1810).contains(&f1.video_frames),
        "60 s at 30 fps: {}",
        f1.video_frames
    );

    // Thumbnails for each set and camera.
    let mut files = Vec::new();
    walk(&sd, &mut files);
    let thumbs = files
        .iter()
        .filter(|p| {
            p.to_string_lossy().contains("/.t_") && p.extension().is_some_and(|x| x == "jpg")
        })
        .count();
    assert!(thumbs >= 6, "{thumbs} thumbnails");

    // Manifests: one per Event clip, signed by the device key, valid for the file as written.
    let manifests: Vec<&PathBuf> = files
        .iter()
        .filter(|p| p.to_string_lossy().ends_with(".manifest.json"))
        .collect();
    assert!(manifests.len() >= 2, "{manifests:?}");
    for m in &manifests {
        assert!(
            !m.to_string_lossy().contains("000002") && !m.to_string_lossy().contains("/Normal/"),
            "no manifest left for a not-event clip: {}",
            m.display()
        );
        let hdir = m.parent().unwrap();
        let cam = hdir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches(".h_")
            .to_owned();
        let clip = m
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_end_matches(".manifest.json")
            .to_owned();
        let media = hdir.parent().unwrap().join(cam).join(&clip);
        let sig = std::fs::read(m.with_extension("sig")).unwrap();
        let body = std::fs::read(m).unwrap();
        let v = dtt_core::incident::verify(&body, &sig, &key, &std::fs::read(&media).unwrap());
        assert!(v.is_valid(), "{}: {v:?}", media.display());
    }
    assert!(
        !files
            .iter()
            .any(|p| p.to_string_lossy().ends_with(".partial")),
        "no journals left"
    );

    // GPS log: one line per second once the fix arrived, in the stock field layout.
    let gps: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("GPSData")
        })
        .collect();
    assert_eq!(gps.len(), 1);
    let text = std::fs::read_to_string(gps[0]).unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| l.contains(",A,")).collect();
    assert!(lines.len() >= 120, "{} lines", lines.len());
    for l in &lines {
        let f: Vec<&str> = l.split(',').collect();
        assert_eq!(f.len(), 13, "{l}");
        f[0].parse::<i64>().unwrap();
        f[2].parse::<f64>().unwrap();
        f[3].parse::<f64>().unwrap();
    }
    // The impact is in the GPS log's G columns.
    assert!(lines.iter().any(|l| {
        l.split(',')
            .nth(6)
            .and_then(|x| x.parse::<f64>().ok())
            .is_some_and(|g| g.abs() > 1.5)
    }));

    // Events on the bus.
    let mut kinds = Vec::new();
    for p in events.try_iter() {
        if let Push::Event(e) = p {
            kinds.push(match e {
                EventKind::Gsensor { .. } => "gsensor",
                EventKind::MomentMarked { .. } => "moment_marked",
                EventKind::NotEvent { .. } => "not_event",
                EventKind::ClipSaved { .. } => "clip_saved",
                EventKind::RecordingError { .. } => "recording_error",
                _ => "other",
            });
        }
    }
    for k in ["gsensor", "moment_marked", "not_event", "clip_saved"] {
        assert!(kinds.contains(&k), "{k} missing from {kinds:?}");
    }
    assert!(!kinds.contains(&"recording_error"), "{kinds:?}");

    // Activity log verifies and has the owner's actions.
    let log = std::fs::read_to_string(data.join("activity.jsonl")).unwrap();
    assert!(log.contains(r#""kind":"not_event""#), "{log}");
    let v = recorderd::activity::verify_file(&data.join("activity.jsonl"), Some(&key)).unwrap();
    assert!(v.ok(), "{v:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The camera's directories (services.toml): recorderd has `/data`, camweb `/data/camweb`,
/// and the phone gets the device key from camweb when it is paired. The manifests of an
/// Incident pack verify with that key, though a recorder of before had a key of its own.
#[test]
fn manifests_verify_with_the_key_the_phone_got_from_camweb() {
    let dir = tempdir("e2e-key");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    std::fs::create_dir_all(data.join("camweb")).unwrap();
    // The recorder of before, with its key and a log signed with it.
    let own = dtt_core::incident::DeviceKey::from_seed(&[1; 32]);
    let file = |id: &str, seed: &str| {
        format!("{{\n  \"v\": 1,\n  \"camera_id\": \"{id}\",\n  \"device_key\": \"{seed}\"\n}}")
    };
    std::fs::write(
        data.join("device.json"),
        file("0101010101010101", &"01".repeat(32)),
    )
    .unwrap();
    let at = "2026-12-18T08:00:00Z";
    let (mut log, _) = recorderd::activity::ActivityLog::open(&data.join("activity.jsonl"));
    log.checkpoint(at, true, &own).unwrap();
    drop(log);
    // As camweb's store writes it.
    let paired = dtt_core::incident::DeviceKey::from_seed(&[2; 32]).public_key();
    std::fs::write(
        data.join("camweb/device.json"),
        file("0202020202020202", &"02".repeat(32)),
    )
    .unwrap();

    let mut spec = common::spec(30);
    spec.impacts = vec![(5_000_000, 3.0)];
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    assert_eq!(engine.camera_id(), "0202020202020202");
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    engine.shutdown();
    let mut files = Vec::new();
    walk(&sd.join("Event"), &mut files);
    let manifests: Vec<&PathBuf> = files
        .iter()
        .filter(|p| p.to_string_lossy().ends_with(".manifest.json"))
        .collect();
    assert_eq!(manifests.len(), 2, "{files:?}");
    for m in manifests {
        let clip = m.file_name().unwrap().to_string_lossy().into_owned();
        let clip = clip.trim_end_matches(".manifest.json");
        let media = files
            .iter()
            .find(|p| {
                p.file_name().unwrap().to_string_lossy() == clip
                    && !p.to_string_lossy().contains("/.s_")
            })
            .unwrap();
        let v = dtt_core::incident::verify(
            &std::fs::read(m).unwrap(),
            &std::fs::read(m.with_extension("sig")).unwrap(),
            &paired,
            &std::fs::read(media).unwrap(),
        );
        assert!(v.is_valid(), "{}: {v:?}", media.display());
    }
    // Each file of the log verifies with the key that signed it.
    for (name, key) in [
        ("activity.jsonl", paired),
        ("activity.1.jsonl", own.public_key()),
    ] {
        let v = recorderd::activity::verify_file(&data.join(name), Some(&key)).unwrap();
        assert!(v.ok(), "{name}: {v:?}");
    }
    assert!(data.join("device.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tampered activity log fails verification at the edited line.
#[test]
fn activity_log_detects_tampering() {
    let dir = tempdir("e2e-tamper");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(5), &sd, &data).unwrap();
    let mut engine = env.engine;
    let (_tx, rx) = queue();
    run_merged(
        &mut engine,
        &env.clock,
        env.sources,
        &rx,
        SimOptions::default(),
    )
    .unwrap();
    let r = engine.command(Command::Delete {
        paths: vec!["Normal/Front/NO20261218-090000-000001F.mp4".into()],
        ids: vec![],
        include_protected: false,
        by: Some("owner".into()),
    });
    assert!(r.get("ok").is_some() || r.get("error").is_some());
    engine.shutdown();
    let key = engine.device_public_key();
    let path = data.join("activity.jsonl");
    assert!(
        recorderd::activity::verify_file(&path, Some(&key))
            .unwrap()
            .ok()
    );
    let text = std::fs::read_to_string(&path).unwrap();
    let tampered = text.replacen(r#""by":"recorderd""#, r#""by":"someone""#, 1);
    assert_ne!(text, tampered);
    std::fs::write(&path, tampered).unwrap();
    assert!(
        !recorderd::activity::verify_file(&path, Some(&key))
            .unwrap()
            .ok()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A factory reset in the middle of a drive: camweb has another `device.json` then, and the
/// phone paired after it gets that key. The clip that was protected before is signed with the
/// key its manifest names, however late the hasher is done with it; from the next clip set on
/// it is the new key and camera id.
#[test]
fn a_new_device_key_signs_from_the_next_clip_set_on() {
    let dir = tempdir("e2e-new-key");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let camweb = data.join("camweb");
    std::fs::create_dir_all(&camweb).unwrap();
    // As camweb's store writes it.
    let put = move |n: u8| {
        let hex = format!("{n:02}");
        let text = format!(
            r#"{{"v":1,"camera_id":"{}","device_key":"{}"}}"#,
            hex.repeat(8),
            hex.repeat(32)
        );
        std::fs::write(camweb.join("device.tmp"), text).unwrap();
        std::fs::rename(camweb.join("device.tmp"), camweb.join("device.json")).unwrap();
    };
    put(1);
    let mut spec = common::spec(130);
    spec.impacts = vec![(30_000_000, 3.0), (90_000_000, 3.0)];
    // The first clip's manifest comes long after the change of key.
    spec.writer_thread = true;
    spec.writer_bytes = 1 << 30;
    spec.hasher.slow_bytes_per_s = Some(4 << 20);
    let env = recorderd::simulation::build(&spec, &sd, &data).unwrap();
    let mut engine = env.engine;
    let hooks: Vec<Hook> = vec![
        (40_000_000, Box::new(move |_: &mut Engine| put(2))),
        (
            50_000_000,
            Box::new(|e: &mut Engine| assert_eq!(e.camera_id(), "01".repeat(8))),
        ),
        (
            70_000_000,
            Box::new(|e: &mut Engine| assert_eq!(e.camera_id(), "02".repeat(8))),
        ),
    ];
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
    engine.shutdown();
    let public = |n: u8| dtt_core::incident::DeviceKey::from_seed(&[n; 32]).public_key();
    for (n, set) in [(1, "090000-000001"), (2, "090100-000002")] {
        for (folder, letter) in [("Front", 'F'), ("Back", 'B')] {
            let clip = format!("EV20261218-{set}{letter}.mp4");
            let m = sd.join(format!("Event/.h_{folder}/{clip}.manifest.json"));
            let body = std::fs::read(&m).unwrap();
            let v = dtt_core::incident::verify(
                &body,
                &std::fs::read(m.with_extension("sig")).unwrap(),
                &public(n),
                &std::fs::read(sd.join(format!("Event/{folder}/{clip}"))).unwrap(),
            );
            assert!(v.is_valid(), "{clip}: {v:?}");
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["camera_id"], format!("{n:02}").repeat(8), "{clip}");
        }
    }
    // Each file of the activity log is one key's.
    for (name, n) in [("activity.1.jsonl", 1), ("activity.jsonl", 2)] {
        let v = recorderd::activity::verify_file(&data.join(name), Some(&public(n))).unwrap();
        assert!(v.ok(), "{name}: {v:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
