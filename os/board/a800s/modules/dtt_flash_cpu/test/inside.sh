#!/bin/sh
# Runs in the build container (run.sh): the test kernel, the module and the
# initramfs. /init is the built init.rs.
set -eu
W=/build/dtt-modules
[ -f $W/src/.unpacked ] || { echo "run ../build.sh first" >&2; exit 1; }
if [ ! -f $W/src-test/.unpacked ]; then
	rm -rf $W/src-test $W/obj-flash-test
	mkdir -p $W/src-test
	tar xJf /build/linux-4.9.84.tar.xz -C $W/src-test --strip-components=1
	patch -s -d $W/src-test -p1 < /m/test/badr.patch
	touch $W/src-test/.unpacked
fi
mkdir -p $W/obj-flash-test
CROSS=arm-linux-gnueabihf-
export KBUILD_BUILD_USER=dtt KBUILD_BUILD_HOST=dtt-os LC_ALL=C
export KCFLAGS="-Wno-attribute-alias -Wno-missing-attributes"
kmake() {
	make -s -C $W/src-test O=$W/obj-flash-test ARCH=arm CROSS_COMPILE=$CROSS CC=${CROSS}gcc-9 HOSTCC=gcc-9 -j"$(nproc)" "$@"
}
cat /m/kernel.config /m/test/kernel.config > $W/flash-test.config
kmake KCONFIG_ALLCONFIG=$W/flash-test.config allnoconfig 2>/dev/null
for want in $(grep '^CONFIG_' $W/flash-test.config); do
	grep -qxF "$want" $W/obj-flash-test/.config || { echo "config: $want did not apply" >&2; exit 1; }
done
kmake zImage modules 2>&1 | grep -vE 'warning|WARNING' | tail -n 5
rm -rf $W/mod-flash-test
mkdir $W/mod-flash-test
cp /m/dtt_flash_cpu.c $W/mod-flash-test/
echo "obj-m := dtt_flash_cpu.o" > $W/mod-flash-test/Kbuild
echo "ccflags-y := -Wall -Werror -DDTT_SRC=\\\"test\\\"" >> $W/mod-flash-test/Kbuild
kmake M=$W/mod-flash-test modules
cat > $W/flash-list <<LIST
dir /proc 755 0 0
dir /sys 755 0 0
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
file /init /init 755 0 0
file /dtt_flash_cpu.ko $W/mod-flash-test/dtt_flash_cpu.ko 644 0 0
LIST
$W/obj-flash-test/usr/gen_init_cpio $W/flash-list > /out/initramfs.cpio
cp $W/obj-flash-test/arch/arm/boot/zImage /out/
