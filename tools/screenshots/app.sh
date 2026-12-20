#!/usr/bin/env bash
# Regenerates the phone app screenshots in docs/images/app/ from an Android emulator running the
# debug build against the simulated camera (dtt.camera=fake, the default). See docs/images/README.md.
#
#   tools/screenshots/app.sh [--no-build] [--serial emulator-NNNN] [--theme dark|light|both] [--keep]
#
# Without --serial it boots its own headless AVD (DTT_AVD, default dtt_screens, created from the
# newest installed google_apis* arm64/x86_64 system image) on port 5584 and shuts it down at the
# end unless --keep. It only ever talks to an emulator serial: a physical device is refused, and
# every adb call names the serial. On that emulator it clears and re-pairs dtt.a800s.
#
# Needs: ANDROID_HOME (default ~/Library/Android/sdk), python3, ImageMagick (`magick`), and for the
# build what app/README.md "Build" needs (core/android from :core-bridge:buildCore).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
HERE="$ROOT/tools/screenshots"
OUT="$ROOT/docs/images/app"
ANDROID_HOME=${ANDROID_HOME:-$HOME/Library/Android/sdk}
ADB="$ANDROID_HOME/platform-tools/adb"
AVD=${DTT_AVD:-dtt_screens}
PORT=5584
SERIAL=""
BUILD=1
THEMES="dark light"
KEEP=0
STARTED=0
PKG=dtt.a800s
WORK=$(mktemp -d)

while [ $# -gt 0 ]; do
  case "$1" in
    --no-build) BUILD=0 ;;
    --serial) SERIAL=$2; shift ;;
    --theme) case "$2" in both) THEMES="dark light" ;; dark|light) THEMES=$2 ;; *) echo "--theme dark|light|both" >&2; exit 2 ;; esac; shift ;;
    --keep) KEEP=1 ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

log() { printf '== %s\n' "$*" >&2; }

cleanup() {
  if [ "$STARTED" = 1 ] && [ "$KEEP" = 0 ]; then
    log "shutting down $SERIAL"
    "$ADB" -s "$SERIAL" emu kill </dev/null >/dev/null 2>&1 || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

# ---- emulator ----

if [ -z "$SERIAL" ]; then
  SERIAL="emulator-$PORT"
  if ! "$ADB" devices </dev/null | grep -q "^$SERIAL[[:space:]]"; then
    if ! "$ANDROID_HOME/emulator/emulator" -list-avds </dev/null | grep -qx "$AVD"; then
      img=$(cd "$ANDROID_HOME/system-images" && ls -d android-*/google_apis*/{arm64-v8a,x86_64} 2>/dev/null | sort -t- -k2 -n | tail -1)
      [ -n "$img" ] || { echo "no google_apis system image in $ANDROID_HOME/system-images" >&2; exit 1; }
      log "creating AVD $AVD from $img"
      echo no | "$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager" -s create avd -n "$AVD" \
        -k "system-images;${img//\//;}" -d pixel_8 >/dev/null
      cfg="$HOME/.android/avd/$AVD.avd/config.ini"
      sed -i.bak 's/^hw.ramSize=.*/hw.ramSize=4G/; s/^hw.keyboard=no/hw.keyboard=yes/' "$cfg" && rm -f "$cfg.bak"
    fi
    log "booting $AVD headless on $SERIAL"
    "$ANDROID_HOME/emulator/emulator" -avd "$AVD" -port "$PORT" -no-window -no-audio -no-boot-anim \
      -no-snapshot-save -gpu swiftshader_indirect >"$WORK/emulator.log" 2>&1 </dev/null &
    STARTED=1
  fi
fi
case "$SERIAL" in emulator-*) ;; *) echo "refusing $SERIAL: screenshots are taken on an emulator only" >&2; exit 1 ;; esac

e() { "$ADB" -s "$SERIAL" "$@" </dev/null; }

