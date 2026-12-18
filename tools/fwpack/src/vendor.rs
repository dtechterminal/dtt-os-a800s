//! The owner-local vendor image (os/README.md "Vendor image"): the stock
//! `customer` content plus `.vendor/` (stock `/lib`, stock `/bootconfig`, and two
//! generated scripts), and optionally `.dtt/voice/en.dttvoice`, the built-in voice pack.
//! Built on the owner's computer from the owner's own stock firmware; never committed,
//! never distributed (D9).

use std::fs;
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

/// One entry of a newc cpio archive.
pub struct CpioEntry {
    pub path: String,
    pub mode: u32,
    pub data: Vec<u8>,
}

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

/// Read a gzip-compressed newc ("070701") cpio archive, as the stock rootfs is.
pub fn read_cpio_gz(gz: &[u8]) -> Result<Vec<CpioEntry>, String> {
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(gz)
        .read_to_end(&mut raw)
        .map_err(|e| format!("rootfs gzip: {e}"))?;
    let mut out = Vec::new();
    let mut p = 0usize;
    let field = |b: &[u8], i: usize| -> Result<usize, String> {
        let s = std::str::from_utf8(&b[6 + i * 8..14 + i * 8]).map_err(|_| "cpio header")?;
        usize::from_str_radix(s, 16).map_err(|_| "cpio header".to_string())
    };
    loop {
        let h = raw.get(p..p + 110).ok_or("truncated cpio header")?;
        if &h[..6] != b"070701" {
            return Err(format!("not a newc cpio entry at {p:#x}"));
        }
        let mode = field(h, 1)? as u32;
        let size = field(h, 6)?;
        let namesize = field(h, 11)?;
        let name_start = p + 110;
        let name = raw
            .get(name_start..name_start + namesize - 1)
            .ok_or("truncated cpio name")?;
        let name = String::from_utf8_lossy(name).to_string();
        let data_start = (name_start + namesize).next_multiple_of(4);
        let data = raw
            .get(data_start..data_start + size)
            .ok_or("truncated cpio data")?
            .to_vec();
        p = (data_start + size).next_multiple_of(4);
        if name == "TRAILER!!!" {
            break;
        }
        out.push(CpioEntry {
            path: name,
            mode,
            data,
        });
    }
    Ok(out)
}

/// A relative path with no `..`, so nothing is written outside the target.
fn safe_rel(p: &str) -> Option<PathBuf> {
    let p = Path::new(p.trim_start_matches("./").trim_start_matches('/'));
    p.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| p.to_path_buf())
}

/// Write the entries under `prefix` (e.g. "lib") of the archive into `dest`.
pub fn extract_subtree(entries: &[CpioEntry], prefix: &str, dest: &Path) -> Result<usize, String> {
    let mut n = 0;
    for e in entries {
        let Some(rel) = safe_rel(&e.path) else {
            return Err(format!("unsafe path in rootfs: {}", e.path));
        };
        let Ok(sub) = rel.strip_prefix(prefix) else {
            continue;
        };
        let target = dest.join(sub);
        match e.mode & S_IFMT {
            S_IFDIR => fs::create_dir_all(&target).map_err(|x| x.to_string())?,
            S_IFREG => {
                if let Some(d) = target.parent() {
                    fs::create_dir_all(d).map_err(|x| x.to_string())?;
                }
                fs::write(&target, &e.data).map_err(|x| x.to_string())?;
                fs::set_permissions(&target, fs::Permissions::from_mode(e.mode & 0o7777))
                    .map_err(|x| x.to_string())?;
                n += 1;
            }
            S_IFLNK => {
                if let Some(d) = target.parent() {
                    fs::create_dir_all(d).map_err(|x| x.to_string())?;
                }
                // The stock rootfs stores link targets with a trailing NUL.
                let raw = e.data.strip_suffix(b"\0").unwrap_or(&e.data);
                if raw.contains(&0) {
                    return Err(format!("NUL inside the link target of {}", e.path));
                }
                let to = String::from_utf8_lossy(raw).to_string();
                let _ = fs::remove_file(&target);
                symlink(to, &target).map_err(|x| x.to_string())?;
                n += 1;
            }
            _ => {} // device nodes, fifos: not needed in the vendor image
        }
    }
    Ok(n)
}

