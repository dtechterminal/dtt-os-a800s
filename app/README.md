# DTT phone app (Android)

The Android app for the A800S running DTT OS: Kotlin, Jetpack Compose, Material 3 Expressive.
It implements the Draft 3 design (design/) against API v1 (docs/API.md).

## Status

Skeleton with every screen working in the emulator against a simulated camera, and the real
path wired end to end: the connection layer (CDM, app-only Wi-Fi link) and `CoreCameraRepository`
on the Rust `dtt-core` client through UniFFI. None of it has run on a phone or against a camera yet.

| Area | State |
|---|---|
| Screens: Home, Live, Library, Viewer, Trips, Health, Settings, System, Update, pairing (Pair → PairAllow → PairCode → PairDone) | Work on the fake |
| UI-10 picture lifecycle (stills 2–5 s, live after tap or 8 s, nothing when the sheet is up, another screen is on top or the app is in the background) | Unit-tested on the fake |
| Connection layer: CDM, `WifiNetworkSpecifier`, foreground service, QS tile, Glance widget | Written; needs a phone |
| Car Bluetooth and Android Auto triggers | Stubs behind settings; untested |
| Android Auto (Car App Library, IoT category) | Status grid, actions, alerts; the parked-only camera view refuses (no parked signal yet) |
| `CoreCameraRepository` | Real for hello, pairing, events (resume), status, stills, files, download, moments, settings, time. The rest answers `not_supported` and is hidden through the feature flags |

## Build

JDK 17 comes from the Gradle daemon toolchain (`gradle/gradle-daemon-jvm.properties`), so any
JDK can start Gradle. If your shell's `JAVA_HOME` is stale, use `JAVA_HOME=$(/usr/libexec/java_home)`.

```sh
cd app
./gradlew assembleDebug testDebugUnitTest lint      # what CI should run
./gradlew assembleDebug -Pdtt.camera=core           # real camera path (default: fake)
```

The build needs `../core/android/` (git-ignored): the UniFFI Kotlin bindings and
`libdtt_core.so` for arm64-v8a, armeabi-v7a and x86_64. Nothing from there is copied into
app/; `core-bridge` adds both directories to its source sets. If they are missing, the build stops at
`:core-bridge:checkCoreOutputs` and says what to run. Produce them with the commands in
core/README.md ("Android libraries and Kotlin bindings") or with the opt-in task:

```sh
./gradlew :core-bridge:buildCore    # cargo ndk (3 ABIs, API 29) + host build + uniffi-bindgen
```

It needs the Rust Android targets, cargo-ndk 4.1.2 and NDK 30 (`ANDROID_NDK_HOME`, else
`sdk.dir/ndk/30.0.16248370`). `-Pdtt.core.bindingsDir=` and `-Pdtt.core.jniLibsDir=` override the
locations.

`dtt.camera` (gradle.properties, default `fake`) picks the repository and link:

| | `fake` | `core` |
|---|---|---|
| Repository | `FakeCameraRepository` (camera module) | `CoreCameraRepository` (core-bridge, dtt-core) |
| Link | `SimulatedCameraLink` | `AndroidCameraLink` (CDM + `WifiNetworkSpecifier`) |
| Runs on | emulator | phone + A800S with DTT OS |

## Tests

TestNG on the JVM. JUnit 4 and 5 are EPL, outside the MIT/Apache/BSD rule, and that rules out
Robolectric and instrumented Compose UI tests, which depend on JUnit. The pairing UI test asked
for is therefore covered by `PairingViewModelTest` (logic and states) instead of a Compose test.

| Module | Tests | What |
|---|---|---|
| camera | 35 | Contract vectors (clip names, GPS lines), UI-10 rules, pairing rules, trips, the fake's API behaviour |
| phone | 25 | `ConnectionManager` (state mapping, grace period, reconnect backoff, time sync, unpair), `PairingViewModel` (happy path, short code, wrong code, 5 wrong codes, BSSID mismatch, declined chooser, closed window), `PictureController` (UI-10 on Home), library grouping |
| core-bridge | 7 | dtt-core records → app model, settings JSON, error mapping, IP-literal rule. Never loads the native library |
| core-bridge, opt-in | 6 | `CoreHostSmokeTest`, group `host`: see below |

