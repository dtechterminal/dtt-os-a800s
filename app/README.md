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
| Android Auto (Car App Library 1.8.0, POI category, Car API 7+; Media3 1.11.1 media card) | Status grid, Mark this moment, Photo, Mic, Not an event, heads-up alerts, and a rear view while driving: live video beside Google Maps (default) or rear stills in the media card. Run in the DHU on a Galaxy S23 Ultra against the fake (see "Android Auto") |
| `CoreCameraRepository` | Every call the screens use is on dtt-core: hello, pairing, unpair, events (resume) and history, status, stills, live (fMP4), files, summary, thumbnails, downloads with progress and ETag resume, delete, GPS logs (Trips), moments, Not an event, Incident pack (verified, built on the phone), settings, actions, time, update upload and install. Host-tested against camweb in mock mode; not yet run on a phone |
| Live video (`live/LivePlayer`: fMP4 → MediaCodec on any `Surface`) | Demuxer tested on the JVM and against camweb (ffmpeg decodes its output); the MediaCodec part has not run on a device |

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
| camera | 53 | Contract vectors (clip names, GPS lines), UI-10 rules, pairing rules, trips, the fake's API behaviour (also unpair closing the events stream, GPS tracks, download ETags), `Fmp4Test` (H.264/H.265 init → MediaCodec csd, fragments → Annex B, key flags, times, damaged input), `IncidentZipTest` (STORED entries, index hashes), `TrackGeoTest` (map bounds and minimum span, clip segment, where a clip was recorded or the car parked, the simulated tracks on the OSRM roads within 5 m and without jumps, polyline decoding) |
| phone | 37 | `ConnectionManager` (state mapping, grace period, reconnect backoff, time sync, unpair), `UnpairTest` (camera revokes then phone forgets; unreachable or refusing camera keeps the key and offers "forget on this phone only"), `LiveVideoTest` (fMP4 and the fake's JPEG reach the player in order, replay for a player attached mid-stream, `play` stops at End), `PairingViewModel` (happy path, short code, wrong code, 5 wrong codes, BSSID mismatch, declined chooser, closed window), `PictureController` (UI-10 on Home), library grouping, `MapsTest` (tiles off or offline → plain, vector → raster → plain, vector failure detection, compact attribution, indigo accents on a grey wallpaper, no process network binding in the sources) |
| phone, car/ | 44 | Android Auto: the real Car App Library templates built on the JVM (board items within the grid limit, titles stable across states so updates are refreshes, FAB, click wiring through `OnClickDelegate`, nothing parked-only, the camera view as a pane beside the map with Lock clip and Front/Rear), `RearViewPolicy` (reconnect after `session_limit` and dropped links, heat, revoked), `RearViewFeed` against the fake (10-minute limit shortened, viewer slot freed when not visible, one stream across switches, heat stills then live, revoked stops, stall backoff), `Letterbox`, alert policy and the disconnect debounce, actions against the fake through `ConnectionManager` |
| phone, media/ | 5 | Android Auto media card: rear first, ids, voice search, subtitles (recording and picture time, or why there is no picture), artwork cadence from the still rule |
| core-bridge | 11 | dtt-core records → app model (live messages, summaries, delete and Not-an-event results, GPS, history, verification, actions, updates), settings JSON, error mapping (4002 → `revoked`, closed objects → `not_connected`), ETag sidecars, IP-literal rule. Never loads the native library |
| core-bridge, opt-in | 6 | `CoreHostSmokeTest`, group `host`: see below |
| core-bridge, opt-in | 11 | `CoreCamwebTest`, group `camweb`: against a real camweb, see below |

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

**Against camweb (no phone).** `CoreCamwebTest` starts `camweb -mock` (fresh data and SD
directories per run; needs ffmpeg and ffprobe), pairs through the window with the code from the
mock's loopback debug route, then drives `CoreCameraRepository` like the app: hello features,
events snapshot and history with prompt cancel, live front (H.264) and rear (H.265) demuxed by
`Fmp4` and decoded by ffprobe frame for frame, viewer slots freed at once on cancel, files,
thumbnails and summary, downloads (full, resume with `If-Range` from the stored ETag, complete
file recognised by `HEAD`, restart without a tag, cancel and resume, non-file sink), GPS tracks,
a verified STORED Incident pack (and nothing written with a wrong device key), moments, Not an
event, delete, actions, update upload, verify and install (and a refused package), then unpair:
the events stream ends with `revoked` and the old key gets 401.

```sh
CARGO_TARGET_DIR=/tmp/dtt-host cargo build -p camweb                                                 # from the repo root
./gradlew :core-bridge:testDebugUnitTest -Pdtt.core.hostLibDir=/tmp/dtt-host/debug -Pdtt.camweb.bin=/tmp/dtt-host/debug/camweb
```

## Architecture

```
app/
  camera/       Kotlin/JVM. CameraRepository (mirrors API v1), the model, FakeCameraRepository,
                pure logic: ClipNames, GpsLines, Trips, PictureRules (UI-10), PairingRules, TimeSyncPolicy
  core-bridge/  Android library. CoreCameraRepository + CoreMapping on dtt-core's UniFFI bindings
                (../core/android/kotlin) and libdtt_core.so (../core/android/jniLibs), JNA
  phone/        The app. connection/ (CameraLink, AndroidCameraLink, SimulatedCameraLink,
                ConnectionManager, CameraConnectionService, ConnectTileService, Triggers),
                data/ (Keystore pairing store, prefs), live/ (LivePlayer: live view on any Surface),
                ui/ (screens + view models, Nav3), widget/ (Glance), car/ (Car App Library),
                ui/map/ (MapLibre wrapper, base-map choice)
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
  (192.168.1.1), and `bind()` rejects anything else. `bind()` also takes the device key from
  pairing (for Incident packs). Events run on `DttEventSocket` with `cursorOnMessage` resume and
  `reconnectDelayMs` backoff; a 4002 close (key revoked) ends the stream as `revoked` instead of
  reconnecting. The events and live readers block on `Dispatchers.IO`; cancelling the collection
  calls `disconnect()`, which wakes the blocked read at once. `hello()` keeps only the features
  this repository implements (not `network` or `clients`, which have no screen) and hides
  `incident` without a device key.
  - Downloads use `downloadToFileWithProgress` and report progress as a Flow (conflated). The
    ETag from the first report goes to `.<name>.etag` next to the file; a later download with
    `resumeFrom > 0` resumes with Range + If-Range against it, starts over when there is no tag,
    and a complete file costs only a `HEAD`. Cancelling stops at the next report (up to 30 s if
    the camera paused the transfer).
  - Incident pack: download each file of the clip and `manifest(path)`, check with
    `verifyIncidentFile` and the device key, and only if every file passes write the ZIP
    (`IncidentZip`, shared with the fake: STORED entries, `incident.json` with SHA-256s,
    `README.txt`, `<name>.manifest.json`, `<name>.manifest.sig`). Otherwise nothing is written.
  - Trips: `gpsLogs` + `gpsLog` (core downloads and parses each log on the phone) through
    `CameraRepository.gpsTrack`, then `Trips` as before.
  - Updates: the package is staged in the cache dir, uploaded with `uploadUpdateFile` (4 MiB
    chunks, resumes), then the flow waits for the camera to report `verified` (or its failure code).
  - Unpair: `unpair()` (`DELETE /clients/{own kid}`). Settings deletes the stored pairing only
    when it succeeds; otherwise it says why and offers "Forget on this phone only" as a separate
    button.
  - Errors: every core failure becomes `CameraApiException` with the camera's code and detail
    (`not_connected`, `unknown_key`, `revoked`, `no_thumbnail` → null thumbnail,
    `not_supported`, …); screens show the code, never crash.
- **Live view.** `live/LivePlayer` renders `CameraRepository.live()` (the 1:1 mapping of core's
  `DttLiveStream` Meta / Init / Fragment / Stopped) on any `android.view.Surface`, with no
  Compose or Activity dependency, so the car screen can use it too. Camera streams: `Fmp4`
  (camera module, pure Kotlin) gives the MediaCodec format and Annex B access units, MediaCodec
  decodes straight to the Surface and each frame is rendered as soon as it is decoded; a backlog
  over 6 frames is dropped to the next key frame and frames older than 400 ms are not shown; a
  new Meta + Init recreates the decoder. The fake's JPEG frames are drawn on the same Surface
  (test pattern for the emulator and the DHU). `LivePlayer.latency()` reports fragment arrival →
  rendered (`OnFrameRenderedListener`), also logged under `DttLive`. `LiveScreen` is a SurfaceView
  that creates a player per surface; `LiveViewModel` replays Meta and Init to a player attached
  mid-stream.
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

`phone/src/main/kotlin/dtt/a800s/car/` and `phone/src/main/kotlin/dtt/a800s/media/`. Car App
Library 1.8.0 is the newest stable release (16 Dec 2026; 1.9.0-alpha04 is alpha), `minCarApiLevel`
7. The car screen is a rear-view display while driving (UI-11, which replaces UI-7's parked-only
view): nothing is gated on parking or speed, and the app asks for no car-speed permission.

There are two variants. The phone chooses one in Settings › This phone › **Android Auto: picture
in the media card** (`AutoMode`):

| Variant | Car screen | Component |
|---|---|---|
| B, default: live view | Templated app (status grid, actions, alerts) whose Camera view shows live video beside Google Maps | `car/DttCarAppService` |
| A: media card | The newest still as album art in Android Auto's media card | `media/RearMediaService` (Media3) |

Android Auto lists one launcher entry per package, and a Car App Library service hides a media
service in the same package. In the DHU, with both enabled only "DTT A800S" appeared; with the car
service disabled, "A800S rear" appeared. So the setting enables exactly one of the two components
(`setComponentEnabledSetting`, `DONT_KILL_APP`), and the media service ships disabled.

**Category: POI.** `MapWithContentTemplate` (Car API 7) is the only Car App Library template in
which the app draws its own surface beside template content. It is open to navigation, POI and
weather apps. From the POI guide: "POI apps can use either the `MapWithContentTemplate` or the
`PlaceListMapTemplate`. To access either template, your app needs to declare the
`androidx.car.app.MAP_TEMPLATES` permission" (navigation apps use `NAVIGATION_TEMPLATES`). Drawing
also needs `androidx.car.app.ACCESS_SURFACE` and `AppManager.setSurfaceCallback`.

- **Not navigation.** Google Maps stays the car's navigation app.
- **POI, not weather.** Either would work the same here; POI is the closer fit (a camera and the
  places it recorded).
- **Not IoT.** The IoT category has no surface, so it was dropped. A service may declare "one or
  more" categories (set-up guide), but IoT would add nothing.
- **Other templates.** The grid home, pane and message templates still work under POI (checked
  in the DHU).
- **The content beside the map** must be a Grid, Message, List or Pane template. This is validated
  in `build()` against `MAP_WITH_CONTENT_TEMPLATE_CONSTRAINTS`.

**Boards → templates**

| Board | Template | Notes |
|---|---|---|
| AutoHome | `GridTemplate`, refreshed in place | Header "A800S". Tiles in priority order: Camera (recording, cameras, link state), Storage, Heat, Photo, Mic, Camera view ("Live · rear"), Not an event, GPS, Power. The host shows as many as its grid limit (at least 6), so the first six are the board. Lock clip (Mark this moment) is the floating action button. |
| AutoAlert | Heads-up notification with `CarAppExtender` | Impact saved, heat step up, storage trouble, recording error, camera disconnected (after 20 s away; withdrawn on reconnect). One OK action; tapping opens the car app. A marked moment is a `CarToast`. |
| AutoLive | `MapWithContentTemplate` with a `PaneTemplate`; video on the app's surface | Pane rows "Live view" (what the video shows, or why there is none), "Camera" (recording, link) and "Storage · heat". Actions: Lock clip (primary) and Front/Rear. Works while driving. |
| AutoSplitStatus, AutoSplitLive | Same templates | The host lays the app out. There is no API for a dashboard card; the cluster display takes only `NavigationTemplate` from navigation apps. |
| Pairing needed | `MessageTemplate` | No camera paired: "pair on your phone". Moves to Home once paired. |
| Not an event | `MessageTemplate` | Confirms first, then calls the camera and pops back. |

What the board shows that templates can't:

- The status pill in the header ("Recording · connected"): a grid refresh must keep the header
  title and every tile title the same, or it counts as a new step of the five-template limit. The
  state is in the Camera tile instead, and titles never change.
- The left status column and right action column, the board's colours and type: grid items are
  uniform and the host styles them.
- A "Lock clip" label on the floating button: FABs take an icon only (`ACTIONS_CONSTRAINTS_FAB`).
- The speed readout and the corner picture-in-picture.
- `AppManager.showAlert` (Car API 5) is not used: its documentation says only navigation templates
  support alerts and others cancel them. Alerts are notifications instead.

**Live view (variant B).** `CarRearViewScreen` sets `CarVideoSurface` as the surface callback.
Following the draw-maps guide, it renders into a `VirtualDisplay` on the host's surface with a
`Presentation`. Inside it, a `SurfaceView` for `LivePlayer` is placed at
`Letterbox.fit(visibleArea, video size)`: the largest centred box at the stream's aspect ratio,
never stretched. A cover over the same box shows still pictures or the reason there is no video.

What the DHU showed (1280×720 at 160 dpi, Google Maps running):

- **Layout.** Google Maps keeps the left 420 px of the screen. The app gets an 860×720 surface,
  with its pane card on the left of that area. The visible area is x 396–772 of the surface (376 px
  wide). The 640×360 test stream is letterboxed to 376×211 there.
- **Latency.** On the fake's JPEG test pattern, from frame arrival to drawn: p50 5.7–6.7 ms, p95
  12–12.8 ms, max 13–17 ms, 0 dropped per 600 frames. It is logged every 30 s under `DttLive`.
- **While driving** (`restrict all`, `speed 30`): the video keeps playing, and Lock clip and
  Front/Rear work.

The stream runs only while all of these hold: the screen is started, the surface exists, and the
link is up. Otherwise the stream is cancelled, which closes the connection and frees one of the
camera's two viewer slots. Switching cameras holds a single stream.

The camera ends live streams itself (API §7). Because the view runs for the whole drive, it
reconnects without user action while the surface is visible. The rules are in `RearViewPolicy`
and tested in `RearViewPolicyTest` and `RearViewFeedTest`:

| Stop reason | What the car shows and does |
|---|---|
| `session_limit` (10 min), `recorder_restart`, `stream_restart` | Reconnect after 250 ms, then back off |
| Dropped link, `slow_client`, `not_connected`, no frame for 3 s | "Reconnecting…", backoff 0.5, 1, 2, 4, 8 s (capped) |
| `heat` | "Camera is hot · live view returns when it cools", with stills meanwhile; live resumes when `PictureRules` allows it again |
| `revoked`, `unknown_key`, `auth_required`, `session_expired` | Stops: "Pair again on your phone" |
| `too_many_viewers` | "Two phones are already watching live", with stills; retries every 5 s or more |
| `not_supported` | Stops: "Live view isn't available on this camera yet" |
| Anything else | Says the code, shows stills and retries every 5 s or more |

**Host refresh limit.** The host delays template updates that come too often ("Delaying template
update … too many refreshes"). In the DHU, a fake temperature that changed every second kept the
pane stuck on its first text. The pane therefore carries no temperatures (only the heat step). It
refreshes only when its words change, and at most every 4 s.

**Reopening the app.** The Car App Library session and its screen stack outlive leaving the app,
so reopening it from the launcher used to land on the last screen (Camera view) instead of Home.
The session's `onNewIntent` now pops to the root screen (checked in the DHU).

**Media card (variant A).** Media3 1.11.1 (`media3-session`, `media3-common`; Apache-2.0)
`MediaLibraryService`, declared with `<uses name="media"/>` in `automotive_app_desc.xml`.

- **Player.** `RearStillPlayer` is a `SimpleBasePlayer` with no audio output. It never requests
  audio focus.
- **Browsing.** Browse shows Rear camera and Front camera, rear first. Next and previous on the
  card switch cameras. Voice "play front camera" works through `MEDIA_PLAY_FROM_SEARCH`.
- **Artwork.** While playing, the newest still is sent as the artwork every `PictureRules`
  interval (API §6: 2–5 s, 3 s with the camera's hint). It is a 320×320 JPEG at quality 80
  (about 10.5 KB). The card crops art to a square, so the 16:9 still is letterboxed into the
  square with its time under it.
- **Words.** The title is "Rear camera" or "Front camera". The subtitle is "Recording · 14:32:05"
  (the time the picture was taken) or why there is no picture.
- **Lock clip** is a custom command button on the card, and it works while driving.
- **Who may connect.** Android Auto and trusted system controllers; other apps are refused.

What the DHU showed:

- **Refresh.** Every artwork change was redrawn on the card and the full-screen player within
  about 1.5 s. That held at the 3 s cadence and at a 1.1 s test cadence, so Android Auto redraws
  at least once a second and the camera's still rule is the limit.
- **Another music app.** Android Auto did not pause YouTube Music, which kept audio focus and kept
  playing. While it played, the dashboard's media card showed YouTube Music, and this app only
  took the rail's media slot. Once YouTube Music was paused, the rear picture showed in the card
  beside Maps.
- **Limitation.** Variant A shows only when no other audio app is playing. Faking audio to take
  focus would fix that but would stop the driver's music, so it is not done.

**Connection.** The session starting is a connect trigger (PLAN §6, UI-6): it holds `Want.CAR`
(the media service holds `Want.MEDIA`) on the shared `ConnectionManager` and starts
`CameraConnectionService` (foreground, `connectedDevice`) so `WifiNetworkSpecifier` requests are
allowed from the background. Not paired, not reachable ("tap to retry") and "pair again on your
phone" (`unknown_key`, `auth_required`, `session_expired`) are shown on the Camera tile. Actions
say why they can't run (not connected, or the feature isn't in the camera's `hello`).

**Distribution (D16: GitHub only, never Play).** Sideloaded builds run in the DHU in developer
mode. In a real car, Android Auto runs Car App Library apps only when Android records them as
installed from Play. Each user therefore re-records the installer once after installing the
GitHub APK, for example with UnknownAuto, or from a computer with
`adb install -r -i com.android.vending phone-release.apk`.

- **Variant A with the installer re-recorded as Play:** "A800S rear" appeared in the DHU launcher.
- **Variant A as a plain sideload:** not checked, because the phone's head unit server stopped.
  The gearhead dump shows `unknownSourcesEnabled=false`. If the entry is missing, Android Auto's
  developer setting **Unknown sources** (which covers media apps, not Car App Library apps) or the
  installer step above should bring it back.

### Desktop Head Unit (owner steps)

The DHU 2.0 is in `~/Library/Android/sdk/extras/google/auto/`. It needs a phone running Android
Auto's head unit server; it can't run without one.

1. Build and install the debug build on the phone (simulated camera by default):
   `./gradlew assembleDebug`, then `adb install -r phone/build/outputs/apk/debug/phone-debug.apk`.
2. On the phone: Settings › Apps › Android Auto › Additional settings in the app. Under About, tap
   **Version and permission info** 10 times and accept **Allow development settings?**
3. Android Auto overflow menu: **Start head unit server**. Under **Previously connected cars**,
   keep **Add new cars to Android Auto** on. The server stops by itself after a while idle (the
   DHU then exits with "Failed to read from transport"); start it again.
4. Optional, developer settings: **Unknown sources** (for the media card, see above) and **Enable
   debug overlay** (shows the template step count).
5. Connect the phone over USB, unlock it, then on the Mac:

   ```sh
   adb forward tcp:5277 tcp:5277
   cd ~/Library/Android/sdk/extras/google/auto
   ./desktop-head-unit -c dtt.ini
   ```

   `dtt.ini` (create it next to the binary):

   ```ini
   [general]
   resolution = 1280x720
   dpi = 160

   [sensors]
   speed = true
   driving_status = true
   ```

6. Accept the terms and permissions on the phone. Open the launcher and start **DTT A800S**
   (or **A800S rear** for the media card).
7. In the phone app, pair the simulated camera (System › Simulated camera › **Hold Wi-Fi button**,
   then the pairing flow).
8. Try it from the DHU console:
   - Tap Camera view: the rear camera's live view, beside Maps. `restrict all` and `speed 30`
     simulate driving; the view stays. The DHU 2.0 has no gear or parking-brake commands.
   - Phone app › System › Simulated camera › **Impact** or **Heat 2**: the heads-up alert appears,
     and on heat the live view shows its reason and stills.
   - `screenshot auto.png` saves the car screen.

Untested in the DHU so far: notification heads-ups, and live H.264/H.265 through MediaCodec on
the car surface (only the fake's JPEG test pattern has run there).

Sources (checked 18 Dec 2026):
[release notes](https://developer.android.com/jetpack/androidx/releases/car-app),
[Maven metadata](https://dl.google.com/dl/android/maven2/androidx/car/app/app/maven-metadata.xml),
[categories](https://developer.android.com/training/cars/apps/library/set-up-project),
[POI](https://developer.android.com/training/cars/apps/poi),
[weather](https://developer.android.com/training/cars/apps/weather),
[draw maps](https://developer.android.com/training/cars/apps/library/draw-maps),
[`MapWithContentTemplate`](https://developer.android.com/reference/androidx/car/app/navigation/model/MapWithContentTemplate),
[template restrictions](https://developer.android.com/training/cars/apps/library/template-restrictions),
[constraints](https://developer.android.com/training/cars/apps/library/constraints-api),
[car hardware](https://developer.android.com/training/cars/apps/library/car-hardware-api),
[quality guidelines](https://developer.android.com/docs/quality-guidelines/car-app-quality),
[testing](https://developer.android.com/training/cars/testing),
[DHU](https://developer.android.com/training/cars/testing/dhu), and the 1.8.0 sources jar
(`AppManager.showAlert`, `ActionsConstraints`, `SurfaceCallback`, the content constraints of
`MapWithContentTemplate`, the refresh rules on each template, default content
limits: grid 6, list 6, pane 4).

## What needs a phone

The CDM chooser and association, the `WifiNetworkSpecifier` join (including STA+STA on 31+, the
pinned BSSID and the open pairing network), `android_setsocknetwork` socket binding, foreground
service start rules and `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`, the car
Bluetooth and Android Auto triggers, the QS tile and widget pin prompts, Android Auto in a car
(the DHU has run, see "Android Auto"), MediaCodec live playback and its latency, and everything against a real camera:
signing with camera time, events resume, downloads and stills. `x86_64` libraries are included, so the core path can start in an emulator,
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

- `./gradlew assembleDebug testDebugUnitTest :camera:test lint`: BUILD SUCCESSFUL. 132 tests
  (camera 53, phone 68, core-bridge 11), 0 failures.
  Lint reports "No issues found" for phone, core-bridge and camera.
- The debug APK carries `libdtt_core.so` and `libjnidispatch.so` for arm64-v8a, armeabi-v7a and
  x86_64. Every LOAD segment is 16 KB aligned (`llvm-readelf -l`).
- `assembleDebug -Pdtt.camera=core` builds. With `-Pdtt.core.jniLibsDir=/nonexistent` the
  build stops with the "outputs are missing" message.
- The host smoke test passes 6 of 6 against a host build of dtt-core, and `CoreCamwebTest` 11 of
  11 against camweb in mock mode (both twice in a row). ffprobe decodes all 30 H.264 and 10 H.265
  access units the demuxer produced from camweb's live stream (1280x720). Demuxing costs 30–65 µs
  per fragment on the host JVM.
- `./gradlew :core-bridge:buildCore` rebuilt `core/android/`. The bindings and all three
  `.so` files came out byte-identical (SHA-256) to the ones the core workstream delivered.

Justified lint suppressions:

- core-bridge/lint.xml: none. The bindings are generated with `android_cleaner = true`
  (core/uniffi.toml), which guards the API-34 cleaner with `@RequiresApi`, so the old `NewApi`
  suppression is gone. core-bridge depends on androidx.annotation 1.11.0 for it.
- camera/lint.xml: `NewerVersionAvailable` for JNA and OkHttp, which are pinned.
- phone/lint.xml: `LogNotTimber`, a check that comes with MapLibre's Timber; the app doesn't use Timber.
- phone: `ExportedService` on the car app service, because hosts are checked by `HostValidator`,
  and on the media service, whose `onConnect` accepts only Android Auto and trusted controllers.
  `UnusedAttribute` for the widget's `targetCell*`, which is ignored below API 31.

## Limitations

- **Clip playback.** The Viewer shows the thumbnails and offers save and share, but does not play
  clips.
- **Live video on a device is unverified.** The MediaCodec path of `LivePlayer` has not run on a
  phone or emulator, so its latency has not been measured; only the demuxer has (host). Video
  is scaled to the whole Surface: callers size the Surface to the stream's aspect ratio
  (`LiveScreen` does; the car view sizes its SurfaceView with `Letterbox.fit`). H.265
  needs a hardware decoder on the phone; without one the screen says so.
- **Not wired, no screen:** `network`, `setHomeWifi`, `forgetHomeWifi`, `rotateHotspotPassphrase`,
  `clients`, `revokeClient` (other phones), `moments` (list), `cancelUpdate`,
  `updateUploadProgress`, `gpsPoints` (Trips use the full logs). Their feature flags are hidden.
- **Downloads** do not report `throttled` on the core path (core's progress has no such field;
  the camera's `activity.downloads_throttled` is in the state instead).
- **Unpair while not connected** cannot reach the camera: Settings keeps the pairing and offers
  "Forget on this phone only"; the camera then keeps the key until it is removed there (or reset).
- **Triggers.** Car Bluetooth and Android Auto auto-connect are stub-level and untested.
  "Connect when driving starts" is disabled, because it would need Play services activity
  recognition.
- **Android Auto.** Run in the DHU against the fake only, not in a car or with a real camera.
  - **Small video.** In a 1280×720 DHU, the live view gets a 376×211 box beside Maps and its own
    pane.
  - **Codecs.** H.264/H.265 through MediaCodec on the car surface is untested.
  - **Media card.** It shows only while no other audio app is playing.
  - **Real car.** Needs the installer step above (D16).
- **Trips** are computed on the phone (a placeholder until core does them, D12). Place names
  exist only for the fake.
- **Compose UI tests** are not possible under the licence rule (see Tests).
- **Maps.** MapLibre 13.x renders with Vulkan and its manifest requires it, so phones without Vulkan
  can't install the app. The raster fallback has run only in unit tests, and the vector-failure
  rule is a heuristic (timeout and error counts). Maps need validated internet on the default
  network; a phone on a captive or internet-less Wi-Fi gets plain maps.
- The application id `dtt.a800s` is a placeholder.
