//! Raw flash access behind a trait. [`MtdFlash`] is the camera's `/dev/mtdN`
//! backend (Linux only); [`FileFlash`] keeps each partition in a file and is what
//! the tests use. Both have the same semantics as U-Boot's `nand read.e`/`nand
//! write`: data goes into good erase blocks in order, skipping bad ones.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Code, Result, err};
use crate::guard::{self, PartitionInfo, WritablePartition};
use crate::protect::NandProtect;

pub trait Flash {
    /// All partitions, as `/proc/mtd` and sysfs describe them.
    fn partitions(&self) -> Result<Vec<PartitionInfo>>;

    /// Erases the partition and writes `len` bytes from `data`, skipping bad
    /// blocks; padding to the page size with 0xFF. Implementations must call
    /// [`guard::recheck`] before opening the device.
    fn write_image(
        &mut self,
        part: &WritablePartition,
        data: &mut dyn Read,
        len: u64,
    ) -> Result<()>;

    /// Reads `len` bytes from the start of the partition, skipping bad blocks.
    fn read_image(&mut self, part: &PartitionInfo, len: u64, out: &mut dyn Write) -> Result<()>;

    fn find(&self, name: &str) -> Result<PartitionInfo> {
        self.partitions()?
            .into_iter()
            .find(|p| p.name == name)
            .ok_or_else(|| crate::UpdateError::new(Code::Io, format!("no partition named {name}")))
    }
}

// ---------------------------------------------------------------------------
// File-backed flash (tests, host tools)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilePartition {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub erase_size: u64,
    /// Indexes of bad erase blocks within the partition.
    #[serde(default)]
    pub bad_blocks: Vec<u64>,
}

/// A directory with `partitions.json` and one `<index>.img` per partition.
pub struct FileFlash {
    dir: PathBuf,
    parts: Vec<FilePartition>,
    /// Every write that reached the backend, by partition name (for tests).
    pub writes: Vec<String>,
}

impl FileFlash {
    /// Creates the directory, filled with erased (0xFF) partitions.
    pub fn create(dir: &Path, parts: Vec<FilePartition>) -> Result<FileFlash> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(
            dir.join("partitions.json"),
            serde_json::to_vec_pretty(&parts).expect("serialise"),
        )?;
        for (i, p) in parts.iter().enumerate() {
            std::fs::write(dir.join(format!("{i}.img")), vec![0xFFu8; p.size as usize])?;
        }
        Ok(FileFlash {
            dir: dir.to_path_buf(),
            parts,
            writes: Vec::new(),
        })
    }

    pub fn open(dir: &Path) -> Result<FileFlash> {
        let parts: Vec<FilePartition> =
            serde_json::from_slice(&std::fs::read(dir.join("partitions.json"))?)
                .map_err(|e| crate::UpdateError::new(Code::Io, e.to_string()))?;
        Ok(FileFlash {
            dir: dir.to_path_buf(),
            parts,
            writes: Vec::new(),
        })
    }

    /// Raw bytes of a partition file (tests).
    pub fn raw(&self, name: &str) -> Result<Vec<u8>> {
        let i = self.index_of(name)?;
        Ok(std::fs::read(self.dir.join(format!("{i}.img")))?)
    }

    fn index_of(&self, name: &str) -> Result<usize> {
        self.parts
            .iter()
            .position(|p| p.name == name)
            .ok_or_else(|| crate::UpdateError::new(Code::Io, format!("no partition {name}")))
    }

    fn info(i: usize, p: &FilePartition) -> PartitionInfo {
        PartitionInfo {
            name: p.name.clone(),
            index: i as u32,
            offset: Some(p.offset),
            size: p.size,
            erase_size: p.erase_size,
        }
    }
}

impl Flash for FileFlash {
    fn partitions(&self) -> Result<Vec<PartitionInfo>> {
        Ok(self
            .parts
            .iter()
            .enumerate()
            .map(|(i, p)| Self::info(i, p))
            .collect())
    }

