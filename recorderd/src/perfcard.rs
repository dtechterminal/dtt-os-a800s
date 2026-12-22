//! The performance card burned into the front video (README "Burn-in", "Performance card";
//! API.md §17): what it says, worked out from perfd's live feed. Drawing is the backend's
//! (`hal::sigmastar::osd::PerfPainter`); this part is pure and host-tested.
//!
//! - [`Tracker`] follows the feed (`subscribe live` on `/tmp/perfd.sock`: the `performance`
//!   section, `sample` lines at the GNSS rate, `performance_result` events) and says which card
//!   shows: a test while it is armed, waiting or timing and for [`RESULT_SHOW_S`] after its
//!   result, or a lap session while it is open. Nothing otherwise.
//! - [`spawn_feed`] runs the subscription on a thread of its own. perfd runs on demand (only
//!   while the shell's Timing screen or a test or lap session holds it); the feed never holds
//!   it, never asks the supervisor to start it, and tries the socket again every
//!   [`FeedConfig::retry`] while it is gone. A closed feed hides the card at once.
//!
//! Times on the card are in hundredths (the camera's own result screen shows tenths). Split
//! times are display-only: distance tests get the drag-strip marks they pass (60 ft, 330 ft,
//! 1/8 mile, 1000 ft, …), interpolated between live samples; the saved result keeps perfd's
//! own figures.

use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dtt_core::events::PerformanceSection;
use dtt_core::performance::{LiveSample, MILE_M, MPH, TestSetup};
use serde_json::Value;

/// A result stays on the card this long (seconds), even if the test is cancelled meanwhile.
pub const RESULT_SHOW_S: f64 = 10.0;

/// Text colours of the card (the burn-in palette plus the API.md §17.4 state colours).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Numerals, `done`.
    White,
    /// Labels, units, a timer that is not running.
    Grey,
    /// `waiting`, `fair`.
    Amber,
    /// `armed`, ahead of the reference.
    Green,
    /// `running`.
    Blue,
    /// No fix, `poor`, behind the reference.
    Red,
}

/// What kind of card (its layout).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardKind {
    /// An acceleration, deceleration or distance test.
    Test,
    /// A lap session.
    Laps,
}

/// One card: the backend lays it out and draws it. `speed`, `timer` and `delta` change at the
/// sample rate and are redrawn on their own; everything else changes with the state.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// Layout.
    pub kind: CardKind,
    /// `0–100 km/h`, `1/4 mile`, `LAP 3`, `LAPS`.
    pub title: String,
    /// `READY`, `TIMING`, `STOP`, `GOOD`…
    pub state: String,
    /// Colour of `state`.
    pub state_tone: Tone,
    /// Speed in `unit`, whole numbers; `--` without a valid fix.
    pub speed: String,
    /// `km/h` or `mph`.
    pub unit: &'static str,
    /// The running timer, the result or the lap clock, in hundredths.
    pub timer: String,
    /// Colour of `timer`.
    pub timer_tone: Tone,
    /// `s` after a test's timer; empty for the lap clock.
    pub timer_unit: &'static str,
    /// Laps: delta to the reference (`−0.42` ahead, `+0.42` behind).
    pub delta: Option<(String, Tone)>,
    /// Rows under the numbers: splits, or LAST and BEST (label, value).
    pub rows: Vec<(String, String)>,
}

