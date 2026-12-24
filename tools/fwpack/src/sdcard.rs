//! What the owner's site (os.dtechterminal.com, dash cam) puts on the SD card,
//! built in the browser from the owner's own stock file with this same code
//! (`tools/fwpack/web`, wasm). Nothing from the stock file leaves the owner's
//! computer (D9).
//!
//! - **Install or update DTT OS:** [`build_install`] makes `FW_DR2800.bin`
//!   exactly as `dtt-fwpack vendor`, `misc --file …` and `pack --misc` do: the
//!   stock kernel, our slot image, the stock MISC with our pictures, the vendor
//!   image. [`check_ours`] is the last check before it is written.
//! - **Put the 70mai software back:** the owner's own stock `FW_DR2800.bin`,
//!   unchanged, plus `FORCEUPD.txt` (PLAN §8), after [`identify_stock`].
//!
//! The image boots with 70mai's own boot command ([`BootEnv::Stock`]) and the media
//! heap of [`MEDIA_HEAP`]: the set-up the test camera runs. `tools/install` (the
//! `dtt-install` program) and the site build with this one function, so neither can
//! make an image with the A/B boot script, which has not run on a camera.
//!
//! Only stock images listed in [`KNOWN_STOCK`] are used; anything else is
//! refused with a message that says why.

use crate::bootenv::{self, BootEnv};
use crate::image::{self, Inputs, Parsed};
use crate::{lfs, vendor};
use std::collections::BTreeMap;

/// The update image's name on the card (U-Boot's `SdUpgradeImage`).
pub const CARD_IMAGE: &str = "FW_DR2800.bin";
/// Makes U-Boot install an image with the installed one's PackTime (PLAN §8).
pub const FORCE_FILE: &str = "FORCEUPD.txt";
/// Partitions no image from this crate may name. `check_script` already allows
/// only [`image::ALLOWED_TARGETS`]; this is a second, explicit refusal.
pub const NEVER_WRITTEN: [&str; 5] = ["IPL", "IPL_CUST", "UBOOT", "CIS", "KEY_CUST"];

/// The boot environment [`build_install`] writes, as `dtt-fwpack pack --boot-env` names it.
pub const BOOT_ENV: &str = "stock";
/// The media heap [`build_install`] sets, as `dtt-fwpack pack --mma-heap` takes it.
pub const MEDIA_HEAP: &str = "0x10000000";

/// A stock image this crate is tested with.
pub struct Known {
    pub version: &'static str,
    pub packtime: &'static str,
    pub sha256: &'static str,
}

/// Stock images DTT OS is built on (docs/research/a800s-firmware.md "Known
/// images"). 2.2.31ww is the one tested on the owner's camera; the 70mai app
/// offered the same file on 18 Dec 2026 (it calls it 2.3.31ww).
pub const KNOWN_STOCK: &[Known] = &[Known {
    version: "2.2.31ww",
    packtime: "20260204112820",
    sha256: "82f36778c2e80f1750edef8a31dd8f2bad3a89b8b0eeb9ae26d7579be677ef5c",
}];

/// PackTime of [`crate::synth`]'s synthetic stock image, accepted only by
/// builds with the `test-stock` feature (the site's page tests).
pub const SYNTH_PACKTIME: &str = "19700101000000";

/// What [`identify_stock`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockInfo {
    pub version: String,
    pub packtime: String,
    pub sha256: String,
    pub bytes: usize,
}

