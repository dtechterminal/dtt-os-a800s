# DTT OS for the 70mai A800S: plan

Draft, 18 Dec 2026. Decisions referenced as D-n and UI-n are in [DECISIONS.md](DECISIONS.md).

## §1 Goal

Replace everything on the camera above the bootloader with our own system: no telemetry, no 70mai code in the end state, an open local API, and a Material 3 Expressive Android app. The vendor boot chain stays as the safety net, as in DTT OS for the Acer M3.

## §2 Hardware (from firmware 2.2.31ww; see research/a800s-firmware.md)

| Part | What | Notes |
|---|---|---|
| SoC | SigmaStar SSC8629G, Infinity6E family, ARMv7 hard-float | No radio on the SoC. Linux 4.9.84 vendor kernel. ~512 MB RAM, about 128 MB for Linux, the rest reserved for media. |
| Front camera | Sony IMX415 (4K), MIPI | Image tuning files in `/bootconfig/iqfile`. |
| Rear camera | Analog HD (AHD) camera through a Techpoint TP9950/TP9951 decoder on a second MIPI input | 1080p25/30 or 720p25. |
| Wi-Fi | iComm SSV6006 family over SDIO, closed driver `ssv6x5x.ko` | 2.4 GHz and 5 GHz. FCC grant 2AOK9-A800S: 2412–2462 MHz and 5180–5240 MHz only. |
| Bluetooth | None | No Bluetooth software in the firmware, the 70mai app returns `supportBLE() = false` for this model, and the FCC grant lists no Bluetooth band. |
| Power | Injoinic IP6303 charger/PMU with battery thermistor, watchdog, ACC (ignition) detection | Driver `ip6303_battery.ko` (70mai). |
| Other | G-sensor (`comGsnr.ko`), gyro, ADC buttons, GPS NMEA on `/dev/ttyS3`, mic and speaker, hardware JPEG encoder | |
| Display | 896×512 frame buffer overlay (`/dev/fb0`, double-buffered, ARGB8888/4444/1555) blended over a hardware video layer | No 2D accelerator in use. The UI is drawn by the CPU. |
| Flash | SPI NAND | KERNEL and RECOVERY partitions; two UBOOT and two IPL_CUST copies; one IPL. |

## §3 Keep versus replace

| Keep for now (closed binaries) | Ours |
|---|---|
| IPL, IPL_CUST, UBOOT, CIS: never written | Init and service supervision |
| Stock kernel image until D6 | `recorderd`: front and rear capture, power-safe clips, GPS, G-sensor, parking |
| SigmaStar MI media modules and libraries, VENC firmware | `camweb`: API, live view, files, settings |
| IMX415/TP9950 sensor drivers and IQ files | `netd`, `shell`, `powerd`, `updater` |
| `ssv6x5x` Wi-Fi driver | The Android app |
| 70mai kernel modules (`apk_misc`, `ip6303_battery`, `comGsnr`, `adc-keys`) until Phase 5 | |

## §4 Storage layout (to confirm in Phase 0)

| Flash area | Stock | Ours |
|---|---|---|
| KERNEL / RECOVERY | Kernel plus a copy | Slot A / Slot B, each a kernel with our initramfs |
| rootfs (ramfs initrd) | Stock OS | Unused or a third fallback |
| customer (squashfs) | 70mai apps, audio, UI | Read-only system: our components, assets, SigmaStar libraries |
| UBI `edog` + `miservice` | Speed-camera data, settings | one volume `dtt`: `/pkg` (component updates) and `/data` (settings, keys, logs) |
| MISC (littlefs) | Boot logo and scripts (rewritten by every SD update) | Ours or unused |
| KEY_CUST | Probably per-unit factory data (never written by an SD update) | Read-only |

Predicted from the 350d 2.2.31ww image, to confirm in Phase 0 ([PHASE0.md](PHASE0.md) step 5):
- 13 partitions on 128 MiB SPI NAND. CIS is hidden from Linux.
- KERNEL and RECOVERY are 4 MiB each, but `bootcmd` reads only 2.25 MiB of the kernel and 7.5 MiB of rootfs. A larger slot image needs an env change (D4).
- RECOVERY is booted only when KERNEL fails its image check, and both use the same rootfs, so it is not an independent slot B yet.

