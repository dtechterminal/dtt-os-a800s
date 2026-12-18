#!/bin/sh
# One-shot launcher for the 350d firmware's SD autorun (see tools/bench/README.md). Copy to the
# SD card root, with the bench/ folder next to it. The 350d boot script *sources* every
# /mnt/mmc/autorun_*.sh in one shell, so this file must not call exit or set shell options, and
# returns at once. It moves itself to /mnt/mmc/Autorun_completed/ so it runs once only.
mkdir -p /mnt/mmc/Autorun_completed
mv /mnt/mmc/autorun_bench.sh /mnt/mmc/Autorun_completed/autorun_bench.sh
# Start after the recorder and Wi-Fi are up, so the numbers include the normal recording load.
(sh -c 'sleep 60; sh /mnt/mmc/bench/bench.sh' >/mnt/mmc/bench/last_run.txt 2>&1 </dev/null &)
