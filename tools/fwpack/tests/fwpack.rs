//! Synthetic inputs only: no vendor file is ever in the repository (D9).

use dtt_core::voicepack;
use fwpack::bootenv::{self, BootEnv};
use fwpack::image::{self, Inputs};
use fwpack::tree::{Kind, Tree};
use fwpack::vendor;
use std::io::Write;

fn kernel(n: usize) -> Vec<u8> {
    let mut v = vec![0x27, 0x05, 0x19, 0x56];
    v.resize(n, 0xAB);
    v
}
fn slot(n: usize) -> Vec<u8> {
    let mut v = vec![0x1f, 0x8b];
    v.resize(n, 0x11);
    v
}
fn vend(n: usize) -> Vec<u8> {
    let mut v = b"hsqs".to_vec();
    v.resize(n, 0x22);
    v
}

/// A `bootargs` value of stock 2.2.31ww's shape: 12 words ending in `$(mtdparts)`, as long
/// as the camera's once made into `dtt_args` (460 bytes). The first five words are the ones
/// docs/PHASE0.md records; the `dtt_pad` words are synthetic.
const STOCK_ARGS: &str = "ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 \
    mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 dtt_pad0=xxxxxxxxxxxxxxxxxx dtt_pad1=xxxxxxxxxxxxxxxxxx \
    dtt_pad2=xxxxxxxxxxxxxxxxxx dtt_pad3=xxxxxxxxxxxxxxxxxx dtt_pad4=xxxxxxxxxxxxxxxxxx \
    dtt_pad5=xxxxxxxxxx $(mtdparts)";

fn ab() -> BootEnv {
    BootEnv::Ab {
        dtt_args: bootenv::dtt_args(STOCK_ARGS).unwrap(),
    }
}

fn packed() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let (k, s, v) = (kernel(0x215217), slot(0x6A7000 + 5), vend(0x2700123));
    let img = image::pack(&Inputs {
        kernel: &k,
        slot: &s,
        vendor: &v,
        misc: None,
        packtime: "20261218203000",
        boot: &ab(),
    })
    .unwrap();
    (img, k, s, v)
}

#[test]
fn pack_round_trip() {
    let (img, k, s, v) = packed();
    let p = image::parse(&img).unwrap();
    assert_eq!(p.packtime, "20261218203000");
    assert_eq!(p.flash, "spinand");
    let names: Vec<&str> = p.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["kernel.es", "rootfs.es", "customer.es", "dtt_env.es"]
    );
    for s in &p.sections {
        assert_eq!(s.offset % image::ALIGN, 0, "{s:?}");
    }
    assert_eq!(p.sections[0].offset, image::SCRIPT_AREA);
    assert_eq!(image::payload(&img, &p, "kernel.es").unwrap(), &k[..]);
    assert_eq!(image::payload(&img, &p, "rootfs.es").unwrap(), &s[..]);
    assert_eq!(image::payload(&img, &p, "customer.es").unwrap(), &v[..]);
    let (_, n) = image::check_trailer(&img).unwrap();
    // Same trailer shape as the stock image: marker right after the last
    // payload (0x1000-aligned), FILE_SIZE ends just after it.
    let last = p.sections.last().unwrap();
    let marker_at = (last.offset + last.size).next_multiple_of(image::ALIGN);
    assert_eq!(&img[marker_at..n], b"12345678#PackTime 202612");
    assert!(img.ends_with(format!(" FILE_SIZE={n}\n").as_bytes()));
    image::check_script(&p.script).unwrap();
    image::check_packtime(&p.script).unwrap();
}

/// Every image records its own PackTime right before the final saveenv, so the
/// next power-on finds it "not newer" and boots instead of updating again.
#[test]
fn script_saves_its_packtime_last() {
    let (img, ..) = packed();
    let p = image::parse(&img).unwrap();
    let tail: Vec<&str> = p.script.lines().rev().take(5).collect();
    assert_eq!(
        tail[..3],
        [
            image::END_OF_SCRIPT.trim_end(),
            "saveenv",
            "setenv PackTime 20261218203000",
        ]
    );
    // Right after the boot-slot variables, in the same environment write.
    assert_eq!(tail[3], "# File Partition: set_config");
    assert!(tail[4].starts_with("env import -t "), "{}", tail[4]);
    assert_eq!(p.script.matches("PackTime").count(), 2, "{}", p.script);
}

#[test]
fn check_packtime_refuses_missing_wrong_or_misplaced() {
    let h = "#PackTime 20261218203000,spinand\n";
    let e = image::END_OF_SCRIPT;
    let ok = |body: &str| image::check_packtime(&format!("{h}{body}{e}")).is_ok();
    assert!(ok("setenv PackTime 20261218203000\nsaveenv\n"));
    assert!(!ok("saveenv\n"), "missing");
    assert!(
        !ok("setenv PackTime 20261218203001\nsaveenv\n"),
        "not the header's"
    );
    assert!(
        !ok("setenv PackTime 20261218203000\n"),
        "not followed by saveenv"
    );
    assert!(
        !ok("setenv PackTime 20261218203000\nsaveenv\nnand erase.part customer\n"),
        "saveenv not last"
    );
    // The line itself: only the header's own PackTime is an allowed command.
    let line = |l: &str| image::check_script(&format!("{h}{l}\n{e}")).is_ok();
    assert!(line("setenv PackTime 20261218203000"));
    assert!(!line("setenv PackTime 20991231235959"));
    assert!(!line("setenv PackTime"));
    assert!(!line("setenv PackTime 20261218203000 x"));
}

