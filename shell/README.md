# shell: the camera display

The display UI of DTT OS for the 70mai A800S (PLAN §5, §7; Phase 3): the driving overlay, the
menus, pairing (UI-12), paired phones, and alerts. Rust, one thread, a static ARMv7 musl binary.

Status (18 Dec 2026): built and tested in simulation only. Never run on a camera. Every screen
renders in the simulator (screenshots below); hardware details marked "Phase 0" are guesses until
the Phase 0 checklist confirms them.

## Build and test

```sh
cargo test -p shell                       # 35 tests
cargo clippy -p shell --all-targets -- -D warnings
sh shell/build.sh                         # camera binary: shell/dist/shell (ARMv7, static, ~1.6 MB)
cargo run -p shell --bin shell-sim -- shell/sim/screens.script OUTDIR   # every screen as PNG
cargo run --release -p shell --no-default-features -- bench 600         # redraws and memory
```

On the camera: `shell run` (defaults below), `shell probe-keys` (prints evdev key codes while
the owner presses each button: the Phase 0 probe for the key map).

## What it shows

| Screen | Content | Keys (left to right) |
|---|---|---|
| Driving, full (UI-4 default) | REC pill with a static red dot and the recording time; resolution pill (`4K · 1080p`); microphone indicator (S12); GPS, Wi-Fi, temperature pills; one banner (SD fault, rear camera fault, heat step, toast); speed box; 4 px frame around the rear picture-in-picture | Photo · Lock (mark this moment, UI-8) · Mic on/off · Menu |
| Driving, minimal (UI-4 setting) | REC pill, microphone indicator, banner, speed. No rear window. Soft-key labels only for 5 s after a key press; that first press only shows them | same |
| Menu | 4×2 tiles: Recording, Parking, Wi-Fi, Pair phone, Storage, Display, Power, About | Left · Right · OK · Back |
| Pages | Lists. Recording (mic toggle; cameras read-only), Parking (powerd settings), Wi-Fi (network, *Wi-Fi details*, *Sign in a browser*), Pair phone (pair, paired phones, *Forget all*), Storage (read-only), Display (driving view, screen-off timeout, speed unit, S10 hold), Power (source, battery, heat, temperatures), About | Up · Down · OK · Back |
| Pairing (UI-12) | QR code from the display file, SSID, countdown, attempts left. *Code* shows the 6-digit fallback code and the hotspot passphrase | Code/QR code · – · – · Cancel |
| Approval (UI-12) | "Pair “<client_name>”?" with the check code; the name is untrusted and sanitised (Latin-1 only, no control or direction-override characters, 32 characters) | Deny · – · – · Approve |
| Results | Paired, Not paired, Approval timed out, Pairing closed (4 s, or OK) | OK |
| Paired phones | Clients from `clients`, then *Forget all*; Remove asks first | Up · Down · Remove · Back |
| Sign in a browser, *Wi-Fi details* | Browser code with countdown; SSID and passphrase | Cancel / Back |
| Alerts | Switching off: power lost, too hot (`CamOverheat`), parking time over, battery low | none |

Design: the Claude Design boards `CamRecording`, `CamMenu`, `CamPair`, `CamHeat`, `CamOverheat`
at 2× (896×512), with their tokens: pills `#121318`, tiles `#292a2f`, text `#e4e1e9`, selection
`#bac3ff`/`#08218a` (UI-1 indigo fallback), recording red `#e5484d`, heat amber `#ffdcbd`/`#4a2800`.
Differences from the canvas: the menu has *Display* and *Power* instead of *Time* and *Sound*
(time comes from the phone or GPS; the camera has no sound settings yet), the pairing screen is
the UI-12 QR layout (the canvas still shows the code layout of UI-3), and the heat banner names
what was lowered, never the rear camera (D18).

Screenshots (ARGB4444, over a drawn stand-in for the video layer), in [`screens/`](screens/):
driving, hot, no SD card, rear fault with mic off, minimal, S10 hold, menu, Parking page, pairing
QR and code, approval, paired phones, overheat. The full set of 39 is produced by the script.

## How PLAN §7 is met

1. **Video stays on the video layer.** The overlay is transparent where video shows; the shell
   asks recorderd for the layout (`video front+rear`, `video front`, `video off`) and only draws
   the frame around the rear window. Menus are opaque and switch the video layer off.
