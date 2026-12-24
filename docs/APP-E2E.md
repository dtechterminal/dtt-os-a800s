# App end-to-end test against the real camera (run 2)

The plan for the second end-to-end run of the Android app (`-Pdtt.camera=core`) against the
owner's A800S on the S23 (Android 17, API 37). The first run is in app/README.md, "Against the
real camera", with rows A1–A30 in [CAMERA-ISSUES.md](CAMERA-ISSUES.md). Results go in the
table at the end. Failures become new A-rows there, numbered from A31.

The run waits for the coordinator's go and uses one final lab image built from api-core head.
Its PackTime and md5 are recorded under "Image" below.

## Coverage so far, and what the owner uses (21 Dec)

The owner's drive on 20 Dec ran an app build from 19 Dec 20:58 (20adeeb) against recorderd
(image 0c8a6dd) and found: Library shows no clips to watch, Performance does not update live
after Arm, and a run's clips cannot be viewed. None of those flows had been run on the phone.

**What the on-phone runs covered.** Evidence folders `~/a800s-dtt-build/app-e2e4` and
`app-e2e5` (file names and notes only):

| Run | Build | Covered | Not covered |
|---|---|---|---|
| 4 (20 Dec morning) | a0420f5 `.e2e` | pairing (three attempts), speed-camera list sync, the Performance dashboard opened (idle: "NOT ARMED · No fix", perfd started on demand), revoke, uninstall, reboot | arming, a run, a result, its clips; Library; Viewer |
| 5 (20 Dec ~10:20) | a0420f5 `.e2e` | pairing, connection, Health, time sync, the recorderd switch boot (clip names on the card), back to cardv | Library list and playback, downloads, Performance, Android Auto |

Before 21 Dec there were no automated tests of these flows on recorderd's card layout: the host
test `CoreCamwebTest` uses `camweb -mock`, whose card has cardv's layout and plain MP4s, and the
JVM tests use the simulated camera. And the app could not play a clip at all: the Viewer showed
thumbnails only ("playing the MP4s is not built yet").

**What the owner's flows need, and where each is tested now.**

| Flow | Automated (before every hand-over) | On the phone (checklist below) |
|---|---|---|
| Library: list normal, event and performance clips | camweb `tests/recorderd_card.rs` (recorderd's engine writes the card: listing, thumbnails, ranged and whole downloads ffprobe decodes); core-bridge `CoreRecorderdTest` (the app's repository on a `recorderd sim` card through camweb) | L1 |
| Library: play | `Fmp4IndexTest` (sidx on recorderd-shaped files), `ViewerPlaybackTest` (simulated camera, a real MP4), `CoreRecorderdTest` (front low-res, rear and full front files of Normal and Event clips fetched, indexed, every frame decoded, a seek) | L2–L3 |
| Library: download | `CoreCamwebTest`, `TransfersTest`, `CoreRecorderdTest` (whole downloads) | L4 |
| Performance: arm → live → result | `PerformanceViewModelsTest` (simulated camera), camweb `api_performance*.rs`, `CoreRecorderdTest` (arm with the live stream open: state on the stream within 2 s, ≥ 5 samples/s and no 2 s gap while armed, the result event) | P1–P3 |
| Performance: the run's clips | camweb `recorderd_card.rs` (a result without clips and a renamed clip resolved on the card), `ViewerPlaybackTest` (result → Viewer at `clip_from_s`), `CoreRecorderdTest` (the result's clip is listed, plays, and again from a fresh connection) | P4–P5 |
| Android Auto live view | the AA unit tests (another branch owns that code) | A1–A3 |

Robolectric and instrumented (`androidTest`) tests are not used: both run on JUnit 4, which is
EPL, outside the repository's MIT/Apache/BSD rule (app/README.md). The screens' logic is in view
models tested on the JVM with TestNG; what only a phone shows (the video on screen, the car) is
in the checklist.

### Before every hand-over

From the repository root:

