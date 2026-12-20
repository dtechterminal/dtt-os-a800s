//! Boot-chain refusal (README rule, PLAN §8, D4). Hard-coded, not configurable.
//!
//! IPL, IPL_CUST, UBOOT and CIS hold the SD-card recovery; KEY_CUST probably holds
//! per-unit factory data. The updater never writes them. Three independent checks,
//! each enough on its own:
//!
//! 1. **Name.** A partition whose name, without case, separators or a trailing
//!    copy number, is one of [`FORBIDDEN`] is refused (`IPL0`, `ipl_cust1`,
//!    `UBOOT1`, `CIS`, `KEY_CUST`, `NPT`...). `ENV` is refused for raw writes too:
//!    the environment is only changed through [`crate::env`].
//! 2. **Offset.** A partition that starts below [`BOOT_CHAIN_END`] (0x380000, the
//!    end of UBOOT1 in the predicted layout, PHASE0.md step 5) or overlaps that
//!    range is refused whatever its name.
//! 3. **Allowlist.** Only partitions the layout names as slots can be written, and
//!    the layout loader runs checks 1 and 2 on them too.
//!
//! The only way to get a [`WritablePartition`] is [`check_writable`], and every
//! [`crate::flash::Flash`] backend takes one and re-checks it before it opens the
//! device. On the camera, mdev removes the writable device nodes of these
//! partitions as well (`dtt-updater mtd-perms`, os/README.md), and the kernel
//! command line we propose marks them read-only (`ro` in `mtdparts`).

use crate::error::{Code, Result, err};

/// Name stems that are never written (compared after [`normalise`]).
pub const FORBIDDEN: &[&str] = &[
    "IPL", "IPLCUST", "UBOOT", "CIS", "KEYCUST", "NPT", "ENV", "BOOT", "SPL",
];

/// Everything below this flash offset is boot chain (CIS 0x0, IPL0 0x140000,
/// IPL_CUST0/1, UBOOT0/1 up to 0x37FFFF; PHASE0.md step 5, Evidence E2).
/// To confirm in Phase 0; if the real layout differs, only lower values are safe
/// to adopt without review, never higher ones that would uncover the boot chain.
pub const BOOT_CHAIN_END: u64 = 0x0038_0000;

/// A partition as the flash backend reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartitionInfo {
    pub name: String,
    /// `/dev/mtdN` index.
    pub index: u32,
    /// Absolute offset in the flash, when the kernel exposes it
    /// (`/sys/class/mtd/mtdN/offset`). `None` disables check 2 for this
    /// partition, never the other two.
    pub offset: Option<u64>,
    pub size: u64,
    pub erase_size: u64,
}

/// Proof that the guard accepted this partition for writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WritablePartition {
    info: PartitionInfo,
}

impl WritablePartition {
    pub fn info(&self) -> &PartitionInfo {
        &self.info
    }
}

/// Upper-case, drop everything but letters and digits, drop trailing digits:
/// `ipl_cust1` → `IPLCUST`, `UBOOT0` → `UBOOT`, ` Key-Cust ` → `KEYCUST`.
pub fn normalise(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    s.trim_end_matches(|c: char| c.is_ascii_digit()).to_string()
}

/// Check 1 alone: is this name a boot-chain (or otherwise never-written) partition?
pub fn is_forbidden_name(name: &str) -> bool {
    let n = normalise(name);
    if n.is_empty() {
        return true; // unnamed: refuse
    }
    FORBIDDEN
        .iter()
        .any(|f| n == *f || n.starts_with(f) && FORBIDDEN_PREFIX_ONLY.contains(f))
}

/// Stems where any name *starting* with them is refused as well (`UBOOTENV`,
/// `IPLCUSTBACKUP`, `CISX`). `ENV`, `BOOT` and `NPT` only match exactly, so a
/// name like `ENVELOPE` is not caught by them (it is still not on the allowlist).
const FORBIDDEN_PREFIX_ONLY: &[&str] = &["IPL", "IPLCUST", "UBOOT", "CIS", "KEYCUST", "SPL"];

/// The U-Boot environment partition as the camera's U-Boot names and places it
/// (`mtdparts`: `256k(ENV0)` right after UBOOT1; PHASE0.md step 5). Its name is
/// still forbidden for raw writes (check 1); this identifies it only for the
/// two places that must find it: the environment tool ([`crate::env`]) and the
/// device-node permissions (`dtt-updater mtd-perms`).
pub const ENV_PARTITION: &str = "ENV0";
pub const ENV_OFFSET: u64 = BOOT_CHAIN_END;
pub const ENV_SIZE: u64 = 0x0004_0000;

/// Whether `info` is the environment partition: the exact name and size, and
/// the exact offset when the kernel exposes it.
pub fn is_env_partition(info: &PartitionInfo) -> bool {
    info.name == ENV_PARTITION
        && info.size == ENV_SIZE
        && info.offset.is_none_or(|o| o == ENV_OFFSET)
}

/// Check 2 alone: does the partition overlap the boot-chain range?
pub fn overlaps_boot_chain(offset: u64, size: u64) -> bool {
    // Empty or overflowing ranges are refused too.
    offset < BOOT_CHAIN_END || size == 0 || offset.checked_add(size).is_none()
}

