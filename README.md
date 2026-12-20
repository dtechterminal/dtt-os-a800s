# DTT OS for the 70mai A800S

Our own firmware and companion app for the 70mai A800S dash cam (A800S-1 with the rear camera): everything above the bootloader is ours, with no 70mai account, no cloud and no telemetry. The plan is [docs/PLAN.md](docs/PLAN.md), the decision register is [docs/DECISIONS.md](docs/DECISIONS.md), and shared identifiers are in [docs/CONTRACTS.md](docs/CONTRACTS.md).

DTT OS is an independent project. It is not made, endorsed or supported by 70mai or SigmaStar. "70mai" and "A800S" are their owners' trademarks and are used here only to say which camera DTT OS runs on. This repository holds no 70mai firmware images, binaries, logos or artwork; the first install is built from the camera owner's own 70mai firmware file.

| Dir | Plan section | What | Status |
|---|---|---|---|
| `camweb/` | §5 | Local API and web UI, served by the camera (Rust, static ARMv7 musl binary, D3). Talks to the stock recorder today; to `recorderd` from Phase 2. | Ported from Go at parity (199 endpoint checks and live fMP4 byte-identical, also on emulated ARMv7); v1 API on `dtt-core` (pairing, signed requests, events socket; Phase 2 features reported absent); 40 tests. Not yet run on real hardware. |
| `design/` | §7 | UI design: the Claude Design canvas (link and working copies) and the first draft. | Draft 3 under review. |
| `docs/research/` | §2 | What the stock firmware does, with evidence: hardware, recovery, heat limits, radios. | Current for firmware 2.2.31ww. |
| `core/` | §5, D12 | Shared Rust library (`dtt-core`): v1 signing and verification, SPAKE2 pairing, media names, events, Incident packs, a blocking API client, Kotlin bindings (UniFFI) and Android builds. | 41 tests incl. every contract vector. |
| `app/` | §6, §7, D12 | Android app (Kotlin, Compose, Material 3 Expressive): Draft 3 screens, connection layer (CDM, pinned-BSSID Wi-Fi, foreground service, tile, widget), Android Auto session; real camera via `dtt-core`, simulated camera for development. | 67 tests, lint clean. Not yet run on a phone. |
| `spikes/connect/` | §6, §10 | Throwaway Android app that checks two things on the owner's phones: whether pairing lets later connections skip the prompt (CDM), and whether the phone can stay on its own Wi-Fi at the same time (STA+STA). | Builds (latest stable toolchain, 70 logic checks pass). Not yet run on a phone. |
| `docs/PHASE0.md`, `tools/phase0/` | §9, §10 | Phase 0 checklist for the owner. A read-only collection script for the camera (backup, system facts, budget sampling; refuses to run if it contains a flash-writing command) and a computer-side helper to verify the backup and summarise the samples. | Host tools in Rust (`phase0-host`); 17 tests pass against a fake camera (sh, dash, busybox 1.36). Not yet run on the camera (busybox 1.20). |
| `shell/` | §5, UI-12 | Camera display UI on the 896×512 screen: driving view with rear picture, menus, QR pairing and approval, paired phones, alerts. Simulator writes PNGs. | 35 tests; static ARMv7 build 1.6 MB, peak heap about 2.7 MB. Key codes, display format and backlight wait for Phase 0. |
| `powerd/` | §5, D18 | Temperatures, battery, ACC and parking, heat steps, watchdog, clean shutdown with a handshake to other services; state on `/tmp/powerd.sock`. Never turns the rear camera off. | 20 tests; static ARMv7 build 0.5 MB. Power-chip sysfs paths wait for Phase 0 (`powerd probe`). |
| `netd/` | §5, §11 | Network daemon: hotspot (WPA2 CCMP, WPA3 where supported, never open), home Wi-Fi, mDNS `dashcam.local`, S1 firewall rules; JSON-lines socket for camweb. Includes the Phase 1 stopgap for 350d (off unless `dtt-net/ENABLE`). | 55 tests (also on emulated ARMv7); static ARMv7 build 0.6 MB; firewall rules load in real iptables. Needs Phase 0 network facts. |
| `recorderd/` | §5, D18, S11 | Recorder: power-safe fragmented MP4, loop storage, events, Incident hashing, hash-chained activity log; `/tmp/recorderd.sock` for camweb (framed) and shell (lines); powerd shutdown handshake. Never turns the rear camera off. | 28 tests, including a power cut at every offset class; static ARMv7 build 1.07 MB. Simulated hardware only: the SigmaStar backend waits for SDK headers. |
| `updater/`, `supervisor/`, `os/` | §4, §5, §8, S13 | Signed A/B updates (Ed25519, anti-rollback counter, zstd deltas, refuses the boot chain in code); `dtt-supervisor` under busybox init; Buildroot 2026.11 image with no telnet, SSH or flash tools. CI workflows and `deny.toml`. | 52 tests; image builds (slot 6.65 MiB with netd). Partition layout waits for Phase 0. |
| `tools/testkit/` | §9, §11 | Camera test kit for the owner: camweb (real mode, no settings or actions, voice) and the netd stopgap (off) run from the SD card on stock + 350d, writing no flash; plus the Phase 1 slot image, marked not for flashing until Phase 0 passes. Output in `out/camera-test-kit/` (git-ignored). | Built; smoke test passes under the camera's own busybox 1.20.2 and 350d autorun hook (emulated ARMv7). Not yet run on the camera. |
| `tools/firmware/` | §2 | `fwtool` (Rust): firmware split and ARM disassembly helpers used for the research. | Working; output matches the former Python scripts on real images. |



Rules for everyone working here:
- Never write the boot chain (IPL, IPL_CUST, UBOOT, CIS). It holds the SD-card recovery.
- Agents never flash a camera. The owner flashes, by SD card or the lab path.
- Never commit 70mai firmware images or extracted vendor files (`.gitignore` blocks the usual names).
- Do not reverse-engineer or reuse the official 70mai app's signing (BanyacKey native library) or forge 70mai API or device signatures. Our app talks only to our own API.
- Each component lives in its own top-level directory with a README stating status, how to build, how to test, and the evidence.
- Licences: MIT, Apache or BSD dependencies only, unless the owner approves otherwise. Approved exceptions: UniFFI (MPL-2.0, D13).
