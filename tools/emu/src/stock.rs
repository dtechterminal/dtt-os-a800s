//! `dtt-emu stock`: the owner's flash exactly as it is, powered on with no SD
//! card, then a clean reboot and a second power-on. The baseline for `verify`:
//! what the unmodified stock firmware does in this emulator, so a failure under
//! our image can be told apart from a limit of the emulator.
//!
//! The stock inittab gives no console shell (it runs only `/etc/ui.sh`), so
//! the emulator kernel's preinit opens one (`dtt_emu.shell=1`). Nothing is
//! written to the flash by the harness; only the stock firmware writes to it.

use std::path::Path;
use std::time::Duration;

use crate::nand::Nand;
use crate::phase0;
use crate::qemu::Qemu;
use crate::verify::{self, Opts, Report, cpio_names, power_on, region_hashes, sh};

/// Partitions the stock firmware must not change by booting.
const BOOT_CHAIN: [&str; 10] = [
    "CIS",
    "IPL0",
    "IPL_CUST0",
    "IPL_CUST1",
    "UBOOT0",
    "UBOOT1",
    "ENV0",
    "KERNEL",
    "RECOVERY",
    "rootfs",
];

pub fn run(o: &Opts, settle: Duration) -> Result<Report, String> {
    let mut r = Report::default();
    std::fs::create_dir_all(&o.work).map_err(|e| e.to_string())?;
    let flash = o.work.join("flash.nand");
    let res = steps(o, settle, &flash, &mut r);
    if let Err(e) = &res {
        r.check(false, "run completed", e);
    }
    let report = o.work.join("report.md");
    let head = format!(
        "# dtt-emu stock\n\nThe owner's flash from `{}`, unmodified, no SD card. Kernel `{}`.\n\n**{} passed, {} failed.** Console logs: `console-N.log` next to this file.\n",
        o.backup.display(),
        o.kernel.display(),
        r.pass,
        r.fail
    );
    std::fs::write(&report, format!("{head}{}", r.out)).map_err(|e| e.to_string())?;
    println!(
        "\n{} passed, {} failed. Report: {}",
        r.pass,
        r.fail,
        report.display()
    );
    Ok(r)
}

fn steps(o: &Opts, settle: Duration, flash: &Path, r: &mut Report) -> Result<(), String> {
    r.section("1. The owner's flash, from the Phase 0 backup");
    let built = phase0::build(&o.backup, flash, &o.bad)?;
    let f = Nand::open(flash).map_err(|e| e.to_string())?;
    r.check(
        f.bad_blocks().map_err(|e| e.to_string())? == o.bad,
        &format!("flash file has the camera's bad blocks {:?}", o.bad),
        "",
    );
    let before = region_hashes(&f, &built.parts)?;
    drop(f);

    r.section("2. Power-on 1: U-Boot (the camera's own environment)");
    let Some(mut b1) = power_on(o, flash, 1, true, None, r)? else {
        return Ok(());
    };
    let names = cpio_names(&b1.booted.initrd).unwrap_or_default();
    r.check(
        b1.booted.initrd_source == "rootfs"
            && names.iter().any(|n| n == "init")
            && names.iter().any(|n| n == "etc/inittab"),
        &format!(
            "initrd: {} bytes from rootfs, a gzip cpio with init and etc/inittab ({} entries)",
            b1.booted.initrd.len(),
            names.len()
        ),
        &b1.booted.bootargs,
    );

    r.section("3. First boot: Linux, stock userland");
    linux_checks(&mut b1.q, settle, r, 1);
    let _ = sh(&mut b1.q, "sync");
    let _ = b1.q.send_line("reboot");
    let down = b1.q.wait_exit(Duration::from_secs(90));
    if !r.check(
        down.is_ok(),
        "`reboot` ends the first run",
        down.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        b1.q.kill();
    }
    drop(b1);

    r.section("4. What booting stock wrote to the flash");
    let f = Nand::open(flash).map_err(|e| e.to_string())?;
    let after = region_hashes(&f, &built.parts)?;
    drop(f);
    let changed: Vec<&str> = before
        .iter()
        .zip(&after)
        .filter(|(a, b)| a.1 != b.1)
        .map(|(a, _)| a.0.as_str())
        .collect();
    r.check(
        !changed.iter().any(|c| BOOT_CHAIN.contains(c)),
        "boot chain, environment, kernels and rootfs untouched by a stock boot",
        &format!("changed: {changed:?}"),
    );
    r.note("partitions the stock boot changed", &format!("{changed:?}"));

    r.section("5. Power-on 2 after the clean reboot");
    let Some(mut b2) = power_on(o, flash, 2, true, None, r)? else {
        return Ok(());
    };
    linux_checks(&mut b2.q, settle, r, 2);
    let _ = b2.q.send_line("poweroff");
    if b2.q.wait_exit(Duration::from_secs(60)).is_err() {
        b2.q.kill();
    }
    Ok(())
}

