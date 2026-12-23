//! `route` and `route-check`: routes on a pack, and the proof that they are right.

use crate::{Res, latlon, open, opt, parse, write_png};
use dtt_nav::format::{Name, eflag};
use dtt_nav::geo::{self, Pt};
use dtt_nav::guide::{self, Turn};
use dtt_nav::matcher;
use dtt_nav::reader::{Edge, FileSource, Pack};
use dtt_nav::render::{self, Overlay, Theme, TileCache, View};
use dtt_nav::route::{self, Fail, OnEdge, Opts, Route};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::time::Instant;

fn turn_text(t: Turn) -> String {
    match t {
        Turn::Depart => "start".into(),
        Turn::SlightLeft => "bear left".into(),
        Turn::Left => "turn left".into(),
        Turn::SharpLeft => "sharp left".into(),
        Turn::SlightRight => "bear right".into(),
        Turn::Right => "turn right".into(),
        Turn::SharpRight => "sharp right".into(),
        Turn::UTurn => "turn round".into(),
        Turn::KeepLeft => "keep left".into(),
        Turn::KeepRight => "keep right".into(),
        Turn::Roundabout(0) => "enter the roundabout".into(),
        Turn::Roundabout(n) => format!("roundabout, exit {n}"),
        Turn::Arrive => "arrive".into(),
    }
}

