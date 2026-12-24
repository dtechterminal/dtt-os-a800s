//! Turn-by-turn guidance: following the route the phone sent (docs/NAVIGATION.md "Camera
//! processes").
//!
//! With no route there is nothing here but one `stat` of the route file at each file check:
//! no thread, no pack, no GPS connection of its own. When `/tmp/nav/route.bin` appears or
//! changes, a **worker thread** asks the navigation add-on to follow it (navd, over its
//! socket: docs/NAVIGATION.md "An add-on"). navd reads the pack (the card) and answers each
//! fix; the thread waits for it, so a slow or pulled card never delays a speed-camera alert:
//! the main loop hands it fixes without waiting (a fix it has no time for is dropped) and gets
//! back the `nav` section and the clip ids to say.
//!
//! The main loop owns the speaker. [`Guide::take`] decides when a prompt may be said: after
//! what is playing, never into a camera callout that is due ([`camera_clear`]), and never
//! after its junction: a prompt that waited has its distance said anew, is cut to the
//! manoeuvre alone, or is dropped.
//!
//! Privacy: nothing of the route, the position or the road names is logged; the log says that
//! guidance started and how it ended.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Duration;

use dtt_nav::follow::now_m;
use dtt_nav::session;
use dtt_navd::client::{Lost, Navd, Step};
use serde_json::{Value, json};

use crate::engine::{EARLY_MARGIN_S, EARLY_SPEECH_S, Fix, warn_distance_m};

/// Where the route, navd and the follower's own files are.
#[derive(Debug, Clone)]
pub struct Paths {
    /// The route the phone sent (camweb's `/tmp/nav/route.bin`).
    pub route: PathBuf,
    /// The add-on that follows it.
    pub navd: Navd,
    /// The follower's folder (`/tmp/nav-follow`, RAM): `route.bin`, the route being driven
    /// (the phone's, or the one found after a wrong turn) for the screen's line, and
    /// `guidance.json`, the `nav` section for camweb.
    pub live: PathBuf,
}

impl Paths {
    /// The camera's.
    pub fn camera() -> Paths {
        Paths {
            route: "/tmp/nav/route.bin".into(),
            // camweb had navd check the route before it stored it, and navd stays while the
            // route is there, so this user needs no right to start it.
            navd: Navd::camera(None),
            live: "/tmp/nav-follow".into(),
        }
    }

    /// The route being driven, for the screen.
    pub fn live_route(&self) -> PathBuf {
        self.live.join("route.bin")
    }

    /// The `nav` section, for camweb.
    pub fn guidance(&self) -> PathBuf {
        self.live.join("guidance.json")
    }
}

/// A prompt on its own ("You have arrived", "Route recalculated") is not said later than this.
const ALONE_MAX_S: f64 = 12.0;
/// From the play command to the sound, as the engine counts it.
const LATENCY_S: f64 = 0.4;
/// The rest reminder waits when a manoeuvre is this near, seconds.
const REST_CLEAR_S: f64 = 20.0;
/// `guidance.json` is written at most this often, and at least every [`BEAT_S`].
const WRITE_EVERY_S: f64 = 1.0;
/// How often and how long navd is tried when it does not answer (the supervisor starts it
/// again after a crash).
const NAVD_TRIES: u32 = 10;
const NAVD_WAIT: Duration = Duration::from_secs(1);
const BEAT_S: f64 = 5.0;

/// From the worker.
enum Out {
    /// A fix was followed.
    Tick {
        /// The fix's time and speed.
        t: f64,
        speed: f64,
        step: Step,
    },
    /// Guidance cannot go on: the pack is gone or damaged, the route does not fit it, or navd
    /// is gone.
    Lost(String),
}

/// Something to say that waits for the speaker.
#[derive(Debug, Clone, PartialEq)]
struct Prompt {
    ids: Vec<String>,
    /// When it was made.
    t: f64,
    /// Metres to its junction then; `None`: it stands alone.
    dist_m: Option<f64>,
    speed: f64,
}

/// The camera ahead, as the alert engine sees it.
#[derive(Debug, Clone, Copy)]
pub struct CameraAhead {
    pub distance_m: f64,
    pub speed_mps: f64,
    pub limit_kmh: Option<u8>,
    /// Something was already said about this camera.
    pub said: bool,
}

