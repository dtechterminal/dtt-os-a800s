//! Simulation: an in-memory frame buffer, fake camweb/recorderd/powerd, a scripted timeline and
//! the redraw benchmark. The PNG writer is in [`crate::png_out`] (feature `sim`).

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use serde_json::{Value, json};

use crate::gfx::{Canvas, H, PixelFormat, Rect, W};
use crate::model::{Approval, DisplayFile, Key, Settings};
use crate::shell::{Ctl, Display, Now, Service, Shell, VideoLayout};

/// Unix time at simulated t = 0 (18 Dec 2026 09:00:00 UTC).
pub const T0_UNIX: i64 = 1_797_584_400;

/// What the simulated panel holds.
pub struct Panel {
    /// Frame buffer contents in `format`.
    pub fb: Vec<u8>,
    /// Format.
    pub format: PixelFormat,
    /// Panel on.
    pub on: bool,
    /// Backlight dimmed.
    pub dim: bool,
    /// `present` calls.
    pub presents: u64,
    /// Pixels converted.
    pub pixels: u64,
}

/// Frame buffer in memory, converting damage like the real one.
pub struct MemDisplay(pub Rc<RefCell<Panel>>);

impl MemDisplay {
    /// A display and a handle to inspect it.
    pub fn new(format: PixelFormat) -> (MemDisplay, Rc<RefCell<Panel>>) {
        let p = Rc::new(RefCell::new(Panel {
            fb: vec![0; (W * H) as usize * format.bpp()],
            format,
            on: false,
            dim: false,
            presents: 0,
            pixels: 0,
        }));
        (MemDisplay(p.clone()), p)
    }
}

impl Display for MemDisplay {
    fn present(&mut self, scene: &Canvas, damage: &[Rect]) -> io::Result<()> {
        let mut p = self.0.borrow_mut();
        let f = p.format;
        let stride = W as usize * f.bpp();
        for r in damage {
            f.convert(scene, *r, &mut p.fb, stride);
            p.pixels += r.area() as u64;
        }
        p.presents += 1;
        Ok(())
    }
    fn set_power(&mut self, on: bool) -> io::Result<()> {
        self.0.borrow_mut().on = on;
        Ok(())
    }
    fn set_dim(&mut self, dim: bool) -> io::Result<()> {
        self.0.borrow_mut().dim = dim;
        Ok(())
    }
}

/// The other services, faked: camweb's pairing windows and clients, recorderd's actions,
/// powerd's settings.
pub struct Fakes {
    /// The display file camweb would write.
    pub df: DisplayFile,
    /// Set when `df` changed and must be delivered.
    pub df_dirty: bool,
    /// Status sections that changed because of a command.
    pub status_out: Vec<Value>,
    /// Paired clients.
    pub clients: Vec<(String, String, String)>,
    /// The hotspot's passphrase (made up). "Forget all" changes it if [`Self::rotates`].
    pub passphrase: String,
    /// netd does its part of "Forget all". False: camweb answers that the password did not change.
    pub rotates: bool,
    /// Video layout requested.
    pub video: VideoLayout,
    /// recorderd has no display: picture requests (all but `video off` and `sleep`) fail.
    pub no_display: bool,
    /// Layouts recorderd cannot show yet (`rear`, `front+rear`…): `video` answers
    /// `unsupported` in recorderd's own error format, as recorderd does for the rear until it
    /// is traced.
    pub unsupported: Vec<&'static str>,
    /// Layouts recorderd refuses for now (`video` answers `unavailable`): the rear full screen
    /// while the rear camera restarts or its preview failed (`run --display-rear`).
    pub unavailable: Vec<&'static str>,
    /// The id of the next marked moment, as recorderd gives in its `mark` reply; `None`:
    /// stockbridge, which gives none.
    pub next_moment: Option<u64>,
    /// Mic state.
    pub mic: bool,
    /// camweb's clip watermark (the DTT OS logo).
    pub watermark: bool,
    /// powerd settings.
    pub powerd: Value,
    /// camweb's camera settings (nvconf values).
    pub cam: Value,
    /// Every command received.
    pub commands: Vec<String>,
    /// Services that are "down" (commands fail).
    pub down: Vec<Service>,
    code_n: u32,
}

impl Default for Fakes {
    fn default() -> Fakes {
        Fakes {
            df: DisplayFile {
                pairing: crate::model::Pairing {
                    state: "closed".into(),
                    ..Default::default()
                },
                web_login: crate::model::WebLogin {
                    state: "closed".into(),
                    ..Default::default()
                },
                ssid: Some("DTT-A800S-7F2C".into()),
                uptime_ms: Some(0),
            },
            df_dirty: true,
            status_out: Vec::new(),
            passphrase: "k7m2p-xq4rt-9hnwe-c3vja".into(),
            rotates: true,
            clients: vec![
                ("3f9a0c1d2e4b5a67".into(), "phone".into(), "Pixel 8".into()),
                (
                    "b71e22c09d4f8a13".into(),
                    "browser".into(),
                    "Firefox on laptop".into(),
                ),
            ],
            video: VideoLayout::Off,
            no_display: false,
            unsupported: Vec::new(),
            unavailable: Vec::new(),
            next_moment: None,
            mic: true,
            watermark: true,
            powerd: json!({"parking.enabled": true, "parking.delay_s": 300, "parking.max_h": 24,
                           "power.acc_wired": "auto"}),
            cam: json!({"VideoRes": "3840x2160P30", "VideoClipTime": "1MIN", "ApkSetMic": "ON",
                        "SpeedStamp": "ON", "GpsStamp": "OFF"}),
            commands: Vec::new(),
            down: Vec::new(),
            code_n: 0,
        }
    }
}

impl Fakes {
    fn new_code(&mut self) -> String {
        self.code_n += 1;
        ["482913", "730155", "264801", "915372", "508640"][(self.code_n as usize - 1) % 5]
            .to_string()
    }

    /// Opens the pairing window as camweb would.
    pub fn pair_open(&mut self) -> String {
        let code = self.new_code();
        let p = &mut self.df.pairing;
        p.state = "open".into();
        p.code = Some(code.clone());
        p.code_expires_in_s = Some(120);
        p.attempts_left = Some(5);
        p.ssid_suffix = Some("7F2C".into());
        // Illustrative payload only; the real format is camweb's (UI-12).
        p.qr = Some(
            "DTT1:S=DTT-A800S-7F2C;B=02:3c:7a:91:3f:2c;P=k7m2p-xq4rt-9hnwe-c3vja;K=Zq3n8VbW1xR4tY7uI0oP2a;C=4f2a9c1d7e3b5a60;;"
                .into(),
        );
        p.approval = None;
        self.df_dirty = true;
        code
    }

    /// The phone finished SPAKE2 and waits for the button (UI-12).
    pub fn phone_pair(&mut self, name: &str, check: &str) {
        self.df.pairing.approval = Some(Approval {
            state: "pending".into(),
            client_name: name.into(),
            check_code: check.into(),
        });
        self.df_dirty = true;
    }

