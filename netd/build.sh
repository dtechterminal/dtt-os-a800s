#!/bin/sh
# Build netd for the 70mai A800S (SigmaStar SSC8629G, ARMv7 hard-float, Linux 4.9.84):
# a static musl binary linked with the rust-lld that ships with the Rust toolchain (as
# camweb/build.sh). rust-toolchain.toml pins the toolchain and the target.
set -eu
cd "$(dirname "$0")"
TARGET=armv7-unknown-linux-musleabihf
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo build -p netd --release --locked --target "$TARGET"
BIN="${CARGO_TARGET_DIR:-../target}/$TARGET/release/netd"
mkdir -p dist/dtt-net
cp "$BIN" dist/dtt-net/netd
cp stopgap/autorun_dtt_net.sh dist/
echo "Built dist/dtt-net/netd ($(wc -c < dist/dtt-net/netd | tr -d ' ') bytes)"
echo "Stopgap: copy the contents of dist/ to the card root; it stays off until dtt-net/ENABLE exists."
