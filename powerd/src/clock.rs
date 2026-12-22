//! A faster processor while camweb sends a clip.
//!
//! The camera starts with its clock held at 800 MHz of 1200 (stock and ours alike; nothing in
//! the image sets it). The Wi-Fi driver moves every packet to its chip in small steps that wait
//! for the processor, so a download gains about 8 % from the highest clock (22 Dec 2026: 8.5 and
//! 9.1 MB/s). The chip stayed at 90 °C in 80 s of it without a break, as at 800 MHz. So the clock
//! is the highest one while a download runs, the camera is at heat step 0 and the chip is not
//! above [`CHIP_MAX_C`]; otherwise it is whatever it was before, and nothing is touched.
//!
//! camweb says that a download runs with a shared `flock` on a file: the kernel lets go of it
//! when camweb dies.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::hw::first_number;

/// Locked by camweb while it sends a clip (beside its control socket).
pub const DOWNLOAD_LOCK: &str = "/run/dtt/download.lock";
/// Both cores share one clock.
const CPUFREQ: &str = "sys/devices/system/cpu/cpu0/cpufreq";
/// The chip's own sensor (`Temp=90`), from its clock driver.
const CHIP_TEMP: &str = "sys/devices/system/cpu/cpufreq/temp_out";
/// Above this the rest of the download goes on at the normal clock.
const CHIP_MAX_C: f64 = 95.0;
/// The limits to go back to, for a powerd that starts after one was killed. In `/run`, which
/// only root writes.
const BEFORE: &str = "run/powerd.clock";

/// The processor's clock limits.
pub struct Clock {
    lock: PathBuf,
    file: Option<File>,
    cpufreq: PathBuf,
    chip: PathBuf,
    before: PathBuf,
    fast: bool,
    /// The chip got too hot in this download.
    hot: bool,
}

impl Clock {
    /// The clock under `root` (`/` on the camera), by the lock file `lock`.
    pub fn new(root: &Path, lock: impl Into<PathBuf>) -> Clock {
        let mut c = Clock {
            lock: lock.into(),
            file: None,
            cpufreq: root.join(CPUFREQ),
            chip: root.join(CHIP_TEMP),
            before: root.join(BEFORE),
            fast: false,
            hot: false,
        };
        if c.before.exists() {
            c.set(false);
        }
        c
    }

