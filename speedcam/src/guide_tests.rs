//! Simulated drives through the whole of speedcamd but its sockets: the route file, the
//! follower's thread on a pack file, the alert engine, the voice packs and the player (into a
//! file standing in for cardv's FIFO). Time is the fixes': half a second each.

use super::*;
use dtt_nav::fixture::{self, at};
use dtt_nav::follow::next_step;
use dtt_nav::geo::{self, Pt};
use dtt_nav::guide::{Plan, Turn};
use dtt_nav::matcher;
use dtt_nav::reader::Pack;
use dtt_nav::route::{self, OnEdge};
use dtt_nav::session;
use dtt_navd::client::Navd;

const LANGS: [&str; 8] = ["en", "es", "fa", "hi", "pl", "pt", "ru", "tr"];

fn voice_pack(lang: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../voice/packs/speedcam-{lang}.dttvoice"))
}

fn point(plan: &Plan, d: f64) -> (Pt, f64) {
    let i = plan
        .cum
        .partition_point(|c| *c <= d)
        .clamp(1, plan.line.len() - 1);
    let (a, b) = (plan.line[i - 1], plan.line[i]);
    let t = ((d - plan.cum[i - 1]) / (plan.cum[i] - plan.cum[i - 1])).clamp(0.0, 1.0);
    (geo::lerp(a, b, t), geo::bearing_deg(a, b))
}

fn ahead(p: Pt, course: f64, m: f64) -> Pt {
    let (s, c) = course.to_radians().sin_cos();
    Pt {
        x: p.x + (s * m / (geo::M_PER_UDEG * geo::cos_lat(p.y))).round() as i32,
        y: p.y + (c * m / geo::M_PER_UDEG).round() as i32,
    }
}

/// The car, the camera's files and the service's state.
struct Car {
    st: State,
    t: f64,
    dir: PathBuf,
    paths: guide::Paths,
    pack: Pack<Vec<u8>>,
    /// How many of `st.said` were looked at.
    seen: usize,
}

struct Setup<'a> {
    name: &'a str,
    lang: Option<&'a str>,
    /// A camera at this point of the route's line (metres from its start), facing the car.
    camera_at_m: Option<f64>,
    route: bool,
    cache_pages: usize,
}

impl Default for Setup<'_> {
    fn default() -> Self {
        Setup {
            name: "drive",
            lang: Some("en"),
            camera_at_m: None,
            route: true,
            cache_pages: dtt_navd::draw::PAGE_CACHE,
        }
    }
}

/// From the town's west edge to its east side: the route the phone would send.
fn town_route(pack: &mut Pack<Vec<u8>>) -> route::Route {
    let o = route::Opts::default();
    let start = matcher::locate(pack, at(50.0, 200.0), Some(90.0), None)
        .unwrap()
        .unwrap()
        .on();
    let goal: Vec<OnEdge> = matcher::snap(pack, at(2000.0, 608.0))
        .unwrap()
        .iter()
        .map(|h| h.on())
        .collect();
    route::route(pack, &[start], &goal, &o).unwrap().0
}

