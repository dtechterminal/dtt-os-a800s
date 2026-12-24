//! speedcamd: the speed-camera alert service (speedcam/README.md).
//!
//! Threads:
//! - **GPS**: one long connection to the mux (`/tmp/gps.sock`, perf/README.md "Clients"):
//!   `subscribe`, then NMEA lines read on this thread alone, so the main loop never makes the
//!   mux wait (it drops slow readers). No `rate` lease (2 Hz is enough), never `mode`. While
//!   there is nothing to do (no list or alerts off, and no rest reminder) it holds no connection and is parked. It
//!   passes on a valid fix every 0.4 s at most ([`Thin`]: another client's lease can make the
//!   chip send 10 a second) and only the first fix of a no-fix spell, so the main loop sleeps
//!   while there is no fix. Not started at all in a bench run (`--sim-track`).
//! - **Main**: one `poll` over a wake socket (the GPS thread and the signal handler write to
//!   it) and the screen feed's sockets, with a timeout for the next timed thing (file check
//!   every 5 s, ring files to delete and (lab) the stock volume to put back, a fix going
//!   stale, the next fix of a sim track). Fixes go through the [`Engine`], speech through the
//!   [`Player`].
//!
//! It never touches recording: with cardv only `audioplay` (of our own ring files; also `AoVol`
//! with the speaker off, in a lab bench or with `speedcam_speak_when_speaker_off` on) goes to
//! its FIFO; with recorderd only `play` to its
//! audio socket. The recorder is never started or stopped.

use std::fs::File;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use dtt_core::speedcams::{self as sc, Settings, Types};
use perf::nmea::Assembler;
use serde_json::{Value, json};

use crate::engine::{Announcement, Callout, Engine, Fix, SpeechLen, Update};
use crate::feed::Feed;
use crate::geo::dist_bearing;
use crate::guide::{self, CameraAhead, Guide};
use crate::index::Index;
use crate::player::{Level, Outcome, Output, Player};
use crate::rest::Rest;
use crate::sim::Track;
use crate::speech::{self, ClipTimes, Voice};

/// Paths and timings.
#[derive(Debug, Clone)]
pub struct Opts {
    /// `/data/speedcams`.
    pub dir: PathBuf,
    /// `/tmp/gps.sock`.
    pub gps_socket: PathBuf,
    /// Where the sound goes (cardv's FIFO or recorderd's audio socket).
    pub output: Output,
    /// `/tmp/speedcam.sock` (`None`: no feed).
    pub feed_socket: Option<PathBuf>,
    /// How often the files are looked at.
    pub reload_every: Duration,
    /// Bench run (`--sim-track`): fixes from this track instead of the mux; then exit.
    pub sim: Option<Track>,
    /// Lab only (`--volume-min`, with `--sim-track`): the lowest non-zero level, also with the
    /// speaker off.
    pub volume_min: bool,
    /// Turn-by-turn guidance: the route file, the packs and the follower's folder (`None`:
    /// no guidance, as in a bench run).
    pub nav: Option<guide::Paths>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            dir: "/data/speedcams".into(),
            gps_socket: "/tmp/gps.sock".into(),
            output: Output::Cardv {
                fifo: "/tmp/cardv_fifo".into(),
                ring: "/tmp/dtt-speedcam".into(),
                stock_store: Some(crate::player::STOCK_STORE.into()),
            },
            feed_socket: Some("/tmp/speedcam.sock".into()),
            reload_every: Duration::from_secs(5),
            sim: None,
            volume_min: false,
            nav: Some(guide::Paths::camera()),
        }
    }
}

enum Msg {
    Fix(Fix),
    /// The mux connection closed or could not be made.
    Lost,
    Connected,
}

fn mono() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// The write end of the running service's wake socket, for [`wake_from_signal`].
static SIGNAL_WAKE: AtomicI32 = AtomicI32::new(-1);

/// For a signal handler: wakes the main loop (async-signal-safe: one `write`).
pub fn wake_from_signal() {
    let fd = SIGNAL_WAKE.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: a one-byte write from a static buffer to a non-blocking socket.
        unsafe {
            libc::write(fd, b"s".as_ptr().cast(), 1);
        }
    }
}

fn to_fix(f: &perf::nmea::Fix) -> Fix {
    Fix {
        t: mono(),
        valid: f.valid && f.lat.is_some() && f.lon.is_some(),
        lat: f.lat.unwrap_or(f64::NAN),
        lon: f.lon.unwrap_or(f64::NAN),
        speed_mps: f.speed_mps,
        course_deg: f.heading_deg,
    }
}

/// Hands a message to the main loop and wakes it.
struct ToMain {
    tx: SyncSender<Msg>,
    wake: UnixStream,
}

