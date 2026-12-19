#!/bin/sh
# perf/camera/high-rate-standalone.sh: the >10 Hz check on an image whose cardv-wrapper has the old
# mux (lab15b), with cardv stopped. Run on the camera with /tmp/perfd and
# /tmp/high-rate-check.sh copied over, AFTER `dtt-supervisor ctl stop cardv` (stop only, never
# restart cardv in the same boot: CAMERA-ISSUES R4). Ends by putting the chip back; the reboot
# that brings cardv back (`dtt-supervisor ctl reboot`, no FW_*.bin on the card) is the caller's.
#
# Time limit: cardv is a critical service and the supervisor stops feeding the watchdog after it
# has been down 300 s (critical_down_reset_s), so stop -> reboot must stay well under that. This
# script waits at most 30 s for cardv to go and runs the mux for at most 120 s.
set -u
P=/tmp/perfd
# 1. cardv and cardv-wrapper gone, /dev/ttyS3 the plain UART again.
i=0
while pidof cardv >/dev/null || pidof cardv-wrapper >/dev/null || [ -L /dev/ttyS3 ] || [ -e /dev/dtt-gps-uart ]; do
	i=$((i + 1))
	if [ $i -gt 30 ]; then
		echo "cardv or its mux still there after 30 s:"; ls -l /dev/ttyS3 /dev/dtt-gps-uart 2>&1; pidof cardv cardv-wrapper
		exit 1
	fi
	sleep 1
done
ls -l /dev/ttyS3
echo "soc TEMP_R: $(tr '\n' ' ' < /sys/devices/virtual/mstar/msys/TEMP_R 2>/dev/null)"
# 2. A mux of our own (chip to 115200 baud the way cardv does it).
"$P" mux --seconds 120 &
M=$!
i=0
while [ ! -S /tmp/gps.sock ]; do
	i=$((i + 1))
	[ $i -gt 50 ] && { echo "no /tmp/gps.sock"; kill $M 2>/dev/null; exit 1; }
	usleep 100000
done
# 3. The check (about a minute).
sh /tmp/high-rate-check.sh
# 4. Put back (the mux sends 2 Hz, cardv's sentence set and the chip's mode on SIGTERM) and tidy.
kill $M
wait $M
echo "mux exit: $?"
ls -l /dev/ttyS3
rm -f /tmp/perfd /tmp/high-rate-check.sh /tmp/high-rate-standalone.sh
ls /mnt/mmc | grep -i '^fw_.*\.bin$' && echo "FW_*.bin ON THE CARD: do not reboot before renaming it"
echo "done: now dtt-supervisor ctl reboot"
