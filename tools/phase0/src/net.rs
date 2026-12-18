//! `phase0-host net OUTDIR`: the network and CPU answers of PHASE0 step 7 (PLAN §11 S1–S3)
//! from the files `phase0.sh info` collects. Markdown for docs/PHASE0.md.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::Path;

use netd::caps::DriverCaps;

use crate::py;

/// Kernel options that decide S1 (firewall), IPv6 handling and the build target.
const KCONFIG_NET: [&str; 20] = [
    "CONFIG_NETFILTER",
    "CONFIG_NETFILTER_ADVANCED",
    "CONFIG_NF_CONNTRACK",
    "CONFIG_NETFILTER_XT_MATCH_CONNTRACK",
    "CONFIG_IP_NF_IPTABLES",
    "CONFIG_IP_NF_FILTER",
    "CONFIG_IP6_NF_IPTABLES",
    "CONFIG_IP6_NF_FILTER",
    "CONFIG_NF_TABLES",
    "CONFIG_IPV6",
    "CONFIG_NET_SCHED",
    "CONFIG_BRIDGE",
    "CONFIG_CFG80211",
    "CONFIG_MAC80211",
    "CONFIG_CPU_V7",
    "CONFIG_VFP",
    "CONFIG_VFPv3",
    "CONFIG_NEON",
    "CONFIG_KERNEL_MODE_NEON",
    "CONFIG_ARM_LPAE",
];

/// ARM (32-bit) `AT_HWCAP` bits, linux/arch/arm/include/uapi/asm/hwcap.h.
const HWCAP: [(u32, &str); 22] = [
    (1 << 0, "swp"),
    (1 << 1, "half"),
    (1 << 2, "thumb"),
    (1 << 3, "26bit"),
    (1 << 4, "fastmult"),
    (1 << 5, "fpa"),
    (1 << 6, "vfp"),
    (1 << 7, "edsp"),
    (1 << 8, "java"),
    (1 << 9, "iwmmxt"),
    (1 << 10, "crunch"),
    (1 << 11, "thumbee"),
    (1 << 12, "neon"),
    (1 << 13, "vfpv3"),
    (1 << 14, "vfpv3d16"),
    (1 << 15, "tls"),
    (1 << 16, "vfpv4"),
    (1 << 17, "idiva"),
    (1 << 18, "idivt"),
    (1 << 19, "vfpd32"),
    (1 << 20, "lpae"),
    (1 << 21, "evtstrm"),
];
const HWCAP2: [(u32, &str); 5] = [
    (1 << 0, "aes"),
    (1 << 1, "pmull"),
    (1 << 2, "sha1"),
    (1 << 3, "sha2"),
    (1 << 4, "crc32"),
];
const AT_HWCAP: u32 = 16;
const AT_HWCAP2: u32 = 26;

fn read(dir: &Path, name: &str) -> Option<String> {
    py::read_text(&dir.join(name))
}

/// A socket from `/proc/net/{tcp,udp}{,6}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sock {
    pub proto: String,
    pub addr: String,
    pub port: u16,
    pub inode: String,
}

/// `0100007F` → `127.0.0.1`; 32 hex digits → IPv6 (four little-endian words).
fn proc_addr(hex: &str) -> Option<String> {
    let word = |h: &str| u32::from_str_radix(h, 16).ok().map(u32::swap_bytes);
    match hex.len() {
        8 => {
            let b = word(hex)?.to_be_bytes();
            Some(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]))
        }
        32 => {
            let mut b = [0u8; 16];
            for i in 0..4 {
                b[i * 4..i * 4 + 4].copy_from_slice(&word(&hex[i * 8..i * 8 + 8])?.to_be_bytes());
            }
            Some(std::net::Ipv6Addr::from(b).to_string())
        }
        _ => None,
    }
}

