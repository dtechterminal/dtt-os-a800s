#!/bin/sh
# Build the dtt-emu kernel in Docker: Linux for QEMU `virt` (Cortex-A7) with the
# patched nandsim, UBI and UBIFS as modules, and tools/emu/guest/preinit in its
# built-in initramfs (tools/emu/README.md). Not a camera kernel.
#
# Output: $DTT_EMU_OUT (default ~/a800s-dtt-build/emu): zImage, kernel.config.
set -eu
cd "$(dirname "$0")"
KDIR=$(pwd)
EMU=$(cd .. && pwd)
LINUX_VERSION=7.3.9
# From kernel.org sha256sums.asc (good signature, autosigner key
# B8868C80BA62A1FFFAF5FDA9632D3A06589DA6B1), checked 18 Dec 2026.
LINUX_SHA256=0b4e36affa68dcfe85fee4575e1760060fbf5d47b1794d63f9509c1a5dcc34ae
IMAGE=dtt-emu-kernel:trixie
VOLUME=dtt-emu-kernel
OUT=${DTT_EMU_OUT:-$HOME/a800s-dtt-build/emu}
mkdir -p "$OUT"

docker build -q -t "$IMAGE" . >/dev/null
docker volume create "$VOLUME" >/dev/null
docker run --rm -u 0 -v "$VOLUME:/build" "$IMAGE" chown 1000:1000 /build
docker run --rm \
	-v "$VOLUME:/build" -v "$KDIR:/k:ro" -v "$EMU/guest:/guest:ro" -v "$OUT:/out" \
	-e LINUX_VERSION="$LINUX_VERSION" -e LINUX_SHA256="$LINUX_SHA256" \
	"$IMAGE" sh /k/inside.sh
