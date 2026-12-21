//! U-Boot environment access (D4: the only bootloader state we ever change).
//!
//! [`BootEnv::apply`] makes every change of one transaction in a single
//! environment write. The A800S has one environment copy (`fw_env.config`
//! `/dev/mtd5 0x0 0x20000 0x40000`, no redundant copy, PHASE0.md E3), so a power
//! cut during that write leaves a bad CRC and U-Boot falls back to its built-in
//! default environment, which has no `bootcmd` (found in the 2.2.31ww U-Boot:
//! `bootdelay=0 baudrate=115200 mtdids=… mtdparts=…(NPT),-(UBI) partition=nand0,0`).
//! The SD-card recovery in U-Boot still runs then (it is board code, not
//! `bootcmd`), so this is recoverable, but every write is kept to the minimum:
//! one to arm a trial, one per trial boot (by U-Boot), one to confirm.
//!
//! Backends: [`UbootEnvFile`] (a raw environment image: CRC32 + `k=v\0…\0\0`;
//! tests and host tools) and [`FwEnvTool`] (`fw_printenv`/`fw_setenv -s` on the
//! camera, from Buildroot's uboot-tools).

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{Code, Result, UpdateError, err};
use crate::guard;
use crate::protect::NandProtect;

pub type EnvVars = BTreeMap<String, String>;

/// One change: set (`Some`) or delete (`None`).
pub type EnvChange = (String, Option<String>);

pub trait BootEnv {
    fn load(&mut self) -> Result<EnvVars>;
    /// Applies all changes in one write. Implementations must refuse any variable
    /// [`guard::env_var_allowed`] rejects, before writing anything.
    fn apply(&mut self, changes: &[EnvChange]) -> Result<()>;
}

/// The guard every backend runs first.
pub fn check_changes(changes: &[EnvChange]) -> Result<()> {
    for (k, v) in changes {
        if !guard::env_var_allowed(k) {
            return err(
                Code::Refused,
                format!("refusing to change U-Boot variable {k:?}"),
            );
        }
        if let Some(v) = v {
            if v.contains('\0') || v.contains('\n') || v.len() > 2048 {
                return err(Code::Refused, format!("bad value for {k}"));
            }
            // Anything U-Boot will run must only read and boot.
            if k == "bootcmd" || k.starts_with("dtt_boot_") || k.starts_with("dtt_t_") {
                guard::check_uboot_script(v)?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------

/// A raw U-Boot environment image in a file: little-endian CRC32 of the data
/// area, then `name=value\0` entries, then `\0`, zero-filled to `size`.
pub struct UbootEnvFile {
    pub path: PathBuf,
    pub size: usize,
    /// Number of successful writes (tests count environment writes).
    pub writes: u32,
}

impl UbootEnvFile {
    pub fn new(path: &Path, size: usize) -> UbootEnvFile {
        UbootEnvFile {
            path: path.to_path_buf(),
            size,
            writes: 0,
        }
    }

    pub fn encode(vars: &EnvVars, size: usize) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        for (k, v) in vars {
            data.extend_from_slice(k.as_bytes());
            data.push(b'=');
            data.extend_from_slice(v.as_bytes());
            data.push(0);
        }
        data.push(0);
        if data.len() > size - 4 {
            return err(Code::NoSpace, "environment full");
        }
        data.resize(size - 4, 0);
        let mut out = crc32(&data).to_le_bytes().to_vec();
        out.extend_from_slice(&data);
        Ok(out)
    }

    pub fn decode(raw: &[u8]) -> Result<EnvVars> {
        if raw.len() < 5 {
            return err(Code::Io, "environment too short");
        }
        let crc = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        if crc32(&raw[4..]) != crc {
            return err(
                Code::Io,
                "environment CRC mismatch (U-Boot would use its default environment)",
            );
        }
        let mut vars = EnvVars::new();
        for entry in raw[4..].split(|b| *b == 0) {
            if entry.is_empty() {
                break;
            }
            let s = String::from_utf8_lossy(entry);
            if let Some((k, v)) = s.split_once('=') {
                vars.insert(k.to_string(), v.to_string());
            }
        }
        Ok(vars)
    }

    pub fn write_vars(&mut self, vars: &EnvVars) -> Result<()> {
        let img = Self::encode(vars, self.size)?;
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, img)?;
        std::fs::rename(&tmp, &self.path)?;
        self.writes += 1;
        Ok(())
    }
}

impl BootEnv for UbootEnvFile {
    fn load(&mut self) -> Result<EnvVars> {
        Self::decode(&std::fs::read(&self.path)?)
    }

    fn apply(&mut self, changes: &[EnvChange]) -> Result<()> {
        check_changes(changes)?;
        let mut vars = self.load()?;
        for (k, v) in changes {
            match v {
                Some(v) => vars.insert(k.clone(), v.clone()),
                None => vars.remove(k),
            };
        }
        self.write_vars(&vars)
    }
}

/// CRC-32 (IEEE, as U-Boot's `crc32`).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

// ---------------------------------------------------------------------------

/// `fw_printenv` / `fw_setenv -s FILE` (one write for the whole script).
/// Before writing it checks that the device in `fw_env.config` is the
/// environment partition in sysfs (name `env_partition`, and the size and offset
/// of [`crate::guard::ENV_SIZE`] / [`crate::guard::ENV_OFFSET`]), so a wrong
/// config line cannot make `fw_setenv` write anything else. `fw_setenv` runs with the stock NAND write protection lowered
/// ([`NandProtect`]).
pub struct FwEnvTool {
    pub printenv: PathBuf,
    pub setenv: PathBuf,
    pub config: PathBuf,
    pub sysfs: PathBuf,
    pub env_partition: String,
    /// The updater's own directory (rcS: `/run/dtt/updater`, owner `updater`,
    /// 0700): the `fw_setenv` script and the tools' lock file (`-l`). Not the
    /// shared `/run/dtt`, where any `dtt-ctl` member could create the lock file
    /// first and so stop environment writes.
    pub scratch: PathBuf,
    pub protect: NandProtect,
}

impl Default for FwEnvTool {
    fn default() -> Self {
        FwEnvTool {
            printenv: "/usr/sbin/fw_printenv".into(),
            setenv: "/usr/sbin/fw_setenv".into(),
            config: "/etc/fw_env.config".into(),
            sysfs: "/sys/class/mtd".into(),
            env_partition: crate::guard::ENV_PARTITION.into(),
            scratch: "/run/dtt/updater".into(),
            protect: NandProtect::default(),
        }
    }
}

impl FwEnvTool {
    /// The device named in `fw_env.config` must be `/dev/mtdN` whose sysfs name is
    /// the environment partition.
    pub fn check_config(&self) -> Result<()> {
        let text = std::fs::read_to_string(&self.config)?;
        let mut devices = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_whitespace().next());
        let dev = devices
            .next()
            .ok_or_else(|| UpdateError::new(Code::Io, "fw_env.config has no device"))?;
        if devices.next().is_some() {
            return err(
                Code::Refused,
                "fw_env.config lists more than one device (no redundant env expected)",
            );
        }
        let idx: u32 = dev
            .strip_prefix("/dev/mtd")
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| {
                UpdateError::new(
                    Code::Refused,
                    format!("fw_env.config device {dev} is not /dev/mtdN"),
                )
            })?;
        let info = crate::flash::sysfs_partition(&self.sysfs, idx)?;
        if info.name != self.env_partition
            || info.size != crate::guard::ENV_SIZE
            || info.offset.is_some_and(|o| o != crate::guard::ENV_OFFSET)
        {
            return err(
                Code::Refused,
                format!(
                    "{dev} is {:?} ({:#x} bytes at {:?}), not {} ({:#x} bytes at {:#x})",
                    info.name,
                    info.size,
                    info.offset,
                    self.env_partition,
                    crate::guard::ENV_SIZE,
                    crate::guard::ENV_OFFSET
                ),
            );
        }
        Ok(())
    }
}

