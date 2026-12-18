#!/bin/sh
# Buildroot post-image script (os/README.md "Flash layout"). $1 = images dir.
# Makes slot.img (the initramfs padded to whole NAND pages) and checks it
# against the slot budget.
set -eu
IMAGES=$1
PAGE=2048
# bootcmd reads 0x780000 bytes of the rootfs partition (PHASE0.md E1). Our
# slot commands read exactly the image length, so the hard limit is the
# partition (0x900000) minus two 128 KiB blocks for bad-block skipping;
# staying under the stock read length also keeps the stock bootcmd working.
STOCK_READ=$((0x780000))
SLOT_MAX=$((0x900000 - 2 * 0x20000))

cpio_gz="$IMAGES/rootfs.cpio.gz"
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
