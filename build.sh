#!/bin/sh
# Build camweb for the 70mai A800S (SigmaStar SSC33x, ARMv7 hard-float, Linux 4.9).
set -eu
cd "$(dirname "$0")"
mkdir -p dist/camweb
CGO_ENABLED=0 GOOS=linux GOARCH=arm GOARM=7 go build -trimpath -ldflags "-s -w" -o dist/camweb/camweb .
cp autorun_camweb.sh dist/
echo "Built dist/camweb/camweb ($(wc -c < dist/camweb/camweb | tr -d ' ') bytes)"
echo "Copy the contents of dist/ to the root of the camera's SD card."
