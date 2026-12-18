#!/bin/sh
# DTT OS CPU benchmark on the camera (tools/bench/README.md). Read-only: it runs the bench
# binaries from /tmp (RAM) and reads /proc and /sys. It writes only its report under
# /mnt/mmc/bench/out/ and its copies in /tmp, which it removes. No flash, no recorder control.
B_DIR=/mnt/mmc/bench
B_OUT="$B_DIR/out"
mkdir -p "$B_OUT"
B_REPORT="$B_OUT/bench-$(date +%Y%m%d-%H%M%S).txt"
{
	echo "== dtt-bench report $(date)"
	uname -a
	echo "== /proc/cpuinfo"; cat /proc/cpuinfo
	echo "== cpufreq"
	for f in scaling_governor scaling_cur_freq scaling_min_freq scaling_max_freq scaling_available_frequencies cpuinfo_max_freq; do
		[ -r "/sys/devices/system/cpu/cpu0/cpufreq/$f" ] && echo "$f: $(cat /sys/devices/system/cpu/cpu0/cpufreq/$f)"
	done
	echo "== load before"; cat /proc/loadavg
	echo "== processes"; top -b -n 1 2>/dev/null | head -n 15
	B_FEAT=$(grep -m 1 '^Features' /proc/cpuinfo)
	B_NEON=no
	case "$B_FEAT" in *neon*) case "$B_FEAT" in *vfpv4*) case "$B_FEAT" in *idiva*) case "$B_FEAT" in *vfpd32*) B_NEON=yes ;; esac ;; esac ;; esac ;; esac
	echo "== NEON variant allowed (neon vfpv4 idiva vfpd32 in Features): $B_NEON"
	for B_V in z o3 o3-a7; do
		if [ "$B_V" = o3-a7 ] && [ "$B_NEON" != yes ]; then
			echo "== skipped dtt-bench-$B_V (CPU features missing)"
			continue
		fi
		if cp "$B_DIR/dtt-bench-$B_V" "/tmp/dtt-bench-$B_V" && chmod 755 "/tmp/dtt-bench-$B_V"; then
			echo "== dtt-bench-$B_V"
			[ "$B_V" = z ] && "/tmp/dtt-bench-$B_V" info
			"/tmp/dtt-bench-$B_V" run
			echo "exit status $?"
			rm -f "/tmp/dtt-bench-$B_V"
		else
			echo "== dtt-bench-$B_V: missing"
		fi
	done
	echo "== load after"; cat /proc/loadavg
	echo "== temperature (if readable)"; cat /sys/devices/virtual/mstar/msys/TEMP_R 2>/dev/null
	echo "== done $(date)"
} >"$B_REPORT" 2>&1
echo "report: $B_REPORT"