`./gradlew testDebugUnitTest` runs all of them except the opt-in group. Unit tests stay on the
fake and do not need `libdtt_core`.

**Host smoke test (no phone).** It loads a host build of `libdtt_core` through JNA and drives
`CoreCameraRepository` against an in-process HTTP stand-in for the camera. That covers the UniFFI
checksums, hello, signed status (the `Dtt-Key-Id`, `Dtt-Epoch`, `Dtt-Timestamp`, `Dtt-Nonce` and
`Dtt-Signature` headers are present), still with ETag and 304, files, a typed settings PATCH,
refused connection → `not_connected`, and the free functions.

```sh
CARGO_TARGET_DIR=/tmp/dtt-host cargo rustc -p dtt-core --lib --features uniffi --crate-type cdylib   # from the repo root
./gradlew :core-bridge:testDebugUnitTest -Pdtt.core.hostLibDir=/tmp/dtt-host/debug
```

It cannot test `android_setsocknetwork`. On a non-Android host core refuses a network handle, so
the test binds with handle 0, which means none.

## Architecture

```
app/
  camera/       Kotlin/JVM. CameraRepository (mirrors API v1), the model, FakeCameraRepository,
                pure logic: ClipNames, GpsLines, Trips, PictureRules (UI-10), PairingRules, TimeSyncPolicy
  core-bridge/  Android library. CoreCameraRepository + CoreMapping on dtt-core's UniFFI bindings
                (../core/android/kotlin) and libdtt_core.so (../core/android/jniLibs), JNA
  phone/        The app. connection/ (CameraLink, AndroidCameraLink, SimulatedCameraLink,
                ConnectionManager, CameraConnectionService, ConnectTileService, Triggers),
                data/ (Keystore pairing store, prefs), ui/ (screens + view models, Nav3), widget/ (Glance),
                car/ (Car App Library)
```

- **Repository.** `CameraRepository` mirrors API v1: hello, pairing steps, events as a
  `Flow<CameraUpdate>` (merged state plus events), status, still with ETag, live, files,
  download, moments, Not an event, Incident pack, settings, actions, time and update.
- **Fake.** `FakeCameraRepository` keeps camera state, events, the pairing window with its display
  code, still frames from generated sample JPEGs (24 frames, labelled SIMULATED), live as JPEG
  frames, clips and GPS logs for 14 trips over a week, heat steps, update install and a simulated
  Incident pack. System → "Simulated camera" opens pairing and triggers impacts, heat, rear-camera
  unplug and loss of range.
- **Core.** `CoreCameraRepository` calls the blocking `DttClient` on `Dispatchers.IO` and
  exposes Flows. `bind()` passes `LinkBinding.networkHandle`, which the link layer takes from
  `Network.getNetworkHandle()`, as `ClientConfig.networkHandle`. Core then binds every HTTP and
  WebSocket socket to the app-only Wi-Fi before connecting. The address must be an IP literal
  (192.168.1.1), and `bind()` rejects anything else. Events run on `DttEventSocket`
  with `cursorOnMessage` resume, `reconnectDelayMs` backoff and a `disconnect()` on cancel; core
  holds the socket lock while reading, so cancel takes effect after the next message (at most a
  15 s heartbeat). `hello()` keeps only the features this repository implements, so screens
  hide live, GPS/trips, Not an event, Incident pack, actions and updates until core's client has
  them.
- **Connection.** `ConnectionManager` holds the link while the UI, the service or the car wants
  it. Reasons: UI (10 s grace), SERVICE, CAR. It joins (`CameraLink.join`), binds the repository,
  reads hello, collects events with a link-lost watcher, sets the time per API §10.3, backs off
  1, 2, 4, 8, 15 s and remembers "last seen" for Home, the widget and the tile.
  `AndroidCameraLink`:
  - CDM `WifiDeviceFilter` with `^DTT-A800S-[0-9A-F]{4}$`;
  - `WifiNetworkSpecifier` with SSID, pinned BSSID and passphrase (an open network during the
    pairing window), no `NET_CAPABILITY_INTERNET`, so mobile data keeps the default route;
  - `Network.getNetworkHandle()` passed to the repository.
