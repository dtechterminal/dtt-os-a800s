#!/bin/sh
# Buildroot post-image script (os/README.md "Flash layout"). $1 = images dir.
# Makes slot.img (the initramfs padded to whole NAND pages) and checks it
# against the slot budget, the bootcmd read and its kind's recorded size
# (slot-size-gate).
set -eu
IMAGES=$1
PAGE=2048
# bootcmd reads 0x780000 bytes of the rootfs partition (PHASE0.md E1). Our
# slot commands read exactly the image length, so the hard limit is the
# partition (0x900000) minus two 128 KiB blocks for bad-block skipping;
# staying under the stock read length also keeps the stock bootcmd working.
STOCK_READ=$((0x780000))
SLOT_MAX=$((0x900000 - 2 * 0x20000))
# The rootfs read of the bootcmd actually in effect: the stock one, since fwpack never
# changes bootcmd (tools/fwpack/README.md). A bigger image needs a bootcmd change (PHASE0 §4,
# DECISIONS D4) that ships with the image; only then may this follow its read length. Over it,
# U-Boot loads a truncated initramfs and the camera does not boot (api-core lab15c, 19 Dec
# 2026: 8,026,112 B, 158 KiB over, caught before flashing).
BOOT_READ=$STOCK_READ

cpio_gz="$IMAGES/rootfs.cpio.gz"
# Recompress the archive Buildroot made (gzip -9) with pigz -11 (zopfli's deflate, about
# 4% smaller, measured on lab15b: 7,858,742 -> 7,525,171 bytes). The output is ordinary
# gzip: the stock kernel's initramfs unpacker (CONFIG_RD_GZIP; nothing else is known to be
# built in) reads it as before. -n: no name or time, so the same input gives the same
# bytes. The unpacked archive must be the same, byte for byte, or the build stops.
gzip -dc "$cpio_gz" > "$IMAGES/slot.cpio"
pigz -11 -n -c "$IMAGES/slot.cpio" > "$cpio_gz.tmp"
[ "$(gzip -dc "$cpio_gz.tmp" | cksum)" = "$(cksum < "$IMAGES/slot.cpio")" ] ||
	{ echo "post-image: pigz output does not unpack to the same archive" >&2; exit 1; }
mv "$cpio_gz.tmp" "$cpio_gz"
rm -f "$IMAGES/slot.cpio"
size=$(wc -c < "$cpio_gz")
padded=$(( (size + PAGE - 1) / PAGE * PAGE ))
cp "$cpio_gz" "$IMAGES/slot.img"
# Zero padding: the kernel's initramfs unpacker skips NUL bytes between members.
head -c $((padded - size)) /dev/zero >> "$IMAGES/slot.img"
unpacked=$(gzip -dc "$cpio_gz" | wc -c)

{
	echo "slot.img          $padded bytes ($(( padded / 1024 )) KiB)"
	echo "stock read length $STOCK_READ bytes (0x780000) -> $(( (STOCK_READ - padded) / 1024 )) KiB headroom"
	echo "slot maximum      $SLOT_MAX bytes -> $(( (SLOT_MAX - padded) / 1024 )) KiB headroom"
	echo "unpacked (RAM)    $unpacked bytes ($(( unpacked / 1024 )) KiB, ramfs, counts against the 64 MB budget)"
	if [ "${DTT_DEBUG_SDLOG:-0}" = 1 ]; then
		echo "DEBUG IMAGE (DTT_DEBUG_SDLOG=1): boot log on the SD card. Not a release image."
	fi
} | tee "$IMAGES/sizes.txt"

[ "$padded" -le "$SLOT_MAX" ] || { echo "post-image: slot.img over the slot maximum" >&2; exit 1; }
[ "$padded" -le "$BOOT_READ" ] || {
	echo "post-image: slot.img is $padded bytes, $(( (padded - BOOT_READ) / 1024 )) KiB over the bootcmd read of $BOOT_READ bytes: U-Boot would load a truncated initramfs" >&2
	exit 1
}
# The reserve under that read, and growth over the recorded size of this kind of image
# (normal, debug, lab, ...): slot-size-gate has the rules. A build that fails here leaves
# os/out as it was (docker/inside.sh copies the images out only after this).
gate=$(sh "$(dirname "$0")/slot-size-gate" "$padded" "$BOOT_READ") || exit 1
echo "$gate" | tee -a "$IMAGES/sizes.txt"
