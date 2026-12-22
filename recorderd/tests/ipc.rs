//! Reference client for the recorderd socket (docs/CONTRACTS.md "recorderd socket"): what
//! camweb will do. Runs the engine on simulated hardware at 2x real time and talks to it
//! over the Unix socket: hello, status, subscribe, live view of both cameras (assembled into
//! fMP4s that ffprobe plays; a viewer that joins mid-GOP starts from the cached GOP), stills
//! with ETags, settings, mark, delete of an open file, heat.

mod common;

use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{probe, tempdir};
use recorderd::ipc::{
    Ctx, K_BLOB, K_PUSH, K_REQUEST, K_RESPONSE, Server, StillCache, read_frame, write_frame,
};
use recorderd::runner::{SimOptions, queue, run_merged};
use serde_json::{Value, json};

/// A minimal client.
struct Client(UnixStream);

impl Client {
    fn connect(path: &Path) -> Self {
        let s = UnixStream::connect(path).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
        Self(s)
    }

    fn request(&mut self, req: &Value) -> Value {
        write_frame(&mut self.0, K_REQUEST, req.to_string().as_bytes()).unwrap();
        let (kind, payload) = read_frame(&mut self.0).unwrap().expect("response");
        assert_eq!(kind, K_RESPONSE);
        serde_json::from_slice(&payload).unwrap()
    }

    fn frame(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        read_frame(&mut self.0)
    }
}

fn socket_path() -> PathBuf {
    // Unix socket paths are short (104 bytes on macOS): not under target/.
    std::env::temp_dir().join(format!("rd-{}.sock", &dtt_core::encoding::random_id()[..8]))
}

