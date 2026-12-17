//! config.txt on the SD card, read at boot by the 350d custom firmware
//! (Wi-Fi AP/STA, telnet, ftp, time sync). camweb edits it in place and keeps
//! comments, ordering and unknown keys.

use std::collections::{BTreeMap, HashSet};
use std::io::Write as _;
use std::path::Path;

use crate::sys::path_err;

/// Known keys, shown as a form in the UI.
pub const KNOWN_KEYS: [&str; 16] = [
    "wifi_mode",
    "wifi_ap_ssid",
    "wifi_ap_pass",
    "wifi_ap_band",
    "wifi_sta_ssid",
    "wifi_sta_pass",
    "wifi_sta_band",
    "wifi_sta_ip",
    "wifi_sta_gateway",
    "wifi_sta_freq_list",
    "wifi_sta_time_sync",
    "gps_time_sync",
    "timezone",
    "telnet",
    "ftpd",
    "camweb_password",
];

/// `^[a-z][a-z0-9_]{0,40}$`.
pub fn valid_key(k: &str) -> bool {
    let b = k.as_bytes();
    !b.is_empty()
        && b.len() <= 41
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

#[derive(Clone, Debug, Default)]
pub struct ConfigLine {
    pub raw: String,
    pub key: String,
    pub value: String,
    /// Including the whitespace before '#'.
    pub comment: String,
}

pub fn parse(s: &str) -> Vec<ConfigLine> {
    let s = s.replace("\r\n", "\n");
    s.trim_end_matches('\n')
        .split('\n')
        .map(|raw| {
            let mut l = ConfigLine {
                raw: raw.to_string(),
                ..Default::default()
            };
            let mut body = raw;
            if let Some(i) = body.find('#') {
                // keep whitespace before '#' with the comment
                let j = body[..i].trim_end_matches([' ', '\t']).len();
                l.comment = body[j..].to_string();
                body = &body[..j];
            }
            if let Some((k, v)) = body.split_once('=') {
                let k = k.trim();
                if valid_key(k) {
                    l.key = k.to_string();
                    l.value = v.trim().to_string();
                }
            }
            l
        })
        .collect()
}

/// key -> value (a later line wins).
pub fn values(lines: &[ConfigLine]) -> BTreeMap<String, String> {
    lines
        .iter()
        .filter(|l| !l.key.is_empty())
        .map(|l| (l.key.clone(), l.value.clone()))
        .collect()
}

fn valid_value(v: &str) -> bool {
    v.len() <= 128 && !v.contains(['\n', '\r', '#'])
}

/// Applies updates (an empty value removes the key). Keys not yet in the
/// file are appended: known keys in their form order, then the rest sorted.
pub fn update(s: &str, updates: &BTreeMap<String, String>) -> Result<String, String> {
    for (k, v) in updates {
        if !valid_key(k) {
            return Err(format!("invalid key {k}"));
        }
        if !valid_value(v) {
            return Err(format!("invalid value for {k}"));
        }
    }
    let mut done: HashSet<&str> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let lines = parse(s);
    for l in &lines {
        if l.key.is_empty() {
            out.push(l.raw.clone());
            continue;
        }
        let Some(v) = updates.get(&l.key) else {
            out.push(l.raw.clone());
            continue;
        };
        if done.contains(l.key.as_str()) || v.is_empty() {
            done.insert(&l.key);
            continue; // drop duplicates / removed keys
        }
        done.insert(&l.key);
        out.push(format!("{}={v}{}", l.key, l.comment));
    }
    for k in KNOWN_KEYS {
        // stable order for new keys
        if let Some(v) = updates.get(k)
            && !done.contains(k)
            && !v.is_empty()
        {
            out.push(format!("{k}={v}"));
            done.insert(k);
        }
    }
    for (k, v) in updates {
        if !done.contains(k.as_str()) && !v.is_empty() {
            out.push(format!("{k}={v}"));
        }
    }
    Ok(out.join("\n") + "\n")
}

/// Writes via a temp file, fsync and rename (works on FAT).
pub fn write_file_atomic(name: &Path, data: &[u8]) -> Result<(), String> {
    let dir = name.parent().unwrap_or(Path::new("."));
    let base = name
        .file_name()
        .map(|b| b.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".camweb-{base}.tmp"));
    let mut f = std::fs::File::create(&tmp).map_err(|e| path_err("open", &tmp, &e))?;
    f.write_all(data).map_err(|e| path_err("write", &tmp, &e))?;
    let _ = f.sync_all();
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, name) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "rename {} {}: {}",
            tmp.display(),
            name.display(),
            crate::sys::go_errno(&e)
        ));
    }
    Ok(())
}
