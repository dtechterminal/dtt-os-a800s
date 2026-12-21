//! Redaction for diagnostics (docs/DIAGNOSTICS.md): the one set of rules the camera (the
//! supervisor's log store, camweb's `GET /api/v1/diagnostics`) and the app ("Report a problem")
//! apply before anything can leave the device. Reports end up in public GitHub issues, so when
//! a rule is unsure it removes.
//!
//! What goes, in text (log lines, one line at a time) and in JSON (by key, then every string
//! value as text):
//!
//! - **Location.** NMEA sentences keep their time, fix, speed and course; the latitude and
//!   longitude fields (and their hemisphere letters) are emptied. The A800S GPS log lines
//!   (`ts,A,lat,lon,…`) lose fields 3 and 4. Values of location keys (`lat`, `lon`, `lng`,
//!   `latitude`, `longitude`, `coordinates`, …, also `home_lat` and `lat_e7`) become `[gps]`.
//!   Any other pair of decimal numbers that reads as a coordinate (degrees with at least three
//!   decimals after a comma, four after a space, or NMEA `ddmm.mmmm`) becomes `[gps],[gps]`.
//!   Fewer decimals than that is a kilometre or more: rounded away already. The speed-camera
//!   id in speedcamd's older `passed camera ID (closest N m)` lines becomes `[gps]` too: the
//!   published list turns it into a position.
//! - **Secrets.** Values of keys that name a secret (`passphrase`, `password`, `psk`, `secret`,
//!   `token`, `hmac`, `*_key`, `cookie`, `session`, `signature`, …) become `[redacted]`; PEM
//!   private-key blocks become `[private key]`; and every *known* secret the caller passes in
//!   ([`Redactor::add_secret`], [`Redactor::learn_config`]: the hotspot and home-network
//!   passphrases and names, the lab network) is replaced wherever it appears, whatever the
//!   context, by `[secret]`.
//! - **Networks.** Values of SSID keys become `[ssid]` (also `SSID 'name'` without `=`). MAC
//!   addresses keep their OUI only (`a4:5e:60:xx:xx:xx`); so do values of `mac`/`bssid` keys.
//! - **Identity.** Values of `serial`, `serialno`, `imei`, `imsi`, `iccid`, `msisdn`, `phone`,
//!   `email`, `username`, `account`, `hostname`, `camera_id`, `android_id` and Bluetooth/device
//!   name keys become `[id]`; e-mail addresses `[email]`; `+`-prefixed phone numbers `[phone]`;
//!   Luhn-valid 15-digit numbers (IMEIs) `[imei]`; 4-8 digit pairing codes after a `code` key
//!   `[code]`.
//!
//! What stays: times, uptimes, speeds, headings, sizes, versions, hashes, error codes, service
//! names, clip names (they carry time, not place), and coordinates with too few decimals to
//! find a house. The rules are idempotent: redacting twice gives the same text.
//!
//! The allow-list side lives with the callers: the diagnostics bundle and the app's report put
//! in only fields they name (versions, states, counters), and settings only of enumerated,
//! boolean or numeric types. Free text that reaches this module is treated as untrusted.

use serde_json::Value;

/// A secret value.
pub const SECRET: &str = "[redacted]";
/// A value the caller named as secret ([`Redactor::add_secret`]).
pub const KNOWN: &str = "[secret]";
/// A coordinate.
pub const GPS: &str = "[gps]";
/// A Wi-Fi network name.
pub const SSID: &str = "[ssid]";
/// An identifier of a person or a device.
pub const ID: &str = "[id]";
/// An e-mail address.
pub const EMAIL: &str = "[email]";
/// A phone number.
pub const PHONE: &str = "[phone]";
/// A 15-digit Luhn-valid number (IMEI).
pub const IMEI: &str = "[imei]";
/// A pairing or sign-in code.
pub const CODE: &str = "[code]";
/// A PEM private-key block.
pub const PRIVATE_KEY: &str = "[private key]";
/// The masked part of a MAC address.
const MAC_MASK: &str = "xx:xx:xx";

/// Known secrets shorter than this are ignored: a home network called "home" or "car" would
/// otherwise blank every occurrence of a common word, and says nothing about anyone.
pub const MIN_SECRET_LEN: usize = 6;

/// What a key's value is, by the key's name ([`classify_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyClass {
    /// Not sensitive by name (string values are still redacted as text).
    Plain,
    /// A passphrase, key, token, cookie or signature.
    Secret,
    /// A Wi-Fi network name.
    Ssid,
    /// A coordinate.
    Location,
    /// A serial number, phone number, address or device name.
    Identity,
    /// A MAC address or BSSID (kept to its OUI).
    Mac,
    /// A pairing or sign-in code (only 4-8 digit values are removed).
    Code,
}

