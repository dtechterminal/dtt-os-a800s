//! The camera screen's settings (API.md §10.1, group `Camera screen`): `driving_view` (what
//! the screen shows while the car moves), `driving_keys` (the four key labels while moving) and
//! `language` (the language of the camera's own screens).
//!
//! `shell` owns them (`/data/shell.json`, CONTRACTS "shell settings"); camweb never writes that
//! file. `GET`/`PATCH /api/v1/settings` validate here and forward to the shell's socket
//! (CONTRACTS "shell socket", `/run/dtt/shell.sock`): `settings` → `{"ok":true,"values":{…}}`
//! and `setting <id> <value>` → `{"ok":true}`. The shell saves and redraws at once, so `apply`
//! is `live`. It is the recorderd pattern (the owner's socket, camweb validates and forwards),
//! not the speed-camera one (camweb's file, read by speedcamd): the shell's own menu changes
//! `driving_view` and `language` too, so the file can only have one writer.
//!
//! `language` other than English needs that language's pack on the camera ([`super::language`]):
//! without it a `PATCH` is refused (409 `language_pack_missing`) before anything is applied.
//!
//! While the shell does not answer (stopped, a test image without it), `GET` leaves the group
//! out and a `PATCH` naming these ids is refused (503 `camera_unavailable`) before anything is
//! applied. Mock mode keeps them in memory.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::http::ApiError;

/// The schema group.
pub const GROUP: &str = "Camera screen";
/// What the screen shows while the car moves: `live`, `speed`, `clock`, `off`.
pub const DRIVING_VIEW: &str = "driving_view";
/// The key labels while moving: `hidden` (default), `shown`.
pub const DRIVING_KEYS: &str = "driving_keys";
/// The language of the camera's own screens: `en` (default), `hi`, `es`, `pt`, `ru`, `tr`,
/// `pl`, `fa`, the app's codes.
pub const LANGUAGE: &str = "language";
/// The ids, in schema order.
pub const IDS: [&str; 3] = [DRIVING_VIEW, DRIVING_KEYS, LANGUAGE];
/// The shell's socket on the camera (`shell run --socket`, `dtt-ui`).
pub const SHELL_SOCKET: &str = "/run/dtt/shell.sock";

const VIEWS: [(&str, &str); 4] = [
    ("live", "Live"),
    ("speed", "Speed"),
    ("clock", "Clock"),
    ("off", "Off"),
];
const KEYS: [(&str, &str); 2] = [("hidden", "Hidden"), ("shown", "Shown")];
/// As `shell/i18n/parse.rs` and the app's `Tr.kt` have them, each by its own name.
pub const LANGUAGES: [(&str, &str); 8] = [
    ("en", "English"),
    ("hi", "हिन्दी"),
    ("es", "Español"),
    ("pt", "Português"),
    ("ru", "Русский"),
    ("tr", "Türkçe"),
    ("pl", "Polski"),
    ("fa", "فارسی"),
];

fn options(o: &[(&str, &str)]) -> Vec<Value> {
    o.iter()
        .map(|(v, l)| json!({"value": v, "label": l}))
        .collect()
}

/// The group's schema entries.
pub fn schema() -> Vec<Value> {
    vec![
        json!({
            "id": DRIVING_VIEW, "group": GROUP, "label": "Screen while driving",
            "help": "What the camera's screen shows while the car moves: the road with the time and speed, a large speed, a large clock, or nothing. Any button still saves the moment.",
            "type": "enum", "options": options(&VIEWS), "apply": "live",
        }),
        json!({
            "id": DRIVING_KEYS, "group": GROUP, "label": "Buttons while driving",
            "help": "Show the button labels on the camera's screen while the car moves. While moving, every button saves the moment.",
            "type": "enum", "options": options(&KEYS), "apply": "live",
        }),
        json!({
            "id": LANGUAGE, "group": GROUP, "label": "Language of the camera's screen",
            "help": "The menus and messages on the camera's own screen. Clips and photos do not change.",
            "type": "enum", "options": options(&LANGUAGES), "apply": "live",
        }),
    ]
}

/// Whether `id` is one of these settings.
pub fn is_setting(id: &str) -> bool {
    IDS.contains(&id)
}

