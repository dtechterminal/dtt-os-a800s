//! The map picture for the navigation screens (docs/NAVIGATION.md "Drawing on the camera").
//!
//! Drawing a map takes tens of milliseconds on the camera, so it happens in a worker thread at
//! low priority: the shell's loop asks for a frame, goes on answering keys, and picks the frame
//! up when it is ready. The worker owns the open pack and its caches; two picture buffers go
//! back and forth, so nothing is allocated per frame. The simulator and the tests use the same
//! worker inline, without a thread, so their pictures are reproducible.

use crate::assets::Font;
use crate::text;
use dtt_nav::format::Error;
use dtt_nav::geo::Pt;
use dtt_nav::reader::{FileSource, Pack, Source};
use dtt_nav::render::{self, Overlay, Theme, TileCache, View};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

/// Map picture width.
pub const MAP_W: i32 = crate::gfx::W;
/// Map picture height: the panel under the top band.
pub const MAP_H: i32 = crate::gfx::H - crate::dots::BAND_H;
/// The font of names on the map: the one style with all of Latin-1.
pub const LABEL_FONT: Font = Font::Line23;
/// Decoded tiles kept (bytes).
pub const TILE_CACHE: usize = 1 << 20;
/// Pack pages kept (8 KiB each).
pub const PAGE_CACHE: usize = 32;

/// Any pack source that can move to the worker thread.
pub type BoxSource = Box<dyn Source + Send>;

/// Finds the pack that covers a position.
pub trait Opener: Send {
    /// The pack holding `at`, or `None` when no pack covers it.
    fn open(&mut self, at: Pt) -> Result<Option<Pack<BoxSource>>, Error>;
    /// The route being driven, as `dtt_nav::session::encode` wrote it; `None` without one.
    fn route(&mut self) -> Option<Vec<u8>> {
        None
    }
}

/// Where the route being driven is kept.
pub enum RouteAt {
    /// A file (the camera's `/tmp/nav-follow/route.bin`, the route as the follower drives it).
    File(PathBuf),
    /// In memory (tests, the simulator).
    Bytes(Vec<u8>),
}

/// An opener that also knows the route.
pub struct Routed<O: Opener>(pub O, pub RouteAt);

impl<O: Opener> Opener for Routed<O> {
    fn open(&mut self, at: Pt) -> Result<Option<Pack<BoxSource>>, Error> {
        self.0.open(at)
    }
    fn route(&mut self) -> Option<Vec<u8>> {
        match &self.1 {
            RouteAt::Bytes(b) => Some(b.clone()),
            RouteAt::File(p) => {
                // A route is 44 bytes and four per edge; anything larger is not one.
                let len = std::fs::metadata(p).ok()?.len();
                (len <= 44 + 4 * dtt_nav::session::MAX_EDGES as u64)
                    .then(|| std::fs::read(p).ok())?
            }
        }
    }
}

/// Packs as files in a folder (`*.dttmap`), the camera's `/mnt/mmc/.dtt-maps`.
pub struct DirOpener(pub PathBuf);

impl Opener for DirOpener {
    fn open(&mut self, at: Pt) -> Result<Option<Pack<BoxSource>>, Error> {
        let Ok(dir) = std::fs::read_dir(&self.0) else {
            return Ok(None);
        };
        let mut paths: Vec<PathBuf> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == dtt_nav::format::EXT))
            .collect();
        paths.sort();
        let mut last_err = None;
        for p in paths {
            let Ok(f) = FileSource::open(&p) else {
                continue;
            };
            match Pack::open(Box::new(f) as BoxSource, PAGE_CACHE) {
                Ok(pack) if covers(&pack, at) => return Ok(Some(pack)),
                Ok(_) => {}
                // A damaged pack beside a good one must not hide the good one.
                Err(e) => last_err = Some(e),
            }
        }
        match last_err {
            Some(e) => Err(e),
            None => Ok(None),
        }
    }
}

/// One pack held in memory (tests, the simulator's fixture).
pub struct MemOpener(pub Vec<u8>);