    /// A wrong code from a phone.
    pub fn phone_fail(&mut self) {
        let code = self.new_code();
        let p = &mut self.df.pairing;
        p.attempts_left = p.attempts_left.map(|a| a.saturating_sub(1));
        p.code = Some(code);
        p.code_expires_in_s = Some(120);
        self.df_dirty = true;
    }

    /// One second of camweb's housekeeping: countdown and window expiry.
    pub fn second(&mut self) {
        let p = &mut self.df.pairing;
        if p.state == "closing" {
            p.state = "closed".into();
            p.qr = None;
            p.code = None;
            p.code_expires_in_s = None;
            p.attempts_left = None;
            p.approval = None;
            self.df_dirty = true;
        } else if p.state == "open" {
            match p.code_expires_in_s {
                Some(0) | None => {
                    p.state = "closed".into();
                    p.qr = None;
                    p.code = None;
                    p.code_expires_in_s = None;
                }
                Some(s) => p.code_expires_in_s = Some(s - 1),
            }
            self.df_dirty = true;
        }
        let l = &mut self.df.web_login;
        if l.state == "open" {
            match l.code_expires_in_s {
                Some(0) | None => {
                    l.state = "closed".into();
                    l.code = None;
                    l.code_expires_in_s = None;
                }
                Some(s) => l.code_expires_in_s = Some(s - 1),
            }
            self.df_dirty = true;
        }
        if let Some(u) = self.df.uptime_ms.as_mut() {
            *u += 1000;
        }
    }

    fn handle(&mut self, to: Service, cmd: &str) -> Value {
        let mut it = cmd.split_whitespace();
        let verb = it.next().unwrap_or("");
        let arg = it.next();
        match (to, verb) {
            (Service::Camweb, "pair-open") => {
                let c = self.pair_open();
                json!({"ok": true, "code": c, "expires_in_s": 120})
            }
            (Service::Camweb, "pair-close") => {
                self.df.pairing = crate::model::Pairing {
                    state: "closed".into(),
                    ..Default::default()
                };
                self.df_dirty = true;
                json!({"ok": true})
            }
            (Service::Camweb, "pair-approve") | (Service::Camweb, "pair-deny") => {
                let approve = verb == "pair-approve";
                match self
                    .df
                    .pairing
                    .approval
                    .as_mut()
                    .filter(|a| a.state == "pending")
                {
                    Some(a) => {
                        a.state = if approve { "approved" } else { "denied" }.into();
                        if approve {
                            self.clients.push((
                                "5d0c9e8f7a6b4c32".into(),
                                "phone".into(),
                                a.client_name.clone(),
                            ));
                        }
                        self.df.pairing.state = "closing".into();
                        self.df_dirty = true;
                        json!({"ok": true})
                    }
                    None => json!({"ok": false, "error": "no pending approval"}),
                }
            }
            (Service::Camweb, "login-open") => {
                self.df.web_login = crate::model::WebLogin {
                    state: "open".into(),
                    code: Some("654321".into()),
                    code_expires_in_s: Some(120),
                };
                self.df_dirty = true;
                json!({"ok": true, "code": "654321", "expires_in_s": 120})
            }
            (Service::Camweb, "login-close") => {
                self.df.web_login = crate::model::WebLogin {
                    state: "closed".into(),
                    ..Default::default()
                };
                self.df_dirty = true;
                json!({"ok": true})
            }
            (Service::Camweb, "clients") => {
                let c: Vec<Value> = self
                    .clients
                    .iter()
                    .map(|(k, kind, n)| json!({"kid": k, "kind": kind, "name": n}))
                    .collect();
                json!({"ok": true, "clients": c})
            }
            (Service::Camweb, "revoke") => {
                let n = self.clients.len();
                self.clients.retain(|c| Some(c.0.as_str()) != arg);
                if self.clients.len() < n {
                    json!({"ok": true})
                } else {
                    json!({"ok": false, "error": "no such client"})
                }
            }
            (Service::Camweb, "forget-all") => {
                let n = self.clients.len();
                self.clients.clear();
                if self.rotates {
                    self.passphrase = "h4w8n-pc6xy-t2kfr-m9sdb".into();
                }
                json!({"ok": true, "revoked": n, "rotated": self.rotates})
            }
            (Service::Camweb, "watermark") => match arg {
                None => json!({"ok": true, "on": self.watermark}),
                Some(w @ ("on" | "off")) => {
                    let on = w == "on";
                    let changed = on != self.watermark;
                    self.watermark = on;
                    json!({"ok": true, "on": on, "changed": changed})
                }
                Some(_) => json!({"ok": false, "error": "unknown command"}),
            },
            (Service::Camweb, "wifi-details") => {
                json!({"ok": true, "ssid": "DTT-A800S-7F2C", "passphrase": self.passphrase})
            }
            (Service::Camweb, "settings") => json!({"ok": true, "values": self.cam}),
            (Service::Camweb, "setting") => {
                const OPTIONS: [(&str, &[&str]); 10] = [
                    (
                        "VideoRes",
                        &["3840x2160P30", "2848x1600P30", "1920x1080P30"],
                    ),
                    // recorderd's id (Phase 2), present only when the fake has it.
                    ("front_mode", &["2160p30", "1440p30"]),
                    ("VideoClipTime", &["1MIN", "2MIN", "3MIN"]),
                    ("SpeedStamp", &["ON", "OFF"]),
                    ("GpsStamp", &["ON", "OFF"]),
                    // recorderd's (a recorder switch boot), typed as camweb types them.
                    ("clip_length_s", &["60", "120", "180"]),
                    ("burnin_speed", &["ON", "OFF"]),
                    ("burnin_gps", &["ON", "OFF"]),
                    ("burnin_logo", &["ON", "OFF"]),
                    ("burnin_performance", &["ON", "OFF"]),
                ];
                let v = it.next().unwrap_or("");
                let Some(id) =
                    arg.filter(|id| OPTIONS.iter().any(|(k, opts)| k == id && opts.contains(&v)))
                else {
                    return json!({"ok": false, "error": "invalid_value"});
                };
                self.cam[id] = match (id, v) {
                    ("clip_length_s", n) => json!(n.parse::<u64>().unwrap_or(60)),
                    (i, "ON" | "OFF") if i.starts_with("burnin_") => json!(v == "ON"),
                    _ => json!(v),
                };
                json!({"ok": true})
            }
            (Service::Recorderd, "video")
                if self.no_display && !matches!(arg, Some("off" | "sleep")) =>
            {
                json!({"ok": false, "error": "unsupported"})
            }
            (Service::Recorderd, "video") if arg.is_some_and(|a| self.unsupported.contains(&a)) => {
                json!({"error": {"code": "unsupported", "message": "display: not yet traced"}})
            }
            (Service::Recorderd, "video") if arg.is_some_and(|a| self.unavailable.contains(&a)) => {
                json!({"error": {"code": "unavailable", "message": "rear preview not running"}})
            }
            (Service::Recorderd, "video") => {
                self.video = match arg {
                    Some("front+rear") => VideoLayout::FrontRear,
                    Some("front+rear-high") => VideoLayout::FrontRearHigh,
                    Some("front") => VideoLayout::Front,
                    Some("rear") => VideoLayout::Rear,
                    Some("sleep") => VideoLayout::Sleep,
                    _ => VideoLayout::Off,
                };
                json!({"ok": true})
            }
            (Service::Recorderd, "mic") => {
                self.mic = arg == Some("on");
                self.status_out
                    .push(json!({"recording": {"state": "recording", "mode": "normal",
                    "audio": self.mic, "since": "2026-12-18T08:58:37Z", "event_active": false}}));
                json!({"ok": true})
            }
            (Service::Recorderd, "mark") if self.next_moment.is_some() => {
                let id = self.next_moment.unwrap_or(1);
                self.next_moment = Some(id + 1);
                json!({"ok": true, "moment_id": id, "clip_ids_pending": true})
            }
            (Service::Recorderd, "photo") | (Service::Recorderd, "mark") => json!({"ok": true}),
            (Service::Powerd, "settings") => json!({"ok": true, "settings": self.powerd}),
            (Service::Powerd, "set") => {
                let rest: Vec<&str> = cmd.splitn(3, ' ').collect();
                if rest.len() == 3
                    && let Ok(v) = serde_json::from_str::<Value>(rest[2])
                {
                    self.powerd[rest[1]] = v;
                    return json!({"ok": true});
                }
                json!({"ok": false, "error": "bad value"})
            }
            (Service::Perfd, "results") => json!({"ok": true, "items": [
                {"id": "20261218-091500-a", "kind": "accel", "time_s": 6.17, "distance_m": 92.4,
                 "quality": "good", "test": {"kind": "accel", "preset": "0_100_kmh",
                 "start_speed_mps": 0.0, "end_speed_mps": 27.7778, "unit": "kmh"}},
                {"id": "20261218-090800-l", "kind": "lap", "time_s": 91.42, "laps": 6,
                 "quality": "good"},
                {"id": "20261218-090200-d", "kind": "decel", "time_s": 3.48, "distance_m": 38.6,
                 "quality": "fair", "test": {"kind": "decel", "preset": "100_0_kmh",
                 "start_speed_mps": 27.7778, "end_speed_mps": 0.0, "unit": "kmh"}}
            ]}),
            (Service::Perfd, "hold" | "release" | "arm" | "cancel" | "speed" | "lap") => {
                json!({"ok": true})
            }
            // perfd on demand: the supervisor starts it (`start:perfd`).
            (Service::Supervisor, _) => {
                let v: Value = serde_json::from_str(cmd).unwrap_or(Value::Null);
                if v["op"] == "start" && v["name"] == "perfd" {
                    self.down.retain(|s| *s != Service::Perfd);
                    json!({"ok": true})
                } else {
                    json!({"ok": false, "error": "not_permitted"})
                }
            }
            (Service::Perfd, "line") => json!({"ok": true, "line": {"lat": 52.52, "lon": 13.405,
                                                 "heading_deg": 90.0, "width_m": 30.0}}),
            _ => json!({"ok": false, "error": "unknown command"}),
        }
    }
}

