//! Routing, matching and guidance on the made-up town, where every answer is known by hand.

use dtt_nav::fixture::{self, at, junction};
use dtt_nav::follow::{Follow, Phase, Speaker, Where};
use dtt_nav::format::{Name, eflag};
use dtt_nav::geo::{self, Pt};
use dtt_nav::guide::{self, Turn};
use dtt_nav::matcher;
use dtt_nav::reader::Pack;
use dtt_nav::route::{self, Fail, OnEdge, Opts, Route};

type P = Pack<Vec<u8>>;

fn pack() -> P {
    Pack::open(fixture::town_pack(), 64).unwrap()
}

fn mid(a: Pt, b: Pt) -> Pt {
    geo::lerp(a, b, 0.5)
}

/// The edge at `p` driven in direction `course`.
fn driving(p: &mut P, at: Pt, course: f64) -> OnEdge {
    let h = matcher::locate(p, at, Some(course), None).unwrap().unwrap();
    assert!(
        h.dist_m < 2.0 && geo::angle_diff(course, h.bearing).abs() < 10.0,
        "{h:?}"
    );
    h.on()
}

fn place(p: &mut P, at: Pt) -> Vec<OnEdge> {
    matcher::snap(p, at)
        .unwrap()
        .iter()
        .map(|h| h.on())
        .collect()
}

fn go(p: &mut P, starts: &[OnEdge], goals: &[OnEdge]) -> Route {
    let o = Opts::default();
    let (r, _) = route::route(p, starts, goals, &o).unwrap();
    assert_eq!(
        route::check(p, &r, &o),
        Ok(r.ms),
        "the route adds up to what it says"
    );
    let plain = Opts {
        heuristic: false,
        ..o
    };
    let (d, _) = route::route(p, starts, goals, &plain).unwrap();
    assert_eq!(d.ms, r.ms, "A* and plain Dijkstra agree");
    r
}

/// The junctions a route passes, as points.
fn via(p: &mut P, r: &Route) -> Vec<Pt> {
    r.edges[..r.edges.len() - 1]
        .iter()
        .map(|e| {
            let e = p.edge(*e).unwrap();
            p.node(e.dst).unwrap().0
        })
        .collect()
}

fn names(p: &mut P, r: &Route) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in &r.edges {
        let e = p.edge(*e).unwrap();
        let n = Name::parse(&p.name(&e).unwrap()).local.to_string();
        if out.last() != Some(&n) {
            out.push(n);
        }
    }
    out
}

#[test]
fn a_place_snaps_to_both_directions_and_a_car_to_one() {
    let mut p = pack();
    let spot = mid(junction(1, 0), junction(1, 1));
    let both = matcher::snap(&mut p, at(100.0, 212.0)).unwrap();
    assert_eq!(both.len(), 2);
    assert!((both[0].dist_m - 12.0).abs() < 0.5 && (both[0].frac - 0.5).abs() < 0.01);
    assert!((both[0].frac + both[1].frac - 1.0).abs() < 0.01);
    let east = driving(&mut p, spot, 90.0);
    let west = driving(&mut p, spot, 270.0);
    assert_ne!(east.edge, west.edge);
    // The one-way avenue has one direction only.
    assert_eq!(
        matcher::snap(&mut p, mid(junction(1, 2), junction(2, 2)))
            .unwrap()
            .len(),
        1
    );
    // Far from every road: nothing.
    assert!(
        matcher::locate(&mut p, at(-900.0, -900.0), None, None)
            .unwrap()
            .is_none()
    );
    // The cut-off car park is not in the graph, so a place there snaps to Main Road.
    let h = matcher::snap(&mut p, at(340.0, -200.0)).unwrap();
    let e = p.edge(h[0].edge).unwrap();
    assert!(p.name(&e).unwrap().starts_with("Main Road"));
}

