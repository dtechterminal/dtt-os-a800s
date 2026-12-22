//! Where camweb learns the hotspot's SSID, BSSID, passphrase and security type: the pairing
//! QR code and bundle carry them (UI-12, API.md §3), and `GET /network` reports them.
//!
//! [`HotspotSource`] is the seam. `netd` owns the hotspot from Phase 1 of our OS and answers
//! over its socket (netd/README.md "Socket contract", command `hotspot`): [`NetdHotspot`] asks
//! it at start, then holds a `subscribe` connection and asks again whenever netd reports a
//! `hotspot` event (rotation, applied, state or channel; events never carry the passphrase)
//! and after every reconnect (netd restarted, or dropped a slow subscriber), so it keeps the
//! last answer without polling. Whatever netd cannot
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
use std::io::{BufRead, BufReader, Read, Write};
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

/// What [`HotspotSource::reset`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reset {
    /// The hotspot has a new passphrase ([`HotspotSource::info`] has it already).
    pub rotated: bool,
    /// The saved home network is forgotten.
    pub home_cleared: bool,
}

/// Supplies the current hotspot details ([`NetdHotspot`] over netd's socket).
pub trait HotspotSource: Send + Sync + fmt::Debug {
    fn info(&self) -> HotspotInfo;

    /// Asks the hotspot's owner for a new passphrase and, with `clear_home`, to forget the home
    /// network. Both are saved at once and take effect after `apply_in_s`, so that an answer
    /// still reaches the client. Nothing changes where nobody owns the hotspot.
    fn reset(&self, _clear_home: bool, _apply_in_s: u64) -> Reset {
        Reset::default()
    }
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
/// First wait before [`NetdHotspot`] subscribes again after netd went away; doubles up to
/// [`NETD_RETRY_MAX`].
const NETD_RETRY_MIN: Duration = Duration::from_millis(500);
/// Longest wait between attempts while netd is not there.
pub const NETD_RETRY_MAX: Duration = Duration::from_secs(5);
const NETD_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long a change may take: netd answers `busy` after 4 s, and then changes nothing later
/// either (netd/README.md).
const NETD_CHANGE_TIMEOUT: Duration = Duration::from_secs(6);
/// Longest event line read from netd's subscription.
const NETD_MAX_LINE: u64 = 64 * 1024;

/// The hotspot as netd reports it, with the command-line flags still taking precedence; the
/// static details (flags, stock configuration) until netd has answered once.
pub struct NetdHotspot {
    cur: Arc<Mutex<HotspotInfo>>,
    socket: PathBuf,
    flags: HotspotFlags,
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

