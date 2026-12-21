//! The Performance engine: GPS fixes and accelerometer samples in; the `performance` state
//! section, live samples and results to save out. Pure (time is passed in), so the daemon,
//! the simulator and the tests drive the same code.

use std::collections::VecDeque;

use dtt_core::events::{PerfAccelSection, PerfGpsSection, PerfLapSection, PerformanceSection};
use dtt_core::performance::{
    G, Lap, LapLine, LiveSample, ResultDetail, ResultSummary, TestSetup, TracePoint, kind,
    preset_setup,
};

use crate::accel::{self, AccelState, Model};
use crate::fusion::{FusedPt, Fusion};
use crate::kin::{self, Pt};
use crate::lap::{self, LapPt, LapState, LapTimer, Reference};
use crate::nmea::Fix;
use crate::run::{self, Phase, Run};
use dtt_core::telemetry::Record;

/// One stored fix (saved traces, CSV and VBO export).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Row {
    /// GPS time, seconds (Unix when dated).
    pub t: f64,
    /// Valid fix.
    pub valid: bool,
    /// Degrees.
    pub lat: Option<f64>,
    /// Degrees.
    pub lon: Option<f64>,
    /// m/s.
    pub speed_mps: f64,
    /// Degrees.
    pub heading_deg: Option<f64>,
    /// m.
    pub alt_m: Option<f64>,
    /// Satellites.
    pub sats: Option<u32>,
    /// HDOP.
    pub hdop: Option<f64>,
    /// Longitudinal g.
    pub g_long: Option<f64>,
}

impl Row {
    /// The speed point of this row.
    pub fn pt(&self) -> Pt {
        Pt {
            t: self.t,
            v: self.speed_mps,
            valid: self.valid,
            sats: self.sats,
            hdop: self.hdop,
        }
    }
}

/// A result ready to be stored (the daemon gives it an id and clip ids).
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    /// Summary, laps and line; `trace` is filled from `rows` when served.
    pub detail: ResultDetail,
    /// The fixes of the result, from shortly before its start to its end.
    pub rows: Vec<Row>,
    /// GPS time the result starts (relative times in the trace count from it).
    pub t0: f64,
    /// A lap session that is still running (saved again after each lap with the same id).
    pub session_open: bool,
}

/// What an input produced.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// A live sample for subscribers (one per fix while active).
    Sample(Box<LiveSample>),
    /// A result to store.
    Save(Box<Saved>),
    /// A lap completed (the session is saved again too).
    LapDone(Lap),
    /// The telemetry record of this fix (every fix, active or not).
    Record(Record),
}

/// Command errors, with the API error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdError {
    /// API code (`no_fix`, `no_heading`, `no_line`, `invalid_value`, …).
    pub code: &'static str,
    /// Message.
    pub message: String,
}

fn err(code: &'static str, message: impl Into<String>) -> CmdError {
    CmdError {
        code,
        message: message.into(),
    }
}

/// Seconds of rows kept for tests: the longest test plus margin.
const RECENT_S: f64 = 140.0;
/// Rows kept for tests at most: [`RECENT_S`] at 25 Hz (the mux's highest rate).
const RECENT_ROWS: usize = 3500;
/// Rows kept for a lap session before thinning (30 min at 10 Hz, 15 min at 20 Hz; thinning
/// halves the kept rate, so a long session at 20 Hz ends up at the 10 Hz density).
const SESSION_ROWS: usize = 18_000;

/// A lap session in which the line has not been crossed for this long has been forgotten: longer
/// than any lap or pit stop, and short enough to bound the lap's tables (36,000 fixes at 10 Hz).
const LAP_IDLE_S: f64 = 3600.0;

/// The GPS speed's standard deviation factor for a fix `dt` after the one before: √(0.1 / dt)
/// below 100 ms, so the information a second stays that of 10 Hz; 1 otherwise.
pub fn fast_fix_scale(dt: Option<f64>) -> f64 {
    match dt {
        Some(dt) if dt > 0.0 && dt < 0.1 => (0.1 / dt).sqrt(),
        _ => 1.0,
    }
}

/// RFC 3339 with milliseconds for a GPS time in seconds.
pub fn fmt_time(t: f64) -> String {
    let ms = (t * 1000.0).round() as i64;
    let base = dtt_core::time::format_rfc3339(ms.div_euclid(1000));
    format!("{}.{:03}Z", base.trim_end_matches('Z'), ms.rem_euclid(1000))
}

/// Parses [`fmt_time`] output (or the plain `…SSZ` form) back to seconds.
pub fn parse_time(s: &str) -> Option<f64> {
    let base = s.get(..19)?;
    let whole = dtt_core::time::parse_rfc3339(&format!("{base}Z"))? as f64;
    match s.get(19..)? {
        "Z" => Some(whole),
        frac => {
            let f = frac.strip_prefix('.')?.strip_suffix('Z')?;
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(whole + format!("0.{f}").parse::<f64>().ok()?)
        }
    }
}

/// `YYYY-MM-DDTHH:MM:SS` for a camera wall-clock time in Unix seconds.
pub fn fmt_local(t: i64) -> String {
    dtt_core::time::format_rfc3339(t)
        .trim_end_matches('Z')
        .to_string()
}

#[derive(Debug, Default, Clone)]
struct SpeedStats {
    max: f64,
    dist: f64,
    moving_s: f64,
    last: Option<Pt>,
}

/// The engine.
pub struct Engine {
    setup: TestSetup,
    run: Option<Run>,
    done: bool,
    active: bool,
    speed: SpeedStats,
    last_fix: Option<Fix>,
    last_pt: Option<Pt>,
    times: VecDeque<f64>,
    gps_g: VecDeque<f64>,
    model: Model,
    accel_cfg: Option<accel::ChipConfig>,
    acc_since_fix: Vec<[f64; 3]>,
    offsets: VecDeque<f64>,
    trig: Option<f64>,
    moving_heading: Option<(f64, f64)>,
    line: Option<LapLine>,
    lap: Option<LapTimer>,
    session: Vec<Row>,
    session_stride: usize,
    session_skip: usize,
    /// The latest line crossing [`Engine::lap_forgotten`] saw and the monotonic time it did.
    lap_seen: Option<(Option<f64>, f64)>,
    recent: VecDeque<Row>,
    local_offs: VecDeque<i64>,
    fusion: Fusion,
    fused: VecDeque<FusedPt>,
    gps_mode: String,
    last_result_id: Option<String>,
}

impl Default for Engine {
    fn default() -> Self {
        Engine::new(None)
    }
}

impl Engine {
    /// An engine; `accel` is the chip's configuration when it is present.
    pub fn new(accel: Option<accel::ChipConfig>) -> Engine {
        Engine {
            setup: preset_setup("0_100_kmh").expect("preset"),
            run: None,
            done: false,
            active: false,
            speed: SpeedStats::default(),
            last_fix: None,
            last_pt: None,
            times: VecDeque::new(),
            gps_g: VecDeque::new(),
            model: Model::new(accel.is_some()),
            accel_cfg: accel,
            acc_since_fix: Vec::new(),
            offsets: VecDeque::new(),
            trig: None,
            moving_heading: None,
            line: None,
            lap: None,
            session: Vec::new(),
            session_stride: 1,
            session_skip: 0,
            lap_seen: None,
            recent: VecDeque::new(),
            local_offs: VecDeque::new(),
            fusion: Fusion::new(),
            fused: VecDeque::new(),
            gps_mode: "chip".into(),
            last_result_id: None,
        }
    }

    /// Whether something holds performance mode (10 Hz GPS, accelerometer, samples).
    pub fn active(&self) -> bool {
        self.active
    }

