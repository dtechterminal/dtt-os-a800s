//! Which road a position is on.
//!
//! The pack's cell index lists the edges passing through each cell of about 900 m; a lookup
//! reads the few cells the search circle touches and projects the point onto each edge's line.

use crate::format::{self, Error};
use crate::geo::{self, Pt};
use crate::reader::{Pack, Source};
use crate::route::{OnEdge, is_twin};

/// A point projected onto an edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// The edge.
    pub edge: u32,
    /// How far along it, 0 to 1.
    pub frac: f64,
    /// Distance from the point to the edge, metres.
    pub dist_m: f64,
    /// Direction of the edge there, degrees from north.
    pub bearing: f64,
    /// The point on the edge.
    pub pt: Pt,
}

impl Hit {
    /// The place on the edge.
    pub fn on(&self) -> OnEdge {
        OnEdge {
            edge: self.edge,
            frac: self.frac,
        }
    }
}

/// The nearest point of a line to `p`: (distance, fraction of the length, bearing, point).
pub fn project_line(p: Pt, line: &[Pt]) -> Option<(f64, f64, f64, Pt)> {
    let mut best: Option<(f64, f64, f64, Pt)> = None;
    let mut run = 0.0;
    for w in line.windows(2) {
        let d = geo::dist_m(w[0], w[1]);
        let (dist, t) = geo::project(p, w[0], w[1]);
        if best.is_none_or(|b| dist < b.0) {
            best = Some((
                dist,
                run + t * d,
                geo::bearing_deg(w[0], w[1]),
                geo::lerp(w[0], w[1], t),
            ));
        }
        run += d;
    }
    best.map(|(d, at, b, pt)| (d, if run > 0.0 { at / run } else { 0.0 }, b, pt))
}

/// Every edge within `radius_m` of `p`, into `out` (cleared first).
pub fn near<S: Source>(
    pack: &mut Pack<S>,
    p: Pt,
    radius_m: f64,
    out: &mut Vec<Hit>,
) -> Result<(), Error> {
    out.clear();
    let ry = radius_m / geo::M_PER_UDEG;
    let rx = ry / geo::cos_lat(p.y).max(0.05);
    let cell = |v: f64, bias: i64| (v as i64 + bias) >> format::CELL_SHIFT;
    let (x0, x1) = (
        cell(f64::from(p.x) - rx, format::BIAS_X),
        cell(f64::from(p.x) + rx, format::BIAS_X),
    );
    let (y0, y1) = (
        cell(f64::from(p.y) - ry, format::BIAS_Y),
        cell(f64::from(p.y) + ry, format::BIAS_Y),
    );
    let (cx, cy) = (
        cell(f64::from(p.x), format::BIAS_X),
        cell(f64::from(p.y), format::BIAS_Y),
    );
    let mut ids = Vec::new();
    for y in y0..=y1 {
        for x in x0..=x1 {
            pack.cell_edges(p, x - cx, y - cy, &mut ids)?;
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let mut shape = Vec::new();
    for id in ids {
        let e = pack.edge(id)?;
        shape.clear();
        pack.shape(&e, &mut shape)?;
        if let Some((dist_m, frac, bearing, pt)) = project_line(p, &shape)
            && dist_m <= radius_m
        {
            out.push(Hit {
                edge: id,
                frac,
                dist_m,
                bearing,
                pt,
            });
        }
    }
    Ok(())
}

/// How far a moving car may be from its road, metres.
pub const CAR_RADIUS_M: f64 = 60.0;

/// The edge a moving car is on: near, pointing the way the car drives, and by preference the
/// edge it was on before or one that follows it. `course` is the GPS course, if the car moves.
pub fn locate<S: Source>(
    pack: &mut Pack<S>,
    p: Pt,
    course: Option<f64>,
    prev: Option<u32>,
) -> Result<Option<Hit>, Error> {
    let mut hits = Vec::new();
    near(pack, p, CAR_RADIUS_M, &mut hits)?;
    let prev_dst = match prev {
        Some(e) => Some(pack.edge(e)?.dst),
        None => None,
    };
    let mut best: Option<(f64, Hit)> = None;
    for h in hits {
        let mut score = h.dist_m;
        if let Some(c) = course {
            let off = geo::angle_diff(c, h.bearing).abs();
            score += off * 0.25 + if off > 90.0 { 40.0 } else { 0.0 };
        }
        if prev == Some(h.edge) {
            score -= 12.0;
        } else if prev_dst.is_some() && Some(pack.edge(h.edge)?.src) == prev_dst {
            score -= 8.0;
        }
        if best.is_none_or(|b| score < b.0) {
            best = Some((score, h));
        }
    }
    Ok(best.map(|b| b.1))
}

/// The road nearest to a place, as both of its directions where it has two: what a route
/// starts from or ends at. Looks up to about 3 km away.
pub fn snap<S: Source>(pack: &mut Pack<S>, p: Pt) -> Result<Vec<Hit>, Error> {
    let mut hits = Vec::new();
    for radius in [80.0, 300.0, 1000.0, 3000.0] {
        near(pack, p, radius, &mut hits)?;
        if !hits.is_empty() {
            break;
        }
    }
    let Some(best) = hits
        .iter()
        .copied()
        .min_by(|a, b| a.dist_m.total_cmp(&b.dist_m))
    else {
        return Ok(Vec::new());
    };
    let e = pack.edge(best.edge)?;
    let mut out = vec![best];
    for h in &hits {
        if h.edge != best.edge
            && (h.dist_m - best.dist_m).abs() < 1.0
            && is_twin(&e, &pack.edge(h.edge)?)
        {
            out.push(*h);
            break;
        }
    }
    Ok(out)
}

/// The road at a position, for the speed warning.
#[derive(Clone, Debug, PartialEq)]
pub struct RoadAt {
    /// The edge; pass it back as `prev` with the next fix.
    pub edge: u32,
    /// The posted limit in km/h as the map has it; `None` when the map does not say.
    pub limit_kmh: Option<u8>,
    /// The stored name ([`crate::format::Name`]); may be empty.
    pub name: String,
    /// Road class ([`crate::format::kind`]).
    pub class: u8,
    /// How far the position is from the road, metres.
    pub dist_m: f64,
}

/// How far from the road a fix may be for its limit to be believed, metres. Tighter than
/// [`CAR_RADIUS_M`]: a wrong limit is worse than none.
pub const LIMIT_RADIUS_M: f64 = 30.0;

/// The limit and the road at the car's position: [`locate`], then the edge's limit. `None`
/// when no road is within [`LIMIT_RADIUS_M`] or, with a course, none runs the car's way
/// (within 45 degrees): on a bridge over another road or beside a slip road the map cannot
/// tell which one the car is on, and says nothing.
pub fn road_at<S: Source>(
    pack: &mut Pack<S>,
    p: Pt,
    course: Option<f64>,
    prev: Option<u32>,
) -> Result<Option<RoadAt>, Error> {
    let Some(h) = locate(pack, p, course, prev)? else {
        return Ok(None);
    };
    if h.dist_m > LIMIT_RADIUS_M
        || course.is_some_and(|c| geo::angle_diff(c, h.bearing).abs() > 45.0)
    {
        return Ok(None);
    }
    let e = pack.edge(h.edge)?;
    Ok(Some(RoadAt {
        edge: h.edge,
        limit_kmh: (e.limit_kmh > 0).then_some(e.limit_kmh),
        name: pack.name(&e)?,
        class: e.class,
        dist_m: h.dist_m,
    }))
}
