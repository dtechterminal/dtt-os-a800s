//! Phase 1 stopgap on the stock firmware with the 350d autorun (PLAN §11 S1 and S2), run by
//! `stopgap/autorun_dtt_net.sh` at every boot when `/mnt/mmc/dtt-net/ENABLE` exists.
//!
//! Fail-safe: every precondition is checked first, and on any doubt the step is skipped with
//! the reason in the log and nothing is changed. Nothing is written to flash: S2 edits one line
//! of `config.txt` on the SD card (350d imports it at boot), S1 loads rules into the running
//! kernel (gone at power-off, so a bad rule cannot outlive a reboot).
//!
//! What depends on Phase 0 (docs/PHASE0.md step 7, `phase0-host net`):
//! - S1 needs `/proc/net/ip_tables_names` (netfilter in the kernel) and an `iptables-restore`
//!   on the camera. Firmware 2.2.31ww ships no iptables tool and no netfilter module, so S1
//!   stays skipped unless Phase 0 finds netfilter built in *and* the owner provides a static
//!   `iptables-restore`/`iptables-save` in `dtt-net/bin/` (GPL-2.0: needs an owner licence
//!   decision; netd does not ship one).
//! - S2 needs the 350d `ApkAp.sh` to be one of [`KNOWN_APKAP`] (checked offline in the two
//!   350d 2.2.31ww builds) and a `config.txt` on the card.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::caps::NetfilterCaps;
use crate::firewall::{self, Policy, Role};
use crate::passphrase::{self, Passphrase};
use crate::sys::{Cmd, Sys};

/// sha256 of `/customer/wifi/ApkAp.sh` in the 350d builds whose `start_ap` takes the AP
/// passphrase from `config.txt` `wifi_ap_pass` (falls back to `12345678`), and builds the
/// hotspot on `wlan0`. Evidence: docs/PHASE0.md E9.
pub const KNOWN_APKAP: [(&str, &str); 2] = [
    (
        "c4c4d5602ac8c2ee210edb2ec3358cb9523afe0c7c8cc21d761f6ea2f5721a66",
        "350d 2.2.31ww of 24 Aug 2026 (PackTime 20260824145138)",
    ),
    (
        "fe44c1b914f7557a6d91dd849b375674752b8004ced4932d14a92a9d523fd29d",
        "350d 2.2.31ww of 21 Aug 2026 (PackTime 20260821121436)",
    ),
];
pub const APKAP: &str = "/customer/wifi/ApkAp.sh";
pub const CFG_COMMON: &str = "/customer/scripts/cfg_common.sh";
/// Written by `ApkAp.sh` at each AP start.
pub const RUNNING_HOSTAPD_CONF: &str = "/tmp/hostapd.conf";
pub const KEY: &str = "wifi_ap_pass";

#[derive(Debug, Clone)]
pub struct StopgapConfig {
    /// SD card root (`/mnt/mmc`).
    pub sd: PathBuf,
    /// `<sd>/dtt-net`: ENABLE, ROTATE, bin/, backups.
    pub dir: PathBuf,
    /// Where the passphrase is kept (`/data/dtt-net` when writable, else `<dir>/data`).
    pub data_dir: PathBuf,
    pub iface: String,
    pub camweb_port: u16,
    /// Tools on the FAT card may not be executable: they are copied here first.
    pub tmp_bin: PathBuf,
    /// `(sha256 of ApkAp.sh, build name)` accepted; [`KNOWN_APKAP`] (tests use their own).
    pub known: Vec<(String, String)>,
}

impl StopgapConfig {
    pub fn new(sd: &Path, data_dir: &Path) -> StopgapConfig {
        StopgapConfig {
            sd: sd.to_path_buf(),
            dir: sd.join("dtt-net"),
            data_dir: data_dir.to_path_buf(),
            iface: "wlan0".into(),
            camweb_port: 8080,
            tmp_bin: "/tmp/dtt-net-bin".into(),
            known: KNOWN_APKAP
                .iter()
                .map(|(h, n)| ((*h).to_string(), (*n).to_string()))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", content = "detail", rename_all = "snake_case")]
pub enum Outcome {
    /// Changed something now.
    Applied(String),
    /// Already in effect; nothing changed.
    Active(String),
    /// Done on the card, takes effect at the next power-up.
    Pending(String),
    /// A precondition failed; nothing changed.
    Skipped(String),
    /// Tried and failed; the previous state was kept or restored.
    Failed(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub s1: Outcome,
    pub s2: Outcome,
    pub log: Vec<String>,
}

/// The per-camera passphrase record of the stopgap.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    v: u32,
    passphrase: String,
    generation: u64,
}

pub fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// `key=value` of the first matching line (350d reads it with `sed … | head -1`).
pub fn config_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_end_matches('\r').trim().to_string())
    })
}