/// Checks that `img` is a stock update image U-Boot takes and one of
/// [`KNOWN_STOCK`]. The error says what the file is when it is not.
pub fn identify_stock(img: &[u8]) -> Result<(StockInfo, Parsed), String> {
    let p = image::parse(img).map_err(|_| {
        "this is not a 70mai A800S firmware file (FW_DR2800.bin): it has no update script"
            .to_string()
    })?;
    image::check_trailer(img).map_err(|e| {
        format!("this firmware file is damaged or incomplete ({e}); download it again")
    })?;
    if p.flash != "spinand" {
        return Err(format!(
            "this firmware file is for another camera (flash type {:?})",
            p.flash
        ));
    }
    let sha = image::sha256_hex(img);
    let info = |version: &str| StockInfo {
        version: version.into(),
        packtime: p.packtime.clone(),
        sha256: sha.clone(),
        bytes: img.len(),
    };
    if let Some(k) = KNOWN_STOCK.iter().find(|k| k.sha256 == sha) {
        return Ok((info(k.version), p));
    }
    if cfg!(feature = "test-stock") && p.packtime == SYNTH_PACKTIME {
        return Ok((info("synthetic test image"), p));
    }
    if p.script
        .contains(&format!("setenv PackTime {}", p.packtime))
    {
        return Err(
            "this is a DTT OS image, not the 70mai firmware: pick the 70mai file you downloaded"
                .into(),
        );
    }
    let known = KNOWN_STOCK
        .iter()
        .map(|k| format!("{} (PackTime {})", k.version, k.packtime))
        .collect::<Vec<_>>()
        .join(", ");
    if KNOWN_STOCK.iter().any(|k| k.packtime == p.packtime) {
        return Err(format!(
            "this file has the PackTime of a supported version but different content: it was changed \
             (a modified or custom build). Use the unmodified 70mai file. Supported: {known}"
        ));
    }
    Err(format!(
        "70mai firmware with PackTime {} is not one DTT OS has been tested with. Supported: {known}",
        p.packtime
    ))
}

