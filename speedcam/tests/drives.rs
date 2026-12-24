//! Simulated drives past cameras that are, and are not, for the driver: which callouts sound.
//! Roads are drawn as (length, turn) pieces from a point in Luxembourg; the car follows them at
//! 2 Hz with GPS noise (position ±3 m, course ±1.5°), as the mux gives fixes in a cardv boot.

use speedcam::engine::{Callout, Engine, Fix};
use speedcam::geo::{norm360, travel};
use speedcam::index::Index;

use dtt_core::speedcams::{Camera, Kind, Layer, cell_key, cell_of};

const START: (f64, f64) = (49.75, 6.10);

/// A road: pieces of (metres, degrees it turns over them).
struct Road(Vec<(f64, f64)>);

impl Road {
    fn length(&self) -> f64 {
        self.0.iter().map(|p| p.0).sum()
    }

    /// Position and course `d` metres along it, starting north from START.
    fn at(&self, d: f64) -> ((f64, f64), f64) {
        let (mut pos, mut course, mut left) = (START, 0.0, d);
        for &(len, turn) in &self.0 {
            let mut piece = len;
            while piece > 0.0 {
                let step = piece.min(5.0);
                if left < step {
                    return (travel(pos.0, pos.1, course, left), course);
                }
                pos = travel(pos.0, pos.1, course + turn * step / len / 2.0, step);
                course = norm360(course + turn * step / len);
                left -= step;
                piece -= step;
            }
        }
        (pos, course)
    }

    /// A camera `d` metres along it and `side` metres to the right, watching `bearing`
    /// relative to the road there.
    fn camera(&self, d: f64, side: f64, bearing: Option<f64>, both: bool) -> Camera {
        let (p, course) = self.at(d);
        let (lat, lon) = travel(p.0, p.1, course + 90.0, side);
        Camera {
            lat_e7: (lat * 1e7).round() as i32,
            lon_e7: (lon * 1e7).round() as i32,
            kind: Kind::SpeedFixed,
            limit_kmh: Some(50),
            bearing_ddeg: bearing.map(|b| (norm360(course + b) * 10.0) as u16 % 3600),
            bidirectional: both,
            layer: Layer::Osm,
        }
    }
}

