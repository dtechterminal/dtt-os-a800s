//! The pairing QR code (UI-12, API.md §3.1, CONTRACTS "Pairing QR payload").
//!
//! The camera display shows it during the pairing window; the app scans it. It carries what the
//! phone needs to join the hotspot (SSID, BSSID, passphrase, security type) and to run SPAKE2
//! (the one-time 128-bit pairing secret and the `camera_id`).
//!
//! Text: `DTT1:` followed by Base45 (RFC 9285) of the binary body below. Every character is in
//! the QR alphanumeric set, so an encoder can use alphanumeric mode (5.5 bits per character):
//! a typical payload is about 110 characters, a version 4 or 5 symbol at error correction M.
//!
//! Body, version 1 (`DTT1`), all fields in this order, nothing after them:
//!
//! | Bytes | Field |
//! |---|---|
//! | 8 | `camera_id` (the 16 hex characters as bytes) |
//! | 16 | pairing secret (the SPAKE2 password of the QR method) |
//! | 6 | hotspot BSSID |
//! | 1 | security: 0 `wpa2-psk`, 1 `wpa3-sae-transition`, 2 `wpa3-sae` |
//! | 1 + n | SSID length n (1–32), then the SSID (UTF-8) |
//! | 1 + m | passphrase length m (8–63), then the passphrase (printable ASCII, as WPA2 requires) |

use std::fmt;

use zeroize::Zeroizing;

use crate::encoding::{base45, hex, unbase45, unhex_lower};

/// Text before the Base45 body; the digit is the format version.
pub const QR_PREFIX: &str = "DTT1:";
/// Length of the pairing secret.
pub const SECRET_LEN: usize = 16;

/// Hotspot security types that can appear in the QR code (the hotspot never runs open).
pub const SECURITY_TYPES: [&str; 3] = ["wpa2-psk", "wpa3-sae-transition", "wpa3-sae"];

/// Why a QR payload was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrError {
    /// Not `DTT1:` (another QR code, or a newer format).
    NotDtt,
    /// The text after the prefix is not strict Base45.
    BadBase45,
    /// The body is too short, too long, or a field is out of range.
    BadBody(&'static str),
}

impl QrError {
    /// Stable code (`invalid_value` family for the app).
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotDtt => "qr_not_dtt",
            Self::BadBase45 | Self::BadBody(_) => "qr_invalid",
        }
    }
}

impl fmt::Display for QrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotDtt => f.write_str("not a DTT pairing code"),
            Self::BadBase45 => f.write_str("pairing code is not Base45"),
            Self::BadBody(why) => write!(f, "pairing code: {why}"),
        }
    }
}

impl std::error::Error for QrError {}

/// The decoded QR payload. `secret` and `passphrase` are secrets: `Debug` hides them.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingQr {
    /// `camera_id`, 16 lowercase hex.
    pub camera_id: String,
    /// The one-time pairing secret (SPAKE2 password of the QR method).
    pub secret: Zeroizing<[u8; SECRET_LEN]>,
    /// Hotspot BSSID, lowercase `xx:xx:xx:xx:xx:xx`.
    pub bssid: String,
    /// One of [`SECURITY_TYPES`].
    pub security: String,
    /// Hotspot SSID.
    pub ssid: String,
    /// Hotspot passphrase.
    pub passphrase: Zeroizing<String>,
}

impl fmt::Debug for PairingQr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingQr")
            .field("camera_id", &self.camera_id)
            .field("ssid", &self.ssid)
            .field("bssid", &self.bssid)
            .field("security", &self.security)
            .finish_non_exhaustive()
    }
}

/// Parses `xx:xx:xx:xx:xx:xx` (either case, `:` or `-`).
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = s.split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut out = [0u8; 6];
    for (o, p) in out.iter_mut().zip(parts) {
        if p.len() != 2 {
            return None;
        }
        *o = u8::from_str_radix(p, 16).ok()?;
    }
    Some(out)
}

/// `xx:xx:xx:xx:xx:xx`, lowercase.
pub fn format_mac(mac: &[u8; 6]) -> String {
    mac.iter().map(|b| hex(&[*b])).collect::<Vec<_>>().join(":")
}

fn check_ssid(ssid: &[u8]) -> Result<(), QrError> {
    if !(1..=32).contains(&ssid.len()) {
        return Err(QrError::BadBody("SSID must be 1-32 bytes"));
    }
    if std::str::from_utf8(ssid).is_err() {
        return Err(QrError::BadBody("SSID is not UTF-8"));
    }
    Ok(())
}

fn check_passphrase(p: &[u8]) -> Result<(), QrError> {
    if !(8..=63).contains(&p.len()) {
        return Err(QrError::BadBody("passphrase must be 8-63 characters"));
    }
    if !p.iter().all(|c| (0x20..=0x7e).contains(c)) {
        return Err(QrError::BadBody("passphrase must be printable ASCII"));
    }
    Ok(())
}

