//! The firmware's side: reaching `navd`, and what each program asks of it.

use std::io;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dtt_nav::geo::Pt;
use dtt_nav::render::{Label, Theme, View};
use serde_json::{Value, json};

use crate::wire::{recv, send};

/// How long a start of the service may take before its socket answers.
const START_WAIT: Duration = Duration::from_secs(8);
/// The longest wait for an answer: the card may be slow, but not this slow.
const ANSWER_WAIT: Duration = Duration::from_secs(60);

/// Where navd is.
#[derive(Clone, Debug)]
pub enum Navd {
    /// The service.
    Service {
        /// Its socket.
        socket: PathBuf,
        /// The supervisor's control socket, asked to start it when the socket does not answer
        /// (`None`: this program may not, or need not).
        supervisor: Option<PathBuf>,
    },
    /// In this process, on the packs in this folder (tests, the simulator, camweb's mock mode).
    #[cfg(feature = "server")]
    Here(crate::server::Cfg),
}

impl Navd {
    /// The camera's.
    pub fn camera(supervisor: Option<PathBuf>) -> Navd {
        Navd::Service {
            socket: crate::SOCKET.into(),
            supervisor,
        }
    }

    /// Connects, starting the service when it is not running.
    pub fn connect(&self) -> io::Result<Conn> {
        let s = match self {
            #[cfg(feature = "server")]
            Navd::Here(cfg) => {
                let (a, b) = UnixStream::pair()?;
                let cfg = cfg.clone();
                std::thread::Builder::new()
                    .name("navd".into())
                    .spawn(move || crate::server::session(b, &cfg))?;
                a
            }
            Navd::Service { socket, supervisor } => match UnixStream::connect(socket) {
                Ok(s) => s,
                Err(e) => {
                    let Some(sup) = supervisor else {
                        return Err(e);
                    };
                    start(sup)?;
                    let t0 = Instant::now();
                    loop {
                        match UnixStream::connect(socket) {
                            Ok(s) => break s,
                            Err(e) if t0.elapsed() >= START_WAIT => return Err(e),
                            Err(_) => std::thread::sleep(Duration::from_millis(100)),
                        }
                    }
                }
            },
        };
        s.set_read_timeout(Some(ANSWER_WAIT))?;
        s.set_write_timeout(Some(ANSWER_WAIT))?;
        Ok(Conn(s))
    }
}

/// Asks the supervisor for the service (supervisor/README.md "Control socket").
fn start(supervisor: &Path) -> io::Result<()> {
    let mut s = UnixStream::connect(supervisor)?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    s.write_all(b"{\"op\":\"start\",\"name\":\"navd\"}\n")?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    match serde_json::from_str::<Value>(&line) {
        Ok(v) if v["ok"] == true => Ok(()),
        _ => Err(io::Error::other(format!("supervisor: {}", line.trim()))),
    }
}

/// The add-on's file on this camera: `<pkg>/<slot>/bin/navd`, where the updater puts it and the
/// supervisor looks for it. The slot is the kernel command line's.
pub fn installed_file(pkg: &Path) -> PathBuf {
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let slot = cmdline
        .split_whitespace()
        .find_map(|t| t.strip_prefix("dtt.slot="))
        .filter(|s| *s == "b")
        .unwrap_or("a");
    pkg.join(slot).join("bin").join(crate::NAME)
}

/// A connection.
#[derive(Debug)]
pub struct Conn(UnixStream);

fn broken(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// What to draw.
#[derive(Clone, Copy, Debug)]
pub struct Draw<'a> {
    /// The view.
    pub view: View,
    /// Colours.
    pub theme: Theme,
    /// The number of the route to draw, 0 for none.
    pub route_seq: u64,
    /// That route's bytes, when this connection has not had them yet.
    pub route: Option<&'a [u8]>,
    /// The car's position and heading.
    pub car: Option<(Pt, f64)>,
}

/// How a picture came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A map.
    Drawn,
    /// No pack on the card covers this place.
    NoMap,
    /// The pack could not be read, or navd not reached (the message is for the log).
    Failed(String),
}

/// What came with a picture.
#[derive(Clone, Debug)]
pub struct Drawn {
    /// How it went.
    pub outcome: Outcome,
    /// Names and where they belong.
    pub labels: Vec<Label>,
    /// The pack's credit line (ODbL), when a map was drawn.
    pub credit: String,
}

/// navd's answer to a fix.
#[derive(Clone, Debug)]
pub struct Step {
    /// The `nav` section (`dtt_nav::session::section_json`).
    pub section: Value,
    /// Metres to the next manoeuvre.
    pub dist_m: Option<f64>,
    /// Clips to say now.
    pub say: Vec<String>,
    /// At the goal: the drive is over.
    pub arrived: bool,
    /// The limit of the road the car is on, when the map has one and the route is followed.
    pub limit_kmh: Option<u8>,
    /// The route after a wrong turn.
    pub route: Option<Vec<u8>>,
}

