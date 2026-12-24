//! The pack as a file: what the builder writes, the reader reads back, and damage is caught.

use dtt_nav::fixture;
use dtt_nav::format::{Error, Name, PAGE, eflag, kind};
use dtt_nav::geo::{self, Pt};
use dtt_nav::reader::{Pack, Source};
use dtt_nav::render::{self, Overlay, Theme, TileCache, View};
use dtt_nav::tile::TileId;

#[test]
fn the_town_round_trips() {
    let file = fixture::town_pack();
    assert_eq!(file.len() % 4, 0);
    let mut p = Pack::open(file.clone(), 16).unwrap();
    assert_eq!(p.header.name, "Testby");
    assert_eq!(p.header.credit, "© OpenStreetMap contributors");
    assert_eq!(
        p.verify().unwrap(),
        p.header.sections.iter().map(|s| s.len).sum::<u64>()
    );
    // 36 grid junctions, 4 on the roundabout, 3 road ends; the car park is cut off.
    assert_eq!(p.node_count(), 43);
    // 30 street blocks and 25 avenue blocks both ways, 5 one-way blocks, 4 roundabout
    // pieces, 4 arms both ways.
    assert_eq!(p.edge_count(), 127);
    assert_eq!(p.restriction_count(), 2);
    // Every edge is consistent with its ends and its shape.
    let mut on_roundabout = 0;
    for e in 0..p.edge_count() {
        let ed = p.edge(e).unwrap();
        let (a, range) = p.node(ed.src).unwrap();
        assert!(range.contains(&e), "edge {e} is not in its source's range");
        let b = p.node(ed.dst).unwrap().0;
        let mut shape = Vec::new();
        p.shape(&ed, &mut shape).unwrap();
        assert_eq!((shape[0], *shape.last().unwrap()), (a, b));
        let len = geo::length_m(&shape);
        assert!(
            (len - ed.len_m()).abs() < 0.2,
            "edge {e}: {len} vs {}",
            ed.len_m()
        );
        on_roundabout += u32::from(ed.has(eflag::ROUNDABOUT));
    }
    assert_eq!(on_roundabout, 4);
    // East Road has a bend: both directions give the same line, reversed.
    let east: Vec<u32> = (0..p.edge_count())
        .filter(|e| {
            let ed = p.edge(*e).unwrap();
            Name::parse(&p.name(&ed).unwrap()).local == "East Road"
        })
        .collect();
    assert_eq!(east.len(), 2);
    let (mut s0, mut s1) = (Vec::new(), Vec::new());
    let (e0, e1) = (p.edge(east[0]).unwrap(), p.edge(east[1]).unwrap());
    p.shape(&e0, &mut s0).unwrap();
    p.shape(&e1, &mut s1).unwrap();
    assert_eq!(s0.len(), 3);
    s1.reverse();
    assert_eq!(s0, s1);
    assert_eq!(Name::parse(&p.name(&e0).unwrap()).reference, "R2");
    assert_eq!((e0.limit_kmh, e0.class), (80, kind::SECONDARY));
}

#[test]
fn cells_find_the_edges_near_a_point() {
    let mut p = Pack::open(fixture::town_pack(), 16).unwrap();
    let mut near = Vec::new();
    p.cell_edges(fixture::junction(2, 2), 0, 0, &mut near)
        .unwrap();
    assert!(!near.is_empty());
    let mut names = std::collections::BTreeSet::new();
    for e in &near {
        let ed = p.edge(*e).unwrap();
        names.insert(Name::parse(&p.name(&ed).unwrap()).local.to_string());
    }
    assert!(
        names.contains("B Street") && names.contains("3 Avenue"),
        "{names:?}"
    );
    // Far away: nothing, not an error.
    near.clear();
    p.cell_edges(Pt::from_deg(10.0, 10.0), 0, 0, &mut near)
        .unwrap();
    assert!(near.is_empty());
}