    /// Performance mode needs the sensors: a hold is live, or a test or lap session runs.
    pub fn wants_sensors(&self) -> bool {
        self.active || self.run.is_some() || self.lap.is_some()
    }

    /// Something holds performance mode (or nothing does any more).
    pub fn set_active(&mut self, on: bool) {
        self.active = on;
        if !on && !self.wants_sensors() {
            self.times.clear();
        }
    }

    /// The constellation setting shown in the section.
    pub fn set_gps_mode(&mut self, m: &str) {
        self.gps_mode = m.into();
    }

    /// The newest saved result.
    pub fn set_last_result(&mut self, id: String) {
        self.last_result_id = Some(id);
    }

    // ------------------------------------------------------------------ commands

    /// `PUT /performance/test`: replaces the setup (cancels an armed test).
    pub fn set_setup(&mut self, mut s: TestSetup) -> Result<TestSetup, CmdError> {
        if let Some(id) = s.preset.clone().filter(|p| p != "custom") {
            let Some(p) = preset_setup(&id) else {
                return Err(err("invalid_value", format!("unknown preset {id}")));
            };
            let rollout = s.rollout;
            let (trig, g) = (s.trigger.clone(), s.accel_trigger_g);
            s = p;
            s.rollout = rollout && s.start_speed_mps <= 0.0;
            if s.kind == kind::DECEL {
                s.trigger = trig.or(s.trigger);
                s.accel_trigger_g = g;
            }
        } else {
            s.preset = Some("custom".into());
        }
        s.validate().map_err(|m| err("invalid_value", m))?;
        self.setup = s.clone();
        self.run = None;
        self.done = false;
        Ok(s)
    }

    /// The setup.
    pub fn setup(&self) -> &TestSetup {
        &self.setup
    }

    /// Arms the current setup (or `s` first). A lap session must be stopped first.
    pub fn arm(&mut self, s: Option<TestSetup>) -> Result<(), CmdError> {
        if self.lap.is_some() {
            return Err(err("busy", "stop the lap session first"));
        }
        if let Some(s) = s {
            self.set_setup(s)?;
        }
        let mut r = Run::new(self.setup.clone(), self.model.axis_learned());
        if let Some(p) = self.last_pt {
            // Prime the phase with the latest fix (no start can happen on one point).
            r.on_point(p, None);
        }
        self.run = Some(r);
        self.done = false;
        Ok(())
    }

    /// Cancels an armed or running test.
    pub fn cancel(&mut self) {
        self.run = None;
        self.done = false;
    }

    /// Resets max/avg speed and trip distance.
    pub fn speed_reset(&mut self) {
        self.speed = SpeedStats::default();
    }

    /// Sets the start/finish line from the current position and heading (heading from the
    /// last fix moving faster than 3 m/s within 5 s).
    pub fn line_here(&mut self, width_m: Option<f64>) -> Result<LapLine, CmdError> {
        let f = self
            .last_fix
            .as_ref()
            .filter(|f| f.valid)
            .ok_or_else(|| err("no_fix", "GPS has no fix"))?;
        let (lat, lon) = f
            .lat
            .zip(f.lon)
            .ok_or_else(|| err("no_fix", "no position"))?;
        let heading = self
            .moving_heading
            .filter(|(t, _)| f.t() - t <= 5.0)
            .map(|(_, h)| h)
            .ok_or_else(|| err("no_heading", "drive across the line to set it"))?;
        self.set_line(LapLine {
            lat,
            lon,
            heading_deg: heading.rem_euclid(360.0),
            width_m: width_m.unwrap_or(lap::DEFAULT_WIDTH_M),
        })
    }

    /// Sets the line explicitly.
    pub fn set_line(&mut self, l: LapLine) -> Result<LapLine, CmdError> {
        l.validate().map_err(|m| err("invalid_value", m))?;
        if self.lap.is_some() {
            return Err(err("busy", "stop the lap session first"));
        }
        self.line = Some(l.clone());
        Ok(l)
    }

    /// Removes the line.
    pub fn clear_line(&mut self) -> Result<(), CmdError> {
        if self.lap.is_some() {
            return Err(err("busy", "stop the lap session first"));
        }
        self.line = None;
        Ok(())
    }

    /// The line.
    pub fn line(&self) -> Option<&LapLine> {
        self.line.as_ref()
    }

    /// Starts a lap session on the line (cancels an armed test).
    pub fn lap_start(&mut self) -> Result<(), CmdError> {
        let l = self
            .line
            .clone()
            .ok_or_else(|| err("no_line", "set the start/finish line first"))?;
        if self.lap.is_some() {
            return Ok(());
        }
        self.run = None;
        self.done = false;
        self.lap = Some(LapTimer::new(l, fmt_time));
        self.session.clear();
        self.session_stride = 1;
        self.session_skip = 0;
        self.lap_seen = None;
        Ok(())
    }

    /// Whether the lap session has gone [`LAP_IDLE_S`] without a line crossing, before the
    /// first one or since the last; the caller then stops it. Asked every second with the
    /// monotonic time, so it also ends a session without GPS. The save after the last lap is
    /// the better one (the drive since has thinned these rows). For when that one failed, what
    /// was driven after the last lap is dropped: it can be the whole way home.
    pub fn lap_forgotten(&mut self, mono: f64) -> bool {
        let Some(t) = &self.lap else {
            return false;
        };
        let cross = t.last_cross();
        let since = match self.lap_seen {
            Some((c, since)) if c == cross => since,
            _ => {
                self.lap_seen = Some((cross, mono));
                mono
            }
        };
        if mono - since < LAP_IDLE_S {
            return false;
        }
        if let Some(c) = cross {
            self.session.retain(|r| r.t <= c + lap::MAX_SEGMENT_S);
        }
        true
    }

    /// Stops the lap session; returns it for saving when it has a lap.
    pub fn lap_stop(&mut self) -> Option<Saved> {
        let t = self.lap.take()?;
        let saved = self.session_saved(&t, false);
        self.session.clear();
        saved
    }

    /// Uses a lap of a saved session as the reference (`None`: the session's best).
    pub fn set_reference(&mut self, r: Option<Reference>) -> Result<(), CmdError> {
        let t = self
            .lap
            .as_mut()
            .ok_or_else(|| err("no_session", "start a lap session first"))?;
        t.set_reference(r);
        Ok(())
    }

    /// The best lap's distance → time table (to store with the session).
    pub fn best_table(&self) -> Option<Vec<(f64, f64)>> {
        self.lap
            .as_ref()
            .and_then(|t| t.best_table().map(<[_]>::to_vec))
    }

    // ------------------------------------------------------------------ inputs

