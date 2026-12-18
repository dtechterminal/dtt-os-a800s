//! Host-side checks for Phase 0 output.
//!
//! The output text and exit codes are those of the former `phase0_host.py`;
//! see `usage()` for the commands.

mod fwcheck;
mod net;
mod py;
mod summary;
mod verify;

use md5::Md5;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

const HELP: &str = "\
Host-side checks for Phase 0 output.

  phase0-host verify  OUTDIR              backup complete and intact?
  phase0-host summary OUTDIR [--replaced a,b]   numbers for docs/PHASE0.md from samples.txt
  phase0-host compare BEFORE AFTER        per-partition hashes of two backups
  phase0-host fwcheck FW_DR2800.bin [--env OUTDIR]   integrity of an SD update image
  phase0-host net     OUTDIR              network and CPU facts (S1-S3, PHASE0 step 7)

OUTDIR is a folder made by phase0.sh (…/phase0/out/<date>-<mode>), copied off the SD card.
Exit status 0 = PASS, 1 = FAIL, 2 = usage error.
Run from the repository: cargo run --release -p phase0-host -- COMMAND ...";

const USAGE: &str = "usage: phase0-host [-h] {verify,summary,compare,fwcheck,net} ...";

// Layout predicted from the update script of the 350d 2.2.31ww image
// (set_partition.es mtdparts, CIS partition-info table, fw_env.config,
// rcS/demo.sh mtdblock numbers). See docs/PHASE0.md §Expected layout.
const PREDICTED: [(&str, u64); 13] = [
    ("IPL0", 0xC0000),
    ("IPL_CUST0", 0x60000),
    ("IPL_CUST1", 0x60000),
    ("UBOOT0", 0x60000),
    ("UBOOT1", 0x60000),
    ("ENV", 0x40000),
    ("KERNEL", 0x400000),
    ("RECOVERY", 0x400000),
    ("rootfs", 0x900000),
    ("KEY_CUST", 0xA0000),
    ("MISC", 0x480000),
    ("customer", 0x3E00000),
    ("UBI", 0x2820000),
];
const BOOT_CHAIN: [&str; 9] = [
    "IPL",
    "IPL0",
    "IPL_CUST",
    "IPL_CUST0",
    "IPL_CUST1",
    "UBOOT",
    "UBOOT0",
    "UBOOT1",
    "CIS",
];
/// May change between the dump and the re-read.
const VOLATILE: [&str; 2] = ["UBI", "ENV"];
const KCONFIG_KEYS: [&str; 29] = [
    "CONFIG_SMP",
    "CONFIG_NR_CPUS",
    "CONFIG_HZ",
    "CONFIG_PREEMPT",
    "CONFIG_CMDLINE",
    "CONFIG_IKCONFIG_PROC",
    "CONFIG_MODULES",
    "CONFIG_BLK_DEV_INITRD",
    "CONFIG_RD_GZIP",
    "CONFIG_RD_XZ",
    "CONFIG_MTD_UBI",
    "CONFIG_UBIFS_FS",
    "CONFIG_SQUASHFS",
    "CONFIG_SQUASHFS_XZ",
    "CONFIG_SQUASHFS_ZSTD",
    "CONFIG_OVERLAY_FS",
    "CONFIG_F2FS_FS",
    "CONFIG_EXT4_FS",
    "CONFIG_VFAT_FS",
    "CONFIG_EXFAT_FS",
    "CONFIG_WATCHDOG",
    "CONFIG_USB_GADGET",
    "CONFIG_USB_G_SERIAL",
    "CONFIG_USB_CONFIGFS",
    "CONFIG_CGROUPS",
    "CONFIG_NAMESPACES",
    "CONFIG_SECCOMP",
    "CONFIG_CFG80211",
    "CONFIG_CRYPTO_DEV_MSTAR",
];

/// Stop with exit status 1, as an uncaught Python exception did.
fn die(msg: &str) -> ! {
    let _ = std::io::stdout().flush();
    eprintln!("phase0-host: error: {msg}");
    std::process::exit(1);
}