/// [`Ctl`] backed by [`Fakes`].
pub struct FakeCtl(pub Rc<RefCell<Fakes>>);

impl Ctl for FakeCtl {
    fn send(&mut self, to: Service, cmd: &str) -> io::Result<Value> {
        let mut f = self.0.borrow_mut();
        f.commands.push(format!("{to:?} {cmd}"));
        if f.down.contains(&to) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "not running",
            ));
        }
        Ok(f.handle(to, cmd))
    }
}

/// One scripted step.
#[derive(Clone, Debug)]
pub enum Step {
    /// Press, then release after `hold_ms`.
    Key(Key, u64),
    /// Status sections.
    Status(Value),
    /// An event.
    Event(Value),
    /// A live Performance sample (perfd's `sample` line).
    Sample(Value),
    /// A phone finished the exchange and waits for approval.
    PhonePair(String, String),
    /// A phone used a wrong code.
    PhoneFail,
    /// Write a frame.
    Snap(String),
    /// Mark a service as down or up.
    Service(Service, bool),
    /// Show the boot screen, as the camera does at start; `boot picture`: with a start picture
    /// of the owner's (a made-up one).
    Boot(bool),
    /// A line on the shell socket, as camweb sends it for the app (`setting driving_keys shown`).
    ShellCtl(String),
}

/// Parses a script: `at <ms> <step> [args]`, `#` comments. See README "Simulator".
pub fn parse_script(text: &str) -> Result<Vec<(u64, Step)>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let err = |m: &str| format!("line {}: {m}: {line}", n + 1);
        let mut parts = line.splitn(4, ' ');
        if parts.next() != Some("at") {
            return Err(err("expected `at`"));
        }
        let t: u64 = parts
            .next()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| err("bad time"))?;
        let verb = parts.next().ok_or_else(|| err("no step"))?;
        let rest = parts.next().unwrap_or("").trim();
        let step = match verb {
            "key" => {
                let mut a = rest.split_whitespace();
                let key: Key = serde_json::from_value(json!(a.next().unwrap_or("")))
                    .map_err(|_| err("bad key"))?;
                let hold = a
                    .next()
                    .map_or(Ok(150), |h| h.parse::<u64>())
                    .map_err(|_| err("bad hold"))?;
                Step::Key(key, hold)
            }
            "status" => Step::Status(serde_json::from_str(rest).map_err(|e| err(&e.to_string()))?),
            "event" => Step::Event(serde_json::from_str(rest).map_err(|e| err(&e.to_string()))?),
            "sample" => Step::Sample(serde_json::from_str(rest).map_err(|e| err(&e.to_string()))?),
            "phone-pair" => {
                let (name, check) = rest
                    .rsplit_once(' ')
                    .ok_or_else(|| err("need name and check code"))?;
                Step::PhonePair(name.trim_matches('"').to_string(), check.to_string())
            }
            "phone-fail" => Step::PhoneFail,
            "snap" => Step::Snap(rest.to_string()),
            "boot" => Step::Boot(rest == "picture"),
            "shell-ctl" => Step::ShellCtl(rest.to_string()),
            "down" | "up" => {
                let s = match rest {
                    "camweb" => Service::Camweb,
                    "recorderd" => Service::Recorderd,
                    "powerd" => Service::Powerd,
                    "perfd" => Service::Perfd,
                    _ => return Err(err("bad service")),
                };
                Step::Service(s, verb == "down")
            }
            _ => return Err(err("unknown step")),
        };
        out.push((t, step));
    }
    out.sort_by_key(|(t, _)| *t);
    Ok(out)
}

