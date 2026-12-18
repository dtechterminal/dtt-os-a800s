#!/bin/sh
# Phase 0 collector for the 70mai A800S (DR2800). Read-only on the flash.
#
#   sh phase0.sh info                     system facts only (seconds)
#   sh phase0.sh backup                   info + raw image of every /dev/mtdN + UBI volumes + file copies
#   sh phase0.sh sample MINUTES [SECS]    info, wait for recording + 60 s, then a sample
#                                         every SECS (default 5) for MINUTES
#   sh phase0.sh all MINUTES [SECS]       backup, then as sample
#   sh phase0.sh selfcheck                only the source safety check
#
# Output: $PHASE0_SD/phase0/out/<date>-<mode>/   (PHASE0_SD defaults to /mnt/mmc)
# Written for busybox 1.20 ash (the A800S userland) and any POSIX sh.
#
# Safety: before doing anything the script greps its own source for any
# flash-writing, env-writing, recorder-control or power-control command
# (pattern list FORBID below) and refuses to run if one is present.
# The only files it creates are under the output folder on the SD card.
#
# Network and CPU facts (PLAN §11 S1-S3, docs/PHASE0.md step 7) are part of
# info: listening sockets and their processes, netfilter support, hostapd and
# wpa_supplicant build options, where the hotspot passphrase is stored (its
# shape only, never the value), CPU features. Nothing is started, stopped,
# loaded or reconfigured: no network tool is run except to print a version.
#
# Test hooks (host only): PHASE0_ROOT prefixes /proc /sys /dev /etc /tmp
# and the mount points; PHASE0_SELF names the file to self-check;
# PHASE0_COUNT overrides the number of samples; PHASE0_SETTLE the settle time.

R="${PHASE0_ROOT:-}"
SD="${PHASE0_SD:-/mnt/mmc}"
SELF="${PHASE0_SELF:-$0}"
VERSION=1

if [ -z "$R" ]; then
	PATH=/bin:/sbin:/usr/bin:/usr/sbin:/customer/wifi:/bootconfig/bin
	export PATH
fi

# Each entry has one bracketed character so the list never matches itself.
# shellcheck disable=SC2016 # literal $R in the pattern on purpose
FORBID='flash[_]erase|flash[c]p|nand[w]rite|nand[t]est|ubi[f]ormat|ubi[u]pdatevol|ubi[m]kvol|ubi[r]mvol|ubi[r]svol|ubi[a]ttach|ubi[d]etach|fw[_]setenv|mtd[_]debug|nand[_]protect|/dev/[w]atchdog|cardv[_]fifo|nvconf[[:space:]]+(set|del|crc)|(^|[^a-z_])(re[b]oot|power[o]ff|ha[l]t|mk[f]s|mkdos[f]s|mke2[f]s|fd[i]sk|devm[e]m|riu[_]w|ins[m]od|[r]mmod|mod[p]robe|um[o]unt|sw[a]pon|[r]m|sc[a]n)([^a-z_]|$)|of=.?(/|\$R|\$\{R)|>>?[[:space:]]*.?(\$\{?R\}?)?/(sys|proc|dev/[^n])'
# Network: no firewall, interface, Wi-Fi, DHCP, process or service changes, and
# none of the stock Wi-Fi scripts (they rewrite nvconf and restart the hotspot).
FORBID_NET='ip6?tables[a-z-]*[[:space:]]+[-<]|ip6?tables-(legacy-)?restor[e]|nf[t][[:space:]]+[-a-z]|ebtable[s][[:space:]]+-|hostapd[_]cli|wpa[_]cli|(hostap[d]|wpa_supplican[t])[[:space:]]+(-[BbcCDdiPKt]|[^[:space:]]*\.conf)|ifconfi[g][[:space:]].*[[:space:]](up|down)([^a-z]|$)|(^|[^a-z_])i[p][[:space:]]+(-[0-9a-z]+[[:space:]]+)*(link|l|addr|a|address|route|r|ro|neigh|rule|tuntap)[[:space:]]+(set|add|del|delete|flush|change|replace|append)|(^|[^a-z_])i[w][[:space:]].*[[:space:]](set|del|connect|disconnect|ibss|mesh|start|add)([^a-z_]|$)|(^|[^a-z_])(p?kil[l]|killal[l])([^a-z_]|$)|udhc[p][cd]([[:space:];]|$)|(^|[^a-z_])if(u[p]|dow[n])([^a-z_]|$)|sysct[l]([[:space:]]|$)|telnet[d]|tcpsv[d]|(^|[^a-z_=|])ftp[d][[:space:]]+-|(ApkA[p]|a[p]|apsta_switc[h]|net_toggl[e]|rcInsDrive[r]|rebootsyste[m]|resetdefaul[t]|run_goahea[d]|run_ot[a]|st[a])\.sh|/customer/wifi/(cl[i]|r[f])|(^|[[:space:];&|])(cl[i]|r[f])[[:space:]]|cfg_commo[n]'