/// The words of a key: camelCase split, lower case, split on `_ - . space`.
fn key_tokens(key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in key.chars() {
        if c == '_' || c == '-' || c == '.' || c == ' ' || c == '/' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Classifies a key by its name (JSON keys, `key=value` and `key: value` in text).
pub fn classify_key(key: &str) -> KeyClass {
    let t = key_tokens(key);
    if t.is_empty() {
        return KeyClass::Plain;
    }
    let joined: String = t.concat();
    let has = |w: &str| t.iter().any(|x| x == w);
    let last = t.last().map(String::as_str).unwrap_or("");
    // Identifiers of keys are not keys: `key_id`, `Dtt-Key-Id`, `release_key_id`, `kid`.
    if (last == "id" || last == "ids") && has("key") || joined == "kid" {
        return KeyClass::Plain;
    }
    if has("mac")
        || has("bssid")
        || has("macaddr")
        || has("hwaddr")
        || joined.contains("macaddress")
    {
        return KeyClass::Mac;
    }
    if t.iter().any(|x| x.contains("ssid")) {
        return KeyClass::Ssid;
    }
    const SECRET_SUBSTR: &[&str] = &[
        "passphrase",
        "password",
        "passwd",
        "secret",
        "privatekey",
        "apikey",
        "hmac",
        "credential",
        "authorization",
        "sessionid",
        "dttsession",
    ];
    const SECRET_WORDS: &[&str] = &[
        "psk",
        "pass",
        "pwd",
        "token",
        "pin",
        "cookie",
        "signature",
        "sig",
        "seed",
        "salt",
        "nonce",
        "sealed",
    ];
    if SECRET_SUBSTR.iter().any(|s| joined.contains(s))
        || SECRET_WORDS.iter().any(|w| has(w))
        || last == "key"
        || last == "keys"
    {
        return KeyClass::Secret;
    }
    const LOCATION_WORDS: &[&str] = &[
        "lat",
        "lon",
        "lng",
        "latitude",
        "longitude",
        "latlng",
        "latlon",
        "coordinates",
        "coords",
        "coord",
        "geo",
    ];
    if LOCATION_WORDS.iter().any(|w| has(w)) {
        return KeyClass::Location;
    }
    const ID_WORDS: &[&str] = &[
        "serial",
        "serialno",
        "serialnumber",
        "sn",
        "imei",
        "imsi",
        "iccid",
        "msisdn",
        "meid",
        "phone",
        "email",
        "mail",
        "username",
        "account",
        "owner",
        "hostname",
        "cid",
    ];
    if ID_WORDS.iter().any(|w| has(w))
        || joined.contains("serialno")
        || joined.contains("phonenumber")
        || joined == "cameraid"
        || joined == "androidid"
        || joined == "deviceid"
        || joined.ends_with("devicename")
        || joined.ends_with("btname")
        || joined.ends_with("bluetoothname")
        || joined.ends_with("carname")
    {
        return KeyClass::Identity;
    }
    if last == "code" && (t.len() == 1 || has("pairing") || has("check") || has("login")) {
        return KeyClass::Code;
    }
    KeyClass::Plain
}

/// The redaction rules plus the secrets one device knows (module docs).
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// Longest first, so a secret that contains another is replaced whole.
    secrets: Vec<String>,
}

impl Redactor {
    /// The rules alone, with no known secrets.
    pub fn new() -> Redactor {
        Redactor::default()
    }

    /// The rules plus these known secrets (shorter than [`MIN_SECRET_LEN`]: ignored).
    pub fn with_secrets<I, S>(secrets: I) -> Redactor
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut r = Redactor::new();
        for s in secrets {
            r.add_secret(s.as_ref());
        }
        r
    }

    /// Adds a value to replace wherever it appears.
    pub fn add_secret(&mut self, s: &str) {
        let s = s.trim();
        if s.chars().count() < MIN_SECRET_LEN || self.secrets.iter().any(|x| x == s) {
            return;
        }
        self.secrets.push(s.to_owned());
        self.secrets.sort_by_key(|x| std::cmp::Reverse(x.len()));
    }

    /// How many known secrets there are.
    pub fn secret_count(&self) -> usize {
        self.secrets.len()
    }

    /// Learns the secrets in a configuration file: a JSON document (every string under a
    /// secret, SSID or identity key) or `key=value` / `key="value"` / `key: value` lines
    /// (hostapd.conf, wpa_supplicant.conf, the lab's wifi.conf, netd's state).
    pub fn learn_config(&mut self, text: &str) {
        if let Ok(v) = serde_json::from_str::<Value>(text) {
            self.learn_json(&v, KeyClass::Plain);
            return;
        }
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some(i) = line.find(['=', ':']) else {
                continue;
            };
            let (k, v) = (line[..i].trim(), line[i + 1..].trim());
            let k = k.trim_matches(['"', '\'']);
            if matches!(
                classify_key(k),
                KeyClass::Secret | KeyClass::Ssid | KeyClass::Identity
            ) {
                let v = v.trim_end_matches([',', ';']).trim();
                let v = v
                    .strip_prefix('"')
                    .and_then(|x| x.strip_suffix('"'))
                    .or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
                    .unwrap_or(v);
                self.add_secret(v);
            }
        }
    }

    fn learn_json(&mut self, v: &Value, class: KeyClass) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    self.learn_json(x, classify_key(k));
                }
            }
            Value::Array(a) => a.iter().for_each(|x| self.learn_json(x, class)),
            Value::String(s)
                if matches!(
                    class,
                    KeyClass::Secret | KeyClass::Ssid | KeyClass::Identity
                ) =>
            {
                self.add_secret(s)
            }
            _ => {}
        }
    }

    /// Redacts text: log lines, command output, anything free-form.
    pub fn text(&self, s: &str) -> String {
        let s = self.known(s);
        let s = private_keys(&s);
        let mut out = String::with_capacity(s.len());
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&line_rules(line));
        }
        out
    }

    /// Redacts a JSON value in place: by key first, then every string as text. Keys that are
    /// known secrets are replaced too.
    pub fn json(&self, v: &mut Value) {
        match v {
            Value::Object(m) => {
                let old = std::mem::take(m);
                for (k, mut x) in old {
                    let class = if is_placeholder(&k) {
                        KeyClass::Plain
                    } else {
                        classify_key(&k)
                    };
                    match class {
                        KeyClass::Plain if is_track_key(&k) && is_point_list(&x) => {
                            x = Value::String(GPS.into())
                        }
                        KeyClass::Plain => self.json(&mut x),
                        c => self.apply_class(&mut x, c),
                    }
                    m.insert(self.known(&k), x);
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| self.json(x)),
            Value::String(s) => *s = self.text(s),
            _ => {}
        }
    }

    /// Redacts a JSON document given as text; text that is not JSON is redacted as text.
    /// Each line of a JSON-lines document is handled on its own.
    pub fn json_text(&self, s: &str) -> String {
        if let Ok(mut v) = serde_json::from_str::<Value>(s) {
            self.json(&mut v);
            return serde_json::to_string_pretty(&v).unwrap_or_default();
        }
        let mut out = String::with_capacity(s.len());
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&self.json_line(line));
        }
        out
    }

    /// One JSON-lines line, optionally after a prefix such as the activity log's hash
    /// (`<sha256 hex> <entry JSON>`).
    pub fn json_line(&self, line: &str) -> String {
        let start = line.find('{');
        if let Some(i) = start
            && let Ok(mut v) = serde_json::from_str::<Value>(&line[i..])
        {
            self.json(&mut v);
            return format!(
                "{}{}",
                self.text(&line[..i]),
                serde_json::to_string(&v).unwrap_or_default()
            );
        }
        self.text(line)
    }

    fn apply_class(&self, v: &mut Value, class: KeyClass) {
        match (class, &*v) {
            (_, Value::Null) | (_, Value::Bool(_)) => {}
            (KeyClass::Secret, _) => *v = Value::String(SECRET.into()),
            (KeyClass::Identity, _) => *v = Value::String(ID.into()),
            (KeyClass::Ssid, Value::String(_)) => *v = Value::String(SSID.into()),
            (KeyClass::Ssid, _) => self.json(v),
            (KeyClass::Location, Value::Object(_)) => self.json(v),
            (KeyClass::Location, Value::String(s)) if !looks_numeric(s) => {
                let t = self.text(s);
                *v = Value::String(t)
            }
            (KeyClass::Location, _) => *v = Value::String(GPS.into()),
            (KeyClass::Mac, Value::String(s)) => {
                let t = mac_rule(&self.known(s));
                *v = Value::String(t)
            }
            (KeyClass::Mac, _) => self.json(v),
            (KeyClass::Code, Value::String(s)) if is_code(s) => *v = Value::String(CODE.into()),
            (KeyClass::Code, Value::Number(n)) if is_code(&n.to_string()) => {
                *v = Value::String(CODE.into())
            }
            (KeyClass::Code, _) | (KeyClass::Plain, _) => self.json(v),
        }
    }

    /// Replaces the known secrets.
    fn known(&self, s: &str) -> String {
        let mut out = s.to_owned();
        for k in &self.secrets {
            if out.contains(k.as_str()) {
                out = out.replace(k.as_str(), KNOWN);
            }
        }
        out
    }
}