- **Pairing.** CDM chooser (PairAllow), join the open network, hello (window open?), six-digit
  code, `pair` in core (SPAKE2 + sealed bundle), check the bundle BSSID against the CDM
  association, `confirm`, Keystore-wrapped store (AES-256-GCM, `noBackupFilesDir`).
- **UI.** Navigation 3 hub (Home is the root, no tab bar). The view models are scoped per
  entry. Home has the picture (front, rear PiP) and one sheet, resting or raised. Accessibility:
  content descriptions on pictures and icons, headings, 48 dp minimum touch targets, state
  descriptions, live regions for pairing errors, and sp type throughout (dynamic type).

## What needs a phone

The CDM chooser and association, the `WifiNetworkSpecifier` join (including STA+STA on 31+, the
pinned BSSID and the open pairing network), `android_setsocknetwork` socket binding, foreground
service start rules and `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`, the car
Bluetooth and Android Auto triggers, the QS tile and widget pin prompts, the Android Auto session
(DHU or a car), and everything against a real camera: signing with camera time, events resume,
downloads and stills. `x86_64` libraries are included, so the core path can start in an emulator,
but the emulator has no camera Wi-Fi.

## Toolchain (checked live on 18 Dec 2026)

| Item | Version | Source |
|---|---|---|
| Gradle | 9.9.4 (wrapper and distribution SHA-256 verified) | https://services.gradle.org/versions/current |
| Android Gradle Plugin | 9.5.3 (built-in Kotlin; 9.6.0 is rc) | https://dl.google.com/dl/android/maven2/com/android/tools/build/gradle/maven-metadata.xml |
| Kotlin | 2.5.0 | https://repo.maven.apache.org/maven2/org/jetbrains/kotlin/kotlin-gradle-plugin/maven-metadata.xml |
| JDK | 17 (daemon toolchain, auto-provisioned) | gradle/gradle-daemon-jvm.properties |
| compileSdk / targetSdk / minSdk | 37.2 / 37 / 29; build-tools 37.0.0 | https://dl.google.com/android/repository/repository2-3.xml |
| Compose BOM | 2026.12.00 (Compose 1.13.1, material3 1.5.0) | https://dl.google.com/dl/android/maven2/androidx/compose/compose-bom/maven-metadata.xml |
| activity / core-ktx | 1.13.0 / 1.20.0 | https://dl.google.com/dl/android/maven2/androidx/activity/activity-compose/maven-metadata.xml, …/androidx/core/core-ktx/maven-metadata.xml |
| lifecycle | 2.11.1 (2.12.0 is rc) | https://dl.google.com/dl/android/maven2/androidx/lifecycle/lifecycle-runtime-compose/maven-metadata.xml |
| navigation3 | 1.2.2 | https://dl.google.com/dl/android/maven2/androidx/navigation3/navigation3-ui/maven-metadata.xml |
| Car App Library | 1.8.0 (1.9 is alpha) | https://dl.google.com/dl/android/maven2/androidx/car/app/app/maven-metadata.xml |
| Glance | 1.2.0 | https://dl.google.com/dl/android/maven2/androidx/glance/glance-appwidget/maven-metadata.xml |
| kotlinx-coroutines / serialization | 1.11.0 / 1.13.0 | https://repo.maven.apache.org/maven2/org/jetbrains/kotlinx/kotlinx-coroutines-core/maven-metadata.xml, …/kotlinx-serialization-json/maven-metadata.xml |
| TestNG | 7.12.0 | https://repo.maven.apache.org/maven2/org/testng/testng/maven-metadata.xml |
| JNA | 5.17.0, pinned by core/README.md (newest: 5.19.1) | https://repo.maven.apache.org/maven2/net/java/dev/jna/jna/maven-metadata.xml |

## Material 3 Expressive (material3 1.5.0)

