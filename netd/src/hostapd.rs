//! hostapd configuration for the camera hotspot (CONTRACTS: band, BSSID, security; PLAN §11 S3).
//!
//! Rules that hold for every generated file, checked again by [`check`] before it is written:
//! - WPA2 (RSN) only, `rsn_pairwise=CCMP` only: no TKIP, no WPA1, no WEP (stock 2.2.31ww allows
//!   TKIP, research §Radios).
//! - Always a passphrase: the hotspot never runs open (UI-12). [`HotspotParams`] cannot be built
//!   without a [`Passphrase`].
//! - WPA3-SAE transition mode and PMF only when hostapd and the driver support them
//!   ([`crate::caps`]); otherwise WPA2-PSK.
//! - The BSSID is fixed (`bssid=`), the same on 5 GHz and the 2.4 GHz fallback.
//! - 5 GHz channels 36–48 (FCC grant 5180–5240 MHz), 2.4 GHz fallback channels 1–11.

use serde::Serialize;

use crate::caps::Capabilities;
use crate::identity::Mac;
use crate::passphrase::Passphrase;

/// Contract channel sets.
pub const CHANNELS_5GHZ: [u8; 4] = [36, 40, 44, 48];
pub const CHANNELS_24GHZ: std::ops::RangeInclusive<u8> = 1..=11;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Band {
    #[serde(rename = "5ghz")]
    Ghz5,
    #[serde(rename = "2.4ghz")]
    Ghz24,
}

impl Band {
    /// API name (API.md §5.2 `wifi.band`).
    pub fn api(self) -> &'static str {
        match self {
            Band::Ghz5 => "5ghz",
            Band::Ghz24 => "2.4ghz",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Security {
    #[serde(rename = "wpa2-psk")]
    Wpa2Psk,
    #[serde(rename = "wpa3-sae-transition")]
    Wpa3SaeTransition,
}

impl Security {
    /// API name (pairing bundle `security`, API.md §3.4).
    pub fn api(self) -> &'static str {
        match self {
            Security::Wpa2Psk => "wpa2-psk",
            Security::Wpa3SaeTransition => "wpa3-sae-transition",
        }
    }
}

/// Owner preferences (netd flags).
#[derive(Debug, Clone)]
pub struct HotspotPrefs {
    pub channel_5ghz: u8,
    pub channel_24ghz: u8,
    /// Allow WPA3-SAE transition mode when supported.
    pub allow_wpa3: bool,
    /// ISO 3166 code for `country_code=`; unset until the owner's country is known.
    pub country: Option<String>,
    pub max_stations: u8,
}

impl Default for HotspotPrefs {
    fn default() -> Self {
        HotspotPrefs {
            channel_5ghz: 36,
            channel_24ghz: 6,
            allow_wpa3: true,
            country: None,
            max_stations: 8,
        }
    }
}

/// One band and channel to try.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub band: Band,
    pub channel: u8,
    pub ht40: bool,
}

/// Why the hotspot cannot run on a channel ([`plan_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelBlock {
    /// Radar detection (DFS) is required there: an access point cannot start on it
    /// (5 GHz 52–144 everywhere, or flagged by the driver).
    Dfs,
    /// Outside the contract channels (5 GHz 36–48, 2.4 GHz 1–11).
    OutsideContract,
    /// The driver reports it disabled, no-IR or passive.
    Driver,
}

impl ChannelBlock {
    /// Status name (`capabilities.concurrent_blocked.reason`).
    pub fn api(self) -> &'static str {
        match self {
            ChannelBlock::Dfs => "dfs",
            ChannelBlock::OutsideContract => "outside_contract",
            ChannelBlock::Driver => "driver",
        }
    }
}

/// Centre frequency in MHz of a channel.
pub fn freq_mhz(band: Band, channel: u8) -> u32 {
    match (band, channel) {
        (Band::Ghz24, 14) => 2484,
        (Band::Ghz24, c) => 2407 + 5 * u32::from(c),
        (Band::Ghz5, c) => 5000 + 5 * u32::from(c),
    }
}

/// Band and channel of a frequency in MHz (`iw` prints `5180` or `5180.0`).
pub fn channel_of(freq: u32) -> Option<(Band, u8)> {
    match freq {
        2484 => Some((Band::Ghz24, 14)),
        2412..=2472 if (freq - 2407).is_multiple_of(5) => {
            Some((Band::Ghz24, ((freq - 2407) / 5) as u8))
        }
        5000..=5895 if freq.is_multiple_of(5) => Some((Band::Ghz5, ((freq - 5000) / 5) as u8)),
        _ => None,
    }
}

