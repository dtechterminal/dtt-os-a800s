//! A/B slots switched only through the U-Boot environment (D4).
//!
//! The stock U-Boot has the simple command parser only: no `if`, no `setexpr`, no
//! `bootcount` (none of their strings are in the 2.2.31ww U-Boot), but it has
//! `run`, `setenv`, `saveenv`, `${var}` expansion and `nand read.e`, and a failed
//! command does not stop a `;` list (that is how the stock `bootcmd` falls back to
//! RECOVERY). The boot counter is therefore a chain of variables instead of a
//! number. With `tries = 3` and a trial of slot B:
//!
//! ```text
//! bootcmd   = bootlogo 0 0 0 0; run dtt_t_${dtt_try}; run dtt_boot_${dtt_slot}; run dtt_boot_a; run dtt_boot_b
//! dtt_try   = b3                                   (set by the updater to arm the trial)
//! dtt_t_b3  = setenv dtt_try b2; saveenv; run dtt_boot_b
//! dtt_t_b2  = setenv dtt_try b1; saveenv; run dtt_boot_b
//! dtt_t_b1  = setenv dtt_try; saveenv; run dtt_boot_b
//! dtt_t_    = echo                                 (no trial pending: no-op)
//! dtt_boot_b = env export -t -s 0x800 0x21f00000 dtt_b_bootargs; env import -t 0x21f00006 0x7fa;
//!              nand read.e 0x21000000 <slot b source> ${dtt_len_b};
//!              nand read.e 0x22000000 RECOVERY 0x240000; bootm 0x22000000
//! dtt_b_bootargs = <dtt_args> initrd=528M,<len>k dtt.slot=b   (the whole kernel command line)
//! ```
//!
//! **Kernel arguments without a long command.** U-Boot's command buffer is 512 bytes
//! (`CONFIG_SYS_CBSIZE`): it refuses a longer command and cuts an expanded token at 511
//! bytes, and the kernel arguments alone are about 490. So no command ever holds them:
//! Linux writes each slot's whole command line into `dtt_<x>_bootargs` (`fw_setenv` has no
//! such limit), and at boot `env export -t` writes `dtt_b_bootargs=<value>\n` to RAM
//! (zeroed first, `-s`), and `env import -t` of the same bytes from 6 bytes on (`bootargs=…`)
//! sets `bootargs`. If the variable is missing the buffer stays zero and the import does
//! nothing. The vendor `bootm` copies `bootargs` into a 516-byte stack buffer to append
//! ` Acc=0 gsnr=0 upd=0`, so a slot's command line must stay within [`BOOTARGS_MAX`]:
//! `initrd=` is written in `memparse` units (`528M,4852k`) and the stock duplicate
//! `loglevel=3` (the later `loglevel=0` wins) is left out.
//!
//! Each trial boot uses one try *before* it boots, so a kernel that hangs or
//! panics (`panic=5`) still uses up its tries; when none are left, `dtt_try` is
//! empty and U-Boot boots the confirmed slot `dtt_slot`. A slot whose image fails
//! `bootm`'s check falls through to the next command at once. Linux confirms a
//! trial by setting `dtt_slot` to it (one write). `bootargs` is only changed in RAM
//! for the boot; it is never saved.

use crate::env::{EnvChange, EnvVars};
use crate::error::{Code, Result, err};
use crate::layout::Layout;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn letter(self) -> &'static str {
        match self {
            Slot::A => "a",
            Slot::B => "b",
        }
    }

    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    pub fn parse(s: &str) -> Option<Slot> {
        match s {
            "a" => Some(Slot::A),
            "b" => Some(Slot::B),
            _ => None,
        }
    }
}

/// `dtt.slot=a|b` from the kernel command line. Absent: booted by the stock
/// `bootcmd`, which loads the rootfs partition, i.e. slot A.
pub fn running_slot(cmdline: &str) -> Option<Slot> {
    cmdline
        .split_whitespace()
        .find_map(|t| t.strip_prefix("dtt.slot="))
        .and_then(Slot::parse)
}

/// `bootlogo 0 0 0 0` first, as in the stock `bootcmd` the camera has now: U-Boot draws
/// the power-on picture from MISC (DECISIONS D19, CAMERA-ISSUES U14). It only reads
/// MISC; if it fails, the `;` list goes on.
pub const BOOTCMD: &str = "bootlogo 0 0 0 0; run dtt_t_${dtt_try}; run dtt_boot_${dtt_slot}; run dtt_boot_a; run dtt_boot_b";

/// RAM where `dtt_boot_<x>` exports `dtt_<x>_bootargs` for a moment: between the largest
/// initrd (0x21000000 + 9 MiB) and the kernel (0x22000000), inside the area U-Boot's SD
/// update already loads payloads into (up to 0x23738000), far under U-Boot's stack and heap.
pub const ARGS_ADDR: u64 = 0x21f0_0000;
/// Bytes `env export -s` zeroes there (the import reads them all, up to the first NUL).
pub const ARGS_BUF: u64 = 0x800;
/// The longest kernel command line the vendor `bootm` survives: it `strcpy`s `bootargs`
/// into a 516-byte stack buffer and appends ` Acc=0` and ` gsnr=0 upd=0` (U-Boot 2.2.31ww,
/// `SetAccBootArgs`/`SetGsnrBootArgs`).
pub const BOOTARGS_MAX: usize = 496;
/// What our boot scripts allow themselves per variable: U-Boot refuses a command of 512
/// bytes or more (`CONFIG_SYS_CBSIZE`).
pub const SCRIPT_MAX: usize = 480;

