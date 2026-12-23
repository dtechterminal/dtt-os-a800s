//! From the controller's state to Two dots screens: which board, and with what real values.
//! Values with no source are left out, never made up (README "Two dots", "Hidden for now").

use crate::assets::Font;
use crate::dots::{
    self, Band, BandGround, Body, Cam, Cams, Column, Keys, Lead, Page, Right, Tone, key, key_tone,
};
use crate::gfx::Rgba;
use crate::model::{Camera, DrivingView, Key, SpeedUnit, parse_rfc3339};
use crate::screens;
use crate::widget::Widget;

use super::{
    Act, Confirm, Info, Menu, Mode, Overlay, STAMPS, Saved, Screen, Shell, Signal, VideoLayout,
};

/// A phone's name (untrusted) for a 40-pixel line.
pub(super) fn name(s: &str) -> String {
    dots::sanitize(Font::Lead40, s, 32)
}

/// An error text from another service (untrusted) for a quiet line.
pub(super) fn untrusted(s: &str) -> String {
    dots::sanitize(Font::Line26, s, 60)
}

/// A menu: crumb and four columns, each with what its key does.
pub(super) struct MenuView {
    pub crumb: &'static str,
    pub cols: [Option<(Column, Act)>; 4],
}

fn col(word: &str, lines: &[String], act: Act) -> Option<(Column, Act)> {
    Some((
        Column {
            word: word.into(),
            body: if lines.is_empty() {
                Body::None
            } else {
                Body::Lines(lines.to_vec())
            },
            tone: Tone::Active,
            chosen: None,
            status: None,
        },
        act,
    ))
}

fn value(word: &str, v: Option<String>, act: Act) -> Option<(Column, Act)> {
    Some((
        Column {
            word: word.into(),
            body: v.map_or(Body::None, Body::Value),
            tone: Tone::Active,
            chosen: None,
            status: None,
        },
        act,
    ))
}

fn back(word: &str, act: Act) -> Option<(Column, Act)> {
    Some((
        Column {
            word: word.into(),
            body: Body::None,
            tone: Tone::Quiet,
            chosen: None,
            status: None,
        },
        act,
    ))
}

fn lines(v: &[Option<String>]) -> Vec<String> {
    v.iter().flatten().cloned().collect()
}

/// `2160p` from camweb's `VideoRes` value (`3840x2160P30`).
/// A resolution as the screen shows it: `3840x2160` (recorderd's status) → `2160p`; `2160p`
/// (stockbridge's) as it is. Value72 is sized for `2160p`: the long form ran across the next
/// column (Menu › Camera, car test of 20 Dec 2026).
fn short_res(r: &str) -> String {
    match r.split_once('x') {
        Some((_, h)) if h.parse::<u32>().is_ok() => format!("{h}p"),
        _ => r.to_string(),
    }
}

fn res_label(v: &str) -> Option<String> {
    let h = v.split('x').nth(1)?.split('P').next()?;
    h.parse::<u32>().ok().map(|h| format!("{h}p"))
}

/// Settings durations: `30 s`, `5 min`, `1 h`.
fn dur(s: i64) -> String {
    match s {
        s if s < 60 => format!("{s} s"),
        s if s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} min", s / 60),
    }
}

/// Trip durations: `41 min`, `1 h 12 min`.
fn trip_dur(s: i64) -> String {
    let m = s.max(0) / 60;
    if m < 60 {
        format!("{m} min")
    } else {
        format!("{} h {} min", m / 60, m % 60)
    }
}

fn hm(unix_s: i64) -> String {
    let s = unix_s.rem_euclid(86_400);
    format!("{:02}:{:02}", s / 3600, s / 60 % 60)
}

/// `17 DEC` of the camera's local date.
pub(super) fn date(unix_s: i64) -> String {
    // Days to civil date (H. Hinnant's algorithm).
    let z = unix_s.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    const MONTHS: [&str; 12] = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    format!("{d} {}", MONTHS[(m - 1) as usize])
}

/// `482 913`.
fn spaced(code: &str) -> String {
    if code.len() == 6 && code.is_ascii() {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_string()
    }
}

