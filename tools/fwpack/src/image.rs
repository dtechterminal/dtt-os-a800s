//! The A800S SD update image (`FW_DR2800.bin`): a U-Boot script, then the
//! payloads, then a `MYMD5` trailer. Layout taken from the stock 2.2.31ww image
//! (PackTime 20260204112820, docs/research/a800s-firmware.md):
//!
//! - `#PackTime <14 digits>,spinand` on the first line, then `# File Partition:`
//!   sections of U-Boot commands, ending with `% <- this is end of script symbol`;
//!   0xFF up to 0x4000.
//! - Payloads at 0x1000-aligned offsets, 0xFF between them.
//! - Right after the last payload: `12345678#PackTime <first 6 digits>`, then
//!   ` MYMD5=<md5 of every byte before this space> FILE_SIZE=<that length>\n`.

use md5::{Digest, Md5};

use crate::bootenv::{self, BootEnv};

pub const SCRIPT_AREA: usize = 0x4000;
pub const ALIGN: usize = 0x1000;
pub const LOAD_ADDR: &str = "0x21000000";
pub const END_OF_SCRIPT: &str = "% <- this is end of script symbol\n";

/// Limits from the owner's camera (docs/PHASE0.md Results, step 5) and the stock
/// `bootcmd` (`nand read.e … KERNEL 0x240000`, `… rootfs 0x780000`).
pub const KERNEL_MAX: usize = 0x240000;
pub const SLOT_MAX: usize = 0x780000;
/// The largest customer payload: stock 2.2.31ww's own, 0x2738000. U-Boot loads
/// every payload at 0x21000000 in one piece, and its stack starts at 0x23AE6ED0
/// with its heap above (U-Boot memory map, 2.2.31ww and 1.0.19ww). A 0x2C94000
/// payload ran over the stack: U-Boot crashed, reset, and re-ran the update at
/// every power-on without reaching the end of the script (19 Dec 2026).
/// customer itself is 0x3E00000; its last 9 MiB are kept free for slot B.
pub const VENDOR_MAX: usize = 0x2738000;
/// The MISC partition (littlefs: U-Boot's boot logo and update pictures, `config.ini`).
pub const MISC_MAX: usize = 0x480000;
/// Every `fatload` must end at or below this, about 900 KiB under U-Boot's stack.
pub const LOAD_END_MAX: u64 = 0x23A0_0000;

/// Partitions this tool may write. Everything else (CIS, IPL*, UBOOT*, ENV
/// layout, KEY_CUST, UBI) is never written by our images (PLAN §8). MISC only
/// when the image carries a `misc.es` (our boot logo, owner 19 Dec 2026): every
/// stock update rewrites MISC too, so stock firmware puts it back.
pub const ALLOWED_TARGETS: [&str; 5] = ["KERNEL", "RECOVERY", "rootfs", "MISC", "customer"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub offset: usize,
    pub size: usize,
}

#[derive(Debug)]
pub struct Parsed {
    pub packtime: String,
    pub flash: String,
    pub script: String,
    pub sections: Vec<Section>,
}

fn hex(s: &str) -> Option<usize> {
    usize::from_str_radix(s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?, 16).ok()
}

/// `0x…` or `0X…` hex, as U-Boot reads a length.
pub fn parse_hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?, 16).ok()
}

/// Parse the script area of an image.
pub fn parse(img: &[u8]) -> Result<Parsed, String> {
    let area = &img[..img.len().min(SCRIPT_AREA)];
    let end = find(area, END_OF_SCRIPT.as_bytes()).ok_or("no end-of-script marker")?;
    let script = std::str::from_utf8(&area[..end + END_OF_SCRIPT.len()])
        .map_err(|_| "script is not UTF-8")?
        .to_string();
    let first = script.lines().next().unwrap_or("");
    let (packtime, flash) = first
        .strip_prefix("#PackTime ")
        .and_then(|r| r.split_once(','))
        .ok_or("no '#PackTime …,…' header")?;
    let mut sections = Vec::new();
    let mut current: Option<String> = None;
    for line in script.lines() {
        if let Some(n) = line.strip_prefix("# File Partition: ") {
            current = Some(n.trim().to_string());
        } else if let Some(rest) = line.trim().strip_prefix("fatload mmc 0 ") {
            let f: Vec<&str> = rest.split_whitespace().collect();
            // ADDR $(SdUpgradeImage) SIZE OFFSET
            if f.len() == 4 && f[1] == "$(SdUpgradeImage)" {
                let (size, offset) = (hex(f[2]).ok_or("bad size")?, hex(f[3]).ok_or("bad offset")?);
                let name = current.clone().ok_or("fatload outside a section")?;
                sections.push(Section { name, offset, size });
            }
        }
    }
    Ok(Parsed {
        packtime: packtime.to_string(),
        flash: flash.to_string(),
        script,
        sections,
    })
}