/// The plan for one band and channel, if the hotspot may run there: a contract channel the
/// driver reports usable for an access point (not disabled, no-IR, passive or radar). 5 GHz uses
/// HT40 on the pairs 36+40 and 44+48 when the driver offers it and the partner is usable too.
pub fn plan_for(caps: &Capabilities, band: Band, channel: u8) -> Result<Plan, ChannelBlock> {
    let d = &caps.driver;
    let ok5 = |ch: u8| CHANNELS_5GHZ.contains(&ch) && (!d.known || d.channels_5ghz.contains(&ch));
    match band {
        Band::Ghz5 => {
            if (52..=144).contains(&channel) || d.radar_5ghz.contains(&channel) {
                return Err(ChannelBlock::Dfs);
            }
            if !CHANNELS_5GHZ.contains(&channel) {
                return Err(ChannelBlock::OutsideContract);
            }
            if !ok5(channel) {
                return Err(ChannelBlock::Driver);
            }
            let partner = if channel % 8 == 4 {
                channel + 4
            } else {
                channel - 4
            };
            Ok(Plan {
                band,
                channel,
                ht40: d.known && d.ht40_5ghz && ok5(partner),
            })
        }
        Band::Ghz24 => {
            if !CHANNELS_24GHZ.contains(&channel) {
                return Err(ChannelBlock::OutsideContract);
            }
            if d.known && !d.channels_24ghz.contains(&channel) {
                return Err(ChannelBlock::Driver);
            }
            Ok(Plan {
                band,
                channel,
                ht40: false,
            })
        }
    }
}

/// Band and channel candidates in order: the preferred 5 GHz channel, the other 5 GHz contract
/// channels, then the 2.4 GHz fallback.
pub fn plans(caps: &Capabilities, prefs: &HotspotPrefs) -> Vec<Plan> {
    let mut out: Vec<Plan> = std::iter::once(prefs.channel_5ghz)
        .chain(
            CHANNELS_5GHZ
                .iter()
                .copied()
                .filter(|c| *c != prefs.channel_5ghz),
        )
        .filter_map(|ch| plan_for(caps, Band::Ghz5, ch).ok())
        .collect();
    let ch24 = plan_for(caps, Band::Ghz24, prefs.channel_24ghz)
        .ok()
        .or_else(|| {
            CHANNELS_24GHZ
                .clone()
                .find_map(|c| plan_for(caps, Band::Ghz24, c).ok())
        });
    out.extend(ch24);
    out
}

/// Security for this camera: `(security, pmf)`.
pub fn security(caps: &Capabilities, prefs: &HotspotPrefs) -> (Security, bool) {
    if prefs.allow_wpa3 && caps.hotspot_sae() {
        (Security::Wpa3SaeTransition, true)
    } else {
        (Security::Wpa2Psk, caps.hotspot_pmf())
    }
}

/// Everything one hostapd configuration needs.
#[derive(Debug, Clone)]
pub struct HotspotParams {
    pub iface: String,
    pub bssid: Mac,
    pub passphrase: Passphrase,
    pub plan: Plan,
    pub security: Security,
    pub pmf: bool,
    pub country: Option<String>,
    pub max_stations: u8,
    pub ctrl_dir: Option<String>,
}

impl HotspotParams {
    pub fn ssid(&self) -> String {
        self.bssid.ssid()
    }
}