impl Car {
    fn new(s: Setup) -> Car {
        let dir =
            std::env::temp_dir().join(format!("speedcamd-nav-{}-{}", s.name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["data", "maps", "nav"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let bytes = fixture::town_pack();
        std::fs::write(dir.join("maps/town.dttmap"), &bytes).unwrap();
        let mut pack = Pack::open(bytes, 64).unwrap();
        let r = town_route(&mut pack);
        let paths = guide::Paths {
            route: dir.join("nav/route.bin"),
            navd: Navd::Here(dtt_navd::server::Cfg {
                maps: dir.join("maps"),
                drive_pages: s.cache_pages,
            }),
            live: dir.join("follow"),
        };
        if s.route {
            std::fs::write(&paths.route, session::encode(&pack.header.id, &r)).unwrap();
        }
        if let Some(lang) = s.lang {
            std::fs::copy(voice_pack(lang), dir.join("data").join(sc::VOICE_FILE)).unwrap();
        }
        if let Some(m) = s.camera_at_m {
            let plan = dtt_nav::guide::plan(&mut pack, &r, &route::Opts::default()).unwrap();
            let (p, course) = point(&plan, m);
            let doc = format!(
                r#"{{"format":"dtt-speedcams","v":1,"version":"t","fetched_at":"2026-12-20T00:00:00Z","sources":[],
                   "cameras":[{{"id":"c","lat":{},"lon":{},"type":"speed_fixed","limit_kmh":null,"bearing_deg":{},"bidirectional":false,"layer":"osm"}}]}}"#,
                f64::from(p.y) / 1e6,
                f64::from(p.x) / 1e6,
                course.round() as i64 % 360,
            );
            let list = sc::parse_json(doc.as_bytes()).unwrap();
            std::fs::write(
                dir.join("data").join(sc::STORE_FILE),
                sc::encode_store(&list),
            )
            .unwrap();
        }
        std::fs::File::create(dir.join("cardv_fifo")).unwrap();
        std::fs::write(
            dir.join("cgi_config.bin"),
            b"Camera.Menu.ApkGetVol=VOL10;;\n",
        )
        .unwrap();
        let opts = Opts {
            dir: dir.join("data"),
            gps_socket: dir.join("no-gps.sock"),
            output: Output::Cardv {
                fifo: dir.join("cardv_fifo"),
                ring: dir.join("ring"),
                stock_store: Some(dir.join("cgi_config.bin")),
            },
            feed_socket: None,
            reload_every: Duration::from_secs(5),
            sim: None,
            volume_min: false,
            nav: Some(paths.clone()),
        };
        let mut st = State::new(opts, false);
        st.guide = Some(Guide::new(paths.clone(), None));
        st.check_route(0.0);
        st.reload();
        Car {
            st,
            t: 0.0,
            dir,
            paths,
            pack,
            seen: 0,
        }
    }

    fn guide(&self) -> &Guide {
        self.st.guide.as_ref().unwrap()
    }

    fn state(&self) -> String {
        self.guide().section().map_or("none".into(), |s| {
            s["state"].as_str().unwrap_or("?").to_string()
        })
    }

    /// The route being driven, as the screen reads it.
    fn plan(&mut self) -> Plan {
        let bytes = std::fs::read(self.paths.live_route()).expect("the follower's route file");
        let (id, r) = session::decode(&bytes).expect("a route");
        assert_eq!(id, self.pack.header.id);
        dtt_nav::guide::plan(&mut self.pack, &r, &route::Opts::default()).unwrap()
    }

    /// One fix, half a second after the last, and what the main loop does until the next.
    fn fix(&mut self, p: Pt, course: f64, speed: f64) {
        self.t += 0.5;
        let waited = self.guide().following();
        let before = self.guide().answers;
        self.st.on_fix(Fix {
            t: self.t,
            valid: true,
            lat: f64::from(p.y) / 1e6,
            lon: f64::from(p.x) / 1e6,
            speed_mps: speed,
            course_deg: Some(course),
        });
        // The follower answers every fix it got (here it gets every one).
        let t0 = Instant::now();
        while waited && self.guide().answers == before {
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "the follower did not answer"
            );
            std::thread::sleep(Duration::from_millis(1));
            self.st.guidance(self.t);
        }
        self.st.player.tick(self.t);
        self.st.guidance(self.t);
        self.st.guidance(self.t + 0.25);
    }

