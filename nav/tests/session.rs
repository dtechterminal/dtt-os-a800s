//! A whole drive on the made-up town: prompts, a wrong turn, the new route, arrival.

use dtt_nav::fixture::{self, at};
use dtt_nav::follow::Phase;
use dtt_nav::geo::{self, Pt};
use dtt_nav::guide::{Plan, Turn};
use dtt_nav::matcher;
use dtt_nav::reader::Pack;
use dtt_nav::route::{self, OnEdge, Opts};
use dtt_nav::session::{self, Navigator, State};

fn point(plan: &Plan, d: f64) -> (Pt, f64) {
    let i = plan
        .cum
        .partition_point(|c| *c <= d)
        .clamp(1, plan.line.len() - 1);
    let (a, b) = (plan.line[i - 1], plan.line[i]);
    let t = ((d - plan.cum[i - 1]) / (plan.cum[i] - plan.cum[i - 1])).clamp(0.0, 1.0);
    (geo::lerp(a, b, t), geo::bearing_deg(a, b))
}

/// Every clip id guidance may say (voice/README.md "Driving prompts: clip ids").
fn known(id: &str) -> bool {
    let fixed = [
        "nav_left",
        "nav_right",
        "nav_slight_left",
        "nav_slight_right",
        "nav_sharp_left",
        "nav_sharp_right",
        "nav_keep_left",
        "nav_keep_right",
        "nav_exit",
        "nav_roundabout",
        "nav_uturn",
        "nav_continue",
        "nav_arriving",
        "nav_arrive",
        "nav_rerouted",
        "nav_then",
    ];
    fixed.contains(&id)
        || (1..=8).any(|n| id == format!("nav_roundabout_{n}"))
        || session::IN_M.iter().any(|m| id == format!("nav_in_{m}"))
}

#[test]
fn clip_ids() {
    for t in [
        Turn::SlightLeft,
        Turn::Left,
        Turn::SharpLeft,
        Turn::SlightRight,
        Turn::Right,
        Turn::SharpRight,
        Turn::UTurn,
        Turn::KeepLeft,
        Turn::KeepRight,
        Turn::Roundabout(0),
        Turn::Roundabout(3),
        Turn::Roundabout(9),
        Turn::Arrive,
    ] {
        for ph in [Phase::Far, Phase::Now] {
            for id in session::clips(t, ph, 280.0, Some(Turn::Right)) {
                assert!(known(&id), "{id}");
            }
        }
    }
    assert_eq!(
        session::clips(Turn::Left, Phase::Far, 280.0, None),
        ["nav_in_300", "nav_left"]
    );
    assert_eq!(
        session::clips(Turn::Roundabout(2), Phase::Now, 30.0, None),
        ["nav_roundabout_2"]
    );
    assert_eq!(
        session::clips(Turn::Left, Phase::Now, 30.0, Some(Turn::Roundabout(9))),
        ["nav_left", "nav_then", "nav_roundabout"]
    );
    assert_eq!(
        session::clips(Turn::Arrive, Phase::Far, 240.0, None),
        ["nav_in_250", "nav_arriving"]
    );
    assert_eq!(
        session::clips(Turn::Arrive, Phase::Now, 20.0, None),
        ["nav_arrive"]
    );
    assert!(session::clips(Turn::Depart, Phase::Now, 0.0, None).is_empty());
    assert_eq!(session::distance_clip(1240.0), "nav_in_1000");
    assert_eq!(session::distance_clip(99_000.0), "nav_in_10000");
}

#[test]
fn a_route_survives_the_wire() {
    let mut p = Pack::open(fixture::town_pack(), 64).unwrap();
    let o = Opts::default();
    let a: Vec<OnEdge> = matcher::snap(&mut p, at(50.0, 200.0))
        .unwrap()
        .iter()
        .map(|h| h.on())
        .collect();
    let b: Vec<OnEdge> = matcher::snap(&mut p, at(2000.0, 608.0))
        .unwrap()
        .iter()
        .map(|h| h.on())
        .collect();
    let (r, _) = route::route(&mut p, &a, &b, &o).unwrap();
    let id = p.header.id;
    let bytes = session::encode(&id, &r);
    let (id2, r2) = session::decode(&bytes).unwrap();
    assert_eq!((id2, &r2.edges, r2.ms), (id, &r.edges, r.ms));
    assert!((r2.start_frac - r.start_frac).abs() < 1e-6 && (r2.end_frac - r.end_frac).abs() < 1e-6);
    // Any damage, a cut, or other bytes: refused.
    for i in 0..bytes.len() {
        let mut bad = bytes.clone();
        bad[i] ^= 0x10;
        assert!(session::decode(&bad).is_none(), "byte {i}");
    }
    assert!(session::decode(&bytes[..bytes.len() - 4]).is_none());
    assert!(session::decode(b"").is_none());
    // A route for another map does not start: its edges do not join up here.
    let mut wrong = r2.clone();
    wrong.edges.swap(1, 3);
    assert!(Navigator::start(&mut p, wrong, o).is_err());
    assert!(Navigator::start(&mut p, r2, o).is_ok());
}