/// `config.txt` with exactly one `key=value` line: the first match is replaced, later ones
/// dropped (350d's import takes the last, its runtime lookup the first), or one is appended.
/// Line endings are kept.
pub fn config_with(text: &str, key: &str, value: &str) -> String {
    let crlf = text.contains("\r\n");
    let nl = if crlf { "\r\n" } else { "\n" };
    let mut out = String::new();
    let mut done = false;
    for l in text.split_inclusive('\n') {
        let is_key = l.split_once('=').is_some_and(|(k, _)| k.trim() == key);
        if is_key {
            if !done {
                out += &format!("{key}={value}{nl}");
                done = true;
            }
            continue;
        }
        out += l;
    }
    if !done {
        if !out.is_empty() && !out.ends_with('\n') {
            out += nl;
        }
        out += &format!("{key}={value}{nl}");
    }
    out
}

/// Options from the ENABLE file (`s1=off`, `s2=off`).
#[derive(Debug, Clone, Copy)]
struct Opts {
    s1: bool,
    s2: bool,
}

fn opts(text: &str, log: &mut Vec<String>) -> Opts {
    let mut o = Opts { s1: true, s2: true };
    for l in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        match l.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
            Some(("s1", "off")) => o.s1 = false,
            Some(("s2", "off")) => o.s2 = false,
            Some(("s1" | "s2", "on")) => {}
            _ => log.push(format!("ENABLE: ignored line {l:?}")),
        }
    }
    o
}

/// Checks the firmware fingerprint. `Err` is the reason to skip.
fn known_firmware(sys: &dyn Sys, known: &[(String, String)]) -> Result<String, String> {
    if !sys.exists(Path::new(CFG_COMMON)) {
        return Err(format!("{CFG_COMMON} missing: not the 350d firmware"));
    }
    let bin = sys
        .read(Path::new(APKAP))
        .map_err(|e| format!("{APKAP}: {e}"))?;
    let h = sha256_hex(&bin);
    known
        .iter()
        .find(|(k, _)| *k == h)
        .map(|(_, name)| name.clone())
        .ok_or_else(|| format!("{APKAP} sha256 {h} is not a known 350d build"))
}

/// Runs both steps. Never panics on camera input.
pub fn run(sys: &dyn Sys, c: &StopgapConfig) -> Report {
    let mut log = Vec::new();
    let enable = c.dir.join("ENABLE");
    let Ok(en) = sys.read_string(&enable) else {
        let why = format!("{} missing: the stopgap is disabled", enable.display());
        return Report {
            s1: Outcome::Skipped(why.clone()),
            s2: Outcome::Skipped(why),
            log,
        };
    };
    let o = opts(&en, &mut log);
    let fw = known_firmware(sys, &c.known);
    match &fw {
        Ok(name) => log.push(format!("firmware: {name}")),
        Err(e) => log.push(format!("firmware: {e}")),
    }
    let cfg_path = c.sd.join("config.txt");
    let cfg = sys.read_string(&cfg_path).ok();
    let s2 = match (&fw, o.s2) {
        (_, false) => Outcome::Skipped("s2=off in ENABLE".into()),
        (Err(e), _) => Outcome::Skipped(e.clone()),
        (Ok(_), true) => s2(sys, c, cfg.as_deref(), &mut log),
    };
    let s1 = match (&fw, o.s1) {
        (_, false) => Outcome::Skipped("s1=off in ENABLE".into()),
        (Err(e), _) => Outcome::Skipped(e.clone()),
        (Ok(_), true) => s1(sys, c, cfg.as_deref().unwrap_or(""), &mut log),
    };
    Report { s1, s2, log }
}