    fn write_image(
        &mut self,
        part: &WritablePartition,
        data: &mut dyn Read,
        len: u64,
    ) -> Result<()> {
        let i = part.info().index as usize;
        let p = self
            .parts
            .get(i)
            .cloned()
            .ok_or_else(|| crate::UpdateError::new(Code::Io, "no such partition"))?;
        guard::recheck(part, &Self::info(i, &p))?;
        self.writes.push(p.name.clone());
        let mut img = vec![0xFFu8; p.size as usize]; // erase
        // Bad blocks keep whatever they had (U-Boot never touches them either).
        let old = std::fs::read(self.dir.join(format!("{i}.img")))?;
        for &b in &p.bad_blocks {
            let s = (b * p.erase_size) as usize;
            img[s..s + p.erase_size as usize].copy_from_slice(&old[s..s + p.erase_size as usize]);
        }
        let mut remaining = len;
        let mut block = 0u64;
        let mut buf = vec![0u8; p.erase_size as usize];
        while remaining > 0 {
            if (block + 1) * p.erase_size > p.size {
                return err(
                    Code::NoSpace,
                    format!("{}: image does not fit (bad blocks included)", p.name),
                );
            }
            if p.bad_blocks.contains(&block) {
                block += 1;
                continue;
            }
            let n = remaining.min(p.erase_size) as usize;
            data.read_exact(&mut buf[..n])?;
            let s = (block * p.erase_size) as usize;
            img[s..s + n].copy_from_slice(&buf[..n]);
            remaining -= n as u64;
            block += 1;
        }
        std::fs::write(self.dir.join(format!("{i}.img")), img)?;
        Ok(())
    }

