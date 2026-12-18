//! The SD card: one raw image file with an MBR and one FAT partition, the way
//! a camera card is laid out (`mmcblk0p1`). The guest sees it as a second
//! virtio disk (`vdb`, partition `vdb1`): QEMU `virt` has no SD host the
//! emulator kernel drives. On the host it is written and read with `fatfs`:
//! U-Boot's update check reads `FW_DR2800.bin` from it on every power-on, and
//! `verify` reads back what the guest wrote (the debug image's boot log).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// First partition at 1 MiB, as SD cards are formatted.
const PART_START: u64 = 1 << 20;
const SECTOR: u64 = 512;

/// A window of a file: the FAT partition inside the card image.
struct Part {
    f: File,
    start: u64,
    len: u64,
    pos: u64,
}

impl Read for Part {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.len.saturating_sub(self.pos)) as usize;
        self.f.seek(SeekFrom::Start(self.start + self.pos))?;
        let got = self.f.read(&mut buf[..n])?;
        self.pos += got as u64;
        Ok(got)
    }
}

impl Write for Part {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.len.saturating_sub(self.pos)) as usize;
        if n == 0 && !buf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "end of partition"));
        }
        self.f.seek(SeekFrom::Start(self.start + self.pos))?;
        let put = self.f.write(&buf[..n])?;
        self.pos += put as u64;
        Ok(put)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.f.flush()
    }
}

impl Seek for Part {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(o) => o as i64,
            SeekFrom::End(o) => self.len as i64 + o,
            SeekFrom::Current(o) => self.pos as i64 + o,
        };
        if p < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

fn part(path: &Path, write: bool) -> io::Result<Part> {
    let f = OpenOptions::new().read(true).write(write).open(path)?;
    let len = f.metadata()?.len().saturating_sub(PART_START);
    Ok(Part {
        f,
        start: PART_START,
        len,
        pos: 0,
    })
}

fn other(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// A new card of `size` bytes (sparse): MBR, one FAT32 (LBA) partition from
/// 1 MiB to the end, formatted, with `files` in its root directory.
pub fn create(path: &Path, size: u64, files: &[(&str, &[u8])]) -> Result<(), String> {
    let f = File::create(path).map_err(other)?;
    f.set_len(size).map_err(other)?;
    let mut mbr = [0u8; 512];
    let (lba, sectors) = (PART_START / SECTOR, (size - PART_START) / SECTOR);
    let e = &mut mbr[446..462];
    e[4] = 0x0C; // FAT32 LBA
    e[8..12].copy_from_slice(&(lba as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(sectors as u32).to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    (&f).write_all(&mbr).map_err(other)?;
    drop(f);
    fatfs::format_volume(
        part(path, true).map_err(other)?,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .volume_label(*b"DTT-EMU-SD "),
    )
    .map_err(|e| format!("format: {e}"))?;
    let fs = fatfs::FileSystem::new(part(path, true).map_err(other)?, fatfs::FsOptions::new())
        .map_err(other)?;
    for (name, data) in files {
        let mut out = fs.root_dir().create_file(name).map_err(other)?;
        out.truncate().map_err(other)?;
        out.write_all(data).map_err(other)?;
    }
    drop(fs);
    Ok(())
}

/// Files by name, with their contents.
pub type Files = Vec<(String, Vec<u8>)>;

/// The files of one directory (`""` for the root), by name; subdirectories
/// are skipped. `None` when the directory does not exist.
pub fn read_dir(path: &Path, dir: &str) -> Result<Option<Files>, String> {
    let fs = fatfs::FileSystem::new(part(path, false).map_err(other)?, fatfs::FsOptions::new())
        .map_err(|e| format!("{}: not a FAT card: {e}", path.display()))?;
    let root = fs.root_dir();
    let d = if dir.is_empty() {
        root
    } else {
        match root.open_dir(dir) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{dir}: {e}")),
        }
    };
    let mut out = Vec::new();
    for e in d.iter() {
        let e = e.map_err(other)?;
        if e.is_dir() {
            continue;
        }
        let mut data = Vec::new();
        e.to_file().read_to_end(&mut data).map_err(other)?;
        out.push((e.file_name(), data));
    }
    Ok(Some(out))
}
