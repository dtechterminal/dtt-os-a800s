//! The service: a socket, a thread for each connection (the shell, speedcamd and camweb have
//! one each at most), and leaving when nobody has asked for a while.
//!
//! It holds nothing between connections and writes no file. It reads the packs, which any
//! program may, and answers whoever may open its socket (group `dtt-nav`).

use std::io::{self, BufReader};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dtt_nav::geo::Pt;
use dtt_nav::reader::{FileSource, Pack};
use dtt_nav::render::{Theme, View};
use dtt_nav::{route, session};
use serde_json::{Value, json};

use crate::client::{Draw, Outcome};
use crate::draw::{Drawer, PAGE_CACHE, label};
use crate::drive::{Drive, open_pack};
use crate::wire::{recv, send};

/// Connections at once: three programs, and one of each that is just coming back.
const MAX_CONNECTIONS: usize = 8;

/// What it works on.
#[derive(Clone, Debug)]
pub struct Cfg {
    /// The packs' folder.
    pub maps: PathBuf,
    /// Pages of the pack (8 KiB each) kept in memory while a route is driven.
    pub drive_pages: usize,
}

impl Cfg {
    /// Packs in `maps`, everything else as on the camera.
    pub fn new(maps: impl Into<PathBuf>) -> Cfg {
        Cfg {
            maps: maps.into(),
            drive_pages: PAGE_CACHE,
        }
    }
}

/// Listens on `socket` until `stop`, or until nobody has been connected for `idle` while the
/// file `busy` (the route being driven) is not there.
pub fn serve(
    socket: &Path,
    cfg: &Cfg,
    idle: Option<Duration>,
    busy: &Path,
    stop: &AtomicBool,
) -> io::Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o660))?;
    listener.set_nonblocking(true)?;
    let open = Arc::new(AtomicUsize::new(0));
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((s, _)) => {
                last = Instant::now();
                if open.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    continue;
                }
                s.set_nonblocking(false)?;
                open.fetch_add(1, Ordering::Relaxed);
                let (open2, cfg) = (open.clone(), cfg.clone());
                let spawned = std::thread::Builder::new()
                    .name("client".into())
                    .stack_size(256 << 10)
                    .spawn(move || {
                        session(s, &cfg);
                        open2.fetch_sub(1, Ordering::Relaxed);
                    });
                if spawned.is_err() {
                    open.fetch_sub(1, Ordering::Relaxed);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if open.load(Ordering::Relaxed) > 0 {
                    last = Instant::now();
                } else if idle.is_some_and(|i| last.elapsed() >= i) && !busy.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e),
        }
    }
    let _ = std::fs::remove_file(socket);
    Ok(())
}

/// Answers one connection until it ends.
pub fn session(s: UnixStream, cfg: &Cfg) {
    let Ok(read) = s.try_clone() else { return };
    let mut read = BufReader::new(read);
    let mut write = s;
    let mut blob = Vec::new();
    let mut picture = Vec::new();
    let mut drawer: Option<Drawer> = None;
    let mut drive: Option<Drive> = None;
    // An end, a message that is none, a peer that is gone: the connection is over.
    while let Ok(Some(req)) = recv(&mut read, &mut blob) {
        let no = Vec::new();
        let (answer, bytes) = match req["op"].as_str() {
            Some("draw") => {
                let d = drawer.get_or_insert_with(|| {
                    lower_priority(15);
                    Drawer::new(&cfg.maps)
                });
                let answer = draw(d, &req, &blob, &mut picture);
                if send(&mut write, &answer, &picture).is_err() {
                    return;
                }
                continue;
            }
            Some("follow") => {
                drive = None;
                let number = req["number"].as_u64().unwrap_or(0);
                match Drive::start(&cfg.maps, &blob, number, cfg.drive_pages) {
                    Ok(d) => {
                        drive = Some(d);
                        (json!({"ok": true}), no)
                    }
                    Err(why) => (json!({"lost": why}), no),
                }
            }
            Some("fix") => match fix(&mut drive, &req) {
                Ok(x) => x,
                Err(why) => {
                    drive = None;
                    (json!({"lost": why}), no)
                }
            },
            Some("check") => (
                match check(cfg, &blob) {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"err": e}),
                },
                no,
            ),
            Some("verify") => {
                lower_priority(10);
                (
                    match verify(cfg, req["id"].as_str().unwrap_or("")) {
                        Ok(n) => json!({"bytes": n}),
                        Err(e) => json!({"err": e}),
                    },
                    no,
                )
            }
            _ => return,
        };
        if send(&mut write, &answer, &bytes).is_err() {
            return;
        }
    }
}

