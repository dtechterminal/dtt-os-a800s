#!/bin/sh
# Signs one release APK with the dtt-release key and the rotation lineage (RELEASING.md
# "Android signing"; the release workflow's android job).
#
#   tools/release/sign-apk.sh IN-unsigned.apk OUT.apk PACKAGE VERSION_CODE VERSION_NAME
#
# Environment:
#   ANDROID_KS        PKCS12 keystore holding the dtt-release key (alias ANDROID_KS_ALIAS,
#                     default dtt-release)
#   ANDROID_KS_PASS   its store and key password; given to apksigner as env:ANDROID_KS_PASS,
#                     never on a command line or in the log
#   ANDROID_LINEAGE   the apksigner rotation lineage: debug certificate -> dtt-release
#   BUILD_TOOLS       Android build-tools directory (zipalign, apksigner, aapt2)
#   SIGNING_CONF      default tools/release/android-signing.conf (tests use their own)
#
# v3 only, with the lineage and --rotation-min-sdk-version 28: minSdk is 29, so every device
# verifies v3, the rotated key is used on all of them, and the old (debug) key is not needed
# to sign (apksigner wants the oldest signer only for v1/v2). v4 is off (no .idsig file).
# Then checks: v3 verifies, the APK's lineage starts at ORIGINAL_CERT_SHA256 and ends at the
# signer, the signer is RELEASE_CERT_SHA256 when pinned, and package/versionCode/versionName
# are the expected ones. Prints `cert_sha256=` and the lineage for the log.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
[ $# = 5 ] || { echo "usage: sign-apk.sh IN.apk OUT.apk PACKAGE VERSION_CODE VERSION_NAME" >&2; exit 2; }
IN=$1 OUT=$2 WANT_PKG=$3 WANT_CODE=$4 WANT_NAME=$5
: "${ANDROID_KS:?}" "${ANDROID_KS_PASS:?}" "${ANDROID_LINEAGE:?}" "${BUILD_TOOLS:?}"
ALIAS=${ANDROID_KS_ALIAS:-dtt-release}
# shellcheck source=android-signing.conf
. "${SIGNING_CONF:-$HERE/android-signing.conf}"
lower() { tr 'A-F' 'a-f'; }
ORIGINAL_CERT_SHA256=$(printf '%s' "$ORIGINAL_CERT_SHA256" | lower)
RELEASE_CERT_SHA256=$(printf '%s' "${RELEASE_CERT_SHA256:-}" | lower)

WORK=$(mktemp -d)
trap 'rc=$?; rm -rf "$WORK"; [ $rc = 0 ] || rm -f "$OUT"' EXIT
# 4-byte alignment, .so files on 16 KiB pages; only if the build did not already align them.
if "$BUILD_TOOLS/zipalign" -c -P 16 4 "$IN" >/dev/null 2>&1; then
	cp "$IN" "$WORK/aligned.apk"
else
	"$BUILD_TOOLS/zipalign" -P 16 -f 4 "$IN" "$WORK/aligned.apk"
fi
"$BUILD_TOOLS/apksigner" sign \
	--ks "$ANDROID_KS" --ks-type PKCS12 --ks-key-alias "$ALIAS" \
	--ks-pass env:ANDROID_KS_PASS --key-pass env:ANDROID_KS_PASS \
	--lineage "$ANDROID_LINEAGE" --rotation-min-sdk-version 28 \
	--v1-signing-enabled false --v2-signing-enabled false \
	--v3-signing-enabled true --v4-signing-enabled false \
	--out "$OUT" "$WORK/aligned.apk"

"$BUILD_TOOLS/apksigner" verify -v --print-certs "$OUT" > "$WORK/verify.txt"
grep -q '^Verified using v3 scheme (APK Signature Scheme v3): true' "$WORK/verify.txt" ||
	{ cat "$WORK/verify.txt" >&2; echo "sign-apk: v3 does not verify" >&2; exit 1; }
grep -qx 'Number of signers: 1' "$WORK/verify.txt" || { cat "$WORK/verify.txt" >&2; echo "sign-apk: not exactly one signer" >&2; exit 1; }
CERT=$(sed -n -e 's/^V3\.0 Signer: certificate SHA-256 digest: *//p' -e 's/^Signer #1 certificate SHA-256 digest: *//p' "$WORK/verify.txt" | head -n1 | lower)
[ ${#CERT} = 64 ] || { cat "$WORK/verify.txt" >&2; echo "sign-apk: no signer certificate" >&2; exit 1; }

# The lineage inside the APK: oldest first.
"$BUILD_TOOLS/apksigner" lineage --in "$OUT" --print-certs -v > "$WORK/lineage.txt"
sed -n 's/^Signer #\([0-9]*\) in lineage certificate SHA-256 digest: *//p' "$WORK/lineage.txt" | lower > "$WORK/chain.txt"
FIRST=$(head -n1 "$WORK/chain.txt")
LAST=$(tail -n1 "$WORK/chain.txt")
if [ "$FIRST" != "$ORIGINAL_CERT_SHA256" ] || [ "$LAST" != "$CERT" ] || [ "$(wc -l < "$WORK/chain.txt")" -lt 2 ]; then
	cat "$WORK/lineage.txt" >&2
	echo "sign-apk: lineage must run from the debug certificate $ORIGINAL_CERT_SHA256 to the signer $CERT" >&2
	exit 1
fi
if [ -n "$RELEASE_CERT_SHA256" ] && [ "$CERT" != "$RELEASE_CERT_SHA256" ]; then
	echo "sign-apk: signer $CERT is not the pinned dtt-release certificate $RELEASE_CERT_SHA256" >&2
	exit 1
fi

# What the APK says it is.
BADGING=$("$BUILD_TOOLS/aapt2" dump badging "$OUT" | sed -n '1s/^package: //p')
PKG=$(printf '%s\n' "$BADGING" | sed -n "s/^name='\([^']*\)'.*/\1/p")
CODE=$(printf '%s\n' "$BADGING" | sed -n "s/.* versionCode='\([^']*\)'.*/\1/p")
NAME=$(printf '%s\n' "$BADGING" | sed -n "s/.* versionName='\([^']*\)'.*/\1/p")
if [ "$PKG" != "$WANT_PKG" ] || [ "$CODE" != "$WANT_CODE" ] || [ "$NAME" != "$WANT_NAME" ]; then
	echo "sign-apk: APK is $PKG $CODE $NAME, expected $WANT_PKG $WANT_CODE $WANT_NAME" >&2
	exit 1
fi
if "$BUILD_TOOLS/aapt2" dump xmltree --file AndroidManifest.xml "$OUT" | grep -q 'android:debuggable.*=0xffffffff'; then
	echo "sign-apk: debuggable APK" >&2
	exit 1
fi

echo "lineage (oldest first): $(tr '\n' ' ' < "$WORK/chain.txt")" >&2
echo "package=$PKG"
echo "version_code=$CODE"
echo "version_name=$NAME"
echo "cert_sha256=$CERT"
