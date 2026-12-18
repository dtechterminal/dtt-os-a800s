#!/bin/sh
# Phase 0, the rest of the backup: serve raw flash reads over the camera's
# Wi-Fi so the host does the hashing. The camera only reads and sends.
#
# Nothing here opens a flash device for writing: every device is the input
# of dd, and output goes to the TCP socket (stdout). The only
# files written are in $RP_DIR on the SD card (this log, pids, stop flag).
#
# Each port sends one thing per connection, then closes. Connect twice to
# read twice. One connection at a time per port (-c 1), at nice 19.
#
# No nanddump: busybox 1.20.2 nanddump sends 0xFF without end after a bad
# block (seen on mtd12 PEB 65, 18 Dec 2026). dd with noerror,sync is right.
#
#   9011  /dev/mtd11  customer squashfs, 65011712 bytes        dd
#   9012  /dev/mtd12  UBI, 42074112 bytes; unreadable pages     dd conv=noerror,sync
#                     are sent as zeros so offsets stay right
#   9100  /dev/ubi0_0 edog volume                               dd
#   9101  /dev/ubi0_1 miservice volume (/config)                dd
#   9099  stop now (connecting is enough)
#
# The servers stop by themselves after RP_MINUTES (default 60).
# For tests on a host: RP_ROOT prefixes the device paths, RP_DIR moves the
# log folder, RP_MINUTES shortens the run.

RP_ROOT=${RP_ROOT:-}
RP_DIR=${RP_DIR:-/mnt/mmc/rawpull}
RP_MINUTES=${RP_MINUTES:-60}
BB=${RP_BUSYBOX:-/bin/busybox}

stamp() { echo "$(date +%T) $*"; }

stats() {
	for m in 11 12; do
		s=/sys/class/mtd/mtd$m
		echo "  mtd$m ecc_failures=$(cat $s/ecc_failures 2>/dev/null) corrected_bits=$(cat $s/corrected_bits 2>/dev/null) bad_blocks=$(cat $s/bad_blocks 2>/dev/null)"
	done
	echo "  loadavg $(cat /proc/loadavg 2>/dev/null)"
	grep -E '^(MemFree|Cached):' /proc/meminfo 2>/dev/null | tr -s ' ' | sed 's/^/  /'
}

serve() {
	port=$1
	shift
	"$BB" tcpsvd -v -c 1 0 "$port" "$BB" nice -n 19 "$@" &
	echo $! >>"$RP_DIR/pids"
	stamp "port $port: $*"
}

mkdir -p "$RP_DIR"
rm -f "$RP_DIR/pids" "$RP_DIR/stop"
stamp "rawpull start, ${RP_MINUTES} min"
stats

serve 9011 "$BB" dd if="$RP_ROOT/dev/mtd11" bs=131072
serve 9012 "$BB" dd if="$RP_ROOT/dev/mtd12" bs=131072 conv=noerror,sync
serve 9100 "$BB" dd if="$RP_ROOT/dev/ubi0_0" bs=126976
serve 9101 "$BB" dd if="$RP_ROOT/dev/ubi0_1" bs=126976
"$BB" tcpsvd -c 1 0 9099 "$BB" touch "$RP_DIR/stop" &
echo $! >>"$RP_DIR/pids"

rp_end=$(($("$BB" date +%s) + RP_MINUTES * 60))
while [ ! -e "$RP_DIR/stop" ] && [ "$("$BB" date +%s)" -lt "$rp_end" ]; do
	"$BB" sleep 60
	stamp tick
	stats
done

if [ -e "$RP_DIR/stop" ]; then stamp "stop requested"; else stamp "time is up"; fi
while read -r p; do kill "$p" 2>/dev/null; done <"$RP_DIR/pids"
stats
stamp "rawpull done"
sync