selfcheck() {
	if [ ! -r "$SELF" ]; then
		echo "REFUSED: cannot read own source ($SELF) to check it; run as: sh /path/to/phase0.sh ..."
		return 3
	fi
	hits=$(grep -n -E -e "$FORBID" -e "$FORBID_NET" "$SELF")
	if [ -n "$hits" ]; then
		echo "REFUSED: $SELF contains a forbidden command:"
		echo "$hits"
		return 3
	fi
	echo "selfcheck ok: $SELF"
	return 0
}

now() { read -r up _ <"$R/proc/uptime" 2>/dev/null; echo "${up:-?}"; }
log() { echo "[$(now)] $*"; [ -n "$LOG" ] && echo "[$(now)] $*" >>"$LOG"; }

# cap NAME command...   -> info/NAME.txt with the exit status appended
cap() {
	_c=$1
	shift
	{
		"$@"
		echo "# exit=$?"
	} >"$OUT/info/$_c.txt" 2>&1
}

# capf NAME file...     -> info/NAME.txt, each readable file under a header
capf() {
	_c=$1
	shift
	for _f in "$@"; do
		[ -r "$_f" ] && [ -f "$_f" ] || continue
		echo "==> ${_f#"$R"}"
		cat "$_f"
	done >"$OUT/info/$_c.txt" 2>&1
}

# capg NAME file...     -> info/NAME.txt as path:line (one grep for many small files)
capg() {
	_c=$1
	shift
	grep -s -H '' "$@" >"$OUT/info/$_c.txt" 2>&1
}

# shellcheck disable=SC2012 # our own file names, no find -printf in busybox
fsize() { ls -ln "$1" 2>/dev/null | awk '{print $5}'; }
sha() { sha256sum <"$1" 2>/dev/null | cut -d' ' -f1; }
md5() { md5sum <"$1" 2>/dev/null | cut -d' ' -f1; }
sd_free_kb() { df -k "$SD" 2>/dev/null | awk 'NR>1 {for (i=2;i<=NF;i++) if ($i ~ /%$/) {print $(i-1); exit}}'; }

# bin_facts NAME MARKER...: where NAME is, its sha256 and version, and which of
# the config keywords (whole strings in the binary) it was built with.
bin_facts() {
	_n=$1
	shift
	_p=$(command -v "$_n" 2>/dev/null)
	echo "name=$_n"
	echo "path=${_p:-absent}"
	[ -n "$_p" ] && [ -f "$_p" ] || return 0
	echo "sha256=$(sha "$_p")"
	echo "version=$("$_p" -v 2>&1 | head -n 3 | tr '\n' ' ')"
	printf '%s\n' "$@" >"$OUT/info/markers_$_n.txt"
	_found=$(strings -n 3 "$_p" 2>/dev/null | grep -x -F -f "$OUT/info/markers_$_n.txt" | sort -u)
	for _m in "$@"; do
		case "
$_found
" in
		*"
$_m
"*) echo "marker $_m=yes" ;;
		*) echo "marker $_m=no" ;;
		esac
	done
}