/// Checks one value; `Err` is the message of an `invalid_value` error.
pub fn validate(id: &str, val: &str) -> Result<(), &'static str> {
    let (opts, msg): (&[(&str, &str)], _) = match id {
        DRIVING_VIEW => (&VIEWS, "live, speed, clock or off"),
        DRIVING_KEYS => (&KEYS, "hidden or shown"),
        LANGUAGE => (&LANGUAGES, "en, hi, es, pt, ru, tr, pl or fa"),
        _ => return Err("no such setting"),
    };
    if opts.iter().any(|(v, _)| *v == val) {
        Ok(())
    } else {
        Err(msg)
    }
}

/// Where the settings live.
#[derive(Debug, Clone, Default)]
pub enum Link {
    /// None: the group is not offered (the ids are unknown settings).
    #[default]
    Off,
    /// In memory (mock mode): `live`, `hidden`, `en` at start.
    Memory,
    /// The shell's socket.
    Socket(PathBuf),
}

/// The settings' owner, as camweb reaches it.
pub struct Screen {
    link: Link,
    memory: Mutex<Map<String, Value>>,
    /// Where [`super::language`] keeps the pack.
    data_dir: PathBuf,
    /// One change of the pack at a time.
    packs: Mutex<()>,
}

/// Why a change did not reach the shell.
#[derive(Debug)]
pub enum ApplyError {
    /// The shell did not answer.
    Unavailable(String),
    /// The pack for the language is not on the camera.
    NoPack,
    /// The shell refused (it validates as camweb does, so this is a contract mismatch).
    Refused(String),
}

impl From<ApplyError> for ApiError {
    fn from(e: ApplyError) -> ApiError {
        match e {
            ApplyError::Unavailable(m) => ApiError::new(
                503,
                "camera_unavailable",
                format!("the camera's screen did not answer: {m}"),
            )
            .retry_after(5),
            ApplyError::NoPack => ApiError::new(
                409,
                "language_pack_missing",
                "send the pack for this language first",
            ),
            ApplyError::Refused(m) => super::http::internal(format!("camera screen: {m}")),
        }
    }
}

