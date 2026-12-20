//! Parsers for the `iw` output netd uses to follow the home network's channel in concurrent
//! mode (README "Concurrent home Wi-Fi"): `iw dev IF scan [dump]`, `iw dev IF link`,
//! `iw dev IF station dump` and `iw dev IF info`. iw is already on the image (netd adds `wlan1` with it).

/// One BSS of a scan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bss {
    /// MHz.
    pub freq: u32,
    /// dBm; -100 when iw printed none.
    pub signal: f32,
}

/// Entries the kernel last saw longer ago than this are ignored (cfg80211 drops them after
/// 30 s too, except the one the station is associated with).
pub const MAX_AGE_MS: u32 = 30_000;

/// `5180`, `5180.0` or `5180 MHz` → 5180.
fn leading_u32(s: &str) -> Option<u32> {
    let d: String = s.trim().chars().take_while(char::is_ascii_digit).collect();
    d.parse().ok()
}

/// iw prints SSID bytes as is, except `\` and non-printable bytes (and a space at either end)
/// as `\xNN`. `\` is always escaped, so this is unambiguous.
fn unescape_ssid(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && b.get(i + 1) == Some(&b'x')
            && let Some(v) = s
                .get(i + 2..i + 4)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 4;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// The BSSes in `iw dev IF scan` / `scan dump` output whose SSID is `ssid`.
pub fn parse_scan(text: &str, ssid: &str) -> Vec<Bss> {
    struct Cur {
        bssid: String,
        freq: Option<u32>,
        signal: f32,
        age_ms: u32,
        ssid: Option<Vec<u8>>,
    }
    // The same BSSID can be listed on its old and its new channel: keep the newest entry.
    let mut found: Vec<(String, u32, Bss)> = Vec::new();
    let flush = |c: Option<Cur>, found: &mut Vec<(String, u32, Bss)>| {
        let Some(Cur {
            bssid,
            freq: Some(freq),
            signal,
            age_ms,
            ssid: Some(s),
        }) = c
        else {
            return;
        };
        if s != ssid.as_bytes() || age_ms > MAX_AGE_MS {
            return;
        }
        let b = Bss { freq, signal };
        match found.iter_mut().find(|(id, _, _)| *id == bssid) {
            Some(e) if age_ms < e.1 => *e = (bssid, age_ms, b),
            Some(_) => {}
            None => found.push((bssid, age_ms, b)),
        }
    };
    let mut cur: Option<Cur> = None;
    for raw in text.lines() {
        if let Some(rest) = raw.strip_prefix("BSS ") {
            flush(cur.take(), &mut found);
            cur = Some(Cur {
                bssid: rest
                    .chars()
                    .take(17)
                    .collect::<String>()
                    .to_ascii_lowercase(),
                freq: None,
                signal: -100.0,
                age_ms: 0,
                ssid: None,
            });
            continue;
        }
        let Some(c) = cur.as_mut() else { continue };
        let line = raw.trim_start();
        if let Some(v) = line.strip_prefix("freq:") {
            c.freq = c.freq.or(leading_u32(v));
        } else if let Some(v) = line.strip_prefix("last seen:") {
            c.age_ms = leading_u32(v).unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("signal:") {
            if let Some(dbm) = v.split_whitespace().next().and_then(|x| x.parse().ok()) {
                c.signal = dbm;
            }
        } else if c.ssid.is_none()
            && let Some(v) = line.strip_prefix("SSID:")
        {
            let v = v
                .strip_prefix(' ')
                .unwrap_or(v)
                .trim_end_matches(['\r', '\n']);
            c.ssid = Some(unescape_ssid(v));
        }
    }
    flush(cur, &mut found);
    found.into_iter().map(|(_, _, b)| b).collect()
}

/// `iw dev IF link`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// Associated, on this frequency (MHz) when iw printed it.
    Connected(Option<u32>),
    NotConnected,
}

pub fn parse_link(text: &str) -> Option<Link> {
    let t = text.trim_start();
    if t.starts_with("Not connected") {
        return Some(Link::NotConnected);
    }
    if !t.starts_with("Connected to") {
        return None;
    }
    let freq = t
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("freq:").and_then(leading_u32));
    Some(Link::Connected(freq))
}

/// Stations associated to an AP interface (`iw dev IF station dump`).
pub fn count_stations(text: &str) -> usize {
    text.lines().filter(|l| l.starts_with("Station ")).count()
}