    /// A GPS fix that arrived at monotonic time `mono` (seconds); `local_now_ms` is the
    /// camera's wall clock then (milliseconds of local time read as UTC, the clock clip names
    /// use).
    pub fn on_fix(&mut self, f: &Fix, mono: f64, local_now_ms: Option<i64>) -> Vec<Out> {
        let t = f.t();
        if self.last_fix.as_ref().is_some_and(|l| t <= l.t()) {
            return Vec::new();
        }
        let fix_dt = self.last_fix.as_ref().map(|l| t - l.t());
        let mut out = Vec::new();
        // Camera clock − GPS time: the smallest of the last 20 (arrival delay is positive);
        // a clock step of more than a second starts over.
        if let Some(l) = local_now_ms
            && f.dated
        {
            let o = l - f.t_ms;
            if self.clock_offset_ms().is_some_and(|m| (o - m).abs() > 1000) {
                self.local_offs.clear();
            }
            self.local_offs.push_back(o);
            if self.local_offs.len() > 20 {
                self.local_offs.pop_front();
            }
        }
        // GPS time ↔ monotonic offset: the smallest arrival delay of the last 20 fixes.
        self.offsets.push_back(mono - t);
        if self.offsets.len() > 20 {
            self.offsets.pop_front();
        }
        self.times.push_back(t);
        while self.times.front().is_some_and(|x| t - x > 2.0) {
            self.times.pop_front();
        }
        let p = Pt {
            t,
            v: f.speed_mps,
            valid: f.valid,
            sats: f.satellites,
            hdop: f.hdop,
        };
        if f.valid {
            // Doppler speed: ~0.05 m/s 1σ in open sky; scaled with HDOP, and with the fix
            // interval below 100 ms so 20 or 25 Hz fixes carry no more weight a second than
            // 10 Hz ones (above 10 Hz the chip may well be interpolating: not independent).
            let sigma = 0.08 * f.hdop.unwrap_or(2.0).max(1.0) * fast_fix_scale(fix_dt);
            self.fusion.on_gps(t, f.speed_mps, sigma);
        }
        // g from GPS (speed change), smoothed over three fix intervals.
        let gg = self
            .last_pt
            .filter(|a| a.valid && p.valid && t - a.t <= 1.0)
            .and_then(|a| accel::gps_g(a.v, p.v, t - a.t));
        if let Some(g) = gg {
            self.gps_g.push_back(g);
            if self.gps_g.len() > 3 {
                self.gps_g.pop_front();
            }
        } else {
            self.gps_g.clear();
        }
        let gps_g_smooth = (!self.gps_g.is_empty())
            .then(|| self.gps_g.iter().sum::<f64>() / self.gps_g.len() as f64);
        // Accelerometer: mean of the samples since the previous fix.
        let n = self.acc_since_fix.len();
        let acc_mean = (n > 0).then(|| {
            let s = self
                .acc_since_fix
                .iter()
                .fold([0.0; 3], |s, a| [s[0] + a[0], s[1] + a[1], s[2] + a[2]]);
            [s[0] / n as f64, s[1] / n as f64, s[2] / n as f64]
        });
        self.acc_since_fix.clear();
        if let (Some(a), Some(g)) = (acc_mean, gg)
            && let Some(h) = self.model.horizontal(a)
        {
            let was = self.model.axis_learned();
            self.model.learn(h, g, p.v);
            if self.model.axis_learned() != was
                && let Some(r) = self.run.as_mut()
            {
                r.set_axis_ready(true);
            }
        }
        let accel_g = acc_mean.and_then(|a| self.model.long_lat(a));
        let (g_long, g_lat, g_src) = match accel_g {
            Some((lo, la)) => (Some(lo), Some(la), Some("accel")),
            None => (gps_g_smooth, None, gps_g_smooth.map(|_| "gps")),
        };
        if f.valid && f.speed_mps > 3.0 {
            self.moving_heading = f.heading_deg.map(|h| (t, h));
        }
        // Speed stats.
        if p.valid {
            if let Some(a) = self.speed.last.filter(|a| a.valid && t - a.t <= 2.0) {
                self.speed.dist += kin::distance(&[a, p], a.t, t);
                if p.v > run::STILL_MPS || a.v > run::STILL_MPS {
                    self.speed.moving_s += t - a.t;
                }
            }
            self.speed.max = self.speed.max.max(p.v);
            self.speed.last = Some(p);
        }
        let row = Row {
            t,
            valid: f.valid,
            lat: f.lat,
            lon: f.lon,
            speed_mps: f.speed_mps,
            heading_deg: f.heading_deg,
            alt_m: f.alt_m,
            sats: f.satellites,
            hdop: f.hdop,
            g_long,
        };
        out.push(Out::Record(Record {
            t_ms: f.t_ms,
            offset_ms: self.clock_offset_ms().unwrap_or(0),
            lat: f.lat.filter(|_| f.valid),
            lon: f.lon.filter(|_| f.valid),
            speed_mps: f.valid.then_some(f.speed_mps),
            heading_deg: f.heading_deg.filter(|_| f.valid),
            alt_m: f.alt_m.filter(|_| f.valid),
            fix: match f.fix_name() {
                "3d" => 3,
                "2d" => 2,
                _ => 0,
            },
            sats: f.satellites,
            hdop: f.hdop,
            acc_m: f.acc_m,
            ax: acc_mean.map(|a| a[0]),
            ay: acc_mean.map(|a| a[1]),
            az: acc_mean.map(|a| a[2]),
            g_long: accel_g.map(|g| g.0),
            g_lat: accel_g.map(|g| g.1),
        }));
        self.recent.push_back(row);
        while self.recent.len() > RECENT_ROWS
            || self.recent.front().is_some_and(|r| t - r.t > RECENT_S)
        {
            self.recent.pop_front();
        }
        // Test.
        if let Some(r) = self.run.as_mut() {
            let before = r.phase();
            if let Some(o) = r.on_point(p, g_long) {
                let saved = self.test_saved(&o);
                self.done = true;
                out.push(Out::Save(Box::new(saved)));
            } else if r.phase() != before && matches!(r.phase(), Phase::Armed | Phase::Running) {
                self.done = false;
            }
        }
        // Lap session.
        if self.lap.is_some() {
            self.push_session_row(row);
            if let (Some(lat), Some(lon)) = (f.lat, f.lon)
                && let Some(t) = self.lap.as_mut()
                && let Some(l) = t.on_point(LapPt { pt: p, lat, lon })
            {
                out.push(Out::LapDone(l));
                let t = self.lap.take().expect("lap");
                if let Some(s) = self.session_saved(&t, true) {
                    out.push(Out::Save(Box::new(s)));
                }
                self.lap = Some(t);
            }
        }
        self.last_fix = Some(f.clone());
        self.last_pt = Some(p);
        if self.active || self.run.is_some() || self.lap.is_some() {
            let live = LiveSample {
                time: fmt_time(t),
                valid: f.valid,
                speed_mps: f.speed_mps,
                heading_deg: f.heading_deg.filter(|_| f.speed_mps > 1.0),
                lat: f.lat,
                lon: f.lon,
                satellites: f.satellites,
                rate_hz: self.rate_hz(),
                g_long: g_long.map(round3),
                g_lat: g_lat.map(round3),
                g_source: g_src.map(str::to_string),
                max_speed_mps: self.speed.max,
                avg_speed_mps: if self.speed.moving_s > 0.0 {
                    self.speed.dist / self.speed.moving_s
                } else {
                    0.0
                },
                trip_distance_m: self.speed.dist,
                trip_time_s: self.speed.moving_s,
                run: self.run.as_ref().and_then(Run::live),
                lap: self
                    .lap
                    .as_ref()
                    .filter(|t| t.state() == LapState::Timing)
                    .map(LapTimer::live),
            };
            out.push(Out::Sample(Box::new(live)));
        }
        out
    }

    /// No GPS lines for a while (the mux is gone, the UART went quiet): what the last fix said
    /// no longer holds. The section shows no fix, a start line can not be set at the old
    /// position, and an armed test waits for GPS again. A running test and a lap session go on
    /// as they are. Again before the next fix it does nothing.
    pub fn gps_lost(&mut self) {
        if self.last_fix.take().is_none() {
            return;
        }
        self.last_pt = None;
        self.moving_heading = None;
        self.times.clear();
        self.gps_g.clear();
        if let Some(r) = self.run.as_mut() {
            r.gps_lost();
        }
    }

