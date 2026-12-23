//! Tests for phase0.sh (against a fake /proc, /sys, /dev tree) and phase0-host.
//!
//!   cargo test -p phase0-host                    # sh and dash (if installed)
//!   PHASE0_DOCKER=1 cargo test -p phase0-host    # also busybox ash in alpine:3.20 (no network)
//!
//! Temp files go to $PHASE0_TEST_TMP if set, else the system temp folder.

use md5::{Digest, Md5};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

const HERE: &str = env!("CARGO_MANIFEST_DIR");
const HOST: &str = env!("CARGO_BIN_EXE_phase0-host");
const PARTS: [(&str, &str, usize); 4] = [
    ("mtd0", "IPL0", 0x40000),
    ("mtd1", "ENV", 0x40000),
    ("mtd2", "KERNEL", 0x80000),
    ("mtd3", "UBI", 0x80000),
];
const ERASE: usize = 0x20000;
/// `/proc/self/auxv` of an ARMv7 Cortex-A7: AT_HWCAP (16) and AT_HWCAP2 (26), then AT_NULL.
const AUXV: [(u32, u32); 4] = [(6, 4096), (16, 0x0017_b0d7), (26, 0x10), (0, 0)];
const IW_PHY: &str = "Wiphy phy0
\tSupported Ciphers:
\t\t* CCMP (00-0f-ac:4)
\tSupported interface modes:
\t\t * managed
\t\t * AP
\tBand 2:
\t\tFrequencies:
\t\t\t* 5180 MHz [36] (20.0 dBm)
\t\t\t* 5200 MHz [40] (20.0 dBm)
\t\t\t* 5260 MHz [52] (20.0 dBm) (radar detection)
";
const PACKTIME: &str = "20260824145138";
/// The fake hotspot passphrase and SSID: neither may appear anywhere in the output.
const PASS: &str = "57193824";
const SSID: &str = "70mai_A800S_AP_532c";
const STUBS: [(&str, &str); 11] = [
    (
        "dmesg",
        r#"echo "[    0.000000] Linux version 4.9.84 (fake)""#,
    ),
    ("lsmod", r#"echo "mhal 1 0 - Live 0xbf000000""#),
    (
        "iw",
        r#"case "$1" in phy | list) cat "$PHASE0_ROOT/../iw_phy.txt" ;; *) echo "iw stub $*" ;; esac"#,
    ),
    (
        "nvconf",
        r#"case "$3" in
wireless.ap.wpa.psk) echo "wireless.ap.wpa.psk=57193824;;" ;;
Camera.Menu.WifiPasswd) echo "57193824" ;;
wireless.ap.ssid) echo "wireless.ap.ssid=70mai_A800S_AP_532c;;" ;;
CFG.*) echo "" ;;
*) echo "stub-$3" ;;
esac"#,
    ),
    (
        "netstat",
        r#"echo "tcp 0 0 0.0.0.0:554 0.0.0.0:* LISTEN 42/cardv""#,
    ),
    // Only -v may ever be run; markers after `exit` are what `strings` finds.
    (
        "hostapd",
        "[ \"$1\" = -v ] || echo \"$*\" >>\"$PHASE0_ROOT/../RAN\"\necho 'hostapd v2.7' >&2\nexit 1\nsae_groups\nap_isolate\nbssid\ncountry_code\nieee80211n",
    ),
    (
        "wpa_supplicant",
        "[ \"$1\" = -v ] || echo \"$*\" >>\"$PHASE0_ROOT/../RAN\"\necho 'wpa_supplicant v2.7'\nexit 0\nsae_password",
    ),
    // Present only to be found by `command -v`; running it is a test failure.
    (
        "iptables-restore",
        "echo \"iptables-restore $*\" >>\"$PHASE0_ROOT/../RAN\"",
    ),
    (
        "top",
        r#"echo "Mem: stub"; echo "  PID USER STATUS COMMAND""#,
    ),
    ("free", r#"echo "total used free""#),
    ("ip", r#"echo "ip stub $*""#),
];
const FORBIDDEN: &[&str] = &[
    "flash_erase /dev/mtd6 0 0",
    "flash_eraseall /dev/mtd6",
    "nandwrite -p /dev/mtd6 k.img",
    "flashcp k.img /dev/mtd6",
    "ubiformat /dev/mtd12",
    "ubiupdatevol /dev/ubi0_0 x",
    "ubimkvol /dev/ubi0 -N x",
    "ubirmvol /dev/ubi0 -n 0",
    "ubiattach -m 12",
    "ubidetach -d 0",
    "fw_setenv bootcmd x",
    "/config/bin/fw_setenv PackTime 0",
    "mtd_debug erase /dev/mtd6 0 1",
    "echo 0 > /dev/apk_nand_protect",
    "dd if=k.img of=/dev/mtd6",
    r#"dd if=k of="$R/dev/mtd6""#,
    "cat k.img > /dev/mtd6",
    "cat k >>/dev/mtdblock6",
    "echo 1 > /sys/class/x/y",
    r#"echo 3 >"$R/proc/sys/vm/drop_caches""#,
    "echo rec 0 > /tmp/cardv_fifo",
    "nvconf set 0 Camera.Menu.VideoRes 1",
    "reboot",
    "poweroff",
    "halt",
    "insmod x.ko",
    "rmmod x",
    "modprobe g_serial",
    "umount /config",
    "rm -rf /config",
    "mkfs.vfat /dev/mmcblk0p1",
    "devmem 0x1f000000 32 1",
    "riu_w 3f 01 7b",
    "cat /dev/watchdog",
    "iw dev wlan0 scan",
    // network (FORBID_NET)
    "iptables -A INPUT -j DROP",
    "iptables-restore < rules",
    "/sbin/ip6tables -F",
    "nft add table inet x",
    "hostapd_cli -i wlan0 reload",
    "wpa_cli reconfigure",
    "hostapd -B /tmp/hostapd.conf",
    "/usr/sbin/wpa_supplicant -B -i wlan0 -c x",
    "ifconfig wlan0 down",
    "ifconfig wlan0 192.168.1.1 up",
    "ip link set wlan0 down",
    "ip addr add 10.0.0.1/24 dev wlan0",
    "ip route del default",
    "ip -4 addr flush dev wlan0",
    "iw dev wlan0 set channel 36",
    "iw dev wlan0 del",
    "iw dev wlan0 connect x",
    "iw phy phy0 interface add wlan1 type managed",
    "kill 42",
    "killall hostapd",
    "pkill cardv",
    "udhcpc -i wlan0",
    "udhcpd /customer/wifi/udhcpd-ap.conf",
    "ifup wlan0",
    "ifdown wlan0",
    "sysctl -w net.ipv4.ip_forward=1",
    "telnetd -l /bin/sh",
    "tcpsvd -vE 0.0.0.0 21 ftpd -w /",
    "sh /customer/wifi/ApkAp.sh start",
    "/customer/wifi/net_toggle.sh",
    ". /customer/scripts/cfg_common.sh",
    "/customer/wifi/cli",
    "rf 1 2",
];

fn script() -> PathBuf {
    Path::new(HERE).join("phase0.sh")
}

fn autorun() -> PathBuf {
    Path::new(HERE).join("autorun_phase0.sh")
}

fn which(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

/// `sh`, and `dash` when installed.
fn shells() -> Vec<&'static str> {
    ["sh", "dash"].into_iter().filter(|s| which(s)).collect()
}

fn write(path: &Path, data: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, data).expect("write");
}