fn linux_checks(q: &mut Qemu, settle: Duration, r: &mut Report, n: u32) {
    let up = q.attach_emu_shell(Duration::from_secs(300));
    if !r.check(
        up.is_ok(),
        &format!("boot {n}: the emulator's console shell answers"),
        up.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        return;
    }
    // Let rcS and demo.sh run their course (module loads, mounts, cardv).
    let _ = sh(q, &format!("sleep {}", settle.as_secs()));

    let (_, mtd) = sh(q, "cat /proc/mtd");
    let (_, cmd) = sh(q, "cat /proc/cmdline");
    let want: Vec<String> = cmd
        .split_whitespace()
        .find_map(|t| t.strip_prefix("mtdparts="))
        .and_then(|m| crate::mtdparts::parse(m, 128 << 20).ok())
        .map(|(_, p)| p.into_iter().map(|p| p.name).collect())
        .unwrap_or_default();
    let got: Vec<String> = mtd
        .lines()
        .skip(1)
        .filter_map(|l| l.split('"').nth(1).map(str::to_string))
        .collect();
    r.check(
        !want.is_empty() && got == want,
        &format!("boot {n}: Linux partitions are U-Boot's mtdparts"),
        &mtd,
    );

    let (_, mounts) = sh(q, "cat /proc/mounts");
    for (point, fstype, what) in [
        ("/customer", "squashfs", "customer squashfs at /customer"),
        ("/config", "ubifs", "miservice volume at /config"),
        ("/misc", "fuse.lfs", "MISC (littlefs) at /misc through lfs"),
    ] {
        let ok = mounts.lines().any(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.get(1) == Some(&point) && f.get(2) == Some(&fstype)
        });
        r.check(
            ok,
            &format!("boot {n}: {what}"),
            if ok { "" } else { &mounts },
        );
    }
    r.note(&format!("boot {n}: mounts"), &mounts);
    let (_, ubi) = sh(
        q,
        "for v in /sys/class/ubi/ubi0_*; do echo \"volume $(cat $v/name): $(cat $v/reserved_ebs) LEBs\"; done; \\
         echo \"free LEBs: $(cat /sys/class/ubi/ubi0/avail_eraseblocks), bad PEBs: $(cat /sys/class/ubi/ubi0/bad_peb_count)\"",
    );
    r.note(&format!("boot {n}: UBI volumes"), &ubi);
    let (_, ps) = sh(q, "ps 2>&1 | grep -v ' \\[' ");
    r.note(
        &format!("boot {n}: processes (kernel threads left out)"),
        &ps,
    );
    let (_, ls) = sh(q, "ls -la /misc 2>&1 | head -30");
    r.note(&format!("boot {n}: /misc"), &ls);
    let (_, erases) = sh(
        q,
        "dmesg | grep 'dtt-emu: erase' | sed -r 's/.*dtt-emu: erase (eb=[0-9]+) mode=. by ([^[]*).*/\\1 \\2/' | sort | uniq -c | sort -rn | head -40",
    );
    r.note(
        &format!("boot {n}: erases (block, process; counted)"),
        &erases,
    );
    let (_, prot) = sh(q, "dmesg | grep 'apk_nand_protect=' | head");
    r.note(
        &format!(
            "boot {n}: writes to /dev/apk_nand_protect (the emulator always offers one; the installed 1.0.19ww kernel has none)"
        ),
        &prot,
    );
    let log = q.transcript();
    let mut errs: Vec<(usize, String)> = Vec::new();
    for l in log.lines().map(str::trim) {
        let l = verify::strip_marker(l);
        if l.is_empty()
            || ![
                "not found",
                "can't",
                "cannot",
                "failed",
                "No such",
                "error",
                "Error",
            ]
            .iter()
            .any(|k| l.contains(k))
        {
            continue;
        }
        let key = l.replace(char::is_numeric, "#");
        match errs.iter_mut().find(|(_, k)| *k == key) {
            Some(e) => e.0 += 1,
            None => errs.push((1, key)),
        }
    }
    errs.sort_by_key(|a| std::cmp::Reverse(a.0));
    r.note(
        &format!(
            "boot {n}: console errors (digits as #, counted; most are the SigmaStar hardware and 4.9.84 modules the emulator lacks)"
        ),
        &errs
            .iter()
            .take(40)
            .map(|(c, l)| format!("{c:5} {l}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
}