    /// An accelerometer sample (g, chip axes) read at monotonic time `mono`. Returns the fused
    /// sample once the vehicle axis is learned and GPS has anchored the filter.
    pub fn on_accel(&mut self, a: [f64; 3], mono: f64) -> Option<FusedPt> {
        let standing = self
            .last_fix
            .as_ref()
            .is_some_and(|f| f.valid && f.speed_mps < run::STILL_MPS);
        self.model.on_sample(a, standing);
        if self.acc_since_fix.len() < 256 {
            self.acc_since_fix.push(a);
        }
        let fused = self.fuse(a, mono);
        self.decel_trigger(a, mono);
        fused
    }

    fn fuse(&mut self, a: [f64; 3], mono: f64) -> Option<FusedPt> {
        if !self.model.axis_learned() {
            return None;
        }
        let (lo, la) = self.model.long_lat(a)?;
        let off = self.offsets.iter().copied().reduce(f64::min)?;
        let p = self.fusion.on_accel(mono - off, lo, la)?;
        self.fused.push_back(p);
        while self.fused.front().is_some_and(|f| p.t - f.t > 180.0) {
            self.fused.pop_front();
        }
        Some(p)
    }

    fn decel_trigger(&mut self, a: [f64; 3], mono: f64) {
        // The deceleration trigger: two samples in a row past the threshold.
        let Some(r) = self.run.as_mut() else {
            self.trig = None;
            return;
        };
        if r.setup().kind != kind::DECEL
            || r.setup().trigger() != "accel"
            || r.phase() != Phase::Armed
        {
            self.trig = None;
            return;
        }
        let thr = r.setup().accel_trigger_g();
        match self.model.long_lat(a) {
            Some((lo, _)) if lo <= -thr => match self.trig {
                Some(first) => {
                    if let Some(off) = self.offsets.iter().copied().reduce(f64::min) {
                        r.on_decel_trigger(first - off);
                    }
                    self.trig = None;
                }
                None => self.trig = Some(mono),
            },
            _ => self.trig = None,
        }
    }

    /// Measured fix rate over the last 2 s.
    pub fn rate_hz(&self) -> f64 {
        match (self.times.front(), self.times.back()) {
            (Some(a), Some(b)) if b > a => (self.times.len() - 1) as f64 / (b - a),
            _ => 0.0,
        }
    }

    // ------------------------------------------------------------------ state

    /// The `performance` section.
    pub fn section(&self) -> PerformanceSection {
        let (state, waiting) = if !self.wants_sensors() {
            ("inactive", None)
        } else {
            match self.run.as_ref().map(Run::phase) {
                Some(Phase::Running) => ("running", None),
                Some(Phase::Armed) => ("armed", None),
                Some(Phase::Waiting(w)) if self.done => ("done", Some(w)),
                Some(Phase::Waiting(w)) => ("waiting", Some(w)),
                None => ("idle", None),
            }
        };
        let rate = self.rate_hz();
        let f = self.last_fix.as_ref();
        let fresh = f.filter(|_| self.times.len() >= 2 || rate > 0.0);
        let gps = PerfGpsSection {
            rate_hz: Some((rate * 2.0).round() / 2.0),
            fix: Some(fresh.map_or("none", Fix::fix_name).into()),
            satellites: fresh.and_then(|f| f.satellites),
            quality: Some(self.gps_quality().into()),
            mode: Some(self.gps_mode.clone()),
            used: fresh.map(|f| dtt_core::events::PerfSatSystems {
                gps: Some(f.used[1]),
                glonass: Some(f.used[2]),
                galileo: Some(f.used[3]),
                bds: Some(f.used[4]),
            }),
        };
        let accel = PerfAccelSection {
            state: Some(
                match self.model.state() {
                    AccelState::Absent => "absent",
                    AccelState::Calibrating => "calibrating",
                    AccelState::Ready => "ready",
                }
                .into(),
            ),
            range_g: self.accel_cfg.map(|c| c.range_g),
            rate_hz: self.accel_cfg.map(|c| c.rate_hz),
            axis_learned: Some(self.model.axis_learned()),
        };
        let lap = match &self.lap {
            Some(t) => {
                let r = t.reference();
                PerfLapSection {
                    state: Some(
                        match t.state() {
                            LapState::Waiting => "waiting",
                            LapState::Timing => "timing",
                        }
                        .into(),
                    ),
                    line: Some(t.line().clone()),
                    laps: Some(t.laps().len() as u32),
                    last_lap_s: t.laps().last().map(|l| l.time_s),
                    best_lap_s: t.best_s(),
                    reference_lap_s: r.as_ref().map(|r| r.time_s),
                    reference: r.map(|r| r.source.to_string()),
                }
            }
            None => PerfLapSection {
                state: Some("off".into()),
                line: self.line.clone(),
                ..Default::default()
            },
        };
        PerformanceSection {
            state: Some(state.into()),
            waiting_for: waiting.map(str::to_string),
            test: Some(self.setup.clone()),
            gps: Some(gps),
            accel: Some(accel),
            lap: Some(lap),
            last_result_id: self.last_result_id.clone(),
        }
    }

