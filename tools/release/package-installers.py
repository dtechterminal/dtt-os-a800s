#!/usr/bin/env python3
"""Packs the installers people download (RELEASING.md, release workflow job `installers`).

    tools/release/package-installers.py --set SET_DIR --version V --out DIR --notices THIRD_PARTY.txt
        [--windows dtt-install.exe] [--macos dtt-install] [--linux dtt-install:ARCH]...

SET_DIR is the signed set tools/release/package-sdset.sh made (a800s-VERSION). Writes
dtt-dashcam-V-sdcard-set.zip (the set alone, for the web installer) and, per program given,
dtt-install-windows.zip, dtt-install-macos.zip and dtt-install-linux-ARCH.tar.gz. Those names
have no version, so README links to releases/latest/download/ keep working. Each unpacks to one
folder: the program, `dtt-dashcam/` (the set), READ ME FIRST.txt and the licences.

Refuses a test build of the program, a program of the wrong kind, and a set with any file its
manifest does not name. The same inputs give the same bytes. Standard library only.
"""
import argparse
import gzip
import io
import json
import os
import pathlib
import struct
import sys
import tarfile
import time
import zipfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
TEST_MARK = b"TEST-BUILD-NOT-FOR-RELEASE"
RELEASES = "https://github.com/dtechterminal/dtt-os-a800s/releases"

START = {
    "windows": "Double-click dtt-install.exe.\n"
               "Windows may say it does not know this program: choose More info, then Run anyway.",
    "macos": "Double-click dtt-install. A Terminal window opens.\n"
             "macOS blocks it the first time, because the program is not registered with Apple:\n"
             "open System Settings > Privacy & Security, scroll down, choose Open Anyway, and\n"
             "double-click it again.",
    "linux": "Open a terminal in this folder and run ./dtt-install",
}

README = """DTT Dashcam {version} for the 70mai A800S: installer

Unofficial firmware, not made or supported by 70mai. Use it at your own risk.

You need
- a 70mai A800S,
- your own copy of 70mai's firmware 2.2.31ww (where it comes from:
  https://github.com/dtechterminal/dtt-os-a800s#with-the-installer-instead). Without one, take the
  ready FW_DR2800.bin from the release page below; then you don't need this program,
- the camera's memory card and a card reader.

Start
{start}

The program asks for the 70mai file and the card, checks both, writes FW_DR2800.bin to the card
and tells you what to do next. It sends nothing anywhere and needs no internet.
Keep this folder together: the program needs the dtt-dashcam folder next to it.

Licences
DTT Dashcam is MIT or Apache-2.0 (LICENSE-MIT.txt, LICENSE-APACHE.txt); the libraries in this
program are in THIRD-PARTY.txt. dtt-dashcam/slot.img also holds GPL and LGPL software; its
source is dtt-dashcam-{version}-sources.tar on the same release page:
{releases}
"""


def fail(msg):
    sys.exit(f"package-installers: {msg}")


def check_program(kind, data):
    if TEST_MARK in data:
        fail(f"the {kind} program is a test build")
    if kind == "windows":
        ok = data[:2] == b"MZ"
    elif kind == "macos":
        # A universal file (big-endian header) with x86_64 and arm64.
        ok = data[:4] == b"\xca\xfe\xba\xbe"
        if ok:
            n = struct.unpack(">I", data[4:8])[0]
            cpus = {struct.unpack(">I", data[8 + 20 * i:12 + 20 * i])[0] for i in range(min(n, 8))}
            ok = cpus == {0x01000007, 0x0100000C}
    else:
        machine = {"x86_64": 62, "aarch64": 183}.get(kind.removeprefix("linux-"))
        ok = data[:4] == b"\x7fELF" and struct.unpack("<H", data[18:20])[0] == machine
    if not ok:
        fail(f"the {kind} program is not one for {kind}")


def read_set(folder, version):
    m = json.loads((folder / "manifest.json").read_text())
    if m["version"] != version or m["set"] != f"a800s-{version}" or folder.name != m["set"]:
        fail(f"{folder} holds {m['set']} {m['version']}, expected a800s-{version}")
    want = {"manifest.json", "manifest.sig", m["slot"]["file"]}
    want |= {f["file"] for k in ("misc", "app") for f in m.get(k, [])}
    have = {p.name for p in folder.iterdir()}
    if have != want:
        fail(f"{folder} holds {sorted(have ^ want)} besides or instead of what its manifest names")
    return {n: (folder / n).read_bytes() for n in sorted(have)}


def write_zip(path, files, when):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for name, (data, mode) in files.items():
            i = zipfile.ZipInfo(name, time.gmtime(when)[:6])
            i.create_system = 3  # Unix, so macOS keeps the program executable
            i.external_attr = (0o100000 | mode) << 16
            i.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(i, data)


def write_tar(path, files, when):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as t:
        for name, (data, mode) in files.items():
            i = tarfile.TarInfo(name)
            i.size, i.mode, i.mtime = len(data), mode, when
            t.addfile(i, io.BytesIO(data))
    path.write_bytes(gzip.compress(raw.getvalue(), 9, mtime=0))


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--set", required=True, type=pathlib.Path)
    a.add_argument("--version", required=True)
    a.add_argument("--out", required=True, type=pathlib.Path)
    a.add_argument("--notices", required=True, type=pathlib.Path)
    a.add_argument("--windows", type=pathlib.Path)
    a.add_argument("--macos", type=pathlib.Path)
    a.add_argument("--linux", action="append", default=[], metavar="FILE:ARCH")
    a = a.parse_args()
    when = max(int(os.environ.get("SOURCE_DATE_EPOCH", "0") or 0), 315532800)  # zip starts in 1980
    files = read_set(a.set.resolve(), a.version)
    a.out.mkdir(parents=True, exist_ok=True)
    write_zip(a.out / f"dtt-dashcam-{a.version}-sdcard-set.zip",
              {f"{a.set.resolve().name}/{n}": (d, 0o644) for n, d in files.items()}, when)

    programs = [(k, p) for k, p in (("windows", a.windows), ("macos", a.macos)) if p]
    for spec in a.linux:
        path, _, arch = spec.rpartition(":")
        programs.append((f"linux-{arch}", pathlib.Path(path)))
    notices = a.notices.read_bytes()
    if not notices.strip():
        fail("the third-party notices are empty")
    for kind, path in programs:
        program = path.read_bytes()
        check_program(kind, program)
        system = kind.split("-")[0]
        text = README.format(version=a.version, start=START[system], releases=RELEASES)
        texts = {
            "READ ME FIRST.txt": text.encode(),
            "LICENSE-MIT.txt": (ROOT / "LICENSE-MIT").read_bytes(),
            "LICENSE-APACHE.txt": (ROOT / "LICENSE-APACHE").read_bytes(),
            "THIRD-PARTY.txt": notices,
        }
        if system == "windows":
            texts = {n: d.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n") for n, d in texts.items()}
        top = f"dtt-install-{a.version}"
        out = {f"{top}/{'dtt-install.exe' if system == 'windows' else 'dtt-install'}": (program, 0o755)}
        out |= {f"{top}/{n}": (d, 0o644) for n, d in texts.items()}
        out |= {f"{top}/dtt-dashcam/{n}": (d, 0o644) for n, d in files.items()}
        if system == "linux":
            write_tar(a.out / f"dtt-install-{kind}.tar.gz", out, when)
        else:
            write_zip(a.out / f"dtt-install-{kind}.zip", out, when)
    for p in sorted(a.out.iterdir()):
        print(f"{p.name} {p.stat().st_size} bytes")


if __name__ == "__main__":
    main()