/// A simulated camera running the real controller.
pub struct Sim {
    /// The controller.
    pub shell: Shell,
    /// The panel.
    pub panel: Rc<RefCell<Panel>>,
    /// The fakes.
    pub fakes: Rc<RefCell<Fakes>>,
    /// Simulated monotonic time.
    pub t: u64,
}

impl Sim {
    /// A fresh camera at t = 0.
    pub fn new(format: PixelFormat, settings: Settings) -> Sim {
        let (d, panel) = MemDisplay::new(format);
        let fakes = Rc::new(RefCell::new(Fakes::default()));
        let shell = Shell::new(
            Box::new(d),
            Box::new(FakeCtl(fakes.clone())),
            settings,
            None,
        );
        let mut s = Sim {
            shell,
            panel,
            fakes,
            t: 0,
        };
        s.shell.on_timer(s.now());
        s.deliver();
        s
    }

    fn now(&self) -> Now {
        Now {
            mono_ms: self.t,
            unix_s: T0_UNIX + (self.t / 1000) as i64,
        }
    }

    /// Delivers display-file and status changes the fakes produced.
    pub fn deliver(&mut self) {
        loop {
            let (df, st) = {
                let mut f = self.fakes.borrow_mut();
                let df = if f.df_dirty {
                    f.df_dirty = false;
                    Some(f.df.clone())
                } else {
                    None
                };
                (df, std::mem::take(&mut f.status_out))
            };
            if df.is_none() && st.is_empty() {
                break;
            }
            let now = self.now();
            if let Some(df) = df {
                self.shell.on_display_file(df, now);
            }
            for s in st {
                self.shell.on_status(&s, now);
            }
        }
    }

    /// Runs timers up to `t` (camweb's 1 Hz housekeeping included).
    pub fn advance(&mut self, t: u64) {
        while self.t < t {
            let next = self.shell.next_deadline().min(t).max(self.t + 1);
            let crossed = next / 1000 > self.t / 1000;
            self.t = next;
            if crossed {
                self.fakes.borrow_mut().second();
                self.deliver();
            }
            let now = self.now();
            self.shell.on_timer(now);
            self.deliver();
        }
    }

    /// Applies one step at the current time (keys release later, see [`Sim::run`]).
    pub fn step(&mut self, s: &Step) -> Option<(Key, u64)> {
        let now = self.now();
        let mut release = None;
        match s {
            Step::Key(k, hold) => {
                self.shell.on_key(*k, true, now);
                release = Some((*k, self.t + hold));
            }
            Step::Status(v) => self.shell.on_status(v, now),
            Step::Event(v) => self.shell.on_event(v, now),
            Step::Sample(v) => self.shell.on_perf_sample(v, now),
            Step::PhonePair(n, c) => self.fakes.borrow_mut().phone_pair(n, c),
            Step::PhoneFail => self.fakes.borrow_mut().phone_fail(),
            Step::Snap(_) => {}
            Step::Boot(picture) => {
                #[cfg(any(test, feature = "sim"))]
                if *picture {
                    // A sunset over hills, dithered as the phone does it.
                    let file = crate::startpic::encode(|x, y| {
                        let hill = 330.0 + 40.0 * (x as f32 / 90.0).sin();
                        let k = (y as f32 / 420.0).min(1.0);
                        let bayer = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
                        let d = bayer[(y % 4 * 4 + x % 4) as usize] as f32 / 16.0;
                        let sun = (x - 600).pow(2) + (y - 250).pow(2) < 55 * 55;
                        let rgb = match () {
                            () if y as f32 > hill => [1.0, 2.0, 3.0],
                            () if sun => [15.0, 13.0, 8.0],
                            () => [3.0 + 11.0 * k, 2.0 + 5.0 * k, 7.0 - 3.0 * k],
                        };
                        rgb.map(|v: f32| (v + d).min(15.0) as u8)
                    });
                    let p = crate::startpic::StartPicture::parse(file);
                    self.shell.set_start_picture(p);
                }
                #[cfg(not(any(test, feature = "sim")))]
                let _ = picture;
                self.shell.show_boot(now)
            }
            Step::ShellCtl(line) => {
                let reply = self.shell.on_ctl(line, now);
                if reply["ok"] != true {
                    eprintln!("shell-ctl {line}: {reply}");
                }
            }
            Step::Service(svc, down) => {
                let mut f = self.fakes.borrow_mut();
                f.down.retain(|x| x != svc);
                if *down {
                    f.down.push(*svc);
                }
            }
        }
        self.deliver();
        release
    }

    /// Runs a whole script; `snap` is called for each `snap` step.
    pub fn run(&mut self, steps: &[(u64, Step)], mut snap: impl FnMut(&Sim, &str)) {
        let mut releases: Vec<(u64, Key)> = Vec::new();
        let mut i = 0;
        loop {
            let next_step = steps.get(i).map(|(t, _)| *t);
            let next_rel = releases.iter().map(|(t, _)| *t).min();
            let t = match (next_step, next_rel) {
                (None, None) => break,
                (a, b) => a.unwrap_or(u64::MAX).min(b.unwrap_or(u64::MAX)),
            };
            self.advance(t);
            if let Some(pos) = releases.iter().position(|(rt, _)| *rt == t) {
                let (_, k) = releases.remove(pos);
                let now = self.now();
                self.shell.on_key(k, false, now);
                self.deliver();
                continue;
            }
            let (_, s) = &steps[i];
            i += 1;
            if let Step::Snap(name) = s {
                snap(self, name);
            } else if let Some((k, at)) = self.step(s) {
                releases.push((at, k));
            }
        }
    }
}

/// Redraw and memory measurement over a simulated drive.
#[derive(Debug, Default)]
pub struct BenchResult {
    /// Simulated seconds.
    pub seconds: u64,
    /// Status updates delivered.
    pub updates: u64,
    /// Frames that changed pixels.
    pub frames: u64,
    /// Compositions with nothing to redraw.
    pub skipped: u64,
    /// Pixels converted to the frame buffer.
    pub pixels: u64,
    /// Full-screen frames.
    pub full_frames: u64,
    /// Host CPU time spent in the controller, ms.
    pub cpu_ms: f64,
}

