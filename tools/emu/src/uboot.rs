//! The camera's U-Boot, as far as DTT OS depends on it: the environment in
//! ENV0, the SD-card update, and `bootcmd` with the stock simple command
//! parser (no hush): `;` lists where a failing command does not stop the list,
//! `${var}` and `$(var)` expanded when each command runs, single quotes.
//!
//! The parser is U-Boot 2015.01's own, with its limits ([`fwpack::uboot`]): a command
//! string (a script line, or the value `run` executes) of 512 bytes or more is refused
//! ("Command too long"), and each `;`-token is cut to 511 bytes once expanded. A cut is a
//! silent truncation on the camera (a kernel command line missing its end); here it is
//! recorded in [`UBoot::limits`] and [`UBoot::boot`] and [`UBoot::sd_update`] fail on it.
//! `bootm` fails when `bootargs` are longer than the 496 bytes 70mai's `bootm` copies into
//! its 516-byte buffer, and passes the kernel `bootargs` with what it appends
//! (` Acc=0 gsnr=0 upd=0`). `env export -t -s` and `env import -t` are modelled (the A/B
//! boot script and the SD script use them); `env import -d` and other forms are refused.
//!
//! The SD-update rules are the ones U-Boot's strings and the stock images show
//! (PHASE0.md §8, E1): `FW_DR2800.bin` (env `SdUpgradeImage`), the MD5 trailer
//! unless `SKIPMD5.txt`, `PackTime` set to the image's. The PackTime rule is
//! from U-Boot's code (the 18 Dec 2026 UBOOT0 dump and stock 2.2.31ww, both
//! disassembled 20 Dec 2026): `strcmp(getenv("PackTime"), image PackTime)`, and
//! only *equal* stops the update ("current image is updated, return!"), unless
//! `FORCEUPD.txt` is there and env `forceupd` is not 1 ("already forceupded!").
//! An image with any other PackTime, older included, is installed. Where
//! U-Boot sets `forceupd=1` is not known; this model sets it on a forced run.
//!
//! U-Boot's own `setenv PackTime %s` is modelled after the script, in RAM only:
//! nothing saves it. That is the case the owner's camera showed (modded
//! 1.0.19ww, 19 Dec 2026): an image whose script did not set PackTime itself
//! was installed again on every power-on. So only a script that ends with
//! `setenv PackTime …` and `saveenv` (tools/fwpack) stops the next update.

use std::collections::HashMap;

use dtt_updater::env::{EnvVars, UbootEnvFile};

use fwpack::uboot as limits;

use crate::mtdparts::{self, Part};
use crate::nand::{self, Nand};
use crate::uimage;

/// ENV0 (`fw_env.config`: `/dev/mtd5 0x0 0x20000 0x40000`, one copy).
pub const ENV_OFFSET: u64 = 0x380000;
pub const ENV_SIZE: usize = 0x20000;
pub const ENV_SECTOR: u64 = 0x40000;

#[derive(Default)]
struct Ram {
    pages: HashMap<u64, Vec<u8>>,
}

impl Ram {
    const P: u64 = 4096;
    fn write(&mut self, addr: u64, data: &[u8]) {
        let mut done = 0;
        while done < data.len() {
            let a = addr + done as u64;
            let col = (a % Self::P) as usize;
            let n = (Self::P as usize - col).min(data.len() - done);
            let page = self
                .pages
                .entry(a / Self::P)
                .or_insert_with(|| vec![0; Self::P as usize]);
            page[col..col + n].copy_from_slice(&data[done..done + n]);
            done += n;
        }
    }
    /// RAM never written reads as zero (QEMU's RAM; the camera's is undefined).
    fn read(&self, addr: u64, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let a = addr + out.len() as u64;
            let col = (a % Self::P) as usize;
            let n = (Self::P as usize - col).min(len - out.len());
            match self.pages.get(&(a / Self::P)) {
                Some(p) => out.extend_from_slice(&p[col..col + n]),
                None => out.resize(out.len() + n, 0),
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct Booted {
    /// The uImage `bootm` accepted (header and data).
    pub kernel: Vec<u8>,
    pub header: uimage::Header,
    /// Where the kernel came from (`nand read.e` source of the kernel address).
    pub kernel_source: String,
    pub initrd_source: String,
    /// `bootargs` as the kernel gets them.
    pub bootargs: String,
    /// RAM at `initrd=ADDR,LEN` from `bootargs`, as the kernel sees it.
    pub initrd: Vec<u8>,
}

/// What a card holds for the update check.
pub struct SdCard<'a> {
    pub files: Vec<(&'a str, &'a [u8])>,
}

impl SdCard<'_> {
    /// FAT names are case-insensitive, and so is U-Boot's `fatload`.
    fn get(&self, name: &str) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, d)| *d)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Update {
    NoImage,
    /// "current image is updated, return!": the env's PackTime equals the image's.
    SamePackTime,
    /// "already forceupded!"
    AlreadyForced,
    Done,
}

