//! What this camera can do: hostapd and wpa_supplicant build options, the Wi-Fi driver's
//! channels and ciphers (`iw phy`), and netfilter. Every security choice is gated on these
//! (WPA3-SAE and PMF only when supported, firewall only when netfilter exists).
//!
//! Build options are read from the binaries themselves. hostapd's and wpa_supplicant's config
//! parsers only contain an option name when the feature is compiled in (`#ifdef CONFIG_SAE`
//! around `sae_password`, `CONFIG_IEEE80211W` around `ieee80211w` in 2.7; checked against the
//! v2.7 sources), and option names are separate NUL-terminated strings in the binary. The stock
//! v2.7 binaries of firmware 2.2.31ww have neither (docs/PHASE0.md, Evidence E9).
//!
//! From 2.10 that is not enough for SAE: `sae_password` is also named outside the parser
//! (hostapd's control interface, wpa_supplicant's network fields), so it is there without
//! `CONFIG_SAE`. SAE additionally needs a message that only SAE code prints:
//! [`HOSTAPD_SAE_MARKER`] and [`SUPPLICANT_SAE_MARKER`]. Both were compared between the 2.12
//! builds of the DTT OS image with and without SAE (19 Dec 2026). A build without debug messages
//! (`CONFIG_NO_STDOUT_DEBUG`) reads as no SAE, which is the safe side: WPA2-PSK.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::sys::{Cmd, Sys};

/// hostapd build options that matter for the hotspot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HostapdCaps {
    pub found: bool,
    pub version: Option<String>,
    /// `CONFIG_SAE` (WPA3-Personal).
    pub sae: bool,
    /// `CONFIG_IEEE80211W` (protected management frames). Always on from v2.10.
    pub pmf: bool,
    pub wps: bool,
    pub dpp: bool,
    pub ieee80211ac: bool,
}

/// wpa_supplicant build options that matter for home Wi-Fi.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SupplicantCaps {
    pub found: bool,
    pub version: Option<String>,
    pub pmf: bool,
    /// SAE needs PMF; `sae_password` exists even without `CONFIG_SAE`, so this is
    /// `pmf && sae_password && SUPPLICANT_SAE_MARKER` (an upper bound, confirmed only by
    /// connecting).
    pub sae: bool,
}

/// Driver facts from `iw phy` (`iw list`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DriverCaps {
    /// False when `iw` was missing or printed nothing usable: callers then assume the
    /// conservative defaults (HT20, CCMP only, no PMF, channels from the contract).
    pub known: bool,
    pub ap_mode: bool,
    pub ccmp: bool,
    /// BIP-CMAC-128 (`00-0f-ac:6`), needed for PMF.
    pub bip_cmac: bool,
    /// Channels usable for an access point (not disabled, no-IR, passive or radar).
    pub channels_5ghz: Vec<u8>,
    pub channels_24ghz: Vec<u8>,
    /// 5 GHz channels flagged `radar detection` (DFS): never usable for the hotspot.
    pub radar_5ghz: Vec<u8>,
    pub ht40_5ghz: bool,
    pub vht: bool,
    /// A valid interface combination allows an access point and a station at once.
    pub ap_and_station: bool,
}

/// Netfilter as seen from userland.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NetfilterCaps {
    /// `/proc/net/ip_tables_names` exists: iptables (legacy) is in the kernel.
    pub ip_tables: bool,
    pub ip6_tables: bool,
    /// `/proc/net/nf_conntrack` exists.
    pub conntrack: bool,
    /// `/proc/net/if_inet6` exists: the kernel has IPv6.
    pub ipv6: bool,
    pub iptables_restore: Option<PathBuf>,
    pub iptables_save: Option<PathBuf>,
    pub ip6tables_restore: Option<PathBuf>,
    pub ip6tables_save: Option<PathBuf>,
}

