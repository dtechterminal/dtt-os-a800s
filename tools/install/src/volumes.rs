//! The drives this computer has mounted, to offer the memory card and to know its format.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub path: PathBuf,
    /// The file system as the computer names it (`msdos`, `vfat`, `FAT32`, `exfat`, …).
    pub fs: String,
    /// Mounted where cards and sticks are, with a format such a drive has.
    pub card_like: bool,
}

impl Volume {
    /// FAT, which the camera's bootloader reads (`fatload`), or not; `None`: unknown name.
    pub fn is_fat(&self) -> Option<bool> {
        let f = self.fs.to_ascii_lowercase();
        match f.as_str() {
            "" => None,
            "msdos" | "vfat" | "fat" | "fat12" | "fat16" | "fat32" => Some(true),
            _ => Some(false),
        }
    }
}

/// The format as people know it.
impl std::fmt::Display for Volume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.fs.to_ascii_lowercase().as_str() {
            "msdos" | "vfat" => "FAT32",
            "exfat" => "exFAT",
            "ntfs" | "ntfs3" => "NTFS",
            _ => &self.fs,
        })
    }
}

/// The volume `path` is on (the longest mount point above it).
pub fn volume_of<'a>(path: &Path, all: &'a [Volume]) -> Option<&'a Volume> {
    all.iter()
        .filter(|v| path.starts_with(&v.path))
        .max_by_key(|v| v.path.components().count())
}

#[cfg(any(test, not(windows)))]
fn removable_format(fs: &str) -> bool {
    [
        "msdos",
        "vfat",
        "exfat",
        "ntfs",
        "ntfs3",
        "fuseblk",
        "ufsd_NTFS",
    ]
    .contains(&fs)
}

/// macOS `mount`: `/dev/disk4s1 on /Volumes/NO NAME (msdos, local, nodev, …)`.
#[cfg(any(test, target_os = "macos"))]
fn parse_mount(out: &str) -> Vec<Volume> {
    out.lines()
        .filter_map(|l| {
            let (_, rest) = l.split_once(" on ")?;
            let (path, opts) = rest.rsplit_once(" (")?;
            let fs = opts.split([',', ')']).next()?.trim();
            Some(Volume {
                path: path.into(),
                fs: fs.into(),
                card_like: path.starts_with("/Volumes/") && removable_format(fs),
            })
        })
        .collect()
}

/// Linux `/proc/mounts`: `/dev/sdb1 /media/me/NO\040NAME vfat rw,… 0 0`.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
fn parse_proc_mounts(text: &str) -> Vec<Volume> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split(' ');
            let (path, fs) = (f.nth(1)?, f.next()?);
            let path = path
                .replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\");
            let card_like = ["/media/", "/run/media/", "/mnt/"]
                .iter()
                .any(|p| path.starts_with(p))
                && removable_format(fs);
            Some(Volume {
                path: path.into(),
                fs: fs.into(),
                card_like,
            })
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub fn list() -> Vec<Volume> {
    std::process::Command::new("/sbin/mount")
        .output()
        .map(|o| parse_mount(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn list() -> Vec<Volume> {
    std::fs::read_to_string("/proc/mounts")
        .map(|t| parse_proc_mounts(&t))
        .unwrap_or_default()
}

#[cfg(windows)]
pub fn list() -> Vec<Volume> {
    // Three calls of kernel32, declared here instead of a crate for them.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs: *mut u16,
            fs_len: u32,
        ) -> i32;
    }
    const DRIVE_REMOVABLE: u32 = 2;
    // SAFETY: takes nothing, returns a bit mask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", char::from(b'A' + i));
            let w: Vec<u16> = root.encode_utf16().chain([0]).collect();
            let mut fs = [0u16; 32];
            let null32 = std::ptr::null_mut::<u32>();
            // SAFETY: `w` ends in a NUL; `fs` has the length given; the values not wanted are
            // null, which the call allows. 0 means no card in the drive.
            let (kind, ok) = unsafe {
                (
                    GetDriveTypeW(w.as_ptr()),
                    GetVolumeInformationW(
                        w.as_ptr(),
                        std::ptr::null_mut(),
                        0,
                        null32,
                        null32,
                        null32,
                        fs.as_mut_ptr(),
                        fs.len() as u32,
                    ),
                )
            };
            if ok == 0 {
                return None;
            }
            let n = fs.iter().position(|c| *c == 0).unwrap_or(fs.len());
            Some(Volume {
                path: root.into(),
                fs: String::from_utf16_lossy(&fs[..n]),
                card_like: kind == DRIVE_REMOVABLE,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_macos_list() {
        let v = parse_mount(
            "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
             /dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse)\n\
             /dev/disk4s1 on /Volumes/NO NAME (1) (msdos, local, nodev, nosuid, noowners)\n\
             /dev/disk5s1 on /Volumes/BIG (exfat, local, nodev)\n\
             /dev/disk6s1 on /Volumes/Some App (hfs, local, nodev, read-only)\n",
        );
        let cards: Vec<_> = v.iter().filter(|v| v.card_like).collect();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].path, Path::new("/Volumes/NO NAME (1)"));
        assert_eq!(cards[0].is_fat(), Some(true));
        assert_eq!(cards[1].is_fat(), Some(false));
        let on = |p: &str| volume_of(Path::new(p), &v).unwrap().path.clone();
        assert_eq!(on("/Volumes/BIG/DCIM"), Path::new("/Volumes/BIG"));
        assert_eq!(on("/Volumes/BIGGER"), Path::new("/"));
    }

    #[test]
    fn reads_the_linux_list() {
        let v = parse_proc_mounts(
            "/dev/nvme0n1p2 / ext4 rw,relatime 0 0\n\
             /dev/nvme0n1p1 /boot/efi vfat rw 0 0\n\
             /dev/sdb1 /media/me/NO\\040NAME vfat rw,nosuid 0 0\n",
        );
        let cards: Vec<_> = v.iter().filter(|v| v.card_like).collect();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].path, Path::new("/media/me/NO NAME"));
    }

    #[test]
    fn this_computer_has_a_volume_for_the_current_folder() {
        let here = crate::card::canonical(&std::env::current_dir().unwrap()).unwrap();
        assert!(volume_of(&here, &list()).is_some());
    }
}
