//! dtt-fwpack vendor STOCK_FW.bin OUTDIR [--voice PACK.dttvoice]
//! dtt-fwpack misc --stock STOCK_FW.bin --file NAME=PATH… -o misc.img
//! dtt-fwpack pack --stock STOCK_FW.bin --slot slot.img --vendor vendor.sqfs [--misc misc.img] [--packtime YYYYMMDDhhmmss] [--boot-env ab|stock] [--mma-heap stock|0xSIZE] -o FW_DR2800.bin
//! dtt-fwpack check FW_DR2800.bin

use fwpack::bootenv::{self, BootEnv};
use fwpack::{image, lfs, sdcard, vendor};
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "usage:
  dtt-fwpack vendor STOCK_FW.bin OUTDIR [--voice PACK.dttvoice]
      build OUTDIR/vendor.sqfs (the stock customer cut down to what cardv needs, + .vendor/)
      from the owner's stock image;
      --voice adds PACK as the built-in voice pack, /customer/.dtt/voice/en.dttvoice
  dtt-fwpack misc --stock STOCK_FW.bin --file NAME=PATH [--file NAME=PATH]… -o misc.img
      build a MISC littlefs image: the stock image's MISC files, each NAME replaced by PATH
      (NAME must be one of them, e.g. boot0_480x854.jpg, the power-on logo)
  dtt-fwpack pack --stock STOCK_FW.bin --slot slot.img --vendor vendor.sqfs [--misc misc.img] [--packtime N]
                  [--boot-env ab|stock] [--mma-heap stock|0xSIZE] -o OUT.bin
      build an SD update image: stock kernel -> KERNEL+RECOVERY, slot.img -> rootfs,
      misc.img -> MISC (only with --misc), vendor -> customer; the environment then boots that
      slot A: --boot-env ab (default) with the A/B boot script, armed; stock: 70mai's bootcmd,
      not armed (recovery when the A/B script does not come up);
      --mma-heap sets the media heap the kernel keeps for the camera pipeline (70mai: 0x17E9C000,
      `stock`); Linux gets the rest of the 512 MiB. Stock mode then sets bootargs as 70mai's
      script does, with that size; without it bootargs is kept
  dtt-fwpack check IMAGE.bin
      parse an image, verify its MYMD5 trailer and that it writes only KERNEL, RECOVERY, rootfs,
      MISC (a littlefs image with config.ini and its boot logo), customer, and resets the
      boot-slot environment (bootcmd, dtt_*) for the slot A it writes";

fn read(p: &str) -> Result<Vec<u8>, String> {
    std::fs::read(p).map_err(|e| format!("{p}: {e}"))
}

fn sha256(b: &[u8]) -> String {
    image::sha256_hex(b)
}

/// Load a stock image and check it is one U-Boot will take; say whether it is
/// one the site accepts (`sdcard::KNOWN_STOCK`). The CLI also takes other images.
fn stock(path: &str) -> Result<(Vec<u8>, image::Parsed), String> {
    let img = read(path)?;
    let p = image::open_stock(&img)?;
    match sdcard::identify_stock(&img) {
        Ok((s, _)) => eprintln!(
            "stock image: {} (PackTime {}), a supported version",
            s.version, s.packtime
        ),
        Err(e) => eprintln!(
            "stock image: PackTime {}: {e} (the site refuses it; this tool goes on)",
            p.packtime
        ),
    }
    Ok((img, p))
}