/// Why a drive cannot go on.
#[derive(Debug)]
pub enum Lost {
    /// navd says so: the map is gone or damaged, or the route does not fit it.
    Map(String),
    /// navd is gone.
    Navd(io::Error),
}

impl From<io::Error> for Lost {
    fn from(e: io::Error) -> Lost {
        Lost::Navd(e)
    }
}

fn point(v: &Value) -> Option<[f32; 2]> {
    Some([v[0].as_f64()? as f32, v[1].as_f64()? as f32])
}

impl Conn {
    fn ask(&mut self, v: &Value, blob: &[u8], back: &mut Vec<u8>) -> io::Result<Value> {
        send(&mut self.0, v, blob)?;
        recv(&mut self.0, back)?.ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    /// A map picture into `px` (`w * h * 4` bytes, whatever it held before).
    pub fn draw(&mut self, d: &Draw, px: &mut Vec<u8>) -> io::Result<Drawn> {
        let w = &d.view;
        let req = json!({
            "op": "draw",
            "view": [w.center.x, w.center.y, w.m_per_px, w.up_deg, w.w, w.h, w.anchor[0], w.anchor[1]],
            "night": d.theme == Theme::Night,
            "route_seq": d.route_seq,
            "route": d.route.is_some(),
            "car": d.car.map(|(p, h)| json!([p.x, p.y, h])),
        });
        let v = self.ask(&req, d.route.unwrap_or_default(), px)?;
        if px.len() != (w.w * w.h * 4) as usize {
            return Err(broken("a picture of another size"));
        }
        let labels = v["labels"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        Ok(Drawn {
            outcome: match v["outcome"].as_str() {
                Some("drawn") => Outcome::Drawn,
                Some("no_map") => Outcome::NoMap,
                _ => Outcome::Failed(v["failed"].as_str().unwrap_or("navd").to_owned()),
            },
            labels: labels
                .iter()
                .filter_map(|l| {
                    Some(Label {
                        at: point(l)?,
                        kind: l[2].as_u64()? as u8,
                        name: l[3].as_str()?.to_owned(),
                    })
                })
                .collect(),
            credit: v["credit"].as_str().unwrap_or("").to_owned(),
        })
    }

    /// Starts a drive; the routes found on the way are numbered from `number` on.
    pub fn follow(&mut self, route: &[u8], number: u64) -> Result<(), Lost> {
        let v = self.ask(
            &json!({"op": "follow", "number": number}),
            route,
            &mut Vec::new(),
        )?;
        lost(&v)
    }

    /// One fix of the drive.
    pub fn fix(
        &mut self,
        t: f64,
        at: (f64, f64),
        course: Option<f64>,
        speed: f64,
    ) -> Result<Step, Lost> {
        let mut route = Vec::new();
        let v = self.ask(
            &json!({"op": "fix", "t": t, "lat": at.0, "lon": at.1, "course": course, "speed": speed}),
            &[],
            &mut route,
        )?;
        lost(&v)?;
        if !v["section"].is_object() {
            return Err(Lost::Navd(broken("an answer without a section")));
        }
        Ok(Step {
            dist_m: v["dist_m"].as_f64(),
            say: v["say"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            arrived: v["arrived"] == true,
            limit_kmh: v["limit_kmh"].as_u64().and_then(|l| u8::try_from(l).ok()),
            route: (!route.is_empty()).then_some(route),
            section: v["section"].clone(),
        })
    }

    /// Whether a route can be driven on its map: every edge is there, follows the one before
    /// and breaks no restriction. `Err(Ok(why))`: `map` or `impossible`.
    pub fn check(&mut self, route: &[u8]) -> io::Result<Result<(), String>> {
        let v = self.ask(&json!({"op": "check"}), route, &mut Vec::new())?;
        Ok(match v["err"].as_str() {
            Some(e) => Err(e.to_owned()),
            None if v["ok"] == true => Ok(()),
            None => return Err(broken("no answer to a check")),
        })
    }

    /// Reads the uploaded pack whole and checks it; its length, or why it is refused.
    pub fn verify(&mut self, id: &str) -> io::Result<Result<u64, String>> {
        // As long as the card takes to read a pack of up to 2 GB.
        self.0.set_read_timeout(Some(Duration::from_secs(900)))?;
        let v = self.ask(&json!({"op": "verify", "id": id}), &[], &mut Vec::new())?;
        Ok(match (v["err"].as_str(), v["bytes"].as_u64()) {
            (Some(e), _) => Err(e.to_owned()),
            (None, Some(n)) => Ok(n),
            _ => return Err(broken("no answer to a check")),
        })
    }
}

fn lost(v: &Value) -> Result<(), Lost> {
    match v["lost"].as_str() {
        Some(why) => Err(Lost::Map(why.to_owned())),
        None => Ok(()),
    }
}
