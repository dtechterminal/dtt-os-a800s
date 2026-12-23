//! camweb with recorderd as the recorder (`-recorderd`, v1/recorder.rs, G5): the API routes
//! that Phase 1 answers from cardv go to a stand-in recorderd speaking the framed protocol.

mod common;

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use camweb::device::Device as _;
use camweb::v1::recorder::{
    Recorder, filter_to_schema, migrate_once, migration_values, owned_sections, static_code, typed,
};
use common::{Opts, TempDir, test_server_opts};
use serde_json::{Value, json};

fn read_frame(s: &mut UnixStream) -> Option<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    s.read_exact(&mut h).ok()?;
    let len = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).ok()?;
    Some((h[0], p))
}

fn write_frame(s: &mut UnixStream, kind: u8, p: &[u8]) {
    let mut m = vec![kind];
    m.extend_from_slice(&(p.len() as u32).to_be_bytes());
    m.extend_from_slice(p);
    s.write_all(&m).unwrap();
}

fn schema() -> Value {
    json!([
        {"id": "clip_length_s", "type": "enum", "options": [{"value": 60}, {"value": 120}, {"value": 180}], "apply": "live"},
        {"id": "audio", "type": "bool", "apply": "live"},
        {"id": "burnin_logo", "type": "bool", "apply": "live"},
        {"id": "gsensor_sensitivity", "type": "enum", "options": [{"value": "off"}, {"value": "low"}, {"value": "mid"}, {"value": "high"}], "apply": "live"},
        {"id": "event_pre_s", "type": "int", "min": 0, "max": 30, "apply": "live"},
        {"id": "speaker_volume", "type": "enum", "options": [{"value": 0}, {"value": 40}, {"value": 70}, {"value": 100}], "apply": "live"},
        {"id": "anti_flicker", "type": "enum", "options": [{"value": "off"}, {"value": "50"}, {"value": "60"}], "apply": "live"},
    ])
}

type ActionHook = Box<dyn FnMut(&str) + Send>;

/// A stand-in recorderd: records every request and answers the ops camweb uses.
struct FakeRecorderd {
    socket: PathBuf,
    requests: Arc<Mutex<Vec<Value>>>,
    /// What the `clock` op says: GPS clock sets in this run.
    gps_sets: Arc<AtomicU64>,
    /// The `clock` op's `gps_agrees`.
    gps_agrees: Arc<AtomicBool>,
    /// The `heat_step` in the `status` object, where recorderd has it.
    heat: Arc<AtomicU64>,
    /// The `cameras.rear` section the `status` op reports (none at first).
    rear: Arc<Mutex<Option<Value>>>,
    /// The `sd` section's `state` (no section at first).
    sd: Arc<Mutex<Option<&'static str>>>,
    /// The `recording` section's `state`; empty: the `status` op is not answered.
    recording: Arc<Mutex<&'static str>>,
    /// Called when an `action` arrives, before it is answered.
    at_action: Arc<Mutex<Option<ActionHook>>>,
    _dir: TempDir,
}

