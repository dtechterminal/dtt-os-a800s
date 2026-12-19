#!/bin/sh
# Build shell for the 70mai A800S (SigmaStar SSC8629G, ARMv7 hard-float, Linux 4.9.84): a static
# musl binary linked with the toolchain's rust-lld (no cross C toolchain), as camweb/build.sh.
# The simulator (feature `sim`, PNG output) is left out of the camera binary.
# SHELL_FEATURES=stockbridge adds `shell stockbridge` (Phase 1 lab images, os/build.sh).
set -eu
cd "$(dirname "$0")"
TARGET=armv7-unknown-linux-musleabihf
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo build -p shell --bin shell --no-default-features ${SHELL_FEATURES:+--features "$SHELL_FEATURES"} \
	--release --locked --target "$TARGET"
BIN="${CARGO_TARGET_DIR:-../target}/$TARGET/release/shell"
mkdir -p dist
cp "$BIN" dist/shell
echo "Built dist/shell ($(wc -c < dist/shell | tr -d ' ') bytes)"
