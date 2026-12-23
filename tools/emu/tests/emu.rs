//! Host-side models: NAND file, mtdparts, U-Boot boot and SD update. QEMU is
//! not needed here (`dtt-emu verify` runs it).

use dtt_updater::env::{EnvVars, UbootEnvFile, crc32};
use dtt_updater::layout::Layout;
use dtt_updater::slots::{self, BootStatus, Slot};
use emu::nand::{self, Nand};
use emu::uboot::{self, SdCard, UBoot, Update};
use emu::{linux_cmdline, mtdparts};

const CAMERA: &str = "mtdparts=nand0:768k@1280k(IPL0),384k(IPL_CUST0),384k(IPL_CUST1),384k(UBOOT0),384k(UBOOT1),256k(ENV0),4m(KERNEL),4m(RECOVERY),9m(rootfs),0xA0000(KEY_CUST),0x480000(MISC),0x3E00000(customer),-(UBI)";
const STOCK_BOOTCMD: &str = "bootlogo 0 0 0 0; nand read.e 0x22000000 KERNEL 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000;nand read.e 0x22000000 RECOVERY 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000";

fn uimage(payload: &[u8]) -> Vec<u8> {
    let mut h = vec![0u8; 64];
    h[0..4].copy_from_slice(&0x2705_1956u32.to_be_bytes());
    h[12..16].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    h[24..28].copy_from_slice(&crc32(payload).to_be_bytes());
    h[32..36].copy_from_slice(b"test");
    let hc = crc32(&h);
    h[4..8].copy_from_slice(&hc.to_be_bytes());
    h.extend_from_slice(payload);
    h
}

fn camera_env() -> EnvVars {
    let mut e = EnvVars::new();
    e.insert("mtdparts".into(), CAMERA.into());
    e.insert("bootcmd".into(), STOCK_BOOTCMD.into());
    e.insert(
        "bootargs".into(),
        format!(
            "ubi.mtd=UBI,2048 initrd=0x21000000,0x900000 loglevel=0 {}",
            CAMERA
        ),
    );
    e.insert("PackTime".into(), "20230421131331".into());
    e.insert("SdUpgradeImage".into(), "FW_DR2800.bin".into());
    e
}

fn flash(dir: &std::path::Path) -> Nand {
    let f = Nand::create(&dir.join("flash.nand")).unwrap();
    let img = UbootEnvFile::encode(&camera_env(), uboot::ENV_SIZE).unwrap();
    f.program(uboot::ENV_OFFSET, &img).unwrap();
    f
}

#[test]
fn camera_mtdparts() {
    let (id, p) = mtdparts::parse(CAMERA, nand::SIZE).unwrap();
    assert_eq!(id, "nand0");
    assert_eq!(p.len(), 13);
    assert_eq!((p[0].name.as_str(), p[0].offset), ("IPL0", 0x140000));
    assert_eq!(
        (p[5].name.as_str(), p[5].offset),
        ("ENV0", uboot::ENV_OFFSET)
    );
    assert_eq!(
        (p[8].name.as_str(), p[8].offset, p[8].size),
        ("rootfs", 0xBC0000, 0x900000)
    );
    assert_eq!(
        (p[12].name.as_str(), p[12].offset, p[12].size),
        ("UBI", 0x57E0000, 0x2820000)
    );
}

#[test]
fn nand_skips_bad_blocks_like_uboot() {
    let d = tempfile::tempdir().unwrap();
    let f = Nand::create(&d.path().join("f")).unwrap();
    f.mark_bad(3).unwrap();
    assert_eq!(f.bad_blocks().unwrap(), vec![3]);
    let data: Vec<u8> = (0..3 * nand::BLOCK as usize)
        .map(|i| (i * 7) as u8)
        .collect();
    f.write_skip_bad(2 * nand::BLOCK, 6 * nand::BLOCK, &data)
        .unwrap();
    // Block 2, then 4 and 5: block 3 is skipped.
    assert_eq!(
        f.read(4 * nand::BLOCK, 16).unwrap(),
        data[nand::BLOCK as usize..][..16]
    );
    assert_eq!(
        f.read_skip_bad(2 * nand::BLOCK, 6 * nand::BLOCK, data.len())
            .unwrap(),
        data
    );
    assert!(
        f.write_skip_bad(2 * nand::BLOCK, 4 * nand::BLOCK, &data)
            .is_err(),
        "does not fit with the bad block"
    );
    assert_eq!(
        f.erase_range(2 * nand::BLOCK, 3 * nand::BLOCK).unwrap(),
        vec![3]
    );
    assert_eq!(f.read(2 * nand::BLOCK, 4).unwrap(), [0xFF; 4]);
    // Programming only clears bits.
    f.program(0, &[0x0F; 2048]).unwrap();
    f.program(0, &[0xF1; 2048]).unwrap();
    assert_eq!(f.read(0, 1).unwrap(), [0x01]);
}