pub fn payload<'a>(img: &'a [u8], p: &Parsed, name: &str) -> Result<&'a [u8], String> {
    let s = p
        .sections
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("no {name} section"))?;
    img.get(s.offset..s.offset + s.size)
        .ok_or_else(|| format!("{name} runs past the end of the image"))
}

/// Check the `MYMD5=… FILE_SIZE=…` trailer the way U-Boot does (plain MD5).
pub fn check_trailer(img: &[u8]) -> Result<(String, usize), String> {
    let i = rfind(img, b" MYMD5=").ok_or("no MYMD5 trailer")?;
    let t = std::str::from_utf8(&img[i + 1..]).map_err(|_| "trailer is not UTF-8")?;
    let md5 = t.get(6..38).ok_or("short MYMD5")?.to_string();
    let n: usize = t
        .get(38..)
        .and_then(|r| r.strip_prefix(" FILE_SIZE="))
        .map(|r| r.trim_end())
        .and_then(|r| r.parse().ok())
        .ok_or("bad FILE_SIZE")?;
    let got = hex_lower(&Md5::digest(img.get(..n).ok_or("FILE_SIZE past end")?));
    if got != md5 {
        return Err(format!(
            "MYMD5 {md5} but md5 of the first {n} bytes is {got}"
        ));
    }
    Ok((md5, n))
}

pub fn hex_lower(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    hex_lower(&Sha256::digest(b))
}

/// Parses a stock image and checks it is one U-Boot will take: the trailer, and
/// the `spinand` flash type in the header.
pub fn open_stock(img: &[u8]) -> Result<Parsed, String> {
    let p = parse(img)?;
    check_trailer(img)?;
    if p.flash != "spinand" {
        return Err(format!("flash type {:?}, expected spinand", p.flash));
    }
    Ok(p)
}

/// Reads a packed image back the way U-Boot would and checks every payload is
/// byte for byte the input: what `dtt-fwpack pack` and the site both do before
/// they write an image anywhere.
pub fn verify_packed(img: &[u8], i: &Inputs) -> Result<Parsed, String> {
    let p = parse(img)?;
    check_trailer(img)?;
    check_script(&p.script)?;
    check_packtime(&p.script)?;
    let (env, len) = bootenv::check(&p.script, img)?;
    if &env != i.boot || len != i.slot.len() as u64 {
        return Err("the boot-slot environment is not the one asked for".into());
    }
    let block = bootenv::env_block(i.boot, len);
    let mut want: Vec<(&str, &[u8])> = vec![
        ("kernel.es", i.kernel),
        ("rootfs.es", i.slot),
        ("customer.es", i.vendor),
    ];
    if let Some(m) = i.misc {
        want.push(("misc.es", m));
    }
    if let Some(b) = &block {
        want.push((bootenv::ENV_SECTION, b));
    }
    for (name, want) in want {
        if payload(img, &p, name)? != want {
            return Err(format!("{name} does not read back identically"));
        }
    }
    if p.sections.len() != want_len(i) {
        return Err("the image has sections it was not given".into());
    }
    Ok(p)
}

fn want_len(i: &Inputs) -> usize {
    3 + usize::from(i.misc.is_some()) + usize::from(i.boot.mode() == bootenv::Mode::Ab)
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

fn rfind(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).rposition(|w| w == n)
}

pub struct Inputs<'a> {
    /// Stock uImage (`kernel.es` of the stock image).
    pub kernel: &'a [u8],
    /// Our gzip cpio initramfs (`os/out/slot.img`).
    pub slot: &'a [u8],
    /// The owner-local vendor squashfs (`dtt-fwpack vendor`).
    pub vendor: &'a [u8],
    /// A littlefs image for MISC (`dtt-fwpack misc`), or `None` to leave MISC alone.
    pub misc: Option<&'a [u8]>,
    /// 14 digits, YYYYMMDDhhmmss. Must differ from the installed PackTime
    /// (U-Boot skips only an equal one; older is installed too), or
    /// FORCEUPD.txt must be on the card. Use a fresh one for every image.
    pub packtime: &'a str,
    /// What the script leaves in the U-Boot environment for the slots ([`bootenv`]).
    pub boot: &'a BootEnv,
}

