#!/bin/sh
# Cortex-A7 instructions per second of the burn-in's worst case (recorderd README "Burn-in",
# the overlay budget): the `overlay_budget_insns` test of the recorderd library, built for the
# camera (release profile, target-cpu=cortex-a7), run under qemu-arm with the instruction
# counting plugin. Two runs, 32 and 22 simulated seconds, differ by 10 seconds of the steady
# state: painting the stamps and the performance card and copying them into the stand-in
# driver's canvases (the MI_RGN ioctls themselves are the camera's: `hw-test --rgn-bench`).
#
#   tools/bench/osd-insns.sh [argb4444|i8|i4 ...]
#   OSD_CARGO_ARGS="--config profile.release.package.recorderd.opt-level=3" tools/bench/osd-insns.sh
#
# Needs qemu-arm built with plugins (docs/research/toolchain.md §2, §6): QEMU_BUILD is its
# build directory, run in the Linux image QEMU_IMAGE (the arm64 Mac runs it through docker).
set -eu
cd "$(dirname "$0")/../.."
QEMU_BUILD="${QEMU_BUILD:-$HOME/a800s-dtt-build/qemu-plugin-build/src/build}"
QEMU_IMAGE="${QEMU_IMAGE:-dtt-bench-tools:latest}"
TARGET=armv7-unknown-linux-musleabihf
DIR="${CARGO_TARGET_DIR:-target}/osd-insns"
# shellcheck disable=SC2086 # OSD_CARGO_ARGS is a list of arguments
CARGO_TARGET_DIR="$DIR" CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
	cargo test --release --locked --no-run --target "$TARGET" -p recorderd --features sigmastar --lib \
	${OSD_CARGO_ARGS:-}
BIN=$(ls -t "$DIR"/$TARGET/release/build/recorderd/*/out/recorderd-* "$DIR"/$TARGET/release/deps/recorderd-* 2>/dev/null \
	| grep -v '\.d$' | head -1)
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN" ;; esac
count() { # SECONDS FORMAT
	docker run --rm -v "$BIN:/b:ro" -v "$QEMU_BUILD:/q:ro" \
		-e DTT_OSD_SECONDS="$1" -e DTT_OSD_FORMAT="$2" "$QEMU_IMAGE" \
		/q/qemu-arm -cpu cortex-a7 -plugin /q/tests/tcg/plugins/libinsn.so,inline=on -d plugin \
		/b --ignored --exact hal::sigmastar::rgn::tests::overlay_budget_insns --test-threads 1 2>&1 \
		| sed -n 's/^total insns: //p'
}
for f in "${@:-argb4444 i8 i4}"; do
	for g in $f; do
		a=$(count 22 "$g")
		b=$(count 32 "$g")
		echo "$g: $(((b - a) / 10)) instructions a second"
	done
done