#[test]
fn stock_bootcmd_boots_kernel_and_initrd() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let k = uimage(&[0xAB; 5000]);
    f.write_skip_bad(0x3C0000, 0x7C0000, &k).unwrap();
    f.write_skip_bad(0xBC0000, 0x14C0000, b"\x1f\x8b initrd")
        .unwrap();
    let mut u = UBoot::power_on(&f).unwrap();
    assert!(u.env_ok);
    let b = u.boot().unwrap().expect("boots");
    assert_eq!(
        (b.kernel_source.as_str(), b.initrd_source.as_str()),
        ("KERNEL", "rootfs")
    );
    assert_eq!(b.header.name, "test");
    assert_eq!(b.initrd.len(), 0x900000);
    assert!(b.initrd.starts_with(b"\x1f\x8b initrd"));
    // Past the 0x780000 read: RAM U-Boot never wrote.
    assert_eq!(b.initrd[0x780000], 0);
}

#[test]
fn bad_kernel_crc_falls_through_to_recovery() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let mut k = uimage(&[0xAB; 5000]);
    f.write_skip_bad(0x7C0000, 0xBC0000, &k).unwrap(); // RECOVERY is good
    k[100] ^= 1;
    f.write_skip_bad(0x3C0000, 0x7C0000, &k).unwrap(); // KERNEL is damaged
    let mut u = UBoot::power_on(&f).unwrap();
    let b = u.boot().unwrap().expect("boots from RECOVERY");
    assert_eq!(b.kernel_source, "RECOVERY");
    assert!(u.log.iter().any(|l| l.contains("bad data CRC")));
}

#[test]
fn broken_environment_means_no_autoboot() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    f.program(uboot::ENV_OFFSET + 100, &[0; 2048 - 100])
        .unwrap_err(); // not page aligned
    f.program(uboot::ENV_OFFSET, &[0; 2048]).unwrap();
    let mut u = UBoot::power_on(&f).unwrap();
    assert!(!u.env_ok);
    assert!(u.boot().unwrap().is_none());
}

/// The stock script's `setenv bootargs` for [`camera_env`]: `$(mtdparts)` expands to
/// the camera's `mtdparts`, giving the camera's `bootargs`.
const STOCK_BOOTARGS: &str = "ubi.mtd=UBI,2048 initrd=0x21000000,0x900000 loglevel=0 $(mtdparts)";

fn ab() -> fwpack::bootenv::BootEnv {
    fwpack::bootenv::BootEnv::Ab {
        dtt_args: fwpack::bootenv::dtt_args(STOCK_BOOTARGS).unwrap(),
    }
}

fn slot_image(n: usize, fill: u8) -> Vec<u8> {
    let mut slot = vec![0x1f, 0x8b, 8, 0];
    slot.resize(n, fill);
    slot
}

fn image_with(packtime: &str, slot: &[u8], boot: &fwpack::bootenv::BootEnv) -> Vec<u8> {
    let kernel = uimage(&[1; 3000]);
    let mut vendor = b"hsqs".to_vec();
    vendor.resize(9000, 9);
    fwpack::image::pack(&fwpack::image::Inputs {
        kernel: &kernel,
        slot,
        vendor: &vendor,
        misc: None,
        packtime,
        boot,
    })
    .unwrap()
}

fn image(packtime: &str) -> Vec<u8> {
    image_with(packtime, &slot_image(5000, 7), &ab())
}

#[test]
fn sd_update_writes_only_our_partitions_and_honours_packtime() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let img = image("20261218000000");
    let mut u = UBoot::power_on(&f).unwrap();
    assert_eq!(
        u.sd_update(&SdCard {
            files: vec![("FW_DR2800.bin", &img)]
        })
        .unwrap(),
        Update::Done
    );
    assert_eq!(
        u.writes,
        [
            "erase KERNEL",
            "write KERNEL 0xbf8",
            "erase RECOVERY",
            "write RECOVERY 0xbf8",
            "erase rootfs",
            "write rootfs 0x1388",
            "erase customer",
            "write customer 0x2328",
            "saveenv"
        ]
    );
    // Saved: the image's PackTime and the rootfs size for initrd_size.
    let u = UBoot::power_on(&f).unwrap();
    assert_eq!(u.env["PackTime"], "20261218000000");
    assert_eq!(u.env["initrd_size"], "1388");
    // The boot-slot environment for that slot A (sd_install_* below).
    assert_eq!(u.env["bootcmd"], dtt_updater::slots::BOOTCMD);
    assert_eq!(u.env["dtt_len_a"], "0x1388");
    // Same image again: same PackTime, skipped.
    let mut u = UBoot::power_on(&f).unwrap();
    assert_eq!(
        u.sd_update(&SdCard {
            files: vec![("FW_DR2800.bin", &img)]
        })
        .unwrap(),
        Update::SamePackTime
    );
    // FORCEUPD.txt once, then "already forceupded!".
    let files = || SdCard {
        files: vec![("FW_DR2800.bin", &img[..]), ("FORCEUPD.txt", b"")],
    };
    let mut u = UBoot::power_on(&f).unwrap();
    assert_eq!(u.sd_update(&files()).unwrap(), Update::Done);
    let mut u = UBoot::power_on(&f).unwrap();
    assert_eq!(u.sd_update(&files()).unwrap(), Update::AlreadyForced);
    // An *older* PackTime is installed too: U-Boot only skips an equal one
    // (strcmp), even with forceupd=1 left in the env.
    let older = image("20250101000000");
    let mut u = UBoot::power_on(&f).unwrap();
    assert_eq!(u.env["forceupd"], "1");
    assert_eq!(
        u.sd_update(&SdCard {
            files: vec![("FW_DR2800.bin", &older)]
        })
        .unwrap(),
        Update::Done
    );
    let u = UBoot::power_on(&f).unwrap();
    assert_eq!(u.env["PackTime"], "20250101000000");
}

