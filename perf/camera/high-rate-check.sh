#!/bin/sh
# perf/camera/high-rate-check.sh: does the GPS chip go past 10 Hz in GPS-only mode? Runs on the
# camera (lab image with the GPS mux; /tmp/perfd copied over), bench or car. About 1 minute.
#
# Each step is 10 s of `perfd gps`: the rmc column is the chip's epochs a second, with or without
# a fix; bytes is the line load (115200 baud carries about 11,500 bytes/s); the `mux:` line at the
# end of each step is the mux's status (measured_hz, profile, what cardv got and lost).
# Volatile settings only: no $PCAS00, ever. perfd's lease ends with each step, and the mux puts
# back 2 Hz, cardv's sentence set and the constellation mode. Never restarts cardv.
set -u
P=${PERFD:-/tmp/perfd}
gpslog() { ls -l /mnt/mmc/GPSData*.txt 2>/dev/null | tail -1; }
step() {
	echo "== $*"
	"$P" gps --seconds 10 "$@" 2>&1 | grep -v '^{"ok":true}$'
}
echo "== start $(date -u)"; gpslog
step --pcas PCAS06,2               # the mode before: expect MO=GB
step --rate 10                     # baseline: chip's mode (GPS + BeiDou), 10 Hz
step --rate 10 --mode gps          # GPS only, 10 Hz
step --rate 20                     # high-rate profile: GPS only, $PCAS02,50
step --rate 25                     # high-rate profile: GPS only, $PCAS02,40
gpslog                             # cardv's log kept growing through all of it?
sleep 3
step --pcas PCAS06,2               # put back: expect 2 Hz (rmc 2) and MO=GB
echo "== end $(date -u)"
