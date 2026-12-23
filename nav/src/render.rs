//! Draws the map: tiles from a pack into a picture, in day or night colours, rotated to the
//! car's heading or north up, with the route and the car on top. Names come back as a list
//! for the caller to draw with its own fonts.

use crate::format::{Error, LEVELS, Name, fflag, kind};
use crate::geo::{self, Pt};
use crate::raster::{Canvas, Rgb};
use crate::reader::{Pack, Source};
use crate::tile::{Tile, TileId, rank};
use std::collections::HashMap;
use std::rc::Rc;

/// Day or night colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    /// Light ground.
    Day,
    /// Black ground, dim roads: for driving in the dark.
    Night,
}

/// What part of the world to draw, and how.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The point shown at `anchor`.
    pub center: Pt,
    /// Metres per pixel.
    pub m_per_px: f64,
    /// The bearing that points up the picture, degrees (0 = north up).
    pub up_deg: f64,
    /// Picture width in pixels.
    pub w: i32,
    /// Picture height.
    pub h: i32,
    /// Where `center` sits in the picture, pixels.
    pub anchor: [f32; 2],
}

impl View {
    /// Tile level drawn at this scale.
    pub fn level(&self) -> u8 {
        if self.m_per_px <= 6.0 {
            0
        } else if self.m_per_px <= 60.0 {
            1
        } else {
            2
        }
    }

    /// Picture position of a point.
    pub fn to_screen(&self, p: Pt) -> [f32; 2] {
        let k = geo::M_PER_UDEG / self.m_per_px;
        let dx = (f64::from(p.x) - f64::from(self.center.x)) * geo::cos_lat(self.center.y) * k;
        let dy = (f64::from(p.y) - f64::from(self.center.y)) * k;
        let (s, c) = self.up_deg.to_radians().sin_cos();
        [
            self.anchor[0] + (dx * c - dy * s) as f32,
            self.anchor[1] - (dx * s + dy * c) as f32,
        ]
    }

    /// The point shown at a picture position.
    pub fn to_world(&self, at: [f32; 2]) -> Pt {
        let (s, c) = self.up_deg.to_radians().sin_cos();
        let sx = f64::from(at[0] - self.anchor[0]);
        let sy = f64::from(self.anchor[1] - at[1]);
        let dx = sx * c + sy * s;
        let dy = -sx * s + sy * c;
        let k = self.m_per_px / geo::M_PER_UDEG;
        Pt {
            x: (f64::from(self.center.x) + dx * k / geo::cos_lat(self.center.y).max(0.01)).round()
                as i32,
            y: (f64::from(self.center.y) + dy * k).round() as i32,
        }
    }
}

/// Scale steps for the zoom keys, metres per pixel.
pub const ZOOMS: [f64; 10] = [1.2, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0];

/// The scale that suits a speed: close in town, wide on the motorway. `current` gives
/// hysteresis, so the map does not flip at a threshold.
pub fn auto_zoom(speed_mps: f64, current: Option<f64>) -> f64 {
    const STEPS: [(f64, f64); 4] = [(0.0, 1.2), (30.0, 2.0), (60.0, 4.0), (90.0, 8.0)];
    let kmh = speed_mps * 3.6;
    let mut z = STEPS[0].1;
    for (from, zoom) in STEPS {
        // Going up needs the threshold; coming down needs 8 km/h below it.
        let was_at_least = current.is_some_and(|c| c >= zoom);
        if kmh >= from || (was_at_least && kmh >= from - 8.0) {
            z = zoom;
        }
    }
    z
}

/// A name to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    /// Picture position of its centre.
    pub at: [f32; 2],
    /// Feature kind (place kinds first, then roads).
    pub kind: u8,
    /// The stored name ([`Name::parse`]).
    pub name: String,
}

/// What to draw over the map.
#[derive(Clone, Copy, Debug, Default)]
pub struct Overlay<'a> {
    /// The route ahead.
    pub route: &'a [Pt],
    /// The destination.
    pub dest: Option<Pt>,
    /// The car: position and heading in degrees.
    pub car: Option<(Pt, f64)>,
}

