//! Writes a pack from roads, lines, areas and places. `tools/navpack` feeds it from an
//! OpenStreetMap extract; tests feed it made-up towns. Runs on a computer, never on the camera.

use crate::crc::{crc32, update};
use crate::format::{
    self, BIAS_X, BIAS_Y, CELL_SHIFT, Header, LEVELS, NO_SHAPE, PAGE, Section, TILE_UNITS, eflag,
    fflag, kind, sec,
};
use crate::geo::{self, Pt};
use crate::tile::{TileId, TileWriter};
use crate::varint::{put, put_i};
use std::collections::{BTreeMap, HashMap};

/// A road as mapped: one way.
#[derive(Clone, Debug, Default)]
pub struct Road {
    /// The way's id (turn restrictions refer to it).
    pub way_id: u64,
    /// Node ids along the way; ways that share an id meet there.
    pub node_ids: Vec<u64>,
    /// The same nodes' positions.
    pub pts: Vec<Pt>,
    /// Road class ([`kind`], 0–15).
    pub class: u8,
    /// Stored name ([`format::Name::join`]); empty if none.
    pub name: String,
    /// 0 both ways, 1 only along the way, -1 only against it.
    pub oneway: i8,
    /// Part of a roundabout.
    pub roundabout: bool,
    /// Slip road.
    pub link: bool,
    /// Toll.
    pub toll: bool,
    /// Tunnel.
    pub tunnel: bool,
    /// Bridge.
    pub bridge: bool,
    /// Speed a car makes here, km/h.
    pub speed_kmh: u8,
    /// Posted limit, km/h; 0 when the map does not say.
    pub limit_kmh: u8,
    /// Residents, destination, private.
    pub restricted: bool,
    /// A car may drive here (pedestrian streets are drawn only).
    pub routable: bool,
}

/// A railway or a water line.
#[derive(Clone, Debug, Default)]
pub struct Line {
    /// [`kind::RAIL`], [`kind::RIVER`], [`kind::STREAM`].
    pub kind: u8,
    /// Points.
    pub pts: Vec<Pt>,
    /// Name.
    pub name: String,
}

/// A filled area: one outer ring (holes are not cut).
#[derive(Clone, Debug, Default)]
pub struct Area {
    /// An area kind.
    pub kind: u8,
    /// The ring; first and last point need not repeat.
    pub ring: Vec<Pt>,
    /// Name.
    pub name: String,
}

/// A named place or point.
#[derive(Clone, Debug, Default)]
pub struct Place {
    /// A place kind, or [`kind::POI`].
    pub kind: u8,
    /// Where.
    pub pos: Pt,
    /// Stored name.
    pub name: String,
}

/// A turn restriction through one node.
#[derive(Clone, Copy, Debug, Default)]
pub struct Restriction {
    /// The way driven before the node.
    pub from_way: u64,
    /// The node.
    pub via_node: u64,
    /// The way after it.
    pub to_way: u64,
    /// `only_*` (every other way out is forbidden) rather than `no_*`.
    pub only: bool,
    /// Which turn it names: 0 unknown, 1 left, 2 right, 3 straight on, 4 U-turn. Used only
    /// when the `from` way runs through the node, to tell which side it is meant from.
    pub turn: u8,
}

/// Everything that goes into a pack.
#[derive(Clone, Debug, Default)]
pub struct Input {
    /// Region name.
    pub name: String,
    /// Build time, seconds since 1970.
    pub built_unix: u64,
    /// Date of the map data.
    pub data_unix: u64,
    /// Roads.
    pub roads: Vec<Road>,
    /// Rails and water lines.
    pub lines: Vec<Line>,
    /// Areas.
    pub areas: Vec<Area>,
    /// Places and named points.
    pub places: Vec<Place>,
    /// Turn restrictions.
    pub restrictions: Vec<Restriction>,
    /// Road networks smaller than this many junctions, cut off from the rest, are drawn but
    /// not routed (a car park mapped without its entrance). 0 keeps everything.
    pub min_component: usize,
}

/// What was written.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Tiles per level.
    pub tiles: [usize; 3],
    /// Bytes per section id.
    pub bytes: BTreeMap<u32, u64>,
    /// Graph nodes.
    pub nodes: usize,
    /// Directed edges.
    pub edges: usize,
    /// Restriction records.
    pub restrictions: usize,
    /// Road pieces left out of the graph as cut-off networks.
    pub dropped_pairs: usize,
    /// Search entries.
    pub search: usize,
    /// Kilometres of routable road (each road once).
    pub road_km: f64,
}

// ---------------------------------------------------------------- geometry helpers

/// Douglas–Peucker: keeps points more than `tol_m` off the simplified line.
pub fn simplify(pts: &[Pt], tol_m: f64) -> Vec<Pt> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        let (mut worst, mut at) = (tol_m, 0);
        for i in a + 1..b {
            let d = geo::project(pts[i], pts[a], pts[b]).0;
            if d > worst {
                worst = d;
                at = i;
            }
        }
        if at != 0 {
            keep[at] = true;
            stack.push((a, at));
            stack.push((at, b));
        }
    }
    pts.iter()
        .zip(&keep)
        .filter_map(|(p, k)| k.then_some(*p))
        .collect()
}