```sh
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
CARGO_TARGET_DIR=/tmp/dtt-host cargo rustc -p dtt-core --lib --features uniffi --crate-type cdylib
CARGO_TARGET_DIR=/tmp/dtt-host cargo build -p camweb -p recorderd
cd app
./gradlew :core-bridge:buildCore assembleDebug testDebugUnitTest :camera:test lint
./gradlew :core-bridge:testDebugUnitTest -Pdtt.core.hostLibDir=/tmp/dtt-host/debug \
    -Pdtt.camweb.bin=/tmp/dtt-host/debug/camweb -Pdtt.recorderd.bin=/tmp/dtt-host/debug/recorderd
```

The last line runs `CoreCamwebTest` and `CoreRecorderdTest` (about 3 minutes; ffmpeg and
ffprobe needed). Each must report its tests as run, not skipped.

### On-phone checklist (side-by-side `.e2e` build)

Build and install the `.e2e` package as in "Test build (side by side)" below, never the owner's
`dtt.a800s` or `dtt.a800s.live`. Record PASS/FAIL with a screenshot or a logcat line
(`adb logcat -d --pid=$(adb shell pidof dtt.a800s.e2e)`, tags `DttLibrary`, `DttPerf`, `DttLive`)
in `~/a800s-dtt-build/app-e2e<N>/run/`. Pairing as in step 1. With recorderd recording (switch
boot, step 7) unless a step says cardv.

- **L1 Library list.** Library loads within 10 s of "Recording · connected"; Normal and Events
  filters both show clips; thumbnails show for front and rear; the clip being recorded is there.
- **L2 Play, Normal clip.** Open a Normal clip, tap Play: "Getting the front preview from the
  camera… NN %" then the video plays (record the time: the preview is about 8 MB a minute). Drag the
  seek bar to the middle: it plays from there. Pause, play. Tap Switch camera: the rear plays.
