#!/bin/sh
# camweb autostart for the 350d custom firmware (runs at every power-up).
# Keep this file in the SD card root together with the camweb/ folder.
# Do NOT move it to Autorun_completed: it has to run on every boot.
#
# The 350d boot script (/bootconfig/bin/check_for_mmc.sh) *sources* every
# /mnt/mmc/autorun_*.sh in one shell, in name order. So this file must never
# call exit (that would stop every autorun file after it), must not set shell
# options, and keeps its variables prefixed to avoid clashing with other files.

CAMWEB_SRC=/mnt/mmc/camweb/camweb
CAMWEB_BIN=/tmp/camweb

# Already running (autorun fires again after waking from parking mode): do nothing.
if ! pidof camweb >/dev/null 2>&1; then
	# Run from RAM so formatting the card or USB-disk mode can't pull the binary away.
	if cp "$CAMWEB_SRC" "$CAMWEB_BIN" && chmod 755 "$CAMWEB_BIN"; then
		(
			sleep 8 # let cardv, the RTSP server and Wi-Fi come up
			exec "$CAMWEB_BIN" -listen :8080 -sd /mnt/mmc -log /tmp/camweb.log
		) </dev/null >/dev/null 2>&1 &
	fi
fi
