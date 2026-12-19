//! Where camweb learns the hotspot's SSID, BSSID, passphrase and security type: the pairing
//! QR code and bundle carry them (UI-12, API.md §3), and `GET /network` reports them.
//!
//! [`HotspotSource`] is the seam. `netd` owns the hotspot from Phase 1 of our OS and answers
//! over its socket (netd/README.md "Socket contract", command `hotspot`): [`NetdHotspot`] asks
//! it at start and every [`NETD_POLL`] after, and keeps the last answer. Whatever netd cannot
//! give (socket missing or refused, netd not running) comes from [`StaticHotspot`], which
//! reads them once at start, in this order:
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
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// netd's socket on the camera (netd/README.md).
pub const NETD_SOCKET: &str = "/run/netd/netd.sock";
/// How often [`NetdHotspot`] asks netd again (a rotation shows up within this time).
pub const NETD_POLL: Duration = Duration::from_secs(5);
const NETD_TIMEOUT: Duration = Duration::from_millis(1500);

/// The hotspot as netd reports it, with the command-line flags still taking precedence; the
/// static details (flags, stock configuration) until netd has answered once.
pub struct NetdHotspot {
    cur: Arc<Mutex<HotspotInfo>>,
}

impl fmt::Debug for NetdHotspot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetdHotspot").finish_non_exhaustive()
    }
}

