#!/bin/sh
# DTT OS camera test kit: camweb on the stock A800S firmware with the 350d autorun
# (tools/testkit/README.md; the owner's guide is README-DTT-TEST-KIT.md on the card).
# Runs at every power-up and never moves itself.
#
# Card layout:
#   /autorun_dtt_camweb.sh     this file
#   /dtt-kit/camweb            static ARMv7 binary, copied to /tmp/camweb and run from RAM
#   /dtt-kit/en.dttvoice       the built-in English voice pack (API §10.6)
#   /dtt-kit/data/             camweb's keys and paired phones (made at the first start)
#   /dtt-kit/logs/             launcher.log and camweb.log, two older copies of each (.1, .2)
#   /dtt-kit/DISABLE           optional: create it to keep camweb from starting
#
# It writes only to /tmp (RAM) and to /dtt-kit/ on the card. It writes no flash and changes
# no camera setting, and camweb offers no endpoint that would: it runs with
# -features events,live,files,gps,time,clients,voice, so `settings` and `actions` (nvconf
# writes, factory reset, format, record/photo) answer 501 not_supported.
#
# The 350d boot script (/bootconfig/bin/check_for_mmc.sh) *sources* every
# /mnt/mmc/autorun_*.sh in one shell, in name order, with stdout on the card. So this file
# never calls exit, sets no shell options, defines no functions, prefixes its variables with
# DTTKIT_, and returns at once: the work runs in a background subshell whose stdin, stdout,
# stderr and working directory are off the card, so nothing it leaves running keeps the card
# busy (USB-disk mode and formatting need to unmount it).

DTTKIT_SD=${DTTKIT_SD:-/mnt/mmc}
DTTKIT_TMP=${DTTKIT_TMP:-/tmp}
DTTKIT_DIR=$DTTKIT_SD/dtt-kit
DTTKIT_LOGS=$DTTKIT_DIR/logs
DTTKIT_BIN=$DTTKIT_TMP/camweb
DTTKIT_FEATURES=events,live,files,gps,time,clients,voice

