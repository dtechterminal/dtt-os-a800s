//! Switches for the CPU work: what the recorder may leave out, each off or at the full rate
//! unless asked for (README "Switches for the CPU work").
//!
//! They are set at the start (`run --tune KEY=VALUE[,KEY=VALUE…]`, `tune=` in
//! `/data/recorder`; every image) and, in a bench run, while recording (the socket op
//! `lab_tune`). Without a switch the recorder works as it did before the switch existed.
//!
//! | Key | Values | Default | Accessor |
//! |---|---|---|---|
//! | `ae` | `off`, `count`, `pace`, `rest` | `off` | [`Tune::ae`] |
//! | `display_fps` | 5–30 | 30 | [`Tune::display_fps`] |
//! | `display_off_fps` | 5–30 | 30 | [`Tune::display_off_fps`] |
//! | `engine_batch_ms` | 0–100 | 0 | [`Tune::engine_batch_ms`] |
//! | `mic_idle` | 0, 1 | 0 | [`Tune::mic_idle`] |
//! | `feed_batch_ms` | 0–100 | 0 | [`Tune::feed_batch_ms`] |
//!
//! For the code a switch turns on:
//!
//! - Read it where it is used, every time: `crate::tune::TUNE.display_fps()`. It is one
//!   relaxed atomic load, and `lab_tune` may change it at any moment. Code whose tests need a
//!   value takes it as an argument: [`TUNE`] is the whole process's, tests run in parallel.
//! - What sleeps, or acts only on a change, registers with [`Tune::on_change`].
//! - What counts something the camera check reads registers with [`Tune::add_counters`].
//! - A new key: a row in [`KEYS`] (and its index), an accessor, a row above, and the key in
//!   `tune_ok` of `dtt-recorderd` (a test compares the two lists).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};

/// The process's switches.
pub static TUNE: Tune = Tune::new();

/// What a key takes.
#[derive(Debug, Clone, Copy)]
pub enum Allowed {
    /// One of these words; the value is the word's index.
    Words(&'static [&'static str]),
    /// A whole number from the first to the second, in digits, without leading zeros.
    Range(u32, u32),
}

/// One switch.
#[derive(Debug, Clone, Copy)]
pub struct Key {
    /// As in `KEY=VALUE`.
    pub name: &'static str,
    /// What it takes.
    pub allowed: Allowed,
    /// The value that is the behaviour from before the switch.
    pub default: u32,
}

const AE: usize = 0;
const DISPLAY_FPS: usize = 1;
const DISPLAY_OFF_FPS: usize = 2;
const ENGINE_BATCH_MS: usize = 3;
const MIC_IDLE: usize = 4;
const FEED_BATCH_MS: usize = 5;

/// Every switch, in the order they are shown.
pub const KEYS: [Key; 6] = [
    Key {
        name: "ae",
        allowed: Allowed::Words(&["off", "count", "pace", "rest"]),
        default: 0,
    },
    Key {
        name: "display_fps",
        allowed: Allowed::Range(5, 30),
        default: 30,
    },
    Key {
        name: "display_off_fps",
        allowed: Allowed::Range(5, 30),
        default: 30,
    },
    Key {
        name: "engine_batch_ms",
        allowed: Allowed::Range(0, 100),
        default: 0,
    },
    Key {
        name: "mic_idle",
        allowed: Allowed::Range(0, 1),
        default: 0,
    },
    Key {
        name: "feed_batch_ms",
        allowed: Allowed::Range(0, 100),
        default: 0,
    },
];

/// `ae`: what is done about the vendor's exposure and white balance runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ae {
    /// Nothing: the vendor's algorithms run as they are.
    Off,
    /// The runs are counted, nothing changes.
    Count,
    /// In steady light fewer runs. Every result is sent on, as with `count`.
    Pace,
    /// The same, and once the light has been steady for longer hardly any, with a look at the
    /// brightness in between.
    Rest,
}

impl Key {
    /// The value `text` stands for, if this key takes it.
    fn parse(&self, text: &str) -> Option<u32> {
        match self.allowed {
            Allowed::Words(words) => words.iter().position(|w| *w == text).map(|i| i as u32),
            Allowed::Range(min, max) => {
                // `u32::from_str` takes "+5" and "05", the launcher does not.
                let digits = text.bytes().all(|b| b.is_ascii_digit());
                let v = text.parse().ok().filter(|_| digits)?;
                let zeros = text.len() > 1 && text.starts_with('0');
                ((min..=max).contains(&v) && !zeros).then_some(v)
            }
        }
    }

    /// What it takes, for an error: `off|count|pace|rest`, `5 to 30`.
    fn takes(&self) -> String {
        match self.allowed {
            Allowed::Words(words) => words.join("|"),
            Allowed::Range(min, max) => format!("{min} to {max}"),
        }
    }

