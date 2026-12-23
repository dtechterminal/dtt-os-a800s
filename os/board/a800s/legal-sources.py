#!/usr/bin/env python3
"""Corresponding source of a DTT Dashcam release image (os/README.md "GPL and other copyleft").

Runs in the build container after `make legal-info` (os/docker/inside.sh):

    python3 -I legal-sources.py LEGAL_INFO BUILDROOT_TARBALL OS_DIR OUT.tar VERSION \
        [--extra NAME=PATH]...

Writes one uncompressed tar (the archives inside are compressed already) with:

  SOURCES.md                       what is here and how to rebuild the image
  sources/<pkg>-<version>/         Buildroot's legal-info copy of every target package whose
                                   licence is GPL or LGPL: the upstream archive, the patches
                                   Buildroot applied, and Buildroot's hash file
  licenses/                        the licence texts of every target package (legal-info)
  buildroot.config, manifest.csv,  Buildroot's configuration and legal-info files
  legal-info.sha256, README
  buildroot/<tarball>              Buildroot itself (its skeleton and init scripts are in the
                                   image; GPL-2.0), as downloaded and checked by inside.sh
  dtt-os/                          our BR2_EXTERNAL tree (os/: defconfig, busybox fragment,
                                   overlay, post-build scripts), without os/out
  configs/<NAME>                   --extra files (the busybox .config the image was built with)

Fails if a GPL/LGPL package has no source directory or the tar would not fit a GitHub release
asset (2 GiB). The output depends only on the inputs: sorted, owner 0, fixed modes, mtime
SOURCE_DATE_EPOCH (0 when unset). tools/release/check-sources.py checks it independently.
"""
import csv
import hashlib
import io
import os
import re
import sys
import tarfile

GITHUB_ASSET_MAX = 2 * 1024**3
COPYLEFT = re.compile(r"\bL?GPL", re.I)


def die(msg):
    print(f"legal-sources: {msg}", file=sys.stderr)
    sys.exit(1)


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def files_under(root):
    out = []
    for d, dirs, names in os.walk(root):
        dirs.sort()
        for n in sorted(names):
            out.append(os.path.join(d, n))
    return out