/// Nothing in the script writes the boot chain, KEY_CUST, MISC (without --misc),
/// UBI or the partition table, or sets bootargs or mtdparts. The boot-slot lines
/// name partitions only inside values U-Boot runs at boot (`nand read.e`) or
/// passes to the kernel (`dtt_args`'s mtdparts), and they are checked byte for byte.
#[test]
fn script_never_touches_boot_chain_or_ubi() {
    let (img, ..) = packed();
    let p = image::parse(&img).unwrap();
    let cmds: Vec<&str> = p
        .script
        .lines()
        .filter(|l| !l.starts_with('#') && !bootenv::is_env_line(l))
        .collect();
    for bad in [
        "IPL", "UBOOT", "CIS", "writecis", "KEY_CUST", "MISC", "UBI", "ubi ", "mtdparts",
        "bootargs", "bootcmd", "dtt_",
    ] {
        assert!(
            !cmds.iter().any(|l| l.contains(bad)),
            "script contains {bad}:\n{}",
            p.script
        );
    }
    let mut env: Vec<String> = p
        .script
        .lines()
        .filter(|l| bootenv::is_env_line(l))
        .map(|l| {
            l.splitn(3, ' ')
                .nth(2)
                .unwrap_or("")
                .trim_start_matches('\'')
                .to_string()
        })
        .collect();
    assert!(!env.is_empty());
    // And the values the block imports.
    let block = image::payload(&img, &p, bootenv::ENV_SECTION).unwrap();
    let block = std::str::from_utf8(block).unwrap().trim_end_matches('\0');
    env.extend(
        block
            .lines()
            .map(|l| l.split_once('=').unwrap().1.to_string()),
    );
    for value in &env {
        let l = value;
        // What the values run at boot: the commands the updater's env guard allows
        // (updater/README.md "Boot-chain refusal"), and only `nand read.e` of flash.
        for cmd in value.split(';').map(str::trim) {
            let w: Vec<&str> = cmd.split_whitespace().collect();
            let ok = match w.as_slice() {
                [] => true,
                ["setenv", "bootargs", ..] | ["setenv", "dtt_try", ..] => true,
                ["saveenv"] | ["echo"] | ["bootlogo", "0", "0", "0", "0"] => true,
                ["run", v] => v.starts_with("dtt_"),
                ["nand", "read.e", _, _, _] => true,
                ["bootm", _] => true,
                ["env", "export", "-t", "-s", _, _, v] => v.ends_with("_bootargs"),
                ["env", "import", "-t", _, _] => true,
                _ if !l.contains(';') => true, // a plain value: a length, a, kernel arguments
                _ => false,
            };
            assert!(ok, "{cmd:?} in {l}");
        }
    }
    assert!(
        !p.script.lines().any(|l| l.starts_with("setenv bootargs")),
        "bootargs is never saved"
    );
}

#[test]
fn check_script_refuses_dangerous_lines() {
    for l in [
        "nand erase.part UBOOT0",
        "nand write.e 0x21000000 IPL0 0x4DD0",
        "writecis 0x21000000 0x21800000 0 0 0 5",
        "nand erase.part UBI",
        "ubi part UBI",
        "ubi create edog 0x1000000",
        "setenv bootcmd 'x'",
        "setenv mtdparts x",
        "setenv PackTime 99999999999999",
        "setenv forceupd 0",
        "mtdparts del CIS",
        "nand erase.part KEY_CUST",
        "nand write.e 0x22000000 KERNEL 0x10",
        "nand erase.chip",
    ] {
        let s = format!(
            "#PackTime 20261218203000,spinand\n{l}\n{}",
            image::END_OF_SCRIPT
        );
        assert!(image::check_script(&s).is_err(), "accepted: {l}");
    }
}

/// A synthetic MISC image: our own config.ini naming a logo, and the logo.
fn misc(logo: &[u8]) -> Vec<u8> {
    let mut f = std::collections::BTreeMap::new();
    f.insert(
        "config.ini".to_string(),
        b"[LOGO]\nm_sLogoFile0 = boot0_480x854.jpg ; boot\n".to_vec(),
    );
    f.insert("boot0_480x854.jpg".to_string(), logo.to_vec());
    fwpack::lfs::build(&f).unwrap()
}

#[test]
fn misc_goes_between_rootfs_and_customer_as_in_stock() {
    let (k, s, v) = (kernel(0x215217), slot(0x6A7000), vend(0x2700123));
    let m = misc(&[0xff, 0xd8, 0xff, 0xe0, 1, 2, 3]);
    let img = image::pack(&Inputs {
        kernel: &k,
        slot: &s,
        vendor: &v,
        misc: Some(&m),
        packtime: "20261219140000",
        boot: &ab(),
    })
    .unwrap();
    let p = image::parse(&img).unwrap();
    let names: Vec<&str> = p.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "kernel.es",
            "rootfs.es",
            "misc.es",
            "customer.es",
            "dtt_env.es"
        ]
    );
    assert_eq!(image::payload(&img, &p, "misc.es").unwrap(), &m[..]);
    assert_eq!(image::payload(&img, &p, "customer.es").unwrap(), &v[..]);
    assert!(p.script.contains(&format!(
        "nand erase.part MISC\nnand write.e 0x21000000 MISC {:#X}\n",
        m.len()
    )));
    image::check_script(&p.script).unwrap();
    image::check_packtime(&p.script).unwrap();
    image::check_trailer(&img).unwrap();
    // Still never the boot chain, KEY_CUST or UBI (the boot-slot lines only read
    // flash at boot; script_never_touches_boot_chain_or_ubi checks them).
    let cmds: Vec<&str> = p
        .script
        .lines()
        .filter(|l| !bootenv::is_env_line(l))
        .collect();
    for bad in [
        "IPL", "UBOOT", "CIS", "KEY_CUST", "UBI", "mtdparts", "bootcmd",
    ] {
        assert!(!cmds.iter().any(|l| l.contains(bad)), "{bad}");
    }
}

#[test]
fn misc_must_be_littlefs_with_its_boot_logo() {
    let (k, s, v) = (kernel(0x1000), slot(0x1000), vend(0x1000));
    let ok = |m: &[u8]| {
        image::pack(&Inputs {
            kernel: &k,
            slot: &s,
            vendor: &v,
            misc: Some(m),
            packtime: "20261219140000",
            boot: &ab(),
        })
        .is_ok()
    };
    assert!(ok(&misc(&[0xff, 0xd8, 0xff, 0xdb])));
    assert!(!ok(&misc(b"not a jpeg")), "logo not a JPEG");
    assert!(!ok(&vec![0xff; 0x60000]), "not littlefs");
    let mut f = std::collections::BTreeMap::new();
    f.insert("boot0_480x854.jpg".to_string(), vec![0xff, 0xd8, 0xff]);
    assert!(!ok(&fwpack::lfs::build(&f).unwrap()), "no config.ini");
    let mut big = misc(&[0xff, 0xd8, 0xff, 0xdb]);
    big.resize(image::MISC_MAX + 0x20000, 0xff);
    assert!(!ok(&big), "over the MISC partition");
}

#[test]
fn trailer_detects_damage() {
    let (mut img, ..) = packed();
    img[0x5000] ^= 1;
    assert!(image::check_trailer(&img).is_err());
}