/// The variable holding a slot's whole kernel command line. `dtt_a_` is 6 bytes: the
/// import starts at `ARGS_ADDR + 6`, where the export's `bootargs=` begins.
pub fn bootargs_var(slot: Slot) -> String {
    format!("dtt_{}_bootargs", slot.letter())
}

/// A number for the kernel command line in the shortest form Linux `memparse` reads back
/// exactly: `528M`, `4852k`, else `0x…` (fwpack `uboot::mem_arg`).
pub fn mem_arg(n: u64) -> String {
    if n != 0 && n.is_multiple_of(1 << 20) {
        format!("{}M", n >> 20)
    } else if n != 0 && n.is_multiple_of(1024) {
        format!("{}k", n >> 10)
    } else {
        format!("{n:#x}")
    }
}

/// A slot's whole kernel command line: `dtt_args`, its initrd (`len` bytes at the layout's
/// initrd address) and `dtt.slot=`. Refused when longer than [`BOOTARGS_MAX`].
pub fn slot_bootargs(layout: &Layout, dtt_args: &str, slot: Slot, len: u64) -> Result<String> {
    let v = format!(
        "{dtt_args} initrd={},{} dtt.slot={}",
        mem_arg(layout.boot.initrd_addr),
        mem_arg(len),
        slot.letter()
    );
    if dtt_args.is_empty() || v.len() > BOOTARGS_MAX {
        return err(
            Code::Refused,
            format!(
                "kernel command line of {} bytes (U-Boot's bootm takes at most {BOOTARGS_MAX})",
                v.len()
            ),
        );
    }
    Ok(v)
}

/// The boot script variables (everything U-Boot executes).
pub fn boot_script(layout: &Layout) -> Vec<(String, String)> {
    let b = &layout.boot;
    let mut vars = Vec::new();
    for slot in [Slot::A, Slot::B] {
        let s = layout.slot(slot);
        let x = slot.letter();
        vars.push((
            format!("dtt_boot_{x}"),
            format!(
                "env export -t -s {buf:#x} {aa:#x} {var}; env import -t {ia6:#x} {isz:#x}; \
                 nand read.e {ia:#x} {src} ${{dtt_len_{x}}}; \
                 nand read.e {ka:#x} {kernel} {kr:#x}; bootm {ka:#x}",
                buf = ARGS_BUF,
                aa = ARGS_ADDR,
                var = bootargs_var(slot),
                ia6 = ARGS_ADDR + 6,
                isz = ARGS_BUF - 6,
                ia = b.initrd_addr,
                src = s.uboot_source,
                ka = b.kernel_addr,
                kernel = s.kernel,
                kr = b.kernel_read,
            ),
        ));
        for n in 1..=b.tries {
            let next = if n > 1 {
                format!("setenv dtt_try {x}{}", n - 1)
            } else {
                "setenv dtt_try".to_string()
            };
            vars.push((
                format!("dtt_t_{x}{n}"),
                format!("{next}; saveenv; run dtt_boot_{x}"),
            ));
        }
    }
    vars.push(("dtt_t_".into(), "echo".into()));
    vars.push(("bootcmd".into(), BOOTCMD.into()));
    vars
}

/// Kernel arguments for our slots, from the stock `bootargs`: drops `initrd=`
/// (set per slot) and any `dtt.slot=`, every `loglevel=` but the last (the kernel takes the
/// last one; stock has `loglevel=3 loglevel=0`), optionally replaces `mtdparts=` (to add
/// the slot B partition), adds `extra`.
pub fn kernel_args(stock_bootargs: &str, mtdparts: Option<&str>, extra: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let toks: Vec<&str> = stock_bootargs.split_whitespace().collect();
    for (i, t) in toks.iter().copied().enumerate() {
        if t.starts_with("initrd=") || t.starts_with("dtt.slot=") {
            continue;
        }
        if t.starts_with("loglevel=") && toks[i + 1..].iter().any(|u| u.starts_with("loglevel=")) {
            continue;
        }
        if t.starts_with("mtdparts=")
            && let Some(m) = mtdparts
        {
            out.push(format!("mtdparts={m}"));
            continue;
        }
        if extra
            .split_whitespace()
            .any(|e| e.split('=').next() == t.split('=').next())
        {
            continue; // replaced by `extra`
        }
        out.push(t.to_string());
    }
    out.extend(extra.split_whitespace().map(str::to_string));
    out.join(" ")
}

