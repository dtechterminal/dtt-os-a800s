# Images

Pictures used by the top-level README.

| Path | What | Made by |
|---|---|---|
| `icon.svg`, `icon.png` | The app's launcher icon as a rounded square | Same drawing as `ic_launcher_foreground.xml` on `ic_launcher_background.xml` (`app/phone/src/main/res/drawable`): the DTT mark of `shell/assets/logo/dtt-logo-paths.json` on a gradient. `camweb/web/icon.svg` is the same file; the PNG is a 256x256 render of the SVG |
| `app/*-dark.png`, `app/*-light.png` | Phone app screenshots, dark and light | `tools/screenshots/app.sh` (below) |
| `../../shell/screens/*.png` | The camera's own screen | The `shell` simulator: `cargo run -p shell --bin shell-sim -- shell/sim/screens.script shell/screens` (shell/README.md) |

## Phone app screenshots

```sh
tools/screenshots/app.sh                     # build, boot an emulator, capture both themes, shut down
tools/screenshots/app.sh --no-build          # reuse app/phone/build/outputs/apk/full/debug
tools/screenshots/app.sh --serial emulator-5554 --keep --theme dark   # an emulator already running
```

What it does:

1. Builds the debug app with the simulated camera (`-Pdtt.camera=fake`, the default; app/README.md
   "Build"), unless `--no-build`.
2. Boots its own headless AVD (`dtt_screens`, created from the newest installed `google_apis`
   system image as a Pixel 8, 1080×2400) on `emulator-5584`, unless `--serial` names a running
   emulator. It refuses anything that is not an emulator, names the serial on every `adb` call, and
   never touches a physical device.
3. Puts the status bar in demo mode (9:00, full battery and Wi-Fi, no notifications).
4. For each theme: clears `dtt.a800s` **on the emulator**, sets the system night mode and the app's
   *Dark theme* setting, pairs with the simulated camera's on-screen code, then walks Home, Library,
   a clip, Trips, Performance (armed, then a saved 0–100 km/h result), Device health, Settings and
   its Speed cameras section, and the home-screen widget (cropped so no other app's icon shows).
   Screens are found through `uiautomator dump` by their text (`tools/screenshots/ui.py`), so a
   renamed button makes the script stop with the list of what was on screen.
5. Halves each capture to 540×1200 and reduces it to a 256-colour PNG with ImageMagick
   (`-dither FloydSteinberg -colors 256`), about 100 KB each.

Needs `ANDROID_HOME` (default `~/Library/Android/sdk`) with the emulator and a system image,
`python3` and ImageMagick 7 (`magick`). One run takes about ten minutes, most of it the build.

## What may appear in a picture

Everything comes from the simulated camera (`app/camera/.../fake/FakeData.kt`): video frames are
generated drawings labelled SIMULATED; the camera's Wi-Fi name, pairing code and passphrase are the
simulator's fixed samples; trips follow the simulator's synthetic routes between a central Bengaluru
point, a neighbourhood centre and the airport (OpenStreetMap roads, routed once and committed); maps
are OpenStreetMap. Check every new picture before committing it anyway: no real location, number
plate, network name, person's name, e-mail address or pairing code. Pictures from a real camera or
phone never go in this directory.

**Android Auto** is not covered: the emulator's system image only ships the Android Auto stub, so
the Desktop Head Unit cannot connect to it. app/README.md "Desktop Head Unit" has the manual steps
with a phone; `screenshot auto.png` in the DHU console saves the car screen.