/// Everything at once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub hostapd: HostapdCaps,
    pub supplicant: SupplicantCaps,
    pub driver: DriverCaps,
    pub netfilter: NetfilterCaps,
}

impl Capabilities {
    /// WPA3-SAE transition mode on the hotspot: SAE and PMF in hostapd and BIP in the driver.
    pub fn hotspot_sae(&self) -> bool {
        self.hostapd.sae && self.hotspot_pmf()
    }

    /// Optional PMF (`ieee80211w=1`) on the hotspot.
    pub fn hotspot_pmf(&self) -> bool {
        self.hostapd.pmf && self.driver.known && self.driver.bip_cmac
    }

    pub fn home_pmf(&self) -> bool {
        self.supplicant.pmf && self.driver.known && self.driver.bip_cmac
    }

    pub fn home_sae(&self) -> bool {
        self.supplicant.sae && self.home_pmf()
    }
}

/// hostapd's parser error for `sae_password`, inside its `#ifdef CONFIG_SAE`.
pub const HOSTAPD_SAE_MARKER: &str = "Line %d: Invalid sae_password";
/// wpa_supplicant's debug line when it picks SAE, inside `#ifdef CONFIG_SAE`.
pub const SUPPLICANT_SAE_MARKER: &str = "RSN: using KEY_MGMT SAE";

/// True when `bin` contains `name` as a whole NUL-terminated string.
pub fn has_cstring(bin: &[u8], name: &str) -> bool {
    let mut needle = Vec::with_capacity(name.len() + 2);
    needle.push(0);
    needle.extend_from_slice(name.as_bytes());
    needle.push(0);
    bin.windows(needle.len()).any(|w| w == needle.as_slice())
}

/// The `<prog> vX.Y` line of `-v` output.
fn version_line(out: &str, prog: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| l.starts_with(&format!("{prog} v")))
        .map(String::from)
}

impl HostapdCaps {
    pub fn from_binary(bin: &[u8], version_output: &str) -> HostapdCaps {
        HostapdCaps {
            found: true,
            version: version_line(version_output, "hostapd"),
            sae: has_cstring(bin, "sae_password") && has_cstring(bin, HOSTAPD_SAE_MARKER),
            pmf: has_cstring(bin, "ieee80211w"),
            wps: has_cstring(bin, "wps_state"),
            dpp: has_cstring(bin, "dpp_connector"),
            ieee80211ac: has_cstring(bin, "ieee80211ac"),
        }
    }
}

impl SupplicantCaps {
    pub fn from_binary(bin: &[u8], version_output: &str) -> SupplicantCaps {
        let pmf = has_cstring(bin, "ieee80211w");
        SupplicantCaps {
            found: true,
            version: version_line(version_output, "wpa_supplicant"),
            pmf,
            sae: pmf && has_cstring(bin, "sae_password") && has_cstring(bin, SUPPLICANT_SAE_MARKER),
        }
    }
}