    /// A value of this key as text.
    fn text(&self, v: u32) -> String {
        match self.allowed {
            Allowed::Words(words) => words[v as usize].to_owned(),
            Allowed::Range(..) => v.to_string(),
        }
    }

    fn json(&self, v: u32) -> Value {
        match self.allowed {
            Allowed::Words(words) => json!(words[v as usize]),
            Allowed::Range(..) => json!(v),
        }
    }
}

/// `KEY=VALUE[,KEY=VALUE…]` as (index in [`KEYS`], value), or what is wrong with it. A key
/// given twice is an error.
fn parse(list: &str) -> Result<Vec<(usize, u32)>, String> {
    let mut out: Vec<(usize, u32)> = Vec::new();
    for item in list.split(',') {
        let (name, text) = item
            .split_once('=')
            .ok_or_else(|| format!("`{item}` is not KEY=VALUE"))?;
        let i = KEYS.iter().position(|k| k.name == name).ok_or_else(|| {
            let names: Vec<&str> = KEYS.iter().map(|k| k.name).collect();
            format!("`{name}` is not one of {}", names.join(", "))
        })?;
        let v = KEYS[i]
            .parse(text)
            .ok_or_else(|| format!("{name} takes {}, not `{text}`", KEYS[i].takes()))?;
        if out.iter().any(|(j, _)| *j == i) {
            return Err(format!("{name} is given twice"));
        }
        out.push((i, v));
    }
    Ok(out)
}

type Counters = Arc<dyn Fn() -> Value + Send + Sync>;
type Hook = Arc<dyn Fn() + Send + Sync>;