#[test]
fn pack_refuses_bad_inputs() {
    let (k, s, v) = (kernel(0x1000), slot(0x1000), vend(0x1000));
    let ok = |k: &[u8], s: &[u8], v: &[u8], t: &str| {
        image::pack(&Inputs {
            kernel: k,
            slot: s,
            vendor: v,
            misc: None,
            packtime: t,
            boot: &ab(),
        })
        .is_ok()
    };
    assert!(ok(&k, &s, &v, "20261218203000"));
    assert!(!ok(&k, &s, &v, "2026121820300"), "short PackTime");
    assert!(!ok(&s, &s, &v, "20261218203000"), "kernel not a uImage");
    assert!(!ok(&k, &v, &v, "20261218203000"), "slot not gzip");
    assert!(!ok(&k, &s, &s, "20261218203000"), "vendor not squashfs");
    assert!(
        !ok(&kernel(image::KERNEL_MAX + 1), &s, &v, "20261218203000"),
        "kernel too big"
    );
    assert!(
        !ok(&k, &slot(image::SLOT_MAX + 1), &v, "20261218203000"),
        "slot over the bootcmd read"
    );
    assert!(
        !ok(&k, &s, &vend(image::VENDOR_MAX + 1), "20261218203000"),
        "vendor eats slot B"
    );
}

const DEMO: &str = "echo 2 > /dev/apk_nand_protect
insmod /bootconfig/modules/4.9.84/mhal.ko
#misc_mod_list
insmod /bootconfig/modules/4.9.84/mi_sys.ko  default_config_path=\"/bootconfig\"
major=`cat /proc/devices | busybox awk \"x\"`
busybox mknod /dev/mi_poll c $major 0
insmod /bootconfig/modules/4.9.84/imx415_MIPI.ko chmap=1
insmod /bootconfig/modules/4.9.84/tp9950_MIPI.ko chmap=2
mount -t ubifs ubi0:miservice /config
panel_probe.sh
riu_w 3f 06 7B
/misc/factory.sh
mkdir /edog
mount -t ubifs ubi0:edog /edog
mount -t squashfs /dev/mtdblock11 /customer
if [ -e /tmp/uvc_mode ]; then
 echo
else
\tnvconf crc 0
\techo 432000000 > /sys/venc/ven_clock
\tcardv -o -N 1 &
\twait_rec.sh
fi;
\tmodprobe g_serial use_acm=1
chmod 777 /customer/UI/bin/zkgui
zkgui &
if [ -e /customer/wifi/rcInsDriver.sh ]; then
\t/customer/wifi/rcInsDriver.sh
fi;
";

const MISC: &str =
    "mkdir -p /misc\n/customer/.vendor/bin/lfs --block_size=131072 /dev/mtdblock10 /misc\n";

#[test]
fn misc_mount_comes_from_stock_rcs() {
    let rcs = "mdev -s\nlfs --block_size=131072 --block_cycles=500 --block_count=36 /dev/mtdblock10 /misc\nbusybox telnetd&\n";
    let m = vendor::misc_mount_from_rcs(rcs).unwrap();
    assert_eq!(
        m,
        "mkdir -p /misc\ngrep -q ' /misc fuse' /proc/mounts || /customer/.vendor/bin/lfs --block_size=131072 --block_cycles=500 --block_count=36 /dev/mtdblock10 /misc\n"
    );
    assert!(vendor::misc_mount_from_rcs("lfs -f /dev/mtdblock10 /misc\n").is_err());
    assert!(vendor::misc_mount_from_rcs("mount -a\n").is_err());
}

#[test]
fn bringup_keeps_hardware_setup_and_starts_nothing() {
    let b = vendor::bringup_from_demo(DEMO, MISC).unwrap();
    let active: Vec<&str> = b.lines().filter(|l| !l.starts_with('#')).collect();
    let active = active.join("\n");
    for keep in [
        "/customer/.vendor/bin/lfs",
        "mhal.ko",
        "mknod /dev/mi_poll",
        "imx415_MIPI.ko",
        "riu_w 3f 06 7B",
        "mount -t ubifs ubi0:edog /edog",
        "nvconf crc 0",
        "ven_clock",
    ] {
        assert!(active.contains(keep), "missing {keep}:\n{b}");
    }
    for gone in [
        "cardv",
        "zkgui",
        "wait_rec",
        "rcInsDriver",
        "g_serial",
        "factory.sh",
        "/customer\n",
        "ubi0:miservice",
        "mtdblock11",
    ] {
        assert!(!active.contains(gone), "kept {gone}:\n{b}");
    }
    // Success whatever the last insmod returned (cardv-wrapper reruns it otherwise).
    assert_eq!(b.lines().last(), Some("exit 0"), "{b}");
}

#[test]
fn bringup_refuses_unknown_lines() {
    let e = vendor::bringup_from_demo(&format!("{DEMO}busybox telnetd -p 2323 &\n"), MISC);
    assert!(e.is_ok(), "telnetd lines are dropped");
    let e = vendor::bringup_from_demo(&format!("{DEMO}/bin/something_new &\n"), MISC).unwrap_err();
    assert!(e.contains("unknown line"), "{e}");
}

const APKAP: &str = "getX(){
 echo hi
}
checkModule(){
if [ \"`lsmod|grep cfg80211`\" == \"\" ]; then
   insmod /customer/wifi/lib/cfg80211.ko
fi
if [ \"`lsmod|grep ssv6x5x`\" == \"\" ]; then
\tinsmod /customer/wifi/lib/mac80211.ko
\techo 14 > /sys/class/gpio/export
\techo 1 > /sys/class/gpio/gpio14/value
\tsleep 1
\tinsmod /customer/wifi/lib/ssv6x5x.ko stacfgpath=/customer/wifi/lib/ssv6x5x-wifi.cfg
fi
if [ $? -eq 1 ]; then
\texit 1
fi
}
start(){ hostapd /tmp/hostapd.conf & }
";

#[test]
fn wifi_driver_loads_modules_only() {
    let w = vendor::wifi_driver_from_apkap(APKAP).unwrap();
    assert!(w.contains("insmod /customer/wifi/lib/ssv6x5x.ko"));
    assert!(w.contains("echo 14 > /sys/class/gpio/export"));
    assert!(!w.contains("hostapd"));
    assert!(w.trim_end().ends_with("exit 0"));
    let bad = APKAP.replace("\tsleep 1\n", "\tsleep 1\n\tifconfig wlan0 up\n");
    assert!(vendor::wifi_driver_from_apkap(&bad).is_err());
}

fn newc(entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut push = |name: &str, mode: u32, data: &[u8]| {
        let h = format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            1,
            mode,
            0,
            0,
            1,
            0,
            data.len(),
            0,
            0,
            0,
            0,
            name.len() + 1,
            0
        );
        raw.extend_from_slice(h.as_bytes());
        raw.extend_from_slice(name.as_bytes());
        raw.push(0);
        while raw.len() % 4 != 0 {
            raw.push(0);
        }
        raw.extend_from_slice(data);
        while raw.len() % 4 != 0 {
            raw.push(0);
        }
    };
    for (n, m, d) in entries {
        push(n, *m, d);
    }
    push("TRAILER!!!", 0, b"");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&raw).unwrap();
    gz.finish().unwrap()
}