def main(argv):
    extras = []
    args = []
    it = iter(argv)
    for a in it:
        if a == "--extra":
            name, _, path = next(it, "").partition("=")
            if not name or not path:
                die("--extra NAME=PATH")
            extras.append((name, path))
        else:
            args.append(a)
    if len(args) != 5:
        die(__doc__.split("\n\n")[1])
    legal, br_tar, os_dir, out, version = args
    mtime = int(os.environ.get("SOURCE_DATE_EPOCH") or 0)

    with open(os.path.join(legal, "manifest.csv"), newline="") as f:
        rows = list(csv.DictReader(f))
    gpl = [r for r in rows if COPYLEFT.search(r["LICENSE"])]
    if not gpl:
        die("no GPL/LGPL package in manifest.csv: not a legal-info of this image?")

    members = []  # (name in tar, path on disk or bytes)
    listing = []
    for r in gpl:
        pkg, ver = r["PACKAGE"], r["VERSION"]
        d = os.path.join(legal, "sources", f"{pkg}-{ver}")
        files = files_under(d) if os.path.isdir(d) else []
        if not files:
            die(f"{pkg} {ver} ({r['LICENSE']}): no source in {d}")
        archive = r["SOURCE ARCHIVE"]
        if archive and not any(os.path.basename(p) == archive for p in files):
            die(f"{pkg} {ver}: {archive} is not in {d}")
        for p in files:
            members.append((os.path.join("sources", os.path.relpath(p, os.path.join(legal, "sources"))), p))
        patches = [os.path.basename(p) for p in files if p.endswith((".patch", ".diff"))]
        arch = os.path.join(d, archive) if archive else None
        listing.append((pkg, ver, " ".join(r["LICENSE"].split()), archive,
                        sha256(arch) if arch and os.path.exists(arch) else "", r["SOURCE SITE"], patches))
    for p in files_under(os.path.join(legal, "licenses")):
        members.append((os.path.relpath(p, legal), p))
    for n in ["buildroot.config", "manifest.csv", "legal-info.sha256", "README"]:
        p = os.path.join(legal, n)
        if os.path.exists(p):
            members.append((n, p))
        elif n in ("buildroot.config", "manifest.csv"):
            die(f"no {p}")
    if not os.path.isfile(br_tar):
        die(f"no Buildroot tarball {br_tar}")
    members.append((os.path.join("buildroot", os.path.basename(br_tar)), br_tar))
    for p in files_under(os_dir):
        rel = os.path.relpath(p, os_dir)
        if rel.split(os.sep)[0] in ("out",) or "/__pycache__/" in f"/{rel}":
            continue
        members.append((os.path.join("dtt-os", rel), p))
    for name, p in extras:
        if not os.path.isfile(p):
            die(f"--extra {name}: no {p}")
        members.append((os.path.join("configs", name), p))

    br_name = os.path.basename(br_tar)
    md = [
        f"# DTT Dashcam {version}: corresponding source",
        "",
        f"The source of the free software in `dtt-dashcam-{version}.dttpkg` (its slot image) that is under",
        "the GPL or LGPL, with the licence texts and everything needed to build the image again.",
        "Made by Buildroot's `make legal-info` and `os/board/a800s/legal-sources.py`.",
        "",
        "| Package | Version | Licence | Source archive | SHA-256 | Patches |",
        "|---|---|---|---|---|---|",
    ]
    for pkg, ver, lic, archive, h, site, patches in listing:
        md.append(f"| {pkg} | {ver} | {lic} | `sources/{pkg}-{ver}/{archive}` | `{h}` | {', '.join(patches) or 'none'} |")
    md += [
        "",
        "Upstream sites: " + "; ".join(f"{p}: {s}" for p, _, _, _, _, s, _ in listing if s) + ".",
        "",
        "Also here: `licenses/` (every target package's licence files), `buildroot.config` and",
        f"`manifest.csv` (Buildroot's configuration and package list), `buildroot/{br_name}`",
        "(Buildroot itself, GPL-2.0: the image's skeleton and init scripts come from it),",
        "`dtt-os/` (our Buildroot external tree, `os/` in the repository) and `configs/` (the",
        "busybox configuration the image was built with).",
        "",
        "Our own programs (`/usr/bin/dtt`, `/usr/bin/recorderd`) are MIT OR Apache-2.0; their source",
        "is the repository at the release tag. The stock kernel and the vendor files stay on the",
        "camera and are not part of this image.",
        "",
        "`dtt-os/board/a800s/modules/` has our own kernel modules, GPL-2.0, each with its source,",
        "build script and licence text beside the `.ko`. They are in lab images only, not in this one.",
        "",
        "## Rebuild",
        "",
        "With Docker, from the repository at the release tag (os/README.md \"Build\"):",
        "",
        "```sh",
        f"DTT_RELEASE_BUILD=1 DTT_RELEASE_VERSION={version} DTT_RELEASE_COUNTER=<counter> os/build.sh",
        "```",
        "",
        "Without the repository: unpack Buildroot, put the `sources/` archives in its download",
        "directory, and build our external tree with its configuration (the MIT, BSD and ISC",
        "packages download from their sites as usual; our binaries come from a `cargo build` of",
        "the repository, see os/package/dtt-bins):",
        "",
        "```sh",
        f"tar xJf buildroot/{br_name} && cd {br_name.removesuffix('.tar.xz')}",
        "mkdir -p dl && cp ../sources/*/*.tar.* dl/",
        "make BR2_EXTERNAL=../dtt-os BR2_DL_DIR=$PWD/dl dtt_a800s_defconfig",
        "DTT_PREBUILT_DIR=/path/to/bins make BR2_DL_DIR=$PWD/dl",
        "```",
        "",
    ]
    members.append(("SOURCES.md", "\n".join(md).encode()))

    names = [m[0] for m in members]
    if len(set(names)) != len(names):
        die("duplicate names in the tar")
    members.sort(key=lambda m: (m[0] != "SOURCES.md", m[0]))
    with tarfile.open(out, "w", format=tarfile.GNU_FORMAT) as t:
        for name, src in members:
            if isinstance(src, bytes):
                ti = tarfile.TarInfo(name)
                ti.size = len(src)
                data = io.BytesIO(src)
            else:
                ti = tarfile.TarInfo(name)
                st = os.stat(src)
                ti.size = st.st_size
                ti.mode = 0o755 if st.st_mode & 0o111 else 0o644
                data = open(src, "rb")
            ti.mtime, ti.uid, ti.gid, ti.uname, ti.gname = mtime, 0, 0, "", ""
            if isinstance(src, bytes):
                ti.mode = 0o644
            t.addfile(ti, data)
            data.close()
    size = os.path.getsize(out)
    if size > GITHUB_ASSET_MAX:
        os.remove(out)
        die(f"{size} bytes, over GitHub's 2 GiB asset limit: split it")
    print(f"{out}: {size} bytes, {len(listing)} GPL/LGPL packages: "
          + ", ".join(f"{p} {v}" for p, v, *_ in listing))


if __name__ == "__main__":
    main(sys.argv[1:])
