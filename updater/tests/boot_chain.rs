//! The hard rule: never write IPL, IPL_CUST, UBOOT, CIS (or KEY_CUST).
mod common;

use common::*;
use dtt_updater::env::{BootEnv, UbootEnvFile, check_changes};
use dtt_updater::error::Code;
use dtt_updater::flash::Flash;
use dtt_updater::guard::{self, PartitionInfo};
use dtt_updater::layout::Layout;
use dtt_updater::slots;

fn info(name: &str, offset: Option<u64>) -> PartitionInfo {
    PartitionInfo {
        name: name.into(),
        index: 0,
        offset,
        size: 0x60000,
        erase_size: ERASE,
    }
}

const PROTECTED: &[&str] = &[
    "CIS",
    "IPL",
    "IPL0",
    "IPL1",
    "IPL_CUST",
    "IPL_CUST0",
    "IPL_CUST1",
    "ipl_cust1",
    "Ipl-Cust0",
    "UBOOT",
    "UBOOT0",
    "UBOOT1",
    "uboot",
    "u-boot",
    "U_BOOT0",
    "UBOOT_ENV",
    "KEY_CUST",
    "key_cust",
    "KEYCUST",
    "NPT",
    "ENV",
    "ENV0",
    "",
];

#[test]
fn protected_names_are_refused_even_when_allowlisted() {
    for name in PROTECTED {
        // Offset far from the boot chain and the name on the allowlist: still refused.
        let r = guard::check_writable(&info(name, Some(0x0400_0000)), &[name]);
        let e = r.expect_err(name);
        assert_eq!(e.code, Code::Refused, "{name}");
        assert!(guard::is_forbidden_name(name), "{name}");
    }
}

#[test]
fn boot_chain_offsets_are_refused_whatever_the_name() {
    for off in [0u64, 0x14_0000, 0x20_0000, 0x2C_0000, 0x32_0000, 0x37_FFFF] {
        let e = guard::check_writable(&info("rootfs", Some(off)), &["rootfs"]).unwrap_err();
        assert_eq!(e.code, Code::Refused, "{off:#x}");
    }
    // Overflowing size is refused too.
    let mut p = info("rootfs", Some(0x0400_0000));
    p.size = u64::MAX;
    assert!(guard::check_writable(&p, &["rootfs"]).is_err());
    // Right after the boot chain is fine for a slot partition.
    assert!(
        guard::check_writable(&info("rootfs", Some(guard::BOOT_CHAIN_END)), &["rootfs"]).is_ok()
    );
}

#[test]
fn only_allowlisted_partitions_are_writable() {
    for name in ["customer", "MISC", "UBI", "KERNEL", "RECOVERY", "ROOTFS_B"] {
        assert_eq!(
            guard::check_writable(&info(name, Some(0x0400_0000)), &["rootfs"])
                .unwrap_err()
                .code,
            Code::Refused
        );
    }
    assert!(guard::check_writable(&info("rootfs", Some(0x0BC_0000)), &["rootfs"]).is_ok());
    // Unknown offset (no sysfs `offset` on this kernel): name and allowlist still decide.
    assert!(guard::check_writable(&info("rootfs", None), &["rootfs"]).is_ok());
    assert!(guard::check_writable(&info("UBOOT0", None), &["UBOOT0"]).is_err());
}

#[test]
fn every_protected_partition_of_the_predicted_layout_is_refused() {
    let key = test_key(1);
    let cam = Cam::new("layout", &key);
    let allowed = cam.layout.writable_partitions();
    for p in cam.flash.partitions().unwrap() {
        let r = guard::check_writable(&p, &allowed);
        match p.name.as_str() {
            "rootfs" | "ROOTFS_B" => assert!(r.is_ok(), "{}", p.name),
            _ => assert_eq!(r.unwrap_err().code, Code::Refused, "{}", p.name),
        }
    }
}

#[test]
fn layouts_naming_protected_partitions_do_not_load() {
    let base = LAYOUT
        .replace("PKGDIR", "/pkg")
        .replace("BINDIR", "/usr/bin");
    for bad in [
        base.replace("partition = \"ROOTFS_B\"", "partition = \"UBOOT1\""),
        base.replace("partition = \"rootfs\"", "partition = \"IPL_CUST0\""),
        base.replace("partition = \"rootfs\"", "partition = \"KEY_CUST\""),
        base.replace(
            "uboot_source = \"0x5460000\"",
            "uboot_source = \"0x200000\"",
        ),
        base.replace("uboot_source = \"rootfs\"", "uboot_source = \"IPL0\""),
        base.replace("kernel = \"RECOVERY\"", "kernel = \"UBOOT0\""),
        base.replace(
            "uboot_source = \"rootfs\"",
            "uboot_source = \"rootfs; nand erase\"",
        ),
    ] {
        let e = Layout::parse(&bad).unwrap_err();
        assert_eq!(e.code, Code::Refused, "{bad}");
    }
    assert!(Layout::parse(&base).is_ok());
}