/// Decoded tiles kept between frames, within a byte budget.
pub struct TileCache {
    map: HashMap<TileId, (Option<Rc<Tile>>, u64, usize)>,
    clock: u64,
    used: usize,
    budget: usize,
    /// Tiles decoded (cache misses) since the start.
    pub decoded: u64,
}

impl TileCache {
    /// A cache holding at most about `budget` bytes of decoded tiles.
    pub fn new(budget: usize) -> TileCache {
        TileCache {
            map: HashMap::new(),
            clock: 0,
            used: 0,
            budget,
            decoded: 0,
        }
    }

    /// Bytes held.
    pub fn used(&self) -> usize {
        self.used
    }

    /// Forgets everything (another pack).
    pub fn clear(&mut self) {
        self.map.clear();
        self.used = 0;
    }

    fn get<S: Source>(
        &mut self,
        pack: &mut Pack<S>,
        id: TileId,
    ) -> Result<Option<Rc<Tile>>, Error> {
        self.clock += 1;
        if let Some(e) = self.map.get_mut(&id) {
            e.1 = self.clock;
            return Ok(e.0.clone());
        }
        let t = pack.tile(id)?.map(Rc::new);
        self.decoded += 1;
        let w = t.as_ref().map_or(32, |t| t.weight());
        self.used += w;
        self.map.insert(id, (t.clone(), self.clock, w));
        // Evict the tiles used longest ago; the one just added always stays.
        while self.used > self.budget && self.map.len() > 1 {
            let old = self
                .map
                .iter()
                .filter(|(k, _)| **k != id)
                .min_by_key(|(_, v)| v.1)
                .map(|(k, _)| *k);
            match old.and_then(|k| self.map.remove(&k)) {
                Some(e) => self.used -= e.2,
                None => break,
            }
        }
        Ok(t)
    }
}

struct Style {
    ground: Rgb,
    route: Rgb,
    route_edge: Rgb,
    car: Rgb,
    car_edge: Rgb,
}

fn style(theme: Theme) -> Style {
    match theme {
        Theme::Day => Style {
            ground: Rgb::hex(0xeeeedd),
            route: Rgb::hex(0x3377ff),
            route_edge: Rgb::hex(0x1144aa),
            car: Rgb::hex(0xee2222),
            car_edge: Rgb::hex(0xffffff),
        },
        Theme::Night => Style {
            ground: Rgb::hex(0x000000),
            route: Rgb::hex(0x3388ff),
            route_edge: Rgb::hex(0x113366),
            car: Rgb::hex(0xff4444),
            car_edge: Rgb::hex(0xffffff),
        },
    }
}

fn area_color(theme: Theme, k: u8) -> Option<Rgb> {
    let day = theme == Theme::Day;
    Some(Rgb::hex(match k {
        kind::LAND => return Some(style(theme).ground),
        kind::SEA => {
            if day {
                0x99ccff
            } else {
                0x001133
            }
        }
        kind::BUILTUP => {
            if day {
                0xddddcc
            } else {
                0x111111
            }
        }
        kind::PARK => {
            if day {
                0xcceeaa
            } else {
                0x002200
            }
        }
        kind::FOREST => {
            if day {
                0xaadd99
            } else {
                0x002200
            }
        }
        kind::WATER => {
            if day {
                0x99ccff
            } else {
                0x001133
            }
        }
        _ => return None,
    }))
}