/// The same image with the script's own `setenv PackTime` blanked out (same
/// length, a comment line) and the trailer recomputed: what the images before
/// 19 Dec 2026 looked like.
fn without_own_packtime(img: &[u8], packtime: &str) -> Vec<u8> {
    let line = format!("setenv PackTime {packtime}");
    let at = img
        .windows(line.len())
        .position(|w| w == line.as_bytes())
        .unwrap();
    let mut v = img.to_vec();
    v[at..at + line.len()].copy_from_slice("#".repeat(line.len()).as_bytes());
    let cut = v.windows(7).rposition(|w| w == b" MYMD5=").unwrap();
    v.truncate(cut);
    let md5 = fwpack::image::hex_lower(&<md5::Md5 as md5::Digest>::digest(&v));
    let n = v.len();
    v.extend_from_slice(format!(" MYMD5={md5} FILE_SIZE={n}\n").as_bytes());
    fwpack::image::check_trailer(&v).unwrap();
    v
}

/// U-Boot's own `setenv PackTime` is not saved (model of the owner's camera):
/// an image that leaves PackTime to U-Boot installs again on every power-on;
/// ours ends its script with `setenv PackTime` and `saveenv`, so it does not.
#[test]
fn update_loops_unless_the_script_saves_packtime() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let img = image("20261219120000");
    let old = without_own_packtime(&img, "20261219120000");
    for _ in 0..3 {
        let mut u = UBoot::power_on(&f).unwrap();
        let r = u.sd_update(&SdCard {
            files: vec![("FW_DR2800.bin", &old)],
        });
        assert_eq!(r.unwrap(), Update::Done, "the loop the owner saw");
        assert_eq!(
            UBoot::power_on(&f).unwrap().env["PackTime"],
            "20230421131331"
        );
    }
    let mut u = UBoot::power_on(&f).unwrap();
    let files = || SdCard {
        files: vec![("fw_dr2800.BIN", &img[..])],
    };
    assert_eq!(u.sd_update(&files()).unwrap(), Update::Done);
    let mut u = UBoot::power_on(&f).unwrap();
    assert_eq!(u.env["PackTime"], "20261219120000");
    assert_eq!(u.sd_update(&files()).unwrap(), Update::SamePackTime);
    assert!(
        u.log
            .iter()
            .any(|l| l == "current image is updated, return!"),
        "{:?}",
        u.log
    );
    assert!(u.writes.is_empty());
}

/// The card image: U-Boot's file goes in and comes back; a directory the
/// guest would write (here written by the host) reads back by name.
#[test]
fn sd_card_image_round_trip() {
    let d = tempfile::tempdir().unwrap();
    let card = d.path().join("sd.img");
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7) as u8).collect();
    emu::sd::create(
        &card,
        64 << 20,
        &[("FW_DR2800.bin", &big), ("FORCEUPD.txt", b"")],
    )
    .unwrap();
    let raw = std::fs::read(&card).unwrap();
    assert_eq!(&raw[510..512], &[0x55, 0xAA], "MBR");
    assert_eq!(raw[446 + 4], 0x0C, "FAT32 LBA partition");
    assert_eq!(u32::from_le_bytes(raw[454..458].try_into().unwrap()), 2048);
    let root = emu::sd::read_dir(&card, "").unwrap().unwrap();
    let names: Vec<&str> = root.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["FW_DR2800.bin", "FORCEUPD.txt"]);
    assert_eq!(root[0].1, big);
    assert!(emu::sd::read_dir(&card, "dtt-log").unwrap().is_none());
}

#[test]
fn sd_update_refuses_a_damaged_image() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let mut img = image("20261218000000");
    img[0x5000] ^= 1;
    let mut u = UBoot::power_on(&f).unwrap();
    let e = u
        .sd_update(&SdCard {
            files: vec![("FW_DR2800.bin", &img)],
        })
        .unwrap_err();
    assert!(e.contains("MD5"), "{e}");
    assert!(u.writes.is_empty());
}

