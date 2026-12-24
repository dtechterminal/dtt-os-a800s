//! The shell's own socket (`--socket`, `/run/dtt/shell.sock` on the camera): the display
//! settings the app changes, through camweb (CONTRACTS "shell socket"). The shell owns
//! `/data/shell.json`; camweb never writes it, it forwards `GET`/`PATCH /api/v1/settings` for
//! these ids here, and a change is on the screen at once.
//!
//! One command per line, one JSON line back:
//!
//! | Command | Reply |
//! |---|---|
//! | `settings` | `{"ok":true,"values":{"driving_view":"live","driving_keys":"hidden","language":"en"}}` |
//! | `setting <id> <value>` | `{"ok":true}`, or `{"ok":false,"error":"unknown_setting"\|"invalid_value"\|"no_language_pack"\|"internal","message":…}`; nothing changes on an error |
//! | `language-pack` | `{"ok":true,"styles":"9f3a21c4","language":"hi","id":"085a965d","missing":0}`: what a pack must be made for, and the pack that is there (`language` and `id` null without one) |
//! | `language-pack reload` | after camweb wrote the file: the same, or `{"ok":false,"error":"bad_language_pack","message":"checksum"}` |

use serde_json::{Value, json};

use super::{Now, Shell};
use crate::assets::STYLES;
use crate::i18n::{self, Lang};
use crate::model::{DrivingKeys, DrivingView};

fn error(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": code, "message": message})
}

/// The pack there is and what one must be made for.
fn language_pack() -> Value {
    let o = i18n::offer();
    json!({
        "ok": true,
        "styles": format!("{STYLES:08x}"),
        "language": o.map(|o| o.lang.code()),
        "id": o.map(|o| format!("{:08x}", o.id)),
        "missing": o.map_or(0, |o| o.missing),
    })
}

impl Shell {
    /// Key labels on the driving views (`driving_keys`).
    pub(super) fn moving_keys_shown(&self) -> bool {
        self.settings.driving_keys == DrivingKeys::Shown
    }

    /// The socket settings' current values.
    pub fn socket_values(&self) -> Value {
        json!({
            "driving_view": self.settings.driving_view.name(),
            "driving_keys": self.settings.driving_keys.name(),
            "language": self.settings.language.code(),
        })
    }

    /// One command from the shell socket; the reply line.
    pub fn on_ctl(&mut self, line: &str, now: Now) -> Value {
        self.now = now;
        let mut it = line.split_whitespace();
        match (it.next(), it.next(), it.next(), it.next()) {
            (Some("settings"), None, ..) => json!({"ok": true, "values": self.socket_values()}),
            (Some("setting"), Some(id), Some(value), None) => match self.set_from_socket(id, value)
            {
                Ok(()) => json!({"ok": true}),
                Err(e) => e,
            },
            (Some("language-pack"), None, ..) => language_pack(),
            (Some("language-pack"), Some("reload"), None, _) => match self.reload_language() {
                Ok(()) => language_pack(),
                Err(why) => error("bad_language_pack", why),
            },
            _ => error(
                "unknown_command",
                "settings, setting <id> <value>, or language-pack [reload]",
            ),
        }
    }

    fn set_from_socket(&mut self, id: &str, value: &str) -> Result<(), Value> {
        let mut next = self.settings.clone();
        match id {
            "driving_view" => {
                next.driving_view = DrivingView::ALL
                    .into_iter()
                    .find(|v| v.name() == value)
                    .ok_or_else(|| error("invalid_value", "live, speed, clock or off"))?;
            }
            "driving_keys" => {
                next.driving_keys = [DrivingKeys::Hidden, DrivingKeys::Shown]
                    .into_iter()
                    .find(|v| v.name() == value)
                    .ok_or_else(|| error("invalid_value", "hidden or shown"))?;
            }
            "language" => {
                next.language = Lang::from_code(value)
                    .ok_or_else(|| error("invalid_value", "en, hi, es, pt, ru, tr, pl or fa"))?;
                if !i18n::has(next.language) {
                    return Err(error("no_language_pack", "the phone has to send it first"));
                }
            }
            _ => return Err(error("unknown_setting", "no such setting")),
        }
        if next == self.settings {
            return Ok(());
        }
        if let Some(p) = &self.settings_path
            && let Err(e) = next.save(p)
        {
            self.note(format!("socket: setting {id} {value}: save: {e}"));
            return Err(error("internal", "the setting could not be saved"));
        }
        self.settings = next;
        self.use_language();
        self.note(format!("socket: setting {id} {value}"));
        self.render();
        Ok(())
    }
}