#[test]
fn along_one_street() {
    let mut p = pack();
    let a = driving(&mut p, at(50.0, 200.0), 90.0);
    let goal = place(&mut p, at(150.0, 200.0));
    let r = go(&mut p, &[a], &goal);
    assert_eq!(r.edges.len(), 1);
    // 100 m at 30 km/h.
    assert_eq!(r.ms, 12_000);
    // Behind the car on the same block: round the block, not backwards.
    let goal = place(&mut p, at(20.0, 200.0));
    let r = go(&mut p, &[a], &goal);
    assert!(r.edges.len() >= 4, "{r:?}");
}

#[test]
fn one_way_is_obeyed() {
    let mut p = pack();
    // From 3 Avenue between rows 3 and 4 to 3 Avenue between rows 1 and 2: south of the
    // start, and the avenue only runs north.
    let start = place(&mut p, mid(junction(3, 2), junction(4, 2)));
    assert_eq!(start.len(), 1);
    let goal = place(&mut p, mid(junction(1, 2), junction(2, 2)));
    let r = go(&mut p, &start, &goal);
    let x = junction(0, 2).x;
    for e in &r.edges {
        let e = p.edge(*e).unwrap();
        let (a, b) = (p.node(e.src).unwrap().0, p.node(e.dst).unwrap().0);
        assert!(
            !(a.x == x && b.x == x && b.y < a.y),
            "drove south on 3 Avenue"
        );
    }
    // North to row 4, a block sideways, south three rows, back, north: 100+200+600+200+100 m.
    let (_, len) = route::line(&mut p, &r).unwrap();
    assert!((len - 1200.0).abs() < 2.0, "{len}");
}

#[test]
fn no_left_turn_is_obeyed() {
    let mut p = pack();
    // East on B Street towards (2, 3); the goal is just up 4 Avenue, a left turn away.
    let start = driving(&mut p, mid(junction(2, 2), junction(2, 3)), 90.0);
    let goal = place(&mut p, mid(junction(2, 3), junction(3, 3)));
    let r = go(&mut p, &[start], &goal);
    let v = via(&mut p, &r);
    assert_eq!(v[0], junction(2, 3));
    assert_ne!(r.edges.len(), 2, "turned left where it is forbidden");
    // Straight on and round the block instead: (2,4), (3,4), (3,3), then south to the goal.
    assert_eq!(
        v,
        vec![
            junction(2, 3),
            junction(2, 4),
            junction(3, 4),
            junction(3, 3)
        ]
    );
    // From the south the same junction may be crossed northwards.
    let start = driving(&mut p, mid(junction(1, 3), junction(2, 3)), 0.0);
    let r = go(&mut p, &[start], &goal);
    assert_eq!(r.edges.len(), 2);
    // And westbound on B Street the right turn into 4 Avenue is fine.
    let start = driving(&mut p, mid(junction(2, 3), junction(2, 4)), 270.0);
    let r = go(&mut p, &[start], &goal);
    assert_eq!(r.edges.len(), 2);
}

#[test]
fn only_straight_on_is_obeyed() {
    let mut p = pack();
    let start = driving(&mut p, mid(junction(4, 0), junction(4, 1)), 90.0);
    let goal = place(&mut p, mid(junction(4, 1), junction(5, 1)));
    let r = go(&mut p, &[start], &goal);
    let v = via(&mut p, &r);
    assert_eq!(
        &v[..2],
        &[junction(4, 1), junction(4, 2)],
        "must go straight on first"
    );
}