/// [`Redactor::text`] with no known secrets.
pub fn redact_text(s: &str) -> String {
    Redactor::new().text(s)
}

/// [`Redactor::json`] with no known secrets.
pub fn redact_json(v: &mut Value) {
    Redactor::new().json(v)
}

/// JSON keys that may hold a list of points (`track`, `points`, `route`, `path`, `polyline`).
fn is_track_key(k: &str) -> bool {
    key_tokens(k).iter().any(|t| {
        matches!(
            t.as_str(),
            "track" | "points" | "route" | "path" | "polyline"
        )
    })
}

/// `[[52.1, 13.1], …]`: an array of arrays of at least two numbers.
fn is_point_list(v: &Value) -> bool {
    v.as_array().is_some_and(|a| {
        !a.is_empty()
            && a.iter().all(|p| {
                p.as_array()
                    .is_some_and(|p| p.len() >= 2 && p.iter().all(Value::is_number))
            })
    })
}

fn looks_numeric(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'+' | b','))
        && s.bytes().any(|c| c.is_ascii_digit())
}

fn is_code(s: &str) -> bool {
    let s = s.trim();
    (4..=8).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit())
}

fn is_placeholder(v: &str) -> bool {
    v.starts_with('[') && v.ends_with(']')
}

// ------------------------------------------------------------------------------ text rules

/// The per-line rules, in order. Each works on ASCII boundaries only, so UTF-8 stays intact.
fn line_rules(line: &str) -> String {
    let s = passed_camera(line);
    let s = key_values(&s);
    let s = gps_log_line(&s);
    let s = nmea(&s);
    let s = emails(&s);
    let s = mac_rule(&s);
    let s = coordinate_pairs(&s);
    let s = phones(&s);
    imeis(&s)
}

/// `passed camera ID (closest N m)`, logged by speedcamd until December 2026: the id (free
/// text, so everything up to the last ` (closest`) becomes `[gps]`.
fn passed_camera(line: &str) -> String {
    const BEFORE: &str = "passed camera ";
    if let Some(i) = line.find(BEFORE) {
        let (head, rest) = line.split_at(i + BEFORE.len());
        if let Some(j) = rest.rfind(" (closest") {
            return [head, GPS, &rest[j..]].concat();
        }
    }
    line.to_owned()
}

/// PEM blocks whose label says PRIVATE KEY, through their END line (or the end of the text).
fn private_keys(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("-----BEGIN ") {
        let after = &rest[i + 11..];
        let label_end = after.find("-----").unwrap_or(after.len());
        let label = &after[..label_end];
        out.push_str(&rest[..i]);
        if !label.contains("PRIVATE KEY") || label.contains('\n') {
            out.push_str("-----BEGIN ");
            rest = after;
            continue;
        }
        out.push_str(PRIVATE_KEY);
        match after.find("-----END ") {
            Some(e) => {
                let tail = &after[e + 9..];
                let close = tail.find("-----").map_or(tail.len(), |c| c + 5);
                rest = &tail[close..];
            }
            None => rest = "",
        }
    }
    out.push_str(rest);
    out
}

fn is_key_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')
}

