#!/usr/bin/env python3
"""Host-side checks for Phase 0 output (Python 3 standard library only).

  phase0_host.py verify  OUTDIR              backup complete and intact?
  phase0_host.py summary OUTDIR [--replaced a,b]   numbers for docs/PHASE0.md from samples.txt
  phase0_host.py compare BEFORE AFTER        per-partition hashes of two backups
  phase0_host.py fwcheck FW_DR2800.bin [--env OUTDIR]   integrity of an SD update image

OUTDIR is a folder made by phase0.sh (…/phase0/out/<date>-<mode>), copied off the SD card.
Exit status 0 = PASS, 1 = FAIL, 2 = usage error. Run with `python3 -I`.
"""
import argparse
import gzip
import hashlib
import os
import re
import struct
import sys
import zlib

MiB = 1024 * 1024

# Layout predicted from the update script of the 350d 2.2.31ww image
# (set_partition.es mtdparts, CIS partition-info table, fw_env.config,
# rcS/demo.sh mtdblock numbers). See docs/PHASE0.md §Expected layout.
PREDICTED = [
    ("IPL0", 0xC0000), ("IPL_CUST0", 0x60000), ("IPL_CUST1", 0x60000),
    ("UBOOT0", 0x60000), ("UBOOT1", 0x60000), ("ENV", 0x40000),
    ("KERNEL", 0x400000), ("RECOVERY", 0x400000), ("rootfs", 0x900000),
    ("KEY_CUST", 0xA0000), ("MISC", 0x480000), ("customer", 0x3E00000),
    ("UBI", 0x2820000),
]
BOOT_CHAIN = {"IPL", "IPL0", "IPL_CUST", "IPL_CUST0", "IPL_CUST1", "UBOOT", "UBOOT0", "UBOOT1", "CIS"}
VOLATILE = {"UBI", "ENV"}  # may change between the dump and the re-read
KCONFIG_KEYS = [
    "CONFIG_SMP", "CONFIG_NR_CPUS", "CONFIG_HZ", "CONFIG_PREEMPT", "CONFIG_CMDLINE",
    "CONFIG_IKCONFIG_PROC", "CONFIG_MODULES", "CONFIG_BLK_DEV_INITRD", "CONFIG_RD_GZIP", "CONFIG_RD_XZ",
    "CONFIG_MTD_UBI", "CONFIG_UBIFS_FS", "CONFIG_SQUASHFS", "CONFIG_SQUASHFS_XZ", "CONFIG_SQUASHFS_ZSTD",
    "CONFIG_OVERLAY_FS", "CONFIG_F2FS_FS", "CONFIG_EXT4_FS", "CONFIG_VFAT_FS", "CONFIG_EXFAT_FS",
    "CONFIG_WATCHDOG", "CONFIG_USB_GADGET", "CONFIG_USB_G_SERIAL", "CONFIG_USB_CONFIGFS",
    "CONFIG_CGROUPS", "CONFIG_NAMESPACES", "CONFIG_SECCOMP", "CONFIG_CFG80211", "CONFIG_CRYPTO_DEV_MSTAR",
]


def read_text(path):
    try:
        with open(path, "r", errors="replace") as f:
            return f.read()
    except OSError:
        return None


def file_hash(path, algo):
    h = hashlib.new(algo)
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(MiB), b""):
            h.update(chunk)
    return h.hexdigest()


def parse_proc_mtd(text):
    """Lines like: mtd0: 000c0000 00020000 "IPL0"."""
    out = []
    for line in (text or "").splitlines():
        m = re.match(r'\s*(mtd\d+):\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+"?([^"]*)"?', line)
        if m:
            out.append((m.group(1), int(m.group(2), 16), int(m.group(3), 16), m.group(4)))
    return out


def parse_sums(path):
    sums = {}
    for line in (read_text(path) or "").splitlines():
        parts = line.split()
        if len(parts) == 2:
            sums[parts[1]] = parts[0]
    return sums


