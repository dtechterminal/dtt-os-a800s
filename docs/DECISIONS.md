# Decision register

Status: **open** (proposed, waiting for the owner), **decided** (owner confirmed), **superseded**.

| # | Decision | Recommendation / outcome | Status |
|---|---|---|---|
| D1 | Name and repo | Local repo `~/dtt-os-a800s`, registered in Orca; private GitHub remote `dtechterminal/dtt-os-a800s` (created 18 Dec 2026). | decided |
| D2 | Recorder language | Rust, calling SigmaStar's C media libraries Approved 18 Dec 2026. | decided |
| D3 | camweb language | Rust only, no Go anywhere in the product (owner, 18 Dec 2026). camweb is rewritten in Rust and shares the `core/` crate (protocol types, HMAC, parsing) with the app. The Go version was deleted at parity on 18 Dec 2026; the last commit with it is `82f1a15`. Supersedes "keep Go for now". | decided |
| D4 | Slot rollback | Change only bootloader environment (boot command, boot counter) from Linux; never write the bootloader binary Approved 18 Dec 2026. | decided |
| D5 | Update delivery | Phone app and home Wi-Fi push signed releases; SD card as last resort Approved 18 Dec 2026. | decided |
| D6 | Kernel | Stock image for Phases 1–4; rebuilt from open 4.9.84 source (via OpenIPC) in Phase 5 Approved 18 Dec 2026. | decided |
| D7 | Home sync target | NAS (SMB), S3-compatible or own server | open |
| D8 | Agent rules | Agents never flash; the owner flashes by SD card or lab path | decided |
| D9 | No 70mai signing | Never reverse-engineer or reuse the 70mai app's signing or forge 70mai signatures; our app uses our API only | decided |
| D10 | Connection model | App-only Wi-Fi link (`WifiNetworkSpecifier`) + Companion Device Manager pairing + QR code (UI-12; was the 6-digit code); phone-side triggers; no Bluetooth | decided |
| D11 | Camera display budget | §7 rules in PLAN.md | decided |
| D12 | App stack | Android app in Kotlin with Jetpack Compose (Material 3 Expressive), because pairing (Companion Device Manager), the app-only Wi-Fi link, triggers, the Quick Settings tile, the widget and Android Auto (templated Car App Library) are platform APIs. Shared logic goes in a Rust core library `core/`: API client and HMAC signing, clip-name and GPS-log parsing, trips and G-force, Incident pack hash checks. Reused by camweb and any desktop viewer. No GPUI on Android (no official support; third-party `gpui-mobile` is early) or on the camera (no GPU). GPUI only for a possible desktop viewer. Decided 18 Dec 2026. | decided |
| D13 | Rust ↔ Kotlin bindings | UniFFI (generated Kotlin bindings; MPL-2.0, so it needs the owner's licence exception) vs hand-written JNI with the `jni` crate (MIT/Apache). Decision: UniFFI, with the owner's MPL-2.0 licence exception (the only one so far). It is only a build-time generator plus a small runtime crate, with file-level copyleft only. Approved 18 Dec 2026. | decided |
| D14 | Phase 0 recovery test | Run it ([PHASE0.md](PHASE0.md) step 8): reflash the installed build with `FORCEUPD.txt`, on DC power, only after the backup is verified in two places. The vendor update rewrites the boot chain and resets settings, but Phase 1 depends on knowing this path works on this unit. The alternative is to skip it and rely on the backup plus the programmer as the last resort. Approved 18 Dec 2026: the owner runs step 8 after step 4 passes. | decided |
| D15 | API v1 defaults | Open pairing window (superseded by UI-12: the hotspot never runs open), browser code + cookie, *Wi-Fi details* screen, `spake2` 0.4.0, `MK` type code, per-camera device key, rear live on 1080p until Phase 2 measures VENC room, Phase 1 clock in local time: [API.md §15](API.md). Q8 (GPS log) and Q10 (type codes) wait for Phase 0 data. Approved 18 Dec 2026. | decided |
| D16 | Distribution | GitHub releases only; never Google Play (owner, 18 Dec 2026). Play policy does not apply. In a real car, Android Auto runs Car App Library apps only when Android records them as installed from Play, so each user re-records the installer once (for example with UnknownAuto); the desktop head unit needs no such step. | decided |
| UI-1 | Colour | Follow the wallpaper; indigo #4355B9 fallback; recording red and heat amber fixed Approved 18 Dec 2026. | decided |
| UI-2 | Navigation | Hub with no tab bar (draft 3) vs four tabs (draft 2). Recommendation: hub Approved 18 Dec 2026. | decided |
| UI-3 | Pairing code vs QR | Code (prototype) Approved 18 Dec 2026. Superseded by UI-12 on 18 Dec 2026. | superseded |
| UI-4 | Camera display while driving | Speed and rear view by default; minimal mode as a setting Approved 18 Dec 2026. | decided |
| UI-5 | camweb look | Match the app, same tokens Approved 18 Dec 2026. | decided |
| UI-6 | Auto-connect default | Car Bluetooth and Android Auto on; driving detection off; tile and widget always Approved 18 Dec 2026. | decided |
| UI-7 | Android Auto camera view | Status, actions and alerts while driving; camera view parked-only once the video category is available; no live video in motion Approved 18 Dec 2026. Superseded by UI-11 on 18 Dec 2026. | superseded |
| UI-8 | First-release features | Incident pack, Mark this moment, Not an event Approved 18 Dec 2026. | decided |
| UI-9 | Theme | Dark by default Approved 18 Dec 2026. | decided |
| UI-10 | Home picture | Hardware-JPEG still refreshed every 2–5 s; live video only on tap or sustained view; stops when the sheet is raised or the app is backgrounded Approved 18 Dec 2026. | decided |
| UI-11 | Android Auto rear view while driving | The owner uses the car screen as a rear-view display: the camera view runs while driving, rear camera by default, with no parked-only gate (owner, 18 Dec 2026; replaces UI-7). Two variants are being built and compared in the desktop head unit: (A) rear stills as album art in Android Auto's media card, beside Maps; (B) live video on the Car App Library map surface (POI or weather category) beside Maps. The camera's own screen already shows the rear view while driving (UI-4). | decided |
| UI-12 | Pairing | QR code on the camera display, scanned in the app, carrying the hotspot SSID, BSSID and per-camera passphrase, a one-time 128-bit pairing secret and the `camera_id`. The SPAKE2 exchange stays, with the secret as its password. The camera then asks for a button press to approve the named phone. Fallback: the 6-digit code with the passphrase shown as text. The hotspot never runs open, which drops API.md §3.1 option A. Until `shell` exists (Phase 1), `camweb -ctl pair-open` prints the QR code in the terminal. Requested by the owner 18 Dec 2026; replaces UI-3. Other native options checked and rejected: standard `WIFI:` QR, Wi-Fi Easy Connect (DPP), WPS, Wi-Fi Aware, Bluetooth and NFC (none on the camera). USB-cable pairing is a possible later option. | decided |
| D17 | Security additions | Adopted (owner, 18 Dec 2026), see PLAN §11. Each item states its phase there. Encrypted recordings are opt-in (off by default) and wait for the Phase 0 CPU measurement. | decided |
