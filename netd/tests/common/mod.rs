//! A fake camera for the integration tests: hostapd 2.7 without SAE/PMF (as found in firmware
//! 2.2.31ww, docs/PHASE0.md E9), an `iw` that reports AP mode and channels 36–48 (plus DFS 100
//! and 149, outside the contract), no netfilter.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use netd::fake::FakeSys;
use netd::sys::CmdOutput;

/// A documentation MAC (RFC 7042, 00-00-5E-00-53-xx), never a real device.
pub const HW_MAC: &str = "00:00:5e:00:53:2c";

/// `iw phy` (synthetic). `combos` adds an AP + managed interface combination.
pub fn iw(combos: bool) -> String {
    let mut s = String::from(
        "Wiphy phy0
\tSupported Ciphers:
\t\t* TKIP (00-0f-ac:2)
\t\t* CCMP (00-0f-ac:4)
\tSupported interface modes:
\t\t * managed
\t\t * AP
\tBand 1:
\t\tCapabilities: 0x1862
\t\t\tHT20/HT40
\t\tFrequencies:
\t\t\t* 2412 MHz [1] (20.0 dBm)
\t\t\t* 2437 MHz [6] (20.0 dBm)
\t\t\t* 2462 MHz [11] (20.0 dBm)
\tBand 2:
\t\tCapabilities: 0x1862
\t\t\tHT20/HT40
\t\tFrequencies:
\t\t\t* 5180 MHz [36] (20.0 dBm)
\t\t\t* 5200 MHz [40] (20.0 dBm)
\t\t\t* 5220 MHz [44] (20.0 dBm)
\t\t\t* 5240 MHz [48] (20.0 dBm)
\t\t\t* 5500 MHz [100] (20.0 dBm) (no IR, radar detection)
\t\t\t* 5745 MHz [149] (20.0 dBm)
",
    );
    if combos {
        s += "\tvalid interface combinations:\n\t\t * #{ managed } <= 1, #{ AP } <= 1,\n\t\t   total <= 2, #channels <= 1\n";
    }
    s
}

/// The fake camera. hostapd stays up unless a test says otherwise.
pub fn camera(combos: bool) -> Arc<FakeSys> {
    let sys = Arc::new(FakeSys::new());
    sys.put("/sys/class/net/wlan0/address", format!("{HW_MAC}\n"));
    sys.put(
        "/usr/sbin/hostapd",
        b"\x7fELF\0bssid\0ap_isolate\0sae_groups\0hostapd v2.7\0",
    );
    sys.on("/usr/sbin/hostapd -v", |_| CmdOutput {
        status: 1,
        stdout: Vec::new(),
        stderr: b"hostapd v2.7\nUser space daemon for IEEE 802.11 AP management\n".to_vec(),
    });
    sys.put(
        "/usr/sbin/wpa_supplicant",
        b"\x7fELF\0sae_password\0wpa_supplicant v2.7\0",
    );
    sys.on_ok("/usr/sbin/wpa_supplicant -v", "wpa_supplicant v2.7\n");
    sys.on_ok("/usr/sbin/iw phy", &iw(combos));
    sys.on_ok("/sbin/ip", "");
    sys
}

/// Netfilter in the kernel and iptables tools; the filter table is kept in the returned string.
pub fn netfilter(sys: &FakeSys) -> Arc<Mutex<String>> {
    sys.put("/proc/net/ip_tables_names", "filter\n");
    sys.put("/usr/sbin/iptables-restore", "");
    sys.put("/usr/sbin/iptables-save", "");
    let table = Arc::new(Mutex::new(String::from(
        "*filter\n:INPUT ACCEPT [0:0]\n:FORWARD ACCEPT [0:0]\n:OUTPUT ACCEPT [0:0]\nCOMMIT\n",
    )));
    let t = table.clone();
    sys.on("/usr/sbin/iptables-save", move |_| {
        CmdOutput::success(t.lock().unwrap().clone())
    });
    let t = table.clone();
    sys.on("/usr/sbin/iptables-restore", move |c| {
        if c.args.first().map(String::as_str) != Some("--test") {
            *t.lock().unwrap() =
                String::from_utf8_lossy(c.stdin.as_deref().unwrap_or_default()).into_owned();
        }
        CmdOutput::success("")
    });
    table
}

/// Lines of the fake's command log that start with `prefix`.
pub fn cmds(sys: &FakeSys, prefix: &str) -> Vec<String> {
    sys.log()
        .into_iter()
        .filter(|l| l.starts_with(prefix))
        .collect()
}