impl ToMain {
    fn send(&self, m: Msg) {
        // Never block on the main loop: a dropped fix is better than a slow reader.
        let _ = self.tx.try_send(m);
        let _ = (&self.wake).write(b"g");
    }
}

/// Shortest GPS time between two valid fixes passed on, ms: every one at the 2 Hz the engine's
/// debounces are made for, about 2 of 10 a second at 10 Hz.
const MIN_FIX_MS: i64 = 400;

/// Which fixes the main loop gets.
#[derive(Default)]
struct Thin {
    /// The last one passed on: valid, and its GPS time.
    last: Option<(bool, i64)>,
}

impl Thin {
    /// Whether to pass on a fix of GPS time `t_ms`: a change between valid and invalid always,
    /// of a no-fix spell only the first, a valid one when the last is long enough ago (or the
    /// GPS clock went back, as it does at midnight without a date).
    fn pass(&mut self, valid: bool, t_ms: i64) -> bool {
        let pass = match self.last {
            Some((true, at)) if valid => !(0..MIN_FIX_MS).contains(&(t_ms - at)),
            Some((was, _)) => was != valid,
            None => true,
        };
        if pass {
            self.last = Some((valid, t_ms));
        }
        pass
    }
}

/// The GPS thread: connected while `want` is set, parked otherwise.
fn gps_thread(socket: PathBuf, want: &AtomicBool, stop: &AtomicBool, to: ToMain) {
    let mut logged = false;
    while !stop.load(Ordering::Relaxed) {
        if !want.load(Ordering::Relaxed) {
            // The main loop unparks it when that changes or at stop.
            std::thread::park_timeout(Duration::from_secs(60));
            continue;
        }
        let conn = UnixStream::connect(&socket).and_then(|mut s| {
            s.write_all(b"subscribe\n")?;
            s.set_read_timeout(Some(Duration::from_secs(1)))?;
            Ok(s)
        });
        let s = match conn {
            Ok(s) => s,
            Err(e) => {
                if !logged {
                    eprintln!("speedcamd: GPS mux {}: {e}; retrying", socket.display());
                    logged = true;
                }
                to.send(Msg::Lost);
                std::thread::park_timeout(Duration::from_secs(2));
                continue;
            }
        };
        if logged {
            eprintln!("speedcamd: GPS mux connected");
            logged = false;
        }
        to.send(Msg::Connected);
        let mut r = io::BufReader::with_capacity(1024, s);
        let mut asm = Assembler::default();
        let mut line = String::new();
        let mut thin = Thin::default();
        while !stop.load(Ordering::Relaxed) && want.load(Ordering::Relaxed) {
            line.clear();
            match (&mut r).take(513).read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if !line.ends_with('\n') && line.len() > 512 {
                        // Over-long: skip to the end of the line.
                        let mut rest = Vec::new();
                        let _ = r.read_until(b'\n', &mut rest);
                        continue;
                    }
                    if line.starts_with('$')
                        && let Some(f) = asm.push(&line)
                    {
                        let fix = to_fix(&f);
                        if thin.pass(fix.valid, f.t_ms) {
                            to.send(Msg::Fix(fix));
                        }
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        to.send(Msg::Lost);
    }
}

type FileKey = (u64, u64, Option<SystemTime>);

fn key(p: &Path) -> Option<FileKey> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.ino(), m.modified().ok()))
}

/// How loud an alert is: the lab's lowest level, or `speedcam_volume`, and whether it is spoken
/// with the speaker off (`speedcam_speak_when_speaker_off`).
pub fn level_for(volume_min: bool, s: &Settings) -> Level {
    if volume_min {
        Level::LabMin
    } else if s.speak_when_speaker_off {
        Level::EvenWhenOff(s.volume)
    } else {
        Level::Setting(s.volume)
    }
}

/// What the main loop holds.
struct State {
    opts: Opts,
    index: Index,
    list_key: Option<FileKey>,
    voice: Option<Voice>,
    /// `None`: not loaded (alerts off or no list), so the pack is not in memory.
    voice_key: Option<Option<FileKey>>,
    settings: Settings,
    settings_key: Option<FileKey>,
    engine: Engine,
    rest: Rest,
    player: Player,
    gps: &'static str,
    /// The speaker is off (the last alert was silent for that).
    speaker_off: bool,
    last_fix_t: f64,
    last_update: Update,
    announced: u64,
    /// Bench run: (start, the track's first time).
    sim_start: Option<(f64, f64)>,
    /// Turn-by-turn guidance; `None` in a bench run.
    guide: Option<Guide>,
    /// The voice pack's clip lengths, for timing guidance prompts.
    times: Option<ClipTimes>,
    /// The camera something was last said about, and the last fix's speed: guidance keeps
    /// out of the way of the callouts still to come for it.
    spoke_cam: Option<u32>,
    last_speed: f64,
    /// What was said, in order (tests): when, the clip ids, how many samples.
    #[cfg(test)]
    said: Vec<(f64, String, usize)>,
}