/// Whether a sentence of `len_s` seconds started now ends clear of every callout that may be
/// due for the camera ahead. The alert engine skips a callout when the speaker is busy, so
/// guidance must never be talking then.
pub fn camera_clear(c: CameraAhead, len_s: f64) -> bool {
    let v = c.speed_mps.max(0.0);
    let d = c.distance_m;
    // Where the car is when the sentence has ended, a second to spare.
    let end = d - v * (len_s + LATENCY_S + 1.0);
    // The engine looks half a fix ahead.
    let ahead = v * (LATENCY_S + 0.5);
    if !c.said && d > 200.0 {
        // The early warning is due somewhere below this, by speed and the sentence's length.
        let early = warn_distance_m(v, c.limit_kmh)
            .max(200.0 + v * (EARLY_SPEECH_S + 2.0 + EARLY_MARGIN_S))
            .min(1000.0)
            + ahead;
        if end <= early {
            return false;
        }
    }
    ![200.0, 100.0, 10.0]
        .into_iter()
        .any(|m| m + ahead > end && m + ahead <= d + v)
}

/// How a prompt made `age_s` ago is said now, if at all: `secs` is how long ids take.
fn fitted(p: &Prompt, now: f64, secs: &dyn Fn(&[String]) -> f64) -> Option<Vec<String>> {
    let age = (now - p.t).max(0.0);
    let Some(dist) = p.dist_m else {
        return (age <= ALONE_MAX_S).then(|| p.ids.clone());
    };
    let v = p.speed.max(1.0);
    let left = dist - p.speed.max(0.0) * age;
    let fits = |ids: &[String]| secs(ids) + LATENCY_S <= left / v;
    if p.ids.first().is_some_and(|i| i.starts_with("nav_in_")) {
        // Early: the distance is said as it is now. Too near for that: the prompt at the
        // turn follows by itself.
        let mut ids = p.ids.clone();
        if age > 0.6 {
            ids[0] = session::distance_clip(left);
        }
        (left >= now_m(p.speed) * 1.5 && left >= 40.0 && fits(&ids)).then_some(ids)
    } else if fits(&p.ids) {
        Some(p.ids.clone())
    } else {
        // At the turn and short of time: the manoeuvre alone, without "then …".
        let short = &p.ids[..1.min(p.ids.len())];
        (!short.is_empty() && short.len() < p.ids.len() && fits(short)).then(|| short.to_vec())
    }
}

struct Worker {
    tx: SyncSender<Fix>,
}

/// The main loop's side of guidance.
pub struct Guide {
    paths: Paths,
    /// Wakes the main loop when the worker has something.
    wake: Option<UnixStream>,
    key: Option<(u64, u64, Option<std::time::SystemTime>)>,
    worker: Option<Worker>,
    rx: Option<Receiver<(u64, Out)>>,
    /// Numbers the workers; an old one's messages and files are ignored.
    generation: Arc<AtomicU64>,
    section: Option<Value>,
    pending: Option<Prompt>,
    /// The next manoeuvre: (metres, when, speed).
    next: Option<(f64, f64, f64)>,
    /// The map's limit where the car is: (km/h, when).
    limit: Option<(u8, f64)>,
    written: Option<String>,
    written_at: f64,
    /// What ended, for the log; taken by the daemon.
    pub log: Vec<String>,
    /// Answers taken from the worker so far.
    pub answers: u64,
}

impl Guide {
    pub fn new(paths: Paths, wake: Option<UnixStream>) -> Guide {
        Guide {
            paths,
            wake,
            key: None,
            worker: None,
            rx: None,
            generation: Arc::new(AtomicU64::new(0)),
            section: None,
            pending: None,
            next: None,
            limit: None,
            written: None,
            written_at: f64::NEG_INFINITY,
            log: Vec::new(),
            answers: 0,
        }
    }

    /// A route is being followed: fixes are wanted.
    pub fn following(&self) -> bool {
        self.worker.is_some()
    }

    /// The `nav` section; `None` without a route.
    pub fn section(&self) -> Option<&Value> {
        self.section.as_ref()
    }

    /// The map's limit on the road being driven, if the route is followed and the last fix
    /// that said so is fresh.
    pub fn limit_kmh(&self, now: f64) -> Option<u8> {
        self.limit.filter(|(_, t)| now - t <= 3.0).map(|(l, _)| l)
    }

    fn stop_worker(&mut self) {
        // The worker ends when its channel closes; it is not waited for (it may be
        // waiting for a card that was pulled).
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.worker = None;
        self.rx = None;
        self.pending = None;
        self.next = None;
        self.limit = None;
    }

