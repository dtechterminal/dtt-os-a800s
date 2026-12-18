//! dtt-emu: the A800S as far as DTT OS depends on it (tools/emu/README.md).
//!
//! - [`nand`]: the 128 MiB SPI-NAND as one file (data + OOB per page), shared
//!   with the patched Linux nandsim, so U-Boot (here) and Linux (QEMU) see the
//!   same bytes and bad blocks.
//! - [`uboot`]: ENV0, the SD-card update script and `bootcmd`.
//! - [`qemu`]: Linux on the emulator kernel with the image U-Boot loaded.
//! - [`phase0`]: a flash file from the owner's Phase 0 backup.
//! - [`sd`]: the SD card, a FAT image (U-Boot's update file, the debug boot log).

pub mod mtdparts;
pub mod nand;
pub mod phase0;
pub mod qemu;
pub mod sd;
pub mod stock;
pub mod uboot;
pub mod uimage;
pub mod verify;

/// Kernel command line for the emulator kernel: U-Boot's `bootargs` minus
/// `initrd=` (QEMU passes the same bytes itself), plus what the emulator needs.
/// `loglevel` is left as U-Boot set it unless `verbose`.
pub fn linux_cmdline(bootargs: &str, protect_blocks: Option<&str>, verbose: bool) -> String {
    let mut v: Vec<String> = bootargs
        .split_whitespace()
        .filter(|t| !t.starts_with("initrd="))
        .map(str::to_string)
        .collect();
    v.push("console=ttyAMA0".into());
    v.push("rdinit=/emu/preinit".into());
    // The emulator logs every erase; keep the boot log (UBI attach, rcS) too.
    // Not more: printk keeps three times this again as metadata, out of RAM.
    v.push("log_buf_len=1M".into());
    v.push("nandsim.mtd_name=nand0".into());
    v.push("nandsim.no_ecc=1".into());
    v.push("nandsim.cache_persist=1".into());
    v.push(format!("nandsim.id_bytes={}", nand::NANDSIM_ID));
    if let Some(p) = protect_blocks {
        v.push(format!("nandsim.protect_blocks={p}"));
    }
    if verbose {
        v.push("loglevel=7".into());
    }
    v.join(" ")
}

/// Where the emulated card appears in the guest: the second virtio disk, its
/// first partition, then the whole disk (the camera's `mmcblk0p1`, `mmcblk0`).
/// The debug image's SD logger reads this from the command line (`dtt.sdlog=`,
/// os/board/a800s/debug-sdlog/dtt-sdlog); without it it looks for mmcblk0.
pub const SD_GUEST_DEVS: &str = "vdb1,vdb";
