//! The anti-flicker follows the mains where the camera is (API.md §10.3): the phone gives its
//! country with the time, and camweb sets the recorder's anti-flicker to that country's mains
//! frequency ([`dtt_core::mains`]) until someone chooses a value in the settings.
//!
//! recorderd boots set recorderd's `anti_flicker` (`50`/`60`), cardv boots cardv's `Flicker`
//! (`50HZ`/`60HZ`, nvconf and `MenuSet`); each boot checks its recorder once, so a country given
//! under one recorder reaches the other at its next start.

use serde_json::{Map, Value, json};

use super::recorder;
use crate::logx::log;
use crate::state::AppState;

/// recorderd's setting.
pub const RECORDERD_ID: &str = "anti_flicker";
/// cardv's setting (`Camera.Menu.Flicker`).
pub const CARDV_ID: &str = "Flicker";

/// Who the change is logged as in recorderd.
const BY: &str = "camweb:country";

/// The value the country asks for, when it decides one: `None` once someone chose a value, or
/// without a country, or in a split country.
fn wanted_hz(s: &AppState) -> Option<u32> {
    let g = s.v1.lock();
    if g.prefs.flicker_by_user {
        return None;
    }
    g.prefs
        .country
        .as_deref()
        .and_then(dtt_core::mains::mains_hz)
}

/// Brings the recorder's anti-flicker to the country's mains. `false` while recorderd does not
/// answer (call again); `true` when done or nothing to do.
pub fn apply(s: &AppState) -> bool {
    let Some(hz) = wanted_hz(s) else {
        return true;
    };
    if let Some(r) = recorder::of(s) {
        let values = match recorder::settings_get(r) {
            Ok((_, v)) => v,
            Err(_) => return false,
        };
        let want = hz.to_string();
        match values.get(RECORDERD_ID).and_then(Value::as_str) {
            None => return true,
            Some(v) if v == want => return true,
            Some(_) => {}
        }
        let mut m = Map::new();
        m.insert(RECORDERD_ID.into(), json!(want));
        match recorder::settings_patch(r, m, BY) {
            Ok(_) => log(&format!("anti-flicker {hz} Hz for the phone's country")),
            Err(e) => {
                log(&format!("anti-flicker: {}", e.message));
                return false;
            }
        }
        return true;
    }
    let Some(st) = s.settings.iter().find(|st| st.prop == CARDV_ID) else {
        return true;
    };
    let want = format!("{hz}HZ");
    let key = format!("Camera.Menu.{}", st.store);
    if s.dev.nv_get(0, &key).is_ok_and(|v| v.trim() == want) {
        return true;
    }
    if let Err(e) = s.dev.nv_set(0, &key, &want) {
        log(&format!("anti-flicker: nvconf: {e}"));
        return true;
    }
    if let Err(e) = s.dev.fifo(&format!("MenuSet {CARDV_ID}={want}")) {
        log(&format!("anti-flicker: MenuSet: {e}"));
    }
    log(&format!("anti-flicker {want} for the phone's country"));
    true
}

/// A client changed the anti-flicker to `new` (from `old`): from now on it is theirs.
pub fn chosen(s: &AppState, old: Option<&str>, new: &str) {
    if old == Some(new) {
        return;
    }
    let mut g = s.v1.lock();
    if g.prefs.flicker_by_user {
        return;
    }
    g.prefs.flicker_by_user = true;
    drop(g);
    s.v1.save_prefs();
    log("anti-flicker chosen in the settings: the phone's country no longer sets it");
}
