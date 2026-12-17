#!/usr/bin/env python3
"""Tests for phase0.sh (against a fake /proc, /sys, /dev tree) and phase0_host.py.

  python3 -I tools/phase0/test_phase0.py            # sh and dash (if installed)
  PHASE0_DOCKER=1 python3 -I tools/phase0/test_phase0.py   # also busybox ash in alpine:3.20 (no network)

Temp files go to $PHASE0_TEST_TMP if set, else the system temp folder.
"""
import hashlib
import os
import random
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "phase0.sh")
AUTORUN = os.path.join(HERE, "autorun_phase0.sh")
HOST = os.path.join(HERE, "phase0_host.py")
SHELLS = [s for s in ("sh", "dash") if shutil.which(s)]

PARTS = [("mtd0", "IPL0", 0x40000), ("mtd1", "ENV", 0x40000), ("mtd2", "KERNEL", 0x80000), ("mtd3", "UBI", 0x80000)]
ERASE = 0x20000
PACKTIME = "20260824145138"

STUBS = {
    "dmesg": 'echo "[    0.000000] Linux version 4.9.84 (fake)"',
    "lsmod": 'echo "mhal 1 0 - Live 0xbf000000"',
    "iw": 'echo "iw stub $*"',
    "nvconf": 'echo "stub-$3"',
    "top": 'echo "Mem: stub"; echo "  PID USER STATUS COMMAND"',
    "free": 'echo "total used free"',
    "ip": 'echo "ip stub $*"',
}


def write(path, data, mode=None):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb" if isinstance(data, (bytes, bytearray)) else "w") as f:
        f.write(data)
    if mode:
        os.chmod(path, mode)


def read(path, binary=False):
    with open(path, "rb" if binary else "r") as f:
        return f.read()


def env_blob(size, env):
    body = b"\0".join(f"{k}={v}".encode() for k, v in env.items()) + b"\0\0"
    body = body.ljust(size - 4, b"\0")
    return struct.pack("<I", zlib.crc32(body) & 0xFFFFFFFF) + body


