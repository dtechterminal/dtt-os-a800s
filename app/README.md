# DTT phone app (Android)

The Android app for the A800S running DTT OS: Kotlin, Jetpack Compose, Material 3 Expressive.
It implements the Draft 3 design (design/) against API v1 (docs/API.md).

## Status

Skeleton with every screen working in the emulator against a simulated camera, and the real
path wired end to end: the connection layer (CDM, app-only Wi-Fi link) and `CoreCameraRepository`
on the Rust `dtt-core` client through UniFFI. None of it has run on a phone or against a camera yet.

| Area | State |
|---|---|
| Screens: Home, Live, Library, Viewer, Trips, Trip, Health, Settings, System, Update, pairing (Pair → PairAllow → PairCode → PairDone) | Work on the fake |
| OpenStreetMap maps on Trips, Trip and Viewer (MapLibre, see "Maps") | Run on a Galaxy S23 Ultra against the fake (vector, plain); the raster fallback is unit-tested only |
| UI-10 picture lifecycle (stills 2–5 s, live after tap or 8 s, nothing when the sheet is up, another screen is on top or the app is in the background) | Unit-tested on the fake |
| Connection layer: CDM, `WifiNetworkSpecifier`, foreground service, QS tile, Glance widget | Written; needs a phone |
| Car Bluetooth and Android Auto triggers | Stubs behind settings; untested |
| Android Auto (Car App Library 1.8.0, IoT category, Car API 7+) | Status grid, Mark this moment, Photo, Mic, Not an event, heads-up alerts, parked-only camera view with still pictures. Unit-tested on the fake; not yet run in the DHU (see "Android Auto") |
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
| camera | 44 | Contract vectors (clip names, GPS lines), UI-10 rules, pairing rules, trips, the fake's API behaviour, `TrackGeoTest` (map bounds and minimum span, clip segment, where a clip was recorded or the car parked, the simulated tracks on the OSRM roads within 5 m and without jumps, polyline decoding) |
| phone | 31 | `ConnectionManager` (state mapping, grace period, reconnect backoff, time sync, unpair), `PairingViewModel` (happy path, short code, wrong code, 5 wrong codes, BSSID mismatch, declined chooser, closed window), `PictureController` (UI-10 on Home), library grouping, `MapsTest` (tiles off or offline → plain, vector → raster → plain, vector failure detection, compact attribution, indigo accents on a grey wallpaper, no process network binding in the sources) |
| phone, car/ | 31 | Android Auto: the real Car App Library templates built on the JVM (board items within the grid limit, titles stable across states so updates are refreshes, FAB, click wiring through `OnClickDelegate`, parked-only flag on Camera view only, no image unless the gate is open), `ParkedGate` failing closed, alert policy and the disconnect debounce, actions against the fake through `ConnectionManager` |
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
                car/ (Car App Library), ui/map/ (MapLibre wrapper, base-map choice)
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

## Maps

OpenStreetMap maps, done the way another app of ours does them: MapLibre Native draws
OSM's Shortbread vector tiles with the same two styles, chosen by the app theme (dark by default).

**Where.** Trips (every trip in the range, start and end markers, hard-brake markers; a tap on a
row opens the trip), Trip (new screen: the route at the top, then the times, numbers and hard
brakes; the canvas has no trip screen, so the map sits at the top like Trips), and the Viewer
(where the clip was recorded: the trip's track, the clip's stretch highlighted, a marker at the
impact or at the clip's middle, or where the car was parked; a tap opens the trip). Clip places
come from `TrackGeo.clipPlace`, which matches clip times against the GPS trips.

**How.** `ui/map/TrackMap.kt` is a thin `AndroidView` around MapLibre's `MapView` (texture
mode, lifecycle forwarded). The tracks and markers are a MapLibre `GeoJsonSource` with line and
circle layers in map coordinates (`[lon, lat]`), so they stay on the roads at every zoom. Rotation
and tilt are off; the camera fits the tracks' bounds (at least 400 m across, 1.5 km in the Viewer)
and stops at zoom 16.5. maplibre-compose was not used: it is beta on Android and brings its own
native build instead of `org.maplibre.gl:android-sdk`.

**Base map** (`MapBases.choose`, unit-tested):

1. Vector: `asset://map/dark.json` or `light.json`, tiles from `vector.openstreetmap.org`
   (Shortbread v1), glyphs and sprites from `tiles.versatiles.org`.
2. Raster, if the vector map fails: `tile.openstreetmap.org` at 256 px, inverted and toned for the
   dark theme. "Fails" means the style doesn't load, its TileJSON hasn't arrived 10 s after the
   style, or 6 tile errors without one tile loading.
3. Plain, if the raster map fails too, the Settings switch is off, or the phone has no validated
   internet: the track on the theme's background colour, nothing fetched.

