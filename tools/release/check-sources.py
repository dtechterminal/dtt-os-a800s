#!/usr/bin/env python3
"""Checks a release's corresponding-source tar (RELEASING.md; the release workflow).

    python3 -I tools/release/check-sources.py SOURCES.tar LEGAL-MANIFEST.csv VERSION

LEGAL-MANIFEST.csv is the manifest of the image being released (os/out/legal-manifest.csv).
Fails unless the tar (made by os/board/a800s/legal-sources.py) holds, for every package whose
licence is GPL or LGPL, its source archive under sources/<package>-<version>/, and also
SOURCES.md for this version, the licence texts, Buildroot's configuration and the same
manifest, the Buildroot tarball, our external tree's defconfig and the source of our kernel module; and fits a GitHub release
asset (2 GiB). It reads only names, sizes and three small files, so it is quick on ~250 MB.
"""
import csv
import io
import os
import re
import sys
import tarfile

GITHUB_ASSET_MAX = 2 * 1024**3
COPYLEFT = re.compile(r"\bL?GPL", re.I)


def fail(msg):
    print(f"check-sources: {msg}", file=sys.stderr)
    sys.exit(1)


def main(argv):
    if len(argv) != 3:
        fail(__doc__.split("\n\n")[1].strip())
    tar_path, manifest_path, version = argv
    if not os.path.isfile(tar_path):
        fail(f"no {tar_path}: a release carries its corresponding source")
    size = os.path.getsize(tar_path)
    if size > GITHUB_ASSET_MAX:
        fail(f"{tar_path} is {size} bytes, over GitHub's 2 GiB asset limit")
    with open(manifest_path, newline="") as f:
        manifest = f.read()
    rows = list(csv.DictReader(io.StringIO(manifest)))
    gpl = [r for r in rows if COPYLEFT.search(r["LICENSE"])]
    if not gpl:
        fail(f"{manifest_path} lists no GPL/LGPL package")

    try:
        t = tarfile.open(tar_path, "r:")
    except tarfile.TarError as e:
        fail(f"{tar_path}: {e}")
    with t:
        members = {m.name: m for m in t.getmembers()}

        def text(name):
            m = members.get(name)
            if m is None or not m.isfile():
                fail(f"{name} is not in the tar")
            return t.extractfile(m).read().decode()

        for name in members:
            if name.startswith("/") or ".." in name.split("/"):
                fail(f"unsafe name {name!r} in the tar")
        md = text("SOURCES.md")
        if f"DTT Dashcam {version}:" not in md:
            fail(f"SOURCES.md is not for version {version}")
        if text("manifest.csv") != manifest:
            fail("the tar's manifest.csv is not the released image's manifest")
        if "BR2_arm=y" not in text("buildroot.config"):
            fail("buildroot.config is not a Buildroot configuration")
        if not any(n.startswith("licenses/") and members[n].isfile() for n in members):
            fail("no licence texts (licenses/)")
        if not any(re.fullmatch(r"buildroot/buildroot-[0-9.]+\.tar\.(xz|gz|bz2)", n) and members[n].size > 0 for n in members):
            fail("no Buildroot tarball (buildroot/)")
        if "dtt-os/configs/dtt_a800s_defconfig" not in members:
            fail("no dtt-os/configs/dtt_a800s_defconfig (our external tree)")
        # Our kernel modules in the image (os/README.md "Our kernel modules"): Buildroot's
        # manifest does not know them.
        common = ("Kbuild", "kernel.config", "build.sh", "inside.sh", "Dockerfile", "COPYING")
        for mod, code in (("dtt_flash_cpu", ("dtt_flash_cpu.c",)), ("dtt_vstage", ("dtt_vstage.c", "dtt_vstage.h"))):
            for name in code + common:
                path = f"dtt-os/board/a800s/modules/{mod}/{name}"
                m = members.get(path)
                if m is None or m.size == 0:
                    fail(f"no {path} (source of the kernel module in the image)")
        missing = []
        for r in gpl:
            pkg, ver, archive = r["PACKAGE"], r["VERSION"], r["SOURCE ARCHIVE"]
            d = f"sources/{pkg}-{ver}/"
            files = [n for n in members if n.startswith(d) and members[n].isfile() and members[n].size > 0]
            if not files or (archive and d + archive not in files):
                missing.append(f"{pkg} {ver} ({r['LICENSE']}): {d}{archive}")
            elif f"| {pkg} | {ver} |" not in md:
                missing.append(f"{pkg} {ver}: not listed in SOURCES.md")
        if missing:
            fail("missing source:\n  " + "\n  ".join(missing))
    print(f"{os.path.basename(tar_path)}: {size} bytes, source of {len(gpl)} GPL/LGPL packages: "
          + ", ".join(r["PACKAGE"] for r in gpl))


if __name__ == "__main__":
    main(sys.argv[1:])