impl State {
    /// Nothing loaded, no guidance yet.
    fn new(opts: Opts, sim: bool) -> State {
        State {
            player: Player::new(opts.output.clone()),
            opts,
            index: Index::default(),
            list_key: None,
            voice: None,
            voice_key: None,
            settings: Settings::default(),
            settings_key: None,
            engine: Engine::new(),
            rest: Rest::default(),
            gps: if sim { "sim" } else { "no_mux" },
            speaker_off: false,
            last_fix_t: 0.0,
            last_update: Update::default(),
            announced: 0,
            sim_start: None,
            guide: None,
            times: None,
            spoke_cam: None,
            last_speed: 0.0,
            #[cfg(test)]
            said: Vec::new(),
        }
    }

    fn sim(&self) -> bool {
        self.opts.sim.is_some()
    }

    fn reload(&mut self) {
        // A bench track with its own cameras: those, all types, alerts on (settings for the
        // volume only).
        let sim_cams = self
            .opts
            .sim
            .as_ref()
            .is_some_and(|t| !t.cameras.is_empty());
        if !sim_cams {
            self.reload_list();
        }
        let sp = self.opts.dir.join(sc::SETTINGS_FILE);
        let k = key(&sp);
        if k != self.settings_key {
            self.settings_key = k;
            let s = std::fs::read(&sp)
                .map(|b| Settings::from_json(&b))
                .unwrap_or_default();
            if s != self.settings {
                self.engine.reset();
                self.settings = s;
                // Known again at the next alert.
                self.speaker_off = false;
            }
        }
        if self.sim() {
            self.settings.alerts = true;
        }
        if sim_cams {
            self.settings.types = Types::All;
        }
        let s = &self.settings;
        self.engine
            .set_overspeed(s.overspeed.then_some(f64::from(s.overspeed_tolerance)));
        self.rest.set(if self.sim() { 0 } else { s.rest_min });
        // The voice pack (its file open, its header in memory) is held only while something can be said.
        if self.wants_gps() {
            self.reload_voice();
        } else if self.voice_key.is_some() {
            self.voice = None;
            self.times = None;
            self.voice_key = None;
        }
    }

    fn reload_list(&mut self) {
        let lp = self.opts.dir.join(sc::STORE_FILE);
        let k = key(&lp);
        if k == self.list_key {
            return;
        }
        self.list_key = k;
        self.engine.reset();
        let read = |_| File::open(&lp).and_then(|f| sc::read_store(&mut io::BufReader::new(f)));
        match k.map(read) {
            None => {
                if !self.index.is_empty() {
                    eprintln!("speedcamd: no list");
                }
                self.index = Index::default();
            }
            Some(Ok(mut st)) => {
                eprintln!(
                    "speedcamd: list {} loaded: {} cameras {:?}",
                    st.summary.version,
                    st.cameras.len(),
                    sc::count_by_kind(&st.cameras)
                );
                let mut cams = std::mem::take(&mut st.cameras);
                cams.shrink_to_fit();
                self.index = Index::new(cams);
            }
            Some(Err(e)) => {
                eprintln!("speedcamd: list {} ignored: {e}", lp.display());
                self.index = Index::default();
            }
        }
    }

    fn reload_voice(&mut self) {
        let vp = self.opts.dir.join(sc::VOICE_FILE);
        let k = key(&vp);
        if self.voice_key == Some(k) {
            return;
        }
        self.voice_key = Some(k);
        let voice = match Voice::open(&vp) {
            None => None,
            Some(Ok(v)) => {
                eprintln!("speedcamd: voice pack {} ({})", v.label(), v.id());
                Some(v)
            }
            Some(Err(e)) => {
                eprintln!("speedcamd: voice pack ignored ({e}); chime only");
                None
            }
        };
        // The engine needs each sentence's length (the early warning must end before the
        // 200 m mark): from the pack's header, or the chime's.
        let len: SpeechLen = match &voice {
            Some(v) => {
                let t = v.times();
                SpeechLen(Arc::new(move |a| t.seconds_for(a)))
            }
            None => SpeechLen(Arc::new(|a| speech::seconds(&speech::chime_for(a)))),
        };
        self.engine.set_speech_len(Some(len));
        self.times = voice.as_ref().map(Voice::times);
        self.voice = voice;
    }

    fn active(&self) -> bool {
        self.settings.alerts && !self.index.is_empty()
    }

    /// Something to do with a fix: camera alerts, the rest reminder, or a route to follow.
    fn wants_gps(&self) -> bool {
        self.active() || self.rest.on() || self.guide.as_ref().is_some_and(Guide::following)
    }

