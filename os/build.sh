#!/bin/sh
# Build the DTT OS Phase 1 userland image in Docker (os/README.md).
#
#   os/build.sh                 # cargo-build our binaries, then Buildroot
#   DTT_SKIP_CARGO=1 os/build.sh
#   DTT_DEBUG_SDLOG=1 os/build.sh   # debug image: boot log on the SD card (README)
#
# Output: os/out/ (images, sizes.txt, licence manifest). Buildroot's own output
# and download cache live in the Docker volume dtt-os-br (case-sensitive, fast).
set -eu
cd "$(dirname "$0")"
OS_DIR=$(pwd)
REPO=$(cd .. && pwd)

BR_VERSION=2026.11
# From buildroot-2026.11.tar.xz.sign (signed by the Buildroot release key), checked 18 Dec 2026.
BR_SHA256=55ca95e9c864403ebd87e346110a68d8c079644e9922cd886872674e4797d616
TARGET=armv7-unknown-linux-musleabihf
IMAGE=dtt-os-buildroot:${BR_VERSION}
VOLUME=dtt-os-br

BINS="$OS_DIR/out/bins"
mkdir -p "$BINS" "$OS_DIR/out"
if [ "${DTT_SKIP_CARGO:-0}" != 1 ]; then
	# Static musl binaries linked with rust-lld: no cross C toolchain needed.
	(cd "$REPO" && CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
		cargo build --release --locked --target "$TARGET" \
		-p dtt-supervisor -p dtt-updater -p camweb -p netd)
	# The DTT OS shell, with stockbridge (Phase 1 feeds) and powerd (heat power-off, IP6303
	# watchdog) as subcommands of the same binary: one std and serde_json instead of three
	# keeps the slot under the stock bootcmd read (shell/README.md, powerd/README.md).
	(cd "$REPO" && CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
		cargo build --release --locked --target "$TARGET" -p shell --bin shell \
		--no-default-features --features stockbridge,powerd)
	for b in dtt-supervisor cardv-wrapper dtt-updater camweb netd shell; do
		f="${CARGO_TARGET_DIR:-$REPO/target}/$TARGET/release/$b"
		[ -f "$f" ] && cp "$f" "$BINS/$b"
	done
fi

# Lab access (debug images only, README "Debug image: lab access"): the lab
# access point (wifi.conf: LAB_SSID, LAB_PSK) and the SSH public key, from a
# directory off the repo.
rm -rf "$BINS/debug-lab"
DTT_DEBUG_LAB=0
if [ -n "${DTT_DEBUG_LAB_DIR:-}" ]; then
	[ "${DTT_DEBUG_SDLOG:-0}" = 1 ] || { echo "DTT_DEBUG_LAB_DIR needs DTT_DEBUG_SDLOG=1" >&2; exit 2; }
	mkdir -p "$BINS/debug-lab"
	cp "$DTT_DEBUG_LAB_DIR/wifi.conf" "$BINS/debug-lab/wifi.conf"
	cat "$DTT_DEBUG_LAB_DIR"/*.pub > "$BINS/debug-lab/authorized_keys"
	DTT_DEBUG_LAB=1
fi
# The GPS mux in cardv's exec (lab images only, os/README.md "Debug image: lab access").
DTT_LAB_GPS_MUX=${DTT_LAB_GPS_MUX:-0}
if [ "$DTT_LAB_GPS_MUX" = 1 ] && [ "$DTT_DEBUG_LAB" != 1 ]; then
	echo "DTT_LAB_GPS_MUX needs DTT_DEBUG_LAB_DIR" >&2
	exit 2
fi
# recorderd records in place of cardv (lab images only, os/README.md "Debug image: lab access").
DTT_LAB_RECORDER=${DTT_LAB_RECORDER:-0}
if [ "$DTT_LAB_RECORDER" = 1 ] && [ "$DTT_DEBUG_LAB" != 1 ]; then
	echo "DTT_LAB_RECORDER needs DTT_DEBUG_LAB_DIR" >&2
	exit 2
fi
if [ "$DTT_LAB_RECORDER" = 1 ] && [ "$DTT_LAB_GPS_MUX" = 1 ]; then
	echo "DTT_LAB_RECORDER and DTT_LAB_GPS_MUX exclude each other (no cardv to give the mux to)" >&2
	exit 2
fi
# cardv starts with the MI call tracer preloaded (lab images only, os/README.md).
DTT_LAB_MI_TRACE=${DTT_LAB_MI_TRACE:-0}
if [ "$DTT_LAB_MI_TRACE" = 1 ] && [ "$DTT_DEBUG_LAB" != 1 ]; then
	echo "DTT_LAB_MI_TRACE needs DTT_DEBUG_LAB_DIR" >&2
	exit 2
fi
if [ "$DTT_LAB_MI_TRACE" = 1 ] && [ "$DTT_LAB_RECORDER" = 1 ]; then
	echo "DTT_LAB_MI_TRACE traces cardv; DTT_LAB_RECORDER has none (trace recorderd by hand)" >&2
	exit 2
fi

docker build -q -t "$IMAGE" docker >/dev/null
docker volume create "$VOLUME" >/dev/null
# The volume is created root-owned; hand it to the build user once.
docker run --rm -u 0 -v "$VOLUME:/build" "$IMAGE" chown 1000:1000 /build

docker run --rm \
	-v "$VOLUME:/build" \
	-v "$OS_DIR:/os:ro" \
	-v "$BINS:/bins:ro" \
	-v "$OS_DIR/out:/out" \
	-e BR_VERSION="$BR_VERSION" -e BR_SHA256="$BR_SHA256" \
	-e DTT_PREBUILT_DIR=/bins \
	-e DTT_RELEASE_VERSION="${DTT_RELEASE_VERSION:-0.0.0-dev}" \
	-e DTT_RELEASE_COUNTER="${DTT_RELEASE_COUNTER:-0}" \
	-e DTT_REQUIRE_ALL="${DTT_REQUIRE_ALL:-y}" \
	-e DTT_DEBUG_SDLOG="${DTT_DEBUG_SDLOG:-0}" \
	-e DTT_DEBUG_LAB="$DTT_DEBUG_LAB" \
	-e DTT_LAB_GPS_MUX="$DTT_LAB_GPS_MUX" \
	-e DTT_LAB_RECORDER="$DTT_LAB_RECORDER" \
	-e DTT_LAB_MI_TRACE="$DTT_LAB_MI_TRACE" \
	"$IMAGE" sh /os/docker/inside.sh