/// A road's fill colour, edge colour (if it has one) and width in metres.
fn road_style(theme: Theme, k: u8) -> (Rgb, Option<Rgb>, f32) {
    let day = theme == Theme::Day;
    let (d, de, n, w) = match k {
        kind::MOTORWAY => (0xee8833, Some(0x994411), 0xbb6622, 16.0),
        kind::TRUNK => (0xee9944, Some(0x995522), 0xaa6633, 14.0),
        kind::PRIMARY => (0xffcc55, Some(0xaa8833), 0x998844, 13.0),
        kind::SECONDARY => (0xffee88, Some(0xaaaa66), 0x777755, 11.0),
        kind::TERTIARY => (0xffffff, Some(0xaaaaaa), 0x666666, 10.0),
        kind::UNCLASSIFIED | kind::RESIDENTIAL => (0xffffff, Some(0xbbbbbb), 0x444444, 7.0),
        kind::LIVING => (0xffffff, Some(0xbbbbbb), 0x444444, 6.0),
        kind::SERVICE => (0xffffff, None, 0x333333, 3.5),
        kind::PEDESTRIAN => (0xddddee, None, 0x333344, 4.0),
        kind::TRACK => (0xccaa88, None, 0x332211, 2.5),
        kind::FERRY => (0x6688cc, None, 0x334466, 3.0),
        _ => (0xffffff, None, 0x444444, 5.0),
    };
    if day {
        (Rgb::hex(d), de.map(Rgb::hex), w)
    } else {
        (Rgb::hex(n), None, w)
    }
}

/// Half-width in pixels of a road at a scale: its real width, but never thinner than what
/// reads on the panel, more for main roads.
fn road_half_px(k: u8, width_m: f32, mpp: f32) -> f32 {
    let min = match k {
        kind::MOTORWAY | kind::TRUNK => 5.0,
        kind::PRIMARY => 4.4,
        kind::SECONDARY => 3.6,
        kind::TERTIARY => 3.0,
        kind::UNCLASSIFIED | kind::RESIDENTIAL | kind::LIVING => 2.2,
        _ => 1.2,
    };
    // Wide scales thin everything a little, so a country view is not a blob.
    let min = if mpp > 60.0 {
        min * 0.6
    } else if mpp > 6.0 {
        min * 0.8
    } else {
        min
    };
    (width_m / mpp).max(min) / 2.0
}

/// Whether a road kind is drawn at a scale (small roads go first as the view widens).
fn road_shown(k: u8, mpp: f32) -> bool {
    match k {
        kind::TRACK | kind::PEDESTRIAN | kind::SERVICE => mpp <= 2.5,
        kind::LIVING | kind::RESIDENTIAL | kind::UNCLASSIFIED => mpp <= 6.0,
        kind::TERTIARY => mpp <= 24.0,
        kind::SECONDARY => mpp <= 60.0,
        _ => true,
    }
}

struct Seen {
    tile: Rc<Tile>,
    /// Picture positions of every point of the tile.
    pts: Vec<[f32; 2]>,
}

fn on_screen(pts: &[[f32; 2]], w: f32, h: f32, pad: f32) -> bool {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in pts {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    x1 >= -pad && y1 >= -pad && x0 <= w + pad && y0 <= h + pad
}

/// Counters of one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Tiles looked at.
    pub tiles: u32,
    /// Features drawn.
    pub features: u32,
    /// Line segments drawn (edge passes included).
    pub segments: u32,
}