/// Listening TCP sockets and bound UDP sockets from `proc_net_sockets.txt` (`path:line`).
pub fn parse_sockets(text: &str) -> Vec<Sock> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((path, rest)) = line.split_once(':') else {
            continue;
        };
        let proto = path.rsplit('/').next().unwrap_or("").to_string();
        let f: Vec<&str> = rest.split_whitespace().collect();
        if f.len() < 10 || f[0] == "sl" {
            continue;
        }
        let listening = match proto.as_str() {
            "tcp" | "tcp6" => f[3] == "0A",
            "udp" | "udp6" | "raw" | "raw6" => f[3] == "07",
            _ => false,
        };
        if !listening {
            continue;
        }
        let Some((a, p)) = f[1].split_once(':') else {
            continue;
        };
        let (Some(addr), Ok(port)) = (proc_addr(a), u16::from_str_radix(p, 16)) else {
            continue;
        };
        out.push(Sock {
            proto,
            addr,
            port,
            inode: f[9].to_string(),
        });
    }
    out.sort_by(|a, b| (a.port, &a.proto).cmp(&(b.port, &b.proto)));
    out.dedup();
    out
}

/// inode → `pid comm` from `socket_owners.txt` (`PID COMM [INODE]`).
pub fn parse_owners(text: &str) -> HashMap<String, String> {
    let mut m: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if let [pid, comm, ino] = f[..] {
            let ino = ino.trim_start_matches('[').trim_end_matches(']');
            m.entry(ino.to_string())
                .and_modify(|v| {
                    if !v.split(", ").any(|x| x == format!("{pid} {comm}")) {
                        v.push_str(&format!(", {pid} {comm}"));
                    }
                })
                .or_insert(format!("{pid} {comm}"));
        }
    }
    m
}

fn reach(addr: &str) -> &'static str {
    if addr.starts_with("127.") || addr == "::1" {
        "no (loopback)"
    } else if addr == "0.0.0.0" || addr == "::" {
        "yes (all interfaces)"
    } else {
        "only on that address"
    }
}

/// Well-known ports of the stock firmware (docs/PHASE0.md E9).
fn port_note(proto: &str, port: u16) -> &'static str {
    match (proto.starts_with("tcp"), port) {
        (true, 554) => "RTSP (live555 in cardv)",
        (true, 80) => "vendor web/CGI (goahead)",
        (true, 8080) => "camweb, or the live555 RTSP-over-HTTP port",
        (true, 23) => "telnet (350d config.txt telnet=1)",
        (true, 21) => "FTP with write access to / (350d ftpd=1)",
        (false, 67) => "DHCP server (udhcpd)",
        (false, 68) => "DHCP client",
        (false, 53) => "DNS",
        (false, 5353) => "mDNS",
        _ => "",
    }
}

/// `wifi_bins.txt`: one block per program.
pub fn parse_bins(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut cur = String::new();
    for l in text.lines() {
        if let Some(n) = l.strip_prefix("name=") {
            cur = n.trim().to_string();
            continue;
        }
        if cur.is_empty() {
            continue;
        }
        let e = out.entry(cur.clone()).or_default();
        if let Some(m) = l.strip_prefix("marker ")
            && let Some((k, v)) = m.split_once('=')
        {
            e.insert(format!("marker:{k}"), v.to_string());
        } else if let Some((k, v)) = l.split_once('=') {
            e.insert(k.to_string(), v.trim().to_string());
        }
    }
    out
}

fn kconfig(dir: &Path) -> Option<String> {
    let raw = std::fs::read(dir.join("config.gz")).ok()?;
    let mut text = Vec::new();
    flate2::read::MultiGzDecoder::new(&raw[..])
        .read_to_end(&mut text)
        .ok()?;
    Some(py::latin1(&text))
}