# pw_shape VALUE: length, character classes and kind. Never the value itself.
P_A='[23456789abcdefghjkmnpqrstuvwxyz]'
pw_shape() {
	_v=$1
	_cls=
	case "$_v" in *[0-9]*) _cls="${_cls}digit," ;; esac
	case "$_v" in *[a-z]*) _cls="${_cls}lower," ;; esac
	case "$_v" in *[A-Z]*) _cls="${_cls}upper," ;; esac
	case "$_v" in *[!0-9a-zA-Z]*) _cls="${_cls}other," ;; esac
	# shellcheck disable=SC2254 # $P_A is a bracket pattern on purpose
	case "$_v" in
	'') _k=empty ;;
	12345678 | 123456789 | 1234567890 | ABCDEFGH | 00000000 | 88888888) _k=known-default ;;
	$P_A$P_A$P_A$P_A$P_A-$P_A$P_A$P_A$P_A$P_A-$P_A$P_A$P_A$P_A$P_A-$P_A$P_A$P_A$P_A$P_A) _k=contracts-format ;;
	*[!0-9]*) _k=mixed ;;
	*) _k=digits-only ;;
	esac
	echo "len=${#_v} classes=${_cls%,} kind=$_k"
}

# nv PART KEY: the value of an nvconf key (last line, without "KEY=" and ";;").
nv() {
	nvconf get "$1" "$2" 2>/dev/null | tail -n 1 | sed -e "s/^$2=//" -e 's/;;$//'
}

# kv FILE KEY: the first KEY=value of a config file, CR stripped.
kv() {
	[ -r "$1" ] || return 0
	grep -s -E "^[[:space:]]*$2[[:space:]]*=" "$1" | head -n 1 | tr -d '\r' | sed -e 's/^[^=]*=[[:space:]]*//' -e 's/[[:space:]]*$//'
}

