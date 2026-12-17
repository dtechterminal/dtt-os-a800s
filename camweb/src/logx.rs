//! Process log in Go's `log` format ("2006/01/02 15:04:05 message"), to
//! stderr or to the file given by `-log`. The sink is process-wide, like any
//! logger; it holds no application state.

use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

static SINK: OnceLock<Mutex<File>> = OnceLock::new();

/// Sends the log to `f` instead of stderr. Only the first call has an effect.
pub fn set_output(f: File) {
    let _ = SINK.set(Mutex::new(f));
}

pub fn log(msg: &str) {
    let c = crate::sys::local_now();
    let line = format!(
        "{:04}/{:02}/{:02} {:02}:{:02}:{:02} {}\n",
        c.year, c.month, c.day, c.hour, c.min, c.sec, msg
    );
    match SINK.get() {
        Some(m) => {
            if let Ok(mut f) = m.lock() {
                let _ = f.write_all(line.as_bytes());
            }
        }
        None => {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }
}