## §5 Components

- `recorderd` (Rust): IMX415 → ISP → H.265 4K plus a low-resolution stream; TP9950 → H.265 1080p, recorded whenever the front is (never turned off on its own, D18); audio; GPS; G-sensor and PMU events; power-safe fragmented clips; hardware JPEG thumbnail per clip; live stream source.
- `camweb` (Rust, D3): API ([API.md](API.md)), live video as fMP4 over a streaming HTTP response, events over one WebSocket, files, settings, updates. The only network surface.
- `netd`: camera hotspot (5 GHz, channels 36–48, WPA2-PSK (WPA3 dropped with OpenSSL, owner 19 Dec 2026), per-camera passphrase, no internet route advertised), home Wi-Fi client, mDNS `dashcam.local`, home sync.
- `shell`: the camera display (§7 rules).
- `powerd`: temperatures, battery, ignition, watchdog, heat steps, clean shutdown.
- `core` (Rust library, D12): API client and HMAC signing, clip-name and GPS-log parsing, trips and G-force, Incident pack hash checks. Used by camweb on the camera, by the Android app (Kotlin bindings, D13) and by any desktop viewer.
- `app` (Kotlin, Jetpack Compose, Material 3 Expressive, D12): the Android app, Quick Settings tile, widget and Android Auto.
- `updater`: the DTT OS updater design (Ed25519-signed manifest, counter, zstd deltas, restart scopes), delivered by the phone or home Wi-Fi; SD card as the last resort.

## §6 Connection model

- No Bluetooth on the camera, so the phone decides when to connect.
- The app requests the camera's hotspot with `WifiNetworkSpecifier` (app-only link). The phone keeps its internet; on phones with STA+STA concurrency it also stays on its own Wi-Fi.
- Pairing once: Companion Device Manager association, then a QR code shown on the camera display and scanned in the app, approved with a camera button press (UI-12; the 6-digit code is the fallback). The association lets later connection requests skip the prompt. To be verified on the owner's phones before Phase 1 (spike).
- Triggers: car Bluetooth or Android Auto connecting, driving detection, Quick Settings tile, home-screen widget (UI-6). A trigger starts the foreground service from the background, which Android 12+ allows only with an exemption; ours is the CDM association. Without it Android refuses (seen in a car), so the app then shows a "Tap to connect" notification.
- At home the camera joins home Wi-Fi itself and syncs events to the owner's own server.
- Conditions found in AOSP source (not yet tested on a phone; see [spikes/connect/README.md](../spikes/connect/README.md)):
  - The association skips the prompt only for a request that names the SSID and the exact BSSID recorded at pairing. So the hotspot BSSID must stay fixed (no MAC randomisation, same BSSID on the 2.4 GHz fallback).
  - There is no association check on Android 10.
  - Requests are accepted only from a foreground app or foreground service, so the triggers need a foreground service.
  - STA+STA needs the phone's support flag, a free second interface and targetSdk ≥ 31. Otherwise the app-only link replaces the phone's own Wi-Fi, or the request fails.
  - The CDM SSID filter matches anywhere in the name, so it must be anchored: `^DTT-A800S-[0-9A-F]{4}$`.

## §7 UI and performance rules

Design: Claude Design canvas linked from [design/README.md](../design/README.md).

Camera display (`shell`):
1. Video stays on the hardware video layer; the UI never draws video.
2. Redraw only on change; clock and speed once a second; static REC dot.
3. No gradients, blur or full-screen transparency over video; solid pills.
4. Icons and glyphs pre-rendered at build time; tiny-skia only for menu screens.
5. ARGB4444 where it looks right.
6. No animation beyond an instant change or one short slide.
7. Screen off after a timeout while driving.