impl DriverCaps {
    /// Parses `iw phy` / `iw list` output (first wiphy only).
    pub fn parse_iw(text: &str) -> DriverCaps {
        #[derive(PartialEq)]
        enum Sec {
            None,
            Ciphers,
            Modes,
            Combos,
        }
        let mut c = DriverCaps::default();
        let mut sec = Sec::None;
        let mut combos: Vec<String> = Vec::new();
        let mut phys = 0;
        for raw in text.lines() {
            let line = raw.trim();
            if raw.starts_with("Wiphy ") {
                phys += 1;
                if phys > 1 {
                    break;
                }
                continue;
            }
            let depth = raw.len() - raw.trim_start_matches('\t').len();
            if depth <= 1 && !line.is_empty() && !line.starts_with('*') {
                // a new top-level item of the wiphy
                sec = Sec::None;
                if line.starts_with("Supported Ciphers") {
                    sec = Sec::Ciphers;
                } else if line.starts_with("Supported interface modes") {
                    sec = Sec::Modes;
                } else if line.starts_with("valid interface combinations") {
                    sec = Sec::Combos;
                }
            }
            match sec {
                Sec::Ciphers => {
                    if line.contains("00-0f-ac:4") {
                        c.ccmp = true;
                    }
                    if line.contains("00-0f-ac:6") {
                        c.bip_cmac = true;
                    }
                }
                Sec::Modes => {
                    if line.trim_start_matches('*').trim() == "AP" {
                        c.ap_mode = true;
                    }
                }
                Sec::Combos => {
                    if line.starts_with('*') {
                        combos.push(line.to_string());
                    } else if let Some(last) = combos.last_mut() {
                        last.push(' ');
                        last.push_str(line);
                    }
                }
                Sec::None => {}
            }
            if line.starts_with("VHT Capabilities") {
                c.vht = true;
            }
            if let Some((freq, chan, flags)) = parse_freq_line(line) {
                let usable = !["disabled", "no IR", "passive scanning", "radar detection"]
                    .iter()
                    .any(|f| flags.contains(f));
                if flags.contains("radar detection") && (4900..5900).contains(&freq) {
                    c.radar_5ghz.push(chan);
                }
                if usable {
                    if (2400..2500).contains(&freq) {
                        c.channels_24ghz.push(chan);
                    } else if (4900..5900).contains(&freq) {
                        c.channels_5ghz.push(chan);
                    }
                }
            }
        }
        c.ht40_5ghz = band_has_ht40_5ghz(text);
        c.ap_and_station = combos.iter().any(|k| combo_allows_ap_and_station(k));
        c.known = c.ap_mode || !c.channels_24ghz.is_empty() || !c.channels_5ghz.is_empty();
        c
    }
}

/// `* 5180 MHz [36] (20.0 dBm) (no IR)` → (5180, 36, "(20.0 dBm) (no IR)").
fn parse_freq_line(line: &str) -> Option<(u32, u8, &str)> {
    let rest = line.strip_prefix('*')?.trim_start();
    let (freq, rest) = rest.split_once(" MHz [")?;
    let freq: u32 = freq.trim().split('.').next()?.parse().ok()?;
    let (chan, flags) = rest.split_once(']')?;
    Some((freq, chan.trim().parse().ok()?, flags))
}

fn band_has_ht40_5ghz(text: &str) -> bool {
    text.split("Band ").skip(1).any(|band| {
        band.contains("HT20/HT40")
            && band.lines().any(|l| {
                parse_freq_line(l.trim()).is_some_and(|(f, _, _)| (4900..5900).contains(&f))
            })
    })
}

/// `* #{ managed } <= 2, #{ AP } <= 1, total <= 2, #channels <= 1`.
fn combo_allows_ap_and_station(k: &str) -> bool {
    let has = |m: &str| {
        k.split(['{', '}', ','])
            .map(str::trim)
            .any(|t| t == m || t.split_whitespace().any(|w| w.trim_end_matches(',') == m))
    };
    let total = k
        .split("total <=")
        .nth(1)
        .and_then(|t| t.trim().split(|ch: char| !ch.is_ascii_digit()).next())
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(0);
    has("AP") && has("managed") && total >= 2
}

impl NetfilterCaps {
    /// Reads `/proc/net` and looks for the iptables tools in `dirs`, then the usual places.
    pub fn detect(sys: &dyn Sys, dirs: &[PathBuf]) -> NetfilterCaps {
        let find = |names: &[&str]| -> Option<PathBuf> {
            let std_dirs = ["/usr/sbin", "/sbin", "/usr/bin", "/bin"].map(PathBuf::from);
            dirs.iter()
                .chain(std_dirs.iter())
                .flat_map(|d| names.iter().map(move |n| d.join(n)))
                .find(|p| sys.exists(p))
        };
        NetfilterCaps {
            ip_tables: sys.exists(Path::new("/proc/net/ip_tables_names")),
            ip6_tables: sys.exists(Path::new("/proc/net/ip6_tables_names")),
            conntrack: sys.exists(Path::new("/proc/net/nf_conntrack")),
            ipv6: sys.exists(Path::new("/proc/net/if_inet6")),
            iptables_restore: find(&["iptables-restore", "iptables-legacy-restore"]),
            iptables_save: find(&["iptables-save", "iptables-legacy-save"]),
            ip6tables_restore: find(&["ip6tables-restore", "ip6tables-legacy-restore"]),
            ip6tables_save: find(&["ip6tables-save", "ip6tables-legacy-save"]),
        }
    }
}