- **L3 Play, Event clip.** The same on an Events clip (the impact's), front and rear.
- **L4 Download.** Viewer › Save on the same clip: "Saved to the phone"; pull the file and compare
  its md5 with the camera's. Gallery: the clip shows under Movies/DTT.
- **P1 Arm.** Performance › Test: 0–100 km/h (or a lower custom target for a short test) › Arm:
  the state word changes at once from NOT ARMED to STOP, NO GPS or READY, then TIMING during the run.
- **P2 Live.** While armed and driving: speed and g update several times a second (watch for 30 s;
  a screen recording of the dashboard is enough); no "NOT CONNECTED".
- **P3 Result.** At the target speed the result card shows the time; History lists it.
- **P4 Its clip.** Open the result › Video › Play the run: the Viewer opens playing from the
  launch (2 s before it). The clip is also in Library (Normal, or Events after the clip lock).
- **P5 After a reconnect.** Disconnect (Settings or hostapd down, step 2.2), reconnect, open the
  same result: the same clip is listed and plays.
- **A1–A3 Android Auto** (needs the car; the AA branch's own plan has the details): live view
  starts in the car and stays connected for 10 minutes (no reconnect, logcat `DttLive`); the
  overlays (speed, REC, time) show on the front view and on the rear view; switching front ↔
  rear keeps the overlays. Not possible with the `.e2e` build (its artwork authority, see
  below): run it with the owner's go on the build that will be installed.

## Rules

- **The owner's apps.** Never install over, uninstall, `pm clear` or open `dtt.a800s` or
  `dtt.a800s.live`, and never revoke their pairing. The test app is a separate package,
  `dtt.a800s.e2e`, and it is the only package uninstalled at the end.
- **cardv.** Never restart it within a boot (R4). End every camera batch with
  `dtt-supervisor ctl reboot`, after `ls /mnt/mmc/FW_*.bin` shows nothing.
- **No flashing**, no `EUIAUTH.txt` on the card, no key code 116 while the stock UI runs, and
  no clip deletes.
- **Gated actions** (a settings change, mic on, delete) ask for the phone's biometric (S9). The
  agent stops and asks the coordinator, who asks the owner. The agent never enters credentials.
- **Privacy.** Clips, GPS logs, pairing codes, passphrases and screenshots of trips or pairing
  stay under `~/a800s-dtt-build/app-e2e2/`. None of it goes into the repo, into logs, or to an
  external service. Secrets are read into shell variables and never echoed.

## Test build (side by side)

The suffix lives in a local Gradle init script, not in the repo:
`~/a800s-dtt-build/app-e2e2/build-config/e2e.init.gradle`, with its overlay next to it.

```sh
cd app
./gradlew :core-bridge:buildCore          # core/android/ from this worktree's core
./gradlew -I ~/a800s-dtt-build/app-e2e2/build-config/e2e.init.gradle -Pdtt.camera=core :phone:assembleFullDebug
adb install phone/build/outputs/apk/full/debug/phone-full-debug.apk
adb shell am start -n dtt.a800s.e2e/dtt.a800s.MainActivity
```

The script changes four things:

- It adds the suffix `.e2e` to the full flavour's applicationId and `-e2e` to its versionName.
- It adds a `fullDebug` manifest overlay. The two hardcoded provider authorities become
  `dtt.a800s.e2e.media.art` and `dtt.a800s.e2e.live.bridge`. The custom permission
  `dtt.a800s.permission.LIVE_BRIDGE` is replaced by `dtt.a800s.e2e.permission.LIVE_BRIDGE`.
- The launcher label becomes "DTT e2e" and the QS tile label "A800S e2e".
- Everything else is per package already: app data and the Keystore pairing, CDM associations,
  notification channels (`link`, `events`, `downloads`), the QS tile, the widget, and the FileProvider
  (`${applicationId}.files`).

Checked on 19 Dec (aapt2 dump, then `adb install`):

- The package is `dtt.a800s.e2e` 0.1.0-e2e. Every authority is unique.
- `androidx.car.app.connection` appears only in a `<queries>` entry; the provider belongs to
  Android Auto.
- The install succeeded beside the owner's apps. Their `lastUpdateTime`, `pairing.bin` and
  CDM associations were unchanged afterwards.

Not covered by the test build:

- **Android Auto.** `MediaArtProvider.AUTHORITY` is a compile-time constant, so the e2e build's
  artwork URIs still name the owner's authority. Android Auto is out of scope for this run.
- **The live package.** It reads only `dtt.a800s.live.bridge`, so it never talks to the e2e
  build.

**Build blocker, fixed.** On api-core a159b5d the `core-bridge` module did not compile against
freshly built bindings: core gained the performance API in bc1e4ff (`Status.performance`,
`EventKind.PerformanceResult`). Fixed in 07d3e47.

## Baseline: the owner's install (19 Dec 2026, 18:10 IST)

| | `dtt.a800s` | `dtt.a800s.live` |
|---|---|---|
| version | 0.1.0 (code 1), debug, full | 0.1.0 (code 1), debug |
| backend | `CAMERA_BACKEND=core` (BuildConfig in the APK) | – |
| installed / updated | 18 Dec 04:20 / 19 Dec 14:58:48 | 18 Dec 07:53 / 18 Dec 16:54:45 |
| APK SHA-256 | `767e89d3…22365` | – |
| signer | Android Debug, cert SHA-256 `df79e1a7…831931` (same key as this machine's debug keystore) | same |
| paired | yes: `no_backup/pairing.bin` 486 B, written 19 Dec 12:58:36 (the A30 re-pair) | – |
| permissions | Nearby devices (`ACCESS_LOCAL_NETWORK`) and notifications granted | – |
| CDM | 7 associations (ids 4–10), all the same SSID `DTT-A800S-xxxx` and BSSID, approved 07:08–07:16 and 12:57 | – |
| widget | no instance placed | – |

The raw records (dumpsys output, the pulled APK, CDM output with MACs) are in
`~/a800s-dtt-build/app-e2e2/prep/`.

## Hypotheses, now fixed in code; check on the phone

- **H1, A31: CDM associations piled up**, one per pairing attempt (the owner's 7). Fixed in
  68330b0, with the owner's approval:
  - pairing reuses the association it holds for the camera;
  - a failed or abandoned attempt removes the one it made;
  - at every start the app removes its own duplicates for the paired camera and keeps the one
    in use.

  Count only the *Companion Device Associations* section of `dumpsys companiondevice`: its
  *Last Removed Association* section repeats the last removed id with the MAC blanked.
  Check: count `dtt.a800s.e2e` associations there before and after
  each pairing attempt (expect at most 1). The owner's app went from 7 to 1 at its first start
  after the update (19 Dec 18:39:58, id 10 kept). Check that it is still 1 and still id 10.
  Never from adb.
- **H2, A32: wrong wording.** The app said "Applies after the camera restarts recording". It
  now says "Applies at next camera start" (ed3121c). Check the text on the phone after each
  On the video change.
- **H3, A33: no "On the video" group.** The app now has Logo, Speed and Place, as on the
  camera's screen (ed3121c). Check that the group shows on the real schema and that each row
  writes camweb's `watermark`, `SpeedStamp` or `GpsStamp` (`GET /api/v1/settings` before and
  after).
- **H4: are the stamps really live?** camweb reports `apply: live` for `SpeedStamp` and
  `GpsStamp`. The camera's screen and now the app say "at next start", because no one has
  checked whether cardv redraws the stamps without a restart. Check:
  1. turn Speed off;
  2. wait for the next clip to start;
  3. read a frame with ffmpeg;
  4. confirm that cardv's pid is unchanged.

  If the stamp changes live, camweb is right and the app's wording for the stamps can follow
  camweb.

## Before the run

1. Record the image: PackTime, md5, `uname -a`, `dtt-supervisor ctl status`, whether perfd and
   rearfix run, and the camweb version from `hello`.
2. Rebuild the `.e2e` APK from the worktree at the final api-core head. Record the commit, the
   APK SHA-256 and the `adb install` output.
3. Phone state:
   - the dtt-lab keeper loop on 5180 MHz;
   - Wi-Fi station state;
   - auto-join restriction;
   - `stay_on_while_plugged_in`;
   - the owner app's `lastUpdateTime`, `pairing.bin` stat and association count (as in the
     baseline).
4. Camera: `camweb -ctl clients` (`kid`, kind, name; never `clients.json`, which holds the keys). The
   owner's `kid` must be there before and after. Also `pidof cardv`, uptime and
   `ls /mnt/mmc/FW_*.bin`.

## Steps

Each step gets PASS, FAIL or BLOCKED with evidence: a screenshot (`adb exec-out screencap -p`), a
logcat extract (`adb logcat -d --pid=$(pidof dtt.a800s.e2e)`), a camera log line or an API
response. Evidence goes in `~/a800s-dtt-build/app-e2e2/run/NN-name.*`. The UI is driven with
`uiautomator dump` and `input tap`/`input text`. The phone must stay unlocked, because the CDM
chooser cannot show over the keyguard (A19).

### 1. Pair as an additional phone

1. Count the `.e2e` CDM associations (expect 0). Save `camweb -ctl clients`.
2. Open the `.e2e` app, go to Pair, and grant Nearby devices from the app's own prompt.
3. On the camera, run `camweb -ctl pair-open -ctl-socket /run/dtt/camweb.ctl`. Read `code` from
   `/tmp/camweb-display.json` as root into a variable.
4. In the app, choose **Enter the code instead**, then type the code and the hotspot
   passphrase (from `camweb -ctl wifi-details`, held in a variable), and choose the camera in
   the chooser.
5. When the check code shows, compare the app's number with the display file's, then run
   `camweb -ctl pair-approve`.
6. PASS when:
   - the app reaches PairDone;
   - Home shows "Recording · connected";
   - `camweb -ctl clients` has one new phone `kid` and still the owner's `kid`;
   - the owner app's `pairing.bin` is unchanged.

   Also record the `.e2e` association count (H1).

### 2. Connection

1. **Connect and time sync.** On connect, the app sets the time when `time_valid` is false, or
   the clock is off by more than 2 s, or the UTC offset differs. Check camera `date` against
   phone `date`, and the `PUT /time` in camweb's log, if any.
2. **The hotspot drops.** Kill hostapd on the camera; netd restarts it on channel 36. Record the
   app's states over time (screenshots every 5 s), the time until "connected" again, and any
   error text. PASS if it reconnects by itself within the grace and backoff the app documents.
3. **Camera reboot.** First `ls /mnt/mmc/FW_*.bin` must print nothing. Then run
   `dtt-supervisor ctl reboot`. Record what the app shows while the camera is away, and the time
   from the camera being back to the app being "connected". Check the events resume (no
   duplicate or lost events in the app's list) and that time sync runs again after boot (the RTC
   gives UTC, U10).

4. **Why a join failed (A53, Android 14+).** During step 2.2 (hostapd down), Home, Library's
   note, the notification and the widget should say "Camera Wi-Fi not found" / "Camera not in
   range, or off" instead of only "isn't in range" (logcat `DttLink: join failed: NOT_FOUND`), and
   keep retrying. A wrong passphrase is not tested on the camera (changing it would cut off the
   owner's phone): check it with the simulated `.e2e` build, System › Simulated camera ›
   **Join: wrong password**: after two tries Home says "Wrong camera Wi-Fi password" with
   **Pair again**, the notification says "… — pair again" without the status-bar chip, and no
   further joins follow (logcat) until **Connect**. **Join: cancelled** stops after one try.
5. **Other Wi-Fi (STA+STA).** System › This phone › "Phone's own Wi-Fi": record what it says on
   the S23 (`dumpsys wifi | grep -i concurrency` for comparison). If it says "drops", pairing
   shows the one-line note and the notification says "The phone's other Wi-Fi is off meanwhile".

### 3. Live and media

1. **Home and Live, front.**
   - The Home picture goes live after a tap or the 8 s dwell.
   - Live screen: measure latency by photographing the burned-in time stamp against phone time
     (screenshots against `date +%s.%N` on the phone, three samples).
   - Over 2 min, count stalls (LivePlayer late or dropped frames in logcat, frozen frames in a
     screenshot series).
   - Swap stays disabled (no rear camera, R1).
2. **Library.** Time from connect to a full list. Front clip thumbnails show.
3. **Viewer.** Open a front clip and tap Play (checklist L2): the front low-res copy plays with a
   seek bar. The first run found no playhead: playback was not built until 21 Dec.
4. **Download a front clip.** Use Viewer › Save. Record the time and throughput. Pull the file
   and compare its md5 with the camera's file.
5. **Download an older rear clip (R3).** Use a clip from 13 Dec, recorded in the car.
   - Pull the file. Check that its second `trak` is now `free`: a box walk, plus ffprobe showing
     one video stream.
   - Open it in macOS Quick Look (`qlmanage -p`) and QuickTime Player. Screen-capture two
     moments a few seconds apart: PASS if the picture moves in both.
   - Compare with the camera's original: the streamed patch must change only the 4 bytes of
     the box type.

6. **Download that survives leaving the app (Android 14+).** Viewer › Save on a front clip, then
   press Home at once. PASS when:
   - the `downloads` notification shows progress ("Front", a moving bar) and Cancel;
   - `dumpsys activity services dtt.a800s.e2e` lists `ClipDownloadService` as a foreground
     service of type `connectedDevice`;
   - the link stays up past the UI's 10 s grace (`connected` in the `link` notification);
   - "Saved 1 file to the phone" follows, and the file's md5 matches the camera's.

   Then start another Save, leave the app and tap Cancel: the notification says "Save
   cancelled", the service is gone from `dumpsys`, and a new Save of the same clip resumes from
   the partial file (camweb's log shows a `Range` request).
7. **Link drop mid-download.** During a background Save, kill hostapd on the camera (as in
   2.2). The notification says "Waiting for the camera to come back"; after the reconnect the
   file resumes (a `Range` request) and finishes with the camera's md5. Over 90 s away, it ends
   "Save failed (not_connected)".
8. **Save to gallery (A26).** Viewer › Gallery on a front clip, and Library › select a photo
   (`PH`, if the card has one) › Save to gallery. PASS when:
   - Google Photos / the Samsung Gallery show the clip under the album *DTT* (Movies/DTT) and
     the photo under Pictures/DTT, dated at the clip's time, not at the download time;
   - `adb shell content query --uri content://media/external_primary/video/media --projection _display_name:relative_path:is_pending:datetaken --where "relative_path LIKE 'Movies/DTT%'"`
     shows `is_pending=0`;
   - no storage permission was asked;
   - the app's own folder has no second copy of that clip.

   Then start a gallery save and Cancel it in the notification: the same query shows no row for
   that clip (the pending row was deleted).
9. **Share grants (Android 18 readiness).** Viewer › Share → pick Gmail or Drive. The file
   attaches (a missing read grant shows as a "couldn't attach" error in the target app).

### 4. Data and settings

1. **Trips and GPS logs.** Check the list, one trip's map and its numbers (speeds in km/h, A20),
   and the time to load (A22). Screenshots are private.
2. **Health.** Card, temperatures, recording state. Note anything shown as unknown and whether
   it should be known on this image.
3. **Settings readout.** Every group renders, and the values match `GET /api/v1/settings`.
4. **On the video settings** (gated, so ask first). Change three settings:
   - logo watermark on → off → on;
   - SpeedStamp;
   - GpsStamp.

   Record `pidof cardv` before and after each change; PASS needs the same pid (no restart, R4).
   The app must say the change applies at the next start (H2). Restore every value to what it
   was.
5. **Background jobs.** Settings › System › Background jobs. Record both speed-camera lines.
   With mobile data and Wi-Fi off for a few minutes, *Read again*: Android 16+ should say
   "Waiting for internet · since …" (17: with the time waited in total). Compare with
   `adb shell dumpsys jobscheduler dtt.a800s.e2e` (namespace `androidx.work.systemjobscheduler`,
   its unsatisfied constraints). Data back on afterwards.
6. **Performance API.** If perfd runs, `GET /api/v1/performance` and the events with
   `?performance=1` should give live samples. Record their rate and fields, and what the app's
   Performance screen shows if the final build has one.

### 5. Gated actions

A settings change (step 4.4), mic on and back off: ask the coordinator first. Delete is not
tested (rule).

### 6. Notifications and widget

1. While connected, check the `link` notification's text and actions. Pin the `.e2e` widget
   (the system pin prompt), then take a screenshot.
2. After a disconnect (camera hostapd down, or Disconnect in the app), check that the
   notification and widget show the disconnected state and no stale REC (A14).

3. **Live Update (Android 16 QPR1+, the S23 on 17).** System › This phone › "Live Update in the
   status bar" says On (else open Android's setting from there). While connected and recording,
   the notification is promoted: at the top of the shade and on the lock screen, a status-bar
   chip "REC", a green bar; `adb shell dumpsys notification --noredact | grep -A3 dtt.a800s.e2e`
   shows `FLAG_PROMOTED_ONGOING` (0x40000). On Android 17 the word "Recording" is green; stop
   recording (not on the owner's camera unless asked) or pull the card only if the coordinator
   agrees — otherwise check the amber "Connecting" chip and bar during step 2.2. Swipe the
   notification away: it comes back on the next change but no longer promoted, until the next
   Connect.
4. **Chosen car (UI-6, Android 13+), needs the car.** Settings › Connecting › Connect when the car connects ›
   **Choose your car's Bluetooth**: Android's chooser lists the car; pick it. `dumpsys
   companiondevice` lists a second `.e2e` association (the car's MAC) next to the camera's, which
   must be unchanged. Kill the app (`am kill`), connect the car's Bluetooth: logcat `DttCar:
   presence CONNECTED for association N` and the link notification within seconds (or "Tap to
   connect"). Disconnect: `DISCONNECTED`. Remove the car in Settings: only the car's association
   goes; the camera's stays.

### 7. recorderd switch boot

Stock cardv unmounts a card that holds too many files that are not its own ("StorageMount: Too
many other files", `unmount ok1`, CAMERA-ISSUES S13). In run 3 a 5-minute switch boot left
1.41 GB in `dtt-test/e2e`, and at the switch back cardv refused the card: nothing was recorded
for 7.5 minutes until the run was pulled, deleted and the camera rebooted again. So the switch
boot records into `dtt-test` under a quota, and the run is pulled and deleted **before** the
switch back, while recorderd still owns the card.

1. **Before.** `ls /mnt/mmc/FW_*.bin` and `ls /mnt/mmc/dtt-test` print nothing; apart from
   cardv's folders and logs the card root holds at most `FW_DR2800.bin.final` and `.keep`.
2. **Switch on.**
   `printf 'recorder=recorderd\nsd=/mnt/mmc/dtt-test/e2e\nsd_quota_mb=768\n' > /data/recorder; sync; dtt-supervisor ctl reboot`.
   The boot log must say `recorderd: recording into /mnt/mmc/dtt-test/e2e (quota 768 MB)`.
   - `sd_quota_mb=` needs an image from 42e3b4e on (os/README.md "Recorder switch"); an older
     image ignores the line, so keep that boot under 3 minutes.
   - Why not 300 MB: at the switch boot's settings (4K 45 Mbit/s plus rear 8 Mbit/s, 60 s
     clips) one clip set is about 400 MB, and recorderd's loop needs the open set plus 64 MB
     free in its folder; below that it stops recording with `sd.state: full`. 768 MB holds one
     set. The quota only bounds the worst case: 768 MB of foreign files is still more than
     cardv took in S13 (about 600 MB refused), so step 4 is not optional.
3. **Checks**, about 5 minutes in all: Home (live picture, rear inset, REC pill), Live, Library,
   Settings readout against `camweb -ctl settings`, Health (the headline names its sensor,
   A51), clip names against the camera's time (A49).
4. **Pull and delete, still in the recorderd boot:**
   1. `echo recorder=cardv > /data/recorder; rm -f /data/recorder.attempts; sync`: the next boot is cardv's.
   2. Pull `/mnt/mmc/dtt-test/e2e` to `~/a800s-dtt-build/app-e2e<N>/dtt-test-e2e/` and check
      the sizes and the GPS logs' md5. The set being written is incomplete; that is expected.
   3. `rm -r /mnt/mmc/dtt-test; sync; ls /mnt/mmc`: only cardv's folders and logs, `.final`
      and `.keep` are left.
   4. At once: `ls /mnt/mmc/FW_*.bin` (nothing), then `dtt-supervisor ctl reboot`. recorderd
      may report a `recording_error` for the seconds between the delete and the reboot.
5. **Back on cardv.** Within 2 minutes: `rec_status` 1, a new clip in `Normal`, and no
   `Too many other files` or `unmount ok1` in the log. App: Home "Recording · connected" with no
   rear inset, Health "Rear not connected" (A52).

### 8. Newer Android on the phone (no camera change)

app/README.md "Newer Android". Record the phone's Android version and build (Settings › About:
17.0, 17.1 or 17 QPR2). Steps marked *QPR2* need 17 QPR2; on an older build record what shows.
None of these touches the camera's recording: note `rec_status` before and after the batch.

1. **PiP.** Open Live, wait for video, swipe Home. PASS when a PiP window shows the live video at
   16:9 without a black gap or a new decoder: logcat `DttLive` has no new `surface …` line from
   a fresh player, only a size change. Tap the window: Switch camera shows, disabled while the
   rear is absent (R1); Lock clip shows only if `hello.features` has `moments` (not on Phase 1).
   *QPR2:* the primary button is highlighted and the overlay buttons show without a tap. Expand
   back to Live; close the PiP window: the stream ends (camweb's viewer count drops).
2. **Phone heat** (simulated, adb only on the test phone):
   `adb shell cmd thermalservice override-status 3` → "Phone is hot · live view reduced" and
   logcat `decode mode ALL → KEY_FRAMES`; `override-status 4` → "Phone is too hot · live view
   paused", the stream stops; tap **Tap to resume** → reduced again; `override-status 0`, then
   about 30 s → normal (`… → live view NORMAL`); `adb shell cmd thermalservice reset` at the end.
3. **Covered** (Android 15+): with Live open, pull the notification shade fully down: logcat
   `window covered` and `decode mode … → NONE`; push it up: video returns at the next key frame.
4. **Diagnostics.** Settings › System: "Last live view" shows the session just ended (latency,
   frames dropped by the app, "Not available: this view draws through a TextureView"), "Phone
   heat", and "Why the app last stopped": after `adb shell am force-stop dtt.a800s.e2e` and a
   reopen, the newest row reads "Stopped by you (Force stop)". *QPR2:* logcat `DttDiag` has
   `live view memory budget … MB` while Live plays.
5. **Profiles** (Android 17): logcat `profiling triggers registered` at the first start. A cold-start
   profile depends on the system's rate limiter; to force one, follow developer.android.com
   "Debug commands for local profiling" on the test phone only. When one arrives: "Profiles 1 kept",
   **Share profiles** opens the share sheet with a `.gz` file (do not send it anywhere).
6. **Handoff** (Android 17, needs a second Android 17 device on the same account with the `.e2e`
   build): with Live (or a clip's Viewer) on top, the other device offers the app; it opens Live
   (or the clip) if paired, else pairing. BLOCKED if there is no second device.

### 9. Updates from GitHub Releases (needs a public release)

app/README.md "Updates". **BLOCKED until `dtechterminal/dtt-os-a800s` is public and has a
release with `release.json`** (the CI job publishes it). Until then GitHub answers 404 and the
only check is step 1. Installing on the camera writes its flash: that step needs the owner's
go for this run (Rules: no flashing otherwise).

1. **No release yet** (works today). Settings › Software update › **Check now**: "Checked
   <time> · No releases yet", no error, no notification; logcat `DttUpdates` quiet. A second tap
   within a minute says "Not checked: checked less than a minute ago". PASS when nothing else
   happens and the camera section shows "On the camera: DTT OS … · counter …" once connected.
2. **Check and download** *(needs a public release)*. With the phone on Wi-Fi: Check now →
   "Latest release vX". The camera package downloads (MB figure, then "On the phone · goes to the
   camera when connected"). On mobile data only: "Waiting for Wi-Fi"; turn on **Download updates
   on mobile data** → it downloads (with Data Saver on it keeps waiting).
3. **Upload** *(needs a public release)*. Connected to the camera, not recording an event, no
   clip download running: "Sending to camera" with the bar, and the link notification shows a
   second bar segment "Camera update". Start Save on a clip meanwhile: the upload pauses and
   resumes after the save; walk out of range mid-upload: it resumes from the camera's offset on
   reconnect (camweb log: `PUT …?offset=N` with N > 0). End state: "Ready to install", the Home
   card "Camera update ready … Install now", and the notification "Camera update ready: DTT OS
   x" with **Install now**, all saying the camera restarts (about a minute without recording).
   Nothing installs without a tap: wait 2 minutes, `GET /api/v1/update` stays `verified`.
4. **Install** *(needs a public release and the owner's go)*. Tap **Install now** (once from the
   app, once from the notification on a later release). "Installing" → "Restarting the camera"
   → "Camera updated", notification "Camera updated". Record the camera's `current.counter`
   before and after. A refused package shows the camera's code ("Camera update failed (…)"), a
   fallback "Camera update rolled back". Without the go: stop at step 3 and remove the staged
   package (`DELETE /api/v1/update/package/<sha256>`, or delete `/mnt/mmc/.dtt-update/<sha256>`)
   so the card holds no extra file.
5. **App self-update** *(needs a public release)*. The `.e2e` build never updates itself
   (`release.json` names `dtt.a800s`, not `dtt.a800s.e2e`): the "This phone" row says "Up to
   date". The owner's own install (`dtt.a800s`, debug-signed) must not be touched in this run;
   its first self-update (debug → release certificate rotation, "Install unknown apps", Android's
   confirmation the first time, then "App updated to x") is the owner's to try, with the steps in
   app/README.md "Updates".

### End of the batch

1. The owner app's `lastUpdateTime`, `pairing.bin` and association count must match the
   baseline, and the owner's `kid` must still be in `camweb -ctl clients`.
2. Remove the `.e2e` pairing from the camera with `camweb -ctl "revoke <e2e kid>"` (quoted:
   camweb takes the command and its argument as one string), only that `kid`. Then
   `adb uninstall dtt.a800s.e2e`. The `.e2e` CDM associations go with the package.
3. Check `ls /mnt/mmc/FW_*.bin` (expect nothing) and that no `dtt-test` is left, then run
   `dtt-supervisor ctl reboot`. The revoke comes first, so this one reboot ends the batch.

## Image

(filled in at the go)

## Results

| Step | Result | Evidence |
|---|---|---|
| (filled in during the run) | | |