/// `4.37`, `1:04.37` (a test's running timer and result).
pub fn timer_text(s: f64) -> String {
    let cs = (s.max(0.0) * 100.0).floor() as u64;
    if cs >= 6000 {
        format!("{}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
    } else {
        format!("{}.{:02}", cs / 100, cs % 100)
    }
}

/// A saved time, rounded to hundredths (`6.17`, `1:31.42`).
pub fn result_text(s: f64) -> String {
    timer_text((s.max(0.0) * 100.0).round() / 100.0 + 1e-9)
}

/// The lap clock: always `m:ss.hh`.
pub fn lap_text(s: f64) -> String {
    let cs = (s.max(0.0) * 100.0).floor() as u64;
    format!("{}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

/// A delta to the reference lap: `−0.42` (ahead, green) or `+0.42` (behind, red).
pub fn delta_text(d: f64) -> (String, Tone) {
    let cs = (d.abs() * 100.0).round() as u64;
    let t = format!("{}.{:02}", cs / 100, cs % 100);
    if d <= 0.0 {
        (format!("\u{2212}{t}"), Tone::Green)
    } else {
        (format!("+{t}"), Tone::Red)
    }
}

/// Speed in the unit, whole numbers.
pub fn speed_text(mps: f64, mph: bool) -> String {
    let v = if mph { mps / MPH } else { mps * 3.6 };
    format!("{}", v.round().max(0.0) as u32)
}

/// Drag-strip marks a distance test can pass (metres, name).
const MARKS: [(f64, &str); 6] = [
    (18.288, "60 ft"),
    (100.584, "330 ft"),
    (MILE_M / 8.0, "1/8 mile"),
    (304.8, "1000 ft"),
    (MILE_M / 4.0, "1/4 mile"),
    (MILE_M / 2.0, "1/2 mile"),
];
/// At most this many split rows (the card keeps its size during a run).
const MAX_SPLITS: usize = 4;

/// The split marks of a test: none for speed tests, the marks short of the end for distance
/// tests (the last [`MAX_SPLITS`] of them).
pub fn split_marks(t: &TestSetup) -> Vec<(f64, &'static str)> {
    let Some(end) = t.end_distance_m else {
        return Vec::new();
    };
    let v: Vec<_> = MARKS
        .iter()
        .copied()
        .filter(|(m, _)| *m < end - 1.0)
        .collect();
    v[v.len().saturating_sub(MAX_SPLITS)..].to_vec()
}

#[derive(Debug, Clone, PartialEq)]
struct Split {
    at_m: f64,
    name: &'static str,
    time_s: Option<f64>,
}

/// A result being shown.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    time_s: Option<f64>,
    quality: String,
    test: Option<TestSetup>,
    splits: Vec<Split>,
    at: f64,
}

/// Follows perfd's feed and says what the card shows.
#[derive(Debug, Default)]
pub struct Tracker {
    section: Option<PerformanceSection>,
    sample: Option<LiveSample>,
    result: Option<Shown>,
    splits: Vec<Split>,
    last_run: Option<(f64, f64)>,
    running: bool,
}

impl Tracker {
    /// One line of the feed (`{"type": …, "data": …}`) at monotonic seconds `now`.
    pub fn on_line(&mut self, v: &Value, now: f64) {
        match v["type"].as_str() {
            Some("snapshot" | "state") => {
                if let Some(p) = v["data"].get("performance")
                    && let Ok(s) = serde_json::from_value::<PerformanceSection>(p.clone())
                {
                    self.on_section(s);
                }
            }
            Some("sample") => {
                if let Ok(s) = serde_json::from_value::<LiveSample>(v["data"].clone()) {
                    self.on_sample(s);
                }
            }
            Some("event") => self.on_event(&v["data"], now),
            _ => {}
        }
    }

    /// The feed closed (perfd stopped): nothing stays.
    pub fn disconnected(&mut self) {
        *self = Self::default();
    }

    fn state(&self) -> &str {
        self.section
            .as_ref()
            .and_then(|s| s.state.as_deref())
            .unwrap_or("unavailable")
    }

    fn test(&self) -> Option<&TestSetup> {
        self.section.as_ref().and_then(|s| s.test.as_ref())
    }

    fn on_section(&mut self, s: PerformanceSection) {
        self.section = Some(s);
        let running = self.state() == "running";
        if running && !self.running {
            // A new run: its split marks, nothing crossed yet.
            self.splits = self
                .test()
                .map(split_marks)
                .unwrap_or_default()
                .into_iter()
                .map(|(at_m, name)| Split {
                    at_m,
                    name,
                    time_s: None,
                })
                .collect();
            self.last_run = None;
        }
        self.running = running;
    }

    fn on_sample(&mut self, s: LiveSample) {
        if let Some(r) = &s.run {
            let (t1, d1) = (r.elapsed_s, r.distance_m);
            let (t0, d0) = self.last_run.unwrap_or((0.0, 0.0));
            for sp in self.splits.iter_mut().filter(|sp| sp.time_s.is_none()) {
                if d1 >= sp.at_m && d1 > d0 && sp.at_m >= d0 {
                    sp.time_s = Some(t0 + (sp.at_m - d0) / (d1 - d0) * (t1 - t0));
                }
            }
            self.last_run = Some((t1, d1));
        }
        self.sample = Some(s);
    }

    fn on_event(&mut self, ev: &Value, now: f64) {
        if ev["kind"] != "performance_result" || ev["result_kind"] == "lap" {
            return;
        }
        self.result = Some(Shown {
            time_s: ev["time_s"].as_f64(),
            quality: ev["quality"].as_str().unwrap_or("").to_owned(),
            test: self.test().cloned(),
            splits: self.splits.clone(),
            at: now,
        });
    }

    fn speed(&self, mph: bool) -> String {
        match self.sample.as_ref().filter(|s| s.valid) {
            Some(s) => speed_text(s.speed_mps, mph),
            None => "--".into(),
        }
    }

    /// The card at monotonic seconds `now` (`mph`: the burn-in's unit, for cards without a
    /// test of their own), or `None` when nothing is armed, timing or just done.
    pub fn card(&self, now: f64, mph: bool) -> Option<Card> {
        let sec = self.section.as_ref()?;
        let lap_state = sec
            .lap
            .as_ref()
            .and_then(|l| l.state.as_deref())
            .unwrap_or("off");
        if matches!(lap_state, "waiting" | "timing") {
            return Some(self.laps_card(lap_state, mph));
        }
        let st = self.state();
        let fresh = self
            .result
            .as_ref()
            .filter(|r| now - r.at < RESULT_SHOW_S && now >= r.at && st != "running");
        if let Some(r) = fresh {
            return Some(self.result_card(r, mph));
        }
        if !matches!(st, "waiting" | "armed" | "running" | "done") {
            return None;
        }
        let test = self.test();
        let mph = test.map_or(mph, |t| unit_mph(t, mph));
        let (state, state_tone) = match st {
            "armed" => ("READY", Tone::Green),
            "running" => ("TIMING", Tone::Blue),
            // `done` past the result's time on the card: the test has re-armed and waits.
            _ => match sec.waiting_for.as_deref() {
                Some("stop") => ("STOP", Tone::Amber),
                Some("slow_down") => ("SLOW DOWN", Tone::Amber),
                Some("speed_up") => ("SPEED UP", Tone::Amber),
                Some("accel_axis") => ("CALIBRATE", Tone::Amber),
                _ => ("NO GPS", Tone::Red),
            },
        };
        let (timer, timer_tone) = match self.sample.as_ref().and_then(|s| s.run.as_ref()) {
            Some(r) if st == "running" => (timer_text(r.elapsed_s), Tone::Blue),
            _ => (timer_text(0.0), Tone::Grey),
        };
        let splits = if st == "running" {
            self.splits.clone()
        } else {
            Vec::new()
        };
        Some(Card {
            kind: CardKind::Test,
            title: test.map_or_else(|| "Test".into(), TestSetup::label),
            state: state.into(),
            state_tone,
            speed: self.speed(mph),
            unit: unit(mph),
            timer,
            timer_tone,
            timer_unit: "s",
            delta: None,
            rows: split_rows(&splits),
        })
    }

    fn result_card(&self, r: &Shown, mph: bool) -> Card {
        let mph = r.test.as_ref().map_or(mph, |t| unit_mph(t, mph));
        let tone = match r.quality.as_str() {
            "good" => Tone::White,
            "fair" => Tone::Amber,
            _ => Tone::Red,
        };
        Card {
            kind: CardKind::Test,
            title: r
                .test
                .as_ref()
                .map_or_else(|| "Result".into(), TestSetup::label),
            state: if r.quality.is_empty() {
                "DONE".into()
            } else {
                r.quality.to_uppercase()
            },
            state_tone: tone,
            speed: self.speed(mph),
            unit: unit(mph),
            timer: r.time_s.map_or_else(|| "--".into(), result_text),
            timer_tone: Tone::White,
            timer_unit: "s",
            delta: None,
            rows: split_rows(&r.splits),
        }
    }

    fn laps_card(&self, lap_state: &str, mph: bool) -> Card {
        let live = self.sample.as_ref().and_then(|s| s.lap.as_ref());
        let lap = self.section.as_ref().and_then(|s| s.lap.as_ref());
        let timing = lap_state == "timing";
        let mut rows = Vec::new();
        if let Some(l) = lap.and_then(|l| l.last_lap_s) {
            rows.push(("LAST".into(), result_text(l)));
        }
        if let Some(b) = lap.and_then(|l| l.best_lap_s) {
            rows.push(("BEST".into(), result_text(b)));
        }
        let (timer, timer_tone) = match live {
            Some(l) if timing => (lap_text(l.elapsed_s), Tone::Blue),
            _ => (lap_text(0.0), Tone::Grey),
        };
        Card {
            kind: CardKind::Laps,
            title: match live {
                Some(l) if timing && l.lap > 0 => format!("LAP {}", l.lap),
                _ => "LAPS".into(),
            },
            state: if timing { "TIMING" } else { "TO THE LINE" }.into(),
            state_tone: if timing { Tone::Blue } else { Tone::Amber },
            speed: self.speed(mph),
            unit: unit(mph),
            timer,
            timer_tone,
            timer_unit: "",
            delta: live
                .filter(|_| timing)
                .and_then(|l| l.delta_s)
                .map(delta_text),
            rows,
        }
    }
}

/// A test named in mph shows mph; one named in km/h shows km/h; else the burn-in's unit.
fn unit_mph(t: &TestSetup, mph: bool) -> bool {
    match t.unit.as_deref() {
        Some("mph") => true,
        Some("kmh") => false,
        _ => mph,
    }
}

fn unit(mph: bool) -> &'static str {
    if mph { "mph" } else { "km/h" }
}

fn split_rows(s: &[Split]) -> Vec<(String, String)> {
    s.iter()
        .filter_map(|sp| sp.time_s.map(|t| (sp.name.to_owned(), result_text(t))))
        .collect()
}

/// Where the feed connects and how it paces itself.
#[derive(Debug, Clone)]
pub struct FeedConfig {
    /// perfd's socket (`/tmp/perfd.sock`).
    pub socket: PathBuf,
    /// Wait between connection attempts while perfd is not there.
    pub retry: Duration,
    /// Read timeout: how often the card is looked at without a line (the result's time).
    pub tick: Duration,
}

impl FeedConfig {
    /// The camera's settings for `socket`: try every 2 s, tick every 250 ms.
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            retry: Duration::from_secs(2),
            tick: Duration::from_millis(250),
        }
    }
}