/// Draws the map into `px` (`view.w * view.h * 4` bytes, RGBA, opaque) and returns the names
/// to draw, most important first.
pub fn draw<S: Source>(
    pack: &mut Pack<S>,
    cache: &mut TileCache,
    view: &View,
    theme: Theme,
    over: &Overlay,
    px: &mut [u8],
) -> Result<(Vec<Label>, FrameStats), Error> {
    let st = style(theme);
    let mut cv = Canvas::new(view.w, view.h, px);
    cv.clear(st.ground);
    let mut stats = FrameStats::default();
    let (wf, hf) = (view.w as f32, view.h as f32);
    let mpp = view.m_per_px as f32;

    // The tiles under the picture: the box around its four corners.
    let level = view.level();
    let corners = [[0.0, 0.0], [wf, 0.0], [0.0, hf], [wf, hf]].map(|c| view.to_world(c));
    let lo = Pt {
        x: corners.iter().map(|p| p.x).min().unwrap(),
        y: corners.iter().map(|p| p.y).min().unwrap(),
    };
    let hi = Pt {
        x: corners.iter().map(|p| p.x).max().unwrap(),
        y: corners.iter().map(|p| p.y).max().unwrap(),
    };
    let (a, b) = (TileId::of(level, lo), TileId::of(level, hi));
    let mut seen: Vec<Seen> = Vec::new();
    if u64::from(b.tx - a.tx + 1) * u64::from(b.ty - a.ty + 1) <= 64 {
        for ty in a.ty..=b.ty {
            for tx in a.tx..=b.tx {
                let id = TileId { level, tx, ty };
                let Some(tile) = cache.get(pack, id)? else {
                    continue;
                };
                stats.tiles += 1;
                // One affine map from tile units to the picture.
                let o = view.to_screen(id.origin());
                let unit = id.unit();
                let ex = view.to_screen(Pt {
                    x: id.origin().x + unit * 4096,
                    y: id.origin().y,
                });
                let ey = view.to_screen(Pt {
                    x: id.origin().x,
                    y: id.origin().y + unit * 4096,
                });
                let ax = [(ex[0] - o[0]) / 4096.0, (ex[1] - o[1]) / 4096.0];
                let ay = [(ey[0] - o[0]) / 4096.0, (ey[1] - o[1]) / 4096.0];
                let pts = tile
                    .pts
                    .iter()
                    .map(|p| {
                        let (x, y) = (f32::from(p[0]), f32::from(p[1]));
                        [o[0] + x * ax[0] + y * ay[0], o[1] + x * ax[1] + y * ay[1]]
                    })
                    .collect();
                seen.push(Seen { tile, pts });
            }
        }
    }
    let _ = LEVELS;

    // Areas, water lines, rails.
    for s in &seen {
        for f in &s.tile.feats {
            let r = rank(f.kind);
            if r >= 16 {
                break;
            }
            let pts = &s.pts[f.start as usize..(f.start + f.len) as usize];
            if !on_screen(pts, wf, hf, 4.0) {
                continue;
            }
            stats.features += 1;
            if kind::is_area(f.kind) {
                if let Some(c) = area_color(theme, f.kind) {
                    cv.polygon(pts, c);
                }
            } else {
                let (c, r) = match (f.kind, theme) {
                    (kind::RAIL, Theme::Day) => (Rgb::hex(0x999999), 0.9),
                    (kind::RAIL, Theme::Night) => (Rgb::hex(0x333333), 0.9),
                    (kind::RIVER, Theme::Day) => (Rgb::hex(0x99ccff), (6.0 / mpp).clamp(1.0, 4.0)),
                    (kind::RIVER, Theme::Night) => {
                        (Rgb::hex(0x001133), (6.0 / mpp).clamp(1.0, 4.0))
                    }
                    (_, Theme::Day) => (Rgb::hex(0x99ccff), 0.8),
                    (_, Theme::Night) => (Rgb::hex(0x001133), 0.8),
                };
                if f.kind == kind::STREAM && mpp > 4.0 {
                    continue;
                }
                cv.polyline(pts, r, c);
                stats.segments += f.len - 1;
            }
        }
    }
    // Road edges first, so a junction is one shape; then the roads, minor to major.
    for pass in 0..2 {
        for r in 16..=27u8 {
            for s in &seen {
                // Features are stored in draw order: this rank is one run.
                let from = s.tile.feats.partition_point(|f| rank(f.kind) < r);
                for f in s.tile.feats[from..]
                    .iter()
                    .take_while(|f| rank(f.kind) == r)
                {
                    if !road_shown(f.kind, mpp) {
                        continue;
                    }
                    let (fill, edge, width) = road_style(theme, f.kind);
                    let mut half = road_half_px(f.kind, width, mpp);
                    if f.flags & fflag::LINK != 0 {
                        half *= 0.7;
                    }
                    let color = if pass == 0 {
                        // Edges only where they show: close in, on roads wide enough.
                        match edge {
                            Some(e) if mpp <= 4.0 && half >= 2.0 => e,
                            _ => continue,
                        }
                    } else {
                        fill
                    };
                    let pts = &s.pts[f.start as usize..(f.start + f.len) as usize];
                    if !on_screen(pts, wf, hf, half + 2.0) {
                        continue;
                    }
                    cv.polyline(pts, if pass == 0 { half + 1.0 } else { half }, color);
                    stats.segments += f.len - 1;
                    if pass == 1 {
                        stats.features += 1;
                    }
                }
            }
        }
    }
    // The route, the destination, the car.
    if over.route.len() >= 2 {
        let pts: Vec<[f32; 2]> = over.route.iter().map(|p| view.to_screen(*p)).collect();
        let half = (road_half_px(kind::PRIMARY, 13.0, mpp) * 0.9).max(3.0);
        for (r, c) in [(half + 1.5, st.route_edge), (half, st.route)] {
            for w in pts.windows(2) {
                if on_screen(w, wf, hf, r + 2.0) {
                    cv.line(w[0], w[1], r, c);
                }
            }
        }
    }
    if let Some(d) = over.dest {
        let at = view.to_screen(d);
        cv.disc(at, 11.0, st.car_edge);
        cv.disc(at, 8.0, st.route_edge);
        cv.disc(at, 3.5, st.car_edge);
    }
    if let Some((p, heading)) = over.car {
        let at = view.to_screen(p);
        let a = (heading - view.up_deg).to_radians() as f32;
        let (s, c) = a.sin_cos();
        // An arrowhead: tip ahead, two wings and a notch behind.
        let shape = [[0.0f32, -20.0f32], [14.0, 16.0], [0.0, 8.0], [-14.0, 16.0]];
        let pts: Vec<[f32; 2]> = shape
            .iter()
            .map(|v| [at[0] + v[0] * c - v[1] * s, at[1] + v[0] * s + v[1] * c])
            .collect();
        for i in 0..4 {
            cv.line(pts[i], pts[(i + 1) % 4], 3.0, st.car_edge);
        }
        cv.polygon(&pts, st.car);
        for i in 0..4 {
            cv.line(pts[i], pts[(i + 1) % 4], 0.6, st.car);
        }
    }

    // Names: places where they are; a road once, at its drawn point nearest the picture's middle.
    let mut labels: Vec<Label> = Vec::new();
    let mut roads: HashMap<&str, (f32, [f32; 2], u8)> = HashMap::new();
    let mid = [wf / 2.0, hf / 2.0];
    for s in &seen {
        for f in &s.tile.feats {
            if f.name == 0 {
                continue;
            }
            let pts = &s.pts[f.start as usize..(f.start + f.len) as usize];
            if kind::is_place(f.kind) {
                let p = pts[0];
                if p[0] >= 0.0 && p[1] >= 0.0 && p[0] < wf && p[1] < hf {
                    labels.push(Label {
                        at: p,
                        kind: f.kind,
                        name: s.tile.name(f).to_string(),
                    });
                }
            } else if kind::is_road(f.kind) && road_shown(f.kind, mpp) {
                for w in pts.windows(2) {
                    let m = [(w[0][0] + w[1][0]) / 2.0, (w[0][1] + w[1][1]) / 2.0];
                    if m[0] < 40.0 || m[1] < 20.0 || m[0] > wf - 40.0 || m[1] > hf - 20.0 {
                        continue;
                    }
                    let d = (m[0] - mid[0]).powi(2) + (m[1] - mid[1]).powi(2);
                    let e = roads.entry(s.tile.name(f)).or_insert((f32::MAX, m, f.kind));
                    if d < e.0 {
                        *e = (d, m, f.kind.min(e.2));
                    }
                }
            }
        }
    }
    labels.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.name.cmp(&b.name)));
    // Roads: main roads first, and of a kind the one nearest the middle first.
    let mut rl: Vec<(f32, Label)> = roads
        .into_iter()
        .map(|(name, (d, at, kind))| {
            (
                d,
                Label {
                    at,
                    kind,
                    name: name.to_string(),
                },
            )
        })
        .collect();
    rl.sort_by(|a, b| {
        (a.1.kind, a.0)
            .partial_cmp(&(b.1.kind, b.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.name.cmp(&b.1.name))
    });
    let rl = rl.into_iter().map(|x| x.1);
    labels.extend(rl);
    Ok((labels, stats))
}