fn check_inputs(i: &Inputs) -> Result<(), String> {
    if i.packtime.len() != 14 || !i.packtime.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("PackTime must be 14 digits, got {:?}", i.packtime));
    }
    if i.kernel.get(..4) != Some(&[0x27, 0x05, 0x19, 0x56]) {
        return Err("kernel is not a uImage (magic 27051956)".into());
    }
    if i.slot.get(..2) != Some(&[0x1f, 0x8b]) {
        return Err("slot image is not gzip (expected the gzip cpio slot.img)".into());
    }
    if i.vendor.get(..4) != Some(b"hsqs") {
        return Err("vendor image is not a squashfs".into());
    }
    if let Some(m) = i.misc {
        check_misc(m)?;
    }
    if let BootEnv::Ab { dtt_args } = i.boot {
        bootenv::check_dtt_args(dtt_args)?;
    }
    for (what, len, max) in [
        ("kernel", i.kernel.len(), KERNEL_MAX),
        ("slot image", i.slot.len(), SLOT_MAX),
        ("vendor image", i.vendor.len(), VENDOR_MAX),
        ("MISC image", i.misc.map_or(0, <[u8]>::len), MISC_MAX),
    ] {
        if len > max {
            return Err(format!("{what} is {len:#x} bytes, more than {max:#x}"));
        }
    }
    Ok(())
}

/// A MISC image must be littlefs our reader takes, with U-Boot's `config.ini` and the boot
/// logo it names (`m_sLogoFile0`) present.
pub fn check_misc(m: &[u8]) -> Result<(), String> {
    let files = crate::lfs::read(m).map_err(|e| format!("MISC image: {e}"))?;
    let ini = files
        .get("config.ini")
        .ok_or("MISC image has no config.ini (U-Boot's panel and logo settings)")?;
    let ini = String::from_utf8_lossy(ini);
    let logo = ini
        .lines()
        .find_map(|l| l.trim().strip_prefix("m_sLogoFile0"))
        .and_then(|r| r.trim().strip_prefix('='))
        .map(|r| r.split(['#', ';']).next().unwrap_or("").trim().to_string())
        .ok_or("MISC config.ini names no m_sLogoFile0")?;
    match files.get(&logo) {
        Some(j) if j.starts_with(&[0xff, 0xd8, 0xff]) => Ok(()),
        Some(_) => Err(format!("MISC {logo} is not a JPEG")),
        None => Err(format!(
            "MISC has no {logo}, the boot logo config.ini names"
        )),
    }
}

/// The script must write only the allowed partitions and never touch the boot
/// chain, KEY_CUST, MISC, UBI or the partition table (PLAN §8). Besides the
/// stock initrd variables it may set `PackTime`, only to the image's own
/// PackTime (the `#PackTime` header), and the boot-slot block, only in the shape
/// [`bootenv::script_lines`] writes it ([`bootenv::check_shape`]; with the image,
/// [`bootenv::check`] compares it byte for byte). No line is longer than
/// [`bootenv::LINE_MAX`] (U-Boot runs at most 511 bytes).
pub fn check_script(script: &str) -> Result<(), String> {
    let header = header_packtime(script);
    let mut env_lines = false;
    for line in script.lines() {
        if line.len() > bootenv::LINE_MAX {
            return Err(format!(
                "script line of {} bytes, longer than any U-Boot is known to take ({}): {line}",
                line.len(),
                bootenv::LINE_MAX
            ));
        }
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with('%') {
            continue;
        }
        if bootenv::is_env_line(l) {
            env_lines = true;
            continue;
        }
        let w: Vec<&str> = l.split_whitespace().collect();
        let ok = match w.as_slice() {
            ["fatload", "mmc", "0", addr, "$(SdUpgradeImage)", size, _] => {
                *addr == LOAD_ADDR && load_fits(size)
            }
            ["nand", "erase.part", t] => ALLOWED_TARGETS.contains(t),
            ["nand", "write.e", addr, t, _] => *addr == LOAD_ADDR && ALLOWED_TARGETS.contains(t),
            ["setenv", "initrd_high", "0x21000000"] => true,
            ["setenv", "initrd_size", "${filesize}"] => true,
            ["setenv", "initrd_block", "110"] => true,
            ["setenv", "PackTime", t] => Some(*t) == header,
            ["saveenv"] => true,
            _ => false,
        };
        if !ok {
            return Err(format!("refused script line: {l}"));
        }
    }
    if env_lines {
        bootenv::check_shape(script)?;
    }
    Ok(())
}

/// Whether a `fatload` of `size` bytes at LOAD_ADDR ends below U-Boot's stack.
fn load_fits(size: &str) -> bool {
    let start = u64::from_str_radix(LOAD_ADDR.trim_start_matches("0x"), 16).unwrap_or(u64::MAX);
    size.strip_prefix("0x")
        .and_then(|h| u64::from_str_radix(h, 16).ok())
        .is_some_and(|n| start.saturating_add(n) <= LOAD_END_MAX)
}

fn header_packtime(script: &str) -> Option<&str> {
    script
        .lines()
        .next()?
        .strip_prefix("#PackTime ")?
        .split_once(',')
        .map(|(t, _)| t)
}