fn kconfig_value(text: &str, k: &str) -> String {
    let set = format!("{k}=");
    let unset = format!("# {k} is not set");
    text.split('\n')
        .find_map(|l| {
            if let Some(v) = l.strip_prefix(&set) {
                Some(v.to_string())
            } else if l == unset {
                Some("n".into())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "absent".into())
}

/// `(AT_HWCAP, AT_HWCAP2)` from a 32-bit `/proc/self/auxv` (pairs of little-endian u32).
pub fn parse_auxv(b: &[u8]) -> (Option<u32>, Option<u32>) {
    let (mut h1, mut h2) = (None, None);
    for c in b.as_chunks::<8>().0 {
        let t = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        let v = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        match t {
            0 => break,
            AT_HWCAP => h1 = Some(v),
            AT_HWCAP2 => h2 = Some(v),
            _ => {}
        }
    }
    (h1, h2)
}

fn names(v: u32, table: &[(u32, &'static str)]) -> Vec<&'static str> {
    table
        .iter()
        .filter(|(b, _)| v & b != 0)
        .map(|(_, n)| *n)
        .collect()
}

fn cpu_part(cpuinfo: &str) -> Option<(String, &'static str)> {
    let part = cpuinfo.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == "CPU part").then(|| v.trim().to_lowercase())
    })?;
    let name = match part.as_str() {
        "0xc05" => "Cortex-A5",
        "0xc07" => "Cortex-A7",
        "0xc08" => "Cortex-A8",
        "0xc09" => "Cortex-A9",
        "0xc0d" | "0xc0e" => "Cortex-A17",
        "0xc0f" => "Cortex-A15",
        "0xd03" => "Cortex-A53",
        _ => "unknown",
    };
    Some((part, name))
}

pub fn cmd_net(outdir: &str) -> i32 {
    let dir = Path::new(outdir).join("info");
    if !dir.is_dir() {
        println!(
            "{}: no info/ folder (run phase0.sh info)\n\nRESULT: FAIL",
            dir.display()
        );
        return 1;
    }
    println!("# Network and CPU facts ({outdir})\n");

    // ------------------------------------------------------------------ S1
    println!("## S1: services reachable from the hotspot\n");
    let socks = read(&dir, "proc_net_sockets.txt").map(|t| parse_sockets(&t));
    let owners = read(&dir, "socket_owners.txt")
        .map(|t| parse_owners(&t))
        .unwrap_or_default();
    let mut exposed = Vec::new();
    match &socks {
        None => println!("proc_net_sockets.txt missing (phase0.sh older than step 7?)\n"),
        Some(s) if s.is_empty() => println!("No listening sockets in /proc/net.\n"),
        Some(s) => {
            println!("| proto | address | port | process | reachable from Wi-Fi | note |");
            println!("|---|---|---|---|---|---|");
            for k in s {
                let who = owners.get(&k.inode).map_or("?", String::as_str);
                let r = reach(&k.addr);
                println!(
                    "| {} | {} | {} | {} | {} | {} |",
                    k.proto,
                    k.addr,
                    k.port,
                    who,
                    r,
                    port_note(&k.proto, k.port)
                );
                if !r.starts_with("no") && !(k.proto.starts_with("udp") && k.port == 67) {
                    exposed.push(format!("{}/{} ({who})", k.proto, k.port));
                }
            }
            println!();
        }
    }

    let nf = read(&dir, "netfilter.txt").unwrap_or_default();
    let present = |f: &str| nf.lines().any(|l| l == format!("present /proc/net/{f}"));
    let tool = |t: &str| {
        nf.lines()
            .find_map(|l| l.strip_prefix(&format!("tool {t}=")))
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(String::from)
    };
    let kc = kconfig(&dir);
    println!("Netfilter:");
    if nf.is_empty() {
        println!("- netfilter.txt missing");
    }
    for f in [
        "ip_tables_names",
        "ip6_tables_names",
        "nf_conntrack",
        "if_inet6",
    ] {
        println!(
            "- /proc/net/{f}: {}",
            if present(f) { "present" } else { "absent" }
        );
    }
    let tools: Vec<String> = [
        "iptables",
        "iptables-restore",
        "iptables-save",
        "iptables-legacy-restore",
        "ip6tables-restore",
        "xtables-multi",
        "xtables-legacy-multi",
        "nft",
        "tc",
    ]
    .iter()
    .filter_map(|t| tool(t).map(|p| format!("{t} ({p})")))
    .collect();
    println!(
        "- tools: {}",
        if tools.is_empty() {
            "none".to_string()
        } else {
            tools.join(", ")
        }
    );
    let kos = read(&dir, "ko_files.txt").unwrap_or_default();
    let nf_ko: Vec<&str> = kos
        .lines()
        .filter(|l| {
            ["ip_tables", "iptable_", "nf_", "x_tables", "xt_"]
                .iter()
                .any(|n| l.contains(n))
        })
        .collect();
    println!(
        "- netfilter modules on the camera: {}",
        if nf_ko.is_empty() {
            "none".to_string()
        } else {
            nf_ko.join(", ")
        }
    );
    match &kc {
        Some(t) => {
            println!("- kernel config:");
            for k in KCONFIG_NET {
                println!("  - {k}={}", kconfig_value(t, k));
            }
        }
        None => println!("- kernel config: no /proc/config.gz"),
    }
    let restore = tool("iptables-restore").or_else(|| tool("iptables-legacy-restore"));
    let s1 = if present("ip_tables_names") && restore.is_some() {
        "POSSIBLE: netfilter is in the kernel and iptables-restore exists; netd applies its rules (CONTRACTS S1)."
    } else if present("ip_tables_names") {
        "KERNEL READY, NO TOOL: netfilter is in the kernel but there is no iptables-restore; the stopgap needs a static one in dtt-net/bin/ (licence decision)."
    } else if kc
        .as_deref()
        .is_some_and(|t| kconfig_value(t, "CONFIG_IP_NF_IPTABLES") == "m")
    {
        "MODULE ONLY: ip_tables is a module that is not loaded and not shipped; S1 by firewall is not possible on the stock kernel."
    } else {
        "NOT POSSIBLE: no netfilter in this kernel. S1 needs the services themselves to stop listening on Wi-Fi (our own firmware, Phase 2), not a firewall."
    };
    println!("\nVerdict S1 firewall: {s1}");
    if !exposed.is_empty() {
        println!("Exposed on Wi-Fi besides DHCP: {}", exposed.join(", "));
    }

    // ------------------------------------------------------------------ S3
    println!("\n## S3: Wi-Fi security the stock programs can do\n");
    let bins = read(&dir, "wifi_bins.txt")
        .map(|t| parse_bins(&t))
        .unwrap_or_default();
    let yes = |b: &str, m: &str| {
        bins.get(b)
            .and_then(|e| e.get(&format!("marker:{m}")))
            .map(String::as_str)
            == Some("yes")
    };
    for b in ["hostapd", "wpa_supplicant", "iw"] {
        match bins.get(b) {
            Some(e) if e.get("path").is_some_and(|p| p != "absent") => {
                println!(
                    "- {b}: {} sha256 {} version `{}`",
                    e["path"],
                    e.get("sha256").map_or("?", String::as_str),
                    e.get("version").map_or("?", |v| v.trim())
                );
                let mut ms: Vec<(&String, &String)> =
                    e.iter().filter(|(k, _)| k.starts_with("marker:")).collect();
                ms.sort();
                if !ms.is_empty() {
                    let list: Vec<String> = ms
                        .iter()
                        .map(|(k, v)| format!("{}={v}", k.trim_start_matches("marker:")))
                        .collect();
                    println!("  - built-in keywords: {}", list.join(", "));
                }
            }
            _ => println!("- {b}: not found"),
        }
    }
    let iw = read(&dir, "iw_phy.txt")
        .filter(|t| t.contains("Wiphy"))
        .or_else(|| read(&dir, "iw_list.txt"))
        .unwrap_or_default();
    let d = DriverCaps::parse_iw(&iw);
    if d.known {
        println!(
            "- driver (iw): AP mode {}, CCMP {}, BIP-CMAC (PMF) {}, VHT {}, AP + station at once {}",
            d.ap_mode, d.ccmp, d.bip_cmac, d.vht, d.ap_and_station
        );
        println!(
            "  - usable 5 GHz channels: {:?}; 2.4 GHz: {:?}",
            d.channels_5ghz, d.channels_24ghz
        );
        let grant: Vec<u8> = [36, 40, 44, 48]
            .into_iter()
            .filter(|c| d.channels_5ghz.contains(c))
            .collect();
        println!(
            "  - CONTRACTS 5 GHz channels 36–48 usable: {grant:?}; HT40 on 5 GHz: {}",
            d.ht40_5ghz
        );
    } else {
        println!("- driver (iw): no `iw phy`/`iw list` output");
    }
    let sae = yes("hostapd", "sae_password") && yes("hostapd", "ieee80211w") && d.bip_cmac;
    let pmf = yes("hostapd", "ieee80211w") && d.bip_cmac;
    let s3 = if sae {
        "WPA3-SAE transition with PMF possible (netd turns it on)."
    } else if pmf {
        "WPA2-PSK with PMF; no SAE in this hostapd."
    } else if bins.contains_key("hostapd") {
        "WPA2-PSK (CCMP) only: hostapd was built without SAE/PMF or the driver lacks BIP-CMAC. WPA3 needs our own hostapd build (Phase 2)."
    } else {
        "unknown (wifi_bins.txt missing)"
    };
    println!("\nVerdict S3: {s3}");
    if yes("hostapd", "wps_state") || yes("hostapd", "dpp_connector") {
        println!("Note: WPS or DPP is compiled in; netd never enables either.");
    }

    // ------------------------------------------------------------------ S2
    println!("\n## S2: where the hotspot passphrase lives (shapes only)\n");
    match read(&dir, "passphrase_locations.txt") {
        None => println!("passphrase_locations.txt missing"),
        Some(t) => {
            let mut files = false;
            for l in t.lines() {
                if l.starts_with("files that mention") {
                    files = true;
                    println!("- {l}");
                } else if files {
                    println!("  - {l}");
                } else {
                    println!("- {l}");
                }
            }
            let shape = |line: &str| -> HashMap<String, String> {
                line.split_whitespace()
                    .filter_map(|w| w.split_once('='))
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect()
            };
            let run = t
                .lines()
                .find_map(|l| l.strip_prefix("/tmp/hostapd.conf wpa_passphrase: "))
                .map(shape)
                .unwrap_or_default();
            let kind = run.get("kind").map_or("unknown", String::as_str);
            let len: usize = run.get("len").and_then(|v| v.parse().ok()).unwrap_or(0);
            let s2 = match kind {
                "known-default" => {
                    "AT RISK: the running hotspot uses a published default passphrase.".to_string()
                }
                "digits-only" => format!(
                    "WEAK: {len} digits (about {:.0} bits; offline-crackable from one captured handshake). Per-camera passphrase needed.",
                    len as f64 * 10f64.log2()
                ),
                "contracts-format" => {
                    "OK: the running hotspot uses a CONTRACTS-format passphrase.".into()
                }
                "empty" => "OPEN or not running: no wpa_passphrase in /tmp/hostapd.conf.".into(),
                _ => format!("{kind}, {len} characters: check by hand."),
            };
            println!("\nVerdict S2: {s2}");
        }
    }

    // ------------------------------------------------------------------ CPU
    println!("\n## CPU\n");
    let cpuinfo = read(&dir, "cpuinfo.txt").unwrap_or_default();
    let features = cpuinfo.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == "Features").then(|| v.trim().to_string())
    });
    let cores = cpuinfo
        .lines()
        .filter(|l| {
            l.split_once(':')
                .is_some_and(|(k, _)| k.trim() == "processor")
        })
        .count();
    println!("- cores in /proc/cpuinfo: {cores}");
    println!("- Features: {}", features.as_deref().unwrap_or("?"));
    let part = cpu_part(&cpuinfo);
    if let Some((p, n)) = &part {
        println!("- CPU part {p}: {n}");
    }
    if let Some(u) = read(&dir, "uname.txt") {
        println!("- uname: {}", u.lines().next().unwrap_or("").trim());
    }
    let (h1, h2) = std::fs::read(dir.join("auxv.bin"))
        .map(|b| parse_auxv(&b))
        .unwrap_or((None, None));
    match h1 {
        Some(v) => println!("- AT_HWCAP 0x{v:08x}: {}", names(v, &HWCAP).join(" ")),
        None => println!("- AT_HWCAP: auxv.bin missing or without AT_HWCAP"),
    }
    if let Some(v) = h2 {
        println!("- AT_HWCAP2 0x{v:08x}: {}", names(v, &HWCAP2).join(" "));
    }
    let neon = h1.is_some_and(|v| v & (1 << 12) != 0)
        || features
            .as_deref()
            .is_some_and(|f| f.split_whitespace().any(|x| x == "neon"));
    let vfpv4 = h1.is_some_and(|v| v & (1 << 16) != 0)
        || features
            .as_deref()
            .is_some_and(|f| f.split_whitespace().any(|x| x == "vfpv4"));
    let target = match (&part, neon, vfpv4) {
        (Some((_, "Cortex-A7")), true, true) => {
            "`-C target-cpu=cortex-a7` (NEON, VFPv4, integer divide) is safe for product builds."
        }
        (_, true, _) => {
            "NEON present: `-C target-feature=+neon` is safe; pick target-cpu from the CPU part."
        }
        _ => "keep the baseline armv7-unknown-linux-musleabihf (no NEON confirmed).",
    };
    println!("\nBuild target: {target}");
    println!("\nRESULT: DONE (informational)");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_net_lines() {
        let t = "/proc/net/tcp:  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
/proc/net/tcp:   0: 00000000:022A 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1001 1 c0000000 100 0 0 10 0\n\
/proc/net/tcp:   1: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1003 1 c0000000 100 0 0 10 0\n\
/proc/net/tcp:   2: 0101A8C0:0050 0201A8C0:C350 01 00000000:00000000 00:00000000 00000000     0        0 1004 1 c0000000 100 0 0 10 0\n\
/proc/net/udp:   5: 00000000:0043 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 1005 2 c0000000 0\n\
/proc/net/tcp6:   0: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1006 1 c0000000 100 0 0 10 0\n";
        let s = parse_sockets(t);
        let short: Vec<(String, String, u16, String)> = s
            .iter()
            .map(|k| (k.proto.clone(), k.addr.clone(), k.port, k.inode.clone()))
            .collect();
        assert_eq!(
            short,
            vec![
                ("udp".into(), "0.0.0.0".into(), 67, "1005".into()),
                ("tcp6".into(), "::".into(), 80, "1006".into()),
                ("tcp".into(), "0.0.0.0".into(), 554, "1001".into()),
                ("tcp".into(), "127.0.0.1".into(), 8080, "1003".into()),
            ]
        );
        assert_eq!(proc_addr("0101A8C0").as_deref(), Some("192.168.1.1"));
    }

    #[test]
    fn owners_and_auxv() {
        let o = parse_owners("42 cardv [1001]\n42 cardv [1001]\n43 goahead [1002]\n");
        assert_eq!(o["1001"], "42 cardv");
        let mut b = Vec::new();
        for (t, v) in [(6u32, 4096u32), (16, 0x0003_70d7), (26, 0x10), (0, 0)] {
            b.extend(t.to_le_bytes());
            b.extend(v.to_le_bytes());
        }
        let (h1, h2) = parse_auxv(&b);
        assert_eq!((h1, h2), (Some(0x0003_70d7), Some(0x10)));
        let n = names(h1.unwrap(), &HWCAP);
        assert!(n.contains(&"neon") && n.contains(&"vfpv4") && n.contains(&"idiva"));
        assert_eq!(names(0x10, &HWCAP2), vec!["crc32"]);
    }
}
