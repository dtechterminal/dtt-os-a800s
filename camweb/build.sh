#!/bin/sh
# Build camweb for the 70mai A800S (SigmaStar SSC8629G, ARMv7 hard-float, Linux 4.9.84):
# a static musl binary, linked with the rust-lld that ships with the Rust toolchain,
# so no cross C toolchain is needed. rust-toolchain.toml pins the toolchain and
# installs the armv7-unknown-linux-musleabihf target.
set -eu
cd "$(dirname "$0")"
TARGET=armv7-unknown-linux-musleabihf
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo build -p camweb --release --locked --target "$TARGET"
BIN="${CARGO_TARGET_DIR:-../target}/$TARGET/release/camweb"
mkdir -p dist/camweb
cp "$BIN" dist/camweb/camweb
cp autorun_camweb.sh dist/
echo "Built dist/camweb/camweb ($(wc -c < dist/camweb/camweb | tr -d ' ') bytes)"
echo "Copy the contents of dist/ to the root of the camera's SD card."
