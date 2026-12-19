//! Scenario simulation: scripted sensor values over time through the real decision core.
//!
//! Script lines: `at <seconds> key=value ...` with keys `ntc`, `soc`, `vbat`, `charging`
//! (0/1), `dc` (0/1), `acc` (0/1); `end <seconds>`. Values hold until changed.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::json;

use crate::daemon::{Daemon, Out, PowerConfig, Sample};
use crate::heat::HeatConfig;
use crate::hw::{PowerControl, Sensors};
use crate::settings::Settings;

/// Sensors whose values a test or script sets.
#[derive(Clone, Default)]
pub struct FakeSensors(pub Rc<RefCell<Sample>>);

impl Sensors for FakeSensors {
    fn read(&mut self, thermal: bool) -> Sample {
        let s = *self.0.borrow();
        if thermal {
            Sample { thermal, ..s }
        } else {
            Sample {
                thermal,
                ntc_c: None,
                soc_c: None,
                vbat_mv: None,
                charging: None,
                pct: None,
                ..s
            }
        }
    }
}

/// Records power-off calls.
#[derive(Clone, Default)]
pub struct FakePower(pub Rc<RefCell<Vec<&'static str>>>);

impl PowerControl for FakePower {
    fn sync(&mut self) {
        self.0.borrow_mut().push("sync");
    }
    fn power_off(&mut self) -> std::io::Result<()> {
        self.0.borrow_mut().push("power_off");
        Ok(())
    }
}

/// Runs a script; returns one JSON line per output, prefixed with the time in seconds.
pub fn run_script(text: &str, settings: Settings) -> Result<Vec<String>, String> {
    let mut steps: Vec<(u64, Vec<(String, f64)>)> = Vec::new();
    let mut end = 0;
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split_whitespace();
        let err = |m: &str| format!("line {}: {m}", n + 1);
        match it.next() {
            Some("at") => {
                let t: u64 = it
                    .next()
                    .and_then(|t| t.parse().ok())
                    .ok_or_else(|| err("bad time"))?;
                let mut kv = Vec::new();
                for p in it {
                    let (k, v) = p.split_once('=').ok_or_else(|| err("expected key=value"))?;
                    kv.push((
                        k.to_string(),
                        v.parse::<f64>().map_err(|_| err("bad value"))?,
                    ));
                }
                end = end.max(t);
                steps.push((t, kv));
            }
            Some("end") => {
                end = it
                    .next()
                    .and_then(|t| t.parse().ok())
                    .ok_or_else(|| err("bad end"))?
            }
            _ => return Err(err("expected `at` or `end`")),
        }
    }
    steps.sort_by_key(|s| s.0);
    let mut d = Daemon::new(settings, HeatConfig::default(), PowerConfig::default());
    let mut cur = Sample {
        dc: Some(true),
        acc: Some(false),
        vbat_mv: Some(4100),
        charging: Some(true),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut i = 0;
    let mut off = false;
    for t in 0..=end {
        while i < steps.len() && steps[i].0 <= t {
            for (k, v) in &steps[i].1 {
                match k.as_str() {
                    "ntc" => cur.ntc_c = Some(*v),
                    "soc" => cur.soc_c = Some(*v),
                    "vbat" => cur.vbat_mv = Some(*v as u32),
                    "charging" => cur.charging = Some(*v != 0.0),
                    "dc" => cur.dc = Some(*v != 0.0),
                    "acc" => cur.acc = Some(*v != 0.0),
                    _ => return Err(format!("unknown key {k}")),
                }
            }
            i += 1;
        }
        for o in d.sample(
            t * 1000,
            Sample {
                thermal: true,
                ..cur
            },
        ) {
            let line = match o {
                Out::State(v) => json!({"type": "state", "data": v}),
                Out::Event(v) => json!({"type": "event", "data": v}),
                Out::Prepare {
                    reason,
                    deadline_ms,
                } => {
                    off = true;
                    json!({"type": "prepare_shutdown", "reason": reason, "deadline_ms": deadline_ms})
                }
            };
            out.push(format!("{t:>6} {line}"));
        }
        if off {
            out.push(format!("{t:>6} power off after participants are ready"));
            break;
        }
    }
    Ok(out)
}
