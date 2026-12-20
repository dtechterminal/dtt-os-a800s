//! The boot-slot environment an SD install leaves behind (updater/README.md "SD install
//! resets the boot slots").
//!
//! Our `FW_DR2800.bin` rewrites slot A (rootfs), so its script also sets every U-Boot variable
//! that says which slot boots and how long it is, right before the `setenv PackTime` and the
//! one `saveenv` it already does. Whatever state the camera was in (stock `bootcmd`, armed,
//! slot B confirmed, a trial pending), the next power-on boots the slot A it just wrote.
//!
//! Two modes:
//!
//! - [`Mode::Ab`] (default): exactly the variables `dtt-updater arm` writes
//!   (updater `slots::arm_changes`), for slot A of the written length, slot A confirmed, no
//!   trial. The camera is armed: slot packages install from the app. A slot's kernel command
//!   line (`dtt_a_bootargs`, about 490 bytes) is longer than any command U-Boot runs (512-byte
//!   buffer, [`crate::uboot`]), so the script never builds it with `setenv`: the image carries
//!   the variables as a small text block (section [`ENV_SECTION`]) and the script loads it and
//!   runs `env import -t` on it. The line before sets 70mai's `bootcmd`, so if the import did
//!   not run the camera still boots slot A the stock way.
//! - [`Mode::Stock`] (recovery): 70mai's own `bootcmd` (the one the camera booted with before
//!   it was ever armed), slot A confirmed, no trial, with plain `setenv` lines only. The camera
//!   is not armed. For when the A/B boot script does not come up on a camera.
//!
//! Both leave `dtt_counter`, `dtt_floor`, `dtt_len_b`, `dtt_b_bootargs`,
//! `dtt_stock_bootcmd` and `mtdparts` as they are. `bootargs` only with `--mma-heap`
//! ([`heap_bootargs`]): the stock mode then sets it the way 70mai's script does (its line with
//! the media heap size changed), and the A/B mode makes `dtt_args` from that line. [`check`] compares
//! every line and the block, byte for byte, with what [`script_lines`] and [`env_block`] write,
//! and [`limits`] checks every command and token against U-Boot's buffer. The names, values
//! and formats must stay those of `updater/src/slots.rs`; `tools/emu/tests/emu.rs` checks the
//! two against each other through the U-Boot model.

use crate::uboot::{self, Env};

/// The A/B `bootcmd` (updater `slots::BOOTCMD`).
pub const BOOTCMD: &str = "bootlogo 0 0 0 0; run dtt_t_${dtt_try}; run dtt_boot_${dtt_slot}; run dtt_boot_a; run dtt_boot_b";

/// 70mai's `bootcmd`, as stock 2.2.31ww's update script saves it (and as `fw_printenv` showed on
/// the owner's camera): kernel from KERNEL, 0x780000 of rootfs, RECOVERY if `bootm` fails.
pub const STOCK_BOOTCMD: &str = "bootlogo 0 0 0 0; nand read.e 0x22000000 KERNEL 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000;nand read.e 0x22000000 RECOVERY 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000";

/// The kernel's partition table on an armed camera: the stock one with `customer` split into
/// `customer` and `ROOTFS_B` (updater/README.md "Arming a camera", `layout.toml` slot B),
/// sizes written in k/m where exact (the same partitions as stock's `0xA0000`, `0x480000`), to
/// keep the command line short. U-Boot's own `mtdparts` variable is never changed.
pub const MTDPARTS: &str = "nand0:768k@1280k(IPL0),384k(IPL_CUST0),384k(IPL_CUST1),384k(UBOOT0),384k(UBOOT1),256k(ENV0),4m(KERNEL),4m(RECOVERY),9m(rootfs),640k(KEY_CUST),4608k(MISC),53m(customer),9m(ROOTFS_B),-(UBI)";

/// What `dtt-updater arm` adds to the kernel arguments by default (`--extra`).
pub const EXTRA_ARGS: &str = "panic=5";

/// The image section holding the A/B variables as `env import -t` text.
pub const ENV_SECTION: &str = "dtt_env.es";

