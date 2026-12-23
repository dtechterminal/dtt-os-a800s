#!/bin/sh
# Runs in the build container (run.sh): the test kernel, the module with the test's register
# address, the fake bus and the initramfs. /init is the built init.rs.
set -eu
. /m/test/address
W=/build/dtt-modules
[ -f $W/src/.unpacked ] || { echo "run ../build.sh first" >&2; exit 1; }
if [ ! -f $W/src-test/.unpacked ]; then
	rm -rf $W/src-test $W/obj-test
	mkdir -p $W/src-test
	tar xJf /build/linux-4.9.84.tar.xz -C $W/src-test --strip-components=1
	patch -s -d $W/src-test -p1 < /m/test/badr.patch
	touch $W/src-test/.unpacked
fi
mkdir -p $W/obj-test
CROSS=arm-linux-gnueabihf-
export KBUILD_BUILD_USER=dtt KBUILD_BUILD_HOST=dtt-os LC_ALL=C
export KCFLAGS="-Wno-attribute-alias -Wno-missing-attributes"
kmake() {
	make -s -C $W/src-test O=$W/obj-test ARCH=arm CROSS_COMPILE=$CROSS CC=${CROSS}gcc-9 HOSTCC=gcc-9 -j"$(nproc)" "$@"
}
cat /m/kernel.config /m/test/kernel.config > $W/test.config
kmake KCONFIG_ALLCONFIG=$W/test.config allnoconfig 2>/dev/null
for want in $(grep '^CONFIG_' $W/test.config); do
	grep -qxF "$want" $W/obj-test/.config || { echo "config: $want did not apply" >&2; exit 1; }
done
kmake zImage modules 2>&1 | grep -vE 'warning|WARNING' | tail -n 5
rm -rf $W/mod-test
mkdir $W/mod-test
cp /m/dtt_i2c_sleep.c /m/test/fake_i2c2.c $W/mod-test/
echo "obj-m := dtt_i2c_sleep.o fake_i2c2.o" > $W/mod-test/Kbuild
echo "ccflags-y := -Wall -Werror -DDTT_REG_PHYS=$REG_PHYS -DDTT_SRC=\\\"test\\\"" >> $W/mod-test/Kbuild
kmake M=$W/mod-test modules
cat > $W/list <<LIST
dir /proc 755 0 0
dir /sys 755 0 0
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
file /init /init 755 0 0
file /dtt_i2c_sleep.ko $W/mod-test/dtt_i2c_sleep.ko 644 0 0
file /fake_i2c2.ko $W/mod-test/fake_i2c2.ko 644 0 0
LIST
$W/obj-test/usr/gen_init_cpio $W/list > /out/initramfs.cpio
cp $W/obj-test/arch/arm/boot/zImage /out/