#[test]
fn emulator_cmdline_keeps_uboot_args() {
    let c = linux_cmdline(
        "ubi.mtd=UBI,2048 initrd=0x21000000,0x900000 loglevel=0 mtdparts=nand0:1m(A)",
        None,
        false,
    );
    assert!(!c.contains("initrd="));
    assert!(c.starts_with("ubi.mtd=UBI,2048 loglevel=0 mtdparts=nand0:1m(A) "));
    assert!(c.contains("nandsim.mtd_name=nand0") && c.contains("rdinit=/emu/preinit"));
    assert!(!c.contains("loglevel=7"));
}

#[test]
fn mounts_and_service_state_parse() {
    use emu::verify::{mount_at, service_state};
    let mounts = "ubi0:dtt /run/dtt-vol ubifs rw,nosuid,nodev,noexec,relatime 0 0\n\
                  ubi0:dtt /data ubifs rw,relatime 0 0\n\
                  ubi0:dtt /data ubifs rw,nosuid,nodev,noexec,relatime,ubi=0,vol=2 0 0\n\
                  ubi0:dtt /pkg ubifs rw,nosuid,nodev,relatime,ubi=0,vol=2 0 0\n";
    let d = mount_at(mounts, "/data").unwrap();
    assert_eq!((d.dev.as_str(), d.fstype.as_str()), ("ubi0:dtt", "ubifs"));
    assert!(d.has("noexec") && d.has("nosuid") && d.has("nodev"));
    assert!(!mount_at(mounts, "/pkg").unwrap().has("noexec"));
    assert!(mount_at(mounts, "/config").is_none());
    let st = r#"{"ok":true,"services":[{"critical":true,"failures":1,"name":"cardv","pid":null,"state":"stopped"},{"critical":true,"name":"camweb","pid":167,"restarts":0,"state":"running","uptime_s":49}]}"#;
    assert_eq!(service_state(st, "camweb"), Some("running"));
    assert_eq!(service_state(st, "cardv"), Some("stopped"));
    assert_eq!(service_state(st, "netd"), None);
}

#[test]
fn sd_log_daemon_counters_and_shutdown_line_parse() {
    use emu::verify::{sdlog_shutdown_times, sdlog_stat};
    let stats = "passes=41 copies=17 snapshots=12 period_s=5 uptime_s=203";
    assert_eq!(sdlog_stat(stats, "passes"), Some(41));
    assert_eq!(sdlog_stat(stats, "copies"), Some(17));
    assert_eq!(sdlog_stat(stats, "period_s"), Some(5));
    assert_eq!(sdlog_stat(stats, "pass"), None);
    assert_eq!(sdlog_stat("", "passes"), None);
    let log = "[   226.91 svc] dtt-supervisor: all services stopped\n\
               [   227.18 log] dtt-sdlog: clean shutdown at uptime 227.15 s, asked at 227.02 s (reboot or poweroff through busybox init; a reset never writes this)\n";
    assert_eq!(sdlog_shutdown_times(log), Some((227.15, 227.02)));
    // A log from before the stop time was written, and one a reset ended.
    assert_eq!(
        sdlog_shutdown_times("[ 9.1 log] dtt-sdlog: clean shutdown at uptime 9.10 s (reboot)\n"),
        None
    );
    assert_eq!(sdlog_shutdown_times("[ 9.1 svc] camweb stopping\n"), None);
}

// ---------------------------------------------------------------------------
// The SD install resets the boot-slot environment (fwpack bootenv, updater/README.md
// "U-Boot environment"): the same variables, names and formats as dtt-updater, run
// through the U-Boot model.

fn layout() -> Layout {
    Layout::parse(include_str!(
        "../../../os/board/a800s/rootfs_overlay/etc/dtt/layout.toml"
    ))
    .unwrap()
}

fn apply(env: &mut EnvVars, changes: &[(String, Option<String>)]) {
    for (k, v) in changes {
        match v {
            Some(v) => env.insert(k.clone(), v.clone()),
            None => env.remove(k),
        };
    }
}

fn save(f: &Nand, env: &EnvVars) {
    f.erase_range(uboot::ENV_OFFSET, uboot::ENV_SECTOR).unwrap();
    f.program(
        uboot::ENV_OFFSET,
        &UbootEnvFile::encode(env, uboot::ENV_SIZE).unwrap(),
    )
    .unwrap();
}

fn sd_install(f: &Nand, img: &[u8]) {
    let mut u = UBoot::power_on(f).unwrap();
    let r = u.sd_update(&SdCard {
        files: vec![("FW_DR2800.bin", img)],
    });
    assert_eq!(r.unwrap(), Update::Done, "{:?}", u.log);
}

/// What `dtt-updater arm` writes on this camera for a slot A of `len` bytes, with the
/// `--mtdparts` updater/README.md gives.
fn arm_changes(len: u64) -> Vec<(String, Option<String>)> {
    slots::arm_changes(
        &layout(),
        &camera_env(),
        len,
        Some(fwpack::bootenv::MTDPARTS),
        fwpack::bootenv::EXTRA_ARGS,
    )
    .unwrap()
}