    /// `good`, `fair`, `poor` or `none` for the current GPS (API.md §17.4, applied to the last
    /// 2 s).
    pub fn gps_quality(&self) -> &'static str {
        let Some(f) = self.last_fix.as_ref().filter(|f| f.valid) else {
            return "none";
        };
        if self.times.len() < 2 {
            return "none";
        }
        let rate = self.rate_hz();
        let sats = f.satellites.unwrap_or(0);
        let hdop = f.hdop.unwrap_or(99.0);
        if rate >= 8.0 && sats >= 6 && hdop <= 2.0 {
            "good"
        } else if rate >= 1.8 && sats >= 5 && hdop <= 4.0 {
            "fair"
        } else {
            "poor"
        }
    }

    // ------------------------------------------------------------------ results

    /// Camera clock minus GPS time, ms (camera local ms = GPS Unix ms + this).
    pub fn clock_offset_ms(&self) -> Option<i64> {
        self.local_offs.iter().copied().min()
    }

    fn local_at(&self, t: f64) -> Option<String> {
        self.clock_offset_ms()
            .map(|o| fmt_local(((t * 1000.0).round() as i64 + o).div_euclid(1000)))
    }

    fn push_session_row(&mut self, r: Row) {
        if self.session_skip > 0 {
            self.session_skip -= 1;
            return;
        }
        self.session.push(r);
        self.session_skip = self.session_stride - 1;
        if self.session.len() >= SESSION_ROWS {
            // Thin: keep every other row and halve the rate from now on.
            let mut i = 0;
            self.session.retain(|_| {
                i += 1;
                i % 2 == 1
            });
            self.session_stride *= 2;
        }
    }

    fn test_saved(&self, o: &run::Outcome) -> Saved {
        // Re-time on the fused trace when it covers the test (perf/README.md "Fusion").
        let fused: Vec<FusedPt> = self
            .fused
            .iter()
            .filter(|f| f.t >= o.t_start - 3.0 && f.t <= o.t_end + 3.0)
            .copied()
            .collect();
        let s = &self.setup;
        let decel = s.kind == kind::DECEL;
        let refined = if (decel && s.trigger() == "accel") || s.end_distance_m.is_some() {
            // An accelerometer-triggered start is a sample time already, at whatever speed the
            // car had: not re-timed at all, or the start would move to the nominal speed.
            // Distance tests end on distance, which fusion does not improve (no better position).
            None
        } else {
            crate::fusion::refine(
                &fused,
                s.start_speed_mps,
                s.end_speed_mps,
                decel,
                (s.rollout && !decel && s.start_speed_mps <= 0.0)
                    .then_some(dtt_core::performance::ROLLOUT_M),
                o.t_start,
                o.t_end,
            )
        };
        let mut o = o.clone();
        let timing = match refined {
            Some((t0, t1, d)) if (t0 - o.t_start).abs() < 1.0 && (t1 - o.t_end).abs() < 1.0 => {
                o.t_start = t0;
                o.t_end = t1;
                o.time_s = t1 - t0;
                o.distance_m = d;
                "fused"
            }
            _ => "gps",
        };
        let o = &o;
        let rows: Vec<Row> = self
            .recent
            .iter()
            .filter(|r| r.t >= o.t_start - run::PRE_S && r.t <= o.t_end + 0.5)
            .copied()
            .collect();
        let grade = crate::grade::grade(
            rows.iter().map(|r| (r.t, r.alt_m)),
            o.t_start,
            o.t_end,
            o.distance_m,
        );
        let trap = s.end_distance_m.map(|_| kin::speed_at(&o.trace, o.t_end));
        let summary = ResultSummary {
            id: String::new(),
            kind: self.setup.kind.clone(),
            test: Some(self.setup.clone()),
            started_at: fmt_time(o.t_start),
            local_time: self.local_at(o.t_start),
            time_s: Some(round3(o.time_s)),
            distance_m: Some(round2(o.distance_m)),
            start_speed_mps: Some(round3(o.start_speed_mps)),
            mfdd_mps2: o.mfdd_mps2.map(round2),
            corrected_distance_m: o.corrected_distance_m.map(round2),
            peak_g: o.peak_g.map(round2),
            trap_speed_mps: trap.map(round3),
            elevation_change_m: grade.map(|g| round2(g.0)),
            slope_pct: grade.map(|g| round2(g.1)),
            quality: o.quality.level.into(),
            quality_notes: o.quality.notes.iter().map(|s| s.to_string()).collect(),
            timing: Some(timing.into()),
            rate_hz: round2(o.quality.rate_hz),
            max_gap_s: round3(o.quality.max_gap_s),
            min_satellites: o.quality.min_sats,
            max_hdop: o.quality.max_hdop,
            laps: None,
            clips: Vec::new(),
        };
        Saved {
            detail: ResultDetail {
                summary,
                ..Default::default()
            },
            rows,
            t0: o.t_start,
            session_open: false,
        }
    }

    fn session_saved(&self, t: &LapTimer, open: bool) -> Option<Saved> {
        let laps = t.laps();
        let first = laps.first()?;
        let t0 = parse_time(&first.started_at)?;
        let pts: Vec<Pt> = self.session.iter().map(Row::pt).collect();
        let end = t0 + laps.iter().map(|l| l.time_s).sum::<f64>();
        let q = kin::quality(&pts, t0, end);
        let summary = ResultSummary {
            id: String::new(),
            kind: kind::LAP.into(),
            test: None,
            started_at: first.started_at.clone(),
            local_time: self.local_at(t0),
            time_s: t.best_s().map(round3),
            distance_m: Some(round2(laps.iter().map(|l| l.distance_m).sum())),
            start_speed_mps: None,
            mfdd_mps2: None,
            corrected_distance_m: None,
            peak_g: None,
            trap_speed_mps: None,
            elevation_change_m: None,
            slope_pct: None,
            quality: q.level.into(),
            quality_notes: q.notes.iter().map(|s| s.to_string()).collect(),
            timing: Some("gps".into()),
            rate_hz: round2(q.rate_hz),
            max_gap_s: round3(q.max_gap_s),
            min_satellites: q.min_sats,
            max_hdop: q.max_hdop,
            laps: Some(laps.len() as u32),
            clips: Vec::new(),
        };
        Some(Saved {
            detail: ResultDetail {
                summary,
                laps_list: laps.to_vec(),
                line: Some(t.line().clone()),
                trace: Vec::new(),
            },
            rows: self
                .session
                .iter()
                .filter(|r| r.t >= t0 - 2.0)
                .copied()
                .collect(),
            t0,
            session_open: open,
        })
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// The distance from `t0` to every row, negative before it: what [`kin::distance`] gives for
/// that stretch, for all rows in one pass. A lap session has up to [`SESSION_ROWS`] rows, and
/// adding up the trace again for each of them took seconds of a camera core.
fn distances(rows: &[Row], t0: f64) -> Vec<f64> {
    let mut out = Vec::with_capacity(rows.len());
    // The distance covered up to the row, and up to `t0` (clamped to the ends of the trace).
    let (mut sum, mut at_t0) = (0.0, 0.0);
    let mut prev: Option<&Row> = None;
    for r in rows {
        if let Some(a) = prev
            && r.t > a.t
        {
            let dt = r.t - a.t;
            if t0 > a.t {
                let x = t0.min(r.t) - a.t;
                let v = a.speed_mps + (r.speed_mps - a.speed_mps) * x / dt;
                at_t0 = sum + (a.speed_mps + v) / 2.0 * x;
            }
            sum += (a.speed_mps + r.speed_mps) / 2.0 * dt;
        }
        out.push(sum);
        prev = Some(r);
    }
    for d in &mut out {
        *d -= at_t0;
    }
    out
}

/// The trace of a saved result, relative to `t0`, at most `max` points (evenly downsampled).
pub fn trace(rows: &[Row], t0: f64, max: usize) -> Vec<TracePoint> {
    let all: Vec<TracePoint> = rows
        .iter()
        .zip(distances(rows, t0))
        .map(|(r, d)| TracePoint {
            t_s: round3(r.t - t0),
            speed_mps: round3(r.speed_mps),
            distance_m: round2(d),
            lat: r.lat,
            lon: r.lon,
            heading_deg: r.heading_deg,
            g_long: r.g_long.map(round3),
            alt_m: r.alt_m.map(round2),
        })
        .collect();
    dtt_core::media::downsample(&all, max)
}

/// The distance → time table of lap `n` (1-based) of a saved session, for use as a reference.
pub fn lap_reference(detail: &ResultDetail, rows: &[Row], n: u32) -> Option<Reference> {
    let lap = detail.laps_list.iter().find(|l| l.n == n)?;
    let t0 = parse_time(&lap.started_at)?;
    let t1 = t0 + lap.time_s;
    let mut table = vec![(0.0, 0.0)];
    for (r, d) in rows.iter().zip(distances(rows, t0)) {
        if r.t > t0 && r.t < t1 {
            table.push((d, r.t - t0));
        }
    }
    table.push((lap.distance_m, lap.time_s));
    Some(Reference {
        time_s: lap.time_s,
        source: "result",
        table,
    })
}

/// g as m/s² (for display helpers).
pub fn g_to_mps2(g: f64) -> f64 {
    g * G
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nmea::Fix;

    fn fix(t: f64, v: f64) -> Fix {
        Fix {
            t_ms: (t * 1000.0).round() as i64,
            dated: true,
            valid: true,
            lat: Some(52.0),
            lon: Some(13.0 + (t - T0) * 1e-5),
            speed_mps: v,
            heading_deg: Some(90.0),
            satellites: Some(12),
            hdop: Some(0.7),
            alt_m: Some(40.0),
            fix_type: Some(3),
            acc_m: None,
            used: [0, 8, 0, 0, 4],
            in_view: [0; 5],
        }
    }

    const T0: f64 = 1_797_584_400.0;

    #[test]
    fn times_format() {
        assert_eq!(fmt_time(T0 + 0.25), "2026-12-18T09:00:00.250Z");
        assert_eq!(fmt_local(1_797_584_400), "2026-12-18T09:00:00");
        assert_eq!(parse_time("2026-12-18T09:00:00.250Z"), Some(T0 + 0.25));
        assert_eq!(parse_time("2026-12-18T09:00:00Z"), Some(T0));
        assert_eq!(parse_time("2026-12-18T09:00:00.Z"), None);
    }

    #[test]
    fn a_test_through_the_engine() {
        let mut e = Engine::new(None);
        assert_eq!(e.section().state.as_deref(), Some("inactive"));
        e.set_active(true);
        e.arm(None).unwrap();
        assert_eq!(e.section().state.as_deref(), Some("waiting"));
        let mut saved = vec![];
        let mut samples = 0;
        let mut records = vec![];
        let mut t = T0;
        let mut v: f64 = 0.0;
        for i in 0..200 {
            if i > 20 {
                v = (v + 0.5).min(30.0); // 5 m/s²
            }
            for o in e.on_fix(
                &fix(t, v),
                t - T0 + 0.05,
                Some(((t + 3600.05) * 1000.0) as i64),
            ) {
                match o {
                    Out::Save(s) => saved.push(s),
                    Out::Sample(_) => samples += 1,
                    Out::Record(r) => records.push(r),
                    Out::LapDone(_) => {}
                }
            }
            if i == 10 {
                assert_eq!(e.section().state.as_deref(), Some("armed"));
            }
            t += 0.1;
        }
        assert_eq!(samples, 200);
        assert_eq!(records.len(), 200);
        assert!(
            (records[150].offset_ms - 3_600_050).abs() <= 1,
            "{:?}",
            records[150]
        );
        assert_eq!(records[150].fix, 3);
        assert_eq!(saved.len(), 1);
        let s = &saved[0].detail.summary;
        assert!(
            (s.time_s.unwrap() - 100.0 / 3.6 / 5.0).abs() < 0.002,
            "{s:?}"
        );
        assert_eq!(s.quality, "good");
        assert!(
            s.local_time
                .as_deref()
                .unwrap()
                .starts_with("2026-12-18T10:00:0")
        );
        assert!(
            s.started_at.starts_with("2026-12-18T09:00:02."),
            "{}",
            s.started_at
        );
        let sec = e.section();
        assert_eq!(sec.state.as_deref(), Some("done"));
        assert_eq!(sec.waiting_for.as_deref(), Some("stop"));
        assert_eq!(sec.gps.unwrap().quality.as_deref(), Some("good"));
        let tr = trace(&saved[0].rows, saved[0].t0, 2000);
        assert!(tr.first().unwrap().t_s < 0.0);
        let at_end = tr
            .iter()
            .rev()
            .find(|p| p.t_s <= s.time_s.unwrap())
            .unwrap();
        assert!((at_end.distance_m - s.distance_m.unwrap()).abs() < 2.0);
        // max/avg speed.
        let live = e
            .on_fix(&fix(t, 30.0), 100.0, None)
            .into_iter()
            .find_map(|o| match o {
                Out::Sample(s) => Some(s),
                _ => None,
            })
            .unwrap();
        assert_eq!(live.max_speed_mps, 30.0);
        assert!(live.avg_speed_mps > 10.0 && live.avg_speed_mps < 30.0);
        assert_eq!(live.g_source.as_deref(), Some("gps"));
    }

    /// A row every 100 ms with a wandering speed and one gap.
    fn long_rows(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| Row {
                t: T0 + i as f64 * 0.1 + if i > n / 2 { 1.7 } else { 0.0 },
                valid: true,
                speed_mps: 25.0 + 20.0 * (i as f64 * 0.013).sin(),
                ..Row::default()
            })
            .collect()
    }

    #[test]
    fn distances_agree_with_the_integral() {
        let rows = long_rows(200);
        let pts: Vec<Pt> = rows.iter().map(Row::pt).collect();
        // Between two rows, on a row, inside the gap, before the first and after the last.
        for t0 in [4.237, 5.0, 11.0, -3.0, 900.0].map(|t| T0 + t) {
            for (r, d) in rows.iter().zip(distances(&rows, t0)) {
                let want = if r.t >= t0 {
                    kin::distance(&pts, t0, r.t)
                } else {
                    -kin::distance(&pts, r.t, t0)
                };
                assert!(
                    (d - want).abs() < 1e-6,
                    "t0 {t0} row {}: {d} vs {want}",
                    r.t
                );
            }
        }
        // Two rows with the same time add nothing.
        let mut twice = rows.clone();
        twice.insert(50, rows[50]);
        assert_eq!(distances(&twice, T0)[199], distances(&rows, T0)[198]);
        assert!(distances(&[], T0).is_empty());
    }

    /// A full lap session (30 min at 10 Hz) is one pass: added up again for every row it is
    /// 324 million segments, tens of seconds in this build.
    #[test]
    fn a_long_session_is_traced_in_one_pass() {
        let rows = long_rows(SESSION_ROWS);
        let started = std::time::Instant::now();
        let tr = trace(&rows, T0 + 100.05, usize::MAX);
        let lap = Lap {
            n: 1,
            time_s: 1600.0,
            distance_m: 40_000.0,
            max_speed_mps: 45.0,
            min_speed_mps: 5.0,
            quality: "good".into(),
            started_at: fmt_time(T0 + 100.05),
        };
        let detail = ResultDetail {
            laps_list: vec![lap],
            ..Default::default()
        };
        let r = lap_reference(&detail, &rows, 1).unwrap();
        assert!(started.elapsed().as_secs_f64() < 1.0);
        assert_eq!(tr.len(), SESSION_ROWS);
        // The table counts from the lap's start, as the trace does.
        let p = &tr[1001];
        let q = r.table[1];
        assert!((q.0 - p.distance_m).abs() < 0.01 && (q.1 - p.t_s).abs() < 0.001);
        assert!(r.table.windows(2).all(|w| w[1].1 > w[0].1));
    }

    #[test]
    fn a_test_at_twenty_hz() {
        // The high-rate profile: fixes every 50 ms. Same timing, "good", and the test window
        // still fits in the rows kept.
        let mut e = Engine::new(None);
        e.set_active(true);
        e.arm(None).unwrap();
        let mut saved = vec![];
        let (mut t, mut v) = (T0, 0.0f64);
        for i in 0..400 {
            if i > 40 {
                v = (v + 0.25).min(30.0); // 5 m/s²
            }
            for o in e.on_fix(&fix(t, v), t - T0 + 0.02, None) {
                if let Out::Save(s) = o {
                    saved.push(s);
                }
            }
            t += 0.05;
        }
        assert_eq!(saved.len(), 1);
        let s = &saved[0].detail.summary;
        assert!(
            (s.time_s.unwrap() - 100.0 / 3.6 / 5.0).abs() < 0.002,
            "{s:?}"
        );
        assert_eq!(s.quality, "good");
        assert!(e.section().gps.unwrap().rate_hz.unwrap() >= 19.5);
    }

    #[test]
    fn fast_fixes_weigh_like_ten_hz() {
        assert_eq!(fast_fix_scale(None), 1.0);
        assert_eq!(fast_fix_scale(Some(0.1)), 1.0);
        assert_eq!(fast_fix_scale(Some(0.5)), 1.0);
        assert!((fast_fix_scale(Some(0.05)) - 2f64.sqrt()).abs() < 1e-12);
        assert!((fast_fix_scale(Some(0.04)) - 2.5f64.sqrt()).abs() < 1e-12);
    }

    #[test]
    fn eighth_mile_with_trap_speed_and_slope() {
        let mut e = Engine::new(None);
        e.set_active(true);
        let mut setup = dtt_core::performance::preset_setup("0_100_kmh").unwrap();
        setup.preset = Some("custom".into());
        setup.end_speed_mps = 0.0;
        setup.end_distance_m = Some(dtt_core::performance::MILE_M / 8.0);
        e.arm(Some(setup)).unwrap();
        let mut saved = vec![];
        let (mut t, mut v, mut x) = (T0, 0.0f64, 0.0f64);
        for i in 0..300 {
            if i > 20 {
                v += 0.4; // 4 m/s²
            }
            x += v * 0.1;
            // 2 % uphill.
            let mut f = fix(t, v);
            f.alt_m = Some(40.0 + 0.02 * x);
            for o in e.on_fix(&f, t - T0, None) {
                if let Out::Save(s) = o {
                    saved.push(s);
                }
            }
            t += 0.1;
        }
        let s = &saved.first().expect("a result").detail.summary;
        let eighth = dtt_core::performance::MILE_M / 8.0;
        let want = (2.0 * eighth / 4.0).sqrt();
        assert!((s.time_s.unwrap() - want).abs() < 0.01, "{s:?}");
        assert_eq!(s.timing.as_deref(), Some("gps"));
        let trap = s.trap_speed_mps.unwrap();
        assert!((trap - 4.0 * want).abs() < 0.05, "trap {trap}");
        assert!((s.slope_pct.unwrap() - 2.0).abs() < 0.3, "{s:?}");
        assert!(s.elevation_change_m.unwrap() > 3.0);
    }

    #[test]
    fn line_needs_fix_and_heading() {
        let mut e = Engine::new(None);
        assert_eq!(e.line_here(None).unwrap_err().code, "no_fix");
        e.on_fix(&fix(T0, 0.0), 0.0, None);
        assert_eq!(e.line_here(None).unwrap_err().code, "no_heading");
        e.on_fix(&fix(T0 + 0.1, 10.0), 0.1, None);
        let l = e.line_here(None).unwrap();
        assert_eq!(l.heading_deg, 90.0);
        assert_eq!(e.lap_stop(), None);
        e.lap_start().unwrap();
        assert_eq!(e.arm(None).unwrap_err().code, "busy");
        assert_eq!(e.section().lap.unwrap().state.as_deref(), Some("waiting"));
    }

    /// Drives over a line across the road every 60 s, `laps` times, then away for ever; one
    /// fix a second. Returns the engine and the time.
    fn lap_session(laps: usize) -> (Engine, f64) {
        let mut e = Engine::new(None);
        e.set_line(LapLine {
            lat: 52.0,
            lon: 13.0,
            heading_deg: 90.0,
            width_m: 30.0,
        })
        .unwrap();
        e.lap_start().unwrap();
        let mut t = T0;
        for _ in 0..=laps {
            // 30 s towards the line and 30 s past it at 10 m/s, starting again from the far
            // side: only the way over it matters here.
            for i in 0..60 {
                let mut f = fix(t, 10.0);
                f.lon = Some(13.0 + (f64::from(i) - 29.5) * 1.5e-4);
                e.on_fix(&f, t - T0, None);
                assert!(!e.lap_forgotten(t - T0));
                t += 1.0;
            }
        }
        (e, t)
    }

    #[test]
    fn a_forgotten_lap_session_ends_with_its_laps() {
        let (mut e, start) = lap_session(3);
        assert_eq!(e.section().lap.unwrap().laps, Some(3));
        let crossed = e.lap.as_ref().unwrap().last_cross().unwrap();
        // Driving on without crossing the line.
        let mut t = start;
        while !e.lap_forgotten(t - T0) {
            let mut f = fix(t, 25.0);
            f.lon = Some(13.1);
            e.on_fix(&f, t - T0, None);
            t += 1.0;
            assert!(t < start + 2.0 * LAP_IDLE_S, "never ended");
        }
        assert!(t - crossed >= LAP_IDLE_S && t - crossed < LAP_IDLE_S + 5.0);
        let s = e.lap_stop().unwrap();
        assert!(!s.session_open);
        assert_eq!(s.detail.laps_list.len(), 3);
        // Up to the end of the last lap, not the hour after it.
        assert!(s.rows.last().unwrap().t <= crossed + lap::MAX_SEGMENT_S);
        assert!(s.rows.len() > 150);
        assert!(!e.wants_sensors());
    }

    /// A session whose line is never crossed holds the sensors too, and ends the same way,
    /// also without any fix. A new session starts a new hour.
    #[test]
    fn a_session_that_never_crossed_the_line_ends() {
        let (mut e, _) = lap_session(0);
        e.lap_stop();
        for start in [100.0, 9000.0] {
            e.lap_start().unwrap();
            assert!(!e.lap_forgotten(start));
            assert!(!e.lap_forgotten(start + LAP_IDLE_S - 1.0));
            assert!(e.lap_forgotten(start + LAP_IDLE_S));
            assert_eq!(e.lap_stop(), None);
            assert!(!e.lap_forgotten(start + 2.0 * LAP_IDLE_S));
        }
    }

    #[test]
    fn lost_gps_leaves_nothing_of_the_last_fix() {
        let mut e = Engine::new(None);
        e.set_active(true);
        e.arm(None).unwrap();
        for i in 0..20 {
            e.on_fix(&fix(T0 + f64::from(i) * 0.1, 0.0), f64::from(i) * 0.1, None);
        }
        e.on_fix(&fix(T0 + 2.0, 0.2), 2.0, None);
        assert_eq!(e.section().state.as_deref(), Some("armed"));
        let g = e.section().gps.unwrap();
        assert_eq!(g.quality.as_deref(), Some("good"));
        e.moving_heading = Some((T0 + 2.0, 90.0));
        e.gps_lost();
        let sec = e.section();
        assert_eq!(sec.state.as_deref(), Some("waiting"));
        assert_eq!(sec.waiting_for.as_deref(), Some("gps"));
        let g = sec.gps.unwrap();
        assert_eq!(g.rate_hz, Some(0.0));
        assert_eq!(g.fix.as_deref(), Some("none"));
        assert_eq!(g.quality.as_deref(), Some("none"));
        assert_eq!(g.satellites, None);
        assert_eq!(e.line_here(None).unwrap_err().code, "no_fix");
        // Back: armed again once the car has stood for the usual time.
        for i in 0..6 {
            e.on_fix(&fix(T0 + 10.0 + f64::from(i) * 0.1, 0.0), 10.0, None);
        }
        assert_eq!(e.section().state.as_deref(), Some("armed"));
        // A running test goes on through a short silence and is timed.
        let mut saved = 0;
        for i in 1..80 {
            let (t, v) = (T0 + 10.5 + f64::from(i) * 0.1, f64::from(i) * 0.5);
            let out = e.on_fix(&fix(t, v), t - T0, None);
            saved += out.iter().filter(|o| matches!(o, Out::Save(_))).count();
            if i == 30 {
                e.gps_lost();
                assert_eq!(e.section().state.as_deref(), Some("running"));
            }
        }
        assert_eq!(saved, 1);
        // So does a lap session.
        e.cancel();
        e.line_here(None).unwrap();
        e.lap_start().unwrap();
        e.gps_lost();
        assert_eq!(e.section().lap.unwrap().state.as_deref(), Some("waiting"));
    }

    #[test]
    fn presets_resolve_and_custom_is_checked() {
        let mut e = Engine::new(None);
        let s = e
            .set_setup(TestSetup {
                kind: "decel".into(),
                preset: Some("60_0_mph".into()),
                start_speed_mps: 0.0,
                end_speed_mps: 0.0,
                rollout: false,
                trigger: Some("accel".into()),
                accel_trigger_g: Some(0.4),
                unit: None,
                end_distance_m: None,
            })
            .unwrap();
        assert!((s.start_speed_mps - 26.8224).abs() < 1e-9);
        assert_eq!(s.trigger.as_deref(), Some("accel"));
        let bad = e.set_setup(TestSetup {
            kind: "accel".into(),
            preset: None,
            start_speed_mps: 10.0,
            end_speed_mps: 5.0,
            rollout: false,
            trigger: None,
            accel_trigger_g: None,
            unit: None,
            end_distance_m: None,
        });
        assert_eq!(bad.unwrap_err().code, "invalid_value");
    }

    /// Two stops from `v_top` at `b` m/s² (the first teaches the forward axis), 10 Hz fixes
    /// and 32 Hz samples without noise, both shifted by a phase; the result of `setup`, armed
    /// before the second stop, and when that stop began.
    fn braking(
        setup: &TestSetup,
        v_top: f64,
        b: f64,
        gps_phase: f64,
        acc_phase: f64,
    ) -> (ResultSummary, f64) {
        // Still for 5 s, 4 m/s² up to v_top, 5 s at speed, the stop; then the same again.
        let cycle = 5.0 + v_top / 4.0 + 5.0 + v_top / b;
        let brake_at = cycle - v_top / b;
        let truth = |t: f64| -> (f64, f64) {
            let r = if t >= 2.0 * cycle { 0.0 } else { t % cycle };
            if r < 5.0 {
                (0.0, 0.0)
            } else if r < 5.0 + v_top / 4.0 {
                ((r - 5.0) * 4.0, 4.0)
            } else if r < brake_at {
                (v_top, 0.0)
            } else {
                ((cycle - r) * b, -b)
            }
        };
        let cfg = accel::ChipConfig::decode(0xc1, 0x00, 0x04).unwrap();
        let mut e = Engine::new(Some(cfg));
        e.set_active(true);
        let (mut next_fix, mut next_acc) = (gps_phase, acc_phase);
        let mut armed = false;
        while next_fix < 2.0 * cycle + 3.0 {
            if next_acc <= next_fix {
                let g = truth(next_acc).1 / dtt_core::performance::G;
                e.on_accel([g, 0.17, -0.985], next_acc);
                next_acc += 1.0 / 32.0;
                continue;
            }
            if !armed && next_fix > cycle + 1.0 {
                assert!(e.model.axis_learned());
                e.arm(Some(setup.clone())).unwrap();
                armed = true;
            }
            for o in e.on_fix(&fix(T0 + next_fix, truth(next_fix).0), next_fix, None) {
                if let Out::Save(s) = o {
                    return (s.detail.summary, T0 + cycle + brake_at);
                }
            }
            next_fix += 0.1;
        }
        panic!("no result at {v_top} m/s, {b} m/s², phases {gps_phase} and {acc_phase}");
    }

    /// Every combination of three decelerations and the phases of the two clocks.
    fn braking_cases() -> impl Iterator<Item = (f64, f64, f64)> {
        [6.0, 8.0, 9.5].into_iter().flat_map(|b| {
            (0..5).flat_map(move |g| {
                (0..6).map(move |a| (b, f64::from(g) * 0.02, f64::from(a) / 32.0 / 6.0))
            })
        })
    }

    /// The fused stop ends where the car stands: the extrapolation from 0.15 m/s to 0 uses the
    /// deceleration measured before that crossing, not the sample after it, where the car
    /// may stand already (that added up to 0.3 s).
    #[test]
    fn a_fused_stop_is_not_timed_too_long() {
        let setup = preset_setup("100_0_kmh").unwrap();
        let mut fused = 0;
        for (b, g, a) in braking_cases() {
            let (s, _) = braking(&setup, 32.0, b, g, a);
            let want = 100.0 / 3.6 / b;
            assert!(
                (s.time_s.unwrap() - want).abs() < 0.01,
                "{b} m/s², phases {g} and {a}: {s:?}, want {want}"
            );
            fused += u32::from(s.timing.as_deref() == Some("fused"));
        }
        assert!(fused > 10, "{fused} stops were timed on the fused trace");
    }

    /// A stop that started at the accelerometer's trigger, above the nominal speed, keeps
    /// that start, its time and its distance: the fused trace never moves the start to the
    /// crossing of the nominal speed.
    #[test]
    fn an_accelerometer_triggered_stop_keeps_its_start() {
        let mut setup = preset_setup("100_0_kmh").unwrap();
        setup.trigger = Some("accel".into());
        let v = 30.0; // 108 km/h
        for (b, g, a) in braking_cases() {
            let (s, start) = braking(&setup, v, b, g, a);
            assert_eq!(s.timing.as_deref(), Some("gps"), "{s:?}");
            // The first sample of the braking, at most one sample period after its start.
            let late = parse_time(&s.started_at).unwrap() - start;
            assert!((-0.002..0.034).contains(&late), "{late}: {s:?}");
            // Linear speed between 10 Hz fixes rounds the start of the braking off a little.
            let want = v * v / 2.0 / b;
            let d = s.distance_m.unwrap();
            assert!(
                d <= want + 0.5 && d > want - 1.5,
                "{d} m, want {want}: {s:?}"
            );
        }
    }

    #[test]
    fn fused_timing_with_the_accelerometer() {
        // Chip mounted rolled: gravity on -z and y, forward on +x.
        let cfg = accel::ChipConfig::decode(0xc1, 0x00, 0x04).unwrap();
        let mut e = Engine::new(Some(cfg));
        e.set_active(true);
        let g_vec = |a_fwd: f64| [a_fwd / dtt_core::performance::G, 0.17, -0.985];
        // Truth: 6 s still, then 4 m/s² with a 0.4 s shift every 2 s, three runs (the first
        // teaches the axis).
        let accel_at = |t: f64| -> f64 {
            let r = t % 30.0;
            if !(6.0..26.0).contains(&r) || ((r - 6.0) % 2.0) > 1.6 {
                0.0
            } else if r < 16.0 {
                4.0
            } else {
                -6.0
            }
        };
        let mut v: f64 = 0.0;
        let mut saved = vec![];
        let dt = 1.0 / 32.0;
        let mut k = 0usize;
        let mut armed = false;
        let mut traj: Vec<(f64, f64)> = vec![];
        while (k as f64) * dt < 90.0 {
            let t = k as f64 * dt;
            let a = if v <= 0.0 {
                accel_at(t).max(0.0)
            } else {
                accel_at(t)
            };
            let mono = t + 0.05;
            e.on_accel(g_vec(a), mono);
            traj.push((t, v));
            if k.is_multiple_of(16) {
                // 2 Hz fix, arriving 50 ms after its epoch.
                for o in e.on_fix(&fix(T0 + t, v), mono, None) {
                    if let Out::Save(s) = o {
                        saved.push(s);
                    }
                }
            }
            v = (v + a * dt).max(0.0);
            if !armed && t > 40.0 && e.model.axis_learned() {
                e.arm(None).unwrap();
                armed = true;
            }
            k += 1;
        }
        assert!(e.model.axis_learned(), "axis learned on the first run");
        let s = saved.first().expect("a timed run").detail.summary.clone();
        assert_eq!(s.timing.as_deref(), Some("fused"), "{s:?}");
        // The simulated car's own crossing of 100 km/h (speed is linear between samples),
        // from its launch at 66 s.
        let want = traj
            .windows(2)
            .filter(|w| w[0].0 >= 66.0)
            .find_map(|w| {
                kin::crossing(
                    &Pt::new(w[0].0, w[0].1),
                    &Pt::new(w[1].0, w[1].1),
                    100.0 / 3.6,
                    true,
                )
            })
            .unwrap()
            - 66.0;
        assert!(
            (s.time_s.unwrap() - want).abs() < 0.06,
            "{} vs {want}",
            s.time_s.unwrap()
        );
    }
}