/// The operating (primary) frequency in `iw dev IF info`:
/// `channel 40 (5200 MHz), width: 40 MHz, center1: 5190 MHz` → 5200. This is where the
/// interface really runs, which can differ from hostapd.conf's `channel=` (hostapd swaps the
/// primary and secondary channel of an HT40 pair when it sees beacons on the secondary only).
pub fn parse_info_freq(text: &str) -> Option<u32> {
    text.lines().find_map(|l| {
        let rest = l.trim_start().strip_prefix("channel ")?;
        let inner = rest.split_once('(')?.1;
        let (num, unit) = inner.split_once(')')?.0.trim().split_once(' ')?;
        (unit.trim() == "MHz").then_some(())?;
        leading_u32(num).filter(|f| *f > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCAN: &str = "BSS 11:22:33:44:55:66(on wlan1)
\tlast seen: 120 ms ago
\tTSF: 1 usec (0d, 00:00:00)
\tfreq: 5200
\tbeacon interval: 100 TUs
\tsignal: -48.00 dBm
\tSSID: Home Net
\tSupported rates: 6.0* 9.0 12.0*
\tBSS Load:
\t\t * station count: 3
BSS aa:bb:cc:dd:ee:ff(on wlan1) -- associated
\tfreq: 2437.0
\tsignal: -61.00 dBm
\tSSID: Home Net
\tDS Parameter set: channel 6
BSS 00:00:00:00:00:01(on wlan1)
\tfreq: 5180
\tsignal: -30.00 dBm
\tSSID: Home Net 2
BSS 00:00:00:00:00:02(on wlan1)
\tfreq: 5745
\tsignal: -70.00 dBm
\tSSID: Caf\\xc3\\xa9 \\x5c\\x20
";

    #[test]
    fn scan_matches_the_exact_ssid() {
        let b = parse_scan(SCAN, "Home Net");
        assert_eq!(
            b,
            vec![
                Bss {
                    freq: 5200,
                    signal: -48.0
                },
                Bss {
                    freq: 2437,
                    signal: -61.0
                }
            ]
        );
        assert_eq!(parse_scan(SCAN, "Café \\ ")[0].freq, 5745);
        assert!(parse_scan(SCAN, "Home").is_empty());
        assert!(parse_scan("", "Home Net").is_empty());
        assert!(parse_scan("command failed: Device or resource busy (-16)", "x").is_empty());
    }

    #[test]
    fn stale_entries_are_ignored() {
        // The router moved from 5200 to 5180: the kernel lists the BSSID on both channels.
        let t = "BSS 11:22:33:44:55:66(on wlan1)
\tlast seen: 25000 ms ago
\tfreq: 5200
\tsignal: -40.00 dBm
\tSSID: Home
BSS 11:22:33:44:55:66(on wlan1)
\tlast seen: 800 ms ago
\tfreq: 5180
\tsignal: -45.00 dBm
\tSSID: Home
BSS 99:22:33:44:55:66(on wlan1)
\tlast seen: 45000 ms ago
\tfreq: 2437
\tsignal: -30.00 dBm
\tSSID: Home
";
        assert_eq!(
            parse_scan(t, "Home"),
            vec![Bss {
                freq: 5180,
                signal: -45.0
            }]
        );
    }

    #[test]
    fn link_and_stations() {
        assert_eq!(parse_link("Not connected.\n"), Some(Link::NotConnected));
        assert_eq!(
            parse_link(
                "Connected to 11:22:33:44:55:66 (on wlan1)\n\tSSID: Home Net\n\tfreq: 5200\n\tsignal: -48 dBm\n"
            ),
            Some(Link::Connected(Some(5200)))
        );
        assert_eq!(parse_link("command failed: No such device (-19)"), None);
        let dump = "Station 4a:11:22:33:44:55 (on wlan0)\n\tinactive time:\t10 ms\nStation 4a:11:22:33:44:56 (on wlan0)\n";
        assert_eq!(count_stations(dump), 2);
        assert_eq!(count_stations(""), 0);
    }

    #[test]
    fn info_gives_the_operating_frequency() {
        // Read on the owner's camera (21 Dec): hostapd.conf channel=36 [HT40+], running on 40.
        let info = "Interface wlan0\n\tifindex 5\n\twdev 0x2\n\taddr 02:00:5e:00:53:2c\n\tssid DTT-A800S-532C\n\ttype AP\n\twiphy 0\n\tchannel 40 (5200 MHz), width: 40 MHz, center1: 5190 MHz\n\ttxpower 20.00 dBm\n";
        assert_eq!(parse_info_freq(info), Some(5200));
        assert_eq!(
            parse_info_freq("\tchannel 6 (2437 MHz), width: 20 MHz (no HT), center1: 2437 MHz\n"),
            Some(2437)
        );
        // No channel yet (hostapd still starting) or an error.
        assert_eq!(
            parse_info_freq("Interface wlan0\n\ttype AP\n\twiphy 0\n"),
            None
        );
        assert_eq!(
            parse_info_freq("command failed: No such device (-19)"),
            None
        );
    }
}