/// Area of a ring in square metres (absolute).
pub fn ring_area_m2(ring: &[Pt]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let c = geo::cos_lat(ring[0].y);
    let mut s = 0.0;
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        s += (f64::from(a.x) - f64::from(ring[0].x)) * c * (f64::from(b.y) - f64::from(ring[0].y))
            - (f64::from(b.x) - f64::from(ring[0].x)) * c * (f64::from(a.y) - f64::from(ring[0].y));
    }
    (s / 2.0).abs() * geo::M_PER_UDEG * geo::M_PER_UDEG
}

type P2 = [f64; 2];

/// Liang–Barsky: the part of `a`–`b` inside the box, as parameters along the segment.
fn clip_seg(a: P2, b: P2, lo: P2, hi: P2) -> Option<(f64, f64)> {
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for ax in 0..2 {
        let d = b[ax] - a[ax];
        for (p, q) in [(-d, a[ax] - lo[ax]), (d, hi[ax] - a[ax])] {
            if p == 0.0 {
                if q < 0.0 {
                    return None;
                }
            } else {
                let r = q / p;
                if p < 0.0 {
                    if r > t1 {
                        return None;
                    }
                    t0 = t0.max(r);
                } else {
                    if r < t0 {
                        return None;
                    }
                    t1 = t1.min(r);
                }
            }
        }
    }
    Some((t0, t1))
}