#[test]
fn roundabout_exits_are_counted() {
    let mut p = pack();
    let o = Opts::default();
    let start = driving(&mut p, mid(junction(3, 4), junction(3, 5)), 90.0);
    for (goal, exit, road) in [
        (at(2000.0, 608.0), 2, "East Road"),
        (at(1240.0, 900.0), 3, "North Road"),
        (at(1240.0, 400.0), 1, "South Lane"),
    ] {
        let goal = place(&mut p, goal);
        let r = go(&mut p, &[start], &goal);
        let plan = guide::plan(&mut p, &r, &o).unwrap();
        let turns: Vec<Turn> = plan.steps.iter().map(|s| s.turn).collect();
        assert_eq!(
            turns,
            vec![Turn::Depart, Turn::Roundabout(exit), Turn::Arrive],
            "{road}"
        );
        assert_eq!(Name::parse(&plan.steps[1].name).local, road);
        // Announced where the roundabout is entered: 100 m of C Street, then its 240 m arm
        // less the 30 m radius.
        assert!(
            (plan.steps[1].at_m - 310.0).abs() < 1.0,
            "{}",
            plan.steps[1].at_m
        );
        assert!((plan.length_m - geo::length_m(&plan.line)).abs() < 0.01);
    }
    // Back the way it came: all the way round, fourth exit.
    let start = driving(&mut p, at(1240.0, 900.0), 180.0);
    let goal = place(&mut p, at(1240.0, 1000.0));
    let r = go(&mut p, &[start], &goal);
    let plan = guide::plan(&mut p, &r, &o).unwrap();
    assert_eq!(plan.steps[1].turn, Turn::Roundabout(4));
}

#[test]
fn restricted_roads_are_for_arriving_only() {
    let mut p = pack();
    // South Lane is a dead end, so nothing can pass through it anyway; what must hold is
    // that a route may end there and one may start there.
    let start = place(&mut p, at(1240.0, 300.0));
    let goal = place(&mut p, at(100.0, 0.0));
    let r = go(&mut p, &start, &goal);
    let first = p.edge(r.edges[0]).unwrap();
    assert!(first.has(eflag::RESTRICTED));
    assert_eq!(
        names(&mut p, &r).first().map(String::as_str),
        Some("South Lane")
    );
    // Entering costs five minutes on paper, leaving nothing.
    let back = go(&mut p, &goal, &start);
    assert!(back.ms > r.ms + 250_000, "{} {}", back.ms, r.ms);
}

#[test]
fn turns_are_named() {
    let mut p = pack();
    let o = Opts::default();
    // East along A Street, left into 2 Avenue, right into C Street.
    let start = driving(&mut p, at(50.0, 200.0), 90.0);
    let goal = place(&mut p, at(300.0, 600.0));
    let r = go(&mut p, &[start], &goal);
    let plan = guide::plan(&mut p, &r, &o).unwrap();
    let said: Vec<(Turn, &str)> = plan
        .steps
        .iter()
        .map(|s| (s.turn, Name::parse(&s.name).local))
        .collect();
    assert_eq!(said.len(), 4, "{said:?}");
    assert_eq!(said[0], (Turn::Depart, "A Street"));
    assert_eq!(said[3].0, Turn::Arrive);
    // Two ways are equally fast (the same turns either way round); both are a left and a
    // right or the single pair below, never a word at junctions driven straight through.
    assert!(
        (said[1] == (Turn::Left, "2 Avenue") && said[2] == (Turn::Right, "C Street"))
            || (said[1].0 == Turn::Left && said[2].0 == Turn::Right),
        "{said:?}"
    );
    let o = |v: &[f64]| v.iter().map(|a| (*a, false)).collect::<Vec<_>>();
    assert_eq!(guide::classify(3.0, &o(&[-90.0, 90.0]), true), None);
    assert_eq!(
        guide::classify(-5.0, &o(&[20.0]), false),
        Some(Turn::KeepLeft)
    );
    assert_eq!(
        guide::classify(10.0, &o(&[-18.0]), false),
        Some(Turn::KeepRight)
    );
    // A side road leaving the road being followed at a shallow angle is not a fork.
    assert_eq!(guide::classify(-5.0, &[(20.0, true)], true), None);
    assert_eq!(
        guide::classify(-5.0, &[(20.0, true)], false),
        Some(Turn::KeepLeft)
    );
    assert_eq!(guide::classify(35.0, &o(&[-80.0]), true), None);
    assert_eq!(
        guide::classify(35.0, &o(&[2.0]), true),
        Some(Turn::SlightRight)
    );
    assert_eq!(
        guide::classify(-160.0, &o(&[0.0]), false),
        Some(Turn::SharpLeft)
    );
    assert_eq!(guide::classify(90.0, &[], false), None);
}