/// A label with its text chosen and its box.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    /// Left.
    pub x: i32,
    /// Top.
    pub y: i32,
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
    /// Feature kind.
    pub kind: u8,
    /// The text to draw.
    pub text: String,
}

/// Chooses which labels fit without touching each other. `measure` gives the width and height
/// of a text for a feature kind, or `None` if the font cannot show it; the local name is tried
/// first, then the Latin one, then the road number.
pub fn place_labels(
    labels: &[Label],
    view_w: i32,
    view_h: i32,
    max: usize,
    measure: impl Fn(&str, u8) -> Option<(i32, i32)>,
) -> Vec<Placed> {
    let mut out: Vec<Placed> = Vec::new();
    for l in labels {
        if out.len() >= max {
            break;
        }
        let n = Name::parse(&l.name);
        let Some((text, (w, h))) = [n.local, n.latin, n.reference]
            .into_iter()
            .filter(|s| !s.is_empty())
            .find_map(|s| measure(s, l.kind).map(|m| (s, m)))
        else {
            continue;
        };
        let x = l.at[0] as i32 - w / 2;
        let y = l.at[1] as i32 - h / 2;
        if x < 2 || y < 2 || x + w > view_w - 2 || y + h > view_h - 2 {
            continue;
        }
        let pad = 6;
        if out.iter().any(|p| {
            x < p.x + p.w + pad && p.x < x + w + pad && y < p.y + p.h + pad && p.y < y + h + pad
        }) {
            continue;
        }
        out.push(Placed {
            x,
            y,
            w,
            h,
            kind: l.kind,
            text: text.to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_round_trip_and_heading_up() {
        let v = View {
            center: Pt::from_deg(47.141, 9.5209),
            m_per_px: 2.0,
            up_deg: 90.0,
            w: 896,
            h: 512,
            anchor: [448.0, 360.0],
        };
        // 200 m east of the centre is 100 px straight up when east is up.
        let east = Pt::from_deg(
            47.141,
            9.5209 + 200.0 / (111_195.0 * 47.141f64.to_radians().cos()),
        );
        let s = v.to_screen(east);
        assert!(
            (s[0] - 448.0).abs() < 0.5 && (s[1] - 260.0).abs() < 0.5,
            "{s:?}"
        );
        for at in [[0.0, 0.0], [895.0, 511.0], [100.0, 400.0]] {
            let back = v.to_screen(v.to_world(at));
            assert!(
                (back[0] - at[0]).abs() < 0.2 && (back[1] - at[1]).abs() < 0.2,
                "{at:?} {back:?}"
            );
        }
    }

    #[test]
    fn zoom_follows_speed_with_hysteresis() {
        assert_eq!(auto_zoom(0.0, None), 1.2);
        assert_eq!(auto_zoom(35.0 / 3.6, None), 2.0);
        assert_eq!(auto_zoom(100.0 / 3.6, None), 8.0);
        // Slowing to 55 from motorway speed keeps the 60 km/h scale; 50 drops it.
        assert_eq!(auto_zoom(55.0 / 3.6, Some(4.0)), 4.0);
        assert_eq!(auto_zoom(50.0 / 3.6, Some(4.0)), 2.0);
        assert_eq!(auto_zoom(55.0 / 3.6, Some(2.0)), 2.0);
    }

    #[test]
    fn labels_do_not_overlap_and_fall_back() {
        let l = |x: f32, y: f32, kind: u8, name: &str| Label {
            at: [x, y],
            kind,
            name: name.into(),
        };
        let labels = [
            l(200.0, 100.0, kind::TOWN, "Vaduz"),
            l(210.0, 105.0, kind::RESIDENTIAL, "Städtle"),
            l(500.0, 300.0, kind::PRIMARY, "ლანდშტრასე\u{1f}Landstrasse"),
            l(700.0, 300.0, kind::PRIMARY, "東名"),
            l(5.0, 5.0, kind::VILLAGE, "Edge"),
        ];
        let ascii = |s: &str, _k: u8| s.is_ascii().then_some((s.len() as i32 * 12, 24));
        let p = place_labels(&labels, 896, 416, 10, ascii);
        let texts: Vec<&str> = p.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts, ["Vaduz", "Landstrasse"]);
    }
}