/// One line to the shell, one JSON line back (2 s timeouts).
fn request(path: &std::path::Path, cmd: &str) -> Result<Value, String> {
    let mut s = UnixStream::connect(path).map_err(|e| e.to_string())?;
    let t = Some(Duration::from_secs(2));
    s.set_read_timeout(t).map_err(|e| e.to_string())?;
    s.set_write_timeout(t).map_err(|e| e.to_string())?;
    s.write_all(format!("{cmd}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s)
        .take(64 * 1024)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("bad reply: {e}"))
}

impl Screen {
    /// `data_dir`: camweb's data directory.
    pub fn new(link: Link, data_dir: PathBuf) -> Screen {
        let memory = IDS
            .into_iter()
            .zip(["live", "hidden", "en"])
            .map(|(k, v)| (k.to_owned(), Value::from(v)))
            .collect();
        Screen {
            link,
            memory: Mutex::new(memory),
            data_dir,
            packs: Mutex::new(()),
        }
    }

    /// Held while the pack is changed.
    pub fn packs(&self) -> MutexGuard<'_, ()> {
        self.packs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The shell's `language-pack` document: `styles` (what a pack must be made for; null in
    /// mock mode), and the `language`, `id` and `missing` of the pack there is.
    pub fn pack(&self) -> Result<Value, ApplyError> {
        match &self.link {
            Link::Socket(p) => request(p, "language-pack").map_err(ApplyError::Unavailable),
            _ => {
                let h = super::language::stored(&self.data_dir);
                Ok(json!({
                    "styles": null, "language": h.as_ref().map(|h| h.language),
                    "id": h.as_ref().map(|h| &h.id), "missing": 0,
                }))
            }
        }
    }

    /// Has the shell read the pack file; `Some` says why it takes nothing from it.
    pub fn reload_pack(&self) -> Result<Option<String>, ApplyError> {
        let Link::Socket(p) = &self.link else {
            return Ok(None);
        };
        let r = request(p, "language-pack reload").map_err(ApplyError::Unavailable)?;
        let why = r["message"].as_str().unwrap_or("error");
        Ok((r["ok"] != true).then(|| why.to_owned()))
    }

    /// The screens in English.
    pub fn english(&self) -> Result<(), ApplyError> {
        self.apply(&[(LANGUAGE, "en".into())], &mut Map::new())
    }

    /// Whether the ids are offered at all ([`Link::Off`]: they are unknown settings).
    pub fn enabled(&self) -> bool {
        !matches!(self.link, Link::Off)
    }

    /// The current values (only these ids); `None` when there is no shell to ask or it did
    /// not answer, so the group is left out.
    pub fn values(&self) -> Option<Map<String, Value>> {
        match &self.link {
            Link::Off => None,
            Link::Memory => Some(
                self.memory
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
            Link::Socket(p) => {
                let v = request(p, "settings").ok()?;
                let values = v.get("values")?.as_object()?;
                let out: Map<String, Value> = IDS
                    .into_iter()
                    .filter_map(|k| Some((k.to_owned(), values.get(k)?.clone())))
                    .collect();
                (v["ok"] == true && !out.is_empty()).then_some(out)
            }
        }
    }

    /// Takes these settings out of a `PATCH`, validated: the plan, or the `details.errors`
    /// entries. Left in `values` when the group is off (they are unknown settings then).
    pub fn take(
        &self,
        values: &mut Map<String, Value>,
        errors: &mut Vec<Value>,
    ) -> Vec<(&'static str, String)> {
        let mut plan = Vec::new();
        if !self.enabled() {
            return plan;
        }
        for id in IDS {
            let Some(v) = values.remove(id) else {
                continue;
            };
            match v.as_str().map(|val| (val, validate(id, val))) {
                Some((val, Ok(()))) => plan.push((id, val.to_owned())),
                Some((_, Err(m))) => {
                    errors.push(json!({"id": id, "code": "invalid_value", "message": m}))
                }
                None => errors.push(
                    json!({"id": id, "code": "invalid_value", "message": "value must be a string"}),
                ),
            }
        }
        plan
    }

    /// Before anything else of a `PATCH` is applied: the shell answers and has what the change
    /// needs (so a change for it cannot be the only part left out).
    pub fn ready(&self, plan: &[(&'static str, String)]) -> Result<(), ApplyError> {
        let language = plan.iter().find(|p| p.0 == LANGUAGE && p.1 != "en");
        if let Some((_, l)) = language
            && self.pack()?["language"] != l.as_str()
        {
            return Err(ApplyError::NoPack);
        }
        if plan.is_empty() || !matches!(self.link, Link::Socket(_)) {
            return Ok(());
        }
        self.values()
            .map(|_| ())
            .ok_or_else(|| ApplyError::Unavailable("no reply to `settings`".into()))
    }

    /// Applies a validated plan, in order; each id applied goes into `applied` as `live`.
    pub fn apply(
        &self,
        plan: &[(&'static str, String)],
        applied: &mut Map<String, Value>,
    ) -> Result<(), ApplyError> {
        for (id, val) in plan {
            match &self.link {
                Link::Off => return Err(ApplyError::Refused("off".into())),
                Link::Memory => {
                    self.memory
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert((*id).into(), val.clone().into());
                }
                Link::Socket(p) => {
                    let r = request(p, &format!("setting {id} {val}"))
                        .map_err(ApplyError::Unavailable)?;
                    if r["error"] == "no_language_pack" {
                        return Err(ApplyError::NoPack);
                    }
                    if r["ok"] != true {
                        return Err(ApplyError::Refused(format!(
                            "{id}: {}",
                            r["error"].as_str().unwrap_or("error")
                        )));
                    }
                }
            }
            applied.insert((*id).into(), "live".into());
        }
        Ok(())
    }

    /// `GET /api/v1/settings`: the group's schema and values, when the shell answers.
    pub fn add_to(&self, schema: &mut Vec<Value>, values: &mut Map<String, Value>) {
        if let Some(v) = self.values() {
            let known = |e: &Value| e["id"].as_str().is_some_and(|id| v.contains_key(id));
            schema.extend(self::schema().into_iter().filter(known));
            values.extend(v);
        }
    }
}