impl HotspotSource for NetdHotspot {
    fn info(&self) -> HotspotInfo {
        self.cur.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl NetdHotspot {
    /// Asks netd once now (so the first `hello` already has the SSID), then from a background
    /// thread every [`NETD_POLL`].
    pub fn start(socket: PathBuf, flags: HotspotFlags, fallback: StaticHotspot) -> NetdHotspot {
        let first = refresh(&socket, &flags, &fallback.0, None);
        let cur = Arc::new(Mutex::new(first.0));
        let (c, mut ok) = (cur.clone(), first.1);
        let spawned = std::thread::Builder::new()
            .name("netd-hotspot".into())
            .stack_size(128 << 10)
            .spawn(move || {
                loop {
                    std::thread::sleep(NETD_POLL);
                    let last = c.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let (h, now_ok) = refresh(&socket, &flags, &fallback.0, Some((&last, ok)));
                    *c.lock().unwrap_or_else(|e| e.into_inner()) = h;
                    ok = now_ok;
                }
            });
        if let Err(e) = spawned {
            crate::logx::log(&format!(
                "netd: no poll thread ({e}); hotspot details fixed now"
            ));
        }
        NetdHotspot { cur }
    }
}

/// One round: netd's answer with the flags applied, else the last good answer, else the
/// fallback. Logs only when reachability changes. Returns the details and whether netd answered.
fn refresh(
    socket: &Path,
    flags: &HotspotFlags,
    fallback: &HotspotInfo,
    last: Option<(&HotspotInfo, bool)>,
) -> (HotspotInfo, bool) {
    match query_netd(socket, NETD_TIMEOUT) {
        Ok(h) => {
            if last.is_none_or(|(_, ok)| !ok) {
                crate::logx::log(&format!("netd: hotspot {h:?}"));
            }
            let h = match StaticHotspot::with_flags(flags, h.clone()) {
                Ok(s) => s.0,
                Err(e) => {
                    crate::logx::log(&format!("netd: flags not applied: {e}"));
                    h
                }
            };
            (h, true)
        }
        Err(e) => {
            if last.is_none_or(|(_, ok)| ok) {
                crate::logx::log(&format!(
                    "netd: no hotspot details from {} ({e}); using the flags and stock configuration",
                    socket.display()
                ));
            }
            match last {
                Some((h, _)) => (h.clone(), false),
                None => (fallback.clone(), false),
            }
        }
    }
}

/// `{"v":1,"cmd":"hotspot"}` on netd's socket (netd/README.md "Socket contract").
pub fn query_netd(socket: &Path, timeout: Duration) -> Result<HotspotInfo, String> {
    let mut s = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.write_all(b"{\"v\":1,\"cmd\":\"hotspot\"}\n")
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(std::io::Read::take(s, 8192))
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    parse_netd_hotspot(&line)
}

/// netd's reply to `hotspot` → [`HotspotInfo`].
pub fn parse_netd_hotspot(line: &str) -> Result<HotspotInfo, String> {
    let v: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("bad reply: {e}"))?;
    if v["ok"] != serde_json::Value::Bool(true) {
        return Err(format!("netd refused: {}", v["error"]));
    }
    let h = &v["hotspot"];
    let text = |k: &str| h[k].as_str().unwrap_or_default().to_owned();
    let bssid = dtt_core::pairing_qr::parse_mac(&text("bssid"))
        .map(|m| dtt_core::pairing_qr::format_mac(&m))
        .unwrap_or_default();
    let security = match text("security") {
        s if dtt_core::pairing_qr::SECURITY_TYPES.contains(&s.as_str()) => s,
        _ => "wpa2-psk".into(),
    };
    Ok(HotspotInfo {
        ssid: text("ssid"),
        bssid,
        passphrase: text("passphrase"),
        security,
        band: text("band"),
        channel: h["channel"]
            .as_u64()
            .and_then(|c| u32::try_from(c).ok())
            .unwrap_or(0),
    })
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

    const NETD_REPLY: &str = r#"{"v":1,"id":null,"ok":true,"hotspot":{"ssid":"DTT-A800S-7F2C","bssid":"02:3c:7a:91:7f:2c","passphrase":"abcde-fghjk-mnpqr-stuvw","security":"wpa2-psk","address":"192.168.1.1","port":8080,"generation":1,"state":"up","band":"5ghz","channel":36}}"#;

    #[test]
    fn netd_reply_parses() {
        let h = parse_netd_hotspot(NETD_REPLY).expect("parses");
        assert_eq!(h.ssid, "DTT-A800S-7F2C");
        assert_eq!(h.bssid, "02:3c:7a:91:7f:2c");
        assert_eq!(h.passphrase, "abcde-fghjk-mnpqr-stuvw");
        assert_eq!((h.band.as_str(), h.channel), ("5ghz", 36));
        assert_eq!(h.missing_for_qr(), None);
        assert!(parse_netd_hotspot(r#"{"v":1,"ok":false,"error":{"code":"busy"}}"#).is_err());
        assert!(parse_netd_hotspot("not json").is_err());
    }

    #[test]
    fn netd_source_asks_the_socket_and_falls_back() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("camweb-netd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let sock = dir.join("netd.sock");
        let _ = std::fs::remove_file(&sock);
        let fallback = StaticHotspot(mock_hotspot("0123456789abcdef"));
        // No netd: the fallback.
        let none = NetdHotspot::start(sock.clone(), HotspotFlags::default(), fallback.clone());
        assert_eq!(none.info().ssid, "DTT-A800S-6789");
        // A netd that answers `hotspot`.
        let l = UnixListener::bind(&sock).expect("bind");
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(mut c) = c else { break };
                let mut line = String::new();
                let _ = BufReader::new(c.try_clone().expect("clone")).read_line(&mut line);
                assert!(line.contains(r#""cmd":"hotspot""#), "{line}");
                let _ = c.write_all(format!("{NETD_REPLY}\n").as_bytes());
            }
        });
        let flags = HotspotFlags {
            security: "wpa3-sae-transition".into(),
            ..HotspotFlags::default()
        };
        let h = NetdHotspot::start(sock.clone(), flags, fallback).info();
        assert_eq!(h.ssid, "DTT-A800S-7F2C");
        assert_eq!(h.passphrase, "abcde-fghjk-mnpqr-stuvw");
        assert_eq!(h.security, "wpa3-sae-transition", "flags still win");
        let _ = std::fs::remove_dir_all(&dir);
    }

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