/// How often the wait between attempts looks at [`FeedFlags::stop`]. Nobody waits for the
/// thread to end: the drawing side only sets the flag.
const STOP_CHECK: Duration = Duration::from_millis(500);

/// Switches shared with the drawing side: whether the card is wanted (`burnin_performance`
/// and recording), the burn-in unit, and the end of the thread.
/// A performance test is armed or timing (or a lap session waits or times), as perfd's feed
/// says while the card follows it. The engine raises the impact threshold meanwhile
/// ([`PERF_RUN_IMPACT_G`]): hard launches and braking set the G-sensor off at the driving
/// thresholds, and each protect costs card work (drive 2: 21 protects, mostly during runs).
pub static PERF_RUN: AtomicBool = AtomicBool::new(false);

/// Impact threshold (g, driving) while [`PERF_RUN`] is set: the `low` sensitivity's, above any
/// launch or stop a car can do on its tyres and still below a collision's pulse.
pub const PERF_RUN_IMPACT_G: f32 = 2.0;

impl Tracker {
    /// A test is armed or timing, or a lap session waits or times ([`PERF_RUN`]).
    pub fn run_active(&self) -> bool {
        let lap = self
            .section
            .as_ref()
            .and_then(|s| s.lap.as_ref())
            .and_then(|l| l.state.as_deref());
        matches!(self.state(), "armed" | "running") || matches!(lap, Some("waiting" | "timing"))
    }
}

