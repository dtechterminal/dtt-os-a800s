//! A flash file from the owner's Phase 0 backup (tools/phase0): one `dd` image
//! per partition, the kernel command line (for `mtdparts=`) and the per-partition
//! bad-block counts from sysfs. The backup holds secrets and vendor content:
//! it and the flash file stay off the repo.

use std::path::Path;

use crate::mtdparts::{self, Part};
use crate::nand::{self, Nand};

pub struct Built {
    pub parts: Vec<Part>,
    pub bad: Vec<u64>,
}

fn read_info(dir: &Path, name: &str) -> Result<String, String> {
    std::fs::read_to_string(dir.join("info").join(name)).map_err(|e| format!("info/{name}: {e}"))
}

/// `bad`: absolute erase-block numbers. They must match the sysfs counts.
pub fn build(backup: &Path, out: &Path, bad: &[u64]) -> Result<Built, String> {
    let cmdline = read_info(backup, "cmdline.txt")?;
    let m = cmdline
        .lines()
        .find_map(mtdparts::from_cmdline)
        .ok_or("info/cmdline.txt: no mtdparts=")?;
    let (_, parts) = mtdparts::parse(m, nand::SIZE)?;
    // Bad blocks per partition, as the camera's sysfs counted them.
    let ecc = read_info(backup, "ecc_before.txt")?;
    for (i, p) in parts.iter().enumerate() {
        let want: usize = ecc
            .lines()
            .find_map(|l| l.strip_prefix(&format!("/sys/class/mtd/mtd{i}/bad_blocks:")))
            .ok_or_else(|| format!("ecc_before.txt: no bad_blocks for mtd{i}"))?
            .trim()
            .parse()
            .map_err(|_| format!("ecc_before.txt: mtd{i} bad_blocks"))?;
        let have = bad
            .iter()
            .filter(|eb| (p.offset..p.offset + p.size).contains(&(**eb * nand::BLOCK)))
            .count();
        if have != want {
            return Err(format!(
                "{} (mtd{i}) has {want} bad block(s) on the camera, {have} given",
                p.name
            ));
        }
    }
    let flash = Nand::create(out).map_err(|e| e.to_string())?;
    for &eb in bad {
        flash.mark_bad(eb).map_err(|e| e.to_string())?;
    }
    for (i, p) in parts.iter().enumerate() {
        let f = backup.join("flash").join(format!("mtd{i}-{}.img", p.name));
        let img = std::fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        if img.len() as u64 != p.size {
            return Err(format!(
                "{}: {} bytes, partition is {}",
                f.display(),
                img.len(),
                p.size
            ));
        }
        // A raw copy: same offsets as the dump; bad blocks keep only their marker.
        for (b, chunk) in img.chunks(nand::BLOCK as usize).enumerate() {
            let off = p.offset + b as u64 * nand::BLOCK;
            if !bad.contains(&(off / nand::BLOCK)) {
                flash.program(off, chunk).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(Built {
        parts,
        bad: bad.to_vec(),
    })
}
