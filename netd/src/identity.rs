//! The hotspot's fixed identity (CONTRACTS): BSSID and SSID `DTT-A800S-XXXX`.
//!
//! The app pins SSID + exact BSSID in every `WifiNetworkSpecifier` (the CDM bypass needs both),
//! so the BSSID must never change: not on reboot, not on the 2.4 GHz fallback, not on rotation.
//! netd records it in its state at first start and sets it on the interface every time, so a
//! driver that randomises the MAC per boot (unknown for `ssv6x5x`, PHASE0 step 7) cannot move it.

use std::fmt;
use std::io;
use std::str::FromStr;

use crate::sys::Sys;

/// A 48-bit MAC address.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Mac(pub [u8; 6]);

impl Mac {
    /// A usable BSSID: unicast and not all zeros.
    pub fn is_usable(&self) -> bool {
        self.0[0] & 1 == 0 && self.0 != [0; 6]
    }

    /// A random locally administered unicast address (`x2:…`, `x6:…`, `xA:…`, `xE:…`).
    pub fn random_local(sys: &dyn Sys) -> io::Result<Mac> {
        let mut b = [0u8; 6];
        sys.fill_random(&mut b)?;
        b[0] = (b[0] & 0xfc) | 0x02;
        Ok(Mac(b))
    }

    /// `DTT-A800S-` and the last 4 hex digits, upper case (CONTRACTS "Camera hotspot SSID").
    pub fn ssid(&self) -> String {
        format!("DTT-A800S-{:02X}{:02X}", self.0[4], self.0[5])
    }
}

impl fmt::Display for Mac {
    /// Lower case with colons, as `/sys/class/net/*/address`, hostapd and the pairing bundle.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = self.0;
        write!(
            f,
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5]
        )
    }
}

impl fmt::Debug for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Mac({self})")
    }
}

impl FromStr for Mac {
    type Err = String;

    fn from_str(s: &str) -> Result<Mac, String> {
        let parts: Vec<&str> = s.trim().split(':').collect();
        if parts.len() != 6 {
            return Err(format!("not a MAC address: {s:?}"));
        }
        let mut b = [0u8; 6];
        for (i, p) in parts.iter().enumerate() {
            if p.len() != 2 {
                return Err(format!("not a MAC address: {s:?}"));
            }
            b[i] = u8::from_str_radix(p, 16).map_err(|_| format!("not a MAC address: {s:?}"))?;
        }
        Ok(Mac(b))
    }
}

/// The BSSID to record at first start: the interface's own address when it is usable,
/// otherwise a random locally administered one.
pub fn first_bssid(sys: &dyn Sys, hw: Option<Mac>) -> io::Result<Mac> {
    match hw {
        Some(m) if m.is_usable() => Ok(m),
        _ => Mac::random_local(sys),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeSys;

    #[test]
    fn mac_and_ssid() {
        let m: Mac = "02:3C:7a:91:3f:9a".parse().expect("mac");
        assert_eq!(m.to_string(), "02:3c:7a:91:3f:9a");
        assert_eq!(m.ssid(), "DTT-A800S-3F9A");
        assert!(m.is_usable());
        for bad in [
            "",
            "02:3c:7a:91:3f",
            "02:3c:7a:91:3f:9a:00",
            "02:3c:7a:91:3f:zz",
            "2:3c:7a:91:3f:9a",
        ] {
            assert!(bad.parse::<Mac>().is_err(), "{bad}");
        }
        assert!(!"01:00:5e:00:00:fb".parse::<Mac>().unwrap().is_usable());
        assert!(!"00:00:00:00:00:00".parse::<Mac>().unwrap().is_usable());
    }

    #[test]
    fn first_bssid_falls_back_to_local() {
        let sys = FakeSys::new();
        let hw: Mac = "00:00:5e:00:53:2c".parse().unwrap();
        assert_eq!(first_bssid(&sys, Some(hw)).unwrap(), hw);
        for hw in [None, Some(Mac([0; 6])), Some(Mac([0xff; 6]))] {
            let m = first_bssid(&sys, hw).unwrap();
            assert_eq!(m.0[0] & 0x03, 0x02, "{m}");
        }
    }
}
