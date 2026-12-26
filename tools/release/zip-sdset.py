#!/usr/bin/env python3
"""Packs the signed SD set as a release asset (RELEASING.md, release workflow job `card`).

    tools/release/zip-sdset.py --set SET_DIR --version V --out DIR

SET_DIR is the signed set tools/release/package-sdset.sh made (a800s-VERSION). Writes
dtt-dashcam-V-sdcard-set.zip, for the web installer and for people who build the card file from
source. Refuses a set with any file its manifest does not name. The same inputs give the same
bytes. Standard library only.
"""
import argparse
import json
import os
import pathlib
import sys
import time
import zipfile


def fail(msg):
    sys.exit(f"zip-sdset: {msg}")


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


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--set", required=True, type=pathlib.Path)
    a.add_argument("--version", required=True)
    a.add_argument("--out", required=True, type=pathlib.Path)
    a = a.parse_args()
    when = max(int(os.environ.get("SOURCE_DATE_EPOCH", "0") or 0), 315532800)  # zip starts in 1980
    folder = a.set.resolve()
    files = read_set(folder, a.version)
    a.out.mkdir(parents=True, exist_ok=True)
    path = a.out / f"dtt-dashcam-{a.version}-sdcard-set.zip"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for name, data in files.items():
            i = zipfile.ZipInfo(f"{folder.name}/{name}", time.gmtime(when)[:6])
            i.create_system = 3
            i.external_attr = 0o100644 << 16
            i.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(i, data)
    print(f"{path.name} {path.stat().st_size} bytes")


if __name__ == "__main__":
    main()