/// Paths of the programs probed by [`Capabilities::detect`].
#[derive(Debug, Clone)]
pub struct ProbePaths {
    pub hostapd: PathBuf,
    pub wpa_supplicant: PathBuf,
    pub iw: PathBuf,
    pub phy_iface: String,
    pub tool_dirs: Vec<PathBuf>,
}

impl Capabilities {
    pub fn detect(sys: &dyn Sys, p: &ProbePaths) -> Capabilities {
        let version = |bin: &Path| {
            sys.run(&Cmd::new(bin.display().to_string()).arg("-v"))
                .map(|o| format!("{}\n{}", o.text(), String::from_utf8_lossy(&o.stderr)))
                .unwrap_or_default()
        };
        let hostapd = match sys.read(&p.hostapd) {
            Ok(bin) => HostapdCaps::from_binary(&bin, &version(&p.hostapd)),
            Err(_) => HostapdCaps::default(),
        };
        let supplicant = match sys.read(&p.wpa_supplicant) {
            Ok(bin) => SupplicantCaps::from_binary(&bin, &version(&p.wpa_supplicant)),
            Err(_) => SupplicantCaps::default(),
        };
        let iw = p.iw.display().to_string();
        let driver = sys
            .run(&Cmd::new(&iw).arg("phy"))
            .ok()
            .filter(|o| o.ok())
            .or_else(|| sys.run(&Cmd::new(&iw).arg("list")).ok().filter(|o| o.ok()))
            .map(|o| DriverCaps::parse_iw(&o.text()))
            .unwrap_or_default();
        Capabilities {
            hostapd,
            supplicant,
            driver,
            netfilter: NetfilterCaps::detect(sys, &p.tool_dirs),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `iw list` in the format of iw 4.x–6.x (synthetic: band 1 with channels 1–13, 12–13 no IR;
    /// band 2 with 36–64, 52–64 radar, 149 disabled; CMAC cipher; AP+managed combination).
    pub const IW_LIST: &str = "Wiphy phy0
\tmax # scan SSIDs: 4
\tSupported Ciphers:
\t\t* WEP40 (00-0f-ac:1)
\t\t* WEP104 (00-0f-ac:5)
\t\t* TKIP (00-0f-ac:2)
\t\t* CCMP (00-0f-ac:4)
\t\t* CMAC (00-0f-ac:6)
\tAvailable Antennas: TX 0 RX 0
\tSupported interface modes:
\t\t * IBSS
\t\t * managed
\t\t * AP
\t\t * AP/VLAN
\t\t * monitor
\tBand 1:
\t\tCapabilities: 0x1862
\t\t\tHT20/HT40
\t\t\tStatic SM Power Save
\t\tFrequencies:
\t\t\t* 2412 MHz [1] (20.0 dBm)
\t\t\t* 2417 MHz [2] (20.0 dBm)
\t\t\t* 2422 MHz [3] (20.0 dBm)
\t\t\t* 2427 MHz [4] (20.0 dBm)
\t\t\t* 2432 MHz [5] (20.0 dBm)
\t\t\t* 2437 MHz [6] (20.0 dBm)
\t\t\t* 2442 MHz [7] (20.0 dBm)
\t\t\t* 2447 MHz [8] (20.0 dBm)
\t\t\t* 2452 MHz [9] (20.0 dBm)
\t\t\t* 2457 MHz [10] (20.0 dBm)
\t\t\t* 2462 MHz [11] (20.0 dBm)
\t\t\t* 2467 MHz [12] (20.0 dBm) (no IR)
\t\t\t* 2472 MHz [13] (20.0 dBm) (no IR)
\tBand 2:
\t\tCapabilities: 0x1862
\t\t\tHT20/HT40
\t\tFrequencies:
\t\t\t* 5180 MHz [36] (20.0 dBm)
\t\t\t* 5200 MHz [40] (20.0 dBm)
\t\t\t* 5220 MHz [44] (20.0 dBm)
\t\t\t* 5240 MHz [48] (20.0 dBm)
\t\t\t* 5260 MHz [52] (20.0 dBm) (no IR, radar detection)
\t\t\t* 5745 MHz [149] (disabled)
\tSupported commands:
\t\t * new_interface
\tvalid interface combinations:
\t\t * #{ managed } <= 2, #{ AP } <= 1,
\t\t   total <= 2, #channels <= 1
";

    #[test]
    fn parse_iw_list() {
        let c = DriverCaps::parse_iw(IW_LIST);
        assert!(c.known && c.ap_mode && c.ccmp && c.bip_cmac && c.ht40_5ghz);
        assert!(!c.vht);
        assert_eq!(c.channels_24ghz, (1..=11).collect::<Vec<u8>>());
        assert_eq!(c.channels_5ghz, vec![36, 40, 44, 48]);
        assert_eq!(c.radar_5ghz, vec![52]);
        assert!(c.ap_and_station);
    }

    #[test]
    fn parse_iw_without_cmac_or_combinations() {
        let t = IW_LIST
            .replace("\t\t* CMAC (00-0f-ac:6)\n", "")
            .replace("total <= 2", "total <= 1");
        let c = DriverCaps::parse_iw(&t);
        assert!(!c.bip_cmac && !c.ap_and_station && c.known);
        assert!(!DriverCaps::parse_iw("").known);
        assert!(!DriverCaps::parse_iw("command failed: No such device (-19)").known);
    }

    #[test]
    fn markers_need_whole_strings() {
        let bin = b"\x7fELF\0x\0sae_groups\0ieee80211w_x\0SAE\0hostapd v2.7\0";
        assert!(!has_cstring(bin, "sae_password"));
        assert!(!has_cstring(bin, "ieee80211w"));
        assert!(has_cstring(bin, "sae_groups"));
        let h = HostapdCaps::from_binary(
            bin,
            "hostapd v2.7\nUser space daemon for IEEE 802.11 AP management",
        );
        assert_eq!(h.version.as_deref(), Some("hostapd v2.7"));
        assert!(h.found && !h.sae && !h.pmf);
        let h = HostapdCaps::from_binary(
            b"\0sae_password\0Line %d: Invalid sae_password\0ieee80211w\0wps_state\0",
            "",
        );
        assert!(h.sae && h.pmf && h.wps && !h.dpp && h.version.is_none());
    }

    /// hostapd and wpa_supplicant 2.12 without `CONFIG_SAE` (the DTT OS image, WPA2-PSK
    /// only) still name `sae_password` and always have `ieee80211w`.
    #[test]
    fn sae_password_alone_is_not_sae() {
        let h = HostapdCaps::from_binary(b"\0sae_password\0ieee80211w\0sae_groups\0", "");
        assert!(h.pmf && !h.sae);
        let w = SupplicantCaps::from_binary(b"\0sae_password\0ieee80211w\0sae_pwe\0", "");
        assert!(w.pmf && !w.sae);
        let w = SupplicantCaps::from_binary(
            b"\0sae_password\0ieee80211w\0RSN: using KEY_MGMT SAE\0",
            "",
        );
        assert!(w.pmf && w.sae);
    }
}
