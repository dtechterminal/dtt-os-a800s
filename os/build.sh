#!/bin/sh
# Build the DTT OS Phase 1 userland image in Docker (os/README.md).
#
#   os/build.sh                 # cargo-build our binaries, then Buildroot
#   DTT_SKIP_CARGO=1 os/build.sh
#   DTT_DEBUG_SDLOG=1 os/build.sh   # debug image: boot log on the SD card (README)
#   DTT_RELEASE_BUILD=1 DTT_RELEASE_VERSION=1.2.0 DTT_RELEASE_COUNTER=10200 os/build.sh
#                                   # release image: refuses every lab/debug switch (README),
#                                   # writes os/out/sources.tar (DTT_LEGAL_SOURCES=1 elsewhere)
#
# Output: os/out/ (images, sizes.txt, licence manifest). Buildroot's own output
# and download cache live in the Docker volume dtt-os-br (case-sensitive, fast;
# DTT_BR_VOLUME names another; DTT_BR_DIR=/abs/dir uses a host directory instead,
# Linux hosts only, so CI can cache its dl/).
set -eu
cd "$(dirname "$0")"
OS_DIR=$(pwd)
REPO=$(cd .. && pwd)

BR_VERSION=2026.11
# From buildroot-2026.11.tar.xz.sign (signed by the Buildroot release key), checked 18 Dec 2026.
BR_SHA256=55ca95e9c864403ebd87e346110a68d8c079644e9922cd886872674e4797d616
TARGET=armv7-unknown-linux-musleabihf
IMAGE=dtt-os-buildroot:${BR_VERSION}
# DTT_BR_VOLUME: another Buildroot volume, e.g. a fresh one for a lab build (a lab build in a
# volume that last built a normal image stops at "dropbear is not built").
VOLUME=${DTT_BR_VOLUME:-dtt-os-br}

# Release image (the release workflow, RELEASING.md): no lab or debug switch, every binary,
# our own cargo build, and a real release identity. post-build.sh already removes and refuses
# dropbear, SSH keys and the lab files in every non-lab build; this refuses the switches early.
if [ "${DTT_RELEASE_BUILD:-0}" = 1 ]; then
	for v in DTT_DEBUG_SDLOG DTT_DEBUG_LAB_DIR DTT_LAB_RECORDER DTT_LAB_MI_TRACE DTT_LAB_GPS_MUX DTT_SKIP_CARGO DTT_RELEASE_PUBKEYS; do
		eval "val=\${$v:-}"
		if [ -n "$val" ] && [ "$val" != 0 ]; then
			echo "DTT_RELEASE_BUILD: $v is set; a release image has no lab, debug or test switch" >&2
			exit 2
		fi
	done
	[ "${DTT_REQUIRE_ALL:-y}" = y ] || { echo "DTT_RELEASE_BUILD needs every binary (DTT_REQUIRE_ALL=y)" >&2; exit 2; }
	case "${DTT_RELEASE_VERSION:-}" in
		[0-9]*.[0-9]*.[0-9]*) ;;
		*) echo "DTT_RELEASE_BUILD needs DTT_RELEASE_VERSION=X.Y.Z" >&2; exit 2 ;;
	esac
	case "${DTT_RELEASE_COUNTER:-0}" in
		0 | *[!0-9]*) echo "DTT_RELEASE_BUILD needs DTT_RELEASE_COUNTER >= 1" >&2; exit 2 ;;
	esac
fi

# Corresponding source (os/out/sources.tar, os/README.md "Licences"): always for a release
# image, on request (DTT_LEGAL_SOURCES=1) otherwise; about 250 MB.
DTT_LEGAL_SOURCES=${DTT_LEGAL_SOURCES:-${DTT_RELEASE_BUILD:-0}}