#[test]
fn tiles_hold_the_town() {
    let mut p = Pack::open(fixture::town_pack(), 16).unwrap();
    let mut names = std::collections::BTreeSet::new();
    let mut kinds = std::collections::BTreeSet::new();
    for dy in -1..=1i32 {
        for dx in -1..=2i32 {
            let c = fixture::at(500.0, 500.0);
            let id = TileId::of(
                0,
                Pt {
                    x: c.x + dx * 16384,
                    y: c.y + dy * 16384,
                },
            );
            if let Some(t) = p.tile(id).unwrap() {
                for f in &t.feats {
                    kinds.insert(f.kind);
                    if f.name != 0 {
                        names.insert(Name::parse(t.name(f)).local.to_string());
                    }
                }
            }
        }
    }
    for n in [
        "Main Road",
        "3 Avenue",
        "East Road",
        "Market Walk",
        "Testby",
        "Testá",
        "Central Park",
    ] {
        assert!(names.contains(n), "{n} missing: {names:?}");
    }
    for k in [
        kind::PRIMARY,
        kind::RESIDENTIAL,
        kind::SERVICE,
        kind::PEDESTRIAN,
        kind::RIVER,
        kind::PARK,
        kind::WATER,
        kind::TOWN,
    ] {
        assert!(kinds.contains(&k), "kind {k} missing");
    }
    // The town level keeps the main roads and the town's name, not the side streets.
    let t = p
        .tile(TileId::of(1, fixture::at(500.0, 500.0)))
        .unwrap()
        .unwrap();
    assert!(t.feats.iter().any(|f| f.kind == kind::PRIMARY));
    assert!(t.feats.iter().all(|f| f.kind != kind::RESIDENTIAL));
    assert!(
        p.tile(TileId::of(0, Pt::from_deg(10.0, 10.0)))
            .unwrap()
            .is_none()
    );
}

#[test]
fn damage_is_caught_before_it_is_used() {
    let file = fixture::town_pack();
    // Truncated, grown, wrong magic.
    assert!(Pack::open(file[..file.len() - 4].to_vec(), 16).is_err());
    let mut longer = file.clone();
    longer.push(0);
    assert!(Pack::open(longer, 16).is_err());
    let mut other = file.clone();
    other[0] = b'X';
    assert!(matches!(Pack::open(other, 16), Err(Error::Magic)));
    // One flipped bit anywhere in a data page: that page is refused, the rest still reads.
    let pages = file.len() / PAGE;
    let mut refused = 0;
    for page in 1..pages - 1 {
        let mut bad = file.clone();
        bad[page * PAGE + 17] ^= 0x04;
        let Ok(mut p) = Pack::open(bad, 16) else {
            refused += 1;
            continue;
        };
        let mut b = [0u8; 1];
        assert!(
            p.read((page * PAGE) as u64 + 100, &mut b).is_err(),
            "page {page} read despite damage"
        );
        refused += 1;
    }
    assert!(refused >= 5);
    // The whole-file check sees a flipped bit in any section.
    let good = Pack::open(file.clone(), 16).unwrap();
    for s in good.header.sections.clone() {
        if s.len == 0 {
            continue;
        }
        let mut bad = file.clone();
        bad[(s.off + s.len / 2) as usize] ^= 0x80;
        if let Ok(mut p) = Pack::open(bad, 16) {
            assert!(p.verify().is_err(), "section {} damaged unnoticed", s.id);
        }
    }
}

/// A source that counts what is asked of it.
struct Counting(Vec<u8>, std::rc::Rc<std::cell::Cell<u64>>);
impl Source for Counting {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.1.set(self.1.get() + buf.len() as u64);
        self.0.read_at(off, buf)
    }
}