/// Loads or makes the per-camera passphrase, honouring a ROTATE flag. Saved before use.
fn passphrase(
    sys: &dyn Sys,
    c: &StopgapConfig,
    in_cfg: Option<&str>,
    log: &mut Vec<String>,
) -> Result<Passphrase, String> {
    let path = c.data_dir.join("hotspot.json");
    let saved: Option<Saved> = sys
        .read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(|s: &Saved| s.v == 1 && passphrase::is_valid(&s.passphrase));
    let rotate_flag = c.dir.join("ROTATE");
    let rotate = sys.exists(&rotate_flag);
    if rotate {
        // Clear the flag first: a flag that cannot be cleared would rotate at every boot.
        let done = c.dir.join("ROTATE.done");
        if sys.rename(&rotate_flag, &done).is_err() && sys.remove(&rotate_flag).is_err() {
            return Err("ROTATE present but cannot be cleared; not rotating".into());
        }
    }
    let (p, generation) = match (&saved, rotate) {
        (Some(s), false) => return Ok(Passphrase::parse(&s.passphrase).expect("validated")),
        (Some(s), true) => (
            Passphrase::new(sys).map_err(|e| e.to_string())?,
            s.generation + 1,
        ),
        (None, _) => match in_cfg.and_then(Passphrase::parse) {
            // The record was lost but the card still has our passphrase: keep it.
            Some(p) if !rotate => (p, 1),
            _ => (Passphrase::new(sys).map_err(|e| e.to_string())?, 1),
        },
    };
    let rec = Saved {
        v: 1,
        passphrase: p.as_str().to_string(),
        generation,
    };
    let data = serde_json::to_vec(&rec).map_err(|e| e.to_string())?;
    let _ = sys.create_dir_all(&c.data_dir, 0o700);
    sys.write_atomic(&path, &data, 0o600)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    log.push(format!(
        "S2: passphrase generation {generation} saved in {}{}",
        path.display(),
        if rotate { " (rotated by ROTATE)" } else { "" }
    ));
    Ok(p)
}

fn s2(sys: &dyn Sys, c: &StopgapConfig, cfg: Option<&str>, log: &mut Vec<String>) -> Outcome {
    let cfg_path = c.sd.join("config.txt");
    let Some(cfg) = cfg else {
        return Outcome::Skipped(
            "no config.txt on the card: 350d then forces the stock passphrase 12345678; create config.txt first".into(),
        );
    };
    match config_value(cfg, "wifi_mode").as_deref() {
        None | Some("") | Some("AP" | "ap") => {}
        Some(m) => {
            return Outcome::Skipped(format!(
                "wifi_mode={m} in config.txt: the camera is not a hotspot"
            ));
        }
    }
    let current = config_value(cfg, KEY);
    let p = match passphrase(sys, c, current.as_deref(), log) {
        Ok(p) => p,
        Err(e) => return Outcome::Failed(format!("{e}; config.txt unchanged")),
    };
    if current.as_deref() == Some(p.as_str()) {
        let running = sys
            .read_string(Path::new(RUNNING_HOSTAPD_CONF))
            .ok()
            .and_then(|t| config_value(&t, "wpa_passphrase"));
        return match running {
            Some(r) if r == p.as_str() => {
                Outcome::Active("the hotspot runs with the per-camera passphrase".into())
            }
            Some(_) => Outcome::Pending(
                "in config.txt; the running hotspot changes at the next power-up".into(),
            ),
            None => Outcome::Pending("in config.txt; the hotspot has not started yet".into()),
        };
    }
    let backup = c.dir.join("config.txt.before-dtt");
    if !sys.exists(&backup) && sys.write_atomic(&backup, cfg.as_bytes(), 0o644).is_err() {
        return Outcome::Failed(format!(
            "cannot write {}; config.txt unchanged",
            backup.display()
        ));
    }
    let new = config_with(cfg, KEY, p.as_str());
    if let Err(e) = sys.write_atomic(&cfg_path, new.as_bytes(), 0o644) {
        return Outcome::Failed(format!("config.txt not written ({e}); unchanged"));
    }
    match sys.read_string(&cfg_path) {
        Ok(t) if config_value(&t, KEY).as_deref() == Some(p.as_str()) => Outcome::Applied(
            "per-camera passphrase written to config.txt; the hotspot uses it from the next power-up".into(),
        ),
        _ => Outcome::Failed("config.txt did not read back as written".into()),
    }
}

/// Copies a tool from the FAT card to `tmp_bin` so it can be executed.
fn runnable(sys: &dyn Sys, c: &StopgapConfig, p: &Option<PathBuf>) -> Option<PathBuf> {
    let p = p.as_ref()?;
    if !p.starts_with(&c.sd) {
        return Some(p.clone());
    }
    let dst = c.tmp_bin.join(p.file_name()?);
    let data = sys.read(p).ok()?;
    sys.create_dir_all(&c.tmp_bin, 0o700).ok()?;
    sys.write_atomic(&dst, &data, 0o755).ok()?;
    Some(dst)
}

