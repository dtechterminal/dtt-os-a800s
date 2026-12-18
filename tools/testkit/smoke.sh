#!/bin/sh
# Smoke test of the built SD-card kit (tools/testkit/README.md), in an emulated linux/arm/v7
# Docker container with no network:
#
#   tools/testkit/smoke.sh                                  # alpine busybox ash
#   DTT_CAMERA_ROOTFS=/path/to/350d/rootfs tools/testkit/smoke.sh
#
# With DTT_CAMERA_ROOTFS (a rootfs you extracted from your own 350d FW_DR2800.bin, outside the
# repo) the container *is* that rootfs: the camera's busybox 1.20.2 and its own
# /bootconfig/bin/check_for_mmc.sh source the kit's autorun files, exactly as at power-up. The
# image made from it is local, named dtt-testkit-camroot:local, and removed at the end.
#
# A copy of out/camera-test-kit/sd-card is mounted at /mnt/mmc. Checks: the autorun files
# return to the hook; camweb starts once (not again on a second run), from RAM, in real mode,
# with the kit's features and the hotspot details from /tmp/hostapd.conf; its data and logs
# land in dtt-kit/ on the card and nowhere else; the passphrase is never written to the card;
# the launcher logs camweb's exit; the container's own filesystem is unchanged; and with
# autorun_phase0.sh on the card camweb is not started.
set -eu
cd "$(dirname "$0")/../.."
REPO=$(pwd)
KIT=${1:-$REPO/out/camera-test-kit/sd-card}
[ -f "$KIT/autorun_dtt_camweb.sh" ] || {
	echo "smoke: no kit at $KIT (run tools/testkit/build.sh)" >&2
	exit 2
}
docker info >/dev/null 2>&1 || {
	echo "smoke: Docker is not running" >&2
	exit 2
}
WORK=$(mktemp -d "${TMPDIR:-/tmp}/dtt-smoke.XXXXXX")
IMAGE=alpine:3.20
CLEAN_IMAGE=
cleanup() {
	docker rm -f dtt-testkit-smoke >/dev/null 2>&1 || true
	[ -n "$CLEAN_IMAGE" ] && docker image rm -f "$CLEAN_IMAGE" >/dev/null 2>&1
	rm -rf "$WORK"
}
trap cleanup EXIT
if [ -n "${DTT_CAMERA_ROOTFS:-}" ]; then
	[ -x "$DTT_CAMERA_ROOTFS/bin/busybox" ] && [ -f "$DTT_CAMERA_ROOTFS/bootconfig/bin/check_for_mmc.sh" ] || {
		echo "smoke: $DTT_CAMERA_ROOTFS is not a 350d rootfs (bin/busybox, bootconfig/bin/check_for_mmc.sh)" >&2
		exit 2
	}
	IMAGE=dtt-testkit-camroot:local
	CLEAN_IMAGE=$IMAGE
	tar -C "$DTT_CAMERA_ROOTFS" -cf - . | docker import --platform linux/arm/v7 - "$IMAGE" >/dev/null
	echo "smoke: camera rootfs from $DTT_CAMERA_ROOTFS"
else
	echo "smoke: alpine busybox (set DTT_CAMERA_ROOTFS for the camera's own busybox and hook)"
fi

fail() {
	echo "smoke: FAIL: $*" >&2
	exit 1
}
PSK=smoke-pass-Qx7
# One boot of the camera: the 350d hook (or the same loop) sources every autorun file. Then
# a second run of the hook (350d runs it again after parking mode), then camweb is stopped.
# shellcheck disable=SC2016 # the script text is for the container's shell
BOOT='
printf "ssid=DTT-SMOKE\nwpa_passphrase='$PSK'\n" >/tmp/hostapd.conf
export DTTKIT_DELAY=1
hook() {
	if [ -f /bootconfig/bin/check_for_mmc.sh ]; then
		. /bootconfig/bin/check_for_mmc.sh >/dev/null
	else
		for f in /mnt/mmc/autorun_*.sh; do [ -f "$f" ] && . "$f" >/mnt/mmc/autorun_debug.txt; done
	fi
}
hook
echo "HOOK-RETURNED"
sleep 8
echo "HELLO $(wget -q -O - http://127.0.0.1:8080/api/v1/hello)"
echo "VOICE $(wget -q -O - http://127.0.0.1:8080/api/v1/voice 2>&1 | head -c 200)"
echo "CTL $(/tmp/camweb -ctl status)"
echo "PIDS1 $(pidof camweb)"
hook
sleep 3
echo "PIDS2 $(pidof camweb)"
ls -l /tmp/dtt-kit-hotspot-psk
sleep 16
kill $(pidof camweb)
sleep 18
echo "PIDS3 [$(pidof camweb)]"
'