netinfo() {
	I=$OUT/info
	log "info: listening sockets and their processes (S1)"
	cap netstat_tulpn netstat -tulpn
	cap netstat_an netstat -an
	capg proc_net_sockets "$R/proc/net/tcp" "$R/proc/net/tcp6" "$R/proc/net/udp" "$R/proc/net/udp6" "$R/proc/net/raw"
	for p in "$R"/proc/[0-9]*; do
		[ -d "$p/fd" ] || continue
		pid=${p##*/}
		comm=$(cat "$p/comm" 2>/dev/null)
		for fd in "$p"/fd/*; do
			l=$(readlink "$fd" 2>/dev/null) || continue
			case "$l" in socket:\[*) echo "$pid ${comm:-?} ${l#socket:}" ;; esac
		done
	done >"$I/socket_owners.txt" 2>/dev/null

	log "info: netfilter (S1; nothing is loaded or changed)"
	for f in ip_tables_names ip6_tables_names ip_tables_matches ip_tables_targets nf_conntrack ip_conntrack netfilter if_inet6; do
		if [ -e "$R/proc/net/$f" ]; then echo "present /proc/net/$f"; else echo "absent /proc/net/$f"; fi
	done >"$I/netfilter.txt"
	capg netfilter_tables "$R/proc/net/ip_tables_names" "$R/proc/net/ip6_tables_names" \
		"$R/proc/net/ip_tables_matches" "$R/proc/net/ip_tables_targets"
	for b in iptables ip6tables; do
		for x in "" -save -restore -legacy -legacy-save -legacy-restore; do
			echo "tool $b$x=$(command -v "$b$x" 2>/dev/null)"
		done
	done >>"$I/netfilter.txt"
	for b in xtables-multi xtables-legacy-multi tc ebtables nft; do
		echo "tool $b=$(command -v "$b" 2>/dev/null)"
	done >>"$I/netfilter.txt"
	if command -v find >/dev/null 2>&1; then
		find "$R/lib/modules" "$R/config" "$R/customer" "$R/bootconfig" -name '*.ko' 2>/dev/null | sed "s#^$R##" >"$I/ko_files.txt"
	fi

	log "info: hostapd, wpa_supplicant and iw (S3: WPA3-SAE, PMF, WPS, DPP)"
	{
		bin_facts hostapd sae_password sae_groups sae_require_mfp ieee80211w wps_state dpp_connector \
			owe_groups ieee80211n ieee80211ac ieee80211ax ap_isolate bssid country_code ieee80211d
		echo
		bin_facts wpa_supplicant sae_password sae_groups ieee80211w pmf owe_group dpp_config_processing \
			wps_cred_processing
		echo
		bin_facts iw
	} >"$I/wifi_bins.txt" 2>&1
	cap iw_phy iw phy
	cap ls_wifi ls -l "$R/customer/wifi"
	capf udhcpd_conf "$R"/customer/wifi/udhcpd*.conf "$R/etc/udhcpd.conf"
	for f in "$R"/customer/wifi/*.sh "$R"/customer/scripts/*.sh "$R"/bootconfig/bin/*.sh "$R"/etc/init.d/*; do
		[ -f "$f" ] && echo "$(sha "$f")  ${f#"$R"}"
	done >"$I/scripts_sha256.txt" 2>/dev/null

	log "info: where the hotspot passphrase lives (S2; shapes only, never values)"
	pa=$(nv 1 wireless.ap.wpa.psk)
	pb=$(nv 0 Camera.Menu.WifiPasswd)
	pc=$(nv 1 CFG.wifi_ap_pass)
	pd=$(kv "$R/tmp/hostapd.conf" wpa_passphrase)
	pe=$(kv "$SD/config.txt" wifi_ap_pass)
	{
		echo "nvconf 1 wireless.ap.wpa.psk: $(pw_shape "$pa")"
		echo "nvconf 0 Camera.Menu.WifiPasswd: $(pw_shape "$pb")"
		echo "nvconf 1 CFG.wifi_ap_pass: $(pw_shape "$pc")"
		echo "/tmp/hostapd.conf wpa_passphrase: $(pw_shape "$pd")"
		echo "config.txt wifi_ap_pass: $(pw_shape "$pe")"
		[ -n "$pd" ] && for n in a b c e; do
			eval "v=\$p$n"
			[ "$v" = "$pd" ] && echo "same as running hostapd: $n"
		done
		case "$(nv 1 wireless.ap.ssid)" in
		70mai_A800S_*) v='70mai_A800S_*' ;;
		DTT-A800S-*) v='DTT-A800S-*' ;;
		'') v=empty ;;
		*) v=other ;;
		esac
		echo "ssid nvconf 1 wireless.ap.ssid: $v"
		echo "running hostapd: wpa=$(kv "$R/tmp/hostapd.conf" wpa) wpa_pairwise=$(kv "$R/tmp/hostapd.conf" wpa_pairwise) rsn_pairwise=$(kv "$R/tmp/hostapd.conf" rsn_pairwise)"
		echo "config.txt: wifi_mode=$(kv "$SD/config.txt" wifi_mode) wifi_ap_band=$(kv "$SD/config.txt" wifi_ap_band) telnet=$(kv "$SD/config.txt" telnet) ftpd=$(kv "$SD/config.txt" ftpd)"
		echo "files that mention a passphrase key:"
		grep -l -r -s -e wpa_passphrase -e wifi_ap_pass -e WifiPasswd -e wpa.psk \
			"$R/customer/wifi" "$R/config" "$R/etc" "$R/bootconfig" "$R/edog" "$R/misc" "$SD/config.txt" "$R"/tmp/*.conf "$R"/tmp/*.bin 2>/dev/null |
			sed "s#^$R##"
	} >"$I/passphrase_locations.txt" 2>&1
	pa='' pb='' pc='' pd='' pe='' v=''
}

cpuinfo() {
	log "info: CPU features"
	cat "$R/proc/self/auxv" >"$OUT/info/auxv.bin" 2>/dev/null
	capg cpu_sysfs "$R/sys/devices/system/cpu/online" "$R/sys/devices/system/cpu/possible" \
		"$R/sys/devices/system/cpu/present" "$R"/sys/devices/system/cpu/cpu*/regs/identification/midr_el1
}

info() {
	mkdir -p "$OUT/info" || return 1
	log "info: system"
	cap uname uname -a
	capf version "$R/proc/version"
	capf cmdline "$R/proc/cmdline"
	capf cpuinfo "$R/proc/cpuinfo"
	capf meminfo "$R/proc/meminfo"
	capf mtd "$R/proc/mtd"
	capf partitions "$R/proc/partitions"
	capf mounts "$R/proc/mounts"
	capf filesystems "$R/proc/filesystems"
	capf devices "$R/proc/devices"
	capf interrupts "$R/proc/interrupts"
	capf iomem "$R/proc/iomem"
	capf modules "$R/proc/modules"
	capf consoles "$R/proc/consoles"
	capf tty "$R/proc/tty/drivers" "$R"/proc/tty/driver/*
	capf diskstats "$R/proc/diskstats"
	capf swaps "$R/proc/swaps"
	capf loadavg "$R/proc/loadavg" "$R/proc/uptime"
	if [ -r "$R/proc/config.gz" ]; then
		cat "$R/proc/config.gz" >"$OUT/info/config.gz"
	else
		echo "no /proc/config.gz" >"$OUT/info/config.gz.missing"
	fi
	cap dmesg dmesg
	cap lsmod lsmod
	cap df df -k
	cap free free
	cap ps ps
	cap top top -b -n 1
	cap date date
	cap ls_dev ls -l "$R/dev"
	cap ls_tmp ls -l "$R/tmp"
	cap ls_sys_tty ls "$R/sys/class/tty"
	for p in "$R"/proc/[0-9]*; do
		[ -r "$p/cmdline" ] || continue
		printf '%s ' "${p##*/}"
		tr '\0' ' ' <"$p/cmdline"
		echo
	done >"$OUT/info/cmdlines.txt" 2>/dev/null

	log "info: boot environment (fw_printenv is read-only)"
	capf fw_env_config "$R/etc/fw_env.config"
	pe=""
	for c in "$R/etc/fw_printenv" "$R/config/bin/fw_printenv"; do
		[ -x "$c" ] && { pe=$c; break; }
	done
	if [ -n "$pe" ]; then cap fw_printenv "$pe"; else echo "fw_printenv not found" >"$OUT/info/fw_printenv.txt"; fi

	log "info: flash and UBI (sysfs)"
	capg mtd_sysfs "$R"/sys/class/mtd/mtd*/name "$R"/sys/class/mtd/mtd*/size "$R"/sys/class/mtd/mtd*/erasesize \
		"$R"/sys/class/mtd/mtd*/writesize "$R"/sys/class/mtd/mtd*/oobsize "$R"/sys/class/mtd/mtd*/type \
		"$R"/sys/class/mtd/mtd*/flags "$R"/sys/class/mtd/mtd*/bad_blocks "$R"/sys/class/mtd/mtd*/bbt_blocks \
		"$R"/sys/class/mtd/mtd*/ecc_failures "$R"/sys/class/mtd/mtd*/corrected_bits "$R"/sys/class/mtd/mtd*/ecc_strength
	capg ubi_sysfs "$R"/sys/class/ubi/ubi*/*
	echo "busybox 1.20 has no ubinfo; UBI facts are in ubi_sysfs.txt" >"$OUT/info/ubinfo_note.txt"

	log "info: power, temperature, clocks"
	ip=$R/sys/class/power_supply/battery/subsystem/battery/device/ip6303
	capg temps "$ip/NTC" "$ip/AGING_NTC" "$R/sys/devices/virtual/mstar/msys/TEMP_R" \
		"$R"/sys/class/thermal/thermal_zone*/type "$R"/sys/class/thermal/thermal_zone*/temp
	cap ls_ip6303 ls -l "$ip"
	capg power_supply "$R"/sys/class/power_supply/*/uevent
	capg cpufreq "$R"/sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq \
		"$R"/sys/devices/system/cpu/cpu*/cpufreq/scaling_governor \
		"$R"/sys/devices/system/cpu/cpu*/cpufreq/scaling_available_frequencies \
		"$R"/sys/devices/system/cpu/cpu*/cpufreq/cpuinfo_max_freq
	capg sdcard "$R"/sys/block/mmcblk*/size "$R"/sys/block/mmcblk*/device/name "$R"/sys/block/mmcblk*/device/type \
		"$R"/sys/block/mmcblk*/device/manfid "$R"/sys/block/mmcblk*/device/oemid "$R"/sys/block/mmcblk*/device/date \
		"$R"/sys/block/mmcblk*/device/preferred_erase_size "$R"/sys/block/mmcblk*/queue/scheduler \
		"$R"/sys/block/mmcblk*/queue/max_sectors_kb "$R"/sys/kernel/debug/mmc*/ios

	log "info: network and Wi-Fi (no passphrases, no SSIDs)"
	cap ifconfig ifconfig -a
	cap ip_addr ip addr
	cap ip_route ip route
	capf net_dev "$R/proc/net/dev" "$R/proc/net/wireless"
	cap iw_dev iw dev
	cap iw_list iw list
	cap iw_reg iw reg get
	for d in "$R"/sys/class/net/*; do
		i=${d##*/}
		case "$i" in lo | eth*) continue ;; esac
		cap "iw_info_$i" iw dev "$i" info
		cap "iw_link_$i" iw dev "$i" link
	done
	grep -s -H -E '^[[:space:]]*(interface|driver|bssid|channel|hw_mode|country_code|ieee80211[a-z]*|ht_capab|vht_[a-z_]*|wmm_enabled|wpa|wpa_key_mgmt|wpa_pairwise|rsn_pairwise|beacon_int|freq_list|auth_algs|ignore_broadcast_ssid|ap_isolate|max_num_sta|macaddr_acl|ctrl_interface|wps_state|eap_server|ieee8021x|sae_groups|sae_require_mfp|proto|key_mgmt|pairwise|group|pmf)=' \
		"$R"/customer/wifi/*.conf "$R"/tmp/*.conf >"$OUT/info/wifi_conf_nosecrets.txt" 2>&1

	log "info: recorder state"
	capf rec_status "$R/tmp/rec_status"
	cap cardv_log tail -n 300 "$R/tmp/cardv.log"
	for k in Camera.Menu.VideoRes Camera.Menu.VideoQuality Camera.Menu.LoopingVideo Camera.Menu.LCDPower \
		Camera.Menu.ApkGetMic Camera.Menu.NightMode Camera.Menu.GSensor; do
		echo "$k=$(nvconf get 0 "$k" 2>&1)"
	done >"$OUT/info/nvconf_get.txt" 2>&1
	echo "wireless.ap.ipaddr=$(nvconf get 1 wireless.ap.ipaddr 2>&1)" >>"$OUT/info/nvconf_get.txt"
	netinfo
	cpuinfo
	return 0
}

backup() {
	mkdir -p "$OUT/flash" || return 1
	FL=$OUT/flash
	if [ ! -r "$R/proc/mtd" ]; then
		log "FAIL: no /proc/mtd"
		return 1
	fi
	total=0
	while read -r dev size erase name; do
		case "$dev" in mtd[0-9]*:) total=$((total + 0x$size)) ;; esac
	done <"$R/proc/mtd"
	need_kb=$((total * 2 / 1024 + 65536))
	free_kb=$(sd_free_kb)
	log "backup: flash total $total bytes, SD free ${free_kb:-?} KiB, need $need_kb KiB"
	if [ -z "$free_kb" ] || [ "$free_kb" -lt "$need_kb" ]; then
		log "FAIL: not enough free space on $SD"
		return 1
	fi

	capg ecc_before "$R"/sys/class/mtd/mtd*/bad_blocks "$R"/sys/class/mtd/mtd*/ecc_failures "$R"/sys/class/mtd/mtd*/corrected_bits
	: >"$FL/manifest.txt"
	: >"$FL/SHA256SUMS"
	: >"$FL/MD5SUMS"
	fails=0
	while read -r dev size erase name; do
		case "$dev" in mtd[0-9]*:) ;; *) continue ;; esac
		dev=${dev%:}
		name=$(printf '%s' "$name" | tr -d '"' | tr -c 'A-Za-z0-9_.-' '_')
		exp=$((0x$size))
		bs=$((0x$erase))
		img=$FL/$dev-$name.img
		log "dump $dev ($name, $exp bytes)"
		dd if="$R/dev/$dev" of="$img" bs="$bs" 2>"$FL/$dev.dd.txt"
		rc=$?
		got=$(fsize "$img")
		hf=$(sha "$img")
		hm=$(md5 "$img")
		hd=$(sha "$R/dev/$dev")
		echo "$dev $name $exp ${got:-0} $rc $hf $hd" >>"$FL/manifest.txt"
		echo "$hf  ${img##*/}" >>"$FL/SHA256SUMS"
		echo "$hm  ${img##*/}" >>"$FL/MD5SUMS"
		st=ok
		[ "$rc" = 0 ] && [ "${got:-0}" = "$exp" ] || {
			st=FAIL
			fails=$((fails + 1))
		}
		[ "$hf" = "$hd" ] || st="$st reread-differs"
		log "  $dev: size ${got:-0}/$exp rc=$rc $st"
	done <"$R/proc/mtd"
	capg ecc_after "$R"/sys/class/mtd/mtd*/bad_blocks "$R"/sys/class/mtd/mtd*/ecc_failures "$R"/sys/class/mtd/mtd*/corrected_bits

	: >"$FL/ubi_manifest.txt"
	for v in "$R"/sys/class/ubi/ubi[0-9]*_[0-9]*; do
		[ -r "$v/name" ] || continue
		vd=${v##*/}
		vn=$(cat "$v/name")
		vn=$(printf '%s' "$vn" | tr -c 'A-Za-z0-9_.-' '_')
		img=$FL/ubivol-$vd-$vn.img
		log "dump UBI volume $vd ($vn)"
		dd if="$R/dev/$vd" of="$img" bs=126976 2>"$FL/$vd.dd.txt"
		rc=$?
		hf=$(sha "$img")
		echo "$vd $vn $(cat "$v/data_bytes" 2>/dev/null) $(fsize "$img") $rc $hf" >>"$FL/ubi_manifest.txt"
		echo "$hf  ${img##*/}" >>"$FL/SHA256SUMS"
		echo "$(md5 "$img")  ${img##*/}" >>"$FL/MD5SUMS"
	done

	log "copy files from /config /edog /misc (settings; contains secrets, keep private)"
	for d in config edog misc; do
		[ -d "$R/$d" ] || continue
		tar -cf "$FL/files-$d.tar" -C "$R/" "$d" 2>"$FL/files-$d.tar.err"
		echo "$(sha "$FL/files-$d.tar")  files-$d.tar" >>"$FL/SHA256SUMS"
	done
	sync
	if [ "$fails" -gt 0 ]; then
		log "backup: $fails partition(s) FAILED"
		return 1
	fi
	log "backup: all partitions dumped"
	return 0
}