2. **Redraw only on change; clock and speed once a second; static REC dot.** Screens are lists of
   widgets; the compositor redraws only widgets that changed (multiset diff, damage rectangles
   merged) and sends only those rectangles to the frame buffer. Speed and the recording time are
   sampled once a second, however often GPS updates arrive.
3. **No gradients, blur or full-screen transparency over video; solid pills.** The drawing code
   has no gradient or blur. Pills are opaque; alpha appears only on anti-aliased edges.
4. **Glyphs and icons pre-rendered at build time; tiny-skia only for menus.** `build.rs`
   rasterises Roboto and Material Symbols into 8-bit coverage bitmaps (728 KB in the binary). The
   driving overlay uses only the built-in blitter; tiny-skia draws the rounded tiles and rows of
   menu screens, which are redrawn whole when anything on them changes.
5. **ARGB4444.** Default format; `--format argb8888|argb1555` switch. 4444 keeps 16 alpha levels
   for text edges and the palette survives (dark grey `#121318` becomes `#111111`, losing its blue
   tint). 1555 loses anti-aliasing.
6. **No animation.** Every change is instant.
7. **Screen off after a timeout while driving.** *Display → Screen off* (Never, 30 s, 1, 3, 10 min);
   also off in parking mode (30 s after a key press), and the power key toggles it. The first
   press on a dark screen only wakes it. New warnings, pairing, approvals and shutdowns wake it.

## Interfaces

Everything outside the process is behind two traits, `Display` (frame buffer) and `Ctl`
(commands), plus the status feeds; the simulator implements them in memory.

| What | Path | Direction | Contract |
|---|---|---|---|
| Frame buffer | `/dev/fb0` | write | 896×512, two pages by panning (`FBIOPAN_DISPLAY`), `FBIOBLANK` for screen off |
| Keys | `/dev/input/eventN` named `adc-keys` | read | `EV_KEY` press/release; repeats ignored; key map in settings |
| camweb display file | `/tmp/camweb-display.json` | read (checked every 250 ms) | `pairing.state`, `qr`, `code`, `code_expires_in_s`, `attempts_left`, `ssid_suffix`, `approval {state, client_name, check_code}`, `web_login`, `ssid`, `uptime_ms` |
| camweb control | `/tmp/camweb.ctl` | commands | `pair-open`, `pair-close`, `pair-approve`, `pair-deny`, `login-open`, `login-close`, `clients`, `revoke <kid>`, `forget-all`; **proposed** `wifi-details` → `{"ok":true,"ssid":…,"passphrase":…}` |
| powerd | `/tmp/powerd.sock` | `subscribe`; `settings`, `set <id> <json>` | `thermal` and `power` sections and events (powerd/README.md) |
| recorderd (**proposed**) | `/tmp/recorderd.sock` | `subscribe`; `photo`, `mark`, `mic on\|off`, `video front+rear\|front\|off` | `recording`, `cameras`, `sd`, `gps` sections; `gsensor`, `moment_marked`, `clip_saved` events |
| netd (**proposed**) | `/tmp/netd.sock` | `subscribe` | `wifi` section |
| Settings | `/data/shell.json` | read/write (atomic) | below |

Status feeds use the local service protocol in CONTRACTS.md: `subscribe`, then
`{"type":"snapshot"|"state","data":{<API §5.2 sections>}}` and `{"type":"event","data":{…}}`
lines. When a feed closes, its sections are forgotten, so the screen never shows a stale REC.
With no recorder feed the REC pill says *Not recording* in red.

Settings (`/data/shell.json`): `driving_view` (`full`/`minimal`), `screen_off_s`, `speed_unit`
(`kmh`/`mph`), `forget_all_hold` (S10, **false**), `forget_all_key` (`k3`), `keymap`
(`[[code, "k1"], …]`), `backlight` (path of a `brightness` file for `screen_dim`, none by default).

## S10: hold to forget all

The gesture is implemented and **off by default** (`forget_all_hold: false`; *Display → Hold key
10 s: forget all*). When on, holding `forget_all_key` on the driving screen shows "Keep holding to
forget all phones: N" from the third second and sends `forget-all` at 10 s; releasing earlier does
nothing (and does not toggle the microphone). Which physical button S10 calls "the Wi-Fi button"
is not known: the A800S has four keys under the screen and a power key. `k3` is a placeholder.

## Phase 0 items

