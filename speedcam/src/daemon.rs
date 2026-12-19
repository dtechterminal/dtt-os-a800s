//! speedcamd: the speed-camera alert service (speedcam/README.md).
//!
//! Threads:
//! - **GPS**: one long connection to the mux (`/tmp/gps.sock`, perf/README.md "Clients"):
//!   `subscribe`, then NMEA lines read on this thread alone, so the main loop never makes the
//!   mux wait (it drops slow readers). No `rate` lease (cardv's 2 Hz is enough), never `mode`.
//!   While there is nothing to do (no list, alerts off) it disconnects and sleeps.
//! - **Main**: fixes through the [`Engine`], speech through the [`Player`], the screen feed,
//!   and a look at the three files in the speed-camera directory every few seconds.
//!
//! It never touches recording: no `rec`, `lock` or `MenuSet` is ever sent, only `AoVol` and
//! `audioplay` (with our own ring paths), and cardv is never started or stopped. If cardv is
//! gone the FIFO has no reader and nothing is sent.

use std::fs::File;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use dtt_core::speedcams::{self as sc, Settings, Stored};
use perf::nmea::Assembler;
use serde_json::{Value, json};

use crate::engine::{Callout, Engine, Fix, SpeechLen, Update};
use crate::feed::Feed;
use crate::index::Index;
use crate::player::Player;
use crate::speech::{self, Voice};

/// Paths and timings.
#[derive(Debug, Clone)]
pub struct Opts {
    /// `/data/speedcams`.
    pub dir: PathBuf,
    /// `/tmp/gps.sock`.
    pub gps_socket: PathBuf,
    /// `/tmp/cardv_fifo`.
    pub fifo: PathBuf,
    /// `/tmp/dtt-speedcam`: the WAV ring.
    pub ring_dir: PathBuf,
    /// `/tmp/cgi_config.bin`: cardv's settings store, for the stock speaker volume.
    pub stock_store: PathBuf,
    /// `/tmp/speedcam.sock` (`None`: no feed).
    pub feed_socket: Option<PathBuf>,
    /// How often the files are looked at.
    pub reload_every: Duration,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            dir: "/data/speedcams".into(),
            gps_socket: "/tmp/gps.sock".into(),
            fifo: "/tmp/cardv_fifo".into(),
            ring_dir: "/tmp/dtt-speedcam".into(),
            stock_store: crate::player::STOCK_STORE.into(),
            feed_socket: Some("/tmp/speedcam.sock".into()),
            reload_every: Duration::from_secs(5),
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

/// The GPS thread: connects while `want` is set, forwards one fix per epoch.
fn gps_thread(socket: PathBuf, want: Arc<AtomicBool>, stop: Arc<AtomicBool>, tx: SyncSender<Msg>) {
    let mut logged = false;
    while !stop.load(Ordering::Relaxed) {
        if !want.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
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
                let _ = tx.try_send(Msg::Lost);
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        if logged {
            eprintln!("speedcamd: GPS mux connected");
            logged = false;
        }
        let _ = tx.try_send(Msg::Connected);
        let mut r = io::BufReader::new(s);
        let mut asm = Assembler::default();
        let mut line = String::new();
        while !stop.load(Ordering::Relaxed) && want.load(Ordering::Relaxed) {
            line.clear();
            match r.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if line.len() > 512 {
                        continue;
                    }
                    if line.starts_with('$')
                        && let Some(f) = asm.push(&line)
                    {
                        // Never block on the main loop: a dropped fix is better than a slow reader.
                        let _ = tx.try_send(Msg::Fix(to_fix(&f)));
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
        let _ = tx.try_send(Msg::Lost);
    }
}

type FileKey = (u64, u64, Option<SystemTime>);

fn key(p: &Path) -> Option<FileKey> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.ino(), m.modified().ok()))
}

/// What the main loop holds.
struct State {
    opts: Opts,
    list: Option<(File, Stored)>,
    index: Index,
    list_key: Option<FileKey>,
    voice: Option<Voice>,
    voice_key: Option<FileKey>,
    settings: Settings,
    settings_key: Option<FileKey>,
    engine: Engine,
    player: Player,
    gps: &'static str,
    last_fix_t: f64,
    last_update: Update,
    announced: u64,
}