fn fake_recorderd() -> FakeRecorderd {
    let dir = TempDir::new();
    let socket = dir.path().join("recorderd.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reqs = requests.clone();
    let gps_sets = Arc::new(AtomicU64::new(0));
    let sets = gps_sets.clone();
    let gps_agrees = Arc::new(AtomicBool::new(false));
    let agrees = gps_agrees.clone();
    let heat = Arc::new(AtomicU64::new(0));
    let heat_step = heat.clone();
    let rear: Arc<Mutex<Option<Value>>> = Arc::default();
    let rear_section = rear.clone();
    let sd: Arc<Mutex<Option<&'static str>>> = Arc::default();
    let sd_state = sd.clone();
    let recording = Arc::new(Mutex::new("recording"));
    let rec_state = recording.clone();
    let at_action: Arc<Mutex<Option<ActionHook>>> = Arc::default();
    let action_hook = at_action.clone();
    std::thread::spawn(move || {
        let values = Arc::new(Mutex::new(
            json!({"clip_length_s": 60, "audio": true, "burnin_logo": true,
                   "gsensor_sensitivity": "mid", "event_pre_s": 30, "anti_flicker": "60"}),
        ));
        for conn in listener.incoming() {
            let Ok(mut c) = conn else { return };
            let reqs = reqs.clone();
            let values = values.clone();
            let sets = sets.clone();
            let rear_section = rear_section.clone();
            let sd_state = sd_state.clone();
            let rec_state = rec_state.clone();
            let action_hook = action_hook.clone();
            let heat_step = heat_step.clone();
            let agrees = agrees.clone();
            std::thread::spawn(move || {
                while let Some((kind, p)) = read_frame(&mut c) {
                    assert_eq!(kind, 0x10);
                    let req: Value = serde_json::from_slice(&p).unwrap();
                    reqs.lock().unwrap().push(req.clone());
                    let reply = match req["op"].as_str().unwrap() {
                        "settings_get" => {
                            json!({"ok": true, "schema": schema(), "values": values.lock().unwrap().clone()})
                        }
                        "settings_patch" => {
                            let mut applied = serde_json::Map::new();
                            for (k, v) in req["values"].as_object().unwrap() {
                                if k == "audio" && !v.is_boolean() {
                                    return write_frame(&mut c, 0x11, json!({"error": {"code": "invalid_value",
                                        "message": "invalid settings", "details": {"errors": [{"id": "audio"}]}}})
                                        .to_string().as_bytes());
                                }
                                values.lock().unwrap()[k] = v.clone();
                                applied.insert(k.clone(), "live".into());
                            }
                            json!({"ok": true, "applied": applied})
                        }
                        "action" => {
                            if let Some(hook) = action_hook.lock().unwrap().as_mut() {
                                hook(req["name"].as_str().unwrap());
                            }
                            json!({"ok": true, "clip_id": "Photo/PH20261220-101010-000001"})
                        }
                        "mark" => json!({"ok": true, "moment_id": 7, "clip_ids_pending": true}),
                        "moments" => {
                            json!({"ok": true, "items": [{"moment_id": 7, "state": "pending"}]})
                        }
                        "not_event" => {
                            json!({"ok": true, "moved": {"Event/EV1": "Normal/NO1"}, "failed": {}})
                        }
                        "delete" => {
                            json!({"ok": false, "error": {"code": "file_in_use", "message": "open", "retry_after_s": 30}})
                        }
                        "time" => json!({"ok": true}),
                        "clock" => json!({"ok": true, "camera_valid": true, "camera_source": "gps",
                                          "camera_utc": "2026-12-20T14:07:19Z",
                                          "gps_agrees": agrees.load(Ordering::SeqCst),
                                          "gps_sets": sets.load(Ordering::SeqCst)}),
                        "status" if rec_state.lock().unwrap().is_empty() => return,
                        "status" => {
                            let mut cameras = json!({"front": {"state": "ok", "resolution": "3840x2160", "fps": 30.0}});
                            if let Some(r) = rear_section.lock().unwrap().clone() {
                                cameras["rear"] = r;
                            }
                            let mut reply = json!({"ok": true,
                                   "status": {"heat_step": heat_step.load(Ordering::SeqCst),
                                           "recording": {"state": *rec_state.lock().unwrap(), "mode": "normal"},
                                           "cameras": cameras,
                                           "power": {"source": "should be ignored"}}});
                            if let Some(state) = *sd_state.lock().unwrap() {
                                reply["status"]["sd"] = json!({"state": state});
                            }
                            reply
                        }
                        "still" => {
                            if req["if_none_match"] == "e1" {
                                json!({"ok": true, "etag": "e1", "captured_at": "2026-12-20T10:00:00Z", "refresh_s": 3, "not_modified": true, "length": 0})
                            } else {
                                write_frame(&mut c, 0x11, json!({"ok": true, "etag": "e1", "captured_at": "2026-12-20T10:00:00Z",
                                    "refresh_s": 5, "not_modified": false, "length": 4}).to_string().as_bytes());
                                write_frame(&mut c, 0x12, b"JPEG");
                                continue;
                            }
                        }
                        _ => json!({"error": {"code": "bad_request", "message": "unknown op"}}),
                    };
                    write_frame(&mut c, 0x11, reply.to_string().as_bytes());
                }
            });
        }
    });
    FakeRecorderd {
        socket,
        requests,
        gps_sets,
        gps_agrees,
        heat,
        rear,
        sd,
        recording,
        at_action,
        _dir: dir,
    }
}

/// Polls until `ok`, at most 10 s.
fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let t0 = std::time::Instant::now();
    while !ok() {
        assert!(t0.elapsed().as_secs() < 10, "timed out: {what}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn ops(f: &FakeRecorderd) -> Vec<String> {
    f.requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r["op"].as_str().unwrap_or("").to_owned())
        .collect()
}

#[test]
fn api_routes_go_to_recorderd() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);

    // Settings: recorderd's schema and values, plus camweb's own id; no cardv watermark.
    let r = ts.signed(&s, "GET", "/api/v1/settings", None, &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json();
    let ids: Vec<&str> = v["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"clip_length_s") && ids.contains(&"web_on_home_wifi"));
    assert!(!ids.contains(&"watermark") && !ids.contains(&"VideoRes"));
    assert_eq!(v["values"]["audio"], true);

    // Patch: typed values to recorderd, camweb's id kept here.
    let body = json!({"values": {"clip_length_s": 120, "web_on_home_wifi": "ON"}}).to_string();
    let r = ts.signed(&s, "PATCH", "/api/v1/settings", Some(body.as_bytes()), &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["applied"]["clip_length_s"], "live");
    assert_eq!(r.json()["applied"]["web_on_home_wifi"], "live");
    let last = f.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last["op"], "settings_patch");
    assert_eq!(last["values"], json!({"clip_length_s": 120}));
    assert!(last["by"].as_str().unwrap().starts_with("camweb:"));
    // recorderd's refusal passes through with its details; camweb's id is not applied.
    let body = json!({"values": {"audio": "yes", "web_on_home_wifi": "OFF"}}).to_string();
    let r = ts.signed(&s, "PATCH", "/api/v1/settings", Some(body.as_bytes()), &[]);
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "invalid_value");
    assert_eq!(r.json()["error"]["details"]["errors"][0]["id"], "audio");
    assert!(ts.state.v1.lock().prefs.web_on_home_wifi);

    // Actions.
    let r = ts.signed(&s, "POST", "/api/v1/actions/photo", Some(b"{}"), &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["clip_id"], "Photo/PH20261220-101010-000001");

    // Moments, Not an event, delete.
    let r = ts.signed(&s, "POST", "/api/v1/moments", Some(br#"{"pre_s":10}"#), &[]);
    assert_eq!(r.status, 202, "{}", r.text());
    assert_eq!(r.json()["moment_id"], 7);
    let r = ts.signed(&s, "GET", "/api/v1/moments", None, &[]);
    assert_eq!(r.json()[0]["moment_id"], 7);
    let r = ts.signed(
        &s,
        "POST",
        "/api/v1/files/not-event",
        Some(br#"{"ids":["Event/EV1"]}"#),
        &[],
    );
    assert_eq!(r.json()["moved"]["Event/EV1"], "Normal/NO1");
    let r = ts.signed(
        &s,
        "POST",
        "/api/v1/files/delete",
        Some(br#"{"ids":["Normal/NO1"]}"#),
        &[],
    );
    assert_eq!(r.status, 409, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "file_in_use");
    assert_eq!(r.header("retry-after"), Some("30"));

    // Stills: the JPEG with recorderd's ETag, then 304 for the same tag.
    let r = ts.signed(&s, "GET", "/api/v1/still/front?size=large", None, &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.body, b"JPEG");
    assert_eq!(r.header("etag"), Some("\"e1\""));
    assert_eq!(r.header("dtt-refresh-s"), Some("5"));
    let r = ts.signed(
        &s,
        "GET",
        "/api/v1/still/front",
        None,
        &[("If-None-Match", "\"e1\"")],
    );
    assert_eq!(r.status, 304);

    let seen = ops(&f);
    for op in [
        "settings_get",
        "settings_patch",
        "action",
        "mark",
        "moments",
        "not_event",
        "delete",
        "still",
    ] {
        assert!(seen.iter().any(|o| o == op), "{op} not sent: {seen:?}");
    }
    // hello lists what recorderd adds.
    let h = common::get(ts.addr, "/api/v1/hello").json();
    let features: Vec<&str> = h["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    for want in ["still", "moments", "not_event"] {
        assert!(features.contains(&want), "{want}");
    }
}

/// A hot camera (powerd's step 2, from recorderd's status): updates are refused. Live view goes
/// on and clients are not told the step, until the owner decides (`HEAT_STEP_TO_CLIENTS`).
#[test]
fn a_hot_camera_refuses_updates_and_keeps_live_view() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let pkg = vec![5u8; 2000];
    let path = format!(
        "/api/v1/update/package/{}?offset=0&size={}",
        dtt_core::encoding::sha256_hex(&pkg),
        pkg.len()
    );
    let put = || ts.signed(&s, "PUT", &path, Some(&pkg[..1000]), &[]);
    let wait_step = |n: u8| {
        f.heat.store(u64::from(n), Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        while ts.state.v1.lock().heat_step != n {
            assert!(t0.elapsed().as_secs() < 10, "step {n} never seen");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    wait_step(1);
    assert_eq!(put().status, 200);
    wait_step(2);
    let r = put();
    assert_eq!(r.status, 503, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "heat");
    let th = p.client.status().expect("status").thermal.expect("thermal");
    assert_eq!(th.step, Some(0), "the mock's own section, untouched");
    let (st, _, _) = {
        let (h, _) = common::signed_headers(&s, "GET", "/api/v1/live/front", b"");
        let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
        common::open(ts.addr, "GET", "/api/v1/live/front", &h, None)
    };
    assert_eq!(st, 200, "live view goes on");
    wait_step(0);
    assert_eq!(put().status, 200);

    // What clients will see once the constant is on: the temperatures stay.
    let mut t = dtt_core::events::ThermalSection {
        soc_c: Some(80.0),
        ..Default::default()
    };
    camweb::v1::recorder::set_heat(&mut t, 2);
    assert_eq!(
        serde_json::to_value(&t).unwrap(),
        json!({"step": 2, "step_name": "hot", "soc_c": 80.0,
               "actions": ["screen_dim", "live_off", "downloads_paused"]})
    );
}

/// A camera whose clock GPS has set and that nobody looks at: the sampler rests, and what
/// clients see is as if it had not. A status, an update and a new events connection read fresh
/// state; a resumed connection gets the clips saved meanwhile; the history has the card's
/// removal; the windows close on time (the 1 s ticker).
#[test]
fn the_sampler_rests_while_nobody_looks_and_clients_do_not_notice() {
    use dtt_core::events::{EventKind, MessageType, ResumeCursor};
    let f = fake_recorderd();
    f.gps_sets.store(1, Ordering::SeqCst);
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let v1 = &ts.state.v1;
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    until("the clock is GPS's", || v1.time_valid(&v1.lock()));
    let rounds = || ops(&f).iter().filter(|o| *o == "status").count();
    // Rounds over 6 s: three when the sampler runs, at most the one under way when it rests.
    let rounds_in_6_s = || {
        let n = rounds();
        std::thread::sleep(std::time::Duration::from_secs(6));
        rounds() - n
    };
    let n = rounds_in_6_s();
    assert!(n <= 1, "{n} rounds with nobody connected");

    // GET /status: the rear camera that came meanwhile.
    *f.rear.lock().unwrap() = Some(json!({"state": "ok"}));
    let rear = |st: dtt_core::events::Status| st.cameras?.rear?.state;
    assert_eq!(
        rear(p.client.status().expect("status")).as_deref(),
        Some("ok")
    );
    // An update to a camera that got hot meanwhile.
    std::thread::sleep(std::time::Duration::from_secs(3));
    f.heat.store(2, Ordering::SeqCst);
    let pkg = [5u8; 100];
    let path = format!(
        "/api/v1/update/package/{}?offset=0&size=100",
        dtt_core::encoding::sha256_hex(&pkg)
    );
    let r = ts.signed(&s, "PUT", &path, Some(&pkg), &[]);
    assert_eq!(r.status, 503, "{}", r.text());
    f.heat.store(0, Ordering::SeqCst);

    // A connected events client: the sampler runs, and its changes are pushed.
    let mut ws = p.client.open_events(None).expect("events");
    let mut cur = ResumeCursor::default();
    cur.on_message(&ws.next_message().expect("snapshot"));
    let n = rounds();
    until("rounds with a client", || rounds() >= n + 3);
    *f.rear.lock().unwrap() = Some(json!({"state": "absent"}));
    loop {
        let m = ws.next_message().expect("message");
        cur.on_message(&m);
        if let Some(Ok(st)) = m.status()
            && rear(st).as_deref() == Some("absent")
        {
            break;
        }
    }
    ws.close();
    drop(ws);
    until("the client is gone", || v1.lock().hub.connections() == 0);
    let n = rounds_in_6_s();
    assert!(n <= 1, "{n} rounds after the client left");

    // Nobody there: the card is taken out and put back, then an event clip is saved while the
    // sampler rests again.
    ts.mock.set_sd_mounted(false);
    until("the removal is in the history", || {
        v1.lock()
            .hub
            .history
            .iter()
            .any(|e| e["reason"] == "card_removed")
    });
    ts.mock.set_sd_mounted(true);
    let sd = || v1.lock().hub.status.sd.clone().and_then(|s| s.state);
    until("the card is back", || sd().as_deref() == Some("ok"));
    std::thread::sleep(std::time::Duration::from_secs(5));
    let ev = ts.dir.path().join("sd/Event/Front");
    std::fs::create_dir_all(&ev).unwrap();
    std::fs::write(ev.join("EV20991217-101642-000999F.mp4"), b"x").unwrap();
    let mut ws = p.client.open_events(Some(&cur)).expect("resume");
    let first = ws.next_message().expect("resumed");
    assert_eq!(first.msg_type, MessageType::Resumed, "{first:?}");
    let clip = "Event/EV20991217-101642-000999";
    let replayed = (0..first.replay.expect("replay"))
        .map(|_| ws.next_message().expect("replayed"))
        .filter_map(|m| m.event().and_then(Result::ok))
        .any(|e| matches!(e.kind, EventKind::ClipSaved { clip_id, .. } if clip_id == clip));
    assert!(replayed, "the clip saved meanwhile is replayed");
    ws.close();
    drop(ws);

    // The windows close with nobody connected.
    camweb::v1::pairing::open_login(v1);
    let shown = || {
        let t = std::fs::read(ts.dir.path().join("display.json")).unwrap();
        serde_json::from_slice::<Value>(&t).unwrap()["web_login"]["state"].clone()
    };
    assert_eq!(shown(), "open");
    v1.lock().login.as_mut().unwrap().expires = std::time::Instant::now();
    until("the window closes", || shown() == "closed");
}

/// A sampling round that hangs (recorderd does not answer) holds a reader up for a second or
/// so, not for the round's own time-outs, and the state before it is served.
#[test]
fn a_hanging_round_does_not_hold_up_a_status() {
    let f = fake_recorderd();
    f.gps_sets.store(1, Ordering::SeqCst);
    *f.rear.lock().unwrap() = Some(json!({"state": "ok"}));
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let v1 = &ts.state.v1;
    let p = ts.pair("phone");
    until("the clock is GPS's", || v1.time_valid(&v1.lock()));
    // Longer than a round's distance: the sampler rests.
    std::thread::sleep(std::time::Duration::from_secs(5));
    let n = ops(&f).len();
    let hold = f.rear.lock().unwrap();
    let t0 = std::time::Instant::now();
    let st = p.client.status().expect("status");
    let took = t0.elapsed();
    assert_eq!(ops(&f).last().map(String::as_str), Some("status"));
    assert_eq!(ops(&f).len(), n + 1, "one round was asked for");
    drop(hold);
    assert!(took.as_secs() < 4, "{took:?}");
    assert_eq!(
        st.cameras.unwrap().rear.unwrap().state.as_deref(),
        Some("ok")
    );
}

/// recorderd sets the clock from GPS (CONTRACTS "Camera clock"): camweb asks it at start and
/// after a clock jump, and then reports the clock as valid, from GPS (API.md §10.3).
#[test]
fn a_gps_clock_set_by_recorderd_makes_the_time_valid() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let hello = || common::get(ts.addr, "/api/v1/hello").json();
    // At start: asked, no GPS set yet.
    let t0 = std::time::Instant::now();
    while !ops(&f).iter().any(|o| o == "clock") {
        assert!(
            t0.elapsed().as_secs() < 10,
            "camweb never asked: {:?}",
            ops(&f)
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(hello()["time_valid"], false);
    // recorderd steps the clock: camweb sees the jump, asks, and takes it.
    f.gps_sets.store(1, Ordering::SeqCst);
    ts.mock.shift_clock(-19_800);
    let t0 = std::time::Instant::now();
    while hello()["time_valid"] != true {
        assert!(
            t0.elapsed().as_secs() < 10,
            "time never valid: {:?}",
            ops(&f)
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let v1 = &ts.state.v1;
    assert_eq!(v1.lock().prefs.time_source.as_deref(), Some("gps"));
    // The same count after another jump (the phone set it meanwhile) is not GPS again.
    v1.lock().prefs.time_source = Some("phone".into());
    ts.mock.shift_clock(600);
    let n = ops(&f).iter().filter(|o| *o == "clock").count();
    let t0 = std::time::Instant::now();
    while ops(&f).iter().filter(|o| *o == "clock").count() == n {
        assert!(t0.elapsed().as_secs() < 10);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(v1.lock().prefs.time_source.as_deref(), Some("phone"));
}

/// The RTC was right: recorderd leaves the clock alone and says that GPS agrees. There is no
/// clock jump then, so camweb keeps asking until the clock has a source; a time the phone set
/// is not taken for GPS.
#[test]
fn a_clock_gps_agrees_with_is_valid() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let v1 = &ts.state.v1;
    let valid = || v1.time_valid(&v1.lock());
    let t0 = std::time::Instant::now();
    while !ops(&f).iter().any(|o| o == "clock") {
        assert!(t0.elapsed().as_secs() < 10, "never asked");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!valid());
    // The first fix comes after that.
    f.gps_agrees.store(true, Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    while !valid() {
        assert!(t0.elapsed().as_secs() < 40, "never asked again");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(v1.lock().prefs.time_source.as_deref(), Some("gps"));
    v1.lock().prefs.time_source = Some("phone".into());
    v1.learn_gps_clock();
    assert_eq!(v1.lock().prefs.time_source.as_deref(), Some("phone"));
}

/// The car test of 20 Dec 2026: 60 Hz anti-flicker in India (the stock `60HZ` carried over).
/// The stock value is no longer carried over, and the phone's country sets the mains until
/// someone chooses a value.
#[test]
fn the_phones_country_sets_the_anti_flicker_until_someone_chooses() {
    let mut nv = BTreeMap::new();
    nv.insert("Camera.Menu.Flicker".to_owned(), "60HZ".to_owned());
    assert!(migration_values(&nv, None).get("anti_flicker").is_none());

    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    // A fresh signer per call: each time set rotates the epoch.
    let s = || ts.signer(&p.kid, p.key);
    let flicker = || {
        let r = ts.signed(&s(), "GET", "/api/v1/settings", None, &[]);
        r.json()["values"]["anti_flicker"].clone()
    };
    let now = || {
        dtt_core::time::format_rfc3339(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64,
        )
    };
    assert_eq!(flicker(), "60");
    p.client
        .set_time_in(&now(), 19_800, "phone", Some("in"))
        .expect("time");
    assert_eq!(flicker(), "50");
    let by: Vec<Value> = f
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|q| q["op"] == "settings_patch")
        .map(|q| q["by"].clone())
        .collect();
    assert_eq!(by, vec![json!("camweb:country")]);
    let st = p.client.status().expect("status");
    assert_eq!(st.device.unwrap().country.as_deref(), Some("IN"));
    // Travel to a 60 Hz country; a split one (Japan) leaves it.
    p.client
        .set_time_in(&now(), -18_000, "phone", Some("US"))
        .expect("time");
    assert_eq!(flicker(), "60");
    p.client
        .set_time_in(&now(), 32_400, "phone", Some("JP"))
        .expect("time");
    assert_eq!(flicker(), "60");
    // Not a country code: refused, nothing changed.
    let r = ts.signed(
        &s(),
        "PUT",
        "/api/v1/time",
        Some(
            json!({"utc": now(), "utc_offset_s": 0, "country": "USA"})
                .to_string()
                .as_bytes(),
        ),
        &[],
    );
    assert_eq!(r.status, 400, "{}", r.text());
    // The same value again is not a choice; another one is, and the country stops setting it.
    let patch = |v: &str| {
        let body = json!({"values": {"anti_flicker": v}}).to_string();
        let r = ts.signed(
            &s(),
            "PATCH",
            "/api/v1/settings",
            Some(body.as_bytes()),
            &[],
        );
        assert_eq!(r.status, 200, "{}", r.text());
    };
    patch("60");
    assert!(!ts.state.v1.lock().prefs.flicker_by_user);
    patch("off");
    assert!(ts.state.v1.lock().prefs.flicker_by_user);
    p.client
        .set_time_in(&now(), 19_800, "phone", Some("IN"))
        .expect("time");
    assert_eq!(flicker(), "off");
}

/// Not an event and a delete are answered when the card has done them. camweb waits longer than
/// recorderd's own 30 s, so the owner gets that answer, and not an error to tap again on while
/// the clips are still being moved. The rest is answered at once or not at all.
#[test]
fn clips_on_a_busy_card_get_their_answer() {
    use camweb::v1::recorder::answer_timeout;
    for op in ["not_event", "delete"] {
        let wait = answer_timeout(op).as_secs();
        assert!(wait > 30, "{op}: {wait} s, recorderd waits 30 s");
        assert!(wait < 40, "{op}: {wait} s, the app waits 40 s");
    }
    assert_eq!(answer_timeout("status").as_secs(), 5);
}

#[test]
fn recorderd_down_is_a_503() {
    let dir = TempDir::new();
    let ts = test_server_opts(Opts {
        recorderd: Some(dir.path().join("absent.sock")),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let r = ts.signed(&s, "GET", "/api/v1/settings", None, &[]);
    assert_eq!(r.status, 503, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "recorder_unavailable");
}

#[test]
fn cardv_settings_carry_over_once() {
    let mut nv = BTreeMap::new();
    for (k, v) in [
        ("VideoClipTime", "3MIN"),
        ("ApkGetMic", "OFF"),
        ("GSensor", "LEVEL4"),
        ("ParkMonitoring", "LOW"),
        ("VideoRes", "1920x1080P60"),
        ("Flicker", "50HZ"),
        ("SpeedStamp", "ON"),
        ("GpsStamp", "OFF"),
        ("SpeedUnit", "mph"),
        ("DateFormat", "2"),
        ("Timelapse", "OFF"),
        ("ApkGetVol", "VOL4"),
    ] {
        nv.insert(format!("Camera.Menu.{k}"), v.to_owned());
    }
    let m = migration_values(&nv, Some(false));
    assert_eq!(
        Value::Object(m.clone()),
        json!({"clip_length_s": 180, "audio": false, "gsensor_sensitivity": "high",
               "gsensor_parking_sensitivity": "low", "front_mode": "1080p60", "anti_flicker": "50",
               "burnin_speed": true, "burnin_gps": false, "burnin_speed_unit": "mph",
               "burnin_date_format": "dmy", "speaker_volume": 40, "burnin_logo": false})
    );
    // Only what the schema has and allows reaches recorderd.
    let kept = filter_to_schema(m, schema().as_array().unwrap());
    assert_eq!(
        Value::Object(kept),
        json!({"clip_length_s": 180, "audio": false, "gsensor_sensitivity": "high",
               "speaker_volume": 40, "burnin_logo": false, "anti_flicker": "50"})
    );

    let f = fake_recorderd();
    let r = Recorder::new(f.socket.clone());
    let data = TempDir::new();
    migrate_once(&r, data.path(), &nv, Some(false));
    migrate_once(&r, data.path(), &nv, Some(false));
    let patches: Vec<Value> = f
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|q| q["op"] == "settings_patch")
        .cloned()
        .collect();
    assert_eq!(patches.len(), 1, "once only");
    assert_eq!(patches[0]["by"], "migration");
    assert_eq!(patches[0]["values"]["clip_length_s"], 180);
    assert!(
        data.path()
            .join(camweb::v1::recorder::MIGRATED_FILE)
            .exists()
    );

    // recorderd not up: no marker, so the next start tries again.
    let none = Recorder::new(data.path().join("absent.sock"));
    let d2 = TempDir::new();
    migrate_once(&none, d2.path(), &nv, None);
    assert!(!d2.path().join(camweb::v1::recorder::MIGRATED_FILE).exists());
}

/// A camera migrated before the speaker volume existed gets that one setting carried over,
/// once, and nothing else again (the owner may have changed the rest since).
#[test]
fn settings_added_later_carry_over_once_on_migrated_cameras() {
    let mut nv = BTreeMap::new();
    for (k, v) in [("ApkGetVol", "OFF"), ("VideoClipTime", "3MIN")] {
        nv.insert(format!("Camera.Menu.{k}"), v.to_owned());
    }
    let f = fake_recorderd();
    let r = Recorder::new(f.socket.clone());
    let data = TempDir::new();
    std::fs::write(
        data.path().join(camweb::v1::recorder::MIGRATED_FILE),
        "11\n",
    )
    .unwrap();
    assert!(!camweb::v1::recorder::migrated(data.path()));
    migrate_once(&r, data.path(), &nv, Some(true));
    migrate_once(&r, data.path(), &nv, Some(true));
    let patches: Vec<Value> = f
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|q| q["op"] == "settings_patch")
        .cloned()
        .collect();
    assert_eq!(patches.len(), 1, "once only");
    assert_eq!(patches[0]["values"], json!({"speaker_volume": 0}));
    assert!(camweb::v1::recorder::migrated(data.path()));
}

#[test]
fn helpers() {
    assert_eq!(static_code("file_in_use"), (409, "file_in_use"));
    assert_eq!(static_code("whatever"), (500, "internal"));
    let sc = schema();
    let spec = |id: &str| {
        sc.as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(typed(&spec("audio"), "ON"), Some(json!(true)));
    assert_eq!(typed(&spec("audio"), "maybe"), None);
    assert_eq!(typed(&spec("clip_length_s"), "120"), Some(json!(120)));
    assert_eq!(typed(&spec("clip_length_s"), "90"), None);
    assert_eq!(
        typed(&spec("gsensor_sensitivity"), "low"),
        Some(json!("low"))
    );
    assert_eq!(typed(&spec("event_pre_s"), "12"), Some(json!(12)));

    let st = owned_sections(json!({
        "recording": {"state": "recording"},
        "cameras": {"front": {"state": "ok"}},
        "power": {"x": 1},
    }));
    assert_eq!(
        st.recording.and_then(|r| r.state).as_deref(),
        Some("recording")
    );
    assert!(st.power.is_none());
}

/// Speed-camera settings stay camweb's when recorderd records (speedcamd reads them from
/// /data/speedcams in both boot types): listed, validated before recorderd is asked, applied
/// here, never sent to recorderd.
#[test]
fn speedcam_settings_stay_with_camweb() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    assert!(ts.state.v1.has("speedcams"));
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let v = ts.signed(&s, "GET", "/api/v1/settings", None, &[]).json();
    assert_eq!(v["values"]["speedcam_alerts"], "ON");
    assert_eq!(v["values"]["speedcam_volume"], "70");
    assert_eq!(v["values"]["speedcam_speak_when_speaker_off"], "OFF");
    // A bad speed-camera value: nothing applied, recorderd not asked.
    let before = f.requests.lock().unwrap().len();
    let body = json!({"values": {"clip_length_s": 120, "speedcam_volume": "75"}}).to_string();
    let r = ts.signed(&s, "PATCH", "/api/v1/settings", Some(body.as_bytes()), &[]);
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(
        r.json()["error"]["details"]["errors"][0]["id"],
        "speedcam_volume"
    );
    assert_eq!(f.requests.lock().unwrap().len(), before);
    // Good: recorderd gets only its own id.
    let body =
        json!({"values": {"clip_length_s": 180, "speedcam_volume": "40", "speedcam_alerts": "OFF",
                          "speedcam_speak_when_speaker_off": "ON"}})
        .to_string();
    let r = ts.signed(&s, "PATCH", "/api/v1/settings", Some(body.as_bytes()), &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["applied"]["speedcam_volume"], "live");
    let last = f.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last["values"], json!({"clip_length_s": 180}));
    let st = ts.state.v1.speedcams.settings();
    assert_eq!(
        (st.volume, st.alerts, st.speak_when_speaker_off),
        (40, false, true)
    );
}

/// Factory reset with recorderd: recorderd's settings go back to their defaults (its
/// `reset_settings` action), not cardv's store.
#[test]
fn factory_reset_resets_recorderds_settings() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let body = json!({"confirm": "factory_reset"}).to_string();
    let r = ts.signed(
        &s,
        "POST",
        "/api/v1/actions/factory_reset",
        Some(body.as_bytes()),
        &[],
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let reqs = f.requests.lock().unwrap();
    let a = reqs
        .iter()
        .rfind(|q| q["op"] == "action")
        .expect("an action");
    assert_eq!(a["name"], "reset_settings");
    assert!(
        ts.state.v1.lock().clients.is_empty(),
        "camweb's data went too"
    );
}

/// The diagnostics bundle's `recorderd.json` is recorderd's status with the pipeline's
/// instruments (the frame ledger by reason, per-thread CPU, the preflight): camweb asks for
/// them with `detail`, once per bundle, and never in the status poll, which recorderd answers
/// every 2 s.
#[test]
fn the_bundle_asks_recorderd_for_the_instruments_and_the_poll_does_not() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let polled = |f: &FakeRecorderd| -> (usize, usize) {
        let reqs = f.requests.lock().unwrap();
        let status = reqs.iter().filter(|q| q["op"] == "status");
        let detailed = status.clone().filter(|q| q["detail"] == true).count();
        (status.count(), detailed)
    };
    // The poll has asked at least once (it starts with the server).
    let t0 = std::time::Instant::now();
    while polled(&f).0 == 0 {
        assert!(t0.elapsed() < std::time::Duration::from_secs(10), "no poll");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(polled(&f).1, 0, "the poll asks for no detail");
    let zip = p.client.diagnostics(Some(0)).expect("diagnostics");
    let files = dtt_core::bundle::read(&zip, 8 << 20, 32 << 20).expect("a bundle");
    let rec = files
        .iter()
        .find(|e| e.name == "recorderd.json")
        .expect("recorderd.json");
    let rec: Value = serde_json::from_slice(&rec.data).expect("JSON");
    assert_eq!(rec["recording"]["state"], "recording", "{rec}");
    let (all, detailed) = polled(&f);
    assert_eq!(detailed, 1, "one detailed status for the bundle");
    assert!(all > detailed, "and the plain ones of the poll");
}

/// CAMERA-ISSUES R19: recorderd reports an unplugged rear camera as `absent`; camweb's
/// `cameras` section says so (the app's "Rear not connected"), live view of the rear is refused
/// with 503 `camera_unavailable`, and a camera plugged in again is `ok` at the next sample.
#[test]
fn an_unplugged_rear_camera_shows_in_the_cameras_section() {
    let f = fake_recorderd();
    *f.rear.lock().unwrap() = Some(json!({"state": "ok", "resolution": "1920x1080", "fps": 25.0}));
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let rear = || {
        ts.signed(&s, "GET", "/api/v1/status", None, &[]).json()["cameras"]["rear"]["state"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    let wait_for = |want: &str| {
        let t0 = std::time::Instant::now();
        while rear() != want {
            assert!(t0.elapsed().as_secs() < 10, "rear never {want}: {}", rear());
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    wait_for("ok");
    *f.rear.lock().unwrap() = Some(json!({"state": "absent"}));
    wait_for("absent");
    let r = ts.signed(&s, "GET", "/api/v1/live/rear", None, &[]);
    assert_eq!(r.status, 503, "{}", r.text());
    assert_eq!(r.json()["error"]["code"], "camera_unavailable");
    *f.rear.lock().unwrap() = Some(json!({"state": "ok"}));
    wait_for("ok");
}

/// The background reading of clip lengths goes by the card's state as recorderd reports it: not
/// while its writes are slow, nor while the card is formatted from the camera's own screen.
#[test]
fn clip_lengths_wait_for_the_card_recorderd_reports() {
    let f = fake_recorderd();
    *f.sd.lock().unwrap() = Some("slow");
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let lengths = ts.state.v1.lengths.clone();
    let wait_for = |reading: bool, state: &str| {
        let t0 = std::time::Instant::now();
        while lengths.reading() != reading {
            assert!(t0.elapsed().as_secs() < 10, "{state}: {}", !reading);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    for (state, reading) in [
        ("slow", false),
        ("ok", true),
        ("formatting", false),
        ("full", true),
        ("slow", false),
    ] {
        *f.sd.lock().unwrap() = Some(state);
        wait_for(reading, state);
    }
    // recorderd gone (or too busy to answer): camweb sees a mounted card, which says nothing
    // about how the card does.
    std::fs::remove_file(&f.socket).unwrap();
    let mut sm = camweb::v1::events::Sampler::default();
    let (st, _) = camweb::v1::events::sample(&ts.state.v1, &mut sm);
    assert_eq!(st.sd.unwrap().state.as_deref(), Some("ok"));
    assert!(!lengths.reading());
}

/// Nobody looks at the status, so the sampler rests; but clips wait for a slow card, and that it
/// has recovered is only in the status.
#[test]
fn the_sampler_runs_while_clip_lengths_wait() {
    let f = fake_recorderd();
    f.gps_sets.store(1, Ordering::SeqCst);
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let v1 = &ts.state.v1;
    let p = ts.pair("phone");
    until("the clock is GPS's", || v1.time_valid(&v1.lock()));
    std::thread::sleep(std::time::Duration::from_secs(5));
    *f.sd.lock().unwrap() = Some("slow");
    p.client.status().expect("status");
    until("the card is slow", || !v1.lengths.reading());
    v1.lengths
        .want(vec![ts.dir.path().join("NO20261217-101500-000001F.mp4")]);
    *f.sd.lock().unwrap() = Some("ok");
    until("the lengths know", || v1.lengths.reading());
    until("the thread is done", || !v1.lengths.busy());
}

/// Which clips may still grow goes by what recorderd says of its recording, not by the stock
/// recorder's status file: a growing one has no ETag, in the listing, the index and the download.
#[test]
fn a_clip_recorderd_still_writes_has_no_etag() {
    if !common::need_ffmpeg() {
        return;
    }
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    // As on the camera: nothing but recorderd says that it records.
    ts.mock.fifo("rec 0").unwrap();
    let p = ts.pair("phone");
    let path = "Normal/Front/NO20261217-101500-000101F.mp4";
    let growing = |age: u64| {
        std::fs::File::options()
            .write(true)
            .open(ts.dir.path().join("sd").join(path))
            .and_then(|f| {
                f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age))
            })
            .unwrap();
        let etag = p
            .client
            .download(path, None, None, &mut Vec::new())
            .unwrap()
            .etag;
        let page = p.client.files(&Default::default()).unwrap();
        let mut files = page.items.into_iter().flat_map(|c| c.files);
        let listed = files.find(|f| f.path == path).unwrap().growing == Some(true);
        assert_eq!(listed, etag.is_none(), "{age} s");
        listed
    };
    let mut sm = camweb::v1::events::Sampler::default();
    let mut said = |state: &'static str| {
        *f.recording.lock().unwrap() = state;
        camweb::v1::events::sample(&ts.state.v1, &mut sm);
    };
    said("recording");
    assert!(growing(1) && growing(60));
    assert!(!growing(120));
    // Stopped: closed, but for one that it may have begun since it was asked.
    said("stopped");
    assert!(growing(1));
    assert!(!growing(20));
    // It does not answer: it may well record.
    said("");
    assert!(growing(60));
    assert!(!growing(120));
}

/// recorderd's `slow` is about its last writes and stays when it stops recording. Then the card
/// is free, and copying the clips off it is what the user stopped for.
#[test]
fn a_card_that_was_slow_is_free_once_the_recording_has_stopped() {
    let f = fake_recorderd();
    *f.sd.lock().unwrap() = Some("slow");
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let mut sm = camweb::v1::events::Sampler::default();
    for (state, slow) in [("recording", true), ("stopped", false), ("recording", true)] {
        *f.recording.lock().unwrap() = state;
        let (st, _) = camweb::v1::events::sample(&ts.state.v1, &mut sm);
        assert_eq!(st.sd.unwrap().state.as_deref(), Some("slow"));
        assert_eq!(ts.state.v1.lengths.reading(), !slow, "{state}");
        assert!(ts.state.v1.lengths.usable());
    }
}

/// recorderd unmounts the card for a format: camweb has stopped reading clips before recorderd
/// hears of it, and does not start again while recorderd's answer is all there is to go by.
#[test]
fn a_format_finds_no_clip_open() {
    let f = fake_recorderd();
    let ts = test_server_opts(Opts {
        recorderd: Some(f.socket.clone()),
        ..Opts::default()
    });
    let p = ts.pair("phone");
    let s = ts.signer(&p.kid, p.key);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (lengths, log) = (ts.state.v1.lengths.clone(), seen.clone());
    *f.at_action.lock().unwrap() = Some(Box::new(move |name| {
        log.lock()
            .unwrap()
            .push((name.to_owned(), lengths.reading()));
    }));
    let act = |name: &str, body: &[u8]| {
        let path = format!("/api/v1/actions/{name}");
        ts.signed(&s, "POST", &path, Some(body), &[]).status
    };
    assert_eq!(act("photo", b"{}"), 200);
    // Not confirmed: nothing happens.
    assert_eq!(act("format_sd", b"{}"), 409);
    assert!(ts.state.v1.lengths.reading());
    assert_eq!(act("format_sd", br#"{"confirm":"format_sd"}"#), 200);
    assert_eq!(
        *seen.lock().unwrap(),
        [("photo".to_owned(), true), ("format_sd".to_owned(), false)]
    );
    assert!(!ts.state.v1.lengths.reading());
}
