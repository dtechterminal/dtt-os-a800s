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
//!   trial. The camera is armed: slot packages install from the app.
//! - [`Mode::Stock`] (recovery): 70mai's own `bootcmd` (the one the camera booted with before
//!   it was ever armed), slot A confirmed, no trial. The camera is not armed. For when the A/B
//!   boot script does not come up on a camera.
//!
//! Both leave `dtt_counter`, `dtt_floor`, `dtt_len_b` and `dtt_stock_bootcmd` as they are, and
//! never `bootargs` or `mtdparts`. Every line is checked by [`check`] against what
//! [`script_lines`] writes, byte for byte. The names, values and formats must stay those of
//! `updater/src/slots.rs`; `tools/emu/tests/emu.rs` checks the two against each other through
//! the U-Boot model.

/// The A/B `bootcmd` (updater `slots::BOOTCMD`).
pub const BOOTCMD: &str = "bootlogo 0 0 0 0; run dtt_t_${dtt_try}; run dtt_boot_${dtt_slot}; run dtt_boot_a; run dtt_boot_b";

/// 70mai's `bootcmd`, as stock 2.2.31ww's update script saves it (and as `fw_printenv` showed on
/// the owner's camera): kernel from KERNEL, 0x780000 of rootfs, RECOVERY if `bootm` fails.
pub const STOCK_BOOTCMD: &str = "bootlogo 0 0 0 0; nand read.e 0x22000000 KERNEL 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000;nand read.e 0x22000000 RECOVERY 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000";

/// The kernel's partition table on an armed camera: the stock one with `customer` split into
/// `customer` and `ROOTFS_B` (updater/README.md "Arming a camera", `layout.toml` slot B).
/// U-Boot's own `mtdparts` variable is never changed.
pub const MTDPARTS: &str = "nand0:768k@1280k(IPL0),384k(IPL_CUST0),384k(IPL_CUST1),384k(UBOOT0),384k(UBOOT1),256k(ENV0),4m(KERNEL),4m(RECOVERY),9m(rootfs),0xA0000(KEY_CUST),0x480000(MISC),0x3500000(customer),0x900000(ROOTFS_B),-(UBI)";

/// What `dtt-updater arm` adds to the kernel arguments by default (`--extra`).
pub const EXTRA_ARGS: &str = "panic=5";

/// `os/board/a800s/rootfs_overlay/etc/dtt/layout.toml` `[boot]` and the two slots.
const INITRD_ADDR: u32 = 0x2100_0000;
const KERNEL_ADDR: u32 = 0x2200_0000;
const KERNEL_READ: u32 = 0x24_0000;
const TRIES: u32 = 3;
/// (slot, U-Boot source of its image, its kernel partition).
const SLOTS: [(&str, &str, &str); 2] = [("a", "rootfs", "KERNEL"), ("b", "0x4EE0000", "RECOVERY")];

/// The longest line U-Boot is known to take from an update script: stock 2.2.31ww's own
/// `setenv bootargs …$(mtdparts)` (321 bytes). Every line of ours stays within it.
pub const LINE_MAX: usize = 321;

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
    Ab {
        dtt_args: String,
    },
    Stock,
}

impl BootEnv {
    pub fn mode(&self) -> Mode {
        match self {
            BootEnv::Ab { .. } => Mode::Ab,
            BootEnv::Stock => Mode::Stock,
        }
    }
}

