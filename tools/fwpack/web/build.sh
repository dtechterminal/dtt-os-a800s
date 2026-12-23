#!/bin/sh
# The dash-cam bundle for the owner site (webflash/tools/build-site.sh --dashcam DIR):
#
#   tools/fwpack/web/build.sh OUT [--fixture]
#
# OUT gets:
#   fwpack.wasm         the packer, release build (wasm32-unknown-unknown, no test-stock)
#   fwpack.json         {"sha256", "bytes", "commit", "build": "release", "release_key_ids"}
#   release-keys.json   the release public keys the site pins: DTT_RELEASE_PUBKEYS
#                       (comma/space-separated hex, the same variable the updater is
#                       built with). Unset: [] and the site says "Not available yet".
# --fixture adds OUT/test/ for the site's page tests (never deployed: build-site.sh
# takes only the three files above):
#   fwpack-test.wasm    built with test-stock: takes the synthetic stock image
#   stock.bin, unknown-stock.bin, slot.img, misc/   synthetic, no vendor bytes (D9)
#   set/                a set signed by dtt-release with a throwaway test key
#   set-app/            the same with an app file
#   test-keys.json      that test key
#   expected.json       PackTime and the sha256 of FW_DR2800.bin as the dtt-fwpack
#                       command line builds it: the page must build the same bytes
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
OUT=
FIXTURE=
while [ $# -gt 0 ]; do
  case $1 in
    --fixture) FIXTURE=1; shift ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *) OUT=$1; shift ;;
  esac
done
[ -n "$OUT" ] || { echo "usage: $0 OUT [--fixture]" >&2; exit 2; }
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
TARGET=$(cd "$ROOT" && cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
WASM=$TARGET/wasm32-unknown-unknown/release/fwpack_web.wasm
MARK=DTT-FWPACK-TEST-BUILD-NOT-FOR-RELEASE
sha() { shasum -a 256 "$1" | cut -d' ' -f1; }

cd "$ROOT"
cargo build -q -p dtt-fwpack-web --release --target wasm32-unknown-unknown
if grep -q "$MARK" "$WASM"; then echo "build: the release wasm carries the test mark" >&2; exit 1; fi
cp "$WASM" "$OUT/fwpack.wasm"

python3 - "$OUT" "${DTT_RELEASE_PUBKEYS:-}" <<'PY'
import hashlib, json, re, sys
out, keys = sys.argv[1], [k for k in re.split(r"[,\s]+", sys.argv[2]) if k]
for k in keys:
    if not re.fullmatch(r"[0-9a-fA-F]{64}", k):
        sys.exit(f"build: DTT_RELEASE_PUBKEYS entry is not 64 hex: {k}")
keys = [k.lower() for k in keys]
json.dump(keys, open(f"{out}/release-keys.json", "w"))
open(f"{out}/release-keys.json", "a").write("\n")
print("release keys:", ", ".join(hashlib.sha256(bytes.fromhex(k)).hexdigest()[:16] for k in keys) or "none (the site says Not available yet)")
PY
commit=$(git -C "$ROOT" rev-parse --short=12 HEAD)
dirty=$(git -C "$ROOT" status --porcelain -- tools/fwpack | head -c1)
python3 - "$OUT" "$commit${dirty:+-dirty}" <<'PY'
import hashlib, json, sys
out, commit = sys.argv[1:]
w = open(f"{out}/fwpack.wasm", "rb").read()
keys = json.load(open(f"{out}/release-keys.json"))
json.dump({"sha256": hashlib.sha256(w).hexdigest(), "bytes": len(w), "commit": commit, "build": "release",
           "release_key_ids": [hashlib.sha256(bytes.fromhex(k)).hexdigest()[:16] for k in keys]},
          open(f"{out}/fwpack.json", "w"), indent=1)
PY
echo "fwpack.wasm: $(wc -c < "$OUT/fwpack.wasm") bytes, sha256 $(sha "$OUT/fwpack.wasm")"

[ -n "$FIXTURE" ] || exit 0

T=$OUT/test
rm -rf "$T"; mkdir -p "$T"
cargo build -q -p dtt-fwpack-web --release --target wasm32-unknown-unknown --features test-stock
grep -q "$MARK" "$WASM" || { echo "build: the test wasm lacks its mark" >&2; exit 1; }
cp "$WASM" "$T/fwpack-test.wasm"
# Leave the release build as the last one in target/ again.
cargo build -q -p dtt-fwpack-web --release --target wasm32-unknown-unknown

cargo run -q -p dtt-fwpack --example synth_fixture -- "$T"
cargo build -q -p dtt-fwpack -p dtt-release --release
BIN=$TARGET/release
# A throwaway key, only for the page tests: a fixed seed so the fixture is stable.
KEY=$T/test-key.hex
printf '%s\n' "7465737420646173682d63616d206b6579206f6e6c79206e6f742072656c6561" > "$KEY"
PK=$("$BIN/dtt-release" pubkey --key-file "$KEY" | awk '/^public_key/ {print $2}')
printf '["%s"]\n' "$PK" > "$T/test-keys.json"
export SOURCE_DATE_EPOCH=1797681600
misc=
for f in "$T"/misc/*; do misc="$misc --misc $(basename "$f")=$f"; done
# shellcheck disable=SC2086
"$BIN/dtt-release" sdset-prepare --out "$T/set" --set a800s-test-1 --version 0.0.1 --counter 1 \
  --public-key "$PK" --slot "$T/slot.img" $misc > /dev/null
"$BIN/dtt-release" sdset-sign --dir "$T/set" --public-key "$PK" --key-file "$KEY" > /dev/null
"$BIN/dtt-release" sdset-verify --dir "$T/set" --public-key "$PK"
printf 'not a real app\n' > "$T/dtt-dashcam-test.apk"
# shellcheck disable=SC2086
"$BIN/dtt-release" sdset-prepare --out "$T/set-app" --set a800s-test-2 --version 0.0.2 --counter 2 \
  --public-key "$PK" --slot "$T/slot.img" $misc --app "DTT for Android=$T/dtt-dashcam-test.apk" > /dev/null
"$BIN/dtt-release" sdset-sign --dir "$T/set-app" --public-key "$PK" --key-file "$KEY" > /dev/null
"$BIN/dtt-release" sdset-verify --dir "$T/set-app" --public-key "$PK"
rm "$T/dtt-dashcam-test.apk"

# What the command line builds from the same inputs.
PT=20261219120000
W=$T/cli; mkdir -p "$W"
"$BIN/dtt-fwpack" vendor "$T/stock.bin" "$W/vendor" > /dev/null 2>&1
files=
for f in "$T"/misc/*; do files="$files --file $(basename "$f")=$f"; done
# shellcheck disable=SC2086
"$BIN/dtt-fwpack" misc --stock "$T/stock.bin" $files -o "$W/misc.img" > /dev/null 2>&1
"$BIN/dtt-fwpack" pack --stock "$T/stock.bin" --slot "$T/slot.img" --vendor "$W/vendor/vendor.sqfs" \
  --misc "$W/misc.img" --packtime "$PT" --boot-env stock --mma-heap 0x10000000 -o "$W/FW_DR2800.bin" > /dev/null 2>&1
"$BIN/dtt-fwpack" check "$W/FW_DR2800.bin" > /dev/null
printf '{"packtime": "%s", "sha256": "%s", "bytes": %s}\n' "$PT" "$(sha "$W/FW_DR2800.bin")" "$(wc -c < "$W/FW_DR2800.bin" | tr -d ' ')" > "$T/expected.json"
rm -rf "$W"
echo "fixture: $T (expected $(cat "$T/expected.json"))"
