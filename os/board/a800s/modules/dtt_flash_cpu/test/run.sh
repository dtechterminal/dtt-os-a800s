#!/bin/sh
# Writes, erases and reads a simulated NAND chip (nandsim) on a real 4.9.84 kernel in QEMU, two
# CPUs, four threads, raw and through UBIFS, with the module (README.md "Checks"). Needs Docker,
# qemu-system-arm and the Rust target armv7-unknown-linux-musleabihf; run ../build.sh once
# before. About 3 minutes the first time.
set -eu
cd "$(dirname "$0")"
HERE=$(cd .. && pwd)
OUT=$(mktemp -d "${TMPDIR:-/tmp}/dtt-module-test.XXXXXX")
trap 'rm -rf "$OUT"' EXIT
chmod 777 "$OUT"
rustc --edition 2024 --target armv7-unknown-linux-musleabihf -C linker=rust-lld -C opt-level=z \
	-o "$OUT/init" init.rs
docker run --rm -v "${DTT_KERNEL_VOLUME:-dtt-kernel-49}:/build" -v "$HERE:/m:ro" -v "$OUT:/out" \
	-v "$OUT/init:/init:ro" dtt-kernel-49:modules sh /m/test/inside.sh
qemu-system-arm -M virt -cpu cortex-a7 -smp 2 -m 256 -nographic -no-reboot -nic none \
	-kernel "$OUT/zImage" -initrd "$OUT/initramfs.cpio" \
	-append "console=ttyAMA0 nandsim.first_id_byte=0x20 nandsim.second_id_byte=0xaa nandsim.third_id_byte=0x00 nandsim.fourth_id_byte=0x15 nandsim.parts=32,32,160 ubi.mtd=2,2048 debug_pagealloc=on slub_debug=FZPU panic=-1 oops=panic printk.devkmsg=on" \
	> "$OUT/log" 2>&1 &
QEMU=$!
i=0
while kill -0 $QEMU 2>/dev/null && [ $i -lt 300 ]; do
	sleep 1
	i=$((i + 1))
done
kill $QEMU 2>/dev/null || true
tail -n "${DTT_TEST_LINES:-25}" "$OUT/log"
if ! grep -q '^PASS' "$OUT/log" || grep -v '^Kernel command line' "$OUT/log" | grep -E 'BUG|Oops|ERROR|WARNING|INFO: |panic'; then
	echo "test: FAILED"
	exit 1
fi
echo "test: ok"