/// An armed camera that runs slot B (confirmed), with a trial of A pending and the
/// anti-rollback counters recorded: the worst state for an SD install.
fn armed_on_b(f: &Nand) -> EnvVars {
    let mut env = camera_env();
    apply(&mut env, &arm_changes(0x3000));
    let b_args = format!("{} initrd=528M,16k dtt.slot=b", env["dtt_args"]);
    apply(
        &mut env,
        &[
            ("dtt_slot".into(), Some("b".into())),
            ("dtt_len_b".into(), Some("0x4000".into())),
            ("dtt_b_bootargs".into(), Some(b_args)),
            ("dtt_try".into(), Some("a2".into())),
            ("dtt_counter".into(), Some("10200".into())),
            ("dtt_floor".into(), Some("10100".into())),
        ],
    );
    save(f, &env);
    env
}

fn assert_boots_slot_a(f: &Nand, slot: &[u8]) -> BootStatus {
    let mut u = UBoot::power_on(f).unwrap();
    let b = u
        .boot()
        .unwrap()
        .unwrap_or_else(|| panic!("no boot: {:?}", u.log));
    assert_eq!(
        (b.kernel_source.as_str(), b.initrd_source.as_str()),
        ("KERNEL", "rootfs"),
        "{:?}",
        u.log
    );
    assert!(b.initrd.starts_with(slot));
    BootStatus::read(&u.env, &b.bootargs)
}

/// Every variable `arm` sets has exactly arm's value after an SD install.
fn assert_env_is_armed_on(env: &EnvVars, len: u64) {
    for (k, v) in arm_changes(len) {
        if k == "dtt_stock_bootcmd" {
            continue; // arm keeps the bootcmd it replaced; the SD script leaves it alone
        }
        assert_eq!(env.get(&k), v.as_ref(), "{k}");
    }
}

#[test]
fn sd_install_resets_an_armed_camera_to_slot_a() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let before = armed_on_b(&f);
    let slot = slot_image(0x5800, 3);
    sd_install(&f, &image_with("20261220100000", &slot, &ab()));
    let env = UBoot::power_on(&f).unwrap().env;
    assert_env_is_armed_on(&env, 0x5800);
    assert_eq!(env["dtt_len_a"], "0x5800");
    assert_eq!(env["dtt_slot"], "a");
    assert!(!env.contains_key("dtt_try"));
    // Kept: the anti-rollback counters, slot B's length, the stock bootcmd arm saved,
    // and U-Boot's own bootargs and mtdparts.
    for k in [
        "dtt_counter",
        "dtt_floor",
        "dtt_len_b",
        "dtt_b_bootargs",
        "dtt_stock_bootcmd",
        "bootargs",
        "mtdparts",
    ] {
        assert_eq!(env.get(k), before.get(k), "{k}");
    }
    let st = assert_boots_slot_a(&f, &slot);
    assert_eq!(
        st,
        BootStatus {
            armed: true,
            running: Slot::A,
            confirmed: Slot::A,
            trial: None
        }
    );
    // The kernel gets exactly the slot (no stale length) and our mtdparts.
    let mut u = UBoot::power_on(&f).unwrap();
    let b = u.boot().unwrap().unwrap();
    assert_eq!(b.initrd.len(), 0x5800);
    assert!(b.bootargs.contains("dtt.slot=a") && b.bootargs.contains("(ROOTFS_B)"));
    assert!(
        b.bootargs
            .ends_with("initrd=528M,22k dtt.slot=a Acc=0 gsnr=0 upd=0"),
        "{}",
        b.bootargs
    );
    assert_eq!(slots::running_slot(&b.bootargs), Some(Slot::A));
}

/// The first install of a stock camera arms it: `arm` afterwards has nothing to change.
#[test]
fn sd_install_arms_a_stock_camera_as_arm_would() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let slot = slot_image(0x2800, 5);
    sd_install(&f, &image_with("20261220100000", &slot, &ab()));
    let env = UBoot::power_on(&f).unwrap().env;
    assert_env_is_armed_on(&env, 0x2800);
    assert!(!env.contains_key("dtt_stock_bootcmd"));
    let st = assert_boots_slot_a(&f, &slot);
    assert!(st.armed && st.running == Slot::A && st.trial.is_none());
}

/// The recovery image (`pack --boot-env stock`) puts 70mai's bootcmd back on an armed
/// camera: it boots slot A the way it did before it was ever armed, and is not armed.
#[test]
fn stock_mode_sd_install_disarms_to_70mais_bootcmd() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    armed_on_b(&f);
    let slot = slot_image(0x3800, 6);
    sd_install(
        &f,
        &image_with("20261220110000", &slot, &fwpack::bootenv::STOCK),
    );
    let env = UBoot::power_on(&f).unwrap().env;
    assert_eq!(env["bootcmd"], STOCK_BOOTCMD);
    assert_eq!(fwpack::bootenv::STOCK_BOOTCMD, STOCK_BOOTCMD);
    assert_eq!(env["dtt_slot"], "a");
    assert_eq!(env["dtt_len_a"], "0x3800");
    assert!(!env.contains_key("dtt_try"));
    let st = assert_boots_slot_a(&f, &slot);
    assert_eq!(
        st,
        BootStatus {
            armed: false,
            running: Slot::A,
            confirmed: Slot::A,
            trial: None
        }
    );
}