Attribution is one small "© OpenStreetMap" pill at the bottom end of the map (from the TileJSON,
de-duplicated); it opens https://www.openstreetmap.org/copyright. MapLibre's own attribution
button, logo and compass are off.

**Network.** Tiles go over the phone's default network. MapLibre's OkHttp client is never bound
to a network, and nothing in the app binds the process (`bindProcessToNetwork` /
`setProcessDefaultNetwork`; `MapsTest` checks the sources). The camera link is a
`WifiNetworkSpecifier` network without `NET_CAPABILITY_INTERNET`, so it never becomes the
default, and dtt-core binds only its own sockets to it (`android_setsocknetwork`). If the default
network has no validated internet (for example the phone joined some other access point by hand)
the maps go plain instead of failing.

**Privacy.** Settings → "Map tiles from OpenStreetMap", on by default. On, the map tiles that are
fetched reveal roughly where the trips were to openstreetmap.org and versatiles.org (as any map
does); off, nothing is fetched and routes are drawn on a plain background. Requests carry the
User-Agent `dtt.a800s/<version> (DTT OS app for the A800S dash cam; Android)
MapLibre-Android/13.8.0`, as OSM's tile usage policy asks. MapLibre has no telemetry (the AAR has
no telemetry classes); its location permissions are removed in the manifest. Tiles are kept in
MapLibre's ambient cache (`mbgl-offline.db` in the app's files, default size) and go with the app's data.

**Style provenance.** `phone/src/main/assets/map/{dark,light}.json` are byte-identical copies of
another app of ours' styles (13 Nov 2026; SHA-256 dark
`4c42ab56f1e2cbf549ab593bd182f831351b1211a927389a8d7867932e1357de`, light
`4e3b8ca560b11ae137492eca1cb9e9a17e5e34cbd25775ac54d641dc2ed4c54a`). That repository builds them
with `Backend/scripts/maps/build_admin_map_styles.mjs` from `@versatiles/style` 7.1.0 (MIT),
following Home Assistant's frontend (Apache-2.0); the style metadata is CC0. To regenerate, run
that script outside this repository (`npm pack @versatiles/style@7.1.0`, then
`node build_admin_map_styles.mjs ./package <outdir>`) and copy the two files.

**Simulated tracks.** The fake drives real Bengaluru roads: `camera/src/main/resources/dtt/a800s/
camera/fake/routes.polyline` holds three routes (Office → Home 7.5 km, Home → Office 7.3 km,
Home → Airport 38.9 km) fetched once on 18 Dec 2026 from the OSRM demo server
(router.project-osrm.org) and committed as encoded polylines. Route data © OpenStreetMap
contributors, available under the Open Database Licence (ODbL) 1.0,
https://www.openstreetmap.org/copyright. Nothing calls a routing service at run time. Fixes move
along the polyline with 3–5 m of smooth noise (unit test: every fix within 5 m of the road).

## Android Auto

`phone/src/main/kotlin/dtt/a800s/car/`: a templated Car App Library app in the IoT category
(`androidx.car.app.category.IOT`, `minCarApiLevel` 7). Car App Library 1.8.0 is the newest stable
release (16 Dec 2026; 1.9.0-alpha04 is alpha). `CarModel`, `ParkedGate` and `CarAlertPolicy` are
plain Kotlin; `CarTemplates` turns them into templates; `DttCarAppService.kt` holds the session
and screens; `CarHost.kt` the speed listener, alerts and pictures.

**Boards → templates**

| Board | Template | Notes |
|---|---|---|
| AutoHome | `GridTemplate`, refreshed in place | Header "A800S". Tiles in priority order: Camera (recording, cameras, link state), Storage, Heat, Photo, Mic, Camera view, Not an event, GPS, Power. The host shows as many as its grid limit (at least 6), so the first six are the board. Lock clip (Mark this moment) is the floating action button. |
| AutoAlert | Heads-up notification with `CarAppExtender` | Impact saved, heat step up, storage trouble, recording error, camera disconnected (after 20 s away; withdrawn on reconnect). One OK action; tapping opens the car app. A marked moment is a `CarToast`. |
| AutoLive | `PaneTemplate`, refreshed in place | Still picture (API §6, every 2–5 s, only while visible), Lock clip, Front/Rear. Parked only (below). |
| AutoSplitStatus, AutoSplitLive | Same templates | The host lays the app out for whatever area it gives it. There is no API for a side-pane layout or a dashboard card; the cluster display takes only `NavigationTemplate` from navigation apps. |
| Pairing needed | `MessageTemplate` | No camera paired: "pair on your phone". Moves to Home once paired. |
| Not an event | `MessageTemplate` | Confirms first, then calls the camera and pops back. |