#[test]
fn cpio_extracts_one_subtree() {
    let gz = newc(&[
        ("lib", 0o040755, b""),
        ("lib/libc.so.6", 0o100755, b"ELF"),
        ("lib/ld-linux-armhf.so.3", 0o120777, b"ld-2.30.so\0"),
        ("etc/passwd", 0o100644, b"root:x:0:0"),
    ]);
    let e = vendor::read_cpio_gz(&gz).unwrap();
    let mut t = Tree::default();
    let n = vendor::extract_subtree(&e, "lib", &mut t, ".vendor/lib").unwrap();
    assert_eq!(n, 2);
    assert_eq!(
        t.get(".vendor/lib/libc.so.6").unwrap().kind,
        Kind::File(b"ELF".to_vec())
    );
    assert_eq!(t.get(".vendor/lib/libc.so.6").unwrap().mode, 0o755);
    assert_eq!(
        t.get(".vendor/lib/ld-linux-armhf.so.3").unwrap().kind,
        Kind::Symlink("ld-2.30.so".into())
    );
    assert!(t.is_dir(".vendor/lib"));
    assert!(!t.exists(".vendor/lib/passwd") && !t.exists("etc"));
}

#[test]
fn cpio_refuses_escaping_paths() {
    let gz = newc(&[("lib/../../evil", 0o100644, b"x")]);
    let e = vendor::read_cpio_gz(&gz).unwrap();
    let mut t = Tree::default();
    assert!(vendor::extract_subtree(&e, "lib", &mut t, ".vendor/lib").is_err());
}

/// A valid 16 kHz mono IMA ADPCM clip of `samples` samples (one 256-byte block per 505), as
/// in dtt-core's voicepack tests.
fn test_clip(samples: u32) -> Vec<u8> {
    let data_len = (samples as usize).div_ceil(505).max(1) * 256;
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&((4 + 28 + 12 + 8 + data_len) as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&20u32.to_le_bytes());
    for v in [0x11u16, 1] {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(&16_000u32.to_le_bytes());
    w.extend_from_slice(&8110u32.to_le_bytes());
    for v in [256u16, 4, 2, 505] {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(b"fact");
    w.extend_from_slice(&4u32.to_le_bytes());
    w.extend_from_slice(&samples.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data_len as u32).to_le_bytes());
    w.extend(std::iter::repeat_n(0x11u8, data_len));
    w
}

fn test_pack() -> Vec<u8> {
    let clips: Vec<(String, Vec<u8>)> = voicepack::REQUIRED_CLIPS
        .iter()
        .map(|id| (id.to_string(), test_clip(800)))
        .collect();
    voicepack::build("en", "Test voice", "test", &clips).unwrap()
}

#[test]
fn voice_pack_goes_to_dtt_voice() {
    let pack = test_pack();
    let mut t = Tree::default();
    let p = vendor::add_voice(&mut t, &pack).unwrap();
    assert_eq!(p.header.clips.len(), voicepack::REQUIRED_CLIPS.len());
    assert_eq!(vendor::VOICE_PATH, ".dtt/voice/en.dttvoice");
    let f = t.get(vendor::VOICE_PATH).unwrap();
    assert_eq!(f.kind, Kind::File(pack));
    assert_eq!(f.mode, 0o644);
    assert_eq!(t.get(".dtt").unwrap().mode, 0o755);
    assert_eq!(t.get(".dtt/voice").unwrap().mode, 0o755);
}

#[test]
fn voice_pack_refuses_bad_packs_and_a_stock_dtt() {
    let pack = test_pack();
    let mut t = Tree::default();
    // Not a pack, cut short, one byte of audio changed: nothing is written.
    let mut flipped = pack.clone();
    *flipped.last_mut().unwrap() ^= 1;
    for bad in [&b"not a pack"[..], &pack[..pack.len() - 1], &flipped[..]] {
        assert!(vendor::check_voice(bad).is_err());
        assert!(vendor::add_voice(&mut t, bad).is_err());
        assert!(!t.exists(".dtt"));
    }
    // Over the camera's limit.
    assert!(vendor::check_voice(&vec![0u8; voicepack::MAX_PACK_BYTES + 1]).is_err());
    // The stock tree already has a .dtt: refused, and its content left alone.
    t.put_file(".dtt/x", b"stock".to_vec(), 0o644).unwrap();
    assert!(vendor::add_voice(&mut t, &pack).is_err());
    assert!(!t.exists(".dtt/voice"));
    assert_eq!(t.get(".dtt/x").unwrap().kind, Kind::File(b"stock".to_vec()));
}

/// U-Boot loads each payload at 0x21000000 and its stack starts at 0x23AE6ED0: a
/// load that reaches it crashes U-Boot mid-update (the 0x2C94000 vendor image did).
#[test]
fn every_load_ends_below_uboots_stack() {
    let fits = 0x23A0_0000u64 - 0x2100_0000;
    let line = |n: u64| {
        format!(
            "#PackTime 20261218203000,spinand\nfatload mmc 0 0x21000000 $(SdUpgradeImage) {n:#x} 0x4000\n"
        )
    };
    assert!(image::check_script(&line(fits)).is_ok());
    assert!(image::check_script(&line(fits + 1)).is_err());
    assert!(image::check_script(&line(0x2C94000)).is_err());
    assert!(0x2100_0000 + image::VENDOR_MAX as u64 <= image::LOAD_END_MAX);
}

fn put(t: &mut Tree, rel: &str, n: usize) {
    t.put_file(rel, vec![7u8; n], 0o644).unwrap();
}

fn names(t: &Tree, dir: &str) -> Vec<String> {
    t.children(dir)
        .into_iter()
        .map(|p| p.rsplit('/').next().unwrap().to_string())
        .collect()
}

/// A synthetic stock customer with every kept entry and some dropped ones.
fn customer() -> Tree {
    let mut d = Tree::default();
    for k in vendor::KEEP_CUSTOMER {
        d.mkdir_all(k).unwrap();
    }
    for k in vendor::KEEP_WIFI {
        put(&mut d, &format!("wifi/{k}"), 10);
    }
    put(&mut d, "modules/4.9.84/x.ko", 10);
    put(&mut d, "UI/bin/zkgui", 100);
    put(&mut d, "audios/eng/a.wav", 50);
    put(&mut d, "htop", 30);
    put(&mut d, "wifi/hostapd", 40);
    put(&mut d, "wifi/ApkAp.sh", 5);
    put(&mut d, "wifi/lib/libnl-3.so.200", 20);
    put(&mut d, "wifi/webserver/conf/self.key", 3);
    put(&mut d, "wifi/webserver/www/cgi-bin/Config.cgi", 2);
    put(&mut d, ".vendor/lib/libc.so", 1);
    put(&mut d, ".dtt/voice/en.dttvoice", 1);
    d
}

#[test]
fn customer_is_cut_to_what_cardv_needs() {
    let mut d = customer();
    let s = vendor::strip_customer(&mut d).unwrap();
    let got: Vec<(&str, u64)> = s.iter().map(|s| (s.path.as_str(), s.bytes)).collect();
    assert_eq!(
        got,
        vec![
            ("UI", 100),
            ("audios", 50),
            ("htop", 30),
            ("wifi/ApkAp.sh", 5),
            ("wifi/hostapd", 40),
            ("wifi/lib/libnl-3.so.200", 20),
            ("wifi/webserver/conf", 3),
            ("wifi/webserver/www/cgi-bin/Config.cgi", 2),
        ]
    );
    assert_eq!(
        names(&d, ""),
        vec![".dtt", ".vendor", "config", "etc", "modules", "wifi"]
    );
    assert_eq!(
        names(&d, "wifi"),
        vec![
            "cgi_config.bin",
            "lib",
            "net_config.bin",
            "nvconf",
            "webserver"
        ]
    );
    assert_eq!(
        names(&d, "wifi/webserver/www/cgi-bin"),
        vec!["cgi_config.bin", "net_config.bin"]
    );
    assert!(d.exists("modules/4.9.84/x.ko"));
}

#[test]
fn customer_strip_refuses_unknown_or_missing_entries() {
    let mut d = customer();
    put(&mut d, "new_daemon", 1);
    let e = vendor::strip_customer(&mut d).unwrap_err();
    assert!(e.contains("unknown entry \"new_daemon\""), "{e}");
    assert!(d.exists("UI/bin/zkgui"), "nothing removed on error");

    let mut d = customer();
    d.remove("wifi/nvconf").unwrap();
    let e = vendor::strip_customer(&mut d).unwrap_err();
    assert!(e.contains("wifi/nvconf"), "{e}");
    assert!(d.exists("htop"), "nothing removed on error");
}

#[test]
fn bootconfig_loses_sounds_and_adas_and_links_the_watermark() {
    let bc = ".vendor/bootconfig";
    let mut d = Tree::default();
    // `bin/adas` is a directory in the stock image.
    for (p, _) in vendor::DROP_BOOTCONFIG
        .iter()
        .filter(|(p, _)| *p != "bin/adas")
    {
        put(&mut d, &format!("{bc}/{p}"), 10);
    }
    put(&mut d, &format!("{bc}/bin/adas/2102136405363718.dat"), 10);
    for m in vendor::WATERMARKS {
        put(&mut d, &format!("{bc}/bin/{m}"), 7);
    }
    put(&mut d, &format!("{bc}/bin/cardv"), 10);
    let s = vendor::strip_bootconfig(&mut d, bc).unwrap();
    assert_eq!(
        s.len(),
        vendor::DROP_BOOTCONFIG.len() + vendor::WATERMARKS.len()
    );
    assert!(
        s.iter()
            .any(|s| s.path == "bootconfig/bin/adas" && s.bytes == 10)
    );
    assert!(s.iter().all(|s| s.path.starts_with("bootconfig/")));
    for (p, _) in vendor::DROP_BOOTCONFIG {
        assert!(!d.exists(&format!("{bc}/{p}")), "{p}");
    }
    assert!(!d.exists(&format!("{bc}/bin/adas/2102136405363718.dat")));
    for m in vendor::WATERMARKS {
        let n = d.get(&format!("{bc}/bin/{m}")).unwrap();
        assert_eq!(
            n.kind,
            Kind::Symlink(format!("{}/{m}", vendor::WATERMARK_DIR)),
            "{m}"
        );
    }
    assert!(d.exists(&format!("{bc}/bin/cardv")));

    let mut missing = Tree::default();
    put(&mut missing, &format!("{bc}/bin/scan.wav"), 1);
    assert!(vendor::strip_bootconfig(&mut missing, bc).is_err());
    assert!(
        missing.exists(&format!("{bc}/bin/scan.wav")),
        "nothing removed on error"
    );
}

// ---------------------------------------------------------------------------
// The boot-slot environment (bootenv; updater/README.md "U-Boot environment")

fn set_config(script: &str) -> Vec<&str> {
    let at = script.find("# File Partition: set_config\n").unwrap();
    script[at..]
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with('%'))
        .collect()
}

