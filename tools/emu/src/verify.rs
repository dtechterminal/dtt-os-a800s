//! `dtt-emu verify`: the first install of an SD image on the owner's flash,
//! step by step, with a check for each thing DTT OS expects. Writes a Markdown
//! report; every check is PASS or FAIL with the evidence under it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dtt_updater::env::EnvVars;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

use crate::nand::Nand;
use crate::qemu::{Launch, Qemu};
use crate::uboot::{Booted, SdCard, UBoot, Update};
use crate::{linux_cmdline, mtdparts, phase0};

pub struct Opts {
    pub backup: PathBuf,
    pub bad: Vec<u64>,
    pub image: PathBuf,
    pub kernel: PathBuf,
    pub work: PathBuf,
    pub qemu: PathBuf,
    pub verbose: bool,
    /// Emulate the watchdog. Off by default: cardv and zkgui cannot run without
    /// SigmaStar hardware, so the supervisor would let it reset the board after
    /// `critical_down_reset_s` (300 s) on every boot.
    pub watchdog: bool,
}

#[derive(Default)]
pub struct Report {
    pub(crate) out: String,
    pub pass: u32,
    pub fail: u32,
}

impl Report {
    pub(crate) fn section(&mut self, t: &str) {
        println!("\n== {t}");
        self.out.push_str(&format!("\n## {t}\n\n"));
    }
    pub(crate) fn check(&mut self, ok: bool, what: &str, detail: &str) -> bool {
        let tag = if ok { "PASS" } else { "FAIL" };
        if ok {
            self.pass += 1;
        } else {
            self.fail += 1;
        }
        println!("{tag}  {what}");
        if !ok && !detail.is_empty() {
            for l in detail.lines().take(12) {
                println!("      {l}");
            }
        }
        self.out.push_str(&format!("- **{tag}** {what}\n"));
        if !detail.trim().is_empty() {
            self.out.push_str(&format!(
                "\n  ```\n{}\n  ```\n\n",
                indent(detail.trim_end())
            ));
        }
        ok
    }
    pub(crate) fn note(&mut self, what: &str, detail: &str) {
        println!("info  {what}");
        self.out.push_str(&format!("- {what}\n"));
        if !detail.trim().is_empty() {
            self.out.push_str(&format!(
                "\n  ```\n{}\n  ```\n\n",
                indent(detail.trim_end())
            ));
        }
    }
}