#[test]
fn no_route_and_too_far() {
    let mut p = pack();
    let start = place(&mut p, at(100.0, 0.0));
    let goal = place(&mut p, at(2000.0, 608.0));
    let o = Opts {
        max_settled: 5,
        ..Opts::default()
    };
    assert_eq!(
        route::route(&mut p, &start, &goal, &o).unwrap_err(),
        Fail::TooFar
    );
    assert_eq!(
        route::route(&mut p, &start, &[], &Opts::default()).unwrap_err(),
        Fail::NoWay
    );
}

#[test]
fn every_pair_agrees_with_plain_dijkstra() {
    let mut p = pack();
    let n = p.edge_count();
    let mut x = 12345u32;
    let mut rnd = || {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        x >> 8
    };
    for _ in 0..400 {
        let a = OnEdge {
            edge: rnd() % n,
            frac: f64::from(rnd() % 100) / 100.0,
        };
        let b = OnEdge {
            edge: rnd() % n,
            frac: f64::from(rnd() % 100) / 100.0,
        };
        go(&mut p, &[a], &[b]);
    }
}

#[test]
fn leaving_the_route_finds_a_way_back() {
    let mut p = pack();
    let o = Opts::default();
    // Main Road eastwards, then up 6 Avenue to the top.
    let start = driving(&mut p, at(100.0, 0.0), 90.0);
    let goal = place(&mut p, at(1000.0, 900.0));
    let r = go(&mut p, &[start], &goal);
    // The driver turns up 2 Avenue instead.
    let wrong = driving(&mut p, at(200.0, 100.0), 0.0);
    let (back, _) = route::rejoin(&mut p, wrong, &r, 0, &o).unwrap();
    assert_eq!(route::check(&mut p, &back, &o), Ok(back.ms));
    assert_eq!(back.edges.last(), r.edges.last());
    assert_eq!(back.end_frac, r.end_frac);
    assert_eq!(back.edges[0], wrong.edge);
    // Never better than the best route from there, and here not much worse.
    let best = go(&mut p, &[wrong], &goal);
    assert!(
        back.ms >= best.ms && back.ms < best.ms + 60_000,
        "{} {}",
        back.ms,
        best.ms
    );
    // Already back on the route: what is left of it.
    let on = OnEdge {
        edge: r.edges[2],
        frac: 0.5,
    };
    let (rest, st) = route::rejoin(&mut p, on, &r, 0, &o).unwrap();
    assert_eq!(rest.edges, r.edges[2..]);
    assert_eq!(st.settled, 1);
    assert_eq!(route::check(&mut p, &rest, &o), Ok(rest.ms));
    // A search that may not grow says it is too far.
    let tiny = Opts {
        max_settled: 1,
        ..o
    };
    let far = driving(&mut p, at(0.0, 900.0), 0.0);
    assert_eq!(
        route::rejoin(&mut p, far, &r, r.edges.len() - 2, &tiny).unwrap_err(),
        Fail::TooFar
    );
}

