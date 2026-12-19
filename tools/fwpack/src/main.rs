//! dtt-fwpack vendor STOCK_FW.bin OUTDIR [--voice PACK.dttvoice]
//! dtt-fwpack misc --stock STOCK_FW.bin --file NAME=PATH… -o misc.img
//! dtt-fwpack pack --stock STOCK_FW.bin --slot slot.img --vendor vendor.sqfs [--misc misc.img] [--packtime YYYYMMDDhhmmss] -o FW_DR2800.bin
//! dtt-fwpack check FW_DR2800.bin

use fwpack::{image, lfs, vendor};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::{Command, ExitCode};

const USAGE: &str = "usage:
  dtt-fwpack vendor STOCK_FW.bin OUTDIR [--voice PACK.dttvoice]
      build OUTDIR/vendor.sqfs (the stock customer cut down to what cardv needs, + .vendor/)
      from the owner's stock image;
      --voice adds PACK as the built-in voice pack, /customer/.dtt/voice/en.dttvoice
  dtt-fwpack misc --stock STOCK_FW.bin --file NAME=PATH [--file NAME=PATH]… -o misc.img
      build a MISC littlefs image: the stock image's MISC files, each NAME replaced by PATH
      (NAME must be one of them, e.g. boot0_480x854.jpg, the power-on logo)
  dtt-fwpack pack --stock STOCK_FW.bin --slot slot.img --vendor vendor.sqfs [--misc misc.img] [--packtime N] -o OUT.bin
      build an SD update image: stock kernel -> KERNEL+RECOVERY, slot.img -> rootfs,
      misc.img -> MISC (only with --misc), vendor -> customer
  dtt-fwpack check IMAGE.bin
      parse an image, verify its MYMD5 trailer and that it writes only KERNEL, RECOVERY, rootfs,
      MISC (a littlefs image with config.ini and its boot logo), customer";

fn read(p: &str) -> Result<Vec<u8>, String> {
    std::fs::read(p).map_err(|e| format!("{p}: {e}"))
}

fn sha256(b: &[u8]) -> String {
    image::hex_lower(&Sha256::digest(b))
}