fn int(v: &Value) -> Option<i32> {
    v.as_i64().and_then(|n| i32::try_from(n).ok())
}

fn draw(d: &mut Drawer, req: &Value, blob: &[u8], px: &mut Vec<u8>) -> Value {
    let v = &req["view"];
    let view = (|| {
        Some(View {
            center: Pt {
                x: int(&v[0])?,
                y: int(&v[1])?,
            },
            m_per_px: v[2].as_f64()?,
            up_deg: v[3].as_f64()?,
            w: int(&v[4])?,
            h: int(&v[5])?,
            anchor: [v[6].as_f64()? as f32, v[7].as_f64()? as f32],
        })
    })();
    let Some(view) = view else {
        px.clear();
        return json!({"outcome": "failed", "failed": "a view that is none"});
    };
    let c = &req["car"];
    let car = (|| {
        let at = Pt {
            x: int(&c[0])?,
            y: int(&c[1])?,
        };
        Some((at, c[2].as_f64()?))
    })();
    let out = d.draw(
        &Draw {
            view,
            theme: if req["night"] == true {
                Theme::Night
            } else {
                Theme::Day
            },
            route_seq: req["route_seq"].as_u64().unwrap_or(0),
            route: (req["route"] == true).then_some(blob),
            car,
        },
        px,
    );
    let (outcome, failed) = match &out.outcome {
        Outcome::Drawn => ("drawn", None),
        Outcome::NoMap => ("no_map", None),
        Outcome::Failed(e) => ("failed", Some(e)),
    };
    json!({
        "outcome": outcome, "failed": failed, "credit": out.credit,
        "labels": out.labels.iter().map(label).collect::<Vec<_>>(),
    })
}

fn fix(drive: &mut Option<Drive>, req: &Value) -> Result<(Value, Vec<u8>), &'static str> {
    let d = drive.as_mut().ok_or("no route")?;
    let num = |k: &str| req[k].as_f64().ok_or("a fix that is none");
    let s = d.fix(
        num("t")?,
        Pt::from_deg(num("lat")?, num("lon")?),
        req["course"].as_f64(),
        num("speed")?,
    )?;
    let v = json!({
        "section": s.section, "dist_m": s.dist_m, "say": s.say, "arrived": s.arrived,
        "limit_kmh": s.limit_kmh,
    });
    if s.arrived {
        // Nothing more to follow: the pack is let go.
        *drive = None;
    }
    Ok((v, s.route.unwrap_or_default()))
}

fn check(cfg: &Cfg, bytes: &[u8]) -> Result<(), &'static str> {
    let (id, r) = session::decode(bytes).ok_or("impossible")?;
    let (mut pack, _) = open_pack(&cfg.maps, &id, PAGE_CACHE).map_err(|_| "map")?;
    // Nothing of the reason is sent back: it would say where the route goes.
    route::check(&mut pack, &r, &route::Opts::default())
        .map(|_| ())
        .map_err(|_| "impossible")
}

fn verify(cfg: &Cfg, id: &str) -> Result<u64, &'static str> {
    let src = FileSource::open(&cfg.maps.join(crate::PART)).map_err(|_| "unreadable")?;
    let mut p = Pack::open(src, 16).map_err(|_| "bad_pack")?;
    if p.header.id_hex() != id {
        return Err("wrong_id");
    }
    p.verify().map_err(|_| "bad_pack")
}

/// This thread yields to everything else: recording, the shell's own loop.
fn lower_priority(nice: i32) {
    #[cfg(target_os = "linux")]
    // SAFETY: plain syscalls on the calling thread; a refusal only leaves the priority as is.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, nice);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = nice;
}