/// The script must record its own PackTime in the environment it saves: the
/// last two commands are `setenv PackTime <header PackTime>` and `saveenv`.
/// U-Boot skips the update only when the card's PackTime equals the env's, so
/// without this a U-Boot that does not save PackTime itself (the owner's
/// modded 1.0.19ww, 19 Dec 2026) runs the same update again on every power-on.
pub fn check_packtime(script: &str) -> Result<(), String> {
    let t = header_packtime(script).ok_or("no '#PackTime …,…' header")?;
    let cmds: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('%'))
        .collect();
    let want = format!("setenv PackTime {t}");
    match cmds.as_slice() {
        [.., a, "saveenv"] if *a == want => Ok(()),
        _ => Err(format!(
            "script does not end with `{want}` then `saveenv`: the next power-on would update again"
        )),
    }
}

/// Build an SD update image that writes the stock kernel to KERNEL and RECOVERY,
/// our slot image to rootfs (slot A), the MISC image if given, and the vendor
/// image to customer (the stock order).
pub fn pack(i: &Inputs) -> Result<Vec<u8>, String> {
    check_inputs(i)?;
    let mut parts: Vec<(&str, &[u8])> = vec![("kernel.es", i.kernel), ("rootfs.es", i.slot)];
    if let Some(m) = i.misc {
        parts.push(("misc.es", m));
    }
    parts.push(("customer.es", i.vendor));
    let customer = parts.len() - 1;
    let block = bootenv::env_block(i.boot, i.slot.len() as u64);
    if let Some(b) = &block {
        parts.push((bootenv::ENV_SECTION, b));
    }
    let mut offsets = Vec::new();
    let mut off = SCRIPT_AREA;
    for (_, d) in &parts {
        offsets.push(off);
        off = (off + d.len()).next_multiple_of(ALIGN);
    }
    let end = off;
    let load = |n: usize, k: usize| {
        format!(
            "fatload mmc 0 {LOAD_ADDR} $(SdUpgradeImage) {:#x} {:#x}\n",
            parts[n].1.len(),
            offsets[k]
        )
    };
    let mut s = format!("#PackTime {},spinand\n", i.packtime);
    s += "# File Partition: kernel.es\n";
    s += &load(0, 0);
    for t in ["KERNEL", "RECOVERY"] {
        s += &format!(
            "nand erase.part {t}\nnand write.e {LOAD_ADDR} {t} {:#X}\n",
            i.kernel.len()
        );
    }
    s += "# File Partition: rootfs.es\n";
    s += &load(1, 1);
    s += &format!(
        "nand erase.part rootfs\nnand write.e {LOAD_ADDR} rootfs {:#X}\n",
        i.slot.len()
    );
    s += "setenv initrd_high 0x21000000\nsetenv initrd_size ${filesize}\nsetenv initrd_block 110\n";
    if let Some(m) = i.misc {
        s += "# File Partition: misc.es\n";
        s += &load(2, 2);
        s += &format!(
            "nand erase.part MISC\nnand write.e {LOAD_ADDR} MISC {:#X}\n",
            m.len()
        );
    }
    s += "# File Partition: customer.es\n";
    s += &load(customer, customer);
    s += &format!(
        "nand erase.part customer\nnand write.e {LOAD_ADDR} customer {:#X}\n",
        i.vendor.len()
    );
    // The boot-slot environment for the slot A just written (bootenv), then
    // PackTime explicitly, right before saveenv: stock U-Boot has a
    // `setenv PackTime %s` of its own, but where it applies it is unknown, and
    // the owner's camera updated again on the next power-on without this.
    let block_offset = if block.is_some() {
        offsets[parts.len() - 1]
    } else {
        0
    };
    s += &bootenv::script_lines(i.boot, i.slot.len() as u64, block_offset);
    s += &format!("setenv PackTime {}\nsaveenv\n", i.packtime);
    s += END_OF_SCRIPT;
    check_script(&s)?;
    check_packtime(&s)?;
    if s.len() > SCRIPT_AREA {
        return Err("script longer than the script area".into());
    }

    let mut img = vec![0xFFu8; end];
    img[..s.len()].copy_from_slice(s.as_bytes());
    for ((_, d), o) in parts.iter().zip(&offsets) {
        img[*o..*o + d.len()].copy_from_slice(d);
    }
    img.extend_from_slice(format!("12345678#PackTime {}", &i.packtime[..6]).as_bytes());
    let n = img.len();
    let md5 = hex_lower(&Md5::digest(&img));
    img.extend_from_slice(format!(" MYMD5={md5} FILE_SIZE={n}\n").as_bytes());
    bootenv::check(&s, &img)?;
    Ok(img)
}
