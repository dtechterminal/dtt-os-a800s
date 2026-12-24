#!/bin/sh
# Local test of the release scripts with throwaway keys (RELEASING.md "Testing the pipeline").
#
#   tools/release/test.sh                   # version.sh, check-slot.py, package-camera.sh,
#                                           # dtt-release release-index, release.json shape,
#                                           # legal-sources.py and check-sources.py,
#                                           # package-sdset.sh, dtt-install (a test build, on
#                                           # synthetic files), package-installers.py
#   APK=path/to/phone-live-release-unsigned.apk BUILD_TOOLS=$ANDROID_HOME/build-tools/37.0.0 \
#       tools/release/test.sh               # also sign-apk.sh with a throwaway lineage
#
# No secret is used: every key is made here in a temp dir and removed. The workflow runs the
# first part on every release too (job `meta`).
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
pass=0
ok() { pass=$((pass + 1)); }
die() { echo "FAIL: $*" >&2; exit 1; }

# --- version.sh --------------------------------------------------------------------------
v() { sh "$HERE/version.sh" "$@"; }
[ "$(v v1.2.0 | tr '\n' ' ')" = "tag=v1.2.0 version=1.2.0 counter=10200 version_code=10200 " ] || die "v1.2.0"; ok
[ "$(v 0.1.0 | sed -n 's/^counter=//p')" = 100 ] || die "0.1.0"; ok
[ "$(v v99.99.99 | sed -n 's/^counter=//p')" = 999999 ] || die "99.99.99"; ok
[ "$(v --dry-run 0.0.3 | sed -n 's/^counter=//p')" = 3 ] || die "dry 0.0.3"; ok
for bad in v1.2 v1.2.0-rc1 v01.2.0 v1.100.0 1.2.0.1 v0.0.5 x; do
	if v "$bad" >/dev/null 2>&1; then die "version.sh accepted $bad"; fi; ok
done
for bad in 0.1.0 1.0.0 0.0.0; do
	if v --dry-run "$bad" >/dev/null 2>&1; then die "dry run accepted $bad"; fi; ok
done

# --- synthetic slot images (no vendor byte, nothing built) --------------------------------
mkslot() { # OUT VERSION COUNTER [EXTRA_PATH]
	python3 -I - "$@" <<'PY'
import gzip, json, sys
out, version, counter = sys.argv[1], sys.argv[2], int(sys.argv[3])
extra = sys.argv[4] if len(sys.argv) > 4 else None
files = {
    "./etc/dtt/release.json": json.dumps({"product": "dtt-os-a800s", "version": version, "counter": counter}).encode(),
    "./usr/bin/dtt": b"\x7fELF" + b"\0" * 64,
    "./usr/bin/dtt-updater": b"dtt",
    "./etc/dtt/layout.toml": b"hardware = \"A800S-1\"\n",
    "./etc/fw_env.config": b"/dev/mtd5 0x0 0x20000 0x40000\n",
    "./etc/inittab": b"::sysinit:/etc/init.d/rcS\n",
    "./etc/dtt/services.toml": b"[[service]]\nname = \"camweb\"\n",
}
if extra:
    files["./" + extra] = b"x"
buf = b""
def entry(name, data, mode=0o100644):
    global buf
    n = name.encode() + b"\0"
    h = "070701" + "".join(f"{x:08X}" for x in (0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(n), 0))
    buf += h.encode() + n
    buf += b"\0" * (-len(buf) % 4) + data
    buf += b"\0" * (-len(buf) % 4)
for k, d in files.items():
    entry(k, d)
entry("TRAILER!!!", b"", 0)
gz = gzip.compress(buf, mtime=0)
gz += b"\0" * (-len(gz) % 2048)
open(out, "wb").write(gz)
PY
}
mkslot "$T/slot.img" 1.2.0 10200
python3 -I "$HERE/check-slot.py" "$T/slot.img" 1.2.0 10200 >/dev/null || die "clean slot refused"; ok
if python3 -I "$HERE/check-slot.py" "$T/slot.img" 1.2.1 10201 >/dev/null 2>&1; then die "wrong identity accepted"; fi; ok
for lab in usr/sbin/dropbear root/.ssh/authorized_keys etc/dtt/debug-lab/wifi.conf etc/dtt/debug-sdlog usr/sbin/dtt-lab-recorderd etc/dropbear/dropbear_ed25519_host_key; do
	mkslot "$T/lab.img" 1.2.0 10200 "$lab"
	if python3 -I "$HERE/check-slot.py" "$T/lab.img" 1.2.0 10200 >/dev/null 2>&1; then die "lab file $lab accepted"; fi; ok