    fn level(&self) -> Level {
        level_for(self.opts.volume_min, &self.settings)
    }

    fn section(&self, now: f64) -> Value {
        let alert = self
            .last_update
            .target
            .filter(|t| t.distance_m <= 1000.0)
            .map(|t| {
                json!({"distance_m": ((t.distance_m / 10.0).round() * 10.0) as u32,
                   "type": t.kind.name(), "limit_kmh": t.limit_kmh, "over": t.over})
            });
        let silent = self.level().is_zero() || self.speaker_off;
        json!({
            "enabled": self.active(),
            "cameras": self.index.len(),
            "voice": if silent { "off" } else if self.voice.is_some() { "pack" } else { "chime" },
            "gps": self.gps,
            "alert": if self.active() { alert.unwrap_or(Value::Null) } else { Value::Null },
            // Minutes driven, for the minute the rest reminder is on the screen.
            "rest_min": self.rest.shown(now),
        })
    }

    fn on_fix(&mut self, f: Fix) {
        self.last_fix_t = f.t;
        self.last_speed = f.speed_mps;
        self.gps = if f.valid { "fix" } else { "no_fix" };
        // The road's limit from the map, while a route is followed: for cameras without one.
        let road = self.guide.as_ref().and_then(|g| g.limit_kmh(f.t));
        self.engine.set_road_limit(road);
        if self.active() {
            // Cameras first: an alert goes before a turn.
            self.cameras(f);
        } else {
            self.last_update = Update::default();
        }
        if let Some(g) = &mut self.guide {
            g.fix(&f);
        }
        self.guidance(f.t);
        // After a camera ahead has been passed, after a turn, and not into another sentence.
        let quiet = self.last_update.target.is_some()
            || self.player.busy_s(f.t) > 0.0
            || self.guide.as_ref().is_some_and(|g| g.quiet(f.t));
        if self.rest.fix(f.t, f.valid, f.speed_mps, quiet) {
            self.say_rest(&f);
        }
    }

    /// Looks at the route file (with the other files, every few seconds).
    fn check_route(&mut self, now: f64) {
        if let Some(g) = &mut self.guide {
            g.check(now);
        }
        self.guide_log();
    }

    fn guide_log(&mut self) {
        if let Some(g) = &mut self.guide {
            for l in g.log.drain(..) {
                eprintln!("speedcamd: {l}");
            }
        }
    }

    /// Takes what the follower sent and says a prompt that is due and may be said now.
    fn guidance(&mut self, now: f64) {
        let Some(g) = &mut self.guide else { return };
        let lost = g.drain(now);
        self.guide_log();
        if lost {
            // Once, so the driver looks: the screen says that the map cannot be read.
            let how = self.play(&speech::nav_chime(), now);
            eprintln!("speedcamd: guidance: the chime for its end: {how}");
            return;
        }
        let Some(g) = &mut self.guide else { return };
        if !g.waiting() {
            return;
        }
        let chime = speech::seconds(&speech::nav_chime());
        let times = self.times.as_ref();
        let secs = |ids: &[String]| match times {
            Some(t) if t.has_all(ids) => t.seconds_of(ids),
            _ => chime,
        };
        let camera = self
            .last_update
            .target
            .filter(|_| self.settings.alerts)
            .map(|t| CameraAhead {
                distance_m: t.distance_m,
                speed_mps: self.last_speed,
                limit_kmh: t.limit_kmh,
                said: self.spoke_cam == Some(t.cam),
            });
        let Some(ids) = g.take(now, self.player.busy_s(now), &secs, camera) else {
            return;
        };
        // The guidance clips are optional in a pack: all of them, or the chime.
        let samples = self
            .voice
            .as_ref()
            .filter(|v| ids.iter().all(|i| v.has(i)))
            .and_then(|v| v.render(&ids))
            .unwrap_or_else(speech::nav_chime);
        let how = self.play(&samples, now);
        #[cfg(test)]
        self.said.push((now, ids.join(" "), samples.len()));
        // Not which way: where the car goes is not for the log.
        eprintln!(
            "speedcamd: guidance: a prompt, {:.1} s: {how}",
            speech::seconds(&samples)
        );
    }

    fn cameras(&mut self, f: Fix) {
        let types = self.settings.types;
        let busy = self.player.busy_s(f.t);
        let u = self
            .engine
            .update(&self.index, &f, |c| types.allows(c.kind), busy);
        for p in &u.passed {
            if p.announced {
                // Never which one (no id, no index in the list): the list is public, and the
                // log goes into problem reports.
                eprintln!(
                    "speedcamd: {}passed a {} camera (closest {:.0} m)",
                    self.stamp(f.t),
                    self.index.cameras[p.cam as usize].kind.name(),
                    p.closest_m
                );
            }
        }
        if let Some(a) = u.announce {
            self.spoke_cam = Some(a.cam);
            self.say(&a, &f);
        }
        self.last_update = u;
    }