fn cmd_vendor(src: &str, out: &str, voice: Option<&str>) -> Result<(), String> {
    let voice = voice
        .map(|path| read(path).map(|b| (path, b)))
        .transpose()?;
    #[cfg(feature = "voice")]
    if let Some((path, b)) = &voice {
        // Check the pack before any work, so a bad one fails fast.
        vendor::check_voice(b).map_err(|e| format!("{path}: {e}"))?;
    }
    let (img, p) = stock(src)?;
    let out = Path::new(out);
    let tree_dir = out.join("tree");
    if tree_dir.exists() {
        return Err(format!(
            "{} exists; use an empty OUTDIR",
            tree_dir.display()
        ));
    }
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let v = vendor::build(
        &img,
        &p,
        voice.as_ref().map(|(_, b)| &b[..]),
        &mut |_, _| {},
    )?;
    // The unpacked tree, for inspection only (vendor.sqfs is built from memory).
    v.tree.write_to(&tree_dir)?;
    let sq = out.join("vendor.sqfs");
    std::fs::write(&sq, &v.sqfs).map_err(|e| format!("{}: {e}", sq.display()))?;
    let n = v.sqfs.len();
    println!(
        "vendor image: {} ({n} bytes, max {:#x}, sha256 {})",
        sq.display(),
        image::VENDOR_MAX,
        sha256(&v.sqfs)
    );
    println!("  from PackTime {} sha256 {}", p.packtime, sha256(&img));
    println!(
        "  .vendor/lib {} entries, .vendor/bootconfig {} entries, bringup.sh, wifi-driver.sh",
        v.lib_entries, v.bootconfig_entries
    );
    let freed: u64 = v.stripped.iter().map(|s| s.bytes).sum();
    println!(
        "  left out of the stock content: {} entries, {freed} bytes unpacked",
        v.stripped.len()
    );
    for s in &v.stripped {
        println!("    {:>9}  {}", s.bytes, s.path);
    }
    println!(
        "  watermark: bootconfig/bin/{{{}}} link to {}/",
        vendor::WATERMARKS.join(","),
        vendor::WATERMARK_DIR
    );
    match &v.voice {
        Some((label, lang, clips, len, id)) => println!(
            "  {}: {label:?} ({lang}) {clips} clips, {len} bytes, sha256 {id}",
            vendor::VOICE_PATH
        ),
        None => println!("  no built-in voice pack (no {})", vendor::VOICE_PATH),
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
    let mut replace = std::collections::BTreeMap::new();
    for w in args.windows(2).filter(|w| w[0] == "--file") {
        let (name, path) = w[1]
            .split_once('=')
            .ok_or_else(|| format!("--file wants NAME=PATH, got {:?}", w[1]))?;
        replace.insert(name.to_string(), read(path)?);
    }
    if replace.is_empty() {
        return Err(format!("no --file given\n{USAGE}"));
    }
    let (img, files) = lfs::replace(image::payload(&simg, &sp, "misc.es")?, &replace)?;
    std::fs::write(&out, &img).map_err(|e| format!("{out}: {e}"))?;
    println!(
        "{out}: {} bytes, littlefs {} blocks of {:#x}, sha256 {}",
        img.len(),
        img.len() / lfs::BLOCK,
        lfs::BLOCK,
        sha256(&img)
    );
    for (n, d) in &files {
        let from = if replace.contains_key(n) {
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
    let (env, len) = bootenv::check(&p.script, &img)?;
    print_boot_env(&env, len, "script sets");
    let ((line, token, args), _) = bootenv::limits(&p.script, &env, len);
    println!(
        "U-Boot limits: ok (longest script line {line}, longest boot command or expanded token {token}, of {}; kernel command line {}{})",
        fwpack::uboot::TOKEN_MAX,
        if args > 0 {
            format!("{args} of {}", fwpack::uboot::VENDOR_BOOTARGS_MAX)
        } else {
            "70mai's".into()
        },
        if args > 0 {
            ", with the largest slot"
        } else {
            ""
        }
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

/// What the image leaves in the environment, as `fw_printenv` will show it.
fn print_boot_env(env: &BootEnv, len: u64, what: &str) {
    match env.mode() {
        bootenv::Mode::Ab => println!(
            "{what} the boot-slot environment: ok (A/B boot script, armed; slot A confirmed, {len:#x} bytes, no trial)"
        ),
        bootenv::Mode::Stock => println!(
            "{what} the boot-slot environment: ok (70mai's bootcmd, not armed; slot A, {len:#x} bytes, no trial)"
        ),
    }
    for (k, v) in bootenv::vars(env, len) {
        if k.starts_with("dtt_t_") || k.starts_with("dtt_boot_") {
            continue;
        }
        match v {
            Some(v) => println!("  {k}={v}"),
            None => println!("  {k} (deleted)"),
        }
    }
    if env.mode() == bootenv::Mode::Ab {
        println!(
            "  dtt_boot_a, dtt_boot_b, dtt_t_, dtt_t_a1..3, dtt_t_b1..3 as `dtt-updater boot-script`"
        );
        println!(
            "  (set by `env import -t` of section {}; 70mai's bootcmd is set first, for if the import does not run)",
            bootenv::ENV_SECTION
        );
    }
    let sets_bootargs = matches!(env, BootEnv::Stock { bootargs: Some(_) });
    if let Some(h) = env.heap() {
        println!(
            "  media heap {h:#x} ({:.1} MiB; 70mai's {:#x}){}",
            h as f64 / 1048576.0,
            bootenv::STOCK_HEAP,
            if sets_bootargs {
                ", `$(mtdparts)` expanded by U-Boot"
            } else {
                ""
            }
        );
    }
    println!(
        "  kept: dtt_counter, dtt_floor, dtt_len_b, dtt_b_bootargs, dtt_stock_bootcmd, {}mtdparts",
        if sets_bootargs { "" } else { "bootargs, " }
    );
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
    let mode = match get("--boot-env") {
        None => bootenv::Mode::Ab,
        Some(m) => bootenv::Mode::parse(&m)
            .ok_or_else(|| format!("--boot-env ab|stock, got {m:?}\n{USAGE}"))?,
    };
    let boot = match mode {
        bootenv::Mode::Ab => BootEnv::Ab {
            dtt_args: bootenv::dtt_args(bootenv::stock_bootargs(&sp.script)?)?,
        },
        bootenv::Mode::Stock => BootEnv::Stock { bootargs: None },
    };
    let boot = match get("--mma-heap")
        .map(|h| bootenv::parse_heap(&h))
        .transpose()?
    {
        None => boot,
        Some(size) => {
            let a = bootenv::heap_bootargs(bootenv::stock_bootargs(&sp.script)?, size)?;
            match boot {
                BootEnv::Ab { .. } => BootEnv::Ab {
                    dtt_args: bootenv::dtt_args(&a)?,
                },
                BootEnv::Stock { .. } => BootEnv::Stock { bootargs: Some(a) },
            }
        }
    };
    let out = need("-o")?;
    let img = image::pack(&image::Inputs {
        kernel,
        slot: &slot,
        vendor: &vend,
        misc: misc.as_deref(),
        packtime: &packtime,
        boot: &boot,
    })?;
    // Read our own output back the way U-Boot would before writing it.
    image::verify_packed(
        &img,
        &image::Inputs {
            kernel,
            slot: &slot,
            vendor: &vend,
            misc: misc.as_deref(),
            packtime: &packtime,
            boot: &boot,
        },
    )?;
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
    print_boot_env(&boot, slot.len() as u64, "  ");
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
