#!/bin/sh
# Runs in the build container (build.sh). /build is the volume, /m this directory (read-only).
# Only the kernel's headers and build scripts are used: `modules_prepare`, no kernel is built.
set -eu
VERSION=4.9.84
# kernel.org v4.x sha256sums.asc, good signature from the autosigner key
# B8868C80BA62A1FFFAF5FDA9632D3A06589DA6B1, checked 19 Dec 2026.
SHA256=6cb86c89762ce8b75a51045d12d00a88040d0b6ab9dfbcafabfe8b127caf1bb7
TAR=linux-$VERSION.tar.xz
cd /build
[ -f "$TAR" ] || { wget -q -O "$TAR.part" "https://cdn.kernel.org/pub/linux/kernel/v4.x/$TAR" && mv "$TAR.part" "$TAR"; }
echo "$SHA256  $TAR" | sha256sum -c --quiet -

W=/build/dtt-modules
if [ ! -f $W/src/.unpacked ]; then
	rm -rf $W/src
	mkdir -p $W/src
	tar xJf "$TAR" -C $W/src --strip-components=1
	touch $W/src/.unpacked
fi
rm -rf $W/obj-vstage $W/mod-vstage
mkdir -p $W/obj-vstage $W/mod-vstage
cp /m/dtt_vstage.c /m/dtt_vstage.h /m/Kbuild $W/mod-vstage/

CROSS=arm-linux-gnueabihf-
export KBUILD_BUILD_USER=dtt KBUILD_BUILD_HOST=dtt-os LC_ALL=C
export KCFLAGS="-Wno-attribute-alias -Wno-missing-attributes"
kmake() {
	make -s -C $W/src O=$W/obj-vstage ARCH=arm CROSS_COMPILE=$CROSS CC=${CROSS}gcc-9 HOSTCC=gcc-9 -j"$(nproc)" "$@"
}
kmake KCONFIG_ALLCONFIG=/m/kernel.config allnoconfig 2>/dev/null
for want in $(grep '^CONFIG_' /m/kernel.config); do
	grep -qxF "$want" $W/obj-vstage/.config || { echo "config: $want did not apply" >&2; exit 1; }
done
kmake modules_prepare 2>/dev/null
# modpost then warns about any symbol the stock kernel does not export.
cp /m/stock.symvers $W/obj-vstage/Module.symvers
kmake M=$W/mod-vstage DTT_SRC="$DTT_SRC" modules 2>&1 | tee $W/log
if grep -q WARNING $W/log || [ ! -f $W/mod-vstage/dtt_vstage.ko ]; then
	echo "the module did not build cleanly" >&2
	exit 1
fi
${CROSS}strip --strip-debug $W/mod-vstage/dtt_vstage.ko
cp $W/mod-vstage/dtt_vstage.ko /out/