def make_fake(base):
    """Fake camera: root/ (proc, sys, dev, etc, tmp, config, edog, misc), sd/, stub/."""
    rnd = random.Random(7)
    root, sd, stub = (os.path.join(base, d) for d in ("root", "sd", "stub"))
    os.makedirs(sd)
    mtd = "dev:    size   erasesize  name\n"
    for dev, name, size in PARTS:
        mtd += f'{dev}: {size:08x} {ERASE:08x} "{name}"\n'
        if name == "ENV":
            data = env_blob(0x20000, {"PackTime": PACKTIME, "bootcmd": "nand read.e 0x22000000 KERNEL 0x240000"})
            data = data + b"\xff" * (size - len(data))
        elif name == "KERNEL":
            data = bytes(rnd.getrandbits(8) for _ in range(size // 2)) + b"\xff" * (size // 2)
        else:
            data = bytes(rnd.getrandbits(8) for _ in range(size))
        write(f"{root}/dev/{dev}", data)
        n = dev[3:]
        for attr, val in (("name", name), ("size", size), ("erasesize", ERASE), ("bad_blocks", 0),
                          ("ecc_failures", 0), ("corrected_bits", 0)):
            write(f"{root}/sys/class/mtd/mtd{n}/{attr}", f"{val}\n")
    write(f"{root}/proc/mtd", mtd)
    write(f"{root}/dev/ubi0_0", bytes(rnd.getrandbits(8) for _ in range(0x10000)))
    write(f"{root}/sys/class/ubi/ubi0/mtd_num", "3\n")
    write(f"{root}/sys/class/ubi/ubi0_0/name", "miservice\n")
    write(f"{root}/sys/class/ubi/ubi0_0/data_bytes", "65536\n")
    write(f"{root}/etc/fw_env.config", "/dev/mtd1 0x0 0x20000 0x40000\n")
    write(f"{root}/etc/fw_printenv", f"#!/bin/sh\necho PackTime={PACKTIME}\necho forceupd=0\n", 0o755)
    for d, f in (("config", "cgi_config.bin"), ("edog", "x.dat"), ("misc", "boot0_480x854.jpg")):
        write(f"{root}/{d}/{f}", "data\n")
    p = f"{root}/proc"
    write(f"{p}/uptime", "100.00 50.00\n")
    write(f"{p}/stat", "cpu  100 0 50 800 10 0 0 0 0 0\ncpu0 50 0 25 400 5 0 0 0 0 0\ncpu1 50 0 25 400 5 0 0 0 0 0\nctxt 1\n")
    write(f"{p}/meminfo", "MemTotal:  120000 kB\nMemFree:  30000 kB\nMemAvailable:  60000 kB\nDirty:  100 kB\n")
    write(f"{p}/loadavg", "1.00 1.00 1.00 1/50 99\n")
    write(f"{p}/diskstats", " 179 0 mmcblk0 10 0 80 5 100 0 20480 500 0 400 505\n")
    write(f"{p}/cmdline", "ubi.mtd=UBI,2048 rootfstype=ramfs LX_MEM=0x1ffe0000\n")
    write(f"{p}/version", "Linux version 4.9.84\n")
    write(f"{p}/cpuinfo", "processor : 0\nmodel name : ARMv7 Processor rev 5 (v7l)\n")
    write(f"{p}/mounts", f"/dev/mmcblk0p1 {sd} vfat rw 0 0\n")
    write(f"{p}/partitions", "major minor  #blocks  name\n")
    write(f"{p}/1/stat", "1 (init) S 0 1 1 0 -1 0 0 0 0 0 5 5 0 0 20 0 1 0 1 1000 100 0\n")
    write(f"{p}/1/cmdline", b"init\0")
    write(f"{p}/42/stat", "42 (cardv) S 1 42 42 0 -1 0 0 0 0 0 300 100 0 0 20 0 1 0 1 1000 10000 0\n")
    write(f"{p}/42/cmdline", b"cardv\0-o\0-N\0001_3\0")
    write(f"{root}/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC", "45\n")
    write(f"{root}/sys/devices/virtual/mstar/msys/TEMP_R", "Temperature 52\n")
    os.makedirs(f"{root}/sys/class/net/wlan0")
    write(f"{root}/tmp/rec_status", "1\n")
    write(f"{root}/customer/wifi/hostapd_5G.conf", "channel=36\nhw_mode=a\nwpa_passphrase=SECRET\nssid=mytest\n")
    for name, body in STUBS.items():
        write(f"{stub}/{name}", f"#!/bin/sh\n{body}\n", 0o755)
    return root, sd, stub


def run_sh(shell, base, args, extra_env=None, script=SCRIPT):
    root, sd, stub = (os.path.join(base, d) for d in ("root", "sd", "stub"))
    env = dict(os.environ, PHASE0_ROOT=root, PHASE0_SD=sd, PATH=stub + os.pathsep + os.environ["PATH"])
    env.update(extra_env or {})
    return subprocess.run([shell, script] + args, env=env, capture_output=True, text=True, timeout=120)


def host(*args):
    return subprocess.run([sys.executable, "-I", HOST] + list(args), capture_output=True, text=True, timeout=120)


def only_out(sd):
    out = os.path.join(sd, "phase0", "out")
    dirs = sorted(os.listdir(out))
    return os.path.join(out, dirs[-1])


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="phase0-", dir=os.environ.get("PHASE0_TEST_TMP"))
        self.root, self.sd, self.stub = make_fake(self.tmp)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)