#[test]
fn a_drive_is_followed_and_spoken() {
    let mut p = pack();
    let o = Opts::default();
    let start = driving(&mut p, at(50.0, 200.0), 90.0);
    let goal = place(&mut p, at(2000.0, 608.0));
    let r = go(&mut p, &[start], &goal);
    let plan = guide::plan(&mut p, &r, &o).unwrap();
    let mut f = Follow::new();
    let mut s = Speaker::new();
    let mut said = Vec::new();
    let mut last = 0.0;
    let mut d = 0.0;
    let speed = 10.0;
    let mut arrived = false;
    while d < plan.length_m + 20.0 {
        // The car, a few metres beside the line, one fix a second.
        let i = plan
            .cum
            .partition_point(|c| *c <= d)
            .clamp(1, plan.line.len() - 1);
        let (a, b) = (plan.line[i - 1], plan.line[i]);
        let t = ((d - plan.cum[i - 1]) / (plan.cum[i] - plan.cum[i - 1])).clamp(0.0, 1.0);
        let on = geo::lerp(a, b, t);
        let car = Pt {
            x: on.x + 40,
            y: on.y + 30,
        };
        match f.update(&plan, car, Some(geo::bearing_deg(a, b)), speed) {
            Where::On { at_m, .. } => {
                assert!(
                    at_m >= last - 8.0 && (at_m - d).abs() < 12.0,
                    "{at_m} at {d}"
                );
                last = at_m;
                assert_eq!(r.edges[f.edge_index(&plan)], {
                    let k = plan.edge_start.partition_point(|x| *x <= at_m) - 1;
                    r.edges[k]
                });
                if let Some(pr) = s.update(&plan, at_m, speed) {
                    said.push((pr.step, pr.phase));
                }
            }
            Where::Arrived => {
                arrived = true;
                break;
            }
            w => panic!("{w:?} at {d}"),
        }
        d += speed;
    }
    assert!(arrived);
    // Every step after the departure is said at the turn, each phase once, in order.
    for k in 1..plan.steps.len() {
        assert_eq!(
            said.iter().filter(|x| **x == (k, Phase::Now)).count(),
            1,
            "step {k}: {said:?}"
        );
        assert!(said.iter().filter(|x| **x == (k, Phase::Far)).count() <= 1);
    }
    assert!(said.windows(2).all(|w| w[0] < w[1]), "{said:?}");
    assert!(
        said.contains(&(plan.steps.len() - 1, Phase::Far)),
        "the long last leg is announced early"
    );

    // Driving off: three fixes away from the line, then it is off.
    let mut f = Follow::new();
    assert!(matches!(
        f.update(&plan, at(60.0, 200.0), Some(90.0), 10.0),
        Where::On { .. }
    ));
    assert_eq!(
        f.update(&plan, at(200.0, 100.0), Some(180.0), 10.0),
        Where::Unsure
    );
    assert_eq!(
        f.update(&plan, at(200.0, 90.0), Some(180.0), 10.0),
        Where::Unsure
    );
    assert_eq!(
        f.update(&plan, at(200.0, 80.0), Some(180.0), 10.0),
        Where::Off
    );
    // On the line but driving against it is not on the route either.
    let mut f = Follow::new();
    assert_eq!(
        f.update(&plan, at(60.0, 200.0), Some(270.0), 10.0),
        Where::Unsure
    );
}

#[test]
fn the_limit_and_the_road_at_a_position() {
    let mut p = pack();
    let at_ = |p: &mut P, pt, course| matcher::road_at(p, pt, course, None).unwrap();
    let main = at_(&mut p, at(300.0, 4.0), Some(90.0)).unwrap();
    assert_eq!(
        (main.limit_kmh, Name::parse(&main.name).local),
        (Some(70), "Main Road")
    );
    assert_eq!(Name::parse(&main.name).reference, "R1");
    let east = at_(&mut p, at(2000.0, 608.0), Some(92.0)).unwrap();
    assert_eq!(
        (east.limit_kmh, Name::parse(&east.name).local),
        (Some(80), "East Road")
    );
    // A street the map gives no limit for: the road, and no number.
    let b = at_(&mut p, at(300.0, 400.0), Some(270.0)).unwrap();
    assert_eq!(
        (b.limit_kmh, Name::parse(&b.name).local),
        (None, "B Street")
    );
    // Near a junction the course picks the road: 5 m from the corner of Main Road and
    // 2 Avenue, driving north, it is the avenue's 30.
    let av = at_(&mut p, at(200.0, 5.0), Some(0.0)).unwrap();
    assert_eq!(
        (av.limit_kmh, Name::parse(&av.name).local),
        (Some(30), "2 Avenue")
    );
    // Too far from any road, or crossing it: nothing.
    assert_eq!(at_(&mut p, at(300.0, 45.0), Some(90.0)), None);
    assert_eq!(at_(&mut p, at(300.0, 0.0), Some(0.0)), None);
    // Standing still (no course) the nearest road answers.
    assert_eq!(
        at_(&mut p, at(300.0, 3.0), None).unwrap().limit_kmh,
        Some(70)
    );
}
