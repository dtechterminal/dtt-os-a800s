#!/bin/sh
# Buildroot post-build script (os/README.md). $1 = target dir.
# Fails the build if anything PLAN §9 Phase 1 says must be gone is present.
set -eu
TARGET_DIR=$1
fail() { echo "post-build: $*" >&2; exit 1; }

# 1. Busybox applets that must not be compiled in (busybox.fragment).
BB_CONFIG=$(ls -d "$BUILD_DIR"/busybox-*/.config | head -n 1)
for opt in TELNETD TELNET FTPD TFTPD HTTPD INETD TCPSVD UDPSVD NC_SERVER DEVMEM \
	FLASH_ERASEALL FLASHCP NANDWRITE UBIUPDATEVOL; do
	if grep -q "^CONFIG_$opt=y" "$BB_CONFIG"; then fail "busybox CONFIG_$opt is enabled"; fi
done
# Applets recorderd needs: mkdosfs formats the card for the app's Format card (format_sd,
# recorderd/src/storage.rs).
grep -q '^CONFIG_MKDOSFS=y' "$BB_CONFIG" || fail "busybox CONFIG_MKDOSFS is not set (format_sd needs mkdosfs)"
[ -e "$TARGET_DIR/sbin/mkdosfs" ] || fail "/sbin/mkdosfs missing (format_sd needs it)"

# 1b. Lab access (debug images with DTT_DEBUG_LAB=1 only; 4b): dropbear and its
#     keys. Buildroot never removes files from the target dir, so any other
#     build deletes what a lab build left behind before the checks below.
LAB=0
if [ "${DTT_DEBUG_SDLOG:-0}" = 1 ] && [ "${DTT_DEBUG_LAB:-0}" = 1 ]; then LAB=1; fi
if [ $LAB = 0 ]; then
	rm -rf "$TARGET_DIR/usr/sbin/dropbear" "$TARGET_DIR/usr/bin/dropbearkey" \
		"$TARGET_DIR/usr/bin/dropbearconvert" "$TARGET_DIR/usr/bin/dbclient" "$TARGET_DIR/usr/bin/scp" \
		"$TARGET_DIR/etc/dropbear" "$TARGET_DIR/root/.ssh" "$TARGET_DIR/usr/sbin/dtt-debug-lab" \
		"$TARGET_DIR/etc/dtt/debug-lab"
fi

# 2. No remote shells, no generic flash writers, no shared SSH host keys.
#    A lab image keeps dropbear (key login only, host keys made at run time).
for f in telnetd utelnetd sshd $([ $LAB = 1 ] || echo dropbear dropbearkey) ftpd tcpsvd inetd vsftpd \
	flash_erase flash_eraseall nandwrite flashcp mtd_debug flash_unlock ubiupdatevol devmem; do
	for d in bin sbin usr/bin usr/sbin; do
		[ -e "$TARGET_DIR/$d/$f" ] && fail "forbidden program $d/$f"
	done
done
if find "$TARGET_DIR" -name 'ssh_host_*' | grep -q .; then fail "SSH host keys in the image"; fi
if [ -d "$TARGET_DIR/etc/ssh" ] || { [ $LAB = 0 ] && [ -e "$TARGET_DIR/etc/dropbear" ]; }; then fail "SSH configuration in the image"; fi

# 2b. Files earlier images had. Buildroot never removes files from the target dir, so one
#     dropped from the overlay would otherwise stay: the lab's UI switch and the stock UI's
#     starter and settings link (the DTT OS shell is the UI in every image now, `ui` in
#     services.toml; the vendor image has no stock UI).
rm -f "$TARGET_DIR/usr/sbin/dtt-lab-ui" "$TARGET_DIR/usr/sbin/dtt-stock-ui" "$TARGET_DIR/etc/EasyUI.cfg"

# 3. Buildroot's sysv scripts: our rcS runs instead (inittab), and
#    dtt-supervisor starts every daemon. Remove them so nothing starts twice.
rm -f "$TARGET_DIR"/etc/init.d/S[0-9][0-9]* "$TARGET_DIR/etc/init.d/rcK"