#[derive(Debug, Default)]
pub struct FeedFlags {
    /// The card is wanted: subscribe to perfd.
    pub enabled: AtomicBool,
    /// Cards without a test unit show mph.
    pub mph: AtomicBool,
    /// Ends the thread.
    pub stop: AtomicBool,
}

/// Runs the subscription on a thread named `perf-feed`. `sink` gets every change of the card
/// (`None`: hide it) and nothing else.
#[cfg(unix)]
pub fn spawn_feed(
    cfg: FeedConfig,
    flags: Arc<FeedFlags>,
    mut sink: impl FnMut(Option<Card>) + Send + 'static,
) -> io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("perf-feed".into())
        .spawn(move || {
            let t0 = Instant::now();
            let now = || t0.elapsed().as_secs_f64();
            let mut shown: Option<Card> = None;
            let mut post = |c: Option<Card>, shown: &mut Option<Card>| {
                if *shown != c {
                    *shown = c.clone();
                    sink(c);
                }
            };
            let mut reported = false;
            while !flags.stop.load(Ordering::Relaxed) {
                if !flags.enabled.load(Ordering::Relaxed) {
                    post(None, &mut shown);
                    std::thread::sleep(cfg.tick);
                    continue;
                }
                let stream = match std::os::unix::net::UnixStream::connect(&cfg.socket) {
                    Ok(s) => s,
                    Err(_) => {
                        // perfd is not running (on demand): no card, try again later.
                        post(None, &mut shown);
                        sleep_until_stop(cfg.retry, || flags.stop.load(Ordering::Relaxed));
                        continue;
                    }
                };
                let mut tr = Tracker::default();
                let r = (|| -> io::Result<()> {
                    let mut w = stream.try_clone()?;
                    stream.set_read_timeout(Some(cfg.tick))?;
                    w.write_all(b"subscribe live\n")?;
                    let mut rd = BufReader::new(stream);
                    let mut line = String::new();
                    while !flags.stop.load(Ordering::Relaxed)
                        && flags.enabled.load(Ordering::Relaxed)
                    {
                        match rd.read_line(&mut line) {
                            Ok(0) => return Ok(()),
                            Ok(_) => {
                                if let Ok(v) = serde_json::from_str::<Value>(line.trim_end()) {
                                    tr.on_line(&v, now());
                                    PERF_RUN.store(tr.run_active(), Ordering::Relaxed);
                                }
                                line.clear();
                            }
                            // A timeout keeps a partial line in `line` for the next read.
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                                ) => {}
                            Err(e) => return Err(e),
                        }
                        let mph = flags.mph.load(Ordering::Relaxed);
                        post(tr.card(now(), mph), &mut shown);
                    }
                    Ok(())
                })();
                if let Err(e) = r
                    && !reported
                {
                    eprintln!("recorderd: performance feed: {e}");
                    reported = true;
                }
                tr.disconnected();
                PERF_RUN.store(false, Ordering::Relaxed);
                post(None, &mut shown);
                sleep_until_stop(cfg.retry, || flags.stop.load(Ordering::Relaxed));
            }
            post(None, &mut shown);
        })
}