wait_recording() {
	t=0
	while [ "$t" -lt 120 ]; do
		[ -e "$R/tmp/cardv_rec" ] && return 0
		st=$(cat "$R/tmp/rec_status" 2>/dev/null)
		[ "$st" = 1 ] && return 0
		sleep 5
		t=$((t + 5))
	done
	return 1
}

sample() {
	mins=$1
	iv=${2:-5}
	ns=${PHASE0_COUNT:-$((mins * 60 / iv))}
	S=$OUT/samples.txt
	ip=$R/sys/class/power_supply/battery/subsystem/battery/device/ip6303
	cap top_start top -b -n 1
	log "sample: $ns samples every ${iv}s; pid $$"
	echo "# phase0 samples v$VERSION interval=$iv count=$ns pid=$$ hz=100 page=4096" >"$S"
	si=0
	while [ "$si" -lt "$ns" ]; do
		echo "@@ $si" >>"$S"
		grep -s -H '' "$R/proc/uptime" "$R/proc/stat" "$R/proc/meminfo" "$R/proc/loadavg" "$R/proc/diskstats" \
			"$ip/NTC" "$R/sys/devices/virtual/mstar/msys/TEMP_R" "$R"/sys/class/thermal/thermal_zone*/temp \
			"$R"/sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq "$R/tmp/rec_status" "$R/proc/net/dev" \
			"$R"/proc/[0-9]*/stat >>"$S"
		si=$((si + 1))
		[ "$si" -lt "$ns" ] && sleep "$iv"
	done
	cap top_end top -b -n 1
	log "sample: done"
	return 0
}