fn s1(sys: &dyn Sys, c: &StopgapConfig, cfg: &str, log: &mut Vec<String>) -> Outcome {
    let mut nf = NetfilterCaps::detect(sys, &[c.dir.join("bin")]);
    if !nf.ip_tables {
        return Outcome::Skipped("no netfilter: /proc/net/ip_tables_names missing (PHASE0)".into());
    }
    if nf.iptables_restore.is_none() || nf.iptables_save.is_none() {
        return Outcome::Skipped(
            "no iptables-restore/iptables-save on the camera or in dtt-net/bin/ (PHASE0)".into(),
        );
    }
    nf.iptables_restore = runnable(sys, c, &nf.iptables_restore);
    nf.iptables_save = runnable(sys, c, &nf.iptables_save);
    nf.ip6tables_restore = runnable(sys, c, &nf.ip6tables_restore);
    nf.ip6tables_save = runnable(sys, c, &nf.ip6tables_save);
    let (Some(_), Some(save)) = (&nf.iptables_restore, &nf.iptables_save) else {
        return Outcome::Skipped("could not copy the iptables tools to /tmp".into());
    };
    let mut extra = Vec::new();
    for (key, port, name) in [
        ("telnet", 23, "telnet"),
        ("ftpd", 21, "FTP (write access to /)"),
    ] {
        if config_value(cfg, key).as_deref() == Some("1") {
            log.push(format!(
                "S1: WARNING {key}=1 in config.txt: {name} on port {port} stays reachable on the hotspot"
            ));
            extra.push((port, format!("{key}=1 in config.txt")));
        }
    }
    let policy = Policy {
        ifaces: vec![(c.iface.clone(), Role::Either)],
        camweb_port: c.camweb_port,
        conntrack: nf.conntrack,
        serve_dns: false,
        mdns: false,
        extra_tcp: extra,
    };
    let current = match sys.run(&Cmd::new(save.display().to_string()).args(["-t", "filter"])) {
        Ok(o) if o.ok() => o.text(),
        Ok(o) => return Outcome::Skipped(format!("iptables-save failed: {}", o.err_text())),
        Err(e) => return Outcome::Skipped(format!("iptables-save: {e}")),
    };
    let foreign = firewall::foreign_rules(&current, &policy);
    if !foreign.is_empty() {
        return Outcome::Skipped(format!(
            "the filter table already has {} rule(s) netd did not write; leaving it alone",
            foreign.len()
        ));
    }
    if firewall::installed(&current, &policy) {
        return Outcome::Active("rules already in place".into());
    }
    match firewall::apply(sys, &nf, &policy) {
        firewall::Status::Applied { v6 } => Outcome::Applied(format!(
            "on {}: only tcp {}{} and DHCP accepted; IPv6: {}",
            c.iface,
            c.camweb_port,
            policy
                .extra_tcp
                .iter()
                .map(|(p, _)| format!(", tcp {p}"))
                .collect::<String>(),
            serde_json::to_string(&v6).unwrap_or_default()
        )),
        firewall::Status::Unavailable { reason } => Outcome::Skipped(reason),
        firewall::Status::Failed { reason } => Outcome::Failed(reason),
        firewall::Status::NotApplied => Outcome::Failed("not applied".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_edit() {
        assert_eq!(config_with("", KEY, "x"), "wifi_ap_pass=x\n");
        assert_eq!(config_with("a=1", KEY, "x"), "a=1\nwifi_ap_pass=x\n");
        assert_eq!(
            config_with(
                "a=1\r\n wifi_ap_pass = 12345678\r\nb=2\r\nwifi_ap_pass=dup\r\n",
                KEY,
                "x"
            ),
            "a=1\r\nwifi_ap_pass=x\r\nb=2\r\n"
        );
        assert_eq!(
            config_with("# wifi_ap_pass=no\n", KEY, "x"),
            "# wifi_ap_pass=no\nwifi_ap_pass=x\n"
        );
        assert_eq!(
            config_value(" wifi_ap_pass = abc \r\nwifi_ap_pass=2", KEY).as_deref(),
            Some("abc")
        );
        assert_eq!(config_value("#wifi_ap_pass=abc", KEY), None);
    }
}
