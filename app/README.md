# DTT phone app (Android)

The Android app for the A800S running DTT Dashcam: Kotlin, Jetpack Compose, Material 3 Expressive.
It implements the Draft 3 design (design/) against API v1 (docs/API.md).

## Status

Skeleton with every screen working in the emulator against a simulated camera, and the real
path wired end to end: the connection layer (CDM, app-only Wi-Fi link) and `CoreCameraRepository`
on the Rust `dtt-core` client through UniFFI. None of it has run on a phone or against a camera yet.

| Area | State |
|---|---|
| Screens: Home, Live, Library, Viewer, Trips, Trip, Health, Settings, Paired phones, System, Update, pairing (Pair → Scan or typed code → PairAllow → Approve on the camera → PairDone) | Work on the fake |
| QR pairing (UI-12): CameraX + ZXing scanner, CDM for exactly the scanned SSID and BSSID, join with the scanned passphrase, SPAKE2 with the QR secret, check code, wait for the camera's Approve | View model tested on the fake; the decoder tested on generated frames; core path host-tested against camweb. The scanner and CDM filter have not run on a phone |
| S9: biometric or screen-lock check (androidx.biometric) before format, reset, delete, removing phones, unpair and camera settings; *Paired phones* with remove and *Forget all* (also rotates the hotspot passphrase) | Policy and *Paired phones* unit-tested on the fake and host-tested against camweb; the prompt has not run on a phone |
| S14: `MediaArtProvider` serves only Android Auto, system UI and this app; an unattributed caller only from this app's own process | Unit-tested rule |
| OpenStreetMap maps on Trips, Trip and Viewer (MapLibre, see "Maps") | Run on a Galaxy S23 Ultra against the fake (vector, plain); the raster fallback is unit-tested only |
| UI-10 picture lifecycle (stills 2–5 s, live after tap or 8 s, nothing when the sheet is up, another screen is on top or the app is in the background) | Unit-tested on the fake |
| Connection layer: CDM, `WifiNetworkSpecifier`, foreground service, QS tile, Glance widget | Written; needs a phone |
| Join failure reasons (A53, Android 14+): `LocalOnlyConnectionFailureListener` per join; Home, the other screens, the notification and the widget say why (wrong Wi-Fi password → "Pair again", camera not found, dialog cancelled, …); a passphrase refused twice or a cancelled dialog stops the retries until the user (or a new pairing) starts again | Mapping, retry policy and the loop unit-tested on the simulated link (`JoinFailureTest`); the listener has not run on a phone |
| STA+STA display (Android 12+): System › This phone says whether the phone keeps its own Wi-Fi on the camera's (`isStaConcurrencyForLocalOnlyConnectionsSupported`); pairing and the notification say when it drops. No networking change | Words unit-tested; not read on a phone yet |
| "Choose your car's Bluetooth" (UI-6, Android 13+): a CDM association of its own for the car (`BluetoothDeviceFilter`), presence observed (`ObservingDevicePresenceRequest` + `onDevicePresenceEvent` on 16+, by address + `onDeviceAppeared` on 13–15) in `CarPresenceService`; that car's connection starts the link. Without a choice (or on 10–12) the Bluetooth broadcast stays the trigger | Trigger rules, the association split and the Settings flow unit-tested (`CarPresenceTest`); not run with a car |
| Link notification as a Live Update: `Notification.ProgressStyle` and a status-bar chip ("REC", "No rec", "Connecting") on Android 16+, `setRequestPromotedOngoing` on 16 QPR1+ (36.1), semantic styles (safe, caution, danger, info) on 17+; NotificationCompat below 16 as before. `LinkProgress` lets later work (a transfer) add bar segments | Content and tone mapping unit-tested (`LinkNotificationTest`); not seen on an Android 16/17 phone |
| Car Bluetooth and Android Auto triggers (UI-6): CDM association kept from pairing (Settings asks again when missing), "Tap to connect" notification when Android refuses the background start | Android Auto trigger run in a car (S23 Ultra, Android 16): Android refused the start, most likely for want of an association (the simulated build makes none); the fallback and the exempted start not yet run on a phone. Decision and view models unit-tested |
| Android Auto: "A800S live" (Car App Library 1.8.0, POI, Car API 7+, package `dtt.a800s.live`) and "A800S rear" (Media3 1.11.1 media app) | Live video in full screen or beside Google Maps, parked and driving; media card with live artwork, browse tabs and actions. Run in the DHU on a Galaxy S23 Ultra against the fake (see "Android Auto") |
| `CoreCameraRepository` | Every call the screens use is on dtt-core: hello, pairing, unpair, events (resume) and history, status, stills, live (fMP4), files, summary, thumbnails, downloads with progress and ETag resume, delete, GPS logs (Trips), moments, Not an event, Incident pack (verified, built on the phone), settings, actions, time, update upload and install. Host-tested against camweb in mock mode; not yet run on a phone |
| Draft 3 look: Google Sans Flex, the boards' colours mapped onto dynamic colour, blob icons, grouped rows, Home, pairing, Live, Library, Viewer, Trips, Health, Update, Settings, System, the notification and the widget (see "Draft 3 look") | Each screen compared with its board render on a Galaxy S23 Ultra (simulated build, dark and light) |
| Performance (API §17): dashboard (speed, §17.4 state pill, GPS chip, friction circle, HUD mirror), tests (catalogue and a custom builder with the camera's rules), arm and cancel, history with trend graphs, result (graphs, splits, timeslip, level-road estimate, power from the garage car, clips, share card, CSV/VBO, delete), laps (line, session, delta, reference, saved lines), garage. Home tile when `hello.features` has `performance` | View models and maths unit-tested on `FakePerformance`; core bridge mapping unit-tested. Run on a Galaxy S23 Ultra against the fake (side-by-side `.perfdev` build). Not yet against perfd on a camera |
| Clip downloads and the gallery (see "Clip downloads and the gallery"): Save keeps going after leaving the app on Android 14+ (foreground service with progress and Cancel, resume after a dropped link), *Save to gallery* (MediaStore, Movies/DTT and Pictures/DTT, A26), explicit read grants on every share, System › Background jobs (why the speed-camera check waits) | Unit-tested on the fake; not run on a phone |
| Updates (see "Updates"): the app and the camera from the GitHub Releases of `dtechterminal/dtt-os-a800s` (`release.json`, format 1): daily check, resumable downloads (unmetered by default), APK SHA-256 and signing-certificate check, PackageInstaller; the camera package uploaded when connected (not during an event clip or a clip download, resumed), then "Install now" in the app and a notification, followed to done, rolled back or failed | Unit-tested against a scripted GitHub, fakes for PackageManager/PackageInstaller and the simulated camera; the simulated build runs the camera flow against a simulated release. The repository is private, so the real check gets 404 ("No releases yet"); nothing has run against a real release, PackageInstaller or a camera |
| Live video (`live/LivePlayer`: fMP4 → MediaCodec on any `Surface`) | Demuxer tested on the JVM and against camweb (ffmpeg decodes its output); the MediaCodec part has not run on a device |
| Wi-Fi lock for live video (see "Wi-Fi lock for live video"): a low-latency lock (plus high perf on Android 10–13), held in the full app while any live stream plays (phone Live and PiP, Home picture, "A800S live" car view, media card art), counted, released in `finally` and when the link drops, logged as `DttWifiLock` | Counting and lifecycles unit-tested (`LiveWifiLockTest`). Not yet checked with `dumpsys wifi` on a phone. On Android 14+ Android applies it only with the screen on and the app in the foreground, so in Android Auto it is expected to do nothing |
| Newer Android (see "Newer Android: PiP, heat, diagnostics, Handoff"): picture-in-picture Live, phone-heat policy, pause when covered, compositor frame drops (car view), exit reasons, memory budget, profiling triggers with export, Handoff | Policies unit-tested; built against compileSdk 37.2. None of it has run on a phone yet |

## Build

JDK 17 comes from the Gradle daemon toolchain (`gradle/gradle-daemon-jvm.properties`), so any
JDK can start Gradle. If your shell's `JAVA_HOME` is stale, use `JAVA_HOME=$(/usr/libexec/java_home)`.

```sh
cd app
./gradlew assembleDebug testDebugUnitTest :camera:test lint   # what CI should run
./gradlew assembleDebug -Pdtt.camera=core           # real camera path (default: fake)
```

`assembleDebug` builds both Android packages: `phone/build/outputs/apk/full/debug/phone-full-debug.apk`
(`dtt.a800s`) and `phone/build/outputs/apk/live/debug/phone-live-debug.apk` (`dtt.a800s.live`,
see "Android Auto"). `testDebugUnitTest` in `:phone` is an alias for `testFullDebugUnitTest`
(the live flavour is the same code, so its unit tests are off), and `lint` also lints the live
flavour. CI (`.github/workflows/android.yml`) runs exactly that on every push to main and pull
request; releases are built by `.github/workflows/release.yml` ("Release builds" below).

### Release builds

```sh
./gradlew :phone:assembleFullRelease :phone:assembleLiveRelease \
    -Pdtt.camera=core -Pdtt.versionCode=10200 -Pdtt.versionName=1.2.0
```

Release APKs always use the real camera path (`-Pdtt.camera=core`), R8 and resource shrinking.
`dtt.versionCode` and `dtt.versionName` come from the release tag (`vX.Y.Z` → versionCode
X·10000 + Y·100 + Z; without them a build is 1 / 0.1.0). Gradle leaves them unsigned
(`phone-<flavour>-release-unsigned.apk`); the release workflow signs both with
`tools/release/sign-apk.sh`: the dtt-release key (GitHub secret) with APK Signature Scheme v3
and the rotation lineage from the Android debug certificate, so a release installs over the
debug-signed `dtt.a800s` and `dtt.a800s.live` already on a phone, keeping their data. Both
flavours get the same signer (the live app's bridge needs it). The release assets are
`dtt-a800s-full-X.Y.Z.apk` and `dtt-a800s-live-X.Y.Z.apk`. RELEASING.md has the whole flow,
including the `release.json` the Update screen reads.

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
| Runs on | emulator | phone + A800S with DTT Dashcam |

## Tests

TestNG on the JVM. JUnit 4 and 5 are EPL, outside the MIT/Apache/BSD rule, and that rules out
Robolectric and instrumented Compose UI tests, which depend on JUnit. The pairing UI test asked
for is therefore covered by `PairingViewModelTest` (logic and states) instead of a Compose test.

| Module | Tests | What |
|---|---|---|
| camera | 126 | `Fmp4IndexTest` (a `sidx` for recorderd-shaped clips: references at key frames covering every fragment, a cut tail dropped, files with a `sidx` or not fragmented copied as they are; `ClipLayout` gives the same bytes as the seekable file; which file the Viewer plays and from where), contract vectors (clip names, GPS lines, pairing QR payloads and Base45), UI-10 rules, pairing rules (exact SSID pattern, passphrases), trips, the fake's API behaviour (QR pairing waiting for the button, deny and timeout, a stale QR code, clients and passphrase rotation, also unpair closing the events stream, GPS tracks, download ETags), `Fmp4Test` (H.264/H.265 init → MediaCodec csd, fragments → Annex B, key flags, times, damaged input), `IncidentZipTest` (STORED entries, index hashes), `TrackGeoTest` (map bounds and minimum span, clip segment, where a clip was recorded or the car parked, the simulated tracks on the OSRM roads within 5 m and without jumps, polyline decoding) |
| phone | 69 | `ViewerPlaybackTest` (Library → Viewer → Play against the simulated camera sending a real MP4: the front low-res copy fetched, made seekable, played again from the cache, the rear's own file, player errors and a file that is not a clip in words; a Performance result opens its clip playing at the run; full quality takes the preview's place while it downloads, a stopped download goes on or starts over by ETag, a lost link in words, full quality from where the preview is by then, a clip closed since the listing, one unlocked while it streams), `ConnectionManager` (state mapping, grace period, reconnect backoff, time sync, unpair), `UnpairTest` (camera revokes then phone forgets; unreachable or refusing camera keeps the key and offers "forget on this phone only"), `FactoryResetTest` (a reset ends at pairing and says whether the Wi-Fi password changed, a lost answer, a refusal), `LiveVideoTest` (fMP4 and the fake's JPEG reach the player in order, replay for a player attached mid-stream, `play` stops at End), `PairingViewModel` (QR: approve, deny, timeout, other QR codes ignored, QR for a camera that isn't there, stale QR code; typed code and passphrase, wrong passphrase uses no attempt, short input, wrong code, 5 wrong codes, BSSID mismatch, declined chooser, closed window), `PairedPhonesTest` (list, remove, own phone not removable here, *Forget all* stores the new passphrase, one that can't be stored says pair again), `SecurityTest` (ZXing decodes the pairing code from a padded Y plane and light-on-dark, gate grace window and no lock, S14 artwork rule), `MotionHapticsTest`, `HapticDetentsTest` (seek bar and timeline ticks, which changes of a screen are felt), `PictureController` (UI-10 on Home), library grouping, `MapsTest` (tiles off or offline → plain, vector → raster → plain, vector failure detection, compact attribution, indigo accents on a grey wallpaper, no process network binding in the sources) |
| phone, library/ | 48 | `ClipStreamTest`: a clip read by a blocking thread while it downloads, a seek that moves the download and the hole filled after, a part about to come that is waited for, a start inside the clip, a lost link, a file that is gone, a full phone, a clip moved on the camera, following the preview, leaving. `LibraryListTest`: the list before the trips (GPS logs that never come, or come later and regroup it), the kept list in the first frame while connected, a new process over the same storage, damaged and older files, pages merged with the kept clips and exactly the camera's list at the end, the 2,000 bound, a delete, a second refresh and a reconnect during a refresh, a failed one, the selection, clip lengths the camera leaves out, the warm-up (once per connection, never without a screen), forgetting, another camera, the Viewer's kept pictures, leaving during a delete, tiles on screen before the camera connects, Home's GPS logs after the lists. `LibraryRowsTest`: the topmost clip keeps its place when the list is regrouped, the top stays the top. `ThumbnailCacheTest`: memory, storage and camera, one shared fetch and a cancelled tile, a tile waiting for the camera and asking again after a failure, tiles before pictures ahead, both bounds, "no thumbnail" and failures, forgetting during a fetch, hashed names |
| phone, connection | 26 | `JoinFailureTest` (A53: every `STATUS_LOCAL_ONLY_CONNECTION_FAILURE_*`, retry policy, wrong password stops after two and asks to pair again, cancelled dialog waits for the user or a new drive, not-found keeps retrying with the reason, no reason = as before), `CarPresenceTest` (which Bluetooth event starts the link with and without a chosen car, presence events, car vs user triggers, the camera link never sees or removes the car's association, choose/remove/removed-in-settings in Settings), `LinkNotificationTest` (Lock clip, status/tone/chip/bar for every connection state and camera trouble, promotion only while the link is up or coming up, progress segments, semantic styles, the Wi-Fi sharing words) |
| phone, car/ | 48 | Android Auto: the real Car App Library templates built on the JVM (the live view's pane and its full-screen form: no card, action-strip buttons, PAN for taps, click wiring through `OnClickDelegate`, nothing parked-only), `RearLayout` (video boxes measured in the DHU at 1280×720 and 800×480), `FullScreenToggle` (tap exits only while the buttons show), `LiveWire` (bridge records round trip, EOF, garbage), `RearViewPolicy`, `RearViewFeed` against the fake, `Letterbox`, alert policy and the disconnect debounce, actions against the fake through `ConnectionManager`, the car's status words |
| phone, platform | 21 | `PhoneHeatTest` (thresholds, hysteresis, tap to resume, and the view model: reduce keeps the stream, pause stops it, resume restarts it, recording untouched, covered → nothing decoded, PiP ignores cover), `PlatformPolicyTest` (PiP actions by version and limits, aspect clamp, exit reasons incl. Memory Limiter on 37.0/37.1/37.2, profile cap and the gzip store, jank tally, occlusion by version, memory budget, Handoff routes, extras and pairing fallback) |
| phone, transfer/ and diagnostics/ | 24 | `TransfersTest`: MediaStore values (column names, Movies/Pictures, DATE_TAKEN, IS_PENDING 1 then 0), the pending row deleted after a failed write, a failed publish and a cancel, the path by Android version (29–33 in the app, 34+ the service, Share always in the app), a refused service start, saving to the phone and to the gallery against the fake (clip time, no second copy), a dropped link resumed from the partial file, final answers not retried, the Viewer on API 33 and 34, notification words, share types, and a source check that every ACTION_SEND sets ClipData and the read grant. `JobDiagnosticsTest`: words for every pending reason, ranking, "since" from the history, what each Android version can tell, the System line |
| phone, update/ | 42 | `ReleaseRulesTest`: `release.json` parsing (asset URLs from the GitHub release, unknown fields ignored, unknown `format` ignores the release, a missing asset or malformed field drops only its entry, sizes must match the GitHub asset), version comparison, which APK entry is this app's (flavour, package, version code), the certificate check (history contains the installed cert, current cert equals `cert_sha256`, wrong rotation, several signers, wrong package or version refused), counter/min_counter, upload pauses, data use, check cadence and GitHub's rate-limit headers. `FetchTest`: 404 quietly as "No releases yet", ETag → 304 without refetching `release.json`, rate limit held for Check now, unknown format, resumable downloads (Range + If-Range, a 200 starts over, a changed file is not spliced, wrong hash or size thrown away). `UpdatesFlowTest`: against the simulated camera, download → upload (link notification segment) → "Install now" only on the tap → installing → restarting → done; an upload resumed from the camera's offset after the link dropped; no upload during an event clip or a clip download; rolled back, failed with the code, refused (`rollback`), a camera below `min_counter`, 404, waiting for Wi-Fi and Data Saver; the app: verified and installed when the app is not in use, wrong certificate refused and deleted, "Install unknown apps" first, not while in use, Android's confirmation (still there after the next check, asked again by Install once swiped away), an install cut off by the end of the process, an older APK ignored; the install state machine |
| phone, live/ Wi-Fi lock | 10 | `LiveWifiLockTest` (fake platform lock): one platform acquire for several holders, release at the last, a hold closes once, `releaseAll` and late closes, a refused lock logged, retried and never released; a stream holds it from its first frame to its end, early stop, failure and cancellation, none without a frame; the Live screen holds it while started and lets go on stop and when cleared; the car feed holds it through a `session_limit` reconnect and lets go when hidden or closed; the log lines |
| phone, media/ | 13 | Android Auto media app: ids, tabs, voice search, words, events grouped Today/Earlier, status items, artwork cadence and tuning, the picture setting and the three artwork layouts, and that the media code never touches audio focus or audio output |
| phone, navigation | 10 | `NavTest`: switched off the camera takes no route and the screen knows, no index is said plainly, an index keeps only what could be taken (https, hex ids, sizes), import takes only a pack and names the file by its id, a download must be the index's file, places in their file; the screen's model on the simulated link: a place by name, the route from the camera's position, start and stop, planned again when the car has moved, no position, no map for the place, the camera without the map, a `geo:` link with words, typed coordinates |
| camera, navigation | 5 | `NavLogicTest`: `geo:` links (RFC 5870, `?q=` with coordinates, a label, words), what is refused, saved and recent places, their file, the camera's room for a pack |
| core-bridge | 11 | dtt-core records → app model (live messages, summaries, delete and Not-an-event results, GPS, history, verification, actions, updates), settings JSON, error mapping (4002 → `revoked`, closed objects → `not_connected`), ETag sidecars, IP-literal rule. Never loads the native library |
| core-bridge, opt-in | 6 | `CoreHostSmokeTest`, group `host`: see below |
| core-bridge, opt-in | 17 | `CoreCamwebTest`, group `camweb`: against a real camweb, see below |
| core-bridge, opt-in | 5 | `CoreRecorderdTest`, group `camweb` + `-Pdtt.recorderd.bin`: Library, playback, a clip in parts by the camera's index, and Performance on a card recorderd wrote, and its settings on its own socket, see below |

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
directories per run; needs ffmpeg and ffprobe), pairs with the QR payload from the mock's
loopback debug route (202 pending, then the debug stand-in for the camera's Approve button, then
200), then drives `CoreCameraRepository` like the app: hello features,
events snapshot and history with prompt cancel, live front (H.264) and rear (H.265) demuxed by
`Fmp4` and decoded by ffprobe frame for frame, viewer slots freed at once on cancel, files,
thumbnails and summary, downloads (full, resume with `If-Range` from the stored ETag, complete
file recognised by `HEAD`, restart without a tag, cancel and resume, non-file sink), GPS tracks,
a verified STORED Incident pack (and nothing written with a wrong device key), moments, Not an
event, delete, actions, update upload, verify and install (and a refused package), the clients
list and passphrase rotation, a map pack and a route (the test town of `dtt-navpack fixture` in
`src/test/resources/town.dttmap`: read, searched and routed on by `CoreMapPacks`, sent, the route taken, a
damaged route and a route without its map refused, removed), then unpair:
the events stream ends with `revoked` and the old key gets 401.

```sh
CARGO_TARGET_DIR=/tmp/dtt-host cargo build -p camweb                                                 # from the repo root
./gradlew :core-bridge:testDebugUnitTest -Pdtt.core.hostLibDir=/tmp/dtt-host/debug -Pdtt.camweb.bin=/tmp/dtt-host/debug/camweb
```

**On a card recorderd wrote (no phone).** `CoreRecorderdTest` (group `camweb`, skipped without
`-Pdtt.recorderd.bin`) records a card with `recorderd sim` (130 s on 18 Dec with an impact, then
recording on in real time with `--start-utc now`), serves it with `camweb -mock -mock-dir` (the
`.camweb-mock` marker keeps the mock's own clips out) and drives `CoreCameraRepository` like
the app: the listing (Normal and Event clips, `.s_Front` low-res copies, thumbnails, lengths of
fragmented clips), the Viewer's play path (front low-res, rear and full front files fetched,
indexed by `Fmp4Index`, every frame decoded by ffprobe, a seek with ffmpeg), the camera's index of a
clip against `Fmp4Index` and the clip put together from ranges fetched out of order, and Performance
with the live stream open: the armed state on the stream within 2 s, at least 5 samples a
second while armed, the result event, the result's clip in the listing and playable, and the
same clips from a fresh connection. The PATCH bodies the app builds for clip length, speaker
volume, anti-flicker and sound go to the running recorderd over its own socket (`camweb -mock` has
its own settings).

```sh
CARGO_TARGET_DIR=/tmp/dtt-host cargo build -p camweb -p recorderd                                    # from the repo root
./gradlew :core-bridge:testDebugUnitTest -Pdtt.core.hostLibDir=/tmp/dtt-host/debug -Pdtt.camweb.bin=/tmp/dtt-host/debug/camweb -Pdtt.recorderd.bin=/tmp/dtt-host/debug/recorderd
```

## Languages

The app speaks English, Hindi, Spanish, Portuguese (Brazil), Russian, Turkish, Polish and Persian,
as far as each is translated; a text without a translation stays English. It follows the phone's
language, or the one chosen in Settings › This app › Language. On Android 13 and later that choice
is Android's own per-app language, so the phone's settings show the same one; before that the app
keeps it itself (`i18n/AppLanguage.kt`). A change starts the screens again and renews what is shown
outside them: the link's notification, the notification channels, the widget, Android Auto and,
where the camera has the voice, its spoken warnings. The car app `dtt.a800s.live` takes the
language from the full app when its car session starts.

**In the code** the English text is the key (`camera/…/i18n/Tr.kt`):

| | |
|---|---|
| `tr("Format card")`, `tr("{0} of {1} clips", a, b)` | a text, with what goes in it |
| `trn(n, "{0} clip", "{0} clips")` | a text that counts; `{0}` is the number, `{1}` … the rest |
| `tr("Drive##drivetrain")` | words with two meanings: the note after `##` is for the translator and never shown |
| `trKey("Events")` and later `trOf(key)` | a literal in a place that is made before the language is set: an enum's constructor |
| `trOf(text)`, `trError(message)` | the camera's own English (errors, heat steps), listed in `i18n/camera.txt` |
| `cameraText(text)` | the names, options and help of the camera's settings |

Write whole sentences, not pieces joined with `+`: other languages order them differently. Only
literals, and never in a top-level `val` or a `const`: it would keep the language it was made in.
Don't compare translated texts. Units (km/h, MB, °C) are not translated. Dates and numbers use
`Locale.getDefault()`, which the app sets with the language, in the phone's region. Clip names, the
stamp on the video and everything sent to the camera or to GitHub stay in English.

Persian runs from right to left. Layouts turn by themselves; what is drawn by hand uses
`DrawScope.fromStart()` (`ui/common/Rtl.kt`), and what shows time (the player's bar, a clip's
length) stays left to right. `Txt` keeps texts of only numbers and Latin names left to right. The
digits are 0-9, as on the camera.

**The texts.** `tools/i18n/extract.py` collects the keys into `i18n/keys/AREA.json`, one area per
source folder, with the files that use each (`shared.json`: used in several areas). They are for
translators and are not in the APK. A translation is
`phone/src/main/assets/i18n/LANG/AREA.json`, `{"English": "translation"}`, with the same `{0}` …;
a counting text has its key and its forms joined with `||`, in the order of `I18n.pluralForm`:
two for es, pt, tr, hi and fa (one, other), three for ru and pl (one, few, many).

```sh
tools/i18n/extract.py               # after new or changed texts: write the keys, then check
tools/i18n/extract.py --missing es  # what Spanish still lacks, by area
```

`./gradlew testDebugUnitTest` runs the check too (`checkTexts`, needs `python3`): a key that isn't
a literal, a translation of a text the app doesn't have, other placeholders or a wrong number of
plural forms fail it. Missing translations are only reported.

**A new language**: its code and own name in `I18n.LANGUAGES`, its plural rule in `pluralForm`
(and `RIGHT_TO_LEFT` if it is), the number of forms in `PLURALS` of `extract.py`, a line in
`phone/src/main/res/xml/locales_config.xml`, and the tables in `assets/i18n/LANG/`. The few texts
Android itself reads (the tile's and widget's names) are in `res/values-LANG/strings.xml`.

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
                ui/map/ (MapLibre wrapper, base-map choice), diag/ (exit reasons, memory
                budget, profiling results), transfer/ (clip downloads, the download
                service, MediaStore), diagnostics/ (JobScheduler pending reasons),
                update/ (app and camera updates from GitHub Releases)
```

- **Repository.** `CameraRepository` mirrors API v1: hello, pairing steps (`pairStart` with a
  `PairingPassword.Qr` or `.Code`, `pairConfirm` → `Confirmation.Pending` or `.Approved`), clients,
  revoke and passphrase rotation, events as a
  `Flow<CameraUpdate>` (merged state plus events), status, still with ETag, live, files,
  download, moments, Not an event, Incident pack, settings, actions, time and update.
- **Fake.** `FakeCameraRepository` keeps camera state, events, the pairing window with its display
  QR code and code (a new secret and code after each failure), the Approve/Deny question with its
  check code and 60 s timeout, other clients (`Config.otherClients`), passphrase rotation, still frames from generated sample JPEGs (24 frames, labelled SIMULATED), live as JPEG
  frames, clips and GPS logs for 14 trips over a week, heat steps, update install and a simulated
  Incident pack. System → "Simulated camera" opens pairing, presses Approve or Deny and triggers
  impacts, heat, rear-camera unplug and loss of range. The pairing screen offers "Use the
  simulated camera's code" (the emulator's camera can't see the fake display) and the camera's
  buttons.
- **Core.** `CoreCameraRepository` calls the blocking `DttClient` on `Dispatchers.IO` and
  exposes Flows. `bind()` passes `LinkBinding.networkHandle`, which the link layer takes from
  `Network.getNetworkHandle()`, as `ClientConfig.networkHandle`. Core then binds every HTTP and
  WebSocket socket to the app-only Wi-Fi before connecting. The address must be an IP literal
  (192.168.1.1), and `bind()` rejects anything else. `bind()` also takes the device key from
  pairing (for Incident packs). Events run on `DttEventSocket` with `cursorOnMessage` resume and
  `reconnectDelayMs` backoff; a 4002 close (key revoked) ends the stream as `revoked` instead of
  reconnecting. The events and live readers block on `Dispatchers.IO`; cancelling the collection
  calls `disconnect()`, which wakes the blocked read at once. `hello()` keeps only the features
  this repository implements (`clients` and `network` for *Paired phones*; not `moments`) and
  hides `incident` without a device key.
  - Downloads use `downloadToFileWithProgress` and report progress as a Flow (conflated). The
    ETag from the first report goes to `.<name>.etag` next to the file; a later download with
    `resumeFrom > 0` resumes with Range + If-Range against it, starts over when there is no tag,
    and a complete file costs only a `HEAD`. Cancelling stops at the next report (up to 30 s if
    the camera paused the transfer).
  - Incident pack: download each file of the clip and `manifest(path)`, check with
    `verifyIncidentFile` and the device key, and only if every file passes write the ZIP
    (`IncidentZip`, shared with the fake: STORED entries, `incident.json` with SHA-256s,
    `README.txt`, `<name>.manifest.json`, `<name>.manifest.sig`). Otherwise nothing is written.
    The Viewer's file is `incident-Event-EV….zip`: the clip id's slash becomes a dash.
  - Trips: `gpsLogs` + `gpsLog` (core downloads and parses each log on the phone) through
    `CameraRepository.gpsTrack`, then `Trips` as before.
  - Settings: a value goes back in the type the schema gives it: `bool` and `int`, and also an
    `enum` whose option values are JSON numbers (recorderd's clip length, speaker volume, GPS log
    days). Options that are strings of digits (anti-flicker `"50"`) stay strings.
  - File names: a file whose name is empty, starts with a dot, or holds a slash, a backslash or a
    control character is dropped (`CoreMapping.plainName`), and so is a clip left without files. The
    names become file names on the phone (Save, the play cache, Incident packs; thumbnails are kept under hashes), and the camera's
    answers are not authenticated.
  - Updates: a package the app downloaded (`UpdatePackage.file`) is uploaded from where it is;
    any other is staged in the cache dir first. `uploadUpdateFile` sends 4 MiB chunks from the
    camera's `received_bytes` (resume), then the flow waits for the camera to report `verified`
    (or its failure code). See "Updates".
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
  - CDM `WifiDeviceFilter`: from a QR code exactly its SSID (quoted, anchored) and, on Android
    11+, its BSSID, single device; for the typed fallback `^DTT-A800S-[0-9A-F]{4}$`;
  - `WifiNetworkSpecifier` with SSID, pinned BSSID and passphrase (WPA3 for `wpa3-sae`, else
    WPA2; the hotspot never runs open), no `NET_CAPABILITY_INTERNET`, so mobile data keeps the
    default route;
  - `Network.getNetworkHandle()` passed to the repository;
  - Android 14+: a `LocalOnlyConnectionFailureListener` added for each join and removed after it;
    a failure ends the join at once with a `JoinFailure` (A53). `JoinRetry`: a passphrase refused
    for a whole minute stops the loop until "Pair again" (or the user's own Connect), not sooner:
    a camera that has just started refuses the right one too (CAMERA-ISSUES A60); a cancelled
    system dialog (16+) stops it until the user or a car trigger starts it; every other reason
    backs off as before. Screens, the notification and the widget say the reason
    (`JoinFailureWords`);
  - `keepsOtherWifi` (`isStaConcurrencyForLocalOnlyConnectionsSupported`, 12+; false before): display only;
  - the car's Bluetooth association is never in its `associations()` and never removed by
    `forget` or `disassociate` (`CarAssociations`), so A31's "one camera association" tidy-up and
    unpairing leave it alone.

  Car triggers (UI-6): with no car chosen, `CarBluetoothReceiver` (`ACL_CONNECTED`, car audio or
  hands-free class) and `AndroidAutoTrigger`. Settings › Connecting › "Choose your car's Bluetooth" (Android
  13+, `CarPresence`): Android's chooser for any Bluetooth device, a separate CDM association,
  then `startObservingDevicePresence` (an `ObservingDevicePresenceRequest` by association id on
  16+, the address on 13–15). Android binds `CarPresenceService` (`CompanionDeviceService`,
  `BIND_COMPANION_DEVICE_SERVICE`, enabled from API 33 by `@bool/car_presence`) while the car is
  connected; "connected" starts the link like the other triggers, "disconnected" clears a stale
  "Tap to connect". The broadcast receiver then reacts only to that car's address. Removing the
  car stops observing it and removes its association only. Car triggers don't restart a loop
  stopped for a wrong passphrase; the tile, the widget and notification taps do.

  The link notification (`Notifications.link`, content from `LinkStatus`): Android 16+ builds a
  platform `Notification` with `ProgressStyle` (one segment in the link's tone, full while
  connected, indeterminate while connecting; or one segment per `LinkProgress` item) and
  `setShortCriticalText`; from 36.1 it asks for promotion (`setRequestPromotedOngoing`) while the
  link is up or being brought up, not while the app waits for the user. It meets the Live Update
  rules (ongoing, title, no custom views, not a group summary, not colorized, channel LOW,
  `POST_PROMOTED_NOTIFICATIONS` declared). From 37.0 the status words and the bar carry
  `Notification.createSemanticStyleAnnotation` / `Segment.setSemanticStyle`; on 36.x the bar has
  plain colours. Swiping it away stops promotion until the next start (`LinkDismissReceiver`).
  System › This phone shows whether Live Updates are allowed (`canPostPromotedNotifications`) and
  opens Android's setting.
- **Pairing (UI-12).** Scan the QR code (`ui/pair/QrScanner`: CameraX preview and analysis,
  ZXing `MultiFormatReader` for QR only, also inverted; the camera permission is asked on that
  screen only; other QR codes keep the scanner running) → parse it (`PairingQr`) → CDM for exactly
  that SSID and BSSID (PairAllow) → join with its passphrase and security → hello (same
  `camera_id`, window open) → `pairQr` in core (SPAKE2 with the QR secret, sealed bundle; core
  checks camera id, SSID and BSSID again) → the phone shows the 4-digit check code and polls
  `pair/confirm` once a second until the camera's Approve (at most 95 s) → Keystore-wrapped store
  (AES-256-GCM, `noBackupFilesDir`). Fallback ("Enter the code instead"): the six digits and the
  Wi-Fi passphrase from the display, CDM with the DTT pattern, join with WPA2, `pair`, the same
  approval. A wrong passphrase costs no attempt; a wrong code shows a new one; a stale QR code
  asks to scan the new one. Haptics: Success on a recognised code, Key per digit, a Tick
  when the camera waits for Approve, Error on a wrong code, deny, timeout or unusable code,
  Success when paired.
- **Security (S9, S14).** `ui/common/UserGate`: before format, reset, deleting clips, removing
  phones, *Forget all*, unpair (and "forget on this phone only") and camera settings (including
  the mic toggles on Home and Live), the androidx.biometric prompt asks for a Class 3 biometric
  or the screen lock (Class 2 on Android 10). One pass covers 60 s of further changes; a phone
  without a screen lock is not asked; a refusal buzzes Error. Viewing is never gated, so the car
  and a locked phone keep working. *Paired phones* (Settings, when the camera has `clients`)
  lists `GET /clients`, removes one, and *Forget all* removes every other client, then rotates
  the hotspot passphrase (`network`) and stores it for the next join. `MediaArtProvider` checks
  `callingPackage` (Android Auto, system UI, this app) and, when that is null, that
  `Binder.getCallingUid()` is this app's uid.
- **UI.** Navigation 3 hub (Home is the root, no tab bar). The view models are scoped per
  entry. Home has the picture (front, rear PiP) and one sheet, resting or raised. Accessibility:
  content descriptions on pictures and icons, headings, 48 dp minimum touch targets, state
  descriptions, live regions for pairing errors, and sp type throughout (dynamic type).

## Newer Android: PiP, heat, diagnostics, Handoff

Every item is gated on the phone's version (`Build.VERSION.SDK_INT`, and `SDK_INT_FULL` against
`VERSION_CODES_FULL.CINNAMON_BUN_2` for Android 17 QPR2, 37.2); on an older phone the app does
what it did before. The pure rules are unit-tested; nothing here has run on a phone yet.

| What | Android | Code |
|---|---|---|
| Picture-in-picture Live | 12+ | `ui/live/Pip.kt`, `MainActivity` |
| PiP primary and overlay actions | 17 QPR2 | `PipActions.plan` |
| Frame drops from the compositor | 17 QPR2, SurfaceView only | `live/FrameJank.kt`, `car/CarVideoSurface.kt` |
| Phone heat policy | 10+ (status), 11+ (headroom) | `live/PhoneHeat.kt`, `LiveViewModel` |
| Pause decoding while covered | 15+, strict mode on 17 QPR2 | `live/Occlusion.kt` |
| Why the app last stopped | 11+ | `diag/ExitReasons.kt` |
| Live view memory budget | 17 QPR2 | `diag/MemoryBudget.kt` |
| Profiling triggers, export | 17 | `diag/Profiles.kt` |
| Handoff | 17 | `ui/Handoff.kt`, `MainActivity` |

- **Picture-in-picture.** While Live is on screen, leaving the app (Home gesture, another app)
  puts the live view in a PiP window (`setAutoEnterEnabled`, Android 12+), at the stream's aspect
  ratio (from its Meta, clamped to 2.39:1 … 1:2.39) with seamless resize, animating from where
  the video sits on screen (`setSourceRectHint`). Leaving Live inside the
  app turns auto-enter off again. In PiP only the video shows (a line when it isn't live) and the
  other camera's still is not fetched; the camera serves one low-resolution live stream per
  camera (API §7), so there is no lighter stream to switch to. Buttons: **Lock clip** (only when
  the camera has `moments`; Phase 1 has not, A44) and **Switch camera** (disabled without a rear
  camera). On 17 QPR2 they go through `setActions(list, primary)` with Lock clip as the primary
  action and `setOverlayActions(list, primary)` cut to `getMaxNumPictureInPictureOverlayActions()`;
  before, plain `setActions(list)`. The buttons are explicit, immutable PendingIntents to a
  receiver that is not exported. `MainActivity` now handles `orientation|screenSize|
  smallestScreenSize|screenLayout` itself, so entering PiP keeps the video's surface and decoder;
  as a side effect rotation no longer recreates the activity (Compose re-lays out; the Live
  surface is resized instead of rebuilt). Android 10 and 11 get no PiP (no auto-enter API).
- **Frame drops** (`SurfaceView.registerOnJankDataListener`, 17 QPR2). Counted per session: janky
  frames by cause (app, compositor, other), frames never presented, actual − intended present
  time when the frame had one, and the longest gap between presented frames. Only a SurfaceView
  has the listener: the car's live view (`dtt.a800s.live`) uses one, and logs its summary under
  `DttLive` ("live session (car): …"; that package has no screen to show it). The phone's Live
  and Home pictures are TextureView-backed embedded surfaces (for predictive back), so
  System › Diagnostics says "Not available: this view draws through a TextureView" and shows the
  player's own latency and dropped frames instead.
- **Phone heat** (`PowerManager.addThermalStatusListener`, 10; `getThermalHeadroom(10 s)`, 11,
  polled every 10 s and never faster than every 1.5 s, NaN treated as unknown). Only while Live is
  on screen. `ThermalPolicy`:

  | Phone | Live view |
  |---|---|
  | headroom ≥ 0.85 or status SEVERE | reduced: only key frames are decoded, "Phone is hot · live view reduced" |
  | status CRITICAL or worse | paused: the stream stops (the viewer slot is freed), "Tap to resume" brings it back reduced until the status climbs further |
  | status ≤ MODERATE and headroom < 0.70 (or unknown) for 30 s | back to normal (paused → reduced first, after 30 s below CRITICAL) |

  The camera has no lighter stream or lower frame rate to ask for (API §7), so "reduced" is done
  on the phone. Recording on the camera is never touched.
- **Covered window** (`WindowManager.registerTrustedPresentationListener`, Android 15; the owner's
  note said 14, but the API is level 35). It reports on the app's own window, which Live fills
  with video: less than 1 % of the window shown for 500 ms counts as covered, and decoding pauses
  (`DecodeMode.NONE`) while the stream keeps running, so it resumes at the next key frame. On 17
  QPR2 the thresholds use `SIGNAL_MODE_STRICT_OCCLUSION` (only truly opaque windows count). The
  signal is ignored in PiP, where the window is scaled down on purpose.
- **Why the app last stopped** (`getHistoricalProcessExitReasons`, Android 11). Read at every start
  off the main thread, logged under `DttDiag`, and listed in System › Diagnostics (newest five).
  `REASON_MEMORY_LIMITER` and `REASON_ANOMALY` are named on 17 QPR2; on 17.0 and 17.1 a Memory
  Limiter kill comes as `REASON_OTHER` with "MemoryLimiter" in the description and is named the same.
- **Memory budget** (`MemoryBudgetManager`, 17 QPR2). While Live plays, the process budget is the
  usage at start + 48 MB + one ARGB frame + 8 compressed access units of the stream's size
  (`LiveMemoryBudget`); the over-budget listener is registered first, on its own thread, and
  trims at most every 10 s: the player drops its input backlog and arrival times and goes on at
  the next key frame. Decoded frames are graphics buffers, which the budget does not count. The
  clip pictures in memory go too (they come back from storage, see "Library"); the Trips GPS cache
  is left alone (refetching a log costs about 80 s, A22). 37.2 throws when a budget exceeds a system limit; that is caught and logged.
  The `<memory-budget>` manifest element was not added: developer.android.com documents its
  syntax only for system apps (source.android.com), not for apps like this one.
- **Profiling** (`ProfilingManager`, 17). `TRIGGER_TYPE_OOM`, `ANOMALY`, `KILL_EXCESSIVE_CPU_USAGE`
  (24 h cooldown each) and `COLD_START` (72 h) are registered once (they persist across restarts)
  and results are collected at every start on a background thread, debug and release alike. Each
  result is gzipped from `files/profiling/` into `files/diagnostics/profiles/`; the newest 3 are
  kept, 50 MB at most (`ProfileCap`). System › Diagnostics › **Share profiles** hands them to the
  share sheet through the FileProvider; nothing is uploaded.
- **Handoff** (`Activity.setHandoffEnabled`, `onHandoffActivityDataRequested`, 17). On while Live
  or a clip's Viewer is on top. The other device gets a launch of `MainActivity` with
  `dtt.handoff.route` (`live` or `clip`) and `dtt.handoff.clip` (the clip id, checked against
  `<Category>/<name>`); no web fallback. It opens that screen only if that phone is paired with a
  camera, otherwise pairing. A crafted launch can only open a screen the app shows anyway.
- **Report a problem** (docs/DIAGNOSTICS.md). Both packages log info, warnings, errors and crashes
  to their own `files/logs/app-0.log` (`diag/AppLog.kt`, a bounded queue and a background
  writer, rotated at 256 KiB). System › Diagnostics › **Report a problem** collects this log,
  the live package's (its `LogProvider`, signature permission), this process's logcat, exit
  reasons, versions and the camera's bundle (`GET /api/v1/diagnostics`), redacts it all with
  dtt-core's rules (`CoreRedaction`), shows every file, then opens the GitHub issue form
  prefilled (`IssueReport`) and saves or shares the zip (`ProblemReport`, `DiagReport`). The
  issue is public; the screen says so. Nothing is uploaded by the app.

## Wi-Fi lock for live video

The owner reported choppy Android Auto live video. On 21 Dec 2026 an S23 Ultra pinged the camera's
AP 10 times a second. It lost 51–58 % of the pings while the camera was scanning; netd is fixing
that on the camera side. With the camera's scans paused, about 95 % arrived, with occasional gaps.
Until this change the app took no Wi-Fi lock anywhere. The phone's own Wi-Fi power save and
background scans can also leave gaps.

**What the app does** (`live/LiveWifiLock.kt`):

- The full app (`dtt.a800s`, the process that owns the camera link and its sockets) holds one
  `WIFI_MODE_FULL_LOW_LATENCY` lock named `dtt.a800s:live-low-latency`. On Android 10–13 it also
  holds a `WIFI_MODE_FULL_HIGH_PERF` lock named `dtt.a800s:live-high-perf`. Both are
  non-reference-counted platform locks.
- `LiveWifiLock` counts holders itself. Each live stream in the process takes a hold on its first
  frame and closes it in a `finally` when the stream ends: the camera ends it, the link fails, or
  the collector is cancelled.
  - The streams are wrapped with `CameraRepository.holdingWifiForLive`: the Live screen and its
    PiP ("phone live"), the Home picture when it is live ("home picture"), the "A800S live" car
    view through `LiveBridgeProvider` ("car live"), and the media card's live artwork ("media
    card").
  - Each stream already runs only while it is shown. The Live screen stops on `onStop` (it keeps
    running in PiP) and when its view model is cleared. The car view stops when the car hides it
    or the live app closes its pipe. Phone heat can pause the stream, which also drops the hold.
  - The platform lock is taken at the first hold and released at the last.
  - `DttApp` also calls `releaseAll` when the camera link leaves Connected. If the process dies,
    Android drops its locks.
- The live package (`dtt.a800s.live`) takes no lock. It has no Wi-Fi or sockets; it only draws
  frames it gets over the pipe.
- `android.permission.WAKE_LOCK` (normal) is declared in the full flavour. No other permission
  was added.
- The app's log (`DttWifiLock`) records each acquire and release: who, what was taken, the screen
  state, this process's importance, and how long the lock was held. For example:
  `acquired (low latency) for car live rear; screen off, app is a foreground service only (low
  latency waits for the foreground)`, then `released after 754 s: car live rear stopped`.

**What the docs and AOSP say** (read 21 Dec 2026):

- **Low latency still works on Android 14–17, with conditions.** The
  [WifiManager reference](https://developer.android.com/reference/android/net/wifi/WifiManager#WIFI_MODE_FULL_LOW_LATENCY)
  says the lock "is only active when the device is connected to an access point", "only active
  when the screen is on", and "only active when the acquiring app is running in the foreground".
  It may also reduce throughput and the frequency of Wi-Fi scans.
  - What it does
    ([AOSP Wi-Fi low latency](https://source.android.com/docs/core/connect/wifi-low-latency)):
    the framework turns Wi-Fi power save off and calls the chip HAL `setLatencyMode`.
  - The same page has a test switch: `adb shell cmd wifi force-low-latency-mode enabled|disabled`.
- **"Foreground" means the app's importance is `IMPORTANCE_FOREGROUND`.**
  [`WifiLockManager`](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/main/service/java/com/android/server/wifi/WifiLockManager.java)
  (AOSP main) checks exactly that. A resumed or visible activity counts, including one in PiP.
  - `IMPORTANCE_FOREGROUND_SERVICE` is not enough. The only exception is an app holding
    `REQUEST_COMPANION_PROFILE_AUTOMOTIVE_PROJECTION`, which is Android Auto itself. Such an app
    is also exempt from the screen-on rule. That permission is role-only, so our apps can't get
    it.
  - `CameraConnectionService` being a foreground service therefore doesn't make the lock work.
    WifiLockManager judges the lock by the app's uid importance, not by which component took it.
- **High perf is not a no-op, and on Android 14+ it is the same lock as low latency.** The
  [reference](https://developer.android.com/reference/android/net/wifi/WifiManager#WIFI_MODE_FULL_HIGH_PERF)
  marks it deprecated in API 34 and says it "is automatically replaced with
  `WIFI_MODE_FULL_LOW_LATENCY` with all the restrictions documented on that lock".
  - WifiLockManager does that when the DeviceConfig flag `high_perf_lock_deprecated` is set (it
    is by default) and the phone runs Android 14 or later.
  - On Android 10–13, high perf still keeps power save off with the screen off and in the
    background. That is why the app takes it there.
- **The car app does not count as foreground.** The
  [CarAppService reference](https://developer.android.com/reference/androidx/car/app/CarAppService)
  says: "When the app is running in the car display, the system will not consider it as being in
  the foreground". In Android Auto the phone's screen is usually off as well.
  - So on Android 14+ neither package's lock takes effect during a drive unless the phone's own
    screen is on and showing our app. The log's `screen off, … foreground service only` line
    shows when that is the case.
  - The lock still helps the phone's Live screen and PiP, and Android Auto on Android 10–13.
  - Which process states Android Auto's host gives a bound car app is not documented. Treat any
    other answer as unverified until `dumpsys wifi` shows otherwise.
- **The lock acts on the primary station only.** WifiLockManager applies its mode to
  `getPrimaryClientModeManager()`. Its "connected" condition counts any station.
  - Power save is per interface, so it is switched off only on the primary station.
  - `WifiNative.setLowLatencyMode` has no interface argument; it is a chip-wide HAL call.
  - The camera link is a `WifiNetworkSpecifier` request (`AndroidCameraLink`). How Android serves
    it is decided in
    [`ActiveModeWarden`](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/main/service/java/com/android/server/wifi/ActiveModeWarden.java).
  - On a phone with STA+STA for local-only connections (System › This phone says so), the camera
    is on a secondary `ROLE_CLIENT_LOCAL_ONLY` station. There the lock's power-save change misses
    the camera's interface; only the chip-wide latency mode reaches it.
  - On a single-station phone the camera link is the primary station, and the lock applies in
    full.
- **What else reduces the phone's own scans.**
  - When the specifier connection uses the primary station,
    [`WifiNetworkFactory`](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/main/service/java/com/android/server/wifi/WifiNetworkFactory.java)
    calls `setSpecificNetworkRequestInProgress(true)`. That turns auto-join off, so
    `WifiConnectivityManager` skips its connectivity scans.
  - With a secondary station, the primary keeps auto-join and keeps scanning for saved networks.
  - App scans are throttled to 4 per 2 minutes for a foreground app, and 1 per 30 minutes for all
    background apps together
    ([Wi-Fi scanning overview](https://developer.android.com/develop/connectivity/wifi/wifi-scan)).
    That holds unless **Developer options › Networking › Wi-Fi scan throttling** has been turned
    off. Leave it on.
  - Low-latency mode may also scan less (see above).
  - A normal app has no API to stop system scans: `allowAutojoinGlobal` and
    `setScanThrottleEnabled` need privileged permissions.

**Check on the S23** while live view plays (phone Live screen, then Android Auto):

- Run `adb shell dumpsys wifi | grep -iE "WifiLock|low latency|high perf|Locks (acquired|held)"`.
  - "Locks held:" should list `WifiLock{dtt.a800s:live-low-latency type=4 uid=…}` while live
    plays, and nothing from us after it stops.
  - "Locks acquired: … full low latency" should go up by one per playing session, not per
    reconnect storm.
- `dumpsys` lists the locks but not whether low latency is active. To see that, turn on
  `adb shell cmd wifi set-verbose-logging enabled`, then run
  `adb logcat -s WifiLockManager`.
  - Look for `Current opMode: … New LockMode: 4` (4 is low latency, 0 is no lock in effect) and
    `onActivatedStateChanged activated=true|false`.
  - Phone Live screen, screen on: expect mode 4.
  - Android Auto with the phone's screen off: on Android 14+, expect no change to 4.
  - Samsung's Wi-Fi stack may differ from AOSP; that is what this check is for.
- `adb shell cmd wifi status` and System › This phone show whether the camera is on a second
  station. If it is, the power-save change does not reach the camera link.
- For an A/B test, run the 10 Hz ping with
  `adb shell cmd wifi force-low-latency-mode enabled`, then with `disabled`.
- Read the drive's `DttWifiLock` lines in the app log (Report a problem).

## Motion between screens

`ui/ScreenStack.kt` shows the back stack; of Navigation 3 only the runtime is used (the entries, their
saved state and view models), not its `NavDisplay`. NavDisplay treats a screen that is still opening as
not there yet, so a back swipe begun in that time made the page see-through or removed it under the
finger. Here every change between two screens has its own state (`ScreenMotion.Moving`), and a new one
replaces it whole: nothing of one is left over in the next. At rest only the top screen is composed.

- **Open and close**: Material shared axis X on the theme's springs.
- **Back gesture**. The screen moves half as far as the finger, sideways and up and
  down, straight from the touch events (no spring between). It shrinks to 90 % within the first
  100 dp, towards a point 80 % across from the edge the swipe began at and as high as the finger was
  then; its corners go from 4 to 28 dp with the system's progress. The screen below lies still under
  30 % black. On release the upper one leaves to the right in 200 ms (from either edge) and the black
  goes with it; a cancelled one goes back in 310 ms. Nothing moves before the lower screen is composed
  (at most 400 ms), and the upper one comes off the back stack only when it is out of sight, because
  composing without it takes several frames' time. A gesture's frames recompose nothing. A screen's
  own `BackHandler` still comes first. The 3-button bar gives the normal pop.

## Library

**Clips near a place** (`library/PlacePick.kt`, `camera/logic/NearPlace.kt`): the pin in Library's title row opens a map of
the drives and of the places the car stood at. A tap picks a place (beside a road it goes to the road), 100 m to 1 km around
it counts as near, and the clips found show in Library until the cross on the "Within …" pill. It is worked out on the phone
from the GPS fixes in the camera's logs; a clip without a fix in its time is left out, unless the car is known to have stood
where the fixes before it end. The place is kept in memory only and goes when Library closes.

The Library shows clips and pictures at once when opened; the camera's list comes in behind them.
`ui/library/LibraryStore.kt` holds one list and one thumbnail cache for the app.

- **Clip list** (`ClipListCache`). Kept in memory and as `files/library/clips.json` (versioned,
  written to a temporary file and renamed; a damaged or older file is ignored). It shows in every
  connection state. Connected, the list is fetched again behind it: 60 clips first, then 200 a page,
  at most 2,000. Each page shows as it comes, followed by the kept clips older than it; after the
  last page the list is exactly the camera's. A thin bar at the top is the only sign of it. A
  failed refresh keeps what is shown. A newer refresh replaces an older one, and a clip deleted
  here does not come back with a page that was read before, also when the screen is left before the
  camera has answered the delete. The camera may leave `duration_s` out
  of a listing; the length known for the same path, size and time stands.
- **Trips** never hold the list back: it is grouped by the trips already known (else by day), the
  GPS logs are read after the last page, and then it is grouped again. No GPS data and no trip is
  written to the phone's storage. The list may be cut into other rows then, so the topmost clip on
  screen is looked up in the new list and put where it was (`LibraryRows.place`). Home's distance
  of the week needs the same logs and waits until the pictures fetched ahead and any whole listing
  are in (`LibraryStore.quiet`). A read of the logs that has begun is not stopped when the Library opens.
- **Thumbnails** (`ThumbnailCache`), for Home, Library and the Viewer: decoded in memory (48 MB,
  less on phones with little memory), as JPEG in `cache/thumbs/` (64 MB, the ones used longest ago
  go first), then from the camera. A picture in memory is drawn in the tile's first frame. At most
  three fetches run, several askers share one, and tiles scrolled away before theirs began are
  skipped. A tile on screen waits for the camera to connect, and asks again after a failure: 5 s
  later, then after twice as long each time, up to a minute. File names there are hashes, not the camera's names. "No thumbnail" is remembered for
  closed clips until the process ends; failures are not remembered.
- **Photo or video.** A video's tile has a dark badge with Play and its length (Play alone while
  the length is not known), a photo's a white one with a camera and "Photo".
- **Timeline** (`Timeline`, `TimelineView`). The button beside Select shows the filter's clips on a
  time axis instead of the grid; the choice is remembered. Newest at the top, 56 dp a minute and at
  least that for each clip, which is the room for its picture beside the axis; clips
  that follow each other within 10 s are one run under its times and its trip, a break of any length
  is one row that says how long it was, and events and photos have a card with their picture. The
  axis scrolls under a fixed line: the picture above shows the clip there and the time to the
  second, a tap on it plays from that second, and the day on it jumps to another day. The picture
  is the clip's first frame, not the frame of that second. Selecting is the grid's.
- **Stamp and full quality in the Viewer.** The camera burns its stamp into the full files only; the
  preview copy that Play fetches is clean, as it also feeds the live view. The app draws time and
  date over the preview, and the speed when the GPS log has a fix within 2 s. "Play full quality"
  plays the camera's own file from the same second while it downloads (see "Playing while it
  downloads"); the preview plays on until 0.7 s of it is there from the place the preview has come to, and the
  player goes on from that place. Nothing is drawn over
  the camera's file, and the player's controls sit under the picture, or they would hide the stamp.
- **Playing while it downloads** (`ClipStream`, `ClipDataSource`, `PlayCache`). For the camera's own
  files, when the camera has `clip_index` (`GET /api/v1/index/{path}`: where the fragments lie). A 4K
  minute is about 250 MB, so waiting for all of it takes most of a minute.
  - The player sees the file `Fmp4Index.seekable` would write: init segment, a `sidx` made on the
    phone, the fragments. `ClipLayout` says which byte of the camera's file each of its bytes is.
    The copy in `cache/play/` has the camera's bytes at the camera's offsets, so the finished copy
    is the camera's file, without a cut tail, under the usual name; it is not written a second time
    to put the `sidx` in. A copy opened later gets its `sidx` from the same code.
  - One range downloads at a time, through `CameraRepository.downloadRange`. It goes on from where the
    player reads. When the player wants a part that is more than 2 MB ahead of the range, or not in
    it, the range stops and a new one starts there; the holes are filled after that. ExoPlayer first
    reads the first fragment and then seeks to its start position, so a read at the start waits
    0.2 s before it moves the download.
  - The player starts with 0.7 s of video, and again with 1.5 s after a stall. It holds at most
    32 MB (about 7 s of 4K) in memory; the rest waits in the file.
  - A read waits for missing bytes and never fails for a lost link. The link is tried again every 1
    to 5 s, and at once when the connection is back; until then what is on the phone plays and a
    line says why no more comes. What the camera refuses ends the download, and so does a phone
    whose storage is full (after three tries). After a 404 the app looks the clip up in the listing:
    Lock and Unlock move it, and the download goes on from its new path.
  - While the preview plays on, the download goes where the user moves it. When it falls more than
    2 s behind the preview, it goes on 5 s ahead of it.
  - Leaving the screen or playing another file stops it. The partial copy (`<name>.stream`) keeps its
    list of ranges and the file's ETag next to it, written every 10 s and at the end, after the
    bytes are synced. The next Play goes on from there if the ETag is the same, else from the start.
  - The low-res copy (1-2 MB), a clip still being recorded and files without an index are fetched
    whole first, as before. The camera's index says whether a clip is still being recorded (no
    ETag); the listing the Viewer has can be minutes old.
- **The dot on the Viewer's map** goes where the car was at the second played, also under a finger on
  the seek bar: straight between two fixes, and still over a hole in the log of more than 5 s.
- **Ahead of time.** While the Library is open, the missing pictures of the newest 300 clips are
  fetched, one at a time and only while no tile waits. While the app is on screen, the first 60
  clips and 21 pictures are fetched once per connection. A start without a screen (Android Auto,
  the connection service) fetches nothing.
- **Forgetting.** Unpair, "forget on this phone only", a factory reset, pairing another camera and
  the camera saying it no longer knows this phone (reset or Forget all on its screen) delete the
  list and the pictures, in memory and storage; what was still on its way is not kept. Forget all
  in the app keeps this phone paired, so they stay.

## Maps

OpenStreetMap maps, done the way another app of ours does them: MapLibre Native draws
OSM's Shortbread vector tiles with the same two styles, chosen by the app theme (dark by default).

**Where.** Trips (every trip in the range, start and end markers, hard-brake markers; a tap on a
row opens the trip), Trip (new screen: the route at the top, then the times, numbers and hard
brakes; the canvas has no trip screen, so the map sits at the top like Trips), and the Viewer
(where the clip was recorded: the trip's track, the clip's stretch highlighted, a marker at the
impact or at the clip's middle, or where the car was parked; a tap opens the trip). Clip places
come from `TrackGeo.clipPlace`, which matches clip times against the GPS trips. The trips are kept
for the connection, so for a clip that ends after the logs were listed `TripsRepository.placeOf`
lists them again, at most once a minute. *Parked* needs logs read after the clip that hold a fix
from its time on, unless the camera recorded it in parking mode; otherwise the Viewer shows no place.
Clip names are the camera's local time: the Viewer (place, Lock, saved dates) uses the camera's
`utc_offset_s`, and the phone's zone while both have the same offset. The thumbnails load before the
place, which may wait for a large log.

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

**Privacy.** Settings → Privacy and access → "Map tiles from OpenStreetMap", on by default. On, the map tiles that are
fetched reveal roughly where the trips were to openstreetmap.org and versatiles.org (as any map
does); off, nothing is fetched and routes are drawn on a plain background. Requests carry the
User-Agent `dtt.a800s/<version> (DTT Dashcam app for the A800S dash cam; Android)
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

## Navigation

`phone/src/main/kotlin/dtt/a800s/nav/` and `ui/nav/`; the model in `camera/.../nav/NavModel.kt`. Offline:
the roads, names and routes come from a map pack (`.dttmap`, docs/NAVIGATION.md), never from a service.
Navigation on the camera is an add-on (API §20.5, navd/README.md): `NavAddon` fetches it from the
release the camera runs, sends it with `addon=1`, has it installed and switches guidance on; after an
update of the camera it does so by itself while guidance is on. `NavAddonPanel` (Settings › Navigation,
Maps, Navigation) installs it, shows how far it is and removes it. An update and the add-on never go
to the camera at the same time.
Route guidance is optional: the camera's setting `route_guidance` (API §20.4), off by default, in
*Settings › Navigation*, with the maps. Home shows the *Navigation* tile only while it is on and the
camera has the feature `nav`; the app remembers the last value it read, so the tile is there from the
start. A `geo:` link from another app opens Navigation also when it is off, which then says so and
leads to the switch.

**Maps** (`MapLibrary`, `MapSender`, `ui/nav/MapPacksScreen.kt`). A pack is needed twice: on the phone,
which finds places and routes on it, and on the camera, which draws it and follows the route. The phone's
packs are `files/maps/<id>.dttmap`. They come from *Import a map file* (Android's file picker; the file is
copied, then kept only if dtt-core reads it as a pack and its id is 32 hex digits) or from the download
list: `index.json` (`dtt-map-index` v1, docs/CONTRACTS.md "Maps and the route") on the branch `map-data` of
`BuildConfig.UPDATE_REPO`, read from `raw.githubusercontent.com` like the speed-camera country lists. **The
project hosts no maps**, so that file does not exist and the page says so, with how to make a pack
(`dtt-navpack build`). A download must have the index's size and SHA-256 and the pack's id; `https` only;
the server learns which map was asked for, nothing about where anyone is. *Send* uploads a pack to the
camera in 4 MiB chunks (`navSendPack`), in the app's scope with the link held (`Want.DOWNLOAD`), so it
goes on when the screen is left; a stopped upload goes on where it stopped. The camera refuses while the
car moves, and reads the file back before it keeps it. The page shows the camera's room for maps.

**Where to** (`NavViewModel`, `ui/nav/NavScreen.kt`). A place comes from the names in the phone's packs
(typed; coordinates typed as `64.15, -21.93` work too), from a long press on the app's map, from the saved
and recent places, or from another app's `geo:` link (`GeoLink`; the activity's `VIEW` filter for the
scheme `geo`). The route is worked out on the phone (`MapPacks.plan`, dtt-core `navplan`, the same router
as the camera's) **from where the camera is**: `GET /api/v1/nav` gives the camera's GPS position, asked
every 3 s while the screen shows. Without a fix the screen says so and plans when the fix comes. One
route stays on one pack. *Start* plans again if the car has moved more than 100 m, then sends the route
(`PUT /api/v1/nav/route`); *Stop navigation* removes it. Progress is the camera's `guidance` in the same
answer. Distances are metric.

**Guidance.** The camera follows the route and speaks (the follower in speedcamd, docs/NAVIGATION.md
"Camera processes"); the screen shows its `guidance`: the next turn, what is left, off the route, arrived,
or `lost` (the camera cannot read the map or the card any more), and until the first of these that the
camera starts guiding with a GPS fix. Distances are metric here whatever the camera shows: outside
Performance the app has no unit setting. The simulated camera has no navigation, so the tile does not
show in the `fake` build. Nothing here has run on a phone: the proof is the unit tests and
`CoreCamwebTest` against a real camweb.

**Privacy.** Saved and recent places are `noBackupFilesDir/places.json`, on this phone only. The
destination, the places, the query and the `geo:` link are in no log line, no diagnostics report and no
request except the map download (which names a map) and the route to the camera (which is a list of road
segments of the pack, not an address).

## Speed cameras

`phone/src/main/kotlin/dtt/a800s/speedcam/`. The camera speaks speed-camera alerts from a list
the phone gives it (contract `dtt-speedcams` v1, `PUT /api/v1/speedcams`, feature `speedcams`).

**Countries** (`WorldSpeedcams`, `CountryLists`, `ui/settings/SpeedcamCountries.kt`). Settings › Speed
cameras › Countries: any number of countries, the first pick being the SIM's country, else the network's,
else the language's region (never the position; a phone that already had netbus's list keeps India).
India comes from netbus.in as below, and alone it is sent exactly as before. Every other country is a
file made from OpenStreetMap by `tools/speedcamgen` on the branch `speedcam-data` of
`BuildConfig.UPDATE_REPO`, read from `raw.githubusercontent.com`: `index.json` conditionally, on the same
schedule and backoff as netbus.in, then the `<CC>.json` of the chosen countries whose `sha256` changed.
GitHub learns the country codes, nothing else. Until the owner publishes that branch the page says that
the lists are not published yet. With India not chosen nothing is asked of netbus.in.

The lists of all chosen countries become one document (`files/speedcams/world/`). The camera holds 50,000
cameras (about 1.2 MB gzipped, under its 2 MB): the phone's own country goes first, whole, then the
countries whose cameras lie nearest to it, and of the first that does not fit the cameras nearest to
home; the page says which country is sent in part or left out. OpenStreetMap had 79,918 speed cameras in
the whole world on 23 Dec 2026, so only several large countries together can reach the limit.

**The owner's own file** (`OwnFile.kt`, "Your camera file" under the countries). For countries whose map
data is thin, or which have no list (Russia has none so far): a `SpeedCam.txt`, the text file iGO, Navitel and
the databases drivers share use (`[IDX,]X,Y,TYPE,SPEED,DIRTYPE,DIRECTION`, comma, semicolon or tab, with or
without the header line, also in a ZIP). It is read on the phone, kept as `files/speedcams/world/own/`, and sent
only to the camera; nothing is downloaded and no database comes with the app. It goes first, before the
countries, whose cameras within 30 m of one of the file's are left out. A refused file leaves the last one.

- *Kinds.* 1 fixed, 2 and 3 red light, 4 average speed, 5 and 7 mobile, and the codes of the extended files
  whose meaning is known. The rest (signs, bumps, police posts) is left out and counted on the page.
- *Limits.* 5 and 160 km/h are fillers in these files, not limits; the camera then warns without one.
- *Direction.* Descriptions of the format call DIRECTION the course of the traffic. The Russian files have it
  the other way round (openSpeedcam's file of 26 Dec 2026: 6,816 of 6,893 pairs). Read wrongly, the camera would
  warn of the other carriageway's cameras and not of ours, so each file is asked: where traffic keeps right, of
  two cameras across a road from each other each stands on the right of the traffic it watches. Ten pairs and
  90% decide. A file that does not tell, or is from a country that keeps left, warns both ways, and the page
  says so.
- *Number.* Rows of one camera (one per lane or offence, within 30 m) become one. Only when more than 50,000 are
  left, two that look opposite ways with the same limit become one that watches both. openSpeedcam's Russia:
  214,445 rows, 84,634 of them cameras, 45,336 on the camera.

**netbus.in** has no API; it links static files under
`https://netbus.in/drive-data/enforcement/`: `attribution.json` (dates, per-layer licences and
counts, and `runtime_suppression.osm_ids_superseded_by_govt`), `cameras_govt_verified.json` and
`cameras_osm.json` (header plus `records`: `id, lat, lon, type, speed_limit_kmh, bearing,
bidirectional, road_name, state, source, confidence, status, last_verified, provenance`, and
`zone_id` on average-speed records). Checked 20 Dec 2026: Cloudflare, weak `ETag`, no
`Last-Modified`, `Cache-Control: public, max-age=3600`, `If-None-Match` answers 304. The terms
allow personal and business use, not resale and not flooding; so every phone fetches for itself
and the data goes only to its own camera.

**Refresh** (`NetbusRefresher`, `NetbusWorker`). WorkManager once a day, any network, not on low
battery, plus a one-off check at every app start (any network) and one whenever the phone connects
to a camera with `speedcams` (A46): both fetch only when the phone has no list or its last check is
20 h old, and not while backing off, so a fresh install has a list within minutes instead of after
the periodic job's first period (about 18 h). `attribution.json` is asked for with `If-None-Match`; a 304 ends the check (one small
request a day). Only when it changed are the layer files asked for, also conditionally; new
copies land in `.part` files and replace the phone's copies only when the whole list was built. A
download stops at 4 MB (`attribution.json`) or 32 MB (a layer), and a list over the camera's 2 MB
limit is refused before it replaces the good one.
A failure keeps the old list and backs off 1 h, 2 h, … up to a day (or the server's
`Retry-After`, up to a week). *Check now* runs at most once a minute. User-Agent
`DTT-A800S-app/<version>`, nothing else about the phone.

**Conversion** (`SpeedcamList.kt`). Layer files are decoded record by record (no JSON tree of
the whole file). Only `status` active (missing counts as active); types map to `speed_fixed`,
`red_light` (`red_light_ai`), `average_speed` (`speed_average`), `mobile`, else `other`
(`warning_zone`: OSM traffic-surveillance cameras). OSM records on netbus's suppression list
are dropped, then OSM cameras within 30 m of a government camera; a dropped twin of the same
type fills the government camera's missing limit and direction. netbus `bearing` goes out as
`bearing_deg`, the course of the traffic the camera enforces (not where the lens points): the
two cameras of an average-speed zone both say 10° and the second lies 9.7° from the first, so
no 180° turn. `other` cameras are left out unless *Other cameras* is on (owner, 20 Dec 2026;
the camera's `speedcam_types` "ALL" would keep them); the switch rebuilds from the phone's copies
without the network. `version` is `<netbus updated>-<12 hex of SHA-256>` over the sorted
cameras and sources (not `fetched_at`). The document is compact JSON (no spaces, no trailing
zeros). On 20 Dec 2026: 1,244 cameras by default (2026-12-15-b70ead586583, 27 kB gzipped, about
22 B a camera, mostly the 16-hex ids) and 3,837 with the others (2026-12-15-6f8354dd96c5, 85 kB;
758 government, 3,079 OSM; 628 superseded, 700 twins); the camera branch's
`dtt_core::speedcams::parse_json` takes both.

**Push** (`SpeedcamPush`). On every connect and whenever a new list arrives while connected: `GET
/speedcams`, and `PUT` the gzipped document only when the versions differ; then the alert voice
(`PUT /speedcams/voice`) when the camera has none or another one, also while the phone has no list
yet. The voice is the carried pack in the language the owner picked (*Alert voice*, kept in
`files/speedcams/voice.json`); until then it follows the app's language, and it is English when
the app has no voice for the language. The `speedcamVoiceAssets` task
copies `voice/packs/speedcam-*.dttvoice` (eight languages) into the full flavour's
`assets/speedcam/` (not `assets/voice/`, which holds the camera's language voices), read by
`CarriedVoices(assets, CarriedVoices.SPEEDCAM)`; without them the app sends no voice and the
camera chimes. Firmware from before the Hindi pack's `order` header field refuses it; the app
then says to update the camera, and the camera keeps its pack. Passing errors are retried after 30 s, 2 min and
10 min; a refused list is shown, not retried.

**Settings.** Settings › Speed cameras shows the camera's `speedcam_*` settings from its schema
(alerts, volume as a stepped slider, *Speak alerts with the speaker off*, which cameras, *Warn when too
fast* and its tolerance, *Break reminder*), the phone's *Other cameras* switch, *Alert
voice* (each language by its own name, the pack's label, then what the camera has: "On the camera: English ·
Kokoro Heart"), the netbus list (count, date, last check, *Check now*), what the camera holds, and the credits. Changing those settings goes through S9's
check like every camera setting; `SettingGate.HARMLESS_GATED` in `ui/common/UserGate.kt` is the
one switch if the owner decides harmless settings should not ask. *Speak alerts with the speaker
off* (`speedcam_speak_when_speaker_off`, default Off, owner 20 Dec 2026): with the camera's
speaker off, alerts are still spoken at its Low level (or the alert volume if lower); the app
draws it from the schema like the others (speedcam/README.md "Volume").

**Why the check is waiting.** System › Background jobs shows, for the check after start and the
daily one, WorkManager's state and what JobScheduler says holds it back, read-only
(`diagnostics/JobDiagnostics.kt`). WorkManager 2.12 puts its jobs in the JobScheduler namespace
`androidx.work.systemjobscheduler` on Android 14+ and stores the WorkSpec id in the job's extras
(`EXTRA_WORK_SPEC_ID`); that is how a unique work name finds its job id. What a phone can tell
(checked against `android-37.2/data/api-versions.xml`): Android 14–15 one reason
(`getPendingJobReason`, API 34); Android 16 every current reason and a short history with
timestamps (`getPendingJobReasons`, `getPendingJobReasonsHistory`, API 36), from which the line
says since when the first reason has held; Android 17 also the total time per reason over the
job's life (`getPendingJobReasonStats`, API 37). Android 10–13: only WorkManager's state and next
run time. Neither history nor totals survive a reboot.

## The camera screen's language

The camera's software has English for its own screen. The app carries the other seven languages
(`assets/screen/<lang>.dttlang`, 624 KB, full flavour only: the `screenLanguageAssets` task copies
them from `shell/packs/`) and sends the one picked in *Settings › Camera screen* before it changes
the setting (`data/ScreenLanguages.kt`, docs/API.md §10.8). On connecting it sends the pack again by
itself when the camera's language has none, or one that lacks some of its texts, as after an update
of the camera. Bringing back the settings after a factory reset sends it too.

## Card space, start picture, settings kept on the phone

**Card space** (Settings › Recording; `ui/settings/CardSpaceScreen.kt`, rules in `camera/logic/CardSpace.kt`)
shows what normal, event and parking clips take (`files/summary`, read when the page opens and
after a change) and sets recorderd's shares (docs/API.md §10.1 "Card space"). It asks before a
change that makes the camera delete clips. The stock recorder has no such setting, so there the page
shows the use only and says why.

**Start picture** (Settings › Camera screen; `StartPictureScreen.kt`, `camera/logic/StartPictureFile.kt`):
a photo from Android's picker, cropped to the panel's shape, dithered to 4 bits a colour and sent as
the finished file (docs/API.md §10.7).

**The camera's settings on the phone** (`data/SettingsKeeper.kt`, `camera/logic/SettingsBackup.kt`).
What happens to what the owner set on the camera:

| | Settings, pairings, start picture |
|---|---|
| DTT update over the air | kept: only the other slot, and `/pkg`, are written |
| DTT image installed from the card | kept: our images never write UBI (tools/fwpack/README.md), where `/data` and the stock settings are |
| Card formatted or replaced | kept: none of them is on the card |
| Factory reset | erased, on purpose; the camera gets a new id |
| The original firmware's card, then DTT again | erased: the vendor's image erases UBI (docs/PLAN.md §8) |

For the last two, and for a replaced camera, the phone keeps a copy in its private files
(`files/camera-settings/`, never in a backup, never on the card): every on/off, choice and number
setting, and the start picture it sent. Free text, and any id that sounds like a password, network
name or key, is left out; so are the home Wi-Fi and the pairings. When a camera with another id
connects and differs, the app asks once whether to bring them back; nothing comes back by itself,
and the old copy stays until that is answered. The voice and the speed-camera list are not in the
copy because the app sends them again anyway. What is set only on the camera's own screen (its
sleep time, the parking guard; `/data/shell.json`, `/data/powerd.json`) is not in the API and so
not in the copy: a factory reset leaves it alone, the original firmware's card erases it.

## Clip downloads and the gallery

`phone/src/main/kotlin/dtt/a800s/transfer/`. Viewer › Save (front + rear, or one), *Gallery*,
Share, and Library's selection bar (save, save to gallery, share) all build a `TransferRequest`
and run it through `ClipTransferRunner`: each file is downloaded into the app's folder
(`Android/data/dtt.a800s/files/Movies/DTT`) with resume (Range + If-Range against the stored
ETag, API §8.4, as before); for *Save to gallery* it is then copied into MediaStore and the app
copy it made is removed (a file already saved to the phone stays). When the link drops mid-file
the runner waits up to 90 s for it and resumes from the bytes on the phone, three times at most;
answers that another try cannot change (`not_found`, `file_in_use`, a revoked key, …) end it.

**By Android version** (`TransferPolicy`):

| | Save, Save to gallery | Share |
|---|---|---|
| Android 14+ (API 34) | `ClipDownloadService`: foreground service of type `connectedDevice`, started from the tap while the app is on screen. It holds the camera link (`Want.DOWNLOAD`), so leaving the app does not end the download; notification channel `downloads` with progress, "1 of 2 · Front", "Paused while the camera records", "Waiting for the camera to come back", and Cancel; then "Saved 2 files to the gallery" (a tap opens a single file). Several saves queue | in the app (the share sheet opens at the end) |
| Android 10–13 | in the app, as before: the download stops when the screen goes away | in the app |

**Gallery** (A26). `MediaStore.Video` (`Movies/DTT`) for clips, `MediaStore.Images`
(`Pictures/DTT`) for photos (`PH`, `FileKind.PHOTO`), on `VOLUME_EXTERNAL_PRIMARY`, with
`DISPLAY_NAME` the camera's file name, `DATE_TAKEN` the clip's time, and `IS_PENDING` 1 while
writing, then 0. No storage permission (Android 10+). A failed or cancelled copy deletes the
pending row. Gallery items stay when the app is uninstalled; the app folder does not.

**Why not a user-initiated data transfer job (UIDT).** Android 14's UIDT jobs
(`JobInfo.Builder.setUserInitiated(true)`, `RUN_USER_INITIATED_JOBS`) must have a network
constraint, and JobScheduler cannot match that constraint to the camera's Wi-Fi:

- `ConnectivityController` (AOSP `apex/jobscheduler/service/.../controllers/ConnectivityController.java`,
  main) evaluates every job against the app's **default network** only: `getNetworkLocked()`
  returns `UidDefaultNetworkCallback.mDefaultNetwork`, from
  `registerDefaultNetworkCallbackForUid`, and `isSatisfied()` then checks
  `getRequiredNetwork().canBeSatisfiedBy(capabilities)` for that network; the network it hands
  the job (`jobStatus.network`) is the same one. Its class comment: constraints are checked "on a
  per-UID basis" against each app's default network.
- The camera link is a `WifiNetworkSpecifier` request without `NET_CAPABILITY_INTERNET`
  (`AndroidCameraLink.join`). Such a network is never a default network, for the system or for
  the app (nothing calls `bindProcessToNetwork`, and that would not change the per-UID default
  JobScheduler tracks anyway).
- So: a job request with the camera's specifier is accepted (`JobInfo` only refuses specifiers
  on persisted jobs) but is never satisfied. Without the specifier (`TRANSPORT_WIFI`, internet
  removed), the job runs only while the phone's *internet* network is Wi-Fi, and is stopped when
  that network goes: in the car on mobile data it would wait for ever. With any network
  (`NETWORK_TYPE_ANY`) it runs on the phone's mobile data or home Wi-Fi, which has nothing to do
  with the camera, and is stopped when that drops (a tunnel, an underground car park).
- A foreground service has none of these conditions, and Android 15's time limit applies to
  `dataSync` and `mediaProcessing`, not to `connectedDevice`. The app already holds that type.

Not checked on a phone: this follows from the AOSP source and the platform docs, not from a
scheduled job.

## Updates

`phone/src/main/kotlin/dtt/a800s/update/`. The app updates itself and the camera's DTT Dashcam from the
GitHub Releases of `dtechterminal/dtt-os-a800s` (the one place the slug lives:
`BuildConfig.UPDATE_REPO`, phone/build.gradle.kts). Settings › **Software update** shows the
camera's update, this app's version (and "A800S live" when installed), the last check, **Check
now** and **Download updates on mobile data**.

**Release index.** `GET https://api.github.com/repos/<slug>/releases/latest` (`Accept:
application/vnd.github+json`, no token, a generic User-Agent), with `If-None-Match` from the last
200. The release must carry an asset `release.json`, built by the release CI:

```json
{"format":1,"tag":"v1.2.0","version":"1.2.0","published_at":"2026-12-20T12:00:00Z",
 "app":[{"flavor":"full","package":"dtt.a800s","version_code":10200,"version_name":"1.2.0",
         "asset":"dtt-a800s-full-1.2.0.apk","sha256":"<64 hex>","size":123,"cert_sha256":"<64 hex>"},
        {"flavor":"live","package":"dtt.a800s.live", …}],
 "camera":{"version":"1.2.0","counter":42,"min_counter":40,"asset":"dtt-dashcam-1.2.0.dttpkg",
           "sha256":"<64 hex>","size":123,"release_key_id":"b5b793aaa3814bcc","scope":"reboot"}}
```

Assets are downloaded by their `browser_download_url`. Unknown fields are ignored; an unknown
`format` ignores the release; an entry with a missing or malformed field, or whose asset is not
attached (or has another size), is dropped and the rest still counts (`ReleaseIndexParser`).

| | |
|---|---|
| **404** | "No releases yet", quietly: not an error, no notification, no backoff |
| **304** | the stored index stands; `release.json` is not fetched again |
| **403 / 429** | GitHub's limit (60 requests an hour per address unauthenticated): `retry-after`, else `x-ratelimit-reset` when `x-ratelimit-remaining` is 0, else at least an hour; no request before then, Check now included |
| **When** | WorkManager daily (`dtt-updates`: network connected, battery not low); once after the app starts when the last check is 6 h old (`dtt-updates-start`); Check now (at most once a minute). Errors are retried with WorkManager's backoff from 1 h |

**Data use.** The check itself is a few kB on any network. Downloads (APK, camera package) go to
app-private storage (`files/updates/`, `.part` + `.etag`, resumed with `Range` + `If-Range`) only
on an unmetered network, or also on mobile data with the setting on; with Data Saver on for the
app, never on a metered network. A download that waits schedules `dtt-updates-download` with the
matching network constraint. Only a file of the listed size and SHA-256 is kept.

**This app** (`AppUpdateRules`, `CertCheck`, `AndroidAppSide`). The entry for the running
flavour and package (and `<package>.live`, "A800S live", when installed: it has no network of
its own) is used when its `version_code` is above the installed one, so a test build with another
package id never updates itself. Before installing:
`getPackageArchiveInfo(apk, GET_SIGNING_CERTIFICATES)` must give the expected package and version
code, one signer, a `signingCertificateHistory` that contains the installed app's current
certificate (the installed app is debug-signed; release APKs carry a v3 rotation from it), and a
current certificate equal to `cert_sha256`. Anything else is refused, deleted and reported.

| Android | Install |
|---|---|
| all | PackageInstaller session. When Android asks the user (`STATUS_PENDING_USER_ACTION`; always before Android 12), the question is opened at once when the app is on screen, else a notification "Update … Tap to finish installing" |
| 12+ (API 31+) | the session sets `setRequireUserAction(USER_ACTION_NOT_REQUIRED)` and the app declares `UPDATE_PACKAGES_WITHOUT_USER_ACTION` (since the version after 1.0.0), so an update of this app, or of a package it installed before, needs no question. Android may still ask, and the update from 1.0.0 does. 13+ also marks the source as a downloaded file |
| all | "Install unknown apps" must be on for the app (`REQUEST_INSTALL_PACKAGES`, full flavour only): otherwise "Allow" on the Update screen and a notification open `ACTION_MANAGE_UNKNOWN_APP_SOURCES` |

A downloaded update installs in the background only while the app is not on screen and the
camera link is down (an update ends the process and the link with it); otherwise it waits for
**Install** or the next quiet run. `MY_PACKAGE_REPLACED` posts "App updated to x" in the new
version; the live package's session result posts "A800S live updated to x". A cancelled
confirmation leaves the update ready. While Android's question waits, later checks leave its
notification up and do not ask again; if it was swiped away, **Install** starts a new session and
Android asks again. An install cut off by the end of the process (killed while it copied the APK) is
ready again at the next start, and its session is abandoned, even though Android still lists it as
active. A session that was committed is kept: it is being installed, or it waits for the user.

**The camera** (`Updates`, `CameraUpdateRules`, `CameraInstallMachine`). The app remembers the
camera's `current.version`/`counter` (API §11) from each connection. A package is fetched when
the release's `counter` is above the camera's and the camera is at least at `min_counter`; below
the floor the screen says to update the camera another way (the SD-card set), and nothing is
fetched. While connected and the camera has `update`, the package is uploaded with the existing
resumable core call (`uploadUpdate`, from the camera's `received_bytes`), shown as a "Camera
update" segment on the link notification (`LinkProgress`); never while the camera writes an
event clip (`recording.event_active`) or while clips are being saved, and a pause stops it until
those end. A link that drops resumes on the next connection; a camera that still waits for the chunk
the lost link cut off answers `busy` for up to 30 s, and the upload asks again for 45 s; heat, a missing card or no space are
retried later; the camera's refusal (`bad_signature`, `rollback`, `wrong_product`, …) ends it.
After `verified`: "Install now" on the Update screen, the Home card and a notification, each
saying the camera restarts (about a minute without recording; a `service` package only restarts
services). **Nothing installs without the user's tap.** The notification's button starts the link
if needed and installs once connected; from the lock screen Android asks for the unlock first
(Android 12+, `setAuthenticationRequired`). The app then follows `installing` → `restarting` (the link
drops) → back: the new counter is "Camera updated", `code: rolled_back` is "rolled back" (also when
seen within 15 minutes of "updated", as the trial is confirmed after 60 s of health), a `failed`
state or the old counter without a fallback is "failed" with the code. `busy` (event clip) asks to
try again in a minute; a camera that lost the staged package gets it again.

**Simulated build.** `FakeReleases` stands in for GitHub: release `v0.3.0` with a camera package
(DTT Dashcam 0.3.0, counter 3, from 1; 6.2 MB of filler) for the simulated camera (0.2.4, counter 2) and
an APK entry that is never newer. The simulated camera resumes uploads, refuses a counter that is
not above its own, and can fail or roll back an install (`FakeCameraRepository.nextInstallOutcome`).

Permissions: `REQUEST_INSTALL_PACKAGES` (full flavour), `<queries>` for `<package>.live`. No new
runtime permission. Not verified yet: PackageInstaller on a phone, and a real camera install. See docs/APP-E2E.md step 9.

## Android Auto

`phone/src/main/kotlin/dtt/a800s/car/` and `phone/src/main/kotlin/dtt/a800s/media/`. Car App
Library 1.8.0 (`minCarApiLevel` 7) and Media3 1.11.1. The car screen is a rear-view display while
driving (UI-11, which replaces UI-7's parked-only view): nothing is gated on parking or speed, and
neither app asks for a car-speed permission.

**Two launcher entries, two packages.** Android Auto lists one entry per package, and in one
package a Car App Library service hides a media service (DHU). So the phone app is built in two
flavours from the same sources, signed with the same key, and both are installed:

| Package | Flavour | Android Auto entry | What it is |
|---|---|---|---|
| `dtt.a800s` | `full` | **A800S rear** | The phone app, plus a Media3 media app: the rear camera as live artwork in the media card and player, with browse tabs |
| `dtt.a800s.live` | `live` | **A800S live** | A Car App Library POI app: live video on the map surface, opening in full screen |

`dtt.a800s.live` has no phone UI, no camera connection and no native libraries (`**/*.so` are
excluded; 52 MB debug APK against 92 MB). It gets everything from the full app through
`LiveBridgeProvider`, a content provider in `dtt.a800s` behind the signature permission
`dtt.a800s.permission.LIVE_BRIDGE` (declared by both packages, so a mismatched pair is refused
and the car screen says "Install both A800S apps from the same release"):

- `openFile("feed/rear"|"feed/front")` returns a pipe of length-prefixed records (`LiveWire`):
  decoded frames for the surface, status, the pane's line, and a ping every 2 s so either side
  notices the other going away. The full app runs the same `RearViewFeed` as before.
- `openFile("session")` carries the car session: `CameraConnectionService` start, heads-up
  alerts, disconnect alerts, toasts, and (wire version 2, asked for as `session?v=2`) the car
  overlay's camera state (`CarOverlay`: speed with a GPS fix, recording). A full app sends a
  record only to readers that asked for its version, so mixed builds keep working.
- The live app opens the pipes through an **unstable** `ContentProviderClient`. With
  `ContentResolver.openFileDescriptor` it held a stable reference, and Android kills the holders
  of stable references when the provider's process dies: every crash or kill of the full app
  also killed the car app (drive of 20 Dec 2026). Now the pipe just ends; the live app retries
  after 0.25, 1, then every 2 s, saying "Reconnecting…" for the first two tries. Releasing
  `Want.CAR` keeps the link for the same 10 s grace as the screens, so a reopened pipe finds it up.
- Short gaps don't reconnect (`LiveGap`): the camera's recorder stalled for 1–2.7 s on the drive
  and its Wi-Fi drops frames during off-channel scans. The last picture stays; after 1.5 s
  without a frame "Waiting for the camera…" goes over it (no black cover), and only 6 s without
  a frame ends the stream (`RearViewPolicy.STALL_MS`, above recorderd's own 5 s). camweb's
  `unavailable` is retried at once. After a gap `LivePlayer` drops backlog more than 1 s behind
  and resyncs at the next key frame (`LiveCatchUp`).
- The car overlay (speed, the phone's clock, recording) is drawn by the live app at the video's
  top left for both cameras. The camera's burned-in stamp can't serve: it is on the main streams
  only, and the front's live view is its clean low-res stream while the rear's is the rear main
  stream (API.md Q7), so the stamp showed on the rear only and came and went with the rear's
  regions. On the rear the camera's own stamp still shows as well (bottom corner).
- `call("mark")` is Lock clip (it checks the permission itself; `call` isn't covered by the
  manifest permission).

Opening "A800S live" starts the full app's process if needed. Frame arrival to drawn in the live
app, across the bridge: p50 9–13 ms, p95 18–19 ms, 0 dropped (DHU, fake camera).

**Two viewers.** The camera serves at most two live viewers. Android Auto uses at most one: while
"A800S live" has a feed open, the media card stops its live stream and shows stills (one every
5 s) instead, and goes back to live when the feed closes (DHU: "live artwork stopped: yielded").
The phone app's own Live screen is the other viewer; the "Two viewers are already watching live
(Android Auto counts)" message says why when a third is refused.

**Category: POI.** `MapWithContentTemplate` (Car API 7) is the only Car App Library template in
which an app draws its own surface beside template content; it is open to navigation, POI and
weather apps and needs `androidx.car.app.MAP_TEMPLATES` and `androidx.car.app.ACCESS_SURFACE`.
Google Maps stays the navigation app. The content beside the map must be a Grid, Message, List
or Pane template (`MAP_WITH_CONTENT_TEMPLATE_CONSTRAINTS`).

### A800S live

One screen, `CarRearViewScreen`, two modes of the same `MapWithContentTemplate`, so switching is
a refresh, not a new step (20 switches in a row never hit the step limit).

- **Full screen (opens in it).** No card: the video fills the app's area with three floating
  buttons top right: Exit full screen, the other camera, Lock clip. They work while driving.
  - The template has to have content. The least the host draws is for a `MessageTemplate` with
    a one-space message and no header: its content card shrunk to an empty 50 px circle in the top
    left corner. That circle is the host's and can't be removed. Lists and grids draw a
    full-height "No items" card; any header draws a card row. The video never sits under the
    circle (it is centred below it at 1280×720 and to its right at 800×480).
  - The buttons are the template's action strip. In the map action strip (bottom right) the host
    put the last button partly below the screen edge at 1280×720, whatever the order. The map
    action strip now holds only `Action.PAN`, which draws nothing but makes the host send taps
    on the video; with a pan listener set, a tap also brings hidden buttons back.
  - The host hides the buttons about 10 s after they appear and doesn't tell the app. So
    `FullScreenToggle` keeps its own clock: a tap within 9 s of the buttons showing leaves full
    screen; a later tap only shows them again (unit-tested; DHU: shown 0.6 s, hidden 10.6 s).
  - The host keeps reporting the card's column as not visible, and moves the visible top to 80
    while the buttons show. The video ignores both: it spans from the top to the visible bottom
    and to the widest right edge the host has reported (stored per screen geometry), letterboxed
    and centred (`RearLayout`).
- **Normal (one tap away).** The Exit button or a tap on the video: a `PaneTemplate` card
  ("Camera view", with the Full screen switch in its header) with one row (which camera, live or
  why not; recording, storage, heat) and Lock clip and the other camera as buttons. The video is
  letterboxed into the visible area beside it with the host's card gap (12 dp) and corner radius
  (24 dp), so it reads as another card.

| DHU | Full screen | Normal |
|---|---|---|
| 1280×720 (Maps keeps the left 420 px) | 772×434 at (0, 143), centred | 364×204 |
| 800×480 (bar of app icons below y 392) | 696×392 (the full height) | 392×220 |

At 800×480 the buttons were checked in the bottom-right map action strip (inside the area, above
the bar); the move to the top right was checked at 1280×720 only.

Parked and driving (`restrict all`, `speed 30`) behave the same: full screen, the switch, Lock
clip ("Marking: 30 s before and after are kept", then "Clip locked") and exit all work.

The stream runs only while the screen is started and the surface exists; otherwise it is
cancelled, which frees the viewer slot. The camera ends live streams itself (API §7), so the view
reconnects without user action (`RearViewPolicy`, `RearViewPolicyTest`, `RearViewFeedTest`):

| Stop reason | What the car shows and does |
|---|---|
| `session_limit` (10 min), `recorder_restart`, `stream_restart` | Reconnect after 250 ms, then back off |
| Dropped link, `slow_client`, `not_connected`, no frame for 3 s | "Reconnecting…", backoff 0.5, 1, 2, 4, 8 s (capped) |
| `heat` | "Camera is hot · live view returns when it cools", with stills meanwhile |
| `revoked`, `unknown_key`, `auth_required`, `session_expired` | Stops: "Pair again on your phone" |
| `too_many_viewers` | "Two viewers already watching live", with stills; retries every 5 s or more |
| `not_supported` | Stops: "Live view isn't available on this camera yet" |
| Anything else | Says the code, shows stills and retries every 5 s or more |

**Host refresh limit.** The host delays template updates that come too often, so the pane
carries no temperatures (only the heat step), keeps its titles, and refreshes only when its words
change and at most every 4 s.

**Alerts.** Heads-up notifications with `CarAppExtender` (impact saved, heat step up, storage
trouble, recording error, camera disconnected after 20 s away and withdrawn on reconnect), posted
by the live app from the bridge's session records. A marked moment is a `CarToast`.

The old status grid home (AutoHome), the pairing and Not-an-event message screens and the phone
setting that chose between the two experiences are gone: both experiences are always there.

### A800S rear (media)

`RearMediaService`, a Media3 `MediaLibraryService` (`<uses name="media"/>`). The player,
`RearStillPlayer`, is a `SimpleBasePlayer` with no audio at all.

- **Browse.** Three tabs: **Cameras** (grid: Rear camera, Front camera, each with its newest
  picture and "Live · Recording"), **Events** (list grouped Today / Earlier, with thumbnails), and
  **Camera** (status list: Storage, Heat, GPS, Mic, Power, each with a coloured icon). Android
  Auto tints `android.resource` vector artwork to one colour, which turned the status icons into
  white discs, so they are served as PNGs by `MediaArtProvider` (in memory, Android Auto and
  system UI only, random per-process token).
- **Now playing.** Title "Rear camera" or "Front camera"; subtitle the camera's status
  ("Recording · 4K + 1080p") or why there is no picture. No duration and not seekable, so no
  progress bar: it's live. Custom actions Lock clip, Front/Rear camera, Photo, Mic. Voice "play
  the front camera" works. When paused or stopped, the last picture stays, dimmed, with "Paused".
- **Live artwork.** While playing, the camera's live stream is decoded and a new picture is
  pushed every 200 ms (`RearMedia.DEFAULT_ART_MS`). Measured on the dashboard card (DHU, S23
  Ultra; CPU is the app's share of one core):

  | Every | Changes/s on the card | CPU |
  |---|---|---|
  | 1000 ms | 0.99 | ~9% |
  | 500 ms | 1.99 | ~13% |
  | 250 ms | 3.57 | ~19% |
  | **200 ms (default)** | 4.16 | ~22% |
  | 100 ms | 7.62 | ~38% |
  | 50 ms | 8.9 | ~51% |

  No throttling was seen at 200 ms. A debug counter drawn on the picture exists only in debug
  builds behind `files/media_debug.properties` (`counter=true`); it is off by default.
- **Picture setting.** Settings › This app › **Android Auto media card picture**: the 16:9 frame in the
  square artwork as **Fit 16:9** (whole frame, inset, on a blurred and darkened copy of itself),
  **4:3 crop** (default; full width, blurred bands above and below) or **Square fill** (centre
  crop). Artwork is 384 px, larger than any place it is shown, so the host only scales it down:

  | Where | Square | 4:3 crop | Fit 16:9 |
  |---|---|---|---|
  | Dashboard card, 1280×720 (276 px) | 276×276 | 276×207 | ~253×142 (derived) |
  | Full player, 1280×720 (314 px) | 314×314 | 314×236 | 288×162 |
  | Full player, 800×480 (192 px) | 192×192 | 192×144 | 176×99 |

- **The full player view doesn't animate.** Android Auto's full-screen player redraws byte
  artwork only on play/pause, not on later pictures (the dashboard card does). A new content URI
  per picture made it redraw about 0.6 times a second, but that wasn't shipped, because the card
  could not be re-checked with URIs while music played. What is done: a camera switch keeps the
  old title until the new camera's first picture, and sends that picture as a new content URI
  for 2 s; the player then shows the right camera (6 of 6 switches in the DHU; before, the new
  title sat over the old camera's picture).
- **Who may connect.** Android Auto and trusted system controllers; other apps are refused.

**Music always wins.** The app never requests audio focus (`theMediaAppNeverTouchesAudioFocus`
checks the media sources for any audio-focus or audio-output API), so a music app keeps playing
and keeps the media buttons. In the DHU with YouTube Music playing: `dumpsys media_session` says
"Media button session is com.google.android.apps.youtube.music", the audio focus stack holds only
YouTube Music (and Android Auto), and the dashboard card shows YouTube Music even while the
camera is playing too. The camera shows in the card only when nothing else is playing. Opening
A800S rear, browsing, playing and pausing the camera never paused or resumed the music.

### Not done: an Activity on the car screen (variant C)

Android Auto now runs phone Activities on the car screen through the games path (`CAR_LAUNCHER`
category, `android:appCategory="game"`, Android 15+). A throwaway test app (not in this repo)
with a full-screen Activity, built with and without `distractionOptimized`:

- Both appeared in the DHU launcher and ran full screen (1192×720 below a title bar) parked.
- Both also kept running, and started, while the DHU simulated driving (`restrict all`,
  `speed 30`; Google Maps said "Voice only while driving", so the restriction was on). The blog
  says Android Auto blocks such Activities in motion unless they are distraction-optimised; the
  DHU 2.0 build (2022) has no gear or parking-brake signal, which may be what a real car uses.
- Not pursued: it would have to be published as a game, against Play's review of games and D16
  (no Play), and its behaviour while driving in a car is unknown. "A800S live" already gives full
  screen video while driving through supported templates.

### Distribution and set-up

**D16: GitHub only, never Play.** Each GitHub release carries both APKs, `dtt.a800s` and
`dtt.a800s.live`, signed with the same key (dtt-release, D22), and `release.json`, which names them
and the camera package (RELEASING.md "How the app finds releases"); install both from the same release (a mismatched pair
can't talk, and the car screen says so). In a real car, Android Auto shows sideloaded apps only
when Android records them as installed from Play (or with Android Auto's developer setting
**Unknown sources**). Each user re-records the installer once per APK, for example with
UnknownAuto, or from a computer:

```sh
adb install -r -i com.android.vending dtt-a800s-full-1.2.0.apk
adb install -r -i com.android.vending dtt-a800s-live-1.2.0.apk
```

**Connection.** The live app's session and the media service are connect triggers (PLAN §6,
UI-6): they hold `Want.CAR` / `Want.MEDIA` on the shared `ConnectionManager` and start
`CameraConnectionService` (foreground, `connectedDevice`).

### Desktop Head Unit (owner steps)

The DHU 2.0 is in `~/Library/Android/sdk/extras/google/auto/`. It needs a phone running Android
Auto's head unit server.

1. Build both APKs (`./gradlew assembleDebug`, simulated camera by default) and install them:
   `adb install -r phone/build/outputs/apk/full/debug/phone-full-debug.apk`, then the same for
   `phone/build/outputs/apk/live/debug/phone-live-debug.apk`. A newly installed package shows in
   the DHU launcher after the DHU reconnects.
2. On the phone: Settings › Apps › Android Auto › Additional settings in the app. Under About, tap
   **Version and permission info** 10 times and accept **Allow development settings?**
3. Android Auto overflow menu: **Start head unit server**. Keep **Add new cars to Android Auto**
   on. The server stops by itself after a while idle; start it again.
4. Developer settings, if the entries are missing: **Unknown sources**, or install with
   `-i com.android.vending` as above. **Enable debug overlay** shows the template step count.
5. Connect the phone over USB, unlock it, then on the Mac:

   ```sh
   adb forward tcp:5277 tcp:5277
   cd ~/Library/Android/sdk/extras/google/auto
   ./desktop-head-unit -c dtt.ini
   ```

   `dtt.ini` (next to the binary; for the small-screen check, the same with
   `resolution = 800x480`):

   ```ini
   [general]
   resolution = 1280x720
   dpi = 160

   [sensors]
   speed = true
   driving_status = true
   ```

6. In the phone app, pair the simulated camera (System › Simulated camera › **Hold Wi-Fi
   button**, then the pairing flow).
7. Open **A800S live** (full-screen video; tap it for the buttons, tap again for the pane) and
   **A800S rear** (tabs; play a camera). `restrict all` and `speed 30` simulate driving.
   `screenshot auto.png` saves the car screen. Stopping the DHU pauses whatever music was
   playing (Android Auto disconnecting does that); it resumes on reconnect.

Untested in the DHU so far: live H.264/H.265 through MediaCodec on the car surface (only the
fake's JPEG test pattern has run there), and day mode (the DHU's `day` command changed nothing).

Sources (checked 18 Dec 2026):
[release notes](https://developer.android.com/jetpack/androidx/releases/car-app),
[categories](https://developer.android.com/training/cars/apps/library/set-up-project),
[POI](https://developer.android.com/training/cars/apps/poi),
[draw maps](https://developer.android.com/training/cars/apps/library/draw-maps),
[`MapWithContentTemplate`](https://developer.android.com/reference/androidx/car/app/navigation/model/MapWithContentTemplate),
[template restrictions](https://developer.android.com/training/cars/apps/library/template-restrictions),
[media apps for cars](https://developer.android.com/training/cars/media),
[quality guidelines](https://developer.android.com/docs/quality-guidelines/car-app-quality),
[games on the car screen](https://android-developers.googleblog.com/2026/09/bring-android-game-to-car-screen.html),
[DHU](https://developer.android.com/training/cars/testing/dhu), and the 1.8.0 sources jar.

## What needs a phone

The QR scanner (CameraX on a real camera, focus and glare on the camera display), the CDM chooser
and association (the exact SSID + BSSID filter for a QR code, also with the stock `70mai_…` SSID),
the `WifiNetworkSpecifier` join (including STA+STA on 31+, the pinned BSSID, WPA2 and WPA3
passphrases), the biometric and screen-lock prompt, `android_setsocknetwork` socket binding, foreground
service start rules and `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`, the car
Bluetooth and Android Auto triggers, the chosen car's CDM presence events, the join failure
listener (14+), STA+STA reporting, the Live Update (16 QPR1+) and its semantic colours (17), the QS tile and widget pin prompts, Android Auto in a car
(the DHU has run, see "Android Auto"), MediaCodec live playback and its latency, the Viewer's ExoPlayer on screen, and everything against a real camera:
signing with camera time, events resume, downloads and stills. Also the download service
leaving the app mid-download, *Save to gallery* in the phone's gallery app, and System ›
Background jobs on Android 14, 16 and 17. `x86_64` libraries are included, so the core path can start in an emulator,
but the emulator has no camera Wi-Fi.

## Against the real camera (S23, Android 17, Phase 1 lab image, 19 Dec 2026)

Tested end to end with `-Pdtt.camera=core`; results, causes and fixes are rows A1–A26 of
[docs/CAMERA-ISSUES.md](../docs/CAMERA-ISSUES.md) (*camweb / API / app*), screenshots in the lab's
`screens/app-e2e/`.

- **Nothing simulated in the real build.** The simulated camera's pictures live in
  `phone/src/simulated/assets/fake`, which only `-Pdtt.camera=fake` adds; values the camera does not
  report (temperatures, thermal step, GPS fix, mic state) show as "–" or a plain label, never a
  stand-in. The mic toggle writes whatever sound setting the camera's schema has
  (`camera/logic/KnownSettings`: the simulated camera's, cardv's and recorderd's).
- **Android 17 local network access.** API 37 blocks an app's traffic to LAN addresses without the
  runtime permission `android.permission.ACCESS_LOCAL_NETWORK` (Nearby devices): the camera's SYN went
  out and nothing came back, so pairing failed with "The camera did not answer in time". The full
  flavour declares it, Pair asks for it before scanning or typing a code, and Home offers **Allow**
  when it is missing.
- **Time.** On connect the app sets the camera's clock when `time_valid` is false, the clock is off by
  more than 2 s without a GPS fix, or the camera's UTC offset differs from the phone's (the camera's
  clock holds UTC; its screen, clip names and stamp add the offset it keeps, CONTRACTS "Camera clock"). `utc` goes in whole seconds (API §1).
- **Live.** A camera's fMP4 goes to `LivePlayer` on an embedded surface, on Home as on the Live
  screen. A camera without stills (Phase 1) shows "Tap for live view" and goes live after the 8 s
  dwell. Swap is off while the camera reports no rear camera.
- **Pairing in the lab.** Open the window over camweb's control socket and read the code from the
  display file as root on the camera (`dtt-ctl` group or root):
  `camweb -ctl pair-open -ctl-socket /run/dtt/camweb.ctl`, then the code (and `qr`) from
  `/tmp/camweb-display.json`; approve with `camweb -ctl pair-approve`. Type the code in **Enter the
  code instead**; the CDM chooser cannot show over the keyguard, so the phone must be unlocked.
- **GPS logs.** The A800S writes the heading (0.01°) in column 5 and the speed (cm/s) in column 6,
  the other way round from the line rules' names; the core mapping converts both to degrees and
  km/h. A source without speeds gets no hard-brake count ("–"), not zero. One log can be 60 MB or
  more, so each log's fixes are kept for the app run and fetched again only when it changes.
- **Gated actions.** Changing a camera setting, turning the mic on, deleting clips and removing
  phones ask for the phone's biometric or screen lock first (S9), so they need the owner's hand.
- A pairing stored by a simulated-camera install survives reinstalling a real build (the app then
  asks to join a camera that is not there): clear the app's data (`pm clear dtt.a800s`) when
  switching backends.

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
| navigation3 | 1.2.2 | https://dl.google.com/dl/android/maven2/androidx/navigation3/navigation3-runtime/maven-metadata.xml |
| MapLibre Native Android | 13.8.0 (`org.maplibre.gl:android-sdk`; the `-globe` builds are pre-releases) | https://github.com/maplibre/maplibre-native/releases, https://repo.maven.apache.org/maven2/org/maplibre/gl/android-sdk/maven-metadata.xml |
| OkHttp | 4.12.0, MapLibre's own version (newest: 5.5.1) | https://repo.maven.apache.org/maven2/com/squareup/okhttp3/okhttp/maven-metadata.xml |
| Car App Library | 1.8.0 (1.9 is alpha) | https://dl.google.com/dl/android/maven2/androidx/car/app/app/maven-metadata.xml |
| Glance | 1.2.0 | https://dl.google.com/dl/android/maven2/androidx/glance/glance-appwidget/maven-metadata.xml |
| kotlinx-coroutines / serialization | 1.11.0 / 1.13.0 | https://repo.maven.apache.org/maven2/org/jetbrains/kotlinx/kotlinx-coroutines-core/maven-metadata.xml, …/kotlinx-serialization-json/maven-metadata.xml |
| TestNG | 7.12.0 | https://repo.maven.apache.org/maven2/org/testng/testng/maven-metadata.xml |
| JNA | 5.17.0, pinned by core/README.md (newest: 5.19.1) | https://repo.maven.apache.org/maven2/net/java/dev/jna/jna/maven-metadata.xml |
| CameraX | 1.7.0 (1.8.0 is alpha) | https://dl.google.com/android/maven2/androidx/camera/camera-view/maven-metadata.xml |
| ZXing core | 3.5.4 | https://repo1.maven.org/maven2/com/google/zxing/core/maven-metadata.xml |
| androidx.biometric, biometric-compose | 1.4.0 | https://dl.google.com/android/maven2/androidx/biometric/biometric-compose/maven-metadata.xml |

## Draft 3 look

The screens follow the Draft 3 boards in `design/canvas/` (the files ending in `.dc.html`): Pair,
PairCode, PairAllow, PairDone, Main, HomeSheet, HomeLight, Live, Library, Viewer, Trips, Health,
Update, Settings and System. Board pixels are dp. The type is Google Sans Flex (variable: optical
size, width and weight), set through `ui/theme/Type.kt`, which also reproduces the boards' CSS line
boxes. Colours come from the boards and are mapped onto the Material roles, so dynamic colour still
works; recording red, heat colours and picture overlays are fixed (`FixedColors`). The shared
pieces are in `ui/common/` (`Board.kt`, `BlobShapes.kt`, `BoardIcons.kt`); the A800S picture
(`art_dashcam`) is WebP in `res/drawable-*dpi/`, rendered from the original 3D model of the camera
in the site repository (`webflash/art/a800s.js`, `a800s.py`; no 70mai picture or logo), with a
transparent background for the light and dark themes.

Where a later decision differs from a board, the decision wins:

- **Pairing** uses the QR code, the camera's Approve and the 4-digit check (UI-12) and keeps the
  passphrase field; PairDone adds the notification note.
- **Real values only.** Figures the camera doesn't report are left out, not drawn from the board
  (Live has no latency figure; Trips' hard braking and the Viewer's impact marker come only from the
  GPS logs; Health has no 70° band, RAM or slot rows).
- **Not built, so not drawn:** the Viewer's waveform (the player has its own seek bar), Trim,
  search (Library, Settings) and the Trips date picker. Trips offers Week, Month and Year.
- **Live** shows the whole 16:9 picture rather than a full-bleed crop, keeps the full-screen
  button top right, and stopping a recording asks for the screen lock (S9).
- **Viewer** keeps the map, the Incident pack (in the ⋮ menu with the file details) and *Not an
  event*.
- **Settings** is one short page with a row for each subject; what is set is on the pages behind it
  (`ui/settings/SettingsPages.kt`): Recording, Video and picture (with *Advanced video* for bit rates,
  key frames and the picture values), Sound, Camera screen, Speed cameras; Connecting,
  Privacy and access, This app; Device health, Software update, System, and *Restart, erase or unpair*,
  so nothing that erases sits among everyday rows. The camera's settings come from its own schema and
  go to a page by their group (a few by id, to the advanced page); a group no page is made for shows
  under *More camera settings*, never nowhere. The pages share the settings as last read
  (`AppContainer.cameraSettings`), so a page opens with its values.
  The camera's screen comes the same way, with no code of its own here: group *Camera screen*,
  *Screen while driving* (Live, Speed, Clock, Off; a list) and *Buttons while driving* (Hidden ·
  Shown, a segmented choice; owner 20 Dec 2026), both live; camweb hands them to the camera's
  screen (API.md §10.1). The simulated camera has both, with its own screen timeout in the group.
  After a saved change the settings are read again, since one can move another (a picture value sets
  recorderd's preset to Custom); a refused one puts back only itself. Restart camera asks first,
  without the screen lock; Format card and Reset ask for it (S9).
- **Widget** is 2×2: recording, storage and heat when connected, last seen and Connect when not. It
  uses the launcher's font and follows the phone's dark or light mode.

## Performance (built) and video overlays (plan)

Feature parity with the category leader, and what needs an owner decision: docs/PERFORMANCE-PARITY.md.
The name is "Performance" and the look is Draft 3. No third-party product names, logos or styling.

**Data path.**
- `CameraRepository` has every §17 call (`performance*`, `lap*`, results, export).
  - `CoreCameraRepository` maps them onto dtt-core (`CorePerfMapping`).
  - `FakeCameraRepository` runs `FakePerformance`, which drives a simulated car and applies the §17.3 rules: standing launch with extrapolation, rollout, distance end, braking stop with MFDD, aborts, lap line crossings with a reference delta, and a seeded history.
- **Live samples.** The camera keeps one events socket per key, so there is no second socket. While a Performance screen holds `CameraSession.holdPerformance`, `ConnectionManager` reopens its events stream with `performance=1`. That puts the camera in performance mode, and the samples arrive on `CameraSession.performance`. The last hold reopens the stream without it.
- **Phone-side.** The camera knows nothing about the car, so these live on the phone (`PerfMath`, unit-tested):
  - the garage, units and saved lap lines (`PerfStore`, JSON in shared preferences);
  - splits, the timeslip, the power estimate (P = v·(m·a + ½ρCdA·v² + Crr·m·g + m·g·sinθ));
  - the level-road estimate;
  - air density, density altitude and the SAE factor (not shown yet: no weather input).

**Screens** (`ui/perf/`), all reached from the Home tile:
- **Dashboard.**
  - Speed numeral with the test state in the camera's words and §17.4 colours.
  - GPS chip, friction circle with peak, and max, average and peak g.
  - Arm or Cancel, and Reset.
  - The newest result as a card.
  - Settings: units, windscreen mirror, satellite systems.
- **Tests.** Acceleration, distance and braking groups (the owner's unit first) and a custom builder (speed, distance or braking; rollout; brake trigger). The phone refuses what the camera would refuse, with the same reasons.
- **History.** Filters (All, Speed, Distance, Braking, Laps), a trend chart per test, and paging. It reloads on `performance_result`.
- **Result.**
  - The time, quality and its notes, and timing (GPS or fused).
  - The road grade, with a level-road estimate beyond the slope limit.
  - Speed–time, speed–distance and g graphs.
  - Speed splits, and a timeslip for distance tests.
  - Power for the garage car, laps (tap one to make it the reference), and clips (open in the Viewer).
  - A share card (PNG), CSV or VBO through the share sheet, and delete behind S9.
- **Laps.** The lap clock, delta (ahead green, behind red), and last, best and count. Set the line here, start and stop, save the line on the phone, and use a saved line.
- **Garage.** Cars with weight, year, drive, engine, drag area and loss. One car is in use. Power unit kW, hp or PS.

**Not built yet.** Rename a result, sector times, map replay, comparing two runs, weather correction (see the parity doc).

**Running it on the S23 beside the installed app.** Use a local, uncommitted Groovy init script:
- set `applicationIdSuffix = ".perfdev"` on the `full` debug variant;
- transform the merged manifest so that `dtt.a800s.media.art`, `dtt.a800s.live.bridge` and the `LIVE_BRIDGE` permission get a `perfdev` prefix (they are hard-coded and would collide with the installed `dtt.a800s`).

Install only that build; when done, `adb uninstall dtt.a800s.perfdev`.

**Overlays (burnt in on the phone).** The four presets: Clean, Evidence, Performance and Trip.
- Data: `clip_telemetry(clip_id)`, the parsed sidecar with records, marks and fused samples. Map each record to clip time with `t_ms + offset_ms − clip_start_local`. Interpolate between fixes for each video frame; use the fused lines for speed and g when present.
- Evidence:
  - date and time from the camera clock;
  - position;
  - speed;
  - heading;
  - satellites and accuracy;
  - the clip id.
- Performance:
  - speed;
  - g;
  - the test timer from `test_start`/`test_end` marks;
  - lap time and delta from `lap` marks.
- Trip: speed, distance and a small map trace.
- Clean: none.
- The export is a Media3 Transformer composition with an overlay effect, and the original clip is never changed.

**Not planned for the first cut.**
- Sector times (not in API v1).
- Editing lines on a map.
- Comparing two sessions side by side.

**Needs.**
- A phone for everything above.
- A drive for real data (the simulated drive covers the UI).

## Material 3 Expressive (material3 1.5.0)

Checked against the release notes
(https://developer.android.com/jetpack/androidx/releases/compose-material3) and the jar.

- **Stable, used here:** `MaterialExpressiveTheme`, `MotionScheme.expressive()`,
  `LinearWavyProgressIndicator` and `CircularWavyProgressIndicator` (storage, downloads, update,
  connecting), and `Slider` (Settings, for short ranges).
- **Stable, no longer used:** `ButtonGroup`, `ToggleButton`, `SplitButtonLayout`,
  `HorizontalFloatingToolbar`, `ListItem` and the flexible top app bars. The Draft 3 boards draw
  connected buttons (Home), segmented choices, the split Save (Viewer), the controls bar (Live) and
  grouped rows with their own radii and sizes, so these are drawn in `ui/common/Board.kt`.
- **Still `@ExperimentalMaterial3ExpressiveApi`, not used:** `LoadingIndicator` and
  `ContainedLoadingIndicator` (the app uses the wavy indicators), `MaterialShapes`,
  `AppBarWithSearch`, carousel parallax, and the standalone `BottomSheet`. Update's busy
  indicator is a turning blob from `BlobShapes`. Home's sheet is a plain
  animated two-height surface, not `BottomSheetScaffold`.

## Licences

All dependencies are Apache-2.0, MIT or BSD, with these notes:

- The font, Google Sans Flex (from Google Fonts), is under the SIL Open Font License 1.1; the
  licence ships in `phone/src/main/assets/licenses/OFL-GoogleSansFlex.txt`.
- UniFFI's runtime is MPL-2.0, the approved D13 exception. It is inside libdtt_core.
- JNA is Apache-2.0 OR LGPL-2.1; the app uses it under Apache-2.0.
- Car App brings Guava (Apache-2.0). Glance brings a shaded protobuf (BSD-3-Clause).
- TestNG's dependencies are slf4j (MIT), jcommander (Apache-2.0) and jquery (MIT).
- QR scanner: CameraX 1.7.0 (camera-camera2, camera-lifecycle, camera-view; they bring
  camera-core, camera-camera2-pipe, camera-video, viewfinder-core and featurecombinationquery,
  all Apache-2.0) and ZXing core 3.5.4 (Apache-2.0, no dependencies). Not Google ML Kit.
- androidx.biometric and biometric-compose 1.4.0 (Apache-2.0); they bring AndroidX appcompat
  1.2.0 and fragment (Apache-2.0).
- MapLibre Native Android is BSD-2-Clause. It brings maplibre-android-gestures 0.0.4 (BSD-2-Clause),
  android-sdk-geojson and android-sdk-turf 6.0.1, Gson 2.10.1, OkHttp 4.12.0, Okio 3.6.0 and
  Timber 5.0.1 (all Apache-2.0), and androidx fragment 1.8.9 (Apache-2.0). The map styles are
  MIT (`@versatiles/style`) with CC0 metadata; map data is © OpenStreetMap contributors (ODbL).
- Speed-camera data (netbus.in): the OpenStreetMap layer is ODbL 1.0, "© OpenStreetMap
  contributors via Geofabrik"; the government layer is "Public Government / Verified Open Data",
  "Official State Traffic Police, Highway Authorities (RTI / Public Portals) & NetBus Verified".
  Both credits show in Settings › Speed cameras and Settings › This app › Licences, and travel with the list
  to the camera (`sources`).

There is no analytics, no crash reporting, no Google Play Services dependency, and no network
library for the camera API: dtt-core is the only client. OkHttp is there for MapLibre's map tiles
and the daily netbus.in check, both on the default network.

## Evidence (18 Dec 2026, this machine)

- 20 Dec 2026, with PiP, phone heat and diagnostics: `./gradlew assembleDebug testDebugUnitTest
  :camera:test lint`: BUILD SUCCESSFUL. 386 tests (camera 98, phone 270, core-bridge 18), 0
  failures. Lint: no issues for phone (full and live) and core-bridge; camera has 2 warnings
  (`GradleDependency`, `NewerVersionAvailable`), as before. `assembleDebug -Pdtt.camera=core`
  builds. Nothing was run on a phone.

- 19 Dec 2026, with Performance: `./gradlew assembleDebug testDebugUnitTest :camera:test lint`:
  BUILD SUCCESSFUL. 272 tests (camera 92, phone 166, core-bridge 14), 0 failures. Lint: no issues
  for phone (full and live) and core-bridge; camera has 1 warning (`GradleDependency`), as before.
  `assembleDebug -Pdtt.camera=core` builds.

- 19 Dec 2026, after the Draft 3 restyle: `./gradlew assembleDebug testDebugUnitTest :camera:test
  lint`: BUILD SUCCESSFUL. 217 tests (camera 70, phone 136, core-bridge 11), 0 failures. Lint:
  "No issues found" for phone (full and live) and core-bridge; camera has no errors and 1 warning (`GradleDependency`: activity-compose 1.13.1 is out).

- `./gradlew assembleDebug testDebugUnitTest :camera:test lint`: BUILD SUCCESSFUL. 190 tests
  (camera 60, phone 119, core-bridge 11), 0 failures. Lint reports "No issues found" for phone
  (full and live flavours), core-bridge and camera.
- The full debug APK carries `libdtt_core.so` and `libjnidispatch.so` for arm64-v8a, armeabi-v7a and
  x86_64. Every LOAD segment is 16 KB aligned (`llvm-readelf -l`).
- `assembleDebug -Pdtt.camera=core` builds. With `-Pdtt.core.jniLibsDir=/nonexistent` the
  build stops with the "outputs are missing" message.
- The host smoke test passes 6 of 6 against a host build of dtt-core, and `CoreCamwebTest` 12 of
  12 against camweb in mock mode, pairing by QR code with the approval step (once, after the QR
  pairing change; earlier runs twice in a row). ffprobe decodes all 30 H.264 and 10 H.265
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
- phone: `ExportedService` on the live app's car app service, because hosts are checked by
  `HostValidator`, and on the media service, whose `onConnect` accepts only Android Auto and
  trusted controllers. `ExportedContentProvider` on `MediaArtProvider` (Android Auto reads it;
  it serves only Android Auto, system UI and the app). `ExportedReceiver` as before.
  `UnusedAttribute` for the widget's `targetCell*`, which is ignored below API 31.
- phone, in code: `MissingPermission` on the car Bluetooth receiver and `ForegroundServiceType`
  on `CameraConnectionService` (both are declared in the full app's manifest; lint of the live
  flavour, which shares the code but never runs them, can't see that), `Recycle` on the live
  app's bridge reader (the descriptor is closed by its stream or on cancel), `ViewConstructor` on
  the car view's corner mask (made in code, never inflated).

## Limitations

- **Clip playback.** Play fetches the front low-res copy recorderd writes (`.s_Front`, 1-2 MB a
  minute) whole and plays it with Media3's ExoPlayer; full quality and the rear play while they
  download ("Playing while it downloads" under Library), else also only when they are whole. No
  trimming. Playing while it downloads has run on the JVM only (the reader, the downloader and the
  cache on the simulated camera, the index and the parts against camweb), not with ExoPlayer and not
  on a phone.
- **Newer Android features are unverified on a phone** (PiP, heat, cover, jank, budgets,
  profiling, Handoff). Compositor frame drops are not available for the phone's own Live and Home
  views (TextureView); only the car view reports them, and only in its log.
- **Live video on a device is unverified.** The MediaCodec path of `LivePlayer` has not run on a
  phone or emulator, so its latency has not been measured; only the demuxer has (host). Video
  is scaled to the whole Surface: callers size the Surface to the stream's aspect ratio
  (`LiveScreen` does; the car view sizes its SurfaceView with `Letterbox.fit`). H.265
  needs a hardware decoder on the phone; without one the screen says so.
- **Not wired, no screen:** `network` (home Wi-Fi), `setHomeWifi`, `forgetHomeWifi`, `moments` (list), `cancelUpdate`,
  `updateUploadProgress` (core's upload resumes by itself), `gpsPoints` (Trips use the full logs). Their feature flags are hidden.
- **Updates** have run only in unit tests and the simulated build. The real check gets 404 until
  the repository is public. The phone trusts `release.json` as fetched over TLS from GitHub; it is
  not signed itself. The APK is pinned by SHA-256 and certificate, and the camera package by
  SHA-256 on the phone and by the Ed25519 release signature on the camera. API §11 does not say
  when a trial boot is confirmed, so "Camera updated" can turn into "rolled back" for 15 minutes.
  A WorkManager download stops after 10 minutes and resumes on the next run. The "A800S live"
  package is updated only through the full app, and silently only once the full app has
  installed it before.
- **Downloads** do not report `throttled` on the core path (core's progress has no such field;
  the camera's `activity.downloads_throttled` is in the state instead). Below Android 14 a save
  still stops when the screen goes away. The download service, MediaStore and the job
  diagnostics have run only in unit tests (see "Clip downloads and the gallery").
- **Pairing on a phone is unverified.** The scanner, the exact CDM filter (and whether the
  chooser then only confirms one device), the WPA3 join and the biometric prompt have not run on
  a phone. On Android 10 the CDM filter cannot hold a BSSID; the app checks it after the
  association instead. The typed fallback finds only `DTT-A800S-XXXX` networks, so it cannot
  reach a Phase 1 camera on the stock SSID: that needs the QR code. The fallback joins with WPA2,
  so a camera in pure `wpa3-sae` mode also needs the QR code.
- **Forget all** stores the new passphrase after the camera answers; if the app dies between the
  two, the phone must pair again. If storing it fails, the screen says so and to pair again.
- **Reset camera** voids this phone's pairing too: once the camera answered (or closed the
  connection with 4002), the app forgets the camera and opens pairing, which says whether the Wi-Fi
  password changed. With neither, Settings asks: *Pair again* or *Not now*.
- **Unpair while not connected** cannot reach the camera: Settings keeps the pairing and offers
  "Forget on this phone only"; the camera then keeps the key until it is removed there (or reset).
- **Triggers.** In a car, Android refused the Android Auto trigger's foreground-service start
  from a cached process (`Background started FGS: Disallowed … code:DENIED`). The exemption is a
  CDM association plus `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`; pairing
  keeps the association, Settings shows "Let the car start the connection" when it is missing,
  and a refused start posts "Tap to connect to …". The simulated build has no real association,
  so there it always falls back to the notification. Car Bluetooth has not run in a car.
  "Connect when driving starts" is disabled, because it would need Play services activity
  recognition. The chosen car (CDM presence) has not run in a car either: whether Android 13–15
  calls `onDeviceAppeared` for a classic Bluetooth car kit's connection, and whether its chooser
  lists the car (it should list bonded devices), are unverified; the address-only broadcast stays
  as a backup. A car's association also counts as the CDM exemption for background starts
  (any association does), which is not verified either.
- **Join failure reasons** need Android 14+ (USER_REJECT 16+); older phones keep the 30 s
  timeout and say "isn't in range". Whether a refused passphrase is reported as AUTHENTICATION by
  every phone's Wi-Fi stack (rather than ASSOCIATION or a timeout) is unverified.
- **Live Update** promotion needs Android 16 QPR1 (36.1) and the user's per-app setting; phone
  makers may add their own criteria. Semantic colours need Android 17. Neither has been seen on a
  phone; the 36.0 path (ProgressStyle and chip, no promotion request) neither.
- **Android Auto.** Run in the DHU against the fake only, not in a car or with a real camera.
  - **Codecs.** H.264/H.265 through MediaCodec on the car surface is untested.
  - **Full screen.** The host keeps an empty 50 px circle in the top left corner and hides the
    buttons after about 10 s.
  - **Media.** The camera shows in the media card only while no other audio app is playing, and
    Android Auto's full-screen player shows a still picture that changes on play/pause and camera
    switches, not a moving one (the dashboard card moves at about 4 pictures a second).
  - **Real car.** Needs the installer step above (D16), for both packages.
- **Trips** are computed on the phone (a placeholder until core does them, D12). Place names
  exist only for the fake.
- **Compose UI tests** are not possible under the licence rule (see Tests).
- **Maps.** MapLibre 13.x renders with Vulkan and its manifest requires it, so phones without Vulkan
  can't install the app. The raster fallback has run only in unit tests, and the vector-failure
  rule is a heuristic (timeout and error counts). Maps need validated internet on the default
  network; a phone on a captive or internet-less Wi-Fi gets plain maps.
- The application id `dtt.a800s` is a placeholder.