def parse_kv_grep(text):
    """grep -H '' output -> {path: value}."""
    d = {}
    for line in (text or "").splitlines():
        if ":" in line:
            k, v = line.split(":", 1)
            d[k] = v.strip()
    return d


def first_int(s):
    m = re.search(r"-?\d+", s or "")
    return int(m.group()) if m else None


def fmt_size(n):
    return f"{n / MiB:.2f} MiB" if n >= MiB else f"{n / 1024:.0f} KiB"


def used_extent(path, erasesize):
    """Bytes up to the end of the last eraseblock that is not all 0xFF."""
    last = 0
    blank = b"\xff" * erasesize
    with open(path, "rb") as f:
        i = 0
        for block in iter(lambda: f.read(erasesize), b""):
            i += 1
            if block != blank[: len(block)]:
                last = i
    return last * erasesize


def parse_env(blob, env_size):
    data = blob[:env_size]
    if len(data) < 8:
        return None, {}
    crc_stored = struct.unpack("<I", data[:4])[0]
    body = data[4:]
    ok = (zlib.crc32(body) & 0xFFFFFFFF) == crc_stored
    env = {}
    for item in body.split(b"\0"):
        if not item:
            break
        k, _, v = item.partition(b"=")
        env[k.decode("latin1")] = v.decode("latin1")
    return ok, env


# ---------------------------------------------------------------- verify