impl Opener for MemOpener {
    fn open(&mut self, at: Pt) -> Result<Option<Pack<BoxSource>>, Error> {
        let pack = Pack::open(Box::new(self.0.clone()) as BoxSource, PAGE_CACHE)?;
        Ok(covers(&pack, at).then_some(pack))
    }
}

/// A route across the made-up town, from A Street to East Road, as the phone would send it
/// (tests, the simulator).
pub fn town_route(pack: Vec<u8>) -> Vec<u8> {
    use dtt_nav::{fixture::at, matcher, route, session};
    let mut p = Pack::open(pack, 64).expect("the fixture opens");
    let on = |p: &mut Pack<Vec<u8>>, pt| -> Vec<route::OnEdge> {
        matcher::snap(p, pt)
            .expect("readable")
            .iter()
            .map(|h| h.on())
            .collect()
    };
    let (a, b) = (on(&mut p, at(50.0, 200.0)), on(&mut p, at(2000.0, 608.0)));
    let (r, _) = route::route(&mut p, &a, &b, &route::Opts::default()).expect("a way");
    session::encode(&p.header.id, &r)
}

fn covers<S: Source>(p: &Pack<S>, at: Pt) -> bool {
    let (a, b) = (p.header.min, p.header.max);
    at.x >= a.x && at.x <= b.x && at.y >= a.y && at.y <= b.y
}

/// What to draw.
pub struct Request {
    /// Counts up; the frame carries it back.
    pub seq: u64,
    /// The view.
    pub view: View,
    /// Colours.
    pub theme: Theme,
    /// Which route to draw: the number the guidance feed gives it, 0 for none. The worker
    /// reads the route when the number changes.
    pub route_seq: u64,
    /// The car's position and heading.
    pub car: Option<(Pt, f64)>,
    /// A buffer to draw into (reused; any size).
    pub buf: Vec<u8>,
}

/// How a frame came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A map.
    Drawn,
    /// No pack on the card covers this place.
    NoMap,
    /// The pack could not be read (the message is for the log).
    Failed(String),
}

/// A finished frame.
pub struct Frame {
    /// The request's number.
    pub seq: u64,
    /// The view it shows.
    pub view: View,
    /// `MAP_W * MAP_H * 4` bytes.
    pub px: Vec<u8>,
    /// Names and where they belong; the screen places them (`render::place_labels`).
    pub labels: Vec<dtt_nav::render::Label>,
    /// How it went.
    pub outcome: Outcome,
    /// The pack's credit line (ODbL), when a map was drawn.
    pub credit: String,
}

/// Width and height of a map label, or `None` if the font cannot write it. A name is data
/// from a file: control characters and the private characters that stand for whole shaped
/// words on this screen are not written.
pub fn label_size(s: &str, _kind: u8) -> Option<(i32, i32)> {
    let ok = !s.is_empty()
        && s.chars().count() <= 80
        && s.chars()
            .all(|c| !c.is_control() && !crate::i18n::is_word(c))
        && text::covers(LABEL_FONT, s);
    ok.then(|| (text::measure(LABEL_FONT, s) + 4, 26))
}

struct Worker {
    opener: Box<dyn Opener>,
    pack: Option<Pack<BoxSource>>,
    cache: TileCache,
    /// Where the last search for a pack found none, so it is not repeated every frame.
    none_at: Option<Pt>,
    /// The route's number and line.
    route: (u64, Vec<Pt>),
}

impl Worker {
    fn new(opener: Box<dyn Opener>) -> Worker {
        Worker {
            opener,
            pack: None,
            cache: TileCache::new(TILE_CACHE),
            none_at: None,
            route: (0, Vec::new()),
        }
    }