/// `pack --boot-env stock --mma-heap 0x10000000`: U-Boot runs the unquoted `setenv bootargs`,
/// expands `$(mtdparts)` to the camera's, saves it, and the kernel boots with the new heap.
#[test]
fn stock_mode_sd_install_sets_the_media_heap() {
    let stock = "ubi.mtd=UBI,2048 initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 loglevel=0 $(mtdparts)";
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let slot = slot_image(0x3800, 6);
    let a = fwpack::bootenv::heap_bootargs(stock, 0x1000_0000).unwrap();
    let boot = fwpack::bootenv::BootEnv::Stock { bootargs: Some(a) };
    sd_install(&f, &image_with("20261221110000", &slot, &boot));
    let want = format!(
        "ubi.mtd=UBI,2048 initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x10000000 loglevel=0 {CAMERA}"
    );
    let mut u = UBoot::power_on(&f).unwrap();
    assert_eq!(u.env["bootargs"], want);
    assert_eq!(u.env["mtdparts"], CAMERA);
    let bt = u.boot().unwrap().unwrap();
    assert!(bt.bootargs.starts_with(&want), "{}", bt.bootargs);
    // And the recovery image with `stock` puts 70mai's size back.
    let back = fwpack::bootenv::BootEnv::Stock {
        bootargs: Some(fwpack::bootenv::heap_bootargs(stock, fwpack::bootenv::STOCK_HEAP).unwrap()),
    };
    sd_install(&f, &image_with("20261221120000", &slot, &back));
    let env = UBoot::power_on(&f).unwrap().env;
    assert_eq!(
        env["bootargs"],
        want.replace("sz=0x10000000", "sz=0x17E9C000")
    );
}

/// `dtt-emu verify`'s check of the environment after an SD install takes the media heap that
/// the image's own script sets, and nothing else in `bootargs`.
#[test]
fn the_environment_check_takes_only_the_scripts_media_heap() {
    let stock = "ubi.mtd=UBI,2048 initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 mma_heap=mma_heap_ipu,miu=0,sz=0x164000 loglevel=0 $(mtdparts)";
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let mut env = camera_env();
    env.insert("bootargs".into(), stock.replace("$(mtdparts)", CAMERA));
    // As 70mai's own update left them.
    env.insert("initrd_block".into(), "110".into());
    env.insert("initrd_high".into(), "0x21000000".into());
    save(&f, &env);
    let env0 = UBoot::power_on(&f).unwrap().env;
    let slot = slot_image(0x3800, 6);
    let check = |env1: &EnvVars, img: &[u8]| {
        let script = fwpack::image::parse(img).unwrap().script;
        emu::verify::sd_env_check(&env0, env1, &script, img)
    };

    let a = fwpack::bootenv::heap_bootargs(stock, 0x1000_0000).unwrap();
    let heap = image_with(
        "20261221110000",
        &slot,
        &fwpack::bootenv::BootEnv::Stock { bootargs: Some(a) },
    );
    sd_install(&f, &heap);
    let env1 = UBoot::power_on(&f).unwrap().env;
    assert_ne!(env1["bootargs"], env0["bootargs"]);
    let (ok, what, diff) = check(&env1, &heap);
    assert!(ok, "{what}\n{diff}");
    assert!(what.ends_with(", media heap 0x10000000"), "{what}");
    // Another size than the script's, another change beside it, mtdparts: refused.
    for (k, from, to) in [
        ("bootargs", "sz=0x10000000", "sz=0x17E9C000"),
        ("bootargs", "sz=0x164000", "sz=0x165000"),
        ("bootargs", "loglevel=0", "loglevel=7"),
        ("mtdparts", "9m(rootfs)", "8m(rootfs)"),
    ] {
        let mut e = env1.clone();
        let v = e[k].replace(from, to);
        assert_ne!(v, e[k]);
        e.insert(k.into(), v);
        assert!(!check(&e, &heap).0, "{k}: {to}");
    }
    // A script whose other arguments are not the camera's: refused, though all is as it says.
    let other = stock.replace("loglevel=0", "loglevel=7");
    let a = fwpack::bootenv::heap_bootargs(&other, 0x1000_0000).unwrap();
    let img = image_with(
        "20261221120000",
        &slot,
        &fwpack::bootenv::BootEnv::Stock { bootargs: Some(a) },
    );
    let mut e = env1.clone();
    e.insert(
        "bootargs".into(),
        env1["bootargs"].replace("loglevel=0", "loglevel=7"),
    );
    assert!(!check(&e, &img).0);

    // An image that sets no heap keeps bootargs whole.
    save(&f, &env);
    let plain = image_with("20261221130000", &slot, &fwpack::bootenv::STOCK);
    sd_install(&f, &plain);
    let env1 = UBoot::power_on(&f).unwrap().env;
    assert!(check(&env1, &plain).0);
    let mut e = env1.clone();
    e.insert(
        "bootargs".into(),
        env1["bootargs"].replace("sz=0x17E9C000", "sz=0x10000000"),
    );
    assert!(!check(&e, &plain).0);
}

