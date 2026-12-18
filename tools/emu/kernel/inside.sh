#!/bin/sh
# Runs inside the kernel build container (kernel/build.sh). /build is the volume.
set -eu
cd /build
tarball=linux-$LINUX_VERSION.tar.xz
if [ ! -f "$tarball" ]; then
	wget -q "https://cdn.kernel.org/pub/linux/kernel/v${LINUX_VERSION%%.*}.x/$tarball"
	echo "$LINUX_SHA256  $tarball" | sha256sum -c -
fi
# Re-extract and re-patch only when the version or the patches change.
stamp=$( (echo "$LINUX_VERSION"; cat /k/patches/*.patch) | sha256sum | cut -c1-16)
if [ "$(cat src/.dtt-stamp 2>/dev/null)" != "$stamp" ]; then
	rm -rf src obj
	mkdir src
	tar xJf "$tarball" -C src --strip-components=1
	for p in /k/patches/*.patch; do patch -s -d src -p1 < "$p"; done
	echo "$stamp" > src/.dtt-stamp
fi
M="make -s -C src O=/build/obj ARCH=arm CROSS_COMPILE=arm-linux-gnueabihf- -j$(nproc)"
$M multi_v7_defconfig
sed -i 's/^\(CONFIG_[A-Za-z0-9_]*\)=m$/# \1 is not set/' obj/.config
cat /k/emu.config >> obj/.config
$M olddefconfig
grep '^CONFIG_' /k/emu.config | while read -r want; do
	grep -qx "$want" obj/.config || { echo "kernel config: $want did not apply" >&2; exit 1; }
done
sed -n 's/^# \(CONFIG_[A-Za-z0-9_]*\) is not set$/\1/p' /k/emu.config | while read -r off; do
	! grep -q "^$off=" obj/.config || { echo "kernel config: $off is still set" >&2; exit 1; }
done
$M zImage modules
mods=$(cd obj && find . -name '*.ko' | sort | tr '\n' ' ')
if [ "$mods" != "./drivers/mtd/nand/raw/nandsim.ko ./drivers/mtd/ubi/ubi.ko ./fs/ubifs/ubifs.ko " ]; then
	echo "unexpected module set: $mods" >&2
	exit 1
fi
# Second pass: the same kernel with preinit and the modules built in as initramfs.
cat > /build/initramfs.list <<LIST
dir /dev 0755 0 0
nod /dev/console 0600 0 0 c 5 1
nod /dev/null 0666 0 0 c 1 3
nod /dev/hvc0 0600 0 0 c 229 0
dir /emu 0755 0 0
file /emu/preinit /guest/preinit 0755 0 0
file /emu/nandsim.ko /build/obj/drivers/mtd/nand/raw/nandsim.ko 0644 0 0
file /emu/ubi.ko /build/obj/drivers/mtd/ubi/ubi.ko 0644 0 0
file /emu/ubifs.ko /build/obj/fs/ubifs/ubifs.ko 0644 0 0
LIST
src/scripts/config --file obj/.config --set-str INITRAMFS_SOURCE /build/initramfs.list
$M olddefconfig
$M zImage
cp obj/arch/arm/boot/zImage /out/zImage
cp obj/.config /out/kernel.config
echo "kernel $LINUX_VERSION: /out/zImage ($(wc -c < /out/zImage) bytes)"