    /// The line of the route numbered `seq`; empty when there is none, it is for another
    /// map, or it does not fit this one.
    fn load_route(&mut self, seq: u64) {
        self.route = (seq, Vec::new());
        let (Some(pack), true) = (&mut self.pack, seq != 0) else {
            return;
        };
        let Some((id, r)) = self
            .opener
            .route()
            .and_then(|b| dtt_nav::session::decode(&b))
        else {
            return;
        };
        if id == pack.header.id
            && dtt_nav::route::check(pack, &r, &dtt_nav::route::Opts::default()).is_ok()
            && let Ok((line, _)) = dtt_nav::route::line(pack, &r)
        {
            self.route.1 = line;
        }
    }

    fn release(&mut self) {
        self.pack = None;
        self.cache.clear();
        self.none_at = None;
        self.route = (0, Vec::new());
    }

    fn render(&mut self, mut req: Request) -> Frame {
        let at = req.view.center;
        if self.pack.as_ref().is_some_and(|p| !covers(p, at)) {
            self.pack = None;
            self.cache.clear();
        }
        let mut outcome = Outcome::Drawn;
        if self.pack.is_none() {
            // Look again only after moving about a kilometre from the last empty answer.
            let far = self
                .none_at
                .is_none_or(|n| dtt_nav::geo::dist_m(n, at) > 1000.0);
            if far {
                match self.opener.open(at) {
                    Ok(Some(p)) => {
                        self.pack = Some(p);
                        self.none_at = None;
                    }
                    Ok(None) => {
                        self.none_at = Some(at);
                        outcome = Outcome::NoMap;
                    }
                    Err(e) => {
                        self.none_at = Some(at);
                        outcome = Outcome::Failed(e.to_string());
                    }
                }
            } else {
                outcome = Outcome::NoMap;
            }
        }
        req.buf.resize((req.view.w * req.view.h * 4) as usize, 0);
        let mut labels = Vec::new();
        let mut credit = String::new();
        if req.route_seq != self.route.0 {
            self.load_route(req.route_seq);
        }
        if let Some(pack) = &mut self.pack {
            let over = Overlay {
                route: &self.route.1,
                dest: self.route.1.last().copied(),
                car: req.car,
            };
            match render::draw(
                pack,
                &mut self.cache,
                &req.view,
                req.theme,
                &over,
                &mut req.buf,
            ) {
                Ok((l, _)) => {
                    labels = l;
                    credit = pack.header.credit.clone();
                }
                Err(e) => {
                    // A card pulled out, a damaged page: drop the pack and say so; the next
                    // frame looks for a pack again.
                    self.pack = None;
                    self.cache.clear();
                    self.none_at = None;
                    outcome = Outcome::Failed(e.to_string());
                }
            }
        }
        Frame {
            seq: req.seq,
            view: req.view,
            px: req.buf,
            labels,
            outcome,
            credit,
        }
    }
}

enum Msg {
    Draw(Request),
    /// Close the pack and free the caches (the map left the screen).
    Release,
}

enum Mode {
    Inline(Box<Worker>, Option<Frame>),
    Thread(Sender<Msg>, Receiver<Frame>),
}

/// The map drawer: ask with [`Engine::request`], collect with [`Engine::poll`].
pub struct Engine {
    mode: Mode,
    pending: bool,
}

impl Engine {
    /// Draws inside [`Engine::request`] (simulator, tests).
    pub fn inline(opener: Box<dyn Opener>) -> Engine {
        Engine {
            mode: Mode::Inline(Box::new(Worker::new(opener)), None),
            pending: false,
        }
    }