/// The table `arm` is given is U-Boot's own with `customer` split for slot B.
#[test]
fn the_armed_table_is_the_cameras_with_customer_split() {
    let (_, stock) = mtdparts::parse(CAMERA, nand::SIZE).unwrap();
    let ours = format!("mtdparts={}", fwpack::bootenv::MTDPARTS);
    let (_, armed) = mtdparts::parse(&ours, nand::SIZE).unwrap();
    let t = |p: &[mtdparts::Part]| -> Vec<(String, u64, u64)> {
        p.iter()
            .map(|p| (p.name.clone(), p.offset, p.size))
            .collect()
    };
    let mut want = t(&stock);
    let c = want.iter().position(|p| p.0 == "customer").unwrap();
    let end = want[c].1 + want[c].2;
    want[c].2 -= 0x90_0000;
    want.insert(c + 1, ("ROOTFS_B".into(), end - 0x90_0000, 0x90_0000));
    assert_eq!(t(&armed), want);
}

/// After an SD reset the A/B machinery works as before: a trial of B (what the updater
/// writes) boots B three times, then U-Boot falls back to slot A.
#[test]
fn after_an_sd_reset_a_failed_trial_of_b_falls_back_to_a() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    armed_on_b(&f);
    let a = slot_image(0x2000, 1);
    sd_install(&f, &image_with("20261220120000", &a, &ab()));
    // The updater installs slot B and arms the trial (install_slot, one env write).
    let b = slot_image(0x1800, 2);
    f.erase_range(0x4EE0000, 0x900000).unwrap();
    f.write_skip_bad(0x4EE0000, 0x57E0000, &b).unwrap();
    let mut env = UBoot::power_on(&f).unwrap().env;
    let trial = slots::trial_changes(&layout(), &env, Slot::B, b.len() as u64).unwrap();
    apply(&mut env, &trial);
    save(&f, &env);
    for left in ["b2", "b1", ""] {
        let mut u = UBoot::power_on(&f).unwrap();
        let bt = u.boot().unwrap().unwrap();
        assert!(bt.bootargs.contains("dtt.slot=b"), "{}", bt.bootargs);
        assert!(bt.initrd.starts_with(&b));
        let saved = UBoot::power_on(&f).unwrap().env;
        assert_eq!(saved.get("dtt_try").map(String::as_str).unwrap_or(""), left);
        // Never confirmed (no `confirm_changes`): a hang or panic, then the next power-on.
    }
    let st = assert_boots_slot_a(&f, &a);
    assert_eq!(
        st,
        BootStatus {
            armed: true,
            running: Slot::A,
            confirmed: Slot::A,
            trial: None
        }
    );
}

/// The SD install erases all of `customer` in U-Boot's table, slot B included, and boots
/// slot A first (`dtt_slot=a`), so the stale `dtt_len_b` is only reached if A fails to load.
#[test]
fn sd_install_leaves_slot_b_erased_and_slot_a_first() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    f.write_skip_bad(0x4EE0000, 0x57E0000, &slot_image(0x4000, 4))
        .unwrap();
    armed_on_b(&f);
    let a = slot_image(0x2000, 1);
    sd_install(&f, &image_with("20261220130000", &a, &ab()));
    assert_eq!(f.read(0x4EE0000, 16).unwrap(), [0xFF; 16]);
    assert_boots_slot_a(&f, &a);
}

