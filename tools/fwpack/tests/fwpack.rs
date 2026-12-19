//! Synthetic inputs only: no vendor file is ever in the repository (D9).

use dtt_core::voicepack;
use fwpack::image::{self, Inputs};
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

fn packed() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let (k, s, v) = (kernel(0x215217), slot(0x6A7000 + 5), vend(0x2700123));
    let img = image::pack(&Inputs {
        kernel: &k,
        slot: &s,
        vendor: &v,
        misc: None,
        packtime: "20261218203000",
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
    assert_eq!(names, ["kernel.es", "rootfs.es", "customer.es"]);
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
    let tail: Vec<&str> = p.script.lines().rev().take(4).collect();
    assert_eq!(
        tail,
        [
            image::END_OF_SCRIPT.trim_end(),
            "saveenv",
            "setenv PackTime 20261218203000",
            "# File Partition: set_config",
        ]
    );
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

#[test]
fn script_never_touches_boot_chain_or_ubi() {
    let (img, ..) = packed();
    let p = image::parse(&img).unwrap();
    for bad in [
        "IPL", "UBOOT", "CIS", "writecis", "KEY_CUST", "MISC", "UBI", "ubi ", "mtdparts",
        "bootargs", "bootcmd",
    ] {
        assert!(
            !p.script.contains(bad),
            "script contains {bad}:\n{}",
            p.script
        );
    }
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
    })
    .unwrap();
    let p = image::parse(&img).unwrap();
    let names: Vec<&str> = p.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["kernel.es", "rootfs.es", "misc.es", "customer.es"]);
    assert_eq!(image::payload(&img, &p, "misc.es").unwrap(), &m[..]);
    assert_eq!(image::payload(&img, &p, "customer.es").unwrap(), &v[..]);
    assert!(p.script.contains(&format!(
        "nand erase.part MISC\nnand write.e 0x21000000 MISC {:#X}\n",
        m.len()
    )));
    image::check_script(&p.script).unwrap();
    image::check_packtime(&p.script).unwrap();
    image::check_trailer(&img).unwrap();
    // Still never the boot chain, KEY_CUST or UBI.
    for bad in [
        "IPL", "UBOOT", "CIS", "KEY_CUST", "UBI", "mtdparts", "bootcmd",
    ] {
        assert!(!p.script.contains(bad), "{bad}");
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
    let d = tempfile::tempdir().unwrap();
    let n = vendor::extract_subtree(&e, "lib", d.path()).unwrap();
    assert_eq!(n, 2);
    assert_eq!(std::fs::read(d.path().join("libc.so.6")).unwrap(), b"ELF");
    assert_eq!(
        std::fs::read_link(d.path().join("ld-linux-armhf.so.3"))
            .unwrap()
            .to_str(),
        Some("ld-2.30.so")
    );
    assert!(!d.path().join("passwd").exists());
}

#[test]
fn cpio_refuses_escaping_paths() {
    let gz = newc(&[("lib/../../evil", 0o100644, b"x")]);
    let e = vendor::read_cpio_gz(&gz).unwrap();
    let d = tempfile::tempdir().unwrap();
    assert!(vendor::extract_subtree(&e, "lib", d.path()).is_err());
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
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    let pack = test_pack();
    let d = tempfile::tempdir().unwrap();
    let p = vendor::add_voice(d.path(), &pack).unwrap();
    assert_eq!(p.header.clips.len(), voicepack::REQUIRED_CLIPS.len());
    let f = d.path().join(".dtt/voice/en.dttvoice");
    assert_eq!(vendor::VOICE_PATH, ".dtt/voice/en.dttvoice");
    assert_eq!(std::fs::read(&f).unwrap(), pack);
    assert_eq!(mode(&f), 0o644);
    assert_eq!(mode(&d.path().join(".dtt")), 0o755);
    assert_eq!(mode(&d.path().join(".dtt/voice")), 0o755);
}

#[test]
fn voice_pack_refuses_bad_packs_and_a_stock_dtt() {
    let pack = test_pack();
    let d = tempfile::tempdir().unwrap();
    // Not a pack, cut short, one byte of audio changed: nothing is written.
    let mut flipped = pack.clone();
    *flipped.last_mut().unwrap() ^= 1;
    for bad in [&b"not a pack"[..], &pack[..pack.len() - 1], &flipped[..]] {
        assert!(vendor::check_voice(bad).is_err());
        assert!(vendor::add_voice(d.path(), bad).is_err());
        assert!(!d.path().join(".dtt").exists());
    }
    // Over the camera's limit.
    assert!(vendor::check_voice(&vec![0u8; voicepack::MAX_PACK_BYTES + 1]).is_err());
    // The stock tree already has a .dtt: refused, and its content left alone.
    std::fs::create_dir(d.path().join(".dtt")).unwrap();
    std::fs::write(d.path().join(".dtt/x"), b"stock").unwrap();
    assert!(vendor::add_voice(d.path(), &pack).is_err());
    assert!(!d.path().join(".dtt/voice").exists());
    assert_eq!(std::fs::read(d.path().join(".dtt/x")).unwrap(), b"stock");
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

fn put(root: &std::path::Path, rel: &str, n: usize) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, vec![7u8; n]).unwrap();
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    v.sort();
    v
}