#[cfg(unix)]
fn sleep_until_stop(d: Duration, stop: impl Fn() -> bool) {
    let end = Instant::now() + d;
    while !stop() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(STOP_CHECK));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn section(state: &str, extra: Value) -> Value {
        let mut p = json!({"state": state, "test": {"kind": "accel", "preset": "0_100_kmh",
            "start_speed_mps": 0.0, "end_speed_mps": 27.7778, "unit": "kmh"},
            "lap": {"state": "off"}});
        if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                o.insert(k.clone(), v.clone());
            }
        }
        json!({"type": "state", "data": {"performance": p}})
    }

    fn sample(speed: f64, run: Option<(f64, f64)>) -> Value {
        let mut d = json!({"time": "2026-12-20T10:00:00.000Z", "valid": true, "speed_mps": speed,
            "rate_hz": 10.0, "max_speed_mps": 0.0, "avg_speed_mps": 0.0,
            "trip_distance_m": 0.0, "trip_time_s": 0.0});
        if let Some((e, m)) = run {
            d["run"] = json!({"elapsed_s": e, "distance_m": m});
        }
        json!({"type": "sample", "data": d})
    }

    #[test]
    fn formats() {
        assert_eq!(timer_text(0.0), "0.00");
        assert_eq!(timer_text(4.379), "4.37");
        assert_eq!(timer_text(64.37), "1:04.37");
        assert_eq!(timer_text(-1.0), "0.00");
        assert_eq!(result_text(6.176), "6.18");
        assert_eq!(result_text(6.17), "6.17");
        assert_eq!(result_text(91.42), "1:31.42");
        assert_eq!(lap_text(83.456), "1:23.45");
        assert_eq!(lap_text(5.0), "0:05.00");
        assert_eq!(delta_text(-0.42), ("\u{2212}0.42".into(), Tone::Green));
        assert_eq!(delta_text(0.4249), ("+0.42".into(), Tone::Red));
        assert_eq!(speed_text(27.7778, false), "100");
        assert_eq!(speed_text(26.8224, true), "60");
    }

    /// armed → timing → result (10 s) → hidden after a cancel.
    #[test]
    fn test_card_follows_the_run() {
        let mut t = Tracker::default();
        assert!(t.card(0.0, false).is_none(), "no feed, no card");
        t.on_line(&section("idle", json!({})), 0.0);
        assert!(t.card(0.0, false).is_none(), "idle shows nothing");
        t.on_line(&section("waiting", json!({"waiting_for": "stop"})), 1.0);
        let c = t.card(1.0, false).unwrap();
        assert_eq!((c.state.as_str(), c.state_tone), ("STOP", Tone::Amber));
        assert_eq!(c.title, "0–100 km/h");
        t.on_line(&section("armed", json!({})), 2.0);
        t.on_line(&sample(0.0, None), 2.0);
        let c = t.card(2.0, true).unwrap();
        assert_eq!((c.state.as_str(), c.state_tone), ("READY", Tone::Green));
        assert_eq!((c.timer.as_str(), c.timer_tone), ("0.00", Tone::Grey));
        assert_eq!(
            c.unit, "km/h",
            "the test's own unit wins over the burn-in's"
        );
        assert_eq!(c.speed, "0");
        t.on_line(&section("running", json!({})), 3.0);
        t.on_line(&sample(12.5, Some((3.426, 21.0))), 3.4);
        let c = t.card(3.4, false).unwrap();
        assert_eq!((c.state.as_str(), c.state_tone), ("TIMING", Tone::Blue));
        assert_eq!((c.timer.as_str(), c.timer_tone), ("3.42", Tone::Blue));
        assert_eq!(c.speed, "45");
        assert!(c.rows.is_empty(), "speed tests have no splits");
        // The result, then the re-armed test's `done`.
        t.on_line(
            &json!({"type": "event", "data": {"kind": "performance_result",
                "result_id": "20261220-100006-a", "result_kind": "accel", "time_s": 6.174,
                "quality": "fair"}}),
            6.0,
        );
        t.on_line(&section("done", json!({"waiting_for": "stop"})), 6.0);
        let c = t.card(6.5, false).unwrap();
        assert_eq!((c.timer.as_str(), c.timer_tone), ("6.17", Tone::White));
        assert_eq!((c.state.as_str(), c.state_tone), ("FAIR", Tone::Amber));
        // Cancelled 2 s later: the result still shows for its 10 s, then nothing.
        t.on_line(&section("idle", json!({})), 8.0);
        assert_eq!(t.card(15.9, false).unwrap().timer, "6.17");
        assert!(t.card(16.1, false).is_none());
    }

    #[test]
    fn rearmed_test_shows_its_wait_after_the_result() {
        let mut t = Tracker::default();
        t.on_line(&section("running", json!({})), 0.0);
        t.on_line(
            &json!({"type": "event", "data": {"kind": "performance_result",
                "result_id": "x", "result_kind": "accel", "time_s": 5.0, "quality": "good"}}),
            1.0,
        );
        t.on_line(&section("done", json!({"waiting_for": "stop"})), 1.0);
        assert_eq!(t.card(2.0, false).unwrap().state, "GOOD");
        assert_eq!(t.card(11.5, false).unwrap().state, "STOP");
        // A new run hides the old result at once.
        t.on_line(&section("running", json!({})), 12.0);
        assert_eq!(t.card(12.0, false).unwrap().state, "TIMING");
    }

    #[test]
    fn distance_tests_split_at_the_drag_strip_marks() {
        let quarter = TestSetup {
            kind: "accel".into(),
            preset: Some("custom".into()),
            start_speed_mps: 0.0,
            end_speed_mps: 0.0,
            rollout: true,
            trigger: None,
            accel_trigger_g: None,
            unit: Some("mph".into()),
            end_distance_m: Some(MILE_M / 4.0),
        };
        let names: Vec<_> = split_marks(&quarter).iter().map(|m| m.1).collect();
        assert_eq!(names, ["60 ft", "330 ft", "1/8 mile", "1000 ft"]);
        let mut t = Tracker::default();
        let sec = |st: &str| {
            json!({"type": "state", "data": {"performance": {"state": st,
                "test": serde_json::to_value(&quarter).unwrap(), "lap": {"state": "off"}}}})
        };
        t.on_line(&sec("armed"), 0.0);
        t.on_line(&sec("running"), 0.0);
        t.on_line(&sample(10.0, Some((1.9, 16.288))), 1.9);
        assert!(t.card(1.9, false).unwrap().rows.is_empty());
        t.on_line(&sample(11.0, Some((2.0, 18.288 + 1.0))), 2.0);
        let c = t.card(2.0, false).unwrap();
        // 60 ft is 2 of the 3 m between the samples: 1.9 + 0.1 × 2/3.
        assert_eq!(c.rows, vec![("60 ft".to_string(), "1.97".to_string())]);
        assert_eq!(c.title, "1/4 mile");
        assert_eq!(c.unit, "mph");
        // Splits stay with the result.
        t.on_line(
            &json!({"type": "event", "data": {"kind": "performance_result",
                "result_id": "x", "result_kind": "accel", "time_s": 13.2, "quality": "good"}}),
            14.0,
        );
        t.on_line(&sec("done"), 14.0);
        assert_eq!(t.card(14.0, false).unwrap().rows.len(), 1);
    }

    #[test]
    fn laps_show_clock_delta_last_and_best() {
        let mut t = Tracker::default();
        let lap = |st: &str, extra: Value| {
            let mut l = json!({"state": st});
            if let (Some(o), Some(e)) = (l.as_object_mut(), extra.as_object()) {
                for (k, v) in e {
                    o.insert(k.clone(), v.clone());
                }
            }
            json!({"type": "state", "data": {"performance": {"state": "idle", "lap": l}}})
        };
        t.on_line(&lap("waiting", json!({})), 0.0);
        let c = t.card(0.0, true).unwrap();
        assert_eq!((c.kind, c.title.as_str()), (CardKind::Laps, "LAPS"));
        assert_eq!(
            (c.state.as_str(), c.timer.as_str()),
            ("TO THE LINE", "0:00.00")
        );
        assert_eq!(c.unit, "mph", "laps use the burn-in's unit");
        t.on_line(
            &lap(
                "timing",
                json!({"laps": 2, "last_lap_s": 91.42, "best_lap_s": 90.881}),
            ),
            1.0,
        );
        let mut s = sample(30.0, None);
        s["data"]["lap"] =
            json!({"lap": 3, "elapsed_s": 23.456, "distance_m": 500.0, "delta_s": -0.42});
        t.on_line(&s, 1.0);
        let c = t.card(1.0, false).unwrap();
        assert_eq!(c.title, "LAP 3");
        assert_eq!((c.timer.as_str(), c.timer_tone), ("0:23.45", Tone::Blue));
        assert_eq!(c.delta, Some(("\u{2212}0.42".into(), Tone::Green)));
        assert_eq!(
            c.rows,
            vec![
                ("LAST".to_string(), "1:31.42".to_string()),
                ("BEST".to_string(), "1:30.88".to_string())
            ]
        );
        t.on_line(&lap("off", json!({})), 2.0);
        assert!(t.card(2.0, false).is_none());
        // Lap session saves are results too, but never a test card.
        t.on_line(
            &json!({"type": "event", "data": {"kind": "performance_result",
                "result_id": "x", "result_kind": "lap", "time_s": 90.0, "quality": "good"}}),
            2.0,
        );
        assert!(t.card(2.5, false).is_none());
    }

    #[test]
    fn invalid_fix_shows_dashes_and_the_static_key_ignores_numbers() {
        let mut t = Tracker::default();
        t.on_line(&section("armed", json!({})), 0.0);
        let mut s = sample(5.0, None);
        s["data"]["valid"] = json!(false);
        t.on_line(&s, 0.0);
        let a = t.card(0.0, false).unwrap();
        assert_eq!(a.speed, "--");
        t.on_line(&sample(5.0, None), 0.1);
        let b = t.card(0.1, false).unwrap();
        assert_ne!(a, b);
        assert_eq!(
            Card {
                speed: String::new(),
                ..a
            },
            Card {
                speed: String::new(),
                ..b
            },
            "only a fast cell changed"
        );
        t.disconnected();
        assert!(t.card(0.2, false).is_none());
    }

    /// The feed thread: no perfd → no card; perfd comes → the card; perfd goes → hidden; back
    /// again → reconnected. Disabled → disconnects.
    #[cfg(unix)]
    #[test]
    fn feed_handles_absent_perfd_and_reconnects() {
        use std::os::unix::net::UnixListener;
        use std::sync::mpsc;

        let dir = std::env::temp_dir().join(format!("rd-perfcard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("perfd.sock");
        let flags = Arc::new(FeedFlags::default());
        flags.enabled.store(true, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let cfg = FeedConfig {
            socket: path.clone(),
            retry: Duration::from_millis(100),
            tick: Duration::from_millis(50),
        };
        let h = spawn_feed(cfg, flags.clone(), move |c| {
            let _ = tx.send(c);
        })
        .unwrap();
        // perfd absent: nothing is sent (the card was already hidden).
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        let serve = |l: &UnixListener| {
            let (mut c, _) = l.accept().unwrap();
            let mut b = [0u8; 64];
            let n = std::io::Read::read(&mut c, &mut b).unwrap();
            assert_eq!(&b[..n], b"subscribe live\n");
            let snap = json!({"type": "snapshot", "data": {"performance": {"state": "armed",
                "test": {"kind": "accel", "start_speed_mps": 0.0, "end_speed_mps": 27.7778,
                "unit": "kmh"}, "lap": {"state": "off"}}}});
            c.write_all(format!("{snap}\n").as_bytes()).unwrap();
            c
        };
        let l = UnixListener::bind(&path).unwrap();
        let c = serve(&l);
        let card = rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert_eq!(card.state, "READY");
        drop(c);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), None);
        let c = serve(&l);
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_some());
        // The setting goes off: disconnected and hidden.
        flags.enabled.store(false, Ordering::Relaxed);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), None);
        drop(c);
        flags.stop.store(true, Ordering::Relaxed);
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The wait for perfd takes its whole time in a few steps, and ends early when the thread
    /// must.
    #[cfg(unix)]
    #[test]
    fn the_wait_for_perfd_looks_up_twice_a_second() {
        let looks = std::cell::Cell::new(0u32);
        let looked = || {
            looks.set(looks.get() + 1);
            false
        };
        let t0 = Instant::now();
        sleep_until_stop(Duration::from_millis(1200), looked);
        assert!(t0.elapsed() >= Duration::from_millis(1200));
        assert!(looks.get() <= 5, "{} looks", looks.get());
        let t0 = Instant::now();
        sleep_until_stop(Duration::from_secs(60), || {
            t0.elapsed() > Duration::from_millis(100)
        });
        assert!(t0.elapsed() < Duration::from_secs(10));
    }
}
