#!/bin/sh
# Build perfd for the 70mai A800S (ARMv7 hard-float, static musl, rust-lld), as powerd/build.sh.
set -eu
cd "$(dirname "$0")"
TARGET=armv7-unknown-linux-musleabihf
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo build -p perf --bin perfd --release --locked --target "$TARGET"
BIN="${CARGO_TARGET_DIR:-../target}/$TARGET/release/perfd"
mkdir -p dist
cp "$BIN" dist/perfd
echo "Built dist/perfd ($(wc -c < dist/perfd | tr -d ' ') bytes)"
