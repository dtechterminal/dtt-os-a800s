#!/bin/sh
# Release identity from a tag (RELEASING.md "Versions and the counter").
#
#   tools/release/version.sh v1.2.0            # a release tag
#   tools/release/version.sh --dry-run 0.0.3   # a workflow_dispatch dry run
#
# Prints key=value lines for $GITHUB_OUTPUT:
#   tag=v1.2.0 version=1.2.0 counter=10200 version_code=10200
#
# The scheme: version X.Y.Z, each part 0..99 without leading zeros, and
#   counter = version_code = X*10000 + Y*100 + Z
# so the camera's anti-rollback counter and the APK versionCode both grow with the version and
# need no state in the repository. 0.0.Z (counters 1..99) is reserved for dry runs, so a dry-run
# package can never outrank a real release; real releases start at 0.1.0 (counter 100).
set -eu
DRY=0
if [ "${1:-}" = --dry-run ]; then DRY=1; shift; fi
[ $# = 1 ] || { echo "usage: $0 [--dry-run] vX.Y.Z|X.Y.Z" >&2; exit 2; }
v=${1#v}
part='(0|[1-9][0-9]?)'
if ! printf '%s\n' "$v" | grep -Eqx "$part\.$part\.$part"; then
	echo "version: '$1' is not vX.Y.Z with each part 0..99 (no leading zeros, no suffix)" >&2
	exit 1
fi
IFS=. read -r x y z <<EOF
$v
EOF
code=$((x * 10000 + y * 100 + z))
if [ $DRY = 1 ]; then
	if [ "$x" != 0 ] || [ "$y" != 0 ] || [ "$z" = 0 ]; then
		echo "version: a dry run uses 0.0.N (N 1..99), never a real release's version" >&2
		exit 1
	fi
else
	if [ "$x" = 0 ] && [ "$y" = 0 ]; then
		echo "version: 0.0.N is reserved for dry runs; a release is 0.1.0 or later" >&2
		exit 1
	fi
fi
echo "tag=v$v"
echo "version=$v"
echo "counter=$code"
echo "version_code=$code"