class SelfCheck(Base):
    FORBIDDEN = [
        "flash_erase /dev/mtd6 0 0", "flash_eraseall /dev/mtd6", "nandwrite -p /dev/mtd6 k.img",
        "flashcp k.img /dev/mtd6", "ubiformat /dev/mtd12", "ubiupdatevol /dev/ubi0_0 x", "ubimkvol /dev/ubi0 -N x",
        "ubirmvol /dev/ubi0 -n 0", "ubiattach -m 12", "ubidetach -d 0", "fw_setenv bootcmd x",
        "/config/bin/fw_setenv PackTime 0", "mtd_debug erase /dev/mtd6 0 1", "echo 0 > /dev/apk_nand_protect",
        "dd if=k.img of=/dev/mtd6", 'dd if=k of="$R/dev/mtd6"', "cat k.img > /dev/mtd6", "cat k >>/dev/mtdblock6",
        "echo 1 > /sys/class/x/y", 'echo 3 >"$R/proc/sys/vm/drop_caches"', "echo rec 0 > /tmp/cardv_fifo",
        "nvconf set 0 Camera.Menu.VideoRes 1", "reboot", "poweroff", "halt", "insmod x.ko", "rmmod x",
        "modprobe g_serial", "umount /config", "rm -rf /config", "mkfs.vfat /dev/mmcblk0p1", "devmem 0x1f000000 32 1",
        "riu_w 3f 01 7b", "cat /dev/watchdog", "iw dev wlan0 scan",
    ]

    def test_clean_sources_pass(self):
        for shell in SHELLS:
            for f in (SCRIPT, AUTORUN):
                r = run_sh(shell, self.tmp, ["selfcheck"], {"PHASE0_SELF": f})
                self.assertEqual(r.returncode, 0, f"{shell} {f}: {r.stdout}{r.stderr}")

    def test_forbidden_lines_refused(self):
        src = read(SCRIPT)
        bad = os.path.join(self.tmp, "phase0.sh")
        for line in self.FORBIDDEN:
            with open(bad, "w") as f:
                f.write(src + "\n" + line + "\n")
            for shell in SHELLS:
                r = run_sh(shell, self.tmp, ["selfcheck"], script=bad)
                self.assertEqual(r.returncode, 3, f"{shell} did not refuse: {line}")
                self.assertIn("REFUSED", r.stdout)

    def test_refused_run_writes_nothing(self):
        bad = os.path.join(self.tmp, "phase0.sh")
        with open(bad, "w") as f:
            f.write(read(SCRIPT) + "\nflash_erase /dev/mtd2 0 0\n")
        r = run_sh(SHELLS[0], self.tmp, ["backup"], script=bad)
        self.assertEqual(r.returncode, 3)
        self.assertFalse(os.path.exists(os.path.join(self.sd, "phase0")))

    def test_unreadable_self_refused(self):
        r = run_sh(SHELLS[0], self.tmp, ["info"], {"PHASE0_SELF": os.path.join(self.tmp, "nope.sh")})
        self.assertEqual(r.returncode, 3)


