#!/bin/sh
# Camera package of a release (RELEASING.md; the release workflow's camera job).
#
#   DTT_RELEASE_KEY=<seed> tools/release/package-camera.sh --slot os/out/slot.img \
#       --version 1.2.0 --counter 10200 [--min-counter N] \
#       [--navd os/out/navd] --out dist/
#
# --navd: also the navigation add-on (navd/README.md), OUT/dtt-navigation-VERSION.dttpkg, signed
# with the same key and only for a camera that runs exactly this release.
#
# DTT_RELEASE_KEY: the release key seed exactly as `dtt-release keygen` wrote it (the GitHub
# secret of the same name). It only ever goes to dtt-release on stdin; never on a command line,
# in a file or in the log. Its public half must be listed in updater/keys/release-pubkeys.txt
# (DTT_KEYS_FILE overrides that, for tests with a throwaway key).
#
# Steps: check-slot.py (release image, identity) → prepare (full zstd slot payload, no delta:
# it installs on any camera) → sign → pack → verify against the public key. Writes
# OUT/dtt-dashcam-VERSION.dttpkg and prints `package=`, `sha256=`, `public_key=`, `key_id=` lines.
# SOURCE_DATE_EPOCH (the workflow: the commit time) makes the manifest reproducible.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
DTT_RELEASE=${DTT_RELEASE:-$ROOT/target/release/dtt-release}
KEYS=${DTT_KEYS_FILE:-$ROOT/updater/keys/release-pubkeys.txt}
SLOT= VERSION= COUNTER= MIN= OUT= NAVD=
while [ $# -gt 0 ]; do
	case $1 in
		--slot) SLOT=$2; shift 2 ;;
		--version) VERSION=$2; shift 2 ;;
		--counter) COUNTER=$2; shift 2 ;;
		--min-counter) MIN=$2; shift 2 ;;
		--out) OUT=$2; shift 2 ;;
		--navd) NAVD=$2; shift 2 ;;
		*) echo "package-camera: unknown argument $1" >&2; exit 2 ;;
	esac
done
[ -n "$SLOT" ] && [ -n "$VERSION" ] && [ -n "$COUNTER" ] && [ -n "$OUT" ] ||
	{ echo "usage: package-camera.sh --slot IMG --version V --counter N [--min-counter M] [--navd FILE] --out DIR" >&2; exit 2; }
MIN=${MIN:-$COUNTER}
case "$MIN" in '' | *[!0-9]*) echo "package-camera: --min-counter must be a number" >&2; exit 2 ;; esac
[ "$MIN" -ge 1 ] && [ "$MIN" -le "$COUNTER" ] || { echo "package-camera: need 1 <= min-counter <= counter" >&2; exit 2; }
[ -n "${DTT_RELEASE_KEY:-}" ] || { echo "package-camera: DTT_RELEASE_KEY is not set" >&2; exit 2; }
[ -x "$DTT_RELEASE" ] || { echo "package-camera: no $DTT_RELEASE (cargo build --release -p dtt-release)" >&2; exit 2; }

python3 -I "$HERE/check-slot.py" "$SLOT" "$VERSION" "$COUNTER"

# The signing key's public half, and that it is one the cameras trust.
PK=$(printf '%s\n' "$DTT_RELEASE_KEY" | "$DTT_RELEASE" pubkey --key-file - | sed -n 's/^public_key *//p')
KEY_ID=$(printf '%s\n' "$DTT_RELEASE_KEY" | "$DTT_RELEASE" pubkey --key-file - | sed -n 's/^key_id *//p')
[ ${#PK} = 64 ] || { echo "package-camera: DTT_RELEASE_KEY is not a release key seed" >&2; exit 1; }
if ! sed 's/#.*//' "$KEYS" | tr ', ' '\n\n' | grep -qix "$PK"; then
	echo "package-camera: the signing key $KEY_ID is not in $KEYS: cameras would refuse the package" >&2
	exit 1
fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"
sum() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }
package() { # DIR PKG COMPONENT...
	dir=$1 pkg=$2
	shift 2
	"$DTT_RELEASE" prepare --out "$dir" --version "$VERSION" --counter "$COUNTER" --min-counter "$MIN" \
		--public-key "$PK" "$@" >/dev/null
	printf '%s\n' "$DTT_RELEASE_KEY" | "$DTT_RELEASE" sign --dir "$dir" --public-key "$PK" --key-file - >/dev/null
	"$DTT_RELEASE" pack --dir "$dir" --out "$pkg" >/dev/null
	"$DTT_RELEASE" verify --package "$pkg" --public-key "$PK" >&2
}
PKG="$OUT/dtt-dashcam-$VERSION.dttpkg"
package "$WORK/rel" "$PKG" --slot "$SLOT"
echo "package=$PKG"
echo "sha256=$(sum "$PKG")"
if [ -n "$NAVD" ]; then
	# A static program for the camera: nothing else can run there.
	[ "$(head -c 20 "$NAVD" | od -An -tx1 | tr -d ' \n')" = 7f454c4601010100000000000000000002002800 ] ||
		{ echo "package-camera: $NAVD is not a static 32-bit ARM program" >&2; exit 1; }
	NAV="$OUT/dtt-navigation-$VERSION.dttpkg"
	package "$WORK/nav" "$NAV" --service "navd=$NAVD"
	echo "navigation=$NAV"
	echo "navigation_sha256=$(sum "$NAV")"
fi
echo "public_key=$PK"
echo "key_id=$KEY_ID"