def cmd_verify(outdir):
    fails, warns = [], []
    info = os.path.join(outdir, "info")
    flash = os.path.join(outdir, "flash")
    mtd_text = read_text(os.path.join(info, "mtd.txt"))
    parts = parse_proc_mtd(mtd_text)
    print(f"# Phase 0 backup verification: {os.path.basename(os.path.normpath(outdir))}\n")
    if not parts:
        print("FAIL: info/mtd.txt (copy of /proc/mtd) missing or empty")
        return 1
    done = read_text(os.path.join(outdir, "DONE"))
    if not done or "RESULT=PASS" not in done:
        fails.append(f"DONE says {done.strip() if done else 'nothing (run incomplete)'}")

    manifest = {}
    for line in (read_text(os.path.join(flash, "manifest.txt")) or "").splitlines():
        f = line.split()
        if len(f) >= 7:
            manifest[f[0]] = dict(name=f[1], exp=int(f[2]), got=int(f[3]), rc=f[4], sha_file=f[5], sha_dev=f[6])
    sha = parse_sums(os.path.join(flash, "SHA256SUMS"))
    md5 = parse_sums(os.path.join(flash, "MD5SUMS"))

    print("| mtd | name | size (/proc/mtd) | image | sha256 | md5 | re-read | used | note |")
    print("|---|---|---|---|---|---|---|---|---|")
    total = 0
    for dev, size, erase, name in parts:
        total += size
        note = []
        m = manifest.get(dev)
        safe = re.sub(r"[^A-Za-z0-9_.-]", "_", name)
        img_name = f"{dev}-{safe}.img"
        img = os.path.join(flash, img_name)
        if not os.path.exists(img):
            fails.append(f"{dev} {name}: image missing")
            print(f"| {dev} | {name} | {fmt_size(size)} | missing | | | | | |")
            continue
        got = os.path.getsize(img)
        size_ok = got == size
        if not size_ok:
            fails.append(f"{dev} {name}: image {got} bytes, /proc/mtd says {size}")
        h256 = file_hash(img, "sha256")
        hmd5 = file_hash(img, "md5")
        s_ok = sha.get(img_name) == h256
        m_ok = md5.get(img_name) == hmd5
        if not s_ok:
            fails.append(f"{dev} {name}: sha256 differs from SHA256SUMS (copy damaged?)")
        if not m_ok:
            fails.append(f"{dev} {name}: md5 differs from MD5SUMS")
        reread = "?"
        if m:
            if m["rc"] != "0":
                fails.append(f"{dev} {name}: dd exit status {m['rc']}")
            if m["sha_file"] == m["sha_dev"]:
                reread = "same"
            elif name in VOLATILE:
                reread = "changed"
                warns.append(f"{dev} {name}: second read differs (expected for a live {name})")
            else:
                reread = "DIFFERS"
                fails.append(f"{dev} {name}: second read of the device differs from the image")
        else:
            warns.append(f"{dev} {name}: no manifest line")
        used = used_extent(img, erase) if size_ok else 0
        if name in BOOT_CHAIN:
            note.append("boot chain")
        print(f"| {dev} | {name} | {fmt_size(size)} | {'ok' if size_ok else 'BAD SIZE'} | "
              f"{'ok' if s_ok else 'BAD'} | {'ok' if m_ok else 'BAD'} | {reread} | {fmt_size(used)} | {', '.join(note)} |")
    print(f"\nTotal in /proc/mtd: {total:#x} ({fmt_size(total)}).", end=" ")
    if total == 0x8000000 - 0x140000:
        print("That is 128 MiB minus 0x140000: the CIS area (blocks 0-9) is not exposed to Linux, as predicted.")
    else:
        print("Compare with the chip size in info/dmesg.txt.")

    # Predicted layout
    names = [(p[3], p[1]) for p in parts]
    if names == PREDICTED:
        print("Layout matches the prediction in docs/PHASE0.md exactly.")
    else:
        print("Layout differs from the prediction in docs/PHASE0.md:")
        for i in range(max(len(names), len(PREDICTED))):
            a = names[i] if i < len(names) else None
            b = PREDICTED[i] if i < len(PREDICTED) else None
            if a != b:
                print(f"  mtd{i}: device {a}  predicted {b}")

    # ECC / bad blocks
    before = parse_kv_grep(read_text(os.path.join(info, "ecc_before.txt")))
    after = parse_kv_grep(read_text(os.path.join(info, "ecc_after.txt")))
    for k in sorted(after):
        b, a = first_int(before.get(k)), first_int(after.get(k))
        if a and (k.endswith("bad_blocks") or (b is not None and a != b)):
            warns.append(f"{k.split('/sys/class/mtd/')[-1]}: before {b} after {a}")

    # U-Boot environment
    cfg = read_text(os.path.join(info, "fw_env_config.txt")) or ""
    m = re.search(r"/dev/(mtd\d+)\s+(0x[0-9a-fA-F]+|\d+)\s+(0x[0-9a-fA-F]+|\d+)", cfg)
    env_dev, env_off, env_size = (m.group(1), int(m.group(2), 0), int(m.group(3), 0)) if m else (None, 0, 0x20000)
    env_part = next((p for p in parts if p[0] == env_dev), None) or next((p for p in parts if p[3].upper() == "ENV"), None)
    if env_part:
        img = os.path.join(flash, f"{env_part[0]}-{re.sub(r'[^A-Za-z0-9_.-]', '_', env_part[3])}.img")
        if os.path.exists(img):
            with open(img, "rb") as f:
                f.seek(env_off)
                ok, env = parse_env(f.read(env_size), env_size)
            print(f"\nU-Boot environment in {env_part[0]} ({env_part[3]}), size {env_size:#x}: CRC {'ok' if ok else 'BAD'}")
            if not ok:
                warns.append("U-Boot env CRC does not match (wrong size/offset in fw_env.config, or redundant env)")
            for k in ("PackTime", "forceupd", "SdUpgradeImage", "ApkUpdStatus", "bootcmd", "bootargs", "mtdparts"):
                if k in env:
                    print(f"- `{k}` = `{env[k]}`")

    # UBI volumes
    ubi = read_text(os.path.join(flash, "ubi_manifest.txt"))
    if ubi:
        print("\nUBI volumes (vol name data_bytes image_bytes rc sha256):")
        for line in ubi.splitlines():
            f = line.split()
            print(f"- {' '.join(f[:5])}")
            if len(f) >= 6:
                img = os.path.join(flash, f"ubivol-{f[0]}-{f[1]}.img")
                if os.path.exists(img) and file_hash(img, "sha256") != f[5]:
                    fails.append(f"UBI volume {f[0]} {f[1]}: sha256 mismatch")
                if len(f) >= 5 and f[4] != "0":
                    fails.append(f"UBI volume {f[0]} {f[1]}: dd exit status {f[4]}")

    for w in warns:
        print(f"WARN: {w}")
    for e in fails:
        print(f"FAIL: {e}")
    print(f"\nRESULT: {'FAIL' if fails else 'PASS'}")
    return 1 if fails else 0