/// Write one regular file of the archive (e.g. "bin/lfs") to `dest`.
pub fn extract_file(entries: &[CpioEntry], path: &str, dest: &Path) -> Result<(), String> {
    let e = entries
        .iter()
        .find(|e| e.path.trim_start_matches("./") == path && e.mode & S_IFMT == S_IFREG)
        .ok_or_else(|| format!("{path} not in the stock rootfs"))?;
    if let Some(d) = dest.parent() {
        fs::create_dir_all(d).map_err(|x| x.to_string())?;
    }
    fs::write(dest, &e.data).map_err(|x| x.to_string())?;
    fs::set_permissions(dest, fs::Permissions::from_mode(e.mode & 0o777)).map_err(|x| x.to_string())
}

/// The `/misc` mount (littlefs on MISC through the stock `lfs` FUSE program)
/// from the stock `/etc/init.d/rcS`, pointed at `.vendor/bin/lfs`. cardv reads
/// `/misc/config.ini`.
pub fn misc_mount_from_rcs(rcs: &str) -> Result<String, String> {
    let line = rcs
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("lfs ") && l.ends_with(" /dev/mtdblock10 /misc"))
        .ok_or("rcS: no `lfs ... /dev/mtdblock10 /misc` line")?;
    let args = &line["lfs ".len()..];
    if !args
        .split_whitespace()
        .all(|a| a.starts_with("--") || a == "/dev/mtdblock10" || a == "/misc")
    {
        return Err(format!(
            "rcS: unexpected lfs arguments, review them: {line}"
        ));
    }
    // Once per boot: a second lfs on a mounted /misc fails ("mountpoint is not
    // empty") and leaves a stray daemon.
    Ok(format!(
        "mkdir -p /misc\ngrep -q ' /misc fuse' /proc/mounts || /customer/.vendor/bin/lfs {args}\n"
    ))
}

