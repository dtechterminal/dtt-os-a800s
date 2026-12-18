//! `dtt-emu stock`: the owner's flash exactly as it is, powered on with no SD
//! card, then a clean reboot and a second power-on. The baseline for `verify`:
//! what the unmodified stock firmware does in this emulator, so a failure under
//! our image can be told apart from a limit of the emulator.
//!
//! The stock inittab gives no console shell (it runs only `/etc/ui.sh`), so
//! the emulator kernel's preinit opens one (`dtt_emu.shell=1`). Nothing is
//! written to the flash by the harness; only the stock firmware writes to it.
//!
//! With `--image` (a stock-userland test image such as "stock + logger",
//! built with `dtt-fwpack pack`): U-Boot's SD update runs first, from a card
//! that stays in for both power-ons. Each power-on must then find the image
//! "current image is updated". If the image's rootfs carries the stock-boot
//! logger (`etc/init.d/dtt-stocklog`), its `dtt-log/stock-boot-<n>.txt` on the
//! card is checked after each boot.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::nand::Nand;
use crate::qemu::Qemu;
use crate::uboot::{SdCard, UBoot, Update};
use crate::verify::{
    self, Opts, Report, SD_CARD_SIZE, cpio_names, env_diff, power_on, region_hashes, sh,
};
use crate::{phase0, sd};