    /// `sim 31.5 s: ` in a bench run.
    fn stamp(&self, t: f64) -> String {
        match self.sim_start {
            Some((t0, _)) => format!("sim {:.1} s: ", t - t0),
            None => String::new(),
        }
    }

    /// Plays it; returns how it went, for the log.
    fn play(&mut self, samples: &[i16], t: f64) -> String {
        let out = self.player.play(samples, self.level(), t);
        self.speaker_off = matches!(out, Outcome::Silent(crate::player::Silence::SpeakerOff));
        match &out {
            Outcome::Played { volume } => {
                self.announced += 1;
                match self.player.output() {
                    Output::Cardv { .. } => format!("played ({volume} dB)"),
                    Output::Recorderd { .. } => format!("played (volume {volume})"),
                }
            }
            Outcome::Silent(why) => format!("screen only ({})", why.name()),
            Outcome::Failed => "screen only (recorder did not take it)".into(),
        }
    }

    fn say_rest(&mut self, f: &Fix) {
        let samples = self
            .voice
            .as_ref()
            .and_then(|v| v.render(&[sc::CLIP_REST.to_string()]))
            .unwrap_or_else(speech::rest_chime);
        let how = self.play(&samples, f.t);
        #[cfg(test)]
        self.said
            .push((f.t, sc::CLIP_REST.to_string(), samples.len()));
        eprintln!(
            "speedcamd: rest reminder after {} min of driving: {how}",
            self.rest.shown(f.t).unwrap_or(0)
        );
    }

    fn say(&mut self, a: &Announcement, f: &Fix) {
        let samples = self
            .voice
            .as_ref()
            .and_then(|v| v.render(&v.clips(a)))
            .unwrap_or_else(|| speech::chime_for(a));
        let how = self.play(&samples, f.t);
        #[cfg(test)]
        self.said.push((
            f.t,
            self.voice
                .as_ref()
                .map_or_else(|| speech::clips(a), |v| v.clips(a))
                .join(" "),
            samples.len(),
        ));
        let over = if a.over { ", over the limit" } else { "" };
        let what = match a.callout {
            Callout::Early { distance_m } => format!(
                "{} ahead, in {distance_m} m{}",
                a.kind.name(),
                a.limit_kmh
                    .map(|l| format!(", limit {l}"))
                    .unwrap_or_default()
            ),
            Callout::At(m) => format!("{m} m{over}"),
            Callout::Over => "over the limit".into(),
        };
        let c = self.index.cameras[a.cam as usize];
        let d = dist_bearing(f.lat, f.lon, c.lat(), c.lon()).0;
        eprintln!(
            "speedcamd: {}say \"{what}\" at {d:.0} m, {:.0} km/h, {:.1} s of {}: {how}",
            self.stamp(f.t),
            f.speed_mps * 3.6,
            speech::seconds(&samples),
            if self.voice.is_some() {
                "speech"
            } else {
                "chime"
            },
        );
    }
}

/// The poll set: the wake socket and the feed's sockets.
fn wait(wake: &UnixStream, feed: Option<&Feed>, timeout_s: f64) {
    let mut fds = vec![libc::pollfd {
        fd: wake.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    if let Some(f) = feed {
        fds.extend(f.fds().into_iter().map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        }));
    }
    let ms = (timeout_s.clamp(0.0, 60.0) * 1000.0).ceil() as libc::c_int;
    // SAFETY: `fds` is a live array of `fds.len()` pollfd structs.
    unsafe {
        libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms);
    }
    let mut buf = [0u8; 64];
    while matches!((&*wake).read(&mut buf), Ok(n) if n > 0) {}
}