    /// The first fixes: the follower's thread opens the pack meanwhile.
    fn begin(&mut self, speed: f64) -> Plan {
        let t0 = Instant::now();
        while !self.paths.live_route().exists() {
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "no route file from the follower"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let plan = self.plan();
        let (p, c) = point(&plan, 0.0);
        self.fix(p, c, speed);
        plan
    }

    fn secs(&self, ids: &str) -> f64 {
        let ids: Vec<String> = ids.split(' ').map(String::from).collect();
        match &self.st.times {
            Some(t) if t.has_all(&ids) => t.seconds_of(&ids),
            _ => speech::seconds(&speech::nav_chime()),
        }
    }

    /// Checks what was said since the last call, with the car `d` metres along `plan` at
    /// `speed`: a turn's prompt ends before its junction.
    fn never_late(&mut self, plan: &Plan, d: f64, speed: f64) {
        let said = self.st.said[self.seen..].to_vec();
        for (t, ids, _) in said {
            if !ids.starts_with("nav_") || ids == "nav_arrive" || ids == "nav_rerouted" {
                continue;
            }
            let (_, step, dist) = next_step(plan, d).expect("a manoeuvre ahead");
            let left = dist / speed - (t - self.t);
            assert!(
                self.secs(&ids) <= left + 0.3,
                "\"{ids}\" ({:.1} s) with {left:.1} s to {:?}",
                self.secs(&ids),
                step.turn
            );
        }
        self.seen = self.st.said.len();
    }

    /// Drives along `plan` from `from` to `to` metres.
    fn drive(&mut self, plan: &Plan, from: f64, to: f64, speed: f64) {
        let mut d = from;
        while d < to {
            let (p, c) = point(plan, d);
            self.fix(p, c, speed);
            self.never_late(plan, d, speed);
            d += speed * 0.5;
        }
    }

    fn said(&self) -> Vec<String> {
        self.st.said.iter().map(|s| s.1.clone()).collect()
    }

    fn nav_said(&self) -> Vec<String> {
        self.said()
            .into_iter()
            .filter(|s| s.starts_with("nav_"))
            .collect()
    }
}

impl Drop for Car {
    fn drop(&mut self) {
        if let Some(g) = &mut self.st.guide {
            g.finish();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// From the route to the destination with a wrong turn on the way: early and late prompts,
/// "route recalculated", the new line for the screen, arrival, and the pack let go.
#[test]
fn a_drive_with_a_wrong_turn_to_the_destination() {
    let mut car = Car::new(Setup {
        name: "wrong-turn",
        ..Setup::default()
    });
    let speed = 10.0;
    assert!(car.st.wants_gps(), "a route wants fixes");
    let plan = car.begin(speed);
    let first = plan.steps[1].clone();
    assert!(matches!(first.turn, Turn::Left | Turn::Right), "{first:?}");
    car.drive(&plan, 5.0, first.at_m, speed);
    assert_eq!(car.state(), "on");
    let turn = session::manoeuvre_clip(first.turn).unwrap();
    let said = car.nav_said();
    assert!(
        said[0].starts_with("nav_in_") && said[0].ends_with(&turn),
        "{said:?}"
    );
    assert_eq!(said.last(), Some(&turn), "{said:?}");
    // The section the screen and the app get.
    let s = car.guide().section().unwrap().clone();
    assert_eq!(s["turn"], session::turn_name(first.turn));
    assert!(s["left_m"].as_f64().unwrap() > 1000.0, "{s}");

    // Straight on where the route turns.
    let (_, course) = point(&plan, first.at_m - 10.0);
    let old = std::fs::read(car.paths.live_route()).unwrap();
    let mut p = ahead(first.pt, course, 5.0);
    let mut off = false;
    for _ in 0..40 {
        p = ahead(p, course, speed * 0.5);
        car.fix(p, course, speed);
        off |= car.state() == "off";
        if car.said().contains(&"nav_rerouted".to_string()) {
            break;
        }
    }
    assert!(
        car.said().contains(&"nav_rerouted".to_string()),
        "{:?}",
        car.said()
    );
    assert_eq!(car.state(), "on");
    let _ = off;
    let new = std::fs::read(car.paths.live_route()).unwrap();
    assert_ne!(new, old, "the screen's line is the new route");
    let number = car.guide().section().unwrap()["route"].as_u64().unwrap();
    assert_ne!(
        number,
        s["route"].as_u64().unwrap(),
        "the screen reads the line again"
    );

    // Along the new route to its end.
    let plan = car.plan();
    car.seen = car.st.said.len();
    let from = (0..)
        .map(|i| f64::from(i) * 5.0)
        .find(|d| geo::dist_m(point(&plan, *d).0, p) < 30.0 || *d > plan.length_m)
        .unwrap();
    car.drive(&plan, from, plan.length_m + 20.0, speed);
    assert_eq!(car.state(), "arrived");
    let said = car.nav_said();
    assert_eq!(
        said.last().map(String::as_str),
        Some("nav_arrive"),
        "{said:?}"
    );
    assert!(said.iter().any(|s| s.contains("nav_arriving")), "{said:?}");
    // Every prompt was speech from the pack, none the chime.
    let chime = speech::nav_chime().len();
    assert!(
        car.st.said.iter().all(|s| s.2 != chime),
        "{:?}",
        car.st.said
    );
    // Arrived: the pack is closed and fixes are no longer wanted for it; the section stays
    // for the screen and for camweb until the phone removes the route.
    assert!(!car.guide().following());
    assert!(!car.st.wants_gps());
    car.st.check_route(car.t + 5.0);
    let file: Value =
        serde_json::from_slice(&std::fs::read(car.paths.guidance()).unwrap()).unwrap();
    assert_eq!(file["state"], "arrived");
    std::fs::remove_file(&car.paths.route).unwrap();
    car.st.check_route(car.t + 10.0);
    assert_eq!(car.state(), "none");
    assert!(!car.paths.guidance().exists() && !car.paths.live_route().exists());
}

/// A speed camera whose callouts fall on the first turn's prompts: every callout is said as
/// without a route, guidance waits its turn, and no prompt comes after its junction.
#[test]
fn a_camera_alert_goes_before_a_turn() {
    let speed = 14.0;
    for camera_before_turn in [60.0, 110.0, 160.0, 260.0] {
        let mut probe = Pack::open(fixture::town_pack(), 64).unwrap();
        let r = town_route(&mut probe);
        let plan0 = dtt_nav::guide::plan(&mut probe, &r, &route::Opts::default()).unwrap();
        let turn_at = plan0.steps[1].at_m;
        let camera_at_m = Some(turn_at - camera_before_turn);
        let mut alone = Car::new(Setup {
            name: "camera-alone",
            camera_at_m,
            route: false,
            ..Setup::default()
        });
        let mut d = 0.0;
        while d < turn_at {
            let (p, c) = point(&plan0, d);
            alone.fix(p, c, speed);
            d += speed * 0.5;
        }
        let want: Vec<String> = alone.said();
        assert!(
            want.len() >= 2 && want.iter().all(|s| s.starts_with("sc_")),
            "{want:?}"
        );

        let mut car = Car::new(Setup {
            name: "camera-turn",
            camera_at_m,
            ..Setup::default()
        });
        let plan = car.begin(speed);
        car.drive(&plan, speed * 0.5, turn_at, speed);
        let said = car.said();
        let cameras: Vec<String> = said
            .iter()
            .filter(|s| s.starts_with("sc_"))
            .cloned()
            .collect();
        assert_eq!(
            cameras, want,
            "camera {camera_before_turn} m before the turn: {said:?}"
        );
        // Nothing is ever said into something else.
        for w in car.st.said.windows(2) {
            let end = w[0].0 + w[0].2 as f64 / f64::from(speech::RATE);
            assert!(w[1].0 >= end - 0.01, "{:?} into {:?}", w[1], w[0]);
        }
        // The turn itself was still said (shortened or not), and before the junction
        // (`drive` checks that).
        let turn = session::manoeuvre_clip(plan.steps[1].turn).unwrap();
        assert!(
            said.iter()
                .any(|s| s.starts_with("nav_") && s.contains(&turn)),
            "camera {camera_before_turn} m before the turn: {said:?}"
        );
    }
}

/// The card goes away while the route is driven: guidance ends with a clear state and one
/// chime, and the camera alerts go on as if there had never been a route.
#[test]
fn the_card_is_pulled_on_the_way() {
    let speed = 14.0;
    let mut probe = Pack::open(fixture::town_pack(), 64).unwrap();
    let r = town_route(&mut probe);
    let plan0 = dtt_nav::guide::plan(&mut probe, &r, &route::Opts::default()).unwrap();
    let turn_at = plan0.steps[1].at_m;
    let mut car = Car::new(Setup {
        name: "card-gone",
        camera_at_m: Some(turn_at - 20.0),
        // As on a real map, where the pack is far larger than what is kept in memory.
        cache_pages: 1,
        ..Setup::default()
    });
    let plan = car.begin(speed);
    car.drive(&plan, speed * 0.5, 60.0, speed);
    assert_eq!(car.state(), "on");
    // What a pulled card looks like to a reader: nothing where the file was.
    std::fs::File::create(car.dir.join("maps/town.dttmap")).unwrap();
    let before = car.st.said.len();
    let t0 = Instant::now();
    let mut d = 60.0;
    while d < turn_at {
        let (p, c) = point(&plan, d);
        car.fix(p, c, speed);
        d += speed * 0.5;
    }
    assert!(t0.elapsed() < Duration::from_secs(20));
    assert_eq!(car.state(), "lost");
    assert!(!car.guide().following());
    let file: Value =
        serde_json::from_slice(&std::fs::read(car.paths.guidance()).unwrap()).unwrap();
    assert_eq!(file["state"], "lost");
    // The camera ahead was announced all the same, and nothing of guidance after its end.
    let after: Vec<String> = car.st.said[before..].iter().map(|s| s.1.clone()).collect();
    assert!(
        after.iter().filter(|s| s.starts_with("sc_")).count() >= 2,
        "{after:?}"
    );
    assert!(after.iter().all(|s| !s.starts_with("nav_")), "{after:?}");
    let fifo = std::fs::read_to_string(car.dir.join("cardv_fifo")).unwrap();
    assert_eq!(
        fifo.matches("audioplay").count(),
        car.st.said.len() + 1,
        "one chime for the end of guidance"
    );
    // It stays ended (no retries, no thread) until the phone sends a route again.
    car.st.check_route(car.t + 5.0);
    assert_eq!(car.state(), "lost");
    std::fs::write(car.dir.join("maps/town.dttmap"), fixture::town_pack()).unwrap();
    let bytes = std::fs::read(&car.paths.route).unwrap();
    std::fs::remove_file(&car.paths.route).unwrap();
    std::fs::write(&car.paths.route, bytes).unwrap();
    car.st.check_route(car.t + 10.0);
    assert!(car.guide().following());
}

/// A route whose map is not there, a route file that is none, and a damaged pack: each ends
/// at once with the same clear state.
#[test]
fn a_route_that_cannot_be_followed_ends_at_once() {
    for (name, spoil) in [("no-map", 0), ("no-route", 1), ("damaged", 2)] {
        let mut car = Car::new(Setup {
            name,
            route: false,
            cache_pages: 1,
            ..Setup::default()
        });
        let r = town_route(&mut car.pack);
        let mut bytes = session::encode(&car.pack.header.id, &r);
        match spoil {
            0 => std::fs::remove_file(car.dir.join("maps/town.dttmap")).unwrap(),
            1 => bytes.truncate(30),
            _ => {
                let mut pack = fixture::town_pack();
                let n = pack.len();
                for b in &mut pack[n / 3..n - 64] {
                    *b ^= 0x5a;
                }
                std::fs::write(car.dir.join("maps/town.dttmap"), pack).unwrap();
            }
        }
        std::fs::write(&car.paths.route, bytes).unwrap();
        car.st.check_route(1.0);
        let t0 = Instant::now();
        while car.state() != "lost" {
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "{name}: {}",
                car.state()
            );
            std::thread::sleep(Duration::from_millis(2));
            car.st.guidance(1.0);
        }
        assert!(!car.guide().following() && !car.st.wants_gps(), "{name}");
    }
}

/// Without a route nothing of guidance exists: no thread, no file, no wish for fixes.
#[test]
fn nothing_without_a_route() {
    let mut car = Car::new(Setup {
        name: "no-route-at-all",
        route: false,
        lang: None,
        ..Setup::default()
    });
    car.st.check_route(5.0);
    assert!(!car.guide().following() && car.guide().section().is_none());
    assert!(!car.st.wants_gps());
    assert!(!car.paths.live.exists());
    assert!(car.st.voice.is_none(), "no voice pack held for nothing");
}

/// Every voice has every guidance clip, and says a camera's early warning in its own word
/// order before the turn that falls on it.
#[test]
fn every_voice_says_camera_and_turn_in_its_order() {
    let speed = 14.0;
    let mut probe = Pack::open(fixture::town_pack(), 64).unwrap();
    let r = town_route(&mut probe);
    let plan0 = dtt_nav::guide::plan(&mut probe, &r, &route::Opts::default()).unwrap();
    let turn_at = plan0.steps[1].at_m;
    for lang in LANGS {
        let mut car = Car::new(Setup {
            name: lang,
            lang: Some(lang),
            camera_at_m: Some(turn_at - 110.0),
            ..Setup::default()
        });
        let voice = car.st.voice.as_ref().expect("the pack loads");
        for id in dtt_core::voicepack::GUIDANCE_CLIPS {
            assert!(voice.has(id), "{lang}: {id}");
        }
        let plan = car.begin(speed);
        car.drive(&plan, speed * 0.5, turn_at, speed);
        let said = car.said();
        // The camera's sentences are the pack's own order of the same parts.
        let times = car.st.times.clone().unwrap();
        let cams: Vec<&String> = said.iter().filter(|s| s.starts_with("sc_")).collect();
        assert!(cams.len() >= 2, "{lang}: {said:?}");
        let chime = speech::nav_chime().len();
        for (_, ids, samples) in &car.st.said {
            let list: Vec<String> = ids.split(' ').map(String::from).collect();
            assert!(times.has_all(&list), "{lang}: {ids}");
            let want = (times.seconds_of(&list) * f64::from(speech::RATE)).round() as usize;
            assert!(
                *samples != chime && samples.abs_diff(want) <= 2,
                "{lang}: {ids}"
            );
        }
        let turn = session::manoeuvre_clip(plan.steps[1].turn).unwrap();
        assert!(
            said.iter()
                .any(|s| s.starts_with("nav_") && s.contains(&turn)),
            "{lang}: {said:?}"
        );
    }
}

/// A voice pack from before the guidance clips, or none: a chime instead of the words.
#[test]
fn without_the_clips_a_chime() {
    let mut car = Car::new(Setup {
        name: "chime",
        lang: None,
        ..Setup::default()
    });
    let plan = car.begin(10.0);
    car.drive(&plan, 5.0, plan.steps[1].at_m, 10.0);
    let chime = speech::nav_chime().len();
    let nav: Vec<_> = car
        .st
        .said
        .iter()
        .filter(|s| s.1.starts_with("nav_"))
        .collect();
    assert!(
        nav.len() >= 2 && nav.iter().all(|s| s.2 == chime),
        "{nav:?}"
    );
}

#[test]
fn a_prompt_that_waited_is_said_anew_shortened_or_dropped() {
    let secs = |ids: &[String]| ids.len() as f64 * 1.5;
    let ids = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    let mut g = Guide::new(guide::Paths::camera(), None);
    let prompt = |g: &mut Guide, s: &str, dist: Option<f64>| {
        g.set_pending(ids(s), 100.0, dist, 20.0);
    };
    // Said at once when the speaker is free.
    prompt(&mut g, "nav_in_500 nav_left", Some(500.0));
    assert_eq!(
        g.take(100.0, 0.0, &secs, None),
        Some(ids("nav_in_500 nav_left"))
    );
    // Waited 8 s at 20 m/s: 340 m are left, and that is what is said.
    prompt(&mut g, "nav_in_500 nav_left", Some(500.0));
    assert_eq!(g.take(104.0, 2.0, &secs, None), None);
    assert!(g.waiting());
    assert_eq!(
        g.take(108.0, 0.0, &secs, None),
        Some(ids("nav_in_300 nav_left"))
    );
    // Too near for an early prompt: dropped, the one at the turn follows.
    prompt(&mut g, "nav_in_500 nav_left", Some(500.0));
    assert_eq!(g.take(119.0, 0.0, &secs, None), None);
    assert!(!g.waiting());
    // At the turn with 4 s left: the manoeuvre alone, without "then …".
    prompt(&mut g, "nav_left nav_then nav_right", Some(80.0));
    assert_eq!(g.take(100.0, 0.0, &secs, None), Some(ids("nav_left")));
    // With 12 s left all of it is said.
    prompt(&mut g, "nav_left nav_then nav_right", Some(240.0));
    assert_eq!(g.take(100.0, 0.0, &secs, None).map(|i| i.len()), Some(3));
    // Past the junction: never.
    prompt(&mut g, "nav_left", Some(100.0));
    assert_eq!(g.take(105.5, 0.0, &secs, None), None);
    assert!(!g.waiting());
    // On its own: said when the speaker is free, but not a quarter of a minute late.
    prompt(&mut g, "nav_rerouted", None);
    assert_eq!(g.take(105.0, 0.0, &secs, None), Some(ids("nav_rerouted")));
    prompt(&mut g, "nav_arrive", None);
    assert_eq!(g.take(115.0, 0.0, &secs, None), None);
    assert!(!g.waiting());
}

#[test]
fn guidance_keeps_clear_of_a_cameras_callouts() {
    let cam = |d: f64, said: bool| CameraAhead {
        distance_m: d,
        speed_mps: 20.0,
        limit_kmh: None,
        said,
    };
    // Far from everything.
    assert!(guide::camera_clear(cam(1400.0, false), 3.0));
    assert!(guide::camera_clear(cam(600.0, false), 3.0));
    // The early warning may be due any moment: not now.
    assert!(!guide::camera_clear(cam(400.0, false), 3.0));
    assert!(!guide::camera_clear(cam(380.0, false), 1.0));
    // After it, between the callouts, a short one fits and a long one does not.
    assert!(guide::camera_clear(cam(330.0, true), 1.0));
    assert!(!guide::camera_clear(cam(330.0, true), 6.0));
    assert!(!guide::camera_clear(cam(225.0, true), 1.0));
    assert!(!guide::camera_clear(cam(140.0, true), 1.0));
    // Standing in a queue before a camera: time enough.
    assert!(guide::camera_clear(
        CameraAhead {
            speed_mps: 0.0,
            ..cam(150.0, true)
        },
        4.0
    ));
}

/// The map's limit stands in at a camera that has none in the list, only while the route is
/// followed: over it, the too-fast warning; without a route, or on a road without a limit in
/// the map, nothing new.
#[test]
fn the_maps_limit_is_for_the_too_fast_warning_only() {
    let mut probe = Pack::open(fixture::town_pack(), 64).unwrap();
    let r = town_route(&mut probe);
    let plan0 = dtt_nav::guide::plan(&mut probe, &r, &route::Opts::default()).unwrap();
    // The longest stretch of the route with a limit in the map, and its end.
    let limits: Vec<u8> = r
        .edges
        .iter()
        .map(|e| probe.edge(*e).unwrap().limit_kmh)
        .collect();
    let ends: Vec<f64> = (0..r.edges.len())
        .map(|i| *plan0.edge_start.get(i + 1).unwrap_or(&plan0.length_m))
        .collect();
    let (i, limit) = limits
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, l)| *l > 0)
        .max_by(|a, b| {
            (ends[a.0] - plan0.edge_start[a.0]).total_cmp(&(ends[b.0] - plan0.edge_start[b.0]))
        })
        .expect("a road with a limit on the route");
    let camera_at = ends[i] - 5.0;
    let over = (f64::from(limit) + 25.0) / 3.6;
    let under = (f64::from(limit) - 5.0) / 3.6;
    let run = |name: &'static str, route: bool, speed: f64| -> Vec<String> {
        let mut car = Car::new(Setup {
            name,
            camera_at_m: Some(camera_at),
            route,
            ..Setup::default()
        });
        if route {
            car.begin(speed);
        }
        let mut d = speed * 0.5;
        while d < camera_at {
            let (p, c) = point(&plan0, d);
            car.fix(p, c, speed);
            d += speed * 0.5;
        }
        car.said()
    };
    let is_over = |s: &String| s.contains(sc::CLIP_OVER_LIMIT);
    let with = run("limit-route", true, over);
    assert!(with.iter().any(is_over), "limit {limit}: {with:?}");
    // The limit is never spoken as the camera's.
    assert!(with.iter().all(|s| !s.contains("sc_limit_")), "{with:?}");
    let without = run("limit-none", false, over);
    assert!(!without.iter().any(is_over), "{without:?}");
    let slow = run("limit-slow", true, under);
    assert!(!slow.iter().any(is_over), "{slow:?}");
}