/// `os/board/a800s/rootfs_overlay/etc/dtt/layout.toml` `[boot]` and the two slots.
const INITRD_ADDR: u64 = 0x2100_0000;
const KERNEL_ADDR: u32 = 0x2200_0000;
const KERNEL_READ: u32 = 0x24_0000;
const TRIES: u32 = 3;
/// The largest slot image (`layout.toml` `max_bytes`).
const SLOT_BYTES_MAX: u64 = 0x8C_0000;
/// (slot, U-Boot source of its image, its kernel partition).
const SLOTS: [(&str, &str, &str); 2] = [("a", "rootfs", "KERNEL"), ("b", "0x4EE0000", "RECOVERY")];
/// updater `slots::ARGS_ADDR`, `ARGS_BUF`.
const ARGS_ADDR: u64 = 0x21f0_0000;
const ARGS_BUF: u64 = 0x800;

/// The longest script line or expanded token we write ([`uboot::TOKEN_MAX`]).
pub const LINE_MAX: usize = uboot::TOKEN_MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Armed: the A/B boot script, slot A confirmed (default).
    Ab,
    /// Not armed: 70mai's `bootcmd` (recovery).
    Stock,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "ab" => Some(Mode::Ab),
            "stock" => Some(Mode::Stock),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Ab => "ab",
            Mode::Stock => "stock",
        }
    }
}

/// What the image leaves in the environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootEnv {
    /// The A/B boot script; `dtt_args` is made from the stock image's `setenv bootargs` line
    /// ([`dtt_args`]).
    Ab { dtt_args: String },
    /// 70mai's `bootcmd`; `bootargs`, when set, is 70mai's `setenv bootargs` value (ending in
    /// `$(mtdparts)`) with the media heap size of `--mma-heap` ([`heap_bootargs`]).
    Stock { bootargs: Option<String> },
}

/// [`BootEnv::Stock`] that leaves `bootargs` as it is.
pub const STOCK: BootEnv = BootEnv::Stock { bootargs: None };

/// The media (MMA) heap the kernel reserves for the SigmaStar MI modules at the top of RAM:
/// `mma_heap=mma_heap_name0,miu=0,sz=<size>` in the kernel arguments. Linux gets what is left.
pub const HEAP_PREFIX: &str = "mma_heap=mma_heap_name0,miu=0,sz=";
/// The size 70mai's script sets (382.6 MiB of the 512 MiB).
pub const STOCK_HEAP: u64 = 0x17E9_C000;
/// The smallest heap we write: front and rear recording and both live streams used about
/// 154 MiB under cardv, 117 MiB front only under recorderd (21 Dec 2026).
pub const HEAP_MIN: u64 = 0x0A00_0000;

/// The media heap size of a kernel argument line (one [`HEAP_PREFIX`] word).
pub fn heap_size(args: &str) -> Result<u64, String> {
    let mut w = args
        .split_whitespace()
        .filter_map(|w| w.strip_prefix(HEAP_PREFIX));
    let (Some(v), None) = (w.next(), w.next()) else {
        return Err(format!(
            "the kernel arguments must have one {HEAP_PREFIX}…: {args}"
        ));
    };
    crate::image::parse_hex(v).ok_or_else(|| format!("bad media heap size {v}"))
}

/// `--mma-heap stock|SIZE`.
pub fn parse_heap(s: &str) -> Result<u64, String> {
    let n = if s == "stock" {
        STOCK_HEAP
    } else {
        crate::image::parse_hex(s).ok_or_else(|| format!("--mma-heap stock|0xSIZE, got {s:?}"))?
    };
    check_heap(n)?;
    Ok(n)
}

fn check_heap(n: u64) -> Result<(), String> {
    if !(HEAP_MIN..=STOCK_HEAP).contains(&n) || !n.is_multiple_of(0x1000) {
        return Err(format!(
            "media heap {n:#x}: must be a multiple of 4 KiB from {HEAP_MIN:#x} to 70mai's {STOCK_HEAP:#x}"
        ));
    }
    Ok(())
}