/// The camera's real lengths (a 489-byte `bootargs`, updater/tests/common
/// `CAMERA_LENGTH_BOOTARGS`): the SD install and every boot path stay within U-Boot's
/// 512-byte command buffer and 70mai's 516-byte `bootm` buffer.
#[test]
fn camera_length_arguments_fit_u_boot() {
    const ARGS: &str = "ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 \
        vendor_00=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa vendor_01=bbbbbbbbbbbbbbbbbbbbbbbbbbbbb \
        vendor_02=ccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc \
        vendor_03=ddddddddddd cma=2M loglevel=3 loglevel=0 $(mtdparts)";
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let mut env = camera_env();
    let stock = ARGS.replace("$(mtdparts)", CAMERA);
    env.insert("bootargs".into(), stock.clone());
    save(&f, &env);
    let boot = fwpack::bootenv::BootEnv::Ab {
        dtt_args: fwpack::bootenv::dtt_args(ARGS).unwrap(),
    };
    let a = slot_image(0x4bd000, 1);
    sd_install(&f, &image_with("20261221100000", &a, &boot));
    let mut u = UBoot::power_on(&f).unwrap();
    let b = u.boot().unwrap().unwrap();
    assert!(u.limits.is_empty(), "{:?}", u.limits);
    // The kernel gets dtt_a_bootargs (489 bytes) and what 70mai's bootm appends: 508,
    // the length /proc/cmdline has on stock firmware.
    assert_eq!(b.bootargs.len(), 508, "{}", b.bootargs);
    assert_eq!(b.initrd.len(), 0x4bd000);
    assert!(b.initrd.starts_with(&a));
    // The trial of B through the updater's own variables, at the largest slot.
    let mut env = UBoot::power_on(&f).unwrap().env;
    let big = slot_image(0x8C0000, 2);
    f.erase_range(0x4EE0000, 0x900000).unwrap();
    f.write_skip_bad(0x4EE0000, 0x57E0000, &big).unwrap();
    let trial = slots::trial_changes(&layout(), &env, Slot::B, big.len() as u64).unwrap();
    apply(&mut env, &trial);
    save(&f, &env);
    let mut u = UBoot::power_on(&f).unwrap();
    let bt = u.boot().unwrap().unwrap();
    assert!(
        bt.bootargs.contains("initrd=528M,8960k dtt.slot=b"),
        "{}",
        bt.bootargs
    );
    assert_eq!(bt.initrd.len(), 0x8C0000);
}

/// The model fails where the camera would: a token past 511 bytes once expanded (the old
/// `setenv bootargs ${dtt_args} initrd=… dtt.slot=a`), a `run` of 512 bytes or more, and
/// `bootargs` longer than 70mai's `bootm` copies.
#[test]
fn the_model_enforces_u_boot_s_limits() {
    let d = tempfile::tempdir().unwrap();
    let f = flash(d.path());
    let k = uimage(&[0xAB; 5000]);
    f.write_skip_bad(0x3C0000, 0x7C0000, &k).unwrap();
    let long = "x".repeat(460);
    let boot = "nand read.e 0x22000000 KERNEL 0x240000; bootm 0x22000000";
    let cases = [
        (
            format!("setenv bootargs ${{dtt_args}} initrd=0x21000000,0x8c0000 dtt.slot=a; {boot}"),
            None,
        ),
        (format!("echo {}", "y".repeat(520)), None),
        (boot.to_string(), Some("z".repeat(497))),
    ];
    for (i, (case, bootargs)) in cases.iter().enumerate() {
        let mut env = camera_env();
        env.insert("dtt_args".into(), long.clone());
        env.insert("dtt_x".into(), case.clone());
        env.insert("bootcmd".into(), "run dtt_x".into());
        if let Some(b) = bootargs {
            env.insert("bootargs".into(), b.clone());
        }
        save(&f, &env);
        let mut u = UBoot::power_on(&f).unwrap();
        let e = u.boot().unwrap_err();
        assert!(e.contains("U-Boot length limits"), "case {i}: {e}");
    }
    // 496 bytes boot.
    let mut env = camera_env();
    env.insert("bootargs".into(), "z".repeat(496));
    env.insert("bootcmd".into(), boot.into());
    save(&f, &env);
    let mut u = UBoot::power_on(&f).unwrap();
    assert!(u.boot().unwrap().is_some(), "{:?}", u.log);
}

/// `verify`'s slot install (`DTT_EMU_UPDATE`) reads from the package what must be in slot B.
#[test]
fn a_slot_package_names_its_image() {
    let img = slot_image(0x1800, 7);
    let hash = |b: &[u8]| {
        use sha2::Digest;
        dtt_updater::hex(&sha2::Sha256::digest(b))
    };
    let package = |name: &str, scope: &str| {
        let m = format!(
            r#"{{"format":"dtt-update-manifest-v1","product":"dtt-os-a800s","hardware":["A800S-1"],
            "version":"1.2.0","counter":10200,"min_counter":10200,"created_at":"2026-12-22T00:00:00Z",
            "release_key_id":"0123456789abcdef","restart":"{scope}","components":[{{"name":"{name}",
            "scope":"{scope}","size_bytes":{n},"sha256":"{h}","payload_size_bytes":{n},
            "payload_sha256":"{h}","compression":"none"}}]}}"#,
            n = img.len(),
            h = hash(&img)
        );
        let mut out = Vec::new();
        dtt_updater::package::write_package(&mut out, m.as_bytes(), &[0; 64], &[&img]).unwrap();
        out
    };
    let u = emu::verify::slot_update(&package("slot", "reboot")).unwrap();
    assert_eq!((u.version.as_str(), u.counter), ("1.2.0", 10200));
    assert_eq!((u.size, u.sha256), (img.len(), hash(&img)));
    assert!(emu::verify::slot_update(&package("camweb", "service")).is_err());
    assert!(emu::verify::slot_update(b"DTTUPD01").is_err());
    assert!(emu::verify::slot_update(b"DTTUPD01\xff\xff\xff\xff").is_err());
}
