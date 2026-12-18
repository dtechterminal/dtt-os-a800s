#!/bin/sh
# Build the camera benchmark binaries (static ARMv7 musl, linked with the toolchain's rust-lld,
# like camweb/build.sh) and the SD-card scripts into dist/. See README.md.
#
#   dtt-bench-z        workspace release profile, ARMv7 + VFPv3-D16 baseline (RUSTFLAGS, even
#                      empty, replaces .cargo/config.toml's target-cpu=cortex-a7; an empty
#                      CARGO_TARGET_<triple>_RUSTFLAGS would not)
#   dtt-bench-o3       opt-level 3 everywhere, same baseline CPU features
#   dtt-bench-o3-a7    opt-level 3 and -C target-cpu=cortex-a7 (NEON, VFPv4, D32, idiv).
#                      Dies with SIGILL on a CPU without NEON: bench.sh runs it only when
#                      /proc/cpuinfo lists neon, vfpv4, idiva and vfpd32.
set -eu
cd "$(dirname "$0")"
TARGET=armv7-unknown-linux-musleabihf
OUT=dist/bench
mkdir -p "$OUT"
build() { # NAME OPT RUSTFLAGS
	CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-../../target}/bench-$1" \
	CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	RUSTFLAGS="$3" \
	DTT_BENCH_VARIANT="$1" \
		cargo build -p dtt-bench --release --locked --target "$TARGET" $2
	cp "${CARGO_TARGET_DIR:-../../target}/bench-$1/$TARGET/release/dtt-bench" "$OUT/dtt-bench-$1"
}
build z "" ""
build o3 "--config profile.release.opt-level=3" ""
build o3-a7 "--config profile.release.opt-level=3" "-C target-cpu=cortex-a7"
cp bench.sh "$OUT/"
cp autorun_bench.sh dist/
ls -l "$OUT"
echo "Copy the contents of dist/ to the root of the camera's SD card (README.md, On the camera)."
