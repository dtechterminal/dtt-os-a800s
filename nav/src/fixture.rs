//! A made-up town for tests: small enough to check by hand, with every case the router and
//! the guidance must get right. Nothing here is real; the place is an empty spot in Iceland's
//! highlands.
//!
//! ```text
//!        c0    c1    c2    c3    c4    c5
//!  r5    +-----+-----+-----+-----+-----+          E Street
//!        |     |     ^     |     |     |
//!  r4    +-----+-----+-----+-----+-----+          D Street
//!        |     |     ^     |     |     |
//!  r3    +-----+-----+-----+-----+-----+--- R ---(roundabout)--- East Road --> Austurby
//!        |     |     ^     |     |     |
//!  r2    +-----+-----+-----+-----+-----+          B Street
//!        |     |     ^     |     |     |
//!  r1    +-----+-----+-----+-----+-----+          A Street
//!        |     |     ^     |     |     |
//!  r0    +=====+=====+=====+=====+=====+          Main Road (primary, 70)
//!       1 Ave 2 Ave 3 Ave 4 Ave 5 Ave 6 Ave
//! ```
//!
//! - Junction `(r, c)` has node id `1000 + 10 r + c`; streets are 200 m apart.
//! - 3 Avenue (column 2) is one-way north.
//! - No left turn from B Street eastbound into 4 Avenue northbound at (2, 3).
//! - Only straight on from D Street eastbound at (4, 1).
//! - A roundabout east of (3, 5), driven anticlockwise, with exits to C Street (west),
//!   North Road (north), East Road (east) and South Lane (south).
//! - A car park cut off from everything (drawn, not routed), a pedestrian street, a river,
//!   a park, a lake, the town's name and a fuel station.

use crate::build::{Area, Input, Line, Place, Restriction, Road};
use crate::format::kind;
use crate::geo::Pt;

/// South-west junction (0, 0).
pub const ORIGIN: (f64, f64) = (64.8000, -18.5000);
/// Street spacing in metres.
pub const STEP_M: f64 = 200.0;

/// A point `east` and `north` metres from the origin.
pub fn at(east: f64, north: f64) -> Pt {
    let lat = ORIGIN.0 + north / 111_194.93;
    let lon = ORIGIN.1 + east / (111_194.93 * ORIGIN.0.to_radians().cos());
    Pt::from_deg(lat, lon)
}

/// Junction (row, column) of the grid.
pub fn junction(r: u32, c: u32) -> Pt {
    at(f64::from(c) * STEP_M, f64::from(r) * STEP_M)
}

/// Node id of junction (row, column).
pub fn node_id(r: u32, c: u32) -> u64 {
    1000 + 10 * u64::from(r) + u64::from(c)
}

/// Centre of the roundabout.
pub fn roundabout_centre() -> Pt {
    at(5.0 * STEP_M + 240.0, 3.0 * STEP_M)
}

/// Node ids on the roundabout: west, south, east, north (the order it is driven).
pub const RB: [u64; 4] = [2000, 2001, 2002, 2003];

fn rb_pt(i: usize) -> Pt {
    let (e, n) = [(-30.0, 0.0), (0.0, -30.0), (30.0, 0.0), (0.0, 30.0)][i];
    at(5.0 * STEP_M + 240.0 + e, 3.0 * STEP_M + n)
}

