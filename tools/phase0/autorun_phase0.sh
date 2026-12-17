#!/bin/sh
# Phase 0 launcher for the 350d custom firmware. Copy to the SD card root,
# with phase0.sh in /mnt/mmc/phase0/. Optional: /mnt/mmc/phase0/run.txt holds
# the arguments for phase0.sh on one line (default: backup), e.g. "all 20".
#
# The 350d boot script (/bootconfig/bin/check_for_mmc.sh) *sources* every
# /mnt/mmc/autorun_*.sh in one background shell, in name order. So this file
# must not call exit, must not set shell options, and must return quickly.
# It moves itself to /mnt/mmc/Autorun_completed/ so it runs once only
# (autorun also fires after waking from parking mode). Copy it back to rerun.

P0_DIR=/mnt/mmc/phase0
P0_ARGS=backup
if [ -r "$P0_DIR/run.txt" ]; then
	P0_ARGS=$(tr -d '\r' <"$P0_DIR/run.txt" | head -n 1)
	[ -n "$P0_ARGS" ] || P0_ARGS=backup
fi
mkdir -p /mnt/mmc/Autorun_completed
mv /mnt/mmc/autorun_phase0.sh /mnt/mmc/Autorun_completed/autorun_phase0.sh
# shellcheck disable=SC2086 # P0_ARGS is split into words on purpose
(sh "$P0_DIR/phase0.sh" $P0_ARGS >"$P0_DIR/last_run.txt" 2>&1 </dev/null &)
