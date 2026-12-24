//! Packs and routes somebody damaged or wrote on purpose: every checksum right, the contents
//! wrong. Whatever the readers make of them, they return; they never panic, never take memory
//! or time without a limit.

use dtt_nav::build::reseal;
use dtt_nav::fixture;
use dtt_nav::format::sec;
use dtt_nav::geo::Pt;
use dtt_nav::matcher;
use dtt_nav::reader::Pack;
use dtt_nav::render::{self, Overlay, Theme, TileCache, View};
use dtt_nav::route::{self, OnEdge, Opts, Route};
use dtt_nav::search;
use dtt_nav::session::{self, Navigator};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Everything a camera or a phone does with a pack, on `file`.
fn exercise(file: Vec<u8>, rng: &mut Rng) {
    let Ok(mut p) = Pack::open(file, 16) else {
        return;
    };
    let _ = p.verify();
    let centre = fixture::junction(2, 2);
    let mut px = vec![0u8; 320 * 200 * 4];
    let mut cache = TileCache::new(256 << 10);
    for (mpp, up) in [(1.2, 0.0), (8.0, 77.0), (64.0, 200.0), (512.0, 0.0)] {
        let view = View {
            center: centre,
            m_per_px: mpp,
            up_deg: up,
            w: 320,
            h: 200,
            anchor: [160.0, 100.0],
        };
        if let Ok((labels, _)) = render::draw(
            &mut p,
            &mut cache,
            &view,
            Theme::Day,
            &Overlay::default(),
            &mut px,
        ) {
            render::place_labels(&labels, 320, 200, 10, |s, _| Some((s.len() as i32 * 9, 20)));
        }
    }
    let n = p.edge_count().max(1);
    let o = Opts {
        max_settled: 2000,
        ..Opts::default()
    };
    for _ in 0..4 {
        let at = fixture::at(rng.below(1200) as f64, rng.below(1200) as f64);
        let _ = matcher::snap(&mut p, at);
        let _ = matcher::road_at(&mut p, at, Some(90.0), None);
        let on = |rng: &mut Rng| OnEdge {
            edge: rng.below(n as usize) as u32,
            frac: 0.5,
        };
        let (a, b) = (on(rng), on(rng));
        if let Ok((r, _)) = route::route(&mut p, &[a], &[b], &o) {
            let _ = route::line(&mut p, &r);
            let _ = route::rejoin(&mut p, on(rng), &r, 0, &o);
            if let Ok(mut nav) = Navigator::start(&mut p, r, o) {
                for _ in 0..6 {
                    let _ = nav.fix(
                        &mut p,
                        fixture::at(rng.below(1200) as f64, 200.0),
                        Some(90.0),
                        10.0,
                    );
                }
            }
        }
    }
    if let Ok(s) = p.search_section() {
        search::search(&s, "street", Some(centre), 10);
    }
}

#[test]
fn damaged_contents_behind_right_checksums() {
    let good = fixture::town_pack();
    let sections = Pack::open(good.clone(), 16)
        .unwrap()
        .header
        .sections
        .clone();
    let mut rng = Rng(7);
    let mut opened = 0;
    for round in 0..600 {
        let mut bad = good.clone();
        // A few bytes in one section, or spread over the file; small changes and wild ones.
        let s = sections[rng.below(sections.len())];
        for _ in 0..1 + rng.below(6) {
            let at = if round % 3 == 0 || s.len == 0 || s.id == sec::PAGECRC {
                rng.below(bad.len())
            } else {
                s.off as usize + rng.below(s.len as usize)
            };
            bad[at] = match rng.below(4) {
                0 => 0xff,
                1 => 0,
                2 => bad[at].wrapping_add(1),
                _ => rng.next() as u8,
            };
        }
        if reseal(&mut bad).is_ok() {
            opened += usize::from(Pack::open(bad.clone(), 16).is_ok());
            exercise(bad, &mut rng);
        }
    }
    assert!(
        opened > 300,
        "the damage got past the checksums {opened} times"
    );
}

#[test]
fn cut_short_or_grown() {
    let good = fixture::town_pack();
    let mut rng = Rng(1);
    for n in [0, 1, 15, 16, 99, 100, 4096, 8191, 8192, good.len() - 1] {
        exercise(good[..n].to_vec(), &mut rng);
    }
    let mut long = good.clone();
    long.extend_from_slice(&[0; 8192]);
    assert!(Pack::open(long, 16).is_err());
}

#[test]
fn hostile_routes() {
    let mut p = Pack::open(fixture::town_pack(), 64).unwrap();
    let o = Opts::default();
    let n = p.edge_count();
    let mut rng = Rng(3);
    // Edge numbers from anywhere: out of range, not joined, the same edge for ever.
    for round in 0..300 {
        let len = 1 + rng.below(40);
        let edges: Vec<u32> = (0..len)
            .map(|_| match round % 3 {
                0 => rng.below(n as usize) as u32,
                1 => rng.next() as u32,
                _ => 5,
            })
            .collect();
        let r = Route {
            edges,
            start_frac: 0.2,
            end_frac: 0.8,
            ms: rng.next() as u32,
        };
        let bytes = session::encode(&p.header.id, &r);
        let (_, back) = session::decode(&bytes).unwrap();
        let _ = route::line(&mut p, &back);
        // One edge alone is a route; random edges do not join up.
        let joined = len == 1 && back.edges[0] < n;
        if !joined && (round % 3 != 0 || len > 3) {
            assert!(Navigator::start(&mut p, back, o).is_err(), "round {round}");
        }
    }
    // Bytes from anywhere.
    for _ in 0..2000 {
        let len = rng.below(200);
        let mut b: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        if b.len() >= 8 && rng.below(2) == 0 {
            b[..8].copy_from_slice(b"DTTRTE01");
        }
        assert!(session::decode(&b).is_none());
    }
    // A count that promises more edges than the camera takes, with a right checksum.
    let mut big = session::encode(
        &[0; 16],
        &Route {
            edges: vec![1; session::MAX_EDGES + 1],
            start_frac: 0.0,
            end_frac: 1.0,
            ms: 1,
        },
    );
    assert!(session::decode(&big).is_none());
    big.truncate(60);
    assert!(session::decode(&big).is_none());
    let _ = Pt::default();
}