if [ -f "$DTTKIT_DIR/camweb" ] && ! pidof camweb >/dev/null 2>&1; then
	mkdir -p "$DTTKIT_LOGS"
	# Keep the logs of the two previous power-ups.
	for DTTKIT_F in launcher.log camweb.log; do
		[ -f "$DTTKIT_LOGS/$DTTKIT_F.1" ] && mv -f "$DTTKIT_LOGS/$DTTKIT_F.1" "$DTTKIT_LOGS/$DTTKIT_F.2"
		[ -f "$DTTKIT_LOGS/$DTTKIT_F" ] && mv -f "$DTTKIT_LOGS/$DTTKIT_F" "$DTTKIT_LOGS/$DTTKIT_F.1"
	done
	DTTKIT_LOG=$DTTKIT_LOGS/launcher.log
	echo "$(date '+%Y-%m-%d %H:%M:%S') dtt-kit: power-up (camera clock; may be wrong until the app sets it)" >>"$DTTKIT_LOG"
	if [ -f "$DTTKIT_DIR/DISABLE" ]; then
		echo "dtt-kit: dtt-kit/DISABLE exists: camweb not started" >>"$DTTKIT_LOG"
	elif [ -f "$DTTKIT_SD/autorun_phase0.sh" ]; then
		# The Phase 0 measurements must be stock (docs/PHASE0.md step 2).
		echo "dtt-kit: autorun_phase0.sh is on the card (Phase 0 run): camweb not started" >>"$DTTKIT_LOG"
	elif [ -f "$DTTKIT_SD/autorun_camweb.sh" ]; then
		# An older camweb install starts its own copy with every Phase 1 feature (settings
		# writes included). Two copies would fight over port 8080.
		echo "dtt-kit: an older autorun_camweb.sh is on the card: remove it; camweb not started by the kit" >>"$DTTKIT_LOG"
	elif cp "$DTTKIT_DIR/camweb" "$DTTKIT_BIN" && chmod 755 "$DTTKIT_BIN"; then
		echo "dtt-kit: camweb copied to $DTTKIT_BIN; starting in the background" >>"$DTTKIT_LOG"
		(
			cd /
			umask 077
			DTTKIT_RAMLOG=$DTTKIT_TMP/dtt-kit-camweb.log
			DTTKIT_PSK=$DTTKIT_TMP/dtt-kit-hotspot-psk
			DTTKIT_HOSTAPD=${DTTKIT_HOSTAPD:-/tmp/hostapd.conf}
			sleep "${DTTKIT_DELAY:-8}" # let cardv, the RTSP server and Wi-Fi come up
			# The pairing QR code must carry the hotspot as it runs. 350d's ApkAp.sh writes
			# /tmp/hostapd.conf at each AP start; wait up to 60 s for it. Without it (home
			# Wi-Fi mode, or a slow start) camweb reads the stock settings instead.
			DTTKIT_I=0
			while [ ! -f "$DTTKIT_HOSTAPD" ] && [ "$DTTKIT_I" -lt "${DTTKIT_AP_WAIT:-30}" ]; do
				sleep 2
				DTTKIT_I=$((DTTKIT_I + 1))
			done
			set -- -listen :8080 -sd "$DTTKIT_SD" -data "$DTTKIT_DIR/data" -log "$DTTKIT_RAMLOG" \
				-voice-builtin "$DTTKIT_DIR/en.dttvoice" -features "$DTTKIT_FEATURES"
			if [ -f "$DTTKIT_HOSTAPD" ]; then
				DTTKIT_SSID=$(sed -n 's/^ssid=//p' "$DTTKIT_HOSTAPD" | head -n 1)
				# The passphrase goes to camweb in a 0600 file in RAM, never on its command
				# line (ps) or on the card.
				sed -n 's/^wpa_passphrase=//p' "$DTTKIT_HOSTAPD" | head -n 1 >"$DTTKIT_PSK"
				if [ -n "$DTTKIT_SSID" ] && [ -s "$DTTKIT_PSK" ]; then
					set -- "$@" -hotspot-ssid "$DTTKIT_SSID" -hotspot-passphrase-file "$DTTKIT_PSK"
					echo "dtt-kit: hotspot details from $DTTKIT_HOSTAPD (SSID $DTTKIT_SSID)" >>"$DTTKIT_LOG"
				fi
			else
				echo "dtt-kit: no $DTTKIT_HOSTAPD (hotspot not up?): camweb reads the stock settings" >>"$DTTKIT_LOG"
			fi
			: >"$DTTKIT_RAMLOG"
			"$DTTKIT_BIN" "$@" >>"$DTTKIT_RAMLOG" 2>&1 &
			DTTKIT_PID=$!
			echo "dtt-kit: camweb started (pid $DTTKIT_PID, features $DTTKIT_FEATURES)" >>"$DTTKIT_LOG"
			# camweb logs to RAM; its new lines are appended to the card every 15 s, so no file
			# on the card stays open. The RAM copy is emptied once it passes 1 MiB (2 MiB if
			# the card cannot be written), and the card copy stops growing at 4 MiB for this
			# power-up.
			DTTKIT_DONE=0
			while :; do
				DTTKIT_ALIVE=0
				kill -0 "$DTTKIT_PID" 2>/dev/null && DTTKIT_ALIVE=1
				DTTKIT_N=$(($(wc -c <"$DTTKIT_RAMLOG" 2>/dev/null || echo 0)))
				if [ "$DTTKIT_N" -gt "$DTTKIT_DONE" ]; then
					DTTKIT_C=$(($(wc -c <"$DTTKIT_LOGS/camweb.log" 2>/dev/null || echo 0)))
					if [ "$DTTKIT_C" -lt 4194304 ]; then
						tail -c +$((DTTKIT_DONE + 1)) "$DTTKIT_RAMLOG" >>"$DTTKIT_LOGS/camweb.log" 2>/dev/null &&
							DTTKIT_DONE=$DTTKIT_N
					else
						DTTKIT_DONE=$DTTKIT_N
					fi
				fi
				if [ "$DTTKIT_DONE" -gt 1048576 ] || [ "$DTTKIT_N" -gt 2097152 ]; then
					: >"$DTTKIT_RAMLOG"
					DTTKIT_DONE=0
				fi
				[ "$DTTKIT_ALIVE" = 1 ] || break
				sleep 15
			done
			wait "$DTTKIT_PID"
			echo "$(date '+%Y-%m-%d %H:%M:%S') dtt-kit: camweb exited (status $?); see camweb.log. Not restarted until the next power-up." >>"$DTTKIT_LOG"
		) </dev/null >/dev/null 2>&1 &
	else
		echo "dtt-kit: could not copy camweb to $DTTKIT_BIN" >>"$DTTKIT_LOG"
	fi
fi