# 3b. Samples nothing uses: hostapd's 150 KB example config (netd writes the real one
#     under /run).
rm -f "$TARGET_DIR/etc/hostapd.conf" "$TARGET_DIR/etc/wpa_supplicant.conf"
# libnl's route, netfilter, xfrm and idiag libraries (1.3 MB) and the hostapd/wpa
# control CLIs: hostapd, wpa_supplicant and iw need only libnl-3 and libnl-genl-3,
# and netd talks to neither daemon's control socket (docs/CAMERA-ISSUES.md S9).
rm -f "$TARGET_DIR"/usr/lib/libnl-route-3.so* "$TARGET_DIR"/usr/lib/libnl-nf-3.so* \
	"$TARGET_DIR"/usr/lib/libnl-xfrm-3.so* "$TARGET_DIR"/usr/lib/libnl-idiag-3.so* \
	"$TARGET_DIR/usr/sbin/wpa_cli" "$TARGET_DIR/usr/bin/wpa_cli" \
	"$TARGET_DIR/usr/bin/hostapd_cli" "$TARGET_DIR/usr/sbin/hostapd_cli" \
	"$TARGET_DIR/usr/sbin/wpa_passphrase" "$TARGET_DIR/usr/bin/wpa_passphrase"
for f in "$TARGET_DIR"/usr/sbin/* "$TARGET_DIR"/usr/bin/* "$TARGET_DIR"/usr/lib/*.so*; do
	[ -f "$f" ] || continue
	if grep -aqE 'libnl-(route|nf|xfrm|idiag)-3\.so' "$f"; then
		fail "$f needs a libnl library removed in 3b"
	fi
done

# 3c. No OpenSSL and no WPA3 (owner, 19 Dec 2026): hostapd and wpa_supplicant use hostap's
#     internal crypto, WPA2-PSK only. Nothing may link libssl or libcrypto, and neither daemon
#     may have SAE. The markers are netd's (HOSTAPD_SAE_MARKER and SUPPLICANT_SAE_MARKER in
#     netd/src/caps.rs): messages only SAE code prints. `sae_password` alone is no sign, 2.12
#     names it without SAE too.
if [ -n "$(ls "$TARGET_DIR"/usr/lib/libssl.so* "$TARGET_DIR"/usr/lib/libcrypto.so* 2>/dev/null)" ] ||
	[ -e "$TARGET_DIR/usr/bin/openssl" ] || [ -d "$TARGET_DIR/etc/ssl" ]; then
	fail "OpenSSL in the image (os/docker/inside.sh rebuilds the Wi-Fi daemons without it)"
fi
for f in "$TARGET_DIR"/usr/sbin/* "$TARGET_DIR"/usr/bin/* "$TARGET_DIR"/usr/lib/*.so* "$TARGET_DIR"/lib/*.so*; do
	[ -f "$f" ] || continue
	if grep -aqE 'lib(ssl|crypto)\.so\.[0-9]' "$f"; then fail "$f needs OpenSSL"; fi
done
for pair in "hostapd:Line %d: Invalid sae_password" "wpa_supplicant:RSN: using KEY_MGMT SAE"; do
	f=$TARGET_DIR/usr/sbin/${pair%%:*}
	[ -f "$f" ] || fail "$f missing"
	if grep -aqF "${pair#*:}" "$f"; then fail "$f has WPA3-SAE (the image is WPA2-PSK only)"; fi
done

# 4. Paths the stock recorder expects (Phase 1 runs stock cardv, os/README.md
#    "Vendor image"). They point into the vendor image mounted at /customer.
ln -sfn /customer/.vendor/bootconfig "$TARGET_DIR/bootconfig"
ln -sfn /customer/.vendor/lib/ld-linux-armhf.so.3 "$TARGET_DIR/lib/ld-linux-armhf.so.3"
mkdir -p "$TARGET_DIR/var/empty" "$TARGET_DIR/mnt/mmc" "$TARGET_DIR/misc"

# 4b. Debug images only (DTT_DEBUG_SDLOG=1 os/build.sh): the SD boot log
#     (os/README.md "Debug image"). rcS keys off /etc/dtt/debug-sdlog; inittab
#     runs rcS and the supervisor through dtt-sdlog. A normal image must have
#     none of it, and no busybox `script`.
DBG_DIR=$(dirname "$0")/debug-sdlog
if [ "${DTT_DEBUG_SDLOG:-0}" = 1 ]; then
	install -m 0755 "$DBG_DIR/dtt-sdlog" "$TARGET_DIR/usr/sbin/dtt-sdlog"
	echo "DTT_DEBUG_SDLOG=1: boot log on the SD card (dtt-sdlog). Not a release image." \
		> "$TARGET_DIR/etc/dtt/debug-sdlog"
	sed -i \
		-e 's|^::sysinit:/etc/init.d/rcS$|::sysinit:/usr/sbin/dtt-sdlog rcS|' \
		-e 's|^::respawn:/usr/bin/dtt-supervisor --config /etc/dtt/services.toml$|::respawn:/usr/sbin/dtt-sdlog supervisor|' \
		-e 's|^::shutdown:/bin/sync$|::shutdown:/usr/sbin/dtt-sdlog stop\n&|' \
		"$TARGET_DIR/etc/inittab"
	if ! grep -q '^::sysinit:/usr/sbin/dtt-sdlog rcS$' "$TARGET_DIR/etc/inittab" ||
		! grep -q '^::respawn:/usr/sbin/dtt-sdlog supervisor$' "$TARGET_DIR/etc/inittab" ||
		! grep -q '^::shutdown:/usr/sbin/dtt-sdlog stop$' "$TARGET_DIR/etc/inittab"; then
		fail "debug: inittab lines not replaced"
	fi
	for opt in SCRIPT FSYNC; do
		if ! grep -q "^CONFIG_$opt=y" "$BB_CONFIG"; then fail "debug: busybox CONFIG_$opt is not set"; fi
	done
	# Lab access (os/README.md "Debug image: lab access"): the lab access point
	# and the SSH key come from the build machine (os/build.sh DTT_DEBUG_LAB_DIR),
	# never from the repo.
	if [ $LAB = 1 ]; then
		LAB_IN=${DTT_PREBUILT_DIR:?}/debug-lab
		[ -f "$LAB_IN/wifi.conf" ] && [ -f "$LAB_IN/authorized_keys" ] || fail "lab: no wifi.conf or authorized_keys in $LAB_IN"
		[ -x "$TARGET_DIR/usr/sbin/dropbear" ] || fail "lab: dropbear is not built"
		install -m 0755 "$DBG_DIR/dtt-debug-lab" "$TARGET_DIR/usr/sbin/dtt-debug-lab"
		install -d -m 0700 "$TARGET_DIR/root/.ssh" "$TARGET_DIR/etc/dtt/debug-lab"
		install -m 0600 "$LAB_IN/authorized_keys" "$TARGET_DIR/root/.ssh/authorized_keys"
		install -m 0600 "$LAB_IN/wifi.conf" "$TARGET_DIR/etc/dtt/debug-lab/wifi.conf"
		# The overlay puts services.toml back on every build: appending is not cumulative.
		cat "$DBG_DIR/services-lab.toml" >> "$TARGET_DIR/etc/dtt/services.toml"
		# Our kernel module dtt_i2c_sleep and the script that loads it on request
		# (modules/dtt_i2c_sleep/README.md); nothing loads it at boot. The .ko is prebuilt: it
		# must be made from the source next to it.
		MOD_DIR=$(dirname "$0")/modules/dtt_i2c_sleep
		grep -aq "dtt_src=$(sh "$MOD_DIR/source-id")" "$MOD_DIR/dtt_i2c_sleep.ko" ||
			fail "lab: dtt_i2c_sleep.ko is older than its source (run its build.sh)"
		install -m 0644 "$MOD_DIR/dtt_i2c_sleep.ko" "$TARGET_DIR/usr/lib/dtt_i2c_sleep.ko"
		install -m 0755 "$DBG_DIR/dtt-lab-i2c-sleep" "$TARGET_DIR/usr/sbin/dtt-lab-i2c-sleep"
		# dtt_vstage, which dtt-recorderd loads for `card_io=direct` in /data/recorder
		# (modules/dtt_vstage/README.md).
		MOD_DIR=$(dirname "$0")/modules/dtt_vstage
		grep -aq "dtt_src=$(sh "$MOD_DIR/source-id")" "$MOD_DIR/dtt_vstage.ko" ||
			fail "lab: dtt_vstage.ko is older than its source (run its build.sh)"
		install -m 0644 "$MOD_DIR/dtt_vstage.ko" "$TARGET_DIR/usr/lib/dtt_vstage.ko"
		# recorderd in place of cardv (recorder-services --lab; CAMERA-ISSUES R8: burn-in only in
		# a boot where cardv never ran). recorderd itself comes from the card, not the image.
		if [ "${DTT_LAB_RECORDER:-0}" = 1 ]; then
			install -m 0755 "$DBG_DIR/dtt-lab-recorderd" "$TARGET_DIR/usr/sbin/dtt-lab-recorderd"
			sh "$(dirname "$0")/recorder-services" --lab "$TARGET_DIR/etc/dtt/services.toml" > "$TARGET_DIR/etc/dtt/services.toml.new"
			mv "$TARGET_DIR/etc/dtt/services.toml.new" "$TARGET_DIR/etc/dtt/services.toml"
			grep -q '^name = "recorderd"$' "$TARGET_DIR/etc/dtt/services.toml" &&
				! grep -q '^name = "cardv"$' "$TARGET_DIR/etc/dtt/services.toml" ||
				fail "lab: recorderd did not replace cardv"
			# Lab rule (CAMERA-ISSUES R12): never the card root, which holds the owner's footage.
			grep -q '^SD=/mnt/mmc/dtt-test/' "$TARGET_DIR/usr/sbin/dtt-lab-recorderd" &&
				! grep -q -- '--sd /mnt/mmc ' "$TARGET_DIR/usr/sbin/dtt-lab-recorderd" ||
				fail "lab: recorderd must record under /mnt/mmc/dtt-test/, not the card root"
		else
			rm -f "$TARGET_DIR/usr/sbin/dtt-lab-recorderd"
		fi
		# MI call tracer in cardv from boot (debug-sdlog/dtt-lab-mitrace; CAMERA-ISSUES R7), after
		# cardv-wrapper's bring-up (it loads the SD driver). The library (tools/mitrace) comes from
		# the card, not the image.
		if [ "${DTT_LAB_MI_TRACE:-0}" = 1 ]; then
			install -m 0755 "$DBG_DIR/dtt-lab-mitrace" "$TARGET_DIR/usr/sbin/dtt-lab-mitrace"
			sed -i 's|"--", "/bootconfig/bin/cardv",|"--", "/bin/sh", "/usr/sbin/dtt-lab-mitrace", "/bootconfig/bin/cardv",|' \
				"$TARGET_DIR/etc/dtt/services.toml"
			grep -q '"--", "/bin/sh", "/usr/sbin/dtt-lab-mitrace", "/bootconfig/bin/cardv",' "$TARGET_DIR/etc/dtt/services.toml" ||
				fail "lab: the MI tracer was not added to cardv"
		else
			rm -f "$TARGET_DIR/usr/sbin/dtt-lab-mitrace"
		fi
	fi
else
	# Buildroot never removes files from the target dir: a debug build before
	# this one may have left these behind (the overlay restores inittab).
	rm -f "$TARGET_DIR/usr/sbin/dtt-sdlog" "$TARGET_DIR/etc/dtt/debug-sdlog"
	if grep -q dtt-sdlog "$TARGET_DIR/etc/inittab"; then fail "normal image inittab uses dtt-sdlog"; fi
	for app in SCRIPT:usr/bin/script FSYNC:bin/fsync; do
		if grep -q "^CONFIG_${app%%:*}=y" "$BB_CONFIG"; then fail "normal image busybox has debug applet ${app#*:}"; fi
		rm -f "$TARGET_DIR/${app#*:}"
	done
fi

if [ $LAB = 0 ]; then
	rm -f "$TARGET_DIR/usr/sbin/dtt-lab-recorderd" "$TARGET_DIR/usr/sbin/dtt-lab-mitrace" \
		"$TARGET_DIR/usr/sbin/dtt-lab-i2c-sleep" "$TARGET_DIR/usr/lib/dtt_i2c_sleep.ko" \
		"$TARGET_DIR/usr/lib/dtt_vstage.ko"
	# Of our kernel modules only dtt_flash_cpu is for every image (GPL: os/README.md "Our kernel
	# modules").
	if find "$TARGET_DIR" -name '*.ko' ! -path "$TARGET_DIR/usr/lib/dtt_flash_cpu.ko" | grep -q .; then
		fail "a lab image's kernel module in an image that is not a lab image"
	fi
	if grep -q 'dtt-lab-mitrace' "$TARGET_DIR/etc/dtt/services.toml"; then
		fail "the MI tracer is in an image that is not a lab image"
	fi
	if grep -q '^name = "recorderd"$' "$TARGET_DIR/etc/dtt/services.toml"; then
		fail "recorderd replaces cardv in an image that is not a lab image"
	fi
fi
# dtt_flash_cpu, which rcS loads (modules/dtt_flash_cpu/README.md), and the random seed's tool.
MOD_DIR=$(dirname "$0")/modules/dtt_flash_cpu
grep -aq "dtt_src=$(sh "$MOD_DIR/source-id")" "$MOD_DIR/dtt_flash_cpu.ko" ||
	fail "dtt_flash_cpu.ko is older than its source (run its build.sh)"
install -m 0644 "$MOD_DIR/dtt_flash_cpu.ko" "$TARGET_DIR/usr/lib/dtt_flash_cpu.ko"
[ -e "$TARGET_DIR/usr/sbin/seedrng" ] || fail "busybox has no seedrng (rcS needs it)"

# Nothing loads dtt_i2c_sleep at boot, in lab images neither.
if grep -rq 'i2c.sleep' "$TARGET_DIR"/etc/dtt/services*.toml "$TARGET_DIR"/etc/init.d "$TARGET_DIR"/etc/inittab; then
	fail "something loads dtt_i2c_sleep at boot"
fi
# The card stall on request (recorderd --lab-card-stall) is for bench runs. Two things ask
# for it, both in lab images only: the lab launcher (dtt-lab-recorderd, removed above from
# every other image) and `lab_card_stall=on` in /data/recorder, which dtt-recorderd obeys
# only next to /usr/sbin/dtt-debug-lab (removed in 1b from every other image). No service
# may ask: a client of the shipped recorder's socket could then hold its card writer.
if grep -q -- '--lab-card-stall' "$TARGET_DIR"/etc/dtt/services*.toml; then
	fail "a service asks recorderd for --lab-card-stall (bench runs only)"
fi
# The same for restarts of a camera's chain on a schedule (recorderd --lab-restart-front,
# --lab-restart-rear): each one stops that camera's recording for about a second. Only
# `lab_restart_front=` and `lab_restart_rear=` in /data/recorder ask, and dtt-recorderd obeys
# them only next to /usr/sbin/dtt-debug-lab.
if grep -q -- '--lab-restart' "$TARGET_DIR"/etc/dtt/services*.toml; then
	fail "a service asks recorderd for --lab-restart-front or --lab-restart-rear (bench runs only)"
fi

# 4c. The recorder switch (os/README.md "Recorder switch"; supervisor/README.md): the services
#     file /data/recorder can select, made from the final services.toml (lab services included)
#     with recorderd in place of cardv. Not in a DTT_LAB_RECORDER image, whose services.toml
#     already runs recorderd and has no switch; not without /usr/bin/recorderd (dtt-bins
#     without REQUIRE_ALL; with it, dtt-bins fails first), where the switch then finds no file
#     and keeps cardv.
rm -f "$TARGET_DIR/etc/dtt/services-recorderd.toml"
if grep -q '^\[supervisor\.recorder\]$' "$TARGET_DIR/etc/dtt/services.toml"; then
	if [ -x "$TARGET_DIR/usr/bin/recorderd" ]; then
		sh "$(dirname "$0")/recorder-services" "$TARGET_DIR/etc/dtt/services.toml" \
			> "$TARGET_DIR/etc/dtt/services-recorderd.toml"
		f=$TARGET_DIR/etc/dtt/services-recorderd.toml
		grep -q '^name = "recorderd"$' "$f" && ! grep -q '^name = "cardv"$' "$f" &&
			grep -q '^reboot_on_exit = true$' "$f" && grep -q '"/usr/sbin/dtt-recorderd"' "$f" &&
			grep -q '"/usr/bin/camweb", "-recorderd", "/tmp/recorderd.sock"' "$f" &&
			! grep -q '^\[supervisor\.recorder\]$' "$f" ||
			fail "recorder switch: services-recorderd.toml is not cardv's file with recorderd"
	fi
elif [ "${DTT_LAB_RECORDER:-0}" != 1 ]; then
	fail "services.toml has no [supervisor.recorder] switch"
fi

# 4d. Performance (DECISIONS D20, perf/README.md) in every image, exactly as intended: the GPS
#     mux in cardv's exec (checked on the camera in lab15b to lab17a), perfd on demand and not
#     critical (camweb starts it through the supervisor; it must never reset the board), and
#     camweb pointed at its socket. Checked in services.toml and in the recorder switch's
#     services-recorderd.toml (4c), where recorderd runs the same GPS mux on the UART and serves
#     /tmp/gps.sock itself (recorderd/src/hal/devices.rs start_gps_mux), so perfd's lines are
#     the same and only `after` follows cardv's rename. A file whose recorderd replaced cardv
#     has no cardv line to check. The expected lines are spelled out here on purpose: changing
#     them means changing this check too.
svc_block() { # the lines of service $1 in $SVC, from its name to the next [[service]]
	awk -v n="name = \"$1\"" '$0 == n { p = 1; next } /^\[\[service\]\]/ { p = 0 } p' "$SVC"
}
perf_check() { # $1: a services file
	SVC=$1
	F=${SVC#"$TARGET_DIR"}
	if grep -q '^name = "cardv"$' "$SVC"; then
		[ "$(grep -c '"/usr/bin/cardv-wrapper"' "$SVC")" = 1 ] &&
			grep -qxF '        "/usr/bin/cardv-wrapper", "--gps-mux", "--bringup", "/customer/.vendor/bringup.sh",' "$SVC" ||
			fail "cardv: not the shipping cardv-wrapper line with --gps-mux ($F)"
		svc_block cardv | grep -q -- '"--gps-mux"' || fail "cardv: --gps-mux is not in the cardv service ($F)"
	fi
	[ "$(grep -c '^name = "perfd"$' "$SVC")" = 1 ] || fail "perfd: not exactly one perfd service ($F)"
	PERFD=$(svc_block perfd)
	echo "$PERFD" | grep -qxF 'exec = ["/usr/bin/perfd", "run", "--socket", "/tmp/perfd.sock", "--socket-mode", "660",' &&
		echo "$PERFD" | grep -qxF '        "--socket-group", "dtt-ctl", "--sidecars", "off", "--idle-exit-s", "120"]' &&
		echo "$PERFD" | grep -qxF 'on_demand = true' &&
		echo "$PERFD" | grep -qxF 'restart = "on-failure"' ||
		fail "perfd: not the shipping on-demand perfd service ($F)"
	if echo "$PERFD" | grep -qE '^(critical|boot_if_file|wait_for_file|reboot_on_exit) '; then
		fail "perfd: must be on demand and not critical ($F)"
	fi
	svc_block camweb | grep -qxF '        "-perfd-socket", "/tmp/perfd.sock", "-perfd-on-demand"]' ||
		fail "camweb: not pointed at perfd's socket on demand ($F)"
	grep -q '^camweb = \[.*"start:perfd"' "$SVC" || fail "camweb: no start:perfd control rule ($F)"
}
perf_check "$TARGET_DIR/etc/dtt/services.toml"
if [ -e "$TARGET_DIR/etc/dtt/services-recorderd.toml" ]; then
	perf_check "$TARGET_DIR/etc/dtt/services-recorderd.toml"
	svc_block perfd | grep -qxF 'after = ["recorderd"]' ||
		fail "perfd: not after recorderd (services-recorderd.toml)"
fi
if [ -e "$TARGET_DIR/usr/bin/dtt" ]; then
	[ -L "$TARGET_DIR/usr/bin/perfd" ] && [ "$(readlink "$TARGET_DIR/usr/bin/perfd")" = dtt ] ||
		fail "perfd: /usr/bin/perfd is not the dtt applet link"
fi

# 5. Release identity read by dtt-updater (current version and counter).
mkdir -p "$TARGET_DIR/etc/dtt"
cat > "$TARGET_DIR/etc/dtt/release.json" <<JSON
{"product": "dtt-os-a800s", "version": "${DTT_RELEASE_VERSION:-0.0.0-dev}", "counter": ${DTT_RELEASE_COUNTER:-0}}
JSON
