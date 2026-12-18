#!/bin/sh
# Phase 0 raw-flash pull launcher. Copy to the SD card root, with rawpull.sh
# in /mnt/mmc/rawpull/.
#
# The boot script (/bootconfig/bin/check_for_mmc.sh) *sources* every
# /mnt/mmc/autorun_*.sh in one background shell, in name order. So this file
# must not call exit, must not set shell options, and must return quickly.
# It moves itself to /mnt/mmc/Autorun_completed/ so it runs once only
# (autorun also fires after waking from parking mode). Copy it back to rerun.

mkdir -p /mnt/mmc/Autorun_completed
mv /mnt/mmc/autorun_rawpull.sh /mnt/mmc/Autorun_completed/autorun_rawpull.sh
(sh /mnt/mmc/rawpull/rawpull.sh >/mnt/mmc/rawpull/log.txt 2>&1 </dev/null &)