    /// Looks at the route file (call at the file check, every few seconds): a new route
    /// starts a worker, a removed one ends guidance.
    pub fn check(&mut self, now: f64) {
        let key = std::fs::metadata(&self.paths.route).ok().map(|m| {
            use std::os::unix::fs::MetadataExt as _;
            (m.len(), m.ino(), m.modified().ok())
        });
        if key != self.key {
            self.key = key;
            let had = self.section.is_some();
            self.stop_worker();
            self.section = None;
            let _ = std::fs::remove_file(self.paths.live_route());
            if key.is_some() {
                self.start();
            } else if had {
                self.log
                    .push("guidance ended: the route was removed".into());
            }
        }
        self.write(now, true);
    }

    fn start(&mut self) {
        let generation = self.generation.load(Ordering::Relaxed);
        let (tx, rx) = sync_channel::<Fix>(2);
        let (otx, orx) = sync_channel::<(u64, Out)>(8);
        let to = ToGuide {
            generation,
            current: self.generation.clone(),
            tx: otx,
            wake: self.wake.as_ref().and_then(|w| w.try_clone().ok()),
        };
        let paths = self.paths.clone();
        let spawned = std::thread::Builder::new()
            .name("nav".into())
            .stack_size(256 << 10)
            .spawn(move || worker(&paths, rx, &to));
        match spawned {
            Ok(_) => {
                self.worker = Some(Worker { tx });
                self.rx = Some(orx);
                self.log.push("guidance: a route to follow".into());
            }
            Err(e) => self.lost(&format!("no thread: {e}")),
        }
    }

    fn lost(&mut self, why: &str) {
        self.stop_worker();
        self.section = Some(json!({"state": "lost", "route": 0, "left_m": 0, "left_s": 0}));
        self.log.push(format!("guidance ended: {why}"));
    }

    /// Hands a fix to the worker. Never waits: a fix it has no time for is dropped.
    pub fn fix(&mut self, f: &Fix) {
        if !f.valid || !f.lat.is_finite() || !f.lon.is_finite() {
            return;
        }
        if let Some(w) = &self.worker
            && let Err(TrySendError::Disconnected(_)) = w.tx.try_send(*f)
        {
            // It ended without a word (it cannot, short of a bug): say so on the screen.
            self.lost("the follower stopped");
        }
    }

    /// Takes what the worker sent. Returns whether guidance just ended with the map lost
    /// (the caller chimes once).
    pub fn drain(&mut self, now: f64) -> bool {
        let mut lost = false;
        while let Some(rx) = &self.rx {
            let Ok((generation, out)) = rx.try_recv() else {
                break;
            };
            if generation != self.generation.load(Ordering::Relaxed) {
                continue;
            }
            self.answers += 1;
            match out {
                Out::Lost(why) => {
                    self.lost(&why);
                    lost = true;
                }
                Out::Tick { t, speed, step } => {
                    self.section = Some(step.section);
                    self.next = step.dist_m.map(|d| (d, t, speed));
                    self.limit = step.limit_kmh.map(|l| (l, t));
                    if let Some(first) = step.say.first() {
                        // A newer prompt replaces one that is still waiting.
                        let alone = first == "nav_arrive" || first == "nav_rerouted";
                        self.pending = Some(Prompt {
                            dist_m: if alone { None } else { step.dist_m },
                            ids: step.say,
                            t,
                            speed,
                        });
                    }
                    if step.arrived {
                        // Nothing more to follow: navd let the pack go, the section stays
                        // until the route is removed.
                        let keep = self.pending.take();
                        self.stop_worker();
                        self.pending = keep;
                        self.log.push("guidance ended: arrived".into());
                    }
                }
            }
        }
        self.write(now, false);
        lost
    }

    /// The clips to say now, if a prompt waits and may be said: the speaker is free
    /// (`busy_s`), no camera callout is due while it lasts, and it ends before its junction.
    pub fn take(
        &mut self,
        now: f64,
        busy_s: f64,
        secs: &dyn Fn(&[String]) -> f64,
        camera: Option<CameraAhead>,
    ) -> Option<Vec<String>> {
        let p = self.pending.as_ref()?;
        let Some(ids) = fitted(p, now, secs) else {
            // Too late for it in any form.
            self.pending = None;
            return None;
        };
        if busy_s > 0.0 || camera.is_some_and(|c| !camera_clear(c, secs(&ids))) {
            return None;
        }
        self.pending = None;
        Some(ids)
    }

    /// A prompt as the worker would hand it over (tests).
    #[cfg(test)]
    pub fn set_pending(&mut self, ids: Vec<String>, t: f64, dist_m: Option<f64>, speed: f64) {
        self.pending = Some(Prompt {
            ids,
            t,
            dist_m,
            speed,
        });
    }

