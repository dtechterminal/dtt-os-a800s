#!/bin/sh
# Cross-build recorderd for the 70mai A800S (SigmaStar SSC8629G, ARMv7 hard-float,
# Linux 4.9.84).
#
#   ./build.sh            the camera binary: feature `sigmastar`, dynamic glibc 2.30
#   ./build.sh --no-default-features
#                         the same without the bench subcommands (feature `lab`): what
#                         os/build.sh puts in every image without lab access
#   ./build.sh --musl     a static musl binary without cameras (build check, as camweb)
#
# Other arguments go to cargo as they are.
#
# The SigmaStar backend dlopens the camera's own MI libraries (/customer/.vendor/lib), which
# are glibc 2.30 armhf; a static musl binary cannot load them. So the camera binary links
# against glibc 2.30 symbol versions through cargo-zigbuild (zig as the linker, MIT), with
# an rpath to the vendor library directory and the image's /lib/ld-linux-armhf.so.3 as the
# interpreter (README, "SigmaStar integration").
set -eu
cd "$(dirname "$0")"
OUT="${CARGO_TARGET_DIR:-../target}"
if [ "${1:-}" = "--musl" ]; then
	shift
	TARGET=armv7-unknown-linux-musleabihf
	CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
		cargo build -p recorderd --release --locked --target "$TARGET" "$@"
	BIN="$OUT/$TARGET/release/recorderd"
else
	TARGET=armv7-unknown-linux-gnueabihf
	command -v cargo-zigbuild >/dev/null || {
		echo "needs cargo-zigbuild and zig (brew install zig; cargo install cargo-zigbuild)" >&2
		exit 1
	}
	RUSTFLAGS="-C target-cpu=cortex-a7 -C link-arg=-Wl,-rpath,/customer/.vendor/lib" \
		cargo zigbuild -p recorderd --release --locked --features sigmastar \
		--target "$TARGET.2.30" "$@"
	BIN="$OUT/$TARGET/release/recorderd"
	# The binary must need only libc, libm, libpthread and libdl: the MI libraries are
	# dlopened by the subcommands that drive the cameras, never by the clients.
	RECORDERD_CAMERA_BIN="$BIN" cargo test -p recorderd --locked --test camera_binary -q
fi
echo "Built $BIN ($(wc -c < "$BIN" | tr -d ' ') bytes)"
