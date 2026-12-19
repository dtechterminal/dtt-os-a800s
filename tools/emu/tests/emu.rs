//! Host-side models: NAND file, mtdparts, U-Boot boot and SD update. QEMU is
//! not needed here (`dtt-emu verify` runs it).

use dtt_updater::env::{EnvVars, UbootEnvFile, crc32};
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

fn image(packtime: &str) -> Vec<u8> {
    let kernel = uimage(&[1; 3000]);
    let mut slot = vec![0x1f, 0x8b, 8, 0];
    slot.resize(5000, 7);
    let mut vendor = b"hsqs".to_vec();
    vendor.resize(9000, 9);
    fwpack::image::pack(&fwpack::image::Inputs {
        kernel: &kernel,
        slot: &slot,
        vendor: &vendor,
        misc: None,
        packtime,
    })
    .unwrap()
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
    assert_eq!(u.env["bootcmd"], STOCK_BOOTCMD);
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