/// Checks 1 and 2, then 3 against `allowed` (the layout's slot partition names).
pub fn check_writable(info: &PartitionInfo, allowed: &[&str]) -> Result<WritablePartition> {
    if is_forbidden_name(&info.name) {
        return err(
            Code::Refused,
            format!(
                "refusing to write {:?}: boot chain or protected partition",
                info.name
            ),
        );
    }
    if let Some(off) = info.offset
        && overlaps_boot_chain(off, info.size)
    {
        return err(
            Code::Refused,
            format!(
                "refusing to write {:?}: offset {off:#x} is inside the boot chain (< {BOOT_CHAIN_END:#x})",
                info.name
            ),
        );
    }
    if !allowed.iter().any(|a| *a == info.name) {
        return err(
            Code::Refused,
            format!("refusing to write {:?}: not a slot partition", info.name),
        );
    }
    Ok(WritablePartition { info: info.clone() })
}

/// Re-check used by backends right before they open the device.
pub fn recheck(p: &WritablePartition, current: &PartitionInfo) -> Result<()> {
    if current != &p.info {
        return err(
            Code::Refused,
            format!("partition {} changed since it was checked", p.info.name),
        );
    }
    if is_forbidden_name(&current.name)
        || current
            .offset
            .is_some_and(|o| overlaps_boot_chain(o, current.size))
    {
        return err(
            Code::Refused,
            format!("refusing to write {:?}", current.name),
        );
    }
    Ok(())
}

/// U-Boot environment variables the updater may change (D4: boot command and boot
/// counter). Everything else (`bootargs`, `mtdparts`, `PackTime`, `forceupd`,
/// `SdUpgradeImage`, `ipaddr`...) is refused.
pub fn env_var_allowed(name: &str) -> bool {
    name == "bootcmd"
        || (name.starts_with("dtt_")
            && name.len() <= 32
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
}

/// U-Boot commands our boot script may contain. No write, erase, `sf`, `mw`,
/// `ubi`, `mtdparts`, `env default` or `reset`: reading and booting only, plus
/// `saveenv` for the trial counter and `bootlogo 0 0 0 0` (draws the power-on
/// picture from MISC, as the stock `bootcmd` does; it reads only). `env` only in the
/// two shapes `dtt_boot_<x>` uses to set `bootargs` (slots.rs), checked in
/// [`check_uboot_script`].
pub const ALLOWED_UBOOT_COMMANDS: &[&str] = &[
    "run",
    "setenv",
    "saveenv",
    "nand read.e",
    "bootm",
    "echo",
    "bootlogo 0 0 0 0",
    "env export",
    "env import",
];

fn hex_arg(s: &str) -> bool {
    s.strip_prefix("0x")
        .is_some_and(|h| !h.is_empty() && h.len() <= 8 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Checks one environment value that U-Boot will execute.
pub fn check_uboot_script(script: &str) -> Result<()> {
    if script.len() > crate::slots::SCRIPT_MAX {
        return err(
            Code::Refused,
            format!(
                "boot script of {} bytes (U-Boot runs at most 511; ours stay within {})",
                script.len(),
                crate::slots::SCRIPT_MAX
            ),
        );
    }
    let mut bootargs_changed = false;
    for cmd in script.split(';') {
        let cmd = cmd.trim();
        if cmd.is_empty() {
            continue;
        }
        let ok = ALLOWED_UBOOT_COMMANDS
            .iter()
            .any(|a| cmd == *a || cmd.starts_with(&format!("{a} ")));
        if !ok {
            return err(
                Code::Refused,
                format!("U-Boot command not allowed in a boot script: {cmd:?}"),
            );
        }
        if cmd.starts_with("env ") {
            let w: Vec<&str> = cmd.split_whitespace().collect();
            let ok = match w.as_slice() {
                // Writes text to RAM, nothing else.
                ["env", "export", "-t", "-s", size, addr, var] => {
                    hex_arg(size)
                        && hex_arg(addr)
                        && (*var == "dtt_a_bootargs" || *var == "dtt_b_bootargs")
                }
                // Adds variables to the RAM copy; never `-d`, which clears the environment.
                ["env", "import", "-t", addr, size] => hex_arg(addr) && hex_arg(size),
                _ => false,
            };
            if !ok {
                return err(
                    Code::Refused,
                    format!("env command not allowed in a boot script: {cmd:?}"),
                );
            }
            bootargs_changed |= w[1] == "import";
        }
        if let Some(rest) = cmd.strip_prefix("setenv ") {
            let var = rest.split_whitespace().next().unwrap_or("");
            if !(env_var_allowed(var) || var == "bootargs") {
                return err(Code::Refused, format!("boot script may not set {var:?}"));
            }
            bootargs_changed |= var == "bootargs";
        }
        // `bootargs` may change in RAM for this boot only, never be saved.
        if cmd == "saveenv" && bootargs_changed {
            return err(
                Code::Refused,
                "boot script saves the environment after changing bootargs",
            );
        }
        if cmd.starts_with("nand read.e ") {
            // nand read.e ADDR PART|OFFSET LEN: a read, never a write.
            let target = cmd.split_whitespace().nth(3).unwrap_or("");
            if is_forbidden_name(target) && !target.starts_with("0x") {
                return err(Code::Refused, format!("boot script reads {target:?}"));
            }
        }
    }
    Ok(())
}