/// `key=value`, `key: value`, `"key": "value"`, `key="value"`, and for SSIDs and coordinates
/// also `key value`: the value of a sensitive key is replaced (module docs).
fn key_values(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        // A key starts with a letter or `_`, not inside another word.
        if !(b[i].is_ascii_alphabetic() || b[i] == b'_') || (i > 0 && is_key_byte(b[i - 1])) {
            i += 1;
            continue;
        }
        let ks = i;
        while i < b.len() && is_key_byte(b[i]) {
            i += 1;
        }
        let key = &line[ks..i];
        let class = classify_key(key.trim_end_matches(['.', '-']));
        if class == KeyClass::Plain || class == KeyClass::Mac {
            continue;
        }
        // Optional closing quote of a quoted key, spaces, a separator, spaces.
        let mut j = i;
        if j < b.len() && (b[j] == b'"' || b[j] == b'\'') && ks > 0 && b[ks - 1] == b[j] {
            j += 1;
        }
        let sp0 = j;
        while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
            j += 1;
        }
        let had_space = j > sp0;
        let mut sep = false;
        if j < b.len() && (b[j] == b'=' || b[j] == b':') {
            // Not `::` (paths, IPv6) and not `://` (URLs).
            if b.get(j + 1) == Some(&b':') || (b[j] == b':' && b.get(j + 1) == Some(&b'/')) {
                continue;
            }
            sep = true;
            j += 1;
            while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                j += 1;
            }
        }
        if j >= b.len() {
            break;
        }
        // The value: quoted, or a bare token.
        let (vs, ve, quoted) = if b[j] == b'"' || b[j] == b'\'' {
            let q = b[j];
            let mut k = j + 1;
            while k < b.len() && b[k] != q {
                if b[k] == b'\\' {
                    k += 1;
                }
                k += 1;
            }
            (j + 1, k.min(b.len()), true)
        } else {
            let mut k = j;
            while k < b.len()
                && !matches!(
                    b[k],
                    b' ' | b'\t' | b',' | b';' | b'&' | b')' | b'}' | b']' | b'"' | b'\''
                )
            {
                k += 1;
            }
            (j, k, false)
        };
        let value = &line[vs..ve];
        // `[redacted]` (already done) or `[...]` (a list): left alone.
        if value.is_empty() || value.starts_with('[') {
            i = ve;
            continue;
        }
        let replacement = match class {
            KeyClass::Secret if sep => Some(SECRET),
            KeyClass::Identity if sep => Some(ID),
            KeyClass::Ssid if sep || (had_space && quoted) => Some(SSID),
            KeyClass::Location if (sep || had_space) && looks_numeric(value) => {
                // `lat 52.52, lon 13.40`: one number.
                Some(GPS)
            }
            KeyClass::Code if (sep || had_space) && is_code(value) => Some(CODE),
            _ => None,
        };
        if let Some(r) = replacement {
            let ve = if class == KeyClass::Location && !quoted {
                // Only the number: `lat=52.1,lon=13.4` has the next key after the comma.
                vs + value
                    .bytes()
                    .take_while(|c| c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'+'))
                    .count()
            } else {
                ve
            };
            out.push_str(&line[copied..vs]);
            out.push_str(r);
            copied = ve;
            i = ve;
        } else {
            i = ve.max(i);
        }
    }
    out.push_str(&line[copied..]);
    out
}

/// The A800S GPS log (`ts,status,lat,lon,heading,speed,…`, API.md §8.6): fields 3 and 4.
fn gps_log_line(line: &str) -> String {
    let f: Vec<&str> = line.split(',').collect();
    let ts_ok = f.first().is_some_and(|t| {
        (1..=12).contains(&t.trim().len()) && t.trim().bytes().all(|c| c.is_ascii_digit())
    });
    if f.len() >= 6 && ts_ok && matches!(f[1].trim(), "A" | "V") {
        let mut g = f.clone();
        for x in &mut g[2..4] {
            if looks_numeric(x) {
                *x = GPS;
            }
        }
        return g.join(",");
    }
    line.to_owned()
}

/// `ddmm.mmmm` / `dddmm.mmmm`: NMEA latitude or longitude.
fn is_nmea_coord(f: &str) -> bool {
    let Some((int, frac)) = f.split_once('.') else {
        return false;
    };
    (3..=5).contains(&int.len())
        && !frac.is_empty()
        && int.bytes().all(|c| c.is_ascii_digit())
        && frac.bytes().all(|c| c.is_ascii_digit())
}

/// NMEA 0183 sentences (`$GPRMC`, `$GNGGA`, `$GPGLL`, …): coordinate fields and their
/// hemisphere letters are emptied; the checksum, now wrong, becomes `*--`.
fn nmea(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        let is_start = (b[i] == b'$' || b[i] == b'!')
            && b.len() >= i + 7
            && b[i + 1..i + 6].iter().all(|c| c.is_ascii_uppercase())
            && b[i + 6] == b',';
        if !is_start {
            i += 1;
            continue;
        }
        let mut e = i;
        while e < b.len() && !matches!(b[e], b'*' | b' ' | b'\t' | b'\r' | b'"' | b'\\') {
            e += 1;
        }
        let mut fields: Vec<&str> = line[i..e].split(',').collect();
        let mut changed = false;
        let mut k = 1;
        while k + 1 < fields.len() {
            if is_nmea_coord(fields[k]) && matches!(fields[k + 1], "N" | "S" | "E" | "W") {
                fields[k] = "";
                fields[k + 1] = "";
                changed = true;
                k += 2;
            } else {
                k += 1;
            }
        }
        if changed {
            out.push_str(&line[copied..i]);
            out.push_str(&fields.join(","));
            copied = e;
            if e + 2 < b.len() + 1 && b.get(e) == Some(&b'*') {
                let hex_end = (e + 1..(e + 3).min(b.len()))
                    .take_while(|&x| b[x].is_ascii_hexdigit())
                    .last()
                    .map_or(e + 1, |x| x + 1);
                out.push_str("*--");
                copied = hex_end;
            }
        }
        i = e.max(i + 1);
    }
    out.push_str(&line[copied..]);
    out
}

fn is_email_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')
}