class Collector(Base):
    def check_backup(self, out):
        self.assertIn("RESULT=PASS", read(os.path.join(out, "DONE")))
        for dev, name, size in PARTS:
            img = os.path.join(out, "flash", f"{dev}-{name}.img")
            self.assertEqual(read(img, True), read(os.path.join(self.root, "dev", dev), True))
        r = host("verify", out)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("CRC ok", r.stdout)
        self.assertIn(f"`PackTime` = `{PACKTIME}`", r.stdout)
        return r

    def test_backup_each_shell(self):
        for shell in SHELLS:
            with self.subTest(shell=shell):
                r = run_sh(shell, self.tmp, ["backup"])
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                out = only_out(self.sd)
                self.check_backup(out)
                info = os.path.join(out, "info")
                self.assertIn("PackTime=", read(os.path.join(info, "fw_printenv.txt")))
                wifi = read(os.path.join(info, "wifi_conf_nosecrets.txt"))
                self.assertIn("channel=36", wifi)
                self.assertNotIn("SECRET", wifi)
                self.assertNotIn("mytest", wifi)
                self.assertIn("cardv -o -N 1_3", read(os.path.join(info, "cmdlines.txt")))
                self.assertTrue(os.path.exists(os.path.join(out, "flash", "ubivol-ubi0_0-miservice.img")))
                self.assertTrue(os.path.exists(os.path.join(out, "flash", "files-config.tar")))
                shutil.rmtree(os.path.join(self.sd, "phase0"))

    def test_verify_detects_damage(self):
        run_sh(SHELLS[0], self.tmp, ["backup"])
        out = only_out(self.sd)
        img = os.path.join(out, "flash", "mtd2-KERNEL.img")
        data = bytearray(read(img, True))
        data[10] ^= 1
        write(img, data)
        r = host("verify", out)
        self.assertEqual(r.returncode, 1)
        self.assertIn("sha256 differs", r.stdout)
        write(img, data[:-ERASE])
        r = host("verify", out)
        self.assertEqual(r.returncode, 1)
        self.assertIn("/proc/mtd says", r.stdout)

    def test_verify_reread(self):
        run_sh(SHELLS[0], self.tmp, ["backup"])
        out = only_out(self.sd)
        man = os.path.join(out, "flash", "manifest.txt")
        lines = read(man).splitlines()
        edited = []
        for line in lines:
            f = line.split()
            if f[1] in ("UBI", "KERNEL"):
                f[6] = "0" * 64
            edited.append(" ".join(f))
        write(man, "\n".join(edited) + "\n")
        r = host("verify", out)
        self.assertEqual(r.returncode, 1)
        self.assertIn("KERNEL: second read of the device differs", r.stdout)
        self.assertIn("UBI: second read differs (expected", r.stdout)

    def test_sample_and_all(self):
        r = run_sh(SHELLS[0], self.tmp, ["sample", "1", "1"], {"PHASE0_COUNT": "3", "PHASE0_SETTLE": "0"})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        out = only_out(self.sd)
        text = read(os.path.join(out, "samples.txt"))
        self.assertEqual(text.count("\n@@ "), 3)
        self.assertIn("/proc/42/stat:42 (cardv)", text)
        self.assertIn("ip6303/NTC:45", text)
        r = host("summary", out)  # static fake counters: zero deltas, but it must parse
        self.assertIn("Samples: 3", r.stdout)
        self.assertIn("NTC: start 45", r.stdout)
        r = run_sh(SHELLS[0], self.tmp, ["all", "1", "1"], {"PHASE0_COUNT": "2", "PHASE0_SETTLE": "0"})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        out = only_out(self.sd)
        self.check_backup(out)
        self.assertEqual(read(os.path.join(out, "samples.txt")).count("\n@@ "), 2)

    def test_bad_args(self):
        for args in (["sample"], ["sample", "x"], ["all", "5", "0"], ["erase"], []):
            r = run_sh(SHELLS[0], self.tmp, args)
            self.assertEqual(r.returncode, 2, args)

    def backup_to(self, name):
        r = run_sh(SHELLS[0], self.tmp, ["backup"])
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        dst = os.path.join(self.tmp, name)
        os.rename(only_out(self.sd), dst)
        return dst

    def test_compare(self):
        a = self.backup_to("before")
        b = self.backup_to("same")
        self.assertEqual(host("compare", a, b).returncode, 0)
        with open(os.path.join(self.root, "dev", "mtd2"), "r+b") as f:
            f.write(b"\0")
        c = self.backup_to("changed")
        r = host("compare", a, c)
        self.assertEqual(r.returncode, 1)
        self.assertIn("CHANGED", r.stdout.split("| KERNEL |")[1].splitlines()[0])

    @unittest.skipUnless(os.environ.get("PHASE0_DOCKER") == "1" and shutil.which("docker"), "PHASE0_DOCKER=1 not set")
    def test_busybox_ash_in_docker(self):
        cmd = ["docker", "run", "--rm", "--network", "none", "-v", f"{HERE}:/t:ro", "-v", f"{self.tmp}:{self.tmp}",
               "-e", f"PHASE0_ROOT={self.root}", "-e", f"PHASE0_SD={self.sd}", "-e", "PHASE0_COUNT=2",
               "-e", "PHASE0_SETTLE=0", "-e", f"PATH={self.stub}:/usr/sbin:/usr/bin:/sbin:/bin",
               "alpine:3.20", "sh", "/t/phase0.sh", "all", "1", "1"]
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=300)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.check_backup(only_out(self.sd))
        # the self-check under busybox grep: clean sources pass, every forbidden line is refused
        src = read(SCRIPT)
        bad = os.path.join(self.tmp, "bad")
        os.makedirs(bad)
        for i, line in enumerate(SelfCheck.FORBIDDEN):
            write(os.path.join(bad, f"{i}.sh"), src + "\n" + line + "\n")
        loop = ("sh /t/phase0.sh selfcheck >/dev/null || exit 9; PHASE0_SELF=/t/autorun_phase0.sh sh /t/phase0.sh selfcheck >/dev/null || exit 9; "
                f"for f in {bad}/*.sh; do sh $f selfcheck >/dev/null; [ $? = 3 ] || {{ echo NOT REFUSED $f; exit 1; }}; done")
        r = subprocess.run(["docker", "run", "--rm", "--network", "none", "-v", f"{HERE}:/t:ro", "-v", f"{self.tmp}:{self.tmp}",
                            "alpine:3.20", "sh", "-c", loop], capture_output=True, text=True, timeout=300)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