/// Drives for `seconds` with GPS at 5 Hz (the shell samples it once a second), the recorder
/// recording, a heat step change every 5 minutes and one menu visit a minute.
pub fn bench(seconds: u64, format: PixelFormat, settings: Settings) -> BenchResult {
    let mut sim = Sim::new(format, settings);
    let base = json!({
        "recording": {"state": "recording", "mode": "normal", "audio": true, "since": "2026-12-18T08:58:37Z"},
        "cameras": {"front": {"state": "ok", "resolution": "2160p"}, "rear": {"state": "ok", "resolution": "1080p"}},
        "sd": {"state": "ok", "total_bytes": 128_000_000_000u64, "free_bytes": 64_000_000_000u64},
        "thermal": {"step": 0, "step_name": "normal", "soc_c": 62.5, "battery_c": 41.0, "actions": []},
        "power": {"source": "acc", "acc": true, "parking": false, "battery": {"mv": 4120, "charging": true}},
    });
    let now = sim.now();
    sim.shell.on_status(&base, now);
    let start = std::time::Instant::now();
    let mut updates = 0;
    for tick in 0..seconds * 5 {
        let t = tick * 200;
        sim.advance(t);
        let v = 13.9 + ((tick as f64) / 37.0).sin() * 8.0;
        let now = sim.now();
        sim.shell.on_status(
            &json!({"gps": {"fix": "3d", "satellites": 9, "speed_mps": v}}),
            now,
        );
        updates += 1;
        if t % 300_000 == 150_000 {
            let hot = (t / 300_000) % 2 == 0;
            let th = if hot {
                json!({"thermal": {"step": 1, "step_name": "warm", "soc_c": 88.0, "battery_c": 71.0, "actions": ["screen_dim"]}})
            } else {
                json!({"thermal": {"step": 0, "step_name": "normal", "soc_c": 70.0, "battery_c": 60.0, "actions": []}})
            };
            sim.shell.on_status(&th, now);
            updates += 1;
        }
        if t % 60_000 == 30_000 {
            for k in [Key::K4, Key::K2, Key::K4] {
                let now = sim.now();
                sim.shell.on_key(k, true, now);
                sim.shell.on_key(k, false, now);
            }
        }
    }
    sim.advance(seconds * 1000);
    let s = sim.shell.stats();
    BenchResult {
        seconds,
        updates,
        frames: s.frames,
        skipped: s.skipped,
        pixels: s.pixels,
        full_frames: s.full_frames,
        cpu_ms: start.elapsed().as_secs_f64() * 1000.0,
    }
}