/// `name@example.com` → `[email]`.
fn emails(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'@' || i < copied {
            i += 1;
            continue;
        }
        let mut s = i;
        while s > copied && is_email_local(b[s - 1]) {
            s -= 1;
        }
        let mut e = i + 1;
        while e < b.len() && is_domain(b[e]) {
            e += 1;
        }
        let domain = line[i + 1..e].trim_end_matches(['.', '-']);
        let e = i + 1 + domain.len();
        let tld_ok = domain.rsplit_once('.').is_some_and(|(h, t)| {
            !h.is_empty() && t.len() >= 2 && t.bytes().all(|c| c.is_ascii_alphabetic())
        });
        if s < i && tld_ok {
            out.push_str(&line[copied..s]);
            out.push_str(EMAIL);
            copied = e;
            i = e;
        } else {
            i += 1;
        }
    }
    out.push_str(&line[copied..]);
    out
}

/// MAC addresses (`aa:bb:cc:dd:ee:ff`, `AA-BB-…`) keep their OUI: `aa:bb:cc:xx:xx:xx`.
fn mac_rule(line: &str) -> String {
    let b = line.as_bytes();
    if b.len() < 17 {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i + 17 <= b.len() {
        let sep = b[i + 2];
        let shape = (sep == b':' || sep == b'-')
            && (0..6)
                .all(|k| b[i + 3 * k].is_ascii_hexdigit() && b[i + 3 * k + 1].is_ascii_hexdigit())
            && (0..5).all(|k| b[i + 3 * k + 2] == sep);
        let left_ok = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == sep);
        let right_ok =
            i + 17 == b.len() || !(b[i + 17].is_ascii_alphanumeric() || b[i + 17] == sep);
        if shape && left_ok && right_ok {
            out.push_str(&line[copied..i + 9]);
            if sep == b':' {
                out.push_str(MAC_MASK);
            } else {
                out.push_str("xx-xx-xx");
            }
            copied = i + 17;
            i += 17;
        } else {
            i += 1;
        }
    }
    out.push_str(&line[copied..]);
    out
}

/// A decimal number in a line: span and value, and its digits after the point.
struct Num {
    start: usize,
    end: usize,
    value: f64,
    int_digits: usize,
    frac_digits: usize,
}

fn numbers(line: &str) -> Vec<Num> {
    let b = line.as_bytes();
    let mut v = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let neg = b[i] == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit);
        if !(b[i].is_ascii_digit() || neg)
            || (i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.'))
        {
            i += 1;
            continue;
        }
        let s = i;
        if neg {
            i += 1;
        }
        let is_ = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let int_digits = i - is_;
        if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
            i += 1;
            let fs = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let frac_digits = i - fs;
            // `1.2.3` is a version, `-0.1246.csv` a number before an extension.
            let bad_end = i < b.len()
                && (b[i].is_ascii_alphabetic()
                    || (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)));
            if !bad_end && let Ok(value) = line[s..i].parse::<f64>() {
                v.push(Num {
                    start: s,
                    end: i,
                    value,
                    int_digits,
                    frac_digits,
                });
            }
        }
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
            i += 1;
        }
    }
    v
}

/// Degrees from a number that is degrees or NMEA `(d)ddmm.mmmm`; `None` if it is neither.
fn as_degrees(n: &Num, limit: f64) -> Option<f64> {
    if n.value.abs() <= limit {
        return Some(n.value.abs());
    }
    if (3..=5).contains(&n.int_digits) {
        let v = n.value.abs();
        let deg = (v / 100.0).floor();
        let min = v - deg * 100.0;
        if min < 60.0 && deg <= limit {
            return Some(deg);
        }
    }
    None
}

/// Two numbers next to each other that read as a coordinate (module docs) → `[gps]`.
fn coordinate_pairs(line: &str) -> String {
    let nums = numbers(line);
    if nums.len() < 2 {
        return line.to_owned();
    }
    let mut hit = vec![false; nums.len()];
    for k in 0..nums.len() - 1 {
        let (a, b) = (&nums[k], &nums[k + 1]);
        let gap = &line[a.end..b.start];
        if gap.is_empty()
            || gap.len() > 3
            || !gap
                .bytes()
                .all(|c| matches!(c, b',' | b' ' | b';' | b'_' | b'/' | b'\t'))
        {
            continue;
        }
        let tight = gap.bytes().any(|c| matches!(c, b',' | b';' | b'_' | b'/'));
        let need = if tight { 3 } else { 4 };
        if a.frac_digits < need || b.frac_digits < need {
            continue;
        }
        let latlon = as_degrees(a, 90.0).is_some() && as_degrees(b, 180.0).is_some();
        let lonlat = as_degrees(a, 180.0).is_some() && as_degrees(b, 90.0).is_some();
        if (latlon || lonlat) && !(a.value == 0.0 && b.value == 0.0) {
            hit[k] = true;
            hit[k + 1] = true;
        }
    }
    if !hit.contains(&true) {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    for (n, h) in nums.iter().zip(&hit) {
        if *h {
            out.push_str(&line[copied..n.start]);
            out.push_str(GPS);
            copied = n.end;
        }
    }
    out.push_str(&line[copied..]);
    out
}

/// `+49 151 2345 6789`, `+1-555-010-9999`: a `+`, then 8-15 digits with single spaces, dashes,
/// dots or brackets between them.
fn phones(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        let starts = b[i] == b'+'
            && b.get(i + 1).is_some_and(u8::is_ascii_digit)
            && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'+'));
        if !starts {
            i += 1;
            continue;
        }
        let mut k = i + 1;
        let mut digits = 0;
        let mut last_digit = k;
        while k < b.len() {
            if b[k].is_ascii_digit() {
                digits += 1;
                last_digit = k + 1;
                k += 1;
            } else if matches!(b[k], b' ' | b'-' | b'.' | b'(' | b')')
                && b.get(k + 1)
                    .is_some_and(|c| c.is_ascii_digit() || *c == b'(')
            {
                k += 1;
            } else {
                break;
            }
        }
        let clean_end = last_digit >= b.len() || !b[last_digit].is_ascii_alphanumeric();
        if (8..=15).contains(&digits) && clean_end {
            out.push_str(&line[copied..i]);
            out.push_str(PHONE);
            copied = last_digit;
            i = last_digit;
        } else {
            i += 1;
        }
    }
    out.push_str(&line[copied..]);
    out
}

