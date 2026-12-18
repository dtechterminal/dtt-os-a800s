#!/bin/sh
# Builds the camera test kit into out/camera-test-kit/ (tools/testkit/README.md):
#
#   sd-card/                               copy its contents to the SD card root
#   phase1-slot-image-NOT-FOR-FLASHING/    os/build.sh output, for size and review only
#   README.md                              the owner's guide (also on the card)
#   MANIFEST.txt, SHA256SUMS               every file with size and sha256
#
#   tools/testkit/build.sh             SD-card kit and the slot image (needs Docker)
#   tools/testkit/build.sh --no-slot   SD-card kit only
#
# Nothing here writes to an SD card, a camera or any flash. Nothing it produces writes flash:
# the checks at the end refuse a kit that contains a flash-writing command, a firmware
# update file, or an `exit` in an autorun script.
set -eu
cd "$(dirname "$0")/../.."
REPO=$(pwd)
TARGET=armv7-unknown-linux-musleabihf
KIT=$REPO/out/camera-test-kit
CARD=$KIT/sd-card
SLOTDIR=$KIT/phase1-slot-image-NOT-FOR-FLASHING
WITH_SLOT=1
for a in "$@"; do
	case $a in
	--no-slot) WITH_SLOT=0 ;;
	*)
		echo "usage: tools/testkit/build.sh [--no-slot]" >&2
		exit 2
		;;
	esac
done

say() { printf '%s\n' "testkit: $*"; }
die() {
	printf '%s\n' "testkit: FAIL: $*" >&2
	exit 1
}

if [ "$WITH_SLOT" = 1 ]; then
	docker info >/dev/null 2>&1 || die "Docker is not running (needed for the slot image; use --no-slot to skip it)"
fi

# 1. ARMv7 binaries: static musl, linked with the rust-lld that ships with the toolchain
#    (camweb/build.sh, netd/build.sh).
say "building camweb and netd for $TARGET"
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo build --release --locked --target "$TARGET" -p camweb -p netd
REL="${CARGO_TARGET_DIR:-$REPO/target}/$TARGET/release"
for b in camweb netd; do
	desc=$(file -b "$REL/$b")
	case $desc in
	*"ELF 32-bit LSB"*ARM*"statically linked"*) ;;
	*) die "$b is not a static 32-bit ARM ELF: $desc" ;;
	esac
done

# 2. Card layout. Start from an empty folder so nothing stale is left in the kit.
rm -rf "$KIT"
mkdir -p "$CARD/dtt-kit" "$CARD/dtt-net"
cp tools/testkit/autorun_dtt_camweb.sh "$CARD/"
cp netd/stopgap/autorun_dtt_net.sh "$CARD/"
cp "$REL/camweb" "$CARD/dtt-kit/camweb"
cp "$REL/netd" "$CARD/dtt-net/netd"
cp tools/testkit/OWNER-README.md "$CARD/README-DTT-TEST-KIT.md"
cp tools/testkit/OWNER-README.md "$KIT/README.md"
VOICE=voice/packs/en.dttvoice
if [ -f "$VOICE" ]; then
	cp "$VOICE" "$CARD/dtt-kit/en.dttvoice"
	voice_note="dtt-kit/en.dttvoice from $VOICE"
else
	voice_note="no built-in voice pack: $VOICE has not been made yet (voice/README.md); GET /api/v1/voice reports English with id null"
fi
commit=$(git rev-parse --short=12 HEAD)
dirty=$(git status --porcelain | head -n 1)
{
	echo "DTT OS camera test kit"
	echo "built      $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
	echo "commit     $commit${dirty:+ (with uncommitted changes)}"
	echo "rustc      $(rustc --version)"
	echo "target     $TARGET (static musl, rust-lld)"
	echo "camweb     $(wc -c <"$CARD/dtt-kit/camweb" | tr -d ' ') bytes  sha256 $(shasum -a 256 "$CARD/dtt-kit/camweb" | cut -d' ' -f1)"
	echo "netd       $(wc -c <"$CARD/dtt-net/netd" | tr -d ' ') bytes  sha256 $(shasum -a 256 "$CARD/dtt-net/netd" | cut -d' ' -f1)"
	echo "voice      $voice_note"
	echo "features   events,live,files,gps,time,clients,voice (no settings, no actions)"
} >"$CARD/dtt-kit/BUILD.txt"

# 3. Checks on the card tree.
say "checking the card layout"
# No firmware update or vendor trigger files, and the stopgap stays off.
bad=$(cd "$CARD" && find . -type f \( -iname 'FW_*' -o -iname '*.bin' -o -iname 'FORCEUPD*' \
	-o -iname 'SKIPMD5*' -o -iname 'UPD*' -o -iname 'Apk_*' -o -iname 'EUIAUTH*' -o -iname 'config.txt' \
	-o -name ENABLE \) -print)
