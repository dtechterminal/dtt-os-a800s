#!/bin/sh
# Builds dtt_i2c_sleep.ko in Docker and puts it next to its source (README.md "Build").
#
#   build.sh            build, check, replace dtt_i2c_sleep.ko
#   build.sh --verify   build, and compare with the dtt_i2c_sleep.ko that is here
#
# os/build.sh does not run this: images take the .ko from the repository. The kernel tree lives
# in the Docker volume dtt-kernel-49 (DTT_KERNEL_VOLUME names another), about 1 GB.
set -eu
cd "$(dirname "$0")"
HERE=$(pwd)
IMAGE=dtt-kernel-49:modules
VOLUME=${DTT_KERNEL_VOLUME:-dtt-kernel-49}
NAME=dtt_i2c_sleep.ko
OUT=$(mktemp -d "${TMPDIR:-/tmp}/dtt-module.XXXXXX")
trap 'rm -rf "$OUT"' EXIT
chmod 777 "$OUT"

docker build -q -t "$IMAGE" - < Dockerfile >/dev/null
docker volume create "$VOLUME" >/dev/null
docker run --rm -u 0 -v "$VOLUME:/build" "$IMAGE" chown 1000:1000 /build
docker run --rm -v "$VOLUME:/build" -v "$HERE:/m:ro" -v "$OUT:/out" \
	-e DTT_SRC="$(sh ./source-id)" "$IMAGE" sh /m/inside.sh
python3 -I check.py "$OUT/$NAME"
if [ "${1:-}" = --verify ]; then
	cmp "$OUT/$NAME" "$NAME" && echo "$NAME is what this source builds"
else
	cp "$OUT/$NAME" "$NAME"
	chmod 644 "$NAME"
	ls -l "$NAME"
fi