/// The pieces of a line inside a box.
fn clip_line(pts: &[P2], lo: P2, hi: P2) -> Vec<Vec<P2>> {
    let mut out: Vec<Vec<P2>> = Vec::new();
    let mut cur: Vec<P2> = Vec::new();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        match clip_seg(a, b, lo, hi) {
            Some((t0, t1)) => {
                let at = |t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
                if cur.is_empty() || t0 > 0.0 {
                    if cur.len() > 1 {
                        out.push(std::mem::take(&mut cur));
                    }
                    cur.clear();
                    cur.push(at(t0));
                }
                cur.push(at(t1));
                if t1 < 1.0 {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => {
                if cur.len() > 1 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
            }
        }
    }
    if cur.len() > 1 {
        out.push(cur);
    }
    out
}

/// Sutherland–Hodgman: a ring cut to a box.
fn clip_ring(ring: &[P2], lo: P2, hi: P2) -> Vec<P2> {
    let mut r = ring.to_vec();
    for (ax, bound, keep_greater) in [
        (0, lo[0], true),
        (0, hi[0], false),
        (1, lo[1], true),
        (1, hi[1], false),
    ] {
        if r.is_empty() {
            break;
        }
        let inside = |p: &P2| {
            if keep_greater {
                p[ax] >= bound
            } else {
                p[ax] <= bound
            }
        };
        let mut out = Vec::with_capacity(r.len() + 4);
        for i in 0..r.len() {
            let (a, b) = (r[i], r[(i + 1) % r.len()]);
            let (ia, ib) = (inside(&a), inside(&b));
            if ia != ib {
                let t = (bound - a[ax]) / (b[ax] - a[ax]);
                let mut x = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
                x[ax] = bound;
                if ia {
                    out.push(x);
                } else {
                    out.push(x);
                    out.push(b);
                    continue;
                }
            } else if ia {
                out.push(b);
            }
        }
        r = out;
    }
    r
}

fn biased(p: Pt) -> P2 {
    [
        (i64::from(p.x) + BIAS_X) as f64,
        (i64::from(p.y) + BIAS_Y) as f64,
    ]
}

/// The tiles a set of points touches at `level`.
fn tile_span(level: u8, pts: &[Pt]) -> (u32, u32, u32, u32) {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for p in pts {
        let t = TileId::of(level, *p);
        x0 = x0.min(t.tx);
        y0 = y0.min(t.ty);
        x1 = x1.max(t.tx);
        y1 = y1.max(t.ty);
    }
    (x0, y0, x1, y1)
}

fn quantize(level: u8, id: TileId, pts: &[P2]) -> Vec<[i32; 2]> {
    let (k, s) = LEVELS[level as usize];
    let ox = (i64::from(id.tx) << k) as f64;
    let oy = (i64::from(id.ty) << k) as f64;
    let unit = f64::from(1u32 << s);
    let mut out: Vec<[i32; 2]> = Vec::with_capacity(pts.len());
    for p in pts {
        let q = [
            (((p[0] - ox) / unit).round() as i32).clamp(0, TILE_UNITS),
            (((p[1] - oy) / unit).round() as i32).clamp(0, TILE_UNITS),
        ];
        if out.last() != Some(&q) {
            out.push(q);
        }
    }
    out
}

struct Tiles {
    level: u8,
    map: HashMap<TileId, TileWriter>,
}

impl Tiles {
    fn line(&mut self, kind: u8, flags: u8, name: &str, pts: &[Pt]) {
        if pts.len() < 2 {
            return;
        }
        let k = LEVELS[self.level as usize].0;
        let size = f64::from(1u32 << k);
        let b: Vec<P2> = pts.iter().map(|p| biased(*p)).collect();
        let (x0, y0, x1, y1) = tile_span(self.level, pts);
        for ty in y0..=y1 {
            for tx in x0..=x1 {
                let lo = [f64::from(tx) * size, f64::from(ty) * size];
                let hi = [lo[0] + size, lo[1] + size];
                let id = TileId {
                    level: self.level,
                    tx,
                    ty,
                };
                for piece in clip_line(&b, lo, hi) {
                    let q = quantize(self.level, id, &piece);
                    if q.len() >= 2 {
                        self.map.entry(id).or_default().add(kind, flags, name, q);
                    }
                }
            }
        }
    }

    fn area(&mut self, kind: u8, name: &str, ring: &[Pt]) {
        if ring.len() < 3 {
            return;
        }
        let k = LEVELS[self.level as usize].0;
        let size = f64::from(1u32 << k);
        let b: Vec<P2> = ring.iter().map(|p| biased(*p)).collect();
        let (x0, y0, x1, y1) = tile_span(self.level, ring);
        for ty in y0..=y1 {
            for tx in x0..=x1 {
                let lo = [f64::from(tx) * size, f64::from(ty) * size];
                let hi = [lo[0] + size, lo[1] + size];
                let id = TileId {
                    level: self.level,
                    tx,
                    ty,
                };
                let q = quantize(self.level, id, &clip_ring(&b, lo, hi));
                if q.len() >= 3 {
                    self.map.entry(id).or_default().add(kind, 0, name, q);
                }
            }
        }
    }

    fn point(&mut self, kind: u8, name: &str, p: Pt) {
        let id = TileId::of(self.level, p);
        let q = quantize(self.level, id, &[biased(p)]);
        self.map.entry(id).or_default().add(kind, 0, name, q);
    }

    /// Directory (`count`, then `key u64, offset u32, length u32` sorted by key) and blocks.
    fn encode(self) -> (Vec<u8>, usize) {
        let mut ids: Vec<TileId> = self.map.keys().copied().collect();
        ids.sort_by_key(|t| t.key());
        let n = ids.len();
        let mut dir = Vec::with_capacity(8 + n * 16);
        dir.extend_from_slice(&(n as u64).to_le_bytes());
        let mut blocks = Vec::new();
        let base = 8 + n * 16;
        let mut map = self.map;
        for id in ids {
            let b = map.remove(&id).unwrap().encode();
            dir.extend_from_slice(&id.key().to_le_bytes());
            dir.extend_from_slice(&((base + blocks.len()) as u32).to_le_bytes());
            dir.extend_from_slice(&(b.len() as u32).to_le_bytes());
            blocks.extend_from_slice(&b);
        }
        dir.extend_from_slice(&blocks);
        (dir, n)
    }
}

/// Simplification tolerance in metres per level.
const TOL_M: [f64; 3] = [0.6, 6.0, 50.0];
/// Smallest area drawn per level, square metres.
const MIN_AREA_M2: [f64; 3] = [150.0, 30_000.0, 3_000_000.0];

fn road_on_level(level: u8, r: &Road) -> bool {
    match level {
        0 => true,
        1 => r.class <= kind::TERTIARY,
        _ => r.class <= kind::PRIMARY && !r.link,
    }
}

fn build_tiles(inp: &Input, level: u8) -> (Vec<u8>, usize) {
    let mut t = Tiles {
        level,
        map: HashMap::new(),
    };
    let tol = TOL_M[level as usize];
    for a in &inp.areas {
        if ring_area_m2(&a.ring) < MIN_AREA_M2[level as usize] {
            continue;
        }
        let mut ring = a.ring.clone();
        if ring.first() == ring.last() {
            ring.pop();
        }
        let ring = simplify(&ring, tol);
        t.area(a.kind, if level == 0 { &a.name } else { "" }, &ring);
    }
    for l in &inp.lines {
        let on = match (level, l.kind) {
            (0, _) => true,
            (1, k) => k != kind::STREAM,
            (_, k) => k == kind::RIVER,
        };
        if on {
            t.line(
                l.kind,
                0,
                if level == 0 { &l.name } else { "" },
                &simplify(&l.pts, tol),
            );
        }
    }
    for r in &inp.roads {
        if !road_on_level(level, r) {
            continue;
        }
        let mut flags = 0;
        if r.tunnel {
            flags |= fflag::TUNNEL;
        }
        if r.bridge {
            flags |= fflag::BRIDGE;
        }
        if r.oneway != 0 {
            flags |= fflag::ONEWAY;
        }
        if r.link {
            flags |= fflag::LINK;
        }
        t.line(r.class, flags, &r.name, &simplify(&r.pts, tol));
    }
    for p in &inp.places {
        let on = match level {
            0 => kind::is_place(p.kind),
            1 => (kind::CITY..=kind::SUBURB).contains(&p.kind),
            _ => p.kind == kind::CITY || p.kind == kind::TOWN,
        };
        if on {
            t.point(p.kind, &p.name, p.pos);
        }
    }
    t.encode()
}

// ---------------------------------------------------------------- graph

struct Pair {
    a: u32,
    b: u32,
    mid: Vec<Pt>,
    len_dm: u32,
    road: u32,
}

fn find(uf: &mut [u32], mut i: u32) -> u32 {
    while uf[i as usize] != i {
        uf[i as usize] = uf[uf[i as usize] as usize];
        i = uf[i as usize];
    }
    i
}

/// Interleaves the bits of a position, so sorting by it keeps neighbours together.
fn morton(p: Pt) -> u64 {
    fn spread(v: u32) -> u64 {
        let mut x = u64::from(v);
        x = (x | (x << 16)) & 0x0000_ffff_0000_ffff;
        x = (x | (x << 8)) & 0x00ff_00ff_00ff_00ff;
        x = (x | (x << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
        x = (x | (x << 2)) & 0x3333_3333_3333_3333;
        (x | (x << 1)) & 0x5555_5555_5555_5555
    }
    spread((i64::from(p.x) + BIAS_X) as u32) | (spread((i64::from(p.y) + BIAS_Y) as u32) << 1)
}

struct Graph {
    nodes: Vec<u8>,
    edges: Vec<u8>,
    shapes: Vec<u8>,
    names: Vec<u8>,
    restr: Vec<u8>,
    cells: Vec<u8>,
    n_nodes: usize,
    n_edges: usize,
    n_restr: usize,
    dropped: usize,
    road_km: f64,
}

fn build_graph(inp: &Input) -> Graph {
    // Which nodes are junctions: shared by two ways, an end of a way, or the node of a
    // restriction.
    let mut uses: HashMap<u64, u8> = HashMap::new();
    for r in inp
        .roads
        .iter()
        .filter(|r| r.routable && r.node_ids.len() >= 2)
    {
        for (i, id) in r.node_ids.iter().enumerate() {
            let end = i == 0 || i == r.node_ids.len() - 1;
            let u = uses.entry(*id).or_default();
            *u = u.saturating_add(if end { 2 } else { 1 });
        }
    }
    for x in &inp.restrictions {
        if let Some(u) = uses.get_mut(&x.via_node) {
            *u = u.saturating_add(2);
        }
    }
    let mut node_ix: HashMap<u64, u32> = HashMap::new();
    let mut node_pt: Vec<Pt> = Vec::new();
    let mut synthetic = u64::MAX;
    let mut pairs: Vec<Pair> = Vec::new();
    let mut ix = |id: u64, p: Pt, node_pt: &mut Vec<Pt>| -> u32 {
        *node_ix.entry(id).or_insert_with(|| {
            node_pt.push(p);
            node_pt.len() as u32 - 1
        })
    };
    for (ri, r) in inp.roads.iter().enumerate() {
        if !r.routable || r.node_ids.len() < 2 || r.node_ids.len() != r.pts.len() {
            continue;
        }
        let mut start = 0;
        for i in 1..r.node_ids.len() {
            if uses.get(&r.node_ids[i]).copied().unwrap_or(0) < 2 {
                continue;
            }
            let seg = &r.pts[start..=i];
            let (ia, ib) = (r.node_ids[start], r.node_ids[i]);
            start = i;
            let len = geo::length_m(seg);
            if ia == ib {
                // A loop back to the same junction: cut in the middle, so that every edge
                // has two different ends.
                if seg.len() < 4 {
                    continue;
                }
                let m = seg.len() / 2;
                synthetic -= 1;
                let a = ix(ia, seg[0], &mut node_pt);
                let mid = ix(synthetic, seg[m], &mut node_pt);
                for (s, (x, y)) in [(&seg[..=m], (a, mid)), (&seg[m..], (mid, a))] {
                    pairs.push(Pair {
                        a: x,
                        b: y,
                        mid: s[1..s.len() - 1].to_vec(),
                        len_dm: (geo::length_m(s) * 10.0).round().max(1.0) as u32,
                        road: ri as u32,
                    });
                }
                continue;
            }
            let a = ix(ia, seg[0], &mut node_pt);
            let b = ix(ib, seg[seg.len() - 1], &mut node_pt);
            pairs.push(Pair {
                a,
                b,
                mid: seg[1..seg.len() - 1].to_vec(),
                len_dm: (len * 10.0).round().max(1.0) as u32,
                road: ri as u32,
            });
        }
    }
    // Cut-off networks.
    let n = node_pt.len();
    let mut uf: Vec<u32> = (0..n as u32).collect();
    for p in &pairs {
        let (x, y) = (find(&mut uf, p.a), find(&mut uf, p.b));
        if x != y {
            uf[x as usize] = y;
        }
    }
    let mut size = vec![0usize; n];
    for i in 0..n as u32 {
        size[find(&mut uf, i) as usize] += 1;
    }
    let largest = size.iter().copied().max().unwrap_or(0);
    let keep_node: Vec<bool> = (0..n as u32)
        .map(|i| {
            let s = size[find(&mut uf, i) as usize];
            s >= inp.min_component || s == largest
        })
        .collect();
    let before = pairs.len();
    pairs.retain(|p| keep_node[p.a as usize]);
    let dropped = before - pairs.len();
    // Junctions in spatial order.
    let mut order: Vec<u32> = (0..n as u32).filter(|i| keep_node[*i as usize]).collect();
    order.sort_by_key(|i| morton(node_pt[*i as usize]));
    let mut new_ix = vec![u32::MAX; n];
    for (new, old) in order.iter().enumerate() {
        new_ix[*old as usize] = new as u32;
    }
    let pts: Vec<Pt> = order.iter().map(|i| node_pt[*i as usize]).collect();
    for p in &mut pairs {
        p.a = new_ix[p.a as usize];
        p.b = new_ix[p.b as usize];
    }
    let via_ix: HashMap<u64, u32> = node_ix
        .iter()
        .filter(|(_, i)| new_ix[**i as usize] != u32::MAX)
        .map(|(id, i)| (*id, new_ix[*i as usize]))
        .collect();

    // Shapes and names.
    let mut shapes = Vec::new();
    let mut shape_at = Vec::with_capacity(pairs.len());
    for p in &pairs {
        if p.mid.is_empty() {
            shape_at.push(NO_SHAPE);
            continue;
        }
        shape_at.push(shapes.len() as u32);
        put(&mut shapes, p.mid.len() as u64);
        let mut prev = pts[p.a as usize];
        for q in &p.mid {
            put_i(&mut shapes, i64::from(q.x) - i64::from(prev.x));
            put_i(&mut shapes, i64::from(q.y) - i64::from(prev.y));
            prev = *q;
        }
    }
    let mut names = vec![0u8];
    let mut name_at: HashMap<&str, u32> = HashMap::new();
    name_at.insert("", 0);
    // Directed edges, by source.
    struct D {
        src: u32,
        dst: u32,
        pair: u32,
        rev: bool,
    }
    let mut ds: Vec<D> = Vec::new();
    let mut road_km = 0.0;
    for (pi, p) in pairs.iter().enumerate() {
        let r = &inp.roads[p.road as usize];
        road_km += f64::from(p.len_dm) / 10_000.0;
        if r.oneway >= 0 {
            ds.push(D {
                src: p.a,
                dst: p.b,
                pair: pi as u32,
                rev: false,
            });
        }
        if r.oneway <= 0 {
            ds.push(D {
                src: p.b,
                dst: p.a,
                pair: pi as u32,
                rev: true,
            });
        }
    }
    ds.sort_by_key(|d| (d.src, d.dst, d.pair));
    let mut first = vec![0u32; pts.len() + 1];
    for d in &ds {
        first[d.src as usize + 1] += 1;
    }
    for i in 0..pts.len() {
        first[i + 1] += first[i];
    }
    // Restrictions: (way, node) to the edges of that way arriving at and leaving the node.
    let mut arriving: HashMap<(u64, u32), Vec<u32>> = HashMap::new();
    let mut leaving: HashMap<(u64, u32), Vec<u32>> = HashMap::new();
    for (e, d) in ds.iter().enumerate() {
        let w = inp.roads[pairs[d.pair as usize].road as usize].way_id;
        arriving.entry((w, d.dst)).or_default().push(e as u32);
        leaving.entry((w, d.src)).or_default().push(e as u32);
    }
    let mut restr: Vec<(u32, u32, u32)> = Vec::new();
    for x in &inp.restrictions {
        let Some(&via) = via_ix.get(&x.via_node) else {
            continue;
        };
        let (Some(from), Some(to)) = (
            arriving.get(&(x.from_way, via)),
            leaving.get(&(x.to_way, via)),
        ) else {
            continue;
        };
        // Bearing at which a directed edge arrives at (`end`) or leaves its junction.
        let bearing = |e: u32, end: bool| -> f64 {
            let d = &ds[e as usize];
            let p = &pairs[d.pair as usize];
            let (a, b) = (pts[p.a as usize], pts[p.b as usize]);
            let (first, last) = (
                p.mid.first().copied().unwrap_or(b),
                p.mid.last().copied().unwrap_or(a),
            );
            match (d.rev, end) {
                (false, false) => geo::bearing_deg(a, first),
                (false, true) => geo::bearing_deg(last, b),
                (true, false) => geo::bearing_deg(b, last),
                (true, true) => geo::bearing_deg(first, a),
            }
        };
        for f in from {
            for t in to {
                if from.len() > 1 && x.turn != 0 {
                    // The way runs through the node: keep the side the turn's name fits.
                    let a = geo::angle_diff(bearing(*f, true), bearing(*t, false));
                    let fits = match x.turn {
                        1 => a < -20.0 && a > -160.0,
                        2 => a > 20.0 && a < 160.0,
                        3 => a.abs() < 45.0,
                        _ => a.abs() > 135.0,
                    };
                    if !fits {
                        continue;
                    }
                }
                restr.push((*f, *t, u32::from(x.only)));
            }
        }
    }
    restr.sort_unstable();
    restr.dedup();
    let mut has_restr = vec![false; ds.len()];
    for r in &restr {
        has_restr[r.0 as usize] = true;
    }

    let mut nodes = Vec::with_capacity((pts.len() + 1) * 12);
    for (i, p) in pts.iter().enumerate() {
        nodes.extend_from_slice(&p.y.to_le_bytes());
        nodes.extend_from_slice(&p.x.to_le_bytes());
        nodes.extend_from_slice(&first[i].to_le_bytes());
    }
    nodes.extend_from_slice(&0i32.to_le_bytes());
    nodes.extend_from_slice(&0i32.to_le_bytes());
    nodes.extend_from_slice(&(ds.len() as u32).to_le_bytes());

    let mut edges = Vec::with_capacity(ds.len() * 24);
    for (e, d) in ds.iter().enumerate() {
        let p = &pairs[d.pair as usize];
        let r = &inp.roads[p.road as usize];
        let name = match name_at.get(r.name.as_str()) {
            Some(&o) => o,
            None => {
                let o = names.len() as u32;
                put(&mut names, r.name.len() as u64);
                names.extend_from_slice(r.name.as_bytes());
                name_at.insert(r.name.as_str(), o);
                o
            }
        };
        let mut fl = 0u8;
        for (on, bit) in [
            (r.roundabout, eflag::ROUNDABOUT),
            (r.link, eflag::LINK),
            (r.toll, eflag::TOLL),
            (r.tunnel, eflag::TUNNEL),
            (d.rev, eflag::REVERSED),
            (r.class == kind::FERRY, eflag::FERRY),
            (r.restricted, eflag::RESTRICTED),
            (has_restr[e], eflag::HAS_RESTR),
        ] {
            if on {
                fl |= bit;
            }
        }
        edges.extend_from_slice(&d.src.to_le_bytes());
        edges.extend_from_slice(&d.dst.to_le_bytes());
        edges.extend_from_slice(&p.len_dm.to_le_bytes());
        edges.extend_from_slice(&shape_at[d.pair as usize].to_le_bytes());
        edges.extend_from_slice(&name.to_le_bytes());
        edges.extend_from_slice(&[r.speed_kmh.max(1), r.limit_kmh, r.class, fl]);
    }
    let mut rb = Vec::with_capacity(restr.len() * 12);
    for (f, t, k) in &restr {
        rb.extend_from_slice(&f.to_le_bytes());
        rb.extend_from_slice(&t.to_le_bytes());
        rb.extend_from_slice(&k.to_le_bytes());
    }

    // Cells: every cell an edge's shape passes through lists the edge.
    let mut cell_edges: Vec<(u64, u32)> = Vec::new();
    let cell = |p: Pt| -> (i64, i64) {
        (
            (i64::from(p.x) + BIAS_X) >> CELL_SHIFT,
            (i64::from(p.y) + BIAS_Y) >> CELL_SHIFT,
        )
    };
    let step = f64::from(1u32 << CELL_SHIFT) / 4.0;
    for (e, d) in ds.iter().enumerate() {
        let p = &pairs[d.pair as usize];
        let mut line = Vec::with_capacity(p.mid.len() + 2);
        line.push(pts[p.a as usize]);
        line.extend_from_slice(&p.mid);
        line.push(pts[p.b as usize]);
        let mut last = (i64::MIN, i64::MIN);
        let mut mine: Vec<(i64, i64)> = Vec::new();
        for w in line.windows(2) {
            let dx = f64::from(w[1].x) - f64::from(w[0].x);
            let dy = f64::from(w[1].y) - f64::from(w[0].y);
            let n = (dx.abs().max(dy.abs()) / step).ceil().max(1.0) as u32;
            for i in 0..=n {
                let c = cell(geo::lerp(w[0], w[1], f64::from(i) / f64::from(n)));
                if c != last {
                    last = c;
                    if !mine.contains(&c) {
                        mine.push(c);
                    }
                }
            }
        }
        for (cx, cy) in mine {
            cell_edges.push((((cy as u64) << 32) | cx as u64, e as u32));
        }
    }
    cell_edges.sort_unstable();
    let mut keys: Vec<(u64, u32)> = Vec::new();
    for (i, (k, _)) in cell_edges.iter().enumerate() {
        if keys.last().map(|l| l.0) != Some(*k) {
            keys.push((*k, i as u32));
        }
    }
    let mut cells = Vec::with_capacity(8 + keys.len() * 12 + 12 + cell_edges.len() * 4);
    cells.extend_from_slice(&(keys.len() as u64).to_le_bytes());
    for (k, at) in &keys {
        cells.extend_from_slice(&k.to_le_bytes());
        cells.extend_from_slice(&at.to_le_bytes());
    }
    cells.extend_from_slice(&u64::MAX.to_le_bytes());
    cells.extend_from_slice(&(cell_edges.len() as u32).to_le_bytes());
    for (_, e) in &cell_edges {
        cells.extend_from_slice(&e.to_le_bytes());
    }

    Graph {
        nodes,
        edges,
        shapes,
        names,
        restr: rb,
        cells,
        n_nodes: pts.len(),
        n_edges: ds.len(),
        n_restr: restr.len(),
        dropped,
        road_km,
    }
}

// ---------------------------------------------------------------- search index

/// A place for context: position, record offset, kind.
type PlaceAt = (Pt, u32, u8);

/// `count`, then records: `u8 kind, i32 x, i32 y, varint context, varint length, name`.
/// `context` is 1 + the byte offset (after the count) of the place the entry lies in, or 0.
fn build_search(inp: &Input) -> (Vec<u8>, usize) {
    let mut b = Vec::new();
    let mut count = 0u32;
    // Places first; a coarse grid finds the nearest for streets and points.
    let grid = |p: Pt| (p.x.div_euclid(100_000), p.y.div_euclid(100_000));
    let mut by_cell: HashMap<(i32, i32), Vec<PlaceAt>> = HashMap::new();
    let mut places: Vec<&Place> = inp
        .places
        .iter()
        .filter(|p| kind::is_place(p.kind) && !p.name.is_empty())
        .collect();
    places.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
    let mut rec = |b: &mut Vec<u8>, kind: u8, p: Pt, ctx: u32, name: &str| -> u32 {
        let at = b.len() as u32;
        b.push(kind);
        b.extend_from_slice(&p.x.to_le_bytes());
        b.extend_from_slice(&p.y.to_le_bytes());
        put(b, u64::from(ctx));
        put(b, name.len() as u64);
        b.extend_from_slice(name.as_bytes());
        count += 1;
        at
    };
    for p in &places {
        let at = rec(&mut b, p.kind, p.pos, 0, &p.name);
        if p.kind <= kind::SUBURB {
            by_cell
                .entry(grid(p.pos))
                .or_default()
                .push((p.pos, at, p.kind));
        }
    }
    let context = |p: Pt| -> u32 {
        let (gx, gy) = grid(p);
        let mut best = (f64::MAX, 0u32);
        for dy in -1..=1 {
            for dx in -1..=1 {
                for (q, at, k) in by_cell.get(&(gx + dx, gy + dy)).map_or(&[][..], |v| v) {
                    // A city reaches further than a village.
                    let reach = match *k {
                        kind::CITY => 0.4,
                        kind::TOWN => 0.7,
                        _ => 1.0,
                    };
                    let d = geo::dist_m(p, *q) * reach;
                    if d < best.0 && d < 12_000.0 {
                        best = (d, at + 1);
                    }
                }
            }
        }
        best.1
    };
    // Streets: one entry per name and neighbourhood (about 2 km), at the piece nearest its middle.
    let mut streets: HashMap<(&str, i32, i32), (Pt, u32)> = HashMap::new();
    for r in &inp.roads {
        let n = format::Name::parse(&r.name);
        if n.local.is_empty() || r.pts.is_empty() {
            continue;
        }
        let mid = r.pts[r.pts.len() / 2];
        let key = (
            r.name.as_str(),
            mid.x.div_euclid(20_000),
            mid.y.div_euclid(20_000),
        );
        let e = streets.entry(key).or_insert((mid, 0));
        if r.pts.len() as u32 > e.1 {
            *e = (mid, r.pts.len() as u32);
        }
    }
    let mut streets: Vec<(&str, Pt)> = streets.into_iter().map(|(k, v)| (k.0, v.0)).collect();
    streets.sort();
    for (name, p) in streets {
        // The road number is not part of a street's search name.
        let n = format::Name::parse(name);
        let stored = format::Name::join(n.local, n.latin, "");
        rec(&mut b, kind::STREET, p, context(p), &stored);
    }
    let mut pois: Vec<&Place> = inp
        .places
        .iter()
        .filter(|p| p.kind == kind::POI && !p.name.is_empty())
        .collect();
    pois.sort_by(|a, b| (&a.name, a.pos).cmp(&(&b.name, b.pos)));
    for p in pois {
        rec(&mut b, kind::POI, p.pos, context(p.pos), &p.name);
    }
    let mut out = Vec::with_capacity(b.len() + 4);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&b);
    (out, count as usize)
}

// ---------------------------------------------------------------- file

/// Builds the pack file.
pub fn write(inp: &Input) -> (Vec<u8>, Stats) {
    let mut stats = Stats::default();
    let mut sections: Vec<(u32, Vec<u8>)> = Vec::new();
    for level in 0..3u8 {
        let (b, n) = build_tiles(inp, level);
        stats.tiles[level as usize] = n;
        sections.push((sec::TILES0 + u32::from(level), b));
    }
    let g = build_graph(inp);
    stats.nodes = g.n_nodes;
    stats.edges = g.n_edges;
    stats.restrictions = g.n_restr;
    stats.dropped_pairs = g.dropped;
    stats.road_km = g.road_km;
    sections.push((sec::NODES, g.nodes));
    sections.push((sec::EDGES, g.edges));
    sections.push((sec::SHAPES, g.shapes));
    sections.push((sec::NAMES, g.names));
    sections.push((sec::RESTR, g.restr));
    sections.push((sec::CELLS, g.cells));
    let (s, n) = build_search(inp);
    stats.search = n;
    sections.push((sec::SEARCH, s));

    let mut min = Pt {
        x: i32::MAX,
        y: i32::MAX,
    };
    let mut max = Pt {
        x: i32::MIN,
        y: i32::MIN,
    };
    let mut see = |p: &Pt| {
        min.x = min.x.min(p.x);
        min.y = min.y.min(p.y);
        max.x = max.x.max(p.x);
        max.y = max.y.max(p.y);
    };
    inp.roads.iter().flat_map(|r| &r.pts).for_each(&mut see);
    inp.areas.iter().flat_map(|a| &a.ring).for_each(&mut see);
    inp.places.iter().map(|p| &p.pos).for_each(&mut see);
    if min.x > max.x {
        min = Pt::default();
        max = Pt::default();
    }

    let mut file = vec![0u8; PAGE];
    let mut table = Vec::new();
    let mut id_crc = [0u32; 4];
    for (id, b) in &sections {
        let off = file.len() as u64;
        let crc = crc32(b);
        stats.bytes.insert(*id, b.len() as u64);
        table.push(Section {
            id: *id,
            off,
            len: b.len() as u64,
            crc,
        });
        for (i, c) in id_crc.iter_mut().enumerate() {
            *c = update(
                *c ^ (i as u32).wrapping_mul(0x9e37_79b9),
                &crc.to_le_bytes(),
            );
            *c = update(*c, &(b.len() as u64).to_le_bytes());
        }
        file.extend_from_slice(b);
        file.resize(file.len().div_ceil(PAGE) * PAGE, 0);
    }
    let crc_off = file.len();
    let n_pages = crc_off / PAGE;
    let crc_len = n_pages * 4;
    let mut h = Header {
        version: format::VERSION,
        min,
        max,
        id: [0; 16],
        built_unix: inp.built_unix,
        data_unix: inp.data_unix,
        file_len: (crc_off + crc_len) as u64,
        sections: table,
        name: inp.name.clone(),
        credit: format::CREDIT.to_string(),
    };
    for (i, c) in id_crc.iter().enumerate() {
        let c = update(*c, &inp.built_unix.to_le_bytes());
        let c = update(c, inp.name.as_bytes());
        h.id[i * 4..i * 4 + 4].copy_from_slice(&c.to_le_bytes());
    }
    // The page table's own CRC is in the header, which is in page 0, which the table covers:
    // page 0's entry is left zero (the header checks itself).
    let mut pc = Vec::with_capacity(crc_len);
    pc.extend_from_slice(&0u32.to_le_bytes());
    for p in 1..n_pages {
        pc.extend_from_slice(&crc32(&file[p * PAGE..(p + 1) * PAGE]).to_le_bytes());
    }
    h.sections.push(Section {
        id: sec::PAGECRC,
        off: crc_off as u64,
        len: crc_len as u64,
        crc: crc32(&pc),
    });
    stats.bytes.insert(sec::PAGECRC, crc_len as u64);
    let hb = h.encode();
    assert!(hb.len() <= PAGE, "header larger than a page");
    file[..hb.len()].copy_from_slice(&hb);
    file.extend_from_slice(&pc);
    (file, stats)
}

/// Recomputes every checksum of a pack file after its contents were changed, so the change
/// reaches the code behind the checksums. For tests of how readers take damaged contents: a
/// file somebody wrote on purpose has right checksums.
pub fn reseal(file: &mut [u8]) -> Result<(), format::Error> {
    let len = Header::probe(
        file.get(..format::HEADER_PROBE)
            .ok_or(format::Error::Magic)?,
    )?;
    let mut h = Header::decode(file.get(..len).ok_or(format::Error::Magic)?)?;
    let bad = format::Error::Corrupt("section outside the file");
    let mut pages = None;
    for s in &mut h.sections {
        let (a, b) = (s.off as usize, (s.off + s.len) as usize);
        if s.id == sec::PAGECRC {
            pages = Some((a, b));
            continue;
        }
        s.crc = crc32(file.get(a..b).ok_or(bad.clone())?);
    }
    let hb = h.encode();
    if hb.len() != len {
        return Err(format::Error::Corrupt("header length"));
    }
    file[..len].copy_from_slice(&hb);
    if let Some((a, b)) = pages {
        for p in 1..(b - a) / 4 {
            let c = crc32(file.get(p * PAGE..(p + 1) * PAGE).ok_or(bad.clone())?);
            file[a + p * 4..a + p * 4 + 4].copy_from_slice(&c.to_le_bytes());
        }
        let c = crc32(&file[a..b]);
        if let Some(s) = h.sections.iter_mut().find(|s| s.id == sec::PAGECRC) {
            s.crc = c;
        }
        file[..len].copy_from_slice(&h.encode());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simplify_keeps_corners() {
        let p = |x: i32, y: i32| Pt { x, y };
        let line = [p(0, 0), p(100, 1), p(200, 0), p(200, 1000), p(201, 2000)];
        let s = simplify(&line, 5.0);
        assert_eq!(s, [p(0, 0), p(200, 0), p(201, 2000)]);
        assert_eq!(simplify(&line[..2], 5.0).len(), 2);
    }

    #[test]
    fn clipping() {
        let lo = [0.0, 0.0];
        let hi = [10.0, 10.0];
        // Crosses, leaves, comes back.
        let l = [
            [-5.0, 5.0],
            [5.0, 5.0],
            [15.0, 5.0],
            [15.0, 8.0],
            [5.0, 8.0],
        ];
        let c = clip_line(&l, lo, hi);
        assert_eq!(
            c,
            vec![
                vec![[0.0, 5.0], [5.0, 5.0], [10.0, 5.0]],
                vec![[10.0, 8.0], [5.0, 8.0]]
            ]
        );
        assert!(clip_line(&[[20.0, 0.0], [30.0, 5.0]], lo, hi).is_empty());
        let r = clip_ring(
            &[[-5.0, -5.0], [5.0, -5.0], [5.0, 5.0], [-5.0, 5.0]],
            lo,
            hi,
        );
        let area: f64 = (0..r.len())
            .map(|i| {
                let (a, b) = (r[i], r[(i + 1) % r.len()]);
                a[0] * b[1] - b[0] * a[1]
            })
            .sum::<f64>()
            / 2.0;
        assert!((area.abs() - 25.0).abs() < 1e-9, "{r:?}");
    }

    #[test]
    fn area_of_a_square() {
        // 0.001° × 0.001° at the equator: about 111.2 m a side.
        let p = |x: i32, y: i32| Pt { x, y };
        let a = ring_area_m2(&[p(0, 0), p(1000, 0), p(1000, 1000), p(0, 1000)]);
        assert!((a - 12_364.0).abs() < 20.0, "{a}");
    }
}