#[test]
fn reference_client() {
    let dir = tempdir("ipc");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let sock = socket_path();
    let env = recorderd::simulation::build(&common::spec(24), &sd, &data).unwrap();
    let mut engine = env.engine;
    let (tx, rx) = queue();
    let stills = Arc::new(StillCache::new(
        engine.jpeg(),
        engine.clock(),
        engine.shared.clone(),
    ));
    let _server = Server::start(
        &sock,
        Ctx {
            tx,
            bus: engine.bus.clone(),
            live: engine.live.clone(),
            stills,
            lab_stall: None,
            lab_tune: None,
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (clock, sources) = (env.clock.clone(), env.sources);
    let runner = std::thread::spawn(move || {
        run_merged(
            &mut engine,
            &clock,
            sources,
            &rx,
            SimOptions {
                speed: Some(2.0),
                ..Default::default()
            },
        )
        .unwrap();
        engine.shutdown();
        engine
    });

    // Pushes, on their own connection.
    let pushes: Arc<Mutex<Vec<Value>>> = Arc::default();
    let done = Arc::new(AtomicBool::new(false));
    let sub = {
        let mut c = Client::connect(&sock);
        assert_eq!(c.request(&json!({"op": "subscribe"}))["ok"], true);
        c.0.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let (pushes, done) = (pushes.clone(), done.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                match c.frame() {
                    Ok(Some((kind, p))) => {
                        assert_eq!(kind, K_PUSH);
                        pushes
                            .lock()
                            .unwrap()
                            .push(serde_json::from_slice(&p).unwrap());
                    }
                    Ok(None) => return,
                    Err(_) => {}
                }
            }
        })
    };

    let mut c = Client::connect(&sock);
    let hello = c.request(&json!({"op": "hello"}));
    assert_eq!(hello["proto"], 1, "{hello}");
    assert!(
        hello["features"]
            .as_array()
            .unwrap()
            .contains(&json!("live"))
    );

    // Let the recorder start.
    std::thread::sleep(Duration::from_millis(2500));
    let st = c.request(&json!({"op": "status"}));
    assert_eq!(st["ok"], true, "{st}");
    assert_eq!(st["status"]["recording"]["state"], "recording", "{st}");
    assert_eq!(st["status"]["cameras"]["rear"]["state"], "ok", "{st}");
    // Every poll gets the frame ledger's equation and the card's write and sync times; the
    // instruments' tables (per-thread CPU, the feeds, the preflight) only when asked for.
    let p = &st["status"]["pipeline"];
    let front = &p["ledger"]["streams"]["front_main"];
    assert!(front["fed"].as_u64().unwrap() > 0, "{p}");
    assert_eq!(front["unaccounted"], 0, "{p}");
    assert!(p["writer"]["write"]["n"].is_u64(), "{p}");
    assert!(
        p.get("threads").is_none() && p.get("preflight").is_none(),
        "{p}"
    );
    assert!(
        p["writer"].get("writev").is_none() && p["engine"].get("steps").is_none(),
        "{p}"
    );
    let st = c.request(&json!({"op": "status", "detail": true}));
    let p = &st["status"]["pipeline"];
    for k in ["threads", "feeds", "preflight", "tune"] {
        assert!(p.get(k).is_some(), "{k}: {p}");
    }
    assert!(
        p["ledger"]["streams"]["front_main"]["dropped_by"].is_object(),
        "{p}"
    );
    assert!(p["writer"]["slowest_by_kind"].is_object(), "{p}");
    // S14: every fragment so far went to the card in one `writev` (its head, 30 samples and
    // the audio frames are under 64 buffers), none cut short; and the engine's steps have
    // their own rows: each access unit's push, and the fragment cuts apart from them.
    let w = &p["writer"]["writev"];
    assert!(w["fragments"].as_u64().unwrap() >= 1, "{p}");
    assert_eq!(w["calls"], w["fragments"], "{p}");
    assert!(w["max_buffers"].as_u64().unwrap() > 30, "{p}");
    assert_eq!(w["short"], 0, "{p}");
    let steps = &p["engine"]["steps"];
    let cuts = steps["cut"]["n"].as_u64().unwrap();
    assert!(cuts >= 1, "{p}");
    assert!(
        steps["fragment"]["n"].as_u64().unwrap() > 30 * cuts / 2,
        "{p}"
    );
    assert!(steps["cut"]["max_ms"].is_f64(), "{p}");
    assert!(steps["fragment"]["over_20_ms"].is_u64(), "{p}");

    // Live view of the front camera: meta, init, a key frame, then frames.
    let live_file = dir.join("live.mp4");
    {
        let mut l = Client::connect(&sock);
        assert_eq!(
            l.request(&json!({"op": "live", "camera": "front"}))["ok"],
            true
        );
        let (k, meta) = l.frame().unwrap().unwrap();
        assert_eq!(k, 1);
        let meta: Value = serde_json::from_slice(&meta).unwrap();
        assert_eq!(meta["format"], "h265");
        assert_eq!(meta["width"], 320, "the front low-res stream: {meta}");
        let (k, init) = l.frame().unwrap().unwrap();
        assert_eq!(k, 2);
        let mut out = init;
        let mut frames = 0;
        while frames < 60 {
            let (k, frag) = l.frame().unwrap().unwrap();
            assert!(k == 5 || k == 3, "kind {k}");
            if frames == 0 {
                assert_eq!(k, 5, "starts at a key frame");
            }
            out.extend_from_slice(&frag);
            frames += 1;
        }
        std::fs::write(&live_file, &out).unwrap();
        let p = probe(&live_file);
        assert_eq!(p.codecs, ["hevc"]);
        assert_eq!(p.video_frames, 60);
    }
    // Rear live view: the rear main stream (no rear low-res here). It plays as well.
    {
        let mut l = Client::connect(&sock);
        assert_eq!(
            l.request(&json!({"op": "live", "camera": "rear"}))["ok"],
            true
        );
        let (k, meta) = l.frame().unwrap().unwrap();
        assert_eq!(k, 1);
        let meta: Value = serde_json::from_slice(&meta).unwrap();
        assert_eq!(meta["width"], 640, "{meta}");
        let (k, mut out) = l.frame().unwrap().unwrap();
        assert_eq!(k, 2);
        for n in 0..45 {
            let (k, frag) = l.frame().unwrap().unwrap();
            assert!(k == 5 || k == 3, "kind {k}");
            if n == 0 {
                assert_eq!(k, 5, "starts at a key frame");
            }
            out.extend_from_slice(&frag);
        }
        let rear_file = dir.join("live-rear.mp4");
        std::fs::write(&rear_file, &out).unwrap();
        let p = probe(&rear_file);
        assert_eq!(p.codecs, ["hevc"]);
        assert_eq!(p.video_frames, 45);
    }

    // Stills: JPEG body after the response; the same ETag again is not_modified.
    let r = c.request(&json!({"op": "still", "camera": "front", "size": "small"}));
    assert_eq!(r["ok"], true, "{r}");
    let len = r["length"].as_u64().unwrap() as usize;
    let (k, body) = c.frame().unwrap().unwrap();
    assert_eq!(k, K_BLOB);
    assert_eq!(body.len(), len);
    assert_eq!(&body[..2], &[0xff, 0xd8]);
    let etag = r["etag"].as_str().unwrap().to_owned();
    let r = c.request(
        &json!({"op": "still", "camera": "front", "size": "small", "if_none_match": etag}),
    );
    assert_eq!(r["not_modified"], true, "{r}");
    assert_eq!(r["length"], 0);
    let r = c.request(&json!({"op": "still", "camera": "side"}));
    assert_eq!(r["error"]["code"], "invalid_value");

    // Settings.
    let r = c.request(&json!({"op": "settings_get"}));
    assert_eq!(r["values"]["clip_length_s"], 60, "{r}");
    let r = c.request(
        &json!({"op": "settings_patch", "values": {"gsensor_sensitivity": "high"}, "by": "app"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    let r = c.request(&json!({"op": "settings_patch", "values": {"clip_length_s": 7}}));
    assert!(r["error"].is_object(), "{r}");
    // Factory reset (camweb with recorderd): every setting back to its default.
    let r = c.request(&json!({"op": "action", "name": "reset_settings", "by": "factory_reset"}));
    assert_eq!(r["ok"], true, "{r}");
    let r = c.request(&json!({"op": "settings_get"}));
    assert_eq!(r["values"]["gsensor_sensitivity"], "mid", "{r}");
    assert_eq!(r["values"]["speaker_volume"], 70, "{r}");

    // Mark this moment; delete of a file being written is refused.
    let r = c.request(&json!({"op": "mark", "pre_s": 5, "post_s": 10, "by": "app"}));
    assert_eq!(r["ok"], true, "{r}");
    let open = c.request(&json!({"op": "open_files"}));
    let first = open["open"][0].as_str().unwrap().to_owned();
    let r = c.request(&json!({"op": "delete", "paths": [first.clone()]}));
    assert_eq!(r["failed"][&first]["code"], "file_in_use", "{r}");

    // Heat lowers rates; step is echoed.
    let r = c.request(&json!({"op": "heat", "step": 2}));
    assert_eq!(r["step"], 2, "{r}");
    let r = c.request(&json!({"op": "status"}));
    assert_eq!(r["status"]["heat_step"], 2, "{r}");
    assert!(r["status"].get("thermal").is_none(), "{r}");
    let r = c.request(&json!({"op": "activity_verify"}));
    assert_eq!(r["ok"], true, "{r}");

    // Unknown op.
    let r = c.request(&json!({"op": "rear_off"}));
    assert_eq!(r["error"]["code"], "bad_request", "{r}");
    // A non-request frame.
    write_frame(&mut c.0, 0x42, b"x").unwrap();
    let (k, p) = c.frame().unwrap().unwrap();
    assert_eq!(k, K_RESPONSE);
    assert!(String::from_utf8_lossy(&p).contains("bad_request"));

    let engine = runner.join().unwrap();
    done.store(true, Ordering::Relaxed);
    sub.join().unwrap();
    let pushes = pushes.lock().unwrap().clone();
    let types: Vec<&str> = pushes.iter().filter_map(|p| p["type"].as_str()).collect();
    assert!(types.contains(&"state"), "{types:?}");
    let events: Vec<&str> = pushes
        .iter()
        .filter(|p| p["type"] == "event")
        .filter_map(|p| p["data"]["kind"].as_str())
        .collect();
    assert!(events.contains(&"moment_marked"), "{events:?} / {pushes:?}");
    assert_eq!(engine.counters.faults, 0);
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A viewer that joins in the middle of a GOP gets the cached GOP at once, over the socket,
/// for both cameras. The hook runs on the thread that publishes (the merged runner, as a
/// feed thread does on the camera), so nothing is published while it reads: what the viewers
/// get there can only be the cache. At 3.41 s frames 0 to 102 are published, 13 of them
/// since the key frame 90. Each viewer then goes on with what is published, and its fMP4
/// plays from the cached key frame.
#[test]
fn a_live_viewer_joining_mid_gop_starts_from_the_cached_gop() {
    let dir = tempdir("ipc-live-start");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let sock = socket_path();
    let env = recorderd::simulation::build(&common::spec(8), &sd, &data).unwrap();
    let mut engine = env.engine;
    let (tx, rx) = queue();
    let stills = Arc::new(StillCache::new(
        engine.jpeg(),
        engine.clock(),
        engine.shared.clone(),
    ));
    let _server = Server::start(
        &sock,
        Ctx {
            tx,
            bus: engine.bus.clone(),
            live: engine.live.clone(),
            stills,
            lab_stall: None,
            lab_tune: None,
        },
    )
    .unwrap();
    type Joined = (&'static str, Client, Vec<(u8, Vec<u8>)>);
    let (joined_tx, joined_rx) = std::sync::mpsc::channel::<Joined>();
    let (clock, sources, hook_sock) = (env.clock.clone(), env.sources, sock.clone());
    let runner = std::thread::spawn(move || {
        let join = move |_: &mut recorderd::engine::Engine| {
            for camera in ["front", "rear"] {
                let mut l = Client::connect(&hook_sock);
                assert_eq!(
                    l.request(&json!({"op": "live", "camera": camera}))["ok"],
                    true
                );
                // Meta, init and the 13 cached access units come at once. Then the stream
                // is quiet, because its publisher is this thread.
                let frames: Vec<(u8, Vec<u8>)> =
                    (0..15).map(|_| l.frame().unwrap().unwrap()).collect();
                l.0.set_read_timeout(Some(Duration::from_millis(200)))
                    .unwrap();
                assert!(l.frame().is_err(), "{camera}: a frame nobody published");
                l.0.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
                joined_tx.send((camera, l, frames)).unwrap();
            }
        };
        run_merged(
            &mut engine,
            &clock,
            sources,
            &rx,
            SimOptions {
                speed: Some(4.0),
                hooks: vec![(3_410_000, Box::new(join))],
                ..Default::default()
            },
        )
        .unwrap();
        engine.shutdown();
        engine
    });
    for _ in 0..2 {
        let (camera, mut l, frames) = joined_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the viewers joined");
        let kinds: Vec<u8> = frames.iter().map(|f| f.0).collect();
        let mut want = vec![1, 2, 5];
        want.extend([3; 12]);
        assert_eq!(kinds, want, "{camera}: meta, init, the cached GOP");
        let meta: Value = serde_json::from_slice(&frames[0].1).unwrap();
        let width = if camera == "front" { 320 } else { 640 };
        assert_eq!(meta["width"], width, "{camera}: {meta}");
        // Then what is published from there on, without a hole.
        let mut out: Vec<u8> = frames[1..].iter().flat_map(|f| f.1.clone()).collect();
        for _ in 13..60 {
            let (k, frag) = l.frame().unwrap().unwrap();
            assert!(k == 5 || k == 3, "{camera}: kind {k}");
            out.extend_from_slice(&frag);
        }
        let file = dir.join(format!("live-{camera}.mp4"));
        std::fs::write(&file, &out).unwrap();
        let p = probe(&file);
        assert_eq!(p.codecs, ["hevc"], "{camera}");
        assert_eq!(p.video_frames, 60, "{camera}");
    }
    let engine = runner.join().unwrap();
    // What the publisher counted (status with `detail`): every access unit of both live
    // streams, 8 s at 30 fps.
    let live = engine.pipeline_detail()["live"].clone();
    for (camera, stream) in [("front", "front_low"), ("rear", "rear_main")] {
        let c = &live[camera];
        assert_eq!(c["stream"], stream, "{live}");
        assert_eq!(
            (&c["access_units"], &c["published"]),
            (&json!(240), &json!(240)),
            "{live}"
        );
        assert_eq!(c["slow_viewers"], 0, "{live}");
    }
    assert!(engine.pipeline_status().get("live").is_none());
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `lab_card_stall` (README "Card stall on request"): a recorder that was not started for
/// bench stalls refuses it, so no client of a shipped recorder can hold its card writer. One
/// started with `--lab-card-stall` arms the stall the card writer then takes.
#[test]
fn lab_card_stall_only_in_a_run_started_for_it() {
    use recorderd::storage::LabStall;
    let dir = tempdir("ipc-stall");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(4), &sd, &data).unwrap();
    let engine = env.engine;
    let serve = |lab_stall: Option<Arc<LabStall>>| {
        let sock = socket_path();
        let (tx, rx) = queue();
        let stills = Arc::new(StillCache::new(
            engine.jpeg(),
            engine.clock(),
            engine.shared.clone(),
        ));
        let server = Server::start(
            &sock,
            Ctx {
                tx,
                bus: engine.bus.clone(),
                live: engine.live.clone(),
                stills,
                lab_stall,
                lab_tune: None,
            },
        )
        .unwrap();
        (server, rx, sock)
    };

    // As shipped: refused, with or without a time.
    let (_plain, _rx1, sock) = serve(None);
    let mut c = Client::connect(&sock);
    for req in [
        json!({"op": "lab_card_stall", "ms": 2000}),
        json!({"op": "lab_card_stall"}),
    ] {
        let r = c.request(&req);
        assert_eq!(r["error"]["code"], "unavailable", "{r}");
    }

    // A bench run: the stall is armed for the card writer.
    let stall = Arc::new(LabStall::default());
    let (_lab, _rx2, sock) = serve(Some(stall.clone()));
    let mut c = Client::connect(&sock);
    let r = c.request(&json!({"op": "lab_card_stall"}));
    assert_eq!(
        r,
        json!({"ok": true, "pending_ms": 0, "stalls": 0, "held_ms": 0})
    );
    for bad in [
        json!(0),
        json!(10_001),
        json!("2000"),
        json!(1.5),
        json!(-1),
    ] {
        let r = c.request(&json!({"op": "lab_card_stall", "ms": bad}));
        assert_eq!(r["error"]["code"], "invalid_value", "{r}");
    }
    let r = c.request(&json!({"op": "lab_card_stall", "ms": 80}));
    assert_eq!(
        r,
        json!({"ok": true, "pending_ms": 80, "stalls": 0, "held_ms": 0})
    );
    // What the card writer does after its next fragment write.
    assert!(stall.hold() >= 80);
    let r = c.request(&json!({"op": "lab_card_stall"}));
    assert_eq!(
        (&r["pending_ms"], &r["stalls"]),
        (&json!(0), &json!(1)),
        "{r}"
    );
    assert!(r["held_ms"].as_u64().unwrap() >= 80);
}

/// `lab_tune` (README "Switches for the CPU work"): refused by a recorder that was not started
/// for a bench run; in one that was, it shows every switch with the counters, and sets a list
/// whole or not at all.
#[test]
fn lab_tune_only_in_a_run_started_for_it() {
    use recorderd::tune::{Ae, Tune};
    // Not the process's switches: other tests run beside this one.
    static SWITCHES: Tune = Tune::new();
    let dir = tempdir("ipc-tune");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let env = recorderd::simulation::build(&common::spec(4), &sd, &data).unwrap();
    let engine = env.engine;
    let serve = |lab_tune: Option<&'static Tune>| {
        let sock = socket_path();
        let (tx, rx) = queue();
        let stills = Arc::new(StillCache::new(
            engine.jpeg(),
            engine.clock(),
            engine.shared.clone(),
        ));
        let server = Server::start(
            &sock,
            Ctx {
                tx,
                bus: engine.bus.clone(),
                live: engine.live.clone(),
                stills,
                lab_stall: None,
                lab_tune,
            },
        )
        .unwrap();
        (server, rx, sock)
    };

    let (_plain, _rx1, sock) = serve(None);
    let mut c = Client::connect(&sock);
    for req in [
        json!({"op": "lab_tune", "set": "ae=pace"}),
        json!({"op": "lab_tune"}),
    ] {
        let r = c.request(&req);
        assert_eq!(r["error"]["code"], "unavailable", "{r}");
    }

    SWITCHES.add_counters("ae", || json!({"runs": 25}));
    let (_lab, _rx2, sock) = serve(Some(&SWITCHES));
    let mut c = Client::connect(&sock);
    let shown = |ae: &str, fps: u32, mic: u32| {
        json!({
            "ok": true,
            "values": {"ae": ae, "display_fps": fps, "display_off_fps": 30,
                       "engine_batch_ms": 0, "mic_idle": mic, "feed_batch_ms": 0},
            "counters": {"ae": {"runs": 25}},
        })
    };
    let r = c.request(&json!({"op": "lab_tune"}));
    assert_eq!(r, shown("off", 30, 0));
    let r = c.request(&json!({"op": "lab_tune", "set": "ae=rest,display_fps=15"}));
    assert_eq!(r, shown("rest", 15, 0));
    assert_eq!((SWITCHES.ae(), SWITCHES.display_fps()), (Ae::Rest, 15));
    for bad in [
        json!("mic_idle=1,display_fps=4"),
        json!("rear_fps=5"),
        json!(""),
        json!(15),
        json!({"ae": "off"}),
        json!(null),
    ] {
        let r = c.request(&json!({"op": "lab_tune", "set": bad}));
        assert_eq!(r["error"]["code"], "invalid_value", "{r}");
    }
    let r = c.request(&json!({"op": "lab_tune", "set": "mic_idle=1"}));
    assert_eq!(r, shown("rest", 15, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Line mode, as shell uses it (CONTRACTS "Local services"): one command per line, one JSON
/// line back; `subscribe` streams a snapshot of recorderd's sections, then changes and events.
#[test]
fn line_mode_for_shell() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempdir("ipc-lines");
    let (sd, data) = (dir.join("sd"), dir.join("data"));
    let sock = socket_path();
    let env = recorderd::simulation::build(&common::spec(16), &sd, &data).unwrap();
    let mut engine = env.engine;
    let video = recorderd::hal::sim::SimVideoOut::default();
    engine.set_video_out(Box::new(video.clone()));
    let (tx, rx) = queue();
    let stills = Arc::new(StillCache::new(
        engine.jpeg(),
        engine.clock(),
        engine.shared.clone(),
    ));
    let _server = Server::start(
        &sock,
        Ctx {
            tx,
            bus: engine.bus.clone(),
            live: engine.live.clone(),
            stills,
            lab_stall: None,
            lab_tune: None,
        },
    )
    .unwrap();
    let (clock, sources) = (env.clock.clone(), env.sources);
    let runner = std::thread::spawn(move || {
        run_merged(
            &mut engine,
            &clock,
            sources,
            &rx,
            SimOptions {
                speed: Some(2.0),
                ..Default::default()
            },
        )
        .unwrap();
        engine.shutdown();
        engine
    });
    let call = |cmd: &str| -> Value {
        let mut s = UnixStream::connect(&sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(format!("{cmd}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    // A subscriber: the first line is the snapshot of recorderd's own sections.
    let mut sub = UnixStream::connect(&sock).unwrap();
    sub.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    sub.write_all(b"subscribe\n").unwrap();
    let mut subr = BufReader::new(sub.try_clone().unwrap());
    let mut first = String::new();
    subr.read_line(&mut first).unwrap();
    let snap: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(snap["type"], "snapshot", "{snap}");
    let keys: Vec<&String> = snap["data"].as_object().unwrap().keys().collect();
    assert!(
        keys.iter()
            .all(|k| ["recording", "cameras", "sd", "gps"].contains(&k.as_str())),
        "power and thermal belong to powerd: {keys:?}"
    );

    std::thread::sleep(Duration::from_millis(2500));
    let st = call("status");
    assert_eq!(st["ok"], true, "{st}");
    assert_eq!(st["data"]["recording"]["state"], "recording", "{st}");
    assert!(st["data"].get("power").is_none());
    assert_eq!(call("photo")["ok"], true);
    assert_eq!(call("mark")["ok"], true);
    assert_eq!(call("mic off")["ok"], true);
    assert_eq!(call("video front+rear")["ok"], true);
    assert_eq!(call("video sleep")["ok"], true, "the panel off");
    assert_eq!(call("video off")["ok"], true);
    // The video layer's state is in `status` beside the sections (CAMERA-ISSUES R18).
    let st = call("status");
    assert_eq!(st["display"]["layout"], "off", "{st}");
    assert!(st["display"]["out"].is_null(), "{st}");
    *video.health.lock().unwrap() = Some(recorderd::hal::panel::DisplayHealth {
        running: true,
        preview: "running",
        preview_error: None,
        stall: None,
        stalls: 2,
        restart_reports: 0,
        rear: "ready",
        rear_error: None,
        rear_switches: 0,
        slow: true,
        sleeps: 1,
        fps: 5,
        rear_fps: 25,
        rate_error: None,
    });
    let st = call("status");
    assert_eq!(st["display"]["out"]["stalls"], 2, "{st}");
    assert_eq!(st["display"]["out"]["preview"], "running", "{st}");
    assert_eq!(st["display"]["out"]["rear"], "ready", "{st}");
    assert_eq!(st["display"]["out"]["slow"], true, "{st}");
    assert_eq!(st["display"]["out"]["fps"], 5, "{st}");
    let r = call("video sideways");
    assert_eq!(
        (r["ok"].clone(), r["error"].clone()),
        (json!(false), json!("invalid_value"))
    );
    let r = call("rear off");
    assert_eq!(
        (r["ok"].clone(), r["error"].clone()),
        (json!(false), json!("unknown_command"))
    );
    let r = call(&"x".repeat(300));
    assert_eq!(r["error"], "line_too_long");

    // The subscriber saw the change and the mark.
    let mut saw_audio_off = false;
    let mut saw_mark = false;
    for _ in 0..200 {
        let mut l = String::new();
        if subr.read_line(&mut l).unwrap_or(0) == 0 {
            break;
        }
        let v: Value = serde_json::from_str(&l).unwrap();
        saw_audio_off |= v["type"] == "state" && v["data"]["recording"]["audio"] == false;
        saw_mark |= v["type"] == "event" && v["data"]["kind"] == "moment_marked";
        if saw_audio_off && saw_mark {
            break;
        }
    }
    assert!(saw_audio_off, "mic off reached the subscriber");
    assert!(saw_mark, "moment_marked reached the subscriber");
    drop(subr);
    drop(sub);

    let engine = runner.join().unwrap();
    assert!(!engine.settings.audio, "mic off is the audio setting");
    let shown = video.shown.lock().unwrap().clone();
    assert_eq!(
        shown,
        [
            recorderd::hal::VideoLayout::FrontRear,
            recorderd::hal::VideoLayout::Sleep,
            recorderd::hal::VideoLayout::Off
        ]
    );
    // Photos land in Photo/<Camera>.
    assert!(
        common::mp4s(&sd.join("Photo")).is_empty()
            && std::fs::read_dir(sd.join("Photo/Front")).unwrap().count() == 1
    );
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Connections that ask for nothing do not lock the others out: there are few places, and one
/// that sends no request, or stops in the middle of one, loses its place after ten seconds.
/// One that has made a request may idle. A request longer than any real one is refused.
#[test]
fn silent_connections_and_huge_requests_do_not_hold_the_socket() {
    let dir = tempdir("ipc-silent");
    let sock = socket_path();
    let env =
        recorderd::simulation::build(&common::spec(1), &dir.join("sd"), &dir.join("data")).unwrap();
    let engine = env.engine;
    let (tx, _rx) = queue();
    let _server = Server::start(
        &sock,
        Ctx {
            tx,
            bus: engine.bus.clone(),
            live: engine.live.clone(),
            stills: Arc::new(StillCache::new(
                engine.jpeg(),
                engine.clock(),
                engine.shared.clone(),
            )),
            lab_stall: None,
            lab_tune: None,
        },
    )
    .unwrap();
    let hello = json!({"op": "hello"});
    let mut kept = Client::connect(&sock);
    assert_eq!(kept.request(&hello)["ok"], true);

    let mut huge = Client::connect(&sock);
    huge.0.write_all(&[K_REQUEST]).unwrap();
    huge.0
        .write_all(&(recorderd::ipc::MAX_REQUEST as u32 + 1).to_be_bytes())
        .unwrap();
    let (_, p) = huge.frame().unwrap().unwrap();
    assert!(String::from_utf8_lossy(&p).contains("too_large"));
    assert!(huge.frame().unwrap().is_none(), "closed");
    drop(huge);

    // Every place but one taken by clients that send nothing, half a frame's head, half a line.
    let t = std::time::Instant::now();
    let silent: Vec<Client> = (1..recorderd::ipc::MAX_CONNECTIONS)
        .map(|i| {
            let mut c = Client::connect(&sock);
            let sent: &[u8] = match i % 3 {
                0 => &[],
                1 => &[K_REQUEST, 0, 0],
                _ => b"stat",
            };
            c.0.write_all(sent).unwrap();
            c
        })
        .collect();
    let mut one_more = Client::connect(&sock);
    let (_, p) = one_more.frame().unwrap().unwrap();
    assert!(String::from_utf8_lossy(&p).contains("busy"));
    for mut c in silent {
        let mut b = Vec::new();
        c.0.read_to_end(&mut b).expect("closed by the server");
    }
    let waited = t.elapsed().as_secs_f64();
    assert!((9.0..25.0).contains(&waited), "{waited}");
    assert_eq!(Client::connect(&sock).request(&hello)["ok"], true);
    assert_eq!(kept.request(&hello)["ok"], true, "it may idle");
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_dir_all(&dir);
}