/// The lines from the boot-slot section on (`dtt_env.es` or `set_config`).
fn env_section(script: &str) -> Vec<&str> {
    let at = script
        .find("# File Partition: dtt_env.es\n")
        .or_else(|| script.find("# File Partition: set_config\n"))
        .unwrap();
    script[at..]
        .lines()
        .take_while(|l| !l.starts_with('%'))
        .collect()
}

/// A camera-length `bootargs` (as the owner's camera has it: 489 bytes once U-Boot expands
/// `$(mtdparts)` with its 186-byte table): the vendor words are synthetic placeholders of the
/// real words' lengths (43, 39, 79, 21 bytes); the rest are the real words. The same values
/// as updater/tests/common `CAMERA_LENGTH_BOOTARGS`.
const CAMERA_ARGS: &str = "ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 \
    vendor_00=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa vendor_01=bbbbbbbbbbbbbbbbbbbbbbbbbbbbb \
    vendor_02=ccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc \
    vendor_03=ddddddddddd cma=2M loglevel=3 loglevel=0 $(mtdparts)";

/// A partition table as long as the camera's U-Boot `mtdparts` (186 bytes).
const CAMERA_MTDPARTS: &str = "nand0:768k@1280k(IPL0),384k(IPL_CUST0),384k(IPL_CUST1),384k(UBOOT0),384k(UBOOT1),256k(ENV0),4m(KERNEL),4m(RECOVERY),9m(rootfs),0xA0000(KEY_CUST),0x480000(MISC),0x3E00000(customer),-(UBI)";