What the app asks of the camera:
- Live view uses the existing low-resolution stream, repackaged, never re-encoded; at most 2 viewers; stops in the background.
- Home shows a hardware-JPEG still refreshed every 2–5 s; live video starts on tap or when the picture stays in view, and stops when the sheet is raised or the app is backgrounded.
- Thumbnails come from the hardware JPEG encoder, written at clip start.
- Status is pushed on change over one connection; no polling.
- Downloads at low I/O priority; recording always wins; pause when SD write latency rises.
- Trips, maps and G-force graphs are computed on the phone from raw logs.
- Clip signing (Incident pack) only for event and marked clips, hashed per fragment as written.
- Request authentication by HMAC; ChaCha20 if TLS is added (no AES instructions assumed on these cores).

Budgets (first targets, measured in Phase 0): our services under 15% CPU while recording 4K + 1080p with the screen on; `shell` under 8 MB, `camweb` under 30 MB, all ours under 64 MB.

## §8 Recovery

- The bootloader checks the SD card for `FW_DR2800.bin` at boot and flashes it if newer, or if `FORCEUPD.txt` is present, only on DC power.
- Our images never include IPL, IPL_CUST, UBOOT or CIS, so this path always survives.
- Found in the 350d image (to confirm; see [PHASE0.md](PHASE0.md)):
  - The vendor `FW_DR2800.bin` update itself rewrites CIS, IPL, IPL_CUST and UBOOT, saves the env and erases UBI (settings reset). So the recovery path writes the boot chain, and a power cut in its first seconds is the one failure it cannot repair.
  - U-Boot checks a plain MD5 trailer and compares PackTime (`FORCEUPD.txt` overrides).
  - Whether U-Boot accepts an image without the boot-chain sections is unknown. Phase 1 must test it before relying on it.
  - A button force update also exists (Power + Right, per the 350d README).
- `Apk_USB_Serial.txt` on the SD card sets the boot flag `fa=usbse`, which was thought to enable a USB serial console. Nothing in the Linux userland reads it, and the UI checks the command line for a factory mode, so a factory mode is more likely (optional test: PHASE0.md step 9). Ours will make a serial console the default.
- Last resort: clip and programmer on the SPI NAND.

## §9 Phases

| Phase | Result | Main risk |
|---|---|---|
| 0. Groundwork | Full flash backup, partition sizes, SD recovery tested on purpose, measured CPU/RAM/SD budgets | Backup and measurements are read-only. The recovery test reflashes with the vendor path, boot chain included (D14) |
| 1. Our OS | Buildroot userland on the stock kernel; stock `cardv` still records; our Wi-Fi, init, camweb, signed updates; telnet and shared SSH keys gone | Low: SD recovery |
| 2. `recorderd` | Replaces `cardv`: front and rear, power-safe clips, GPS, G-sensor, parking | High |
| 3. `shell` + `powerd` | Camera display, heat steps, ignition-based parking | Medium |
| 4. Android app | Material 3 Expressive app on the open API (can start alongside Phase 1) | Low |
| 5. Clean-up | Kernel from source, 70mai modules replaced, v2 features | Medium |

## §10 Next actions

1. ~~Apply review changes to the design canvas~~ done 18 Dec 2026 (canvas version `1797536476-c40f`).
2. Connection spike app: built 18 Dec 2026 in [spikes/connect/](../spikes/connect/) (not yet run). Owner: install it on each phone and run it against any 5 GHz access point, then fill in the results table in its README.
3. Phase 0 checklist for the owner's camera: written 18 Dec 2026 as [PHASE0.md](PHASE0.md), with read-only scripts in [tools/phase0/](../tools/phase0/README.md) (not yet run on the camera). Owner: steps 1–7, then decide D14 before step 8.
4. Camera test kit: built 18 Dec 2026 by [tools/testkit/](../tools/testkit/README.md) into `out/camera-test-kit/` (not yet run). camweb and the netd stopgap (off) run from the SD card on stock + 350d and write no flash; the Phase 1 slot image is included for size only, not for flashing until Phase 0 passes. Owner: try it as its README says, one card at a time with the Phase 0 card.