pub struct UBoot<'a> {
    nand: &'a Nand,
    pub env: EnvVars,
    /// False when the ENV0 CRC failed: U-Boot then runs its default environment.
    pub env_ok: bool,
    ram: Ram,
    loads: HashMap<u64, String>,
    pub log: Vec<String>,
    /// Every flash write: `erase KERNEL`, `write KERNEL 0x215217`, `saveenv`.
    pub writes: Vec<String>,
    /// Every U-Boot length limit hit: a command string refused, a token cut.
    pub limits: Vec<String>,
}

fn hexnum(s: &str) -> Result<u64, String> {
    let h = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u64::from_str_radix(h, 16).map_err(|_| format!("not a number: {s:?}"))
}

/// Default environment when the CRC fails (PHASE0: U-Boot's built-in one has
/// no bootcmd, updater/README.md "Lost environment").
fn default_env() -> EnvVars {
    let mut e = EnvVars::new();
    e.insert("bootdelay".into(), "0".into());
    e.insert("baudrate".into(), "115200".into());
    e
}

impl<'a> UBoot<'a> {
    pub fn power_on(nand: &'a Nand) -> Result<UBoot<'a>, String> {
        let raw = nand.read(ENV_OFFSET, ENV_SIZE).map_err(|e| e.to_string())?;
        let (env, env_ok) = match UbootEnvFile::decode(&raw) {
            Ok(v) => (v, true),
            Err(_) => (default_env(), false),
        };
        Ok(UBoot {
            nand,
            env,
            env_ok,
            ram: Ram::default(),
            loads: HashMap::new(),
            log: Vec::new(),
            writes: Vec::new(),
            limits: Vec::new(),
        })
    }

    /// U-Boot's partition table: its own `mtdparts` variable.
    pub fn parts(&self) -> Result<Vec<Part>, String> {
        let m = self.env.get("mtdparts").ok_or("no mtdparts variable")?;
        Ok(mtdparts::parse(m, nand::SIZE)?.1)
    }

    /// A partition name or an absolute offset, as `nand` commands take it.
    fn region(&self, target: &str) -> Result<(u64, u64), String> {
        if let Some(p) = self.parts()?.into_iter().find(|p| p.name == target) {
            return Ok((p.offset, p.offset + p.size));
        }
        let off = hexnum(target).map_err(|_| format!("no partition {target}"))?;
        Ok((off, nand::SIZE))
    }

    pub fn saveenv(&mut self) -> Result<(), String> {
        let img = UbootEnvFile::encode(&self.env, ENV_SIZE).map_err(|e| e.to_string())?;
        self.nand
            .erase_range(ENV_OFFSET, ENV_SECTOR)
            .map_err(|e| e.to_string())?;
        self.nand
            .program(ENV_OFFSET, &img)
            .map_err(|e| e.to_string())?;
        self.writes.push("saveenv".into());
        Ok(())
    }

    /// The SD-card update check and script.
    pub fn sd_update(&mut self, sd: &SdCard) -> Result<Update, String> {
        let name = self
            .env
            .get("SdUpgradeImage")
            .cloned()
            .unwrap_or_else(|| "FW_DR2800.bin".into());
        let Some(img) = sd.get(&name) else {
            return Ok(Update::NoImage);
        };
        if sd.get("SKIPMD5.txt").is_none() {
            fwpack::image::check_trailer(img).map_err(|e| format!("MD5 check: {e}"))?;
        }
        let p = fwpack::image::parse(img)?;
        let forced = sd.get("FORCEUPD.txt").is_some();
        // U-Boot: if (env && !strcmp(env, image)) { ... return; } (no ordering).
        if self.env.get("PackTime") == Some(&p.packtime) {
            self.log.push("current image is updated, return!".into());
            if self.env.get("forceupd").map(String::as_str) == Some("1") {
                self.log.push("already forceupded!".into());
                return Ok(Update::AlreadyForced);
            }
            if !forced {
                return Ok(Update::SamePackTime);
            }
        }
        if forced {
            self.env.insert("forceupd".into(), "1".into());
        }
        self.env.insert("SdUpgradeImage".into(), name.clone());
        for line in p.script.lines() {
            let line = line.trim();
            if line.starts_with('%') {
                break;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            self.run_list(line, 0, Some((name.as_str(), img)), true)?;
        }
        self.check_limits()?;
        // U-Boot's own `setenv PackTime %s`, after the script and not saved.
        self.env.insert("PackTime".into(), p.packtime.clone());
        Ok(Update::Done)
    }

    /// `bootcmd`, the way the board runs it after power-on.
    pub fn boot(&mut self) -> Result<Option<Booted>, String> {
        let Some(cmd) = self.env.get("bootcmd").cloned() else {
            self.log.push("no bootcmd: no autoboot".into());
            return Ok(None);
        };
        let b = self.run_list(&cmd, 0, None, false)?;
        self.check_limits()?;
        Ok(b)
    }

    fn check_limits(&self) -> Result<(), String> {
        if self.limits.is_empty() {
            Ok(())
        } else {
            Err(format!("U-Boot length limits: {}", self.limits.join("; ")))
        }
    }

    /// Runs a `;` list. `strict`: the first failure is an error (update script).
    fn run_list(
        &mut self,
        line: &str,
        depth: u32,
        sd: Option<(&str, &[u8])>,
        strict: bool,
    ) -> Result<Option<Booted>, String> {
        if depth > 16 {
            return Err("run: recursion".into());
        }
        if line.len() >= limits::CBSIZE {
            let e = format!("Command too long ({} bytes): {line}", line.len());
            self.limits.push(e.clone());
            return Err(e);
        }
        for seg in limits::tokens(line) {
            let (cmd, cut) = limits::process_macros(&seg, &|k| self.env.get(k).cloned());
            if cut {
                self.limits
                    .push(format!("token cut to {} bytes: {seg}", limits::CBSIZE - 1));
            }
            let argv = limits::parse_line(&cmd);
            if argv.is_empty() {
                continue;
            }
            self.log.push(cmd.clone());
            match self.exec(&argv, depth, sd, strict) {
                Ok(Some(b)) => return Ok(Some(b)),
                Ok(None) => {}
                Err(e) if strict => return Err(format!("{cmd}: {e}")),
                Err(e) => self.log.push(format!("  failed: {e}")),
            }
        }
        Ok(None)
    }

    fn exec(
        &mut self,
        argv: &[&str],
        depth: u32,
        sd: Option<(&str, &[u8])>,
        strict: bool,
    ) -> Result<Option<Booted>, String> {
        let arg = |i: usize| {
            argv.get(i)
                .copied()
                .ok_or_else(|| format!("{}: missing argument", argv[0]))
        };
        match argv[0] {
            "echo" | "bootlogo" => Ok(None),
            "setenv" => {
                let k = arg(1)?.to_string();
                if argv.len() == 2 {
                    self.env.remove(&k);
                } else {
                    self.env.insert(k, argv[2..].join(" "));
                }
                Ok(None)
            }
            "saveenv" => self.saveenv().map(|_| None),
            "env" => self.env_cmd(argv),
            "run" => {
                for var in &argv[1..] {
                    let body = self
                        .env
                        .get(*var)
                        .cloned()
                        .ok_or_else(|| format!("\"{var}\" not defined"))?;
                    if let Some(b) = self.run_list(&body, depth + 1, sd, strict)? {
                        return Ok(Some(b));
                    }
                }
                Ok(None)
            }
            "fatload" => {
                // fatload mmc 0 ADDR FILE [SIZE [OFFSET]]
                let (name, img) = sd.ok_or("no SD card")?;
                if arg(1)? != "mmc" || arg(4)? != name {
                    return Err(format!("no such file {}", arg(4)?));
                }
                let addr = hexnum(arg(3)?)?;
                let size = argv
                    .get(5)
                    .map(|s| hexnum(s))
                    .transpose()?
                    .unwrap_or(img.len() as u64) as usize;
                let off = argv.get(6).map(|s| hexnum(s)).transpose()?.unwrap_or(0) as usize;
                let data = img
                    .get(off..off + size)
                    .ok_or("read past the end of the file")?;
                self.ram.write(addr, data);
                self.env.insert("filesize".into(), format!("{size:x}"));
                Ok(None)
            }
            "nand" => self.nand_cmd(argv),
            "bootm" => {
                let addr = hexnum(arg(1)?)?;
                let head = self.ram.read(addr, uimage::HEADER);
                let size = u32::from_be_bytes([head[12], head[13], head[14], head[15]]) as usize;
                let img = self.ram.read(addr, uimage::HEADER + size.min(0x1000000));
                let header = uimage::check(&img).map_err(|e| format!("bootm: {e}"))?;
                let mut bootargs = self.env.get("bootargs").cloned().unwrap_or_default();
                // 70mai's SetAccBootArgs/SetGsnrBootArgs: strcpy into 516 bytes, strcat.
                if bootargs.len() > limits::VENDOR_BOOTARGS_MAX {
                    let e = format!(
                        "bootm: bootargs of {} bytes overrun 70mai's 516-byte buffer (at most {})",
                        bootargs.len(),
                        limits::VENDOR_BOOTARGS_MAX
                    );
                    self.limits.push(e.clone());
                    return Err(e);
                }
                bootargs += limits::VENDOR_APPEND;
                let mut initrd = Vec::new();
                let mut initrd_source = String::new();
                if let Some(v) = bootargs
                    .split_whitespace()
                    .find_map(|t| t.strip_prefix("initrd="))
                {
                    // The kernel's early_initrd: memparse(start) ',' memparse(size).
                    let bad = || format!("bootargs initrd={v}: not ADDR,SIZE");
                    let (a, rest) = limits::memparse(v).ok_or_else(bad)?;
                    let l = rest.strip_prefix(',').ok_or_else(bad)?;
                    let (l, tail) = limits::memparse(l).ok_or_else(bad)?;
                    if !tail.is_empty() {
                        return Err(bad());
                    }
                    initrd = self.ram.read(a, l as usize);
                    initrd_source = self.loads.get(&a).cloned().unwrap_or_default();
                }
                Ok(Some(Booted {
                    kernel: img,
                    header,
                    kernel_source: self.loads.get(&addr).cloned().unwrap_or_default(),
                    initrd_source,
                    bootargs,
                    initrd,
                }))
            }
            other => Err(format!("Unknown command '{other}'")),
        }
    }

    /// `env export -t -s SIZE ADDR VAR…` and `env import -t ADDR SIZE`, the forms our
    /// scripts use; any other is refused.
    fn env_cmd(&mut self, argv: &[&str]) -> Result<Option<Booted>, String> {
        match argv {
            ["env", "export", "-t", "-s", size, addr, vars @ ..] if !vars.is_empty() => {
                let (size, addr) = (hexnum(size)? as usize, hexnum(addr)?);
                let data = limits::export_text(&self.env, vars, size)?;
                self.ram.write(addr, &data);
                self.env
                    .insert("filesize".into(), format!("{:x}", data.len()));
                Ok(None)
            }
            ["env", "import", "-t", addr, size] => {
                let data = self.ram.read(hexnum(addr)?, hexnum(size)? as usize);
                limits::import_text(&mut self.env, &data)?;
                Ok(None)
            }
            _ => Err(format!("{}: not modelled (refused)", argv.join(" "))),
        }
    }

    fn nand_cmd(&mut self, argv: &[&str]) -> Result<Option<Booted>, String> {
        let a = |i: usize| argv.get(i).copied().ok_or("nand: missing argument");
        match a(1)? {
            "erase.part" => {
                let name = a(2)?;
                let p = self
                    .parts()?
                    .into_iter()
                    .find(|p| p.name == name)
                    .ok_or_else(|| format!("no partition {name}"))?;
                let skipped = self
                    .nand
                    .erase_range(p.offset, p.size)
                    .map_err(|e| e.to_string())?;
                for eb in skipped {
                    self.log
                        .push(format!("Skipping bad block at {:#x}", eb * nand::BLOCK));
                }
                self.writes.push(format!("erase {name}"));
                Ok(None)
            }
            "write.e" => {
                let (addr, target, size) = (hexnum(a(2)?)?, a(3)?, hexnum(a(4)?)? as usize);
                let (start, end) = self.region(target)?;
                let data = self.ram.read(addr, size);
                self.nand
                    .write_skip_bad(start, end, &data)
                    .map_err(|e| e.to_string())?;
                self.writes.push(format!("write {target} {size:#x}"));
                Ok(None)
            }
            "read.e" => {
                let (addr, target, size) = (hexnum(a(2)?)?, a(3)?, hexnum(a(4)?)? as usize);
                let (start, end) = self.region(target)?;
                let data = self
                    .nand
                    .read_skip_bad(start, end, size)
                    .map_err(|e| e.to_string())?;
                self.ram.write(addr, &data);
                self.loads.insert(addr, target.to_string());
                Ok(None)
            }
            other => Err(format!("nand {other}: not modelled (refused)")),
        }
    }
}
