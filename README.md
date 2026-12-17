# DTT OS for the 70mai A800S

Our own firmware and companion app for the 70mai A800S dash cam (A800S-1 with the rear camera): everything above the bootloader is ours, with no 70mai account, no cloud and no telemetry. The plan is [docs/PLAN.md](docs/PLAN.md), the decision register is [docs/DECISIONS.md](docs/DECISIONS.md), and shared identifiers are in [docs/CONTRACTS.md](docs/CONTRACTS.md).

| Dir | Plan section | What | Status |
|---|---|---|---|
| `camweb/` | §5 | Local API and web UI, served by the camera (Go, static ARM binary). Talks to the stock recorder today; to `recorderd` from Phase 2. | Works against a mock camera and an ARM test harness. Not yet run on real hardware. |
| `design/` | §7 | UI design: the Claude Design canvas (link and working copies) and the first draft. | Draft 3 under review. |
| `docs/research/` | §2 | What the stock firmware does, with evidence: hardware, recovery, heat limits, radios. | Current for firmware 2.2.31ww. |
| `tools/firmware/` | §2 | Firmware split and ARM disassembly helpers used for the research. | Working. |

Planned components (not started): `recorderd/` (Rust recorder), `netd/`, `shell/` (camera display), `powerd/`, `updater/`, `app/` (Android, Jetpack Compose, Material 3 Expressive).

Rules for everyone working here:
- Never write the boot chain (IPL, IPL_CUST, UBOOT, CIS). It holds the SD-card recovery.
- Agents never flash a camera. The owner flashes, by SD card or the lab path.
- Never commit 70mai firmware images or extracted vendor files (`.gitignore` blocks the usual names).
- Do not reverse-engineer or reuse the official 70mai app's signing (BanyacKey native library) or forge 70mai API or device signatures. Our app talks only to our own API.
- Each component lives in its own top-level directory with a README stating status, how to build, how to test, and the evidence.
- Licences: MIT, Apache or BSD dependencies only, unless the owner approves otherwise.
