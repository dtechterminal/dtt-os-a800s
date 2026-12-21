//! powerd's decisions, free of I/O: heat steps, ignition and parking, shutdown scheduling, and
//! what to publish (API.md §5.2 `thermal` and `power`, §5.3 `heat` and `power` events).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::heat::{self, Heat, HeatConfig, STEP_NAMES};
use crate::settings::Settings;

/// One reading of the hardware. `None` is a failed or skipped read and keeps the last value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// A temperature sample was taken (once a second); heat timing counts these.
    pub thermal: bool,
    /// Battery thermistor, °C.
    pub ntc_c: Option<f64>,
    /// Chip, °C.
    pub soc_c: Option<f64>,
    /// Battery voltage, mV.
    pub vbat_mv: Option<u32>,
    /// Charging.
    pub charging: Option<bool>,
    /// External power present.
    pub dc: Option<bool>,
    /// Ignition on.
    pub acc: Option<bool>,
    /// The battery driver's charge estimate, %.
    pub pct: Option<u8>,
}

/// Timing of power decisions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerConfig {
    /// External power must stay away this long before a power-loss shutdown starts (engine
    /// cranking can drop it briefly; to confirm on the car in Phase 0).
    pub power_loss_grace_ms: u64,
    /// Ignition off with parking disabled: shutdown after this long.
    pub acc_off_shutdown_ms: u64,
    /// Heat shutdown: warning time before it starts.
    pub heat_shutdown_ms: u64,
    /// Parking time limit reached: warning time.
    pub parking_timeout_ms: u64,
    /// How long participants (recorderd) get to close their files.
    pub prepare_deadline_ms: u64,
    /// `battery_low` below this while on battery (to confirm with Phase 0 readings).
    pub battery_low_mv: u32,
    /// On battery below this, switch off now (`low_battery`) rather than wait out the rest of
    /// the power-loss grace. 0: never.
    pub battery_shutdown_mv: u32,
    /// Phase 1: the stock recorder (`cardv`) records, and nothing acts on heat steps, parking
    /// or ignition. powerd then only guards against heat (the stock power-off rule, which the
    /// stock UI held) and feeds the watchdogs. It reports external power, ignition and the
    /// battery but never parks and never shuts down for ignition off, power loss or a parking
    /// time limit (those sysfs values are not confirmed on the camera yet). `thermal.actions`
    /// lists only `shutdown_pending`, the one action that happens, and `power` leaves out
    /// `parking`. Off by default; the image's `/etc/dtt/powerd.json` turns it on.
    pub stock_recorder: bool,
    /// With `stock_recorder`: power off anyway on power loss (after the grace), on a low
    /// battery, and on ignition off when the ignition wire is connected (after
    /// `acc_off_shutdown_ms`, never parking: cardv cannot be told to park). The stock UI did
    /// these (docs/CAMERA-ISSUES.md S10). Off by default.
    pub stock_power_off: bool,
}

impl Default for PowerConfig {
    fn default() -> PowerConfig {
        PowerConfig {
            power_loss_grace_ms: 2_000,
            acc_off_shutdown_ms: 10_000,
            heat_shutdown_ms: 5_000,
            parking_timeout_ms: 5_000,
            prepare_deadline_ms: 3_000,
            battery_low_mv: 3_500,
            battery_shutdown_mv: 3_400,
            stock_recorder: false,
            stock_power_off: false,
        }
    }
}