/// The exact lines and block an A/B image ends with: what `dtt-updater arm` writes, for slot
/// A of the length written to rootfs, slot A confirmed, no trial; then PackTime, saveenv.
#[test]
fn ab_image_resets_the_boot_slots_to_slot_a() {
    let (img, _, s, _) = packed();
    let p = image::parse(&img).unwrap();
    let len = s.len();
    assert!(
        p.script
            .contains(&format!("nand write.e 0x21000000 rootfs {len:#X}\n"))
    );
    let args = bootenv::dtt_args(STOCK_ARGS).unwrap();
    assert_eq!(
        args,
        format!(
            "ubi.mtd=UBI,2048 rootfstype=ramfs LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 \
             dtt_pad0=xxxxxxxxxxxxxxxxxx dtt_pad1=xxxxxxxxxxxxxxxxxx dtt_pad2=xxxxxxxxxxxxxxxxxx \
             dtt_pad3=xxxxxxxxxxxxxxxxxx dtt_pad4=xxxxxxxxxxxxxxxxxx dtt_pad5=xxxxxxxxxx \
             mtdparts={} panic=5",
            bootenv::MTDPARTS
        )
    );
    let block = image::payload(&img, &p, bootenv::ENV_SECTION).unwrap();
    let sec = p
        .sections
        .iter()
        .find(|x| x.name == bootenv::ENV_SECTION)
        .unwrap();
    let want_block = [
        "dtt_boot_a=env export -t -s 0x800 0x21f00000 dtt_a_bootargs; env import -t 0x21f00006 0x7fa; nand read.e 0x21000000 rootfs ${dtt_len_a}; nand read.e 0x22000000 KERNEL 0x240000; bootm 0x22000000".to_string(),
        "dtt_t_a1=setenv dtt_try; saveenv; run dtt_boot_a".into(),
        "dtt_t_a2=setenv dtt_try a1; saveenv; run dtt_boot_a".into(),
        "dtt_t_a3=setenv dtt_try a2; saveenv; run dtt_boot_a".into(),
        "dtt_boot_b=env export -t -s 0x800 0x21f00000 dtt_b_bootargs; env import -t 0x21f00006 0x7fa; nand read.e 0x21000000 0x4EE0000 ${dtt_len_b}; nand read.e 0x22000000 RECOVERY 0x240000; bootm 0x22000000".into(),
        "dtt_t_b1=setenv dtt_try; saveenv; run dtt_boot_b".into(),
        "dtt_t_b2=setenv dtt_try b1; saveenv; run dtt_boot_b".into(),
        "dtt_t_b3=setenv dtt_try b2; saveenv; run dtt_boot_b".into(),
        "dtt_t_=echo".into(),
        format!("dtt_args={args}"),
        format!("dtt_a_bootargs={args} initrd=528M,0x6a7005 dtt.slot=a"),
        "dtt_len_a=0x6a7005".into(),
        "dtt_slot=a".into(),
        "dtt_try=".into(),
        "bootcmd=bootlogo 0 0 0 0; run dtt_t_${dtt_try}; run dtt_boot_${dtt_slot}; run dtt_boot_a; run dtt_boot_b".into(),
    ]
    .map(|l| l + "\n")
    .concat()
        + "\0";
    assert_eq!(std::str::from_utf8(block).unwrap(), want_block);
    let n = block.len();
    assert_eq!(
        env_section(&p.script),
        [
            "# File Partition: dtt_env.es".to_string(),
            format!("setenv bootcmd '{}", bootenv::STOCK_BOOTCMD),
            format!(
                "fatload mmc 0 0x21000000 $(SdUpgradeImage) {n:#x} {:#x}",
                sec.offset
            ),
            format!("env import -t 0x21000000 {n:#x}"),
            "# File Partition: set_config".into(),
            "setenv PackTime 20261218203000".into(),
            "saveenv".into(),
        ]
    );
    // The updater's format for lengths: lowercase 0x hex (`format!("{:#x}")`).
    assert_eq!(format!("{len:#x}"), "0x6a7005");
    let (env, n) = bootenv::check(&p.script, &img).unwrap();
    assert_eq!((env, n), (ab(), len as u64));
    fwpack::sdcard::check_ours(&img).unwrap();
    // What U-Boot's import leaves: the arm variables, dtt_try gone.
    let mut e = fwpack::uboot::Env::new();
    e.insert("dtt_try".into(), "b2".into());
    fwpack::uboot::import_text(&mut e, block).unwrap();
    assert!(!e.contains_key("dtt_try"));
    assert_eq!(e["dtt_slot"], "a");
    assert_eq!(e["bootcmd"], bootenv::BOOTCMD);
}

/// Recovery image: 70mai's own bootcmd (not armed), slot A, no trial, plain setenv lines and
/// no block.
#[test]
fn stock_mode_image_restores_70mais_bootcmd() {
    let (k, s, v) = (kernel(0x215217), slot(0x400000), vend(0x100000));
    let i = Inputs {
        kernel: &k,
        slot: &s,
        vendor: &v,
        misc: None,
        packtime: "20261220120000",
        boot: &bootenv::STOCK,
    };
    let img = image::pack(&i).unwrap();
    image::verify_packed(&img, &i).unwrap();
    let p = image::parse(&img).unwrap();
    let names: Vec<&str> = p.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["kernel.es", "rootfs.es", "customer.es"]);
    assert!(!p.script.contains("env import"), "{}", p.script);
    assert_eq!(
        set_config(&p.script),
        [
            "setenv dtt_len_a 0x400000",
            "setenv dtt_slot a",
            "setenv dtt_try",
            "setenv bootcmd 'bootlogo 0 0 0 0; nand read.e 0x22000000 KERNEL 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000;nand read.e 0x22000000 RECOVERY 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000",
            "setenv PackTime 20261220120000",
            "saveenv",
        ]
    );
    assert_eq!(
        bootenv::check(&p.script, &img).unwrap(),
        (bootenv::STOCK, 0x400000)
    );
    // verify_packed refuses an image whose environment is not the one asked for.
    let other = Inputs { boot: &ab(), ..i };
    assert!(image::verify_packed(&img, &other).is_err());
}

/// [`CAMERA_ARGS`] with its first vendor word replaced by 70mai's media heap word (the same
/// length, so still 489 bytes with mtdparts).
fn heap_args() -> String {
    CAMERA_ARGS.replace(
        "vendor_00=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000",
    )
}