fn human(s: &str) -> String {
    let s = s.replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

impl Shell {
    fn clock_hm(&self) -> Option<(String, String)> {
        self.clock
            .as_ref()
            .and_then(|c| c.split_once(':'))
            .map(|(h, m)| (h.to_string(), m.to_string()))
    }

    /// The dots: red while recording, amber while heat lowers the stream, a ring otherwise.
    pub(super) fn cams(&self) -> Cams {
        let st = &self.status;
        let rec = st
            .recording
            .as_ref()
            .is_some_and(|r| r.state == "recording")
            // recorderd keeps saying `recording` while it waits for a card to come back.
            && st.sd.as_ref().is_none_or(|s| s.state != "missing");
        let lowered = st.thermal.as_ref().is_some_and(|t| {
            t.actions
                .iter()
                .any(|a| a == "fps_reduced" || a == "bitrate_reduced")
        });
        let on = if lowered {
            Cam::Lowered
        } else {
            Cam::Recording
        };
        let one = |c: Option<&Camera>, unknown: bool| {
            if rec && (c.is_some_and(|c| c.state == "ok") || unknown) {
                on
            } else {
                Cam::Off
            }
        };
        match st.cameras.as_ref() {
            Some(c) => [one(Some(&c.front), false), one(Some(&c.rear), false)],
            // Recording means the front camera; nothing says the rear one is.
            None => [one(None, true), Cam::Off],
        }
    }

    fn band(&self, ground: BandGround) -> Band {
        Band::new(&self.clock_hm(), self.cams(), ground)
    }

    fn front_res(&self) -> Option<String> {
        self.status
            .cameras
            .as_ref()
            .filter(|c| c.front.state == "ok")
            .and_then(|c| c.front.resolution.as_deref().map(short_res))
            .or_else(|| self.cam_settings["VideoRes"].as_str().and_then(res_label))
    }

    /// The running front mode as recorderd names it (`1080p60`, `2160p30`), from the status
    /// (`resolution` `1920x1080` or `1080p`, `fps` 60).
    fn front_mode_running(&self) -> Option<String> {
        let f = &self
            .status
            .cameras
            .as_ref()
            .filter(|c| c.front.state == "ok")?
            .front;
        let r = f.resolution.as_deref()?;
        let h = match r.split_once('x') {
            Some((_, h)) => h,
            None => r.strip_suffix('p')?,
        };
        Some(format!(
            "{}p{}",
            h.parse::<u32>().ok()?,
            f.fps?.round() as u32
        ))
    }

    pub(super) fn rear_text(&self) -> String {
        match self.status.cameras.as_ref().map(|c| &c.rear) {
            Some(c) if c.state == "ok" => c
                .resolution
                .as_deref()
                .map_or_else(|| "on".into(), short_res),
            Some(c) if c.state == "absent" => "not connected".into(),
            Some(c) if c.state == "no_signal" => "no signal".into(),
            Some(c) if !c.state.is_empty() => human(&c.state).to_lowercase(),
            _ => "not known".into(),
        }
    }

    fn clip_min(&self) -> Option<u32> {
        if let Some(s) = self.cam_settings["clip_length_s"].as_u64() {
            return u32::try_from(s / 60).ok();
        }
        let v = self.cam_settings["VideoClipTime"].as_str()?;
        v.strip_suffix("MIN")?.parse().ok()
    }

    /// camweb answers with recorderd's settings (a recorder switch boot): its ids, not cardv's.
    pub(super) fn recorderd_settings(&self) -> bool {
        self.cam_settings["clip_length_s"].is_number()
    }

    /// The logo on the video: recorderd's `burnin_logo`, else camweb's watermark (cardv).
    pub(super) fn logo_on(&self) -> Option<bool> {
        if self.recorderd_settings() {
            self.cam_settings["burnin_logo"].as_bool()
        } else {
            self.watermark
        }
    }

    fn card_pct(&self) -> Option<u32> {
        self.status
            .sd
            .as_ref()
            .filter(|s| s.total_bytes > 0 && s.state != "missing")
            .map(|s| {
                let used = s.total_bytes.saturating_sub(s.free_bytes);
                ((used as f64 / s.total_bytes as f64) * 100.0).round() as u32
            })
    }

    /// The camera's temperature, as powerd steps on it (the battery NTC).
    fn heat_c(&self) -> Option<i64> {
        self.status
            .thermal
            .as_ref()
            .and_then(|t| t.battery_c)
            .map(|c| c.round() as i64)
    }

    fn gps_line(&self) -> Option<String> {
        let g = self.status.gps.as_ref()?;
        let fix = matches!(g.fix.as_str(), "2d" | "3d");
        Some(match (g.satellites, fix) {
            (Some(n), true) => format!("{n} sats · fix"),
            (Some(n), false) => format!("{n} sats · no fix yet"),
            (None, true) => "fix".into(),
            (None, false) => "no fix yet".into(),
        })
    }

    fn speed_text(&self) -> Option<(String, String)> {
        let (unit, factor) = match self.settings.speed_unit {
            SpeedUnit::Kmh => ("KM/H", 3.6),
            SpeedUnit::Mph => ("MPH", 2.236_936),
        };
        self.shown_speed.map(|v| {
            (
                format!("{:.0}", (v * factor).clamp(0.0, 999.0)),
                unit.to_string(),
            )
        })
    }

    pub(super) fn night(&self) -> bool {
        self.clock.is_some() && {
            let h = self.local_s(self.now.unix_s).rem_euclid(86_400) / 3600;
            !(7..19).contains(&h)
        }
    }

    /// The note under the Clock and Speed views (`Dots-Moving`): yellow when a camera stopped,
    /// amber when heat lowered it.
    /// A switch boot whose recorderd shows no picture (no display): say that recording goes
    /// on.
    fn no_live_note(&self) -> Option<(String, Rgba)> {
        let rec = self.status.recording.as_ref().map(|r| r.state.as_str());
        (self.no_picture() && rec == Some("recording"))
            .then(|| ("RECORDING · NO LIVE PICTURE".to_owned(), dots::WORDS))
    }

    fn cams_note(&self) -> Option<(String, Rgba)> {
        let [f, r] = self.cams();
        let mut notes = Vec::new();
        if f == Cam::Off && r == Cam::Off {
            notes.push("NOT RECORDING");
        } else {
            if f == Cam::Off {
                notes.push("FRONT CAMERA NOT RECORDING");
            }
            if r == Cam::Off {
                notes.push("REAR CAMERA NOT RECORDING");
            }
            match (f == Cam::Lowered, r == Cam::Lowered) {
                (true, true) => notes.push("LOWERED FOR HEAT"),
                (true, false) => notes.push("FRONT LOWERED FOR HEAT"),
                (false, true) => notes.push("REAR LOWERED FOR HEAT"),
                _ => {}
            }
        }
        if notes.is_empty() {
            return None;
        }
        let color = if f == Cam::Off || r == Cam::Off {
            dots::HAZARD
        } else {
            dots::HEAT
        };
        Some((notes.join(" · "), color))
    }

    fn trip(&self) -> dots::Trip {
        let start = self
            .status
            .recording
            .as_ref()
            .filter(|r| r.state == "recording")
            .and_then(|r| r.since.as_deref())
            .and_then(parse_rfc3339);
        let Some(start) = start.filter(|s| *s <= self.now.unix_s) else {
            return dots::Trip::default();
        };
        let saved: Vec<&(i64, Saved)> = self.saved.iter().filter(|(t, _)| *t >= start).collect();
        let last_label = saved.last().map(|(t, what)| match what {
            Saved::Impact => format!("IMPACT {}", hm(self.local_s(*t))),
            _ => format!("SAVED {}", hm(self.local_s(*t))),
        });
        dots::Trip {
            line: Some(format!(
                "{} · {} saved",
                trip_dur(self.now.unix_s - start),
                saved.len()
            )),
            start: Some((hm(self.local_s(start)), start)),
            now: self.now.unix_s,
            saved: saved.iter().map(|(t, _)| *t).collect(),
            last_label,
        }
    }

    // -------------------------------------------------------------- home

    fn home(&self) -> (Vec<Widget>, Rgba) {
        match self.mode() {
            Mode::Start => (dots::start_check(&self.start_view()), dots::GROUND),
            Mode::Moving => self.moving_view(),
            Mode::Stopped => {
                let live = self.settings.driving_view == DrivingView::Live && !self.live_off();
                let mic = self.mic().map(|m| if m { "on" } else { "off" });
                let v = dots::Stopped {
                    clock: self.clock_hm(),
                    cams: self.cams(),
                    card: self.card_pct().map(|p| format!("{p}%")),
                    heat: self.heat_c().map(|c| format!("{c}°")),
                    trip: self.trip(),
                    live,
                    rear: self.video == Some(VideoLayout::FrontRearHigh) && self.inset_shown(),
                    keys: [
                        key("PHOTO", self.photo_key_note()),
                        key("SAVE", Some("this moment")),
                        key("MIC", mic),
                        key("MENU", Some("hold: map")),
                    ],
                    note: self.no_live_note(),
                };
                let bg = if live { Rgba::CLEAR } else { dots::GROUND };
                let mut out = dots::stopped(&v);
                // Stopped near a camera (a red light before it, a jam): the badge stays. Live
                // view: bottom left above the tape band, clear of the rear picture (x 586 on).
                // Trip board: top right, beside THIS TRIP and above the tape's labels.
                if let Some(d) = self.speedcam_distance() {
                    if live {
                        dots::speedcam_badge(&mut out, dots::MARGIN, STOPPED_BADGE_Y, d);
                    } else {
                        let x = crate::gfx::W - dots::MARGIN - dots::speedcam_badge_w(d);
                        dots::speedcam_badge(&mut out, x, STOPPED_TRIP_BADGE_Y, d);
                    }
                }
                (out, bg)
            }
            Mode::Parked => {
                let p = &self.powerd_settings;
                let guard = p["parking.enabled"].as_bool();
                let guard_line = guard.map(|g| {
                    let limit = p["parking.max_h"]
                        .as_i64()
                        .filter(|_| g)
                        .map(|h| format!(" · off after {h} h"))
                        .unwrap_or_default();
                    format!("Parking guard: {}{limit}", if g { "on" } else { "off" })
                });
                let v = dots::Parked {
                    clock: self.clock_hm(),
                    cams: self.cams(),
                    right: None,
                    trip: self.trip(),
                    guard_line,
                    keys: [
                        // Review needs playback on the camera (not built yet).
                        None,
                        None,
                        guard.and_then(|g| key("GUARD", Some(if g { "on" } else { "off" }))),
                        key("MENU", None),
                    ],
                };
                (dots::parked(&v), dots::GROUND)
            }
        }
    }

    /// Under PHOTO: the photo's progress, else why the rear viewer did not open, else how to
    /// open it (hold the key) while it can.
    fn photo_key_note(&self) -> Option<&'static str> {
        let s10_k1 = self.settings.forget_all_hold && self.settings.forget_all_key == Key::K1;
        self.photo_note
            .map(|n| n.0)
            .or(self.rear_note.map(|n| n.0))
            .or_else(|| (!s10_k1 && self.rear_refusal().is_none()).then_some("hold: rear"))
    }

    fn start_view(&self) -> dots::StartCheck {
        let cams = self.cams();
        let rec = self.status.recording.as_ref().map(|r| r.state.as_str());
        let title = match rec {
            Some("recording") => "READY",
            Some("starting") | None => "STARTING",
            _ => "NOT RECORDING",
        };
        let say = |c: Cam| match c {
            Cam::Recording => "recording",
            Cam::Lowered => "lowered for heat",
            Cam::Off => "not recording",
        };
        let front = match self.front_res() {
            Some(r) => format!("{r} · {}", say(cams[0])),
            None => say(cams[0]).to_string(),
        };
        let rear = match self.status.cameras.as_ref().map(|c| &c.rear) {
            Some(c) if c.state == "ok" => match &c.resolution {
                Some(r) => format!("{} · {}", short_res(r), say(cams[1])),
                None => say(cams[1]).to_string(),
            },
            _ => self.rear_text(),
        };
        let mut rows = Vec::new();
        if let Some(sd) = self.status.sd.as_ref() {
            let value = match (sd.state.as_str(), self.card_pct()) {
                ("ok", Some(p)) => format!("{p}% full · {:.1} GB free", sd.free_bytes as f64 / 1e9),
                ("missing", _) => "no card".into(),
                (s, _) => human(s),
            };
            rows.push(dots::CheckRow {
                label: "CARD".into(),
                value,
            });
        }
        if let Some(g) = self.gps_line() {
            rows.push(dots::CheckRow {
                label: "GPS".into(),
                value: g,
            });
        }
        if let Some(on) = self.powerd_settings["parking.enabled"].as_bool() {
            let value = if on {
                match self.powerd_settings["parking.delay_s"].as_i64() {
                    Some(d) => format!("Guard on · starts {} after ignition off", dur(d)),
                    None => "Guard on".into(),
                }
            } else {
                "Guard off".into()
            };
            rows.push(dots::CheckRow {
                label: "PARKING".into(),
                value,
            });
        }
        dots::StartCheck {
            clock: self.clock_hm(),
            cams,
            title: title.into(),
            date: self
                .clock
                .as_ref()
                .map(|_| date(self.local_s(self.now.unix_s))),
            front,
            rear,
            rows,
            footer: "While moving, any key saves the moment.".into(),
        }
    }

    /// The key row while moving (`driving_keys` shown): every key saves the moment there
    /// ([`Shell::home_gesture`]), so each says so.
    fn moving_keys(&self) -> Option<Keys> {
        self.moving_keys_shown()
            .then(|| std::array::from_fn(|_| key("SAVE", Some("this moment"))))
    }

    fn moving_view(&self) -> (Vec<Widget>, Rgba) {
        let cam = self.speedcam_distance();
        // Clock and Speed: a camera ahead takes the note's place and, when shown, the key row's
        // (both views are full above it; the keys keep saving).
        let keys = if cam.is_some() {
            None
        } else {
            self.moving_keys()
        };
        match self.settings.driving_view {
            DrivingView::Live if !self.live_off() => {
                let keys = self.moving_keys();
                let rear = match keys {
                    Some(_) => VideoLayout::FrontRearHigh,
                    None => VideoLayout::FrontRear,
                };
                let over_keys = keys.is_some();
                let v = dots::LiveView {
                    clock: self.clock_hm(),
                    cams: self.cams(),
                    speed: self.speed_text(),
                    rear: self.video == Some(rear) && self.inset_shown(),
                    keys,
                };
                let mut out = dots::live_view(&v);
                // Bottom left, clear of the rear picture in the corner; above the key row
                // when it shows (the rear picture is then above it on the right).
                if let Some(d) = cam {
                    let y = if over_keys {
                        dots::BADGE_OVER_KEYS_Y
                    } else {
                        dots::KEYS_Y
                    };
                    dots::speedcam_badge(&mut out, dots::MARGIN, y, d);
                }
                (out, Rgba::CLEAR)
            }
            // Heat took the live picture away: the clock instead.
            DrivingView::Live | DrivingView::Clock => {
                let mut out = dots::clock_view(&dots::ClockView {
                    clock: self.clock_hm(),
                    cams: self.cams(),
                    night: self.night(),
                    note: if cam.is_some() {
                        None
                    } else {
                        self.cams_note().or_else(|| self.no_live_note())
                    },
                    keys,
                });
                if let Some(d) = cam {
                    centred_badge(&mut out, d);
                }
                (out, dots::GROUND)
            }
            DrivingView::Speed => {
                let unit = match self.settings.speed_unit {
                    SpeedUnit::Kmh => "KM/H",
                    SpeedUnit::Mph => "MPH",
                };
                let v = dots::SpeedView {
                    clock: self.clock_hm(),
                    cams: self.cams(),
                    speed: self.speed_text().map(|s| s.0),
                    unit: unit.into(),
                    note: if cam.is_some() {
                        None
                    } else {
                        self.cams_note()
                    },
                    keys,
                };
                let mut out = dots::speed_view(&v);
                if let Some(d) = cam {
                    centred_badge(&mut out, d);
                }
                (out, dots::GROUND)
            }
            DrivingView::Off => (dots::off(), dots::GROUND),
        }
    }

    /// Distance to the speed camera ahead, metres, while speedcamd reports one (its feed only
    /// does within 1 km and while alerts are on).
    fn speedcam_distance(&self) -> Option<u32> {
        let s = self.status.speedcam.as_ref().filter(|s| s.enabled)?;
        s.alert.as_ref().map(|a| a.distance_m)
    }

    // -------------------------------------------------------------- signals

    /// The event banner, drawn over the screen's own widgets ([`Shell::banner`]).
    fn banner_view(&self, out: &mut Vec<Widget>, s: Signal) {
        match s {
            Signal::Saved { at, what } => self.saved_view(out, at, what),
            Signal::Heat => self.heat_view(out),
        }
    }

    fn saved_view(&self, out: &mut Vec<Widget>, at: i64, what: Saved) {
        let what = match what {
            Saved::Mark => "the current clip",
            Saved::Impact => "an impact",
            Saved::Event => "an event clip",
        };
        dots::saved(
            out,
            &dots::Saved {
                line: format!("{} · {what}", hm(self.local_s(at))),
                body: "Locked on the card. Recording goes on.".into(),
            },
        );
    }

    /// HOT: what powerd lowered, from its actions. Its ladder never pauses a camera (D18).
    fn heat_view(&self, out: &mut Vec<Widget>) {
        let t = self.status.thermal.as_ref();
        let has = |a: &str| t.is_some_and(|t| t.actions.iter().any(|x| x == a));
        let line = if has("fps_reduced") {
            "Frame rate lowered. Recording goes on."
        } else if has("live_off") {
            "Live view off. Recording goes on."
        } else if has("screen_dim") {
            "Screen dimmed. Recording goes on."
        } else {
            "Nothing lowered yet. Recording goes on."
        };
        let taken: Vec<&str> = [
            ("screen dimmed", "screen_dim"),
            ("live view off", "live_off"),
            ("frame rate lowered", "fps_reduced"),
        ]
        .iter()
        .filter(|(_, a)| has(a))
        .map(|(label, _)| *label)
        .collect();
        let steps = if taken.is_empty() {
            "Steps: screen, live view, frame rate.".to_string()
        } else {
            format!("So far: {}.", taken.join(" · "))
        };
        dots::heat(
            out,
            &dots::Heat {
                word: match self.heat_c() {
                    Some(c) => format!("HOT {c}°"),
                    None => "HOT".into(),
                },
                line: line.into(),
                steps,
            },
        );
    }

    fn not_recording_view(&self, reason: &str) -> Vec<Widget> {
        dots::hazard(&dots::Hazard {
            clock: self.clock_hm(),
            cams: self.cams(),
            word: "NOT RECORDING".into(),
            hot: false,
            reason: reason.into(),
            body: vec![
                "Nothing is being saved.".into(),
                "Stop when safe, then press any key.".into(),
            ],
        })
    }

    /// cardv stopped for a test: a full-screen card, so the panel never shows the stale
    /// power-on logo through the see-through live view and nobody takes it for a hang.
    fn paused_view(&self) -> Vec<Widget> {
        let p = self.recorder.paused.as_ref();
        let ago = p.map(|p| (self.now.mono_ms as i64 - p.since_ms).max(0) as u64 / 1000);
        let first = match (p.and_then(|p| p.reason.clone()), ago) {
            (Some(r), Some(a)) => format!("{r} · {}", ago_text(a)),
            (None, Some(a)) => format!("Recorder stopped for a test {}", ago_text(a)),
            (r, None) => r.unwrap_or_else(|| "Recorder stopped for a test".into()),
        };
        let up = self
            .recorder
            .uptime_s
            .map(|u| format!("Camera up {} · it is not stuck", dur_text(u)))
            .unwrap_or_else(|| "The camera is not stuck".into());
        dots::hazard(&dots::Hazard {
            clock: self.clock_hm(),
            cams: self.cams(),
            word: "TEST RUNNING".into(),
            hot: false,
            reason: "Recording paused".into(),
            body: vec![first, up],
        })
    }

    fn shutdown_view(&self) -> Vec<Widget> {
        let p = self.status.power.as_ref();
        let reason = p
            .and_then(|p| p.shutdown_reason.clone())
            .unwrap_or_else(|| {
                let heat = self
                    .status
                    .thermal
                    .as_ref()
                    .is_some_and(|t| t.actions.iter().any(|a| a == "shutdown_pending"));
                if heat {
                    "heat".into()
                } else if p.is_some_and(|p| p.source == "battery") {
                    "power_loss".into()
                } else {
                    String::new()
                }
            });
        let h = |word: &str, hot: bool, reason: &str, body: &[&str]| dots::Hazard {
            clock: self.clock_hm(),
            cams: self.cams(),
            word: word.into(),
            hot,
            reason: reason.into(),
            body: body.iter().map(|s| s.to_string()).collect(),
        };
        let v = match reason.as_str() {
            "heat" => h(
                &match self.heat_c() {
                    Some(c) => format!("TOO HOT {c}°"),
                    None => "TOO HOT".into(),
                },
                true,
                "Switching off to protect itself.",
                &[
                    "The last clip is saved.",
                    "Let it cool down, then start it again.",
                ],
            ),
            "power_loss" => h(
                "POWER LOST",
                false,
                "Saving the last clip",
                &["The camera switches off in a moment."],
            ),
            "parking_timeout" => h(
                "PARKING OVER",
                false,
                "Switching off",
                &[
                    "The parking time is over.",
                    "This protects the car battery.",
                ],
            ),
            "low_battery" => h(
                "BATTERY LOW",
                false,
                "Switching off",
                &["The last clip is saved."],
            ),
            _ => h("SWITCHING OFF", false, "Saving the last clip", &[]),
        };
        dots::hazard(&v)
    }

    fn ruled(&self, crumb: &str) -> Band {
        self.band(BandGround::Ruled).crumb(crumb)
    }

    fn approval_view(&self) -> Vec<Widget> {
        let a = self.df.pending_approval().cloned().unwrap_or_default();
        let code = dots::sanitize(Font::Line26, &a.check_code, 8);
        dots::page(&Page {
            band: self.ruled("PHONE › PAIR A PHONE"),
            lead: Lead::Word("ALLOW?".into()),
            line: Some(format!("“{}”", name(&a.client_name))),
            body: vec![
                format!("Check code {code}: it must match the phone."),
                "If nobody presses a key, the phone is not allowed.".into(),
            ],
            keys: [
                key_tone("DENY", None, Tone::Quiet),
                None,
                None,
                key("ALLOW", None),
            ],
        })
    }

    /// What *Forget all* does to the Wi-Fi password, before it is asked: without netd's status
    /// there is nobody to change it. The answer then says what happened.
    fn wifi_change(&self) -> &'static str {
        let running = |w: &crate::model::Wifi| w.hotspot.state.is_some();
        if self.status.wifi.as_ref().is_some_and(running) {
            "The Wi-Fi password changes, so phones pair again."
        } else {
            "Wi-Fi is not running. Its password may not change."
        }
    }

    fn hold_view(&self, s: u32) -> Vec<Widget> {
        dots::page(&Page {
            band: self.ruled("FORGET ALL PHONES"),
            lead: Lead::Code(10u32.saturating_sub(s).to_string()),
            line: Some("Keep holding to forget all phones.".into()),
            // One line fits under the number.
            body: vec![self.wifi_change().into()],
            keys: [None, None, None, None],
        })
    }

    // -------------------------------------------------------------- menus

    pub(super) fn menu(&self, m: Menu) -> MenuView {
        let st = &self.status;
        let p = &self.powerd_settings;
        let on_off = |b: bool| if b { "on" } else { "off" }.to_string();
        match m {
            Menu::Root => {
                let wifi = st.wifi.as_ref().and_then(|w| match w.mode.as_deref() {
                    Some("home") => Some("Home Wi-Fi".to_string()),
                    _ => match w.hotspot.state.as_deref() {
                        Some("up") => Some("Wi-Fi on".into()),
                        Some(_) => Some("Wi-Fi off".into()),
                        None => None,
                    },
                });
                MenuView {
                    crumb: "MENU",
                    cols: [
                        col(
                            "CAMERA",
                            &lines(&[
                                Some(match self.front_res() {
                                    Some(r) => format!("Front {r}"),
                                    None => "Front".into(),
                                }),
                                Some(format!("Rear {}", self.rear_text())),
                                self.clip_min().map(|m| format!("Clip {m} min")),
                                self.mic().map(|m| format!("Mic {}", on_off(m))),
                            ]),
                            Act::Open(Menu::Camera),
                        ),
                        col(
                            "PHONE",
                            &lines(&[
                                Some("Pair a phone".into()),
                                wifi,
                                st.wifi
                                    .as_ref()
                                    .and_then(|w| w.clients)
                                    .map(|n| format!("{n} on the hotspot")),
                            ]),
                            Act::Open(Menu::Phone),
                        ),
                        col(
                            "DEVICE",
                            &lines(&[
                                self.card_pct().map(|p| format!("Card {p}%")),
                                self.heat_c().map(|c| format!("Heat {c}°")),
                                self.gps_line().map(|g| format!("GPS {g}")),
                            ]),
                            Act::Open(Menu::Device),
                        ),
                        back("CLOSE", Act::Close),
                    ],
                }
            }
            Menu::Camera => {
                let rear = match st.cameras.as_ref().map(|c| &c.rear) {
                    Some(c) if c.state == "ok" => Body::Value(
                        c.resolution
                            .as_deref()
                            .map_or_else(|| "on".into(), short_res),
                    ),
                    _ => Body::Lines(vec![human(&self.rear_text())]),
                };
                MenuView {
                    crumb: "MENU › CAMERA",
                    cols: [
                        value("FRONT", self.front_res(), Act::Open(Menu::Front)),
                        // One mode, nothing to choose, and never off (D18).
                        Some((
                            Column {
                                word: "REAR".into(),
                                body: rear,
                                tone: Tone::Active,
                                chosen: None,
                                status: None,
                            },
                            Act::None,
                        )),
                        col(
                            "MORE",
                            &["Clip length".into(), "Microphone".into(), "Parking".into()],
                            Act::Open(Menu::CameraMore),
                        ),
                        back("BACK", Act::Back),
                    ],
                }
            }
            // recorderd (Phase 2) serves `front_mode`; a change applies when recorderd next
            // starts its pipeline (recorderd/README.md "Live settings"). 1080p60 is hidden
            // while it records at 30 fps (CAMERA-ISSUES R11). Phase 1 shows the stock three.
            Menu::Front if self.cam_settings["front_mode"].is_string() => {
                let set = self.cam_settings["front_mode"].as_str().unwrap_or_default();
                let running = self.front_mode_running();
                let opt = |label: &str, v: &'static str, why: &str| {
                    let chosen = set == v;
                    let note = if running.as_deref() == Some(v) {
                        "IN USE"
                    } else {
                        "AT RESTART"
                    };
                    Some((
                        Column {
                            word: label.into(),
                            body: Body::Lines(vec![why.into()]),
                            tone: Tone::Active,
                            chosen: chosen.then(|| note.to_string()),
                            status: None,
                        },
                        if chosen {
                            Act::None
                        } else {
                            Act::Setting("front_mode", v)
                        },
                    ))
                };
                MenuView {
                    crumb: "CAMERA › FRONT CAMERA",
                    cols: [
                        None,
                        opt("1440p", "1440p30", "Less detail"),
                        opt("2160p", "2160p30", "Most detail"),
                        back("BACK", Act::Back),
                    ],
                }
            }
            Menu::Front => {
                let cur = self.front_res();
                let opt = |label: &str, v: &'static str, why: &str| {
                    let chosen = cur.as_deref() == Some(label);
                    Some((
                        Column {
                            word: label.into(),
                            body: Body::Lines(vec![why.into()]),
                            tone: Tone::Active,
                            chosen: chosen.then(|| "IN USE".to_string()),
                            status: None,
                        },
                        if chosen {
                            Act::None
                        } else {
                            Act::Setting("VideoRes", v)
                        },
                    ))
                };
                MenuView {
                    crumb: "CAMERA › FRONT CAMERA",
                    cols: [
                        opt("1080p", "1920x1080P30", "Longest loop"),
                        opt("1600p", "2848x1600P30", "In between"),
                        opt("2160p", "3840x2160P30", "Most detail"),
                        back("BACK", Act::Back),
                    ],
                }
            }
            Menu::CameraMore => {
                let parking = if p.is_null() {
                    vec!["Not available".to_string()]
                } else {
                    lines(&[
                        p["parking.enabled"]
                            .as_bool()
                            .map(|g| format!("Guard {}", on_off(g))),
                        p["parking.delay_s"]
                            .as_i64()
                            .map(|d| format!("Starts after {}", dur(d))),
                        p["parking.max_h"]
                            .as_i64()
                            .map(|h| format!("Off after {h} h")),
                    ])
                };
                MenuView {
                    crumb: "CAMERA › MORE",
                    cols: [
                        value(
                            "CLIP",
                            self.clip_min().map(|m| format!("{m} min")),
                            if self.recorderd_settings() {
                                Act::CycleSetting("clip_length_s", &["60", "120", "180"])
                            } else {
                                Act::CycleSetting("VideoClipTime", &["1MIN", "2MIN", "3MIN"])
                            },
                        ),
                        col(
                            "VIDEO",
                            &["On the video".into(), "Logo, speed".into()],
                            Act::Open(Menu::OnVideo),
                        ),
                        col("PARKING", &parking, Act::Open(Menu::Parking)),
                        back("BACK", Act::Back),
                    ],
                }
            }
            Menu::OnVideo => {
                // No TIME column: cardv has no switch for the date and time on the video (recorderd
                // has one, `burnin_datetime`, set from the app).
                let logo = match self.logo_on() {
                    Some(on) => Some((
                        Column {
                            word: "LOGO".into(),
                            body: Body::Lines(vec!["DTT OS mark".into(), "in the corner".into()]),
                            tone: Tone::Active,
                            chosen: on.then(|| "ON".to_string()),
                            status: (!on).then(|| "OFF".to_string()),
                        },
                        Act::Watermark,
                    )),
                    None => col("LOGO", &["Not available".into()], Act::None),
                };
                let speed = match self.stamp() {
                    Some(i) => Some((
                        Column {
                            word: "SPEED".into(),
                            body: Body::Options(
                                STAMPS.iter().map(|(l, _)| l.to_string()).collect(),
                                i,
                            ),
                            tone: Tone::Active,
                            chosen: (i > 0).then(|| "ON".to_string()),
                            status: (i == 0).then(|| "OFF".to_string()),
                        },
                        Act::CycleStamp,
                    )),
                    None => col("SPEED", &["Not available".into()], Act::None),
                };
                // recorderd only: the performance card (`burnin_performance`), at once.
                let timing = self.cam_settings["burnin_performance"]
                    .as_bool()
                    .filter(|_| self.recorderd_settings())
                    .map(|on| {
                        (
                            Column {
                                word: "TIMING".into(),
                                body: Body::Lines(vec![
                                    "Performance runs".into(),
                                    "and laps".into(),
                                ]),
                                tone: Tone::Active,
                                chosen: on.then(|| "ON".to_string()),
                                status: (!on).then(|| "OFF".to_string()),
                            },
                            Act::ToggleCam("burnin_performance"),
                        )
                    });
                MenuView {
                    crumb: "CAMERA › MORE › ON THE VIDEO",
                    cols: [logo, speed, timing, back("BACK", Act::Back)],
                }
            }
            Menu::Parking if p.is_null() => MenuView {
                crumb: "MORE › PARKING",
                cols: [
                    Some((
                        Column {
                            word: "PARKING".into(),
                            body: Body::Lines(vec![
                                "The power service".into(),
                                "did not answer.".into(),
                            ]),
                            tone: Tone::Off,
                            chosen: None,
                            status: None,
                        },
                        Act::None,
                    )),
                    None,
                    None,
                    back("BACK", Act::Back),
                ],
            },
            Menu::Parking => MenuView {
                crumb: "MORE › PARKING",
                cols: [
                    value(
                        "GUARD",
                        p["parking.enabled"].as_bool().map(on_off),
                        Act::PowerdBool("parking.enabled"),
                    ),
                    value(
                        "START",
                        p["parking.delay_s"].as_i64().map(dur),
                        Act::PowerdCycle("parking.delay_s", &[60, 300, 600, 1800]),
                    ),
                    col(
                        "MORE",
                        &lines(&[
                            p["parking.max_h"]
                                .as_i64()
                                .map(|h| format!("Off after {h} h")),
                            p["power.acc_wired"]
                                .as_str()
                                .map(|w| format!("Ignition wire {w}")),
                        ]),
                        Act::Open(Menu::ParkingMore),
                    ),
                    back("BACK", Act::Back),
                ],
            },
            Menu::ParkingMore => MenuView {
                crumb: "PARKING › MORE",
                cols: [
                    value(
                        "LIMIT",
                        p["parking.max_h"].as_i64().map(|h| format!("{h} h")),
                        Act::PowerdCycle("parking.max_h", &[6, 12, 24, 48]),
                    ),
                    value(
                        "WIRE",
                        p["power.acc_wired"].as_str().map(str::to_string),
                        Act::AccWired,
                    ),
                    None,
                    back("BACK", Act::Back),
                ],
            },
            Menu::Phone => {
                let w = st.wifi.as_ref();
                MenuView {
                    crumb: "MENU › PHONE",
                    cols: [
                        col(
                            "PAIR",
                            &["Pair a phone".into(), "with a code".into()],
                            Act::PairOpen,
                        ),
                        col(
                            "WI-FI",
                            &lines(&[
                                self.hotspot_ssid(),
                                w.and_then(|w| w.hotspot.state.as_deref()).map(|s| {
                                    format!("Hotspot {}", if s == "up" { "on" } else { "off" })
                                }),
                            ]),
                            Act::Wifi,
                        ),
                        col(
                            "MORE",
                            &[
                                "Paired phones".into(),
                                "Sign in a browser".into(),
                                "Hold to forget".into(),
                            ],
                            Act::Open(Menu::PhoneMore),
                        ),
                        back("BACK", Act::Back),
                    ],
                }
            }
            Menu::PhoneMore => {
                let k = match self.settings.forget_all_key {
                    Key::K1 => "1",
                    Key::K2 => "2",
                    Key::K3 => "3",
                    Key::K4 => "4",
                    Key::Power => "power",
                };
                MenuView {
                    crumb: "PHONE › MORE",
                    cols: [
                        col("PHONES", &["Paired phones".into()], Act::Phones),
                        col("WEB", &["Sign in a browser".into()], Act::LoginOpen),
                        col(
                            "HOLD",
                            &[
                                format!("Key {k} held 10 s"),
                                "forgets all phones".into(),
                                if self.settings.forget_all_hold {
                                    "Now on".into()
                                } else {
                                    "Now off".into()
                                },
                            ],
                            Act::ToggleS10,
                        ),
                        back("BACK", Act::Back),
                    ],
                }
            }
            Menu::Device => {
                let sd = st.sd.as_ref();
                let card = match (sd.map(|s| s.state.as_str()), self.card_pct()) {
                    (Some("ok"), Some(p)) => vec![
                        format!("{p}% full"),
                        format!("{:.1} GB free", sd.map_or(0, |s| s.free_bytes) as f64 / 1e9),
                    ],
                    (Some("missing"), _) => vec!["No card".into()],
                    (Some(s), _) => vec![human(s)],
                    (None, _) => Vec::new(),
                };
                MenuView {
                    crumb: "MENU › DEVICE",
                    cols: [
                        col("CARD", &card, Act::Info(Info::Card)),
                        col(
                            "SCREEN",
                            &[
                                format!("Driving: {}", self.settings.driving_view.label()),
                                match self.settings.screen_off_s {
                                    0 => "Always on".into(),
                                    s => format!("Off after {}", dur(s as i64)),
                                },
                            ],
                            Act::Open(Menu::Display),
                        ),
                        col(
                            "MORE",
                            &[
                                "Power and heat".into(),
                                "Timing".into(),
                                "Aim, about".into(),
                            ],
                            Act::Open(Menu::DeviceMore),
                        ),
                        back("BACK", Act::Back),
                    ],
                }
            }
            Menu::Display => MenuView {
                crumb: "DEVICE › SCREEN",
                cols: [
                    value(
                        "VIEW",
                        Some(self.settings.driving_view.label().into()),
                        Act::CycleView,
                    ),
                    value(
                        "SLEEP",
                        Some(match self.settings.screen_off_s {
                            0 => "never".into(),
                            s => dur(s as i64),
                        }),
                        Act::CycleScreenOff,
                    ),
                    value(
                        "UNIT",
                        Some(
                            match self.settings.speed_unit {
                                SpeedUnit::Kmh => "km/h",
                                SpeedUnit::Mph => "mph",
                            }
                            .into(),
                        ),
                        Act::ToggleUnit,
                    ),
                    back("BACK", Act::Back),
                ],
            },
            Menu::DeviceMore => MenuView {
                crumb: "DEVICE › MORE",
                cols: [
                    col(
                        "POWER",
                        &lines(&[
                            Some("Power and heat".into()),
                            self.heat_c().map(|c| format!("Heat {c}°")),
                        ]),
                        Act::Info(Info::Power),
                    ),
                    col(
                        "TIMING",
                        &["Performance".into(), "0–100, laps".into()],
                        Act::Performance,
                    ),
                    col(
                        "MORE",
                        &["Aim".into(), "About".into()],
                        Act::Open(Menu::DeviceTools),
                    ),
                    back("BACK", Act::Back),
                ],
            },
            Menu::DeviceTools => MenuView {
                crumb: "DEVICE › MORE › MORE",
                cols: [
                    col(
                        "AIM",
                        &["Guide lines over".into(), "the live picture".into()],
                        Act::Aim,
                    ),
                    col(
                        "ABOUT",
                        &["DTT OS".into(), env!("CARGO_PKG_VERSION").into()],
                        Act::Info(Info::About),
                    ),
                    col("MAP", &["Map".into(), "Compass".into()], Act::Nav),
                    back("BACK", Act::Back),
                ],
            },
        }
    }

    // -------------------------------------------------------------- pages

    fn countdown(&self, s: Option<u32>) -> Right {
        match s {
            Some(s) => Right::Big(format!("CLOSES IN {}:{:02}", s / 60, s % 60), dots::WORDS),
            None => Right::None,
        }
    }

    fn page_view(&self, s: &Screen) -> Page {
        let ok_key: Keys = [None, None, None, key("OK", None)];
        let back_key: Keys = [None, None, None, key_tone("BACK", None, Tone::Quiet)];
        match s {
            Screen::Pairing { show_code } => {
                let p = &self.df.pairing;
                let open = self.df.pairing_active();
                let ssid = self
                    .hotspot_ssid()
                    .or_else(|| p.ssid_suffix.as_ref().map(|s| format!("DTT-A800S-{s}")));
                let code = p
                    .code
                    .clone()
                    .filter(|_| open)
                    .or_else(|| self.pair_code.clone())
                    .map(|c| spaced(&dots::sanitize(Font::Code200, &c, 8)));
                let qr = p.qr.clone().filter(|_| open);
                let mut body = Vec::new();
                if let Some(s) = &ssid {
                    body.push(format!("Wi-Fi {}", dots::sanitize(Font::Line26, s, 32)));
                }
                if *show_code && let Some(pw) = &self.passphrase {
                    body.push(format!(
                        "Password  {}",
                        dots::sanitize(Font::Line26, pw, 64)
                    ));
                }
                if let Some(n) = p.attempts_left.filter(|_| open) {
                    body.push(format!("{n} tries left"));
                }
                let (lead, line, k1) = match (&qr, show_code) {
                    (Some(q), false) => (
                        Lead::Qr {
                            payload: q.clone(),
                            headline: "SCAN IN THE APP".into(),
                        },
                        code.as_ref().map(|c| format!("Or type the code {c}")),
                        key("CODE", Some("type instead")),
                    ),
                    _ => (
                        code.clone().map_or(Lead::None, Lead::Code),
                        Some(if code.is_some() {
                            "Type this code in the DTT app.".to_string()
                        } else {
                            "Opening…".to_string()
                        }),
                        qr.as_ref().and_then(|_| key("QR", Some("scan instead"))),
                    ),
                };
                Page {
                    band: self
                        .ruled("PHONE › PAIR A PHONE")
                        .right(self.countdown(p.code_expires_in_s.filter(|_| open))),
                    lead,
                    line,
                    body,
                    keys: [k1, None, None, key_tone("CANCEL", None, Tone::Quiet)],
                }
            }
            Screen::Login => {
                let l = &self.df.web_login;
                let code = l
                    .code
                    .as_ref()
                    .map(|c| spaced(&dots::sanitize(Font::Code200, c, 8)));
                Page {
                    band: self
                        .ruled("PHONE › SIGN IN A BROWSER")
                        .right(self.countdown(l.code_expires_in_s)),
                    line: Some(if code.is_some() {
                        "Type this code in the browser.".into()
                    } else {
                        "Opening…".into()
                    }),
                    lead: code.map_or(Lead::None, Lead::Code),
                    body: self
                        .hotspot_ssid()
                        .map(|s| vec![format!("Wi-Fi {}", dots::sanitize(Font::Line26, &s, 32))])
                        .unwrap_or_default(),
                    keys: [None, None, None, key_tone("CLOSE", None, Tone::Quiet)],
                }
            }
            Screen::Wifi { show_password } => {
                let w = self.status.wifi.as_ref();
                let mut body = Vec::new();
                if let Some(w) = w {
                    match w.mode.as_deref() {
                        Some("home") => body.push(match (&w.home.ssid, w.home.connected) {
                            (Some(s), Some(true)) => format!(
                                "On home Wi-Fi {}, connected",
                                dots::sanitize(Font::Line26, s, 32)
                            ),
                            (Some(s), _) => format!(
                                "On home Wi-Fi {}, not connected",
                                dots::sanitize(Font::Line26, s, 32)
                            ),
                            _ => "On home Wi-Fi".into(),
                        }),
                        _ => {
                            if let Some(s) = w.hotspot.state.as_deref() {
                                body.push(format!(
                                    "Hotspot {}",
                                    if s == "up" { "on" } else { "off" }
                                ));
                            }
                        }
                    }
                }
                body.push(match (&self.passphrase, show_password) {
                    (Some(p), true) => {
                        format!("Password  {}", dots::sanitize(Font::Line26, p, 64))
                    }
                    (None, true) => "Password not known".into(),
                    _ => "Password hidden".into(),
                });
                if let Some(n) = w.and_then(|w| w.clients) {
                    body.push(format!("{n} on the hotspot"));
                }
                if let Some(ip) = w.and_then(|w| w.home.ip.clone()) {
                    body.push(format!("Address {}", dots::sanitize(Font::Line26, &ip, 40)));
                }
                Page {
                    band: self.ruled("PHONE › WI-FI"),
                    lead: Lead::None,
                    line: Some(
                        self.hotspot_ssid()
                            .map(|s| dots::sanitize(Font::Lead40, &s, 32))
                            .unwrap_or_else(|| "Hotspot name not known".into()),
                    ),
                    body,
                    keys: [
                        key(
                            if *show_password { "HIDE" } else { "SHOW" },
                            Some("the password"),
                        ),
                        key("WEB", Some("sign in a browser")),
                        None,
                        key_tone("BACK", None, Tone::Quiet),
                    ],
                }
            }
            Screen::Phones { items, sel } => {
                let band = self.ruled("PHONE › PAIRED PHONES");
                match items.get(*sel) {
                    None => Page {
                        band,
                        lead: Lead::None,
                        line: Some("No paired phones.".into()),
                        body: vec!["Pair one under Phone › Pair.".into()],
                        // Also the way to a new Wi-Fi password when it did not change.
                        keys: [
                            None,
                            None,
                            key("ALL", Some("forget all")),
                            key_tone("BACK", None, Tone::Quiet),
                        ],
                    },
                    Some(c) => Page {
                        band: band.right(Right::Big(
                            format!("{} OF {}", sel + 1, items.len()),
                            dots::QUIET,
                        )),
                        lead: Lead::None,
                        line: Some(name(&c.name)),
                        body: vec![
                            human(&dots::sanitize(Font::Line26, &c.kind, 16)),
                            "Remove signs it out of the camera.".into(),
                        ],
                        keys: [
                            (items.len() > 1).then(|| key("NEXT", None)).flatten(),
                            key("REMOVE", None),
                            key("ALL", Some("forget all")),
                            key_tone("BACK", None, Tone::Quiet),
                        ],
                    },
                }
            }
            Screen::Confirm(c) => {
                let (word, line, body, action) = match c {
                    Confirm::Revoke(cl) => (
                        "REMOVE?",
                        format!("“{}”", name(&cl.name)),
                        "It will no longer be able to use the camera.",
                        "REMOVE",
                    ),
                    Confirm::ForgetAll => (
                        "FORGET ALL?",
                        "Every phone and browser signs out.".to_string(),
                        self.wifi_change(),
                        "FORGET",
                    ),
                };
                Page {
                    band: self.ruled("PHONE › PAIRED PHONES"),
                    lead: Lead::Word(word.into()),
                    line: Some(line),
                    body: vec![body.into()],
                    keys: [
                        key_tone("CANCEL", None, Tone::Quiet),
                        None,
                        None,
                        key(action, None),
                    ],
                }
            }
            Screen::Message { msg, .. } => Page {
                band: self.band(BandGround::Ruled),
                lead: Lead::Word(msg.word.clone()),
                line: Some(msg.line.clone()),
                body: msg.body.clone(),
                keys: ok_key,
            },
            Screen::Wait => Page {
                band: self.ruled("FORGET ALL PHONES"),
                lead: Lead::Word("PLEASE WAIT".into()),
                line: Some("Forgetting all phones.".into()),
                body: vec!["This can take a few seconds.".into()],
                keys: [None, None, None, None],
            },
            Screen::Info(i) => self.info_page(*i, back_key),
            Screen::Home
            | Screen::Menu(_)
            | Screen::Aim { .. }
            | Screen::Rear
            | Screen::Nav(_)
            | Screen::Performance(_) => Page {
                band: self.band(BandGround::Ruled),
                lead: Lead::None,
                line: None,
                body: Vec::new(),
                keys: back_key,
            },
        }
    }

    fn info_page(&self, i: Info, keys: Keys) -> Page {
        let st = &self.status;
        let gb = |b: u64| format!("{:.1} GB", b as f64 / 1e9);
        let (crumb, line, body) = match i {
            Info::Card => {
                let sd = st.sd.as_ref();
                let line = match sd.map(|s| s.state.as_str()) {
                    Some("ok") => "The card is fine.",
                    Some("missing") => "No card.",
                    Some("error") => "Card error.",
                    Some("full") => "The card is full.",
                    Some("needs_format") => "The card needs formatting.",
                    Some("slow") => "The card is slow.",
                    Some("formatting") => "Formatting the card.",
                    _ => "The card's state is not known.",
                };
                let mut body = Vec::new();
                if let (Some(s), Some(p)) = (sd, self.card_pct()) {
                    body.push(format!(
                        "{p}% full · {} free of {}",
                        gb(s.free_bytes),
                        gb(s.total_bytes)
                    ));
                }
                if let Some(ms) = sd.and_then(|s| s.write_latency_ms) {
                    body.push(format!("Writes take {ms:.0} ms"));
                }
                body.push("Format the card in the app.".into());
                ("DEVICE › CARD", line.to_string(), body)
            }
            Info::Power => {
                let p = st.power.as_ref();
                let t = st.thermal.as_ref();
                let line = match p.map(|p| p.source.as_str()) {
                    Some("acc") => "Power from the ignition.".to_string(),
                    Some("usb") => "Power from USB.".to_string(),
                    Some("battery") => "On its own battery.".to_string(),
                    Some(s) if !s.is_empty() => format!("Power: {}", human(s)),
                    _ => "The power source is not known.".to_string(),
                };
                let mut body = Vec::new();
                if let Some(p) = p.filter(|p| p.battery.mv > 0) {
                    body.push(format!(
                        "Battery {}{:.2} V{}",
                        p.battery
                            .pct
                            .map(|v| format!("{v} %, "))
                            .unwrap_or_default(),
                        p.battery.mv as f64 / 1000.0,
                        if p.battery.charging { ", charging" } else { "" }
                    ));
                }
                match p.and_then(|p| p.parking) {
                    Some(true) => body.push("Parked".into()),
                    Some(false) => body.push("Not parked".into()),
                    None => {}
                }
                if let Some(t) = t {
                    let mut s = format!("Heat {}", human(&t.step_name).to_lowercase());
                    if let Some(c) = t.battery_c {
                        s += &format!(" · {c:.0}° camera");
                    }
                    if let Some(c) = t.soc_c {
                        s += &format!(" · {c:.0}° chip");
                    }
                    body.push(s);
                }
                ("DEVICE › POWER", line, body)
            }
            Info::About => (
                "DEVICE › ABOUT",
                format!("DTT OS shell {}", env!("CARGO_PKG_VERSION")),
                lines(&[
                    self.hotspot_ssid()
                        .map(|s| format!("Network {}", dots::sanitize(Font::Line26, &s, 32))),
                    Some("Type: Google Sans Flex, OFL-1.1. Boot screen: Roboto.".into()),
                    Some("Icons: Material Symbols, Apache-2.0.".into()),
                    Some("Software: Apache-2.0.".into()),
                ]),
            ),
        };
        Page {
            band: self.ruled(crumb),
            lead: Lead::None,
            line: Some(line),
            body,
            keys,
        }
    }

    fn aim_view(&self, rear: bool) -> Vec<Widget> {
        let showing = |r: bool| (r == rear).then_some("showing");
        dots::aim(&dots::Aim {
            clock: self.clock_hm(),
            cams: self.cams(),
            // Nothing measures the tilt yet.
            tilt: None,
            keys: [
                key("FRONT", showing(false)),
                (self.rear_offered() && self.video_ok)
                    .then(|| key("REAR", showing(true)))
                    .flatten(),
                None,
                key_tone("DONE", None, Tone::Back),
            ],
        })
    }

    /// The widgets and background of what is on top, and whether it needs whole redraws (the
    /// boot screen's tiny-skia shapes).
    pub(super) fn build(&self) -> (Vec<Widget>, Rgba, bool) {
        let (w, bg) = self.build_screen();
        (w, bg, self.overlay() == Some(Overlay::Boot))
    }

    fn build_screen(&self) -> (Vec<Widget>, Rgba) {
        match self.overlay() {
            Some(Overlay::Shutdown) => return (self.shutdown_view(), dots::GROUND),
            Some(Overlay::Boot) => {
                let (steps, progress, caption, _) = self.boot_view();
                return (screens::boot(&steps, progress, caption), screens::BOOT_BG);
            }
            Some(Overlay::Approval) => return (self.approval_view(), dots::GROUND),
            Some(Overlay::Paused) => return (self.paused_view(), dots::GROUND),
            Some(Overlay::NotRecording(r)) => return (self.not_recording_view(r), dots::GROUND),
            Some(Overlay::Hold(s)) => return (self.hold_view(s), dots::GROUND),
            None => {}
        }
        let (mut w, bg) = self.build_page();
        if let Some(s) = self.banner() {
            self.banner_view(&mut w, s);
        }
        (w, bg)
    }

    /// The screen itself, under any event banner.
    fn build_page(&self) -> (Vec<Widget>, Rgba) {
        match self.screen() {
            Screen::Home => self.home(),
            Screen::Menu(m) => {
                let v = self.menu(*m);
                let cols = v.cols.map(|c| c.map(|c| c.0));
                let mut band = self.ruled(v.crumb);
                // cardv reads the logo and the stamps only when it starts (R4: nothing restarts
                // it within a boot), so a change made since this start waits for the next.
                if *m == Menu::OnVideo && self.video_changed {
                    band.right = Right::Small("AT NEXT START".into(), dots::HAZARD);
                }
                let mut out = Vec::new();
                dots::columns(&mut out, &band, &cols);
                (out, dots::GROUND)
            }
            Screen::Performance(v) => (
                crate::perf::widgets(
                    v,
                    &self.perf,
                    self.settings.speed_unit,
                    self.clock.as_deref(),
                    self.perf_note.map(|n| n.0),
                ),
                crate::perf::style::BG,
            ),
            Screen::Nav(v) => crate::navui::widgets(
                *v,
                &self.nav,
                &self.map,
                &crate::navui::Ctx {
                    clock: &self.clock_hm(),
                    cams: self.cams(),
                    speed: self.speed_text(),
                    night: self.night(),
                    keys: !self.moving
                        || self.settings.driving_keys == crate::model::DrivingKeys::Shown,
                    miles: self.settings.speed_unit == SpeedUnit::Mph,
                },
            ),
            Screen::Aim { rear } => (self.aim_view(*rear), Rgba::CLEAR),
            Screen::Rear => (
                dots::rear_view(&dots::RearView {
                    clock: self.clock_hm(),
                    cams: self.cams(),
                    keys: [key("FRONT", Some("any key")), None, None, None],
                }),
                Rgba::CLEAR,
            ),
            s => (dots::page(&self.page_view(s)), dots::GROUND),
        }
    }
}

