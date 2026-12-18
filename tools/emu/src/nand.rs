//! The camera's flash as one file, in the layout the patched nandsim uses as
//! its backing store (`cache_persist=1`): each page is 2048 data bytes then 64
//! OOB bytes. No ECC (`no_ecc=1`). A block is bad when OOB byte 0 of its first
//! or second page is not 0xFF, as the Linux NAND core and U-Boot both check.
//!
//! The geometry is the camera's (128 MiB, 128 KiB erase blocks, 2 KiB pages;
//! PHASE0.md). The NAND ID given to nandsim (`NANDSIM_ID`) decodes to the same.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub const PAGE: usize = 2048;
pub const OOB: usize = 64;
pub const PAGE_OOB: usize = PAGE + OOB;
pub const PAGES_PER_BLOCK: usize = 64;
pub const BLOCK: u64 = (PAGE * PAGES_PER_BLOCK) as u64;
pub const BLOCKS: u64 = 1024;
pub const SIZE: u64 = BLOCK * BLOCKS;
/// nandsim `id_bytes`: Toshiba 1 Gbit SLC, 2 KiB page, 64 B OOB, 128 KiB block.
pub const NANDSIM_ID: &str = "0x98,0xf1,0x80,0x15";

pub struct Nand {
    file: File,
}

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

impl Nand {
    /// A fully erased flash.
    pub fn create(path: &Path) -> io::Result<Nand> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        let blank = vec![0xFFu8; PAGE_OOB * PAGES_PER_BLOCK];
        for b in 0..BLOCKS {
            file.write_all_at(&blank, b * blank.len() as u64)?;
        }
        Ok(Nand { file })
    }

    pub fn open(path: &Path) -> io::Result<Nand> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let want = BLOCKS * (PAGE_OOB * PAGES_PER_BLOCK) as u64;
        if file.metadata()?.len() != want {
            return Err(err(format!(
                "{}: not a {want}-byte flash file",
                path.display()
            )));
        }
        Ok(Nand { file })
    }

    fn page_pos(page: u64) -> u64 {
        page * PAGE_OOB as u64
    }

    pub fn is_bad(&self, eb: u64) -> io::Result<bool> {
        for p in 0..2 {
            let mut b = [0u8; 1];
            self.file.read_exact_at(
                &mut b,
                Self::page_pos(eb * PAGES_PER_BLOCK as u64 + p) + PAGE as u64,
            )?;
            if b[0] != 0xFF {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn mark_bad(&self, eb: u64) -> io::Result<()> {
        for p in 0..2 {
            self.file.write_all_at(
                &[0],
                Self::page_pos(eb * PAGES_PER_BLOCK as u64 + p) + PAGE as u64,
            )?;
        }
        Ok(())
    }

    pub fn bad_blocks(&self) -> io::Result<Vec<u64>> {
        let mut v = Vec::new();
        for eb in 0..BLOCKS {
            if self.is_bad(eb)? {
                v.push(eb);
            }
        }
        Ok(v)
    }

    pub fn erase(&self, eb: u64) -> io::Result<()> {
        if self.is_bad(eb)? {
            return Err(err(format!("erase of bad block {eb}")));
        }
        let blank = vec![0xFFu8; PAGE_OOB * PAGES_PER_BLOCK];
        self.file
            .write_all_at(&blank, Self::page_pos(eb * PAGES_PER_BLOCK as u64))
    }

    /// Data bytes at a linear flash offset (no bad-block skipping, like a raw read).
    pub fn read(&self, off: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut pos = off;
        while out.len() < len {
            let (page, col) = (pos / PAGE as u64, (pos % PAGE as u64) as usize);
            let n = (PAGE - col).min(len - out.len());
            let mut buf = vec![0u8; n];
            self.file
                .read_exact_at(&mut buf, Self::page_pos(page) + col as u64)?;
            out.extend_from_slice(&buf);
            pos += n as u64;
        }
        Ok(out)
    }

    /// Programs data at a page-aligned offset: NAND can only clear bits.
    pub fn program(&self, off: u64, data: &[u8]) -> io::Result<()> {
        if !off.is_multiple_of(PAGE as u64) {
            return Err(err(format!("program at {off:#x}: not page aligned")));
        }
        for (i, chunk) in data.chunks(PAGE).enumerate() {
            let page = off / PAGE as u64 + i as u64;
            let mut cur = vec![0u8; chunk.len()];
            self.file.read_exact_at(&mut cur, Self::page_pos(page))?;
            for (c, d) in cur.iter_mut().zip(chunk) {
                *c &= d;
            }
            self.file.write_all_at(&cur, Self::page_pos(page))?;
        }
        Ok(())
    }

    /// U-Boot `nand read.e`: `len` bytes from good blocks starting at `start`,
    /// not past `end`.
    pub fn read_skip_bad(&self, start: u64, end: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut pos = start;
        while out.len() < len {
            if pos >= end {
                return Err(err(format!(
                    "read.e {start:#x}+{len:#x}: past the end at {end:#x}"
                )));
            }
            let eb = pos / BLOCK;
            if self.is_bad(eb)? {
                pos = (eb + 1) * BLOCK;
                continue;
            }
            let n = ((eb + 1) * BLOCK - pos).min((len - out.len()) as u64) as usize;
            out.extend_from_slice(&self.read(pos, n)?);
            pos += n as u64;
        }
        Ok(out)
    }

    /// U-Boot `nand write.e` into erased blocks: good blocks only, from a block
    /// boundary, last page padded with 0xFF.
    pub fn write_skip_bad(&self, start: u64, end: u64, data: &[u8]) -> io::Result<()> {
        if !start.is_multiple_of(BLOCK) {
            return Err(err(format!("write.e at {start:#x}: not block aligned")));
        }
        let mut pos = start;
        let mut rest = data;
        while !rest.is_empty() {
            if pos >= end {
                return Err(err(format!(
                    "write.e {start:#x}+{:#x}: does not fit before {end:#x} (bad blocks included)",
                    data.len()
                )));
            }
            let eb = pos / BLOCK;
            if self.is_bad(eb)? {
                pos += BLOCK;
                continue;
            }
            let n = rest.len().min(BLOCK as usize);
            let mut chunk = rest[..n].to_vec();
            chunk.resize(n.div_ceil(PAGE) * PAGE, 0xFF);
            self.program(pos, &chunk)?;
            rest = &rest[n..];
            pos += BLOCK;
        }
        Ok(())
    }

    /// U-Boot `nand erase.part`: every good block of the range (bad ones skipped).
    pub fn erase_range(&self, start: u64, len: u64) -> io::Result<Vec<u64>> {
        let mut skipped = Vec::new();
        for eb in start / BLOCK..(start + len).div_ceil(BLOCK) {
            if self.is_bad(eb)? {
                skipped.push(eb);
            } else {
                self.erase(eb)?;
            }
        }
        Ok(skipped)
    }
}