/// Generate `.vendor/bringup.sh` from the stock `/bootconfig/demo.sh`.
///
/// Kept: module loading, device nodes, sysfs and clock setup, the stock mounts
/// of `/edog` and configfs, `nvconf crc`. Dropped: everything that starts a
/// program or a network service (cardv, zkgui, the Wi-Fi/AP script, the USB
/// serial gadget), mounts our rcS already does (`/customer`, `/config`), and
/// the factory-test hook in MISC. Any line that matches no rule is an error, so
/// a changed stock script is reviewed instead of copied.
///
/// The script exits 0, like `demo.sh`, which ignores its steps' failures.
/// Otherwise its status would be its last `insmod`'s, and cardv-wrapper would
/// rerun the whole bring-up before every cardv start; a rerun cannot succeed
/// anyway, since the modules that did load then fail with "File exists".
pub fn bringup_from_demo(demo: &str, misc_mount: &str) -> Result<String, String> {
    let mut out = String::from(
        "#!/bin/sh\n\
         # Generated by dtt-fwpack from the stock /bootconfig/demo.sh. Vendor content: never commit.\n\
         # Loads the stock media stack only; cardv, zkgui and Wi-Fi are started by dtt-supervisor.\n\
         cd /\n\
         export PATH=/bootconfig/bin:/customer/wifi:/customer/UI/bin:$PATH\n\
         export LD_LIBRARY_PATH=/customer/.vendor/lib:/customer/UI/lib:/customer/wifi/lib\n",
    );
    out.push_str(misc_mount);
    let mut dropped = Vec::new();
    let mut skip_block = false; // inside `if [ -e /customer/wifi/rcInsDriver.sh ]`
    for raw in demo.lines() {
        let l = raw.trim();
        let keep = if skip_block {
            if l == "fi;" || l == "fi" {
                skip_block = false;
            }
            false
        } else if l.is_empty() || l.starts_with('#') {
            true
        } else if l.starts_with("if [ -e /customer/wifi/rcInsDriver.sh ]") {
            skip_block = true;
            false
        } else if l.starts_with("insmod ")
            || l.starts_with("major=`cat /proc/devices")
            || l.starts_with("busybox mknod /dev/mi_poll ")
            || l.starts_with("echo /bootconfig/iqfile > /sys/")
            || l.starts_with("echo 1 > /proc/sys/kernel/softlockup_panic")
            || l.starts_with("echo 2 > /dev/apk_nand_protect")
            || (l.starts_with("echo ") && l.contains("> sys/class/mstar/msys/booting_time"))
            || (l.starts_with("echo ") && l.contains("> /sys/venc/ven_clock"))
            || l == "panel_probe.sh"
            || l.starts_with("riu_w ")
            || l == "mkdir /edog"
            || l == "mount -t ubifs ubi0:edog /edog"
            || l == "mount -t configfs none /customer/config"
            || l == "nvconf crc 0"
            || l == "nvconf crc 1"
        {
            true
        } else if l.starts_with("cardv ")
            || l == "wait_rec.sh"
            || l == "zkgui &"
            || l == "chmod 777 /customer/UI/bin/zkgui"
            || l.starts_with("modprobe g_serial")
            || l == "/misc/factory.sh"
            || l == "mount -t squashfs /dev/mtdblock11 /customer"
            || l == "mount -t ubifs ubi0:miservice /config"
            || l.contains("telnetd")
            // the uvc_mode wrapper around nvconf/clock/cardv: flattened
            || l == "if [ -e /tmp/uvc_mode ]; then"
            || l == "echo"
            || l == "else"
            || l == "fi;"
        {
            dropped.push(l.to_string());
            false
        } else {
            return Err(format!("demo.sh: unknown line, review it: {l}"));
        };
        if keep {
            out.push_str(l);
            out.push('\n');
        }
    }
    if skip_block {
        return Err("demo.sh: unterminated rcInsDriver block".into());
    }
    for must in [
        "insmod /bootconfig/modules/4.9.84/mhal.ko",
        "mi_poll",
        "imx415_MIPI.ko",
        "tp9950_MIPI.ko",
    ] {
        if !out.contains(must) {
            return Err(format!("demo.sh: expected {must:?}, not found"));
        }
    }
    out.push_str("# Dropped from demo.sh:\n");
    for d in dropped {
        out.push_str("#   ");
        out.push_str(&d);
        out.push('\n');
    }
    out.push_str("exit 0\n");
    Ok(out)
}

/// Generate `.vendor/wifi-driver.sh` from `checkModule()` in the stock
/// `customer/wifi/ApkAp.sh`: cfg80211, mac80211, the Wi-Fi power GPIOs, ssv6x5x.
/// No hostapd, no address, no AP: netd does that.
pub fn wifi_driver_from_apkap(apkap: &str) -> Result<String, String> {
    let start = apkap
        .find("checkModule(){")
        .ok_or("ApkAp.sh: no checkModule()")?;
    let body = &apkap[start + "checkModule(){".len()..];
    let mut out = String::from(
        "#!/bin/sh\n\
         # Generated by dtt-fwpack from checkModule() in the stock ApkAp.sh. Vendor content: never commit.\n\
         # Loads the Wi-Fi driver only; netd runs the hotspot.\n",
    );
    let mut depth = 0i32;
    for raw in body.lines() {
        let l = raw.trim();
        if l == "}" && depth == 0 {
            if !out.contains("ssv6x5x.ko") {
                return Err("ApkAp.sh: checkModule() does not load ssv6x5x.ko".into());
            }
            out.push_str("exit 0\n");
            return Ok(out);
        }
        let ok = l.is_empty()
            || l.starts_with("insmod /customer/wifi/lib/")
            || (l.starts_with("echo ") && l.contains("> /sys/class/gpio/"))
            || l.starts_with("sleep ")
            || l.starts_with("if [ \"`lsmod|grep ")
            || l == "if [ $? -eq 1 ]; then"
            || l == "exit 1";
        if l.starts_with("if ") {
            depth += 1;
        }
        if l == "fi" || l == "fi;" {
            depth -= 1;
            out.push_str("fi\n");
            continue;
        }
        if !ok {
            return Err(format!(
                "ApkAp.sh checkModule(): unknown line, review it: {l}"
            ));
        }
        if !l.is_empty() {
            // busybox sh: `==` in [ ] is not portable; the stock scripts use it.
            out.push_str(&l.replace("\" == \"\" ]", "\" = \"\" ]"));
            out.push('\n');
        }
    }
    Err("ApkAp.sh: checkModule() never ends".into())
}