fn luhn(d: &[u8]) -> bool {
    let mut sum = 0u32;
    for (k, c) in d.iter().rev().enumerate() {
        let mut x = u32::from(c - b'0');
        if k % 2 == 1 {
            x *= 2;
            if x > 9 {
                x -= 9;
            }
        }
        sum += x;
    }
    sum.is_multiple_of(10)
}

/// A run of exactly 15 digits that passes the Luhn check → `[imei]`.
fn imeis(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let s = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let left_ok = s == 0 || !(b[s - 1].is_ascii_alphanumeric() || b[s - 1] == b'.');
        let right_ok = i == b.len() || !(b[i].is_ascii_alphanumeric() || b[i] == b'.');
        if i - s == 15 && left_ok && right_ok && luhn(&b[s..i]) {
            out.push_str(&line[copied..s]);
            out.push_str(IMEI);
            copied = i;
        }
    }
    out.push_str(&line[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(s: &str) -> String {
        let out = redact_text(s);
        assert_eq!(redact_text(&out), out, "not idempotent for {s:?}");
        out
    }

    /// The ids of a published list are places: older speedcamd lines lose them, whatever the
    /// list's ids look like. Today's line has none and stays whole.
    #[test]
    fn passed_speed_cameras_lose_their_id() {
        for id in [
            "3f9c0a77d1e24b58",
            "osm_node/123456789",
            "#17",
            "A 100, km 12 (closest exit)",
            "Straße 5",
        ] {
            assert_eq!(
                r(&format!(
                    "  4521.250 speedcamd: speedcamd: passed camera {id} (closest 12 m)"
                )),
                "  4521.250 speedcamd: speedcamd: passed camera [gps] (closest 12 m)"
            );
        }
        for keep in [
            "speedcamd: passed a speed_fixed camera (closest 12 m)",
            "I passed camera shops all day",
        ] {
            assert_eq!(r(keep), keep);
        }
    }

    #[test]
    fn keys_are_classified() {
        for k in [
            "passphrase",
            "wpa_passphrase",
            "Camera.Menu.WifiPasswd",
            "psk",
            "LAB_PSK",
            "api_key",
            "hmacKey",
            "private_key",
            "token",
            "Cookie",
            "dtt_session",
            "Dtt-Signature",
        ] {
            assert_eq!(classify_key(k), KeyClass::Secret, "{k}");
        }
        for k in ["ssid", "SSID", "LAB_SSID", "homeSsid", "essid"] {
            assert_eq!(classify_key(k), KeyClass::Ssid, "{k}");
        }
        for k in [
            "lat",
            "lon",
            "lng",
            "latitude",
            "Longitude",
            "home_lat",
            "lat_e7",
            "homeLat",
            "coordinates",
        ] {
            assert_eq!(classify_key(k), KeyClass::Location, "{k}");
        }
        for k in [
            "serial",
            "ro.serialno",
            "androidboot.serialno",
            "imei",
            "phone_number",
            "email",
            "camera_id",
            "hostname",
            "carBluetoothName",
            "device_name",
        ] {
            assert_eq!(classify_key(k), KeyClass::Identity, "{k}");
        }
        for k in ["mac", "bssid", "macAddress", "hwaddr"] {
            assert_eq!(classify_key(k), KeyClass::Mac, "{k}");
        }
        for k in ["code", "pairing_code", "check_code"] {
            assert_eq!(classify_key(k), KeyClass::Code, "{k}");
        }
        for k in [
            "latency_ms",
            "plate",
            "Dtt-Key-Id",
            "release_key_id",
            "kid",
            "keyframe",
            "error_code",
            "longest",
            "speed",
            "heading",
            "boot_id",
            "name",
            "uptime_s",
            "version",
            "sha256",
            "md5",
        ] {
            assert_eq!(classify_key(k), KeyClass::Plain, "{k}");
        }
    }

    #[test]
    fn nmea_keeps_time_speed_and_course() {
        let rmc = "$GPRMC,081836.00,A,5231.2004,N,01324.2972,E,23.45,084.4,181226,,,A*6C";
        assert_eq!(r(rmc), "$GPRMC,081836.00,A,,,,,23.45,084.4,181226,,,A*--");
        let gga =
            "cardv: gps $GNGGA,081836.00,3351.8467,S,15112.5932,E,1,08,0.9,45.6,M,21.0,M,,*47 ok";
        assert_eq!(
            r(gga),
            "cardv: gps $GNGGA,081836.00,,,,,1,08,0.9,45.6,M,21.0,M,,*-- ok"
        );
        let gll = "$GPGLL,4916.45,N,12311.12,W,225444,A";
        assert_eq!(r(gll), "$GPGLL,,,,,225444,A");
        // No fix: nothing to remove, the checksum stays.
        let empty = "$GPRMC,081836.00,V,,,,,,,181226,,,N*7A";
        assert_eq!(r(empty), empty);
        // Not NMEA: a price and a direction.
        assert_eq!(r("total 1234.50,E"), "total 1234.50,E");
    }

    #[test]
    fn gps_log_lines_lose_lat_and_lon() {
        // The A800S log: ts,status,lat,lon,heading (0.01°),speed (cm/s),…
        assert_eq!(
            r("1734512345,A,5231.2004,1324.2972,8440,1500,12,0,1,NO20261218-081836-000123F"),
            "1734512345,A,[gps],[gps],8440,1500,12,0,1,NO20261218-081836-000123F"
        );
        assert_eq!(
            r("1734512345,A,-33.864,151.20932,0,0"),
            "1734512345,A,[gps],[gps],0,0"
        );
        assert_eq!(r("1734512345,V,0,0,0,0"), "1734512345,V,[gps],[gps],0,0");
    }

    #[test]
    fn json_and_kv_coordinates() {
        assert_eq!(
            r(r#"{"lat": 52.520008, "lon": 13.404954, "speed": 12.5}"#),
            r#"{"lat": [gps], "lon": [gps], "speed": 12.5}"#
        );
        assert_eq!(
            r("fix lat=-33.86785 lon=151.20732 hdop=0.9"),
            "fix lat=[gps] lon=[gps] hdop=0.9"
        );
        assert_eq!(r("lat=52.1,lon=13.4,acc=5"), "lat=[gps],lon=[gps],acc=5");
        assert_eq!(
            r("home lat 48.85837 lng 2.29448"),
            "home lat [gps] lng [gps]"
        );
        assert_eq!(r("latency_ms=48.5"), "latency_ms=48.5");
    }

    #[test]
    fn coordinate_pairs_anywhere() {
        assert_eq!(
            r("pos (52.520008, 13.404954) acc 4 m"),
            "pos ([gps], [gps]) acc 4 m"
        );
        assert_eq!(
            r("https://maps.example/@48.8583701,2.2944813,17z"),
            "https://maps.example/@[gps],[gps],17z"
        );
        assert_eq!(r("track 40.7128 -74.0060 then"), "track [gps] [gps] then");
        assert_eq!(
            r("export lap_51.5007_-0.1246.csv"),
            "export lap_[gps]_[gps].csv"
        );
        // Rounded already, or not a coordinate.
        assert_eq!(r("pos 52.5, 13.4"), "pos 52.5, 13.4");
        assert_eq!(r("load 0.52 0.58 0.59"), "load 0.52 0.58 0.59");
        assert_eq!(
            r("[  123.456789] mmc0: new high speed SDXC card 1234.5678"),
            "[  123.456789] mmc0: new high speed SDXC card 1234.5678"
        );
        assert_eq!(r("uptime 4521.37 8811.02"), "uptime 4521.37 8811.02");
        assert_eq!(r("v1.2.3, 4.5.6"), "v1.2.3, 4.5.6");
    }

    #[test]
    fn secrets_by_key() {
        assert_eq!(
            r("wpa_passphrase=hunter2hunter2"),
            "wpa_passphrase=[redacted]"
        );
        assert_eq!(
            r(r#"network={ ssid="Fritz!Box 7590 XY" psk="correct horse battery" }"#),
            r#"network={ ssid="[ssid]" psk="[redacted]" }"#
        );
        assert_eq!(
            r(r#"{"passphrase": "ab12c-de34f-gh56j-km78n", "band": "5g"}"#),
            r#"{"passphrase": "[redacted]", "band": "5g"}"#
        );
        assert_eq!(r("Cookie: dtt_session=6f1c0e9a77b2"), "Cookie: [redacted]");
        assert_eq!(
            r("set dtt_session=6f1c0e9a77b2; Path=/"),
            "set dtt_session=[redacted]; Path=/"
        );
        assert_eq!(
            r("api_key = 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"),
            "api_key = [redacted]"
        );
        assert_eq!(
            r("wlan0: Trying to associate with SSID 'MyHomeNet 5G'"),
            "wlan0: Trying to associate with SSID '[ssid]'"
        );
        assert_eq!(
            r("display: pairing open, code: 482913"),
            "display: pairing open, code: [code]"
        );
        assert_eq!(
            r(r#"{"code": "not_found", "message": "no clip"}"#),
            r#"{"code": "not_found", "message": "no clip"}"#
        );
        assert_eq!(
            r("Dtt-Key-Id: 3f9a1c0e5b7d2468"),
            "Dtt-Key-Id: 3f9a1c0e5b7d2468"
        );
        assert_eq!(
            r("androidboot.serialno=R5CT1234ABC console=ttyS0"),
            "androidboot.serialno=[id] console=ttyS0"
        );
    }

    #[test]
    fn macs_keep_the_oui() {
        assert_eq!(
            r("CTRL-EVENT-CONNECTED - Connection to a4:5e:60:c2:1f:9b completed"),
            "CTRL-EVENT-CONNECTED - Connection to a4:5e:60:xx:xx:xx completed"
        );
        assert_eq!(r("bssid=F0-9F-C2-12-34-56"), "bssid=F0-9F-C2-xx-xx-xx");
        // Times and IPv6 are not MACs.
        assert_eq!(r("at 12:34:56 fe80::1:2:3"), "at 12:34:56 fe80::1:2:3");
    }

    #[test]
    fn people() {
        assert_eq!(
            r("signed in as jane.doe+cam@example.co.uk now"),
            "signed in as [email] now"
        );
        assert_eq!(
            r("call +49 151 2345 6789 or +1-555-010-9999."),
            "call [phone] or [phone]."
        );
        assert_eq!(r("tz +0100 and +12 dB"), "tz +0100 and +12 dB");
        // 490154203237518 is a valid IMEI (Luhn); 490154203237519 is not.
        assert_eq!(
            r("imei 490154203237518, other 490154203237519"),
            "imei [imei], other 490154203237519"
        );
        assert_eq!(
            r("t_ms=1734512345678 size=123456789012345"),
            "t_ms=1734512345678 size=123456789012345"
        );
        assert_eq!(r("@Composable fun x()"), "@Composable fun x()");
    }

    #[test]
    fn private_key_blocks() {
        // Put together at run time, so secret scanners don't take the fixture for a key.
        let (dash, label) = ("-----", ["PRIVATE", "KEY"].join(" "));
        let pem = format!(
            "before\n{dash}BEGIN {label}{dash}\nnot-a-real-key\n{dash}END {label}{dash}\nafter"
        );
        let pem = pem.as_str();
        assert_eq!(r(pem), format!("before\n{PRIVATE_KEY}\nafter"));
        let cert = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
        assert_eq!(r(cert), cert);
    }

    #[test]
    fn known_secrets_everywhere() {
        let mut red = Redactor::new();
        red.learn_config(
            "interface=wlan0\nssid=DTT-A800S-3F9A\nwpa_passphrase=k7m2p-9x4qr-ab3cd-8efgh\n",
        );
        red.learn_config(r#"{"home": {"ssid": "Villa Kunterbunt", "passphrase": "pippi-langstrumpf-42"}, "bssid": "a4:5e:60:00:00:01"}"#);
        red.learn_config("LAB_SSID=\"lab-ap\"\nLAB_PSK='s3cr3t-lab'\n");
        red.add_secret("home"); // too short: ignored
        assert_eq!(red.secret_count(), 6);
        let s = red.text("netd: home: joining \"Villa Kunterbunt\" on wlan0; hotspot DTT-A800S-3F9A up (k7m2p-9x4qr-ab3cd-8efgh); lab s3cr3t-lab");
        assert_eq!(
            s,
            "netd: home: joining \"[secret]\" on wlan0; hotspot [secret] up ([secret]); lab [secret]"
        );
    }

    #[test]
    fn json_by_key_and_text() {
        let red = Redactor::with_secrets(["MyHomeNetwork"]);
        let mut v = json!({
            "mode": "hotspot",
            "hotspot": {"ssid": "DTT-A800S-3F9A", "bssid": "a4:5e:60:c2:1f:9b", "passphrase": "x", "channel": 36},
            "home": {"configured": true, "ssid": "MyHomeNetwork", "ip": "192.168.178.40"},
            "fix": {"lat": 52.52, "lon": 13.405, "speed_kmh": 48.2, "track": [[52.1, 13.1]]},
            "code": 482913, "error": {"code": "busy"},
            "log": ["joined MyHomeNetwork", "gps $GPRMC,1,A,5231.2004,N,01324.2972,E,1,2,3,,,A*00"],
            "MyHomeNetwork": 1,
            "serial": "A800S12345678", "enabled": true, "camera_id": "3f9a1c0e5b7d2468",
        });
        red.json(&mut v);
        assert_eq!(v["hotspot"]["ssid"], "[ssid]");
        assert_eq!(v["hotspot"]["bssid"], "a4:5e:60:xx:xx:xx");
        assert_eq!(v["hotspot"]["passphrase"], "[redacted]");
        assert_eq!(v["hotspot"]["channel"], 36);
        assert_eq!(v["home"]["ssid"], "[ssid]");
        assert_eq!(v["home"]["configured"], true);
        assert_eq!(v["fix"]["lat"], "[gps]");
        assert_eq!(v["fix"]["lon"], "[gps]");
        assert_eq!(v["fix"]["speed_kmh"], 48.2);
        assert_eq!(v["fix"]["track"], "[gps]");
        assert_eq!(v["code"], "[code]");
        assert_eq!(v["error"]["code"], "busy");
        assert_eq!(v["log"][0], "joined [secret]");
        assert_eq!(v["log"][1], "gps $GPRMC,1,A,,,,,1,2,3,,,A*--");
        assert_eq!(v["[secret]"], 1);
        assert_eq!(v["serial"], "[id]");
        assert_eq!(v["camera_id"], "[id]");
        assert_eq!(v["enabled"], true);
        // Idempotent.
        let once = v.clone();
        red.json(&mut v);
        assert_eq!(v, once);
    }

    #[test]
    fn activity_log_lines() {
        let line = r#"5f2a9c0e7d1b4a6f8e3c2b1a0f9e8d7c6b5a4f3e2d1c0b9a8f7e6d5c4b3a2f1e {"seq":12,"at":"2026-12-18T09:00:00Z","kind":"mark","by":"phone","data":{"clip":"EV20261218-090000-000123F.mp4","lat":52.520008,"lon":13.404954}}"#;
        let out = Redactor::new().json_line(line);
        assert!(
            out.starts_with("5f2a9c0e7d1b4a6f8e3c2b1a0f9e8d7c6b5a4f3e2d1c0b9a8f7e6d5c4b3a2f1e {"),
            "{out}"
        );
        assert!(
            out.contains(r#""lat":"[gps]""#) && out.contains(r#""lon":"[gps]""#),
            "{out}"
        );
        assert!(out.contains("EV20261218-090000-000123F.mp4"), "{out}");
    }

    #[test]
    fn realistic_service_log() {
        let log = "\
    12.345 supervisor: dtt-supervisor: netd started (pid 412)
    13.002 netd: hostapd: wlan0: STA 3c:28:6d:aa:bb:cc IEEE 802.11: associated
    13.010 netd: udhcpd: sending OFFER of 192.168.1.23
    14.881 cardv: [GPS] $GNRMC,091512.00,A,4807.0380,N,01131.0000,E,0.0,,201226,,,A*7B
    15.100 camweb: 2026/12/20 09:15:13 pair: code 482913 open for 120 s
    15.200 kernel: mmc0: card 0001 removed
    16.000 camweb: 2026/12/20 09:15:14 client Pixel of jane@example.org signed in";
        let out = r(log);
        assert!(out.contains("STA 3c:28:6d:xx:xx:xx IEEE"), "{out}");
        assert!(
            out.contains("$GNRMC,091512.00,A,,,,,0.0,,201226,,,A*--"),
            "{out}"
        );
        assert!(out.contains("192.168.1.23"), "{out}");
        assert!(out.contains("[email]"), "{out}");
        assert!(
            out.contains("12.345 supervisor: dtt-supervisor: netd started (pid 412)"),
            "{out}"
        );
        assert!(out.contains("pair: code [code] open"), "{out}");
    }

    #[test]
    fn utf8_survives() {
        assert_eq!(
            r("Grüße 🚗 ssid=\"Café Ü\" ok"),
            "Grüße 🚗 ssid=\"[ssid]\" ok"
        );
        assert_eq!(r("名前: テスト lat=35.6895"), "名前: テスト lat=[gps]");
    }
}
