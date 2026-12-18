//! Where camweb learns the hotspot's SSID, BSSID, passphrase and security type: the pairing
//! QR code and bundle carry them (UI-12, API.md §3), and `GET /network` reports them.
//!
//! [`HotspotSource`] is the seam. `netd` owns the hotspot from Phase 1 of our OS and will
//! answer over its socket (being specified separately); until then [`StaticHotspot`] reads
//! them once at start, in this order:
//!
//! 1. the flags `-hotspot-ssid`, `-hotspot-bssid`, `-hotspot-security` and
//!    `-hotspot-passphrase-file` (a file, so the passphrase does not show in `ps`);
//! 2. on the stock firmware, `nvconf` (`wireless.ap.ssid`, `wireless.ap.wpa.psk`) and
//!    `/sys/class/net/wlan0/address`;
//! 3. in mock mode, a stable fake from `camera_id`.
//!
//! Anything still unknown stays empty: the QR code then cannot be built and `camweb -ctl
//! pair-open` says which flag is missing.

use std::fmt;
use std::path::PathBuf;

use crate::device::Device;

/// The hotspot as the pairing QR code, the bundle and `GET /network` describe it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HotspotInfo {
    pub ssid: String,
    /// Lowercase `xx:xx:xx:xx:xx:xx`.
    pub bssid: String,
    pub passphrase: String,
    /// `wpa2-psk`, `wpa3-sae-transition` or `wpa3-sae`.
    pub security: String,
    pub band: String,
    pub channel: u32,
}

impl fmt::Debug for HotspotInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HotspotInfo")
            .field("ssid", &self.ssid)
            .field("bssid", &self.bssid)
            .field("security", &self.security)
            .field("passphrase_set", &!self.passphrase.is_empty())
            .finish_non_exhaustive()
    }
}

impl HotspotInfo {
    /// What is missing for a pairing QR code (`None` when complete).
    pub fn missing_for_qr(&self) -> Option<&'static str> {
        if self.ssid.is_empty() {
            Some("SSID (-hotspot-ssid)")
        } else if dtt_core::pairing_qr::parse_mac(&self.bssid).is_none() {
            Some("BSSID (-hotspot-bssid)")
        } else if !(8..=63).contains(&self.passphrase.len()) {
            Some("passphrase (-hotspot-passphrase-file)")
        } else {
            None
        }
    }
}

/// Supplies the current hotspot details. `netd` will implement it over its socket.
pub trait HotspotSource: Send + Sync + fmt::Debug {
    fn info(&self) -> HotspotInfo;
}

/// Overrides from the command line (each empty when not given).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HotspotFlags {
    pub ssid: String,
    pub bssid: String,
    pub security: String,
    pub passphrase_file: String,
}

/// Phase 1: details fixed at start (flags, then the stock configuration, or the mock).
#[derive(Debug, Clone)]
pub struct StaticHotspot(pub HotspotInfo);

impl HotspotSource for StaticHotspot {
    fn info(&self) -> HotspotInfo {
        self.0.clone()
    }
}

impl StaticHotspot {
    /// Resolves the details as described in the module documentation.
    pub fn resolve(
        flags: &HotspotFlags,
        dev: &dyn Device,
        mock: bool,
        camera_id: &str,
    ) -> Result<StaticHotspot, String> {
        let base = if mock {
            mock_hotspot(camera_id)
        } else {
            stock_hotspot(dev)
        };
        Self::with_flags(flags, base)
    }

    /// `base` with the command-line overrides applied and checked.
    pub fn with_flags(flags: &HotspotFlags, base: HotspotInfo) -> Result<StaticHotspot, String> {
        let mut h = base;
        if !flags.ssid.is_empty() {
            h.ssid = flags.ssid.clone();
        }
        if !flags.bssid.is_empty() {
            let mac = dtt_core::pairing_qr::parse_mac(&flags.bssid)
                .ok_or_else(|| format!("bad -hotspot-bssid {:?}", flags.bssid))?;
            h.bssid = dtt_core::pairing_qr::format_mac(&mac);
        }
        if !flags.security.is_empty() {
            if !dtt_core::pairing_qr::SECURITY_TYPES.contains(&flags.security.as_str()) {
                return Err(format!(
                    "bad -hotspot-security {:?} (wpa2-psk, wpa3-sae-transition or wpa3-sae)",
                    flags.security
                ));
            }
            h.security = flags.security.clone();
        }
        if !flags.passphrase_file.is_empty() {
            let p = PathBuf::from(&flags.passphrase_file);
            let text = std::fs::read_to_string(&p)
                .map_err(|e| format!("-hotspot-passphrase-file {}: {e}", p.display()))?;
            let pass = text.trim_end_matches(['\r', '\n']).to_owned();
            if !(8..=63).contains(&pass.len()) || !pass.bytes().all(|c| (0x20..=0x7e).contains(&c))
            {
                return Err(
                    "-hotspot-passphrase-file: need 8-63 printable ASCII characters".into(),
                );
            }
            h.passphrase = pass;
        }
        Ok(StaticHotspot(h))
    }
}