settle() {
	st_s=${PHASE0_SETTLE:-60}
	log "waiting for recording, then ${st_s}s to settle"
	if [ -z "$R" ] || [ -e "$R/tmp/rec_status" ]; then
		wait_recording || log "warning: recording not detected (/tmp/cardv_rec, /tmp/rec_status)"
	fi
	sleep "$st_s"
}

usage() {
	echo "usage: sh phase0.sh info | backup | sample MINUTES [SECS] | all MINUTES [SECS] | selfcheck"
}

# ---- main ----
selfcheck || exit 3
mode=${1:-}
case "$mode" in
selfcheck) exit 0 ;;
info | backup) ;;
sample | all)
	case "${2:-}" in '' | *[!0-9]*) usage; exit 2 ;; esac
	case "${3:-5}" in '' | 0 | *[!0-9]*) usage; exit 2 ;; esac
	;;
*) usage; exit 2 ;;
esac

if [ ! -d "$SD" ] || [ ! -w "$SD" ]; then
	echo "FAIL: SD card folder $SD is missing or not writable"
	exit 1
fi
stamp=$(date +%Y%m%d-%H%M%S 2>/dev/null)
OUT=$SD/phase0/out/${stamp:-nodate}-$mode
[ -e "$OUT" ] && OUT=$OUT-$$
mkdir -p "$OUT" || exit 1
LOG=$OUT/phase0.log
log "phase0 v$VERSION mode=$mode args=$* out=$OUT"
grep -q " $SD " "$R/proc/mounts" 2>/dev/null || log "warning: $SD is not listed in /proc/mounts"
cp "$SELF" "$OUT/phase0.sh.used" 2>/dev/null

result=PASS
info || result=FAIL
case "$mode" in
backup) backup || result=FAIL ;;
sample)
	settle
	sample "$2" "${3:-5}" || result=FAIL
	;;
all)
	backup || result=FAIL
	settle
	sample "$2" "${3:-5}" || result=FAIL
	;;
esac
sync
echo "RESULT=$result" >"$OUT/DONE"
log "RESULT=$result ($OUT)"
[ "$result" = PASS ]