/// Peak resident set size of this process in bytes (`VmHWM` on Linux, `ru_maxrss` elsewhere).
pub fn peak_rss() -> u64 {
    if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
        for l in s.lines() {
            if let Some(v) = l.strip_prefix("VmHWM:") {
                return v
                    .trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0)
                    * 1024;
            }
        }
    }
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage fills the struct we own.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let v = ru.ru_maxrss as u64;
    if cfg!(target_os = "macos") {
        v
    } else {
        v * 1024
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{Menu, Mode, Screen};

    /// Recording with both cameras, standing still (key words on the screen).
    fn sim() -> Sim {
        let mut s = Sim::new(PixelFormat::Argb4444, Settings::default());
        let now = s.now();
        s.shell.on_status(
            &json!({"recording": {"state": "recording", "audio": true, "since": "2026-12-18T08:58:37Z"},
                    "cameras": {"front": {"state": "ok", "resolution": "2160p"}, "rear": {"state": "ok", "resolution": "1080p"}},
                    "sd": {"state": "ok", "total_bytes": 128_000_000_000u64, "free_bytes": 48_000_000_000u64},
                    "gps": {"fix": "3d", "speed_mps": 0.0}}),
            now,
        );
        s.advance(s.t + 1000);
        assert_eq!(s.shell.mode(), Mode::Stopped);
        s
    }

    fn press(s: &mut Sim, k: Key) {
        let t = s.t;
        s.run(&[(t, Step::Key(k, 100))], |_, _| {});
    }

    fn sent(s: &Sim, cmd: &str) -> bool {
        s.fakes.borrow().commands.iter().any(|c| c == cmd)
    }

    #[test]
    fn pairing_flow_with_approval_sends_pair_approve() {
        let mut s = sim();
        press(&mut s, Key::K4); // menu
        press(&mut s, Key::K2); // phone
        assert_eq!(*s.shell.screen(), Screen::Menu(Menu::Phone));
        press(&mut s, Key::K1); // pair
        assert_eq!(*s.shell.screen(), Screen::Pairing { show_code: true });
        s.advance(s.t + 3000);
        assert_eq!(s.shell.df.pairing.code_expires_in_s, Some(117));
        press(&mut s, Key::K1); // the QR code instead
        assert_eq!(*s.shell.screen(), Screen::Pairing { show_code: false });
        s.fakes.borrow_mut().phone_pair("Pixel 8", "4F2A");
        s.deliver();
        press(&mut s, Key::K4); // allow
        assert!(sent(&s, "Camweb pair-approve"));
        assert!(matches!(s.shell.screen(), Screen::Message { .. }));
        s.advance(s.t + 5000);
        assert_eq!(*s.shell.screen(), Screen::Menu(Menu::Phone));
        assert_eq!(s.fakes.borrow().clients.len(), 3);
    }

    #[test]
    fn deny_sends_pair_deny() {
        let mut s = sim();
        s.fakes.borrow_mut().pair_open();
        s.deliver();
        assert!(
            matches!(s.shell.screen(), Screen::Pairing { .. }),
            "pairing opened from telnet shows up"
        );
        s.fakes.borrow_mut().phone_pair("Evil\u{202e}phone", "0000");
        s.deliver();
        press(&mut s, Key::K1);
        assert!(sent(&s, "Camweb pair-deny"));
        assert!(!sent(&s, "Camweb pair-approve"));
    }

    #[test]
    fn s10_hold_is_off_by_default_and_works_when_enabled() {
        let mut s = sim();
        let t = s.t;
        s.run(&[(t, Step::Key(Key::K3, 11_000))], |_, _| {});
        assert!(
            !s.fakes
                .borrow()
                .commands
                .iter()
                .any(|c| c.contains("forget-all"))
        );
        let st = Settings {
            forget_all_hold: true,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        let t = s.t;
        s.run(&[(t, Step::Key(Key::K3, 11_000))], |_, _| {});
        assert!(sent(&s, "Camweb forget-all"));
        assert!(
            !s.fakes
                .borrow()
                .commands
                .iter()
                .any(|c| c.starts_with("Recorderd mic")),
            "no mic toggle on a hold"
        );
        assert_eq!(s.fakes.borrow().clients.len(), 0);
    }

    #[test]
    fn holding_power_switches_off_and_a_press_does_not() {
        let mut s = sim();
        press(&mut s, Key::Power);
        let t = s.t;
        s.run(&[(t, Step::Key(Key::Power, 2_500))], |_, _| {});
        assert!(
            !sent(&s, "Powerd shutdown"),
            "a press and a 2.5 s hold do not switch off"
        );
        let t = s.t + 1_000;
        s.run(&[(t, Step::Key(Key::Power, 3_200))], |_, _| {});
        assert!(sent(&s, "Powerd shutdown"));
    }

    #[test]
    fn revoke_from_paired_phones() {
        let mut s = sim();
        press(&mut s, Key::K4); // menu
        press(&mut s, Key::K2); // phone
        press(&mut s, Key::K3); // more
        press(&mut s, Key::K1); // phones
        assert!(matches!(s.shell.screen(), Screen::Phones { .. }));
        press(&mut s, Key::K2); // remove Pixel 8?
        press(&mut s, Key::K4); // confirm
        assert!(sent(&s, "Camweb revoke 3f9a0c1d2e4b5a67"));
        assert_eq!(s.fakes.borrow().clients.len(), 1);
    }

    #[test]
    fn front_resolution_through_the_menu() {
        let mut s = sim();
        press(&mut s, Key::K4); // menu
        press(&mut s, Key::K1); // camera
        press(&mut s, Key::K1); // front
        assert_eq!(*s.shell.screen(), Screen::Menu(Menu::Front));
        press(&mut s, Key::K3); // 2160p is in use: nothing to do
        assert!(
            !s.fakes
                .borrow()
                .commands
                .iter()
                .any(|c| c.starts_with("Camweb setting "))
        );
        press(&mut s, Key::K1); // 1080p
        assert!(sent(&s, "Camweb setting VideoRes 1920x1080P30"));
        assert_eq!(s.fakes.borrow().cam["VideoRes"], "1920x1080P30");
        press(&mut s, Key::K4); // back
        press(&mut s, Key::K3); // more
        press(&mut s, Key::K1); // clip 1 → 2 min
        assert_eq!(s.fakes.borrow().cam["VideoClipTime"], "2MIN");
    }

    /// With recorderd (Phase 2) the front menu offers its modes (1080p60 hidden while R11 is
    /// open); the choice applies at the next pipeline start.
    #[test]
    fn front_mode_through_the_menu_with_recorderd() {
        let mut s = sim();
        s.fakes.borrow_mut().cam["front_mode"] = json!("2160p30");
        press(&mut s, Key::K4); // menu
        press(&mut s, Key::K1); // camera
        press(&mut s, Key::K1); // front
        assert_eq!(*s.shell.screen(), Screen::Menu(Menu::Front));
        press(&mut s, Key::K3); // 2160p30 is set: nothing to do
        assert!(!sent(&s, "Camweb setting front_mode 2160p30"));
        press(&mut s, Key::K1); // nothing there (1080p60 hidden)
        assert!(
            !s.fakes
                .borrow()
                .commands
                .iter()
                .any(|c| c.contains("1080p60"))
        );
        assert_eq!(*s.shell.screen(), Screen::Menu(Menu::Front));
        press(&mut s, Key::K2); // 1440p30
        assert!(sent(&s, "Camweb setting front_mode 1440p30"));
        assert_eq!(s.fakes.borrow().cam["front_mode"], "1440p30");
        assert!(
            !s.fakes
                .borrow()
                .commands
                .iter()
                .any(|c| c.starts_with("Camweb setting VideoRes"))
        );
    }

    #[test]
    fn performance_screens_drive_perfd() {
        let script = include_str!("../sim/performance.script");
        let steps = parse_script(script).unwrap();
        let mut s = sim();
        let mut snaps = Vec::new();
        s.run(&steps, |sim, name| {
            snaps.push((name.to_string(), sim.shell.screen().clone()))
        });
        assert_eq!(snaps.len(), 15);
        // The run while driving: a minute after its result the driving view (Off) takes over.
        assert_eq!(snaps[13].1, Screen::Performance(crate::perf::View::Test));
        assert_eq!(snaps[14].1, Screen::Performance(crate::perf::View::Test));
        assert!(s.panel.borrow().on);
        let t = s.t + 3_000;
        s.advance(t);
        assert_eq!(*s.shell.screen(), Screen::Home);
        assert!(!s.panel.borrow().on);
        let cmds = s.fakes.borrow().commands.clone();
        let perfd: Vec<&str> = cmds
            .iter()
            .filter_map(|c| c.strip_prefix("Perfd "))
            .collect();
        assert!(
            perfd.contains(&r#"arm {"preset":"0_100_kmh"}"#),
            "{perfd:?}"
        );
        assert!(perfd.contains(&"cancel"), "back from a test disarms it");
        assert!(perfd.contains(&"line set") && perfd.contains(&"lap start"));
        assert!(perfd.contains(&"results 8"));
        assert_eq!(perfd[0], "hold shell 30", "opening Performance holds 10 Hz");
        // The newest result came from its event.
        assert_eq!(s.shell.perf.result.as_ref().unwrap().time_s, Some(5.94));
        // Leaving Performance releases the hold.
        while matches!(s.shell.screen(), Screen::Performance(_)) {
            press(&mut s, Key::K4);
        }
        let t = s.t + 1500;
        s.advance(t);
        assert!(
            s.fakes
                .borrow()
                .commands
                .iter()
                .any(|c| c == "Perfd release shell")
        );
        // Video stays off while a Performance screen shows (a menu screen, PLAN §7 rule 1).
        assert!(
            snaps
                .iter()
                .all(|(_, sc)| matches!(sc, Screen::Performance(_)))
        );
    }

    /// perfd runs on demand: opening Timing with perfd stopped asks the supervisor to start
    /// it, then holds it; leaving releases the hold, so perfd idles out on its own.
    #[test]
    fn performance_starts_an_on_demand_perfd_and_holds_it() {
        let mut s = sim();
        s.fakes.borrow_mut().down.push(Service::Perfd);
        // Menu → Device → More → Timing (as in sim/performance.script).
        for k in [Key::K4, Key::K3, Key::K3, Key::K2] {
            press(&mut s, k);
            let t = s.t + 400;
            s.advance(t);
        }
        assert!(matches!(s.shell.screen(), Screen::Performance(_)));
        let start = r#"Supervisor {"op":"start","name":"perfd"}"#;
        let cmds = |s: &Sim| s.fakes.borrow().commands.clone();
        let c = cmds(&s);
        let i = c.iter().position(|c| c == start).expect("asks start:perfd");
        assert_eq!(c[i - 1], "Perfd hold shell 30", "{c:?}");
        // perfd is up: the hold is tried again within a second or two and goes through.
        let t = s.t + 2_000;
        s.advance(t);
        assert!(cmds(&s)[i + 1..].iter().any(|c| c == "Perfd hold shell 30"));
        // Held: renewed every 10 s, and the supervisor is not asked again.
        let t = s.t + 25_000;
        s.advance(t);
        let c = cmds(&s);
        assert_eq!(c.iter().filter(|c| *c == start).count(), 1, "{c:?}");
        let holds = c[i + 1..]
            .iter()
            .filter(|c| *c == "Perfd hold shell 30")
            .count();
        assert!((3..=4).contains(&holds), "{c:?}");
        // perfd goes away while the screen shows (a crash): asked again, quietly held again.
        s.fakes.borrow_mut().down.push(Service::Perfd);
        let t = s.t + 12_000;
        s.advance(t);
        assert_eq!(cmds(&s).iter().filter(|c| *c == start).count(), 2);
        assert!(!s.fakes.borrow().down.contains(&Service::Perfd));
        // Leaving releases the hold; nothing more goes to perfd or the supervisor.
        while matches!(s.shell.screen(), Screen::Performance(_)) {
            press(&mut s, Key::K4);
        }
        let t = s.t + 1_500;
        s.advance(t);
        let n = cmds(&s).len();
        assert_eq!(cmds(&s).last().unwrap(), "Perfd release shell");
        let t = s.t + 30_000;
        s.advance(t);
        let c = cmds(&s);
        assert!(
            c[n..]
                .iter()
                .all(|c| !c.starts_with("Perfd") && !c.starts_with("Supervisor")),
            "{:?}",
            &c[n..]
        );
    }

    /// Real-time speed on the Performance screens (owner, 20 Dec 2026): every live sample
    /// redraws the speed and the running timer at once, and only their rectangles; samples
    /// arriving while another screen shows wait for the second (PLAN §7 rule 2).
    #[test]
    fn performance_speed_follows_every_sample() {
        let mut s = sim();
        for k in [Key::K4, Key::K3, Key::K3, Key::K2] {
            press(&mut s, k);
            let t = s.t + 400;
            s.advance(t);
        }
        assert_eq!(
            *s.shell.screen(),
            Screen::Performance(crate::perf::View::Live)
        );
        let now = s.now();
        s.shell.on_status(
            &json!({"performance": {"state": "running", "test": {"kind": "accel",
                "preset": "0_100_kmh", "start_speed_mps": 0.0, "end_speed_mps": 27.7778,
                "unit": "kmh"}, "gps": {"rate_hz": 10.0, "fix": "3d", "quality": "good"},
                "lap": {"state": "off"}}}),
            now,
        );
        let t = s.t + 1000;
        s.advance(t);
        // 2 s of samples at 10 Hz, 1 km/h faster each (and a moving average).
        let feed = |s: &mut Sim, n: u32, run: bool| {
            let (f0, p0) = (s.shell.stats().frames, s.shell.stats().pixels);
            for i in 0..n {
                let t = s.t + 100;
                s.advance(t);
                let mut v = json!({"valid": true, "speed_mps": f64::from(40 + i) / 3.6,
                    "rate_hz": 10.0, "max_speed_mps": f64::from(40 + i) / 3.6,
                    "avg_speed_mps": f64::from(20 + i) / 3.6});
                if run {
                    v["run"] = json!({"elapsed_s": 1.0 + f64::from(i) * 0.1,
                        "distance_m": f64::from(i)});
                }
                let now = s.now();
                s.shell.on_perf_sample(&v, now);
            }
            let st = s.shell.stats();
            (st.frames - f0, (st.pixels - p0) / (st.frames - f0).max(1))
        };
        let (frames, px) = feed(&mut s, 20, false);
        // One frame per sample, plus the two seconds' maximum and average.
        assert!((20..=22).contains(&frames), "{frames} frames");
        assert!(px < (896 * 512 / 10) as u64, "{px} pixels a frame");
        eprintln!("Live: {frames} frames in 2 s, {px} pixels a frame");
        // The test screen: speed and timer, still one frame a sample.
        press(&mut s, Key::K1);
        press(&mut s, Key::K1);
        let t = s.t + 500;
        s.advance(t);
        assert_eq!(
            *s.shell.screen(),
            Screen::Performance(crate::perf::View::Test)
        );
        let (frames, px) = feed(&mut s, 20, true);
        assert!((20..=22).contains(&frames), "{frames} frames");
        assert!(px < (896 * 512 / 6) as u64, "{px} pixels a frame");
        eprintln!("Test: {frames} frames in 2 s, {px} pixels a frame");
        let run = s.shell.perf.shown.as_ref().and_then(|x| x.run.clone());
        assert!(
            run.is_some_and(|r| (r.elapsed_s - 2.9).abs() < 1e-9 && r.distance_m == 19.0),
            "the timer is the newest sample's"
        );
        // Back on the home screen samples still arrive (perfd held by the app) but wait for
        // the second.
        while matches!(s.shell.screen(), Screen::Performance(_)) {
            press(&mut s, Key::K4);
        }
        while *s.shell.screen() != Screen::Home {
            press(&mut s, Key::K4);
        }
        let t = s.t + 2000;
        s.advance(t);
        let (frames, _) = feed(&mut s, 30, false);
        assert!(frames <= 4, "{frames} frames in 3 s");
        eprintln!("Home: {frames} frames in 3 s of samples");
    }

    /// Recording, standing still, with `st`; then Menu → Device → More → Timing (and `then`).
    fn timing(st: Settings, then: &[Key]) -> Sim {
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        let now = s.now();
        s.shell.on_status(
            &json!({"recording": {"state": "recording", "audio": true, "since": "2026-12-18T08:58:37Z"},
                    "cameras": {"front": {"state": "ok", "resolution": "2160p"}, "rear": {"state": "ok", "resolution": "1080p"}},
                    "sd": {"state": "ok", "total_bytes": 128_000_000_000u64, "free_bytes": 48_000_000_000u64},
                    "gps": {"fix": "3d", "speed_mps": 0.0}}),
            now,
        );
        s.advance(s.t + 1000);
        for k in [Key::K4, Key::K3, Key::K3, Key::K2].iter().chain(then) {
            press(&mut s, *k);
            let t = s.t + 400;
            s.advance(t);
        }
        s
    }

    /// perfd's state (`waiting`, `armed`, `running`, `done`, `idle`) for the 0–100 test, and
    /// the lap session's.
    fn perf_state(s: &mut Sim, state: &str, lap: &str) {
        let now = s.now();
        s.shell.on_status(
            &json!({"performance": {"state": state, "test": {"kind": "accel",
                "preset": "0_100_kmh", "start_speed_mps": 0.0, "end_speed_mps": 27.7778,
                "unit": "kmh"}, "gps": {"rate_hz": 10.0, "fix": "3d", "quality": "good"},
                "lap": {"state": lap}}}),
            now,
        );
    }

    fn speed(s: &mut Sim, mps: f64) {
        let now = s.now();
        s.shell
            .on_status(&json!({"gps": {"fix": "3d", "speed_mps": mps}}), now);
    }

    fn result(s: &mut Sim) {
        let now = s.now();
        s.shell.on_event(
            &json!({"kind": "performance_result", "result_id": "20261220-101500-a",
                    "result_kind": "accel", "time_s": 6.17, "quality": "good"}),
            now,
        );
    }

    fn released(s: &Sim) -> bool {
        sent(s, "Perfd release shell")
    }

    /// The owner's drive of 20 Dec 2026: a 0–100 run starts by moving, and the car moving
    /// closed the Performance screens like any menu; the driving view's screen-off timer (or
    /// the Off view) then blanked the panel, and perfd's hold was released. Now the test
    /// screen stays armed, while timing and with its result, whatever the driving view and the
    /// timer say; 60 s after the result, still moving, the driving rules take over.
    #[test]
    fn a_performance_run_keeps_the_screen_through_the_driving_rules() {
        use crate::model::DrivingView;
        use crate::perf::View;
        let st = Settings {
            screen_off_s: 30,
            driving_view: DrivingView::Off,
            ..Settings::default()
        };
        // … Timing → 0–100 km/h.
        let mut s = timing(st, &[Key::K1, Key::K1]);
        assert_eq!(*s.shell.screen(), Screen::Performance(View::Test));
        perf_state(&mut s, "waiting", "off");
        let t = s.t + 2_000;
        s.advance(t);
        perf_state(&mut s, "armed", "off");
        // Armed longer than the screen-off time: a menu screen, the panel stays on.
        let t = s.t + 45_000;
        s.advance(t);
        assert!(s.panel.borrow().on);
        // The run: moving at once.
        perf_state(&mut s, "running", "off");
        speed(&mut s, 12.0);
        let t = s.t + 3_000;
        s.advance(t);
        assert_eq!(s.shell.mode(), Mode::Moving);
        assert_eq!(*s.shell.screen(), Screen::Performance(View::Test));
        assert!(
            s.panel.borrow().on,
            "moving with the Off view, the test shows"
        );
        assert!(!released(&s), "the 10 Hz hold stays");
        // The result; the test waits for the car to stop. Still moving, the result stays.
        result(&mut s);
        perf_state(&mut s, "done", "off");
        speed(&mut s, 29.0);
        let t = s.t + 59_000;
        s.advance(t);
        assert_eq!(*s.shell.screen(), Screen::Performance(View::Test));
        assert!(s.panel.borrow().on);
        assert!(!sent(&s, "Perfd cancel"));
        // A minute after the result, still moving: the driving view (Off) and its rules; the
        // test is disarmed as Back would, and the hold released.
        let t = s.t + 2_000;
        s.advance(t);
        assert_eq!(*s.shell.screen(), Screen::Home);
        assert!(!s.panel.borrow().on, "the Off view");
        assert!(sent(&s, "Perfd cancel"));
        assert!(released(&s));
        assert!(
            s.shell
                .log
                .iter()
                .any(|l| l.ends_with("Performance idle while moving: the driving view"))
        );
    }

    /// The Live driving view: after the kept result, the screen-off timer counts from the
    /// result, so it ends normal standby; stopping after a result keeps the test screen (perfd
    /// arms again) and the timer never runs on it.
    #[test]
    fn performance_standby_resumes_after_the_result_and_stopping_keeps_the_test() {
        use crate::perf::View;
        let st = Settings {
            screen_off_s: 30,
            ..Settings::default()
        };
        let mut s = timing(st.clone(), &[Key::K1, Key::K1]);
        perf_state(&mut s, "armed", "off");
        perf_state(&mut s, "running", "off");
        speed(&mut s, 12.0);
        let t = s.t + 3_000;
        s.advance(t);
        result(&mut s);
        perf_state(&mut s, "done", "off");
        let t = s.t + 61_000;
        s.advance(t);
        // Live view on the home screen, but idle since the result for longer than 30 s.
        assert_eq!(*s.shell.screen(), Screen::Home);
        assert!(
            !s.panel.borrow().on,
            "standby as usual once Performance is left"
        );
        // Stopping instead: the test arms again and stays, panel on.
        let mut s = timing(st, &[Key::K1, Key::K1]);
        perf_state(&mut s, "running", "off");
        speed(&mut s, 12.0);
        let t = s.t + 3_000;
        s.advance(t);
        result(&mut s);
        perf_state(&mut s, "done", "off");
        speed(&mut s, 0.0);
        let t = s.t + 5_000;
        s.advance(t);
        assert_eq!(s.shell.mode(), Mode::Stopped);
        perf_state(&mut s, "armed", "off");
        let t = s.t + 120_000;
        s.advance(t);
        assert_eq!(*s.shell.screen(), Screen::Performance(View::Test));
        assert!(s.panel.borrow().on);
        assert!(!sent(&s, "Perfd cancel"));
    }

    /// A lap session keeps its screen as long as it is open, whatever the timer; Performance
    /// with nothing running still closes when the car moves, as every menu does.
    #[test]
    fn a_lap_session_keeps_the_screen_and_idle_performance_closes_when_moving() {
        use crate::perf::View;
        let st = Settings {
            screen_off_s: 30,
            ..Settings::default()
        };
        let mut s = timing(st.clone(), &[Key::K2]);
        assert_eq!(*s.shell.screen(), Screen::Performance(View::Laps));
        perf_state(&mut s, "idle", "timing");
        speed(&mut s, 30.0);
        let t = s.t + 600_000;
        s.advance(t);
        assert_eq!(s.shell.mode(), Mode::Moving);
        assert_eq!(*s.shell.screen(), Screen::Performance(View::Laps));
        assert!(s.panel.borrow().on);
        assert!(!released(&s));
        // Session stopped: the driving rules again.
        perf_state(&mut s, "idle", "off");
        let t = s.t + 2_000;
        s.advance(t);
        assert_eq!(*s.shell.screen(), Screen::Home);
        assert!(released(&s));
        // Nothing running: moving closes Performance at once, as before.
        let mut s = timing(st, &[]);
        assert_eq!(*s.shell.screen(), Screen::Performance(View::Live));
        perf_state(&mut s, "idle", "off");
        speed(&mut s, 12.0);
        let t = s.t + 2_000;
        s.advance(t);
        assert_eq!(*s.shell.screen(), Screen::Home);
    }

    #[test]
    fn driving_redraws_once_a_second_at_most() {
        let r = bench(120, PixelFormat::Argb4444, Settings::default());
        // Status at 5 Hz, but the overlay changes at most once a second, plus the key presses.
        assert!(r.updates >= 600);
        assert!(r.frames <= 120 + 2 * 6 + 10, "{r:?}");
        assert!(r.pixels / r.frames.max(1) < 896 * 512 / 2, "{r:?}");
    }

    #[test]
    fn screen_off_after_timeout_and_wake_on_key() {
        let st = Settings {
            screen_off_s: 30,
            ..Settings::default()
        };
        let mut s = Sim::new(PixelFormat::Argb4444, st);
        assert!(s.panel.borrow().on);
        s.advance(31_000);
        assert!(!s.panel.borrow().on);
        assert_eq!(
            s.fakes.borrow().video,
            VideoLayout::Sleep,
            "the display fed slowly"
        );
        press(&mut s, Key::K4);
        assert!(s.panel.borrow().on);
        assert_eq!(
            *s.shell.screen(),
            Screen::Home,
            "the waking press does not open the menu"
        );
    }

    #[test]
    fn shutdown_overlay_wins() {
        let mut s = sim();
        let now = s.now();
        s.shell.on_status(
            &json!({"power": {"source": "battery", "acc": false, "parking": false, "battery": {"mv": 3900},
                    "shutdown_in_s": 2, "shutdown_reason": "power_loss"}}),
            now,
        );
        press(&mut s, Key::K4);
        assert_eq!(
            *s.shell.screen(),
            Screen::Home,
            "keys ignored while shutting down"
        );
        assert_eq!(s.fakes.borrow().video, VideoLayout::Off);
    }
}
