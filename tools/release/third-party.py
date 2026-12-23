#!/usr/bin/env python3
"""Licence texts of the crates in a program we give out: name, version, licence and the crate's
own licence files, for THIRD-PARTY.txt in the installer archives.

    tools/release/third-party.py CRATE > THIRD-PARTY.txt

Reads `cargo metadata` and the crates' sources in cargo's registry. Every platform's
dependencies are listed. Fails when a crate carries no licence text. Standard library only.
"""
import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]


def main():
    crate = sys.argv[1]
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout)
    packages = {p["id"]: p for p in meta["packages"]}
    # What the build links, by name and version: resolved per crate, without unused features.
    tree = subprocess.run(
        ["cargo", "tree", "--locked", "-p", crate, "-e", "normal", "--target", "all",
         "--prefix", "none", "--format", "{p}"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout
    linked = {tuple(m.groups()) for m in re.finditer(r"^(\S+) v(\S+)", tree, re.M)}
    out = []
    for p in sorted(packages.values(), key=lambda p: (p["name"], p["version"])):
        if (p["name"], p["version"]) not in linked or p["source"] is None:
            continue
        folder = pathlib.Path(p["manifest_path"]).parent
        texts = sorted(f for f in folder.iterdir() if f.is_file() and
                       re.match(r"(?i)(licen[cs]e|copying|copyright|notice|unlicense)", f.name))
        if not texts:
            sys.exit(f"third-party: {p['name']} {p['version']} has no licence file")
        out.append(f"{'=' * 80}\n{p['name']} {p['version']} ({p['license']})\n{p['repository'] or ''}\n")
        out += [f"--- {f.name}\n{f.read_text(errors='replace').strip()}\n" for f in texts]
    if not out:
        sys.exit(f"third-party: {crate} has no dependencies?")
    print(f"{crate} is built with the Rust standard library (MIT OR Apache-2.0,\n"
          "https://github.com/rust-lang/rust) and these crates.\n\n" + "\n".join(out))


if __name__ == "__main__":
    main()