impl State {
    fn reload(&mut self) {
        let lp = self.opts.dir.join(sc::STORE_FILE);
        let k = key(&lp);
        if k != self.list_key {
            self.list_key = k;
            self.engine.reset();
            match k.map(|_| sc::open_store(&lp)) {
                None => {
                    if self.list.take().is_some() {
                        eprintln!("speedcamd: no list");
                    }
                    self.index = Index::default();
                }
                Some(Ok((f, mut st))) => {
                    eprintln!(
                        "speedcamd: list {} loaded: {} cameras {:?}",
                        st.summary.version,
                        st.cameras.len(),
                        sc::count_by_kind(&st.cameras)
                    );
                    self.index = Index::new(std::mem::take(&mut st.cameras));
                    self.list = Some((f, st));
                }
                Some(Err(e)) => {
                    eprintln!("speedcamd: list {} ignored: {e}", lp.display());
                    self.list = None;
                    self.index = Index::default();
                }
            }
        }
        let vp = self.opts.dir.join(sc::VOICE_FILE);
        let k = key(&vp);
        if k != self.voice_key {
            self.voice_key = k;
            let voice = match std::fs::read(&vp) {
                Err(_) => None,
                Ok(b) => match Voice::parse(b) {
                    Ok(v) => {
                        eprintln!("speedcamd: voice pack {} ({})", v.label(), v.id());
                        Some(v)
                    }
                    Err(e) => {
                        eprintln!("speedcamd: voice pack ignored ({e}); chime only");
                        None
                    }
                },
            };
            // The engine needs each sentence's length (the early warning must end before the
            // 200 m mark): from the pack's header, or the chime's.
            let len: SpeechLen = match &voice {
                Some(v) => {
                    let t = v.times();
                    SpeechLen(Arc::new(move |a| t.seconds_of(&speech::clips(a))))
                }
                None => SpeechLen(Arc::new(|a| speech::seconds(&speech::chime(a.callout)))),
            };
            self.engine.set_speech_len(Some(len));
            self.voice = voice;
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
            }
        }
    }

    fn active(&self) -> bool {
        self.settings.alerts && !self.index.is_empty()
    }

    fn section(&self) -> Value {
        let alert = self
            .last_update
            .target
            .filter(|t| t.distance_m <= 1000.0)
            .map(|t| {
                json!({"distance_m": ((t.distance_m / 10.0).round() * 10.0) as u32,
                   "type": t.kind.name(), "limit_kmh": t.limit_kmh})
            });
        json!({
            "enabled": self.active(),
            "cameras": self.index.len(),
            "voice": if self.settings.volume == 0 { "off" } else if self.voice.is_some() { "pack" } else { "chime" },
            "gps": self.gps,
            "alert": if self.active() { alert.unwrap_or(Value::Null) } else { Value::Null },
        })
    }

    fn on_fix(&mut self, f: Fix) {
        self.last_fix_t = f.t;
        self.gps = if f.valid { "fix" } else { "no_fix" };
        if !self.active() {
            self.last_update = Update::default();
            return;
        }
        let types = self.settings.types;
        let busy = self.player.busy_s(f.t);
        let u = self
            .engine
            .update(&self.index, &f, |c| types.allows(c.kind), busy);
        for p in &u.passed {
            if p.announced {
                let id = self
                    .list
                    .as_ref()
                    .and_then(|(file, st)| sc::read_id(file, st, p.cam as usize).ok())
                    .unwrap_or_default();
                eprintln!(
                    "speedcamd: passed camera {id} (closest {:.0} m)",
                    p.closest_m
                );
            }
        }
        if let Some(a) = u.announce {
            let samples = match &self.voice {
                Some(v) => v
                    .render(&speech::clips(&a))
                    .unwrap_or_else(|| speech::chime(a.callout)),
                None => speech::chime(a.callout),
            };
            if self.player.play(&samples, self.settings.volume, f.t) {
                self.announced += 1;
            }
            if let Callout::Early { .. } = a.callout {
                // One line per camera approach is plenty.
                eprintln!(
                    "speedcamd: {} ahead ({:?}, limit {:?})",
                    a.kind.name(),
                    a.callout,
                    a.limit_kmh
                );
            }
        }
        self.last_update = u;
    }
}