/// The variables in the order the script sets them; `None` deletes one (`setenv NAME`).
pub fn vars(env: &BootEnv, slot_len: u64) -> Vec<(String, Option<String>)> {
    let mut v: Vec<(String, Option<String>)> = Vec::new();
    let bootcmd = match env {
        BootEnv::Ab { dtt_args } => {
            for (x, src, kernel) in SLOTS {
                v.push((
                    format!("dtt_boot_{x}"),
                    Some(format!(
                        "setenv bootargs ${{dtt_args}} initrd={INITRD_ADDR:#x},${{dtt_len_{x}}} dtt.slot={x}; \
                         nand read.e {INITRD_ADDR:#x} {src} ${{dtt_len_{x}}}; \
                         nand read.e {KERNEL_ADDR:#x} {kernel} {KERNEL_READ:#x}; bootm {KERNEL_ADDR:#x}"
                    )),
                ));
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
            BOOTCMD
        }
        BootEnv::Stock => STOCK_BOOTCMD,
    };
    v.push(("dtt_len_a".into(), Some(format!("{slot_len:#x}"))));
    v.push(("dtt_slot".into(), Some("a".into())));
    v.push(("dtt_try".into(), None));
    v.push(("bootcmd".into(), Some(bootcmd.into())));
    v
}

/// The script lines for [`vars`], each ending in `\n`.
///
/// - A value with `;` or `$` is single-quoted the way 70mai's script sets its `bootcmd`: an
///   opening quote only. The simple parser then neither splits it at `;` nor expands `${…}`,
///   and drops the quote; `setenv` joins the words with single spaces, so the stored value is
///   exactly the one here.
/// - `dtt_args` is set in two lines, the second appending with `$(dtt_args)` (expanded when the
///   line runs, as stock's `$(mtdparts)`), so no line is longer than [`LINE_MAX`].
pub fn script_lines(env: &BootEnv, slot_len: u64) -> String {
    let mut s = String::new();
    for (k, v) in vars(env, slot_len) {
        match v {
            None => s += &format!("setenv {k}\n"),
            Some(v) if k == "dtt_args" => {
                let (head, tail) = split_args(&v);
                if head.is_empty() {
                    s += &format!("setenv {k} {tail}\n");
                } else {
                    s += &format!("setenv {k} {head}\nsetenv {k} $({k}) {tail}\n");
                }
            }
            Some(v) if v.contains([';', '$']) => s += &format!("setenv {k} '{v}\n"),
            Some(v) => s += &format!("setenv {k} {v}\n"),
        }
    }
    s
}

/// `dtt_args` split before its `mtdparts=`.
fn split_args(a: &str) -> (&str, &str) {
    match a.find(" mtdparts=") {
        Some(i) => (&a[..i], &a[i + 1..]),
        None => ("", a),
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
/// `mtdparts=` (here the stock `$(mtdparts)`) replaced by ours, `panic=5` added.
pub fn dtt_args(stock_bootargs: &str) -> Result<String, String> {
    let extra_keys: Vec<&str> = EXTRA_ARGS
        .split_whitespace()
        .map(|e| e.split('=').next().unwrap_or(e))
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut mtd = 0;
    for t in stock_bootargs.split_whitespace() {
        if t.starts_with("initrd=") || t.starts_with("dtt.slot=") {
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

/// `dtt_args` may hold only kernel arguments: printable ASCII words with no quote, `;`, `$` or
/// `\`, our [`MTDPARTS`] once, no `initrd=` or `dtt.slot=` (the slot adds them), and it ends
/// with [`EXTRA_ARGS`].
pub fn check_dtt_args(a: &str) -> Result<(), String> {
    if a.is_empty() || a.len() > 768 {
        return Err(format!("dtt_args is {} bytes", a.len()));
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

/// Whether a script command sets one of the boot-slot variables.
pub fn is_env_line(cmd: &str) -> bool {
    cmd.strip_prefix("setenv ")
        .map(|r| r.split_whitespace().next().unwrap_or(""))
        .is_some_and(|k| k == "bootcmd" || k.starts_with("dtt_"))
}

/// The boot-slot lines of a script: they must be one run of lines, right before `setenv
/// PackTime`, and exactly what [`script_lines`] writes for the slot length the script writes to
/// rootfs. Returns what they leave in the environment.
pub fn check(script: &str) -> Result<(BootEnv, u64), String> {
    let cmds: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('%'))
        .collect();
    let first = cmds.iter().position(|c| is_env_line(c)).ok_or(
        "the script does not reset the boot-slot environment (bootcmd, dtt_*): an SD install on \
         an armed camera would not boot (updater/README.md)",
    )?;
    let n = cmds[first..].iter().take_while(|c| is_env_line(c)).count();
    let block = &cmds[first..first + n];
    if cmds[first + n..].iter().any(|c| is_env_line(c)) {
        return Err("boot-slot variables are set in more than one place".into());
    }
    if !cmds
        .get(first + n)
        .is_some_and(|c| c.starts_with("setenv PackTime "))
    {
        return Err("the boot-slot variables must come right before setenv PackTime".into());
    }
    let rootfs: Vec<u64> = cmds
        .iter()
        .filter_map(|c| {
            c.strip_prefix(&format!("nand write.e {} rootfs ", crate::image::LOAD_ADDR))
        })
        .map(|n| crate::image::parse_hex(n).ok_or_else(|| format!("bad rootfs length {n}")))
        .collect::<Result<_, _>>()?;
    let [slot_len] = rootfs[..] else {
        return Err("the script must write rootfs (slot A) exactly once".into());
    };
    let value = |k: &str| {
        block
            .iter()
            .find_map(|c| c.strip_prefix(&format!("setenv {k} ")))
    };
    let env = match value("bootcmd").map(|v| v.trim_start_matches('\'')) {
        Some(BOOTCMD) => {
            let mut parts = block
                .iter()
                .filter_map(|c| c.strip_prefix("setenv dtt_args "));
            let a = match (parts.next(), parts.next(), parts.next()) {
                (Some(a), None, None) => a.to_string(),
                (Some(a), Some(b), None) => match b.strip_prefix("$(dtt_args) ") {
                    Some(b) => format!("{a} {b}"),
                    None => return Err(format!("unexpected dtt_args line: {b}")),
                },
                _ => return Err("dtt_args must be set in one or two lines".into()),
            };
            check_dtt_args(&a)?;
            BootEnv::Ab { dtt_args: a }
        }
        Some(STOCK_BOOTCMD) => BootEnv::Stock,
        Some(other) => return Err(format!("refused bootcmd: {other}")),
        None => return Err("the boot-slot lines do not set bootcmd".into()),
    };
    let want = script_lines(&env, slot_len);
    let want: Vec<&str> = want.lines().collect();
    if block != want.as_slice() {
        let diff = block
            .iter()
            .zip(want.iter().chain(std::iter::repeat(&"<nothing>")))
            .find(|(a, b)| a != b)
            .map(|(a, b)| format!("`{a}`, expected `{b}`"))
            .unwrap_or_else(|| format!("{} lines, expected {}", block.len(), want.len()));
        return Err(format!(
            "boot-slot lines differ from what pack writes: {diff}"
        ));
    }
    Ok((env, slot_len))
}