fn indent(s: &str) -> String {
    s.lines()
        .map(|l| format!("  {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn env_diff(a: &EnvVars, b: &EnvVars) -> Vec<String> {
    let mut d = Vec::new();
    for (k, v) in b {
        match a.get(k) {
            None => d.push(format!("+ {k}={v}")),
            Some(o) if o != v => d.push(format!("~ {k}: {o} -> {v}")),
            _ => {}
        }
    }
    for k in a.keys() {
        if !b.contains_key(k) {
            d.push(format!("- {k}"));
        }
    }
    d
}

/// Region hashes of the whole flash by U-Boot partition, plus the area before
/// the first partition (CIS).
pub(crate) fn region_hashes(
    f: &Nand,
    parts: &[mtdparts::Part],
) -> Result<Vec<(String, String)>, String> {
    let mut v = vec![(
        "CIS".to_string(),
        sha(&f
            .read(0, parts[0].offset as usize)
            .map_err(|e| e.to_string())?),
    )];
    for p in parts {
        v.push((
            p.name.clone(),
            sha(&f
                .read(p.offset, p.size as usize)
                .map_err(|e| e.to_string())?),
        ));
    }
    Ok(v)
}

/// The newc cpio member names of a gzip stream (the initramfs U-Boot loaded).
pub(crate) fn cpio_names(gz: &[u8]) -> Result<Vec<String>, String> {
    use std::io::Read;
    let mut raw = Vec::new();
    GzDecoder::new(gz)
        .read_to_end(&mut raw)
        .map_err(|e| format!("gunzip: {e}"))?;
    let mut names = Vec::new();
    let mut i = 0;
    while raw.get(i..i + 6) == Some(b"070701") {
        let f = |j: usize| {
            usize::from_str_radix(
                std::str::from_utf8(&raw[i + 6 + 8 * j..i + 14 + 8 * j]).unwrap_or("0"),
                16,
            )
            .unwrap_or(0)
        };
        let (fs, ns) = (f(6), f(11));
        let n = String::from_utf8_lossy(&raw[i + 110..i + 110 + ns - 1]).to_string();
        i = (i + 110 + ns + 3) & !3;
        i = (i + fs + 3) & !3;
        if n == "TRAILER!!!" {
            break;
        }
        names.push(n);
    }
    Ok(names)
}

pub(crate) struct Boot {
    pub(crate) q: Qemu,
    pub(crate) booted: Booted,
}

pub(crate) fn power_on(
    o: &Opts,
    flash: &Path,
    n: u32,
    emu_shell: bool,
    r: &mut Report,
) -> Result<Option<Boot>, String> {
    let nandf = Nand::open(flash).map_err(|e| e.to_string())?;
    let mut ub = UBoot::power_on(&nandf)?;
    r.check(
        ub.env_ok,
        &format!("power-on {n}: U-Boot environment CRC valid"),
        "",
    );
    let booted = ub.boot()?;
    let log = ub.log.join("\n");
    let Some(b) = booted else {
        r.check(false, &format!("power-on {n}: U-Boot boots a kernel"), &log);
        return Ok(None);
    };
    r.check(
        true,
        &format!(
            "power-on {n}: bootm accepts the uImage from {} ({}, {} bytes, CRCs ok)",
            b.kernel_source, b.header.name, b.header.size
        ),
        &log,
    );
    let initrd = o.work.join(format!("initrd-{n}.img"));
    std::fs::write(&initrd, &b.initrd).map_err(|e| e.to_string())?;
    let mut cmdline = linux_cmdline(&b.bootargs, None, o.verbose);
    let shell_socket = emu_shell.then(|| o.work.join(format!("shell-{n}.sock")));
    if let Some(p) = &shell_socket {
        cmdline.push_str(" dtt_emu.shell=1");
        let _ = std::fs::remove_file(p);
    }
    r.note(
        &format!("power-on {n}: kernel command line (U-Boot bootargs + emulator options)"),
        &cmdline,
    );
    let q = Qemu::start(
        &Launch {
            qemu: o.qemu.clone(),
            kernel: o.kernel.clone(),
            initrd,
            flash: flash.to_path_buf(),
            cmdline,
            mem_mb: crate::qemu::GUEST_MEM_MB,
            watchdog: o.watchdog,
            shell_socket: shell_socket.clone(),
        },
        &o.work.join(format!("console-{n}.log")),
    )
    .map_err(|e| format!("qemu: {e}"))?;
    let mut q = q;
    if let Some(p) = &shell_socket {
        q.use_virtconsole(p, &o.work.join(format!("shell-{n}.log")))?;
    }
    Ok(Some(Boot { q, booted: b }))
}

/// A transcript line without the harness's output prefix (`@P<n>|`).
pub(crate) fn strip_marker(l: &str) -> &str {
    match l.strip_prefix("@P").and_then(|t| t.split_once('|')) {
        Some((n, rest)) if n.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => l,
    }
}

pub(crate) fn sh(q: &mut Qemu, cmd: &str) -> (i32, String) {
    q.sh(cmd, Duration::from_secs(400))
        .unwrap_or_else(|e| (-1, e))
}

/// Emulator-only: once the vendor bring-up has run (it raises NAND write
/// protection), stop the stock recorder and UI. They need SigmaStar hardware, so
/// under QEMU they crash-loop, and every cardv restart reruns the bring-up; that
/// saturates the emulated CPU and each console command then takes minutes. The
/// image is not changed; the report notes that these services were stopped.
fn park_hardware_services(q: &mut Qemu, r: &mut Report) {
    let ctl = "dtt-supervisor --config /etc/dtt/services.toml ctl";
    let (_, out) = sh(
        q,
        &format!(
            "i=0; while [ $i -lt 180 ] && ! dmesg | grep -q 'apk_nand_protect=2'; do sleep 1; i=$((i+1)); done; \
             echo waited=${{i}}s; {ctl} stop stock-ui 2>&1; {ctl} stop cardv 2>&1"
        ),
    );
    r.note(
        "emulator only: stopped stock-ui and cardv after the first bring-up (no SigmaStar hardware)",
        &out,
    );
}

/// One line of `/proc/mounts`.
#[derive(Debug, PartialEq)]
pub struct Mount {
    pub dev: String,
    pub fstype: String,
    pub opts: Vec<String>,
}

impl Mount {
    pub fn has(&self, opt: &str) -> bool {
        self.opts.iter().any(|o| o == opt)
    }
}

/// The mount on top at `point` in a `/proc/mounts` listing (the last line for it).
pub fn mount_at(mounts: &str, point: &str) -> Option<Mount> {
    mounts
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|f| f.len() >= 4 && f[1] == point)
        .map(|f| Mount {
            dev: f[0].to_string(),
            fstype: f[2].to_string(),
            opts: f[3].split(',').map(str::to_string).collect(),
        })
        .next_back()
}

/// A service's `state` in `dtt-supervisor ctl status` output (one JSON line).
pub fn service_state<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("\"name\":\"{name}\"");
    let at = status.find(&key)?;
    let obj_start = status[..at].rfind('{')?;
    let obj = &status[obj_start..obj_start + status[obj_start..].find('}')?];
    let v = obj.split("\"state\":\"").nth(1)?;
    v.split('"').next()
}