/// `45 s ago`, `3 min ago`.
fn ago_text(s: u64) -> String {
    if s < 60 {
        format!("{s} s ago")
    } else {
        format!("{} min ago", s / 60)
    }
}

/// `40 s`, `12 min`, `2 h 05 min`.
fn dur_text(s: u64) -> String {
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h {:02} min", s / 3600, s / 60 % 60),
    }
}

/// Top of the speed-camera badge on the Stopped screens: 12 pixels above the trip area, which
/// starts at y 340 (the tape band in Live view, the note line otherwise).
const STOPPED_BADGE_Y: i32 = 340 - 12 - dots::BADGE_H;
/// Top of the badge on the Stopped trip board: 16 pixels under the band (which ends at 72), so
/// it ends at 184, above the tape's SAVED label (about 196).
const STOPPED_TRIP_BADGE_Y: i32 = 72 + 16;

/// The speed-camera badge centred near the bottom (Clock and Speed views), 12 pixels up:
/// below the Speed view's digits, which reach down to about 395.
fn centred_badge(out: &mut Vec<Widget>, distance_m: u32) {
    let w = dots::speedcam_badge_w(distance_m);
    let y = crate::gfx::H - 12 - dots::BADGE_H;
    dots::speedcam_badge(out, (crate::gfx::W - w) / 2, y, distance_m);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_labels() {
        assert_eq!(ago_text(45), "45 s ago");
        assert_eq!(ago_text(185), "3 min ago");
        assert_eq!(dur_text(40), "40 s");
        assert_eq!(dur_text(12 * 60 + 5), "12 min");
        assert_eq!(dur_text(2 * 3600 + 5 * 60), "2 h 05 min");
        assert_eq!(date(1_797_465_600), "17 DEC"); // 2026-12-17
        assert_eq!(date(1_709_164_800), "29 FEB"); // 2024-02-29
        assert_eq!(res_label("3840x2160P30").as_deref(), Some("2160p"));
        assert_eq!(short_res("3840x2160"), "2160p");
        assert_eq!(short_res("1920x1080"), "1080p");
        assert_eq!(short_res("2160p"), "2160p");
        assert_eq!(res_label("2848x1600P30").as_deref(), Some("1600p"));
        assert_eq!(spaced("482913"), "482 913");
        assert_eq!(trip_dur(41 * 60 + 5), "41 min");
        assert_eq!(trip_dur(72 * 60), "1 h 12 min");
    }
}
