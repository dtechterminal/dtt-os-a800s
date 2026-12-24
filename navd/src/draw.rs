//! Map pictures (docs/NAVIGATION.md "Drawing on the camera"): the open pack, its caches, and
//! the route's line.

use std::path::{Path, PathBuf};

use dtt_nav::format::{EXT, Error};
use dtt_nav::geo::Pt;
use dtt_nav::reader::{CardSource, Pack, Source};
use dtt_nav::render::{self, Label, Overlay, TileCache};
use dtt_nav::{route, session};

use crate::client::{Draw, Drawn, Outcome};

/// Decoded tiles kept (bytes).
pub const TILE_CACHE: usize = 1 << 20;
/// Pack pages kept (8 KiB each).
pub const PAGE_CACHE: usize = 32;
/// The largest side of a picture.
const MAX_SIDE: i32 = 1024;

/// Pack files in a folder (`*.dttmap`), in the order of their names.
pub fn pack_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == EXT))
        .take(64)
        .collect();
    v.sort();
    v
}

/// The pack of the folder that holds `at`; `None` when none covers it.
fn open_at(dir: &Path, at: Pt) -> Result<Option<Pack<CardSource>>, Error> {
    let mut last_err = None;
    for p in pack_files(dir) {
        let Ok(f) = CardSource::open(&p) else {
            continue;
        };
        match Pack::open(f, PAGE_CACHE) {
            Ok(pack) if covers(&pack, at) => return Ok(Some(pack)),
            Ok(_) => {}
            // A damaged pack beside a good one must not hide the good one.
            Err(e) => last_err = Some(e),
        }
    }
    last_err.map_or(Ok(None), Err)
}

fn covers<S: Source>(p: &Pack<S>, at: Pt) -> bool {
    let (a, b) = (p.header.min, p.header.max);
    at.x >= a.x && at.x <= b.x && at.y >= a.y && at.y <= b.y
}

/// What one client's pictures need.
pub struct Drawer {
    maps: PathBuf,
    pack: Option<Pack<CardSource>>,
    cache: TileCache,
    /// Where the last search for a pack found none, so it is not repeated every frame.
    none_at: Option<Pt>,
    /// The route's number, its bytes and its line on the open pack.
    route: (u64, Vec<u8>),
    line: Option<Vec<Pt>>,
}

impl Drawer {
    /// Draws from the packs in `maps`.
    pub fn new(maps: &Path) -> Drawer {
        Drawer {
            maps: maps.into(),
            pack: None,
            cache: TileCache::new(TILE_CACHE),
            none_at: None,
            route: (0, Vec::new()),
            line: None,
        }
    }

    fn close(&mut self) {
        self.pack = None;
        self.cache.clear();
        self.line = None;
    }

    /// The route's line; empty when it is for another map or does not fit this one.
    fn line_of(pack: &mut Pack<CardSource>, bytes: &[u8]) -> Vec<Pt> {
        let Some((id, r)) = session::decode(bytes) else {
            return Vec::new();
        };
        if id != pack.header.id || route::check(pack, &r, &route::Opts::default()).is_err() {
            return Vec::new();
        }
        route::line(pack, &r).map(|(l, _)| l).unwrap_or_default()
    }

    /// Draws into `px`.
    pub fn draw(&mut self, d: &Draw, px: &mut Vec<u8>) -> Drawn {
        let view = &d.view;
        let nothing = |outcome| Drawn {
            outcome,
            labels: Vec::new(),
            credit: String::new(),
        };
        let sane = (1..=MAX_SIDE).contains(&view.w)
            && (1..=MAX_SIDE).contains(&view.h)
            && (0.1..=100.0).contains(&view.m_per_px)
            && view.up_deg.is_finite();
        if !sane {
            px.clear();
            return nothing(Outcome::Failed("a view that is none".into()));
        }
        px.resize((view.w * view.h * 4) as usize, 0);
        if let Some(r) = d.route {
            self.route = (d.route_seq, r.to_vec());
            self.line = None;
        }
        let at = view.center;
        if self.pack.as_ref().is_some_and(|p| !covers(p, at)) {
            self.close();
        }
        if self.pack.is_none() {
            // Look again only after moving about a kilometre from the last empty answer.
            if self
                .none_at
                .is_some_and(|n| dtt_nav::geo::dist_m(n, at) <= 1000.0)
            {
                return nothing(Outcome::NoMap);
            }
            match open_at(&self.maps, at) {
                Ok(Some(p)) => {
                    self.pack = Some(p);
                    self.none_at = None;
                }
                Ok(None) => {
                    self.none_at = Some(at);
                    return nothing(Outcome::NoMap);
                }
                Err(e) => {
                    self.none_at = Some(at);
                    return nothing(Outcome::Failed(e.to_string()));
                }
            }
        }
        let pack = self.pack.as_mut().expect("opened above");
        let wanted = d.route_seq != 0 && d.route_seq == self.route.0;
        if wanted && self.line.is_none() {
            self.line = Some(Self::line_of(pack, &self.route.1));
        }
        let line: &[Pt] = match &self.line {
            Some(l) if wanted => l,
            _ => &[],
        };
        let over = Overlay {
            route: line,
            dest: line.last().copied(),
            car: d.car,
        };
        match render::draw(pack, &mut self.cache, view, d.theme, &over, px) {
            Ok((labels, _)) => Drawn {
                outcome: Outcome::Drawn,
                labels,
                credit: pack.header.credit.clone(),
            },
            Err(e) => {
                // A card pulled out, a damaged page: drop the pack and say so; the next frame
                // looks for a pack again.
                let e = e.to_string();
                self.close();
                self.none_at = None;
                nothing(Outcome::Failed(e))
            }
        }
    }
}

/// A label as it is sent.
pub fn label(l: &Label) -> serde_json::Value {
    serde_json::json!([l.at[0], l.at[1], l.kind, l.name])
}
