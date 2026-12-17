# Connection spike (PLAN §10, action 2)

A small throwaway Android app that tests, on the owner's own phones, the assumptions behind D10 (the connection model in PLAN §6). The camera doesn't run our OS yet, so it works against **any 5 GHz access point**.

**Status:** builds and its logic self-tests pass. It has not been run on a phone yet, so there are no results. Fill in the table below for each phone. Throwaway code: the real app (`app/`) will reuse the findings, not this code.

## What it tests

1. **Companion Device Manager (CDM) pairing** with a `WifiDeviceFilter` (SSID regex), and whether a later `WifiNetworkSpecifier` request to that AP connects **with no system dialog**. Covers the first request, repeats after release, and, as controls, SSID-only requests before and after pairing.
2. **STA+STA:** `isStaConcurrencyForLocalOnlyConnectionsSupported()` and related flags. Does the phone keep its own Wi-Fi as the default network while the app-only link is up? Is the internet still reachable on the default network (HTTP `generate_204`)? Is the AP gateway reachable through the app-only link? Is the internet blocked on the app-only link?
3. **Timing and link details:** time from request to `onAvailable`, time from release to teardown, the joined AP's frequency, band, channel, RSSI and Wi-Fi standard, and, optionally, whether the link survives 60 s with the app in the background.

There is no analytics and no telemetry. The only network traffic is the test requests: the AP gateway, and the neutral check URL (default `http://connectivitycheck.gstatic.com/generate_204`, the endpoint Android uses for its own captive-portal check; you can change it in the app). The app needs no location permission: CDM scans on the app's behalf. The passphrase is never written to the report.

## What AOSP and the docs say (why the steps look like this)

The public docs don't mention a CDM bypass for `WifiNetworkSpecifier`; it exists only in the AOSP source. So the app measures the behaviour instead of assuming it.

