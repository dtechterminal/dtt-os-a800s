//! The owner-local vendor image (os/README.md "Vendor image"): the stock
//! `customer` content cut down to what the stock recorder needs ([`strip_customer`]),
//! plus `.vendor/` (stock `/lib`, stock `/bootconfig` without its watermark and
//! sounds, and two generated scripts), and optionally `.dtt/voice/en.dttvoice`,
//! the built-in voice pack.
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
         # Loads the stock media stack only; cardv and Wi-Fi are started by dtt-supervisor.\n\
         cd /\n\
         export PATH=/bootconfig/bin:/customer/wifi:$PATH\n\
         export LD_LIBRARY_PATH=/customer/.vendor/lib\n",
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

/// Top-level entries of the stock customer that stay in the vendor image: the
/// configfs and `/etc` mount points, the kernel modules, and `wifi` (cut down by
/// [`KEEP_WIFI`]). Each of [`DROP_CUSTOMER`] is removed; any other entry is an
/// error, so a changed stock image is reviewed instead of copied.
pub const KEEP_CUSTOMER: &[&str] = &["config", "etc", "modules", "wifi"];

/// Stock customer entries left out of the vendor image, each with the reason
/// (docs/CAMERA-ISSUES.md S11). Nothing DTT OS runs uses them; cardv names
/// `audio` and `audios` but plays no stock sound without the stock UI, which
/// was the only thing that turned its volume on.
pub const DROP_CUSTOMER: &[(&str, &str)] = &[
    (
        "UI",
        "the stock screen UI (zkgui); the DTT OS shell draws the screen",
    ),
    (
        "audio",
        "stock sounds; cardv's volume stays off without the stock UI",
    ),
    (
        "audios",
        "stock voice prompts; cardv's volume stays off without the stock UI",
    ),
    ("ssh", "stock OpenSSH; lab images run our dropbear"),
    ("gadget", "USB gadget scripts; nothing runs them"),
    ("htop", "stock debug tool"),
    ("i2c_read_write", "stock debug tool"),
    ("riux32_r", "stock register tool"),
    ("riux32_w", "stock register tool"),
];

/// What stays of the stock `wifi` directory: `nvconf` (the settings store camweb
/// and stockbridge read), its two RAM-store links, the factory-default stores
/// cardv and nvconf copy on a reset, and the Wi-Fi driver `.vendor/wifi-driver.sh`
/// loads. netd runs the hotspot with our own hostapd, iw and udhcpd.
pub const KEEP_WIFI: &[&str] = &[
    "nvconf",
    "cgi_config.bin",
    "net_config.bin",
    "lib/cfg80211.ko",
    "lib/mac80211.ko",
    "lib/ssv6x5x.ko",
    "lib/ssv6x5x-wifi.cfg",
    "webserver/www/cgi-bin/cgi_config.bin",
    "webserver/www/cgi-bin/net_config.bin",
];

/// Entries of the stock `/bootconfig` left out of `.vendor/bootconfig`, each with the reason.
pub const DROP_BOOTCONFIG: &[(&str, &str)] = &[
    (
        "bin/Power_On.wav",
        "power-on sound; cardv's volume stays off",
    ),
    ("bin/scan.wav", "factory audio test"),
    (
        "bin/riu_r",
        "stock register tool; bringup.sh uses riu_w only",
    ),
    (
        "bin/wait_rec.sh",
        "demo.sh helper; bringup.sh does not start cardv",
    ),
    ("terminfo", "terminal database for the stock htop"),
];

/// The "70mai" watermark cardv burns into every clip, one bitmap per resolution.
/// [`blank_bmp`] keeps each file's header and palette and clears its pixels.
pub const BLANK_BMPS: &[&str] = &[
    "bin/70mai4K.bmp",
    "bin/70mai2K.bmp",
    "bin/70mai1080P.bmp",
    "bin/70mai1080PMirr.bmp",
    "bin/70mai720P.bmp",
    "bin/70mai360P.bmp",
    "bin/70mai360PMirr.bmp",
];

/// One entry the strip removed or changed, relative to the vendor tree, and
/// the bytes it freed.
#[derive(Debug, PartialEq, Eq)]
pub struct Stripped {
    pub path: String,
    pub bytes: u64,
}

fn remove(p: &Path) -> Result<u64, String> {
    let bytes = tree_size(p);
    let m = fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if m.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
    .map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(bytes)
}