What the board shows that templates can't:

- The status pill in the header ("Recording · connected"): a grid refresh must keep the header
  title and every tile title the same, or it counts as a new step of the five-template limit. The
  state is in the Camera tile instead, and titles never change.
- The left status column and right action column, the board's colours and type: grid items are
  uniform and the host styles them.
- A "Lock clip" label on the floating button: FABs take an icon only (`ACTIONS_CONSTRAINTS_FAB`).
- Live video, the speed readout and the corner picture-in-picture: see below.
- `AppManager.showAlert` (Car API 5) is not used: its documentation says only navigation templates
  support alerts and others cancel them. Alerts are notifications instead.

**Parked-only camera view (UI-7).** Android Auto gives a projected app no gear, parking-brake or
driving-state API; `CarInfo` offers only speed. The view therefore has two gates:

1. Entry: the Camera view tile uses `ParkedOnlyOnClickListener`, so the host runs it only when it
   knows the car is parked; while driving it shows its own "only while parked" message.
2. While open: `ParkedGate` reads the car's speed (`com.google.android.gms.permission.CAR_SPEED`,
   requested from that parked-only tap) and fails closed. No reading yet, unknown, unavailable,
   no permission or NaN all mean no picture. Any motion above 0.3 m/s (or the camera's own GPS
   above 1.5 m/s with a fix) drops the picture and closes the view.

It shows still pictures, not video. IoT templates have no video surface. Video while parked on
Android Auto is a beta category for full-screen Activity apps (not the Car App Library), limited
to early-access partners and phones on Android 17+. UI-7's live video waits for that.

**Connection.** The session starting is a connect trigger (PLAN §6, UI-6): it holds `Want.CAR`
on the shared `ConnectionManager` and starts `CameraConnectionService` (foreground,
`connectedDevice`) so `WifiNetworkSpecifier` requests are allowed from the background. Not
paired, not reachable ("tap to retry") and "pair again on your phone" (`unknown_key`,
`auth_required`, `session_expired`) are shown on the Camera tile. Actions say why they can't run
(not connected, or the feature isn't in the camera's `hello`).

**Distribution.** Sideloaded builds run in the DHU in developer mode. Android Auto's "Unknown
sources" setting does not cover Car App Library apps, so in a real car the app must come from
Play (an internal test track or Internal App Sharing is enough). For a Play listing: IoT apps may
show device state, one-touch on/off actions and event notifications while driving (IT-1); the
parked-only picture is outside IoT's driving guidance and IU-1's image rules, so expect review
questions about it.

### Desktop Head Unit (owner steps)

The DHU 2.0 is in `~/Library/Android/sdk/extras/google/auto/`. It needs a phone running Android
Auto's head unit server; it can't run without one.

1. Install the debug build on the phone: `./gradlew installDebug` (simulated camera by default).
2. On the phone: Settings › Apps › Android Auto › Additional settings in the app. Under About, tap
   **Version and permission info** 10 times and accept **Allow development settings?**
3. Android Auto overflow menu: **Start head unit server**. Under **Previously connected cars**,
   keep **Add new cars to Android Auto** on.
4. Optional, developer settings: **Unknown sources** (needed for non-Car-App-Library app types
   only) and **Enable debug overlay** (shows the template step count).
5. Connect the phone over USB, unlock it, then on the Mac:

   ```sh
   adb forward tcp:5277 tcp:5277
   cd ~/Library/Android/sdk/extras/google/auto
   ./desktop-head-unit -c dtt-sensors.ini
   ```

   `dtt-sensors.ini` (create it next to the binary) enables the speed sensor the camera view
   needs:

   ```ini
   [general]
   resolution = 1280x720
   dpi = 160

   [sensors]
   speed = true
   gear = true
   parking_brake = true
   driving_status = true
   ```

6. Accept the terms and permissions on the phone. Open the launcher and start **A800S**.
7. In the phone app, pair the simulated camera (System › Simulated camera › **Hold Wi-Fi button**,
   then the pairing flow).
8. Try it from the DHU console:
   - `restrict all`, then tap Camera view: the host refuses (driving). `restrict none`,
     `gear 101`, `parking_brake true`, `speed 0`, tap Camera view: allow "car speed" on the
     phone, then stills appear.
   - `speed 5`: the view closes with "the car is moving". `speed` with no value (sensor off):
     no picture.
   - Phone app › System › Simulated camera › **Impact** or **Heat 2**: the heads-up alert appears.
   - `screenshot auto.png` saves the car screen.

Untested in the DHU so far: host template validation, the step count, notification
heads-ups, the speed permission dialog, whether the host throttles a still refresh every 3 s,
and the 480-px still inside the binder limit.