    /// A prompt waits for the speaker (the main loop then looks again soon).
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// The rest reminder keeps out of the way: a prompt waits, or a manoeuvre is near.
    pub fn quiet(&self, now: f64) -> bool {
        self.pending.is_some()
            || self.next.is_some_and(|(d, t, v)| {
                now - t < 5.0 && (d - v * (now - t)) / v.max(1.0) < REST_CLEAR_S
            })
    }

    /// Keeps `guidance.json` in step with the section: when it changed (at most once a
    /// second), and every few seconds so camweb can tell a live follower from a file left
    /// behind. `beat`: the file check's call.
    fn write(&mut self, now: f64, beat: bool) {
        let text = self.section.as_ref().map(Value::to_string);
        if text.is_none() {
            if self.written.take().is_some() {
                let _ = std::fs::remove_file(self.paths.guidance());
            }
            return;
        }
        let age = now - self.written_at;
        let due = if text == self.written {
            beat && age >= BEAT_S - 1.0
        } else {
            age >= WRITE_EVERY_S || self.written.is_none()
        };
        if due {
            let _ = write_whole(&self.paths.guidance(), text.as_deref().unwrap().as_bytes());
            self.written = text;
            self.written_at = now;
        }
    }

    /// At exit: nothing of ours is left in `/tmp`.
    pub fn finish(&mut self) {
        self.stop_worker();
        let _ = std::fs::remove_file(self.paths.guidance());
        let _ = std::fs::remove_file(self.paths.live_route());
        let _ = std::fs::remove_dir(&self.paths.live);
    }
}

/// Writes a file whole: a reader sees the old one or the new one.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.set_permissions(std::fs::Permissions::from_mode(0o644))?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// The worker's way back to the main loop.
struct ToGuide {
    generation: u64,
    current: Arc<AtomicU64>,
    tx: SyncSender<(u64, Out)>,
    wake: Option<UnixStream>,
}

impl ToGuide {
    fn live(&self) -> bool {
        self.current.load(Ordering::Relaxed) == self.generation
    }

    fn send(&self, out: Out) {
        // The main loop reads promptly; if it does not, a tick is dropped, not waited on.
        // The last word (arrived, lost) is never dropped.
        let last = match &out {
            Out::Lost(_) => true,
            Out::Tick { step, .. } => step.arrived,
        };
        if last {
            let _ = self.tx.send((self.generation, out));
        } else {
            let _ = self.tx.try_send((self.generation, out));
        }
        if let Some(w) = &self.wake {
            let _ = (&*w).write(b"n");
        }
    }
}

fn worker(paths: &Paths, rx: Receiver<Fix>, to: &ToGuide) {
    let publish = |bytes: &[u8]| {
        if to.live() {
            let _ = write_whole(&paths.live_route(), bytes);
        }
    };
    let len = std::fs::metadata(&paths.route).map_or(0, |m| m.len());
    let read = (len <= dtt_navd::MAX_ROUTE_BYTES as u64)
        .then(|| std::fs::read(&paths.route).ok())
        .flatten();
    let Some(mut route) = read else {
        return to.send(Out::Lost("the route file is not a route".into()));
    };
    // Numbers that differ from every other worker's, so the screen reads the line again.
    let mut number = to.generation << 16;
    let mut failures = 0;
    'navd: while to.live() {
        if failures >= NAVD_TRIES {
            return to.send(Out::Lost("the navigation add-on does not answer".into()));
        }
        if failures > 0 {
            std::thread::sleep(NAVD_WAIT);
        }
        let Ok(mut navd) = paths.navd.connect() else {
            failures += 1;
            continue;
        };
        match navd.follow(&route, number) {
            Ok(()) => publish(&route),
            Err(Lost::Map(why)) => return to.send(Out::Lost(why)),
            Err(Lost::Navd(_)) => {
                failures += 1;
                continue;
            }
        }
        while let Ok(mut f) = rx.recv() {
            // Behind (a slow card): only the newest fix matters.
            while let Ok(newer) = rx.try_recv() {
                f = newer;
            }
            let step = match navd.fix(f.t, (f.lat, f.lon), f.course_deg, f.speed_mps) {
                Ok(s) => s,
                Err(Lost::Map(why)) => return to.send(Out::Lost(why)),
                Err(Lost::Navd(_)) => {
                    // Started again by the supervisor: on from here, along the same route.
                    failures += 1;
                    number += 1;
                    continue 'navd;
                }
            };
            failures = 0;
            if let Some(new) = &step.route {
                route.clone_from(new);
                number += 1;
                publish(&route);
            }
            let arrived = step.arrived;
            to.send(Out::Tick {
                t: f.t,
                speed: f.speed_mps,
                step,
            });
            if arrived || !to.live() {
                return;
            }
        }
        return;
    }
}