for _ in $(seq 1 90); do
  [ "$(e shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && break
  sleep 5
done
[ "$(e shell getprop sys.boot_completed | tr -d '\r')" = 1 ] || { echo "$SERIAL did not boot" >&2; exit 1; }
[ "$(e shell getprop ro.kernel.qemu | tr -d '\r')" = 1 ] || [ "$(e shell getprop ro.boot.qemu | tr -d '\r')" = 1 ] \
  || { echo "$SERIAL does not report itself as an emulator; refusing" >&2; exit 1; }

# ---- build and install ----

APK="$ROOT/app/phone/build/outputs/apk/full/debug/phone-full-debug.apk"
if [ "$BUILD" = 1 ]; then
  log "building the debug APK (simulated camera)"
  (cd "$ROOT/app" && ./gradlew -q :core-bridge:buildCore assembleDebug -Pdtt.camera=fake)
fi
[ -f "$APK" ] || { echo "missing $APK (build first or drop --no-build)" >&2; exit 1; }
log "installing on $SERIAL"
e install -r -g "$APK" >/dev/null

# ---- helpers ----

dump() { # uiautomator dump fails now and then (a screen still settling); retry
  local _
  for _ in 1 2 3; do
    e shell uiautomator dump /sdcard/dtt-ui.xml >/dev/null 2>&1 \
      && e pull /sdcard/dtt-ui.xml "$WORK/ui.xml" >/dev/null 2>&1 && return 0
    sleep 1
  done
  echo "uiautomator dump failed" >&2; return 1
}
find_node() { python3 -I "$HERE/ui.py" "$@"; }
has() { dump; find_node "$WORK/ui.xml" "$1" >/dev/null; }
tap() {
  local p
  dump
  p=$(find_node "$WORK/ui.xml" "$1") || { echo "not on screen: $1" >&2; find_node --list "$WORK/ui.xml" >&2; return 1; }
  # shellcheck disable=SC2086
  e shell input tap $p
}
wait_for() { # TEXT [tries]
  for _ in $(seq 1 "${2:-15}"); do has "$1" && return 0; sleep 1; done
  echo "timed out waiting for: $1" >&2; find_node --list "$WORK/ui.xml" >&2; return 1
}
back() { e shell input keyevent 4; sleep 1; }
# Scroll until TEXT's top edge is near Y (slow swipes, so nothing flings past).
scroll_to() {
  local want=$1 y=$2 x cy top dy
  for _ in $(seq 1 12); do
    dump
    if read -r x cy top < <(find_node --top "$WORK/ui.xml" "$want"); then
      dy=$((top - y))
      [ "${dy#-}" -lt 60 ] && return 0
      [ "$dy" -gt 900 ] && dy=900
      [ "$dy" -lt -900 ] && dy=-900
      e shell input swipe 540 1500 540 $((1500 - dy)) 1500
    else
      e shell input swipe 540 1900 540 900 1500
    fi
    sleep 1
  done
  echo "could not scroll to: $want" >&2; return 1
}
# Half size (540×1200) and a 256-colour palette: about 100 KB a screen.
publish() { # NAME
  mkdir -p "$OUT"
  magick "$WORK/raw-$1-$THEME.png" -resize 50% -strip -dither FloydSteinberg -colors 256 "PNG8:$OUT/$1-$THEME.png"
  log "wrote docs/images/app/$1-$THEME.png"
}
shot() { # NAME [SECONDS to wait first]
  sleep "${2:-1}"
  e exec-out screencap -p >"$WORK/raw-$1-$THEME.png"
  [ "$1" = widget ] || publish "$1"
}
# Tap TEXT until EXPECT is on screen; a layout that moved under the tap (Performance grows rows
# while a test runs) can open the wrong screen, so step back and try again.
tap_until() { # TEXT EXPECT
  local _
  for _ in 1 2 3; do
    tap "$1" || true
    for _ in 1 2 3 4; do sleep 1; has "$2" && return 0; done
    has "$1" || back
  done
  echo "tapping $1 never showed $2" >&2; return 1
}

demo_status_bar() {
  e shell settings put global sysui_demo_allowed 1
  local b="am broadcast -a com.android.systemui.demo -e command"
  e shell "$b enter" >/dev/null
  e shell "$b clock -e hhmm 0900" >/dev/null
  e shell "$b battery -e level 100 -e plugged false" >/dev/null
  e shell "$b network -e wifi show -e level 4 -e fully true -e mobile hide" >/dev/null
  e shell "$b notifications -e visible false" >/dev/null
}

# ---- the run, per theme ----

capture_theme() {
  log "theme $THEME"
  if [ "$THEME" = dark ]; then night=yes; dark=true; else night=no; dark=false; fi
  e shell cmd uimode night "$night" >/dev/null
  e shell am force-stop "$PKG"
  e shell pm clear "$PKG" >/dev/null
  e shell pm grant "$PKG" android.permission.POST_NOTIFICATIONS 2>/dev/null || true
  # The app's own "Dark theme" setting (default on) overrides a light system theme.
  printf '<?xml version="1.0" encoding="utf-8" standalone="yes" ?>\n<map>\n    <boolean name="dark_theme" value="%s" />\n</map>\n' "$dark" \
    | "$ADB" -s "$SERIAL" shell "run-as $PKG sh -c 'mkdir -p shared_prefs && cat > shared_prefs/dtt_prefs.xml'"
  demo_status_bar
  e shell am start -W -n "$PKG/.MainActivity" >/dev/null
  wait_for 'Enter the code instead'

  # Pairing with the simulated camera's code (it shows the code and passphrase on screen).
  tap 'Enter the code instead'; wait_for 'Pairing code'
  local code pass
  code=$(find_node --grep "$WORK/ui.xml" 'shows (\d{6}) and the passphrase')
  pass=$(find_node --grep "$WORK/ui.xml" 'and the passphrase (\S+)')
  tap 'Pairing code'; e shell input text "$code"; back
  tap 'Wi-Fi passphrase'; e shell input text "$pass"; back
  tap 'Pair'; wait_for 'Allow'; tap 'Allow'
  wait_for 'Press Approve'; tap 'Press Approve'
  wait_for 'Open A800S'; shot pair-done 2

  # Home: the still turns into live video after a few seconds.
  tap 'Open A800S'; wait_for 'Library'
  for _ in $(seq 1 15); do has '~Live · tap' && break; sleep 1; done
  shot home 2

  # Library and a clip from the middle of the "Home → Office" drive (the map shows where).
  tap 'Library'; wait_for 'Select'; shot library 2
  local now tz t label off found=""
  now=$(e shell date +%s | tr -d '\r'); tz=$(e shell getprop persist.sys.timezone | tr -d '\r')
  t=$((now - 9 * 3600 - 50 * 60))   # FakeData: that drive started 9 h 50 min before the app did
  for _ in $(seq 1 12); do
    dump
    for off in 24 23 25 22 26; do   # minutes into the 36-min drive: moving, towards the city centre
      label=$(TZ=${tz:-UTC} date -r $((t + off * 60)) '+%-I:%M' 2>/dev/null || TZ=${tz:-UTC} date -d "@$((t + off * 60))" '+%-I:%M')
      if find_node "$WORK/ui.xml" "~Drive, $label" >/dev/null; then found="~Drive, $label"; break 2; fi
    done
    e shell input swipe 540 1900 540 900 1500; sleep 1
  done
  [ -n "$found" ] || { echo "no mid-drive clip found" >&2; return 1; }
  tap "$found"; wait_for 'Save front + rear'; shot player 5
  back; back

  # Trips: a week of drives on the simulator's synthetic routes (OSM tiles need a few seconds).
  tap 'Trips'; wait_for 'Week'; shot trips 6
  back

  # Performance: arm 0–100 km/h, then a saved result from History.
  tap 'Performance'; wait_for 'Arm'
  tap 'Reset'; sleep 1
  tap 'No test chosen'; wait_for '0–100 km/h'; tap '0–100 km/h'; wait_for 'Arm'; tap 'Arm'
  for _ in $(seq 1 150); do has 'READY' && break; sleep 1; done
  has 'READY' || { echo "Performance never armed" >&2; return 1; }
  shot perf-armed 0
  tap_until 'Cancel' 'Arm'
  tap_until 'History' 'Braking'
  wait_for '5.69 s'; tap '5.69 s'; wait_for 'Graphs'; shot perf-result 1
  back; back; back

  # Device health (the figures row on Home opens it).
  tap 'Storage'; wait_for 'Device health'; shot health 2
  back

  # Settings, then its speed-camera section.
  tap 'Settings'; wait_for 'Recording'; shot settings 2
  scroll_to 'Speed cameras' 480; shot speedcams 1
  back

  # The home-screen widget (added once; it follows the system theme).
  e shell input keyevent 3; sleep 2
  if ! has 'Widget Resize Frame for A800S' && ! has '~A800S ·' && ! has '~REC · A800S'; then
    e shell input swipe 540 1300 540 1300 1200; sleep 2
    tap 'Widgets'; wait_for 'Search'; tap 'Search'; e shell input text 'DTT'; sleep 2; back
    tap 'A800S'; wait_for '~A800S widget'
    local x y
    read -r x y < <(find_node "$WORK/ui.xml" '~A800S widget') || { echo "widget not in the picker" >&2; return 1; }
    e shell input draganddrop "$x" "$y" 300 800 2500; sleep 3
    e shell input tap 800 1300; sleep 1
  fi
  has 'Connect' && tap 'Connect'
  for _ in $(seq 1 15); do has '~REC · A800S' && break; sleep 1; done
  dump
  local wx1 wy1 wx2 wy2
  read -r wx1 wy1 wx2 wy2 < <(python3 -I -c '
import re, sys, xml.etree.ElementTree as ET
for n in ET.parse(sys.argv[1]).iter("node"):
    if n.get("content-desc") == "A800S":
        print(*re.findall(r"\d+", n.get("bounds"))); break
' "$WORK/ui.xml")
  shot widget 1
  # Crop to the widget with a margin of wallpaper, so no other app's icon is in the picture.
  magick "$WORK/raw-widget-$THEME.png" -crop "$((wx2 - wx1 + 80))x$((wy2 - wy1 + 80))+$((wx1 - 40))+$((wy1 - 40))" +repage \
    "$WORK/raw-widget-$THEME.png"
  publish widget
  e shell am force-stop "$PKG"
}

for THEME in $THEMES; do capture_theme; done

e shell settings put global sysui_demo_allowed 0
e shell am broadcast -a com.android.systemui.demo -e command exit >/dev/null
log "wrote $(ls "$OUT" | wc -l | tr -d ' ') files to $OUT ($(du -sh "$OUT" | cut -f1))"