/// The media heap argument of a kernel command line (the first; the second is the IPU's).
fn mma_heap(args: &str) -> Option<&str> {
    args.split(' ')
        .find(|t| t.starts_with("mma_heap=mma_heap_name0,"))
}

/// First switch from the stock `bootcmd` to ours (one environment write).
/// Slot A is the image that is running now, `slot_a_len` bytes long.
pub fn arm_changes(
    layout: &Layout,
    env: &EnvVars,
    slot_a_len: u64,
    mtdparts: Option<&str>,
    extra: &str,
) -> Result<Vec<EnvChange>> {
    let mut ch: Vec<EnvChange> = boot_script(layout)
        .into_iter()
        .map(|(k, v)| (k, Some(v)))
        .collect();
    let stock_args = env.get("bootargs").cloned().unwrap_or_default();
    let mut args = kernel_args(&stock_args, mtdparts, extra);
    // An SD install of ours (fwpack `--mma-heap`) may have made the media heap smaller in
    // `dtt_args` only, `bootargs` stays 70mai's: arming again keeps that size.
    if env.get("bootcmd").is_some_and(|c| c == BOOTCMD)
        && let Some(heap) = env.get("dtt_args").and_then(|a| mma_heap(a))
        && let Some(stock) = mma_heap(&args)
    {
        args = args.replace(stock, heap);
    }
    // Every slot image that fits a slot must also fit the command line: the largest that is
    // not a whole number of KiB (written in hex, the longest form).
    let largest = layout.slot.a.max_bytes.max(layout.slot.b.max_bytes);
    slot_bootargs(layout, &args, Slot::B, largest.saturating_sub(1).max(1))?;
    ch.push(("dtt_args".into(), Some(args.clone())));
    ch.push((
        bootargs_var(Slot::A),
        Some(slot_bootargs(layout, &args, Slot::A, slot_a_len)?),
    ));
    // A slot B installed before keeps booting with the new arguments.
    if let Some(len_b) = env.get("dtt_len_b").and_then(|v| parse_hex(v)) {
        ch.push((
            bootargs_var(Slot::B),
            Some(slot_bootargs(layout, &args, Slot::B, len_b)?),
        ));
    }
    ch.push(("dtt_len_a".into(), Some(format!("{slot_a_len:#x}"))));
    ch.push(("dtt_slot".into(), Some("a".into())));
    ch.push(("dtt_try".into(), None));
    if let Some(old) = env.get("bootcmd")
        && old != BOOTCMD
    {
        ch.push(("dtt_stock_bootcmd".into(), Some(old.clone())));
    }
    Ok(ch)
}

fn parse_hex(v: &str) -> Option<u64> {
    u64::from_str_radix(v.strip_prefix("0x")?, 16).ok()
}

/// Arms a trial boot of `slot` (image `len` bytes): its length, its kernel command line
/// (from the environment's `dtt_args`) and the tries.
pub fn trial_changes(
    layout: &Layout,
    env: &EnvVars,
    slot: Slot,
    len: u64,
) -> Result<Vec<EnvChange>> {
    let args = env.get("dtt_args").map(String::as_str).unwrap_or("");
    Ok(vec![
        (
            format!("dtt_len_{}", slot.letter()),
            Some(format!("{len:#x}")),
        ),
        (
            bootargs_var(slot),
            Some(slot_bootargs(layout, args, slot, len)?),
        ),
        (
            "dtt_try".into(),
            Some(format!("{}{}", slot.letter(), layout.boot.tries)),
        ),
    ])
}

/// Makes the running slot the confirmed one and records the counters, so the
/// anti-rollback floor survives a wipe of `/data`.
pub fn confirm_changes(running: Slot, counter: u64, floor: u64) -> Vec<EnvChange> {
    vec![
        ("dtt_slot".into(), Some(running.letter().into())),
        ("dtt_try".into(), None),
        ("dtt_counter".into(), Some(counter.to_string())),
        ("dtt_floor".into(), Some(floor.to_string())),
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootStatus {
    /// Our `bootcmd` is installed.
    pub armed: bool,
    pub running: Slot,
    /// `dtt_slot` (A when not armed).
    pub confirmed: Slot,
    /// Pending trial: slot and tries left (`dtt_try`).
    pub trial: Option<(Slot, u32)>,
}

impl BootStatus {
    pub fn read(env: &EnvVars, cmdline: &str) -> BootStatus {
        let armed = env.get("bootcmd").map(String::as_str) == Some(BOOTCMD);
        let running = running_slot(cmdline).unwrap_or(Slot::A);
        let confirmed = env
            .get("dtt_slot")
            .and_then(|s| Slot::parse(s))
            .unwrap_or(Slot::A);
        let trial = env.get("dtt_try").filter(|t| !t.is_empty()).and_then(|t| {
            let (s, n) = t.split_at(1);
            Some((Slot::parse(s)?, n.parse().ok()?))
        });
        BootStatus {
            armed,
            running,
            confirmed,
            trial,
        }
    }

    /// Booted into a slot that is not yet confirmed.
    pub fn in_trial(&self) -> bool {
        self.armed && self.running != self.confirmed
    }
}
