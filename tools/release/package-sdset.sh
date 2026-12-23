#!/bin/sh
# The signed SD set of a release (`dtt-sdcard-set-v1`, updater/README.md "Dash-cam SD sets"): our
# slot image and MISC pictures, for the dtt-install program and the web installer. No 70mai file (D9).
#
#   DTT_RELEASE_KEY=<seed> tools/release/package-sdset.sh --slot os/out/slot.img \
#       --version 1.2.0 --counter 10200 --out DIR
#
# Writes the folder OUT/a800s-VERSION (exactly the objects of R2 `dashcam/a800s-VERSION/`) and
# prints `set=` and `dir=`. The key, the committed key list (DTT_KEYS_FILE for tests) and
# SOURCE_DATE_EPOCH as in package-camera.sh: the key only ever goes to dtt-release on stdin.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
DTT_RELEASE=${DTT_RELEASE:-$ROOT/target/release/dtt-release}
KEYS=${DTT_KEYS_FILE:-$ROOT/updater/keys/release-pubkeys.txt}
PICTURES=$ROOT/os/board/a800s/misc
SLOT= VERSION= COUNTER= OUT=
while [ $# -gt 0 ]; do
	case $1 in
		--slot) SLOT=$2; shift 2 ;;
		--version) VERSION=$2; shift 2 ;;
		--counter) COUNTER=$2; shift 2 ;;
		--out) OUT=$2; shift 2 ;;
		*) echo "package-sdset: unknown argument $1" >&2; exit 2 ;;
	esac
done
[ -n "$SLOT" ] && [ -n "$VERSION" ] && [ -n "$COUNTER" ] && [ -n "$OUT" ] ||
	{ echo "usage: package-sdset.sh --slot IMG --version V --counter N --out DIR" >&2; exit 2; }
[ -n "${DTT_RELEASE_KEY:-}" ] || { echo "package-sdset: DTT_RELEASE_KEY is not set" >&2; exit 2; }
[ -x "$DTT_RELEASE" ] || { echo "package-sdset: no $DTT_RELEASE (cargo build --release -p dtt-release)" >&2; exit 2; }
SET=a800s-$VERSION
DIR=$OUT/$SET
[ ! -e "$DIR" ] || { echo "package-sdset: $DIR exists" >&2; exit 1; }

python3 -I "$HERE/check-slot.py" "$SLOT" "$VERSION" "$COUNTER" >&2

PK=$(printf '%s\n' "$DTT_RELEASE_KEY" | "$DTT_RELEASE" pubkey --key-file - | sed -n 's/^public_key *//p')
[ ${#PK} = 64 ] || { echo "package-sdset: DTT_RELEASE_KEY is not a release key seed" >&2; exit 1; }
if ! sed 's/#.*//' "$KEYS" | tr ', ' '\n\n' | grep -qix "$PK"; then
	echo "package-sdset: the signing key is not in $KEYS: the installers would refuse the set" >&2
	exit 1
fi

set --
for f in boot0_480x854 updating update_ok update_fail update_comf update_in_dc boot_in_dc; do
	set -- "$@" --misc "$f.jpg=$PICTURES/$f.jpg"
done
"$DTT_RELEASE" sdset-prepare --out "$DIR" --set "$SET" --version "$VERSION" --counter "$COUNTER" \
	--public-key "$PK" --slot "$SLOT" "$@" >&2
printf '%s\n' "$DTT_RELEASE_KEY" | "$DTT_RELEASE" sdset-sign --dir "$DIR" --public-key "$PK" --key-file - >&2
"$DTT_RELEASE" sdset-verify --dir "$DIR" --public-key "$PK" >&2
echo "set=$SET"
echo "dir=$DIR"