    /// Draws in a worker thread at the lowest priority.
    pub fn threaded(opener: Box<dyn Opener>) -> std::io::Result<Engine> {
        let (tx, rx) = channel::<Msg>();
        let (ftx, frx) = channel::<Frame>();
        std::thread::Builder::new()
            .name("map".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                lower_priority();
                let mut w = Worker::new(opener);
                while let Ok(msg) = rx.recv() {
                    match msg {
                        Msg::Draw(req) => {
                            if ftx.send(w.render(req)).is_err() {
                                break;
                            }
                        }
                        Msg::Release => w.release(),
                    }
                }
            })?;
        Ok(Engine {
            mode: Mode::Thread(tx, frx),
            pending: false,
        })
    }

    /// A frame is being drawn.
    pub fn pending(&self) -> bool {
        self.pending
    }

    /// Asks for a frame; refused (the request's buffer comes back) while one is pending.
    pub fn request(&mut self, req: Request) -> Result<(), Vec<u8>> {
        if self.pending {
            return Err(req.buf);
        }
        match &mut self.mode {
            Mode::Inline(w, out) => *out = Some(w.render(req)),
            Mode::Thread(tx, _) => {
                if let Err(e) = tx.send(Msg::Draw(req)) {
                    return Err(match e.0 {
                        Msg::Draw(req) => req.buf,
                        Msg::Release => Vec::new(),
                    });
                }
            }
        }
        self.pending = true;
        Ok(())
    }

    /// Closes the pack and frees the tile and page caches until the next request.
    pub fn release(&mut self) {
        match &mut self.mode {
            Mode::Inline(w, _) => w.release(),
            Mode::Thread(tx, _) => {
                let _ = tx.send(Msg::Release);
            }
        }
    }

    /// The finished frame, if there is one.
    pub fn poll(&mut self) -> Option<Frame> {
        let f = match &mut self.mode {
            Mode::Inline(_, out) => out.take(),
            Mode::Thread(_, rx) => rx.try_recv().ok(),
        };
        if f.is_some() {
            self.pending = false;
        }
        f
    }
}

/// The map thread yields to everything else: recording, the shell's own loop.
fn lower_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: plain syscalls on the calling thread; a refusal only leaves the priority as is.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 15);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_nav::fixture;

    fn req(seq: u64, at: Pt) -> Request {
        Request {
            seq,
            view: View {
                center: at,
                m_per_px: 2.0,
                up_deg: 0.0,
                w: MAP_W,
                h: MAP_H,
                anchor: [448.0, 286.0],
            },
            theme: Theme::Day,
            route_seq: 0,
            car: Some((at, 0.0)),
            buf: Vec::new(),
        }
    }

    #[test]
    fn frames_come_back_from_the_thread_with_names_the_font_can_show() {
        let mut e = Engine::threaded(Box::new(MemOpener(fixture::town_pack()))).unwrap();
        e.request(req(1, fixture::junction(2, 2))).ok().unwrap();
        assert!(e.pending());
        assert!(
            e.request(req(2, fixture::junction(2, 2))).is_err(),
            "one at a time"
        );
        let f = loop {
            if let Some(f) = e.poll() {
                break f;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert_eq!((f.seq, &f.outcome), (1, &Outcome::Drawn));
        assert_eq!(f.px.len(), (MAP_W * MAP_H * 4) as usize);
        assert!(
            f.labels.iter().any(|l| l.name == "Testby"),
            "{:?}",
            f.labels
        );
        assert_eq!(f.credit, "© OpenStreetMap contributors");
        assert!(!e.pending());
        // Outside the pack: an empty frame that says so; the buffer is reused.
        let mut r = req(3, Pt::from_deg(10.0, 10.0));
        r.buf = f.px;
        e.request(r).ok().unwrap();
        let f = loop {
            if let Some(f) = e.poll() {
                break f;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert_eq!(f.outcome, Outcome::NoMap);
    }

    #[test]
    fn a_damaged_pack_is_an_outcome_not_a_crash() {
        let mut bytes = fixture::town_pack();
        // Damage every data page; the header still opens.
        for p in 1..bytes.len() / 8192 - 1 {
            bytes[p * 8192 + 3] ^= 1;
        }
        let mut e = Engine::inline(Box::new(MemOpener(bytes)));
        e.request(req(1, fixture::junction(2, 2))).ok().unwrap();
        let f = e.poll().unwrap();
        assert!(matches!(f.outcome, Outcome::Failed(_)), "{:?}", f.outcome);
        assert!(f.labels.is_empty());
    }

    #[test]
    fn labels_need_every_glyph() {
        assert!(label_size("Städtle", 0).is_some());
        assert!(label_size("თბილისი", 0).is_none());
    }
}