/// `--mma-heap`: the recovery image can set the kernel's media heap. It writes 70mai's own
/// `setenv bootargs` line, unquoted so U-Boot expands `$(mtdparts)` as 70mai's script does,
/// with only the heap size changed; `check` reads the size back. `stock` gives 70mai's line.
#[test]
fn stock_mode_image_can_set_the_media_heap() {
    use fwpack::uboot;
    let a = bootenv::heap_bootargs(&heap_args(), 0x1000_0000).unwrap();
    assert_eq!(a, heap_args().replace("sz=0x17E9C000", "sz=0x10000000"));
    assert_eq!(
        bootenv::heap_bootargs(&heap_args(), bootenv::STOCK_HEAP).unwrap(),
        heap_args()
    );
    assert_eq!(bootenv::parse_heap("stock"), Ok(bootenv::STOCK_HEAP));
    let boot = BootEnv::Stock {
        bootargs: Some(a.clone()),
    };
    assert_eq!(boot.heap(), Some(0x1000_0000));
    let (k, s, v) = (kernel(0x215217), slot(0x4bd000), vend(0x100000));
    let i = Inputs {
        kernel: &k,
        slot: &s,
        vendor: &v,
        misc: None,
        packtime: "20261221120000",
        boot: &boot,
    };
    let img = image::pack(&i).unwrap();
    image::verify_packed(&img, &i).unwrap();
    let p = image::parse(&img).unwrap();
    let cfg = set_config(&p.script);
    assert_eq!(cfg[0], format!("setenv bootargs {a}"));
    assert_eq!(cfg[1], "setenv dtt_len_a 0x4bd000");
    assert_eq!(
        bootenv::check(&p.script, &img).unwrap(),
        (boot.clone(), 0x4bd000)
    );
    let ((line, _, _), problems) = bootenv::limits(&p.script, &boot, 0x4bd000);
    assert!(problems.is_empty(), "{problems:?}");
    assert!(line <= uboot::TOKEN_MAX, "{line}");
    // As the camera's: 489 bytes once U-Boot puts in mtdparts.
    let expanded = a.replace("$(mtdparts)", &format!("mtdparts={CAMERA_MTDPARTS}"));
    assert_eq!(expanded.len(), 489);
    // The A/B mode carries the size into dtt_args.
    let d = bootenv::dtt_args(&a).unwrap();
    assert!(d.contains("sz=0x10000000 "), "{d}");
    assert_eq!(BootEnv::Ab { dtt_args: d }.heap(), Some(0x1000_0000));
    // An image whose bootargs line was changed to a heap too small is refused.
    let bad = p.script.replace("sz=0x10000000", "sz=0x1000000");
    assert!(
        bootenv::check(&bad, &img)
            .unwrap_err()
            .contains("media heap")
    );
}

#[test]
fn media_heap_sizes_and_bootargs_out_of_range_are_refused() {
    for h in ["0x1000000", "0x20000000", "0x10000001", "256M", ""] {
        assert!(bootenv::parse_heap(h).is_err(), "{h}");
    }
    assert!(bootenv::heap_bootargs(&heap_args(), 0x17E9_D000).is_err());
    for a in [
        "LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x10000000",
        "LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x10000000; reset $(mtdparts)",
        "LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x10000000 x=${bootcmd} $(mtdparts)",
        "LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x10000000 'x $(mtdparts)",
        "mma_heap=mma_heap_name0,miu=0,sz=0x10000000 $(mtdparts)",
        "LX_MEM=0x1ffe0000 $(mtdparts)",
        "LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x10000000 mtdparts=nand0:1m(A) $(mtdparts)",
    ] {
        assert!(bootenv::check_bootargs(a).is_err(), "{a}");
    }
    assert!(bootenv::check_bootargs(&heap_args()).is_ok());
}

/// U-Boot 2015.01 runs at most 511 bytes per command string and per expanded `;` token
/// (CONFIG_SYS_CBSIZE 512), and 70mai's `bootm` copies `bootargs` into a 516-byte buffer to
/// append ` Acc=0 gsnr=0 upd=0`. With this camera's values every script line, every boot
/// command and every expanded token stays within 480 bytes, and the kernel command line within
/// 496.
#[test]
fn script_lines_fit_what_uboot_takes() {
    use fwpack::uboot;
    let expanded = CAMERA_ARGS.replace("$(mtdparts)", &format!("mtdparts={CAMERA_MTDPARTS}"));
    assert_eq!(expanded.len(), 489, "the camera's bootargs length");
    let args = bootenv::dtt_args(CAMERA_ARGS).unwrap();
    assert_eq!(args.len(), 460);
    assert!(
        !args.contains("loglevel=3"),
        "the duplicate loglevel is dropped"
    );
    assert!(args.contains("cma=2M loglevel=0 mtdparts="), "{args}");
    let env = BootEnv::Ab { dtt_args: args };
    for (len, cmdline) in [(0x4bd000u64, 489usize), (0x8C0000, 489), (0x8BFFFF, 492)] {
        let a = bootenv::slot_bootargs(&args_of(&env), "a", len);
        assert_eq!(a.len(), cmdline, "{a}");
        assert!(a.len() + uboot::VENDOR_APPEND.len() < 516);
    }
    let (k, s, v) = (kernel(0x215217), slot(0x4bd000), vend(0x100000));
    for boot in [env.clone(), bootenv::STOCK] {
        let img = image::pack(&Inputs {
            kernel: &k,
            slot: &s,
            vendor: &v,
            misc: None,
            packtime: "20261218203000",
            boot: &boot,
        })
        .unwrap();
        let p = image::parse(&img).unwrap();
        let ((line, token, cmdline), problems) = bootenv::limits(&p.script, &boot, 0x4bd000);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(line <= uboot::TOKEN_MAX && token <= uboot::TOKEN_MAX);
        if boot == env {
            // The longest boot command is `dtt_boot_b`; the longest script line is
            // `setenv bootcmd '<70mai's bootcmd>`.
            assert_eq!((line, token, cmdline), (229, 187, 492), "{boot:?}");
        } else {
            assert_eq!(cmdline, 0);
        }
        for l in p.script.lines() {
            assert!(l.len() <= uboot::TOKEN_MAX, "{l}");
        }
    }
    // The old design, `setenv bootargs ${dtt_args} initrd=… dtt.slot=a`, expands past 511
    // bytes: U-Boot cuts the token and the camera does not boot. The model sees it.
    let mut e = uboot::Env::new();
    e.insert("dtt_args".into(), args_of(&env));
    e.insert(
        "dtt_boot_a".into(),
        "setenv bootargs ${dtt_args} initrd=0x21000000,0x8c0000 ${dtt_args}; bootm 0x22000000"
            .into(),
    );
    assert!(!uboot::length_problems("run dtt_boot_a", &e).is_empty());
    // dtt_args that would not fit with the largest slot is refused.
    let long = CAMERA_ARGS.replace("cma=2M", "cma=2M-pad1");
    assert!(bootenv::dtt_args(&long).unwrap_err().contains("516-byte"));
    // And a script line over the limit is refused.
    let h = "#PackTime 20261218203000,spinand\n";
    let long = format!(
        "{h}# {}\n{}",
        "x".repeat(bootenv::LINE_MAX),
        image::END_OF_SCRIPT
    );
    assert!(image::check_script(&long).is_err());
}