    fn reset(&self, clear_home: bool, apply_in_s: u64) -> Reset {
        let ask = |cmd: &str| {
            let req = format!(r#"{{"v":1,"cmd":{cmd},"apply_in_s":{apply_in_s}}}"#);
            ask_netd(&self.socket, &req, NETD_CHANGE_TIMEOUT)
        };
        let before = self.info().passphrase;
        let new = match ask(r#""rotate","reason":"forget_all""#) {
            Ok(l) if l.ends_with('\n') => parse_netd_hotspot(&l),
            // A lost answer is no refusal: see which passphrase netd has now.
            lost => query_netd(&self.socket, NETD_TIMEOUT).and_then(|h| {
                let why = lost.err().unwrap_or_else(|| "no answer".into());
                (h.passphrase != before).then_some(h).ok_or(why)
            }),
        };
        let rotated = new.is_ok();
        match new {
            Ok(h) => {
                *self.cur.lock().unwrap_or_else(|e| e.into_inner()) = with_flags(&self.flags, h);
            }
            Err(e) => crate::logx::log(&format!("netd: rotate: {e}")),
        }
        let home_cleared = clear_home
            && match ask(r#""home_clear""#).and_then(|l| parse_reply(&l)) {
                Ok(_) => true,
                Err(e) => {
                    crate::logx::log(&format!("netd: home_clear: {e}"));
                    false
                }
            };
        Reset {
            rotated,
            home_cleared,
        }
    }
}

impl NetdHotspot {
    /// Asks netd once now (so the first `hello` already has the SSID), then follows netd's
    /// events from a background thread ([`follow`]).
    pub fn start(socket: PathBuf, flags: HotspotFlags, fallback: StaticHotspot) -> NetdHotspot {
        let first = refresh(&socket, &flags, &fallback.0, None);
        let cur = Arc::new(Mutex::new(first.0));
        let (c, ok) = (cur.clone(), first.1);
        let (s, f) = (socket.clone(), flags.clone());
        let spawned = std::thread::Builder::new()
            .name("netd-hotspot".into())
            .stack_size(128 << 10)
            .spawn(move || follow(&s, &f, &fallback.0, &c, ok));
        if let Err(e) = spawned {
            crate::logx::log(&format!(
                "netd: no event thread ({e}); hotspot details fixed now"
            ));
        }
        NetdHotspot { cur, socket, flags }
    }
}

/// Subscribes to netd's events and asks `hotspot` again after subscribing and on every
/// `hotspot` event; reconnects (with backoff) when the subscription ends: netd restarted, or
/// it dropped this subscriber for falling behind. Subscribing first means no change between
/// the answer and the subscription is missed. Logs only when reachability changes.
fn follow(
    socket: &Path,
    flags: &HotspotFlags,
    fallback: &HotspotInfo,
    cur: &Mutex<HotspotInfo>,
    mut ok: bool,
) {
    let update = |ok: &mut bool| {
        let last = cur.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (h, now_ok) = refresh(socket, flags, fallback, Some((&last, *ok)));
        *cur.lock().unwrap_or_else(|e| e.into_inner()) = h;
        *ok = now_ok;
    };
    let mut delay = NETD_RETRY_MIN;
    loop {
        match subscribe_netd(socket, NETD_TIMEOUT) {
            Ok(mut events) => {
                delay = NETD_RETRY_MIN;
                update(&mut ok);
                loop {
                    let mut line = String::new();
                    match (&mut events).take(NETD_MAX_LINE).read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if !line.ends_with('\n') => break,
                        Ok(_) => {}
                    }
                    let is_hotspot = serde_json::from_str::<serde_json::Value>(&line)
                        .is_ok_and(|v| v["event"] == "hotspot");
                    if is_hotspot {
                        update(&mut ok);
                    }
                }
            }
            Err(e) => {
                if ok {
                    crate::logx::log(&format!(
                        "netd: no hotspot details from {} ({e}); keeping the last ones",
                        socket.display()
                    ));
                    ok = false;
                }
            }
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(NETD_RETRY_MAX);
    }
}

/// `{"v":1,"cmd":"subscribe"}` on netd's socket; the connection, ready for event lines.
fn subscribe_netd(socket: &Path, timeout: Duration) -> Result<BufReader<UnixStream>, String> {
    let mut s = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.write_all(b"{\"v\":1,\"cmd\":\"subscribe\"}\n")
        .map_err(|e| e.to_string())?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    (&mut r)
        .take(8192)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let v: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("bad reply: {e}"))?;
    if v["ok"] != serde_json::Value::Bool(true) {
        return Err(format!("netd refused subscribe: {}", v["error"]));
    }
    // Events come when something changes, which may be hours apart.
    r.get_ref()
        .set_read_timeout(None)
        .map_err(|e| e.to_string())?;
    Ok(r)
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
            (with_flags(flags, h), true)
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

/// netd's details with the command-line flags applied.
fn with_flags(flags: &HotspotFlags, h: HotspotInfo) -> HotspotInfo {
    match StaticHotspot::with_flags(flags, h.clone()) {
        Ok(s) => s.0,
        Err(e) => {
            crate::logx::log(&format!("netd: flags not applied: {e}"));
            h
        }
    }
}

/// `{"v":1,"cmd":"hotspot"}` on netd's socket (netd/README.md "Socket contract").
pub fn query_netd(socket: &Path, timeout: Duration) -> Result<HotspotInfo, String> {
    parse_netd_hotspot(&ask_netd(socket, r#"{"v":1,"cmd":"hotspot"}"#, timeout)?)
}

/// Sends one request line to netd and returns its reply line.
fn ask_netd(socket: &Path, req: &str, timeout: Duration) -> Result<String, String> {
    let mut s = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.write_all(format!("{req}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(std::io::Read::take(s, 8192))
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line)
}

/// One of netd's reply lines, if it says `ok`.
fn parse_reply(line: &str) -> Result<serde_json::Value, String> {
    let v: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("bad reply: {e}"))?;
    if v["ok"] != serde_json::Value::Bool(true) {
        return Err(format!("netd refused: {}", v["error"]));
    }
    Ok(v)
}

/// netd's reply to `hotspot` (or `rotate`) → [`HotspotInfo`].
pub fn parse_netd_hotspot(line: &str) -> Result<HotspotInfo, String> {
    let v = parse_reply(line)?;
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

    const NETD_REPLY: &str = r#"{"v":1,"id":null,"ok":true,"hotspot":{"ssid":"DTT-A800S-7F2C","bssid":"02:3C:7A:91:7F:2C","passphrase":"abcde-fghjk-mnpqr-stuvw","security":"wpa2-psk","address":"192.168.1.1","port":8080,"generation":1,"state":"up","band":"5ghz","channel":36}}"#;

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

    /// A netd stand-in: answers `hotspot` with the current passphrase, keeps `subscribe`
    /// connections for [`MockNetd::event`], and [`MockNetd::restart`] drops them as a netd
    /// restart does.
    struct MockNetd {
        pass: Arc<Mutex<String>>,
        subs: Arc<Mutex<Vec<UnixStream>>>,
        asked: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl MockNetd {
        fn start(sock: &Path) -> MockNetd {
            let l = std::os::unix::net::UnixListener::bind(sock).expect("bind");
            let m = MockNetd {
                pass: Arc::new(Mutex::new("abcde-fghjk-mnpqr-stuvw".into())),
                subs: Arc::new(Mutex::new(Vec::new())),
                asked: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            };
            let (pass, subs, asked) = (m.pass.clone(), m.subs.clone(), m.asked.clone());
            std::thread::spawn(move || {
                for c in l.incoming() {
                    let Ok(mut c) = c else { break };
                    let mut line = String::new();
                    let _ = BufReader::new(c.try_clone().expect("clone")).read_line(&mut line);
                    if line.contains(r#""cmd":"subscribe""#) {
                        let _ = c.write_all(b"{\"v\":1,\"id\":null,\"ok\":true}\n");
                        subs.lock().unwrap().push(c);
                    } else {
                        assert!(line.contains(r#""cmd":"hotspot""#), "{line}");
                        asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let p = pass.lock().unwrap().clone();
                        let reply = NETD_REPLY.replace("abcde-fghjk-mnpqr-stuvw", &p);
                        let _ = c.write_all(format!("{reply}\n").as_bytes());
                    }
                }
            });
            m
        }

        fn event(&self, line: &str) {
            for s in self.subs.lock().unwrap().iter_mut() {
                let _ = s.write_all(format!("{line}\n").as_bytes());
            }
        }

        fn restart(&self) {
            self.subs.lock().unwrap().clear();
        }

        fn subscribers(&self) -> usize {
            self.subs.lock().unwrap().len()
        }
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(std::time::Instant::now() < end, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn netd_source_asks_the_socket_and_falls_back() {
        let dir = std::env::temp_dir().join(format!("camweb-netd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let sock = dir.join("netd.sock");
        let _ = std::fs::remove_file(&sock);
        let fallback = StaticHotspot(mock_hotspot("0123456789abcdef"));
        // No netd: the fallback.
        let none = NetdHotspot::start(sock.clone(), HotspotFlags::default(), fallback.clone());
        assert_eq!(none.info().ssid, "DTT-A800S-6789");
        // A netd that answers `hotspot` and takes subscriptions.
        let netd = MockNetd::start(&sock);
        let flags = HotspotFlags {
            security: "wpa3-sae-transition".into(),
            ..HotspotFlags::default()
        };
        let src = NetdHotspot::start(sock.clone(), flags, fallback);
        let h = src.info();
        assert_eq!(h.ssid, "DTT-A800S-7F2C");
        assert_eq!(h.passphrase, "abcde-fghjk-mnpqr-stuvw");
        assert_eq!(h.security, "wpa3-sae-transition", "flags still win");
        // The source without netd at start finds it once it is there.
        wait_until("the first source subscribes", || {
            none.info().ssid == "DTT-A800S-7F2C"
        });
        wait_until("both subscribed", || netd.subscribers() == 2);
        // No polling: nothing is asked while nothing changes.
        let asked = netd.asked.load(std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(netd.asked.load(std::sync::atomic::Ordering::SeqCst), asked);
        // A rotation: the event carries no passphrase, so `hotspot` is asked again at once.
        *netd.pass.lock().unwrap() = "zyxwv-tsrqp-nmkjh-gfedc".into();
        netd.event(
            r#"{"v":1,"event":"hotspot","reason":"rotated","hotspot":{"ssid":"DTT-A800S-7F2C","generation":2}}"#,
        );
        wait_until("rotation seen", || {
            src.info().passphrase == "zyxwv-tsrqp-nmkjh-gfedc"
        });
        // Other events are not hotspot changes.
        let asked = netd.asked.load(std::sync::atomic::Ordering::SeqCst);
        netd.event(r#"{"v":1,"event":"home","home":{"configured":false}}"#);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(netd.asked.load(std::sync::atomic::Ordering::SeqCst), asked);
        // netd restarts (the subscription ends) with a change it sent no event for: camweb
        // subscribes again and asks again.
        *netd.pass.lock().unwrap() = "abcde-fghjk-mnpqr-stuvw".into();
        netd.restart();
        wait_until("resubscribed with the new details", || {
            src.info().passphrase == "abcde-fghjk-mnpqr-stuvw" && netd.subscribers() == 2
        });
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
