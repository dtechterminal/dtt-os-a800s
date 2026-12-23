<div align="center">

<img src="docs/images/icon.svg" width="96" height="96" alt="DTT Dashcam icon">

# DTT Dashcam

**Open firmware and an Android app for the 70mai A800S dash cam: no account, no cloud, no telemetry.**

[![rust](https://github.com/dtechterminal/dtt-os-a800s/actions/workflows/rust.yml/badge.svg)](https://github.com/dtechterminal/dtt-os-a800s/actions/workflows/rust.yml)
[![android](https://github.com/dtechterminal/dtt-os-a800s/actions/workflows/android.yml/badge.svg)](https://github.com/dtechterminal/dtt-os-a800s/actions/workflows/android.yml)
[![release](https://github.com/dtechterminal/dtt-os-a800s/actions/workflows/release.yml/badge.svg)](https://github.com/dtechterminal/dtt-os-a800s/actions/workflows/release.yml)
[![latest release](https://img.shields.io/github/v/release/dtechterminal/dtt-os-a800s?sort=semver&display_name=tag)](https://github.com/dtechterminal/dtt-os-a800s/releases/latest)
[![licence: MIT OR Apache-2.0](https://img.shields.io/badge/licence-MIT%20OR%20Apache--2.0-blue)](#licence)
<br>
[![Rust 1.100.1](https://img.shields.io/badge/Rust-1.100.1-b7410e?logo=rust)](rust-toolchain.toml)
[![Kotlin 2.5.0](https://img.shields.io/badge/Kotlin-2.5.0-7f52ff?logo=kotlin&logoColor=white)](app/gradle/libs.versions.toml)
[![Android 10+](https://img.shields.io/badge/Android-10%2B%20·%20target%20API%2037-3ddc84?logo=android&logoColor=white)](app/README.md)
[![Android Auto](https://img.shields.io/badge/Android%20Auto-Car%20App%20Library%201.8-4285f4)](app/README.md#android-auto)

</div>

> [!WARNING]
> **Unofficial firmware, use at your own risk.** DTT Dashcam is an independent project. It is not made,
> endorsed or supported by 70mai or SigmaStar, and installing it may void your warranty. It never writes the
> camera's bootloader, so the stock SD-card update can always [put the original firmware
> back](#going-back-to-stock), but you are responsible for your camera and for anything it records.

DTT Dashcam is the dash cam member of the DTT OS family. It replaces everything on the camera above
the bootloader with our own system, written in Rust, and pairs it with a Material 3 Expressive
Android app that talks only to the camera, over the camera's own Wi-Fi. Your clips stay on your SD
card and your phone. Nothing is sent anywhere else.

It runs on the **A800S-1** (front 4K camera with the rear camera) on stock firmware 2.2.31ww. It is
early software: see [Status](#status) for what has run on a real camera and what has only run in
simulation.

## Contents

- [Why update from stock](#why-update-from-stock)
- [Features](#features)
- [Screenshots](#screenshots)
- [Install](#install)
- [Build from source](#build-from-source)
- [Project layout](#project-layout)
- [Documentation](#documentation)
- [Status](#status)
- [Contributing and reporting problems](#contributing-and-reporting-problems)
- [Licence](#licence)
- [Trademarks](#trademarks)

## Why update from stock

The A800S has a good sensor, GPS, a speaker, a screen and Wi-Fi. The stock software uses them to
record, and little else. DTT Dashcam keeps the 4K front and 1080p rear recording and puts the rest to work.

**The short version**

- 🚗 **Your dash cam on the car's screen.** Live front and rear video in Android Auto, beside the map
  or in full screen.
- ⏱️ **A performance meter you already own.** 0–100 km/h, ¼ mile, braking and laps, from ten GPS
  positions a second instead of stock's two.
- 🚨 **Speed cameras called out in time**, in eight languages, from the camera's own speaker.
- 🗺️ **Find a clip by when or where it happened:** a timeline with pictures, trips on a map, and every
  clip near a place you tap. A full 4K clip starts playing while it still downloads.
- 🔒 **Yours alone.** No account, no cloud, no tracking. No telnet left running, and a password that
  can't be guessed.

| | Stock (2.2.31ww) | DTT Dashcam | |
|---|---|---|:-:|
| **Recording** | 4K front, 1080p rear | The same; 1.0.0 uses the stock recorder, our own open one follows | 🟡 |
| **Rear camera** | – | Nothing in DTT Dashcam switches it off: not heat, not a full card, not parking | ✅ |
| **Proof of an event** | Event clips | Event clips hashed as they are written and signed by the camera, so an edit shows (needs our recorder: not in use in 1.0.0) | 🟡 |
| **On your clips** | 70mai's logo above the date | The DTT OS mark or none; speed and place if you want them | ✅ |
| **Camera screen** | The stock menus | Live, Speed, Clock or Off while driving; any key saves the moment | ✅ |
| **Live view** | In the 70mai app | In our app, with picture-in-picture; the phone keeps its own internet | ✅ |
| **Android Auto** | Not offered | Live video and a rear-camera card | 🟡 |
| **Performance timing** | Not offered | Acceleration, braking, ⅛ and ¼ mile, laps, with graphs and export | 🟡 |
| **Speed-camera alerts** | Not offered | Spoken and on screen; India's list plus OpenStreetMap | 🟡 |
| **Finding a clip** | A list to download from, and a route page | Trips, timeline and *near a place*; 4K plays while it downloads | ✅ |
| **Account** | The 70mai app asks you to sign in | None, and nothing leaves the camera and your phone | ✅ |
| **Hotspot password** | 8 digits | 20 random characters, made on your camera | ✅ |
| **Remote login** | Telnet at every boot; the same SSH host keys in both firmware versions we read | None | ✅ |
| **Source code** | Closed | Open: [MIT or Apache-2.0](#licence) (the SigmaStar media drivers stay closed) | ✅ |

✅ runs on our test camera · 🟡 built and running, with road or long-run checks still to finish
([Status](#status)).

<sub>Stock column: the 2.2.31ww firmware files, [70mai's A800S page](https://70mai.com/a800s), and for the
sign-in [70mai's own reply to users](https://dashcamtalk.com/forum/threads/70mais-privacy-policy.60705/).
"Not offered" means that page doesn't list it.</sub>

### What you give up

- **Driver assistance.** Stock warns about lane departure and forward collision. DTT Dashcam doesn't.
- **Parking surveillance and time-lapse**, which stock offers with 70mai's hardwire kit. Our parking
  guard is written but has not run on a camera yet; there is no time-lapse.
- **The 70mai app**, and with it iPhone support. Our app is for Android 10 and newer.
- **Possibly your warranty.** You can [go back to stock](#going-back-to-stock) whenever you like.

If you depend on one of these today, stay on stock for now.

## Features

### 🎥 Recording you can trust
- **`recorderd`**, our own recorder: front 4K H.265 and rear 1080p H.265 into power-safe
  fragmented MP4. A power cut costs the last two to three seconds, never the clip (shown by
  simulated cuts so far).
- Loop recording, impact detection with locked **Event** clips, parking guard, and a
  hash-chained activity log of deletes, formats and settings changes.
- **Incident packs:** event clips are hashed as they are written and signed by the camera, so you
  can show later that a clip was not edited.
- The rear camera never turns off on its own: not for heat, parking, space or power.
- Every image carries both recorders. `recorderd` is what our test camera records with; the stock
  recorder stays the default in the images until the last checks are done
  ([recorderd/README.md](recorderd/README.md)).

### 📡 Live view on the phone
- A still picture every few seconds on Home, live video on a tap: the camera's own low-resolution
  stream, repackaged and never re-encoded, so recording always wins.
- Front and rear, full screen, picture-in-picture, and *Photo*, *Lock clip* and *Mic* buttons.
- The phone joins the camera's Wi-Fi **only for this app**: it keeps its own internet, and the
  camera never shows up as your Wi-Fi network.

### 🚗 Android Auto
- **A800S live**: live video beside Google Maps or in full screen, parked or driving.
- **A800S rear**: the rear camera as live artwork on the media card, with recent events.
- The app connects by itself when your car's Bluetooth or Android Auto connects
  ([app/README.md › Android Auto](app/README.md#android-auto)).

### ⏱️ Performance timing
- 0–100 km/h, 0–60 mph, rolling 80–120 km/h, ⅛ and ¼ mile with trap speed, 100–0 km/h braking with
  stopping distance, and lap timing against a reference lap.
- Timed from the camera's GPS and accelerometer, with the road grade of every run, graphs, a share
  card, and CSV/VBO export. Also on the camera's own screen ([perf/README.md](perf/README.md)).

### 🚨 Speed-camera alerts in eight languages
- English, Hindi, Spanish, Portuguese, Russian, Turkish, Polish or Persian: computer voices, in your app's language until you pick another.
- The camera speaks through its own speaker, early enough to slow down gently, then at 200, 100 and
  10 m, and shows the distance on screen. Your music and your car's audio are never touched.
- The phone keeps the list current (India: [netbus.in](https://netbus.in) plus OpenStreetMap) and
  sends it to the camera only when it changes ([speedcam/README.md](speedcam/README.md),
  [voice/README.md](voice/README.md)).

### 🎞️ A library that finds the clip
- By trip, on a **timeline** with a picture for every clip, or **near a place** you tap on the map.
- Play at once from the small copy, or the full 4K file while it still downloads. Full screen, and
  pinch to zoom.
- The map under a clip follows the car as it plays.

### 🗺️ Trips and GPS
- Trips, distance and hard braking, worked out **on your phone** from the camera's GPS logs, on
  OpenStreetMap maps.
- Every clip shows where it was recorded and how fast you were going.

### 🔒 Private by design, paired in seconds
- No account, no cloud, no telemetry, no 70mai app.
- Pair once: scan the QR code on the camera's screen, press **Allow** on the camera, done.
  SPAKE2 pairing, signed requests, a per-camera WPA2 passphrase, and a *Paired phones* list with
  per-phone removal and *Forget all*.
- Telnet, shared SSH keys and the stock network services are gone; the firewall leaves only our API
  reachable on the hotspot.

### 🔄 Updates from GitHub Releases
- The app checks this repository's [Releases](https://github.com/dtechterminal/dtt-os-a800s/releases)
  once a day and updates itself. Camera updates over Wi-Fi are built, and not yet proven on a camera.
- Camera packages are Ed25519-signed with an anti-rollback counter; APKs are checked against their
  SHA-256 and signing certificate before they are offered ([RELEASING.md](RELEASING.md)).

## Screenshots

### On the camera

The camera's own 896×512 screen, rendered by the `shell` simulator
([shell/README.md](shell/README.md); all screens in [`shell/screens/`](shell/screens/)).

<table>
  <tr>
    <td><img src="shell/screens/09-stopped-live.png" width="280" alt="Stopped: live picture with Photo, Save, Mic and Menu"></td>
    <td><img src="shell/screens/51a-moving-speed-speedcam.png" width="280" alt="Driving: speed with a speed camera 100 m ahead"></td>
    <td><img src="shell/screens/04-saved.png" width="280" alt="Saved: the current clip is locked"></td>
  </tr>
  <tr>
    <td align="center">Stopped, live picture</td>
    <td align="center">Speed camera ahead</td>
    <td align="center">Clip saved</td>
  </tr>
  <tr>
    <td><img src="shell/screens/32-approval.png" width="280" alt="Pairing: allow this phone?"></td>
    <td><img src="shell/screens/perf-06-result.png" width="280" alt="Performance: 0–100 km/h in 6.2 s"></td>
    <td><img src="shell/screens/20-menu.png" width="280" alt="Menu: camera, phone and device"></td>
  </tr>
  <tr>
    <td align="center">Approve a new phone</td>
    <td align="center">0–100 km/h result</td>
    <td align="center">Menu</td>
  </tr>
</table>

### Phone app

Taken on an Android emulator against the app's simulated camera (pictures labelled SIMULATED,
synthetic trips). They follow your GitHub theme; [docs/images/README.md](docs/images/README.md)
says how they are made.

<table>
  <tr>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/pair-done-dark.png"><img src="docs/images/app/pair-done-light.png" width="200" alt="Paired"></picture></td>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/home-dark.png"><img src="docs/images/app/home-light.png" width="200" alt="Home with live view"></picture></td>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/library-dark.png"><img src="docs/images/app/library-light.png" width="200" alt="Library"></picture></td>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/player-dark.png"><img src="docs/images/app/player-light.png" width="200" alt="Clip player with map"></picture></td>
  </tr>
  <tr>
    <td align="center">Paired</td>
    <td align="center">Home, live view</td>
    <td align="center">Library</td>
    <td align="center">Clip player</td>
  </tr>
  <tr>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/perf-armed-dark.png"><img src="docs/images/app/perf-armed-light.png" width="200" alt="Performance, armed"></picture></td>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/perf-result-dark.png"><img src="docs/images/app/perf-result-light.png" width="200" alt="0–100 km/h result"></picture></td>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/trips-dark.png"><img src="docs/images/app/trips-light.png" width="200" alt="Trips"></picture></td>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/health-dark.png"><img src="docs/images/app/health-light.png" width="200" alt="Device health"></picture></td>
  </tr>
  <tr>
    <td align="center">Performance, armed</td>
    <td align="center">0–100 km/h result</td>
    <td align="center">Trips</td>
    <td align="center">Device health</td>
  </tr>
  <tr>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/settings-dark.png"><img src="docs/images/app/settings-light.png" width="200" alt="Settings"></picture></td>
    <td><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/speedcams-dark.png"><img src="docs/images/app/speedcams-light.png" width="200" alt="Speed-camera settings"></picture></td>
    <td colspan="2" align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/app/widget-dark.png"><img src="docs/images/app/widget-light.png" width="200" alt="Home-screen widget"></picture></td>
  </tr>
  <tr>
    <td align="center">Settings</td>
    <td align="center">Speed cameras</td>
    <td colspan="2" align="center">Home-screen widget</td>
  </tr>
</table>

<!-- Android Auto: no screenshots yet. The emulator image here only has the Android Auto stub, so
     the Desktop Head Unit cannot connect; app/README.md "Desktop Head Unit" has the steps on a phone. -->

## Install

> [!NOTE]
> **Version 1.0.0 is the first public release, and it records with the stock recorder.** Our own
> recorder is in the image but can't be switched on from the app or the camera yet; it becomes the
> default once its road checks are done. Until then, signed event clips and whatever else needs our
> recorder don't apply. Read [Status](#status) too: some parts have run only on our own camera, and
> some only in simulation.

Two parts: DTT Dashcam goes onto the camera **by SD card**, and the app onto your phone. The app then keeps
itself up to date from this repository's [GitHub Releases](https://github.com/dtechterminal/dtt-os-a800s/releases).

> [!IMPORTANT]
> Read [Going back to stock](#going-back-to-stock) first, and keep the official firmware file. The
> camera only installs an SD-card update on **DC power** (car or USB power, not the battery alone).
> Don't cut power while the update runs.

### 1. First install, by SD card

You need the camera on stock firmware **2.2.31ww**, a microSD card, and **your own copy of the official
2.2.31ww update file** (`FW_DR2800.bin`, downloaded from 70mai). DTT Dashcam never distributes 70mai files:
the installer builds the SD image from your copy, keeping only the stock kernel and the media drivers
our recorder still needs, and tells you whether your file is the supported stock image.

```sh
# The slot image is a release asset: dtt-dashcam-X.Y.Z-slot.img (see RELEASING.md for every asset).
cargo run --release -p dtt-fwpack -- vendor FW_DR2800.stock.bin out/
cargo run --release -p dtt-fwpack -- pack --stock FW_DR2800.stock.bin \
    --slot dtt-dashcam-X.Y.Z-slot.img --vendor out/vendor.sqfs \
    --boot-env stock --mma-heap 0x10000000 -o FW_DR2800.bin
cargo run --release -p dtt-fwpack -- check FW_DR2800.bin
```

Keep the two options `--boot-env stock --mma-heap 0x10000000`: this is the set-up our own camera has run
every day. The packer's default, `--boot-env ab`, prepares the camera for updates over Wi-Fi, but it has run
only in our emulator so far, never on a camera. Until it has, camera updates go by SD card, the same way
as this first install; the app says so when it finds one.

Then:

1. Copy the new `FW_DR2800.bin` to the root of the card, and nothing else of ours.
2. Put the card in the camera and power it from DC. The bootloader installs the image and restarts.
3. When the camera records again, take the card out and delete `FW_DR2800.bin` from it.

The image writes only the kernel, our system and the vendor image; it never writes IPL, IPL_CUST,
UBOOT, CIS or the factory data. [tools/fwpack/README.md](tools/fwpack/README.md) has the details and
a browser build of the same packer.

### 2. The app

Install **both** APKs from the [latest release](https://github.com/dtechterminal/dtt-os-a800s/releases/latest)
(Android 10 or newer): `dtt-a800s-full-X.Y.Z.apk` (the app) and `dtt-a800s-live-X.Y.Z.apk` (the
Android Auto live view). Open **DTT Dashcam**, scan the QR code the camera shows under *Menu › Phone › Pair a
phone*, and press **Allow** on the camera.

The apps are distributed on GitHub only, never on Google Play. In a real car, Android Auto lists
sideloaded apps only with its developer setting **Unknown sources** turned on
([app/README.md › Distribution and set-up](app/README.md#distribution-and-set-up)).

### 3. Updates

The app checks the latest release once a day (or *Check now*) and installs its own update after checking
the APK's SHA-256 and signing certificate. For now, update the camera by SD card, as in step 1.

Camera updates from the app are built, but wait for a first proof on a real camera: they need the
packer's `--boot-env ab` set-up (step 1). With it, the camera verifies the package's signature and its anti-rollback counter before it
installs, and goes back to the previous version if the new one doesn't start.

### Going back to stock

The camera's bootloader is never modified, so its own recovery always works:

1. Put the **official** `FW_DR2800.bin` and an empty file named `FORCEUPD.txt` on the root of the card.
2. Power the camera from DC and let the stock update run. It rewrites the whole firmware and resets
   the camera's settings.
3. When it records again, delete both files from the card. Uninstall the DTT apps from your phone.

The stock update path is documented with evidence in [docs/PLAN.md §8](docs/PLAN.md#8-recovery) and
[docs/research/a800s-firmware.md](docs/research/a800s-firmware.md).

## Build from source

Toolchains: Rust from [`rust-toolchain.toml`](rust-toolchain.toml) (installed by rustup), JDK 17 and
the Android SDK for the app, NDK 30 and `cargo-ndk` for the app's native library, Docker for the
camera image. [docs/research/toolchain.md](docs/research/toolchain.md) lists the versions.

```sh
git clone https://github.com/dtechterminal/dtt-os-a800s && cd dtt-os-a800s

cargo test --workspace                                   # every Rust component, on the host
cargo run -p shell --bin shell-sim -- shell/sim/screens.script /tmp/screens   # camera screens as PNG
os/build.sh                                              # the camera image (Buildroot in Docker)

cd app
./gradlew :core-bridge:buildCore assembleDebug           # the app, on a simulated camera
./gradlew assembleDebug -Pdtt.camera=core                # the app, for a real camera
```

The debug app runs entirely against a simulated camera on an emulator: live pictures, clips, trips,
pairing and updates included ([app/README.md › Build](app/README.md#build)).

## Project layout

| Directory | What |
|---|---|
| [`recorderd/`](recorderd/) | The recorder: front and rear capture, power-safe clips, events, Incident hashing |
| [`camweb/`](camweb/) | The camera's local API and web UI, the only thing reachable on its hotspot |
| [`shell/`](shell/) | The camera's display UI and its simulator ([`shell/screens/`](shell/screens/)) |
| [`powerd/`](powerd/), [`netd/`](netd/) | Power, heat, ignition and parking; Wi-Fi hotspot, home Wi-Fi and firewall |
| [`perf/`](perf/), [`speedcam/`](speedcam/), [`voice/`](voice/) | Performance timing, speed-camera alerts, voice prompts (eight languages) |
| [`updater/`](updater/), [`supervisor/`](supervisor/) | Signed updates with anti-rollback; service supervision |
| [`dtt/`](dtt/) | The single static binary that holds the camera daemons |
| [`core/`](core/) | Shared Rust library: API client, pairing, signing, clip and GPS parsing; Kotlin bindings |
| [`app/`](app/) | The Android app (Kotlin, Jetpack Compose), widget, Quick Settings tile and Android Auto |
| [`os/`](os/) | The Buildroot image: init, configuration, no telnet, SSH or flash tools |
| [`stockbridge/`](stockbridge/) | Phase 1 bridge between our display and the stock recorder |
| [`contracts/`](contracts/) | Shared identifiers and test vectors ([docs/CONTRACTS.md](docs/CONTRACTS.md)) |
| [`tools/`](tools/) | SD image packer, release tools, emulator, benchmarks, firmware research helpers, screenshots |
| [`docs/`](docs/) | Plan, decisions, API, research and test records |
| [`design/`](design/), [`spikes/`](spikes/) | Design notes; throwaway experiments |

## Documentation

| Document | What |
|---|---|
| [docs/PLAN.md](docs/PLAN.md) | Goals, hardware, components, phases and security model |
| [docs/DECISIONS.md](docs/DECISIONS.md) | Every decision, with its date and reason |
| [docs/API.md](docs/API.md) | The camera's local API (v1) |
| [docs/CONTRACTS.md](docs/CONTRACTS.md) | Identifiers, file names and formats shared by camera and app |
| [RELEASING.md](RELEASING.md) | How releases are built, signed and found by the app |
| [docs/research/](docs/research/) | What the stock firmware does, with evidence |
| [docs/BOOT-TIERS.md](docs/BOOT-TIERS.md) | Boot order and timing on the camera |
| [docs/RECORDERD-VALIDATION.md](docs/RECORDERD-VALIDATION.md) | How `recorderd` is validated before it becomes the default |
| [docs/PERFORMANCE-PARITY.md](docs/PERFORMANCE-PARITY.md) | Performance mode against dedicated timers |
| [docs/CAMERA-ISSUES.md](docs/CAMERA-ISSUES.md) | Issues found on the camera, and their fixes |
| [docs/PHASE0.md](docs/PHASE0.md) | The read-only groundwork: backup, measurements, recovery test |
| [app/README.md](app/README.md) | The Android app in depth, including Android Auto and the Desktop Head Unit |
| [docs/images/README.md](docs/images/README.md) | How the screenshots in this README are made |

Each component's own README states its status, how to build and test it, and the evidence.

## Status

| Part | State |
|---|---|
| Camera system | Runs on our test camera every day: our init, Wi-Fi, API, screen, power and heat |
| `recorderd` | Records front 4K and rear 1080p on our test camera. The drive of 20 December had choppy clips; the causes are fixed and a second drive is due. Release 1.0.0 records with the stock recorder |
| Android app | Runs on a phone (Galaxy S23 Ultra) with a real camera |
| Android Auto | Ran in a real car on 20 December, with choppy video. The causes are fixed and a second drive is due |
| Performance | 10 GPS positions a second measured on the camera; runs against a reference on the road are still to do |
| Speed-camera alerts | Built and tested; the spoken distances still need checking on the road |
| Parking guard, switching off with the ignition | Written and tested in simulation only |
| Updates and releases | Signing, packages and the release workflow are built and tested; over-the-air camera updates are still to be proven on a camera. The first public release is 1.0.0 |

<!-- TODO(owner): refresh this table at each release. -->

## Contributing and reporting problems

Bug reports, measurements from your own camera and pull requests are welcome.

- **Something wrong?** In the app, open *Settings › System › Diagnostics › Report a problem*. It
  collects the app's, Android Auto's and the camera's recent logs, removes GPS positions, Wi-Fi
  names and passwords, pairing codes and device identifiers, shows you everything before you
  share it, and opens a prefilled [issue](https://github.com/dtechterminal/dtt-os-a800s/issues/new/choose)
  (camera, app or Android Auto form). Attach the saved zip to the issue. What is collected and
  removed: [`docs/DIAGNOSTICS.md`](docs/DIAGNOSTICS.md).
- **Before you attach anything:** clips, GPS logs and screenshots can show where you live and drive,
  number plates, and your camera's Wi-Fi name. Never post a pairing code or Wi-Fi passphrase.
- **Code:** each component's README says how to build and test it; CI runs `cargo fmt`, `clippy`,
  tests, `cargo deny` and `cargo audit` for Rust, and the unit tests and lint for the app.
  Dependencies must be MIT, Apache-2.0 or BSD licensed (exceptions are listed in
  [docs/DECISIONS.md](docs/DECISIONS.md)).
- **Ground rules:** never write the camera's boot chain (IPL, IPL_CUST, UBOOT, CIS); never commit
  70mai firmware images or files extracted from them; never reverse-engineer or reuse the official
  70mai app's signing. Our app talks only to our own API.

## Licence

DTT Dashcam is dual-licensed under [MIT](LICENSE-MIT) **or** [Apache-2.0](LICENSE-APACHE), at your
option. Unless you say otherwise, any contribution you submit is licensed the same way.

Third-party material keeps its own licence:

| Material | Licence |
|---|---|
| Fonts: Google Sans and Google Sans Flex (app and camera screen), Roboto (camera screen) | SIL Open Font License 1.1; Roboto Apache-2.0 (texts in `shell/assets/fonts/` and the app's `assets/licenses/`) |
| Voice clips, rendered with Kokoro-82M, Ava-82M (Persian) and Piper voices (Russian, Turkish, Polish) | Kokoro and Ava Apache-2.0; Russian from the SOVA Dataset (Virtual Assistant, LLC) and Hi-Fi TTS, CC BY 4.0; Turkish from the Antalia corpus (Patientdesk.ai), CC BY 4.0; Polish from The MC Speech Dataset, CC0 ([voice/README.md](voice/README.md#voices-and-licences)) |
| Map styles (`@versatiles/style`) and map data | MIT with CC0 metadata; map data © OpenStreetMap contributors, ODbL |
| Our kernel modules (`os/board/a800s/modules/`, lab images only) | GPL-2.0, text in each module's `COPYING` |
| GPL and other open-source components of the firmware image (Buildroot userland) | Their own licences, listed per release in `dtt-dashcam-X.Y.Z-legal-manifest.csv`; their source archives are to be attached to each release |
| Rust and Android dependencies | MIT, Apache-2.0 or BSD, with the exceptions in [docs/DECISIONS.md](docs/DECISIONS.md) (UniFFI, MPL-2.0) and [app/README.md › Licences](app/README.md#licences) |

<!-- TODO(owner): release.yml publishes the legal manifest but not yet the sources
     (Buildroot `make legal-info` sources); attach them to each release so the row above holds. -->

## Trademarks

DTT Dashcam is an independent project. It is not made, endorsed or supported by 70mai or SigmaStar.
"70mai" and "A800S" are their owners' trademarks and are used here only to say which camera DTT Dashcam
runs on. This repository holds no 70mai firmware images, binaries, logos or artwork; the first
install is built from the camera owner's own 70mai firmware file. The camera pictures in the app
and in these screenshots are our own 3D render.
