//! netd's persistent state (`<data>/state.json`, mode 0600, atomic writes): the fixed BSSID,
//! the current hotspot passphrase and its generation, the home network and the mode.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::identity::{self, Mac};
use crate::passphrase::{self, Passphrase};
use crate::supplicant::HomeNetwork;
use crate::sys::Sys;

/// Which links netd runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Hotspot; home Wi-Fi too when the driver can run both at once.
    #[default]
    Hotspot,
    /// Home Wi-Fi only (single-interface drivers): the hotspot is down.
    Home,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct State {
    pub v: u32,
    pub bssid: String,
    pub passphrase: String,
    /// Starts at 1; +1 on every rotation.
    pub generation: u64,
    #[serde(default)]
    pub home: Option<HomeNetwork>,
    #[serde(default)]
    pub mode: Mode,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("bssid", &self.bssid)
            .field("generation", &self.generation)
            .field("home", &self.home)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl State {
    pub fn bssid(&self) -> Mac {
        self.bssid.parse().expect("validated at load")
    }

    pub fn passphrase(&self) -> Passphrase {
        Passphrase::parse(&self.passphrase).expect("validated at load")
    }

    fn valid(&self) -> bool {
        self.v == 1
            && self.bssid.parse::<Mac>().is_ok_and(|m| m.is_usable())
            && passphrase::is_valid(&self.passphrase)
            && self.generation >= 1
            && self
                .home
                .as_ref()
                .is_none_or(|h| HomeNetwork::new(&h.ssid, &h.passphrase).is_ok())
    }
}

/// Outcome of [`load_or_init`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Loaded,
    /// First start: new BSSID record and passphrase.
    Created,
    /// The file was unreadable or invalid; it was kept as `state.json.corrupt` and a new state
    /// was made (paired phones must pair again; the hotspot still never runs open).
    Replaced,
}

pub fn save(sys: &dyn Sys, path: &Path, st: &State) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(st).map_err(io::Error::other)?;
    sys.write_atomic(path, &data, 0o600)
}

/// Loads the state, or creates it (BSSID from `hw_mac` when usable) and saves it before
/// anything uses it, so a passphrase handed out is always on disk.
pub fn load_or_init(
    sys: &dyn Sys,
    path: &Path,
    hw_mac: Option<Mac>,
) -> io::Result<(State, Origin)> {
    let origin = match sys.read(path) {
        Ok(b) => match serde_json::from_slice::<State>(&b) {
            Ok(st) if st.valid() => return Ok((st, Origin::Loaded)),
            _ => {
                let bad = path.with_file_name("state.json.corrupt");
                let _ = sys.write_atomic(&bad, &b, 0o600);
                Origin::Replaced
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Origin::Created,
        Err(e) => return Err(e),
    };
    let st = State {
        v: 1,
        bssid: identity::first_bssid(sys, hw_mac)?.to_string(),
        passphrase: Passphrase::new(sys)?.as_str().to_string(),
        generation: 1,
        home: None,
        mode: Mode::Hotspot,
    };
    save(sys, path, &st)?;
    Ok((st, origin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeSys;

    #[test]
    fn create_load_and_corrupt() {
        let sys = FakeSys::new();
        let p = Path::new("/data/netd/state.json");
        let hw: Mac = "00:00:5e:00:53:2c".parse().unwrap();
        let (a, o) = load_or_init(&sys, p, Some(hw)).unwrap();
        assert_eq!(o, Origin::Created);
        assert_eq!(a.bssid(), hw);
        assert_eq!(sys.mode(p), Some(0o600));
        assert!(!format!("{a:?}").contains(&a.passphrase));
        // a different MAC later does not move the BSSID
        let (b, o) = load_or_init(&sys, p, Some("02:00:00:00:00:01".parse().unwrap())).unwrap();
        assert_eq!(
            (o, b.bssid(), b.passphrase.clone()),
            (Origin::Loaded, hw, a.passphrase.clone())
        );
        sys.put(p, "{\"v\":1,\"bssid\":\"00:00:5e:00:53:2c\",\"passphrase\":\"12345678\",\"generation\":1}");
        let (c, o) = load_or_init(&sys, p, Some(hw)).unwrap();
        assert_eq!(o, Origin::Replaced);
        assert_ne!(c.passphrase, "12345678");
        assert!(sys.get("/data/netd/state.json.corrupt").is_some());
    }
}