/// 70mai's `setenv bootargs` value with the media heap set to `size` (written the way 70mai
/// writes it, `0x` and upper-case digits). [`check_bootargs`] must pass.
pub fn heap_bootargs(stock_bootargs: &str, size: u64) -> Result<String, String> {
    check_heap(size)?;
    let a = stock_bootargs
        .split(' ')
        .map(|w| {
            if w.starts_with(HEAP_PREFIX) {
                format!("{HEAP_PREFIX}0x{size:X}")
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    check_bootargs(&a)?;
    Ok(a)
}

/// A `bootargs` the stock mode may set: kernel arguments in printable ASCII words with no
/// quote, `;` or `\`, single spaces, `$` only in the last word `$(mtdparts)` (the script line
/// is not quoted, so U-Boot puts its `mtdparts` variable there, as 70mai's does), one `LX_MEM=`
/// and one media heap of an allowed size; with `mtdparts` expanded it stays within what the
/// vendor `bootm` takes.
pub fn check_bootargs(a: &str) -> Result<(), String> {
    let Some(rest) = a.strip_suffix(" $(mtdparts)") else {
        return Err(format!("bootargs must end with ` $(mtdparts)`: {a}"));
    };
    if let Some(c) = rest
        .chars()
        .find(|c| !c.is_ascii_graphic() && *c != ' ' || "'\";$\\`".contains(*c))
    {
        return Err(format!("bootargs has {c:?}"));
    }
    if rest.is_empty() || rest.contains("  ") || rest.starts_with(' ') {
        return Err("bootargs has extra spaces".into());
    }
    let words: Vec<&str> = rest.split(' ').collect();
    if words.iter().filter(|w| w.starts_with("LX_MEM=")).count() != 1 {
        return Err("bootargs must have LX_MEM= once".into());
    }
    if words.iter().any(|w| w.starts_with("mtdparts=")) {
        return Err("bootargs must take mtdparts only from `$(mtdparts)`".into());
    }
    check_heap(heap_size(rest)?)?;
    let expanded = rest.len() + 1 + STOCK_MTDPARTS_VAR.len();
    if expanded > uboot::VENDOR_BOOTARGS_MAX {
        return Err(format!(
            "bootargs would be {expanded} bytes with mtdparts; U-Boot's bootm takes at most {}",
            uboot::VENDOR_BOOTARGS_MAX
        ));
    }
    Ok(())
}

/// U-Boot's `mtdparts` variable on a camera (stock, never changed), which `$(mtdparts)` brings in.
pub const STOCK_MTDPARTS_VAR: &str = "mtdparts=nand0:768k@1280k(IPL0),384k(IPL_CUST0),384k(IPL_CUST1),384k(UBOOT0),384k(UBOOT1),256k(ENV0),4m(KERNEL),4m(RECOVERY),9m(rootfs),0xA0000(KEY_CUST),0x480000(MISC),0x3E00000(customer),-(UBI)";

impl BootEnv {
    pub fn mode(&self) -> Mode {
        match self {
            BootEnv::Ab { .. } => Mode::Ab,
            BootEnv::Stock { .. } => Mode::Stock,
        }
    }

    /// The kernel arguments' media heap size this environment sets, if it sets one.
    pub fn heap(&self) -> Option<u64> {
        match self {
            BootEnv::Ab { dtt_args } => heap_size(dtt_args).ok(),
            BootEnv::Stock { bootargs } => bootargs.as_deref().and_then(|a| heap_size(a).ok()),
        }
    }
}

/// updater `slots::boot_script`'s `dtt_boot_<x>`: `bootargs` from `dtt_<x>_bootargs` through
/// `env export`/`env import` (the import starts 6 bytes on, past `dtt_<x>_`), then the slot's
/// initrd and kernel, `bootm`.
fn boot_slot(x: &str, src: &str, kernel: &str) -> String {
    format!(
        "env export -t -s {ARGS_BUF:#x} {ARGS_ADDR:#x} dtt_{x}_bootargs; env import -t {:#x} {:#x}; \
         nand read.e {INITRD_ADDR:#x} {src} ${{dtt_len_{x}}}; \
         nand read.e {KERNEL_ADDR:#x} {kernel} {KERNEL_READ:#x}; bootm {KERNEL_ADDR:#x}",
        ARGS_ADDR + 6,
        ARGS_BUF - 6
    )
}

/// A slot's whole kernel command line (updater `slots::slot_bootargs`).
pub fn slot_bootargs(dtt_args: &str, slot: &str, len: u64) -> String {
    format!(
        "{dtt_args} initrd={},{} dtt.slot={slot}",
        uboot::mem_arg(INITRD_ADDR),
        uboot::mem_arg(len)
    )
}

/// The variables in the order the script sets them; `None` deletes one.
pub fn vars(env: &BootEnv, slot_len: u64) -> Vec<(String, Option<String>)> {
    let mut v: Vec<(String, Option<String>)> = Vec::new();
    let bootcmd = match env {
        BootEnv::Ab { dtt_args } => {
            for (x, src, kernel) in SLOTS {
                v.push((format!("dtt_boot_{x}"), Some(boot_slot(x, src, kernel))));
                for n in 1..=TRIES {
                    let next = if n > 1 {
                        format!("setenv dtt_try {x}{}", n - 1)
                    } else {
                        "setenv dtt_try".to_string()
                    };
                    v.push((
                        format!("dtt_t_{x}{n}"),
                        Some(format!("{next}; saveenv; run dtt_boot_{x}")),
                    ));
                }
            }
            v.push(("dtt_t_".into(), Some("echo".into())));
            v.push(("dtt_args".into(), Some(dtt_args.clone())));
            v.push((
                "dtt_a_bootargs".into(),
                Some(slot_bootargs(dtt_args, "a", slot_len)),
            ));
            BOOTCMD
        }
        BootEnv::Stock { bootargs } => {
            if let Some(a) = bootargs {
                v.push(("bootargs".into(), Some(a.clone())));
            }
            STOCK_BOOTCMD
        }
    };
    v.push(("dtt_len_a".into(), Some(format!("{slot_len:#x}"))));
    v.push(("dtt_slot".into(), Some("a".into())));
    v.push(("dtt_try".into(), None));
    v.push(("bootcmd".into(), Some(bootcmd.into())));
    v
}

/// The `env import -t` text of the A/B variables: `name=value` lines (`name=` deletes), then a
/// NUL. `None` for [`Mode::Stock`], which sets its few variables with `setenv`.
pub fn env_block(env: &BootEnv, slot_len: u64) -> Option<Vec<u8>> {
    if env.mode() != Mode::Ab {
        return None;
    }
    let mut b = Vec::new();
    for (k, v) in vars(env, slot_len) {
        b.extend_from_slice(k.as_bytes());
        b.push(b'=');
        b.extend_from_slice(v.unwrap_or_default().as_bytes());
        b.push(b'\n');
    }
    b.push(0);
    Some(b)
}

/// A `setenv` line: a value with `;` or `$` is single-quoted the way 70mai's script sets its
/// `bootcmd`, with an opening quote only. The simple parser then neither splits it at `;` nor
/// expands `${…}`, and drops the quote; `setenv` joins the words with single spaces, so the
/// stored value is exactly the one given.
fn setenv(k: &str, v: Option<&str>) -> String {
    match v {
        None => format!("setenv {k}\n"),
        // Unquoted like 70mai's, so `$(mtdparts)` expands ([`check_bootargs`]).
        Some(v) if k == "bootargs" => format!("setenv {k} {v}\n"),
        Some(v) if v.contains([';', '$']) => format!("setenv {k} '{v}\n"),
        Some(v) => format!("setenv {k} {v}\n"),
    }
}

/// The script from the boot-slot section header up to (not including) `setenv PackTime`.
/// `block_offset`: where [`env_block`] lies in the image (A/B only).
///
/// A/B:
/// ```text
/// # File Partition: dtt_env.es
/// setenv bootcmd '<70mai's bootcmd>       (what boots if the import does not run)
/// fatload mmc 0 0x21000000 $(SdUpgradeImage) <size> <offset>
/// env import -t 0x21000000 <size>
/// # File Partition: set_config
/// ```
pub fn script_lines(env: &BootEnv, slot_len: u64, block_offset: usize) -> String {
    match env {
        BootEnv::Ab { .. } => {
            let size = env_block(env, slot_len).map_or(0, |b| b.len());
            let load = crate::image::LOAD_ADDR;
            format!(
                "# File Partition: {ENV_SECTION}\n{}fatload mmc 0 {load} $(SdUpgradeImage) {size:#x} {block_offset:#x}\n\
                 env import -t {load} {size:#x}\n# File Partition: set_config\n",
                setenv("bootcmd", Some(STOCK_BOOTCMD))
            )
        }
        BootEnv::Stock { .. } => {
            let mut s = "# File Partition: set_config\n".to_string();
            for (k, v) in vars(env, slot_len) {
                s += &setenv(&k, v.as_deref());
            }
            s
        }
    }
}

/// The value of the stock image's `setenv bootargs` line (70mai's script sets it in its last
/// section; it ends in `$(mtdparts)`, which U-Boot expands to its `mtdparts` variable).
pub fn stock_bootargs(stock_script: &str) -> Result<&str, String> {
    let mut found = stock_script
        .lines()
        .filter_map(|l| l.trim().strip_prefix("setenv bootargs "));
    let v = found
        .next()
        .ok_or("the stock image's script sets no bootargs")?;
    if found.next().is_some() {
        return Err("the stock image's script sets bootargs twice".into());
    }
    Ok(v.trim())
}

/// The kernel arguments for our slots, from the stock `bootargs` the way `dtt-updater arm`
/// makes them from the camera's (updater `slots::kernel_args` with `--mtdparts` [`MTDPARTS`]
/// and `--extra` [`EXTRA_ARGS`]): `initrd=` and `dtt.slot=` dropped (each slot sets its own),
/// every `loglevel=` but the last dropped (the kernel takes the last), `mtdparts=` (here the
/// stock `$(mtdparts)`) replaced by ours, `panic=5` added.
pub fn dtt_args(stock_bootargs: &str) -> Result<String, String> {
    let extra_keys: Vec<&str> = EXTRA_ARGS
        .split_whitespace()
        .map(|e| e.split('=').next().unwrap_or(e))
        .collect();
    let toks: Vec<&str> = stock_bootargs.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut mtd = 0;
    for (i, t) in toks.iter().copied().enumerate() {
        if t.starts_with("initrd=") || t.starts_with("dtt.slot=") {
            continue;
        }
        if t.starts_with("loglevel=") && toks[i + 1..].iter().any(|u| u.starts_with("loglevel=")) {
            continue;
        }
        if t == "$(mtdparts)" || t == "${mtdparts}" || t.starts_with("mtdparts=") {
            out.push(format!("mtdparts={MTDPARTS}"));
            mtd += 1;
            continue;
        }
        if extra_keys.contains(&t.split('=').next().unwrap_or(t)) {
            continue;
        }
        out.push(t.to_string());
    }
    if mtd != 1 {
        return Err(format!(
            "the stock bootargs have {mtd} mtdparts (expected one `$(mtdparts)`): {stock_bootargs}"
        ));
    }
    out.extend(EXTRA_ARGS.split_whitespace().map(str::to_string));
    let a = out.join(" ");
    check_dtt_args(&a)?;
    Ok(a)
}

/// A slot's command line at its longest: the largest slot length that is not a whole number
/// of KiB, written in hex (`0x8bffff`, 3 bytes longer than `8960k`).
fn longest_bootargs(dtt_args: &str) -> String {
    slot_bootargs(dtt_args, "b", SLOT_BYTES_MAX - 1)
}

/// `dtt_args` may hold only kernel arguments: printable ASCII words with no quote, `;`, `$` or
/// `\`, our [`MTDPARTS`] once, no `initrd=` or `dtt.slot=` (the slot adds them), it ends with
/// [`EXTRA_ARGS`], and with the largest slot's `initrd=` and `dtt.slot=` it stays within what
/// the vendor `bootm` takes ([`uboot::VENDOR_BOOTARGS_MAX`]).
pub fn check_dtt_args(a: &str) -> Result<(), String> {
    if a.is_empty() {
        return Err("dtt_args is empty".into());
    }
    let longest = longest_bootargs(a).len();
    if longest > uboot::VENDOR_BOOTARGS_MAX {
        return Err(format!(
            "the kernel command line would be {longest} bytes; U-Boot's bootm takes at most {} \
             (it appends `{}` in a 516-byte buffer)",
            uboot::VENDOR_BOOTARGS_MAX,
            uboot::VENDOR_APPEND.trim()
        ));
    }
    if let Some(c) = a
        .chars()
        .find(|c| !c.is_ascii_graphic() && *c != ' ' || "'\";$\\`".contains(*c))
    {
        return Err(format!("dtt_args has {c:?}"));
    }
    if a.contains("  ") || a.starts_with(' ') || a.ends_with(' ') {
        return Err("dtt_args has extra spaces".into());
    }
    let words: Vec<&str> = a.split(' ').collect();
    let want = format!("mtdparts={MTDPARTS}");
    if words.iter().filter(|w| w.starts_with("mtdparts=")).count() != 1 || !words.contains(&&*want)
    {
        return Err(format!("dtt_args must have mtdparts={MTDPARTS} once"));
    }
    if words
        .iter()
        .any(|w| w.starts_with("initrd=") || w.starts_with("dtt.slot="))
    {
        return Err("dtt_args must not set initrd= or dtt.slot=".into());
    }
    if !a.ends_with(EXTRA_ARGS) {
        return Err(format!("dtt_args must end with {EXTRA_ARGS}"));
    }
    Ok(())
}

/// Whether a script command belongs to the boot-slot block: a `setenv` of `bootcmd`,
/// `bootargs` or a `dtt_*` variable, or an `env` command.
pub fn is_env_line(cmd: &str) -> bool {
    cmd.starts_with("env ")
        || cmd
            .strip_prefix("setenv ")
            .map(|r| r.split_whitespace().next().unwrap_or(""))
            .is_some_and(|k| k == "bootcmd" || k == "bootargs" || k.starts_with("dtt_"))
}

/// The script's commands, without comments and the end marker.
fn commands(script: &str) -> Vec<&str> {
    script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('%'))
        .collect()
}

/// The slot length the script writes to rootfs (exactly one `nand write.e`).
fn rootfs_len(cmds: &[&str]) -> Result<u64, String> {
    let rootfs: Vec<u64> = cmds
        .iter()
        .filter_map(|c| {
            c.strip_prefix(&format!("nand write.e {} rootfs ", crate::image::LOAD_ADDR))
        })
        .map(|n| crate::image::parse_hex(n).ok_or_else(|| format!("bad rootfs length {n}")))
        .collect::<Result<_, _>>()?;
    match rootfs[..] {
        [n] => Ok(n),
        _ => Err("the script must write rootfs (slot A) exactly once".into()),
    }
}

/// The boot-slot block's commands: one run right before `setenv PackTime`, and nothing of it
/// anywhere else. Also the mode it is in.
fn block<'a>(cmds: &'a [&'a str]) -> Result<(&'a [&'a str], Mode), String> {
    let pt = cmds
        .iter()
        .position(|c| c.starts_with("setenv PackTime "))
        .ok_or("no setenv PackTime")?;
    let n = cmds[..pt]
        .iter()
        .rev()
        .take_while(|c| is_env_line(c) || c.starts_with("fatload "))
        .count();
    let mut first = pt - n;
    // The block's fatload is the one right before `env import`; earlier fatloads belong to
    // the payload sections before it.
    while first < pt && !is_env_line(cmds[first]) {
        first += 1;
    }
    if first == pt {
        return Err(
            "the script does not reset the boot-slot environment (bootcmd, dtt_*): an SD install \
             on an armed camera would not boot (updater/README.md)"
                .into(),
        );
    }
    let b = &cmds[first..pt];
    if cmds[..first]
        .iter()
        .chain(&cmds[pt..])
        .any(|c| is_env_line(c))
    {
        return Err("boot-slot variables are set in more than one place".into());
    }
    let mode = if b.iter().any(|c| c.starts_with("env import ")) {
        Mode::Ab
    } else {
        Mode::Stock
    };
    Ok((b, mode))
}

/// The shape of the boot-slot block without the image bytes (the A/B block's text is checked
/// by [`check`]): its mode.
pub fn check_shape(script: &str) -> Result<Mode, String> {
    let cmds = commands(script);
    rootfs_len(&cmds)?;
    let (b, mode) = block(&cmds)?;
    match mode {
        Mode::Ab => {
            ab_load(b)?;
        }
        Mode::Stock => {
            let want = script_lines(&stock_env(b)?, rootfs_len(&cmds)?, 0);
            if b != commands(&want).as_slice() {
                return Err("boot-slot lines differ from what pack writes".into());
            }
        }
    }
    Ok(mode)
}

/// The A/B block: `setenv bootcmd '<70mai's>`, `fatload … SIZE OFFSET`, `env import -t
/// LOAD_ADDR SIZE`. Returns (size, offset).
fn ab_load(b: &[&str]) -> Result<(usize, usize), String> {
    let load = crate::image::LOAD_ADDR;
    let stock = setenv("bootcmd", Some(STOCK_BOOTCMD));
    let [set, fat, imp] = b else {
        return Err(format!(
            "the A/B block must be 3 commands (setenv bootcmd, fatload, env import), got {}",
            b.len()
        ));
    };
    if *set != stock.trim_end() {
        return Err(format!(
            "the A/B block must first set 70mai's bootcmd, got: {set}"
        ));
    }
    let f: Vec<&str> = fat.split_whitespace().collect();
    let ["fatload", "mmc", "0", a, "$(SdUpgradeImage)", size, off] = f[..] else {
        return Err(format!("unexpected line in the A/B block: {fat}"));
    };
    let hex = |s: &str| crate::image::parse_hex(s).map(|n| n as usize);
    let (Some(size), Some(off)) = (hex(size), hex(off)) else {
        return Err(format!("bad fatload numbers: {fat}"));
    };
    if a != load || *imp != format!("env import -t {load} {size:#x}") {
        return Err(format!(
            "the A/B block must import exactly what it loads (`env import -t {load} {size:#x}`, no -d), got: {imp}"
        ));
    }
    Ok((size, off))
}

/// The boot-slot block of an image: in the right place, exactly what [`script_lines`] and
/// [`env_block`] write for the slot length the script writes to rootfs, within U-Boot's limits
/// ([`limits`]). Returns what it leaves in the environment.
pub fn check(script: &str, img: &[u8]) -> Result<(BootEnv, u64), String> {
    let cmds = commands(script);
    let slot_len = rootfs_len(&cmds)?;
    let (b, mode) = block(&cmds)?;
    let env = match mode {
        Mode::Stock => stock_env(b)?,
        Mode::Ab => {
            let (size, off) = ab_load(b)?;
            let data = img
                .get(off..off + size)
                .ok_or("the boot-slot block runs past the end of the image")?;
            let mut section = None;
            let mut in_section = None;
            for l in script.lines() {
                if let Some(n) = l.strip_prefix("# File Partition: ") {
                    section = Some(n.trim());
                } else if l.trim() == b[1] {
                    in_section = section;
                }
            }
            if in_section != Some(ENV_SECTION) {
                return Err(format!(
                    "the A/B block must be loaded from section {ENV_SECTION}"
                ));
            }
            let mut got = Env::new();
            uboot::import_text(&mut got, data)?;
            let a = got
                .get("dtt_args")
                .cloned()
                .ok_or("the A/B block sets no dtt_args")?;
            check_dtt_args(&a)?;
            let env = BootEnv::Ab { dtt_args: a };
            if env_block(&env, slot_len).as_deref() != Some(data) {
                return Err("the A/B block differs from what pack writes".into());
            }
            env
        }
    };
    let want = script_lines(&env, slot_len, ab_offset(b));
    if b != commands(&want).as_slice() {
        let diff = b
            .iter()
            .zip(
                commands(&want)
                    .iter()
                    .chain(std::iter::repeat(&"<nothing>")),
            )
            .find(|(x, y)| x != y)
            .map(|(x, y)| format!("`{x}`, expected `{y}`"))
            .unwrap_or_else(|| "a different number of lines".into());
        return Err(format!(
            "boot-slot lines differ from what pack writes: {diff}"
        ));
    }
    let problems = limits(script, &env, slot_len).1;
    if !problems.is_empty() {
        return Err(format!("U-Boot length limits: {}", problems.join("; ")));
    }
    Ok((env, slot_len))
}

/// The stock block's environment: whether it sets `bootargs`, and to what.
fn stock_env(b: &[&str]) -> Result<BootEnv, String> {
    let mut found = b.iter().filter_map(|c| c.strip_prefix("setenv bootargs "));
    let bootargs = found.next().map(str::to_string);
    if found.next().is_some() {
        return Err("the boot-slot block sets bootargs twice".into());
    }
    if let Some(a) = &bootargs {
        check_bootargs(a)?;
    }
    Ok(BootEnv::Stock { bootargs })
}

fn ab_offset(b: &[&str]) -> usize {
    ab_load(b).map_or(0, |(_, o)| o)
}

/// Lengths U-Boot will see, measured on the environment the image leaves (its variables over
/// `SdUpgradeImage=FW_DR2800.bin`), with every trial state (`dtt_try` empty, `a3`..`b1`):
/// (the longest script line, the longest boot command or expanded token, the longest kernel
/// command line), and every problem: a script line or token over [`uboot::TOKEN_MAX`], a
/// command line over [`uboot::VENDOR_BOOTARGS_MAX`].
pub fn limits(script: &str, env: &BootEnv, slot_len: u64) -> ((usize, usize, usize), Vec<String>) {
    let mut problems = Vec::new();
    let mut e = Env::new();
    e.insert("SdUpgradeImage".into(), "FW_DR2800.bin".into());
    let mut line_max = 0;
    for l in commands(script) {
        let (x, cut) = uboot::process_macros(l, &|k| e.get(k).cloned());
        line_max = line_max.max(l.len()).max(x.len());
        if l.len() > uboot::TOKEN_MAX || x.len() > uboot::TOKEN_MAX || cut {
            problems.push(format!(
                "script line of {} bytes ({} expanded): {l}",
                l.len(),
                x.len()
            ));
        }
    }
    for (k, v) in vars(env, slot_len) {
        match v {
            Some(v) => e.insert(k, v),
            None => e.remove(&k),
        };
    }
    let mut token_max = 0;
    let mut tries = vec![None];
    for (x, _, _) in SLOTS {
        for n in 1..=TRIES {
            tries.push(Some(format!("{x}{n}")));
        }
    }
    for t in tries {
        let mut e = e.clone();
        if let Some(t) = &t {
            e.insert("dtt_try".into(), t.clone());
        }
        let Some(bootcmd) = e.get("bootcmd").cloned() else {
            continue;
        };
        for p in uboot::length_problems(&bootcmd, &e) {
            if !problems.contains(&p) {
                problems.push(p);
            }
        }
        token_max = token_max.max(longest_token(&bootcmd, &e, 0));
    }
    let mut args_max = 0;
    if let BootEnv::Ab { dtt_args } = env {
        for a in [
            slot_bootargs(dtt_args, "a", slot_len),
            longest_bootargs(dtt_args),
        ] {
            args_max = args_max.max(a.len());
            if a.len() > uboot::VENDOR_BOOTARGS_MAX {
                problems.push(format!(
                    "kernel command line of {} bytes (bootm takes {})",
                    a.len(),
                    uboot::VENDOR_BOOTARGS_MAX
                ));
            }
        }
    }
    ((line_max, token_max, args_max), problems)
}

fn longest_token(cmd: &str, e: &Env, depth: u32) -> usize {
    if depth > 16 {
        return 0;
    }
    let mut m = cmd.len();
    for t in uboot::tokens(cmd) {
        let (x, _) = uboot::process_macros(&t, &|k| e.get(k).cloned());
        m = m.max(x.len());
        let argv = uboot::parse_line(&x);
        if argv.first() == Some(&"run") {
            for n in &argv[1..] {
                if let Some(b) = e.get(*n) {
                    m = m.max(longest_token(b, e, depth + 1));
                }
            }
        }
    }
    m
}