Sources (checked 18 Dec 2026):
[release notes](https://developer.android.com/jetpack/androidx/releases/car-app),
[Maven metadata](https://dl.google.com/dl/android/maven2/androidx/car/app/app/maven-metadata.xml),
[categories](https://developer.android.com/training/cars/apps/library/set-up-project),
[IoT](https://developer.android.com/training/cars/apps/iot),
[template restrictions](https://developer.android.com/training/cars/apps/library/template-restrictions),
[constraints](https://developer.android.com/training/cars/apps/library/constraints-api),
[car hardware](https://developer.android.com/training/cars/apps/library/car-hardware-api),
[parked apps](https://developer.android.com/training/cars/parked),
[video](https://developer.android.com/training/cars/parked/video),
[quality guidelines](https://developer.android.com/docs/quality-guidelines/car-app-quality?category=iot),
[testing](https://developer.android.com/training/cars/testing),
[DHU](https://developer.android.com/training/cars/testing/dhu), and the 1.8.0 sources jar
(`AppManager.showAlert`, `ActionsConstraints`, the refresh rules on each template, default content
limits: grid 6, list 6, pane 4).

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
| MapLibre Native Android | 13.8.0 (`org.maplibre.gl:android-sdk`; the `-globe` builds are pre-releases) | https://github.com/maplibre/maplibre-native/releases, https://repo.maven.apache.org/maven2/org/maplibre/gl/android-sdk/maven-metadata.xml |
| OkHttp | 4.12.0, MapLibre's own version (newest: 5.5.1) | https://repo.maven.apache.org/maven2/com/squareup/okhttp3/okhttp/maven-metadata.xml |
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
- MapLibre Native Android is BSD-2-Clause. It brings maplibre-android-gestures 0.0.4 (BSD-2-Clause),
  android-sdk-geojson and android-sdk-turf 6.0.1, Gson 2.10.1, OkHttp 4.12.0, Okio 3.6.0 and
  Timber 5.0.1 (all Apache-2.0), and androidx fragment 1.8.9 (Apache-2.0). The map styles are
  MIT (`@versatiles/style`) with CC0 metadata; map data is © OpenStreetMap contributors (ODbL).

There is no analytics, no crash reporting, no Google Play Services dependency, and no network
library for the camera API: dtt-core is the only client. OkHttp is there only for MapLibre's
map tiles, on the default network.

## Evidence (18 Dec 2026, this machine)

- `./gradlew assembleDebug testDebugUnitTest lint`: BUILD SUCCESSFUL. 113 tests (camera 44, phone 62,
  core-bridge 7), 0 failures.
  Lint reports "No issues found" for phone, core-bridge and camera.
- The debug APK carries `libdtt_core.so` and `libjnidispatch.so` for arm64-v8a, armeabi-v7a and
  x86_64. Every LOAD segment is 16 KB aligned (`llvm-readelf -l`).
- `assembleDebug -Pdtt.camera=core` builds. With `-Pdtt.core.jniLibsDir=/nonexistent` the
  build stops with the "outputs are missing" message.
- The host smoke test passes 6 of 6 against a host build of dtt-core.
- `./gradlew :core-bridge:buildCore` rebuilt `core/android/`. The bindings and all three
  `.so` files came out byte-identical (SHA-256) to the ones the core workstream delivered.

Justified lint suppressions:

- core-bridge/lint.xml: none. The bindings are generated with `android_cleaner = true`
  (core/uniffi.toml), which guards the API-34 cleaner with `@RequiresApi`, so the old `NewApi`
  suppression is gone. core-bridge depends on androidx.annotation 1.11.0 for it.
- camera/lint.xml: `NewerVersionAvailable` for JNA and OkHttp, which are pinned.
- phone/lint.xml: `LogNotTimber`, a check that comes with MapLibre's Timber; the app doesn't use Timber.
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
- **Android Auto.** Not yet run in the DHU or a car. The camera view shows stills, not video
  (no video surface for IoT; parked video on Android Auto is an early-access beta outside the Car
  App Library). Android Auto has no gear or parking-brake API: entry is host-enforced parked-only,
  and while open the view relies on the car's speed, failing closed when speed is unavailable.
  The board's side-pane layouts are host-controlled. Release builds need Play distribution to
  appear in a real car.
- **Trips** are computed on the phone (a placeholder until core does them, D12). Place names
  exist only for the fake.
- **Compose UI tests** are not possible under the licence rule (see Tests).
- **Maps.** MapLibre 13.x renders with Vulkan and its manifest requires it, so phones without Vulkan
  can't install the app. The raster fallback has run only in unit tests, and the vector-failure
  rule is a heuristic (timeout and error counts). Maps need validated internet on the default
  network; a phone on a captive or internet-less Wi-Fi gets plain maps.
- The application id `dtt.a800s` is a placeholder.
