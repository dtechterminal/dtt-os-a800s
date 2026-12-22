//! The processor's lowest clock while camweb sends a clip.
//!
//! The Wi-Fi driver moves every packet to its chip in small steps, each of which waits for the
//! processor. The `ondemand` governor sees two half-idle cores and keeps the clock low, which
//! costs a download about 9 % (22 Dec 2026: 8.5 and 9.3 MB/s). So the lowest clock is the highest one
//! while a download runs and the camera is at heat step 0, and the hardware's lowest otherwise.
//!
//! camweb says that a download runs with a shared `flock` on a file: the kernel lets go of it
//! when camweb dies.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

/// Locked by camweb while it sends a clip (beside its control socket).
pub const DOWNLOAD_LOCK: &str = "/run/dtt/download.lock";
/// Both cores share one clock.
const CPUFREQ: &str = "sys/devices/system/cpu/cpu0/cpufreq";

/// Sets `scaling_min_freq`.
pub struct Clock {
    lock: PathBuf,
    file: Option<File>,
    cpufreq: PathBuf,
    fast: Option<bool>,
}

impl Clock {
    /// The clock under `root` (`/` on the camera), by the lock file `lock`.
    pub fn new(root: &Path, lock: impl Into<PathBuf>) -> Clock {
        Clock {
            lock: lock.into(),
            file: None,
            cpufreq: root.join(CPUFREQ),
            fast: None,
        }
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
        let fast = cool && self.downloading();
        if self.fast == Some(fast) {
            return;
        }
        // One try per change, like the parked marker.
        self.fast = Some(fast);
        if let Err(e) = self.set(fast) {
            eprintln!("powerd: lowest clock: {e}");
        }
    }

    /// The hardware's own lowest clock again (powerd ends).
    pub fn release(&mut self) {
        if self.fast == Some(true) {
            self.fast = None;
            let _ = self.set(false);
        }
    }

    fn set(&self, fast: bool) -> io::Result<()> {
        let from = if fast {
            "cpuinfo_max_freq"
        } else {
            "cpuinfo_min_freq"
        };
        let khz = std::fs::read_to_string(self.cpufreq.join(from))?;
        std::fs::write(self.cpufreq.join("scaling_min_freq"), khz)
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

    #[test]
    fn the_clock_stays_up_while_a_download_runs_on_a_cool_camera() {
        let root = std::env::temp_dir().join(format!("powerd-clock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(CPUFREQ);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cpuinfo_min_freq"), "400000\n").unwrap();
        std::fs::write(dir.join("cpuinfo_max_freq"), "1200000\n").unwrap();
        // Left behind by a powerd that was killed.
        std::fs::write(dir.join("scaling_min_freq"), "1200000\n").unwrap();
        let min = || std::fs::read_to_string(dir.join("scaling_min_freq")).unwrap();
        let path = root.join("download.lock");
        let mut c = Clock::new(&root, &path);
        c.follow(true);
        assert_eq!(min(), "400000\n", "no lock file yet");
        let (a, b) = (lock(&path), lock(&path));
        c.follow(true);
        assert_eq!(min(), "1200000\n");
        c.follow(false);
        assert_eq!(min(), "400000\n", "warm");
        c.follow(true);
        drop(a);
        c.follow(true);
        assert_eq!(min(), "1200000\n", "the second download still runs");
        c.release();
        assert_eq!(min(), "400000\n", "powerd ends");
        c.follow(true);
        assert_eq!(min(), "1200000\n");
        drop(b);
        c.follow(true);
        assert_eq!(min(), "400000\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_link_in_place_of_the_lock_file_is_not_followed() {
        let root = std::env::temp_dir().join(format!("powerd-clock-l-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let _held = lock(&root.join("other"));
        std::os::unix::fs::symlink(root.join("other"), root.join("download.lock")).unwrap();
        assert!(!Clock::new(&root, root.join("download.lock")).downloading());
        let _ = std::fs::remove_dir_all(&root);
    }
}
