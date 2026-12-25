//! The owner-local vendor image (os/README.md "Vendor image"): the stock
//! `customer` content cut down to what the stock recorder needs ([`strip_customer`]),
//! plus `.vendor/` (stock `/lib`, stock `/bootconfig` without its sounds and ADAS data and
//! with its watermark bitmaps linked to ours, and two generated scripts), and optionally `.dtt/voice/en.dttvoice`,
//! the built-in voice pack.
//! Built from the stock firmware, on the owner's computer or by the release workflow for
//! the ready card file (D29); never committed. Everything here works on an in-memory [`Tree`], so the same
//! code runs in the command-line tool and in the browser (wasm).

use crate::tree::{Kind, Node, Tree, clean};
use crate::{image, sqfs};
use std::io::Read;

/// One entry of a newc cpio archive.
pub struct CpioEntry {
    pub path: String,
    pub mode: u32,
    pub mtime: u32,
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
        .take(256 << 20)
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
        let mtime = field(h, 5)? as u32;
        let size = field(h, 6)?;
        let namesize = field(h, 11)?;
        if namesize == 0 {
            return Err("cpio entry without a name".into());
        }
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
            mtime,
            data,
        });
    }
    Ok(out)
}

/// `rel` under `dest` in the tree ("" is `dest` itself).
fn under(dest: &str, rel: &str) -> String {
    if rel.is_empty() {
        dest.to_string()
    } else {
        format!("{dest}/{rel}")
    }
}

/// Copy the entries under `prefix` (e.g. "lib") of the archive to `dest` in `tree`.
/// Directories get [`crate::tree::DIR_MODE`] (as `create_dir_all` gave them before),
/// files their own permissions and mtime, links their target. Device nodes and FIFOs
/// are not needed and are skipped. Returns the number of files and links.
pub fn extract_subtree(
    entries: &[CpioEntry],
    prefix: &str,
    tree: &mut Tree,
    dest: &str,
) -> Result<usize, String> {
    let mut n = 0;
    for e in entries {
        let Some(rel) = clean(&e.path) else {
            return Err(format!("unsafe path in rootfs: {}", e.path));
        };
        let sub = if rel == prefix {
            ""
        } else if let Some(s) = rel.strip_prefix(&format!("{prefix}/")) {
            s
        } else {
            continue;
        };
        let target = under(dest, sub);
        match e.mode & S_IFMT {
            S_IFDIR => tree.mkdir_all(&target)?,
            S_IFREG => {
                tree.put(
                    &target,
                    Node {
                        kind: Kind::File(e.data.clone()),
                        mode: e.mode & 0o7777,
                        mtime: e.mtime,
                    },
                )?;
                n += 1;
            }
            S_IFLNK => {
                // The stock rootfs stores link targets with a trailing NUL.
                let raw = e.data.strip_suffix(b"\0").unwrap_or(&e.data);
                if raw.contains(&0) {
                    return Err(format!("NUL inside the link target of {}", e.path));
                }
                tree.put(
                    &target,
                    Node {
                        kind: Kind::Symlink(String::from_utf8_lossy(raw).to_string()),
                        mode: 0o777,
                        mtime: e.mtime,
                    },
                )?;
                n += 1;
            }
            _ => {} // device nodes, fifos: not needed in the vendor image
        }
    }
    Ok(n)
}

/// Copy one regular file of the archive (e.g. "bin/lfs") to `dest` in `tree`.
pub fn extract_file(
    entries: &[CpioEntry],
    path: &str,
    tree: &mut Tree,
    dest: &str,
) -> Result<(), String> {
    let e = entries
        .iter()
        .find(|e| e.path.trim_start_matches("./") == path && e.mode & S_IFMT == S_IFREG)
        .ok_or_else(|| format!("{path} not in the stock rootfs"))?;
    tree.put(
        dest,
        Node {
            kind: Kind::File(e.data.clone()),
            mode: e.mode & 0o777,
            mtime: e.mtime,
        },
    )
}