#[test]
fn drawing_reads_little_and_is_the_same_every_time() {
    let read = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let file = fixture::town_pack();
    let total = file.len() as u64;
    let mut p = Pack::open(Counting(file, read.clone()), 8).unwrap();
    let mut cache = TileCache::new(256 * 1024);
    let view = View {
        center: fixture::junction(2, 2),
        m_per_px: 2.0,
        up_deg: 30.0,
        w: 896,
        h: 416,
        anchor: [448.0, 300.0],
    };
    let route = [
        fixture::junction(0, 0),
        fixture::junction(0, 3),
        fixture::junction(3, 3),
    ];
    let over = Overlay {
        route: &route,
        dest: Some(route[2]),
        car: Some((fixture::junction(1, 2), 90.0)),
    };
    let mut a = vec![0u8; 896 * 416 * 4];
    let (labels, st) = render::draw(&mut p, &mut cache, &view, Theme::Day, &over, &mut a).unwrap();
    assert!(st.features > 40 && st.segments > 60, "{st:?}");
    assert!(labels.iter().any(|l| l.name == "Testby"));
    assert!(
        labels
            .iter()
            .any(|l| Name::parse(&l.name).local == "B Street")
    );
    assert_eq!(labels[0].kind, kind::TOWN, "places come before roads");
    let after_first = read.get();
    let mut b = vec![0u8; 896 * 416 * 4];
    render::draw(&mut p, &mut cache, &view, Theme::Day, &over, &mut b).unwrap();
    assert_eq!(a, b);
    assert_eq!(
        read.get(),
        after_first,
        "the second frame reads nothing from the file"
    );
    assert!(after_first < total, "{after_first} of {total}");
    assert!(a.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    // Roads, route and car all left their colours.
    let has = |px: &[u8], rgb: [u8; 3]| px.as_chunks::<4>().0.iter().any(|p| p[..3] == rgb);
    for rgb in [[0x33, 0x77, 0xff], [0xee, 0x22, 0x22], [0xff, 0xff, 0xff]] {
        assert!(has(&a, rgb), "{rgb:x?} missing");
    }
    // Night is another picture with a black ground.
    render::draw(&mut p, &mut cache, &view, Theme::Night, &over, &mut b).unwrap();
    assert_ne!(a, b);
    let black = b
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[..3] == [0, 0, 0])
        .count();
    assert!(black > 896 * 416 / 2, "{black}");
    // Far from the pack: an empty picture, not an error.
    let far = View {
        center: Pt::from_deg(10.0, 10.0),
        ..view
    };
    let (l, st) = render::draw(
        &mut p,
        &mut cache,
        &far,
        Theme::Day,
        &Overlay::default(),
        &mut b,
    )
    .unwrap();
    assert!(l.is_empty() && st.features == 0);
}

#[test]
fn the_tile_cache_keeps_to_its_budget() {
    let mut p = Pack::open(fixture::town_pack(), 8).unwrap();
    let mut cache = TileCache::new(6 * 1024);
    let mut px = vec![0u8; 320 * 200 * 4];
    for i in 0..40 {
        let view = View {
            center: fixture::at(f64::from(i) * 60.0 - 200.0, 500.0),
            m_per_px: 1.2,
            up_deg: 0.0,
            w: 320,
            h: 200,
            anchor: [160.0, 100.0],
        };
        render::draw(
            &mut p,
            &mut cache,
            &view,
            Theme::Day,
            &Overlay::default(),
            &mut px,
        )
        .unwrap();
        // The newest tile may alone exceed a budget this small; never more than that.
        assert!(cache.used() <= 6 * 1024 + 4096, "{}", cache.used());
    }
    assert!(cache.decoded > 4);
}

/// The camera's source keeps no file open: with the file gone, a page that is not in the cache
/// cannot be read (an open file would still give it), and a file put in its place is refused.
#[test]
fn card_source_never_holds_the_file() {
    use dtt_nav::reader::{CardSource, Source as _};
    let dir = std::env::temp_dir().join(format!("dtt-nav-card-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("town.dttmap");
    let bytes = dtt_nav::fixture::town_pack();
    std::fs::write(&path, &bytes).unwrap();
    let mut src = CardSource::open(&path).unwrap();
    let mut head = [0u8; 16];
    src.read_at(0, &mut head).unwrap();
    assert_eq!(head, bytes[..16]);
    assert!(src.check().is_ok());

    std::fs::remove_file(&path).unwrap();
    assert!(src.read_at(0, &mut head).is_err());
    assert!(src.check().is_err());

    std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    assert!(src.read_at(0, &mut head).is_err(), "another file");
    assert!(src.check().is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