fn drive(road: &Road, cams: &[Camera], kmh: f64, overspeed: Option<f64>) -> Vec<(Callout, bool)> {
    let mut cams = cams.to_vec();
    cams.sort_by_key(|c| {
        let (r, col) = cell_of(c.lat_e7, c.lon_e7);
        cell_key(r, col)
    });
    let idx = Index::new(cams);
    let mut e = Engine::new();
    e.set_overspeed(overspeed);
    let v = kmh / 3.6;
    let mut noise = 0x9e37_79b9_7f4a_7c15u64;
    let mut rnd = || {
        noise ^= noise << 13;
        noise ^= noise >> 7;
        noise ^= noise << 17;
        (noise >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    };
    let mut said = vec![];
    let mut busy_until = 0.0;
    for i in 0..(road.length() / v / 0.5) as usize {
        let t = i as f64 * 0.5;
        let (p, course) = road.at(v * t);
        let p = travel(p.0, p.1, 90.0, rnd() * 3.0);
        let p = travel(p.0, p.1, 0.0, rnd() * 3.0);
        let fix = Fix {
            t,
            valid: true,
            lat: p.0,
            lon: p.1,
            speed_mps: v,
            course_deg: Some(norm360(course + rnd() * 1.5)),
        };
        let u = e.update(&idx, &fix, |_| true, (busy_until - t).max(0.0));
        if let Some(a) = u.announce {
            busy_until = t + 1.7;
            said.push((a.callout, a.over));
        }
    }
    said
}

/// The marks said, "early" as 1000.
fn marks(road: &Road, cam: Camera, kmh: f64) -> Vec<u32> {
    drive(road, &[cam], kmh, None)
        .into_iter()
        .map(|(c, _)| match c {
            Callout::Early { .. } => 1000,
            Callout::At(m) => m,
            Callout::Over => 0,
        })
        .collect()
}

const SPEEDS: [f64; 3] = [50.0, 90.0, 130.0];

fn straight() -> Road {
    Road(vec![(2500.0, 0.0)])
}

#[test]
fn on_our_road_every_callout() {
    for kmh in SPEEDS {
        for (b, both) in [
            (Some(0.0), false),
            (Some(0.0), true),
            (Some(180.0), true),
            (None, false),
        ] {
            for side in [0.0, 12.0, -20.0] {
                let m = marks(&straight(), straight().camera(1800.0, side, b, both), kmh);
                // 50 km/h is slow enough for the callouts alone.
                let want: &[u32] = if kmh > 60.0 {
                    &[1000, 200, 100, 10]
                } else {
                    &[200, 100, 10]
                };
                assert_eq!(m, want, "{kmh} km/h, bearing {b:?} both {both} side {side}");
            }
        }
    }
}

#[test]
fn the_other_direction_is_silent() {
    for kmh in SPEEDS {
        let m = marks(
            &straight(),
            straight().camera(1800.0, -15.0, Some(180.0), false),
            kmh,
        );
        assert!(m.is_empty(), "{kmh}: {m:?}");
    }
}

/// A camera 25 m down a crossing road. Known road: silent. Unknown: it cannot be told apart.
#[test]
fn a_crossing_road_is_silent_when_the_list_knows_the_road() {
    for kmh in SPEEDS {
        for (bearing, both) in [(90.0, false), (90.0, true), (270.0, true), (60.0, true)] {
            let m = marks(
                &straight(),
                straight().camera(1800.0, 25.0, Some(bearing), both),
                kmh,
            );
            assert!(m.is_empty(), "{kmh} {bearing} {both}: {m:?}");
        }
        let m = marks(
            &straight(),
            straight().camera(1800.0, 25.0, None, false),
            kmh,
        );
        assert!(m.contains(&200), "no bearing: announced");
    }
}

/// A camera beside a road parallel to ours, watching the same direction.
#[test]
fn a_parallel_road_40_m_away_is_silent_when_the_list_knows_the_road() {
    for kmh in SPEEDS {
        for both in [false, true] {
            for side in [45.0, -60.0, 90.0] {
                let m = marks(
                    &straight(),
                    straight().camera(1800.0, side, Some(0.0), both),
                    kmh,
                );
                assert!(m.is_empty(), "{kmh} km/h side {side}: {m:?}");
            }
        }
        // Without the bearing the early warning and the 200 m callout can sound.
        let m = marks(
            &straight(),
            straight().camera(1800.0, 45.0, None, false),
            kmh,
        );
        assert!(m.contains(&200), "{m:?}");
    }
}

/// Bends before the camera: the bearing does not make a camera on our own road disappear.
#[test]
fn a_bend_before_the_camera_keeps_what_it_had() {
    for (radius, turn, after) in [
        (300.0f64, 40.0f64, 60.0),
        (300.0, -40.0, 0.0),
        (600.0, 30.0, 150.0),
        (1200.0, -25.0, 0.0),
        (800.0, 60.0, 100.0),
    ] {
        let len = radius * turn.abs().to_radians();
        let road = Road(vec![(1500.0, 0.0), (len, turn), (after, 0.0), (400.0, 0.0)]);
        let at = 1500.0 + len + after;
        for kmh in [60.0, 90.0] {
            let without = marks(&road, road.camera(at, 5.0, None, false), kmh);
            let with = marks(&road, road.camera(at, 5.0, Some(0.0), false), kmh);
            assert_eq!(with, without, "R {radius}, {turn}°, {after} m, {kmh} km/h");
            assert!(with.contains(&100), "R {radius}, {turn}°: {with:?}");
        }
    }
}

/// An S-bend: the road ends up parallel to where it started, 60 m to the side.
#[test]
fn an_s_bend_before_the_camera_still_gets_its_callouts() {
    let road = Road(vec![
        (1500.0, 0.0),
        (150.0, 25.0),
        (150.0, -25.0),
        (700.0, 0.0),
    ]);
    let m = marks(&road, road.camera(1950.0, 5.0, Some(0.0), false), 80.0);
    assert!(m.contains(&100) && m.contains(&10), "{m:?}");
}

#[test]
fn too_fast_is_said_once_and_only_over_the_tolerance() {
    let road = straight();
    let cam = road.camera(1800.0, 5.0, Some(0.0), false);
    let overs = |kmh: f64, tol: Option<f64>| {
        let s = drive(&road, &[cam], kmh, tol);
        s.iter().filter(|x| x.1).count()
    };
    assert_eq!(overs(70.0, Some(5.0)), 1);
    assert_eq!(overs(130.0, Some(20.0)), 1);
    assert_eq!(overs(54.0, Some(5.0)), 0, "inside the tolerance");
    assert_eq!(overs(54.0, Some(0.0)), 1);
    assert_eq!(overs(49.0, Some(0.0)), 0);
    assert_eq!(overs(90.0, None), 0, "turned off");
    let no_limit = Camera {
        limit_kmh: None,
        ..cam
    };
    let s = drive(&road, &[no_limit], 130.0, Some(0.0));
    assert!(s.iter().all(|x| !x.1), "limit unknown: {s:?}");
}