/// Strips the unpacked stock customer `tree` to [`KEEP_CUSTOMER`] and, inside
/// `wifi`, to [`KEEP_WIFI`]. Fails before removing anything when a kept entry
/// is missing or a top-level entry is neither kept nor in [`DROP_CUSTOMER`].
/// Our own `.vendor` and `.dtt` are not touched.
pub fn strip_customer(tree: &Path) -> Result<Vec<Stripped>, String> {
    for k in KEEP_CUSTOMER {
        if !tree.join(k).is_dir() {
            return Err(format!("the stock customer has no {k}/"));
        }
    }
    let wifi = tree.join("wifi");
    for k in KEEP_WIFI {
        if fs::symlink_metadata(wifi.join(k)).is_err() {
            return Err(format!("the stock customer has no wifi/{k}"));
        }
    }
    let mut top = Vec::new();
    for e in fs::read_dir(tree).map_err(|e| format!("{}: {e}", tree.display()))? {
        let name = e.map_err(|e| e.to_string())?.file_name();
        let name = name.to_string_lossy().to_string();
        if name == ".vendor" || name == DTT_DIR || KEEP_CUSTOMER.contains(&name.as_str()) {
            continue;
        }
        if !DROP_CUSTOMER.iter().any(|(d, _)| *d == name) {
            return Err(format!(
                "the stock customer has an unknown entry {name:?}: review it"
            ));
        }
        top.push(name);
    }
    top.sort();
    let mut out = Vec::new();
    for name in top {
        let bytes = remove(&tree.join(&name))?;
        out.push(Stripped { path: name, bytes });
    }
    let mut in_wifi = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dir = wifi.join(&rel);
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let r = rel.join(e.file_name());
            let rs = r.to_string_lossy().to_string();
            if KEEP_WIFI.contains(&rs.as_str()) {
                continue;
            }
            let is_dir = e.file_type().map_err(|e| e.to_string())?.is_dir();
            if is_dir && KEEP_WIFI.iter().any(|k| k.starts_with(&format!("{rs}/"))) {
                stack.push(r);
                continue;
            }
            let bytes = remove(&e.path())?;
            in_wifi.push(Stripped {
                path: format!("wifi/{rs}"),
                bytes,
            });
        }
    }
    in_wifi.sort_by(|a, b| a.path.cmp(&b.path));
    out.extend(in_wifi);
    Ok(out)
}

/// Strips `.vendor/bootconfig` (`bc`): removes [`DROP_BOOTCONFIG`] and blanks
/// [`BLANK_BMPS`]. Every listed entry must be there, so a changed stock image
/// fails instead of keeping a watermark.
pub fn strip_bootconfig(bc: &Path) -> Result<Vec<Stripped>, String> {
    for p in DROP_BOOTCONFIG
        .iter()
        .map(|(p, _)| *p)
        .chain(BLANK_BMPS.iter().copied())
    {
        if fs::symlink_metadata(bc.join(p)).is_err() {
            return Err(format!("the stock bootconfig has no {p}"));
        }
    }
    let mut blank = Vec::new();
    for p in BLANK_BMPS {
        let f = bc.join(p);
        let b = fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        blank.push((f, blank_bmp(&b).map_err(|e| format!("{p}: {e}"))?));
    }
    let mut out = Vec::new();
    for (p, _) in DROP_BOOTCONFIG {
        let bytes = remove(&bc.join(p))?;
        out.push(Stripped {
            path: format!("bootconfig/{p}"),
            bytes,
        });
    }
    for (f, b) in blank {
        fs::write(&f, b).map_err(|e| format!("{}: {e}", f.display()))?;
    }
    Ok(out)
}

/// A copy of the uncompressed Windows bitmap `bmp` with every pixel 0: the
/// header and palette are kept, so cardv loads it as before. Pixel 0 is the
/// transparent background of the stock watermarks (palette index 0 in the 4-bit
/// files, colour 0x0000 in the 16-bit one), so the watermark draws nothing.
pub fn blank_bmp(bmp: &[u8]) -> Result<Vec<u8>, String> {
    let u16le = |o: usize| u16::from_le_bytes([bmp[o], bmp[o + 1]]);
    let u32le = |o: usize| u32::from_le_bytes([bmp[o], bmp[o + 1], bmp[o + 2], bmp[o + 3]]);
    if bmp.len() < 54 || &bmp[..2] != b"BM" {
        return Err("not a BMP".into());
    }
    if u32le(14) < 40 {
        return Err(format!("BMP info header of {} bytes", u32le(14)));
    }
    let bpp = u16le(28);
    if bpp != 4 && bpp != 16 {
        return Err(format!("{bpp} bits per pixel, expected 4 or 16"));
    }
    if u32le(30) != 0 {
        return Err(format!("compression {}, expected 0 (none)", u32le(30)));
    }
    let off = u32le(10) as usize;
    let w = u32le(18) as usize;
    let h = (u32le(22) as i32).unsigned_abs() as usize;
    let row = (w * bpp as usize).div_ceil(32) * 4;
    if off < 54 || off + row * h > bmp.len() {
        return Err(format!(
            "pixels at {off} ({w}x{h}) do not fit {} bytes",
            bmp.len()
        ));
    }
    let mut out = bmp.to_vec();
    out[off..].fill(0);
    Ok(out)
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