# ---------------------------------------------------------------- summary

def parse_samples(path):
    samples, cur, header = [], None, {}
    with open(path, "r", errors="replace") as f:
        for line in f:
            line = line.rstrip("\n")
            if line.startswith("# phase0 samples"):
                header = dict(kv.split("=", 1) for kv in line.split() if "=" in kv)
                continue
            if line.startswith("@@ "):
                cur = {"cpu": {}, "mem": {}, "disk": {}, "proc": {}, "temp": {}, "freq": [], "rec": None, "up": None}
                samples.append(cur)
                continue
            if cur is None or ":" not in line:
                continue
            path_, val = line.split(":", 1)
            if path_.endswith("/proc/uptime"):
                cur["up"] = float(val.split()[0])
            elif path_.endswith("/proc/stat"):
                if val.startswith("cpu"):
                    f = val.split()
                    cur["cpu"][f[0]] = [int(x) for x in f[1:]]
            elif path_.endswith("/proc/meminfo"):
                m = re.match(r"(\w+):\s+(\d+)", val)
                if m:
                    cur["mem"][m.group(1)] = int(m.group(2))
            elif path_.endswith("/proc/diskstats"):
                f = val.split()
                if len(f) >= 14:
                    cur["disk"][f[2]] = [int(x) for x in f[3:14]]
            elif re.search(r"/proc/\d+/stat$", path_):
                r = val.rfind(")")
                l = val.find("(")
                if r < 0 or l < 0:
                    continue
                pid = int(val[:l].strip())
                comm = val[l + 1:r]
                rest = val[r + 2:].split()
                if len(rest) > 21:
                    cur["proc"][pid] = (comm, int(rest[11]) + int(rest[12]), int(rest[21]))
            elif path_.endswith("/NTC"):
                cur["temp"]["NTC"] = first_int(val)
            elif path_.endswith("/TEMP_R"):
                cur["temp"]["TEMP_R"] = first_int(val)
            elif "thermal_zone" in path_:
                v = first_int(val)
                z = re.search(r"thermal_zone\d+", path_).group()
                cur["temp"][z] = v / 1000 if v and abs(v) > 1000 else v
            elif path_.endswith("scaling_cur_freq"):
                cur["freq"].append(int(val.strip() or 0))
            elif path_.endswith("/rec_status"):
                cur["rec"] = val.strip()
    return header, [s for s in samples if s["up"] is not None]


def pct(values, p):
    if not values:
        return None
    v = sorted(values)
    k = min(len(v) - 1, max(0, round(p / 100 * (len(v) - 1))))
    return v[k]


def avg(values):
    return sum(values) / len(values) if values else None


def f1(x, unit=""):
    return "n/a" if x is None else f"{x:.1f}{unit}"


