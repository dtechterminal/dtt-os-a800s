#!/usr/bin/env python3
"""Checks a release slot image before it is signed (RELEASING.md, release workflow).

    tools/release/check-slot.py SLOT_IMG VERSION COUNTER

slot.img is a gzip'd newc cpio padded with zeros to 2048-byte pages (os/README.md).
Refuses: anything of a lab or debug image (dropbear, SSH keys or config, the lab and SD-log
files), a release identity other than VERSION/COUNTER, padding that is not zero, and an
image over the stock bootcmd read (0x780000; post-image.sh enforces it too). Prints the
image's size, SHA-256 and file count. Standard library only.
"""
import gzip
import hashlib
import json
import sys
import zlib

STOCK_READ = 0x780000
PAGE = 2048

# Paths (without the leading "./") that only lab or debug images have (os/README.md
# "Debug image", board/a800s/post-build.sh 1b and 2, board/a800s/debug-sdlog/).
FORBIDDEN_EXACT = {
    "usr/sbin/dropbear", "usr/bin/dropbearkey", "usr/bin/dropbearconvert", "usr/bin/dbclient",
    "usr/bin/scp", "etc/dropbear", "root/.ssh", "usr/sbin/dtt-debug-lab", "etc/dtt/debug-lab",
    "etc/ssh", "usr/sbin/sshd", "usr/sbin/telnetd", "usr/sbin/dtt-lab-ui",
}
FORBIDDEN_PREFIX = ("etc/dropbear/", "root/.ssh/", "etc/dtt/debug-lab/", "etc/ssh/")
FORBIDDEN_SUBSTR = ("ssh_host_", "authorized_keys", "debug-sdlog", "dtt-sdlog", "wifi.conf", "dtt-lab-")
# Text that only a lab or debug image's init and service files carry.
FORBIDDEN_TEXT = {
    "etc/inittab": (b"dtt-sdlog",),
    "etc/dtt/services.toml": (b"dtt-debug-lab", b"dropbear", b"dtt-lab-", b"dtt-sdlog"),
}


def fail(msg):
    sys.exit(f"check-slot: {msg}")


def gunzip_first_member(data):
    d = zlib.decompressobj(16 + zlib.MAX_WBITS)
    out = d.decompress(data) + d.flush()
    if not d.eof:
        fail("gzip stream is truncated")
    return out, d.unused_data


def cpio_entries(buf):
    off = 0
    while True:
        if buf[off:off + 6] != b"070701":
            fail(f"not a newc cpio entry at {off}")
        h = buf[off:off + 110]
        f = [int(h[6 + 8 * i:14 + 8 * i], 16) for i in range(13)]
        mode, filesize, namesize = f[1], f[6], f[11]
        name_start = off + 110
        name = buf[name_start:name_start + namesize - 1].decode("utf-8", "replace")
        data_start = (name_start + namesize + 3) & ~3
        data = buf[data_start:data_start + filesize]
        off = (data_start + filesize + 3) & ~3
        if name == "TRAILER!!!":
            return
        yield name.removeprefix("./").lstrip("/"), mode, data


def main():
    if len(sys.argv) != 4:
        fail("usage: check-slot.py SLOT_IMG VERSION COUNTER")
    path, version, counter = sys.argv[1], sys.argv[2], int(sys.argv[3])
    img = open(path, "rb").read()
    if len(img) % PAGE:
        fail(f"{len(img)} bytes is not a whole number of {PAGE}-byte pages")
    if len(img) > STOCK_READ:
        fail(f"{len(img)} bytes is over the stock bootcmd read of {STOCK_READ}")
    archive, rest = gunzip_first_member(img)
    if rest.strip(b"\0"):
        fail("bytes after the gzip stream that are not zero padding")
    release = None
    names = []
    for name, _mode, data in cpio_entries(archive):
        names.append(name)
        if name in FORBIDDEN_EXACT or name.startswith(FORBIDDEN_PREFIX) or any(
            s in name for s in FORBIDDEN_SUBSTR
        ):
            fail(f"lab or debug file in a release image: {name}")
        for text in FORBIDDEN_TEXT.get(name, ()):
            if text in data:
                fail(f"{name} mentions {text.decode()}: lab or debug image")
        if name == "etc/dtt/release.json":
            release = json.loads(data)
    if release is None:
        fail("no etc/dtt/release.json")
    want = {"product": "dtt-os-a800s", "version": version, "counter": counter}
    if release != want:
        fail(f"etc/dtt/release.json is {release}, expected {want}")
    for must in ("usr/bin/dtt", "usr/bin/dtt-updater", "etc/dtt/layout.toml", "etc/fw_env.config"):
        if must not in names:
            fail(f"missing {must}")
    print(f"slot.img {len(img)} bytes, sha256 {hashlib.sha256(img).hexdigest()}, "
          f"{len(names)} files, release {version} counter {counter}: release image OK")


if __name__ == "__main__":
    main()
