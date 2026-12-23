//! A synthetic stock update image for tests: the shape of the stock
//! `FW_DR2800.bin` (a script that writes the boot chain like the stock one,
//! kernel, rootfs cpio, MISC littlefs, customer squashfs) with made-up content.
//! Not one byte of it comes from 70mai firmware (D9), so it may be committed,
//! copied to test machines and used by the site's page tests.
//!
//! Its PackTime is [`crate::sdcard::SYNTH_PACKTIME`]; only builds with the
//! `test-stock` feature accept it as a stock image.

use crate::sdcard::SYNTH_PACKTIME;
use crate::tree::{Kind, Node, Tree};
use crate::{lfs, sqfs, vendor};
use std::collections::BTreeMap;
use std::io::Write;

/// The stock `demo.sh` lines `bringup_from_demo` knows, in the stock order.
pub const DEMO: &str = "echo 2 > /dev/apk_nand_protect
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

/// A stock-shaped `ApkAp.sh` with its `checkModule()`.
pub const APKAP: &str = "getX(){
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

const RCS: &str = "mdev -s\nlfs --block_size=131072 --block_cycles=500 --block_count=36 /dev/mtdblock10 /misc\nbusybox telnetd&\n";

/// MISC file names: `config.ini`, the seven pictures it names, and `factory.sh`.
pub const MISC_PICTURES: [&str; 7] = [
    "boot0_480x854.jpg",
    "updating.jpg",
    "update_ok.jpg",
    "update_fail.jpg",
    "update_comf.jpg",
    "update_in_dc.jpg",
    "boot_in_dc.jpg",
];

/// Deterministic filler: half compressible text, half xorshift noise.
fn fill(seed: u32, n: usize) -> Vec<u8> {
    const TEXT: &[u8] = b"synthetic content, not from any vendor image. ";
    let mut x = seed | 1;
    (0..n)
        .map(|i| {
            if (i / 4096) % 2 == 0 {
                TEXT[i % TEXT.len()]
            } else {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            }
        })
        .collect()
}

/// A JPEG-looking placeholder (SOI + APP0 marker, then text).
fn jpeg(tag: &str) -> Vec<u8> {
    let mut v = vec![0xff, 0xd8, 0xff, 0xe0];
    v.extend_from_slice(format!("synthetic picture {tag}").as_bytes());
    v.extend_from_slice(&[0xff, 0xd9]);
    v
}

/// A 4-bit BMP watermark with all pixels 0xFF.
fn bmp(w: u32, h: u32) -> Vec<u8> {
    let row = (w as usize * 4).div_ceil(32) * 4;
    let off = 54 + 64;
    let mut b = vec![0u8; off + row * h as usize];
    b[..2].copy_from_slice(b"BM");
    let n = b.len() as u32;
    b[2..6].copy_from_slice(&n.to_le_bytes());
    b[10..14].copy_from_slice(&(off as u32).to_le_bytes());
    b[14..18].copy_from_slice(&40u32.to_le_bytes());
    b[18..22].copy_from_slice(&w.to_le_bytes());
    b[22..26].copy_from_slice(&h.to_le_bytes());
    b[26..28].copy_from_slice(&1u16.to_le_bytes());
    b[28..30].copy_from_slice(&4u16.to_le_bytes());
    b[off..].fill(0xff);
    b
}

/// A gzip newc cpio archive of (name, mode, mtime, data).
pub fn cpio_gz(entries: &[(&str, u32, u32, Vec<u8>)]) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut push = |name: &str, mode: u32, mtime: u32, data: &[u8]| {
        let h = format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            1,
            mode,
            0,
            0,
            1,
            mtime,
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
    for (n, m, t, d) in entries {
        push(n, *m, *t, d);
    }
    push("TRAILER!!!", 0, 0, b"");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&raw).expect("memory");
    gz.finish().expect("memory")
}