| Finding | Source |
|---|---|
| Before showing the dialog, the Wi-Fi stack checks, in order: (1) CDM, through `CompanionDeviceManager.isDeviceAssociatedForWifiConnection(pkg, bssid)`; (2) the app's remembered user approvals; (3) shell-approved apps. | `WifiNetworkFactory.isAccessPointApprovedForActiveRequest` ([main](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/main/service/java/com/android/server/wifi/WifiNetworkFactory.java)) |
| The BSSID passed to CDM is the **specifier's** BSSID. An SSID-only specifier has the all-zero BSSID (`MATCH_ALL_BSSID_PATTERN`), so **CDM only helps a request that pins the exact BSSID** (SSID literal + `setBssid`). Pattern requests never qualify. | same; [`WifiNetworkSpecifier.java`](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/main/framework/java/android/net/wifi/WifiNetworkSpecifier.java) |
| CDM approves when one of the app's associations `isLinkedTo(bssid)`, i.e. the association MAC equals the AP BSSID. Only holders of the privileged `COMPANION_APPROVE_WIFI_CONNECTIONS` permission skip the MAC match. | `CompanionDeviceManagerService.isDeviceAssociatedForWifiConnection` ([main](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/companion/java/com/android/server/companion/CompanionDeviceManagerService.java)) |
| A Wi-Fi association stores the chosen scan result's **BSSID** as the device MAC. `WifiDeviceFilter` matches with `namePattern.matcher(SSID).find()`, a substring search, so anchor the pattern (`^DTT-A800S-[0-9A-F]{4}$`). | [`BluetoothDeviceFilterUtils.java`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/companion/BluetoothDeviceFilterUtils.java), [`WifiDeviceFilter.java`](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/companion/WifiDeviceFilter.java) |
| History: Android 10 has no CDM check (only remembered approvals, single-AP requests only). Android 11–12 have CDM plus remembered approvals, both for SSID+BSSID requests only. **Android 13+** also lets an SSID-only request skip the dialog when the user once approved that SSID and security type for this app (WPA2/WPA3; open networks need an exact BSSID). | `WifiNetworkFactory` on the [android10](https://android.googlesource.com/platform/frameworks/opt/net/wifi/+/refs/heads/android10-release/service/java/com/android/server/wifi/WifiNetworkFactory.java), [android11](https://android.googlesource.com/platform/frameworks/opt/net/wifi/+/refs/heads/android11-release/service/java/com/android/server/wifi/WifiNetworkFactory.java), [android12](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/android12-release/service/java/com/android/server/wifi/WifiNetworkFactory.java) and [android13](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/android13-release/service/java/com/android/server/wifi/WifiNetworkFactory.java) release branches |
| A CDM bypass does **not** add the AP to the remembered approvals. A dialog approval does, and so does an SSID-level bypass. Remembered approvals persist, and are cleared when the app is uninstalled or the user forgets the network. A network the user disconnected from is temporarily blocked from bypass. | `WifiNetworkFactory` (`handleConnectToNetworkUserSelection`, `removeApp`, `isNetworkTemporarilyDisabledByUser`); [Wi-Fi bootstrap docs](https://developer.android.com/develop/connectivity/wifi/wifi-bootstrap) ("Bypassing user approval") |
| The request must come from a **foreground app or foreground service** (Android 10–17). | `WifiNetworkFactory.acceptRequest` |
| A specifier request must not ask for `NET_CAPABILITY_INTERNET`, and `setBand()` is rejected ("not yet supported"). | `WifiNetworkFactory.isRequestWithWifiNetworkSpecifierValid` |
| **STA+STA:** a local-only secondary STA is used only when `config_wifiMultiStaLocalOnlyConcurrencyEnabled` is set, the chip can create a second STA interface at that moment, and the app **targets API 31+**. Without STA+STA the link takes the primary STA: the phone leaves its Wi-Fi and the default network moves to mobile data. On an STA+STA phone where the second interface can't be created right then, the request **fails** rather than taking the primary STA, and remembered approvals are ignored (the dialog shows), but the CDM bypass still applies. | `ActiveModeWarden.canRequestMoreClientModeManagersInRole` and the fallback in `handleAdditionalClientModeManagerRequest` ([main](https://android.googlesource.com/platform/packages/modules/Wifi/+/refs/heads/main/service/java/com/android/server/wifi/ActiveModeWarden.java)); `revokeNormalBypass` in `WifiNetworkFactory` |
| CDM pairing needs Location services switched on. After pairing, the app may use `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND`, which matters for background triggers (UI-6). The spike doesn't test triggers. | [Companion device pairing docs](https://developer.android.com/develop/connectivity/bluetooth/companion-device-pairing) |
| API levels: `isStaConcurrencyForLocalOnlyConnectionsSupported` and `isMakeBeforeBreakWifiSwitchingSupported` 31; `isStaConcurrencyForMultiInternetSupported` 33; `isStaApConcurrencySupported` 30; `isDualBandSimultaneousSupported`, `addLocalOnlyConnectionFailureListener` and `getMaxNumberOfChannelsPerNetworkSpecifierRequest` 34; `CompanionDeviceManager.associate(…, Executor, …)` and `AssociationInfo` 33; `WifiDeviceFilter` 26; `WifiNetworkSpecifier` 29. | `platforms/android-36/data/api-versions.xml` in the Android SDK |

The Wi-Fi stack is a Mainline module (`com.google.android.wifi`), so its behaviour follows the module version as well as the Android release. OEMs can also change it. The report records the module version and the Play system update version.

### Expected results (AOSP), per step

| Step | Android 10 | Android 11–12 | Android 13+ |
|---|---|---|---|
| 2. SSID-only, not paired (you tap Cancel) | dialog | dialog | dialog |
| 4. SSID+BSSID after pairing | dialog | **no dialog** (CDM) | **no dialog** (CDM) |
| 5. Repeats after release | no dialog (remembered approval) once step 4 was approved | no dialog | no dialog |
| 6. SSID-only after pairing (you tap Connect) | dialog | dialog | dialog (CDM doesn't apply; nothing remembered yet) |
| 7. SSID-only again | dialog | dialog | **no dialog** (remembered SSID+security), unless the STA+STA revocation applies |

Any deviation from this table is a finding.

## Build

Requirements: Android SDK with platform `android-37.2` and build-tools `37.0.0`, any JDK to start the wrapper, and network access to Google Maven and Maven Central for the first build. The project pins the Gradle daemon to JDK 17 (AGP 9.5 requirement) in `gradle/gradle-daemon-jvm.properties`. Gradle uses any JDK 17 it finds on the machine.

```sh
cd spikes/connect
echo "sdk.dir=$HOME/Library/Android/sdk" > local.properties   # or export ANDROID_HOME
JAVA_HOME=$(/usr/libexec/java_home) ./gradlew :logic:selfTest assembleDebug
# → app/build/outputs/apk/debug/app-debug.apk
```

`JAVA_HOME=…` is only there because this machine's shell `JAVA_HOME` points to a missing Android Studio JBR. Any valid JDK works for the launcher.

## Test

`./gradlew :logic:selfTest` (also run by `./gradlew :logic:check`) runs 70 checks on the pure-Kotlin logic in `logic/`: SSID pattern matching with CDM's `find()` semantics, regex escaping, MAC/BSSID checks, passphrase rules, frequency → band/channel, JSON and text rendering, dialog verdicts, the summary, and the results-table row. It is a plain `main()` runner because JUnit is EPL-licensed and the repo allows only MIT, Apache or BSD dependencies.

The Android side (CDM, `ConnectivityManager`) can only be tested on a real phone: that is the point of the spike.

## Install

The owner installs it. Agents don't touch phones.

```sh
adb uninstall dtt.spike.connect          # always start clean, see below
adb install app/build/outputs/apk/debug/app-debug.apk
```

**Uninstall before every full run.** Uninstalling clears the app's CDM pairings and the Wi-Fi stack's remembered approvals for it. Without a clean start, steps 2, 6 and 7 measure leftovers. You can also use "Remove pairings" in step 3, but that doesn't clear remembered approvals.

## Run the test (about 5 minutes per phone)

Setup: a 5 GHz test AP that is **not** the network the phone is on, for example a second router, a travel router, or another phone's hotspot set to 5 GHz (channels 36–48 match the camera). Connect the phone to its normal Wi-Fi, turn on mobile data and turn on Location. For a fair STA+STA result, turn off the phone's own hotspot.

1. Open the app. Step 1 runs by itself. Check that "default network" shows `wifi … validated`.
2. Enter the test AP's SSID, security type and passphrase. The CDM pattern fills itself as an anchored exact match. For the camera it will be `^DTT-A800S-[0-9A-F]{4}$`.
3. Run steps **2 → 7 in order**, following each card's instruction. After each attempt, tap **"a dialog"** or **"no dialog"** to record what you saw. The app also infers it: a system dialog pauses the app, which shows up as `dialog?` or `none?` until you answer.
4. Optionally run step 8 (press Home while it says "holding", come back after about a minute).
5. Tap **Share** (or **Copy**) and send the report to the repo, e.g. save it as `spikes/connect/results/<phone>-<date>.txt`. The report is plain text with the full data as JSON at the end, and starts with a ready-made row for the table below.

If you approve step 2's dialog by mistake, uninstall, reinstall and start again.

## Record results

Paste the "Results table row" from each report. Column meanings:

- **STA+STA**: `isStaConcurrencyForLocalOnlyConnectionsSupported()` (`-` below API 31).
- **Dialog columns**: `dialog` or `none` confirmed by the owner; `?` means inferred only.
- **Kept own Wi-Fi**: the default network stayed the same Wi-Fi network for every connected attempt.
- **Internet on default**: `generate_204` through the default network returned 204 while the link was up.
- **Gateway via link**: any HTTP response from the AP gateway through the app-only link.
- **Connect ms**: median request → `onAvailable` time over attempts with no dialog.

| Phone | Android (API) | STA+STA | Baseline (SSID-only, unpaired) | CDM pair | Pinned 1st | Pinned repeats | SSID-only after pair (1st / 2nd) | Kept own Wi-Fi | Internet on default | Gateway via link | Connect ms (median) | AP band/ch | Background 60 s |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| _e.g. Google Pixel 8_ | _16 (36)_ | | | | | | | | | | | | |
| | | | | | | | | | | | | | |

Also note anything the table can't hold: OEM skin, Wi-Fi module version (in the report), whether the test AP was a phone hotspot, and any errors in the event log.

## Toolchain (latest stable, checked 18 Dec 2026)

Versions live in `gradle/libs.versions.toml`.

| Item | Version | Source checked |
|---|---|---|
| Gradle wrapper | 9.9.4 (distribution SHA-256 pinned; wrapper jar matches the published checksum) | <https://services.gradle.org/versions/current> |
| Android Gradle plugin | 9.5.3 (needs Gradle ≥ 9.6.0, JDK 17, API ≤ 37) | <https://dl.google.com/dl/android/maven2/com/android/tools/build/gradle/maven-metadata.xml>, <https://developer.android.com/build/releases/gradle-plugin> |
| Kotlin + Compose compiler plugin | 2.5.0 (AGP's built-in Kotlin resolves KGP 2.2.10 → 2.5.0) | <https://github.com/JetBrains/kotlin/releases> (v2.5.0, 2 Dec 2026), <https://repo.maven.apache.org/maven2/org/jetbrains/kotlin/kotlin-gradle-plugin/maven-metadata.xml> |
| Compose BOM | 2026.12.00 (Compose 1.13.1, Material 3 1.5.0; Compose 1.13 needs compileSdk ≥ 37.1) | <https://dl.google.com/dl/android/maven2/androidx/compose/compose-bom/maven-metadata.xml> |
| Material 3 | 1.5.0 (latest stable, from the BOM) | <https://dl.google.com/dl/android/maven2/androidx/compose/material3/material3/maven-metadata.xml> |
| activity-compose | 1.13.0 | <https://dl.google.com/dl/android/maven2/androidx/activity/activity-compose/maven-metadata.xml> |
| lifecycle (viewmodel-compose, runtime-compose) | 2.11.1 (2.12.0 is only at rc01) | <https://dl.google.com/dl/android/maven2/androidx/lifecycle/lifecycle-viewmodel-compose/maven-metadata.xml> |
| compileSdk / targetSdk / build-tools | 37.2 (android-37.2, newest stable base SDK, extension level 24) / 37 / 37.0.0 | `platforms/android-37.2/source.properties`; <https://dl.google.com/android/repository/repository2-3.xml> |
| minSdk | 29 (`WifiNetworkSpecifier`) | |
| JDK | 17 for the Gradle daemon (project-local `gradle/gradle-daemon-jvm.properties`) | AGP 9.5 compatibility table |

All runtime dependencies are Apache-2.0 (AndroidX, Kotlin stdlib, kotlinx-coroutines). No test framework is used.


## Layout

- `app/`: the Android app.
  - `MainActivity.kt`: Compose UI and share sheet.
  - `SpikeViewModel.kt`: CDM pairing, requests, checks, timing and the event log.
  - `Net.kt`: network descriptions and HTTP probes bound to a `Network`.
- `logic/`: pure Kotlin.
  - `Wifi.kt`: SSID patterns, band/channel, MAC and passphrase rules.
  - `Report.kt`: attempt model, verdicts, summary, results row.
  - `Json.kt`: JSON and text rendering.
  - `SelfTest.kt`: the self-tests.

## Limitations

- **Dialog detection is indirect.** "The activity was paused" catches system dialogs but also the notification shade or a phone call, so the owner's answer is the record.
- **Remembered approvals can't be read.** The app can't query the remembered approvals or the CDM decision. Steps 2, 6 and 7 and the clean-install rule are how the spike tells them apart.
- **Home Wi-Fi is not identified.** Without location permission the app can't read Wi-Fi SSIDs or BSSIDs. Identity is by `Network` handle, and the home Wi-Fi band comes from `WifiInfo` frequency where Android provides it.
- **Background triggers are not tested.** That includes car Bluetooth, Android Auto, foreground-service start from background and the Quick Settings tile. Step 8 only checks that an established link survives backgrounding.
- **One 5 GHz AP.** The real camera may behave differently (ssv6006 driver, DFS-free channels 36–48, the 2.4 GHz fallback with a possibly different BSSID). Repeat steps 3–5 against the camera once it runs `netd`.
