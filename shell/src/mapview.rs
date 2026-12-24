//! The map picture for the navigation screens (docs/NAVIGATION.md "Drawing on the camera").
//!
//! The navigation add-on (navd) draws them; without it there is no map screen. Drawing takes
//! tens of milliseconds on the camera, so a thread waits for it: the shell's loop asks for a
//! frame, goes on answering keys, and picks the frame up when it is ready. Two picture buffers
//! go back and forth, so nothing is allocated per frame. The simulator and the tests run navd
//! in their own process and wait inline, so their pictures are reproducible.

use crate::assets::Font;
use crate::text;
use dtt_nav::geo::Pt;
use dtt_nav::render::{Theme, View};
use dtt_navd::client::{Conn, Draw, Drawn};
pub use dtt_navd::client::{Navd, Outcome};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

/// Map picture width.
pub const MAP_W: i32 = crate::gfx::W;
/// Map picture height: the panel under the top band.
pub const MAP_H: i32 = crate::gfx::H - crate::dots::BAND_H;
/// The font of names on the map: the one style with all of Latin-1.
pub const LABEL_FONT: Font = Font::Line23;
/// Where the route being driven is kept, as `dtt_nav::session::encode` wrote it.
pub enum RouteAt {
    /// A file (the camera's `/tmp/nav-follow/route.bin`, the route as the follower drives it).
    File(PathBuf),
    /// In memory (tests, the simulator).
    Bytes(Vec<u8>),
    /// Nowhere (tests).
    None,
}

impl RouteAt {
    fn read(&self) -> Option<Vec<u8>> {
        match self {
            RouteAt::Bytes(b) => Some(b.clone()),
            RouteAt::File(p) => {
                let len = std::fs::metadata(p).ok()?.len();
                (len <= dtt_navd::MAX_ROUTE_BYTES as u64).then(|| std::fs::read(p).ok())?
            }
            RouteAt::None => None,
        }
    }
}

/// What to draw.
pub struct Request {
    /// Counts up; the frame carries it back.
    pub seq: u64,
    /// The view.
    pub view: View,
    /// Colours.
    pub theme: Theme,
    /// Which route to draw: the number the guidance feed gives it, 0 for none. The route is
    /// read when the number changes.
    pub route_seq: u64,
    /// The car's position and heading.
    pub car: Option<(Pt, f64)>,
    /// A buffer to draw into (reused; any size).
    pub buf: Vec<u8>,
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

/// The connection to navd while the map is on the screen.
struct Link {
    navd: Navd,
    route: RouteAt,
    conn: Option<Conn>,
    /// The number of the route this connection has.
    sent: u64,
}

impl Link {
    fn new(navd: Navd, route: RouteAt) -> Link {
        Link {
            navd,
            route,
            conn: None,
            sent: 0,
        }
    }

    fn release(&mut self) {
        self.conn = None;
    }

    fn ask(&mut self, req: &mut Request) -> std::io::Result<Drawn> {
        let conn = match &mut self.conn {
            Some(c) => c,
            None => {
                self.sent = 0;
                self.conn.insert(self.navd.connect()?)
            }
        };
        let fresh = (req.route_seq != self.sent)
            .then(|| self.route.read())
            .flatten();
        let drawn = conn.draw(
            &Draw {
                view: req.view,
                theme: req.theme,
                route_seq: req.route_seq,
                route: fresh.as_deref(),
                car: req.car,
            },
            &mut req.buf,
        )?;
        if fresh.is_some() {
            self.sent = req.route_seq;
        }
        Ok(drawn)
    }

    fn render(&mut self, mut req: Request) -> Frame {
        let drawn = self.ask(&mut req).or_else(|e| {
            // navd left when nobody had asked for a while, or was started again: once more on
            // a new connection.
            if self.conn.take().is_none() {
                return Err(e);
            }
            self.ask(&mut req)
        });
        let drawn = drawn.unwrap_or_else(|e| {
            self.conn = None;
            Drawn {
                outcome: Outcome::Failed(format!("navd: {e}")),
                labels: Vec::new(),
                credit: String::new(),
            }
        });
        req.buf.resize((req.view.w * req.view.h * 4) as usize, 0);
        Frame {
            seq: req.seq,
            view: req.view,
            px: req.buf,
            labels: drawn.labels,
            outcome: drawn.outcome,
            credit: drawn.credit,
        }
    }
}

enum Msg {
    Draw(Request),
    /// The map left the screen.
    Release,
}

enum Mode {
    Inline(Box<Link>, Option<Frame>),
    Thread(Sender<Msg>, Receiver<Frame>),
}

/// The map drawer: ask with [`Engine::request`], collect with [`Engine::poll`]. navd draws
/// (docs/NAVIGATION.md "An add-on"); a thread of the shell waits for it.
pub struct Engine {
    mode: Mode,
    pending: bool,
}

impl Engine {
    /// Waits inside [`Engine::request`] (simulator, tests).
    pub fn inline(navd: Navd, route: RouteAt) -> Engine {
        Engine {
            mode: Mode::Inline(Box::new(Link::new(navd, route)), None),
            pending: false,
        }
    }

    /// Waits in a thread.
    pub fn threaded(navd: Navd, route: RouteAt) -> std::io::Result<Engine> {
        let (tx, rx) = channel::<Msg>();
        let (ftx, frx) = channel::<Frame>();
        std::thread::Builder::new()
            .name("map".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut link = Link::new(navd, route);
                while let Ok(msg) = rx.recv() {
                    match msg {
                        Msg::Draw(req) => {
                            if ftx.send(link.render(req)).is_err() {
                                break;
                            }
                        }
                        Msg::Release => link.release(),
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

    /// Lets navd go (and with it the pack and its caches) until the next request.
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

/// navd in this process on the made-up town's map (tests, the simulator): the folder is made
/// once and kept.
#[cfg(any(test, feature = "sim"))]
pub fn town_navd(pack: &[u8]) -> Navd {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "shell-town-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("a folder for the town's map");
    std::fs::write(dir.join("town.dttmap"), pack).expect("the town's map");
    Navd::Here(dtt_navd::server::Cfg::new(dir))
}

/// A route across the made-up town, from A Street to East Road, as the phone would send it
/// (tests, the simulator).
#[cfg(any(test, feature = "sim"))]
pub fn town_route(pack: Vec<u8>) -> Vec<u8> {
    use dtt_nav::{fixture::at, matcher, reader::Pack, route, session};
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
        let mut e = Engine::threaded(town_navd(&fixture::town_pack()), RouteAt::None).unwrap();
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
        let mut e = Engine::inline(town_navd(&bytes), RouteAt::None);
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
