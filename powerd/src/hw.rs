//! Hardware access, all behind traits. The Linux implementation reads sysfs and drives the
//! watchdog; every path is listed in [`PATHS`] with what is known about it and the probe that
//! confirms it in Phase 0.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{FileExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

use crate::daemon::Sample;

/// Reads the sensors.
pub trait Sensors {
    /// Temperatures, battery, external power and ignition. Failed reads are `None`.
    fn read(&mut self, thermal: bool) -> Sample;
}

/// A watchdog that resets the camera if powerd stops kicking it.
pub trait Watchdog {
    /// Kicks it.
    fn kick(&mut self) -> io::Result<()>;
    /// Planned stop: disarms it if the driver allows (magic close).
    fn disarm(&mut self) -> io::Result<()>;
}

/// Ends the system.
pub trait PowerControl {
    /// Flushes file systems.
    fn sync(&mut self);
    /// Switches the camera off (through init, so services stop in order).
    fn power_off(&mut self) -> io::Result<()>;
}

/// Where a value comes from and how sure we are.
#[derive(Clone, Copy, Debug)]
pub struct PathInfo {
    /// Name used by `powerd probe`.
    pub name: &'static str,
    /// Path.
    pub path: &'static str,
    /// What we know (evidence).
    pub known: &'static str,
    /// What Phase 0 must confirm, and how.
    pub confirm: &'static str,
}

/// The IP6303 attribute directory (from `libzkgui.so` strings).
pub const IP6303: &str = "/sys/class/power_supply/battery/subsystem/battery/device/ip6303";

/// Every hardware path powerd uses.
pub const PATHS: &[PathInfo] = &[
    PathInfo {
        name: "ntc",
        path: "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC",
        known: "Battery thermistor in °C (ip6303_battery.ko ntcMap, -30..125). Stock overheat check reads it (research §Heat).",
        confirm: "Integer °C format: PHASE0.md step 6 `temps.txt` (phase0.sh samples it every interval).",
    },
    PathInfo {
        name: "soc",
        path: "/sys/devices/virtual/mstar/msys/TEMP_R",
        known: "Chip temperature, read by stock factory tests only (ApkGetCPUTemp).",
        confirm: "TO CONFIRM IN PHASE 0: output format and units. Probe: `temps.txt` from step 6 (the summary uses the first number). Until then it is reported, not used for steps.",
    },
    PathInfo {
        name: "vbat",
        path: "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/VBAT",
        known: "Attribute exists (ip6303_battery_VBAT_show; driver logs `vBat=%d`).",
        confirm: "TO CONFIRM IN PHASE 0: units (mV assumed). Probe: `powerd probe` on DC and on battery; compare with a multimeter.",
    },
    PathInfo {
        name: "charging",
        path: "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/CHG",
        known: "Attribute exists (ip6303_battery_CHG_show; `charge complate` logs).",
        confirm: "TO CONFIRM IN PHASE 0: meaning of the value (0/1 assumed). Probe: `powerd probe` while charging and when full.",
    },
    PathInfo {
        name: "dc",
        path: "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/DC",
        known: "Attribute exists (ip6303_battery_DC_show; gpioDcDet; driver logs `ACC OFF, DC=%d`).",
        confirm: "TO CONFIRM IN PHASE 0: 1 = external power assumed. Probe: `powerd probe` with the cable in and out; how fast it changes on a cut (watch `powerd probe --watch`).",
    },
    PathInfo {
        name: "acc",
        path: "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/ACC",
        known: "Attribute exists (ip6303_battery_ACC_show; ACC_irq_gpio; libzkgui ApkGetACC). The driver also reports ACC through adc-keys (Acc_on_Key_Report).",
        confirm: "TO CONFIRM IN PHASE 0: 1 = ignition on assumed; value on plain USB power without the hardwire kit. Probe: `powerd probe` with ignition on and off, on the hardwire kit and on USB.",
    },
    PathInfo {
        name: "capacity",
        path: "/sys/class/power_supply/battery/capacity",
        known: "The battery driver's charge estimate in %; read on the camera by stockbridge for the shell's Power page (89 on DC, 19 Dec 2026).",
        confirm: "How it tracks VBAT on battery: `powerd probe --watch` while discharging.",
    },
    PathInfo {
        name: "pmu_swwdog",
        path: "/sys/class/power_supply/battery/subsystem/battery/device/ip6303/SWWDOG",
        known: "PMU software watchdog: stock writes `87654321`; the driver logs `swdog feed` and `swdog disable (1000S)` and reboots on `g_swWatchDogJiffies timeout`.",
        confirm: "TO CONFIRM IN PHASE 0: which values feed, arm and disable it. Not used by default (`--pmu-watchdog` enables feeding). Probe: read-only `ls -l` in `ls_ip6303.txt`; the values need the driver disassembly (`fwtool da ip6303_battery.ko`).",
    },
    PathInfo {
        name: "watchdog",
        path: "/dev/watchdog",
        known: "SoC watchdog; stock cardv opens it (watchDogInit, WatchDog_Task).",
        confirm: "TO CONFIRM IN PHASE 0: present in `ls_dev.txt`; supported timeout and magic close. Never opened by `powerd probe` (opening arms it).",
    },
];