/// The stock-shaped rootfs: `/lib`, `/bootconfig` with `demo.sh`, the sounds and
/// watermarks the strip removes, `/bin/lfs`, `/etc/init.d/rcS`.
pub fn rootfs() -> Vec<u8> {
    let t = 1_770_000_000;
    let mut e: Vec<(String, u32, u32, Vec<u8>)> = vec![
        ("lib".into(), 0o040755, t, vec![]),
        ("lib/libc.so.6".into(), 0o100755, t, fill(1, 300_000)),
        (
            "lib/ld-linux-armhf.so.3".into(),
            0o120777,
            t,
            b"ld-2.30.so\0".to_vec(),
        ),
        ("lib/ld-2.30.so".into(), 0o100755, t, fill(2, 9000)),
        ("bootconfig".into(), 0o040755, t, vec![]),
        (
            "bootconfig/demo.sh".into(),
            0o100755,
            t,
            DEMO.as_bytes().to_vec(),
        ),
        (
            "bootconfig/modules/4.9.84/mhal.ko".into(),
            0o100644,
            t,
            fill(3, 150_000),
        ),
        ("bootconfig/bin/cardv".into(), 0o104755, t, fill(4, 70_000)),
        (
            "bootconfig/terminfo/v/vt100".into(),
            0o100644,
            t,
            fill(6, 1200),
        ),
        ("bin/lfs".into(), 0o100755, t, fill(7, 40_000)),
        (
            "etc/init.d/rcS".into(),
            0o100755,
            t,
            RCS.as_bytes().to_vec(),
        ),
        ("dev/console".into(), 0o020600, t, vec![]),
    ];
    for (p, _) in vendor::DROP_BOOTCONFIG {
        match *p {
            p if p.starts_with("terminfo") => {}
            // A directory of ADAS data in the stock image.
            "bin/adas" => {
                e.push(("bootconfig/bin/adas".into(), 0o040755, t, vec![]));
                e.push((
                    "bootconfig/bin/adas/2102136405363718.dat".into(),
                    0o100644,
                    t,
                    fill(5, 5000),
                ));
            }
            p => e.push((format!("bootconfig/{p}"), 0o100644, t, fill(8, 300))),
        }
    }
    for m in vendor::WATERMARKS {
        e.push((format!("bootconfig/bin/{m}"), 0o100644, t, bmp(176, 48)));
    }
    let refs: Vec<(&str, u32, u32, Vec<u8>)> = e
        .iter()
        .map(|(a, b, c, d)| (a.as_str(), *b, *c, d.clone()))
        .collect();
    cpio_gz(&refs)
}

/// The stock-shaped customer tree: every kept entry and some of each dropped kind.
pub fn customer_tree() -> Tree {
    let t = 1_770_000_000;
    let mut tree = Tree {
        root_mode: 0o775,
        root_mtime: t,
        nodes: BTreeMap::new(),
    };
    let mut file = |p: &str, d: Vec<u8>, mode: u32| {
        tree.put(
            p,
            Node {
                kind: Kind::File(d),
                mode,
                mtime: t,
            },
        )
        .expect("synthetic tree");
    };
    file(
        "modules/4.9.84/big.ko",
        fill(9, 3 * sqfs::BLOCK_SIZE + 777),
        0o644,
    );
    file("modules/4.9.84/x.ko", fill(10, 900), 0o644);
    file("wifi/nvconf", fill(11, 20_000), 0o755);
    file("wifi/lib/cfg80211.ko", fill(12, 2000), 0o644);
    file("wifi/lib/mac80211.ko", fill(13, 2000), 0o644);
    file("wifi/lib/ssv6x5x.ko", fill(14, 2000), 0o644);
    file(
        "wifi/lib/ssv6x5x-wifi.cfg",
        b"hw_mac=00:00:00:00:00:00\n".to_vec(),
        0o644,
    );
    file("wifi/lib/libnl-3.so.200", fill(15, 3000), 0o755);
    file(
        "wifi/webserver/www/cgi-bin/cgi_config.bin",
        fill(16, 512),
        0o644,
    );
    file(
        "wifi/webserver/www/cgi-bin/net_config.bin",
        fill(17, 512),
        0o644,
    );
    file(
        "wifi/webserver/www/cgi-bin/Config.cgi",
        fill(18, 100),
        0o755,
    );
    file("wifi/webserver/conf/self.key", fill(19, 100), 0o600);
    file("wifi/ApkAp.sh", APKAP.as_bytes().to_vec(), 0o755);
    file("wifi/hostapd", fill(20, 4000), 0o755);
    file("UI/bin/zkgui", fill(21, 10_000), 0o775);
    file("audio/x.wav", fill(22, 5000), 0o644);
    file("audios/eng/a.wav", fill(23, 5000), 0o644);
    file("ssh/sshd", fill(24, 3000), 0o755);
    file("gadget/serial.sh", fill(25, 300), 0o755);
    for p in ["htop", "i2c_read_write", "riux32_r", "riux32_w"] {
        file(p, fill(26, 600), 0o755);
    }
    for (p, to) in [
        ("wifi/cgi_config.bin", "/tmp/cgi_config.bin"),
        ("wifi/net_config.bin", "/tmp/net_config.bin"),
    ] {
        tree.put(
            p,
            Node {
                kind: Kind::Symlink(to.into()),
                mode: 0o777,
                mtime: t,
            },
        )
        .expect("synthetic tree");
    }
    tree.mkdir_all("config").expect("synthetic tree");
    tree.mkdir_all("etc").expect("synthetic tree");
    tree
}