fn args_of(env: &BootEnv) -> String {
    match env {
        BootEnv::Ab { dtt_args } => dtt_args.clone(),
        BootEnv::Stock { .. } => String::new(),
    }
}

/// `check` (and every path that writes an image: pack, verify_packed, check_ours)
/// refuses any boot-slot line or block byte that is not exactly what pack writes.
#[test]
fn check_refuses_a_changed_boot_environment() {
    let (img, _, s, _) = packed();
    let p = image::parse(&img).unwrap();
    let good = p.script.clone();
    image::check_script(&good).unwrap();
    bootenv::check(&good, &img).unwrap();
    let sec = p
        .sections
        .iter()
        .find(|x| x.name == bootenv::ENV_SECTION)
        .unwrap()
        .clone();
    let (size, off) = (format!("{:#x}", sec.size), format!("{:#x}", sec.offset));
    let edits: Vec<(String, String)> = vec![
        (
            format!("env import -t 0x21000000 {size}"),
            format!("env import -d -t 0x21000000 {size}"),
        ),
        (
            format!("env import -t 0x21000000 {size}"),
            "env import -t 0x21000000".into(),
        ),
        (
            format!("env import -t 0x21000000 {size}"),
            format!("env import -t 0x21000000 {size}; nand erase.part UBOOT0"),
        ),
        (
            format!("env import -t 0x21000000 {size}\n"),
            format!("env import -t 0x21000000 {size}\nsetenv dtt_extra 1\n"),
        ),
        (
            format!("{size} {off}"),
            format!("{size} {:#x}", sec.offset + 0x1000),
        ),
        (
            format!("SdUpgradeImage) {size}"),
            format!("SdUpgradeImage) {:#x}", sec.size - 1),
        ),
        ("setenv bootcmd '".into(), "setenv bootcmd ".into()),
        (
            "setenv bootcmd '".into(),
            "setenv bootcmd 'bootlogo 0 0 0 0; ".into(),
        ),
        // moved away from PackTime, or set twice
        (
            "# File Partition: set_config\n".into(),
            "# File Partition: set_config\nsetenv initrd_block 110\n".into(),
        ),
        ("saveenv\n%".into(), "saveenv\nsetenv dtt_slot a\n%".into()),
        // loaded from another section
        (
            "# File Partition: dtt_env.es\n".into(),
            "# File Partition: customer.es\n".into(),
        ),
    ];
    for (from, to) in edits {
        assert!(good.contains(&from), "{from}");
        let bad = good.replacen(&from, &to, 1);
        assert!(
            image::check_script(&bad).is_err() || bootenv::check(&bad, &img).is_err(),
            "accepted: {from:?} -> {to:?}"
        );
    }
    // Any change to the block.
    let len = format!("{:#x}", s.len());
    let block_edits: Vec<(String, String)> = vec![
        (format!("dtt_len_a={len}"), "dtt_len_a=0x780000".into()),
        (
            format!(",{len} dtt.slot=a"),
            format!(",{} dtt.slot=a", len.replace("0x", "0X")),
        ),
        ("dtt_slot=a".into(), "dtt_slot=b".into()),
        ("dtt_try=\n".into(), "dtt_try=b3\n".into()),
        ("dtt_try=\n".into(), "".into()),
        ("dtt_t_=echo\n".into(), "dtt_t_=echo\ndtt_x=1\n".into()),
        (
            "dtt.slot=a; nand read.e".into(),
            "dtt.slot=a; nand write.e".into(),
        ),
        (
            "rootfs ${dtt_len_a}; nand".into(),
            "rootfs ${dtt_len_a}; nand erase.chip; nand".into(),
        ),
        (
            " panic=5\n".into(),
            " panic=5 initrd=0x21000000,0x900000\n".into(),
        ),
        ("(ROOTFS_B)".into(), "(ROOTFS_B),0x10(X)".into()),
        (
            "run dtt_boot_a; run dtt_boot_b\n".into(),
            "run dtt_boot_a\n".into(),
        ),
        ("\n\0".into(), "\nbootdelay=0\n\0".into()),
    ];
    let start = sec.offset;
    let text = std::str::from_utf8(&img[start..start + sec.size]).unwrap();
    for (from, to) in block_edits {
        if !text.contains(&from) {
            continue; // only some edits apply to this length
        }
        let changed = text.replacen(&from, &to, 1);
        let mut bad = img.clone();
        let b = changed.as_bytes();
        // Same section size (padding to the next section), the script's size unchanged.
        if b.len() > sec.size {
            bad.splice(start..start + sec.size, b[..sec.size].iter().copied());
        } else {
            bad[start..start + b.len()].copy_from_slice(b);
            for x in &mut bad[start + b.len()..start + sec.size] {
                *x = 0;
            }
        }
        assert!(
            bootenv::check(&good, &bad).is_err(),
            "accepted block: {from:?} -> {to:?}"
        );
    }
    // An image without the reset (the images before this change) fails `check`.
    let cut: String = good
        .lines()
        .filter(|l| !bootenv::is_env_line(l) && !l.starts_with("fatload"))
        .map(|l| format!("{l}\n"))
        .collect();
    image::check_script(&cut).unwrap();
    assert!(
        bootenv::check(&cut, &img)
            .unwrap_err()
            .contains("does not reset")
    );
}

/// `dtt_args` from the stock bootargs: what `dtt-updater arm` makes from the camera's.
#[test]
fn dtt_args_from_stock_bootargs() {
    assert_eq!(
        bootenv::dtt_args(
            "ubi.mtd=UBI,2048 initrd=0x21000000,0x900000 panic=1 dtt.slot=b loglevel=0 $(mtdparts)"
        )
        .unwrap(),
        format!(
            "ubi.mtd=UBI,2048 loglevel=0 mtdparts={} panic=5",
            bootenv::MTDPARTS
        )
    );
    for bad in [
        "ubi.mtd=UBI,2048",          // no mtdparts
        "a $(mtdparts) $(mtdparts)", // twice
        "a $(mtdparts) x;nand",      // a command separator
        "a 'b $(mtdparts)",          // a quote
        "a ${bootcmd} $(mtdparts)",  // another variable
    ] {
        assert!(bootenv::dtt_args(bad).is_err(), "accepted {bad}");
    }
    let script = "#PackTime 1,spinand\nsetenv bootargs a $(mtdparts)\nsetenv bootargs b\n";
    assert!(bootenv::stock_bootargs(script).is_err(), "twice");
    assert_eq!(
        bootenv::stock_bootargs("setenv bootargs  x y \n").unwrap(),
        "x y"
    );
    assert!(bootenv::stock_bootargs("saveenv\n").is_err());
}