/// A set of switches: [`TUNE`] in the recorder, one of their own in tests.
pub struct Tune {
    /// By index in [`KEYS`].
    values: [AtomicU32; KEYS.len()],
    counters: Mutex<Vec<(&'static str, Counters)>>,
    hooks: Mutex<Vec<(&'static str, Hook)>>,
}

impl Default for Tune {
    fn default() -> Self {
        Self::new()
    }
}

impl Tune {
    /// Every switch at its default.
    pub const fn new() -> Self {
        let mut values = [const { AtomicU32::new(0) }; KEYS.len()];
        let mut i = 0;
        while i < KEYS.len() {
            values[i] = AtomicU32::new(KEYS[i].default);
            i += 1;
        }
        Self {
            values,
            counters: Mutex::new(Vec::new()),
            hooks: Mutex::new(Vec::new()),
        }
    }

    fn get(&self, i: usize) -> u32 {
        self.values[i].load(Ordering::Relaxed)
    }

    /// `ae`: what is done about the vendor's exposure and white balance runs.
    pub fn ae(&self) -> Ae {
        match self.get(AE) {
            1 => Ae::Count,
            2 => Ae::Pace,
            3 => Ae::Rest,
            _ => Ae::Off,
        }
    }

    /// `display_fps`: pictures a second the panel's preview is fed while a camera picture
    /// shows (30: every one), and the rear preview always. A sleeping panel has its own rate.
    pub fn display_fps(&self) -> u32 {
        self.get(DISPLAY_FPS)
    }

    /// `display_off_fps`: the same while opaque views cover the picture (layout `off`).
    pub fn display_off_fps(&self) -> u32 {
        self.get(DISPLAY_OFF_FPS)
    }

    /// `engine_batch_ms`: how long the engine may let inputs collect before it takes them
    /// (0: it wakes for each).
    pub fn engine_batch_ms(&self) -> u32 {
        self.get(ENGINE_BATCH_MS)
    }

    /// `mic_idle`: whether the microphone is left unread while sound recording is off.
    pub fn mic_idle(&self) -> bool {
        self.get(MIC_IDLE) != 0
    }

    /// `feed_batch_ms`: how long a video feed leaves access units in the encoder's ring
    /// before it takes them together (0: each as it comes).
    pub fn feed_batch_ms(&self) -> u32 {
        self.get(FEED_BATCH_MS)
    }

    /// Sets the switches of `KEY=VALUE[,KEY=VALUE…]` and leaves the others: all of them, or,
    /// if anything in it is wrong, none. When a value changed, what [`Self::on_change`]
    /// registered runs on this thread, after all are set.
    pub fn set(&self, list: &str) -> Result<(), String> {
        let mut changed = false;
        for (i, v) in parse(list)? {
            changed |= self.values[i].swap(v, Ordering::Relaxed) != v;
        }
        if changed {
            // Not under the lock: a hook may take locks of its own, or register.
            for (_, f) in locked(&self.hooks).clone() {
                f();
            }
        }
        Ok(())
    }

    /// Calls `f` after a [`Self::set`] that changed something, on the setter's thread (a
    /// socket connection's). It reads the switches itself, keeps the setter waiting while it
    /// runs, and may run on two threads at once. The same `name` again replaces the first.
    pub fn on_change(&self, name: &'static str, f: impl Fn() + Send + Sync + 'static) {
        put(&self.hooks, name, Arc::new(f));
    }

    /// Shows what `f` returns as `counters.<name>` in `lab_tune`'s reply and in the status
    /// with detail. Called on the asking thread (the engine's for a status): atomics only. The
    /// same `name` again replaces the first.
    pub fn add_counters(&self, name: &'static str, f: impl Fn() -> Value + Send + Sync + 'static) {
        put(&self.counters, name, Arc::new(f));
    }

    /// `ae=off display_fps=30 …`, for the log.
    pub fn text(&self) -> String {
        let all: Vec<String> = KEYS
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{}={}", k.name, k.text(self.get(i))))
            .collect();
        all.join(" ")
    }

    /// `values`: every switch; `counters`: what [`Self::add_counters`] registered.
    pub fn status(&self) -> Value {
        let values: Map<String, Value> = KEYS
            .iter()
            .enumerate()
            .map(|(i, k)| (k.name.to_owned(), k.json(self.get(i))))
            .collect();
        let list = locked(&self.counters).clone();
        let counters: Map<String, Value> = list
            .iter()
            .map(|(name, f)| ((*name).to_owned(), f()))
            .collect();
        json!({"values": values, "counters": counters})
    }
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn put<T>(list: &Mutex<Vec<(&'static str, T)>>, name: &'static str, f: T) {
    let mut list = locked(list);
    match list.iter_mut().find(|(n, _)| *n == name) {
        Some(e) => e.1 = f,
        None => list.push((name, f)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a switch nothing changes: the defaults are the recorder of before.
    #[test]
    fn the_defaults_are_the_behaviour_without_switches() {
        let t = Tune::new();
        assert_eq!(t.ae(), Ae::Off);
        assert_eq!((t.display_fps(), t.display_off_fps()), (30, 30));
        assert_eq!(t.engine_batch_ms(), 0);
        assert!(!t.mic_idle());
        assert_eq!(t.feed_batch_ms(), 0);
        assert_eq!(
            t.text(),
            "ae=off display_fps=30 display_off_fps=30 engine_batch_ms=0 mic_idle=0 feed_batch_ms=0"
        );
        assert_eq!(
            t.status(),
            json!({
                "values": {"ae": "off", "display_fps": 30, "display_off_fps": 30,
                           "engine_batch_ms": 0, "mic_idle": 0,
                           "feed_batch_ms": 0},
                "counters": {},
            })
        );
    }

    #[test]
    fn each_key_reaches_its_accessor_and_leaves_the_others() {
        let t = Tune::new();
        for (word, ae) in [
            ("count", Ae::Count),
            ("pace", Ae::Pace),
            ("rest", Ae::Rest),
            ("off", Ae::Off),
        ] {
            t.set(&format!("ae={word}")).unwrap();
            assert_eq!(t.ae(), ae);
        }
        t.set("display_fps=15").unwrap();
        assert_eq!((t.display_fps(), t.display_off_fps()), (15, 30));
        t.set("display_off_fps=10,engine_batch_ms=100").unwrap();
        assert_eq!((t.display_fps(), t.display_off_fps()), (15, 10));
        t.set("mic_idle=1").unwrap();
        assert!(t.mic_idle());
        t.set("feed_batch_ms=90").unwrap();
        assert_eq!((t.engine_batch_ms(), t.feed_batch_ms()), (100, 90));
        t.set("ae=pace").unwrap();
        assert_eq!(
            t.text(),
            "ae=pace display_fps=15 display_off_fps=10 engine_batch_ms=100 mic_idle=1 feed_batch_ms=90"
        );
        assert_eq!(t.status()["values"]["ae"], "pace");
        assert_eq!(t.status()["values"]["display_off_fps"], 10);
        // Back to today's behaviour by hand, as an owner undoes a shipped default.
        t.set(
            "ae=off,display_fps=30,display_off_fps=30,engine_batch_ms=0,mic_idle=0,\
             feed_batch_ms=0",
        )
        .unwrap();
        assert_eq!(t.text(), Tune::new().text());
    }

    #[test]
    fn a_list_with_anything_wrong_sets_nothing() {
        let t = Tune::new();
        for bad in [
            "",
            "ae",
            "ae=",
            "ae=Pace",
            "ae=3",
            "=pace",
            "pace",
            "display_fps=4",
            "display_fps=31",
            "display_fps=015",
            "display_fps=+15",
            "display_fps=15.0",
            "display_fps=-5",
            "display_fps=4294967311",
            "display_off_fps=0",
            "engine_batch_ms=101",
            "engine_batch_ms=00",
            "mic_idle=2",
            "mic_idle=on",
            "feed_batch_ms=101",
            "rear_idle_fps=5",
            "ae=pace,",
            ",ae=pace",
            "ae=pace,,mic_idle=1",
            "ae=pace display_fps=15",
            "ae=pace,display_fps=99",
            "ae=pace,ae=off",
            "ae=pace=off",
        ] {
            let e = t.set(bad).unwrap_err();
            assert!(!e.is_empty());
            assert_eq!(t.text(), Tune::new().text(), "{bad:?}: {e}");
        }
        assert_eq!(
            t.set("display_fps=99").unwrap_err(),
            "display_fps takes 5 to 30, not `99`"
        );
        assert_eq!(
            t.set("ae=on").unwrap_err(),
            "ae takes off|count|pace|rest, not `on`"
        );
    }

    #[test]
    fn hooks_run_after_a_change_and_only_then() {
        let t = Arc::new(Tune::new());
        let seen: Arc<Mutex<Vec<(u32, bool)>>> = Arc::default();
        let hook = |t: &Arc<Tune>| {
            let (weak, seen) = (Arc::downgrade(t), seen.clone());
            move || {
                let t = weak.upgrade().unwrap();
                seen.lock().unwrap().push((t.display_fps(), t.mic_idle()));
            }
        };
        t.on_change("panel", hook(&t));
        // The whole list is set before a hook runs.
        t.set("display_fps=15,mic_idle=1").unwrap();
        // The same values again, or a list that is refused: no call.
        t.set("display_fps=15").unwrap();
        t.set("display_fps=3").unwrap_err();
        assert_eq!(*seen.lock().unwrap(), [(15, true)]);
        // The same name again (a camera's restart) replaces the first.
        t.on_change("panel", hook(&t));
        t.set("display_fps=10").unwrap();
        assert_eq!(*seen.lock().unwrap(), [(15, true), (10, true)]);
    }

    #[test]
    fn registered_counters_are_in_the_status() {
        let t = Tune::new();
        let runs = Arc::new(AtomicU32::new(0));
        let r = runs.clone();
        t.add_counters("ae", move || json!({"runs": r.load(Ordering::Relaxed)}));
        t.add_counters("mic", || json!({"skipped": 1}));
        runs.store(7, Ordering::Relaxed);
        assert_eq!(
            t.status()["counters"],
            json!({"ae": {"runs": 7}, "mic": {"skipped": 1}})
        );
        t.add_counters("mic", || json!({"skipped": 2}));
        assert_eq!(t.status()["counters"]["mic"]["skipped"], 2);
    }

    /// The launcher passes a `tune=` on only when `tune_ok` takes it: it must take what
    /// [`parse`] takes, for every key, and nothing else.
    #[cfg(unix)]
    #[test]
    fn the_launcher_takes_the_same_keys_and_values() {
        let script = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../os/board/a800s/rootfs_overlay/usr/sbin/dtt-recorderd"
        ))
        .unwrap();
        let start = script.find("\ntune_ok() {\n").expect("tune_ok") + 1;
        let end = start + script[start..].find("\n}\n").unwrap() + 3;
        let mut lists: Vec<String> = Vec::new();
        for k in &KEYS {
            match k.allowed {
                Allowed::Words(words) => {
                    lists.extend(words.iter().map(|w| format!("{}={w}", k.name)));
                }
                Allowed::Range(..) => {
                    lists.extend((0..=130).map(|v| format!("{}={v}", k.name)));
                }
            }
            for v in [
                "", "0", "00", "05", "015", "x", "-1", "+15", "off", "1000", "*",
            ] {
                lists.push(format!("{}={v}", k.name));
            }
        }
        for l in [
            "",
            "ae",
            "ae=pace,display_fps=15,display_off_fps=10,engine_batch_ms=100,mic_idle=1,feed_batch_ms=100",
            "ae=pace,",
            ",ae=pace",
            "ae=pace,,mic_idle=1",
            "ae=pace,mic_idle=2",
            "ae=pace,ae=off",
            "mic_idle=1,ae=off,mic_idle=0",
            "ae=pace;reboot",
            "ae=$(reboot)",
            "none=1",
        ] {
            lists.push(l.to_owned());
        }
        let calls: String = lists
            .iter()
            .map(|l| format!("tune_ok '{l}' && echo yes || echo no\n"))
            .collect();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{}{calls}", &script[start..end]))
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        let took: Vec<&str> = out.lines().collect();
        assert_eq!(took.len(), lists.len());
        for (l, took) in lists.iter().zip(took) {
            assert_eq!(took == "yes", parse(l).is_ok(), "{l:?}: launcher {took}");
        }
    }
}
