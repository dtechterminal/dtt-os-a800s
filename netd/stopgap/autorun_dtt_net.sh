#!/bin/sh
# DTT netd stopgap for the stock A800S firmware with the 350d autorun (PLAN §11 S1, S2).
# DISABLED unless the card holds /mnt/mmc/dtt-net/ENABLE. Runs at every power-up.
#
# Card layout:
#   /autorun_dtt_net.sh        this file
#   /dtt-net/netd              static ARMv7 binary (netd/build.sh)
#   /dtt-net/ENABLE            create it to enable; optional lines "s1=off" / "s2=off"
#   /dtt-net/ROTATE            optional: new hotspot passphrase at the next power-up
#   /dtt-net/bin/              optional: static iptables-restore and iptables-save (S1 only)
#   /dtt-net/stopgap.log       what was done or skipped, and why (never the passphrase)
#
# What it does (details and Phase 0 dependencies: netd/README.md "Phase 1 stopgap"):
#   S2: writes a per-camera passphrase as wifi_ap_pass in /mnt/mmc/config.txt (350d reads it
#       at boot; effective from the next power-up). Only on the known 350d builds.
#   S1: if the kernel has netfilter and iptables tools exist, drops everything on wlan0
#       except camweb (tcp 8080) and DHCP, until power-off. Skipped otherwise.
# On any doubt it changes nothing and says why in the log.
#
# The 350d boot script (/bootconfig/bin/check_for_mmc.sh) *sources* every
# /mnt/mmc/autorun_*.sh in one shell, in name order. So this file never calls exit, sets no
# shell options, returns at once (the work runs in the background) and prefixes its variables.

DTTNET_SD=${DTTNET_SD:-/mnt/mmc}
DTTNET_DIR=$DTTNET_SD/dtt-net
DTTNET_BIN=${DTTNET_TMP:-/tmp}/dtt-netd
# Autorun fires again after waking from parking mode; the stopgap is idempotent, but one run
# at a time is enough.
if [ -f "$DTTNET_DIR/ENABLE" ] && [ -f "$DTTNET_DIR/netd" ] && ! pidof dtt-netd >/dev/null 2>&1; then
	# Run from RAM: the card is FAT (no exec bit) and may be unmounted for USB-disk mode.
	if cp "$DTTNET_DIR/netd" "$DTTNET_BIN" && chmod 755 "$DTTNET_BIN"; then
		("$DTTNET_BIN" stopgap --sd "$DTTNET_SD" --log "$DTTNET_DIR/stopgap.log" >/dev/null 2>&1 </dev/null &)
	fi
fi