#[test]
fn a_drive_with_a_wrong_turn() {
    let mut p = Pack::open(fixture::town_pack(), 64).unwrap();
    let o = Opts::default();
    let start = matcher::locate(&mut p, at(50.0, 200.0), Some(90.0), None)
        .unwrap()
        .unwrap()
        .on();
    let goal: Vec<OnEdge> = matcher::snap(&mut p, at(2000.0, 608.0))
        .unwrap()
        .iter()
        .map(|h| h.on())
        .collect();
    let (r, _) = route::route(&mut p, &[start], &goal, &o).unwrap();
    let mut nav = Navigator::start(&mut p, r, o).unwrap();
    let speed = 10.0;
    let mut said: Vec<String> = Vec::new();

    // To the first real turn, then straight on where the route turns.
    let first = nav.plan().steps[1].clone();
    assert!(matches!(first.turn, Turn::Left | Turn::Right), "{first:?}");
    let mut d = 0.0;
    let mut course = 90.0;
    let mut pos;
    while d < first.at_m {
        (pos, course) = point(nav.plan(), d);
        let t = nav.fix(&mut p, pos, Some(course), speed).unwrap();
        assert_eq!(t.state, State::On);
        let next = t.next.clone().unwrap();
        assert_eq!(next.turn, first.turn);
        if d == 0.0 {
            let j = session::section_json(&t, 7);
            assert!(
                j.starts_with("{\"state\":\"on\",\"route\":7,\"turn\":\""),
                "{j}"
            );
            assert!(
                j.contains(&format!("\"dist_m\":{:.0},\"road\":\"", next.dist_m))
                    && j.ends_with('}'),
                "{j}"
            );
        }
        assert!((next.dist_m - (first.at_m - d)).abs() < 2.0);
        assert!((t.left_m - (nav.plan().length_m - d)).abs() < 2.0 && t.left_s > 0);
        said.extend(t.say);
        d += speed;
    }
    assert_eq!(
        said.last()
            .and_then(|s| session::manoeuvre_clip(first.turn).map(|m| *s == m)),
        Some(true),
        "{said:?}"
    );
    let old_edges = nav.route().edges.clone();
    let goal_edge = *old_edges.last().unwrap();
    // Straight on: one fix a second, 10 m each, along the old course.
    let step = |p: Pt, course: f64, m: f64| {
        let (s, c) = course.to_radians().sin_cos();
        Pt {
            x: p.x + (s * m / (geo::M_PER_UDEG * geo::cos_lat(p.y))).round() as i32,
            y: p.y + (c * m / geo::M_PER_UDEG).round() as i32,
        }
    };
    pos = step(first.pt, course, 5.0);
    let mut rerouted_after = None;
    for k in 0..12 {
        pos = step(pos, course, speed);
        let t = nav.fix(&mut p, pos, Some(course), speed).unwrap();
        if t.rerouted {
            assert_eq!(t.say, ["nav_rerouted"]);
            assert_eq!(t.state, State::On);
            rerouted_after = Some(k);
            break;
        }
        // Up to 40 m past the corner the car may still be at it; nothing new is said.
        assert!(t.say.is_empty(), "{t:?}");
    }
    // Found within seconds: 40 m off the line, then three fixes in a row.
    assert!(matches!(rerouted_after, Some(4..=8)), "{rerouted_after:?}");
    assert_eq!(nav.reroutes, 1);
    assert_ne!(nav.route().edges, old_edges);
    assert_eq!(*nav.route().edges.last().unwrap(), goal_edge);
    assert_eq!(route::check(&mut p, nav.route(), &o), Ok(nav.route().ms));

    // Along the new route to the end.
    said.clear();
    let mut d = 10.0;
    let mut arrived = false;
    while d < nav.plan().length_m + 30.0 {
        let (pos, course) = point(nav.plan(), d);
        let t = nav.fix(&mut p, pos, Some(course), speed).unwrap();
        assert!(!t.rerouted);
        said.extend(t.say.clone());
        if t.state == State::Arrived {
            arrived = true;
            assert_eq!(t.say, ["nav_arrive"]);
            break;
        }
        assert_eq!(t.state, State::On, "at {d}");
        d += speed;
    }
    assert!(arrived);
    assert!(said.iter().all(|s| known(s)), "{said:?}");
    assert!(
        said.iter().any(|s| s.starts_with("nav_roundabout_")),
        "{said:?}"
    );
    assert!(said.contains(&"nav_arriving".to_string()), "{said:?}");
    assert_eq!(nav.reroutes, 1);
    // After arriving nothing more is said.
    let t = nav.fix(&mut p, at(2000.0, 608.0), None, 0.0).unwrap();
    assert!(t.state == State::Arrived && t.say.is_empty());
}
