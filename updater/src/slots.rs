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
//! dtt_boot_b = setenv bootargs ${dtt_args} initrd=0x21000000,${dtt_len_b} dtt.slot=b;
//!              nand read.e 0x21000000 <slot b source> ${dtt_len_b};
//!              nand read.e 0x22000000 RECOVERY 0x240000; bootm 0x22000000
//! ```
//!
//! Each trial boot uses one try *before* it boots, so a kernel that hangs or
//! panics (`panic=5`) still uses up its tries; when none are left, `dtt_try` is
//! empty and U-Boot boots the confirmed slot `dtt_slot`. A slot whose image fails
//! `bootm`'s check falls through to the next command at once. Linux confirms a
//! trial by setting `dtt_slot` to it (one write). `bootargs` is only changed in RAM
//! for the boot; it is never saved.

use crate::env::{EnvChange, EnvVars};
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
                "setenv bootargs ${{dtt_args}} initrd={ia:#x},${{dtt_len_{x}}} dtt.slot={x}; \
                 nand read.e {ia:#x} {src} ${{dtt_len_{x}}}; \
                 nand read.e {ka:#x} {kernel} {kr:#x}; bootm {ka:#x}",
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
/// (set per slot) and any `dtt.slot=`, optionally replaces `mtdparts=` (to add
/// the slot B partition and mark the boot chain read-only), adds `extra`.
pub fn kernel_args(stock_bootargs: &str, mtdparts: Option<&str>, extra: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for t in stock_bootargs.split_whitespace() {
        if t.starts_with("initrd=") || t.starts_with("dtt.slot=") {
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

/// First switch from the stock `bootcmd` to ours (one environment write).
/// Slot A is the image that is running now, `slot_a_len` bytes long.
pub fn arm_changes(
    layout: &Layout,
    env: &EnvVars,
    slot_a_len: u64,
    mtdparts: Option<&str>,
    extra: &str,
) -> Vec<EnvChange> {
    let mut ch: Vec<EnvChange> = boot_script(layout)
        .into_iter()
        .map(|(k, v)| (k, Some(v)))
        .collect();
    let stock_args = env.get("bootargs").cloned().unwrap_or_default();
    ch.push((
        "dtt_args".into(),
        Some(kernel_args(&stock_args, mtdparts, extra)),
    ));
    ch.push(("dtt_len_a".into(), Some(format!("{slot_a_len:#x}"))));
    ch.push(("dtt_slot".into(), Some("a".into())));
    ch.push(("dtt_try".into(), None));
    if let Some(old) = env.get("bootcmd")
        && old != BOOTCMD
    {
        ch.push(("dtt_stock_bootcmd".into(), Some(old.clone())));
    }
    ch
}

/// Arms a trial boot of `slot` (image `len` bytes).
pub fn trial_changes(layout: &Layout, slot: Slot, len: u64) -> Vec<EnvChange> {
    vec![
        (
            format!("dtt_len_{}", slot.letter()),
            Some(format!("{len:#x}")),
        ),
        (
            "dtt_try".into(),
            Some(format!("{}{}", slot.letter(), layout.boot.tries)),
        ),
    ]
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
