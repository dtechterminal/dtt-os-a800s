//! Maps and the route (API.md §20): `/api/v1/nav/*` through dtt-core's client, against camweb
//! in mock mode with the stock recorder's features. The pack is dtt-nav's test town.

mod common;

use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use common::{Opts, TestServer, request, test_server_opts};
use dtt_core::client::{ApiClient, CameraAction, ClientError, NavStatus};
use dtt_nav::reader::Pack;
use dtt_nav::{fixture, matcher, route, session};

fn server(o: Opts) -> TestServer {
    test_server_opts(Opts { phase1: true, ..o })
}

fn code(e: ClientError) -> (u16, String) {
    match e {
        ClientError::Api { status, code, .. } => (status, code),
        e => panic!("{e:?}"),
    }
}

fn id_of(pack: &[u8]) -> String {
    Pack::open(pack.to_vec(), 16)
        .expect("opens")
        .header
        .id_hex()
}

/// Another town: one road fewer, so another id.
fn other_pack() -> Vec<u8> {
    let mut t = fixture::town();
    t.roads.pop();
    t.name = "Other town".into();
    dtt_nav::build::write(&t).0
}

/// A route across the town, as the phone makes it.
fn town_route(pack: &[u8]) -> (Vec<u8>, route::Route) {
    let mut p = Pack::open(pack.to_vec(), 64).expect("opens");
    let mut on = |pt| -> Vec<route::OnEdge> {
        matcher::snap(&mut p, pt)
            .expect("readable")
            .iter()
            .map(|h| h.on())
            .collect()
    };
    let (a, b) = (on(fixture::at(50.0, 200.0)), on(fixture::at(2000.0, 608.0)));
    let (r, _) = route::route(&mut p, &a, &b, &route::Opts::default()).expect("a way");
    (session::encode(&p.header.id, &r), r)
}

/// Switches route guidance, as the app's settings page does.
fn guidance(c: &ApiClient, on: &str) {
    let mut v = serde_json::Map::new();
    v.insert("route_guidance".into(), on.into());
    let applied = c.patch_settings(&v).expect("switched");
    assert_eq!(applied["route_guidance"], "live");
}

fn maps(ts: &TestServer) -> PathBuf {
    ts.state.v1.dev.sd_root().join(".dtt-maps")
}

fn send(c: &ApiClient, dir: &Path, pack: &[u8]) -> dtt_core::client::NavUploadOutcome {
    let f = dir.join("to-send.dttmap");
    std::fs::write(&f, pack).expect("write");
    c.nav_upload_pack_file(&f, &mut |_| true).expect("upload")
}