/// Path of a named entry.
pub fn path(name: &str) -> &'static str {
    PATHS.iter().find(|p| p.name == name).map_or("", |p| p.path)
}

/// Parses the first number in a sysfs value (`TEMP_R`'s format is unknown).
pub fn first_number(s: &str) -> Option<f64> {
    let start = s.find(|c: char| c.is_ascii_digit() || c == '-')?;
    let rest = &s[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// sysfs sensors under a root (`/` on the camera; a fake tree in tests).
///
/// The files stay open and are read again at offset 0, which runs the driver's `show` again
/// (Linux Documentation/filesystems/sysfs.txt); opening them walked nine directories and links
/// up to 13 times a second. A driver that is unloaded makes the read fail (`ENODEV`), and the
/// path is opened again.
pub struct SysfsSensors {
    root: PathBuf,
    open: BTreeMap<&'static str, File>,
}

/// The number at the start of `f`, which must still have its name.
fn read_open(f: &File) -> Option<f64> {
    // Only for trees that are no sysfs: a removed file would go on giving its last value.
    if f.metadata().ok()?.nlink() == 0 {
        return None;
    }
    let mut b = [0u8; 256];
    let n = f.read_at(&mut b, 0).ok()?;
    first_number(std::str::from_utf8(&b[..n]).ok()?)
}

impl SysfsSensors {
    /// Sensors relative to `root`.
    pub fn new(root: impl Into<PathBuf>) -> SysfsSensors {
        SysfsSensors {
            root: root.into(),
            open: BTreeMap::new(),
        }
    }

    /// The value, from the open file if that works. Only a file that gave a number stays open:
    /// anything else is opened anew each time (Linux 4.9 answers every later read at 0 with
    /// nothing after one empty one, fs/seq_file.c).
    fn num(&mut self, name: &'static str) -> Option<f64> {
        if let Some(v) = self.open.get(name).and_then(read_open) {
            return Some(v);
        }
        self.open.remove(name);
        let f = File::open(self.root.join(path(name).trim_start_matches('/'))).ok()?;
        let v = read_open(&f)?;
        self.open.insert(name, f);
        Some(v)
    }
}

impl Sensors for SysfsSensors {
    fn read(&mut self, thermal: bool) -> Sample {
        let flag = |v: Option<f64>| v.map(|v| v != 0.0);
        Sample {
            thermal,
            ntc_c: if thermal { self.num("ntc") } else { None },
            soc_c: if thermal { self.num("soc") } else { None },
            vbat_mv: if thermal {
                self.num("vbat").map(|v| v as u32)
            } else {
                None
            },
            charging: if thermal {
                flag(self.num("charging"))
            } else {
                None
            },
            dc: flag(self.num("dc")),
            acc: flag(self.num("acc")),
            pct: if thermal {
                self.num("capacity").map(|v| v.clamp(0.0, 100.0) as u8)
            } else {
                None
            },
        }
    }
}

/// `/dev/watchdog` (Linux watchdog API: any write kicks, `V` before close disarms).
pub struct DevWatchdog {
    file: File,
}

impl DevWatchdog {
    /// Opens (and so arms) the watchdog.
    pub fn open(p: &Path) -> io::Result<DevWatchdog> {
        Ok(DevWatchdog {
            file: OpenOptions::new().write(true).open(p)?,
        })
    }
}

impl Watchdog for DevWatchdog {
    fn kick(&mut self) -> io::Result<()> {
        self.file.write_all(b"\0")
    }
    fn disarm(&mut self) -> io::Result<()> {
        self.file.write_all(b"V")
    }
}

/// The IP6303 software watchdog (semantics to confirm in Phase 0; off by default).
pub struct PmuWatchdog {
    path: PathBuf,
    feed: String,
}

impl PmuWatchdog {
    /// Feeds by writing `feed` to `SWWDOG`.
    pub fn new(root: &Path, feed: &str) -> PmuWatchdog {
        PmuWatchdog {
            path: root.join(path("pmu_swwdog").trim_start_matches('/')),
            feed: feed.to_string(),
        }
    }
}

impl Watchdog for PmuWatchdog {
    fn kick(&mut self) -> io::Result<()> {
        std::fs::write(&self.path, format!("{}\n", self.feed))
    }
    fn disarm(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// No watchdog (simulation, or none present).
pub struct NoWatchdog;

impl Watchdog for NoWatchdog {
    fn kick(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn disarm(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Power off through init: `kill -USR2 1` is busybox init's poweroff, which runs the shutdown
/// actions in `/etc/inittab` (our Phase 1 userland). Falls back to `reboot(RB_POWER_OFF)`,
/// which reaches the IP6303 driver's `pm_power_off` hook (`ip6303_poweroff_enter`).
pub struct InitPowerOff;

impl PowerControl for InitPowerOff {
    fn sync(&mut self) {
        // SAFETY: sync(2) has no arguments and cannot fail.
        unsafe { libc::sync() };
    }
    fn power_off(&mut self) -> io::Result<()> {
        // SAFETY: signalling init; failure is reported through errno.
        if unsafe { libc::kill(1, libc::SIGUSR2) } == 0 {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            // SAFETY: last resort, after sync.
            if unsafe { libc::reboot(libc::RB_POWER_OFF) } == 0 {
                return Ok(());
            }
        }
        Err(io::Error::last_os_error())
    }
}

/// `powerd probe`: every readable value, raw, read-only (never opens the watchdog, never
/// writes).
pub fn probe(root: &Path) -> String {
    let mut s = String::new();
    for p in PATHS {
        if p.name == "watchdog" {
            let exists = root.join(p.path.trim_start_matches('/')).exists();
            s += &format!(
                "{:<11} {:<70} {}\n",
                p.name,
                p.path,
                if exists {
                    "present (not opened)"
                } else {
                    "absent"
                }
            );
            continue;
        }
        let v = std::fs::read_to_string(root.join(p.path.trim_start_matches('/')))
            .map(|v| v.trim().replace('\n', " | "))
            .unwrap_or_else(|e| format!("<{e}>"));
        s += &format!("{:<11} {:<70} {}\n", p.name, p.path, v);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd as _;

    #[test]
    fn parses_numbers() {
        assert_eq!(first_number("45\n"), Some(45.0));
        assert_eq!(first_number("Temperature 62.5C"), Some(62.5));
        assert_eq!(first_number("-3"), Some(-3.0));
        assert_eq!(first_number("none"), None);
    }

    #[test]
    fn sysfs_tree() {
        let root = std::env::temp_dir().join(format!("powerd-sysfs-{}", std::process::id()));
        let ip = root.join(IP6303.trim_start_matches('/'));
        std::fs::create_dir_all(&ip).unwrap();
        for (f, v) in [
            ("NTC", "47\n"),
            ("VBAT", "4120\n"),
            ("CHG", "1\n"),
            ("DC", "1\n"),
            ("ACC", "0\n"),
        ] {
            std::fs::write(ip.join(f), v).unwrap();
        }
        let mut s = SysfsSensors::new(&root);
        let r = s.read(true);
        assert_eq!(r.ntc_c, Some(47.0));
        assert_eq!(r.soc_c, None, "TEMP_R missing reads as None");
        assert_eq!(
            (r.dc, r.acc, r.charging, r.vbat_mv),
            (Some(true), Some(false), Some(true), Some(4120))
        );
        let fast = s.read(false);
        assert_eq!(fast.ntc_c, None);
        assert_eq!(fast.dc, Some(true));
        let text = probe(&root);
        assert!(text.contains("4120") && text.contains("absent"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The files stay open between reads: new values are seen, and so is a file that goes away
    /// and comes back, one that was empty, one whose read fails, and one that is there late.
    #[test]
    fn open_files_follow_the_drivers() {
        let root = std::env::temp_dir().join(format!("powerd-reopen-{}", std::process::id()));
        let ip = root.join(IP6303.trim_start_matches('/'));
        std::fs::create_dir_all(&ip).unwrap();
        let mut s = SysfsSensors::new(&root);
        assert_eq!(
            s.read(true),
            Sample {
                thermal: true,
                ..Default::default()
            }
        );
        // The driver is loaded later.
        let dc = ip.join("DC");
        std::fs::write(&dc, "1\n").unwrap();
        std::fs::write(ip.join("NTC"), "47\n").unwrap();
        assert_eq!(s.read(true).dc, Some(true));
        let fd = |s: &SysfsSensors| s.open["dc"].as_raw_fd();
        let first = fd(&s);
        // A new value, through the same open file.
        std::fs::write(&dc, "0\n").unwrap();
        assert_eq!(s.read(false).dc, Some(false));
        assert_eq!(fd(&s), first);
        // Unloaded: no value, not the last one. Loaded again: read again.
        std::fs::remove_file(&dc).unwrap();
        assert_eq!(s.read(false).dc, None);
        assert!(!s.open.contains_key("dc"));
        std::fs::write(&dc, "1\n").unwrap();
        assert_eq!(s.read(false).dc, Some(true));
        // Empty or no number: None, and the next value counts.
        std::fs::write(&dc, "").unwrap();
        assert_eq!(s.read(false).dc, None);
        std::fs::write(&dc, "0\n").unwrap();
        assert_eq!(s.read(false).dc, Some(false));
        // An open file whose reads fail (as ENODEV after the driver went) is opened again.
        let broken = OpenOptions::new().append(true).open(&dc).unwrap();
        assert!(broken.read_at(&mut [0u8; 8], 0).is_err());
        s.open.insert("dc", broken);
        assert_eq!(s.read(false).dc, Some(false));
        assert_eq!(s.read(true).ntc_c, Some(47.0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn every_unconfirmed_path_says_how_to_confirm() {
        for p in PATHS {
            assert!(!p.confirm.is_empty(), "{}", p.name);
        }
    }
}