def synth_samples(path, n=7, ntc0=50, interval=5):
    lines = [f"# phase0 samples v1 interval={interval} count={n} pid=999 hz=100 page=4096"]
    for i in range(n):
        u, s_, idle, io = 400 * i, 100 * i, 400 * i, 100 * i
        lines += [
            f"@@ {i}",
            f"/proc/uptime:{100 + interval * i:.2f} 10.00",
            f"/proc/stat:cpu  {u} 0 {s_} {idle} {io} 0 0 0 0 0",
            f"/proc/stat:cpu0 {u // 2} 0 {s_ // 2} {idle // 2} {io // 2} 0 0 0 0 0",
            f"/proc/stat:cpu1 {u // 2} 0 {s_ // 2} {idle // 2} {io // 2} 0 0 0 0 0",
            "/proc/meminfo:MemTotal:         120000 kB",
            "/proc/meminfo:MemAvailable:      60000 kB",
            "/proc/meminfo:MemFree:           20000 kB",
            f"/proc/diskstats: 179       0 mmcblk0 0 0 0 0 {100 * i} 0 {20480 * i} {500 * i} 0 {2500 * i} 0",
            f"/proc/diskstats: 179       1 mmcblk0p1 0 0 0 0 {100 * i} 0 {20480 * i} {500 * i} 0 {2500 * i} 0",
            f"/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC:{ntc0 + i}",
            f"/sys/devices/virtual/mstar/msys/TEMP_R:Temperature {60 + i}",
            "/tmp/rec_status:1",
            f"/proc/42/stat:42 (cardv) S 1 42 42 0 -1 0 0 0 0 0 {200 * i} {100 * i} 0 0 20 0 9 0 1 1000 10000 0",
            f"/proc/999/stat:999 (sh) S 1 999 999 0 -1 0 0 0 0 0 {50 * i} 0 0 0 20 0 1 0 1 1000 100 0",
        ]
    write(path, "\n".join(lines) + "\n")