impl PairingQr {
    /// The payload text for the QR code (`DTT1:` + Base45).
    pub fn encode(&self) -> Result<String, QrError> {
        let id: [u8; 8] =
            unhex_lower(&self.camera_id).ok_or(QrError::BadBody("camera_id must be 16 hex"))?;
        let mac = parse_mac(&self.bssid).ok_or(QrError::BadBody("bad BSSID"))?;
        let sec = SECURITY_TYPES
            .iter()
            .position(|s| *s == self.security)
            .ok_or(QrError::BadBody("unknown security type"))?;
        check_ssid(self.ssid.as_bytes())?;
        check_passphrase(self.passphrase.as_bytes())?;
        let mut body = Zeroizing::new(Vec::with_capacity(64 + self.ssid.len()));
        body.extend_from_slice(&id);
        body.extend_from_slice(&*self.secret);
        body.extend_from_slice(&mac);
        body.push(sec as u8);
        body.push(self.ssid.len() as u8);
        body.extend_from_slice(self.ssid.as_bytes());
        body.push(self.passphrase.len() as u8);
        body.extend_from_slice(self.passphrase.as_bytes());
        Ok(format!("{QR_PREFIX}{}", base45(&body)))
    }

    /// Parses a scanned payload. Strict: wrong prefix, bad Base45, a field out of range or
    /// bytes after the last field are errors.
    pub fn parse(text: &str) -> Result<Self, QrError> {
        let rest = text.strip_prefix(QR_PREFIX).ok_or(QrError::NotDtt)?;
        let body = Zeroizing::new(unbase45(rest).ok_or(QrError::BadBase45)?);
        let mut r = Reader { b: &body, at: 0 };
        let short = QrError::BadBody("too short");
        let id = r.take(8).ok_or(short)?;
        let secret: [u8; SECRET_LEN] = r.take(SECRET_LEN).ok_or(short)?.try_into().expect("16");
        let secret = Zeroizing::new(secret);
        let mac: [u8; 6] = r.take(6).ok_or(short)?.try_into().expect("6");
        let sec = *r.take(1).ok_or(short)?.first().expect("1");
        let security = SECURITY_TYPES
            .get(usize::from(sec))
            .ok_or(QrError::BadBody("unknown security type"))?;
        let n = usize::from(r.take(1).ok_or(short)?[0]);
        let ssid = r.take(n).ok_or(short)?;
        check_ssid(ssid)?;
        let m = usize::from(r.take(1).ok_or(short)?[0]);
        let pass = r.take(m).ok_or(short)?;
        check_passphrase(pass)?;
        if r.at != body.len() {
            return Err(QrError::BadBody("bytes after the last field"));
        }
        Ok(Self {
            camera_id: hex(id),
            secret,
            bssid: format_mac(&mac),
            security: (*security).to_owned(),
            ssid: String::from_utf8(ssid.to_vec()).expect("checked UTF-8"),
            passphrase: Zeroizing::new(String::from_utf8(pass.to_vec()).expect("ASCII")),
        })
    }

    /// The last four characters of the SSID, as the camera display shows them
    /// (`DTT-A800S-3F9A` → `3F9A`).
    pub fn ssid_suffix(&self) -> String {
        ssid_suffix(&self.ssid)
    }
}

/// The last four characters of an SSID (the display's `ssid_suffix`).
pub fn ssid_suffix(ssid: &str) -> String {
    let chars: Vec<char> = ssid.chars().collect();
    chars[chars.len().saturating_sub(4)..].iter().collect()
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> PairingQr {
        PairingQr {
            camera_id: "93a075e27a7b7052".into(),
            secret: Zeroizing::new([7; 16]),
            bssid: "02:3c:7a:91:3f:9a".into(),
            security: "wpa2-psk".into(),
            ssid: "DTT-A800S-3F9A".into(),
            passphrase: Zeroizing::new("k7m2p-xq4rt-9hnwe-c3vja".into()),
        }
    }

    #[test]
    fn round_trip_and_alphanumeric() {
        let q = sample();
        let text = q.encode().unwrap();
        assert!(text.starts_with("DTT1:"));
        assert!(
            text.bytes()
                .all(|c| crate::encoding::BASE45_ALPHABET.contains(&c))
        );
        assert_eq!(text.len(), 5 + 105);
        assert_eq!(PairingQr::parse(&text).unwrap(), q);
        assert_eq!(q.ssid_suffix(), "3F9A");
        assert!(!format!("{q:?}").contains("k7m2p"));
    }

    #[test]
    fn rejects() {
        let text = sample().encode().unwrap();
        assert_eq!(PairingQr::parse("WIFI:S:x;;"), Err(QrError::NotDtt));
        assert_eq!(PairingQr::parse(&text.to_lowercase()), Err(QrError::NotDtt));
        assert_eq!(
            PairingQr::parse(&format!("DTT1:{}", text[5..].to_lowercase())),
            Err(QrError::BadBase45)
        );
        assert!(PairingQr::parse(&text[..text.len() - 3]).is_err());
        let mut q = sample();
        q.passphrase = Zeroizing::new("short".into());
        assert!(q.encode().is_err());
        q = sample();
        q.security = "open".into();
        assert!(q.encode().is_err());
    }
}