/// Where the vendor image keeps the built-in voice pack (camweb `BUILTIN_VOICE`).
const BUILTIN_VOICE: &str = "/customer/.dtt/voice/en.dttvoice";

pub fn run(o: &Opts) -> Result<Report, String> {
    let mut r = Report::default();
    std::fs::create_dir_all(&o.work).map_err(|e| e.to_string())?;
    let flash = o.work.join("flash.nand");
    let img = std::fs::read(&o.image).map_err(|e| format!("{}: {e}", o.image.display()))?;
    let parsed = fwpack::image::parse(&img)?;
    let payload = |n: &str| fwpack::image::payload(&img, &parsed, n).map(<[u8]>::to_vec);
    let (kernel, slot, vendor) = (
        payload("kernel.es")?,
        payload("rootfs.es")?,
        payload("customer.es")?,
    );

    r.section("1. The owner's flash, from the Phase 0 backup");
    let built = phase0::build(&o.backup, &flash, &o.bad)?;
    let f = Nand::open(&flash).map_err(|e| e.to_string())?;
    r.check(
        f.bad_blocks().map_err(|e| e.to_string())? == o.bad,
        &format!("flash file has the camera's bad blocks {:?}", o.bad),
        "",
    );
    let before = region_hashes(&f, &built.parts)?;

    r.section("2. SD-card update (U-Boot)");
    let mut ub = UBoot::power_on(&f)?;
    r.check(ub.env_ok, "environment CRC valid before the update", "");
    let env0 = ub.env.clone();
    let sd = SdCard {
        files: vec![("FW_DR2800.bin", &img[..])],
    };
    let res = ub.sd_update(&sd);
    let ulog = ub.log.join("\n");
    match &res {
        Ok(u) => r.check(
            *u == Update::Done,
            &format!(
                "update ran ({u:?}; image PackTime {} newer than the camera's {})",
                parsed.packtime,
                env0.get("PackTime").cloned().unwrap_or_default()
            ),
            &ulog,
        ),
        Err(e) => r.check(false, "update ran", &format!("{e}\n{ulog}")),
    };
    let want = [
        "erase KERNEL",
        "write KERNEL 0x215217",
        "erase RECOVERY",
        "write RECOVERY 0x215217",
        "erase rootfs",
    ];
    r.check(
        ub.writes
            .iter()
            .take(5)
            .map(String::as_str)
            .eq(want.iter().copied())
            && ub.writes.len() == 9
            && ub.writes.last().map(String::as_str) == Some("saveenv"),
        "flash writes: KERNEL, RECOVERY, rootfs, customer, then the environment",
        &ub.writes.join("\n"),
    );
    let env1 = ub.env.clone();
    let diff = env_diff(&env0, &env1);
    let only_expected = diff.iter().all(|l| {
        ["PackTime", "filesize", "initrd_size", "fileaddr"]
            .iter()
            .any(|k| l.starts_with(&format!("~ {k}:")) || l.starts_with(&format!("+ {k}=")))
    });
    r.check(only_expected, "environment: only PackTime, filesize and initrd_size change (bootcmd, bootargs, mtdparts kept)", &diff.join("\n"));
    drop(ub);
    let after = region_hashes(&f, &built.parts)?;
    let changed: Vec<&str> = before
        .iter()
        .zip(&after)
        .filter(|(a, b)| a.1 != b.1)
        .map(|(a, _)| a.0.as_str())
        .collect();
    r.check(
        changed == ["ENV0", "KERNEL", "RECOVERY", "rootfs", "customer"],
        "byte-identical after the update: CIS, IPL0, IPL_CUST0/1, UBOOT0/1, KEY_CUST, MISC, UBI",
        &format!("changed: {changed:?}"),
    );
    let part = |n: &str| built.parts.iter().find(|p| p.name == n).cloned().unwrap();
    for (name, want) in [
        ("KERNEL", &kernel),
        ("RECOVERY", &kernel),
        ("rootfs", &slot),
        ("customer", &vendor),
    ] {
        let p = part(name);
        let got = f
            .read_skip_bad(p.offset, p.offset + p.size, want.len())
            .map_err(|e| e.to_string())?;
        r.check(
            &got == want,
            &format!("{name} holds the image's payload ({} bytes)", want.len()),
            "",
        );
    }

    r.section("3. First boot: U-Boot (stock bootcmd)");
    let Some(mut b1) = power_on(o, &flash, 1, false, &mut r)? else {
        return Ok(r);
    };
    r.check(
        b1.booted.initrd_source == "rootfs" && b1.booted.initrd.starts_with(&slot),
        &format!(
            "initrd: {} bytes from rootfs, starts with our slot.img",
            b1.booted.initrd.len()
        ),
        &b1.booted.bootargs,
    );
    match cpio_names(&slot) {
        Ok(n) => {
            let need = [
                "init",
                "sbin/init",
                "etc/dtt/services.toml",
                "usr/bin/dtt-supervisor",
                "usr/bin/dtt-updater",
            ];
            let miss: Vec<_> = need.iter().filter(|x| !n.iter().any(|m| m == *x)).collect();
            r.check(
                miss.is_empty(),
                &format!(
                    "slot.img is a gzip cpio with {} entries, init and our services in it",
                    n.len()
                ),
                &format!("missing: {miss:?}"),
            );
        }
        Err(e) => {
            r.check(false, "slot.img is a gzip cpio", &e);
        }
    }

    r.section("4. First boot: Linux");
    let q = &mut b1.q;
    let up = q.attach_console(Duration::from_secs(300));
    if !r.check(
        up.is_ok(),
        "boots to the serial console",
        up.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        return Ok(r);
    }
    park_hardware_services(q, &mut r);
    let (_, mtd) = sh(q, "cat /proc/mtd");
    let names: Vec<&str> = mtd
        .lines()
        .skip(1)
        .filter_map(|l| l.split('"').nth(1))
        .collect();
    let uparts: Vec<&str> = built.parts.iter().map(|p| p.name.as_str()).collect();
    r.check(
        names == uparts,
        "Linux partitions are U-Boot's mtdparts (stock bootargs, no ROOTFS_B before arm)",
        &mtd,
    );
    let (_, mounts) = sh(q, "cat /proc/mounts");
    for (point, fstype, what) in [
        (
            "/customer",
            "squashfs",
            "vendor image mounted read-only from the customer partition",
        ),
        ("/config", "ubifs", "stock miservice volume at /config"),
        (
            "/misc",
            "fuse.lfs",
            "MISC (littlefs) at /misc through the stock lfs",
        ),
    ] {
        let ok = mounts.lines().any(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.get(1) == Some(&point) && f.get(2) == Some(&fstype)
        });
        r.check(ok, what, if ok { "" } else { &mounts });
    }
    // /data and /pkg: bind mounts of two directories of the one `dtt` volume.
    let bind_ok = |point: &str, noexec: bool| {
        mount_at(&mounts, point).is_some_and(|m| {
            m.dev == "ubi0:dtt"
                && m.fstype == "ubifs"
                && m.has("nosuid")
                && m.has("nodev")
                && m.has("noexec") == noexec
        })
    };
    r.check(
        bind_ok("/data", true),
        "/data: ubi0:dtt (ubifs), nosuid,nodev,noexec",
        &mounts,
    );
    r.check(
        bind_ok("/pkg", false),
        "/pkg: ubi0:dtt (ubifs), nosuid,nodev, exec allowed",
        &mounts,
    );
    let dtt_points: Vec<&str> = mounts
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.first() == Some(&"ubi0:dtt")).then(|| f.get(1).copied().unwrap_or(""))
        })
        .collect();
    r.check(
        dtt_points == ["/data", "/pkg"],
        "ubi0:dtt mounted only at /data and /pkg (no /run/dtt-vol left)",
        &format!("ubi0:dtt at {dtt_points:?}"),
    );
    let (_, ex) = sh(
        q,
        "for d in /data /pkg; do mkdir -p $d/.emu-exec && cp /bin/busybox $d/.emu-exec/busybox && $d/.emu-exec/busybox true; echo \"$d exit=$?\"; rm -rf $d/.emu-exec; done 2>&1",
    );
    r.check(
        ex.contains("/data exit=126") && ex.contains("/pkg exit=0"),
        "a program copied to /data does not run, one in /pkg does",
        &ex,
    );
    let (_, df) = sh(q, "df -k /data /pkg 2>&1");
    r.note("free space on /data and /pkg (shared)", &df);
    let (code, vol) = sh(q, "ubinfo -d 0 -N dtt 2>&1");
    let (_, names) = sh(q, "ubinfo -a 2>&1 | grep 'Name:'");
    let has_name = |n: &str| {
        names
            .lines()
            .any(|l| l.split_whitespace().last() == Some(n))
    };
    r.check(
        code == 0 && vol.contains("76 LEBs") && !has_name("data") && !has_name("pkg"),
        "UBI volume dtt, 76 LEBs; no separate data or pkg volume",
        &format!("{vol}\n{names}"),
    );
    let (_, ubi) = sh(
        q,
        "ubinfo -a 2>&1 | grep -E 'Volume ID|Name:|Size:|Amount of available logical eraseblocks|Count of bad'",
    );
    r.note("UBI volumes", &ubi);
    let (_, rcs) = sh(
        q,
        "dmesg | grep -iE 'ubi|nand|mtd' | grep -v 'dtt-emu: erase' | tail -60; ls /data /pkg 2>&1",
    );
    r.note("UBI kernel log and /data, /pkg", &rcs);
    let (_, devs) = sh(q, "ls -l /dev/mtd* /dev/apk_nand_protect 2>&1");
    let node = |n: &str| {
        devs.lines()
            .find(|l| l.ends_with(&format!(" /dev/{n}")) || l.ends_with(&format!(" {n}")))
            .map(str::to_string)
    };
    let forbidden_gone = ["mtd0", "mtd1", "mtd2", "mtd3", "mtd4", "mtd9"]
        .iter()
        .all(|n| node(n).is_none());
    r.check(
        forbidden_gone,
        "no writable node for IPL0, IPL_CUST0/1, UBOOT0/1, KEY_CUST (mtd-perms)",
        &devs,
    );
    r.check(
        node("mtd5").is_some(),
        "ENV0 node /dev/mtd5 kept for fw_setenv",
        &devs,
    );
    r.check(
        node("mtd8").is_some_and(|l| l.contains("mtdw")),
        "slot A (rootfs, mtd8) writable by group mtdw",
        &devs,
    );
    r.check(
        node("apk_nand_protect")
            .is_some_and(|l| l.starts_with("c-w--w----") || l.starts_with("crw--w----"))
            && node("apk_nand_protect").is_some_and(|l| l.contains("mtdw")),
        "/dev/apk_nand_protect: group mtdw may write it",
        &devs,
    );
    // Let the supervisor start everything (bring-up, cardv retries).
    let _ = sh(q, "sleep 45");
    let (_, st) = sh(
        q,
        "dtt-supervisor --config /etc/dtt/services.toml ctl status 2>&1",
    );
    r.note("supervisor status after 45 s", &st);
    let running: Vec<&str> = ["camweb", "netd", "updater"]
        .into_iter()
        .filter(|n| service_state(&st, n) == Some("running"))
        .collect();
    let console = q.transcript();
    let sigill = ["Illegal instruction", "Signal(4)", "Code(132)"]
        .iter()
        .any(|p| console.contains(p));
    r.check(
        running == ["camweb", "netd", "updater"] && !sigill,
        "our binaries (target-cpu=cortex-a7) run: camweb, netd, updater up, no SIGILL",
        &format!("running {running:?}, SIGILL seen: {sigill}"),
    );
    let (_, vf) = sh(
        q,
        &format!(
            "if [ -e {BUILTIN_VOICE} ]; then sha256sum {BUILTIN_VOICE}; else echo absent; fi 2>&1"
        ),
    );
    let voice_log: Vec<&str> = console.lines().filter(|l| l.contains("voice: ")).collect();
    let voice_log = voice_log.join("\n");
    if vf.trim() == "absent" {
        r.check(
            voice_log.contains(&format!("voice: no built-in pack at {BUILTIN_VOICE}"))
                && !voice_log.contains("voice: built-in pack "),
            "no built-in voice pack in the vendor image, and camweb reports none",
            &format!("{vf}\n{voice_log}"),
        );
    } else {
        let id = vf.split_whitespace().next().unwrap_or("");
        r.check(
            id.len() == 64
                && voice_log.contains(&format!(", {id}) at {BUILTIN_VOICE}"))
                && voice_log.contains("voice: built-in pack "),
            "camweb reports the vendor image's voice pack as the built-in pack",
            &format!("{vf}\n{voice_log}"),
        );
    }
    let (_, ps) = sh(q, "ps -o pid,user,args 2>/dev/null || ps");
    r.note("processes", &ps);
    let (_, prot) = sh(q, "dmesg | grep 'dtt-emu: apk_nand_protect'");
    r.check(
        prot.contains("apk_nand_protect=2"),
        "bring-up turns NAND write protection on (2)",
        &prot,
    );
    let (_, erases) = sh(
        q,
        "dmesg | grep 'dtt-emu: erase' | sed -r 's/.*dtt-emu: erase (eb=[0-9]+ mode=.) by ([^[]*).*/\\1 \\2/' | sort | uniq -c | sort -rn | head -30",
    );
    r.note(
        "erases during first boot (block, mode, process; counted)",
        &erases,
    );
    let (_, misc) = sh(
        q,
        "ls -la /misc 2>&1 | head -20; head -5 /misc/config.ini 2>&1",
    );
    r.note("/misc", &misc);
    let (_, bring) = sh(
        q,
        "ls -la /run/dtt 2>&1; dmesg | grep -iE 'insmod|module|vermagic|fuse' | tail -15",
    );
    r.note("bring-up traces", &bring);
    let (code, status) = sh(q, "dtt-updater status 2>&1");
    r.check(code == 0, "dtt-updater status", &status);

    r.section("5. dtt-updater arm (first switch to our boot script)");
    let customer = part("customer");
    let slot_b = 0x900000u64;
    let mtd_arm = built
        .parts
        .iter()
        .map(|p| {
            if p.name == "customer" {
                format!(
                    "{:#x}({}),{:#x}(ROOTFS_B)",
                    customer.size - slot_b,
                    p.name,
                    slot_b
                )
            } else if p.offset == built.parts[0].offset {
                format!("{:#x}@{:#x}({})", p.size, p.offset, p.name)
            } else if p.name == "UBI" {
                format!("-({})", p.name)
            } else {
                format!("{:#x}({})", p.size, p.name)
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    let arm = format!(
        "dtt-updater arm --slot-a-len {:#x} --slot-a-sha256 {} --mtdparts 'nand0:{mtd_arm}' 2>&1",
        slot.len(),
        sha(&slot)
    );
    let (code, out) = sh(q, &arm);
    let armed = r.check(code == 0, "arm succeeds", &format!("{arm}\n{out}"));
    let (_, perr) = sh(q, "dmesg | grep 'dtt-emu' | grep -v 'erase eb=' | tail -10");
    r.note("protection changes around arm", &perr);
    let (_, mark) = sh(
        q,
        "echo emu-$$ > /data/updater/emu-marker && sync && cat /data/updater/emu-marker",
    );
    let marker = mark.trim().to_string();

    r.section("6. Reboot (clean) and second boot");
    let _ = q.send_line("reboot");
    let st = q.wait_exit(Duration::from_secs(120));
    r.check(
        st.is_ok(),
        "reboot ends the first run",
        st.as_ref().err().map_or("", |e| e.as_str()),
    );
    drop(b1);
    let Some(mut b2) = power_on(o, &flash, 2, false, &mut r)? else {
        return Ok(r);
    };
    if armed {
        r.check(
            b2.booted.bootargs.contains("dtt.slot=a") && b2.booted.bootargs.contains("ROOTFS_B"),
            "U-Boot runs our boot script: slot A with our mtdparts",
            &b2.booted.bootargs,
        );
    } else {
        r.note(
            "not armed: U-Boot used the stock bootcmd again",
            &b2.booted.bootargs,
        );
    }
    let q = &mut b2.q;
    let up = q.attach_console(Duration::from_secs(300));
    if !r.check(
        up.is_ok(),
        "second boot reaches the console",
        up.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        return Ok(r);
    }
    park_hardware_services(q, &mut r);
    let (_, m2) = sh(q, "cat /data/updater/emu-marker 2>&1");
    r.check(
        !marker.is_empty() && m2.trim() == marker,
        "/data survives the reboot",
        &format!("wrote {marker:?}, read {:?}", m2.trim()),
    );
    if armed {
        let (_, mtd2) = sh(q, "cat /proc/mtd");
        r.check(
            mtd2.contains("\"ROOTFS_B\""),
            "slot B partition visible to Linux",
            &mtd2,
        );
        let (code, bc) = sh(q, "dtt-updater boot-check 2>&1");
        r.check(code == 0, "dtt-updater boot-check", &bc);
    }

    r.section("7. Power cut while writing /data, then third boot");
    let _ = sh(
        q,
        "(dd if=/dev/urandom of=/data/updater/emu-big bs=4096 count=2000 2>/dev/null; sync) &",
    );
    std::thread::sleep(Duration::from_secs(3));
    q.kill();
    drop(b2);
    let Some(mut b3) = power_on(o, &flash, 3, false, &mut r)? else {
        return Ok(r);
    };
    let q = &mut b3.q;
    let up = q.attach_console(Duration::from_secs(300));
    if r.check(
        up.is_ok(),
        "boots after the power cut",
        up.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        park_hardware_services(q, &mut r);
        let (_, m3) = sh(
            q,
            "grep -c ubifs /proc/mounts; cat /data/updater/emu-marker 2>&1; dmesg | grep -iE 'ubifs.*(recover|error|corrupt)' | head",
        );
        r.check(
            m3.contains(&marker),
            "/data mounts after the cut and keeps the earlier file",
            &m3,
        );
        let _ = q.send_line("poweroff");
        let _ = q.wait_exit(Duration::from_secs(60));
    }
    let report = o.work.join("report.md");
    let head = format!(
        "# dtt-emu verify\n\nImage `{}` (sha256 `{}`), kernel `{}`, flash from `{}`.\n\n**{} passed, {} failed.** Console logs: `console-N.log` next to this file.\n",
        o.image.display(),
        sha(&img),
        o.kernel.display(),
        o.backup.display(),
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

/// For `nand` bad block numbers from a string like "186,768".
pub fn parse_blocks(s: &str) -> Result<Vec<u64>, String> {
    s.split(',')
        .filter(|x| !x.is_empty())
        .map(|x| {
            x.trim()
                .parse()
                .map_err(|_| format!("bad block number {x:?}"))
        })
        .collect()
}