/// A synthetic stock customer with every kept entry and some dropped ones.
fn customer() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for k in vendor::KEEP_CUSTOMER {
        std::fs::create_dir_all(d.path().join(k)).unwrap();
    }
    for k in vendor::KEEP_WIFI {
        put(&d.path().join("wifi"), k, 10);
    }
    put(d.path(), "modules/4.9.84/x.ko", 10);
    put(d.path(), "UI/bin/zkgui", 100);
    put(d.path(), "audios/eng/a.wav", 50);
    put(d.path(), "htop", 30);
    put(d.path(), "wifi/hostapd", 40);
    put(d.path(), "wifi/ApkAp.sh", 5);
    put(d.path(), "wifi/lib/libnl-3.so.200", 20);
    put(d.path(), "wifi/webserver/conf/self.key", 3);
    put(d.path(), "wifi/webserver/www/cgi-bin/Config.cgi", 2);
    put(d.path(), ".vendor/lib/libc.so", 1);
    put(d.path(), ".dtt/voice/en.dttvoice", 1);
    d
}

#[test]
fn customer_is_cut_to_what_cardv_needs() {
    let d = customer();
    let s = vendor::strip_customer(d.path()).unwrap();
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
        names(d.path()),
        vec![".dtt", ".vendor", "config", "etc", "modules", "wifi"]
    );
    assert_eq!(
        names(&d.path().join("wifi")),
        vec![
            "cgi_config.bin",
            "lib",
            "net_config.bin",
            "nvconf",
            "webserver"
        ]
    );
    assert_eq!(
        names(&d.path().join("wifi/webserver/www/cgi-bin")),
        vec!["cgi_config.bin", "net_config.bin"]
    );
    assert!(d.path().join("modules/4.9.84/x.ko").exists());
}

#[test]
fn customer_strip_refuses_unknown_or_missing_entries() {
    let d = customer();
    put(d.path(), "new_daemon", 1);
    let e = vendor::strip_customer(d.path()).unwrap_err();
    assert!(e.contains("unknown entry \"new_daemon\""), "{e}");
    assert!(
        d.path().join("UI/bin/zkgui").exists(),
        "nothing removed on error"
    );

    let d = customer();
    std::fs::remove_file(d.path().join("wifi/nvconf")).unwrap();
    let e = vendor::strip_customer(d.path()).unwrap_err();
    assert!(e.contains("wifi/nvconf"), "{e}");
    assert!(d.path().join("htop").exists(), "nothing removed on error");
}

/// A BMP like the stock watermarks: 54-byte header, `pal` palette bytes, pixels of `fill`.
fn bmp(w: u32, h: u32, bpp: u16, pal: usize, fill: u8) -> Vec<u8> {
    let row = (w as usize * bpp as usize).div_ceil(32) * 4;
    let off = 54 + pal;
    let mut b = vec![0u8; off + row * h as usize];
    b[..2].copy_from_slice(b"BM");
    let n = b.len() as u32;
    b[2..6].copy_from_slice(&n.to_le_bytes());
    b[10..14].copy_from_slice(&(off as u32).to_le_bytes());
    b[14..18].copy_from_slice(&40u32.to_le_bytes());
    b[18..22].copy_from_slice(&w.to_le_bytes());
    b[22..26].copy_from_slice(&h.to_le_bytes());
    b[26..28].copy_from_slice(&1u16.to_le_bytes());
    b[28..30].copy_from_slice(&bpp.to_le_bytes());
    for (i, x) in b[54..off].iter_mut().enumerate() {
        *x = i as u8 | 1;
    }
    b[off..].fill(fill);
    b
}

#[test]
fn watermark_bitmaps_keep_their_header_and_lose_their_pixels() {
    for (w, h, bpp, pal) in [(352, 92, 4, 64), (72, 20, 4, 64), (120, 32, 16, 0)] {
        let src = bmp(w, h, bpp, pal, 0xFF);
        let out = vendor::blank_bmp(&src).unwrap();
        assert_eq!(out.len(), src.len());
        assert_eq!(out[..54 + pal], src[..54 + pal], "header and palette kept");
        assert!(out[54 + pal..].iter().all(|&x| x == 0));
    }
    assert!(vendor::blank_bmp(b"PNG").is_err());
    assert!(vendor::blank_bmp(&bmp(8, 8, 24, 0, 1)).is_err(), "24-bit");
    let mut rle = bmp(8, 8, 4, 64, 1);
    rle[30] = 2;
    assert!(vendor::blank_bmp(&rle).is_err(), "RLE");
    let short = bmp(352, 92, 4, 64, 1);
    assert!(
        vendor::blank_bmp(&short[..short.len() - 1]).is_err(),
        "truncated"
    );
}

#[test]
fn bootconfig_loses_sounds_and_watermark() {
    let d = tempfile::tempdir().unwrap();
    for (p, _) in vendor::DROP_BOOTCONFIG {
        put(d.path(), p, 10);
    }
    for p in vendor::BLANK_BMPS {
        let f = d.path().join(p);
        std::fs::write(f, bmp(176, 48, 4, 64, 0xFF)).unwrap();
    }
    put(d.path(), "bin/cardv", 10);
    put(d.path(), "bin/adas.dat", 10);
    let s = vendor::strip_bootconfig(d.path()).unwrap();
    assert_eq!(s.len(), vendor::DROP_BOOTCONFIG.len());
    assert!(
        s.iter()
            .all(|s| s.bytes == 10 && s.path.starts_with("bootconfig/"))
    );
    for (p, _) in vendor::DROP_BOOTCONFIG {
        assert!(!d.path().join(p).exists(), "{p}");
    }
    for p in vendor::BLANK_BMPS {
        let b = std::fs::read(d.path().join(p)).unwrap();
        assert!(b[54 + 64..].iter().all(|&x| x == 0), "{p}");
    }
    assert!(d.path().join("bin/cardv").exists() && d.path().join("bin/adas.dat").exists());

    let missing = tempfile::tempdir().unwrap();
    put(missing.path(), "bin/scan.wav", 1);
    assert!(vendor::strip_bootconfig(missing.path()).is_err());
    assert!(
        missing.path().join("bin/scan.wav").exists(),
        "nothing removed on error"
    );
}