#[test]
fn install_refuses_a_slot_partition_moved_into_the_boot_chain() {
    // A flash whose "ROOTFS_B" sits where UBOOT1 is: name allowed, offset not.
    let key = test_key(2);
    let mut cam = Cam::new("moved", &key);
    let mut parts = predicted_partitions();
    let b = parts.iter_mut().find(|p| p.name == "ROOTFS_B").unwrap();
    b.offset = 0x0032_0000;
    cam.flash = dtt_updater::flash::FileFlash::create(&cam.dir.join("flash2"), parts).unwrap();
    let before = cam.protected_snapshot();
    let img_a = image(1, 300 * KB as usize);
    cam.put_slot_a(&img_a);
    // put_slot_a wrote into the old flash dir; arm reads the new one: write it there too.
    let i = predicted_partitions()
        .iter()
        .position(|p| p.name == "rootfs")
        .unwrap();
    let mut raw = std::fs::read(cam.dir.join("flash2").join(format!("{i}.img"))).unwrap();
    raw[..img_a.len()].copy_from_slice(&img_a);
    std::fs::write(cam.dir.join("flash2").join(format!("{i}.img")), raw).unwrap();
    cam.updater()
        .arm(img_a.len() as u64, &sha(&img_a), None, "panic=5")
        .unwrap();

    let (m, p) = manifest_for(
        &key,
        "2.0.0",
        11,
        0,
        &[slot_part(image(2, 200 * KB as usize))],
    );
    let pkg = package(&cam.dir, &key, &m, &p);
    let e = cam
        .updater()
        .install(&mut std::fs::File::open(pkg).unwrap(), &mut |_, _| {})
        .unwrap_err();
    assert_eq!(e.code, Code::Refused);
    assert!(
        cam.flash.writes.is_empty(),
        "nothing reached the flash backend"
    );
    assert_eq!(cam.protected_snapshot(), before);
}

#[test]
fn environment_guard_allows_only_bootcmd_and_dtt_variables() {
    for k in [
        "bootargs",
        "mtdparts",
        "PackTime",
        "forceupd",
        "SdUpgradeImage",
        "bootdelay",
        "ipaddr",
        "DTT_X",
        "dtt-x",
        "dtt_X",
    ] {
        let e = check_changes(&[(k.into(), Some("x".into()))]).unwrap_err();
        assert_eq!(e.code, Code::Refused, "{k}");
        let e = check_changes(&[(k.into(), None)]).unwrap_err();
        assert_eq!(e.code, Code::Refused, "{k} (delete)");
    }
    assert!(
        check_changes(&[
            ("dtt_try".into(), Some("b3".into())),
            ("dtt_slot".into(), None)
        ])
        .is_ok()
    );

    // A refused change in a batch means nothing is written.
    let dir = tempdir("envguard");
    let mut env = UbootEnvFile::new(&dir.join("env"), 0x20000);
    env.write_vars(&Default::default()).unwrap();
    env.writes = 0;
    let r = env.apply(&[
        ("dtt_try".into(), Some("b3".into())),
        ("bootargs".into(), Some("x".into())),
    ]);
    assert!(r.is_err());
    assert_eq!(env.writes, 0);
}

