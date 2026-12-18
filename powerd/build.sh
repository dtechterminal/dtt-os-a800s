#!/bin/sh
# Build powerd for the 70mai A800S (ARMv7 hard-float, static musl, rust-lld), as camweb/build.sh.
set -eu
cd "$(dirname "$0")"
TARGET=armv7-unknown-linux-musleabihf
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo build -p powerd --bin powerd --release --locked --target "$TARGET"
BIN="${CARGO_TARGET_DIR:-../target}/$TARGET/release/powerd"
mkdir -p dist
cp "$BIN" dist/powerd
echo "Built dist/powerd ($(wc -c < dist/powerd | tr -d ' ') bytes)"