/// Runs until `stop` is set (or, for a bench run, the track and its last sound are over).
pub fn run(opts: Opts, stop: &AtomicBool) -> io::Result<()> {
    let mut feed = match &opts.feed_socket {
        Some(p) => Some(Feed::bind(p)?),
        None => None,
    };
    let (wake_rx, wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    SIGNAL_WAKE.store(wake_tx.as_raw_fd(), Ordering::Relaxed);
    let want = AtomicBool::new(false);
    let (tx, rx): (SyncSender<Msg>, Receiver<Msg>) = sync_channel(64);
    let sim = opts.sim.is_some();
    let res = std::thread::scope(|s| -> io::Result<()> {
        let gps = if sim {
            drop(tx);
            None
        } else {
            let to = ToMain {
                tx,
                wake: wake_tx.try_clone()?,
            };
            let (sock, want, stop) = (opts.gps_socket.clone(), &want, stop);
            Some(
                std::thread::Builder::new()
                    .name("gps".into())
                    .stack_size(128 << 10)
                    .spawn_scoped(s, move || gps_thread(sock, want, stop, to))?,
            )
        };
        let mut st = State::new(opts, sim);
        if !sim && let Some(paths) = st.opts.nav.clone() {
            st.guide = Some(Guide::new(paths, wake_tx.try_clone().ok()));
        }
        let track = st.opts.sim.take();
        if let Some(t) = &track {
            if !t.cameras.is_empty() {
                st.index = Index::new(t.cameras.clone());
            }
            st.sim_start = Some((mono(), t.fixes[0].t));
            eprintln!(
                "speedcamd: bench run: {} fixes over {:.1} s, {} through {}{}",
                t.fixes.len(),
                t.duration_s(),
                if t.cameras.is_empty() {
                    "the stored list".to_string()
                } else {
                    format!("{} track camera(s)", t.cameras.len())
                },
                st.player.output().name(),
                if st.opts.volume_min {
                    ", lowest volume (lab)"
                } else {
                    ""
                },
            );
        }
        st.opts.sim = track.as_ref().map(|t| Track {
            cameras: t.cameras.clone(),
            fixes: Vec::new(),
        });
        st.check_route(mono());
        st.reload();
        let mut next_reload = mono() + st.opts.reload_every.as_secs_f64();
        let mut sim_next = 0usize;
        let mut sim_done_at: Option<f64> = None;
        while !stop.load(Ordering::Relaxed) {
            let wanted = st.wants_gps();
            if want.swap(wanted, Ordering::Relaxed) != wanted
                && let Some(g) = &gps
            {
                g.thread().unpark();
            }
            // Sleep until the next timed thing.
            let now = mono();
            let mut until = next_reload;
            if let Some(t) = st.player.next_tick() {
                until = until.min(t);
            }
            if st.gps == "fix" {
                until = until.min(st.last_fix_t + 3.0);
            }
            if let Some(t) = st.rest.next_tick(now) {
                until = until.min(t);
            }
            if st.guide.as_ref().is_some_and(Guide::waiting) {
                // A prompt waits for the speaker or for a camera callout to pass.
                until = until.min(now + st.player.busy_s(now).clamp(0.1, 0.3));
            }
            if let (Some(t), Some((t0, f0))) = (&track, st.sim_start)
                && let Some(f) = t.fixes.get(sim_next)
            {
                until = until.min(t0 + f.t - f0);
            }
            if let Some(end) = sim_done_at {
                until = until.min(end);
            }
            wait(&wake_rx, feed.as_ref(), until - now);
            loop {
                match rx.try_recv() {
                    Ok(Msg::Fix(f)) => st.on_fix(f),
                    Ok(Msg::Lost) => {
                        st.gps = "no_mux";
                        st.last_update = Update::default();
                    }
                    Ok(Msg::Connected) => st.gps = "no_fix",
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
            if let (Some(t), Some((t0, f0))) = (&track, st.sim_start) {
                while let Some(f) = t.fixes.get(sim_next)
                    && mono() >= t0 + f.t - f0
                {
                    sim_next += 1;
                    st.on_fix(Fix {
                        t: mono(),
                        valid: f.valid,
                        lat: f.lat,
                        lon: f.lon,
                        speed_mps: f.speed_mps,
                        course_deg: f.course_deg,
                    });
                    st.gps = "sim";
                }
                if sim_next >= t.fixes.len() && sim_done_at.is_none() {
                    // Let the last sound and the volume put-back finish.
                    sim_done_at = Some(
                        st.player
                            .next_tick()
                            .unwrap_or(0.0)
                            .max(st.player.busy_until)
                            .max(mono())
                            + 0.2,
                    );
                }
            }
            if st.gps == "fix" && mono() - st.last_fix_t > 3.0 {
                st.gps = "no_fix";
                st.last_update = Update::default();
            }
            st.player.tick(mono());
            st.guidance(mono());
            if mono() >= next_reload {
                next_reload = mono() + st.opts.reload_every.as_secs_f64();
                st.check_route(mono());
                st.reload();
            }
            if let Some(f) = feed.as_mut() {
                f.publish_nav(
                    st.guide
                        .as_ref()
                        .and_then(|g| g.section().cloned())
                        .unwrap_or(Value::Null),
                );
                f.publish(st.section(mono()));
                f.poll();
            }
            if sim_done_at.is_some_and(|t| mono() >= t) {
                eprintln!(
                    "speedcamd: bench run done: {} announcement(s) played",
                    st.announced
                );
                break;
            }
        }
        st.player.finish();
        if let Some(g) = &mut st.guide {
            g.finish();
        }
        if sim && let Output::Cardv { ring, .. } = st.player.output() {
            // A bench run leaves nothing in /tmp (its last sound is over by now).
            let _ = std::fs::remove_dir_all(ring);
        }
        want.store(false, Ordering::Relaxed);
        stop.store(true, Ordering::Relaxed);
        if let Some(g) = &gps {
            g.thread().unpark();
        }
        Ok(())
    });
    SIGNAL_WAKE.store(-1, Ordering::Relaxed);
    res
}

#[cfg(test)]
#[path = "guide_tests.rs"]
mod guide_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::travel;

    fn store_one(data: &Path, lat: f64, lon: f64) {
        let doc = format!(
            r#"{{"format":"dtt-speedcams","v":1,"version":"t","fetched_at":"2026-12-20T00:00:00Z","sources":[],
               "cameras":[{{"id":"east300","lat":{lat},"lon":{lon},"type":"speed_fixed","limit_kmh":null,"bearing_deg":90,"bidirectional":false,"layer":"osm"}}]}}"#
        );
        let list = sc::parse_json(doc.as_bytes()).unwrap();
        std::fs::write(data.join(sc::STORE_FILE), sc::encode_store(&list)).unwrap();
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("speedcamd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        dir
    }

    /// The whole service against perf's simulated mux (a real Mux over a pty with a synthetic
    /// drive east from perf::sim::ORIGIN): a camera 300 m east of the start is announced.
    #[test]
    fn end_to_end_with_the_simulated_mux() {
        let dir = tmp("e2e");
        let data = dir.join("data");
        let (lat, lon) = travel(perf::sim::ORIGIN.0, perf::sim::ORIGIN.1, 90.0, 300.0);
        store_one(&data, lat, lon);
        let fifo = dir.join("cardv_fifo");
        std::fs::File::create(&fifo).unwrap();
        let store = dir.join("cgi_config.bin");
        std::fs::write(&store, b"Camera.Menu.ApkGetVol=VOL10;;\n").unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let sock = dir.join("gps.sock");
        let sim = perf::sim::spawn(&sock, 4.0, stop.clone()).unwrap();
        let opts = Opts {
            dir: data,
            gps_socket: sock,
            output: Output::Cardv {
                fifo: fifo.clone(),
                ring: dir.join("ring"),
                stock_store: Some(store),
            },
            feed_socket: Some(dir.join("speedcam.sock")),
            reload_every: Duration::from_millis(200),
            sim: None,
            volume_min: false,
            nav: None,
        };
        let st2 = stop.clone();
        let h = std::thread::spawn(move || run(opts, &st2));
        // Watch the feed while it drives.
        let mut seen_alert = false;
        let t0 = Instant::now();
        let s = loop {
            if let Ok(s) = UnixStream::connect(dir.join("speedcam.sock")) {
                break s;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        (&s).write_all(b"subscribe\n").unwrap();
        s.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut r = io::BufReader::new(s);
        let mut line = String::new();
        while t0.elapsed() < Duration::from_secs(12) {
            line.clear();
            if r.read_line(&mut line).is_ok()
                && let Ok(v) = serde_json::from_str::<Value>(&line)
                && v["data"]["speedcam"]["alert"]["distance_m"].is_u64()
            {
                seen_alert = true;
            }
            let text = std::fs::read_to_string(&fifo).unwrap_or_default();
            if text.matches("audioplay").count() >= 3 && seen_alert {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
        h.join().unwrap().unwrap();
        drop(sim);
        let text = std::fs::read_to_string(&fifo).unwrap();
        // No voice pack: chimes, at the default volume (70 → -10 dB) below the stock 0 dB, by
        // scaling: cardv's AoVol is never sent.
        assert!(text.matches("audioplay").count() >= 3, "{text}");
        assert!(
            text.lines().all(|l| l.starts_with("audioplay 1 ")),
            "{text}"
        );
        assert!(seen_alert);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// At 2 Hz every valid fix goes on; at 10 Hz one every 0.4 s, so the engine's debounces last
    /// as long as they are meant to. Losing and finding the fix is never held back.
    #[test]
    fn fixes_are_thinned_to_what_the_engine_is_made_for() {
        let passed = |step: i64| {
            let mut t = Thin::default();
            (0..=6000 / step).filter(|i| t.pass(true, i * step)).count()
        };
        assert_eq!(passed(500), 13);
        assert_eq!(passed(100), 16);
        assert_eq!(passed(40), 16);
        let mut t = Thin::default();
        let got: Vec<bool> = [
            (true, 1000),
            (true, 1100),
            (false, 1200),
            (false, 1300),
            (true, 1400),
            (true, 1500),
            (true, 1800),
            // Midnight, no date yet.
            (true, 100),
        ]
        .map(|(valid, at)| t.pass(valid, at))
        .to_vec();
        assert_eq!(got, [true, false, true, false, true, false, true, true]);
        // A receiver that starts without a fix says so once.
        assert!(Thin::default().pass(false, 0));
    }

    /// `speedcam_speak_when_speaker_off` picks the level that plays with the speaker off; the lab
    /// flag wins over both.
    #[test]
    fn level_from_the_settings() {
        let mut s = Settings::default();
        assert_eq!(level_for(false, &s), Level::Setting(70));
        s.speak_when_speaker_off = true;
        assert_eq!(level_for(false, &s), Level::EvenWhenOff(70));
        s.volume = 0;
        assert!(level_for(false, &s).is_zero());
        assert_eq!(level_for(true, &s), Level::LabMin);
        // From the file camweb writes.
        let f = Settings::from_json(
            br#"{"alerts":true,"volume":30,"types":"ALL","speak_when_speaker_off":true}"#,
        );
        assert_eq!(level_for(false, &f), Level::EvenWhenOff(30));
    }

    /// Idle (no list): no GPS connection is ever made, and stop is noticed promptly.
    #[test]
    fn idle_without_a_list_never_connects() {
        let dir = tmp("idle");
        let gps = std::os::unix::net::UnixListener::bind(dir.join("gps.sock")).unwrap();
        gps.set_nonblocking(true).unwrap();
        let opts = Opts {
            dir: dir.join("data"),
            gps_socket: dir.join("gps.sock"),
            output: Output::Recorderd {
                socket: dir.join("none.sock"),
            },
            feed_socket: Some(dir.join("speedcam.sock")),
            reload_every: Duration::from_millis(100),
            sim: None,
            volume_min: false,
            nav: None,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let st2 = stop.clone();
        let h = std::thread::spawn(move || run(opts, &st2));
        std::thread::sleep(Duration::from_millis(600));
        let mut s = UnixStream::connect(dir.join("speedcam.sock")).unwrap();
        s.write_all(b"status\n").unwrap();
        let mut line = String::new();
        io::BufReader::new(&s).read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["data"]["speedcam"]["enabled"], false);
        assert_eq!(v["data"]["speedcam"]["gps"], "no_mux");
        assert!(gps.accept().is_err(), "connected to the mux while idle");
        let t = Instant::now();
        stop.store(true, Ordering::Relaxed);
        h.join().unwrap().unwrap();
        assert!(t.elapsed() < Duration::from_millis(500));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A bench run of a short track through a stand-in recorderd audio socket at the lab
    /// level: early warning and the callouts are sent, then it exits by itself.
    #[test]
    fn bench_run_through_recorderd_at_the_lowest_volume() {
        let dir = tmp("bench");
        let (clat, clon) = crate::sim::BENCH_CAMERA;
        let mut text = format!("camera {clat} {clon} speed_fixed 60 0\n");
        // 100 km/h from 330 m to 30 m past, a fix every 0.5 s (13 s). No voice pack: the
        // chime's early warning is due at 278 m.
        let mut d = 330.0f64;
        let mut t = 0.0;
        while d > -30.0 {
            let (lat, lon) = travel(clat, clon, 180.0, d);
            text += &format!("fix {t:.2} {lat:.7} {lon:.7} 100 0\n");
            d -= 100.0 / 3.6 * 0.5;
            t += 0.5;
        }
        let track = crate::sim::parse(&text).unwrap();
        let sock = dir.join("audio.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let got = std::thread::spawn(move || {
            let mut v = Vec::new();
            l.set_nonblocking(false).unwrap();
            for _ in 0..4 {
                let (s, _) = l.accept().unwrap();
                let mut r = io::BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                let mut wav = vec![0u8; req["bytes"].as_u64().unwrap() as usize];
                r.read_exact(&mut wav).unwrap();
                (&s).write_all(b"{\"ok\":true,\"duration_ms\":400,\"volume\":1}\n")
                    .unwrap();
                v.push(req);
            }
            v
        });
        let opts = Opts {
            dir: dir.join("data"),
            gps_socket: dir.join("no-gps.sock"),
            output: Output::Recorderd { socket: sock },
            feed_socket: None,
            reload_every: Duration::from_secs(5),
            sim: Some(track),
            volume_min: true,
            nav: None,
        };
        let stop = AtomicBool::new(false);
        let t0 = Instant::now();
        run(opts, &stop).unwrap();
        let reqs = got.join().unwrap();
        assert_eq!(reqs.len(), 4);
        for r in &reqs {
            assert_eq!(r["volume"], 1);
            assert_eq!(r["force"], true);
        }
        // The track lasts 13 s of real time; it ended by itself soon after.
        let el = t0.elapsed().as_secs_f64();
        assert!((12.5..16.0).contains(&el), "{el}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