| Item | Assumed | Probe |
|---|---|---|
| Key codes of the 4 keys and power | 59–62 and 116 (stock `libzkgui.so` injects 60 and 139 into `adc-keys/virtual_input`) | `shell probe-keys` |
| `FBIOPUT_VSCREENINFO` accepts 4444 and a 1024-line virtual height | yes; falls back to one page | `shell run` log, or `fbset` |
| Overlay alpha | straight (not premultiplied) per-pixel alpha | look at the screen |
| Panel off | `FBIOBLANK` | look at the screen |
| Backlight for `screen_dim` | unknown | `ls /sys/class/backlight /sys/class/pwm` |
| Input device name | `adc-keys` (driver registers `adc-keys/input0`) | `cat /proc/bus/input/devices` |

## Measurements (simulation, 18 Dec 2026)

`shell bench 600`: a 10-minute drive with GPS at 5 Hz, recording, a heat-step change every
5 minutes and a menu visit every minute, ARGB4444:

| | Result |
|---|---|
| Frames | 635 in 600 s (1.06/s), 21 full-screen (menus, wake), 5 430 compositions with nothing to draw |
| Pixels per frame | 29 850 average (6.5% of the screen, menus included) |
| Peak heap | 2 708 KiB: scene buffer 1 792 KiB + simulated frame buffer 896 KiB (device memory on the camera) |
| Peak RSS, macOS arm64 release | 5.3 to 5.5 MiB (three runs; dyld and libSystem included) |
| Peak RSS, ARMv7 static binary under QEMU user mode (Docker `linux/arm/v7`) | 10.3 MiB, which includes QEMU itself: a static busybox `grep` reads 8.0 MiB there |
| CPU | 0.32 ms per frame native (M-series), 11.2 ms under QEMU; not a camera number |

Budget: 8 MB (PLAN §7). Expected on the camera: heap about 1.8 MiB plus the touched part of a
1.6 MB binary. To measure on the camera in Phase 3.

## Assets and licences

- `assets/fonts/Roboto-{Medium,Bold}-subset.ttf`: Roboto 2.138 (`googlefonts/roboto` release
  v2.138, `roboto-unhinted.zip`), Apache-2.0 (`assets/fonts/LICENSE`). Subset with fontTools 4.69.1:
  `pyftsubset Roboto-X.ttf --unicodes="U+0020-007E,U+00A0-00FF,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2022,U+2026,U+2212" --layout-features=kern --no-hinting --desubroutinize`.
- `assets/icons/*.svg`: Material Symbols Rounded 24 px (`google/material-design-icons`,
  `symbols/web/<name>/materialsymbolsrounded/`), Apache-2.0 (`assets/icons/LICENSE`).
- Crates (versions checked on crates.io 18 Dec 2026): `tiny-skia` 0.12.0 (BSD-3-Clause; no PNG
  feature), `qrcodegen` 1.8.0 (MIT), `serde` 1.0.230 and `serde_json` 1.0.157, `libc` 0.2.191,
  `png` 0.18.1 (simulator only); build time: `ab_glyph` 0.2.33 (Apache-2.0), `svgtypes` 0.16.2.
- No 70mai UI assets, fonts or sounds.

## Layout

`src/gfx.rs` scene buffer, fills, rounded rectangles, pixel formats · `src/text.rs` text from the
pre-rendered glyphs · `src/widget.rs` widgets and the damage-tracking compositor ·
`src/screens.rs` layouts · `src/shell.rs` navigation, keys, redraw policy, traits ·
`src/input.rs` short/long/hold gestures · `src/model.rs` status sections, display file, settings ·
`src/device.rs` frame buffer, evdev, sockets, main loop · `src/sim.rs` fakes, script runner,
bench · `src/png_out.rs` simulator PNGs · `sim/screens.script` every screen.

Simulator script lines: `at <ms> key k1|k2|k3|k4|power [hold_ms]`, `at <ms> status <json>`,
`at <ms> event <json>`, `at <ms> phone-pair <name> <check>`, `at <ms> phone-fail`,
`at <ms> down|up camweb|recorderd|powerd`, `at <ms> snap <name>`. The fake camweb behaves like the
display-file contract (countdown, new code after a failure, `closing` after approval).

## Limitations

- Client names outside Latin-1 show as `?` (only a Latin-1 subset of Roboto is built in).
- The QR payload in the simulator is illustrative; camweb defines the real one.
- `wifi-details` is a proposed camweb command; without it the passphrase shows "Not available".
- recorderd and netd sockets are proposals; until they exist the REC pill says *Not recording*.
- Settings that belong to recorderd (resolution, bitrate, format) are not editable here.