/// A regular file of the tree as text.
fn text(tree: &Tree, path: &str) -> Result<String, String> {
    match tree.get(path) {
        Some(Node {
            kind: Kind::File(d),
            ..
        }) => String::from_utf8(d.clone()).map_err(|_| format!("{path}: not UTF-8")),
        _ => Err(format!("{path}: not a file in the stock image")),
    }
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

/// Our own directory in the vendor tree (`/customer/.dtt`); the stock tree must not have one.
pub const DTT_DIR: &str = ".dtt";
/// The built-in voice pack, relative to the vendor tree. On the camera it is
/// `/customer/.dtt/voice/en.dttvoice`, camweb's `BUILTIN_VOICE`.
pub const VOICE_PATH: &str = ".dtt/voice/en.dttvoice";

/// Checks a voice pack with the parser the camera uses (dtt-core `voicepack::parse`: format,
/// size limit, every required clip, hashes and audio format).
#[cfg(feature = "voice")]
pub fn check_voice(pack: &[u8]) -> Result<dtt_core::voicepack::Pack, String> {
    dtt_core::voicepack::parse(pack).map_err(|e| format!("voice pack: {}", e.reason()))
}

/// Checks `pack` and puts it at `.dtt/voice/en.dttvoice` (0644, directories 0755).
/// Refuses when `tree` already has a `.dtt` entry, so nothing stock is mixed into ours.
#[cfg(feature = "voice")]
pub fn add_voice(tree: &mut Tree, pack: &[u8]) -> Result<dtt_core::voicepack::Pack, String> {
    let p = check_voice(pack)?;
    if tree.exists(DTT_DIR) {
        return Err(format!("{} already exists in the stock customer", DTT_DIR));
    }
    tree.put_file(VOICE_PATH, pack.to_vec(), 0o644)?;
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
    (
        "bin/adas.dat",
        "ADAS data; the camera's ADAS is not used (owner, 19 Dec 2026)",
    ),
    (
        "bin/adas",
        "ADAS data; the camera's ADAS is not used (owner, 19 Dec 2026)",
    ),
];

/// The watermark bitmaps cardv burns into every clip, one per resolution, under the names
/// cardv opens in `/bootconfig/bin`. Each stock file is replaced by a link into
/// [`WATERMARK_DIR`], where our rootfs puts the DTT OS logo or a blank bitmap before cardv
/// starts (`/usr/sbin/dtt-watermark`, the camweb setting `watermark`).
pub const WATERMARKS: &[&str] = &[
    "70mai4K.bmp",
    "70mai2K.bmp",
    "70mai1080P.bmp",
    "70mai1080PMirr.bmp",
    "70mai720P.bmp",
    "70mai360P.bmp",
    "70mai360PMirr.bmp",
];

/// Where the links in `bootconfig/bin` point (a link to the chosen set, made at every cardv
/// start).
pub const WATERMARK_DIR: &str = "/run/dtt/watermark";

/// One entry the strip removed or changed, relative to the vendor tree, and
/// the bytes it freed.
#[derive(Debug, PartialEq, Eq)]
pub struct Stripped {
    pub path: String,
    pub bytes: u64,
}

/// Strips the stock customer `tree` to [`KEEP_CUSTOMER`] and, inside `wifi`, to
/// [`KEEP_WIFI`]. Fails before removing anything when a kept entry is missing or
/// a top-level entry is neither kept nor in [`DROP_CUSTOMER`]. Our own `.vendor`
/// and `.dtt` are not touched.
pub fn strip_customer(tree: &mut Tree) -> Result<Vec<Stripped>, String> {
    for k in KEEP_CUSTOMER {
        if !tree.is_dir(k) {
            return Err(format!("the stock customer has no {k}/"));
        }
    }
    for k in KEEP_WIFI {
        if !tree.exists(&format!("wifi/{k}")) {
            return Err(format!("the stock customer has no wifi/{k}"));
        }
    }
    let mut top = Vec::new();
    for name in tree.children("") {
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
    let mut out = Vec::new();
    for name in top {
        let bytes = tree.remove(&name)?;
        out.push(Stripped { path: name, bytes });
    }
    let mut in_wifi = Vec::new();
    let mut stack = vec!["wifi".to_string()];
    while let Some(dir) = stack.pop() {
        for p in tree.children(&dir) {
            let rs = &p["wifi/".len()..];
            if KEEP_WIFI.contains(&rs) {
                continue;
            }
            if tree.is_dir(&p) && KEEP_WIFI.iter().any(|k| k.starts_with(&format!("{rs}/"))) {
                stack.push(p);
                continue;
            }
            let bytes = tree.remove(&p)?;
            in_wifi.push(Stripped { path: p, bytes });
        }
    }
    in_wifi.sort_by(|a, b| a.path.cmp(&b.path));
    out.extend(in_wifi);
    Ok(out)
}

/// Strips the stock bootconfig at `bc` in `tree` (`.vendor/bootconfig`): removes
/// [`DROP_BOOTCONFIG`] and replaces each of [`WATERMARKS`] with a link into
/// [`WATERMARK_DIR`]. Every listed entry must be there, so a changed stock image
/// fails instead of keeping a 70mai watermark.
pub fn strip_bootconfig(tree: &mut Tree, bc: &str) -> Result<Vec<Stripped>, String> {
    let marks: Vec<String> = WATERMARKS.iter().map(|m| format!("bin/{m}")).collect();
    for p in DROP_BOOTCONFIG
        .iter()
        .map(|(p, _)| *p)
        .chain(marks.iter().map(String::as_str))
    {
        if !tree.exists(&format!("{bc}/{p}")) {
            return Err(format!("the stock bootconfig has no {p}"));
        }
    }
    let mut out = Vec::new();
    for p in DROP_BOOTCONFIG
        .iter()
        .map(|(p, _)| *p)
        .chain(marks.iter().map(String::as_str))
    {
        let bytes = tree.remove(&format!("{bc}/{p}"))?;
        out.push(Stripped {
            path: format!("bootconfig/{p}"),
            bytes,
        });
    }
    for m in WATERMARKS {
        tree.put(
            &format!("{bc}/bin/{m}"),
            Node {
                kind: Kind::Symlink(format!("{WATERMARK_DIR}/{m}")),
                mode: 0o777,
                mtime: 0,
            },
        )?;
    }
    Ok(out)
}

/// What [`build`] made, for the report.
pub struct Vendor {
    /// The squashfs image for `customer`.
    pub sqfs: Vec<u8>,
    /// The tree it holds.
    pub tree: Tree,
    /// Files and links copied into `.vendor/lib` and `.vendor/bootconfig`.
    pub lib_entries: usize,
    pub bootconfig_entries: usize,
    /// What the strip removed, with the bytes.
    pub stripped: Vec<Stripped>,
    /// The built-in voice pack: label, language, clips, bytes, id (sha256).
    pub voice: Option<(String, String, usize, usize, String)>,
}

/// Builds the vendor image from a stock update image (`img`, parsed as `p`), all
/// in memory: unpacks `customer.es`, adds `.vendor/` from `rootfs.es`, generates
/// the two scripts, strips what DTT OS does not use, writes `.vendor/SOURCE`,
/// adds the voice pack if given, and packs the tree as squashfs ([`sqfs::write`]).
/// `progress` gets (bytes compressed, bytes in all).
pub fn build(
    img: &[u8],
    p: &image::Parsed,
    voice: Option<&[u8]>,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Vendor, String> {
    #[cfg(feature = "voice")]
    if let Some(v) = voice {
        // Check the pack before any work, so a bad one fails fast.
        check_voice(v)?;
    }
    #[cfg(not(feature = "voice"))]
    if voice.is_some() {
        return Err("this build of dtt-fwpack has no voice pack support".into());
    }
    let mut tree = sqfs::read(image::payload(img, p, "customer.es")?)
        .map_err(|e| format!("stock customer: {e}"))?;
    if tree.exists(".vendor") {
        return Err("the stock customer already has a .vendor directory".into());
    }
    if tree.exists(DTT_DIR) {
        return Err("the stock customer already has a .dtt directory".into());
    }
    let rootfs = read_cpio_gz(image::payload(img, p, "rootfs.es")?)?;
    let lib_entries = extract_subtree(&rootfs, "lib", &mut tree, ".vendor/lib")?;
    let bootconfig_entries =
        extract_subtree(&rootfs, "bootconfig", &mut tree, ".vendor/bootconfig")?;
    extract_file(&rootfs, "bin/lfs", &mut tree, ".vendor/bin/lfs")?;
    let rcs = rootfs
        .iter()
        .find(|e| e.path.trim_start_matches("./") == "etc/init.d/rcS")
        .map(|e| String::from_utf8_lossy(&e.data).to_string())
        .ok_or("no /etc/init.d/rcS in the stock rootfs")?;
    let misc = misc_mount_from_rcs(&rcs)?;
    let demo = text(&tree, ".vendor/bootconfig/demo.sh").map_err(|e| format!("demo.sh: {e}"))?;
    tree.put_file(
        ".vendor/bringup.sh",
        bringup_from_demo(&demo, &misc)?.into_bytes(),
        0o755,
    )?;
    let apkap = text(&tree, "wifi/ApkAp.sh").map_err(|e| format!("ApkAp.sh: {e}"))?;
    tree.put_file(
        ".vendor/wifi-driver.sh",
        wifi_driver_from_apkap(&apkap)?.into_bytes(),
        0o755,
    )?;
    // After the two scripts: they are generated from files the strip removes.
    let mut stripped = strip_customer(&mut tree)?;
    stripped.extend(strip_bootconfig(&mut tree, ".vendor/bootconfig")?);
    tree.put_file(
        ".vendor/SOURCE",
        format!(
            "stock image sha256 {}\nPackTime {}\n",
            image::sha256_hex(img),
            p.packtime
        )
        .into_bytes(),
        0o644,
    )?;
    #[allow(unused_mut)]
    let mut voice_info = None;
    #[cfg(feature = "voice")]
    if let Some(b) = voice {
        let v = add_voice(&mut tree, b)?;
        voice_info = Some((
            v.header.label.clone(),
            v.header.language.clone(),
            v.header.clips.len(),
            b.len(),
            v.id.clone(),
        ));
    }
    let sqfs = sqfs::write(&tree, progress)?;
    if sqfs.len() > image::VENDOR_MAX {
        return Err(format!(
            "vendor image {:#x} bytes is over {:#x}",
            sqfs.len(),
            image::VENDOR_MAX
        ));
    }
    Ok(Vendor {
        sqfs,
        tree,
        lib_entries,
        bootconfig_entries,
        stripped,
        voice: voice_info,
    })
}
