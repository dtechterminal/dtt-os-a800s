//! Client of powerd's socket (CONTRACTS "Local services", powerd/README.md): heat steps,
//! parking and ACC come from powerd, and recorderd takes part in its shutdown handshake.
//!
//! One connection sends `participate recorderd` and `subscribe`, then reads JSON lines:
//!
//! - `snapshot`/`state` with `thermal.step` → [`Input::Heat`] (D18: lowers bitrate and frame
//!   rate on both channels); `power.parking` and `power.acc` → [`Input::Pmu`].
//! - `prepare_shutdown` → [`Command::PrepareShutdown`] (every file closed and synced), then
//!   `ready` is written back, inside powerd's `deadline_ms`.
//!
//! The connection is retried every 2 s while powerd is away.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

use serde_json::Value;

use crate::engine::{Command, Input};
use crate::hal::{Clock, PmuEvent};

/// Default socket path.
pub const SOCKET: &str = "/tmp/powerd.sock";

#[derive(Default)]
struct Seen {
    step: Option<u8>,
    parking: Option<bool>,
    acc: Option<bool>,
}

/// Turns one powerd status object (`data` of `snapshot` or `state`) into engine inputs.
fn on_sections(data: &Value, seen: &mut Seen, t: u64, out: &mut Vec<Input>) {
    if let Some(step) = data
        .pointer("/thermal/step")
        .and_then(Value::as_u64)
        .map(|s| s.min(3) as u8)
        && seen.step != Some(step)
    {
        seen.step = Some(step);
        out.push(Input::Heat(t, step));
    }
    if let Some(p) = data.pointer("/power/parking").and_then(Value::as_bool)
        && seen.parking != Some(p)
    {
        seen.parking = Some(p);
        out.push(Input::Pmu(
            t,
            if p {
                PmuEvent::ParkingStart
            } else {
                PmuEvent::ParkingEnd
            },
        ));
    }
    if let Some(a) = data.pointer("/power/acc").and_then(Value::as_bool)
        && seen.acc != Some(a)
    {
        seen.acc = Some(a);
        out.push(Input::Pmu(
            t,
            if a { PmuEvent::AccOn } else { PmuEvent::AccOff },
        ));
    }
}

/// Serves one connection until powerd closes it. `Ok(false)` when the engine is gone.
fn session(
    path: &PathBuf,
    tx: &SyncSender<Input>,
    clock: &dyn Clock,
    seen: &mut Seen,
) -> io::Result<bool> {
    let mut conn = UnixStream::connect(path)?;
    conn.write_all(b"participate recorderd\nsubscribe\n")?;
    let reader = BufReader::new(conn.try_clone()?);
    for line in reader.lines() {
        let line = line?;
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("snapshot" | "state") => {
                let mut inputs = Vec::new();
                on_sections(&v["data"], seen, clock.mono_us(), &mut inputs);
                for i in inputs {
                    if tx.send(i).is_err() {
                        return Ok(false);
                    }
                }
            }
            Some("prepare_shutdown") => {
                let reason = v["reason"].as_str().unwrap_or("request").to_owned();
                let deadline = v["deadline_ms"].as_u64().unwrap_or(3000);
                let (rtx, rrx) = mpsc::channel();
                if tx
                    .send(Input::Command(Command::PrepareShutdown { reason }, rtx))
                    .is_err()
                {
                    return Ok(false);
                }
                // Answer within the deadline even if the engine is slow: powerd powers off
                // at the deadline regardless.
                let wait = Duration::from_millis(deadline.saturating_sub(250).max(100));
                let _ = rrx.recv_timeout(wait);
                conn.write_all(b"ready\n")?;
            }
            _ => {}
        }
    }
    Ok(true)
}

/// Starts the client thread; it ends when the engine queue closes.
pub fn spawn(path: PathBuf, tx: SyncSender<Input>, clock: Arc<dyn Clock>) {
    let _ = std::thread::Builder::new()
        .name("powerd-client".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut seen = Seen::default();
            while !matches!(session(&path, &tx, clock.as_ref(), &mut seen), Ok(false)) {
                std::thread::sleep(Duration::from_secs(2));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sections_map_to_inputs_once() {
        let mut seen = Seen::default();
        let mut out = Vec::new();
        let snap = json!({"thermal": {"step": 2}, "power": {"parking": false, "acc": true}});
        on_sections(&snap, &mut seen, 5, &mut out);
        assert!(matches!(out[0], Input::Heat(5, 2)));
        assert!(matches!(out[1], Input::Pmu(5, PmuEvent::ParkingEnd)));
        assert!(matches!(out[2], Input::Pmu(5, PmuEvent::AccOn)));
        out.clear();
        on_sections(&snap, &mut seen, 6, &mut out);
        assert!(out.is_empty(), "no repeats");
        on_sections(&json!({"thermal": {"step": 9}}), &mut seen, 7, &mut out);
        assert!(matches!(out[0], Input::Heat(7, 3)));
    }
}