/// The stock-boot logger of the "stock + logger" test image.
const STOCKLOG: &str = "etc/init.d/dtt-stocklog";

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
    let what = if o.image.as_os_str().is_empty() {
        "unmodified, no SD card".to_string()
    } else {
        format!(
            "after U-Boot's SD update with `{}`, the card in for every power-on",
            o.image.display()
        )
    };
    let head = format!(
        "# dtt-emu stock\n\nThe owner's flash from `{}`, {what}. Kernel `{}`.\n\n**{} passed, {} failed.** Console logs: `console-N.log` next to this file.\n",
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
    drop(f);
    let sd = if o.image.as_os_str().is_empty() {
        None
    } else {
        r.section("1b. SD-card update (U-Boot) with the test image");
        Some(sd_update(o, flash, &built, r)?)
    };
    let card = sd.as_ref().map(|s| s.card.as_path());
    let f = Nand::open(flash).map_err(|e| e.to_string())?;
    let before = region_hashes(&f, &built.parts)?;
    drop(f);

    r.section("2. Power-on 1: U-Boot (the camera's own environment)");
    let Some(mut b1) = power_on(o, flash, 1, true, card, r)? else {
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
    let logger = names.iter().any(|n| n == STOCKLOG);
    if let Some(s) = &sd {
        r.check(
            b1.booted.initrd.starts_with(&s.rootfs),
            "initrd starts with the image's rootfs.es",
            "",
        );
        r.note(
            &format!("rootfs carries the stock-boot logger ({STOCKLOG})"),
            if logger { "yes" } else { "no" },
        );
    }

    r.section("3. First boot: Linux, stock userland");
    linux_checks(&mut b1.q, settle, r, 1, sd.is_some());
    let mut secrets = Vec::new();
    if sd.is_some() && logger {
        secrets = logger_checks(&mut b1.q, r, 1);
    }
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
    if let (Some(s), true) = (&sd, logger) {
        r.section("4b. The SD card after boot 1: the stock-boot logger's file");
        check_sd_log(s, &o.work, 1, &secrets, r)?;
    }

    r.section("5. Power-on 2 after the clean reboot");
    let Some(mut b2) = power_on(o, flash, 2, true, card, r)? else {
        return Ok(());
    };
    linux_checks(&mut b2.q, settle, r, 2, sd.is_some());
    if sd.is_some() && logger {
        secrets = logger_checks(&mut b2.q, r, 2);
    }
    let _ = sh(&mut b2.q, "sync");
    let _ = b2.q.send_line("poweroff");
    if b2.q.wait_exit(Duration::from_secs(60)).is_err() {
        b2.q.kill();
    }
    if let (Some(s), true) = (&sd, logger) {
        r.section("6. The SD card after boot 2");
        check_sd_log(s, &o.work, 2, &secrets, r)?;
    }
    Ok(())
}

/// The card the test image was installed from, which stays in.
struct Sd {
    card: PathBuf,
    rootfs: Vec<u8>,
    packtime: String,
}

/// Partitions an image of ours may write (fwpack `ALLOWED_TARGETS`) plus ENV0.
const UPDATE_MAY_CHANGE: [&str; 5] = ["ENV0", "KERNEL", "RECOVERY", "rootfs", "customer"];

/// U-Boot's SD update with `--image`, as in `verify` step 2: it must run, write
/// only KERNEL, RECOVERY, rootfs and customer, save its PackTime in ENV0, and
/// leave the boot chain, KEY_CUST, MISC and UBI byte-identical.
fn sd_update(o: &Opts, flash: &Path, built: &phase0::Built, r: &mut Report) -> Result<Sd, String> {
    let img = std::fs::read(&o.image).map_err(|e| format!("{}: {e}", o.image.display()))?;
    let p = fwpack::image::parse(&img)?;
    let card = o.work.join("sd.img");
    sd::create(&card, SD_CARD_SIZE, &[("FW_DR2800.bin", &img[..])])?;
    let on_card = sd::read_dir(&card, "")?
        .unwrap_or_default()
        .into_iter()
        .find(|(n, _)| n == "FW_DR2800.bin")
        .map(|(_, d)| d)
        .unwrap_or_default();
    r.check(
        on_card == img,
        &format!(
            "SD card ({} MiB FAT32) holds FW_DR2800.bin",
            SD_CARD_SIZE >> 20
        ),
        "",
    );
    let f = Nand::open(flash).map_err(|e| e.to_string())?;
    let before = region_hashes(&f, &built.parts)?;
    let mut ub = UBoot::power_on(&f)?;
    let env0 = ub.env.clone();
    let res = ub.sd_update(&SdCard {
        files: vec![("FW_DR2800.bin", &on_card[..])],
    });
    let ulog = ub.log.join("\n");
    match &res {
        Ok(u) => r.check(
            *u == Update::Done,
            &format!(
                "update ran without FORCEUPD.txt ({u:?}; image PackTime {} newer than the camera's {})",
                p.packtime,
                env0.get("PackTime").cloned().unwrap_or_default()
            ),
            &ulog,
        ),
        Err(e) => r.check(false, "update ran", &format!("{e}\n{ulog}")),
    };
    let allowed = |w: &str| {
        w == "saveenv"
            || w.split_whitespace().nth(1).is_some_and(|t| {
                fwpack::image::ALLOWED_TARGETS.contains(&t)
                    && (w.starts_with("erase ") || w.starts_with("write "))
            })
    };
    r.check(
        !ub.writes.is_empty()
            && ub.writes.iter().all(|w| allowed(w))
            && ub.writes.last().map(String::as_str) == Some("saveenv"),
        "flash writes: only KERNEL, RECOVERY, rootfs, customer, then the environment",
        &ub.writes.join("\n"),
    );
    let diff = env_diff(&env0, &ub.env);
    r.check(
        diff.iter().all(|l| {
            ["PackTime", "filesize", "initrd_size", "fileaddr"]
                .iter()
                .any(|k| l.starts_with(&format!("~ {k}:")) || l.starts_with(&format!("+ {k}=")))
        }),
        "environment: only PackTime, filesize and initrd_size change (bootcmd, bootargs, mtdparts kept)",
        &diff.join("\n"),
    );
    drop(ub);
    let saved = UBoot::power_on(&f)?
        .env
        .get("PackTime")
        .cloned()
        .unwrap_or_default();
    r.check(
        saved == p.packtime,
        &format!("ENV0 on flash records PackTime {}", p.packtime),
        &format!("ENV0 PackTime {saved:?}"),
    );
    let after = region_hashes(&f, &built.parts)?;
    let changed: Vec<&str> = before
        .iter()
        .zip(&after)
        .filter(|(a, b)| a.1 != b.1)
        .map(|(a, _)| a.0.as_str())
        .collect();
    r.check(
        changed.iter().all(|c| UPDATE_MAY_CHANGE.contains(c)),
        "byte-identical after the update: CIS, IPL0, IPL_CUST0/1, UBOOT0/1, KEY_CUST, MISC, UBI",
        &format!("changed: {changed:?}"),
    );
    let part = |n: &str| built.parts.iter().find(|q| q.name == n).cloned();
    let mut rootfs = Vec::new();
    for (sec, targets) in [
        ("kernel.es", &["KERNEL", "RECOVERY"][..]),
        ("rootfs.es", &["rootfs"][..]),
        ("customer.es", &["customer"][..]),
    ] {
        let want = fwpack::image::payload(&img, &p, sec)?;
        if sec == "rootfs.es" {
            rootfs = want.to_vec();
        }
        for t in targets {
            let q = part(t).ok_or_else(|| format!("no partition {t}"))?;
            let got = f
                .read_skip_bad(q.offset, q.offset + q.size, want.len())
                .map_err(|e| e.to_string())?;
            r.check(
                got == want,
                &format!("{t} holds the image's {sec} ({} bytes)", want.len()),
                "",
            );
        }
    }
    Ok(Sd {
        card,
        rootfs,
        packtime: p.packtime,
    })
}

/// While Linux runs: the logger is running and has the card mounted. Returns
/// the passphrases it redacts (read here only to check the log; never reported).
fn logger_checks(q: &mut Qemu, r: &mut Report, n: u32) -> Vec<String> {
    let (_, ps) = sh(q, "ps | grep '[d]tt-stocklog'");
    r.check(
        ps.contains("dtt-stocklog"),
        &format!("boot {n}: dtt-stocklog runs (started in the background by rcS)"),
        &ps,
    );
    let (_, m) = sh(q, "grep ' /var/dtt-stocklog/sd ' /proc/mounts");
    r.check(
        m.contains("vfat"),
        &format!("boot {n}: dtt-stocklog has the card (vdb1) mounted at /var/dtt-stocklog/sd"),
        &m,
    );
    let (_, sec) = sh(q, "cat /var/dtt-stocklog/secrets 2>/dev/null");
    sec.lines()
        .map(str::trim)
        .filter(|l| l.len() >= 8)
        .map(str::to_string)
        .collect()
}

/// `dtt-log/stock-boot-<n>.txt` on the card, read on the host with QEMU stopped.
fn check_sd_log(
    s: &Sd,
    work: &Path,
    n: u32,
    secrets: &[String],
    r: &mut Report,
) -> Result<(), String> {
    let files = sd::read_dir(&s.card, "dtt-log")?.unwrap_or_default();
    let dir = work.join("sdlog");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (name, data) in &files {
        std::fs::write(dir.join(name), data).map_err(|e| e.to_string())?;
    }
    let name = format!("stock-boot-{n}.txt");
    let names: Vec<&str> = files.iter().map(|(f, _)| f.as_str()).collect();
    let Some(log) = files
        .iter()
        .find(|(f, _)| *f == name)
        .map(|(_, d)| String::from_utf8_lossy(d).into_owned())
    else {
        r.check(
            false,
            &format!("card holds dtt-log/{name}"),
            &format!("dtt-log: {names:?}"),
        );
        return Ok(());
    };
    r.check(
        true,
        &format!(
            "card holds dtt-log/{name} ({} bytes; copied to sdlog/)",
            log.len()
        ),
        &format!("dtt-log: {names:?}"),
    );
    let sections = [
        "card /dev/vdb1 mounted",
        "=== start",
        "--- /proc/cmdline",
        "--- /proc/mtd",
        "--- /proc/mounts",
        "--- lsmod",
        "--- ps",
        "--- fw_printenv",
        "--- dmesg at start",
        "=== heartbeat",
        "--- dmesg (new)",
        "=== state",
    ];
    let missing: Vec<&str> = sections
        .iter()
        .copied()
        .filter(|p| !log.lines().any(|l| l.contains(p)))
        .collect();
    r.check(
        missing.is_empty(),
        "log: card found as vdb1; cmdline, mtd, mounts, lsmod, ps, fw_printenv, dmesg at start, heartbeats with new dmesg, periodic state",
        &format!("missing: {missing:?}"),
    );
    let want = format!("PackTime={}", s.packtime);
    r.check(
        log.lines().any(|l| l == want),
        &format!("log: fw_printenv shows {want} (the image's, saved by its script)"),
        &log.lines()
            .filter(|l| l.starts_with("PackTime=") || l.starts_with("forceupd="))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let beats: Vec<f64> = log
        .lines()
        .filter_map(|l| l.strip_prefix("=== heartbeat: uptime "))
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect();
    // Median gap between heartbeats that start before (or from) uptime 600.
    let median_gap = |late: bool| {
        let mut g: Vec<f64> = beats
            .windows(2)
            .filter(|w| (w[0] >= 600.0) == late)
            .map(|w| w[1] - w[0])
            .collect();
        g.sort_by(f64::total_cmp);
        g.get(g.len() / 2).copied()
    };
    let (em, lm) = (median_gap(false), median_gap(true));
    r.check(
        beats.len() >= 5
            && em.is_some_and(|m| (4.0..=7.0).contains(&m))
            && lm.is_none_or(|m| (29.0..=33.0).contains(&m)),
        &format!(
            "log: {} heartbeats, every {} s before uptime 600{}",
            beats.len(),
            em.map_or("?".into(), |m| format!("{m:.1}")),
            lm.map_or(" (the boot did not reach 600 s)".into(), |m| format!(
                ", every {m:.1} s after"
            ))
        ),
        &beats
            .iter()
            .map(|b| format!("{b:.1}"))
            .collect::<Vec<_>>()
            .join(" "),
    );
    let errs: Vec<&str> = log
        .lines()
        .skip_while(|l| !l.starts_with("--- dtt-stocklog stderr"))
        .take(20)
        .collect();
    r.note(
        "log: the logger's own stderr (empty is good)",
        &errs.join("\n"),
    );
    let leaked = secrets.iter().filter(|x| log.contains(x.as_str())).count();
    r.check(
        leaked == 0,
        &format!(
            "log: none of the {} passphrases the logger found (hostapd/wpa_supplicant, /config, fw_printenv) in it",
            secrets.len()
        ),
        &format!("{leaked} leaked"),
    );
    let excerpt: Vec<&str> = log.lines().take(8).collect();
    r.note(&format!("log: first lines of {name}"), &excerpt.join("\n"));
    Ok(())
}

/// Emulator-only, with `--image`: stock 2.2.31ww reboots the emulated board
/// about 25 s into every boot. Its UI authorization fails without the SigmaStar
/// hardware ("Ui auth error" on the console), and that happens with the unmodified
/// stock rootfs too. So cardv and zkgui are stopped (SIGSTOP) as soon as they
/// start, and the boot runs long enough to see the logger's schedule. The image
/// is not changed. On the camera they run.
const PARK: &str = "( while :; do for n in cardv zkgui; do for p in $(pidof $n); do \
    grep -qx \"$n $p\" /.emu-parked 2>/dev/null || { kill -STOP $p && echo \"$n $p\" >> /.emu-parked; }; \
    done; done; usleep 100000; done ) </dev/null >/dev/null 2>&1 &";

fn linux_checks(q: &mut Qemu, settle: Duration, r: &mut Report, n: u32, park: bool) {
    let up = q.attach_emu_shell(Duration::from_secs(300));
    if !r.check(
        up.is_ok(),
        &format!("boot {n}: the emulator's console shell answers"),
        up.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        return;
    }
    if park {
        let _ = sh(q, PARK);
        r.note(
            &format!("boot {n}: emulator only: cardv and zkgui are stopped (SIGSTOP) as soon as they start, or stock reboots the board at about 25 s (\"Ui auth error\" without SigmaStar hardware)"),
            "",
        );
    }
    // Let rcS and demo.sh run their course (module loads, mounts, cardv).
    let _ = sh(q, &format!("sleep {}", settle.as_secs()));
    if park {
        let (_, p) = sh(q, "cat /.emu-parked 2>&1");
        r.note(&format!("boot {n}: stopped by the emulator (name pid)"), &p);
    }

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