#[test]
fn boot_scripts_may_only_read_and_boot() {
    for bad in [
        "nand write 0x21000000 UBOOT0 0x60000",
        "nand erase.part IPL_CUST0",
        "nand erase 0x0 0x380000",
        "nand write.e 0x21000000 rootfs 0x100",
        "sf probe; sf write 0x21000000 0 0x1000",
        "mw.l 0x1f000000 0",
        "ubi write 0x21000000 data 0x100",
        "writecis",
        "reset",
        "env default -a",
        "mtdparts del CIS",
        "setenv mtdparts x",
        "setenv bootargs x; saveenv",
        "run x; nand read.e 0x21000000 IPL0 0x100",
        "bootlogo",
        "bootlogo 1 0 0 0",
        // env: only the two shapes dtt_boot_<x> uses, never -d (clears the environment).
        "env import -d -t 0x21f00006 0x7fa",
        "env import -t -d 0x21f00006 0x7fa",
        "env import -t 0x21f00006",
        "env import -b 0x21f00006 0x7fa",
        "env export -t -s 0x800 0x21f00000 bootcmd",
        "env export -t 0x21f00000 dtt_a_bootargs",
        "env export -b -s 0x800 0x21f00000 dtt_a_bootargs",
        "env set bootcmd x",
        "env import -t 0x21f00006 0x7fa; saveenv",
    ] {
        let e = guard::check_uboot_script(bad).unwrap_err();
        assert_eq!(e.code, Code::Refused, "{bad}");
        assert!(
            check_changes(&[("bootcmd".into(), Some(bad.into()))]).is_err(),
            "{bad}"
        );
        assert!(
            check_changes(&[("dtt_boot_a".into(), Some(bad.into()))]).is_err(),
            "{bad}"
        );
    }
}

/// U-Boot runs at most 511 bytes of a command; boot scripts stay within 480.
#[test]
fn boot_scripts_stay_under_u_boot_s_command_buffer() {
    let long = format!("echo {}", "x".repeat(476));
    assert_eq!(long.len(), 481);
    assert!(guard::check_uboot_script(&long).is_err());
    assert!(guard::check_uboot_script(&long[..480]).is_ok());
}

#[test]
fn generated_boot_script_passes_the_guard_and_writes_nothing() {
    let layout = Layout::parse(
        &LAYOUT
            .replace("PKGDIR", "/pkg")
            .replace("BINDIR", "/usr/bin"),
    )
    .unwrap();
    let script = slots::boot_script(&layout);
    assert!(
        check_changes(
            &script
                .iter()
                .map(|(k, v)| (k.clone(), Some(v.clone())))
                .collect::<Vec<_>>()
        )
        .is_ok()
    );
    for (k, v) in &script {
        for word in [
            "write", "erase", "sf ", "mw", "ubi", "mtdparts", "reset", "IPL", "UBOOT", "CIS",
            "KEY_CUST",
        ] {
            assert!(!v.contains(word), "{k} contains {word}: {v}");
        }
    }
}

#[test]
fn shipped_layout_loads_and_keeps_slots_out_of_the_boot_chain() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/etc/dtt/layout.toml"
    ))
    .unwrap();
    let l = Layout::parse(&text).unwrap();
    assert_eq!(l.writable_partitions(), ["rootfs", "ROOTFS_B"]);
    let off = u64::from_str_radix(l.slot.b.uboot_source.trim_start_matches("0x"), 16).unwrap();
    assert!(off >= guard::BOOT_CHAIN_END);
    // Slot B ends exactly where the predicted UBI partition starts (0x57E0000).
    assert_eq!(off + 0x900000, 0x57E_0000);
    for (_, v) in slots::boot_script(&l) {
        guard::check_uboot_script(&v).unwrap();
    }
}

/// ENV0 is found only by its exact name, size and place, and stays refused for
/// raw writes (it is reached only through the environment tool).
#[test]
fn env_partition_is_exactly_the_cameras_env0() {
    let env = |name: &str, offset: Option<u64>, size: u64| PartitionInfo {
        name: name.into(),
        index: 5,
        offset,
        size,
        erase_size: 0x2_0000,
    };
    assert!(guard::is_env_partition(&env(
        "ENV0",
        Some(0x38_0000),
        0x4_0000
    )));
    assert!(guard::is_env_partition(&env("ENV0", None, 0x4_0000)));
    for other in [
        env("ENV", Some(0x38_0000), 0x4_0000),
        env("env0", Some(0x38_0000), 0x4_0000),
        env("ENV1", Some(0x38_0000), 0x4_0000),
        env("ENV0", Some(0x3C_0000), 0x4_0000),
        env("ENV0", Some(0x32_0000), 0x4_0000),
        env("ENV0", Some(0x38_0000), 0x40_0000),
        env("UBOOT1", Some(0x38_0000), 0x4_0000),
    ] {
        assert!(!guard::is_env_partition(&other), "{other:?}");
    }
    let e = guard::check_writable(&env("ENV0", Some(0x38_0000), 0x4_0000), &["ENV0"]);
    assert_eq!(e.expect_err("ENV0").code, Code::Refused);
}