/// The town.
pub fn town() -> Input {
    let mut inp = Input {
        name: "Testby".into(),
        built_unix: 1_798_000_000,
        data_unix: 1_797_000_000,
        min_component: 6,
        ..Input::default()
    };
    let mut way = 100u64;
    let mut road = |ids: Vec<u64>, pts: Vec<Pt>, class: u8, name: &str, f: &dyn Fn(&mut Road)| {
        way += 1;
        let mut r = Road {
            way_id: way,
            node_ids: ids,
            pts,
            class,
            name: name.to_string(),
            speed_kmh: 30,
            routable: true,
            ..Road::default()
        };
        f(&mut r);
        inp.roads.push(r);
        way
    };
    let streets = [
        "Main Road\u{1e}R1",
        "A Street",
        "B Street",
        "C Street",
        "D Street",
        "E Street",
    ];
    let avenues = [
        "1 Avenue", "2 Avenue", "3 Avenue", "4 Avenue", "5 Avenue", "6 Avenue",
    ];
    // Streets run east–west, one way per block (so restrictions name single blocks).
    let mut street_way = [[0u64; 5]; 6];
    for r in 0..6u32 {
        for c in 0..5u32 {
            let class = if r == 0 {
                kind::PRIMARY
            } else {
                kind::RESIDENTIAL
            };
            street_way[r as usize][c as usize] = road(
                vec![node_id(r, c), node_id(r, c + 1)],
                vec![junction(r, c), junction(r, c + 1)],
                class,
                streets[r as usize],
                &|x| {
                    if r == 0 {
                        x.speed_kmh = 63;
                        x.limit_kmh = 70;
                    }
                },
            );
        }
    }
    let mut avenue_way = [[0u64; 5]; 6];
    for c in 0..6u32 {
        for r in 0..5u32 {
            avenue_way[c as usize][r as usize] = road(
                vec![node_id(r, c), node_id(r + 1, c)],
                vec![junction(r, c), junction(r + 1, c)],
                kind::RESIDENTIAL,
                avenues[c as usize],
                &|x| {
                    if c == 2 {
                        x.oneway = 1;
                    }
                    x.limit_kmh = 30;
                },
            );
        }
    }
    // The roundabout and its arms.
    for i in 0..4 {
        road(
            vec![RB[i], RB[(i + 1) % 4]],
            vec![rb_pt(i), rb_pt((i + 1) % 4)],
            kind::TERTIARY,
            "",
            &|x| {
                x.roundabout = true;
                x.oneway = 1;
            },
        );
    }
    road(
        vec![node_id(3, 5), RB[0]],
        vec![junction(3, 5), rb_pt(0)],
        kind::RESIDENTIAL,
        "C Street",
        &|_| {},
    );
    road(
        vec![RB[2], 3000, 3001],
        vec![rb_pt(2), at(1500.0, 620.0), at(2400.0, 600.0)],
        kind::SECONDARY,
        "East Road\u{1e}R2",
        &|x| {
            x.speed_kmh = 60;
            x.limit_kmh = 80;
        },
    );
    road(
        vec![RB[3], 3010],
        vec![rb_pt(3), at(1240.0, 1100.0)],
        kind::RESIDENTIAL,
        "North Road",
        &|_| {},
    );
    road(
        vec![RB[1], 3020],
        vec![rb_pt(1), at(1240.0, 200.0)],
        kind::SERVICE,
        "South Lane",
        &|x| {
            x.speed_kmh = 15;
            x.restricted = true;
        },
    );
    // A car park nobody mapped the entrance of, and a pedestrian street.
    road(
        vec![4000, 4001, 4002],
        vec![at(300.0, -200.0), at(340.0, -200.0), at(340.0, -240.0)],
        kind::SERVICE,
        "",
        &|_| {},
    );
    road(
        vec![node_id(2, 0), 4010],
        vec![junction(2, 0), at(-150.0, 400.0)],
        kind::PEDESTRIAN,
        "Market Walk",
        &|x| {
            x.routable = false;
        },
    );

    inp.restrictions.push(Restriction {
        from_way: street_way[2][2],
        via_node: node_id(2, 3),
        to_way: avenue_way[3][2],
        only: false,
        turn: 1,
    });
    inp.restrictions.push(Restriction {
        from_way: street_way[4][0],
        via_node: node_id(4, 1),
        to_way: street_way[4][1],
        only: true,
        turn: 3,
    });

    inp.lines.push(Line {
        kind: kind::RIVER,
        pts: vec![
            at(-300.0, -120.0),
            at(400.0, -100.0),
            at(1100.0, -160.0),
            at(1800.0, -90.0),
        ],
        name: "Testá".into(),
    });
    inp.areas.push(Area {
        kind: kind::PARK,
        ring: vec![
            at(220.0, 220.0),
            at(380.0, 220.0),
            at(380.0, 380.0),
            at(220.0, 380.0),
        ],
        name: "Central Park".into(),
    });
    inp.areas.push(Area {
        kind: kind::WATER,
        ring: vec![
            at(1300.0, 800.0),
            at(1700.0, 760.0),
            at(1800.0, 1000.0),
            at(1400.0, 1080.0),
        ],
        name: "Testvatn".into(),
    });
    inp.places.push(Place {
        kind: kind::TOWN,
        pos: at(500.0, 500.0),
        name: "Testby".into(),
    });
    inp.places.push(Place {
        kind: kind::VILLAGE,
        pos: at(2400.0, 600.0),
        name: "Austurbær\u{1f}Austurby".into(),
    });
    inp.places.push(Place {
        kind: kind::POI,
        pos: at(620.0, 20.0),
        name: "Fuel Testby".into(),
    });
    inp
}

/// The town as a pack file.
pub fn town_pack() -> Vec<u8> {
    crate::build::write(&town()).0
}