fn file_hash<D: Digest>(path: &Path) -> String {
    let mut f =
        std::fs::File::open(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let mut h = D::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f
            .read(&mut buf)
            .unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    py::hex(&h.finalize())
}

fn file_sha256(path: &Path) -> String {
    file_hash::<Sha256>(path)
}

fn file_md5(path: &Path) -> String {
    file_hash::<Md5>(path)
}

fn fmt_size(n: u64) -> String {
    if n >= py::MIB as u64 {
        format!("{:.2} MiB", n as f64 / py::MIB as f64)
    } else {
        format!("{:.0} KiB", n as f64 / 1024.0)
    }
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("{USAGE}\nphase0-host: error: {msg}");
    ExitCode::from(2)
}

/// argparse-style parsing of one subcommand: positionals in any order with
/// `--opt VALUE`, `--opt=VALUE` or a unique prefix of the option name.
fn parse_sub(
    args: &[String],
    npos: usize,
    opt: Option<&str>,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut pos = Vec::new();
    let mut val = None;
    let mut it = args.iter();
    let mut only_pos = false;
    while let Some(a) = it.next() {
        if only_pos || a == "-" || !a.starts_with('-') {
            pos.push(a.clone());
            continue;
        }
        if a == "--" {
            only_pos = true;
            continue;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (a.as_str(), None),
        };
        match opt {
            Some(o) if name.len() > 2 && name.starts_with("--") && o.starts_with(&name[2..]) => {
                val = Some(match inline {
                    Some(v) => v,
                    None => it
                        .next()
                        .cloned()
                        .ok_or(format!("argument --{o}: expected one argument"))?,
                });
            }
            _ => return Err(format!("unrecognized arguments: {a}")),
        }
    }
    match pos.len().cmp(&npos) {
        std::cmp::Ordering::Less => Err("the following arguments are required".into()),
        std::cmp::Ordering::Greater => {
            Err(format!("unrecognized arguments: {}", pos[npos..].join(" ")))
        }
        std::cmp::Ordering::Equal => Ok((pos, val)),
    }
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| info.payload().downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "internal error".into());
        die(&msg);
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}\n\n{HELP}");
        return ExitCode::SUCCESS;
    }
    let Some(cmd) = args.first() else {
        return usage_error("the following arguments are required: cmd");
    };
    let rest = &args[1..];
    let rc = match cmd.as_str() {
        "verify" => match parse_sub(rest, 1, None) {
            Ok((p, _)) => {
                let rc = verify::cmd_verify(&p[0]);
                verify::kconfig_summary(&p[0]);
                rc
            }
            Err(e) => return usage_error(&e),
        },
        "summary" => match parse_sub(rest, 1, Some("replaced")) {
            Ok((p, r)) => {
                let replaced: BTreeSet<String> = r
                    .unwrap_or_default()
                    .split(',')
                    .filter(|x| !x.is_empty())
                    .map(String::from)
                    .collect();
                summary::cmd_summary(&p[0], &replaced)
            }
            Err(e) => return usage_error(&e),
        },
        "compare" => match parse_sub(rest, 2, None) {
            Ok((p, _)) => verify::cmd_compare(&p[0], &p[1]),
            Err(e) => return usage_error(&e),
        },
        "fwcheck" => match parse_sub(rest, 1, Some("env")) {
            Ok((p, env)) => fwcheck::cmd_fwcheck(&p[0], env.as_deref()),
            Err(e) => return usage_error(&e),
        },
        "net" => match parse_sub(rest, 1, None) {
            Ok((p, _)) => net::cmd_net(&p[0]),
            Err(e) => return usage_error(&e),
        },
        other => {
            return usage_error(&format!(
                "argument cmd: invalid choice: '{other}' (choose from verify, summary, compare, fwcheck, net)"
            ));
        }
    };
    let _ = std::io::stdout().flush();
    ExitCode::from(rc as u8)
}