/// An image the site may write as DTT OS: U-Boot takes it (trailer), its script
/// writes only [`image::ALLOWED_TARGETS`], never one of [`NEVER_WRITTEN`], it
/// resets the boot-slot environment for the slot A it writes ([`bootenv::check`]),
/// and it saves its own PackTime last.
pub fn check_ours(img: &[u8]) -> Result<Parsed, String> {
    let p = image::parse(img)?;
    image::check_trailer(img)?;
    image::check_script(&p.script)?;
    image::check_packtime(&p.script)?;
    bootenv::check(&p.script, img)?;
    for line in p.script.lines().map(str::trim) {
        // The boot-slot lines and block are compared byte for byte by bootenv::check; they
        // only read flash at boot, and `dtt_args` names every partition in its mtdparts.
        if line.starts_with('#') || line.starts_with('%') || bootenv::is_env_line(line) {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        if let Some(bad) = words
            .iter()
            .find(|w| NEVER_WRITTEN.contains(&w.trim_end_matches(|c: char| c.is_ascii_digit())))
        {
            return Err(format!("refused: the script names {bad}"));
        }
        if words.first() == Some(&"writecis") || words.first() == Some(&"mtdparts") {
            return Err(format!("refused script line: {line}"));
        }
    }
    Ok(p)
}

/// [`check_ours`], and the image leaves the boot set-up the test camera runs:
/// [`BOOT_ENV`] and [`MEDIA_HEAP`]. Every image made for an owner passes this.
pub fn check_install(img: &[u8]) -> Result<Parsed, String> {
    let p = check_ours(img)?;
    let (env, _) = bootenv::check(&p.script, img)?;
    if env.mode().name() != BOOT_ENV || env.heap() != Some(bootenv::parse_heap(MEDIA_HEAP)?) {
        return Err(format!(
            "refused: the image does not have the tested boot set-up \
             (--boot-env {BOOT_ENV} --mma-heap {MEDIA_HEAP})"
        ));
    }
    Ok(p)
}

/// UTC now as `YYYYMMDDhhmmss`, a fresh PackTime. Not for wasm (no clock there; the
/// page passes its own).
pub fn packtime_now() -> String {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Civil date from days since 1970-01-01, no time crate needed.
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

/// What [`build_install`] made.
pub struct Install {
    pub image: Vec<u8>,
    pub vendor_bytes: usize,
    pub misc_bytes: usize,
    pub stripped: usize,
    pub packtime: String,
    pub stock_packtime: String,
}

/// Builds the install image from the owner's stock image, our slot image and
/// our MISC pictures (names of stock MISC files, e.g. `boot0_480x854.jpg`), with
/// `packtime` (14 digits, different from the camera's; use a fresh one). The same steps as
/// `dtt-fwpack vendor` + `misc` + `pack --misc --boot-env stock --mma-heap 0x10000000`, in memory; `progress` gets the
/// vendor image's (bytes compressed, bytes in all). Does not check
/// [`KNOWN_STOCK`]: callers that take files from people call [`identify_stock`] first.
pub fn build_install(
    stock: &[u8],
    slot: &[u8],
    misc_files: &BTreeMap<String, Vec<u8>>,
    packtime: &str,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Install, String> {
    let p = image::open_stock(stock)?;
    let kernel = image::payload(stock, &p, "kernel.es")?;
    let (misc, _) = lfs::replace(image::payload(stock, &p, "misc.es")?, misc_files)?;
    let heap = bootenv::parse_heap(MEDIA_HEAP)?;
    let boot = BootEnv::Stock {
        bootargs: Some(bootenv::heap_bootargs(
            bootenv::stock_bootargs(&p.script)?,
            heap,
        )?),
    };
    let v = vendor::build(stock, &p, None, progress)?;
    let inputs = Inputs {
        kernel,
        slot,
        vendor: &v.sqfs,
        misc: Some(&misc),
        packtime,
        boot: &boot,
    };
    let img = image::pack(&inputs)?;
    image::verify_packed(&img, &inputs)?;
    check_install(&img)?;
    Ok(Install {
        vendor_bytes: v.sqfs.len(),
        misc_bytes: misc.len(),
        stripped: v.stripped.len(),
        packtime: packtime.into(),
        stock_packtime: p.packtime.clone(),
        image: img,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_damaged_stock_is_refused_with_a_reason() {
        let s = crate::synth::stock();
        let mut d = s.clone();
        d[0x5000] ^= 1;
        let e = identify_stock(&d).unwrap_err();
        assert!(e.contains("damaged"), "{e}");
        assert!(
            identify_stock(b"PK\x03\x04 zip")
                .unwrap_err()
                .contains("not a 70mai")
        );
        #[cfg(not(feature = "test-stock"))]
        assert!(
            identify_stock(&s)
                .unwrap_err()
                .contains("not one DTT OS has been tested with")
        );
    }

    #[test]
    fn our_own_image_is_not_taken_as_stock_and_passes_check_ours() {
        let s = crate::synth::stock();
        let out = build_install(
            &s,
            &crate::synth::slot(),
            &crate::synth::misc_pictures(),
            "20261219120000",
            &mut |_, _| {},
        )
        .unwrap();
        check_ours(&out.image).unwrap();
        check_install(&out.image).unwrap();
        let e = identify_stock(&out.image).unwrap_err();
        assert!(e.contains("DTT OS image"), "{e}");
        // and a stock image (which writes the boot chain) is never "ours"
        assert!(check_ours(&s).is_err());
    }

    /// The A/B boot script and 70mai's media heap are ours too, but not for an owner's card.
    #[test]
    fn only_the_tested_boot_setup_is_installed() {
        let s = crate::synth::stock();
        let p = image::open_stock(&s).unwrap();
        let v = vendor::build(&s, &p, None, &mut |_, _| {}).unwrap();
        let args = bootenv::stock_bootargs(&p.script).unwrap();
        let pack = |boot: &BootEnv| {
            image::pack(&Inputs {
                kernel: image::payload(&s, &p, "kernel.es").unwrap(),
                slot: &crate::synth::slot(),
                vendor: &v.sqfs,
                misc: None,
                packtime: "20261219120000",
                boot,
            })
            .unwrap()
        };
        let heap = |n| bootenv::heap_bootargs(args, n).unwrap();
        for boot in [
            BootEnv::Ab {
                dtt_args: bootenv::dtt_args(args).unwrap(),
            },
            BootEnv::Ab {
                dtt_args: bootenv::dtt_args(&heap(0x1000_0000)).unwrap(),
            },
            bootenv::STOCK,
            BootEnv::Stock {
                bootargs: Some(heap(bootenv::STOCK_HEAP)),
            },
        ] {
            let img = pack(&boot);
            check_ours(&img).unwrap();
            let e = check_install(&img).unwrap_err();
            assert!(e.contains("tested boot set-up"), "{e}");
        }
        check_install(&pack(&BootEnv::Stock {
            bootargs: Some(heap(0x1000_0000)),
        }))
        .unwrap();
    }
}