/// The configuration text.
pub fn render(p: &HotspotParams) -> String {
    let mut s = String::from(
        "# Generated by netd (DTT OS) for the camera hotspot. Do not edit: netd rewrites it.\n",
    );
    let mut kv = |k: &str, v: &str| {
        s.push_str(k);
        s.push('=');
        s.push_str(v);
        s.push('\n');
    };
    kv("interface", &p.iface);
    kv("driver", "nl80211");
    if let Some(dir) = &p.ctrl_dir {
        kv("ctrl_interface", dir);
    }
    kv("bssid", &p.bssid.to_string());
    kv("ssid", &p.ssid());
    kv("ignore_broadcast_ssid", "0");
    if let Some(cc) = &p.country {
        kv("country_code", cc);
        kv("ieee80211d", "1");
    }
    match p.plan.band {
        Band::Ghz5 => kv("hw_mode", "a"),
        Band::Ghz24 => kv("hw_mode", "g"),
    }
    kv("channel", &p.plan.channel.to_string());
    kv("ieee80211n", "1");
    let ht = match (p.plan.band, p.plan.ht40, p.plan.channel % 8 == 4) {
        (Band::Ghz5, true, true) => "[HT40+][SHORT-GI-20][SHORT-GI-40]",
        (Band::Ghz5, true, false) => "[HT40-][SHORT-GI-20][SHORT-GI-40]",
        _ => "[SHORT-GI-20]",
    };
    kv("ht_capab", ht);
    kv("wmm_enabled", "1");
    kv("beacon_int", "100");
    kv("dtim_period", "2");
    kv("max_num_sta", &p.max_stations.to_string());
    // Phones on the hotspot cannot reach each other, only the camera.
    kv("ap_isolate", "1");
    kv("macaddr_acl", "0");
    kv("auth_algs", "1");
    kv("wpa", "2");
    match p.security {
        Security::Wpa2Psk => kv("wpa_key_mgmt", "WPA-PSK"),
        Security::Wpa3SaeTransition => kv("wpa_key_mgmt", "WPA-PSK SAE"),
    }
    kv("rsn_pairwise", "CCMP");
    kv("wpa_passphrase", p.passphrase.as_str());
    if p.pmf || p.security == Security::Wpa3SaeTransition {
        // 1 = optional: WPA2 phones without PMF still join; SAE phones always use it.
        kv("ieee80211w", "1");
    }
    if p.security == Security::Wpa3SaeTransition {
        kv("sae_require_mfp", "1");
    }
    s
}

