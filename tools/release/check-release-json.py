#!/usr/bin/env python3
"""Checks release.json against the format the app reads (RELEASING.md "release.json").

    tools/release/check-release-json.py release.json ASSET_DIR

Exact keys in the documented order, types, 64-hex digests, and that each named asset is in
ASSET_DIR with that size and SHA-256. The release workflow runs it before publishing; it is
independent of dtt-release, which writes the file. Standard library only.
"""
import hashlib
import json
import os
import re
import sys

TOP = ["format", "tag", "version", "published_at", "app", "camera", "addons"]
APP = ["flavor", "package", "version_code", "version_name", "asset", "sha256", "size", "cert_sha256"]
CAMERA = ["version", "counter", "min_counter", "asset", "sha256", "size", "release_key_id", "scope"]
ADDON = ["name", "version", "counter", "asset", "sha256", "size", "release_key_id"]
ADDONS = ["navd"]
FLAVORS = [("full", "dtt.a800s"), ("live", "dtt.a800s.live")]
HEX64 = re.compile(r"[0-9a-f]{64}")


def fail(msg):
    sys.exit(f"check-release-json: {msg}")


def keys(obj, want, where):
    if not isinstance(obj, dict) or list(obj) != want:
        fail(f"{where}: keys {list(obj) if isinstance(obj, dict) else type(obj).__name__}, expected {want}")


def is_int(v):
    return isinstance(v, int) and not isinstance(v, bool) and v >= 0


def asset(d, entry, where):
    path = os.path.join(d, entry["asset"])
    if os.path.basename(entry["asset"]) != entry["asset"] or not os.path.isfile(path):
        fail(f"{where}: asset {entry['asset']!r} not in {d}")
    data = open(path, "rb").read()
    if len(data) != entry["size"] or hashlib.sha256(data).hexdigest() != entry["sha256"]:
        fail(f"{where}: size or sha256 does not match {entry['asset']}")


def main():
    if len(sys.argv) != 3:
        fail("usage: check-release-json.py release.json ASSET_DIR")
    text = open(sys.argv[1], encoding="utf-8").read()
    if not text.endswith("\n") or text.count("\n") != 1:
        fail("not one line with a newline at the end")
    j = json.loads(text)
    keys(j, TOP, "top level")
    if j["format"] != 1:
        fail("format is not 1")
    m = re.fullmatch(r"v((?:0|[1-9]\d?)\.(?:0|[1-9]\d?)\.(?:0|[1-9]\d?))", j["tag"])
    if not m or j["version"] != m.group(1):
        fail(f"tag {j['tag']!r} / version {j['version']!r}")
    x, y, z = (int(p) for p in j["version"].split("."))
    code = x * 10000 + y * 100 + z
    if not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", j["published_at"]):
        fail("published_at is not YYYY-MM-DDTHH:MM:SSZ")
    if not isinstance(j["app"], list) or len(j["app"]) != len(FLAVORS):
        fail("app must list the full and live APKs")
    for a, (flavor, package) in zip(j["app"], FLAVORS):
        keys(a, APP, f"app {flavor}")
        if a["flavor"] != flavor or a["package"] != package:
            fail(f"app: {a['flavor']}/{a['package']}, expected {flavor}/{package}")
        if a["version_code"] != code or a["version_name"] != j["version"]:
            fail(f"app {flavor}: version {a['version_code']} {a['version_name']}")
        if not (HEX64.fullmatch(a["sha256"]) and HEX64.fullmatch(a["cert_sha256"]) and is_int(a["size"])):
            fail(f"app {flavor}: sha256, cert_sha256 or size")
        asset(sys.argv[2], a, f"app {flavor}")
    if j["app"][0]["cert_sha256"] != j["app"][1]["cert_sha256"]:
        fail("full and live are signed by different certificates")
    c = j["camera"]
    keys(c, CAMERA, "camera")
    if c["version"] != j["version"] or c["counter"] != code:
        fail(f"camera: version {c['version']} counter {c['counter']}, expected {j['version']} {code}")
    if not (is_int(c["min_counter"]) and 1 <= c["min_counter"] <= c["counter"]):
        fail("camera: min_counter")
    if not (HEX64.fullmatch(c["sha256"]) and is_int(c["size"]) and re.fullmatch(r"[0-9a-f]{16}", c["release_key_id"])):
        fail("camera: sha256, size or release_key_id")
    if c["scope"] not in ("reboot", "service"):
        fail("camera: scope")
    asset(sys.argv[2], c, "camera")
    if not isinstance(j["addons"], list) or len(j["addons"]) != len(ADDONS):
        fail(f"addons must list {ADDONS}")
    for a, name in zip(j["addons"], ADDONS):
        keys(a, ADDON, f"add-on {name}")
        if a["name"] != name or a["version"] != c["version"] or a["counter"] != c["counter"]:
            fail(f"add-on {name}: {a['name']} {a['version']} {a['counter']}, not the camera's release")
        if not (HEX64.fullmatch(a["sha256"]) and is_int(a["size"]) and a["release_key_id"] == c["release_key_id"]):
            fail(f"add-on {name}: sha256, size or release_key_id")
        asset(sys.argv[2], a, f"add-on {name}")
    print(f"release.json OK: {j['tag']}, counter {c['counter']}, key {c['release_key_id']}")


if __name__ == "__main__":
    main()