[ -z "$bad" ] || die "files that must not be on the kit card: $bad"
for f in "$CARD"/autorun_*.sh; do
	# Sourced by the 350d boot script: an exit or a shell option would stop or change every
	# later autorun file (`set --` inside a subshell only sets its arguments and is allowed). Flash, env, UBI, settings-store and recorder commands are refused.
	code=$(sed 's/#.*//' "$f")
	if printf '%s\n' "$code" | grep -nE '(^|[;&|[:space:]])(exit|set[[:space:]]+[-+][[:alpha:]]+|reboot|poweroff|halt)([[:space:]]|;|$)' >&2; then
		die "$(basename "$f"): exit, set or reboot"
	fi
	if printf '%s\n' "$code" | grep -nE 'flash_erase|flashcp|nandwrite|nanddump|mtd_debug|ubiformat|ubiupdatevol|ubimkvol|ubirmvol|fw_setenv|fw_printenv|nvconf|/dev/mtd|/dev/ubi|/dev/mmcblk|of=/dev|(^|[^[:alnum:]_])dd[[:space:]]|cardv_fifo|/config|/misc|/edog|/customer|FW_DR2800|FORCEUPD|insmod|rmmod|modprobe' >&2; then
		die "$(basename "$f"): a flash, settings-store or recorder command"
	fi
done
# Both autorun files, sourced one after the other in one shell as check_for_mmc.sh does, must
# return to it, with nothing to start (an empty card).
empty=$(mktemp -d "${TMPDIR:-/tmp}/dtt-testkit.XXXXXX")
trap 'rm -rf "$empty"' EXIT
for shell in sh dash; do
	command -v "$shell" >/dev/null 2>&1 || continue
	# shellcheck disable=SC2016 # the script text is for the inner shell
	out=$(DTTKIT_SD=$empty DTTNET_SD=$empty "$shell" -c \
		'for f in "$1"/autorun_*.sh; do . "$f"; done; echo returned' sh "$CARD")
	[ "$out" = returned ] || die "autorun files did not return under $shell: $out"
done
[ -z "$(ls -A "$empty")" ] || die "autorun files wrote to a card without the kit: $(ls -A "$empty")"

# 4. Phase 1 slot image (os/README.md), for size and review only.
if [ "$WITH_SLOT" = 1 ]; then
	say "building the Phase 1 slot image with os/build.sh (Docker)"
	sh os/build.sh
	mkdir -p "$SLOTDIR"
	cp os/out/slot.img os/out/sizes.txt "$SLOTDIR/"
	for f in legal-manifest.csv legal-host-manifest.csv; do
		[ -f "os/out/$f" ] && cp "os/out/$f" "$SLOTDIR/"
	done
	cp tools/testkit/NOT-FOR-FLASHING.md "$SLOTDIR/"
	size=$(wc -c <"$SLOTDIR/slot.img" | tr -d ' ')
	stock_read=$((0x780000))
	slot_max=$((0x900000 - 2 * 0x20000))
	[ "$size" -le "$slot_max" ] || die "slot.img is $size bytes, over the slot maximum $slot_max"
	if [ "$size" -gt "$stock_read" ]; then
		say "WARNING: slot.img ($size bytes) is over the stock bootcmd read length ($stock_read)"
	fi
	{
		echo "slot.img $size bytes, sha256 $(shasum -a 256 "$SLOTDIR/slot.img" | cut -d' ' -f1)"
		echo "commit $commit${dirty:+ (with uncommitted changes)}"
		echo "binaries in the image: $(find os/out/bins -type f | sed 's|.*/||' | LC_ALL=C sort | tr '\n' ' ')"
	} >"$SLOTDIR/BUILD.txt"
fi

# 5. Manifest and sums.
(
	cd "$KIT"
	find . -type f ! -name SHA256SUMS ! -name MANIFEST.txt | sed 's|^\./||' | LC_ALL=C sort >"$empty/files"
	: >SHA256SUMS
	: >MANIFEST.txt
	while IFS= read -r f; do
		sum=$(shasum -a 256 "$f" | cut -d' ' -f1)
		printf '%s  %s\n' "$sum" "$f" >>SHA256SUMS
		printf '%10s  %s  %s\n' "$(wc -c <"$f" | tr -d ' ')" "$sum" "$f" >>MANIFEST.txt
	done <"$empty/files"
)
say "done: $KIT"
cat "$KIT/MANIFEST.txt"