pub fn route_cmd(args: &[String]) -> Res<()> {
    let (pos, opts) = parse(args, &["png", "pages", "mpp"])?;
    let [pack, from, to] = pos.as_slice() else {
        return Err("route PACK LAT,LON LAT,LON".into());
    };
    let pages: usize = opt(&opts, "pages")
        .map(str::parse)
        .transpose()?
        .unwrap_or(64);
    let mut p = open(pack, pages)?;
    let (a, b) = (latlon(from)?, latlon(to)?);
    let o = Opts {
        avoid_tolls: opt(&opts, "avoid-tolls").is_some(),
        ..Opts::default()
    };
    let starts: Vec<OnEdge> = matcher::snap(&mut p, a)?.iter().map(|h| h.on()).collect();
    let goals: Vec<OnEdge> = matcher::snap(&mut p, b)?.iter().map(|h| h.on()).collect();
    if starts.is_empty() || goals.is_empty() {
        return Err("no road near one of the points".into());
    }
    let t = Instant::now();
    let (r, st) = route::route(&mut p, &starts, &goals, &o).map_err(|e| format!("{e:?}"))?;
    let took = t.elapsed();
    let reads = p.io.page_reads;
    let t = Instant::now();
    let plan = guide::plan(&mut p, &r, &o)?;
    println!(
        "{:.1} km, {} min, {} edges; search {:.1} ms, {} settled, {} reached, {} page reads ({pages} pages cached); plan {:.1} ms, {} steps",
        plan.length_m / 1000.0,
        (r.ms + 30_000) / 60_000,
        r.edges.len(),
        took.as_secs_f64() * 1e3,
        st.settled,
        st.reached,
        reads,
        t.elapsed().as_secs_f64() * 1e3,
        plan.steps.len()
    );
    if opt(&opts, "quiet").is_none() {
        for s in &plan.steps {
            let n = Name::parse(&s.name);
            let name = [n.local, n.reference]
                .iter()
                .filter(|x| !x.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" / ");
            println!("  {:7.0} m  {:22} {}", s.at_m, turn_text(s.turn), name);
        }
    }
    if let Some(out) = opt(&opts, "png") {
        let (w, h) = (896i32, 512i32);
        let (mut x0, mut x1, mut y0, mut y1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
        for q in &plan.line {
            (x0, x1, y0, y1) = (x0.min(q.x), x1.max(q.x), y0.min(q.y), y1.max(q.y));
        }
        let center = Pt {
            x: ((i64::from(x0) + i64::from(x1)) / 2) as i32,
            y: ((i64::from(y0) + i64::from(y1)) / 2) as i32,
        };
        let wide = geo::dist_m(Pt { x: x0, y: center.y }, Pt { x: x1, y: center.y });
        let tall = geo::dist_m(Pt { x: center.x, y: y0 }, Pt { x: center.x, y: y1 });
        let fit = (wide / (w as f64 * 0.85))
            .max(tall / (h as f64 * 0.85))
            .max(1.2);
        let view = View {
            center,
            m_per_px: opt(&opts, "mpp")
                .map(str::parse)
                .transpose()?
                .unwrap_or(fit),
            up_deg: 0.0,
            w,
            h,
            anchor: [w as f32 / 2.0, h as f32 / 2.0],
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let mut cache = TileCache::new(4 << 20);
        let ov = Overlay {
            route: &plan.line,
            dest: plan.line.last().copied(),
            car: Some((plan.line[0], guide::bearing_out(&plan.line))),
        };
        render::draw(&mut p, &mut cache, &view, Theme::Day, &ov, &mut px)?;
        write_png(out, w as u32, h as u32, &px)?;
        println!("{out}: {:.1} m/px", view.m_per_px);
    }
    Ok(())
}

/// The whole graph in memory, read once: what the reference search works on, so that it
/// shares nothing with the router but the cost of an edge and of a turn.
struct Graph {
    pts: Vec<Pt>,
    first: Vec<u32>,
    edges: Vec<Edge>,
    restr: HashMap<u32, Vec<(u32, bool)>>,
}

fn load(p: &mut Pack<FileSource>) -> Res<Graph> {
    let mut g = Graph {
        pts: Vec::new(),
        first: Vec::new(),
        edges: Vec::new(),
        restr: HashMap::new(),
    };
    for i in 0..p.node_count() {
        let (pt, r) = p.node(i)?;
        g.pts.push(pt);
        g.first.push(r.start);
    }
    g.first.push(p.edge_count());
    let mut v = Vec::new();
    for e in 0..p.edge_count() {
        let ed = p.edge(e)?;
        if ed.has(eflag::HAS_RESTR) {
            p.restrictions(e, &mut v)?;
            g.restr.insert(e, v.clone());
        }
        g.edges.push(ed);
    }
    Ok(g)
}

impl Graph {
    /// May `f` follow `e`, and at what turn cost. Written apart from `route::successors`.
    fn step(&self, e_id: u32, f_id: u32, o: &Opts, use_restr: bool) -> Option<u32> {
        let (e, f) = (&self.edges[e_id as usize], &self.edges[f_id as usize]);
        if use_restr && let Some(rs) = self.restr.get(&e_id) {
            let banned = rs.iter().any(|r| !r.1 && r.0 == f_id);
            let only: Vec<u32> = rs.iter().filter(|r| r.1).map(|r| r.0).collect();
            if banned || (!only.is_empty() && !only.contains(&f_id)) {
                return None;
            }
        }
        let back = f.dst == e.src && f.shape == e.shape && f.len_dm == e.len_dm && f.name == e.name;
        if back {
            let degree = self.first[e.dst as usize + 1] - self.first[e.dst as usize];
            return (degree == 1).then_some(route::DEAD_END_TURN_MS);
        }
        let (a, b, c) = (
            self.pts[e.src as usize],
            self.pts[e.dst as usize],
            self.pts[f.dst as usize],
        );
        let angle = geo::angle_diff(geo::bearing_deg(a, b), geo::bearing_deg(b, c));
        Some(route::turn_ms(e, f, angle, o))
    }

    /// Textbook Dijkstra from one start to every edge: the cost at which each edge is
    /// entered (`u32::MAX`: never), in two flat arrays, no early stop, no heuristic.
    fn all_from(&self, s: OnEdge, o: &Opts, use_restr: bool) -> Vec<u32> {
        let n = self.edges.len();
        let mut enter = vec![u32::MAX; n];
        let mut done = vec![u32::MAX; n];
        let e0 = &self.edges[s.edge as usize];
        done[s.edge as usize] =
            route::edge_ms(e0) - route::part_ms(e0, s.frac).min(route::edge_ms(e0));
        let mut heap = BinaryHeap::new();
        heap.push(Reverse((done[s.edge as usize], s.edge)));
        while let Some(Reverse((d, e_id))) = heap.pop() {
            if d != done[e_id as usize] {
                continue;
            }
            let e = &self.edges[e_id as usize];
            for f_id in self.first[e.dst as usize]..self.first[e.dst as usize + 1] {
                let Some(turn) = self.step(e_id, f_id, o, use_restr) else {
                    continue;
                };
                let at = d + turn;
                if at < enter[f_id as usize] {
                    enter[f_id as usize] = at;
                    let end = at + route::edge_ms(&self.edges[f_id as usize]);
                    if end < done[f_id as usize] {
                        done[f_id as usize] = end;
                        heap.push(Reverse((end, f_id)));
                    }
                }
            }
        }
        enter
    }

    fn answer(&self, enter: &[u32], s: OnEdge, g: OnEdge) -> Option<u32> {
        let f = &self.edges[g.edge as usize];
        let mut best = None;
        if s.edge == g.edge && g.frac >= s.frac {
            best = Some(route::part_ms(f, g.frac) - route::part_ms(f, s.frac));
        }
        if enter[g.edge as usize] != u32::MAX {
            let v = enter[g.edge as usize] + route::part_ms(f, g.frac);
            best = Some(best.map_or(v, |b: u32| b.min(v)));
        }
        best
    }

    /// Checks a route edge by edge against the in-memory tables.
    fn valid(&self, r: &Route, o: &Opts) -> Result<(), String> {
        for w in r.edges.windows(2) {
            if self.edges[w[0] as usize].dst != self.edges[w[1] as usize].src {
                return Err(format!("edges {} and {} do not meet", w[0], w[1]));
            }
            if self.step(w[0], w[1], o, true).is_none() {
                return Err(format!("forbidden turn from edge {} into {}", w[0], w[1]));
            }
        }
        Ok(())
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }
    fn on(&mut self, n: u32) -> OnEdge {
        OnEdge {
            edge: self.next() % n,
            frac: f64::from(self.next() % 1000) / 1000.0,
        }
    }
}

pub fn route_check(args: &[String]) -> Res<()> {
    let (pos, opts) = parse(
        args,
        &["starts", "goals", "seed", "pages", "max-settled", "weight"],
    )?;
    let [pack] = pos.as_slice() else {
        return Err("route-check PACK".into());
    };
    let n_starts: usize = opt(&opts, "starts")
        .map(str::parse)
        .transpose()?
        .unwrap_or(50);
    let n_goals: usize = opt(&opts, "goals")
        .map(str::parse)
        .transpose()?
        .unwrap_or(20);
    let pages: usize = opt(&opts, "pages")
        .map(str::parse)
        .transpose()?
        .unwrap_or(64);
    let seed: u64 = opt(&opts, "seed").map(str::parse).transpose()?.unwrap_or(1);
    let reference = opt(&opts, "no-reference").is_none();
    let rejoin = opt(&opts, "no-rejoin").is_none();
    let o = Opts {
        max_settled: opt(&opts, "max-settled")
            .map(str::parse)
            .transpose()?
            .unwrap_or(usize::MAX),
        weight: opt(&opts, "weight")
            .map(str::parse)
            .transpose()?
            .unwrap_or(1.0),
        ..Opts::default()
    };
    let exact = o.weight <= 1.0;
    let (mut over_sum, mut over_max, mut over_n) = (0.0f64, 0.0f64, 0u64);
    let mut p = open(pack, pages)?;
    let g = if reference { Some(load(&mut p)?) } else { None };
    let n = p.edge_count();
    let mut rng = Rng(seed);
    let (mut routes, mut none, mut differ, mut bad) = (0u64, 0u64, 0u64, 0u64);
    let (mut too_far, mut rejoined, mut rejoin_far) = (0u64, 0u64, 0u64);
    let (mut max_settled, mut max_reached, mut sum_settled) = (0usize, 0usize, 0u64);
    let (mut sum_ms, mut max_ms, mut sum_km, mut max_km) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let (mut rj_ms, mut rj_max, mut rj_settled) = (0.0f64, 0.0f64, 0usize);
    let mut succ = Vec::new();
    p.io = Default::default();
    for _ in 0..n_starts {
        let s = rng.on(n);
        let enter = g
            .as_ref()
            .map(|g| (g.all_from(s, &o, true), g.all_from(s, &o, false)));
        for _ in 0..n_goals {
            let t = rng.on(n);
            let clock = Instant::now();
            let got = route::route(&mut p, &[s], &[t], &o);
            let took = clock.elapsed().as_secs_f64() * 1e3;
            let want = match (&g, &enter) {
                (Some(g), Some(en)) => Some((g.answer(&en.0, s, t), g.answer(&en.1, s, t))),
                _ => None,
            };
            match got {
                Ok((r, st)) => {
                    routes += 1;
                    sum_ms += took;
                    max_ms = max_ms.max(took);
                    sum_settled += st.settled as u64;
                    max_settled = max_settled.max(st.settled);
                    max_reached = max_reached.max(st.reached);
                    let km = r
                        .edges
                        .iter()
                        .map(|e| p.edge(*e).map(|e| e.len_m()))
                        .sum::<Result<f64, _>>()?
                        / 1000.0;
                    sum_km += km;
                    max_km = max_km.max(km);
                    let mut fail = |why: String| {
                        bad += 1;
                        if bad <= 10 {
                            eprintln!("WRONG {s:?} -> {t:?}: {why}");
                        }
                    };
                    match route::check(&mut p, &r, &o) {
                        Ok(ms) if ms == r.ms => {}
                        Ok(ms) => fail(format!("says {} ms, adds up to {ms}", r.ms)),
                        Err(e) => fail(e),
                    }
                    if r.edges[0] != s.edge || *r.edges.last().unwrap() != t.edge {
                        fail("does not join start and goal".into());
                    }
                    if let (Some(g), Some((with, without))) = (&g, want) {
                        if let Err(e) = g.valid(&r, &o) {
                            fail(e);
                        }
                        let best = with.unwrap_or(0);
                        if (exact && best != r.ms)
                            || r.ms < best
                            || f64::from(r.ms) > f64::from(best) * o.weight + 1.0
                        {
                            fail(format!("{} ms, plain Dijkstra finds {with:?}", r.ms));
                        }
                        if r.ms > best {
                            let over = f64::from(r.ms) / f64::from(best.max(1)) - 1.0;
                            over_n += 1;
                            over_sum += over;
                            over_max = over_max.max(over);
                        }
                        if without != with {
                            differ += 1;
                        }
                    }
                    // Leave the route at a junction part of the way along and find back.
                    if rejoin && r.edges.len() >= 6 {
                        let k = r.edges.len() / 3;
                        let e = p.edge(r.edges[k])?;
                        route::successors(&mut p, r.edges[k], &e, &o, &mut succ)?;
                        if let Some(wrong) = succ.iter().find(|x| x.0 != r.edges[k + 1]) {
                            let from = OnEdge {
                                edge: wrong.0,
                                frac: 0.3,
                            };
                            let cap = Opts {
                                max_settled: 4000,
                                ..o
                            };
                            let clock = Instant::now();
                            match route::rejoin(&mut p, from, &r, k, &cap) {
                                Ok((back, st)) => {
                                    let took = clock.elapsed().as_secs_f64() * 1e3;
                                    rejoined += 1;
                                    rj_ms += took;
                                    rj_max = rj_max.max(took);
                                    rj_settled = rj_settled.max(st.settled);
                                    match route::check(&mut p, &back, &o) {
                                        Ok(ms) if ms == back.ms => {}
                                        Ok(ms) => fail(format!(
                                            "rejoin says {} ms, adds up to {ms}",
                                            back.ms
                                        )),
                                        Err(e) => fail(format!("rejoin: {e}")),
                                    }
                                    if back.edges.last() != r.edges.last()
                                        || back.edges[0] != from.edge
                                    {
                                        fail("rejoin does not reach the old goal".into());
                                    }
                                    if let Some(g) = &g {
                                        let best = g.answer(&g.all_from(from, &o, true), from, t);
                                        if best.is_none_or(|b| back.ms < b) {
                                            fail(format!(
                                                "rejoin {} ms beats the best {best:?}",
                                                back.ms
                                            ));
                                        }
                                    }
                                }
                                Err(Fail::TooFar) | Err(Fail::NoWay) => rejoin_far += 1,
                                Err(Fail::Pack(e)) => return Err(e.into()),
                            }
                        }
                    }
                }
                Err(Fail::NoWay) => {
                    none += 1;
                    if let Some((with, _)) = want
                        && with.is_some()
                    {
                        bad += 1;
                        eprintln!("WRONG {s:?} -> {t:?}: no route, plain Dijkstra finds {with:?}");
                    }
                }
                Err(Fail::TooFar) => too_far += 1,
                Err(Fail::Pack(e)) => return Err(e.into()),
            }
        }
    }
    let r = routes.max(1) as f64;
    println!(
        "{} pairs: {routes} routes, {none} without a way, {too_far} over the search cap",
        n_starts * n_goals
    );
    println!(
        "  length mean {:.1} km, longest {:.1} km; search mean {:.2} ms, longest {:.1} ms",
        sum_km / r,
        max_km,
        sum_ms / r,
        max_ms
    );
    println!(
        "  settled mean {:.0} (in all {sum_settled}), most {max_settled}; most edges held {max_reached} (about {} KiB); {} page reads with {pages} pages cached",
        sum_settled as f64 / r,
        max_reached * 44 / 1024,
        p.io.page_reads
    );
    println!(
        "  ways back after a wrong turn: {rejoined} found (mean {:.2} ms, longest {:.1} ms, most settled {rj_settled}), {rejoin_far} not within 4000 edges",
        rj_ms / rejoined.max(1) as f64,
        rj_max
    );
    if reference {
        println!(
            "  checked against a plain Dijkstra on the whole graph: {} wrong; turn restrictions changed {differ} routes",
            bad
        );
    } else {
        println!("  each route added up and checked for forbidden turns: {bad} wrong");
    }
    if !exact && reference {
        println!(
            "  weight {}: {over_n} routes slower than the fastest, by {:.2} % on average over all routes, {:.1} % at worst",
            o.weight,
            over_sum / r * 100.0,
            over_max * 100.0
        );
    }
    if bad > 0 {
        return Err(format!("{bad} wrong routes").into());
    }
    Ok(())
}

pub fn search_cmd(args: &[String]) -> Res<()> {
    let (pos, opts) = parse(args, &["near"])?;
    let [pack, query] = pos.as_slice() else {
        return Err("search PACK \"WORDS\" [--near LAT,LON]".into());
    };
    let mut p = open(pack, 64)?;
    let sec = p.search_section()?;
    let near = opt(&opts, "near").map(latlon).transpose()?;
    let t = Instant::now();
    let found = dtt_nav::search::search(&sec, query, near, 10);
    println!(
        "{} found in {:.1} ms ({} KiB scanned)",
        found.len(),
        t.elapsed().as_secs_f64() * 1e3,
        sec.len() / 1024
    );
    for f in found {
        let what = match f.kind {
            dtt_nav::format::kind::STREET => "street",
            dtt_nav::format::kind::POI => "point",
            _ => "place",
        };
        println!(
            "  {:.5},{:.5}  {what:6} {}{}",
            f.pos.lat(),
            f.pos.lon(),
            Name::parse(&f.name).local,
            if f.place.is_empty() {
                String::new()
            } else {
                format!(", {}", Name::parse(&f.place).local)
            }
        );
    }
    Ok(())
}