done

# A stand-in for navd: the header of a static 32-bit ARM program.
{ printf '\177ELF\001\001\001\000\000\000\000\000\000\000\000\000\002\000\050\000'; head -c 4000 /dev/urandom; } > "$T/navd"

# --- package-camera.sh + release-index, throwaway key --------------------------------------
(cd "$ROOT" && cargo build -q --release --locked -p dtt-release)
TARGET=$(cd "$ROOT" && cargo metadata --format-version 1 --no-deps | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
DTT_RELEASE=$TARGET/release/dtt-release
export DTT_RELEASE
"$DTT_RELEASE" keygen --out "$T/throwaway.key" > "$T/keygen.txt" 2>/dev/null
PK=$(sed -n 's/^public_key *//p' "$T/keygen.txt")
printf '# test\n%s\n' "$PK" > "$T/keys.txt"
DTT_RELEASE_KEY=$(cat "$T/throwaway.key")
export DTT_RELEASE_KEY
# The committed key list does not hold the throwaway key: refused.
if sh "$HERE/package-camera.sh" --slot "$T/slot.img" --version 1.2.0 --counter 10200 --out "$T/dist" >/dev/null 2>&1; then
	die "package-camera signed with a key the cameras do not trust"
fi; ok
DTT_KEYS_FILE=$T/keys.txt SOURCE_DATE_EPOCH=1797760800 \
	sh "$HERE/package-camera.sh" --slot "$T/slot.img" --version 1.2.0 --counter 10200 --navd "$T/navd" --out "$T/dist" > "$T/pkg.txt" 2>"$T/pkg.err" ||
	{ cat "$T/pkg.err" >&2; die "package-camera"; }
ok
grep -q "^key_id=" "$T/pkg.txt" || die "no key_id"
grep -q "counter 10200 (min 10200)" "$T/pkg.err" || die "verify line"; ok
if grep -q "$(head -c 20 "$T/throwaway.key")" "$T/pkg.txt" "$T/pkg.err"; then die "the key seed is in the output"; fi; ok
# Reproducible: the same inputs give the same package.
DTT_KEYS_FILE=$T/keys.txt SOURCE_DATE_EPOCH=1797760800 \
	sh "$HERE/package-camera.sh" --slot "$T/slot.img" --version 1.2.0 --counter 10200 --navd "$T/navd" --out "$T/dist2" > "$T/pkg2.txt" 2>/dev/null
[ "$(grep sha256= "$T/pkg.txt")" = "$(grep sha256= "$T/pkg2.txt")" ] || die "package not reproducible"; ok
[ -s "$T/dist/dtt-navigation-1.2.0.dttpkg" ] || die "no navigation package"; ok
if DTT_KEYS_FILE=$T/keys.txt sh "$HERE/package-camera.sh" --slot "$T/slot.img" --version 1.2.0 --counter 10200 --navd "$T/slot.img" --out "$T/dist3" >/dev/null 2>&1; then
	die "package-camera took something that is no camera program as navd"
fi; ok

# --- package-sdset.sh: the signed SD set, same throwaway key --------------------------------
if sh "$HERE/package-sdset.sh" --slot "$T/slot.img" --version 1.2.0 --counter 10200 --out "$T/sets" >/dev/null 2>&1; then
	die "package-sdset signed with a key the installers do not trust"
fi; ok
DTT_KEYS_FILE=$T/keys.txt SOURCE_DATE_EPOCH=1797760800 \
	sh "$HERE/package-sdset.sh" --slot "$T/slot.img" --version 1.2.0 --counter 10200 --out "$T/sets" > "$T/set.txt" 2>"$T/set.err" ||
	{ cat "$T/set.err" >&2; die "package-sdset"; }
ok
SET=$T/sets/a800s-1.2.0
grep -q "boot-env stock mma-heap 0x10000000" "$T/set.err" || die "the set does not ask for the tested boot set-up"; ok
[ "$(ls "$SET" | wc -l | tr -d ' ')" = 10 ] || die "the set is not manifest, signature, slot and seven pictures"; ok
if grep -q "$(head -c 20 "$T/throwaway.key")" "$T/set.txt" "$T/set.err"; then die "the key seed is in the output"; fi; ok
unset DTT_RELEASE_KEY

# --- dtt-install, a test build (accepts the synthetic 70mai file), on folders ----------------
# In the dev profile, so it is never where the release build puts the real one.
(cd "$ROOT" && cargo build -q --locked -p dtt-install --features dtt-install/test-stock &&
	cargo build -q --locked -p dtt-fwpack && cargo run -q --locked -p dtt-fwpack --example synth_fixture -- "$T/fx")
mkdir "$T/inst" "$T/empty" "$T/card" "$T/card2"
cp "$TARGET/debug/dtt-install" "$T/inst/"
FWPACK=$TARGET/debug/dtt-fwpack
STOCK=$T/fx/stock.bin
export DTT_INSTALL_TEST_KEYS=$T/keys.txt
inst() { (cd "$T/empty" && HOME=$T/empty "$T/inst/dtt-install" "$@"); }
refused() { # WHAT PATTERN ARGS...
	what=$1 pattern=$2
	shift 2
	if inst "$@" > "$T/inst.txt" 2>&1 < /dev/null; then die "dtt-install accepted $what"; fi
	grep -q "$pattern" "$T/inst.txt" || { cat "$T/inst.txt" >&2; die "dtt-install: no plain message for $what"; }
	[ -z "$(ls "$T/card")" ] || die "dtt-install wrote something for $what"
	ok
}
refused "no DTT Dashcam files" "Unpack the whole download" "$STOCK" "$T/card"
cp -R "$SET" "$T/inst/dtt-dashcam"
refused "an unknown 70mai version" "not one DTT Dashcam has been tested with" "$T/fx/unknown-stock.bin" "$T/card"
head -c 100000 "$STOCK" > "$T/short.bin"
refused "a cut 70mai file" "damaged or incomplete" "$T/short.bin" "$T/card"
refused "our picture as the 70mai file" "not a 70mai A800S firmware file" "$SET/updating.jpg" "$T/card"
refused "a missing card" "Is the card in" "$STOCK" "$T/nocard"
refused "no answer" "no answer" "$STOCK"
refused "the A/B set-up" "unknown option --boot-env" --boot-env ab "$STOCK" "$T/card"
cp -R "$SET" "$T/badset"
printf x >> "$T/badset/slot.img"
refused "a changed slot image" "Download the installer again" --files "$T/badset" "$STOCK" "$T/card"
cp "$SET/slot.img" "$T/badset/slot.img"
sed 's/"stock"/"ab"/' "$SET/manifest.json" > "$T/badset/manifest.json"
refused "a changed manifest" "does not verify" --files "$T/badset" "$STOCK" "$T/card"

inst "$STOCK" "$T/card" > "$T/inst.txt" 2>&1 < /dev/null || { cat "$T/inst.txt" >&2; die "dtt-install"; }
ok
[ "$(ls -A "$T/card")" = FW_DR2800.bin ] || die "more than FW_DR2800.bin on the card"; ok
"$FWPACK" check "$T/card/FW_DR2800.bin" > "$T/check.txt" || die "dtt-fwpack check refuses the installer's image"; ok
grep -q "70mai's bootcmd, not armed" "$T/check.txt" && grep -q "media heap 0x10000000 " "$T/check.txt" ||
	die "the installer's image does not have the tested boot set-up"; ok
if grep -q "dtt_env.es" "$T/check.txt"; then die "the installer's image has the A/B block"; fi; ok
# Asking for the file and the card, as after a double click; then again over its own image.
for n in 1 2; do
	printf '%s\n%s\ny\n' "$STOCK" "'$T/card2'" | inst > "$T/inst.txt" 2>&1 || { cat "$T/inst.txt" >&2; die "dtt-install, asking ($n)"; }
done
ok
"$FWPACK" check "$T/card2/FW_DR2800.bin" >/dev/null || die "image after asking"; ok
# 70mai's own update file on the card is the owner's way back: never replaced.
cp "$STOCK" "$T/card2/FW_DR2800.bin"
if inst "$STOCK" "$T/card2" > "$T/inst.txt" 2>&1; then die "dtt-install replaced 70mai's file"; fi
grep -q "already has another" "$T/inst.txt" && cmp -s "$STOCK" "$T/card2/FW_DR2800.bin" || die "70mai's file on the card"; ok
unset DTT_INSTALL_TEST_KEYS

# --- package-installers.py, stand-ins for the programs ---------------------------------------
python3 -I - "$T" <<'PY'
import struct, sys
t = sys.argv[1]
open(f"{t}/win.exe", "wb").write(b"MZ" + bytes(200))
fat = struct.pack(">II", 0xCAFEBABE, 2)
for cpu in (0x01000007, 0x0100000C):
    fat += struct.pack(">IIIII", cpu, 0, 0, 0, 0)
open(f"{t}/mac", "wb").write(fat + bytes(200))
open(f"{t}/linux", "wb").write(b"\x7fELF" + bytes(14) + struct.pack("<H", 62) + bytes(200))
PY
echo "notices" > "$T/notices.txt"
pack() { SOURCE_DATE_EPOCH=1797760800 python3 -I "$HERE/package-installers.py" --set "$SET" --version 1.2.0 --notices "$T/notices.txt" "$@"; }
for d in packs packs2; do
	pack --out "$T/$d" --windows "$T/win.exe" --macos "$T/mac" --linux "$T/linux:x86_64" >/dev/null || die "package-installers"
done
ok
diff -r "$T/packs" "$T/packs2" >/dev/null || die "installer archives not reproducible"; ok
[ "$(ls "$T/packs" | tr '\n' ' ')" = "dtt-dashcam-1.2.0-sdcard-set.zip dtt-install-linux-x86_64.tar.gz dtt-install-macos.zip dtt-install-windows.zip " ] ||
	die "installer asset names"; ok
mkdir "$T/un"
tar -xzf "$T/packs/dtt-install-linux-x86_64.tar.gz" -C "$T/un"
[ -x "$T/un/dtt-install-1.2.0/dtt-install" ] || die "the Linux program is not executable"; ok
diff -r "$SET" "$T/un/dtt-install-1.2.0/dtt-dashcam" >/dev/null || die "the archive's set is not the signed set"; ok
if pack --out "$T/packs3" --linux "$T/inst/dtt-install:x86_64" >/dev/null 2>&1; then die "package-installers took a test build"; fi; ok
if pack --out "$T/packs3" --windows "$T/linux" >/dev/null 2>&1; then die "package-installers took a Linux program for Windows"; fi; ok
touch "$SET/extra.bin"
if pack --out "$T/packs3" --linux "$T/linux:x86_64" >/dev/null 2>&1; then die "package-installers took a set with an unsigned file"; fi; ok
rm "$SET/extra.bin"

head -c 3000 /dev/urandom > "$T/dist/dtt-a800s-full-1.2.0.apk"
head -c 2000 /dev/urandom > "$T/dist/dtt-a800s-live-1.2.0.apk"
CERT=$(printf 'c%.0s' $(seq 64))
"$DTT_RELEASE" release-index --tag v1.2.0 --published-at 2026-12-20T12:00:00Z --public-key "$PK" \
	--camera "$T/dist/dtt-dashcam-1.2.0.dttpkg" \
	--addon "navd=$T/dist/dtt-navigation-1.2.0.dttpkg" \
	--app "flavor=full,package=dtt.a800s,version_code=10200,version_name=1.2.0,cert_sha256=$CERT,file=$T/dist/dtt-a800s-full-1.2.0.apk" \
	--app "flavor=live,package=dtt.a800s.live,version_code=10200,version_name=1.2.0,cert_sha256=$CERT,file=$T/dist/dtt-a800s-live-1.2.0.apk" \
	--out "$T/dist/release.json"
python3 -I "$HERE/check-release-json.py" "$T/dist/release.json" "$T/dist" || die "release.json shape"; ok

# --- corresponding source: legal-sources.py + check-sources.py, synthetic legal-info --------
L=$T/legal-info
mkdir -p "$L/sources/busybox-1.38.0" "$L/sources/libnl-3.12.0" "$L/sources/musl-1.2.6" "$L/licenses/busybox-1.38.0"
cat > "$L/manifest.csv" <<'CSV'
"PACKAGE","VERSION","LICENSE","LICENSE FILES","SOURCE ARCHIVE","SOURCE SITE","DEPENDENCIES WITH LICENSES"
"busybox","1.38.0","GPL-2.0, bzip2-1.0.6","LICENSE","busybox-1.38.0.tar.bz2","https://www.busybox.net/downloads",""
"musl","1.2.6","MIT","COPYRIGHT","musl-1.2.6.tar.gz","http://musl.libc.org/releases",""
"libnl","3.12.0","LGPL-2.1+","COPYING","libnl-3.12.0.tar.gz","https://github.com/thom311/libnl/releases",""
CSV
head -c 5000 /dev/urandom > "$L/sources/busybox-1.38.0/busybox-1.38.0.tar.bz2"
printf 'sha256 x busybox-1.38.0.tar.bz2\n' > "$L/sources/busybox-1.38.0/busybox.hash"
head -c 3000 /dev/urandom > "$L/sources/libnl-3.12.0/libnl-3.12.0.tar.gz"
printf -- '--- a\n+++ b\n' > "$L/sources/libnl-3.12.0/0001-fix.patch"
head -c 100 /dev/urandom > "$L/sources/musl-1.2.6/musl-1.2.6.tar.gz"
echo "GPL text" > "$L/licenses/busybox-1.38.0/LICENSE"
printf 'BR2_HAVE_DOT_CONFIG=y\nBR2_arm=y\n' > "$L/buildroot.config"
head -c 2000 /dev/urandom > "$T/buildroot-2026.11.tar.xz"
echo "CONFIG_ASH=y" > "$T/busybox.config"
src() { SOURCE_DATE_EPOCH=1797760800 python3 -I "$ROOT/os/board/a800s/legal-sources.py" "$L" "$T/buildroot-2026.11.tar.xz" "$ROOT/os" "$@"; }
src "$T/sources.tar" 1.2.0 --extra busybox.config="$T/busybox.config" >/dev/null || die "legal-sources"; ok
python3 -I "$HERE/check-sources.py" "$T/sources.tar" "$L/manifest.csv" 1.2.0 >/dev/null || die "check-sources refused a good tar"; ok
tar -tf "$T/sources.tar" > "$T/sources.lst"
grep -qx "sources/libnl-3.12.0/0001-fix.patch" "$T/sources.lst" || die "the patches are not in the tar"; ok
if grep -q "^sources/musl" "$T/sources.lst"; then die "an MIT package's source is in the tar"; fi; ok
if grep -q "^dtt-os/out/" "$T/sources.lst"; then die "os/out is in the tar"; fi; ok
grep -qx "configs/busybox.config" "$T/sources.lst" || die "no busybox config"; ok
src "$T/sources2.tar" 1.2.0 --extra busybox.config="$T/busybox.config" >/dev/null
cmp -s "$T/sources.tar" "$T/sources2.tar" || die "sources.tar not reproducible"; ok
if python3 -I "$HERE/check-sources.py" "$T/sources.tar" "$L/manifest.csv" 1.2.1 >/dev/null 2>&1; then die "check-sources: wrong version accepted"; fi; ok
if python3 -I "$HERE/check-sources.py" "$T/missing.tar" "$L/manifest.csv" 1.2.0 >/dev/null 2>&1; then die "check-sources: no tar accepted"; fi; ok
# The released image has a GPL package the tar lacks.
{ cat "$L/manifest.csv"; echo '"mtd","2.3.1","GPL-2.0","COPYING","mtd-utils-2.3.1.tar.bz2","https://infraroot.at/pub/mtd",""'; } > "$T/more.csv"
if python3 -I "$HERE/check-sources.py" "$T/sources.tar" "$T/more.csv" 1.2.0 >/dev/null 2>&1; then die "check-sources: missing package accepted"; fi; ok
cp "$T/more.csv" "$L/manifest.csv"
if src "$T/sources3.tar" 1.2.0 >/dev/null 2>&1; then die "legal-sources: GPL package without source accepted"; fi; ok

# --- sign-apk.sh (optional: needs build-tools and an unsigned APK) --------------------------
if [ -n "${APK:-}" ] && [ -n "${BUILD_TOOLS:-}" ]; then
	keytool -genkeypair -keystore "$T/old.p12" -storetype PKCS12 -storepass testpass -keypass testpass \
		-alias old -keyalg RSA -keysize 2048 -dname CN=old -validity 3650 >/dev/null 2>&1
	keytool -genkeypair -keystore "$T/new.p12" -storetype PKCS12 -storepass testpass -keypass testpass \
		-alias dtt-release -keyalg EC -groupname secp256r1 -dname CN=new -validity 9000 >/dev/null 2>&1
	"$BUILD_TOOLS/apksigner" rotate --out "$T/lineage" --old-signer --ks "$T/old.p12" --ks-pass pass:testpass \
		--new-signer --ks "$T/new.p12" --ks-pass pass:testpass 2>/dev/null
	OLD=$(keytool -list -v -keystore "$T/old.p12" -storepass testpass -alias old 2>/dev/null | sed -n 's/^.*SHA256: //p' | tr -d ':' | tr 'A-F' 'a-f')
	printf 'ORIGINAL_CERT_SHA256=%s\nRELEASE_CERT_SHA256=\n' "$OLD" > "$T/signing.conf"
	BADGE=$("$BUILD_TOOLS/aapt2" dump badging "$APK" | sed -n '1s/^package: //p')
	P=$(printf '%s\n' "$BADGE" | sed -n "s/^name='\([^']*\)'.*/\1/p")
	C=$(printf '%s\n' "$BADGE" | sed -n "s/.* versionCode='\([^']*\)'.*/\1/p")
	N=$(printf '%s\n' "$BADGE" | sed -n "s/.* versionName='\([^']*\)'.*/\1/p")
	ANDROID_KS=$T/new.p12 ANDROID_KS_PASS=testpass ANDROID_LINEAGE=$T/lineage SIGNING_CONF=$T/signing.conf \
		sh "$HERE/sign-apk.sh" "$APK" "$T/signed.apk" "$P" "$C" "$N" > "$T/sign.txt" 2>"$T/sign.err" ||
		{ grep -v WARNING "$T/sign.err" >&2; die "sign-apk"; }
	grep -q '^cert_sha256=' "$T/sign.txt" || die "sign-apk output"; ok
	if grep -q testpass "$T/sign.txt" "$T/sign.err"; then die "password in the output"; fi; ok
	printf 'ORIGINAL_CERT_SHA256=%s\n' "$(printf 'd%.0s' $(seq 64))" > "$T/wrong.conf"
	if ANDROID_KS=$T/new.p12 ANDROID_KS_PASS=testpass ANDROID_LINEAGE=$T/lineage SIGNING_CONF=$T/wrong.conf \
		sh "$HERE/sign-apk.sh" "$APK" "$T/signed2.apk" "$P" "$C" "$N" >/dev/null 2>&1; then
		die "sign-apk accepted a lineage from another original certificate"
	fi; ok
	[ ! -e "$T/signed2.apk" ] || die "a refused APK was left behind"; ok
else
	echo "sign-apk.sh: skipped (set APK and BUILD_TOOLS)"
fi
echo "release scripts: $pass checks passed"