def cmd_summary(outdir, replaced):
    path = os.path.join(outdir, "samples.txt") if os.path.isdir(outdir) else outdir
    header, s = parse_samples(path)
    if len(s) < 2:
        print("FAIL: fewer than two samples")
        return 1
    hz = int(header.get("hz", 100))
    page = int(header.get("page", 4096))
    sampler = header.get("pid")
    ncores = len([k for k in s[0]["cpu"] if k != "cpu"]) or 1
    dur = s[-1]["up"] - s[0]["up"]

    busy, iowait, idle = [], [], []
    for a, b in zip(s, s[1:]):
        ca, cb = a["cpu"].get("cpu"), b["cpu"].get("cpu")
        if not ca or not cb:
            continue
        d = [y - x for x, y in zip(ca, cb)]
        tot = sum(d[:8])
        if tot <= 0:
            continue
        idle.append(100 * d[3] / tot)
        iowait.append(100 * d[4] / tot)
        busy.append(100 * (tot - d[3] - d[4]) / tot)

    # per process: CPU % of the whole CPU (all cores) and RSS
    procs = {}
    for a, b in zip(s, s[1:]):
        dt = b["up"] - a["up"]
        if dt <= 0:
            continue
        for pid, (comm, t, rss) in b["proc"].items():
            p = procs.setdefault(pid, {"comm": comm, "cpu": [], "rss": []})
            p["rss"].append(rss * page)
            if pid in a["proc"]:
                p["cpu"].append(100 * (t - a["proc"][pid][1]) / hz / dt / ncores)
    if sampler and sampler.isdigit():
        procs.pop(int(sampler), None)

    mem = lambda k: [x["mem"][k] / 1024 for x in s if k in x["mem"]]
    memtotal = avg(mem("MemTotal"))
    avail = mem("MemAvailable")
    free = mem("MemFree")

    disks = [d for d in s[0]["disk"] if re.fullmatch(r"mmcblk\d+", d)] or [d for d in s[0]["disk"] if d.startswith("mmcblk")]
    disk = disks[0] if disks else None
    wr_mb, rd_mb, lat, util, inflight = [], [], [], [], []
    tot_w = tot_wms = 0
    if disk:
        for a, b in zip(s, s[1:]):
            if disk not in a["disk"] or disk not in b["disk"]:
                continue
            dt = b["up"] - a["up"]
            if dt <= 0:
                continue
            x, y = a["disk"][disk], b["disk"][disk]
            d = [q - p for p, q in zip(x, y)]
            # fields: reads, rmerged, rsect, rms, writes, wmerged, wsect, wms, inflight, io_ms, weighted
            rd_mb.append(d[2] * 512 / MiB / dt)
            wr_mb.append(d[6] * 512 / MiB / dt)
            if d[4] > 0:
                lat.append(d[7] / d[4])
            tot_w += d[4]
            tot_wms += d[7]
            util.append(min(100.0, 100 * d[9] / 1000 / dt))
            inflight.append(y[8])

    temps = {}
    for x in s:
        for k, v in x["temp"].items():
            if v is not None:
                temps.setdefault(k, []).append(v)
    freqs = [f / 1000 for x in s for f in x["freq"]]
    rec = [x["rec"] for x in s if x["rec"] is not None]

    print(f"# Phase 0 measurement summary: {os.path.basename(os.path.normpath(outdir))}\n")
    print(f"- Samples: {len(s)} over {dur / 60:.1f} min (interval {header.get('interval', '?')} s), {ncores} core(s)")
    if rec:
        print(f"- Recording (rec_status=1): {100 * rec.count('1') / len(rec):.0f}% of samples")
    else:
        print("- Recording state: /tmp/rec_status not seen")
    print(f"- CPU busy (all cores, excl. iowait): avg {f1(avg(busy), '%')}, p95 {f1(pct(busy, 95), '%')}, max {f1(max(busy) if busy else None, '%')}")
    print(f"- CPU idle: avg {f1(avg(idle), '%')}, p5 {f1(pct(idle, 5), '%')}; iowait avg {f1(avg(iowait), '%')}")
    if freqs:
        print(f"- CPU clock: min {min(freqs):.0f} MHz, avg {avg(freqs):.0f} MHz, max {max(freqs):.0f} MHz")
    print(f"- MemTotal {f1(memtotal, ' MB')}; MemAvailable min {f1(min(avail) if avail else None, ' MB')}, avg {f1(avg(avail), ' MB')}; MemFree min {f1(min(free) if free else None, ' MB')}")
    for k in ("Cached", "Shmem", "Unevictable", "Dirty", "Writeback", "CmaFree"):
        v = mem(k)
        if v:
            print(f"  - {k}: avg {avg(v):.1f} MB, max {max(v):.1f} MB")
    if disk:
        print(f"- SD ({disk}): write avg {f1(avg(wr_mb), ' MB/s')}, max {f1(max(wr_mb) if wr_mb else None, ' MB/s')}; read avg {f1(avg(rd_mb), ' MB/s')}")
        print(f"  - write latency (ms per completed write): overall {f1(tot_wms / tot_w if tot_w else None)}, "
              f"per-interval p95 {f1(pct(lat, 95))}, max {f1(max(lat) if lat else None)}")
        print(f"  - busy {f1(avg(util), '%')} avg, {f1(max(util) if util else None, '%')} max; in-flight max {max(inflight) if inflight else 'n/a'}")
    else:
        print("- SD: no mmcblk device in /proc/diskstats")
    for k, v in sorted(temps.items()):
        tail = v[-max(2, len(v) // 4):]
        rise = (tail[-1] - tail[0]) / max(1e-9, (len(tail) - 1) * float(header.get("interval", 5)) / 60)
        print(f"- {k}: start {v[0]}, min {min(v)}, avg {avg(v):.1f}, max {max(v)}; last-quarter trend {rise:+.2f} °C/min")
    print("\nTop processes by CPU (% of all cores; RSS max):\n")
    print("| pid | process | CPU avg | CPU max | RSS max |")
    print("|---|---|---|---|---|")
    ranked = sorted(procs.items(), key=lambda kv: -(avg(kv[1]["cpu"]) or 0))
    for pid, p in ranked[:12]:
        print(f"| {pid} | {p['comm']} | {f1(avg(p['cpu']), '%')} | {f1(max(p['cpu']) if p['cpu'] else None, '%')} | {max(p['rss']) / MiB:.1f} MB |")
    rss_sum = sum(max(p["rss"]) for p in procs.values() if p["rss"]) / MiB
    print(f"\nSum of process RSS (max each, shared pages counted twice): {rss_sum:.1f} MB")

    # Budget check against PLAN §7
    fails = []
    freed_cpu = sum(avg(p["cpu"]) or 0 for p in procs.values() if p["comm"] in replaced)
    freed_mem = sum(max(p["rss"]) for p in procs.values() if p["comm"] in replaced and p["rss"]) / MiB
    head_cpu = (avg(idle) or 0) + freed_cpu
    head_cpu_p5 = (pct(idle, 5) or 0) + freed_cpu
    head_mem = (min(avail) if avail else 0) + freed_mem
    print("\n## Budget check (PLAN §7: ours < 15% CPU, < 64 MB RAM)\n")
    if replaced:
        print(f"Counting as freed (stock processes ours replace): {', '.join(sorted(replaced))} -> {freed_cpu:.1f}% CPU, {freed_mem:.1f} MB")
    cpu_ok = head_cpu >= 25 and head_cpu_p5 >= 15
    mem_ok = head_mem >= 80
    if idle:
        print(f"- CPU headroom: avg {head_cpu:.1f}% (need >= 25: 15 + 10 margin), p5 {head_cpu_p5:.1f}% (need >= 15): {'PASS' if cpu_ok else 'AT RISK'}")
    else:
        print("- CPU headroom: n/a (no two samples with advancing CPU counters)")
    print(f"- RAM headroom: min MemAvailable + freed = {head_mem:.1f} MB (need >= 80: 64 + 16 margin): {'PASS' if mem_ok else 'AT RISK'}")
    ntc = temps.get("NTC")
    if ntc:
        t_ok = max(ntc) < 80
        print(f"- Heat: NTC max {max(ntc)} °C (need < 80; stock powers off above 84 for >10 s): {'PASS' if t_ok else 'FAIL'}")
        if not t_ok:
            fails.append("NTC")
    else:
        print("- Heat: NTC not sampled")
    if dirty := mem("Dirty"):
        half = len(dirty) // 2
        if half and avg(dirty[half:]) > 2 * max(1.0, avg(dirty[:half])):
            print("- SD: Dirty memory grows over the run (writes not keeping up?)")
    if rec and rec.count("1") < len(rec):
        print("- NOTE: not every sample was taken while recording")
    print(f"\nRESULT: {'FAIL' if fails else 'DONE'} (budget lines are findings, not a pass/fail of the camera)")
    return 1 if fails else 0


# ---------------------------------------------------------------- compare

def load_manifest(outdir):
    m = {}
    for line in (read_text(os.path.join(outdir, "flash", "manifest.txt")) or "").splitlines():
        f = line.split()
        if len(f) >= 7:
            m[f[1]] = (f[0], f[5], int(f[3]))
    return m


def cmd_compare(a, b):
    ma, mb = load_manifest(a), load_manifest(b)
    if not ma or not mb:
        print("FAIL: both folders need flash/manifest.txt (backup mode)")
        return 1
    print("| partition | before | after | result |")
    print("|---|---|---|---|")
    unexpected = 0
    for name in list(ma) + [n for n in mb if n not in ma]:
        x, y = ma.get(name), mb.get(name)
        if not x or not y:
            res = "only in one backup"
            unexpected += 1
        elif x[1] == y[1]:
            res = "identical"
        elif name in VOLATILE or name == "MISC":
            res = "changed (expected: written at runtime or by every update)"
        else:
            res = "CHANGED"
            unexpected += 1
        print(f"| {name} | {x[1][:12] if x else '-'} | {y[1][:12] if y else '-'} | {res} |")
    print(f"\n{unexpected} unexpected difference(s). After re-flashing the same image, boot chain, KERNEL, RECOVERY, rootfs and customer should be identical.")
    return 1 if unexpected else 0


# ---------------------------------------------------------------- fwcheck

def cmd_fwcheck(path, envdir):
    fails, warns = [], []
    size = os.path.getsize(path)
    with open(path, "rb") as f:
        head = f.read(0x4000)
        f.seek(max(0, size - 4096))
        tail = f.read()
    script = head.split(b"%")[0].decode("latin1")
    m = re.match(r"#PackTime (\d+),(\w+)", script)
    if not m:
        print("FAIL: no '#PackTime …' update-script header: not an A800S SD update image")
        return 1
    packtime, flash = m.group(1), m.group(2)
    print(f"Image: {os.path.basename(path)}, {size} bytes, PackTime {packtime}, flash type {flash}")
    if flash != "spinand":
        fails.append(f"flash type {flash}, the A800S is spinand")
    parts, cur = [], None
    for line in script.splitlines():
        mm = re.match(r"# File Partition: (\S+)", line)
        if mm:
            cur = mm.group(1)
            parts.append([cur, 0, []])
            continue
        if cur:
            mm = re.match(r"fatload mmc 0 0x[0-9a-f]+ \$\(SdUpgradeImage\) (0x[0-9a-f]+) (0x[0-9a-f]+)", line, re.I)
            if mm:
                parts[-1][1] += int(mm.group(1), 16)
                if int(mm.group(1), 16) + int(mm.group(2), 16) > size:
                    fails.append(f"{cur}: payload runs past the end of the file")
            parts[-1][2].append(line.strip())
    print("\n| section | bytes | writes |")
    print("|---|---|---|")
    for name, n, lines in parts:
        tgt = sorted({w.split()[2] if w.startswith("nand erase.part") else w.split()[3]
                      for w in lines if w.startswith(("nand erase.part", "nand write.e"))} - {"UBI"})
        extra = []
        if any(l.startswith("writecis") for l in lines):
            extra.append("CIS")
        extra += ["UBI volume " + l.split()[3] for l in lines if l.startswith("ubi write")]
        extra += ["creates UBI volume " + l.split()[2] for l in lines if l.startswith("ubi create")]
        if any("nand erase.part UBI" in l for l in lines):
            extra.append("ERASES all of UBI")
        if any(l.startswith("saveenv") for l in lines):
            extra.append("U-Boot env (saveenv)")
        print(f"| {name} | {n} | {', '.join(tgt + extra)} |")
    bc = [p[0] for p in parts if p[0] in ("cis.es", "ipl.es", "ipl_cust.es", "uboot.es")]
    if bc:
        warns.append(f"this image rewrites the boot chain ({', '.join(bc)}); a power cut during those writes is not SD-recoverable")

    t = tail.decode("latin1")
    mm = re.search(r"MYMD5=([0-9a-fA-F]{32}) FILE_SIZE=(\d+)", t)
    if not mm:
        fails.append("no 'MYMD5=… FILE_SIZE=…' trailer (U-Boot rejects it unless SKIPMD5.txt is on the card)")
    else:
        want, n = mm.group(1).lower(), int(mm.group(2))
        h = hashlib.md5()
        with open(path, "rb") as f:
            left = n
            while left > 0:
                chunk = f.read(min(MiB, left))
                if not chunk:
                    break
                h.update(chunk)
                left -= len(chunk)
        got = h.hexdigest()
        print(f"\nTrailer: MYMD5={want} FILE_SIZE={n}; computed md5 of first {n} bytes = {got}: {'ok' if got == want else 'MISMATCH'}")
        if got != want:
            fails.append("MD5 trailer mismatch: the file is damaged")
    print(f"sha256 of the whole file: {file_hash(path, 'sha256')}")

    if envdir:
        pe = read_text(os.path.join(envdir, "info", "fw_printenv.txt")) or ""
        mm = re.search(r"^PackTime=(\d+)", pe, re.M)
        if not mm:
            warns.append("no PackTime in info/fw_printenv.txt; cannot confirm this is the installed image")
        elif mm.group(1) == packtime:
            print(f"Installed PackTime (fw_printenv) {mm.group(1)} = image PackTime: same build as installed.")
        else:
            fails.append(f"installed PackTime {mm.group(1)} differs from image PackTime {packtime}: not the installed build")
    for w in warns:
        print(f"WARN: {w}")
    for e in fails:
        print(f"FAIL: {e}")
    print(f"\nRESULT: {'FAIL' if fails else 'PASS'}")
    return 1 if fails else 0


def kconfig_summary(outdir):
    p = os.path.join(outdir, "info", "config.gz")
    if not os.path.exists(p):
        return
    try:
        text = gzip.decompress(open(p, "rb").read()).decode("latin1")
    except (OSError, EOFError):
        return
    print("\nKernel config (from /proc/config.gz):")
    for k in KCONFIG_KEYS:
        mm = re.search(rf"^({k}=.*|# {k} is not set)$", text, re.M)
        print(f"- {mm.group(1) if mm else k + ' (absent)'}")


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    v = sub.add_parser("verify")
    v.add_argument("outdir")
    s = sub.add_parser("summary")
    s.add_argument("outdir")
    s.add_argument("--replaced", default="", help="comma-separated stock process names ours will replace")
    c = sub.add_parser("compare")
    c.add_argument("before")
    c.add_argument("after")
    w = sub.add_parser("fwcheck")
    w.add_argument("image")
    w.add_argument("--env", help="phase0 output folder whose info/fw_printenv.txt gives the installed PackTime")
    a = ap.parse_args(argv)
    if a.cmd == "verify":
        rc = cmd_verify(a.outdir)
        kconfig_summary(a.outdir)
        return rc
    if a.cmd == "summary":
        return cmd_summary(a.outdir, {x for x in a.replaced.split(",") if x})
    if a.cmd == "compare":
        return cmd_compare(a.before, a.after)
    return cmd_fwcheck(a.image, a.env)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