pub fn write_exec(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|e| e.to_string())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())
}

/// Our own directory in the vendor tree (`/customer/.dtt`); the stock tree must not have one.
pub const DTT_DIR: &str = ".dtt";
/// The built-in voice pack, relative to the vendor tree. On the camera it is
/// `/customer/.dtt/voice/en.dttvoice`, camweb's `BUILTIN_VOICE`.
pub const VOICE_PATH: &str = ".dtt/voice/en.dttvoice";

/// Checks a voice pack with the parser the camera uses (dtt-core `voicepack::parse`: format,
/// size limit, every required clip, hashes and audio format).
pub fn check_voice(pack: &[u8]) -> Result<dtt_core::voicepack::Pack, String> {
    dtt_core::voicepack::parse(pack).map_err(|e| format!("voice pack: {}", e.reason()))
}

/// Checks `pack` and writes it to `tree/.dtt/voice/en.dttvoice` (0644, directories 0755).
/// Refuses when `tree` already has a `.dtt` entry, so nothing stock is mixed into ours.
pub fn add_voice(tree: &Path, pack: &[u8]) -> Result<dtt_core::voicepack::Pack, String> {
    let p = check_voice(pack)?;
    let dtt = tree.join(DTT_DIR);
    if fs::symlink_metadata(&dtt).is_ok() {
        return Err(format!("{} already exists in the stock customer", DTT_DIR));
    }
    let file = tree.join(VOICE_PATH);
    let mut dirs: Vec<&Path> = file
        .ancestors()
        .skip(1)
        .take_while(|d| *d != tree)
        .collect();
    dirs.reverse();
    for d in dirs {
        fs::create_dir(d).map_err(|e| format!("{}: {e}", d.display()))?;
        fs::set_permissions(d, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    fs::write(&file, pack).map_err(|e| format!("{}: {e}", file.display()))?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Stock voice-prompt languages kept in the vendor image (`audios/<lang>`). The other
/// ten languages are about 42 MB unpacked; without them the vendor image fits
/// `image::VENDOR_MAX`, the size U-Boot can load (owner's choice, 19 Dec 2026).
/// The stock recorder only plays the language set in its menu.
pub const KEEP_AUDIOS: &[&str] = &["eng"];

/// Removes every `audios/<lang>` directory not in `keep`. Returns how many were
/// removed and their size. Fails if a kept language is missing, so the stock
/// recorder is never left without prompts.
pub fn trim_audios(tree: &Path, keep: &[&str]) -> Result<(usize, u64), String> {
    let dir = tree.join("audios");
    for k in keep {
        if !dir.join(k).is_dir() {
            return Err(format!("the stock customer has no audios/{k}"));
        }
    }
    let mut n = 0;
    let mut bytes = 0;
    for e in fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().to_string();
        if keep.contains(&name.as_str()) {
            continue;
        }
        let p = e.path();
        bytes += tree_size(&p);
        if e.file_type().map_err(|e| e.to_string())?.is_dir() {
            fs::remove_dir_all(&p)
        } else {
            fs::remove_file(&p)
        }
        .map_err(|x| format!("{}: {x}", p.display()))?;
        n += 1;
    }
    Ok((n, bytes))
}

fn tree_size(p: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(p) else {
        return 0;
    };
    if !m.is_dir() {
        return m.len();
    }
    fs::read_dir(p)
        .map(|it| it.flatten().map(|e| tree_size(&e.path())).sum())
        .unwrap_or(0)
}