BINS="$OS_DIR/out/bins"
mkdir -p "$BINS" "$OS_DIR/out"
# Licence texts for dtt-bins (DTT_BINS_LICENSE_FILES; Buildroot legal-info reads them here).
cp "$REPO/LICENSE-MIT" "$REPO/LICENSE-APACHE" "$BINS/"
if [ "${DTT_SKIP_CARGO:-0}" != 1 ]; then
	# One static musl binary, linked with rust-lld (no cross C toolchain needed): dtt/ holds
	# every daemon as an applet (camweb, netd, shell with powerd and stockbridge, the supervisor,
	# cardv-wrapper, the updater, perfd), so the slot carries one std and serde instead of seven
	# (dtt/README.md, sizes in os/README.md). The image links the old paths to it.
	# DTT_GIT_REV: camweb reports it in the diagnostics bundle (docs/DIAGNOSTICS.md).
	(cd "$REPO" && DTT_GIT_REV="$(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)" \
		CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
		cargo build --release --locked --target "$TARGET" -p dtt-multicall --bin dtt \
		--features camera)
	rm -f "$BINS"/dtt-supervisor "$BINS"/cardv-wrapper "$BINS"/dtt-updater "$BINS"/camweb "$BINS"/netd "$BINS"/shell
	cp "${CARGO_TARGET_DIR:-$REPO/target}/$TARGET/release/dtt" "$BINS/dtt"
	# navd, the navigation add-on (navd/README.md): os/out/navd, not in the image. The release
	# signs it as a package of its own, which the app puts on the camera on request.
	(cd "$REPO" && CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
		cargo build --release --locked --target "$TARGET" -p dtt-navd --bin navd)
	cp "${CARGO_TARGET_DIR:-$REPO/target}/$TARGET/release/navd" "$OS_DIR/out/navd"
	# recorderd for the recorder switch (os/README.md "Recorder switch"): not an applet, it is a
	# dynamic glibc 2.30 binary that dlopens the camera's SigmaStar libraries (recorderd/build.sh).
	rm -f "$BINS/recorderd"
	# Its bench subcommands (feature `lab`: sim, live-probe, hw-test, ...) only where someone can
	# log in to run them: about 104 KB compressed that no other image can use.
	RECORDERD_FEATURES=--no-default-features
	[ -n "${DTT_DEBUG_LAB_DIR:-}" ] && RECORDERD_FEATURES=
	# shellcheck disable=SC2086 # one word or none
	(cd "$REPO" && sh recorderd/build.sh $RECORDERD_FEATURES >/dev/null)
	cp "${CARGO_TARGET_DIR:-$REPO/target}/armv7-unknown-linux-gnueabihf/release/recorderd" "$BINS/recorderd"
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
# The GPS mux is in the shipping services.toml since 20 Dec 2026: the lab switch is gone.
if [ -n "${DTT_LAB_GPS_MUX:-}" ]; then
	echo "DTT_LAB_GPS_MUX is gone: every image has the GPS mux (services.toml, post-build.sh 4d)" >&2
	exit 2
fi
# recorderd records in place of cardv (lab images only, os/README.md "Debug image: lab access").
DTT_LAB_RECORDER=${DTT_LAB_RECORDER:-0}
if [ "$DTT_LAB_RECORDER" = 1 ] && [ "$DTT_DEBUG_LAB" != 1 ]; then
	echo "DTT_LAB_RECORDER needs DTT_DEBUG_LAB_DIR" >&2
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
if [ -n "${DTT_BR_DIR:-}" ]; then
	case "$DTT_BR_DIR" in /*) ;; *) echo "DTT_BR_DIR must be an absolute path" >&2; exit 2 ;; esac
	mkdir -p "$DTT_BR_DIR"
	VOLUME=$DTT_BR_DIR
else
	docker volume create "$VOLUME" >/dev/null
fi
# The volume is created root-owned; hand it to the build user once. A host directory may hold
# files restored by the host (CI's cached dl/): hand over all of it.
docker run --rm -u 0 -v "$VOLUME:/build" "$IMAGE" chown ${DTT_BR_DIR:+-R} 1000:1000 /build

docker run --rm \
	-v "$VOLUME:/build" \
	-v "$OS_DIR:/os:ro" \
	-v "$BINS:/bins:ro" \
	-v "$OS_DIR/out:/out" \
	-e BR_VERSION="$BR_VERSION" -e BR_SHA256="$BR_SHA256" \
	-e DTT_PREBUILT_DIR=/bins \
	-e DTT_RELEASE_VERSION="${DTT_RELEASE_VERSION:-0.0.0-dev}" \
	-e DTT_RELEASE_COUNTER="${DTT_RELEASE_COUNTER:-0}" \
	-e DTT_LEGAL_SOURCES="$DTT_LEGAL_SOURCES" \
	-e DTT_SOURCES_EPOCH="${SOURCE_DATE_EPOCH:-0}" \
	-e DTT_REQUIRE_ALL="${DTT_REQUIRE_ALL:-y}" \
	-e DTT_DEBUG_SDLOG="${DTT_DEBUG_SDLOG:-0}" \
	-e DTT_DEBUG_LAB="$DTT_DEBUG_LAB" \
	-e DTT_LAB_RECORDER="$DTT_LAB_RECORDER" \
	-e DTT_LAB_MI_TRACE="$DTT_LAB_MI_TRACE" \
	"$IMAGE" sh /os/docker/inside.sh