Checked against the release notes
(https://developer.android.com/jetpack/androidx/releases/compose-material3) and the jar.

- **Stable, used here:** `MaterialExpressiveTheme`, `MotionScheme.expressive()`, `ButtonGroup`
  (Home: Photo, Lock clip and Mic), `ToggleButton`, `SplitButtonLayout` (Viewer: Save ▾),
  `HorizontalFloatingToolbar` (Live), `LinearWavyProgressIndicator` and
  `CircularWavyProgressIndicator` (downloads, update, connecting), the expressive `ListItem`,
  and the flexible top app bars.
- **Still `@ExperimentalMaterial3ExpressiveApi`, not used:** `LoadingIndicator` and
  `ContainedLoadingIndicator` (the app uses the wavy indicators), `MaterialShapes`,
  `AppBarWithSearch`, carousel parallax, and the standalone `BottomSheet`. Home's sheet is a plain
  animated two-height surface, not `BottomSheetScaffold`.

## Licences

All dependencies are Apache-2.0, MIT or BSD, with these notes:

- UniFFI's runtime is MPL-2.0, the approved D13 exception. It is inside libdtt_core.
- JNA is Apache-2.0 OR LGPL-2.1; the app uses it under Apache-2.0.
- Car App brings Guava (Apache-2.0). Glance brings a shaded protobuf (BSD-3-Clause).
- TestNG's dependencies are slf4j (MIT), jcommander (Apache-2.0) and jquery (MIT).

There is no analytics, no crash reporting, no Google Play Services dependency, and no network
library for the camera API: dtt-core is the only client.

## Evidence (18 Dec 2026, this machine)

- `./gradlew assembleDebug testDebugUnitTest lint`: BUILD SUCCESSFUL. 67 tests, 0 failures.
  Lint reports "No issues found" for phone, core-bridge and camera.
- The debug APK carries `libdtt_core.so` and `libjnidispatch.so` for arm64-v8a, armeabi-v7a and
  x86_64. Every LOAD segment is 16 KB aligned (`llvm-readelf -l`).
- `assembleDebug -Pdtt.camera=core` builds. With `-Pdtt.core.jniLibsDir=/nonexistent` the
  build stops with the "outputs are missing" message.
- The host smoke test passes 6 of 6 against a host build of dtt-core.
- `./gradlew :core-bridge:buildCore` rebuilt `core/android/`. The bindings and all three
  `.so` files came out byte-identical (SHA-256) to the ones the core workstream delivered.

Justified lint suppressions:

- core-bridge/lint.xml: `NewApi` in the generated bindings only. UniFFI probes for
  `java.lang.ref.Cleaner` with `Class.forName` and falls back to JNA's cleaner below API 33.
  The clean fix is upstream: generate with `android_cleaner = true`.
- camera/lint.xml: `NewerVersionAvailable` for JNA, which is pinned.
- phone: `ExportedService` on the car app service, because hosts are checked by `HostValidator`.
  `UnusedAttribute` for the widget's `targetCell*`, which is ignored below API 31.

## Limitations

- **No video.** The Viewer shows the thumbnails and offers save and share, but does not play
  clips. Live on a real camera (fMP4 over the API) needs a MediaCodec pipeline; the fake's live
  is JPEG frames.
- **Core client gaps.** Live, event history, files summary, thumbnails, delete, GPS logs (so no
  Trips), Not an event, Incident pack, actions and updates are not in dtt-core's client yet.
  `CoreCameraRepository` answers `not_supported` for them, and their features are filtered out
  of hello. Downloads report only start and done, because core has no progress callback.
- **Unpair** forgets the camera on the phone (Keystore key, CDM association). It does not yet
  revoke the key on the camera; that needs the `clients` endpoints.
- **Triggers.** Car Bluetooth and Android Auto auto-connect are stub-level and untested.
  "Connect when driving starts" is disabled, because it would need Play services activity
  recognition.
- **Android Auto.** The camera view refuses: the app cannot read the parked state, and IoT
  templates have no video surface.
- **Trips** are computed on the phone (a placeholder until core does them, D12). Place names
  exist only for the fake.
- **Compose UI tests** are not possible under the licence rule (see Tests).
- The application id `dtt.a800s` is a placeholder.