    fn read_image(&mut self, part: &PartitionInfo, len: u64, out: &mut dyn Write) -> Result<()> {
        let i = self.index_of(&part.name)?;
        let p = &self.parts[i];
        let img = std::fs::read(self.dir.join(format!("{i}.img")))?;
        let mut remaining = len;
        let mut block = 0u64;
        while remaining > 0 {
            if (block + 1) * p.erase_size > p.size {
                return err(Code::Io, "read past the end of the partition");
            }
            if p.bad_blocks.contains(&block) {
                block += 1;
                continue;
            }
            let n = remaining.min(p.erase_size) as usize;
            let s = (block * p.erase_size) as usize;
            out.write_all(&img[s..s + n])?;
            remaining -= n as u64;
            block += 1;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Real MTD (camera)
// ---------------------------------------------------------------------------

/// `/dev/mtdN` with `MEMGETINFO`, `MEMGETBADBLOCK` and `MEMERASE` ioctls. Each
/// write runs with the stock NAND write protection lowered ([`NandProtect`]).
pub struct MtdFlash {
    pub sysfs: PathBuf,
    pub dev: PathBuf,
    pub protect: NandProtect,
}

impl Default for MtdFlash {
    fn default() -> Self {
        MtdFlash {
            sysfs: PathBuf::from("/sys/class/mtd"),
            dev: PathBuf::from("/dev"),
            protect: NandProtect::default(),
        }
    }
}

/// Reads one partition's facts from sysfs (`name`, `size`, `erasesize`, `offset`).
pub fn sysfs_partition(sysfs: &Path, index: u32) -> Result<PartitionInfo> {
    let d = sysfs.join(format!("mtd{index}"));
    let read = |f: &str| std::fs::read_to_string(d.join(f)).map(|s| s.trim().to_string());
    let num = |f: &str| -> Result<Option<u64>> {
        match read(f) {
            Ok(s) => s
                .parse::<u64>()
                .map(Some)
                .map_err(|_| crate::UpdateError::new(Code::Io, format!("mtd{index}/{f}: {s}"))),
            Err(_) => Ok(None),
        }
    };
    Ok(PartitionInfo {
        name: read("name")?,
        index,
        offset: num("offset")?,
        size: num("size")?.unwrap_or(0),
        erase_size: num("erasesize")?.unwrap_or(0),
    })
}

/// All `mtdN` (not `mtdNro`) entries under `sysfs`.
pub fn sysfs_partitions(sysfs: &Path) -> Result<Vec<PartitionInfo>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(sysfs)? {
        let name = e?.file_name().to_string_lossy().to_string();
        if let Some(n) = name.strip_prefix("mtd")
            && let Ok(i) = n.parse::<u32>()
        {
            out.push(sysfs_partition(sysfs, i)?);
        }
    }
    out.sort_by_key(|p| p.index);
    Ok(out)
}

impl Flash for MtdFlash {
    fn partitions(&self) -> Result<Vec<PartitionInfo>> {
        sysfs_partitions(&self.sysfs)
    }

    #[cfg(target_os = "linux")]
    fn write_image(
        &mut self,
        part: &WritablePartition,
        data: &mut dyn Read,
        len: u64,
    ) -> Result<()> {
        mtd::write_image(self, part, data, len)
    }

    #[cfg(not(target_os = "linux"))]
    fn write_image(
        &mut self,
        _part: &WritablePartition,
        _data: &mut dyn Read,
        _len: u64,
    ) -> Result<()> {
        err(Code::Io, "MTD access is only implemented on Linux")
    }

    #[cfg(target_os = "linux")]
    fn read_image(&mut self, part: &PartitionInfo, len: u64, out: &mut dyn Write) -> Result<()> {
        mtd::read_image(self, part, len, out)
    }

    #[cfg(not(target_os = "linux"))]
    fn read_image(&mut self, _part: &PartitionInfo, _len: u64, _out: &mut dyn Write) -> Result<()> {
        err(Code::Io, "MTD access is only implemented on Linux")
    }
}

#[cfg(target_os = "linux")]
mod mtd {
    use std::fs::OpenOptions;
    use std::io::{Read, Write};
    use std::os::unix::fs::{FileExt, MetadataExt};
    use std::os::unix::io::AsRawFd;

    use super::{MtdFlash, sysfs_partition};
    use crate::error::{Code, Result, err};
    use crate::guard::{self, PartitionInfo, WritablePartition};

    // <mtd/mtd-abi.h>
    #[repr(C)]
    #[derive(Default)]
    struct MtdInfoUser {
        kind: u8,
        flags: u32,
        size: u32,
        erasesize: u32,
        writesize: u32,
        oobsize: u32,
        padding: u64,
    }
    #[repr(C)]
    struct EraseInfoUser {
        start: u32,
        length: u32,
    }
    const MEMGETINFO: libc::c_ulong = 0x8020_4d01; // _IOR('M', 1, struct mtd_info_user)
    const MEMERASE: libc::c_ulong = 0x4008_4d02; // _IOW('M', 2, struct erase_info_user)
    const MEMGETBADBLOCK: libc::c_ulong = 0x4008_4d0b; // _IOW('M', 11, __kernel_loff_t)
    const MTD_CHAR_MAJOR: u64 = 90;

    fn open_checked(
        flash: &MtdFlash,
        info: &PartitionInfo,
        write: bool,
    ) -> Result<(std::fs::File, MtdInfoUser)> {
        let path = flash.dev.join(format!("mtd{}", info.index));
        let f = OpenOptions::new().read(true).write(write).open(&path)?;
        // The node we opened must be the character device of this very index:
        // even a renamed or recreated node cannot redirect the write.
        let rdev = f.metadata()?.rdev();
        let (major, minor) = (libc::major(rdev) as u64, libc::minor(rdev) as u64);
        if major != MTD_CHAR_MAJOR || minor != u64::from(info.index) * 2 {
            return err(
                Code::Refused,
                format!(
                    "{} is not mtd{} (rdev {major}:{minor})",
                    path.display(),
                    info.index
                ),
            );
        }
        let mut mi = MtdInfoUser::default();
        // SAFETY: MEMGETINFO fills a struct mtd_info_user, which MtdInfoUser mirrors.
        if unsafe { libc::ioctl(f.as_raw_fd(), MEMGETINFO as _, &mut mi) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if u64::from(mi.size) != info.size
            || u64::from(mi.erasesize) != info.erase_size
            || mi.writesize == 0
        {
            return err(
                Code::Refused,
                format!("mtd{} geometry differs from sysfs", info.index),
            );
        }
        Ok((f, mi))
    }

    fn is_bad(f: &std::fs::File, off: u64) -> Result<bool> {
        let o: i64 = off as i64;
        // SAFETY: MEMGETBADBLOCK reads one loff_t.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), MEMGETBADBLOCK as _, &o) };
        if r < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(r > 0)
    }

    pub fn write_image(
        flash: &mut MtdFlash,
        part: &WritablePartition,
        data: &mut dyn Read,
        len: u64,
    ) -> Result<()> {
        // Re-read sysfs now and compare with what the guard accepted.
        let now = sysfs_partition(&flash.sysfs, part.info().index)?;
        guard::recheck(part, &now)?;
        let (f, mi) = open_checked(flash, &now, true)?;
        flash
            .protect
            .unlocked(|| erase_and_write(&f, &mi, &now, data, len))
    }

    fn erase_and_write(
        f: &std::fs::File,
        mi: &MtdInfoUser,
        now: &PartitionInfo,
        data: &mut dyn Read,
        len: u64,
    ) -> Result<()> {
        let eb = u64::from(mi.erasesize);
        let page = u64::from(mi.writesize);
        let mut remaining = len;
        let mut off = 0u64;
        let mut buf = vec![0xFFu8; eb as usize];
        // Erase every good block first, so a short image never leaves old data behind it.
        while off < now.size {
            if !is_bad(f, off)? {
                let ei = EraseInfoUser {
                    start: off as u32,
                    length: eb as u32,
                };
                // SAFETY: MEMERASE reads one struct erase_info_user.
                if unsafe { libc::ioctl(f.as_raw_fd(), MEMERASE as _, &ei) } != 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
            off += eb;
        }
        off = 0;
        while remaining > 0 {
            if off + eb > now.size {
                return err(
                    Code::NoSpace,
                    format!("{}: image does not fit (bad blocks included)", now.name),
                );
            }
            if is_bad(f, off)? {
                off += eb;
                continue;
            }
            let n = remaining.min(eb) as usize;
            buf.fill(0xFF);
            data.read_exact(&mut buf[..n])?;
            let padded = (n as u64).div_ceil(page) * page;
            f.write_all_at(&buf[..padded as usize], off)?;
            remaining -= n as u64;
            off += eb;
        }
        // No fsync: a write to /dev/mtdN goes to the chip before it returns, and mtdchar has no
        // fsync handler, so Linux 4.9 answers EINVAL. install_slot reads the slot back instead.
        Ok(())
    }

    pub fn read_image(
        flash: &mut MtdFlash,
        part: &PartitionInfo,
        len: u64,
        out: &mut dyn Write,
    ) -> Result<()> {
        let now = sysfs_partition(&flash.sysfs, part.index)?;
        if &now != part {
            return err(Code::Io, "partition changed");
        }
        let (f, mi) = open_checked(flash, &now, false)?;
        let eb = u64::from(mi.erasesize);
        let mut remaining = len;
        let mut off = 0u64;
        let mut buf = vec![0u8; eb as usize];
        while remaining > 0 {
            if off + eb > now.size {
                return err(Code::Io, "read past the end of the partition");
            }
            if is_bad(&f, off)? {
                off += eb;
                continue;
            }
            let n = remaining.min(eb) as usize;
            f.read_exact_at(&mut buf[..n], off)?;
            out.write_all(&buf[..n])?;
            remaining -= n as u64;
            off += eb;
        }
        Ok(())
    }
}
