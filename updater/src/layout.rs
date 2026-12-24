//! `/etc/dtt/layout.toml`: where the slots are and how U-Boot loads them.
//! Every value is a Phase 0 prediction until PHASE0.md step 5 confirms it; the
//! file in the image is `os/board/a800s/rootfs_overlay/etc/dtt/layout.toml`.

use std::path::PathBuf;

use serde::Deserialize;

use crate::error::{Code, Result, err};
use crate::guard;
use crate::slots::Slot;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    /// Hardware id this camera accepts in `manifest.hardware` (e.g. `A800S-1`).
    pub hardware: String,
    pub boot: BootConfig,
    pub slot: Slots,
    pub pkg: PkgConfig,
    #[serde(default)]
    pub paths: Paths,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootConfig {
    /// RAM address U-Boot loads the kernel to (stock: 0x22000000).
    pub kernel_addr: u64,
    /// RAM address of the initramfs (stock `initrd=0x21000000,…`).
    pub initrd_addr: u64,
    /// Bytes of the kernel partition U-Boot reads (stock 0x240000).
    pub kernel_read: u64,
    /// Trial boots of a new slot before U-Boot falls back (1..=5).
    pub tries: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slots {
    pub a: SlotConfig,
    pub b: SlotConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotConfig {
    /// Linux MTD partition name the image is written to.
    pub partition: String,
    /// What U-Boot's `nand read.e` reads: a partition name in U-Boot's own
    /// `mtdparts`, or an absolute flash offset written as `0x…`.
    pub uboot_source: String,
    /// Kernel partition this slot boots (`KERNEL` or `RECOVERY`, stock kernel, D6).
    pub kernel: String,
    /// Largest image (bytes), bad-block margin already taken off.
    pub max_bytes: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PkgConfig {
    /// Root of the service overrides (`/pkg`, the `pkg` directory of the `dtt` UBI volume);
    /// overrides live in `<dir>/<slot>/bin/<name>`.
    pub dir: PathBuf,
    /// Where the slot image keeps the built-in binaries (`/usr/bin`): the base of
    /// a service delta when no override is installed.
    pub builtin_dir: PathBuf,
    /// Components that may be updated with scope `service` (one binary each).
    pub components: Vec<String>,
    /// Add-ons: programs that are not in the slot image and are installed only when the owner
    /// asks (README "Add-ons"). One file each, like `components`.
    #[serde(default)]
    pub addons: Vec<String>,
    /// Seconds a restarted service must stay up before the update counts.
    pub health_window_s: u64,
    /// Largest service binary (bytes).
    pub max_bytes: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Paths {
    pub state: PathBuf,
    pub release: PathBuf,
    pub cmdline: PathBuf,
    /// The only directories `serve` reads packages from: camweb stages uploads in the RAM
    /// one (rcS) or on `/data`, and the card's is for a package root copies there over SSH.
    /// A request naming any other path is refused.
    pub staging: Vec<PathBuf>,
    /// Socket camweb talks to.
    pub socket: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            state: "/data/updater/state.json".into(),
            release: "/etc/dtt/release.json".into(),
            cmdline: "/proc/cmdline".into(),
            staging: vec![
                "/run/dtt-update".into(),
                "/data/update".into(),
                "/mnt/mmc/.dtt-update".into(),
            ],
            socket: "/run/dtt/updater.sock".into(),
        }
    }
}

impl Layout {
    pub fn parse(text: &str) -> Result<Layout> {
        let l: Layout = toml::from_str(text)
            .map_err(|e| crate::UpdateError::new(Code::BadManifest, format!("layout: {e}")))?;
        l.check()?;
        Ok(l)
    }

    pub fn load(path: &std::path::Path) -> Result<Layout> {
        Layout::parse(&std::fs::read_to_string(path)?)
    }

    pub fn slot(&self, s: Slot) -> &SlotConfig {
        match s {
            Slot::A => &self.slot.a,
            Slot::B => &self.slot.b,
        }
    }

    /// Names the flash guard may accept for writing.
    pub fn writable_partitions(&self) -> [&str; 2] {
        [&self.slot.a.partition, &self.slot.b.partition]
    }

    fn check(&self) -> Result<()> {
        if !(1..=5).contains(&self.boot.tries) {
            return err(Code::BadManifest, "layout: tries must be 1..=5");
        }
        for (name, s) in [("a", &self.slot.a), ("b", &self.slot.b)] {
            if guard::is_forbidden_name(&s.partition) {
                return err(
                    Code::Refused,
                    format!(
                        "layout: slot {name} partition {:?} is protected",
                        s.partition
                    ),
                );
            }
            if !matches!(s.kernel.as_str(), "KERNEL" | "RECOVERY") {
                return err(
                    Code::Refused,
                    format!("layout: slot {name} kernel must be KERNEL or RECOVERY"),
                );
            }
            match s.uboot_source.strip_prefix("0x") {
                Some(hex) => {
                    let off = u64::from_str_radix(hex, 16).map_err(|_| {
                        crate::UpdateError::new(Code::BadManifest, "layout: bad uboot_source")
                    })?;
                    if guard::overlaps_boot_chain(off, s.max_bytes) {
                        return err(
                            Code::Refused,
                            format!("layout: slot {name} offset {off:#x} is in the boot chain"),
                        );
                    }
                }
                None => {
                    if guard::is_forbidden_name(&s.uboot_source)
                        || !s
                            .uboot_source
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        return err(
                            Code::Refused,
                            format!("layout: slot {name} uboot_source {:?}", s.uboot_source),
                        );
                    }
                }
            }
            if s.max_bytes == 0 || s.max_bytes > 0x0100_0000 {
                return err(Code::BadManifest, "layout: max_bytes out of range");
            }
        }
        if self.slot.a.partition == self.slot.b.partition {
            return err(Code::BadManifest, "layout: both slots on one partition");
        }
        for c in self.pkg.components.iter().chain(&self.pkg.addons) {
            if !crate::manifest::valid_name(c) || c == crate::manifest::SLOT_COMPONENT {
                return err(
                    Code::BadManifest,
                    format!("layout: bad pkg component {c:?}"),
                );
            }
        }
        Ok(())
    }
}
