#!/bin/sh
# camweb autostart for the 350d custom firmware (runs at every power-up).
# Keep this file in the SD card root together with the camweb/ folder.
# Do NOT move it to Autorun_completed: it has to run on every boot.

SRC=/mnt/mmc/camweb/camweb
BIN=/tmp/camweb

# Already running (autorun fires again after waking from parking mode).
if pidof camweb >/dev/null 2>&1; then
	exit 0
fi

# Run from RAM so formatting the card or USB-disk mode can't pull the binary away.
cp "$SRC" "$BIN" && chmod 755 "$BIN" || exit 1

(
	sleep 8 # let cardv, the RTSP server and Wi-Fi come up
	exec "$BIN" -listen :8080 -sd /mnt/mmc -log /tmp/camweb.log
) </dev/null >/dev/null 2>&1 &
exit 0
