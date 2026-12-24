//! From the controller's state to Two dots screens: which board, and with what real values.
//! Values with no source are left out, never made up (README "Two dots", "Hidden for now").

use crate::assets::Font;
use crate::badges::Badge;
use crate::dots::{
    self, Band, BandGround, Body, Cam, Cams, Column, Keys, Lead, Page, Right, Tone, key, key_tone,
};
use crate::gfx::Rgba;
use crate::i18n::{self, Lang, dec, tr, trf, trn, tx};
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
    /// In the user's language.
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
        s if s < 60 => trf("{0} s", &[&s]),
        s if s % 3600 == 0 => trf("{0} h", &[&(s / 3600)]),
        s => trf("{0} min", &[&(s / 60)]),
    }
}

/// Trip durations: `41 min`, `1 h 12 min`.
fn trip_dur(s: i64) -> String {
    let m = s.max(0) / 60;
    if m < 60 {
        trf("{0} min", &[&m])
    } else {
        trf("{0} h {1} min", &[&(m / 60), &(m % 60)])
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
    format!("{d} {}", i18n::month(m as usize))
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
        // Turkish has a dotted capital I.
        Some('i') if i18n::lang() == Lang::Tr => "İ".to_string() + c.as_str(),
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// A state from another service in the user's words; one this version does not know as it is.
fn state(s: &str) -> String {
    match s {
        "absent" => tr("not connected").into(),
        "no_signal" => tr("no signal").into(),
        "error" => tr("error").into(),
        "unknown" => tr("not known").into(),
        "full" => tr("full").into(),
        "needs_format" => tr("needs formatting").into(),
        "slow" => tr("slow").into(),
        "formatting" => tr("formatting").into(),
        "normal" => tr("normal").into(),
        "warm" => tr("warm").into(),
        "hot" => tr("hot").into(),
        "critical" => tr("very hot").into(),
        "phone" => tr("phone").into(),
        "browser" => tr("browser").into(),
        s => human(s).to_lowercase(),
    }
}

fn on_off(b: bool) -> &'static str {
    if b { tr("on") } else { tr("off") }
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
                .map_or_else(|| tr("on@rear").into(), short_res),
            Some(c) if !c.state.is_empty() => state(&c.state),
            _ => tr("not known").into(),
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
            (Some(n), true) => trn(n, "{0} sat · fix", "{0} sats · fix", &[]),
            (Some(n), false) => trn(n, "{0} sat · no fix yet", "{0} sats · no fix yet", &[]),
            (None, true) => tr("fix").into(),
            (None, false) => tr("no fix yet").into(),
        })
    }

    fn speed_text(&self) -> Option<(String, String)> {
        let (unit, factor) = match self.settings.speed_unit {
            SpeedUnit::Kmh => (tr("KM/H"), 3.6),
            SpeedUnit::Mph => (tr("MPH"), 2.236_936),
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
            .then(|| (tr("RECORDING · NO LIVE PICTURE").to_owned(), dots::WORDS))
    }

    fn cams_note(&self) -> Option<(String, Rgba)> {
        let [f, r] = self.cams();
        let mut notes = Vec::new();
        if f == Cam::Off && r == Cam::Off {
            notes.push(tr("NOT RECORDING"));
        } else {
            if f == Cam::Off {
                notes.push(tr("FRONT CAMERA NOT RECORDING"));
            }
            if r == Cam::Off {
                notes.push(tr("REAR CAMERA NOT RECORDING"));
            }
            match (f == Cam::Lowered, r == Cam::Lowered) {
                (true, true) => notes.push(tr("LOWERED FOR HEAT")),
                (true, false) => notes.push(tr("FRONT LOWERED FOR HEAT")),
                (false, true) => notes.push(tr("REAR LOWERED FOR HEAT")),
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
            Saved::Impact => trf("IMPACT {0}", &[&hm(self.local_s(*t))]),
            _ => trf("SAVED {0}", &[&hm(self.local_s(*t))]),
        });
        dots::Trip {
            line: Some(format!(
                "{} · {}",
                trip_dur(self.now.unix_s - start),
                trn(saved.len() as u32, "{0} saved", "{0} saved", &[])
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
                let mic = self.mic().map(on_off);
                let v = dots::Stopped {
                    clock: self.clock_hm(),
                    cams: self.cams(),
                    card: self.card_pct().map(|p| format!("{p}%")),
                    heat: self.heat_c().map(|c| format!("{c}°")),
                    trip: self.trip(),
                    live,
                    rear: self.video == Some(VideoLayout::FrontRearHigh) && self.inset_shown(),
                    keys: [
                        key(tr("PHOTO"), self.photo_key_note()),
                        key(tr("SAVE"), Some(tr("this moment"))),
                        key(tr("MIC"), mic),
                        key(tr("MENU"), self.navigation.then(|| tr("hold: map"))),
                    ],
                    note: self.no_live_note(),
                };
                let bg = if live { Rgba::CLEAR } else { dots::GROUND };
                let mut out = dots::stopped(&v);
                // Stopped near a camera (a red light before it, a jam): the badge stays. Live
                // view: bottom left above the tape band, clear of the rear picture (x 586 on).
                // Trip board: top right, beside THIS TRIP and above the tape's labels.
                if let Some(b) = self.badge() {
                    if live {
                        b.draw(&mut out, dots::MARGIN, STOPPED_BADGE_Y);
                    } else {
                        let x = crate::gfx::W - dots::MARGIN - b.w();
                        b.draw(&mut out, x, STOPPED_TRIP_BADGE_Y);
                    }
                }
                (out, bg)
            }
            Mode::Parked => {
                let p = &self.powerd_settings;
                let guard = p["parking.enabled"].as_bool();
                let guard_line = guard.map(|g| {
                    let guard = trf("Parking guard: {0}", &[&on_off(g)]);
                    match p["parking.max_h"].as_i64().filter(|_| g) {
                        Some(h) => format!("{guard} · {}", trf("off after {0} h", &[&h])),
                        None => guard,
                    }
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
                        guard.and_then(|g| key(tr("GUARD"), Some(on_off(g)))),
                        key(tr("MENU"), None),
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
            .map(tr)
            .or_else(|| (!s10_k1 && self.rear_refusal().is_none()).then(|| tr("hold: rear")))
    }

    fn start_view(&self) -> dots::StartCheck {
        let cams = self.cams();
        let rec = self.status.recording.as_ref().map(|r| r.state.as_str());
        let title = match rec {
            Some("recording") => tr("READY"),
            Some("starting") | None => tr("STARTING"),
            _ => tr("NOT RECORDING"),
        };
        let say = |c: Cam| match c {
            Cam::Recording => tr("recording"),
            Cam::Lowered => tr("lowered for heat"),
            Cam::Off => tr("not recording"),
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
                ("ok", Some(p)) => trf(
                    "{0}% full · {1} GB free",
                    &[&p, &dec(sd.free_bytes as f64 / 1e9, 1)],
                ),
                ("missing", _) => tr("no card").into(),
                (s, _) => human(&state(s)),
            };
            rows.push(dots::CheckRow {
                label: tr("CARD").into(),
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
                    Some(d) => trf("Guard on · starts {0} after ignition off", &[&dur(d)]),
                    None => tr("Guard on").into(),
                }
            } else {
                tr("Guard off").into()
            };
            rows.push(dots::CheckRow {
                label: tr("PARKING").into(),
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
            footer: tr("While moving, any key saves the moment.").into(),
        }
    }

    /// The key row while moving (`driving_keys` shown): every key saves the moment there
    /// ([`Shell::home_gesture`]), so each says so.
    fn moving_keys(&self) -> Option<Keys> {
        self.moving_keys_shown()
            .then(|| std::array::from_fn(|_| key(tr("SAVE"), Some(tr("this moment")))))
    }

    fn moving_view(&self) -> (Vec<Widget>, Rgba) {
        let cam = self.badge();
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
                if let Some(b) = cam {
                    let y = if over_keys {
                        dots::BADGE_OVER_KEYS_Y
                    } else {
                        dots::KEYS_Y
                    };
                    b.draw(&mut out, dots::MARGIN, y);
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
                if let Some(b) = cam {
                    centred_badge(&mut out, b);
                }
                (out, dots::GROUND)
            }
            DrivingView::Speed => {
                let unit = match self.settings.speed_unit {
                    SpeedUnit::Kmh => tr("KM/H"),
                    SpeedUnit::Mph => tr("MPH"),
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
                if let Some(b) = cam {
                    centred_badge(&mut out, b);
                }
                (out, dots::GROUND)
            }
            DrivingView::Off => (dots::off(), dots::GROUND),
        }
    }

    /// The speed camera ahead (speedcamd's feed only has one within 1 km and while alerts are
    /// on), or its rest reminder.
    fn badge(&self) -> Option<Badge> {
        Badge::of(self.status.speedcam.as_ref()?, self.settings.speed_unit)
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
            Saved::Mark => tr("the current clip"),
            Saved::Impact => tr("an impact"),
            Saved::Event => tr("an event clip"),
        };
        dots::saved(
            out,
            &dots::Saved {
                line: format!("{} · {what}", hm(self.local_s(at))),
                body: tr("Locked on the card. Recording goes on.").into(),
            },
        );
    }

    /// HOT: what powerd lowered, from its actions. Its ladder never pauses a camera (D18).
    fn heat_view(&self, out: &mut Vec<Widget>) {
        let t = self.status.thermal.as_ref();
        let has = |a: &str| t.is_some_and(|t| t.actions.iter().any(|x| x == a));
        let line = if has("fps_reduced") {
            tr("Frame rate lowered. Recording goes on.")
        } else if has("live_off") {
            tr("Live view off. Recording goes on.")
        } else if has("screen_dim") {
            tr("Screen dimmed. Recording goes on.")
        } else {
            tr("Nothing lowered yet. Recording goes on.")
        };
        let taken: Vec<&str> = [
            (tr("screen dimmed"), "screen_dim"),
            (tr("live view off"), "live_off"),
            (tr("frame rate lowered"), "fps_reduced"),
        ]
        .iter()
        .filter(|(_, a)| has(a))
        .map(|(label, _)| *label)
        .collect();
        let steps = if taken.is_empty() {
            tr("Steps: screen, live view, frame rate.").to_string()
        } else {
            trf("So far: {0}.", &[&taken.join(" · ")])
        };
        dots::heat(
            out,
            &dots::Heat {
                word: match self.heat_c() {
                    Some(c) => trf("HOT {0}°", &[&c]),
                    None => tr("HOT").into(),
                },
                line: line.into(),
                steps,
            },
        );
    }

    fn not_recording_view(&self, reason: &'static str) -> Vec<Widget> {
        dots::hazard(&dots::Hazard {
            clock: self.clock_hm(),
            cams: self.cams(),
            word: tr("NOT RECORDING").into(),
            hot: false,
            reason: tr(reason).into(),
            body: vec![
                tr("Nothing is being saved.").into(),
                tr("Stop when safe, then press any key.").into(),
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
            (None, Some(a)) => trf("Recorder stopped for a test {0}", &[&ago_text(a)]),
            (r, None) => r.unwrap_or_else(|| tr("Recorder stopped for a test").into()),
        };
        let up = self
            .recorder
            .uptime_s
            .map(|u| trf("Camera up {0} · it is not stuck", &[&dur_text(u)]))
            .unwrap_or_else(|| tr("The camera is not stuck").into());
        dots::hazard(&dots::Hazard {
            clock: self.clock_hm(),
            cams: self.cams(),
            word: tr("TEST RUNNING").into(),
            hot: false,
            reason: tr("Recording paused").into(),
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
                    Some(c) => trf("TOO HOT {0}°", &[&c]),
                    None => tr("TOO HOT").into(),
                },
                true,
                tr("Switching off to protect itself."),
                &[
                    tr("The last clip is saved."),
                    tr("Let it cool down, then start it again."),
                ],
            ),
            "power_loss" => h(
                tr("POWER LOST"),
                false,
                tr("Saving the last clip"),
                &[tr("The camera switches off in a moment.")],
            ),
            "parking_timeout" => h(
                tr("PARKING OVER"),
                false,
                tr("Switching off"),
                &[
                    tr("The parking time is over."),
                    tr("This protects the car battery."),
                ],
            ),
            "low_battery" => h(
                tr("BATTERY LOW"),
                false,
                tr("Switching off"),
                &[tr("The last clip is saved.")],
            ),
            _ => h(tr("SWITCHING OFF"), false, tr("Saving the last clip"), &[]),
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
            band: self.ruled(tr("PHONE › PAIR A PHONE")),
            lead: Lead::Word(tr("ALLOW?").into()),
            line: Some(format!("“{}”", name(&a.client_name))),
            body: vec![
                trf("Check code {0}: it must match the phone.", &[&code]),
                tr("If nobody presses a key, the phone is not allowed.").into(),
            ],
            keys: [
                key_tone(tr("DENY"), None, Tone::Quiet),
                None,
                None,
                key(tr("ALLOW"), None),
            ],
        })
    }

    /// What *Forget all* does to the Wi-Fi password, before it is asked: without netd's status
    /// there is nobody to change it. The answer then says what happened.
    fn wifi_change(&self) -> &'static str {
        let running = |w: &crate::model::Wifi| w.hotspot.state.is_some();
        if self.status.wifi.as_ref().is_some_and(running) {
            tr("The Wi-Fi password changes, so phones pair again.")
        } else {
            tr("Wi-Fi is not running. Its password may not change.")
        }
    }

    fn hold_view(&self, s: u32) -> Vec<Widget> {
        dots::page(&Page {
            band: self.ruled(tr("FORGET ALL PHONES")),
            lead: Lead::Code(10u32.saturating_sub(s).to_string()),
            line: Some(tr("Keep holding to forget all phones.").into()),
            // One line fits under the number.
            body: vec![self.wifi_change().into()],
            keys: [None, None, None, None],
        })
    }

    // -------------------------------------------------------------- menus

    pub(super) fn menu(&self, m: Menu) -> MenuView {
        let st = &self.status;
        let p = &self.powerd_settings;
        match m {
            Menu::Root => {
                let wifi = st.wifi.as_ref().and_then(|w| match w.mode.as_deref() {
                    Some("home") => Some(tr("Home Wi-Fi").to_string()),
                    _ => match w.hotspot.state.as_deref() {
                        Some("up") => Some(tr("Wi-Fi on").into()),
                        Some(_) => Some(tr("Wi-Fi off").into()),
                        None => None,
                    },
                });
                MenuView {
                    crumb: tr("MENU"),
                    cols: [
                        col(
                            tr("CAMERA"),
                            &lines(&[
                                Some(match self.front_res() {
                                    Some(r) => trf("Front {0}", &[&r]),
                                    None => tr("Front").into(),
                                }),
                                Some(trf("Rear {0}", &[&self.rear_text()])),
                                self.clip_min().map(|m| trf("Clip {0} min", &[&m])),
                                self.mic().map(|m| trf("Mic {0}", &[&on_off(m)])),
                            ]),
                            Act::Open(Menu::Camera),
                        ),
                        col(
                            tr("PHONE"),
                            &lines(&[
                                Some(tr("Pair a phone").into()),
                                wifi,
                                st.wifi.as_ref().and_then(|w| w.clients).map(|n| {
                                    trn(n, "{0} on the hotspot", "{0} on the hotspot", &[])
                                }),
                            ]),
                            Act::Open(Menu::Phone),
                        ),
                        col(
                            tr("DEVICE"),
                            &lines(&[
                                self.card_pct().map(|p| trf("Card {0}%", &[&p])),
                                self.heat_c().map(|c| trf("Heat {0}°", &[&c])),
                                self.gps_line().map(|g| format!("GPS {g}")),
                            ]),
                            Act::Open(Menu::Device),
                        ),
                        back(tr("CLOSE"), Act::Close),
                    ],
                }
            }
            Menu::Camera => {
                let rear = match st.cameras.as_ref().map(|c| &c.rear) {
                    Some(c) if c.state == "ok" => Body::Value(
                        c.resolution
                            .as_deref()
                            .map_or_else(|| tr("on@rear").into(), short_res),
                    ),
                    _ => Body::Lines(vec![human(&self.rear_text())]),
                };
                MenuView {
                    crumb: tr("MENU › CAMERA"),
                    cols: [
                        value(tr("FRONT"), self.front_res(), Act::Open(Menu::Front)),
                        // One mode, nothing to choose, and never off (D18).
                        Some((
                            Column {
                                word: tr("REAR").into(),
                                body: rear,
                                tone: Tone::Active,
                                chosen: None,
                                status: None,
                            },
                            Act::None,
                        )),
                        col(
                            tr("MORE"),
                            &[
                                tr("Clip length").into(),
                                tr("Microphone").into(),
                                tr("Parking").into(),
                            ],
                            Act::Open(Menu::CameraMore),
                        ),
                        back(tr("BACK"), Act::Back),
                    ],
                }
            }
            // recorderd (Phase 2) serves `front_mode`; a change applies when recorderd next
            // starts its pipeline (recorderd/README.md "Live settings"). 1080p60 is hidden
            // while it records at 30 fps (CAMERA-ISSUES R11). Phase 1 shows the stock three.
            Menu::Front if self.cam_settings["front_mode"].is_string() => {
                let set = self.cam_settings["front_mode"].as_str().unwrap_or_default();
                let running = self.front_mode_running();
                let opt = |label: &str, v: &'static str, why: &'static str| {
                    let chosen = set == v;
                    let note = if running.as_deref() == Some(v) {
                        tr("IN USE")
                    } else {
                        tr("AT RESTART")
                    };
                    Some((
                        Column {
                            word: label.into(),
                            body: Body::Lines(vec![tr(why).into()]),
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
                    crumb: tr("CAMERA › FRONT CAMERA"),
                    cols: [
                        None,
                        opt("1440p", "1440p30", tx("Less detail")),
                        opt("2160p", "2160p30", "Most detail"),
                        back(tr("BACK"), Act::Back),
                    ],
                }
            }
            Menu::Front => {
                let cur = self.front_res();
                let opt = |label: &str, v: &'static str, why: &'static str| {
                    let chosen = cur.as_deref() == Some(label);
                    Some((
                        Column {
                            word: label.into(),
                            body: Body::Lines(vec![tr(why).into()]),
                            tone: Tone::Active,
                            chosen: chosen.then(|| tr("IN USE").to_string()),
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
                    crumb: tr("CAMERA › FRONT CAMERA"),
                    cols: [
                        opt("1080p", "1920x1080P30", tx("Longest loop")),
                        opt("1600p", "2848x1600P30", tx("In between")),
                        opt("2160p", "3840x2160P30", tx("Most detail")),
                        back(tr("BACK"), Act::Back),
                    ],
                }
            }
            Menu::CameraMore => {
                let parking = if p.is_null() {
                    vec![tr("Not available").to_string()]
                } else {
                    lines(&[
                        p["parking.enabled"]
                            .as_bool()
                            .map(|g| trf("Guard {0}", &[&on_off(g)])),
                        p["parking.delay_s"]
                            .as_i64()
                            .map(|d| trf("Starts after {0}", &[&dur(d)])),
                        p["parking.max_h"]
                            .as_i64()
                            .map(|h| trf("Off after {0}", &[&trf("{0} h", &[&h])])),
                    ])
                };
                MenuView {
                    crumb: tr("CAMERA › MORE"),
                    cols: [
                        value(
                            tr("CLIP"),
                            self.clip_min().map(|m| trf("{0} min", &[&m])),
                            if self.recorderd_settings() {
                                Act::CycleSetting("clip_length_s", &["60", "120", "180"])
                            } else {
                                Act::CycleSetting("VideoClipTime", &["1MIN", "2MIN", "3MIN"])
                            },
                        ),
                        col(
                            tr("VIDEO"),
                            &[tr("On the video").into(), tr("Logo, speed").into()],
                            Act::Open(Menu::OnVideo),
                        ),
                        col(tr("PARKING"), &parking, Act::Open(Menu::Parking)),
                        back(tr("BACK"), Act::Back),
                    ],
                }
            }
            Menu::OnVideo => {
                // No TIME column: cardv has no switch for the date and time on the video (recorderd
                // has one, `burnin_datetime`, set from the app).
                let logo = match self.logo_on() {
                    Some(on) => Some((
                        Column {
                            word: tr("LOGO").into(),
                            body: Body::Lines(vec![
                                tr("DTT OS mark").into(),
                                tr("in the corner").into(),
                            ]),
                            tone: Tone::Active,
                            chosen: on.then(|| tr("ON").to_string()),
                            status: (!on).then(|| tr("OFF").to_string()),
                        },
                        Act::Watermark,
                    )),
                    None => col(tr("LOGO"), &[tr("Not available").into()], Act::None),
                };
                let speed = match self.stamp() {
                    Some(i) => Some((
                        Column {
                            word: tr("SPEED").into(),
                            body: Body::Options(
                                STAMPS.iter().map(|(l, _)| tr(l).to_string()).collect(),
                                i,
                            ),
                            tone: Tone::Active,
                            chosen: (i > 0).then(|| tr("ON").to_string()),
                            status: (i == 0).then(|| tr("OFF").to_string()),
                        },
                        Act::CycleStamp,
                    )),
                    None => col(tr("SPEED"), &[tr("Not available").into()], Act::None),
                };
                // recorderd only: the performance card (`burnin_performance`), at once.
                let timing = self.cam_settings["burnin_performance"]
                    .as_bool()
                    .filter(|_| self.recorderd_settings())
                    .map(|on| {
                        (
                            Column {
                                word: tr("TIMING").into(),
                                body: Body::Lines(vec![
                                    tr("Performance runs").into(),
                                    tr("and laps").into(),
                                ]),
                                tone: Tone::Active,
                                chosen: on.then(|| tr("ON").to_string()),
                                status: (!on).then(|| tr("OFF").to_string()),
                            },
                            Act::ToggleCam("burnin_performance"),
                        )
                    });
                MenuView {
                    crumb: tr("CAMERA › MORE › ON THE VIDEO"),
                    cols: [logo, speed, timing, back(tr("BACK"), Act::Back)],
                }
            }
            Menu::Parking if p.is_null() => MenuView {
                crumb: tr("MORE › PARKING"),
                cols: [
                    Some((
                        Column {
                            word: tr("PARKING").into(),
                            body: Body::Lines(vec![
                                tr("The power service").into(),
                                tr("did not answer.").into(),
                            ]),
                            tone: Tone::Off,
                            chosen: None,
                            status: None,
                        },
                        Act::None,
                    )),
                    None,
                    None,
                    back(tr("BACK"), Act::Back),
                ],
            },
            Menu::Parking => MenuView {
                crumb: tr("MORE › PARKING"),
                cols: [
                    value(
                        tr("GUARD"),
                        p["parking.enabled"].as_bool().map(|b| on_off(b).into()),
                        Act::PowerdBool("parking.enabled"),
                    ),
                    value(
                        tr("START"),
                        p["parking.delay_s"].as_i64().map(dur),
                        Act::PowerdCycle("parking.delay_s", &[60, 300, 600, 1800]),
                    ),
                    col(
                        tr("MORE"),
                        &lines(&[
                            p["parking.max_h"]
                                .as_i64()
                                .map(|h| trf("Off after {0}", &[&trf("{0} h", &[&h])])),
                            p["power.acc_wired"]
                                .as_str()
                                .map(|w| trf("Ignition wire {0}", &[&wire(w)])),
                        ]),
                        Act::Open(Menu::ParkingMore),
                    ),
                    back(tr("BACK"), Act::Back),
                ],
            },
            Menu::ParkingMore => MenuView {
                crumb: tr("PARKING › MORE"),
                cols: [
                    value(
                        tr("LIMIT"),
                        p["parking.max_h"].as_i64().map(|h| trf("{0} h", &[&h])),
                        Act::PowerdCycle("parking.max_h", &[6, 12, 24, 48]),
                    ),
                    value(
                        tr("WIRE"),
                        p["power.acc_wired"].as_str().map(|w| wire(w).into()),
                        Act::AccWired,
                    ),
                    None,
                    back(tr("BACK"), Act::Back),
                ],
            },
            Menu::Phone => {
                let w = st.wifi.as_ref();
                MenuView {
                    crumb: tr("MENU › PHONE"),
                    cols: [
                        col(
                            tr("PAIR"),
                            &[tr("Pair a phone").into(), tr("with a code").into()],
                            Act::PairOpen,
                        ),
                        col(
                            tr("WI-FI"),
                            &lines(&[
                                self.hotspot_ssid(),
                                w.and_then(|w| w.hotspot.state.as_deref())
                                    .map(|s| trf("Hotspot {0}", &[&on_off(s == "up")])),
                            ]),
                            Act::Wifi,
                        ),
                        col(
                            tr("MORE"),
                            &[
                                tr("Paired phones").into(),
                                tr("Sign in a browser").into(),
                                tr("Hold to forget").into(),
                            ],
                            Act::Open(Menu::PhoneMore),
                        ),
                        back(tr("BACK"), Act::Back),
                    ],
                }
            }
            Menu::PhoneMore => {
                let k = match self.settings.forget_all_key {
                    Key::K1 => "1",
                    Key::K2 => "2",
                    Key::K3 => "3",
                    Key::K4 => "4",
                    Key::Power => tr("power"),
                };
                MenuView {
                    crumb: tr("PHONE › MORE"),
                    cols: [
                        col(tr("PHONES"), &[tr("Paired phones").into()], Act::Phones),
                        col(tr("WEB"), &[tr("Sign in a browser").into()], Act::LoginOpen),
                        col(
                            tr("HOLD"),
                            &[
                                trf("Key {0} held 10 s", &[&k]),
                                tr("forgets all phones").into(),
                                if self.settings.forget_all_hold {
                                    tr("Now on").into()
                                } else {
                                    tr("Now off").into()
                                },
                            ],
                            Act::ToggleS10,
                        ),
                        back(tr("BACK"), Act::Back),
                    ],
                }
            }
            Menu::Device => {
                let sd = st.sd.as_ref();
                let card = match (sd.map(|s| s.state.as_str()), self.card_pct()) {
                    (Some("ok"), Some(p)) => vec![
                        trf("{0}% full", &[&p]),
                        trf(
                            "{0} GB free",
                            &[&dec(sd.map_or(0, |s| s.free_bytes) as f64 / 1e9, 1)],
                        ),
                    ],
                    (Some("missing"), _) => vec![tr("No card").into()],
                    (Some(s), _) => vec![human(&state(s))],
                    (None, _) => Vec::new(),
                };
                MenuView {
                    crumb: tr("MENU › DEVICE"),
                    cols: [
                        col(tr("CARD"), &card, Act::Info(Info::Card)),
                        col(
                            tr("SCREEN"),
                            &[
                                trf("Driving: {0}", &[&tr(self.settings.driving_view.label())]),
                                match self.settings.screen_off_s {
                                    0 => tr("Always on").into(),
                                    s => trf("Off after {0}", &[&dur(s as i64)]),
                                },
                            ],
                            Act::Open(Menu::Display),
                        ),
                        col(
                            tr("MORE"),
                            &[
                                tr("Power and heat").into(),
                                tr("Timing").into(),
                                tr("Aim, language").into(),
                            ],
                            Act::Open(Menu::DeviceMore),
                        ),
                        back(tr("BACK"), Act::Back),
                    ],
                }
            }
            Menu::Display => MenuView {
                crumb: tr("DEVICE › SCREEN"),
                cols: [
                    value(
                        tr("VIEW"),
                        Some(tr(self.settings.driving_view.label()).into()),
                        Act::CycleView,
                    ),
                    value(
                        tr("SLEEP"),
                        Some(match self.settings.screen_off_s {
                            0 => tr("never").into(),
                            s => dur(s as i64),
                        }),
                        Act::CycleScreenOff,
                    ),
                    value(
                        tr("UNIT"),
                        Some(
                            match self.settings.speed_unit {
                                SpeedUnit::Kmh => tr("km/h"),
                                SpeedUnit::Mph => tr("mph"),
                            }
                            .into(),
                        ),
                        Act::ToggleUnit,
                    ),
                    back(tr("BACK"), Act::Back),
                ],
            },
            Menu::DeviceMore => MenuView {
                crumb: tr("DEVICE › MORE"),
                cols: [
                    col(
                        tr("POWER"),
                        &lines(&[
                            Some(tr("Power and heat").into()),
                            self.heat_c().map(|c| trf("Heat {0}°", &[&c])),
                        ]),
                        Act::Info(Info::Power),
                    ),
                    col(
                        tr("TIMING"),
                        &[tr("Performance").into(), tr("0–100, laps").into()],
                        Act::Performance,
                    ),
                    col(
                        tr("MORE"),
                        &[tr("Aim").into(), tr("About").into(), tr("Language").into()],
                        Act::Open(Menu::DeviceTools),
                    ),
                    back(tr("BACK"), Act::Back),
                ],
            },
            Menu::DeviceTools => MenuView {
                crumb: tr("DEVICE › MORE › MORE"),
                cols: [
                    col(
                        tr("AIM"),
                        &[tr("Guide lines over").into(), tr("the live picture").into()],
                        Act::Aim,
                    ),
                    col(
                        tr("ABOUT"),
                        &["DTT OS".into(), env!("CARGO_PKG_VERSION").into()],
                        Act::Info(Info::About),
                    ),
                    // English is always there; the other one is the pack the phone sent.
                    match i18n::offer() {
                        Some(o) => Some((
                            Column {
                                word: tr("LANGUAGE").into(),
                                body: Body::Options(
                                    vec![Lang::En.name().into(), i18n::name(o.lang).into()],
                                    usize::from(i18n::lang() != Lang::En),
                                ),
                                tone: Tone::Active,
                                chosen: None,
                                status: None,
                            },
                            Act::CycleLanguage,
                        )),
                        // Without a pack the screens are English, and so is this.
                        None => col(
                            tr("LANGUAGE"),
                            &[Lang::En.name().into(), "Others: in the app".into()],
                            Act::CycleLanguage,
                        ),
                    },
                    back(tr("BACK"), Act::Back),
                ],
            },
        }
    }

    // -------------------------------------------------------------- pages

    fn countdown(&self, s: Option<u32>) -> Right {
        match s {
            Some(s) => Right::Big(
                trf("CLOSES IN {0}", &[&format!("{}:{:02}", s / 60, s % 60)]),
                dots::WORDS,
            ),
            None => Right::None,
        }
    }

    fn page_view(&self, s: &Screen) -> Page {
        let ok_key: Keys = [None, None, None, key(tr("OK"), None)];
        let back_key: Keys = [None, None, None, key_tone(tr("BACK"), None, Tone::Quiet)];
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
                    body.push(trf(
                        "Password  {0}",
                        &[&dots::sanitize(Font::Line26, pw, 64)],
                    ));
                }
                if let Some(n) = p.attempts_left.filter(|_| open) {
                    body.push(trn(n, "{0} try left", "{0} tries left", &[]));
                }
                let (lead, line, k1) = match (&qr, show_code) {
                    (Some(q), false) => (
                        Lead::Qr {
                            payload: q.clone(),
                            headline: tr("SCAN IN THE APP").into(),
                        },
                        code.as_ref().map(|c| trf("Or type the code {0}", &[c])),
                        key(tr("CODE"), Some(tr("type instead"))),
                    ),
                    _ => (
                        code.clone().map_or(Lead::None, Lead::Code),
                        Some(if code.is_some() {
                            tr("Type this code in the DTT app.").to_string()
                        } else {
                            tr("Opening…").to_string()
                        }),
                        qr.as_ref()
                            .and_then(|_| key("QR", Some(tr("scan instead")))),
                    ),
                };
                Page {
                    band: self
                        .ruled(tr("PHONE › PAIR A PHONE"))
                        .right(self.countdown(p.code_expires_in_s.filter(|_| open))),
                    lead,
                    line,
                    body,
                    keys: [k1, None, None, key_tone(tr("CANCEL"), None, Tone::Quiet)],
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
                        .ruled(tr("PHONE › SIGN IN A BROWSER"))
                        .right(self.countdown(l.code_expires_in_s)),
                    line: Some(if code.is_some() {
                        tr("Type this code in the browser.").into()
                    } else {
                        tr("Opening…").into()
                    }),
                    lead: code.map_or(Lead::None, Lead::Code),
                    body: self
                        .hotspot_ssid()
                        .map(|s| vec![format!("Wi-Fi {}", dots::sanitize(Font::Line26, &s, 32))])
                        .unwrap_or_default(),
                    keys: [None, None, None, key_tone(tr("CLOSE"), None, Tone::Quiet)],
                }
            }
            Screen::Wifi { show_password } => {
                let w = self.status.wifi.as_ref();
                let mut body = Vec::new();
                if let Some(w) = w {
                    match w.mode.as_deref() {
                        Some("home") => body.push(match (&w.home.ssid, w.home.connected) {
                            (Some(s), Some(true)) => trf(
                                "On home Wi-Fi {0}, connected",
                                &[&dots::sanitize(Font::Line26, s, 32)],
                            ),
                            (Some(s), _) => trf(
                                "On home Wi-Fi {0}, not connected",
                                &[&dots::sanitize(Font::Line26, s, 32)],
                            ),
                            _ => tr("On home Wi-Fi").into(),
                        }),
                        _ => {
                            if let Some(s) = w.hotspot.state.as_deref() {
                                body.push(trf("Hotspot {0}", &[&on_off(s == "up")]));
                            }
                        }
                    }
                }
                body.push(match (&self.passphrase, show_password) {
                    (Some(p), true) => {
                        trf("Password  {0}", &[&dots::sanitize(Font::Line26, p, 64)])
                    }
                    (None, true) => tr("Password not known").into(),
                    _ => tr("Password hidden").into(),
                });
                if let Some(n) = w.and_then(|w| w.clients) {
                    body.push(trn(n, "{0} on the hotspot", "{0} on the hotspot", &[]));
                }
                if let Some(ip) = w.and_then(|w| w.home.ip.clone()) {
                    body.push(trf(
                        "Address {0}",
                        &[&dots::sanitize(Font::Line26, &ip, 40)],
                    ));
                }
                Page {
                    band: self.ruled(tr("PHONE › WI-FI")),
                    lead: Lead::None,
                    line: Some(
                        self.hotspot_ssid()
                            .map(|s| dots::sanitize(Font::Lead40, &s, 32))
                            .unwrap_or_else(|| tr("Hotspot name not known").into()),
                    ),
                    body,
                    keys: [
                        key(
                            if *show_password {
                                tr("HIDE")
                            } else {
                                tr("SHOW")
                            },
                            Some(tr("the password")),
                        ),
                        key(tr("WEB"), Some(tr("sign in a browser"))),
                        None,
                        key_tone(tr("BACK"), None, Tone::Quiet),
                    ],
                }
            }
            Screen::Phones { items, sel } => {
                let band = self.ruled(tr("PHONE › PAIRED PHONES"));
                match items.get(*sel) {
                    None => Page {
                        band,
                        lead: Lead::None,
                        line: Some(tr("No paired phones.").into()),
                        body: vec![tr("Pair one under Phone › Pair.").into()],
                        // Also the way to a new Wi-Fi password when it did not change.
                        keys: [
                            None,
                            None,
                            key(tr("ALL"), Some(tr("forget all"))),
                            key_tone(tr("BACK"), None, Tone::Quiet),
                        ],
                    },
                    Some(c) => Page {
                        band: band.right(Right::Big(
                            trf("{0} OF {1}", &[&(sel + 1), &items.len()]),
                            dots::QUIET,
                        )),
                        lead: Lead::None,
                        line: Some(name(&c.name)),
                        body: vec![
                            human(&state(&dots::sanitize(Font::Line26, &c.kind, 16))),
                            tr("Remove signs it out of the camera.").into(),
                        ],
                        keys: [
                            (items.len() > 1).then(|| key(tr("NEXT"), None)).flatten(),
                            key(tr("REMOVE"), None),
                            key(tr("ALL"), Some(tr("forget all"))),
                            key_tone(tr("BACK"), None, Tone::Quiet),
                        ],
                    },
                }
            }
            Screen::Confirm(c) => {
                let (word, line, body, action) = match c {
                    Confirm::Revoke(cl) => (
                        tr("REMOVE?"),
                        format!("“{}”", name(&cl.name)),
                        tr("It will no longer be able to use the camera."),
                        tr("REMOVE"),
                    ),
                    Confirm::ForgetAll => (
                        tr("FORGET ALL?"),
                        tr("Every phone and browser signs out.").to_string(),
                        self.wifi_change(),
                        tr("FORGET"),
                    ),
                };
                Page {
                    band: self.ruled(tr("PHONE › PAIRED PHONES")),
                    lead: Lead::Word(word.into()),
                    line: Some(line),
                    body: vec![body.into()],
                    keys: [
                        key_tone(tr("CANCEL"), None, Tone::Quiet),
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
                band: self.ruled(tr("FORGET ALL PHONES")),
                lead: Lead::Word(tr("PLEASE WAIT").into()),
                line: Some(tr("Forgetting all phones.").into()),
                body: vec![tr("This can take a few seconds.").into()],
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
        let gb = |b: u64| dec(b as f64 / 1e9, 1);
        let (crumb, line, body) = match i {
            Info::Card => {
                let sd = st.sd.as_ref();
                let line = match sd.map(|s| s.state.as_str()) {
                    Some("ok") => tr("The card is fine."),
                    Some("missing") => tr("No card."),
                    Some("error") => tr("Card error."),
                    Some("full") => tr("The card is full."),
                    Some("needs_format") => tr("The card needs formatting."),
                    Some("slow") => tr("The card is slow."),
                    Some("formatting") => tr("Formatting the card."),
                    _ => tr("The card's state is not known."),
                };
                let mut body = Vec::new();
                if let (Some(s), Some(p)) = (sd, self.card_pct()) {
                    body.push(trf(
                        "{0}% full · {1} GB free of {2} GB",
                        &[&p, &gb(s.free_bytes), &gb(s.total_bytes)],
                    ));
                }
                if let Some(ms) = sd.and_then(|s| s.write_latency_ms) {
                    body.push(trf("Writes take {0} ms", &[&format!("{ms:.0}")]));
                }
                body.push(tr("Format the card in the app.").into());
                (tr("DEVICE › CARD"), line.to_string(), body)
            }
            Info::Power => {
                let p = st.power.as_ref();
                let t = st.thermal.as_ref();
                let line = match p.map(|p| p.source.as_str()) {
                    Some("acc") => tr("Power from the ignition.").to_string(),
                    Some("usb") => tr("Power from USB.").to_string(),
                    Some("battery") => tr("On its own battery.").to_string(),
                    Some(s) if !s.is_empty() => trf("Power: {0}", &[&human(s)]),
                    _ => tr("The power source is not known.").to_string(),
                };
                let mut body = Vec::new();
                if let Some(p) = p.filter(|p| p.battery.mv > 0) {
                    let mut v = trf("{0} V", &[&dec(p.battery.mv as f64 / 1000.0, 2)]);
                    if let Some(pct) = p.battery.pct {
                        v = format!("{pct} %, {v}");
                    }
                    if p.battery.charging {
                        v = trf("{0}, charging", &[&v]);
                    }
                    body.push(trf("Battery {0}", &[&v]));
                }
                match p.and_then(|p| p.parking) {
                    Some(true) => body.push(tr("Parked").into()),
                    Some(false) => body.push(tr("Not parked").into()),
                    None => {}
                }
                if let Some(t) = t {
                    let mut s = trf("Heat {0}", &[&state(&t.step_name)]);
                    if let Some(c) = t.battery_c {
                        s += &format!(" · {}", trf("{0}° camera", &[&format!("{c:.0}")]));
                    }
                    if let Some(c) = t.soc_c {
                        s += &format!(" · {}", trf("{0}° chip", &[&format!("{c:.0}")]));
                    }
                    body.push(s);
                }
                (tr("DEVICE › POWER"), line, body)
            }
            Info::About => (
                tr("DEVICE › ABOUT"),
                format!("DTT OS shell {}", env!("CARGO_PKG_VERSION")),
                lines(&[
                    self.hotspot_ssid()
                        .map(|s| trf("Network {0}", &[&dots::sanitize(Font::Line26, &s, 32)])),
                    Some(trf(
                        "Fonts: {0}",
                        &[&"Google Sans Flex, Roboto, Roboto Flex,"],
                    )),
                    Some("Noto Sans Devanagari, Vazirmatn (OFL-1.1, Apache-2.0)".into()),
                    Some(trf("Icons: {0}", &[&"Material Symbols, Apache-2.0"])),
                    Some(trf("Software: {0}", &[&"Apache-2.0"])),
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
        let showing = |r: bool| (r == rear).then(|| tr("showing"));
        dots::aim(&dots::Aim {
            clock: self.clock_hm(),
            cams: self.cams(),
            // Nothing measures the tilt yet.
            tilt: None,
            keys: [
                key(tr("FRONT"), showing(false)),
                (self.rear_offered() && self.video_ok)
                    .then(|| key(tr("REAR"), showing(true)))
                    .flatten(),
                None,
                key_tone(tr("DONE"), None, Tone::Back),
            ],
        })
    }

    /// The widgets and background of what is on top, and whether it needs whole redraws (the
    /// boot screen's tiny-skia shapes).
    pub(super) fn build(&self) -> (Vec<Widget>, Rgba, bool) {
        let (w, bg) = self.build_screen();
        let boot = self.overlay() == Some(Overlay::Boot) && self.comp.picture().is_none();
        (w, bg, boot)
    }

    fn build_screen(&self) -> (Vec<Widget>, Rgba) {
        match self.overlay() {
            Some(Overlay::Shutdown) => return (self.shutdown_view(), dots::GROUND),
            Some(Overlay::Boot) => {
                let (steps, progress, caption, ready) = self.boot_view();
                if let Some(crc) = self.comp.picture() {
                    let late = !ready && self.boot_elapsed() >= super::BOOT_PICTURE_MS;
                    let caption = late.then_some(caption);
                    return (screens::start_picture(crc, caption), screens::BOOT_BG);
                }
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
                    band.right = Right::Small(tr("AT NEXT START").into(), dots::HAZARD);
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
                    self.perf_note.map(|n| tr(n.0)),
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
                    keys: [key(tr("FRONT"), Some(tr("any key"))), None, None, None],
                }),
                Rgba::CLEAR,
            ),
            s => (dots::page(&self.page_view(s)), dots::GROUND),
        }
    }
}

/// The ignition wire setting (powerd `power.acc_wired`).
fn wire(w: &str) -> &str {
    match w {
        "auto" => tr("auto"),
        "yes" => tr("yes"),
        "no" => tr("no"),
        w => w,
    }
}

/// `45 s ago`, `3 min ago`.
fn ago_text(s: u64) -> String {
    if s < 60 {
        trf("{0} s ago", &[&s])
    } else {
        trf("{0} min ago", &[&(s / 60)])
    }
}

/// `40 s`, `12 min`, `2 h 05 min`.
fn dur_text(s: u64) -> String {
    match s {
        0..60 => trf("{0} s", &[&s]),
        60..3600 => trf("{0} min", &[&(s / 60)]),
        _ => trf(
            "{0} h {1} min",
            &[&(s / 3600), &format!("{:02}", s / 60 % 60)],
        ),
    }
}

/// Top of the speed-camera badge on the Stopped screens: 12 pixels above the trip area, which
/// starts at y 340 (the tape band in Live view, the note line otherwise).
const STOPPED_BADGE_Y: i32 = 340 - 12 - dots::BADGE_H;
/// Top of the badge on the Stopped trip board: 16 pixels under the band (which ends at 72), so
/// it ends at 184, above the tape's SAVED label (about 196).
const STOPPED_TRIP_BADGE_Y: i32 = 72 + 16;

/// The badge centred near the bottom (Clock and Speed views), 12 pixels up:
/// below the Speed view's digits, which reach down to about 395.
fn centred_badge(out: &mut Vec<Widget>, b: Badge) {
    let y = crate::gfx::H - 12 - dots::BADGE_H;
    b.draw(out, (crate::gfx::W - b.w()) / 2, y);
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
