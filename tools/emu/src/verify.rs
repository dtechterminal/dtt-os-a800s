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
use crate::{SD_GUEST_DEVS, linux_cmdline, mtdparts, phase0, sd};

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

pub(crate) fn env_diff(a: &EnvVars, b: &EnvVars) -> Vec<String> {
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

/// Kernel arguments with the media heap of `size`, the rest as it is.
fn with_heap(args: &str, size: u64) -> String {
    let heap = fwpack::bootenv::HEAP_PREFIX;
    args.split(' ')
        .map(|w| match w.starts_with(heap) {
            true => format!("{heap}0x{size:X}"),
            false => w.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What an SD install may change in the environment: PackTime and the stock initrd
/// variables, and the boot-slot variables (fwpack `bootenv`), each set to exactly the value
/// the image's script writes. mtdparts is kept, and so is bootargs, except for the media heap
/// size when the script sets one (`fwpack pack --mma-heap`). Returns (ok, what the image
/// leaves, the differences).
pub fn sd_env_check(
    env0: &EnvVars,
    env1: &EnvVars,
    script: &str,
    img: &[u8],
) -> (bool, String, String) {
    let diff = env_diff(env0, env1);
    let (env, len) = match fwpack::bootenv::check(script, img) {
        Ok(x) => x,
        Err(e) => return (false, "no boot-slot environment".into(), e),
    };
    let mut vars = fwpack::bootenv::vars(&env, len);
    // The script's bootargs as U-Boot stores them, and what they may change.
    let parts = env0.get("mtdparts").map_or("", String::as_str);
    let mut heap = String::new();
    if let Some((_, Some(a))) = vars.iter_mut().find(|(k, _)| k == "bootargs") {
        *a = a.replace("$(mtdparts)", parts);
        let size = env.heap().unwrap_or_default();
        let old = env0.get("bootargs").map_or("", String::as_str);
        if with_heap(old, size) != *a {
            return (
                false,
                "bootargs that change more than the media heap".into(),
                diff.join("\n"),
            );
        }
        heap = format!(", media heap {size:#x}");
    }
    let stock = ["PackTime", "filesize", "initrd_size", "fileaddr"];
    let key = |l: &str| -> String {
        l[2..]
            .split([':', '='])
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let ok = diff.iter().all(|l| {
        let k = key(l);
        stock.contains(&k.as_str()) || vars.iter().any(|(n, _)| *n == k)
    }) && vars.iter().all(|(k, v)| env1.get(k) == v.as_ref());
    let what = match env.mode() {
        fwpack::bootenv::Mode::Ab => {
            format!("A/B boot script, slot A ({len:#x} bytes) confirmed, no trial{heap}")
        }
        fwpack::bootenv::Mode::Stock => {
            format!("70mai's bootcmd (not armed), slot A ({len:#x} bytes), no trial{heap}")
        }
    };
    (ok, what, diff.join("\n"))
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

/// The files U-Boot's update check looks for on the card.
const SD_UPDATE_FILES: [&str; 3] = ["FW_DR2800.bin", "FORCEUPD.txt", "SKIPMD5.txt"];

/// A slot package to install in the third boot ([`SLOT_UPDATE`]).
#[derive(Debug, PartialEq, Eq)]
pub struct SlotUpdate {
    pub version: String,
    pub counter: u64,
    /// The slot image the package installs.
    pub size: usize,
    pub sha256: String,
}

/// The environment variable naming the package. It must be signed with a key the image under
/// test trusts, and have a higher counter.
const SLOT_UPDATE: &str = "DTT_EMU_UPDATE";
/// Its name on the card (8.3).
const SLOT_UPDATE_FILE: &str = "UPDATE.PKG";

/// What a package installs, from its manifest. The signature is the camera's to check.
pub fn slot_update(pkg: &[u8]) -> Result<SlotUpdate, String> {
    use dtt_updater::manifest::{Manifest, SLOT_COMPONENT};
    let len = pkg.get(8..12).ok_or("not a package")?;
    let len = u32::from_le_bytes(len.try_into().unwrap_or_default()) as usize;
    let json = pkg.get(12..12 + len).ok_or("truncated package")?;
    let m = Manifest::parse(json).map_err(|e| e.message)?;
    match &m.components[..] {
        [c] if c.name == SLOT_COMPONENT => Ok(SlotUpdate {
            version: m.version.clone(),
            counter: m.counter,
            size: c.size_bytes as usize,
            sha256: c.sha256.clone(),
        }),
        _ => Err("not a slot package".into()),
    }
}

/// The navigation add-on's program (`os/out/navd`), which no image holds, to try in the guest.
const NAVD: &str = "DTT_EMU_NAVD";
const NAVD_FILE: &str = "NAVD.BIN";

/// navd (navd/README.md): without the add-on a start says so and nothing runs; with its program
/// where the updater puts it ([`NAVD`]), it runs as its own user, on a socket for its group.
fn navigation_add_on(q: &mut Qemu, r: &mut Report, with_program: bool) {
    const CTL: &str = "dtt-supervisor --config /etc/dtt/services.toml ctl";
    let (_, out) = sh(
        q,
        &format!("ls /usr/bin/navd /pkg/a/bin/navd 2>&1; {CTL} start navd 2>&1; {CTL} status 2>&1"),
    );
    r.check(
        out.contains("not installed")
            && out.matches("No such file").count() == 2
            && service_state(&out, "navd") == Some("stopped"),
        "navigation is an add-on: not in the image, and a start answers `not installed`",
        &out,
    );
    if !with_program {
        return;
    }
    let (_, out) = sh(
        q,
        &format!(
            "mkdir -p /tmp/emu-sd /pkg/a/bin && mount -t vfat -o noatime /dev/vdb1 /tmp/emu-sd && \
             cp /tmp/emu-sd/{NAVD_FILE} /pkg/a/bin/navd && chmod 0755 /pkg/a/bin/navd; \
             umount /tmp/emu-sd; {CTL} start navd 2>&1; \
             i=0; while [ $i -lt 15 ] && [ ! -S /tmp/navd.sock ]; do sleep 1; i=$((i+1)); done; \
             ls -l /tmp/navd.sock 2>&1; ps -o user,args | grep '[/]navd --socket'; \
             for u in camweb speedcam netd; do \
             su -s /bin/sh $u -c '[ -w /tmp/navd.sock ]' && echo $u=yes || echo $u=no; done; \
             {CTL} status 2>&1"
        ),
    );
    let sock = out
        .lines()
        .find(|l| l.ends_with("/tmp/navd.sock"))
        .unwrap_or("");
    r.check(
        service_state(&out, "navd") == Some("running")
            && sock.starts_with("srw-rw----")
            && sock.contains(" navd ")
            && sock.contains(" dtt-nav ")
            && out.contains("/pkg/a/bin/navd --socket")
            && ["camweb=yes", "speedcam=yes", "netd=no"]
                .iter()
                .all(|w| out.contains(w)),
        "the add-on's program runs as navd; camweb and speedcam reach its socket, netd does not",
        &out,
    );
    let _ = sh(q, &format!("{CTL} stop navd; rm -f /pkg/a/bin/navd"));
}

/// In the running guest: the package staged as camweb stages it, then verified and installed by
/// the updater's own user, on the MTD devices.
fn install_slot_update(q: &mut Qemu, r: &mut Report, u: &SlotUpdate) {
    let pkg = "/run/dtt-update/emu.pkg";
    let (code, out) = sh(
        q,
        &format!(
            "dtt-supervisor --config /etc/dtt/services.toml ctl stop updater >/dev/null; \
             mkdir -p /tmp/emu-sd && mount -t vfat -o noatime /dev/vdb1 /tmp/emu-sd && \
             su -s /bin/sh camweb -c 'cp /tmp/emu-sd/{SLOT_UPDATE_FILE} {pkg}'; rc=$?; \
             umount /tmp/emu-sd; ls -l /run/dtt-update; free; (exit $rc)"
        ),
    );
    r.check(code == 0, "camweb's user stages the package in RAM", &out);
    let updater = |cmd: &str| format!("su -s /bin/sh updater -c 'dtt-updater {cmd}' 2>&1");
    let (code, out) = sh(q, &updater(&format!("verify {pkg}")));
    r.check(
        code == 0 && out.contains(&format!("\"version\":\"{}\"", u.version)),
        "the updater's user reads the package and accepts it",
        &out,
    );
    let (code, out) = sh(q, &updater(&format!("install {pkg} --no-reboot")));
    r.check(
        code == 0 && out.contains("\"trial_slot\":\"b\""),
        "slot install on /dev/mtdN: erase, write, read-back, trial armed",
        &out,
    );
    let (_, out) = sh(
        q,
        "[ -e /pkg/b/bin ] && echo kept || echo cleared; ls -lR /pkg",
    );
    r.check(
        out.starts_with("cleared"),
        "slot B's old service override is gone",
        &out,
    );
    let (_, out) = sh(
        q,
        &format!("{}; {}", updater("boot-check"), updater("status")),
    );
    r.check(
        out.contains("Normal") && out.contains("\"trial\":\"b3\""),
        "a boot check before the reboot leaves the trial armed",
        &out,
    );
}

/// U-Boot's update check at power-on, with the card in: an image already
/// installed must be found with the same PackTime, or the camera updates again on every
/// power-on (the loop the owner saw, 19 Dec 2026).
fn power_on_update_check(
    ub: &mut UBoot,
    card: &Path,
    n: u32,
    r: &mut Report,
) -> Result<(), String> {
    let files = sd::read_dir(card, "")?.unwrap_or_default();
    let on_card: Vec<(&str, &[u8])> = files
        .iter()
        .filter(|(f, _)| SD_UPDATE_FILES.iter().any(|w| w.eq_ignore_ascii_case(f)))
        .map(|(f, d)| (f.as_str(), &d[..]))
        .collect();
    let env_pt = ub.env.get("PackTime").cloned().unwrap_or_default();
    let card_pt = on_card
        .iter()
        .find(|(f, _)| f.eq_ignore_ascii_case("FW_DR2800.bin"))
        .and_then(|(_, d)| fwpack::image::parse(d).ok())
        .map(|p| p.packtime)
        .unwrap_or_default();
    let names: Vec<&str> = on_card.iter().map(|(f, _)| *f).collect();
    let log0 = ub.log.len();
    let res = ub.sd_update(&SdCard { files: on_card });
    let ulog = ub.log[log0..].join("\n");
    let what = format!("card {names:?}, card PackTime {card_pt}, env PackTime {env_pt}");
    match res {
        Ok(Update::SamePackTime) => r.check(
            true,
            &format!("power-on {n}: U-Boot with the card in: \"current image is updated, return!\" (no update loop)"),
            &format!("{what}\n{ulog}"),
        ),
        Ok(Update::Done) => r.check(
            false,
            &format!("power-on {n}: U-Boot with the card in: does not install the same image again"),
            &format!("{what}\nthe update ran again: the update loop\n{ulog}"),
        ),
        Ok(u) => {
            r.note(&format!("power-on {n}: U-Boot card check: {u:?}"), &what);
            true
        }
        Err(e) => r.check(false, &format!("power-on {n}: U-Boot card check"), &format!("{what}\n{e}")),
    };
    Ok(())
}

pub(crate) fn power_on(
    o: &Opts,
    flash: &Path,
    n: u32,
    emu_shell: bool,
    card: Option<&Path>,
    r: &mut Report,
) -> Result<Option<Boot>, String> {
    power_on_with(o, flash, n, emu_shell, card, " dtt_emu.recorder=cardv", r)
}

/// [`power_on`] with more for the guest's command line (guest/preinit), in place of the option
/// that has the image run cardv.
fn power_on_with(
    o: &Opts,
    flash: &Path,
    n: u32,
    emu_shell: bool,
    card: Option<&Path>,
    options: &str,
    r: &mut Report,
) -> Result<Option<Boot>, String> {
    let nandf = Nand::open(flash).map_err(|e| e.to_string())?;
    let mut ub = UBoot::power_on(&nandf)?;
    r.check(
        ub.env_ok,
        &format!("power-on {n}: U-Boot environment CRC valid"),
        "",
    );
    if let Some(c) = card {
        power_on_update_check(&mut ub, c, n, r)?;
    }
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
    if card.is_some() {
        cmdline.push_str(&format!(" dtt.sdlog={SD_GUEST_DEVS}"));
    }
    cmdline.push_str(options);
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
            sd: card.map(Path::to_path_buf),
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
/// A debug image (`DTT_DEBUG_SDLOG=1`) is parked the same way: the stock cardv of the current
/// vendor image no longer crashes early (exit 139) but runs until its own UI authorization check
/// reboots the emulated board, about 27 s in, so waiting for its exit broke every later check
/// (lab9, lab16a). Its SD boot log still shows what cardv printed and how it ended (stopped).
///
/// With `boot_tiers`, cardv is stopped only once camweb has started, so this checks the
/// fallback of the normal order: camweb's first start comes after cardv's (`after`) and waits
/// for `/tmp/cardv_rec` (cardv's first clip) or the 20 s fallback (supervisor/README.md "Boot
/// tiers"). cardv cannot record under QEMU, as on a camera without a card. The third boot
/// checks the other case: cardv stopped before camweb's first start.
fn park_hardware_services(q: &mut Qemu, r: &mut Report, debug_sdlog: bool, boot_tiers: bool) {
    let ctl = "dtt-supervisor --config /etc/dtt/services.toml ctl";
    let (_, waited) = sh(
        q,
        "i=0; while [ $i -lt 180 ] && ! dmesg | grep -q 'apk_nand_protect=2'; do sleep 1; i=$((i+1)); done; \
         echo waited=${i}s",
    );
    if boot_tiers {
        let t0 = std::time::Instant::now();
        let mut st = String::new();
        while t0.elapsed() < Duration::from_secs(120) {
            st = sh(q, &format!("{ctl} status 2>&1")).1;
            if service_state(&st, "camweb") == Some("running") {
                break;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        let (_, rec) = sh(q, "[ -e /tmp/cardv_rec ] && echo present || echo absent");
        // A debug image sends the supervisor's messages to the SD log, not the console.
        let fallback = debug_sdlog
            || q.transcript()
                .contains("dtt-supervisor: camweb: no /tmp/cardv_rec after 20 s, starting anyway");
        r.check(
            service_state(&st, "camweb") == Some("running")
                && service_state(&st, "cardv") == Some("running")
                && rec.trim() == "absent"
                && fallback,
            "boot tiers: cardv runs but never records (no /tmp/cardv_rec), camweb starts on the 20 s fallback",
            &format!(
                "/tmp/cardv_rec {}, fallback message: {fallback}, after {} s\n{st}",
                rec.trim(),
                t0.elapsed().as_secs()
            ),
        );
    }
    let (_, out) = sh(q, &format!("{ctl} stop ui 2>&1; {ctl} stop cardv 2>&1"));
    r.note(
        "emulator only: stopped ui and cardv after the first bring-up (no SigmaStar hardware)",
        &format!("{waited}{out}"),
    );
    if boot_tiers {
        check_gps_mux(q, r, debug_sdlog);
    }
}

/// The recorder switch as shipped (supervisor/README.md "Recorder switch"): with no
/// `/data/recorder` the image starts recorderd. It cannot record without the camera's hardware,
/// ends and reboots the board; the second boot does the same, and the third records with cardv.
/// Skipped with a slot package to install: its trial boot counts the power-ons.
fn check_default_recorder(
    o: &Opts,
    flash: &Path,
    card: &Path,
    debug_sdlog: bool,
    r: &mut Report,
) -> Result<(), String> {
    r.section("7b. The recorder of the image as shipped, and the fall-back to cardv");
    for attempt in 1..=2 {
        let Some(mut b) = power_on_with(o, flash, 3 + attempt, false, Some(card), "", r)? else {
            return Ok(());
        };
        let end = b.q.wait_exit(Duration::from_secs(600));
        let said = b.q.transcript().contains(&format!(
            "recorder switch: recorderd (/etc/dtt/services-recorderd.toml), attempt {attempt} of 2"
        ));
        // A debug image sends the supervisor's messages to the SD log; the count, read in the
        // third boot, says the same.
        r.check(
            end.is_ok() && (said || debug_sdlog),
            &format!(
                "start {attempt} without /data/recorder: recorderd runs, ends without its hardware, and the board reboots"
            ),
            &format!("{end:?}, supervisor's message on the console: {said}"),
        );
        if end.is_err() {
            b.q.kill();
            return Ok(());
        }
    }
    let Some(mut b) = power_on_with(o, flash, 6, false, Some(card), "", r)? else {
        return Ok(());
    };
    let q = &mut b.q;
    let up = q.attach_console(Duration::from_secs(300));
    if r.check(
        up.is_ok(),
        "the third start reaches the console",
        up.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        let (_, out) = sh(
            q,
            "cat /data/recorder.attempts; grep -o '\"version\": \"[^\"]*\"' /etc/dtt/release.json; \
             dtt-supervisor --config /etc/dtt/services.toml ctl status 2>&1",
        );
        let version = out
            .split("\"version\": \"")
            .nth(1)
            .and_then(|t| t.split('"').next())
            .unwrap_or("?");
        r.check(
            out.lines().any(|l| l == format!("2 {version}"))
                && service_state(&out, "cardv").is_some()
                && service_state(&out, "recorderd").is_none(),
            "after two starts that did not record, cardv is the recorder; the count names this image's version",
            &out,
        );
        park_hardware_services(q, r, debug_sdlog, false);
        let _ = q.send_line("poweroff");
        let _ = q.wait_exit(Duration::from_secs(60));
    }
    Ok(())
}

/// The shipping cardv exec has `--gps-mux` (services.toml). QEMU has no GPS chip behind
/// `/dev/ttyS3`, so the mux must take its fallback (cardv gets the UART), and once cardv-wrapper
/// has exited nothing of it may be left: the node back in place, no link, no moved node.
fn check_gps_mux(q: &mut Qemu, r: &mut Report, debug_sdlog: bool) {
    let (_, nodes) = sh(
        q,
        "sleep 2; ls -l /dev/ttyS3 /dev/dtt-gps-uart /dev/ttyS3.dtt-new /tmp/gps.sock 2>&1; \
         [ -L /dev/ttyS3 ] && echo ttyS3=link; [ -e /dev/dtt-gps-uart ] && echo moved=present; \
         grep -o '\"/usr/bin/cardv-wrapper\", \"--gps-mux\"' /etc/dtt/services.toml",
    );
    // A debug image sends cardv-wrapper's messages to the SD log (checked in 6a).
    let said = q.transcript().contains("cardv-wrapper: GPS mux");
    r.check(
        nodes.contains("\"--gps-mux\"")
            && !nodes.contains("ttyS3=link")
            && !nodes.contains("moved=present")
            && (said || debug_sdlog),
        "GPS mux in the shipping cardv exec: no chip here, so cardv kept the UART, and nothing is left after cardv-wrapper exited",
        &format!("mux message on the console: {said}\n{nodes}"),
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

/// A number field (`restarts`, `failures`, ...) of a service in `ctl status` output.
pub fn service_number(status: &str, name: &str, field: &str) -> Option<u64> {
    let key = format!("\"name\":\"{name}\"");
    let at = status.find(&key)?;
    let obj_start = status[..at].rfind('{')?;
    let obj = &status[obj_start..obj_start + status[obj_start..].find('}')?];
    let v = obj.split(&format!("\"{field}\":")).nth(1)?;
    v.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// The card in every power-on: room for FW_DR2800.bin and the debug logs.
pub(crate) const SD_CARD_SIZE: u64 = 192 << 20;
/// In the slot image of a debug image (os/board/a800s/post-build.sh).
const DEBUG_SDLOG_FLAG: &str = "etc/dtt/debug-sdlog";

/// The debug image's boot logs on the card (`/dtt-log/boot-<n>.txt`), copied
/// into the work directory for reading; sorted by boot number.
fn sd_logs(card: &Path, work: &Path) -> Result<Vec<(u32, String)>, String> {
    let files = sd::read_dir(card, "dtt-log")?.unwrap_or_default();
    let dir = work.join("sdlog");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut v = Vec::new();
    for (name, data) in files {
        std::fs::write(dir.join(&name), &data).map_err(|e| e.to_string())?;
        let n = name
            .strip_prefix("boot-")
            .and_then(|r| r.strip_suffix(".txt"))
            .and_then(|r| r.parse().ok());
        if let Some(n) = n {
            v.push((n, String::from_utf8_lossy(&data).into_owned()));
        }
    }
    v.sort();
    Ok(v)
}

/// Lines of a boot log from one source (`svc`, `rcS`, `log`), without the stamp.
fn log_lines<'a>(log: &'a str, tag: &str) -> Vec<&'a str> {
    let t = format!(" {tag}] ");
    log.lines()
        .filter_map(|l| l.find(&t).map(|i| &l[i + t.len()..]))
        .collect()
}

/// The first boot's SD log: what the owner will read off the card.
fn check_first_sd_log(r: &mut Report, log: &str, secrets: &[String]) {
    let rcs = log_lines(log, "rcS");
    let svc = log_lines(log, "svc");
    let own = log_lines(log, "log");
    let has = |v: &[&str], p: &str| v.iter().any(|l| l.contains(p));
    let steps = rcs.iter().filter(|l| l.starts_with("rcS: [")).count();
    r.check(
        steps >= 20
            && has(&rcs, "rcS: [0] mdev -s")
            && has(
                &rcs,
                "rcS: [0] mount -t ubifs -o nosuid,nodev,noexec ubi0:dtt /run/dtt-vol",
            )
            && has(
                &rcs,
                "rcS: [0] mount -t squashfs -o ro /dev/mtdblock11 /customer",
            )
            && has(&rcs, "rcS: exit status 0"),
        &format!("SD log: {steps} rcS steps with their exit status, and rcS's own exit"),
        &rcs.iter().take(12).copied().collect::<Vec<_>>().join("\n"),
    );
    r.check(
        has(&svc, "cardv-wrapper: GPS mux"),
        "SD log: cardv-wrapper reports the GPS mux (its fallback here: no chip in QEMU)",
        &svc.iter()
            .copied()
            .filter(|l| l.contains("GPS mux"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let cardv: Vec<&str> = svc
        .iter()
        .copied()
        .filter(|l| l.contains("cardv") || l.contains("check_UI"))
        .collect();
    r.check(
        (has(&svc, "[check_UI_authorization]ERROR: open mtd device failed")
            || has(&svc, "Ui auth error"))
            && has(&svc, "cardv-wrapper: cardv exited ("),
        "SD log: stock cardv's own output (its UI authorization check) and how it ended, through the supervisor's pty",
        &cardv.join("\n"),
    );
    let status = log
        .lines()
        .filter(|l| l.contains("\"services\":[") && l.contains("\"name\":\"cardv\""))
        .count();
    r.check(
        status >= 3,
        &format!("SD log: dtt-supervisor ctl status in {status} passes"),
        log.lines()
            .find(|l| l.contains("\"services\":["))
            .unwrap_or(""),
    );
    let sections = [
        "--- /proc/cmdline",
        "--- /proc/mtd",
        "--- ls -l /dev/mtd*",
        "--- /proc/mounts",
        "--- dmesg at start",
        "=== after rcS",
        "--- ubinfo -a",
        "--- df -k",
        "--- U-Boot environment",
        "--- dmesg (new)",
        "--- ps",
    ];
    let missing: Vec<&str> = sections
        .iter()
        .copied()
        .filter(|s| !own.iter().any(|l| l.starts_with(s)))
        .collect();
    r.check(
        missing.is_empty() && has(&own, "card /dev/vdb1 mounted"),
        "SD log: cmdline, mtd, mounts, /dev/mtd*, dmesg, ubinfo, df, U-Boot env, ps; card found as vdb1",
        &format!("missing: {missing:?}"),
    );
    let leaked: Vec<&String> = secrets
        .iter()
        .filter(|s| log.contains(s.as_str()))
        .collect();
    r.check(
        !secrets.is_empty() && leaked.is_empty(),
        &format!(
            "SD log: none of the camera's {} passphrases in it",
            secrets.len()
        ),
        &format!("{} leaked", leaked.len()),
    );
}

/// One field of the SD log daemon's counters (`/.dtt-sdlog/stats`: `passes=7 copies=3 …`).
pub fn sdlog_stat(stats: &str, key: &str) -> Option<u64> {
    stats
        .split_whitespace()
        .find_map(|t| t.strip_prefix(key)?.strip_prefix('='))
        .and_then(|v| v.parse().ok())
}

/// The two uptimes of the daemon's last line, `clean shutdown at uptime X s, asked at Y s`:
/// when it wrote the line and when `dtt-sdlog stop` asked for it.
pub fn sdlog_shutdown_times(log: &str) -> Option<(f64, f64)> {
    let l = log
        .lines()
        .rev()
        .find(|l| l.contains("dtt-sdlog: clean shutdown at uptime "))?;
    let at = l.split("clean shutdown at uptime ").nth(1)?;
    let asked = at.split("asked at ").nth(1)?;
    let num = |t: &str| t.split(' ').next()?.parse::<f64>().ok();
    Some((num(at)?, num(asked)?))
}

/// The line the daemon check appends to the services' stream; it must be on the card.
const SDLOG_MARKER: &str = "dtt-emu: sdlog marker 7c1e";

/// The SD log daemon of a debug image while it runs (os/README.md "Debug image"): it must
/// not disturb the card it shares with the recording. Counted from its own counters and
/// from `/proc/stat`; `tools/emu/tests/sdlog.rs` counts the `fsync` calls themselves.
fn check_sdlog_daemon(q: &mut Qemu, r: &mut Report) {
    // Processes made in each of 30 seconds, sampled with shell builtins only (the sampler
    // makes none in between), with the daemon's counters before and after.
    let (_, out) = sh(
        q,
        "( p() { while read -r k v _; do [ \"$k\" = processes ] && { P=$v; return; }; done < /proc/stat; }; \
         rm -f /tmp/.emu-nap; mkfifo /tmp/.emu-nap; exec 8<>/tmp/.emu-nap; cat /.dtt-sdlog/stats; \
         p; a=$P; i=0; out=; while [ $i -lt 30 ]; do read -r -t 1 -u 8 _; p; out=\"$out $((P - a))\"; \
         a=$P; i=$((i + 1)); done; echo \"forks:$out\"; cat /.dtt-sdlog/stats; rm -f /tmp/.emu-nap )",
    );
    let stats: Vec<&str> = out.lines().filter(|l| l.contains("passes=")).collect();
    let forks: Vec<u64> = out
        .lines()
        .find_map(|l| l.strip_prefix("forks:"))
        .map(|l| {
            l.split_whitespace()
                .filter_map(|t| t.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    let quiet = forks.iter().filter(|&&n| n <= 2).count();
    let (before, after) = (
        stats.first().copied().unwrap_or(""),
        stats.last().copied().unwrap_or(""),
    );
    let delta = |k: &str| Some(sdlog_stat(after, k)? - sdlog_stat(before, k)?);
    r.check(
        forks.len() == 30 && quiet >= 15,
        &format!(
            "SD log daemon: at most 2 new processes in {quiet} of 30 seconds ({} in all; a pass with \
             nothing new is one `ls`; the loop before made about 9 every second)",
            forks.iter().sum::<u64>()
        ),
        &format!("{out}\nsnapshots in these 30 s: {:?} (each makes its own processes)", delta("snapshots")),
    );
    r.check(
        stats.len() == 2
            && sdlog_stat(after, "period_s") == Some(5)
            && delta("passes").is_some_and(|n| (4..=9).contains(&n)),
        "SD log daemon: a copy pass every 5 s",
        &format!("{before}\n{after}"),
    );
    // A line a service writes: on the card within one pass. Looked for as a whole line of the
    // services' stream: a snapshot's `ps` in the same log can show this very command, or the
    // `grep` that looks for the line, and must not count as it.
    let (_, mark) = sh(
        q,
        &format!(
            "u() {{ read -r U _ < /proc/uptime; }}; p='svc\\] {SDLOG_MARKER}$'; \
             echo '{SDLOG_MARKER}' >> /.dtt-sdlog/svc.out; u; t0=$U; i=0; \
             while [ $i -lt 100 ] && ! grep -q \"$p\" /run/dtt-sdlog/dtt-log/boot-1.txt; do \
             usleep 100000; i=$((i + 1)); done; u; \
             echo \"lines $(grep -c \"$p\" /run/dtt-sdlog/dtt-log/boot-1.txt)\"; echo \"waited $t0 $U\""
        ),
    );
    let waited = mark.lines().find_map(|l| {
        let (from, to) = l.strip_prefix("waited ")?.split_once(' ')?;
        Some(to.trim().parse::<f64>().ok()? - from.parse::<f64>().ok()?)
    });
    r.check(
        waited.is_some_and(|s| s <= 6.0) && mark.lines().any(|l| l.trim() == "lines 1"),
        &format!(
            "SD log daemon: a line appended to a stream is in the card log {:.1} s later (at most 6 s)",
            waited.unwrap_or(f64::NAN)
        ),
        &mark,
    );
    // `dtt-sdlog fast`: every second, and still no fsync for a pass with nothing new (the
    // counter of passes that appended is the counter of fsyncs).
    let (_, fast) = sh(
        q,
        "cat /.dtt-sdlog/stats; dtt-sdlog fast 30; sleep 12; cat /.dtt-sdlog/stats; dtt-sdlog fast off; \
         ls /.dtt-sdlog/fast 2>&1",
    );
    let stats: Vec<&str> = fast.lines().filter(|l| l.contains("passes=")).collect();
    let (before, after) = (
        stats.first().copied().unwrap_or(""),
        stats.last().copied().unwrap_or(""),
    );
    let delta = |k: &str| Some(sdlog_stat(after, k)? - sdlog_stat(before, k)?);
    let (passes, copies) = (
        delta("passes").unwrap_or(0),
        delta("copies").unwrap_or(u64::MAX),
    );
    r.check(
        stats.len() == 2
            && sdlog_stat(after, "period_s") == Some(1)
            && passes >= 8
            && copies < passes
            && fast.contains("No such file"),
        &format!(
            "SD log daemon: `dtt-sdlog fast` copies every second ({passes} passes in 12 s), and only the \
             {copies} that appended ran an fsync; `fast off` ends it"
        ),
        &fast,
    );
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
    // Our power-on logo (`pack --misc`): MISC then changes, to exactly this payload.
    let misc = payload("misc.es").ok();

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
    // The card holds the image, as the owner's did, and stays in for every
    // power-on below (U-Boot checks it each time; the debug image logs to it).
    let card = o.work.join("sd.img");
    let update = match std::env::var_os(SLOT_UPDATE) {
        Some(p) => {
            let b = std::fs::read(&p).map_err(|e| format!("{SLOT_UPDATE}: {e}"))?;
            let u = slot_update(&b).map_err(|e| format!("{SLOT_UPDATE}: {e}"))?;
            Some((b, u))
        }
        None => None,
    };
    let mut on_card = vec![("FW_DR2800.bin", &img[..])];
    if let Some((b, _)) = &update {
        on_card.push((SLOT_UPDATE_FILE, b));
    }
    let navd = match std::env::var_os(NAVD) {
        Some(p) => Some(std::fs::read(&p).map_err(|e| format!("{NAVD}: {e}"))?),
        None => None,
    };
    if let Some(b) = &navd {
        on_card.push((NAVD_FILE, b));
    }
    sd::create(&card, SD_CARD_SIZE, &on_card)?;
    let card_img = sd::read_dir(&card, "")?
        .unwrap_or_default()
        .into_iter()
        .find(|(n, _)| n == "FW_DR2800.bin")
        .map(|(_, d)| d)
        .unwrap_or_default();
    r.check(
        card_img == img,
        &format!(
            "SD card (FAT32 image, {} MiB) holds FW_DR2800.bin",
            SD_CARD_SIZE >> 20
        ),
        "",
    );
    let mut ub = UBoot::power_on(&f)?;
    r.check(ub.env_ok, "environment CRC valid before the update", "");
    let env0 = ub.env.clone();
    let sd = SdCard {
        files: vec![("FW_DR2800.bin", &card_img[..])],
    };
    let res = ub.sd_update(&sd);
    let ulog = ub.log.join("\n");
    match &res {
        Ok(u) => r.check(
            *u == Update::Done,
            &format!(
                "update ran ({u:?}; image PackTime {}, the camera's {})",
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
            && ub.writes.len() == if misc.is_some() { 11 } else { 9 }
            && ub.writes.last().map(String::as_str) == Some("saveenv"),
        if misc.is_some() {
            "flash writes: KERNEL, RECOVERY, rootfs, MISC, customer, then the environment"
        } else {
            "flash writes: KERNEL, RECOVERY, rootfs, customer, then the environment"
        },
        &ub.writes.join("\n"),
    );
    let env1 = ub.env.clone();
    let (env_ok, env_what, diff) = sd_env_check(&env0, &env1, &parsed.script, &img);
    r.check(
        env_ok,
        &format!(
            "environment: PackTime, the initrd variables and the boot-slot variables as the script sets them ({env_what}); bootargs (but for that heap), mtdparts kept"
        ),
        &diff,
    );
    // An A/B image arms the camera: the first boot already runs our boot script.
    let ab = fwpack::bootenv::check(&parsed.script, &img)
        .is_ok_and(|(e, _)| e.mode() == fwpack::bootenv::Mode::Ab);
    drop(ub);
    // What ENV0 holds, not U-Boot's RAM copy: the next power-on reads this.
    let saved = UBoot::power_on(&f)?
        .env
        .get("PackTime")
        .cloned()
        .unwrap_or_default();
    r.check(
        saved == parsed.packtime,
        &format!(
            "ENV0 on flash records PackTime {} (the script's own setenv before saveenv)",
            parsed.packtime
        ),
        &format!("ENV0 PackTime {saved:?}"),
    );
    let after = region_hashes(&f, &built.parts)?;
    let changed: Vec<&str> = before
        .iter()
        .zip(&after)
        .filter(|(a, b)| a.1 != b.1)
        .map(|(a, _)| a.0.as_str())
        .collect();
    if misc.is_some() {
        r.check(
            changed == ["ENV0", "KERNEL", "RECOVERY", "rootfs", "MISC", "customer"],
            "byte-identical after the update: CIS, IPL0, IPL_CUST0/1, UBOOT0/1, KEY_CUST, UBI (MISC rewritten: the image carries misc.es)",
            &format!("changed: {changed:?}"),
        );
    } else {
        r.check(
            changed == ["ENV0", "KERNEL", "RECOVERY", "rootfs", "customer"],
            "byte-identical after the update: CIS, IPL0, IPL_CUST0/1, UBOOT0/1, KEY_CUST, MISC, UBI",
            &format!("changed: {changed:?}"),
        );
    }
    let part = |n: &str| built.parts.iter().find(|p| p.name == n).cloned().unwrap();
    let mut holds = vec![
        ("KERNEL", &kernel),
        ("RECOVERY", &kernel),
        ("rootfs", &slot),
        ("customer", &vendor),
    ];
    if let Some(m) = &misc {
        holds.push(("MISC", m));
    }
    for (name, want) in holds {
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

    r.section(if ab {
        "3. First boot: U-Boot (our boot script, slot A)"
    } else {
        "3. First boot: U-Boot (stock bootcmd)"
    });
    let Some(mut b1) = power_on(o, &flash, 1, false, Some(&card), &mut r)? else {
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
    if ab {
        r.check(
            b1.booted.initrd.len() == slot.len()
                && b1.booted.bootargs.contains("dtt.slot=a")
                && b1.booted.bootargs.contains("(ROOTFS_B)"),
            "our boot script: exactly the slot's length, dtt.slot=a, our mtdparts",
            &b1.booted.bootargs,
        );
    }
    let names = cpio_names(&slot);
    let debug_sdlog = names
        .as_ref()
        .is_ok_and(|n| n.iter().any(|m| m == DEBUG_SDLOG_FLAG));
    if debug_sdlog {
        r.note(
            "debug image (DTT_DEBUG_SDLOG=1): boot log on the SD card",
            DEBUG_SDLOG_FLAG,
        );
    }
    match names {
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
    park_hardware_services(q, &mut r, debug_sdlog, true);
    let (_, disks) = sh(
        q,
        "for d in vda vdb; do echo \"$d $(cat /sys/block/$d/size)\"; done 2>&1",
    );
    let flash_sectors = std::fs::metadata(&flash).map_err(|e| e.to_string())?.len() / 512;
    r.check(
        disks.contains(&format!("vda {flash_sectors}"))
            && disks.contains(&format!("vdb {}", SD_CARD_SIZE / 512)),
        "guest disks: vda is the flash file (nandsim), vdb the SD card",
        &disks,
    );
    let (_, mtd) = sh(q, "cat /proc/mtd");
    let names: Vec<&str> = mtd
        .lines()
        .skip(1)
        .filter_map(|l| l.split('"').nth(1))
        .collect();
    let uparts: Vec<&str> = built.parts.iter().map(|p| p.name.as_str()).collect();
    if ab {
        // U-Boot's table with customer split into customer and ROOTFS_B (dtt_args).
        let mut want: Vec<&str> = Vec::new();
        for n in &uparts {
            want.push(n);
            if *n == "customer" {
                want.push("ROOTFS_B");
            }
        }
        r.check(
            names == want,
            "Linux partitions: U-Boot's mtdparts with customer split for ROOTFS_B (armed by the SD install)",
            &mtd,
        );
    } else {
        r.check(
            names == uparts,
            "Linux partitions are U-Boot's mtdparts (stock bootargs, no ROOTFS_B before arm)",
            &mtd,
        );
    }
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
    // Where camweb stages update packages, and whose /pkg is (rcS).
    let (_, own) = sh(q, "ls -ld /run/dtt-update /pkg");
    let owned = |path: &str, mode: &str, who: [&str; 2]| {
        own.lines().any(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.last() == Some(&path) && f[0] == mode && f.get(2..4) == Some(&who[..])
        })
    };
    r.check(
        mount_at(&mounts, "/run/dtt-update")
            .is_some_and(|m| m.fstype == "tmpfs" && m.has("noexec") && m.has("size=12288k"))
            && owned("/run/dtt-update", "drwxr-s---", ["camweb", "dtt-update"])
            && owned("/pkg", "drwxr-xr-x", ["updater", "updater"]),
        "/run/dtt-update: a 12 MiB tmpfs, camweb:dtt-update 2750; /pkg is the updater's",
        &format!("{own}\n{mounts}"),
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
    let (_, devs) = sh(
        q,
        "ls -l /dev/mtd* /dev/apk_nand_protect 2>&1; \
         for n in 0 1 2 3 4 9; do echo \"blkro$n=$(cat /sys/block/mtdblock$n/ro 2>/dev/null)\"; done",
    );
    let node = |n: &str| {
        devs.lines()
            .find(|l| l.ends_with(&format!(" /dev/{n}")) || l.ends_with(&format!(" {n}")))
            .map(str::to_string)
    };
    // Protected partitions: /dev/mtdN is the read-only minor (2N+1), root-only, and
    // /dev/mtdblockN is root-only with the block layer's read-only flag, so stock
    // code can still read where it reads on stock (mtd-perms removes a block node
    // whose flag it cannot set).
    let read_only = |n: u32| {
        node(&format!("mtd{n}")).is_some_and(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            l.starts_with("cr--------")
                && f.get(4) == Some(&"90,")
                && f.get(5) == Some(&(2 * n + 1).to_string().as_str())
        }) && node(&format!("mtdblock{n}")).is_none_or(|l| {
            l.starts_with("br--------") && devs.lines().any(|x| x == format!("blkro{n}=1"))
        })
    };
    r.check(
        [0, 1, 2, 3, 4, 9].into_iter().all(read_only),
        "IPL0, IPL_CUST0/1, UBOOT0/1, KEY_CUST: /dev/mtdN read-only minor, block node read-only or absent (mtd-perms)",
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
    // Boot tiers (supervisor/README.md): cardv cannot record here, so camweb started on its
    // 20 s fallback before cardv was parked (checked there). The updater runs on demand: it
    // must be stopped after boot (no pending trial), then start when asked for, as camweb
    // would.
    r.check(
        service_state(&st, "updater") == Some("stopped"),
        "updater on demand: not started at boot without a pending trial",
        &st,
    );
    let (_, st2) = sh(
        q,
        "dtt-supervisor --config /etc/dtt/services.toml ctl start updater >/dev/null 2>&1; \
         sleep 3; dtt-supervisor --config /etc/dtt/services.toml ctl status 2>&1",
    );
    r.note("supervisor status after `ctl start updater`", &st2);
    let running: Vec<&str> = ["camweb", "updater"]
        .into_iter()
        .filter(|n| service_state(&st2, n) == Some("running"))
        .collect();
    let console = q.transcript();
    let sigill = ["Illegal instruction", "Signal(4)", "Code(132)"]
        .iter()
        .any(|p| console.contains(p));
    r.check(
        running == ["camweb", "updater"] && !sigill,
        "our binaries (target-cpu=cortex-a7) run: camweb up, the updater on request, no SIGILL",
        &format!("running {running:?}, SIGILL seen: {sigill}"),
    );
    // Performance (services.toml, perf/README.md "On the camera: on demand"): perfd is not
    // started at boot; `start:perfd` (as camweb asks) starts it with its socket 0660 group
    // dtt-ctl, it answers, and it is not critical. Its idle exit is checked before the reboot.
    r.check(
        service_state(&st, "perfd") == Some("stopped"),
        "perfd on demand: not started at boot",
        &st,
    );
    let (_, pf) = sh(
        q,
        "dtt-supervisor --config /etc/dtt/services.toml ctl start perfd >/dev/null 2>&1; \
         i=0; while [ $i -lt 15 ] && [ ! -S /tmp/perfd.sock ]; do sleep 1; i=$((i+1)); done; \
         ls -l /tmp/perfd.sock 2>&1; perfd ctl status 2>&1; echo ctl=$?; \
         dtt-supervisor --config /etc/dtt/services.toml ctl status 2>&1",
    );
    let perfd_started = std::time::Instant::now();
    let sock_line = pf
        .lines()
        .find(|l| l.ends_with("/tmp/perfd.sock"))
        .unwrap_or("");
    r.check(
        service_state(&pf, "perfd") == Some("running")
            && sock_line.starts_with("srw-rw----")
            && sock_line.contains(" root ")
            && sock_line.contains(" dtt-ctl ")
            && pf.contains("\"ok\":true")
            && pf.contains("\"performance\"")
            && pf.contains("ctl=0"),
        "perfd on request (`ctl start perfd`, as camweb asks): running, /tmp/perfd.sock 0660 root:dtt-ctl, answers `perfd ctl status`",
        &pf,
    );
    navigation_add_on(q, &mut r, navd.is_some());
    // netd starts after wifi-driver, which waits for wlan0: QEMU has no Wi-Fi chip. In the
    // image netd is the same `dtt` binary as camweb (dtt/README.md).
    r.note(
        &format!(
            "netd {} (after wifi-driver, {}; no Wi-Fi chip in QEMU)",
            service_state(&st2, "netd").unwrap_or("?"),
            service_state(&st2, "wifi-driver").unwrap_or("?")
        ),
        "",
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
    // speedcamd (speedcam/README.md): delayed tier, so up by now; idle without a list and
    // without the GPS mux (no /tmp/gps.sock here), never in a restart loop, as user speedcam.
    // Its data directory is camweb's, readable by group speedcam, setgid (rcS).
    let sc = service_state(&st2, "speedcamd");
    let (_, sc_dir) = sh(q, "ls -ld /data/speedcams 2>&1");
    let (_, sc_ps) = sh(q, "ps -o user,args 2>/dev/null | grep '[s]peedcamd run'");
    let (_, sc_feed) = sh(
        q,
        "shell stockbridge query /tmp/speedcam.sock status 2>&1 | head -c 400",
    );
    r.check(
        sc == Some("running")
            && sc_dir.starts_with("drwxr-s---")
            && sc_dir.contains("camweb")
            && sc_dir.contains("speedcam")
            && sc_ps.trim_start().starts_with("speedcam")
            && sc_feed.contains("\"speedcam\"")
            && sc_feed.contains("\"enabled\":false"),
        "speedcamd runs as user speedcam (idle: no list, no GPS mux), /data/speedcams is camweb:speedcam 2750, its feed answers",
        &format!("speedcamd {sc:?}\n{sc_ps}\n{sc_dir}\n{sc_feed}"),
    );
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
    // The passphrases the SD log must never hold (read here, never reported).
    let mut secrets = Vec::new();
    if debug_sdlog {
        let (_, sec) = sh(q, "cat /.dtt-sdlog/secrets 2>/dev/null");
        secrets = sec
            .lines()
            .map(str::trim)
            .filter(|l| l.len() >= 8)
            .map(str::to_string)
            .collect();
    }

    r.section("5. dtt-updater arm (first switch to our boot script)");
    let customer = part("customer");
    let slot_b = 0x900000u64;
    // The table exactly as updater/README.md gives it to `arm` (the one an A/B SD script puts in
    // dtt_args). The same table in hex makes the kernel command line longer than U-Boot's bootm
    // takes, and arm refuses it.
    let arm = format!(
        "dtt-updater arm --slot-a-len {:#x} --slot-a-sha256 {} --mtdparts '{}' 2>&1",
        slot.len(),
        sha(&slot),
        fwpack::bootenv::MTDPARTS
    );
    let (code, out) = sh(q, &arm);
    let armed = if ab {
        // Armed by the SD install already: arm checks it and has nothing to write. The camera
        // is armed whatever arm answers.
        r.check(
            code == 0 && out.contains("\"changed\":[]"),
            "arm after the SD install: slot A matches, every variable already set (no write)",
            &format!("{arm}\n{out}"),
        );
        true
    } else {
        r.check(code == 0, "arm succeeds", &format!("{arm}\n{out}"))
    };
    let (_, perr) = sh(q, "dmesg | grep 'dtt-emu' | grep -v 'erase eb=' | tail -10");
    r.note("protection changes around arm", &perr);
    let (_, mark) = sh(
        q,
        "echo emu-$$ > /data/updater/emu-marker && sync && cat /data/updater/emu-marker",
    );
    let marker = mark.trim().to_string();

    // perfd's idle exit (`--idle-exit-s 120`): nothing has used it since its start in step 4,
    // so it exits 0 and the supervisor leaves it stopped (`restart = "on-failure"`).
    let left = Duration::from_secs(135).saturating_sub(perfd_started.elapsed());
    let (_, pst) = sh(
        q,
        &format!(
            "sleep {}; dtt-supervisor --config /etc/dtt/services.toml ctl status 2>&1; \
             [ -e /tmp/perfd.sock ] && echo sock=present || echo sock=gone",
            left.as_secs()
        ),
    );
    r.check(
        service_state(&pst, "perfd") == Some("stopped")
            && service_number(&pst, "perfd", "restarts") == Some(0)
            && pst.contains("sock=gone"),
        "perfd exits on its own after 120 s idle and stays stopped (no restart)",
        &pst,
    );

    if debug_sdlog {
        r.section("5a. The SD log daemon (debug image)");
        check_sdlog_daemon(q, &mut r);
    }

    r.section("6. Reboot (clean) and second boot");
    let _ = q.send_line("reboot");
    let st = q.wait_exit(Duration::from_secs(120));
    r.check(
        st.is_ok(),
        "reboot ends the first run",
        st.as_ref().err().map_or("", |e| e.as_str()),
    );
    drop(b1);
    if debug_sdlog {
        r.section("6a. The first boot's log on the SD card (debug image)");
        let logs = sd_logs(&card, &o.work)?;
        let first = logs.iter().find(|(n, _)| *n == 1).map(|(_, l)| l.as_str());
        r.check(
            first.is_some(),
            "SD card has /dtt-log/boot-1.txt (copied to sdlog/ in the work directory)",
            &format!(
                "{:?}",
                logs.iter().map(|(n, l)| (n, l.len())).collect::<Vec<_>>()
            ),
        );
        if let Some(l) = first {
            check_first_sd_log(&mut r, l, &secrets);
            r.check(
                l.contains("dtt-supervisor: all services stopped")
                    && log_lines(l, "log").iter().any(|x| x.contains("dtt-sdlog: clean shutdown")),
                "SD log: the clean reboot is in it to the end (supervisor's shutdown, then \"clean shutdown\")",
                "",
            );
            // `dtt-sdlog stop` wakes the daemon: the last copy does not wait for the next pass.
            let times = sdlog_shutdown_times(l);
            r.check(
                times.is_some_and(|(at, asked)| (0.0..=2.0).contains(&(at - asked))),
                "SD log: the daemon wrote \"clean shutdown\" within 2 s of `dtt-sdlog stop`",
                &format!("(written at, asked at) = {times:?} s of uptime"),
            );
            r.check(
                log_lines(l, "svc").contains(&SDLOG_MARKER),
                "SD log: the line appended in 5a is in the log read back from the card",
                "",
            );
            let tail: Vec<&str> = l.lines().rev().take(8).collect();
            r.note(
                "SD log: its last lines (the clean reboot)",
                &tail.into_iter().rev().collect::<Vec<_>>().join("\n"),
            );
        }
    }
    let Some(mut b2) = power_on(o, &flash, 2, false, Some(&card), &mut r)? else {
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
    park_hardware_services(q, &mut r, debug_sdlog, false);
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

    if update.is_some() {
        // An old override of slot B, for the slot install in the third boot to clear.
        let _ = sh(
            q,
            "mkdir -p /pkg/b/bin && echo old > /pkg/b/bin/camweb; sync",
        );
    }

    r.section("7. Power cut while writing /data, then third boot");
    let _ = sh(
        q,
        // Half of /data's free space, so the cut lands mid-write without ever filling /data
        // (a full /data is not what this section tests).
        "(n=$(df -k /data | awk 'NR==2{print int($4/8)}'); \
         dd if=/dev/urandom of=/data/updater/emu-big bs=4096 count=$n 2>/dev/null; sync) &",
    );
    std::thread::sleep(Duration::from_secs(3));
    q.kill();
    drop(b2);
    let before_update = region_hashes(&f, &built.parts)?;
    let Some(mut b3) = power_on(o, &flash, 3, false, Some(&card), &mut r)? else {
        return Ok(r);
    };
    let q = &mut b3.q;
    let up = q.attach_console(Duration::from_secs(300));
    if r.check(
        up.is_ok(),
        "boots after the power cut",
        up.as_ref().err().map_or("", |e| e.as_str()),
    ) {
        park_hardware_services(q, &mut r, debug_sdlog, false);
        // Boot tiers with cardv stopped before camweb's first start: `after` orders only the
        // first start and the 20 s timeout ends that wait, so camweb starts anyway, restarts
        // while cardv stays stopped, and the on-demand updater starts on request. Phone access
        // and updates are the recovery path when the recorder is down.
        let ctl = "dtt-supervisor --config /etc/dtt/services.toml ctl";
        let (_, st3) = sh(q, &format!("sleep 30; {ctl} status 2>&1"));
        let (_, st4) = sh(
            q,
            &format!(
                "{ctl} restart camweb >/dev/null 2>&1; {ctl} start updater >/dev/null 2>&1; \
                 {ctl} start perfd >/dev/null 2>&1; sleep 5; {ctl} status 2>&1"
            ),
        );
        r.check(
            service_state(&st3, "camweb") == Some("running")
                && service_state(&st3, "perfd") == Some("stopped")
                && service_state(&st4, "camweb") == Some("running")
                && service_state(&st4, "updater") == Some("running")
                && service_state(&st4, "perfd") == Some("running")
                && service_state(&st4, "cardv") == Some("stopped"),
            "boot tiers with cardv stopped before camweb's first start: camweb starts and restarts, the updater and perfd start on request, cardv stays stopped",
            &format!("30 s later:\n{st3}\nafter restart camweb, start updater, start perfd:\n{st4}"),
        );
        let (_, m3) = sh(
            q,
            "grep -c ubifs /proc/mounts; cat /data/updater/emu-marker 2>&1; dmesg | grep -iE 'ubifs.*(recover|error|corrupt)' | head",
        );
        r.check(
            m3.contains(&marker),
            "/data mounts after the cut and keeps the earlier file",
            &m3,
        );
        if let Some((_, u)) = &update {
            r.section("7a. A slot package (OTA) into slot B");
            install_slot_update(q, &mut r, u);
        }
        let _ = q.send_line("poweroff");
        let _ = q.wait_exit(Duration::from_secs(60));
    }
    drop(b3);
    if debug_sdlog {
        let logs = sd_logs(&card, &o.work)?;
        let n: Vec<u32> = logs.iter().map(|(n, _)| *n).collect();
        let clean = |k: u32| {
            logs.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, l)| l.contains("dtt-sdlog: clean shutdown"))
        };
        let second_ok = logs
            .iter()
            .find(|(n, _)| *n == 2)
            .is_some_and(|(_, l)| l.contains("\"services\":["));
        r.check(
            n == [1, 2, 3]
                && second_ok
                && clean(1) == Some(true)
                && clean(2) == Some(false)
                && clean(3) == Some(true),
            "SD card: one log per boot (boot-1..3); boot-2, ended by the power cut, has what was synced and no \"clean shutdown\"",
            &format!(
                "{:?}",
                logs.iter()
                    .map(|(n, l)| (n, l.len(), l.contains("dtt-sdlog: clean shutdown")))
                    .collect::<Vec<_>>()
            ),
        );
    }
    if update.is_none() {
        check_default_recorder(o, &flash, &card, debug_sdlog, &mut r)?;
    }
    if let Some((_, u)) = &update {
        r.section("8. The slot package's trial boot and confirm");
        // The third run is off: the flash file holds everything it wrote.
        let after = region_hashes(&f, &built.parts)?;
        let changed: Vec<&str> = before_update
            .iter()
            .zip(&after)
            .filter(|(a, b)| a.1 != b.1)
            .map(|(a, _)| a.0.as_str())
            .collect();
        r.check(
            changed
                .iter()
                .all(|p| ["ENV0", "MISC", "customer", "UBI"].contains(p)),
            "the slot install leaves CIS, IPL0, IPL_CUST0/1, UBOOT0/1, KERNEL, RECOVERY, rootfs, KEY_CUST as they were",
            &format!("changed: {changed:?}"),
        );
        let (b, end) = (
            customer.offset + customer.size - slot_b,
            customer.offset + customer.size,
        );
        let vendor_kept = f
            .read_skip_bad(customer.offset, b, vendor.len())
            .is_ok_and(|v| v == vendor);
        r.check(vendor_kept, "the vendor image before slot B is kept", "");
        let got = f.read_skip_bad(b, end, u.size).map_err(|e| e.to_string())?;
        r.check(
            sha(&got) == u.sha256,
            &format!("ROOTFS_B holds the package's slot image ({} bytes)", u.size),
            "",
        );
        let env = UBoot::power_on(&f)?.env;
        r.check(
            env.get("dtt_try").map(String::as_str) == Some("b3")
                && env.get("dtt_slot").map(String::as_str) == Some("a"),
            "ENV0: trial of slot B armed with 3 tries, slot A still the confirmed one",
            &env_diff(&env1, &env).join("\n"),
        );
        let Some(mut b4) = power_on(o, &flash, 4, false, Some(&card), &mut r)? else {
            return Ok(r);
        };
        r.check(
            sha(&b4.booted.initrd) == u.sha256 && b4.booted.bootargs.contains("dtt.slot=b"),
            "U-Boot boots the trial: slot B, exactly the package's image",
            &b4.booted.bootargs,
        );
        let q = &mut b4.q;
        let up = q.attach_console(Duration::from_secs(300));
        if r.check(
            up.is_ok(),
            "slot B reaches the console",
            up.as_ref().err().map_or("", |e| e.as_str()),
        ) {
            park_hardware_services(q, &mut r, debug_sdlog, false);
            // The pending marker started the updater; without cardv it would never see the
            // critical services up and would reboot after 300 s. Confirmed by hand instead.
            let (_, out) = sh(
                q,
                "cat /etc/dtt/release.json; \
                 dtt-supervisor --config /etc/dtt/services.toml ctl stop updater >/dev/null; sleep 2; \
                 su -s /bin/sh updater -c 'dtt-updater boot-check; dtt-updater confirm; dtt-updater status' 2>&1; \
                 [ -e /data/updater/pending ] && echo marker || echo no-marker",
            );
            r.check(
                out.contains("Trial(B)")
                    && out.contains("\"confirmed\":true")
                    && out.contains("\"confirmed_slot\":\"b\"")
                    && out.contains("\"pending\":null")
                    && out.contains("no-marker"),
                &format!(
                    "trial of {} (counter {}) seen and confirmed",
                    u.version, u.counter
                ),
                &out,
            );
            let _ = q.send_line("poweroff");
            let _ = q.wait_exit(Duration::from_secs(60));
        }
        drop(b4);
        let mut ub = UBoot::power_on(&f)?;
        let env = ub.env.clone();
        let next = ub.boot()?.map(|b| b.bootargs).unwrap_or_default();
        r.check(
            env.get("dtt_slot").map(String::as_str) == Some("b")
                && !env.contains_key("dtt_try")
                && env.get("dtt_counter") == Some(&u.counter.to_string())
                && next.contains("dtt.slot=b"),
            "after the confirm: slot B is the confirmed one, no trial, and the next power-on boots it",
            &format!("{}\n{next}", env_diff(&env1, &env).join("\n")),
        );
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