    /// A download runs. The file stays open: camweb makes it once and never removes it.
    fn downloading(&mut self) -> bool {
        if self.file.is_none() {
            // Others may make files in that directory: no links, and no waiting on a pipe.
            self.file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&self.lock)
                .ok()
                .filter(|f| f.metadata().is_ok_and(|m| m.is_file()));
        }
        let Some(f) = &self.file else { return false };
        // SAFETY: `f` is an open descriptor.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            // SAFETY: as above.
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
            return false;
        }
        io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock
    }

    /// Looks once; writes only on a change. `cool`: no heat step.
    pub fn follow(&mut self, cool: bool) {
        let downloading = self.downloading();
        if downloading {
            let chip = std::fs::read_to_string(&self.chip).ok();
            let chip = chip.as_deref().and_then(first_number);
            // A chip that cannot be read counts as hot.
            self.hot |= !cool || chip.is_none_or(|c| c > CHIP_MAX_C);
        } else {
            self.hot = false;
        }
        let fast = downloading && !self.hot;
        if fast != self.fast {
            self.set(fast);
        }
    }

    /// The clock as it was (powerd ends).
    pub fn release(&mut self) {
        if self.fast {
            self.set(false);
        }
    }

    /// One try per change, like the parked marker.
    fn set(&mut self, fast: bool) {
        self.fast = fast;
        let r = if fast { self.raise() } else { self.restore() };
        if let Err(e) = r {
            eprintln!("powerd: clock: {e}");
            if fast {
                let _ = self.restore();
            }
        }
    }

    fn read(&self, name: &str) -> io::Result<String> {
        Ok(std::fs::read_to_string(self.cpufreq.join(name))?
            .trim()
            .to_string())
    }

    fn write(&self, name: &str, khz: &str) -> io::Result<()> {
        std::fs::write(self.cpufreq.join(name), khz)
    }

    fn raise(&self) -> io::Result<()> {
        let (min, max) = (
            self.read("scaling_min_freq")?,
            self.read("scaling_max_freq")?,
        );
        let top = self.read("cpuinfo_max_freq")?;
        std::fs::write(&self.before, format!("{min} {max}"))?;
        // The kernel refuses a lowest clock above the highest one.
        self.write("scaling_max_freq", &top)?;
        self.write("scaling_min_freq", &top)
    }

    fn restore(&self) -> io::Result<()> {
        let before = std::fs::read_to_string(&self.before)?;
        if let Some((min, max)) = before.split_once(' ') {
            self.write("scaling_min_freq", min)?;
            self.write("scaling_max_freq", max)?;
        }
        std::fs::remove_file(&self.before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(p: &Path) -> File {
        let f = File::create(p).unwrap();
        // SAFETY: `f` is an open descriptor.
        assert_eq!(unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH) }, 0);
        f
    }

    fn camera(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("powerd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in [CPUFREQ, "sys/devices/system/cpu/cpufreq", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for (f, v) in [
            ("cpuinfo_max_freq", "1200000\n"),
            ("scaling_min_freq", "800000\n"),
            ("scaling_max_freq", "800000\n"),
        ] {
            std::fs::write(root.join(CPUFREQ).join(f), v).unwrap();
        }
        std::fs::write(root.join(CHIP_TEMP), "Temp=90\n").unwrap();
        root
    }

    fn limits(root: &Path) -> (String, String) {
        let get = |f| {
            let s = std::fs::read_to_string(root.join(CPUFREQ).join(f)).unwrap();
            s.trim().to_string()
        };
        (get("scaling_min_freq"), get("scaling_max_freq"))
    }

    fn at(min: &str, max: &str) -> (String, String) {
        (min.into(), max.into())
    }

    #[test]
    fn the_clock_is_up_during_a_download_and_then_as_it_was() {
        let root = camera("clock");
        let path = root.join("download.lock");
        let (normal, fast) = (at("800000", "800000"), at("1200000", "1200000"));
        let mut c = Clock::new(&root, &path);
        c.follow(true);
        assert_eq!(limits(&root), normal, "no lock file yet");
        let (a, b) = (lock(&path), lock(&path));
        c.follow(true);
        assert_eq!(limits(&root), fast);
        drop(a);
        c.follow(true);
        assert_eq!(limits(&root), fast, "the second download still runs");
        drop(b);
        c.follow(true);
        assert_eq!(limits(&root), normal);
        assert!(!root.join(BEFORE).exists());

        // Other limits are kept too, when powerd ends and when it is killed.
        std::fs::write(root.join(CPUFREQ).join("scaling_min_freq"), "400000").unwrap();
        let _a = lock(&path);
        c.follow(true);
        assert_eq!(limits(&root), fast);
        c.release();
        assert_eq!(limits(&root), at("400000", "800000"));
        c.follow(true);
        assert_eq!(limits(&root), fast);
        drop(c);
        let _c = Clock::new(&root, &path);
        assert_eq!(limits(&root), at("400000", "800000"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_hot_chip_or_camera_ends_it_for_this_download() {
        let root = camera("clock-hot");
        let path = root.join("download.lock");
        let (normal, fast) = (at("800000", "800000"), at("1200000", "1200000"));
        let chip = |s: &str| std::fs::write(root.join(CHIP_TEMP), s).unwrap();
        let mut c = Clock::new(&root, &path);
        for (hot, cool) in [("Temp=96\n", true), ("Temp=90\n", false), ("?\n", true)] {
            let a = lock(&path);
            c.follow(true);
            assert_eq!(limits(&root), fast);
            chip(hot);
            c.follow(cool);
            assert_eq!(limits(&root), normal, "{hot} {cool}");
            chip("Temp=90\n");
            c.follow(true);
            assert_eq!(limits(&root), normal, "not up and down");
            drop(a);
            c.follow(true);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_link_in_place_of_the_lock_file_is_not_followed() {
        let root = camera("clock-link");
        let _held = lock(&root.join("other"));
        std::os::unix::fs::symlink(root.join("other"), root.join("download.lock")).unwrap();
        assert!(!Clock::new(&root, root.join("download.lock")).downloading());
        let _ = std::fs::remove_dir_all(&root);
    }
}