class Summary(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="phase0-sum-", dir=os.environ.get("PHASE0_TEST_TMP"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_numbers(self):
        synth_samples(os.path.join(self.tmp, "samples.txt"))
        r = host("summary", self.tmp)
        o = r.stdout
        self.assertEqual(r.returncode, 0, o + r.stderr)
        self.assertIn("Samples: 7 over 0.5 min", o)
        self.assertIn("2 core(s)", o)
        self.assertIn("CPU busy (all cores, excl. iowait): avg 50.0%", o)
        self.assertIn("CPU idle: avg 40.0%", o)
        self.assertIn("iowait avg 10.0%", o)
        self.assertIn("MemAvailable min 58.6 MB", o)
        self.assertIn("SD (mmcblk0): write avg 2.0 MB/s", o)
        self.assertIn("overall 5.0", o)
        self.assertIn("busy 50.0% avg", o)
        self.assertIn("| 42 | cardv | 30.0% |", o)
        self.assertNotIn("| 999 |", o)  # the sampler's own shell is excluded
        self.assertIn("NTC: start 50, min 50, avg 53.0, max 56", o)
        self.assertIn("TEMP_R: start 60", o)
        self.assertIn("CPU headroom: avg 40.0%", o)
        self.assertIn("PASS", o.split("CPU headroom")[1].splitlines()[0])
        self.assertIn("AT RISK", o.split("RAM headroom")[1].splitlines()[0])
        r = host("summary", self.tmp, "--replaced", "cardv")
        self.assertIn("PASS", r.stdout.split("RAM headroom")[1].splitlines()[0])

    def test_overheat_fails(self):
        synth_samples(os.path.join(self.tmp, "samples.txt"), ntc0=78)
        r = host("summary", self.tmp)
        self.assertEqual(r.returncode, 1)
        self.assertIn("Heat: NTC max 84", r.stdout)


class FwCheck(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="phase0-fw-", dir=os.environ.get("PHASE0_TEST_TMP"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def image(self, packtime="20260824145138"):
        hdr = (f"#PackTime {packtime},spinand\n\n# File Partition: ipl.es\n"
               "fatload mmc 0 0x21000000 $(SdUpgradeImage) 0x100 0x4000\nnand erase.part IPL0\n"
               "nand write.e 0x21000000 IPL0 0x100\n\n# File Partition: kernel.es\n"
               "fatload mmc 0 0x21000000 $(SdUpgradeImage) 0x200 0x4100\nnand erase.part KERNEL\n"
               "nand write.e 0x21000000 KERNEL 0x200\n% <- this is end of script symbol\n").encode()
        body = hdr.ljust(0x4000, b"\xff") + bytes(range(256)) + bytes(512) + b"12345678#PackTime 202608"
        trailer = f" MYMD5={hashlib.md5(body).hexdigest()} FILE_SIZE={len(body)}\n".encode()
        p = os.path.join(self.tmp, "FW_DR2800.bin")
        write(p, body + trailer)
        return p

    def test_good_and_damaged(self):
        p = self.image()
        r = host("fwcheck", p)
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("| ipl.es | 256 | IPL0 |", r.stdout)
        self.assertIn("rewrites the boot chain", r.stdout)
        data = bytearray(read(p, True))
        data[0x4005] ^= 0xFF
        write(p, data)
        r = host("fwcheck", p)
        self.assertEqual(r.returncode, 1)
        self.assertIn("MD5 trailer mismatch", r.stdout)

    def test_installed_packtime(self):
        p = self.image()
        env = os.path.join(self.tmp, "out")
        write(os.path.join(env, "info", "fw_printenv.txt"), "bootdelay=0\nPackTime=20260824145138\n")
        self.assertEqual(host("fwcheck", p, "--env", env).returncode, 0)
        write(os.path.join(env, "info", "fw_printenv.txt"), "PackTime=20260204000000\n")
        r = host("fwcheck", p, "--env", env)
        self.assertEqual(r.returncode, 1)
        self.assertIn("not the installed build", r.stdout)

    def test_not_an_image(self):
        p = os.path.join(self.tmp, "x.bin")
        write(p, b"hello")
        self.assertEqual(host("fwcheck", p).returncode, 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