/// Mock: a stable fake BSSID and SSID from `camera_id`; the passphrase comes from the prefs.
pub fn mock_hotspot(camera_id: &str) -> HotspotInfo {
    let b = camera_id.as_bytes();
    let hexpair = |i: usize| String::from_utf8_lossy(&b[i..i + 2]).into_owned();
    let bssid = format!(
        "02:{}:{}:{}:{}:{}",
        hexpair(0),
        hexpair(2),
        hexpair(4),
        hexpair(6),
        hexpair(8)
    );
    let suffix = format!("{}{}", hexpair(6), hexpair(8)).to_ascii_uppercase();
    HotspotInfo {
        ssid: format!("DTT-A800S-{suffix}"),
        bssid,
        passphrase: String::new(),
        security: "wpa2-psk".into(),
        band: "5ghz".into(),
        channel: 36,
    }
}

/// The stock firmware's own hotspot (Phase 1 on 70mai's userland).
fn stock_hotspot(dev: &dyn Device) -> HotspotInfo {
    let mac = std::fs::read_to_string("/sys/class/net/wlan0/address")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    HotspotInfo {
        ssid: dev.nv_get(1, "wireless.ap.ssid").unwrap_or_default(),
        bssid: mac,
        passphrase: dev.nv_get(1, "wireless.ap.wpa.psk").unwrap_or_default(),
        security: "wpa2-psk".into(),
        band: "5ghz".into(),
        channel: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_override_and_are_checked() {
        let base = mock_hotspot("0123456789abcdef");
        assert_eq!(base.ssid, "DTT-A800S-6789");
        assert_eq!(base.bssid, "02:01:23:45:67:89");
        assert_eq!(
            base.missing_for_qr(),
            Some("passphrase (-hotspot-passphrase-file)")
        );
        let dir = std::env::temp_dir().join(format!("camweb-hotspot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let pf = dir.join("psk");
        std::fs::write(&pf, "abcd-efgh-2345\n").expect("write");
        let flags = HotspotFlags {
            ssid: "70mai_A800S_1234".into(),
            bssid: "AA-BB-CC-DD-EE-FF".into(),
            security: "wpa3-sae-transition".into(),
            passphrase_file: pf.to_string_lossy().into_owned(),
        };
        let h = StaticHotspot::with_flags(&flags, base.clone())
            .expect("ok")
            .info();
        assert_eq!(h.ssid, "70mai_A800S_1234");
        assert_eq!(h.bssid, "aa:bb:cc:dd:ee:ff");
        assert_eq!(h.security, "wpa3-sae-transition");
        assert_eq!(h.passphrase, "abcd-efgh-2345");
        assert_eq!(h.missing_for_qr(), None);
        assert!(
            !format!("{h:?}").contains("abcd"),
            "Debug hides the passphrase"
        );
        for bad in [
            HotspotFlags {
                bssid: "aa:bb".into(),
                ..HotspotFlags::default()
            },
            HotspotFlags {
                security: "open".into(),
                ..HotspotFlags::default()
            },
            HotspotFlags {
                passphrase_file: dir.join("missing").to_string_lossy().into_owned(),
                ..HotspotFlags::default()
            },
        ] {
            assert!(
                StaticHotspot::with_flags(&bad, base.clone()).is_err(),
                "{bad:?}"
            );
        }
        std::fs::write(&pf, "short").expect("write");
        let short = HotspotFlags {
            passphrase_file: pf.to_string_lossy().into_owned(),
            ..HotspotFlags::default()
        };
        assert!(StaticHotspot::with_flags(&short, base).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