## §11 Security additions (D17)

Already in the design: a random per-camera hotspot passphrase, HMAC-signed requests with replay protection, per-phone revocation and *Forget all* with a passphrase rotation, signed Incident packs, signed updates with an anti-rollback counter, telnet and shared SSH keys removed in Phase 1, and app backups off.

| # | Threat | Addition | Phase |
|---|---|---|---|
| S1 | Someone on the hotspot | Only camweb's port is reachable: stock services (live555 RTSP on 554, vendor CGI) blocked by firewall, or bound to loopback. On stock firmware, as far as Phase 0 shows the kernel allows | 1 (stopgap on stock firmware if possible). The stock images ship no netfilter tools or modules, so a stock-firmware firewall needs Phase 0 to find netfilter built into the kernel; otherwise Phase 2. Rules built in `netd` |
| S2 | Someone on the hotspot | Replace the stock hotspot passphrase (`12345678`) with the per-camera one | 1. Stopgap built for 350d (`netd/stopgap`, off unless `dtt-net/ENABLE`): writes a per-camera passphrase to the 350d `config.txt` |
| S3 | Someone on the hotspot | CCMP only (stock 5 GHz allows TKIP), protected management frames where the SSV6006 driver supports them. WPA2-PSK only: WPA3-SAE needed OpenSSL, a quarter of the slot, and the driver never offered it, so the owner dropped it (19 Dec 2026; CAMERA-ISSUES S9) | 1 (`netd`, CCMP only); 2 (WPA3) |
| S4 | Someone on the hotspot | Pairing by QR code and camera button (UI-12); the hotspot never runs open. Built in core, camweb and the app (API 1.1: `DTT1:` + Base45 QR, check code, camera approval); not yet run on hardware. | 1 |
| S5 | Someone on the hotspot | Back-off after repeated bad signatures per source address. Built in camweb: per source address, 10 bad signatures in 60 s block it for 30 s, doubling to 15 min; at most 256 sources tracked. | 1 (camweb) |
| S6 | Camera or SD card stolen | Keys in `/data` on the UBI `dtt` volume, never on the FAT card | 1 |
| S7 | Camera or SD card stolen | Optional encrypted recordings (ChaCha20, no AES instructions), off by default; cost measured first | 2 |
| S8 | Camera or SD card stolen | No secure boot is possible (stock U-Boot checks only an MD5 trailer and is never rewritten): physical access means full control. Documented, not hidden | — |
| S9 | Phone lost | *Paired phones* screen (list, revoke, *Forget all*); biometric or device credential for format, factory reset, delete, revoke and settings. Viewing stays possible on a locked phone (Android Auto). Built in the app (androidx.biometric; a 60 s grace after a successful check); not yet run on a phone. | 4 |
| S10 | Phone lost | 10-second Wi-Fi-button hold as *Forget all* on the camera. Built in `shell` behind the `forget_all_hold` setting, off by default; waiting for the owner to name the physical button | 3 |
| S11 | Evidence disputes | Hash-chained activity log (deletes, formats, settings changes); GPS time beside the camera clock in Incident packs; locked clips need the phone credential plus a camera button press to delete | 2–3 |
| S12 | Privacy | GPS-log retention setting; strip location from exported clips; microphone indicator on the camera display | 2–4 |
| S13 | Supply chain | ~~Update-signing and APK-signing keys kept offline (hardware key), never in CI secrets~~ superseded by DECISIONS D22 (20 Dec 2026): both are signed in the release workflow from GitHub secrets, offline signing documented as the alternative; `cargo-deny` and `cargo-audit` in CI; build provenance on GitHub releases; reproducible builds | 1 |
| S14 | Hardening | Fuzz the HTTP and pairing parsers; services run as non-root users with only the capabilities they need; the app's artwork provider refuses unidentified callers. The artwork-provider check is built; fuzzing is still open. Non-root services are set up in `supervisor` (Phase 1 keeps cardv and zkgui as root). | 1–2 |