/// Waits until the camera has finished with an upload.
fn settled(c: &ApiClient) -> NavStatus {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let st = c.nav_status().expect("status");
        if st.upload.as_ref().is_none_or(|u| u.state != "verifying") {
            return st;
        }
        assert!(Instant::now() < until, "still verifying");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_map_arrives_in_chunks_and_is_checked() {
    a_map_arrives(Opts::default());
}

/// The same through `camweb mapstore`, which writes the card on the camera.
#[test]
fn a_map_arrives_through_the_card_writer() {
    let dir = common::TempDir::new();
    let sd = dir.path().join("sd");
    std::fs::create_dir_all(&sd).unwrap();
    let socket = dir.path().join("mapstore.sock");
    let stop = Arc::new(AtomicBool::new(false));
    let (sd2, socket2, stop2) = (sd.clone(), socket.clone(), stop.clone());
    let h = std::thread::spawn(move || camweb::mapstore::serve(&sd2, &socket2, None, &stop2));
    while !socket.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
    a_map_arrives(Opts {
        sd: Some(sd),
        nav_store: Some(socket.clone()),
        ..Opts::default()
    });
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap().unwrap();
    assert!(!socket.exists());
}

/// What the writer refuses, whoever asks.
#[test]
fn the_card_writer_stays_in_its_folder() {
    use camweb::mapstore::{commit, name_ok, open_part, remove};
    let dir = common::TempDir::new();
    let maps = dir.path().join("sd").join(".dtt-maps");
    std::fs::write(dir.path().join("clip.mp4"), b"x").unwrap();
    open_part(&maps, 0).unwrap();
    for bad in [
        "../clip.mp4",
        "..",
        ".",
        "",
        "a/b",
        ".hidden",
        "a b",
        &"a".repeat(65),
    ] {
        assert!(!name_ok(bad), "{bad}");
        assert!(remove(&maps, bad).is_err(), "{bad}");
    }
    for bad in ["../../clip", "00112233445566778899aabbccddeeFF", "0011", ""] {
        assert!(commit(&maps, bad).is_err(), "{bad}");
    }
    assert!(dir.path().join("clip.mp4").exists() && maps.join("upload.part").exists());
    assert!(open_part(&maps, (2 << 30) + 1).is_err());
    commit(&maps, "00112233445566778899aabbccddeeff").unwrap();
    remove(&maps, "00112233445566778899aabbccddeeff.dttmap").unwrap();
    remove(&maps, "not-there.dttmap").unwrap();
    assert_eq!(std::fs::read_dir(&maps).unwrap().count(), 0);
}

fn a_map_arrives(o: Opts) {
    let ts = server(o);
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    let none = c.nav_status().expect("status");
    assert!(none.packs.is_empty() && none.card && none.upload.is_none());
    assert_eq!((none.max_bytes, none.used_bytes), (192 << 20, 0));
    assert_eq!(
        (none.moving, &none.route, &none.guidance),
        (None, &None, &None)
    );

    let pack = fixture::town_pack();
    let id = id_of(&pack);
    let (a, b) = pack.split_at(5000);

    // Refused before anything is written.
    for (id, offset, size, want) in [
        ("zz", 0, Some(pack.len() as u64), (400, "invalid_value")),
        (
            &id[..31],
            0,
            Some(pack.len() as u64),
            (400, "invalid_value"),
        ),
        (id.as_str(), 0, None, (400, "invalid_value")),
        (id.as_str(), 0, Some(100), (400, "invalid_value")),
        (id.as_str(), 0, Some(193 << 20), (413, "maps_full")),
        (id.as_str(), 5000, None, (409, "upload_offset_mismatch")),
    ] {
        let e = c
            .nav_upload_chunk(id, offset, size, a)
            .expect_err("refused");
        assert_eq!(
            code(e),
            (want.0, want.1.to_string()),
            "{id} {offset} {size:?}"
        );
    }
    assert!(!maps(&ts).join("upload.part").exists());

    // Two chunks; a chunk at the wrong place or past the end changes nothing.
    assert_eq!(
        c.nav_upload_chunk(&id, 0, Some(pack.len() as u64), a)
            .unwrap(),
        5000
    );
    let part = c.nav_status().expect("status").upload.expect("an upload");
    assert_eq!(
        (part.received_bytes, part.state.as_str()),
        (5000, "receiving")
    );
    for (offset, chunk, want) in [
        (4000, b, (409, "upload_offset_mismatch")),
        (5000, &[b, &[0]].concat()[..], (413, "too_large")),
    ] {
        let e = c
            .nav_upload_chunk(&id, offset, None, chunk)
            .expect_err("refused");
        assert_eq!(code(e), (want.0, want.1.to_string()));
    }
    assert_eq!(
        std::fs::metadata(maps(&ts).join("upload.part"))
            .unwrap()
            .len(),
        5000
    );
    assert_eq!(
        c.nav_upload_chunk(&id, 5000, None, b).unwrap(),
        pack.len() as u64
    );
    let st = settled(c);
    assert!(st.upload.is_none(), "{:?}", st.upload);
    let [p] = &st.packs[..] else {
        panic!("{:?}", st.packs)
    };
    assert_eq!((p.id.as_str(), p.bytes), (id.as_str(), pack.len() as u64));
    assert!(p.credit.contains("OpenStreetMap"), "{}", p.credit);
    // The town is in Iceland's highlands.
    assert!(
        (p.bbox[0] - -18.5).abs() < 0.1 && (p.bbox[1] - 64.8).abs() < 0.1,
        "{:?}",
        p.bbox
    );
    assert_eq!(st.used_bytes, pack.len() as u64);
    let file = maps(&ts).join(format!("{id}.dttmap"));
    assert_eq!(std::fs::read(&file).unwrap(), pack);
    assert!(!maps(&ts).join("upload.part").exists());

    // Damaged behind a right signature, and sent under another pack's id: read back, dropped.
    let mut damaged = other_pack();
    let edges = Pack::open(damaged.clone(), 16)
        .unwrap()
        .header
        .section(dtt_nav::format::sec::EDGES)
        .unwrap();
    damaged[edges.off as usize + 30] ^= 1;
    let out = send(c, ts.dir.path(), &damaged);
    assert_eq!(
        (out.installed, out.error.as_deref()),
        (false, Some("bad_pack"))
    );
    let other = other_pack();
    let wrong = "00112233445566778899aabbccddeeff";
    c.nav_upload_chunk(wrong, 0, Some(other.len() as u64), &other)
        .unwrap();
    let failed = settled(c).upload.expect("the failed upload");
    assert_eq!(
        (failed.state.as_str(), failed.error.as_deref()),
        ("failed", Some("wrong_id"))
    );
    assert!(!maps(&ts).join("upload.part").exists());
    assert_eq!(std::fs::read(&file).unwrap(), pack, "the good pack stays");

    // The same pack again replaces itself; a second one comes next to it.
    assert!(send(c, ts.dir.path(), &pack).installed);
    let out = send(c, ts.dir.path(), &other);
    assert!(out.installed && out.error.is_none(), "{out:?}");
    let both = c.nav_status().expect("status");
    assert_eq!(both.packs.len(), 2);
    assert_eq!(both.used_bytes, (pack.len() + other.len()) as u64);
    assert_eq!(
        both.packs.iter().find(|p| p.id != id).unwrap().name,
        "Other town"
    );

    // Removing: the pack, and only once.
    let left = c.nav_remove_pack(&id).expect("remove");
    assert_eq!(left.packs.len(), 1);
    assert!(!file.exists());
    assert_eq!(
        code(c.nav_remove_pack(&id).expect_err("gone")),
        (404, "not_found".into())
    );
}

#[test]
fn no_more_than_the_card_may_hold() {
    let pack = fixture::town_pack();
    let other = other_pack();
    let ts = server(Opts {
        nav_max_bytes: Some(pack.len() as u64 + 1000),
        ..Opts::default()
    });
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    assert!(send(c, ts.dir.path(), &pack).installed);
    let f = ts.dir.path().join("other.dttmap");
    std::fs::write(&f, &other).unwrap();
    let e = c.nav_upload_pack_file(&f, &mut |_| true).expect_err("full");
    assert_eq!(code(e), (413, "maps_full".into()));
    // Files put there by hand count too, and a pack that is there may be sent again.
    assert!(send(c, ts.dir.path(), &pack).installed);
    std::fs::write(maps(&ts).join("notes.txt"), vec![0u8; 2000]).unwrap();
    let st = c.nav_status().expect("status");
    assert_eq!((st.packs.len(), st.other_bytes), (1, 2000));
    std::fs::write(&f, &pack).unwrap();
    let e = c.nav_upload_pack_file(&f, &mut |_| true).expect_err("full");
    assert_eq!(code(e), (413, "maps_full".into()));
    // Not a pack at all: never sent.
    std::fs::write(&f, b"DTTMAP01 but nothing else").unwrap();
    assert!(matches!(
        c.nav_upload_pack_file(&f, &mut |_| true),
        Err(ClientError::InvalidInput(_))
    ));
}

/// A GPS mux that reports one speed, in knots, to every subscriber.
fn mux(sock: &Path, knots: Arc<AtomicU32>, stop: Arc<AtomicBool>) {
    let l = UnixListener::bind(sock).expect("bind");
    l.set_nonblocking(true).expect("nonblocking");
    std::thread::spawn(move || {
        let mut clients = Vec::new();
        let mut s = 0u32;
        while !stop.load(Ordering::Relaxed) {
            while let Ok((c, _)) = l.accept() {
                clients.push(c);
            }
            s += 1;
            let t = format!("12{:02}{:02}.00", s / 60 % 60, s % 60);
            let k = knots.load(Ordering::Relaxed);
            let lines = [
                format!("GNRMC,{t},A,6448.0000,N,01830.0000,W,{k}.0,90.0,010125,,,A"),
                format!("GNGGA,{t},6448.0000,N,01830.0000,W,1,09,0.9,600.0,M,0.0,M,,"),
            ];
            clients.retain_mut(|c| {
                lines
                    .iter()
                    .all(|l| c.write_all(perf::nmea::sentence(l).as_bytes()).is_ok())
            });
            std::thread::sleep(Duration::from_millis(50));
        }
    });
}

#[test]
fn the_card_is_not_written_while_the_car_moves() {
    let dir = common::TempDir::new();
    let sock = dir.path().join("gps.sock");
    let (knots, stop) = (
        Arc::new(AtomicU32::new(20)),
        Arc::new(AtomicBool::new(false)),
    );
    mux(&sock, knots.clone(), stop.clone());
    let ts = server(Opts {
        nav_gps: Some(sock),
        ..Opts::default()
    });
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    let pack = fixture::town_pack();
    let id = id_of(&pack);
    // Put there by hand, so there is something to remove and to route on.
    std::fs::create_dir_all(maps(&ts)).unwrap();
    std::fs::write(maps(&ts).join("town.dttmap"), &pack).unwrap();

    let st = c.nav_status().expect("status");
    assert_eq!(st.moving, Some(true));
    let at = st.position.expect("a position");
    assert!(
        (at.lat - 64.8).abs() < 1e-6 && (at.lon - -18.5).abs() < 1e-6,
        "{at:?}"
    );
    assert!(
        (at.speed_mps - 10.3).abs() < 0.01 && at.course_deg == Some(90.0),
        "{at:?}"
    );
    let f = ts.dir.path().join("other.dttmap");
    std::fs::write(&f, other_pack()).unwrap();
    let e = c
        .nav_upload_pack_file(&f, &mut |_| true)
        .expect_err("moving");
    assert_eq!(code(e), (409, "moving".into()));
    assert_eq!(
        code(c.nav_remove_pack(&id).expect_err("moving")),
        (409, "moving".into())
    );
    assert!(!maps(&ts).join("upload.part").exists());
    assert!(maps(&ts).join("town.dttmap").exists());
    // A route is not a card write.
    guidance(c, "ON");
    let (bytes, _) = town_route(&pack);
    assert_eq!(
        c.nav_set_route(&bytes)
            .expect("route")
            .route
            .expect("held")
            .pack,
        id
    );

    // Standing: both work.
    knots.store(0, Ordering::Relaxed);
    let until = Instant::now() + Duration::from_secs(20);
    while c.nav_status().expect("status").moving != Some(false) {
        assert!(Instant::now() < until, "still moving");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        c.nav_upload_pack_file(&f, &mut |_| true)
            .expect("upload")
            .installed
    );
    assert_eq!(c.nav_remove_pack(&id).expect("remove").packs.len(), 1);
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn a_route_is_checked_against_its_map() {
    let ts = server(Opts::default());
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    let pack = fixture::town_pack();
    let id = id_of(&pack);
    let (bytes, r) = town_route(&pack);
    let file = ts.dir.path().join("data").join("nav").join("route.bin");

    guidance(c, "ON");
    assert_eq!(
        code(c.nav_set_route(&bytes).expect_err("no map")),
        (409, "pack_missing".into())
    );
    assert!(send(c, ts.dir.path(), &pack).installed);
    let held = c.nav_set_route(&bytes).expect("route").route.expect("held");
    assert_eq!(
        (held.pack.as_str(), held.edges as usize, held.ms),
        (id.as_str(), r.edges.len(), r.ms)
    );
    assert_eq!(std::fs::read(&file).unwrap(), bytes);

    // The follower's section is passed on while it is fresh, checked field by field.
    let section = file.with_file_name("guidance.json");
    assert_eq!(c.nav_status().expect("status").guidance, None);
    std::fs::write(
        &section,
        r#"{"state":"on","route":3,"turn":"left","exit":0,"dist_m":300,"road":"A\u0007 Street","left_m":1840,"left_s":262,"more":"x"}"#,
    )
    .unwrap();
    let g = c.nav_status().expect("status").guidance.expect("guiding");
    assert_eq!(
        (
            g.state.as_str(),
            g.turn.as_deref(),
            g.dist_m,
            g.road.as_str()
        ),
        ("on", Some("left"), 300.0, "A Street")
    );
    assert_eq!((g.left_m, g.left_s, g.route), (1840.0, 262.0, 3));
    std::fs::write(
        &section,
        r#"{"state":"lost","route":0,"left_m":0,"left_s":0}"#,
    )
    .unwrap();
    let g = c.nav_status().expect("status").guidance.expect("ended");
    assert_eq!((g.state.as_str(), g.turn), ("lost", None));
    for bad in [r#"{"state":"flying"}"#, "not json", ""] {
        std::fs::write(&section, bad).unwrap();
        assert_eq!(c.nav_status().expect("status").guidance, None, "{bad}");
    }
    // A file the follower left behind long ago says nothing.
    std::fs::write(
        &section,
        r#"{"state":"on","route":3,"left_m":5,"left_s":1}"#,
    )
    .unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&section)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(c.nav_status().expect("status").guidance, None);
    std::fs::remove_file(&section).unwrap();

    // Refused ones leave the route that is there.
    let pid: [u8; 16] = Pack::open(pack.clone(), 16).unwrap().header.id;
    let mut damaged = bytes.clone();
    damaged[50] ^= 1;
    let mut backwards = r.clone();
    backwards.edges.reverse();
    let mut nowhere = r.clone();
    nowhere.edges[1] = u32::MAX;
    let mut jumps = r.clone();
    jumps.edges.remove(1);
    for (bad, want) in [
        (damaged, (400, "bad_route")),
        (bytes[..40].to_vec(), (400, "bad_route")),
        (Vec::new(), (400, "bad_route")),
        (session::encode(&pid, &backwards), (400, "bad_route")),
        (session::encode(&pid, &nowhere), (400, "bad_route")),
        (session::encode(&pid, &jumps), (400, "bad_route")),
        (session::encode(&[7; 16], &r), (409, "pack_missing")),
        (vec![0; 44 + 4 * 50_000 + 1], (413, "too_large")),
    ] {
        let n = bad.len();
        let e = c.nav_set_route(&bad).expect_err("refused");
        assert_eq!(code(e), (want.0, want.1.to_string()), "{n} bytes");
    }
    assert_eq!(std::fs::read(&file).unwrap(), bytes);

    // Ended by the phone; ended with its map; ended by a factory reset.
    assert_eq!(c.nav_clear_route().expect("clear").route, None);
    assert!(!file.exists());
    assert_eq!(c.nav_clear_route().expect("clear twice").route, None);
    c.nav_set_route(&bytes).expect("route");
    assert_eq!(c.nav_remove_pack(&id).expect("remove").route, None);
    assert!(!file.exists());
    assert!(send(c, ts.dir.path(), &pack).installed);
    c.nav_set_route(&bytes).expect("route");
    c.action(CameraAction::FactoryReset, true)
        .expect("factory reset");
    assert!(!file.exists());
    let again = ts.pair("Pixel again");
    let st = again.client.nav_status().expect("status");
    assert_eq!(
        (st.route, st.packs.len()),
        (None, 1),
        "the maps stay on the card"
    );
}

#[test]
fn only_paired_devices() {
    let ts = server(Opts::default());
    let csrf = [("X-Camweb", "1")];
    let pack_path = "/api/v1/nav/packs/00112233445566778899aabbccddeeff?offset=0&size=5000";
    for (method, path, body) in [
        ("GET", "/api/v1/nav", None),
        ("PUT", pack_path, Some(b"DTTMAP01".to_vec())),
        (
            "DELETE",
            "/api/v1/nav/packs/00112233445566778899aabbccddeeff",
            None,
        ),
        ("PUT", "/api/v1/nav/route", Some(b"DTTRTE01".to_vec())),
        ("DELETE", "/api/v1/nav/route", None),
    ] {
        let r = request(ts.addr, method, path, &csrf, body.as_deref());
        assert_eq!(r.status, 401, "{method} {path}");
    }
    assert!(!maps(&ts).exists());
}

/// Off by default, whatever the phone sends; off again ends the drive; a factory reset is off.
#[test]
fn guidance_is_a_switch_that_starts_off() {
    let ts = server(Opts::default());
    let phone = ts.pair("Pixel");
    let c = &phone.client;
    let pack = fixture::town_pack();
    let (bytes, _) = town_route(&pack);
    let file = ts.dir.path().join("data").join("nav").join("route.bin");
    let prefs = || std::fs::read_to_string(ts.dir.path().join("data").join("camweb.json"));

    let s = c.settings().expect("settings");
    assert_eq!(s.values["route_guidance"], "OFF");
    // Maps are not under the switch: the map screen works without guidance.
    assert!(send(c, ts.dir.path(), &pack).installed);
    assert!(!c.nav_status().expect("status").guidance_on);
    assert_eq!(
        code(c.nav_set_route(&bytes).expect_err("off")),
        (409, "guidance_off".into())
    );
    assert!(!file.exists());

    let mut v = serde_json::Map::new();
    v.insert("route_guidance".into(), "maybe".into());
    assert_eq!(
        code(c.patch_settings(&v).expect_err("no such value")).0,
        400
    );

    guidance(c, "ON");
    assert!(c.nav_status().expect("status").guidance_on);
    assert!(prefs().unwrap().contains("\"route_guidance\": true"));
    assert!(c.nav_set_route(&bytes).expect("route").route.is_some());
    assert!(file.exists());

    guidance(c, "OFF");
    assert!(!file.exists());
    let st = c.nav_status().expect("status");
    assert_eq!((st.route, st.packs.len()), (None, 1));

    guidance(c, "ON");
    c.nav_set_route(&bytes).expect("route");
    camweb::v1::control::factory_reset(&ts.state.v1, "");
    assert!(!file.exists());
    assert!(!camweb::v1::nav::guidance_on(&ts.state.v1));
}