/// The stock-shaped MISC littlefs: `config.ini` naming the seven pictures, the
/// pictures, `factory.sh`.
pub fn misc() -> Vec<u8> {
    let mut f = BTreeMap::new();
    let mut ini = String::from("[PANEL]\nm_wPanelWidth = 480\n[LOGO]\n");
    for (i, p) in MISC_PICTURES.iter().enumerate() {
        ini.push_str(&format!("m_sLogoFile{i} = {p}\n"));
        f.insert(p.to_string(), jpeg(&format!("stock {p}")));
    }
    f.insert("config.ini".to_string(), ini.into_bytes());
    f.insert("factory.sh".to_string(), b"#!/bin/sh\nexit 0\n".to_vec());
    lfs::build(&f).expect("synthetic MISC")
}

/// Our MISC pictures as the site gets them, synthetic.
pub fn misc_pictures() -> BTreeMap<String, Vec<u8>> {
    MISC_PICTURES
        .iter()
        .map(|p| (p.to_string(), jpeg(&format!("ours {p}"))))
        .collect()
}

/// A gzip "slot image".
pub fn slot() -> Vec<u8> {
    cpio_gz(&[(
        "init",
        0o100755,
        0,
        b"#!/bin/sh\necho synthetic slot\n".to_vec(),
    )])
}

/// An image with the stock script's shape: (section, payload, the commands after
/// its `fatload`). Payloads at 0x1000-aligned offsets from 0x4000, MD5 trailer.
pub fn stock_image(packtime: &str, sections: &[(&str, Vec<u8>, &str)]) -> Vec<u8> {
    let mut off = 0x4000;
    let mut offs = Vec::new();
    for (_, d, _) in sections {
        offs.push(off);
        off = (off + d.len()).next_multiple_of(0x1000);
    }
    let mut s = format!("#PackTime {packtime},spinand\n\n");
    for ((name, d, cmds), o) in sections.iter().zip(&offs) {
        s += &format!(
            "# File Partition: {name}\nfatload mmc 0 0x21000000 $(SdUpgradeImage) {:#x} {o:#x}\n{}\n",
            d.len(),
            cmds.replace("{len}", &format!("{:#X}", d.len()))
        );
    }
    // The shape of the stock `set_config`: bootargs ending in `$(mtdparts)` (synthetic
    // values), then bootcmd with an opening quote only, then saveenv.
    s += "# File Partition: set_config\nsetenv bootargs ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 loglevel=0 $(mtdparts)\n";
    s += "setenv bootcmd ' bootlogo 0 0 0 0; bootm 0x22000000\nsaveenv\n";
    s += crate::image::END_OF_SCRIPT;
    let mut img = vec![0xffu8; off];
    img[..s.len()].copy_from_slice(s.as_bytes());
    for ((_, d, _), o) in sections.iter().zip(&offs) {
        img[*o..*o + d.len()].copy_from_slice(d);
    }
    img.extend_from_slice(format!("12345678#PackTime {}", &packtime[..6]).as_bytes());
    let n = img.len();
    let md5 = {
        use md5::{Digest, Md5};
        crate::image::hex_lower(&Md5::digest(&img))
    };
    img.extend_from_slice(format!(" MYMD5={md5} FILE_SIZE={n}\n").as_bytes());
    img
}

/// The synthetic stock `FW_DR2800.bin`.
pub fn stock() -> Vec<u8> {
    let mut kernel = vec![0x27, 0x05, 0x19, 0x56];
    kernel.extend_from_slice(&fill(30, 0x3000));
    let customer = sqfs::write(&customer_tree(), &mut |_, _| {}).expect("synthetic squashfs");
    stock_image(
        SYNTH_PACKTIME,
        &[
            (
                "cis.es",
                fill(31, 0x500),
                "writecis 0x21000000 0x21800000 0 0 0 5",
            ),
            (
                "ipl.es",
                fill(32, 0x400),
                "nand erase.part IPL0\nnand write.e 0x21000000 IPL0 {len}",
            ),
            (
                "uboot.es",
                fill(33, 0x800),
                "nand erase.part UBOOT0\nnand write.e 0x21000000 UBOOT0 {len}",
            ),
            (
                "kernel.es",
                kernel,
                "nand erase.part KERNEL\nnand write.e 0x21000000 KERNEL {len}",
            ),
            (
                "rootfs.es",
                rootfs(),
                "nand erase.part rootfs\nnand write.e 0x21000000 rootfs {len}",
            ),
            (
                "misc.es",
                misc(),
                "nand erase.part MISC\nnand write.e 0x21000000 MISC {len}",
            ),
            (
                "customer.es",
                customer,
                "nand erase.part customer\nnand write.e 0x21000000 customer {len}",
            ),
        ],
    )
}
