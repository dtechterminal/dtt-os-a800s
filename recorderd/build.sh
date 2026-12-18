#!/bin/sh
# Cross-build recorderd for the 70mai A800S (SigmaStar SSC8629G, ARMv7 hard-float,
# Linux 4.9.84): a static musl binary linked with rust-lld, as camweb/build.sh does.
# Without the SigmaStar backend (feature `sigmastar`, needs the MI headers) `recorderd run`
# has no cameras, so this is a build check and nothing is packaged for the card.
set -eu
cd "$(dirname "$0")"
TARGET=armv7-unknown-linux-musleabihf
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo build -p recorderd --release --locked --target "$TARGET" "$@"
BIN="${CARGO_TARGET_DIR:-../target}/$TARGET/release/recorderd"
echo "Built $BIN ($(wc -c < "$BIN" | tr -d ' ') bytes)"