/// Something for the I/O layer to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// Publish changed sections (`{"thermal": …}` and/or `{"power": …}`).
    State(Value),
    /// Publish an event (API §5.3 `data`, without `history_id`).
    Event(Value),
    /// Ask participants to close files, then power off after `deadline_ms` or when all are ready.
    Prepare {
        /// `power_loss`, `low_battery`, `acc_off`, `heat`, `parking_timeout`, `request`.
        reason: &'static str,
        /// Time budget.
        deadline_ms: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Driving,
    ParkingPending { at_ms: u64 },
    Parking { since_ms: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shutdown {
    reason: &'static str,
    at_ms: u64,
    prepared: bool,
}

/// How many restarts one parked marker serves ([`Daemon::parked_marker`]).
pub const MARKER_USES: u8 = 3;

/// The decision core.
pub struct Daemon {
    /// User settings.
    pub settings: Settings,
    cfg: PowerConfig,
    heat: Heat,
    mode: Mode,
    /// The ignition was on at some time since this start.
    acc_seen: bool,
    /// The ignition level already acted on; `None` until ACC was read. The driver's file is not
    /// there for the first seconds after boot, and not read is not off.
    acc_was: Option<bool>,
    /// `acc_off` was sent for this stop.
    acc_off_sent: bool,
    /// See [`Daemon::parked_marker`].
    marker: Option<u8>,
    /// The marker was there at start and the ignition is still off or not read yet.
    resume: bool,
    /// The marker was used in this run: the wire is there although ACC may not have been seen on.
    resumed: bool,
    dc: bool,
    acc: bool,
    vbat_mv: u32,
    charging: bool,
    battery_pct: Option<u8>,
    shutdown: Option<Shutdown>,
    last_thermal: Option<Value>,
    last_thermal_ms: u64,
    last_power: Option<Value>,
    battery_low_sent: bool,
}

impl Daemon {
    /// A daemon that assumes external power until the first sample.
    pub fn new(settings: Settings, heat_cfg: HeatConfig, cfg: PowerConfig) -> Daemon {
        Daemon {
            settings,
            cfg,
            heat: Heat::new(heat_cfg),
            mode: Mode::Driving,
            acc_seen: false,
            acc_was: None,
            acc_off_sent: false,
            marker: None,
            resume: false,
            resumed: false,
            dc: true,
            acc: false,
            vbat_mv: 0,
            charging: false,
            battery_pct: None,
            shutdown: None,
            last_thermal: None,
            last_thermal_ms: 0,
            last_power: None,
            battery_low_sent: false,
        }
    }

    /// The marker of an earlier run was found: that run ended while the car stood with the
    /// ignition off, after `used` restarts that found it so before ([`Daemon::parked_marker`]).
    pub fn resume_parked(&mut self, used: u8) {
        self.marker = Some(used);
        self.resume = true;
    }

    /// The "parked" marker the I/O layer should keep (`run::MARKER_EXT`): how many restarts have
    /// used it, or none. A restart while parked (recorderd ended, a panic, the watchdog) finds
    /// the ignition off and, under `auto`, no sign of a wire: the camera would record at full
    /// rate off the car's battery without a time limit. The marker is written when parking starts in a run that saw the
    /// ignition on, goes with the next ignition on, and serves [`MARKER_USES`] restarts of one
    /// stop. "ACC seen" itself is never stored: a camera moved to a USB cable would then park
    /// during every drive. The marker costs it one, as an orderly switch-off of a run that used
    /// it (the cable's power gone) ends it too, and with a dead battery [`MARKER_USES`].
    pub fn parked_marker(&self) -> Option<u8> {
        self.marker
    }

    /// Heat step.
    pub fn step(&self) -> u8 {
        self.heat.step()
    }

    /// Parking mode active.
    pub fn parking(&self) -> bool {
        matches!(self.mode, Mode::Parking { .. })
    }

    /// Whether the ignition wire is considered connected.
    fn acc_wired(&self) -> bool {
        match self.settings.acc_wired.as_str() {
            "yes" => true,
            "no" => false,
            _ => self.acc_seen || self.resumed,
        }
    }

    fn heat_shutdown_pending(&self) -> bool {
        self.shutdown.is_some_and(|s| s.reason == "heat")
    }

    /// The `thermal` section.
    pub fn thermal(&self) -> Value {
        let r = |v: Option<f64>| v.map(|v| (v * 10.0).round() / 10.0);
        let step = self.heat.step();
        // D18: parked above step 2, both channels go to their lowest rate (`fps_reduced`).
        let mut actions = if self.cfg.stock_recorder {
            heat::actions(0, self.heat_shutdown_pending())
        } else {
            heat::actions(step, self.heat_shutdown_pending())
        };
        if self.parking() && step >= 2 && !actions.contains(&"fps_reduced") {
            actions.insert(
                actions.len() - usize::from(self.heat_shutdown_pending()),
                "fps_reduced",
            );
        }
        json!({"step": step, "step_name": STEP_NAMES[step as usize], "soc_c": r(self.heat.soc_c),
               "battery_c": r(self.heat.ntc_c), "actions": actions})
    }

    /// The `power` section at `now_ms`.
    pub fn power(&self, now_ms: u64) -> Value {
        let source = if !self.dc {
            "battery"
        } else if self.acc {
            "acc"
        } else {
            "usb"
        };
        let mut v = json!({"source": source, "acc": self.acc, "parking": self.parking(),
                           "battery": {"mv": self.vbat_mv, "charging": self.charging}});
        if let Some(p) = self.battery_pct {
            v["battery"]["pct"] = json!(p);
        }
        if self.cfg.stock_recorder {
            // cardv runs parking on its own and does not say whether it is in it.
            v.as_object_mut().map(|m| m.remove("parking"));
        }
        if let Some(s) = self.shutdown {
            v["shutdown_in_s"] = json!(s.at_ms.saturating_sub(now_ms).div_ceil(1000));
            v["shutdown_reason"] = json!(s.reason);
        }
        v
    }

    /// Both sections (`subscribe` snapshot, `status`).
    pub fn snapshot(&self, now_ms: u64) -> Value {
        json!({"thermal": self.thermal(), "power": self.power(now_ms)})
    }

    fn schedule(&mut self, now_ms: u64, reason: &'static str, delay_ms: u64, out: &mut Vec<Out>) {
        if self.shutdown.is_some() {
            return;
        }
        self.shutdown = Some(Shutdown {
            reason,
            at_ms: now_ms + delay_ms,
            prepared: false,
        });
        out.push(Out::Event(
            json!({"kind": "power", "change": "shutdown_pending",
                                    "shutdown_in_s": delay_ms.div_ceil(1000)}),
        ));
    }

    fn cancel(&mut self, reasons: &[&str]) -> bool {
        match self.shutdown {
            Some(s) if !s.prepared && reasons.contains(&s.reason) => {
                self.shutdown = None;
                true
            }
            _ => false,
        }
    }

    /// Asks for an orderly shutdown (socket `shutdown`, power key).
    pub fn request_shutdown(&mut self, now_ms: u64) -> Vec<Out> {
        let mut out = Vec::new();
        self.schedule(now_ms, "request", 0, &mut out);
        out.extend(self.sample(now_ms, Sample::default()));
        out
    }

    /// Follows the ignition's level, with external power on and ACC read. The level and not its
    /// change: a change can fall into a power dip, and the settings can change while it is off.
    fn ignition(&mut self, now_ms: u64, out: &mut Vec<Out>) {
        let was = self.acc_was.replace(self.acc);
        if self.acc {
            self.acc_seen = true;
            self.acc_off_sent = false;
            if was == Some(false) {
                out.push(Out::Event(json!({"kind": "power", "change": "acc_on"})));
            }
            self.end_parking(out);
            self.cancel(&["acc_off", "parking_timeout"]);
            return;
        }
        if std::mem::take(&mut self.resume) {
            self.marker = self.marker.map(|n| n + 1).filter(|n| *n < MARKER_USES);
            self.resumed = true;
        }
        if !self.acc_wired() {
            // Set to `no` while it stood: there is no ignition to go by after all.
            self.marker = None;
            self.end_parking(out);
            self.cancel(&["acc_off", "parking_timeout"]);
            return;
        }
        let guard = self.settings.parking_enabled && !self.cfg.stock_recorder;
        if guard {
            // Switched on again before the camera went off.
            self.cancel(&["acc_off"]);
        } else {
            self.end_parking(out);
            // Off by choice: a start by the power key is not a restart while parked.
            self.marker = None;
        }
        // With a shutdown pending there is nothing to add.
        if self.mode != Mode::Driving || self.shutdown.is_some() {
            return;
        }
        let off_ms = self.cfg.acc_off_shutdown_ms;
        let mut event = json!({"kind": "power", "change": "acc_off"});
        if guard {
            let d = self.settings.parking_delay_s;
            event["parking_in_s"] = json!(d);
            self.mode = Mode::ParkingPending {
                at_ms: now_ms + d * 1000,
            };
            if self.acc_seen {
                self.marker = Some(0);
            }
        } else {
            event["shutdown_in_s"] = json!(off_ms.div_ceil(1000));
        }
        if !std::mem::replace(&mut self.acc_off_sent, true) {
            out.push(Out::Event(event));
        }
        if !guard {
            self.schedule(now_ms, "acc_off", off_ms, out);
        }
    }

    /// Back to driving mode, from parking or from the wait for it.
    fn end_parking(&mut self, out: &mut Vec<Out>) {
        if self.parking() {
            out.push(Out::Event(
                json!({"kind": "power", "change": "parking_end"}),
            ));
        }
        self.mode = Mode::Driving;
    }

    /// Applies a sample (or just time passing, with `Sample::default()`).
    pub fn sample(&mut self, now_ms: u64, s: Sample) -> Vec<Out> {
        let mut out = Vec::new();
        if let Some(v) = s.dc {
            self.dc = v;
        }
        if let Some(v) = s.acc {
            self.acc = v;
            if v {
                self.marker = None;
                self.resume = false;
            }
        }
        if let Some(v) = s.vbat_mv {
            self.vbat_mv = v;
        }
        if let Some(v) = s.charging {
            self.charging = v;
        }
        if s.pct.is_some() {
            self.battery_pct = s.pct;
        }

        // ------------------------------------------------ heat
        let mut thermal_now = false;
        if s.thermal {
            let prev = self.heat.step();
            if let Some(step) = self.heat.sample(now_ms / 1000, s.ntc_c, s.soc_c) {
                thermal_now = true;
                out.push(Out::Event(
                    json!({"kind": "heat", "step": step, "previous_step": prev,
                                            "actions": self.thermal()["actions"].clone()}),
                ));
            }
            // D18: parked, only the hardware cut-off stops the camera.
            if self.heat.shutdown_due() && !self.parking() {
                if self.shutdown.is_none() {
                    thermal_now = true;
                }
                self.schedule(now_ms, "heat", self.cfg.heat_shutdown_ms, &mut out);
            }
        }

        // ------------------------------------------------ power
        let vbat = self.vbat_mv;
        let low = |mv: u32| vbat > 0 && vbat < mv;
        if self.cfg.stock_recorder && !self.cfg.stock_power_off {
            // Phase 1: reported only (see `PowerConfig::stock_recorder`).
        } else if !self.dc {
            self.schedule(now_ms, "power_loss", self.cfg.power_loss_grace_ms, &mut out);
            if low(self.cfg.battery_low_mv) && !self.battery_low_sent {
                self.battery_low_sent = true;
                out.push(Out::Event(
                    json!({"kind": "power", "change": "battery_low"}),
                ));
            }
            if low(self.cfg.battery_shutdown_mv)
                && let Some(sd) = self.shutdown.as_mut()
                && sd.reason == "power_loss"
                && !sd.prepared
            {
                sd.reason = "low_battery";
                sd.at_ms = sd.at_ms.min(now_ms);
            }
        } else {
            self.cancel(&["power_loss"]);
            self.battery_low_sent = false;
            if s.acc.is_some() || self.acc_was.is_some() {
                self.ignition(now_ms, &mut out);
            }
        }
        match self.mode {
            Mode::ParkingPending { at_ms } if now_ms >= at_ms && !self.acc => {
                self.mode = Mode::Parking { since_ms: now_ms };
                out.push(Out::Event(
                    json!({"kind": "power", "change": "parking_start"}),
                ));
                thermal_now = true;
            }
            Mode::Parking { since_ms }
                if now_ms.saturating_sub(since_ms) >= self.settings.parking_max_h * 3_600_000 =>
            {
                self.schedule(
                    now_ms,
                    "parking_timeout",
                    self.cfg.parking_timeout_ms,
                    &mut out,
                );
            }
            _ => {}
        }
        if let Some(sd) = self.shutdown.as_mut()
            && !sd.prepared
            && now_ms >= sd.at_ms
        {
            sd.prepared = true;
            if self.resumed && !self.acc_seen {
                self.marker = None;
            }
            out.push(Out::Prepare {
                reason: sd.reason,
                deadline_ms: self.cfg.prepare_deadline_ms,
            });
        }

        // ------------------------------------------------ publish
        let mut data = serde_json::Map::new();
        let th = self.thermal();
        let th_changed = self.last_thermal.as_ref() != Some(&th);
        let step_changed = self
            .last_thermal
            .as_ref()
            .is_none_or(|l| l["step"] != th["step"] || l["actions"] != th["actions"]);
        // API §5.1: thermal at most every 10 s unless the step (or its actions) changed.
        if th_changed && (thermal_now || step_changed || now_ms >= self.last_thermal_ms + 10_000) {
            self.last_thermal = Some(th.clone());
            self.last_thermal_ms = now_ms;
            data.insert("thermal".into(), th);
        }
        let pw = self.power(now_ms);
        if self.last_power.as_ref() != Some(&pw) {
            self.last_power = Some(pw.clone());
            data.insert("power".into(), pw);
        }
        if !data.is_empty() {
            out.insert(0, Out::State(Value::Object(data)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d() -> Daemon {
        Daemon::new(
            Settings::default(),
            HeatConfig::default(),
            PowerConfig::default(),
        )
    }

    fn power(dc: bool, acc: bool) -> Sample {
        Sample {
            dc: Some(dc),
            acc: Some(acc),
            vbat_mv: Some(4100),
            charging: Some(dc),
            ..Default::default()
        }
    }

    fn events(out: &[Out]) -> Vec<String> {
        out.iter()
            .filter_map(|o| match o {
                Out::Event(e) => Some(format!(
                    "{}:{}",
                    e["kind"].as_str().unwrap(),
                    e["change"].as_str().unwrap_or("")
                )),
                _ => None,
            })
            .collect()
    }

    fn run(d: &mut Daemon, from: u64, to: u64, s: Sample) -> Vec<Out> {
        let mut out = Vec::new();
        let mut t = from;
        while t < to {
            out.extend(d.sample(t, s));
            t += 1000;
        }
        out
    }

    #[test]
    fn ignition_off_parks_after_the_delay_and_on_ends_it() {
        let mut d = d();
        run(&mut d, 0, 5_000, power(true, true));
        let out = d.sample(5_000, power(true, false));
        assert_eq!(events(&out), vec!["power:acc_off"]);
        assert!(
            out.iter()
                .any(|o| matches!(o, Out::Event(e) if e["parking_in_s"] == 300))
        );
        let out = run(&mut d, 6_000, 306_000, power(true, false));
        assert_eq!(events(&out), vec!["power:parking_start"]);
        assert!(d.parking());
        let out = d.sample(400_000, power(true, true));
        assert_eq!(events(&out), vec!["power:acc_on", "power:parking_end"]);
        assert!(!d.parking());
    }

    /// The first real ACC reading starts the logic; until then nothing is known, whatever the
    /// wire setting says (the driver appears seconds after powerd).
    #[test]
    fn an_unread_ignition_is_not_off() {
        let unread = Sample {
            acc: None,
            ..power(true, false)
        };
        for guard in [true, false] {
            let mut d = d();
            d.settings.acc_wired = "yes".into();
            d.settings.parking_enabled = guard;
            let out = run(&mut d, 0, 12_000, unread);
            assert!(events(&out).is_empty(), "{:?}", events(&out));
            let out = run(&mut d, 12_000, 30_000, power(true, true));
            assert!(
                events(&out).is_empty(),
                "on from the start: {:?}",
                events(&out)
            );
            assert!(d.power(30_000).get("shutdown_in_s").is_none());
        }
        // Off from the first reading: that is off.
        let mut d = d();
        d.settings.acc_wired = "yes".into();
        run(&mut d, 0, 12_000, unread);
        let out = d.sample(12_000, power(true, false));
        assert_eq!(events(&out), vec!["power:acc_off"]);
    }

    /// Ignition off and a power dip in one sample: the dip is forgiven, the ignition is not
    /// forgotten.
    #[test]
    fn ignition_off_during_a_power_dip_still_parks() {
        let mut d = d();
        run(&mut d, 0, 5_000, power(true, true));
        d.sample(5_000, power(false, false));
        let out = d.sample(5_250, power(true, false));
        assert_eq!(events(&out), vec!["power:acc_off"]);
        run(&mut d, 6_000, 307_000, power(true, false));
        assert!(d.parking());
        // And on again in a dip (the engine starting): the switch-off is called off.
        let mut d = self::d();
        d.settings.parking_enabled = false;
        run(&mut d, 0, 5_000, power(true, true));
        run(&mut d, 5_000, 8_000, power(true, false));
        d.sample(8_000, power(false, true));
        d.sample(8_250, power(true, true));
        assert!(d.power(8_250).get("shutdown_in_s").is_none());
    }

    #[test]
    fn the_guard_switched_off_ends_parking_and_the_camera_goes_off() {
        // While parked.
        let mut d = d();
        run(&mut d, 0, 5_000, power(true, true));
        run(&mut d, 5_000, 600_000, power(true, false));
        assert_eq!((d.parking(), d.parked_marker()), (true, Some(0)));
        d.settings.parking_enabled = false;
        let out = d.sample(600_000, power(true, false));
        assert_eq!(
            events(&out),
            vec!["power:parking_end", "power:shutdown_pending"]
        );
        assert_eq!(d.power(600_000)["shutdown_reason"], "acc_off");
        assert_eq!(d.parked_marker(), None);
        // On again within the 10 s: called off, and the wait for parking starts over.
        let out = run(&mut d, 601_000, 605_000, power(true, false));
        assert!(events(&out).is_empty(), "{:?}", events(&out));
        d.settings.parking_enabled = true;
        let out = run(&mut d, 605_000, 904_000, power(true, false));
        assert!(events(&out).is_empty(), "{:?}", events(&out));
        assert!(d.power(904_000).get("shutdown_in_s").is_none() && !d.parking());
        let out = run(&mut d, 904_000, 907_000, power(true, false));
        assert_eq!(events(&out), vec!["power:parking_start"]);
        // During the delay.
        let mut d = self::d();
        run(&mut d, 0, 5_000, power(true, true));
        run(&mut d, 5_000, 60_000, power(true, false));
        d.settings.parking_enabled = false;
        let out = run(&mut d, 60_000, 71_000, power(true, false));
        assert_eq!(events(&out), vec!["power:shutdown_pending"]);
        assert!(out.contains(&Out::Prepare {
            reason: "acc_off",
            deadline_ms: 3_000
        }));
    }

    #[test]
    fn the_wire_setting_applies_at_once() {
        let mut d = d();
        run(&mut d, 0, 60_000, power(true, false));
        d.settings.acc_wired = "yes".into();
        let out = d.sample(60_000, power(true, false));
        assert_eq!(events(&out), vec!["power:acc_off"]);
        run(&mut d, 61_000, 361_000, power(true, false));
        assert!(d.parking());
        d.settings.acc_wired = "no".into();
        let out = run(&mut d, 361_000, 400_000, power(true, false));
        assert_eq!(events(&out), vec!["power:parking_end"]);
    }

    /// A restart while parked parks again, with the time limit.
    #[test]
    fn a_restart_while_parked_parks_again() {
        let unread = Sample {
            acc: None,
            ..power(true, false)
        };
        let mut a = d();
        run(&mut a, 0, 5_000, power(true, true));
        assert_eq!(a.parked_marker(), None);
        a.sample(5_000, power(true, false));
        assert_eq!(a.parked_marker(), Some(0), "from the start of the wait");
        let mut b = d();
        b.resume_parked(0);
        run(&mut b, 0, 8_000, unread);
        assert_eq!(b.parked_marker(), Some(0), "not used before ACC was read");
        let out = run(&mut b, 8_000, 310_000, power(true, false));
        assert_eq!(events(&out), vec!["power:acc_off", "power:parking_start"]);
        assert_eq!(b.parked_marker(), Some(1), "used once");
        // The time limit holds.
        let out = b.sample(310_000 + 24 * 3_600_000, power(true, false));
        assert_eq!(events(&out), vec!["power:shutdown_pending"]);
        // The ignition is on after the restart: no marker, and the next stop writes it again.
        let mut c = d();
        c.resume_parked(1);
        c.sample(0, unread);
        c.sample(250, power(true, true));
        assert_eq!(c.parked_marker(), None);
        c.sample(500, power(true, false));
        assert_eq!(c.parked_marker(), Some(0));
    }

    /// Each of several restarts in one stop parks again, up to `MARKER_USES`. A camera moved to
    /// a USB cable parks in its first drive only, its power going at the end of it.
    #[test]
    fn the_marker_serves_a_few_restarts_but_one_drive_on_a_cable() {
        let mut marker = Some(0);
        for n in 1..=MARKER_USES {
            let mut d = d();
            d.resume_parked(marker.expect("still there"));
            run(&mut d, 0, 310_000, power(true, false));
            assert!(d.parking(), "restart {n}");
            marker = d.parked_marker();
        }
        assert_eq!(marker, None, "not without an end");

        let mut d = d();
        d.resume_parked(0);
        run(&mut d, 0, 310_000, power(true, false));
        d.sample(310_000, power(false, false));
        d.sample(311_000, power(true, false));
        assert_eq!(d.parked_marker(), Some(1), "a dip is not the end");
        run(&mut d, 312_000, 316_000, power(false, false));
        assert_eq!(d.parked_marker(), None, "switched off");

        // The run that saw the ignition keeps it over a power cut: the kit's low-voltage
        // cut-off, with the power back later and the ignition still off.
        let mut d = self::d();
        run(&mut d, 0, 5_000, power(true, true));
        run(&mut d, 5_000, 310_000, power(true, false));
        run(&mut d, 310_000, 314_000, power(false, false));
        assert_eq!(d.parked_marker(), Some(0));

        // `no` says that there is no wire: nothing to come back to.
        let mut d = self::d();
        d.resume_parked(0);
        d.settings.acc_wired = "no".into();
        d.sample(0, power(true, false));
        assert_eq!(d.parked_marker(), None);
    }

    #[test]
    fn usb_power_never_parks() {
        let mut d = d();
        let out = run(&mut d, 0, 600_000, power(true, false));
        assert!(events(&out).is_empty(), "{:?}", events(&out));
        assert_eq!(d.power(600_000)["source"], "usb");
        assert_eq!(d.parked_marker(), None);
    }

    #[test]
    fn power_loss_shuts_down_after_grace_unless_power_returns() {
        let mut d = d();
        run(&mut d, 0, 3_000, power(true, true));
        let out = d.sample(3_000, power(false, false));
        assert_eq!(events(&out), vec!["power:shutdown_pending"]);
        let out = d.sample(4_000, power(true, true));
        assert!(!out.iter().any(|o| matches!(o, Out::Prepare { .. })));
        assert!(
            d.power(4_000).get("shutdown_in_s").is_none(),
            "cranking dip cancelled"
        );
        d.sample(10_000, power(false, false));
        let out = d.sample(12_000, power(false, false));
        assert!(out.contains(&Out::Prepare {
            reason: "power_loss",
            deadline_ms: 3_000
        }));
        assert!(
            d.sample(13_000, power(true, true))
                .iter()
                .all(|o| !matches!(o, Out::Prepare { .. }))
        );
        assert!(
            d.power(13_000).get("shutdown_in_s").is_some(),
            "no cancel once files are closing"
        );
    }

    #[test]
    fn parking_disabled_switches_off_after_ignition_off() {
        let mut d = d();
        d.settings.parking_enabled = false;
        run(&mut d, 0, 2_000, power(true, true));
        let out = d.sample(2_000, power(true, false));
        assert_eq!(
            events(&out),
            vec!["power:acc_off", "power:shutdown_pending"]
        );
        let out = run(&mut d, 3_000, 13_000, power(true, false));
        assert!(out.contains(&Out::Prepare {
            reason: "acc_off",
            deadline_ms: 3_000
        }));
    }

    #[test]
    fn parking_time_limit() {
        let mut d = d();
        d.settings.parking_max_h = 1;
        d.settings.parking_delay_s = 0;
        run(&mut d, 0, 1_000, power(true, true));
        d.sample(1_000, power(true, false));
        d.sample(2_000, power(true, false));
        assert!(d.parking());
        let out = d.sample(2_000 + 3_600_000, power(true, false));
        assert_eq!(events(&out), vec!["power:shutdown_pending"]);
        assert_eq!(
            d.power(2_000 + 3_600_000)["shutdown_reason"],
            "parking_timeout"
        );
    }

    fn hot(ntc: f64) -> Sample {
        Sample {
            thermal: true,
            ntc_c: Some(ntc),
            soc_c: Some(90.0),
            ..power(true, true)
        }
    }

    #[test]
    fn heat_events_and_live_view_rule() {
        let mut d = d();
        let out = run(&mut d, 0, 10_000, hot(78.0));
        let heat: Vec<&Value> = out
            .iter()
            .filter_map(|o| match o {
                Out::Event(e) if e["kind"] == "heat" => Some(e),
                _ => None,
            })
            .collect();
        assert_eq!(heat.len(), 1);
        assert_eq!(heat[0]["step"], 2);
        assert_eq!(heat[0]["previous_step"], 0);
        // camweb stops live view at step 2 or higher (API §7); the action says so.
        assert!(
            heat[0]["actions"]
                .as_array()
                .unwrap()
                .contains(&json!("live_off"))
        );
    }

    #[test]
    fn heat_shutdown_driving_but_not_parked() {
        let mut d = d();
        let out = run(&mut d, 0, 20_000, hot(86.0));
        assert!(events(&out).contains(&"power:shutdown_pending".to_string()));
        assert!(
            d.thermal()["actions"]
                .as_array()
                .unwrap()
                .contains(&json!("shutdown_pending"))
        );
        assert_eq!(d.power(20_000)["shutdown_reason"], "heat");

        let mut d = self::d();
        d.settings.parking_delay_s = 0;
        run(&mut d, 0, 1_000, power(true, true));
        run(&mut d, 1_000, 3_000, power(true, false));
        assert!(d.parking());
        let parked_hot = Sample {
            acc: Some(false),
            ..hot(86.0)
        };
        let out = run(&mut d, 3_000, 60_000, parked_hot);
        assert!(
            !events(&out).contains(&"power:shutdown_pending".to_string()),
            "D18: parked, keep recording"
        );
        let a = d.thermal()["actions"].clone();
        assert!(a.as_array().unwrap().contains(&json!("fps_reduced")), "{a}");
    }

    #[test]
    fn stock_recorder_mode_guards_heat_only() {
        let cfg = PowerConfig {
            stock_recorder: true,
            ..PowerConfig::default()
        };
        let mut d = Daemon::new(Settings::default(), HeatConfig::default(), cfg);
        // Ignition seen, then off: no parking, no shutdown.
        run(&mut d, 0, 5_000, power(true, true));
        let out = run(&mut d, 5_000, 400_000, power(true, false));
        assert!(events(&out).is_empty(), "{:?}", events(&out));
        assert!(!d.parking());
        // Power lost for minutes: reported, never a shutdown.
        let out = run(&mut d, 400_000, 700_000, power(false, false));
        assert!(events(&out).is_empty(), "{:?}", events(&out));
        assert!(!out.iter().any(|o| matches!(o, Out::Prepare { .. })));
        let p = d.power(700_000);
        assert_eq!(p["source"], "battery");
        assert!(
            p.get("parking").is_none() && p.get("shutdown_in_s").is_none(),
            "{p}"
        );
        // Step 2 heat: nothing is lowered in Phase 1, so no action is claimed.
        run(&mut d, 700_000, 720_000, hot(78.0));
        assert_eq!(d.step(), 2);
        assert_eq!(d.thermal()["actions"], json!([]));
        // The stock heat rule still powers off: above 84 for more than 10 checks, then 5 s.
        let out = run(&mut d, 720_000, 740_000, hot(86.0));
        assert!(events(&out).contains(&"power:shutdown_pending".to_string()));
        assert_eq!(d.thermal()["actions"], json!(["shutdown_pending"]));
        assert_eq!(d.power(740_000)["shutdown_reason"], "heat");
        assert!(out.contains(&Out::Prepare {
            reason: "heat",
            deadline_ms: 3_000
        }));
    }

    /// `stock_power_off`: what the stock UI did with cardv recording: power loss, ignition off
    /// (wired) and a low battery switch the camera off; it never parks.
    #[test]
    fn stock_recorder_with_power_off() {
        let cfg = PowerConfig {
            stock_recorder: true,
            stock_power_off: true,
            ..PowerConfig::default()
        };
        let new = || Daemon::new(Settings::default(), HeatConfig::default(), cfg.clone());
        // USB bench (ACC never on): nothing for minutes.
        let mut d = new();
        let out = run(&mut d, 0, 300_000, power(true, false));
        assert!(events(&out).is_empty(), "{:?}", events(&out));
        // Power lost: a cranking dip is forgiven, a real loss switches off after the grace.
        let out = d.sample(300_000, power(false, false));
        assert_eq!(events(&out), vec!["power:shutdown_pending"]);
        d.sample(301_000, power(true, false));
        assert!(d.power(301_000).get("shutdown_in_s").is_none());
        let out = run(&mut d, 302_000, 305_000, power(false, false));
        assert!(out.contains(&Out::Prepare {
            reason: "power_loss",
            deadline_ms: 3_000
        }));
        // Ignition seen, then off: no parking (parking.enabled is ignored), shutdown after 10 s.
        let mut d = new();
        run(&mut d, 0, 5_000, power(true, true));
        let out = d.sample(5_000, power(true, false));
        assert_eq!(
            events(&out),
            vec!["power:acc_off", "power:shutdown_pending"]
        );
        let out = run(&mut d, 6_000, 16_000, power(true, false));
        assert!(!d.parking());
        assert!(out.contains(&Out::Prepare {
            reason: "acc_off",
            deadline_ms: 3_000
        }));
        // On battery and low: switch off at once instead of waiting out the grace.
        let mut d = new();
        run(&mut d, 0, 2_000, power(true, false));
        let s = Sample {
            vbat_mv: Some(3_300),
            ..power(false, false)
        };
        let out = d.sample(2_000, s);
        assert_eq!(
            events(&out),
            vec!["power:shutdown_pending", "power:battery_low"]
        );
        assert!(out.contains(&Out::Prepare {
            reason: "low_battery",
            deadline_ms: 3_000
        }));
        // Between the warning and the cut-off: the warning only, the grace stands.
        let mut d = new();
        let s = Sample {
            vbat_mv: Some(3_450),
            ..power(false, false)
        };
        let out = d.sample(0, s);
        assert_eq!(
            events(&out),
            vec!["power:shutdown_pending", "power:battery_low"]
        );
        assert!(!out.iter().any(|o| matches!(o, Out::Prepare { .. })));
        assert_eq!(d.power(0)["shutdown_reason"], "power_loss");
    }

    #[test]
    fn battery_percentage_is_reported_when_known() {
        let mut d = d();
        d.sample(0, power(true, false));
        assert!(d.power(0)["battery"].get("pct").is_none());
        d.sample(
            1_000,
            Sample {
                pct: Some(89),
                ..power(true, false)
            },
        );
        d.sample(2_000, power(true, false));
        assert_eq!(d.power(2_000)["battery"]["pct"], 89, "kept across reads");
    }

    #[test]
    fn thermal_publish_rate_is_limited() {
        let mut d = d();
        let mut states = 0;
        for i in 0..60u64 {
            let s = Sample {
                thermal: true,
                ntc_c: Some(40.0 + (i % 2) as f64 * 0.5),
                ..power(true, true)
            };
            for o in d.sample(i * 1000, s) {
                if let Out::State(v) = o
                    && v.get("thermal").is_some()
                {
                    states += 1;
                }
            }
        }
        assert!(states <= 7, "{states}");
    }

    /// D18: no heat step and no parking transition ever produces a rear-off state.
    #[test]
    fn d18_no_rear_off_from_any_heat_step_or_parking_transition() {
        let mut d = d();
        d.settings.parking_delay_s = 5;
        let mut t = 0;
        let mut seen_steps = std::collections::BTreeSet::new();
        let check = |out: &[Out], d: &Daemon, t: u64| {
            let text = format!("{out:?} {} {}", d.thermal(), d.power(t));
            assert!(!text.contains("rear"), "rear state at t={t}: {text}");
        };
        // Ignition on/off cycles with temperature ramps up to the cut-off and back.
        for cycle in 0..3 {
            for (acc, ntc) in [
                (true, 60.0),
                (true, 74.0),
                (true, 79.0),
                (false, 79.0),
                (false, 83.0),
                (false, 86.0),
                (true, 86.0),
                (false, 70.0),
                (true, 50.0),
            ] {
                for _ in 0..90 {
                    let s = Sample {
                        thermal: true,
                        ntc_c: Some(ntc + cycle as f64 * 0.2),
                        soc_c: Some(95.0),
                        ..power(true, acc)
                    };
                    let out = d.sample(t, s);
                    check(&out, &d, t);
                    seen_steps.insert(d.step());
                    t += 1000;
                }
            }
        }
        assert_eq!(seen_steps.len(), 4, "every step visited: {seen_steps:?}");
    }
}