impl FwEnvTool {
    /// The lock directory for `fw_printenv`/`fw_setenv -l`, with the lock file
    /// (`fw_printenv.lock`, the name both tools use) already there. Created
    /// by root (`dtt-updater arm` from the console), it is handed to the
    /// directory's owner, so the updater service can still open it afterwards.
    fn lock_dir(&self) -> Result<&Path> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        std::fs::create_dir_all(&self.scratch)?;
        let lock = self.scratch.join("fw_printenv.lock");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&lock)
        {
            Ok(_) => {
                // SAFETY: geteuid(2) cannot fail.
                if unsafe { libc::geteuid() } == 0 {
                    let d = std::fs::metadata(&self.scratch)?;
                    std::os::unix::fs::chown(&lock, Some(d.uid()), Some(d.gid()))?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        Ok(&self.scratch)
    }
}

impl BootEnv for FwEnvTool {
    fn load(&mut self) -> Result<EnvVars> {
        let out = Command::new(&self.printenv)
            .arg("-l")
            .arg(self.lock_dir()?)
            .arg("-c")
            .arg(&self.config)
            .stderr(Stdio::inherit())
            .output()?;
        if !out.status.success() {
            return err(Code::Io, "fw_printenv failed");
        }
        let mut vars = EnvVars::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((k, v)) = line.split_once('=') {
                vars.insert(k.to_string(), v.to_string());
            }
        }
        Ok(vars)
    }

    fn apply(&mut self, changes: &[EnvChange]) -> Result<()> {
        check_changes(changes)?;
        self.check_config()?;
        // fw_setenv script format: "name value" per line, "name" alone deletes.
        let mut script = String::new();
        for (k, v) in changes {
            match v {
                Some(v) => script.push_str(&format!("{k} {v}\n")),
                None => script.push_str(&format!("{k}\n")),
            }
        }
        let path = self.lock_dir()?.join("fw_setenv.script");
        {
            let mut f = std::fs::File::create(&path)?;
            f.write_all(script.as_bytes())?;
            f.sync_all()?;
        }
        // Its own process group: the supervisor stops a service by its whole group, and a SIGTERM
        // between fw_setenv's erase and its write would leave the only environment copy erased.
        // If the updater goes, fw_setenv still finishes.
        let status = self.protect.unlocked(|| {
            Ok(Command::new(&self.setenv)
                .process_group(0)
                .arg("-l")
                .arg(&self.scratch)
                .arg("-c")
                .arg(&self.config)
                .arg("-s")
                .arg(&path)
                .status()?)
        });
        let _ = std::fs::remove_file(&path);
        if !status?.success() {
            return err(Code::Io, "fw_setenv failed");
        }
        Ok(())
    }
}