run_boot() { # $1 = card dir, $2 = output file
	docker run --name dtt-testkit-smoke --platform linux/arm/v7 --network none --tmpfs /tmp:exec,mode=1777 \
		-v "$1:/mnt/mmc" "$IMAGE" /bin/sh -c "$BOOT" >"$2" 2>&1 || {
		cat "$2" >&2
		fail "container failed"
	}
}

# Boot 1: the kit as built.
mkdir -p "$WORK/card"
cp -R "$KIT/." "$WORK/card/"
run_boot "$WORK/card" "$WORK/out1"
cat "$WORK/out1"
grep -q '^HOOK-RETURNED$' "$WORK/out1" || fail "the hook did not get control back"
grep -q '"features":\["events","live","files","gps","time","clients","voice"\]' "$WORK/out1" ||
	fail "hello.features is not the kit's list"
grep -q '"ssid":"DTT-SMOKE"' "$WORK/out1" || fail "camweb did not take the SSID from /tmp/hostapd.conf"
p1=$(sed -n 's/^PIDS1 //p' "$WORK/out1")
p2=$(sed -n 's/^PIDS2 //p' "$WORK/out1")
[ -n "$p1" ] && [ "$p1" = "$p2" ] && [ "$(echo "$p1" | wc -w | tr -d ' ')" = 1 ] ||
	fail "camweb not running exactly once (first $p1, after the second hook $p2)"
grep -q '^PIDS3 \[\]$' "$WORK/out1" || fail "camweb still running after kill"
grep -q -- '-rw------- .*dtt-kit-hotspot-psk' "$WORK/out1" || fail "the passphrase file in RAM is not 0600"
# Not changes made by the kit: the mount points Docker creates, and the CA certificate some
# Docker runtimes (OrbStack) add to every container. A parent directory is ignored only as
# its own entry; any other file under it still fails the check.
docker diff dtt-testkit-smoke |
	grep -vE '^[AC] /(mnt|mnt/mmc|tmp|etc|etc/ssl|etc/ssl/certs|usr|usr/local|usr/local/share)$' |
	grep -vE '^[AC] /(etc/ssl/certs/(ca-certificates\.crt|orbstack-root\.crt)|usr/local/share/ca-certificates(/orbstack-root\.crt)?)$' \
		>"$WORK/diff" || true
docker rm dtt-testkit-smoke >/dev/null
[ ! -s "$WORK/diff" ] || {
	cat "$WORK/diff" >&2
	fail "the container filesystem changed outside /tmp and the card"
}
L=$WORK/card/dtt-kit/logs
for want in "camweb started" "hotspot details from /tmp/hostapd.conf (SSID DTT-SMOKE)" "camweb exited"; do
	grep -qF "$want" "$L/launcher.log" || fail "launcher.log lacks: $want"
done
grep -q "features: events,live,files,gps,time,clients,voice)" "$L/camweb.log" ||
	fail "camweb.log has no start line with the kit's features"
[ -f "$WORK/card/dtt-kit/data/device.json" ] || fail "no dtt-kit/data/device.json on the card"
if grep -rqF "$PSK" "$WORK/card"; then fail "the hotspot passphrase was written to the card"; fi
new=$(cd "$WORK/card" && find . -type f | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r f; do
	[ -f "$KIT/$f" ] || echo "$f"
done | grep -v '^dtt-kit/' | grep -v '^autorun_debug\.txt$' || true)
[ -z "$new" ] || fail "files written outside dtt-kit/: $new"
echo "smoke: boot 1 ok (launcher.log below)"
cat "$L/launcher.log"

# Boot 2: a Phase 0 card (autorun_phase0.sh in the root): camweb must not start.
mkdir -p "$WORK/card0"
cp -R "$KIT/." "$WORK/card0/"
printf '#!/bin/sh\n# stand-in for tools/phase0/autorun_phase0.sh\ntrue\n' >"$WORK/card0/autorun_phase0.sh"
run_boot "$WORK/card0" "$WORK/out2"
docker rm dtt-testkit-smoke >/dev/null
grep -q '^PIDS1 $' "$WORK/out2" || fail "camweb started on a Phase 0 card"
grep -q "autorun_phase0.sh is on the card" "$WORK/card0/dtt-kit/logs/launcher.log" ||
	fail "launcher.log does not say why it did not start"
echo "smoke: boot 2 ok (Phase 0 card: camweb not started)"
echo "smoke: PASS"