/// Load a stock image and check it is one U-Boot will take.
fn stock(path: &str) -> Result<(Vec<u8>, image::Parsed), String> {
    let img = read(path)?;
    let p = image::parse(&img)?;
    image::check_trailer(&img)?;
    if p.flash != "spinand" {
        return Err(format!("flash type {:?}, expected spinand", p.flash));
    }
    Ok((img, p))
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let st = cmd.status().map_err(|e| format!("{cmd:?}: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("{cmd:?} failed: {st}"))
    }
}

fn cmd_vendor(src: &str, out: &str, voice: Option<&str>) -> Result<(), String> {
    let (img, p) = stock(src)?;
    // Check the pack before any work, so a bad one fails fast.
    let voice = match voice {
        Some(path) => {
            let b = read(path)?;
            vendor::check_voice(&b).map_err(|e| format!("{path}: {e}"))?;
            Some(b)
        }
        None => None,
    };
    let out = Path::new(out);
    let tree = out.join("tree");
    if tree.exists() {
        return Err(format!("{} exists; use an empty OUTDIR", tree.display()));
    }
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let cust = out.join("customer.es");
    std::fs::write(&cust, image::payload(&img, &p, "customer.es")?).map_err(|e| e.to_string())?;
    run(Command::new("unsquashfs")
        .arg("-q")
        .arg("-n")
        .arg("-d")
        .arg(&tree)
        .arg(&cust))?;
    std::fs::remove_file(&cust).ok();
    let v = tree.join(".vendor");
    if v.exists() {
        return Err("the stock customer already has a .vendor directory".into());
    }
    if std::fs::symlink_metadata(tree.join(vendor::DTT_DIR)).is_ok() {
        return Err("the stock customer already has a .dtt directory".into());
    }
    let rootfs = vendor::read_cpio_gz(image::payload(&img, &p, "rootfs.es")?)?;
    let nlib = vendor::extract_subtree(&rootfs, "lib", &v.join("lib"))?;
    let nbc = vendor::extract_subtree(&rootfs, "bootconfig", &v.join("bootconfig"))?;
    vendor::extract_file(&rootfs, "bin/lfs", &v.join("bin/lfs"))?;
    let rcs = rootfs
        .iter()
        .find(|e| e.path.trim_start_matches("./") == "etc/init.d/rcS")
        .map(|e| String::from_utf8_lossy(&e.data).to_string())
        .ok_or("no /etc/init.d/rcS in the stock rootfs")?;
    let misc = vendor::misc_mount_from_rcs(&rcs)?;
    let demo = std::fs::read_to_string(v.join("bootconfig/demo.sh"))
        .map_err(|e| format!("demo.sh: {e}"))?;
    vendor::write_exec(
        &v.join("bringup.sh"),
        &vendor::bringup_from_demo(&demo, &misc)?,
    )?;
    let apkap = std::fs::read_to_string(tree.join("wifi/ApkAp.sh"))
        .map_err(|e| format!("ApkAp.sh: {e}"))?;
    vendor::write_exec(
        &v.join("wifi-driver.sh"),
        &vendor::wifi_driver_from_apkap(&apkap)?,
    )?;
    // After the two scripts: they are generated from files the strip removes.
    let mut stripped = vendor::strip_customer(&tree)?;
    stripped.extend(vendor::strip_bootconfig(&v.join("bootconfig"))?);
    std::fs::write(
        v.join("SOURCE"),
        format!(
            "stock image sha256 {}\nPackTime {}\n",
            sha256(&img),
            p.packtime
        ),
    )
    .map_err(|e| e.to_string())?;
    let voice = match &voice {
        Some(b) => Some((vendor::add_voice(&tree, b)?, b.len())),
        None => None,
    };
    let sq = out.join("vendor.sqfs");
    let _ = std::fs::remove_file(&sq);
    run(Command::new("mksquashfs")
        .arg(&tree)
        .arg(&sq)
        .args([
            "-comp",
            "xz",
            "-b",
            "131072",
            "-noappend",
            "-all-root",
            "-no-xattrs",
        ])
        .args(["-mkfs-time", "0", "-quiet"]))?;
    let n = std::fs::metadata(&sq).map_err(|e| e.to_string())?.len() as usize;
    println!(
        "vendor image: {} ({n} bytes, max {:#x})",
        sq.display(),
        image::VENDOR_MAX
    );
    println!("  from PackTime {} sha256 {}", p.packtime, sha256(&img));
    println!(
        "  .vendor/lib {nlib} entries, .vendor/bootconfig {nbc} entries, bringup.sh, wifi-driver.sh"
    );
    let freed: u64 = stripped.iter().map(|s| s.bytes).sum();
    println!(
        "  left out of the stock content: {} entries, {freed} bytes unpacked",
        stripped.len()
    );
    for s in &stripped {
        println!("    {:>9}  {}", s.bytes, s.path);
    }
    println!(
        "  blanked the watermark: {}",
        vendor::BLANK_BMPS
            .join(", ")
            .replace("bin/", "bootconfig/bin/")
    );
    match &voice {
        Some((v, len)) => println!(
            "  {}: {:?} ({}) {} clips, {len} bytes, sha256 {}",
            vendor::VOICE_PATH,
            v.header.label,
            v.header.language,
            v.header.clips.len(),
            v.id
        ),
        None => println!("  no built-in voice pack (no {})", vendor::VOICE_PATH),
    }
    if n > image::VENDOR_MAX {
        return Err(format!(
            "vendor image {n:#x} bytes is over {:#x}",
            image::VENDOR_MAX
        ));
    }
    Ok(())
}

/// UTC now as YYYYMMDDhhmmss (civil-from-days, no time crate needed).
fn packtime_now() -> String {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (s.div_euclid(86400), s.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn cmd_misc(args: &[String]) -> Result<(), String> {
    let get = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
            .ok_or_else(|| format!("missing {k}\n{USAGE}"))
    };
    let (simg, sp) = stock(&get("--stock")?)?;
    let out = get("-o")?;
    let mut files = lfs::read(image::payload(&simg, &sp, "misc.es")?)
        .map_err(|e| format!("stock MISC: {e}"))?;
    let mut replaced = Vec::new();
    for w in args.windows(2).filter(|w| w[0] == "--file") {
        let (name, path) = w[1]
            .split_once('=')
            .ok_or_else(|| format!("--file wants NAME=PATH, got {:?}", w[1]))?;
        if !files.contains_key(name) {
            return Err(format!(
                "{name} is not a stock MISC file ({})",
                files.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        files.insert(name.to_string(), read(path)?);
        replaced.push(name.to_string());
    }
    if replaced.is_empty() {
        return Err(format!("no --file given\n{USAGE}"));
    }
    let img = lfs::build(&files)?;
    image::check_misc(&img)?;
    if lfs::read(&img)? != files {
        return Err("MISC image does not read back identically".into());
    }
    std::fs::write(&out, &img).map_err(|e| format!("{out}: {e}"))?;
    println!(
        "{out}: {} bytes, littlefs {} blocks of {:#x}, sha256 {}",
        img.len(),
        img.len() / lfs::BLOCK,
        lfs::BLOCK,
        sha256(&img)
    );
    for (n, d) in &files {
        let from = if replaced.contains(n) {
            "ours "
        } else {
            "stock"
        };
        println!("  {from} {n:20} {:7} bytes  sha256 {}", d.len(), sha256(d));
    }
    Ok(())
}

fn cmd_check(path: &str) -> Result<(), String> {
    let img = read(path)?;
    let p = image::parse(&img)?;
    let (md5, n) = image::check_trailer(&img)?;
    println!(
        "{path}: PackTime {}, flash {}, {} bytes, sha256 {}",
        p.packtime,
        p.flash,
        img.len(),
        sha256(&img)
    );
    println!("trailer ok: MYMD5={md5} FILE_SIZE={n}");
    for s in &p.sections {
        println!(
            "  {:12} offset {:#09x} size {:#09x}",
            s.name, s.offset, s.size
        );
    }
    image::check_script(&p.script)?;
    println!(
        "script writes only {}: ok",
        image::ALLOWED_TARGETS.join(", ")
    );
    image::check_packtime(&p.script)?;
    println!(
        "script saves PackTime {} before saveenv: ok (the next power-on does not update again)",
        p.packtime
    );
    if let Ok(m) = image::payload(&img, &p, "misc.es") {
        image::check_misc(m)?;
        println!("MISC littlefs: ok, config.ini and its boot logo present");
        for (n, d) in lfs::read(m)? {
            println!("  {n:20} {:7} bytes  sha256 {}", d.len(), sha256(&d));
        }
    }
    Ok(())
}

fn cmd_pack(args: &[String]) -> Result<(), String> {
    let get = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let need = |k: &str| get(k).ok_or_else(|| format!("missing {k}\n{USAGE}"));
    let (simg, sp) = stock(&need("--stock")?)?;
    let kernel = image::payload(&simg, &sp, "kernel.es")?;
    let slot = read(&need("--slot")?)?;
    let vend = read(&need("--vendor")?)?;
    let misc = get("--misc").map(|p| read(&p)).transpose()?;
    let packtime = get("--packtime").unwrap_or_else(packtime_now);
    let out = need("-o")?;
    let img = image::pack(&image::Inputs {
        kernel,
        slot: &slot,
        vendor: &vend,
        misc: misc.as_deref(),
        packtime: &packtime,
    })?;
    // Read our own output back the way U-Boot would before writing it.
    let p = image::parse(&img)?;
    image::check_trailer(&img)?;
    image::check_script(&p.script)?;
    image::check_packtime(&p.script)?;
    let mut want: Vec<(&str, &[u8])> = vec![
        ("kernel.es", kernel),
        ("rootfs.es", &slot[..]),
        ("customer.es", &vend[..]),
    ];
    if let Some(m) = &misc {
        want.push(("misc.es", m));
    }
    for (name, want) in want {
        if image::payload(&img, &p, name)? != want {
            return Err(format!("{name} does not read back identically"));
        }
    }
    std::fs::write(&out, &img).map_err(|e| format!("{out}: {e}"))?;
    println!(
        "{out}: {} bytes, PackTime {packtime}, sha256 {}",
        img.len(),
        sha256(&img)
    );
    println!(
        "  kernel  {:#x} (stock PackTime {}) -> KERNEL, RECOVERY",
        kernel.len(),
        sp.packtime
    );
    println!("  slot    {:#x} -> rootfs (slot A)", slot.len());
    println!("  vendor  {:#x} -> customer", vend.len());
    match &misc {
        Some(m) => {
            println!(
                "  misc    {:#x} -> MISC (boot logo; stock firmware rewrites it too)",
                m.len()
            );
            println!("  never written: CIS, IPL*, UBOOT*, KEY_CUST, UBI, the partition table");
        }
        None => {
            println!("  never written: CIS, IPL*, UBOOT*, KEY_CUST, MISC, UBI, the partition table")
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let r = match a.first().map(String::as_str) {
        Some("vendor") if a.len() == 3 => cmd_vendor(&a[1], &a[2], None),
        Some("vendor") if a.len() == 5 && a[3] == "--voice" => {
            cmd_vendor(&a[1], &a[2], Some(&a[4]))
        }
        Some("misc") => cmd_misc(&a[1..]),
        Some("pack") => cmd_pack(&a[1..]),
        Some("check") if a.len() == 2 => cmd_check(&a[1]),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dtt-fwpack: {e}");
            ExitCode::FAILURE
        }
    }
}