fn write_exec(path: &Path, data: &str) {
    write(path, data);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn all_output(o: &Output) -> String {
    format!("{}{}", stdout(o), String::from_utf8_lossy(&o.stderr))
}

/// Deterministic filler bytes (xorshift64).
struct Rng(u64);

impl Rng {
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n)
            .map(|_| {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 >> 24) as u8
            })
            .collect()
    }
}

/// A U-Boot environment block: CRC32 then `k=v\0` pairs, zero padded.
fn env_blob(size: usize, env: &[(&str, &str)]) -> Vec<u8> {
    let mut body: Vec<u8> = env
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\0")
        .into_bytes();
    body.extend_from_slice(b"\0\0");
    body.resize(size - 4, 0);
    let mut out = crc32fast::hash(&body).to_le_bytes().to_vec();
    out.extend(body);
    out
}

/// A temp folder holding a fake camera: root/ (proc, sys, dev, etc, tmp, config, edog, misc), sd/, stub/.
struct Fake {
    base: PathBuf,
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn tempdir(prefix: &str) -> PathBuf {
    let parent = std::env::var_os("PHASE0_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let d = parent.join(format!("{prefix}{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("mkdir temp");
    d
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Fake {
    fn new() -> Fake {
        let f = Fake {
            base: tempdir("phase0-"),
        };
        f.build();
        f
    }

    fn root(&self) -> PathBuf {
        self.base.join("root")
    }

    fn sd(&self) -> PathBuf {
        self.base.join("sd")
    }

    fn build(&self) {
        let mut rnd = Rng(7);
        let (root, sd, stub) = (self.root(), self.sd(), self.base.join("stub"));
        fs::create_dir_all(&sd).expect("sd");
        let mut mtd = String::from("dev:    size   erasesize  name\n");
        for (dev, name, size) in PARTS {
            mtd += &format!("{dev}: {size:08x} {ERASE:08x} \"{name}\"\n");
            let data = match name {
                "ENV" => {
                    let mut d = env_blob(
                        0x20000,
                        &[
                            ("PackTime", PACKTIME),
                            ("bootcmd", "nand read.e 0x22000000 KERNEL 0x240000"),
                        ],
                    );
                    d.resize(size, 0xff);
                    d
                }
                "KERNEL" => {
                    let mut d = rnd.bytes(size / 2);
                    d.resize(size, 0xff);
                    d
                }
                _ => rnd.bytes(size),
            };
            write(&root.join("dev").join(dev), data);
            let n = &dev[3..];
            for (attr, val) in [
                ("name", name.to_string()),
                ("size", size.to_string()),
                ("erasesize", ERASE.to_string()),
                ("bad_blocks", "0".into()),
                ("ecc_failures", "0".into()),
                ("corrected_bits", "0".into()),
            ] {
                write(
                    &root.join(format!("sys/class/mtd/mtd{n}/{attr}")),
                    format!("{val}\n"),
                );
            }
        }
        let w = |p: &str, data: &str| write(&root.join(p), data);
        w("proc/mtd", &mtd);
        write(&root.join("dev/ubi0_0"), rnd.bytes(0x10000));
        w("sys/class/ubi/ubi0/mtd_num", "3\n");
        w("sys/class/ubi/ubi0_0/name", "miservice\n");
        w("sys/class/ubi/ubi0_0/data_bytes", "65536\n");
        w("etc/fw_env.config", "/dev/mtd1 0x0 0x20000 0x40000\n");
        write_exec(
            &root.join("etc/fw_printenv"),
            &format!("#!/bin/sh\necho PackTime={PACKTIME}\necho forceupd=0\n"),
        );
        for (d, f) in [
            ("config", "cgi_config.bin"),
            ("edog", "x.dat"),
            ("misc", "boot0_480x854.jpg"),
        ] {
            w(&format!("{d}/{f}"), "data\n");
        }
        w("proc/uptime", "100.00 50.00\n");
        w(
            "proc/stat",
            "cpu  100 0 50 800 10 0 0 0 0 0\ncpu0 50 0 25 400 5 0 0 0 0 0\ncpu1 50 0 25 400 5 0 0 0 0 0\nctxt 1\n",
        );
        w(
            "proc/meminfo",
            "MemTotal:  120000 kB\nMemFree:  30000 kB\nMemAvailable:  60000 kB\nDirty:  100 kB\n",
        );
        w("proc/loadavg", "1.00 1.00 1.00 1/50 99\n");
        w(
            "proc/diskstats",
            " 179 0 mmcblk0 10 0 80 5 100 0 20480 500 0 400 505\n",
        );
        w(
            "proc/cmdline",
            "ubi.mtd=UBI,2048 rootfstype=ramfs LX_MEM=0x1ffe0000\n",
        );
        w("proc/version", "Linux version 4.9.84\n");
        w(
            "proc/cpuinfo",
            "processor : 0\nmodel name : ARMv7 Processor rev 5 (v7l)\n\
             Features : half thumb fastmult vfp edsp neon vfpv3 tls vfpv4 idiva idivt vfpd32 lpae\n\
             CPU implementer : 0x41\nCPU part : 0xc07\n",
        );
        // Network (step 7): sockets of cardv (RTSP 554) and goahead (80), udhcpd (67).
        let tcp_hdr = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        w(
            "proc/net/tcp",
            &format!(
                "{tcp_hdr}   0: 00000000:022A 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1001 1 c0000000 100 0 0 10 0\n\
                    1: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1002 1 c0000000 100 0 0 10 0\n"
            ),
        );
        w(
            "proc/net/udp",
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n\
               5: 00000000:0043 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 1005 2 c0000000 0\n",
        );
        w("proc/42/comm", "cardv\n");
        w("proc/43/comm", "goahead\n");
        w("proc/43/cmdline", "goahead\0");
        for (pid, fd, target) in [
            ("42", "3", "socket:[1001]"),
            ("42", "4", "/dev/null"),
            ("43", "5", "socket:[1002]"),
        ] {
            let d = root.join(format!("proc/{pid}/fd"));
            fs::create_dir_all(&d).expect("fd dir");
            std::os::unix::fs::symlink(target, d.join(fd)).expect("symlink");
        }
        let mut auxv = Vec::new();
        for (t, v) in AUXV {
            auxv.extend(t.to_le_bytes());
            auxv.extend(v.to_le_bytes());
        }
        write(&root.join("proc/self/auxv"), auxv);
        w(
            "tmp/hostapd.conf",
            &format!(
                "interface=wlan0\nssid={SSID}\nchannel=6\nwpa=3\nwpa_passphrase={PASS}\nwpa_pairwise=TKIP\nrsn_pairwise=CCMP\n"
            ),
        );
        write(
            &sd.join("config.txt"),
            "wifi_mode=AP\r\nwifi_ap_pass=12345678\r\ntelnet=1\r\n",
        );
        write(&self.base.join("iw_phy.txt"), IW_PHY);
        w(
            "proc/mounts",
            &format!("/dev/mmcblk0p1 {} vfat rw 0 0\n", sd.display()),
        );
        w("proc/partitions", "major minor  #blocks  name\n");
        w(
            "proc/1/stat",
            "1 (init) S 0 1 1 0 -1 0 0 0 0 0 5 5 0 0 20 0 1 0 1 1000 100 0\n",
        );
        w("proc/1/cmdline", "init\0");
        w(
            "proc/42/stat",
            "42 (cardv) S 1 42 42 0 -1 0 0 0 0 0 300 100 0 0 20 0 1 0 1 1000 10000 0\n",
        );
        w("proc/42/cmdline", "cardv\0-o\0-N\x001_3\0");
        w(
            "sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC",
            "45\n",
        );
        w("sys/devices/virtual/mstar/msys/TEMP_R", "Temperature 52\n");
        fs::create_dir_all(root.join("sys/class/net/wlan0")).expect("mkdir");
        w("tmp/rec_status", "1\n");
        w(
            "customer/wifi/hostapd_5G.conf",
            "channel=36\nhw_mode=a\nwpa_passphrase=SECRET\nssid=mytest\n",
        );
        for (name, body) in STUBS {
            write_exec(&stub.join(name), &format!("#!/bin/sh\n{body}\n"));
        }
    }

    fn run_sh_with(
        &self,
        shell: &str,
        args: &[&str],
        env: &[(&str, &str)],
        script: &Path,
    ) -> Output {
        let path = format!(
            "{}:{}",
            self.base.join("stub").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(shell)
            .arg(script)
            .args(args)
            .env("PHASE0_ROOT", self.root())
            .env("PHASE0_SD", self.sd())
            .env("PATH", path)
            .envs(env.iter().copied())
            .output()
            .expect("run shell")
    }

    fn run_sh(&self, shell: &str, args: &[&str]) -> Output {
        self.run_sh_with(shell, args, &[], &script())
    }

    /// The newest output folder of a mode.
    fn only_out(&self, mode: &str) -> PathBuf {
        let out = self.sd().join("phase0").join("out");
        let mut dirs: Vec<String> = fs::read_dir(&out)
            .expect("out dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(&format!("-{mode}")))
            .collect();
        dirs.sort();
        out.join(dirs.last().expect("an output folder"))
    }

    /// A clean copy of the script with one extra line.
    fn bad_script(&self, line: &str) -> PathBuf {
        let bad = self.base.join("phase0.sh");
        write(&bad, format!("{}\n{line}\n", read(&script())));
        bad
    }

    fn check_backup(&self, out: &Path) -> Output {
        assert!(read(&out.join("DONE")).contains("RESULT=PASS"));
        for (dev, name, _) in PARTS {
            let img = fs::read(out.join("flash").join(format!("{dev}-{name}.img"))).expect("image");
            assert_eq!(
                img,
                fs::read(self.root().join("dev").join(dev)).expect("device"),
                "{dev} image"
            );
        }
        let r = host(&["verify", out.to_str().expect("utf-8")]);
        assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
        assert!(stdout(&r).contains("CRC ok"));
        assert!(stdout(&r).contains(&format!("`PackTime` = `{PACKTIME}`")));
        r
    }

    fn backup_to(&self, name: &str) -> PathBuf {
        let r = self.run_sh("sh", &["backup"]);
        assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
        let dst = self.base.join(name);
        fs::rename(self.only_out("backup"), &dst).expect("rename");
        dst
    }
}

fn host(args: &[&str]) -> Output {
    Command::new(HOST)
        .args(args)
        .output()
        .expect("run phase0-host")
}

fn s(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

// ---------------------------------------------------------------- self-check

#[test]
fn selfcheck_clean_sources_pass() {
    let f = Fake::new();
    for shell in shells() {
        for src in [script(), autorun()] {
            let r = f.run_sh_with(
                shell,
                &["selfcheck"],
                &[("PHASE0_SELF", s(&src))],
                &script(),
            );
            assert_eq!(
                r.status.code(),
                Some(0),
                "{shell} {}: {}",
                src.display(),
                all_output(&r)
            );
        }
    }
}

#[test]
fn selfcheck_forbidden_lines_refused() {
    let f = Fake::new();
    for line in FORBIDDEN {
        let bad = f.bad_script(line);
        for shell in shells() {
            let r = f.run_sh_with(shell, &["selfcheck"], &[], &bad);
            assert_eq!(r.status.code(), Some(3), "{shell} did not refuse: {line}");
            assert!(stdout(&r).contains("REFUSED"));
        }
    }
}

#[test]
fn selfcheck_refused_run_writes_nothing() {
    let f = Fake::new();
    let bad = f.bad_script("flash_erase /dev/mtd2 0 0");
    let r = f.run_sh_with(shells()[0], &["backup"], &[], &bad);
    assert_eq!(r.status.code(), Some(3));
    assert!(!f.sd().join("phase0").exists());
}

#[test]
fn selfcheck_unreadable_self_refused() {
    let f = Fake::new();
    let nope = f.base.join("nope.sh");
    let r = f.run_sh_with(
        shells()[0],
        &["info"],
        &[("PHASE0_SELF", s(&nope))],
        &script(),
    );
    assert_eq!(r.status.code(), Some(3));
}

// ---------------------------------------------------------------- collector

#[test]
fn backup_each_shell() {
    let f = Fake::new();
    for shell in shells() {
        let r = f.run_sh(shell, &["backup"]);
        assert_eq!(r.status.code(), Some(0), "{shell}: {}", all_output(&r));
        let out = f.only_out("backup");
        f.check_backup(&out);
        let info = out.join("info");
        assert!(read(&info.join("fw_printenv.txt")).contains("PackTime="));
        let wifi = read(&info.join("wifi_conf_nosecrets.txt"));
        assert!(wifi.contains("channel=36"));
        assert!(!wifi.contains("SECRET"), "{shell}: passphrase collected");
        assert!(!wifi.contains("mytest"), "{shell}: SSID collected");
        assert!(read(&info.join("cmdlines.txt")).contains("cardv -o -N 1_3"));
        assert!(out.join("flash/ubivol-ubi0_0-miservice.img").exists());
        assert!(out.join("flash/files-config.tar").exists());
        fs::remove_dir_all(f.sd().join("phase0")).expect("clean");
    }
}

/// Every file under `dir`, recursively.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).expect("read_dir") {
        let p = e.expect("entry").path();
        if p.is_dir() {
            out.extend(files(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn network_and_cpu_facts() {
    let f = Fake::new();
    for shell in shells() {
        let r = f.run_sh(shell, &["info"]);
        assert_eq!(r.status.code(), Some(0), "{shell}: {}", all_output(&r));
        let out = f.only_out("info");
        let info = out.join("info");
        // Nothing but `-v` was run; iptables never.
        assert!(
            !f.base.join("RAN").exists(),
            "{shell}: {}",
            fs::read_to_string(f.base.join("RAN")).unwrap_or_default()
        );
        // No passphrase or SSID anywhere in the output.
        for p in files(&out) {
            let b = fs::read(&p).expect("read");
            for secret in [PASS, SSID, "SECRET"] {
                assert!(
                    !b.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "{shell}: {secret} in {}",
                    p.display()
                );
            }
        }
        let owners = read(&info.join("socket_owners.txt"));
        assert!(
            owners.contains("42 cardv [1001]") && owners.contains("43 goahead [1002]"),
            "{owners}"
        );
        assert!(!owners.contains("/dev/null"));
        assert!(read(&info.join("netstat_tulpn.txt")).contains("42/cardv"));
        let nf = read(&info.join("netfilter.txt"));
        assert!(nf.contains("absent /proc/net/ip_tables_names"), "{nf}");
        assert!(
            nf.contains("tool iptables-restore=") && nf.contains("/stub/iptables-restore"),
            "{nf}"
        );
        let bins = read(&info.join("wifi_bins.txt"));
        for want in [
            "name=hostapd",
            "marker sae_password=no",
            "marker sae_groups=yes",
            "marker ieee80211w=no",
            "version=hostapd v2.7",
        ] {
            assert!(bins.contains(want), "{shell}: {want} missing in\n{bins}");
        }
        let wpa = bins
            .split("name=wpa_supplicant")
            .nth(1)
            .expect("wpa_supplicant block");
        assert!(
            wpa.contains("marker sae_password=yes") && wpa.contains("marker pmf=no"),
            "{wpa}"
        );
        let pw = read(&info.join("passphrase_locations.txt"));
        for want in [
            "nvconf 1 wireless.ap.wpa.psk: len=8 classes=digit kind=digits-only",
            "nvconf 0 Camera.Menu.WifiPasswd: len=8 classes=digit kind=digits-only",
            "nvconf 1 CFG.wifi_ap_pass: len=0 classes= kind=empty",
            "/tmp/hostapd.conf wpa_passphrase: len=8 classes=digit kind=digits-only",
            "config.txt wifi_ap_pass: len=8 classes=digit kind=known-default",
            "same as running hostapd: a",
            "same as running hostapd: b",
            "ssid nvconf 1 wireless.ap.ssid: 70mai_A800S_*",
            "running hostapd: wpa=3 wpa_pairwise=TKIP rsn_pairwise=CCMP",
            "config.txt: wifi_mode=AP wifi_ap_band= telnet=1 ftpd=",
            "/tmp/hostapd.conf\n",
            "/customer/wifi/hostapd_5G.conf\n",
        ] {
            assert!(pw.contains(want), "{shell}: {want:?} missing in\n{pw}");
        }
        assert!(!pw.contains("same as running hostapd: e"));
        let mut aux = Vec::new();
        for (t, v) in AUXV {
            aux.extend(t.to_le_bytes());
            aux.extend(v.to_le_bytes());
        }
        assert_eq!(fs::read(info.join("auxv.bin")).expect("auxv"), aux);

        let r = host(&["net", s(&out)]);
        assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
        let o = stdout(&r);
        for want in [
            "| tcp | 0.0.0.0 | 554 | 42 cardv | yes (all interfaces) | RTSP (live555 in cardv) |",
            "| tcp | 0.0.0.0 | 80 | 43 goahead | yes (all interfaces) | vendor web/CGI (goahead) |",
            "| udp | 0.0.0.0 | 67 | ? |",
            "Verdict S1 firewall: NOT POSSIBLE",
            "Exposed on Wi-Fi besides DHCP: tcp/80 (43 goahead), tcp/554 (42 cardv)",
            "CONTRACTS 5 GHz channels 36–48 usable: [36, 40]",
            "Verdict S3: WPA2-PSK (CCMP) only",
            "Verdict S2: WEAK: 8 digits (about 27 bits",
            "CPU part 0xc07: Cortex-A7",
            "AT_HWCAP 0x0017b0d7: swp half thumb fastmult vfp edsp neon vfpv3 tls vfpv4 idiva idivt lpae",
            "AT_HWCAP2 0x00000010: crc32",
            "target-cpu=cortex-a7",
        ] {
            assert!(o.contains(want), "{shell}: {want:?} missing in\n{o}");
        }
        fs::remove_dir_all(f.sd().join("phase0")).expect("clean");
    }

    // A kernel with netfilter and a tool: S1 possible (still nothing run).
    write(&f.root().join("proc/net/ip_tables_names"), "");
    f.run_sh(shells()[0], &["info"]);
    let out = f.only_out("info");
    let o = stdout(&host(&["net", s(&out)]));
    assert!(o.contains("Verdict S1 firewall: POSSIBLE"), "{o}");
    assert!(!f.base.join("RAN").exists());
    assert_eq!(
        host(&["net", s(&f.base)]).status.code(),
        Some(1),
        "no info/ folder"
    );
}

#[test]
fn verify_detects_damage() {
    let f = Fake::new();
    f.run_sh(shells()[0], &["backup"]);
    let out = f.only_out("backup");
    let img = out.join("flash/mtd2-KERNEL.img");
    let mut data = fs::read(&img).expect("image");
    data[10] ^= 1;
    write(&img, &data);
    let r = host(&["verify", s(&out)]);
    assert_eq!(r.status.code(), Some(1));
    assert!(stdout(&r).contains("sha256 differs"), "{}", stdout(&r));
    write(&img, &data[..data.len() - ERASE]);
    let r = host(&["verify", s(&out)]);
    assert_eq!(r.status.code(), Some(1));
    assert!(stdout(&r).contains("/proc/mtd says"), "{}", stdout(&r));
}

#[test]
fn verify_missing_sum_line_is_not_damage() {
    // A run that stops after the dump but before hashing leaves no sum line.
    let f = Fake::new();
    f.run_sh(shells()[0], &["backup"]);
    let out = f.only_out("backup");
    for sums in ["flash/SHA256SUMS", "flash/MD5SUMS"] {
        let p = out.join(sums);
        let text = read(&p);
        let kept: Vec<&str> = text.lines().filter(|l| !l.contains("KERNEL")).collect();
        write(&p, kept.join("\n") + "\n");
    }
    let r = host(&["verify", s(&out)]);
    let o = stdout(&r);
    assert_eq!(r.status.code(), Some(1));
    assert!(o.contains("KERNEL: no sha256 line in SHA256SUMS"), "{o}");
    assert!(o.contains("KERNEL: no md5 line in MD5SUMS"), "{o}");
    assert!(!o.contains("KERNEL: sha256 differs"), "{o}");
}

#[test]
fn verify_reread() {
    let f = Fake::new();
    f.run_sh(shells()[0], &["backup"]);
    let out = f.only_out("backup");
    let man = out.join("flash/manifest.txt");
    let edited: Vec<String> = read(&man)
        .lines()
        .map(|line| {
            let mut fl: Vec<String> = line.split_whitespace().map(String::from).collect();
            if fl[1] == "UBI" || fl[1] == "KERNEL" {
                fl[6] = "0".repeat(64);
            }
            fl.join(" ")
        })
        .collect();
    write(&man, edited.join("\n") + "\n");
    let r = host(&["verify", s(&out)]);
    assert_eq!(r.status.code(), Some(1));
    assert!(
        stdout(&r).contains("KERNEL: second read of the device differs"),
        "{}",
        stdout(&r)
    );
    assert!(
        stdout(&r).contains("UBI: second read differs (expected"),
        "{}",
        stdout(&r)
    );
}

#[test]
fn sample_and_all() {
    let f = Fake::new();
    let env = [("PHASE0_COUNT", "3"), ("PHASE0_SETTLE", "0")];
    let r = f.run_sh_with(shells()[0], &["sample", "1", "1"], &env, &script());
    assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
    let out = f.only_out("sample");
    let text = read(&out.join("samples.txt"));
    assert_eq!(text.matches("\n@@ ").count(), 3);
    assert!(text.contains("/proc/42/stat:42 (cardv)"));
    assert!(text.contains("ip6303/NTC:45"));
    let r = host(&["summary", s(&out)]); // static fake counters: zero deltas, but it must parse
    assert!(stdout(&r).contains("Samples: 3"), "{}", all_output(&r));
    assert!(stdout(&r).contains("NTC: start 45"));
    let env = [("PHASE0_COUNT", "2"), ("PHASE0_SETTLE", "0")];
    let r = f.run_sh_with(shells()[0], &["all", "1", "1"], &env, &script());
    assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
    let out = f.only_out("all");
    f.check_backup(&out);
    assert_eq!(read(&out.join("samples.txt")).matches("\n@@ ").count(), 2);
}

#[test]
fn bad_args() {
    let f = Fake::new();
    for args in [
        &["sample"][..],
        &["sample", "x"],
        &["all", "5", "0"],
        &["erase"],
        &[],
    ] {
        let r = f.run_sh(shells()[0], args);
        assert_eq!(r.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn compare_backups() {
    let f = Fake::new();
    let a = f.backup_to("before");
    let b = f.backup_to("same");
    assert_eq!(host(&["compare", s(&a), s(&b)]).status.code(), Some(0));
    let mut kernel = fs::read(f.root().join("dev/mtd2")).expect("mtd2");
    kernel[0] = 0;
    write(&f.root().join("dev/mtd2"), kernel);
    let c = f.backup_to("changed");
    let r = host(&["compare", s(&a), s(&c)]);
    assert_eq!(r.status.code(), Some(1));
    let o = stdout(&r);
    let row = o
        .split("| KERNEL |")
        .nth(1)
        .and_then(|t| t.lines().next())
        .expect("KERNEL row");
    assert!(row.contains("CHANGED"), "{o}");
}

#[test]
fn busybox_ash_in_docker() {
    if std::env::var("PHASE0_DOCKER").as_deref() != Ok("1") || !which("docker") {
        eprintln!("skipped: PHASE0_DOCKER=1 not set or no docker");
        return;
    }
    let f = Fake::new();
    let (tmp, root, sd) = (s(&f.base), s(&f.root()).to_string(), s(&f.sd()).to_string());
    let stub = format!(
        "PATH={}:/usr/sbin:/usr/bin:/sbin:/bin",
        f.base.join("stub").display()
    );
    let vol_t = format!("{HERE}:/t:ro");
    let vol_tmp = format!("{tmp}:{tmp}");
    let r = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--network",
            "none",
            "-v",
            &vol_t,
            "-v",
            &vol_tmp,
        ])
        .args([
            "-e",
            &format!("PHASE0_ROOT={root}"),
            "-e",
            &format!("PHASE0_SD={sd}"),
        ])
        .args(["-e", "PHASE0_COUNT=2", "-e", "PHASE0_SETTLE=0", "-e", &stub])
        .args(["alpine:3.20", "sh", "/t/phase0.sh", "all", "1", "1"])
        .output()
        .expect("docker");
    assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
    let out = f.only_out("all");
    f.check_backup(&out);
    // the step 7 probes under busybox applets (strings, readlink, grep -F -f, find)
    let info = out.join("info");
    assert!(read(&info.join("wifi_bins.txt")).contains("marker sae_groups=yes"));
    assert!(read(&info.join("socket_owners.txt")).contains("42 cardv [1001]"));
    let pw = read(&info.join("passphrase_locations.txt"));
    assert!(
        pw.contains("/tmp/hostapd.conf wpa_passphrase: len=8 classes=digit kind=digits-only"),
        "{pw}"
    );
    assert!(
        pw.contains("config.txt wifi_ap_pass: len=8 classes=digit kind=known-default"),
        "{pw}"
    );
    for p in files(&out) {
        let b = fs::read(&p).expect("read");
        assert!(
            !b.windows(PASS.len()).any(|w| w == PASS.as_bytes()),
            "{}",
            p.display()
        );
    }
    assert!(!f.base.join("RAN").exists());
    // the self-check under busybox grep: clean sources pass, every forbidden line is refused
    let src = read(&script());
    let bad = f.base.join("bad");
    for (i, line) in FORBIDDEN.iter().enumerate() {
        write(&bad.join(format!("{i}.sh")), format!("{src}\n{line}\n"));
    }
    let lp = format!(
        "sh /t/phase0.sh selfcheck >/dev/null || exit 9; PHASE0_SELF=/t/autorun_phase0.sh sh /t/phase0.sh selfcheck >/dev/null || exit 9; \
         for f in {}/*.sh; do sh $f selfcheck >/dev/null; [ $? = 3 ] || {{ echo NOT REFUSED $f; exit 1; }}; done",
        bad.display()
    );
    let r = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--network",
            "none",
            "-v",
            &vol_t,
            "-v",
            &vol_tmp,
            "alpine:3.20",
            "sh",
            "-c",
            &lp,
        ])
        .output()
        .expect("docker");
    assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
}

/// The camera's own busybox 1.20.2, run under ARMv7 emulation from a rootfs the owner extracted
/// from their firmware (never in the repo): `PHASE0_ROOTFS=/path/to/rootfs`.
#[test]
fn camera_busybox_1_20_in_docker() {
    let Some(rootfs) = std::env::var_os("PHASE0_ROOTFS") else {
        eprintln!("skipped: PHASE0_ROOTFS not set");
        return;
    };
    let rootfs = PathBuf::from(rootfs);
    assert!(
        rootfs.join("bin/busybox").is_file(),
        "{}: no bin/busybox",
        rootfs.display()
    );
    let f = Fake::new();
    let src = read(&script());
    let bad = f.base.join("bad");
    for (i, line) in FORBIDDEN.iter().enumerate() {
        write(&bad.join(format!("{i}.sh")), format!("{src}\n{line}\n"));
    }
    let tmp = s(&f.base).to_string();
    let lp = format!(
        "mkdir /bb && for a in $(/r/bin/busybox --list); do ln -s /r/bin/busybox /bb/$a; done; \
         export PATH={tmp}/stub:/bb PHASE0_ROOT={root} PHASE0_SD={sd} PHASE0_COUNT=2 PHASE0_SETTLE=0; \
         /bb/sh /t/phase0.sh all 1 1 >/dev/null || exit 8; \
         /bb/sh /t/phase0.sh selfcheck >/dev/null || exit 9; \
         for f in {tmp}/bad/*.sh; do /bb/sh $f selfcheck >/dev/null; [ $? = 3 ] || {{ echo NOT REFUSED $f; exit 1; }}; done",
        root = s(&f.root()),
        sd = s(&f.sd()),
    );
    let r = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--platform",
            "linux/arm/v7",
            "--network",
            "none",
        ])
        .args(["-v", &format!("{}:/r:ro", rootfs.display())])
        .args([
            "-v",
            &format!("{HERE}:/t:ro"),
            "-v",
            &format!("{tmp}:{tmp}"),
        ])
        .args(["debian:bookworm-slim", "sh", "-c", &lp])
        .output()
        .expect("docker");
    assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
    let out = f.only_out("all");
    f.check_backup(&out);
    let info = out.join("info");
    assert!(read(&info.join("wifi_bins.txt")).contains("marker sae_groups=yes"));
    assert!(read(&info.join("socket_owners.txt")).contains("42 cardv [1001]"));
    let pw = read(&info.join("passphrase_locations.txt"));
    assert!(
        pw.contains("/tmp/hostapd.conf wpa_passphrase: len=8 classes=digit kind=digits-only"),
        "{pw}"
    );
    for p in files(&out) {
        let b = fs::read(&p).expect("read");
        assert!(
            !b.windows(PASS.len()).any(|w| w == PASS.as_bytes()),
            "{}",
            p.display()
        );
    }
    assert!(!f.base.join("RAN").exists());
}

// ---------------------------------------------------------------- summary

/// Synthetic samples with known answers: 2 cores, CPU 50% busy, 40% idle, 10% iowait.
fn synth_samples(path: &Path, n: usize, ntc0: i64, interval: usize) {
    let mut lines = vec![format!(
        "# phase0 samples v1 interval={interval} count={n} pid=999 hz=100 page=4096"
    )];
    for i in 0..n {
        let (u, s_, idle, io) = (400 * i, 100 * i, 400 * i, 100 * i);
        lines.extend([
            format!("@@ {i}"),
            format!("/proc/uptime:{:.2} 10.00", (100 + interval * i) as f64),
            format!("/proc/stat:cpu  {u} 0 {s_} {idle} {io} 0 0 0 0 0"),
            format!("/proc/stat:cpu0 {} 0 {} {} {} 0 0 0 0 0", u / 2, s_ / 2, idle / 2, io / 2),
            format!("/proc/stat:cpu1 {} 0 {} {} {} 0 0 0 0 0", u / 2, s_ / 2, idle / 2, io / 2),
            "/proc/meminfo:MemTotal:         120000 kB".into(),
            "/proc/meminfo:MemAvailable:      60000 kB".into(),
            "/proc/meminfo:MemFree:           20000 kB".into(),
            format!(
                "/proc/diskstats: 179       0 mmcblk0 0 0 0 0 {} 0 {} {} 0 {} 0",
                100 * i,
                20480 * i,
                500 * i,
                2500 * i
            ),
            format!(
                "/proc/diskstats: 179       1 mmcblk0p1 0 0 0 0 {} 0 {} {} 0 {} 0",
                100 * i,
                20480 * i,
                500 * i,
                2500 * i
            ),
            format!("/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC:{}", ntc0 + i as i64),
            format!("/sys/devices/virtual/mstar/msys/TEMP_R:Temperature {}", 60 + i),
            "/tmp/rec_status:1".into(),
            format!(
                "/proc/42/stat:42 (cardv) S 1 42 42 0 -1 0 0 0 0 0 {} {} 0 0 20 0 9 0 1 1000 10000 0",
                200 * i,
                100 * i
            ),
            format!("/proc/999/stat:999 (sh) S 1 999 999 0 -1 0 0 0 0 0 {} 0 0 0 20 0 1 0 1 1000 100 0", 50 * i),
        ]);
    }
    write(path, lines.join("\n") + "\n");
}

struct Tmp(PathBuf);

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The rest of the line after `marker`.
fn line_after<'a>(o: &'a str, marker: &str) -> &'a str {
    o.split(marker)
        .nth(1)
        .and_then(|t| t.lines().next())
        .unwrap_or_else(|| panic!("no {marker:?} in {o}"))
}

#[test]
fn summary_numbers() {
    let t = Tmp(tempdir("phase0-sum-"));
    synth_samples(&t.0.join("samples.txt"), 7, 50, 5);
    let r = host(&["summary", s(&t.0)]);
    let o = stdout(&r);
    assert_eq!(r.status.code(), Some(0), "{}", all_output(&r));
    for want in [
        "Samples: 7 over 0.5 min",
        "2 core(s)",
        "CPU busy (all cores, excl. iowait): avg 50.0%",
        "CPU idle: avg 40.0%",
        "iowait avg 10.0%",
        "MemAvailable min 58.6 MB",
        "SD (mmcblk0): write avg 2.0 MB/s",
        "overall 5.0",
        "busy 50.0% avg",
        "| 42 | cardv | 30.0% |",
        "NTC: start 50, min 50, avg 53.0, max 56",
        "TEMP_R: start 60",
        "CPU headroom: avg 40.0%",
    ] {
        assert!(o.contains(want), "missing {want:?} in\n{o}");
    }
    assert!(
        !o.contains("| 999 |"),
        "the sampler's own shell is excluded"
    ); // pid=999 in the header
    assert!(line_after(&o, "CPU headroom").contains("PASS"));
    assert!(line_after(&o, "RAM headroom").contains("AT RISK"));
    let r = host(&["summary", s(&t.0), "--replaced", "cardv"]);
    assert!(line_after(&stdout(&r), "RAM headroom").contains("PASS"));
}

#[test]
fn summary_overheat_fails() {
    let t = Tmp(tempdir("phase0-sum-"));
    synth_samples(&t.0.join("samples.txt"), 7, 78, 5);
    let r = host(&["summary", s(&t.0)]);
    assert_eq!(r.status.code(), Some(1));
    assert!(stdout(&r).contains("Heat: NTC max 84"), "{}", stdout(&r));
}

// ---------------------------------------------------------------- fwcheck

/// A small SD update image: script header, payloads, MD5 trailer.
fn fw_image(dir: &Path, packtime: &str) -> PathBuf {
    let hdr = format!(
        "#PackTime {packtime},spinand\n\n# File Partition: ipl.es\n\
         fatload mmc 0 0x21000000 $(SdUpgradeImage) 0x100 0x4000\nnand erase.part IPL0\n\
         nand write.e 0x21000000 IPL0 0x100\n\n# File Partition: kernel.es\n\
         fatload mmc 0 0x21000000 $(SdUpgradeImage) 0x200 0x4100\nnand erase.part KERNEL\n\
         nand write.e 0x21000000 KERNEL 0x200\n% <- this is end of script symbol\n"
    );
    let mut body = hdr.into_bytes();
    body.resize(0x4000, 0xff);
    body.extend(0..=255u8);
    body.extend([0u8; 512]);
    body.extend_from_slice(b"12345678#PackTime 202608");
    let md5: String = Md5::digest(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let trailer = format!(" MYMD5={md5} FILE_SIZE={}\n", body.len());
    body.extend_from_slice(trailer.as_bytes());
    let p = dir.join("FW_DR2800.bin");
    write(&p, body);
    p
}

#[test]
fn fwcheck_good_and_damaged() {
    let t = Tmp(tempdir("phase0-fw-"));
    let p = fw_image(&t.0, PACKTIME);
    let r = host(&["fwcheck", s(&p)]);
    assert_eq!(r.status.code(), Some(0), "{}", stdout(&r));
    assert!(stdout(&r).contains("| ipl.es | 256 | IPL0 |"));
    assert!(stdout(&r).contains("rewrites the boot chain"));
    let mut data = fs::read(&p).expect("image");
    data[0x4005] ^= 0xff;
    write(&p, data);
    let r = host(&["fwcheck", s(&p)]);
    assert_eq!(r.status.code(), Some(1));
    assert!(stdout(&r).contains("MD5 trailer mismatch"));
}

#[test]
fn fwcheck_installed_packtime() {
    let t = Tmp(tempdir("phase0-fw-"));
    let p = fw_image(&t.0, PACKTIME);
    let env = t.0.join("out");
    let pe = env.join("info/fw_printenv.txt");
    write(&pe, "bootdelay=0\nPackTime=20260824145138\n");
    assert_eq!(
        host(&["fwcheck", s(&p), "--env", s(&env)]).status.code(),
        Some(0)
    );
    write(&pe, "PackTime=20260204000000\n");
    let r = host(&["fwcheck", s(&p), "--env", s(&env)]);
    assert_eq!(r.status.code(), Some(1));
    assert!(stdout(&r).contains("not the installed build"));
}

#[test]
fn fwcheck_not_an_image() {
    let t = Tmp(tempdir("phase0-fw-"));
    let p = t.0.join("x.bin");
    write(&p, "hello");
    assert_eq!(host(&["fwcheck", s(&p)]).status.code(), Some(1));
}

#[test]
fn host_usage_errors() {
    for args in [
        &[][..],
        &["bogus"],
        &["verify"],
        &["compare", "a"],
        &["summary", "x", "--replaced"],
    ] {
        assert_eq!(host(args).status.code(), Some(2), "{args:?}");
    }
    assert_eq!(host(&["--help"]).status.code(), Some(0));
}