/// Re-checks a rendered configuration against the rules in the module documentation.
pub fn check(text: &str) -> Result<(), String> {
    let mut get = std::collections::BTreeMap::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| format!("bad line {line:?}"))?;
        if get.insert(k, v).is_some() {
            return Err(format!("{k} set twice"));
        }
    }
    let want = |k: &str, ok: &dyn Fn(&str) -> bool| -> Result<(), String> {
        match get.get(k) {
            Some(v) if ok(v) => Ok(()),
            Some(v) => Err(format!("{k}={v} not allowed")),
            None => Err(format!("{k} missing")),
        }
    };
    want("wpa", &|v| v == "2")?;
    want("rsn_pairwise", &|v| v == "CCMP")?;
    want("wpa_key_mgmt", &|v| v == "WPA-PSK" || v == "WPA-PSK SAE")?;
    want("wpa_passphrase", &|v| crate::passphrase::is_valid(v))?;
    want("auth_algs", &|v| v == "1")?;
    want("bssid", &|v| v.parse::<Mac>().is_ok_and(|m| m.is_usable()))?;
    want("ssid", &|v| {
        v.len() == 14
            && v.starts_with("DTT-A800S-")
            && v[10..]
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
    })?;
    want("channel", &|v| {
        v.parse::<u8>()
            .is_ok_and(|c| CHANNELS_5GHZ.contains(&c) || CHANNELS_24GHZ.contains(&c))
    })?;
    for k in [
        "wpa_pairwise",
        "wep_key0",
        "wep_default_key",
        "wpa_psk",
        "wpa_psk_file",
        "wps_state",
    ] {
        if get.contains_key(k) {
            return Err(format!("{k} not allowed"));
        }
    }
    if get.get("wpa_key_mgmt") == Some(&"WPA-PSK SAE")
        && (!get.contains_key("ieee80211w") || get.get("sae_require_mfp") != Some(&"1"))
    {
        return Err("SAE without PMF".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::{DriverCaps, HostapdCaps};

    fn caps(sae: bool, pmf: bool, iw: &str) -> Capabilities {
        Capabilities {
            hostapd: HostapdCaps {
                found: true,
                sae,
                pmf,
                ..HostapdCaps::default()
            },
            driver: DriverCaps::parse_iw(iw),
            ..Capabilities::default()
        }
    }

    fn params(c: &Capabilities) -> HotspotParams {
        let prefs = HotspotPrefs::default();
        let (security, pmf) = security(c, &prefs);
        HotspotParams {
            iface: "wlan0".into(),
            bssid: "02:3c:7a:91:3f:9a".parse().unwrap(),
            passphrase: Passphrase::parse("k7m2p-xq4rt-9hnwe-c3vja").unwrap(),
            plan: plans(c, &prefs)[0],
            security,
            pmf,
            country: None,
            max_stations: 8,
            ctrl_dir: None,
        }
    }

    #[test]
    fn stock_hostapd_gives_wpa2_ccmp_only() {
        // hostapd 2.7 of firmware 2.2.31ww: no SAE, no PMF.
        let c = caps(false, false, crate::caps::tests::IW_LIST);
        let text = render(&params(&c));
        check(&text).unwrap();
        for line in [
            "ssid=DTT-A800S-3F9A",
            "bssid=02:3c:7a:91:3f:9a",
            "hw_mode=a",
            "channel=36",
            "ht_capab=[HT40+][SHORT-GI-20][SHORT-GI-40]",
            "wpa=2",
            "wpa_key_mgmt=WPA-PSK",
            "rsn_pairwise=CCMP",
            "wpa_passphrase=k7m2p-xq4rt-9hnwe-c3vja",
            "ap_isolate=1",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
        }
        assert!(!text.contains("TKIP") && !text.contains("ieee80211w") && !text.contains("SAE"));
    }

    #[test]
    fn sae_needs_hostapd_and_driver_support() {
        let c = caps(true, true, crate::caps::tests::IW_LIST);
        let p = params(&c);
        assert_eq!(p.security, Security::Wpa3SaeTransition);
        let text = render(&p);
        check(&text).unwrap();
        assert!(text.contains("wpa_key_mgmt=WPA-PSK SAE\n"));
        assert!(text.contains("ieee80211w=1\n") && text.contains("sae_require_mfp=1\n"));
        // the driver lacks BIP-CMAC: no PMF, so no SAE
        let iw = crate::caps::tests::IW_LIST.replace("\t\t* CMAC (00-0f-ac:6)\n", "");
        let c = caps(true, true, &iw);
        assert_eq!(
            security(&c, &HotspotPrefs::default()),
            (Security::Wpa2Psk, false)
        );
        // PMF without SAE: WPA2 with optional PMF
        let c = caps(false, true, crate::caps::tests::IW_LIST);
        assert_eq!(
            security(&c, &HotspotPrefs::default()),
            (Security::Wpa2Psk, true)
        );
        let t = render(&params(&c));
        check(&t).unwrap();
        assert!(t.contains("ieee80211w=1\n") && t.contains("wpa_key_mgmt=WPA-PSK\n"));
        // the owner can turn WPA3 off
        let prefs = HotspotPrefs {
            allow_wpa3: false,
            ..HotspotPrefs::default()
        };
        let c = caps(true, true, crate::caps::tests::IW_LIST);
        assert_eq!(security(&c, &prefs).0, Security::Wpa2Psk);
    }

    #[test]
    fn channel_plans() {
        let c = caps(false, false, crate::caps::tests::IW_LIST);
        let p = plans(&c, &HotspotPrefs::default());
        let got: Vec<(Band, u8, bool)> = p.iter().map(|p| (p.band, p.channel, p.ht40)).collect();
        assert_eq!(
            got,
            vec![
                (Band::Ghz5, 36, true),
                (Band::Ghz5, 40, true),
                (Band::Ghz5, 44, true),
                (Band::Ghz5, 48, true),
                (Band::Ghz24, 6, false)
            ]
        );
        // 5 GHz disabled in the driver (for example a regulatory domain without it): 2.4 only
        let iw = crate::caps::tests::IW_LIST
            .replace("[36] (20.0 dBm)", "[36] (disabled)")
            .replace("[40] (20.0 dBm)", "[40] (disabled)")
            .replace("[44] (20.0 dBm)", "[44] (no IR)")
            .replace("[48] (20.0 dBm)", "[48] (disabled)");
        let p = plans(&caps(false, false, &iw), &HotspotPrefs::default());
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].band, p[0].channel), (Band::Ghz24, 6));
        // only 44 left: no HT40 partner
        let iw = crate::caps::tests::IW_LIST
            .replace("[36] (20.0 dBm)", "[36] (disabled)")
            .replace("[40] (20.0 dBm)", "[40] (disabled)")
            .replace("[48] (20.0 dBm)", "[48] (disabled)");
        let p = plans(&caps(false, false, &iw), &HotspotPrefs::default());
        assert_eq!((p[0].channel, p[0].ht40), (44, false));
        // unknown driver: contract channels, HT20, preferred channel out of range ignored
        let prefs = HotspotPrefs {
            channel_5ghz: 149,
            channel_24ghz: 13,
            ..HotspotPrefs::default()
        };
        let p = plans(&Capabilities::default(), &prefs);
        let got: Vec<(Band, u8, bool)> = p.iter().map(|p| (p.band, p.channel, p.ht40)).collect();
        assert_eq!(
            got,
            vec![
                (Band::Ghz5, 36, false),
                (Band::Ghz5, 40, false),
                (Band::Ghz5, 44, false),
                (Band::Ghz5, 48, false),
                (Band::Ghz24, 1, false)
            ]
        );
        let text = render(&HotspotParams {
            plan: p[4],
            ..params(&Capabilities::default())
        });
        check(&text).unwrap();
        assert!(
            text.contains("hw_mode=g\nchannel=1\n") && text.contains("ht_capab=[SHORT-GI-20]\n")
        );
        assert!(
            text.contains("bssid=02:3c:7a:91:3f:9a\n"),
            "same BSSID on 2.4 GHz"
        );
    }

    #[test]
    fn channels_a_followed_home_network_may_use() {
        assert_eq!(freq_mhz(Band::Ghz5, 40), 5200);
        assert_eq!(freq_mhz(Band::Ghz24, 11), 2462);
        assert_eq!(freq_mhz(Band::Ghz24, 14), 2484);
        assert_eq!(channel_of(5200), Some((Band::Ghz5, 40)));
        assert_eq!(channel_of(2412), Some((Band::Ghz24, 1)));
        assert_eq!(channel_of(2484), Some((Band::Ghz24, 14)));
        assert_eq!(channel_of(2413), None);
        assert_eq!(channel_of(60_480), None);
        let c = caps(false, false, crate::caps::tests::IW_LIST);
        let p = plan_for(&c, Band::Ghz5, 48).unwrap();
        assert!(p.ht40, "48 pairs with 44");
        let text = render(&HotspotParams {
            plan: p,
            ..params(&c)
        });
        check(&text).unwrap();
        assert!(text.contains("channel=48\n") && text.contains("[HT40-]"));
        assert_eq!(
            plan_for(&c, Band::Ghz24, 11),
            Ok(Plan {
                band: Band::Ghz24,
                channel: 11,
                ht40: false
            })
        );
        // 52 is flagged radar in IW_LIST; 100 is DFS in every regulatory domain.
        assert_eq!(plan_for(&c, Band::Ghz5, 52), Err(ChannelBlock::Dfs));
        assert_eq!(
            plan_for(&Capabilities::default(), Band::Ghz5, 100),
            Err(ChannelBlock::Dfs)
        );
        assert_eq!(
            plan_for(&c, Band::Ghz5, 149),
            Err(ChannelBlock::OutsideContract)
        );
        assert_eq!(
            plan_for(&c, Band::Ghz24, 12),
            Err(ChannelBlock::OutsideContract)
        );
        let iw = crate::caps::tests::IW_LIST.replace("[44] (20.0 dBm)", "[44] (no IR)");
        let c = caps(false, false, &iw);
        assert_eq!(plan_for(&c, Band::Ghz5, 44), Err(ChannelBlock::Driver));
        assert!(
            !plan_for(&c, Band::Ghz5, 48).unwrap().ht40,
            "partner 44 unusable"
        );
    }

    #[test]
    fn check_rejects_weak_configs() {
        let good = render(&params(&caps(false, false, crate::caps::tests::IW_LIST)));
        for (from, to) in [
            ("wpa=2\n", "wpa=3\n"),
            ("wpa=2\n", ""),
            ("rsn_pairwise=CCMP\n", "rsn_pairwise=CCMP TKIP\n"),
            (
                "rsn_pairwise=CCMP\n",
                "rsn_pairwise=CCMP\nwpa_pairwise=TKIP\n",
            ),
            (
                "wpa_passphrase=k7m2p-xq4rt-9hnwe-c3vja\n",
                "wpa_passphrase=12345678\n",
            ),
            ("wpa_passphrase=k7m2p-xq4rt-9hnwe-c3vja\n", ""),
            ("wpa_key_mgmt=WPA-PSK\n", "wpa_key_mgmt=WPA-PSK SAE\n"),
            ("channel=36\n", "channel=149\n"),
            ("ssid=DTT-A800S-3F9A\n", "ssid=70mai_A800S\n"),
            ("auth_algs=1\n", "auth_algs=3\n"),
            ("ap_isolate=1\n", "ap_isolate=1\nwps_state=2\n"),
            ("ap_isolate=1\n", "ap_isolate=1\nap_isolate=0\n"),
        ] {
            let bad = good.replacen(from, to, 1);
            assert_ne!(bad, good);
            assert!(check(&bad).is_err(), "accepted {to:?}");
        }
    }
}
