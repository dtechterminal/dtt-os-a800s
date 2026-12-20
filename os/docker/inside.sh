#!/bin/sh
# Runs inside the build container (os/build.sh). /build is the Docker volume.
set -eu
cd /build
if [ ! -d "buildroot-$BR_VERSION" ]; then
	wget -q "https://buildroot.org/downloads/buildroot-$BR_VERSION.tar.xz"
	echo "$BR_SHA256  buildroot-$BR_VERSION.tar.xz" | sha256sum -c -
	tar xJf "buildroot-$BR_VERSION.tar.xz"
	# Kept: it goes into the release's corresponding source (below).
fi
mkdir -p dl output
make -C "buildroot-$BR_VERSION" O=/build/output BR2_EXTERNAL=/os BR2_DL_DIR=/build/dl dtt_a800s_defconfig
if [ "$DTT_REQUIRE_ALL" != y ]; then
	sed -i 's/^BR2_PACKAGE_DTT_BINS_REQUIRE_ALL=y/# BR2_PACKAGE_DTT_BINS_REQUIRE_ALL is not set/' output/.config
	make -C output olddefconfig
fi
# Debug image (DTT_DEBUG_SDLOG=1): busybox also gets the debug fragment
# (`script`, `fsync`). busybox is rebuilt whenever the mode differs from the last build,
# so a normal image never keeps the debug applet.
DEBUG_SDLOG=${DTT_DEBUG_SDLOG:-0}
if [ "$DEBUG_SDLOG" = 1 ]; then
	sed -i 's|^\(BR2_PACKAGE_BUSYBOX_CONFIG_FRAGMENT_FILES="[^"]*\)"|\1 /os/board/a800s/debug-sdlog/busybox.fragment"|' output/.config
	make -C output olddefconfig
fi
# Lab access (DTT_DEBUG_LAB=1, debug images only): dropbear for SSH.
if [ "$DEBUG_SDLOG" = 1 ] && [ "${DTT_DEBUG_LAB:-0}" = 1 ]; then
	cat >> output/.config <<'CFG'
BR2_PACKAGE_DROPBEAR=y
# BR2_PACKAGE_DROPBEAR_CLIENT is not set
BR2_PACKAGE_DROPBEAR_DISABLE_REVERSEDNS=y
CFG
	make -C output olddefconfig
	# Every other build's post-build.sh deletes dropbear from the target, but its install
	# stamps stay, so Buildroot would not put it back: install it again (only the install,
	# the build is kept). Lab and normal builds can then alternate in one volume.
	make -C output dropbear-clean-for-reinstall
fi
if [ "$(cat output/.dtt-debug-sdlog 2>/dev/null)" != "$DEBUG_SDLOG" ]; then
	make -C output busybox-dirclean
	echo "$DEBUG_SDLOG" > output/.dtt-debug-sdlog
fi
# Wi-Fi crypto (defconfig: internal, no OpenSSL). Buildroot does not rebuild a package when
# its options change, and hostapd/wpa_supplicant pick OpenSSL whenever it was built: a volume
# that last built them with OpenSSL rebuilds them once, and OpenSSL's files leave the target.
if [ "$(cat output/.dtt-wifi-crypto 2>/dev/null)" != internal ]; then
	make -C output hostapd-dirclean wpa_supplicant-dirclean
	rm -rf output/build/libopenssl-* output/build/openssl* output/build/libzlib-* output/build/zlib
	# zlib came only with OpenSSL; nothing else in the image links it.
	rm -f output/target/usr/lib/libcrypto.so* output/target/usr/lib/libssl.so* output/target/usr/bin/openssl
	rm -f output/target/usr/lib/libz.so*
	rm -rf output/target/usr/lib/ossl-modules output/target/usr/lib/engines-3 output/target/etc/ssl
	echo internal > output/.dtt-wifi-crypto
fi
# Our binaries change on every build: always reinstall them.
make -C output dtt-bins-dirclean
make -C output -j"$(nproc)"
make -C output legal-info >/dev/null
cp output/images/rootfs.cpio.gz output/images/slot.img output/images/sizes.txt /out/
cp output/legal-info/manifest.csv /out/legal-manifest.csv
cp output/legal-info/host-manifest.csv /out/legal-host-manifest.csv
# Corresponding source of the GPL/LGPL packages (DTT_LEGAL_SOURCES=1; release builds):
# os/board/a800s/legal-sources.py, checked by tools/release/check-sources.py.
rm -f /out/sources.tar
if [ "${DTT_LEGAL_SOURCES:-0}" = 1 ]; then
	BR_TAR=buildroot-$BR_VERSION.tar.xz
	if [ ! -f "$BR_TAR" ]; then
		# A volume from before the tarball was kept.
		wget -q "https://buildroot.org/downloads/$BR_TAR"
		echo "$BR_SHA256  $BR_TAR" | sha256sum -c -
	fi
	set -- output/build/busybox-*/.config
	[ -f "$1" ] || { echo "no busybox .config in output/build" >&2; exit 1; }
	SOURCE_DATE_EPOCH=${DTT_SOURCES_EPOCH:-0} python3 -I /os/board/a800s/legal-sources.py \
		output/legal-info "$BR_TAR" /os /out/sources.tar "$DTT_RELEASE_VERSION" --extra busybox.config="$1"
fi
echo "done: /out"
