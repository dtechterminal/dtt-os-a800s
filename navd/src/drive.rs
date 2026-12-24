//! A drive along the route the phone sent, fix by fix ([`dtt_nav::session::Navigator`]).
//!
//! Privacy: nothing of the route, the position or the road names is logged.

use std::path::Path;

use dtt_nav::format::EXT;
use dtt_nav::geo::Pt;
use dtt_nav::reader::{CardSource, Pack, header_of};
use dtt_nav::route::Opts;
use dtt_nav::session::{self, Navigator, State};

use crate::client::Step;
use crate::draw::pack_files;

/// How often the pack file is looked at, seconds.
const FILE_CHECK_S: f64 = 5.0;

/// Opens the pack with `id` in `dir`: the file camweb names after the id first, then any
/// other pack file (one copied to the card with a computer).
pub fn open_pack(
    dir: &Path,
    id: &[u8; 16],
    pages: usize,
) -> Result<(Pack<CardSource>, CardSource), &'static str> {
    let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
    let named = dir.join(format!("{hex}.{EXT}"));
    let others = pack_files(dir).into_iter().filter(|p| *p != named);
    for p in std::iter::once(named.clone()).chain(others) {
        let Ok(mut src) = CardSource::open(&p) else {
            continue;
        };
        if header_of(&mut src).is_ok_and(|h| h.id == *id) {
            let file = src.clone();
            let pack = Pack::open(src, pages).map_err(|_| "the map is damaged")?;
            return Ok((pack, file));
        }
    }
    Err("the route's map is not on the card")
}

/// A drive.
pub struct Drive {
    pack: Pack<CardSource>,
    file: CardSource,
    nav: Navigator,
    /// The route's number: a new one after a wrong turn, so the screen reads the line again.
    number: u64,
    /// The edge the car is on and its limit.
    limit: Option<(u32, Option<u8>)>,
    looked: f64,
}

impl Drive {
    /// Starts along the route in `bytes` on its pack in `maps`.
    pub fn start(
        maps: &Path,
        bytes: &[u8],
        number: u64,
        pages: usize,
    ) -> Result<Drive, &'static str> {
        let (id, route) = session::decode(bytes).ok_or("the route file is not a route")?;
        let (mut pack, file) = open_pack(maps, &id, pages)?;
        let nav = Navigator::start(&mut pack, route, Opts::default())
            .map_err(|_| "the route does not fit the map")?;
        Ok(Drive {
            pack,
            file,
            nav,
            number,
            limit: None,
            looked: f64::NEG_INFINITY,
        })
    }

    /// One fix.
    pub fn fix(
        &mut self,
        t: f64,
        at: Pt,
        course: Option<f64>,
        speed: f64,
    ) -> Result<Step, &'static str> {
        // The route itself is in memory, so a card that was pulled or a pack that was removed
        // would only show at the next wrong turn. Look every few seconds whether the file is
        // still the one that was opened (a name lookup the kernel answers from memory).
        if t - self.looked >= FILE_CHECK_S {
            self.looked = t;
            self.file.check().map_err(|_| "the map is gone")?;
        }
        let course = course.filter(|c| c.is_finite() && speed >= 2.0);
        let tick = self
            .nav
            .fix(&mut self.pack, at, course, speed)
            .map_err(|_| "the map cannot be read")?;
        let route = tick.rerouted.then(|| {
            self.number += 1;
            session::encode(&self.pack.header.id, self.nav.route())
        });
        // The limit of the road being driven: only while on the route, where the road is
        // known for sure. One edge read when the car enters a new edge.
        let limit_kmh = if tick.state == State::On && tick.on.is_some() {
            let e = self.nav.edge();
            if self.limit.is_none_or(|(at, _)| at != e) {
                // Also how a pulled card shows while the car keeps to the route.
                let ed = self.pack.edge(e).map_err(|_| "the map cannot be read")?;
                self.limit = Some((e, (ed.limit_kmh > 0).then_some(ed.limit_kmh)));
            }
            self.limit.and_then(|(_, l)| l)
        } else {
            None
        };
        Ok(Step {
            section: serde_json::from_str(&session::section_json(&tick, self.number))
                .unwrap_or_default(),
            dist_m: tick.next.as_ref().map(|n| n.dist_m),
            say: tick.say,
            arrived: tick.state == State::Arrived,
            limit_kmh,
            route,
        })
    }
}