/// Runs until `stop` is set.
pub fn run(opts: Opts, stop: Arc<AtomicBool>) -> io::Result<()> {
    let mut feed = match &opts.feed_socket {
        Some(p) => Some(Feed::bind(p)?),
        None => None,
    };
    let want = Arc::new(AtomicBool::new(false));
    let (tx, rx): (SyncSender<Msg>, Receiver<Msg>) = sync_channel(64);
    let gps = {
        let (s, w, st) = (opts.gps_socket.clone(), want.clone(), stop.clone());
        std::thread::Builder::new()
            .name("gps".into())
            .spawn(move || gps_thread(s, w, st, tx))?
    };
    let mut st = State {
        player: Player::new(opts.fifo.clone(), opts.ring_dir.clone())
            .with_stock_store(opts.stock_store.clone()),
        opts,
        list: None,
        index: Index::default(),
        list_key: None,
        voice: None,
        voice_key: None,
        settings: Settings::default(),
        settings_key: None,
        engine: Engine::new(),
        gps: "no_mux",
        last_fix_t: 0.0,
        last_update: Update::default(),
        announced: 0,
    };
    st.reload();
    let mut last_reload = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        want.store(st.active(), Ordering::Relaxed);
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Msg::Fix(f)) => st.on_fix(f),
            Ok(Msg::Lost) => {
                st.gps = "no_mux";
                st.last_update = Update::default();
            }
            Ok(Msg::Connected) => st.gps = "no_fix",
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if st.gps == "fix" && mono() - st.last_fix_t > 3.0 {
            st.gps = "no_fix";
            st.last_update = Update::default();
        }
        st.player.tick(mono());
        if last_reload.elapsed() >= st.opts.reload_every {
            last_reload = Instant::now();
            st.reload();
        }
        if let Some(f) = feed.as_mut() {
            f.publish(st.section());
            f.poll();
        }
    }
    st.player.finish();
    stop.store(true, Ordering::Relaxed);
    let _ = gps.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::travel;

    /// The whole service against perf's simulated mux (a real Mux over a pty with a synthetic
    /// drive east from perf::sim::ORIGIN): a camera 300 m east of the start is announced.
    #[test]
    fn end_to_end_with_the_simulated_mux() {
        let dir = std::env::temp_dir().join(format!("speedcamd-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (lat, lon) = travel(perf::sim::ORIGIN.0, perf::sim::ORIGIN.1, 90.0, 300.0);
        let doc = format!(
            r#"{{"format":"dtt-speedcams","v":1,"version":"t","fetched_at":"2026-12-20T00:00:00Z","sources":[],
               "cameras":[{{"id":"east300","lat":{lat},"lon":{lon},"type":"speed_fixed","limit_kmh":null,"bearing_deg":90,"bidirectional":false,"layer":"osm"}}]}}"#
        );
        let list = sc::parse_json(doc.as_bytes()).unwrap();
        std::fs::write(data.join(sc::STORE_FILE), sc::encode_store(&list)).unwrap();
        let fifo = dir.join("cardv_fifo");
        std::fs::File::create(&fifo).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let sock = dir.join("gps.sock");
        let sim = perf::sim::spawn(&sock, 4.0, stop.clone()).unwrap();
        let opts = Opts {
            dir: data,
            gps_socket: sock,
            fifo: fifo.clone(),
            ring_dir: dir.join("ring"),
            stock_store: dir.join("cgi_config.bin"),
            feed_socket: Some(dir.join("speedcam.sock")),
            reload_every: Duration::from_millis(200),
        };
        let st2 = stop.clone();
        let h = std::thread::spawn(move || run(opts, st2));
        // Watch the feed while it drives.
        let mut seen_alert = false;
        let t0 = Instant::now();
        let mut s = loop {
            if let Ok(s) = UnixStream::connect(dir.join("speedcam.sock")) {
                break s;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        s.write_all(b"subscribe\n").unwrap();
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
        // No voice pack: chimes, at the default volume (70 → -10 dB).
        assert!(text.starts_with("AoVol -10\naudioplay 1 "), "{text}");
        assert!(text.matches("audioplay").count() >= 3, "{text}");
        assert!(
            text.lines()
                .all(|l| l.starts_with("AoVol ") || l.starts_with("audioplay 1 ")),
            "{text}"
        );
        assert!(seen_alert);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
