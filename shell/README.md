# shell: the camera display

The display UI of DTT OS for the 70mai A800S (PLAN §5, §7; Phase 3): the driving overlay, the
menus, pairing (UI-12), paired phones, and alerts. Rust, one thread, a static ARMv7 musl binary.

Status (19 Dec 2026): the screen UI of every DTT OS image (Phase 1: stock cardv recorder
underneath; the stock UI is gone, os/README.md "Screen UI"), with real data through
`stockbridge` (below) and powerd. Tested end to end
there with injected keys and screenshots: docs/CAMERA-ISSUES.md, "Display UI". Every screen also
renders in the simulator (screenshots below).

## Build and test

```sh
cargo test -p shell                       # 46 tests
cargo test -p stockbridge                 # Phase 1 feeds, one end to end over the sockets
cargo clippy -p shell --all-targets -- -D warnings
sh shell/build.sh                         # camera binary: shell/dist/shell (ARMv7, static, ~1.6 MB)
cargo run -p shell --bin shell-sim -- shell/sim/screens.script OUTDIR   # every screen as PNG
cargo run --release -p shell --no-default-features -- bench 600         # redraws and memory
```

On the camera: `shell run` (defaults below), `shell probe-keys` (prints evdev key codes while
the owner presses each button). Lab images: `shell stockbridge` (the Phase 1 feeds) and
`shell stockbridge query SOCKET COMMAND [SECONDS]` (prints a feed; the camera has no `nc`).

## What it shows

| Screen | Content | Keys (left to right) |
|---|---|---|
| Driving, full (UI-4 default) | REC pill with a static red dot and the recording time; resolution pill (`4K · 1080p`); microphone indicator (S12); GPS, Wi-Fi, temperature and clock (`HH:MM`, camera clock; hidden while unset) pills; one banner (SD fault, rear camera fault, heat step, toast); speed box; 4 px frame around the rear picture-in-picture | Photo · Lock (mark this moment, UI-8) · Mic on/off · Menu |
| Driving, minimal (UI-4 setting) | REC pill, microphone indicator, banner, speed. No rear window. Soft-key labels only for 5 s after a key press; that first press only shows them | same |
| Menu | 4×2 tiles: Recording, Parking, Wi-Fi, Pair phone, Storage, Display, Power, About | Left · Right · OK · Back |
| Pages | Lists. Recording (mic toggle; cameras read-only), Parking (powerd settings), Wi-Fi (mode, hotspot SSID and state, home network and address, phones on the hotspot, *Wi-Fi details*, *Sign in a browser*), Pair phone (pair, paired phones, *Forget all*), Storage (read-only), Display (driving view, screen-off timeout, speed unit, S10 hold), Power (source, battery, heat, temperatures), About | Up · Down · OK · Back |
| Pairing (UI-12) | QR code from the display file, SSID, countdown, attempts left. *Code* shows the 6-digit fallback code and the hotspot passphrase | Code/QR code · – · – · Cancel |
| Approval (UI-12) | "Pair “<client_name>”?" with the check code; the name is untrusted and sanitised (Latin-1 only, no control or direction-override characters, 32 characters) | Deny · – · – · Approve |
| Results | Paired, Not paired, Approval timed out, Pairing closed (4 s, or OK) | OK |
| Paired phones | Clients from `clients`, then *Forget all*; Remove asks first | Up · Down · Remove · Back |
| Sign in a browser, *Wi-Fi details* | Browser code with countdown; SSID and passphrase | Cancel / Back |
| Alerts | Switching off: power lost, too hot (`CamOverheat`), parking time over, battery low | none |
| Performance (API.md §17; *Recording → Performance*) | Own module `src/perf.rs`, Dots style (black, big numerals, headlines, four key labels with bars). Live speed with max, average and GPS rate; test picker (three presets in the display unit first, one per key); the test screen (STOP / SLOW DOWN / SPEED UP / NO GPS / CALIBRATE in amber, READY in green, live speed in blue while timing, the result with its quality); lap timing (line, lap clock, delta to the reference, last and best); history (perfd `results`). Four state lights in the top bar: GPS quality, waiting, armed, timing (white after a result). Errors and confirmations show in the top bar for 3 s | Live: Test · Laps · History (hold: reset max and average) · Back. Test: Arm/Cancel · Tests · – · Back (Back disarms). Laps: Set line · Start/Stop · – · Back |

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
| Keys | `/dev/input/eventN` named `adc-keys` (camera: `soc:adc-keys`, `event0`) | read | `EV_KEY` press/release; repeats ignored; key map in settings (defaults from the camera: 139, 103, 108, 28 left to right, 116 power). Power: a press turns the screen off or on; held 3 s it sends powerd `shutdown` (the camera switches off; the stock UI did that on a press) |
| camweb display file | `/tmp/camweb-display.json` | read (checked every 250 ms) | `pairing.state`, `qr`, `code`, `code_expires_in_s`, `attempts_left`, `ssid_suffix`, `approval {state, client_name, check_code}`, `web_login`, `ssid`, `uptime_ms` |
| camweb control | `/tmp/camweb.ctl` (the image runs camweb with `/run/dtt/camweb.ctl`: `--camweb-ctl`) | commands | `pair-open` (its reply's `ssid` and `passphrase` feed the code view), `pair-close`, `pair-approve`, `pair-deny`, `login-open`, `login-close`, `clients`, `revoke <kid>`, `forget-all`, `wifi-details` → `{"ok":true,"ssid":…,"passphrase":…}` (on an error, the netd feed's) |
| powerd | `/tmp/powerd.sock` | `subscribe`; `settings`, `set <id> <json>` | `thermal` and `power` sections and events (powerd/README.md). Phase 1: stockbridge |
| recorderd (**proposed**) | `/tmp/recorderd.sock` | `subscribe`; `photo`, `mark`, `mic on\|off`, `video front+rear\|front\|off` | `recording`, `cameras`, `sd`, `gps` sections; `gsensor`, `moment_marked`, `clip_saved` events. Phase 1: stockbridge |
| netd (**proposed**) | `/tmp/netd.sock` | `subscribe`; `wifi-details` | `wifi` section, with the additive `hotspot` {`ssid`, `state`} and `home.ip`. Phase 1: stockbridge |
| perfd | `/tmp/perfd.sock` (`--perfd`) | `subscribe live`; `hold shell 30` every 10 s while a Performance screen shows, `release shell` when it closes; `arm`, `cancel`, `line set`, `lap start\|stop`, `speed reset`, `results 8` | `performance` section, `sample` lines (stored at once, drawn once a second), `performance_result` events (CONTRACTS "perfd socket") |
| Settings | `/data/shell.json` | read/write (atomic) | below |

Status feeds use the local service protocol in CONTRACTS.md: `subscribe`, then
`{"type":"snapshot"|"state","data":{<API §5.2 sections>}}` and `{"type":"event","data":{…}}`
lines. When a feed closes, its sections are forgotten, so the screen never shows a stale REC.
With no recorder feed the REC pill says *Not recording* in red. A value a feed leaves out is
shown as *Unknown* or `–`, never as a default (`audio` and `parking` are optional for that).

## Phase 1 data path (decision, 19 Dec 2026)

In Phase 1 the camera has no recorderd, powerd or netd feed: the stock `cardv` records, and the
facts live in its files, the IP6303 driver's sysfs and netd's own socket. **Decision: a separate
adapter, `stockbridge` (stockbridge/README.md), serves the documented local feeds from those
sources; shell has no Phase 1 special cases.** When recorderd and powerd arrive they bind the same
sockets and stockbridge goes away, with no change to shell. Considered and rejected: reading the
stock files inside shell (Phase 1 code in the UI forever, and every other client would need it
again); running the real powerd now (its parking and power-loss shutdown policy would fight
cardv's, which still governs in Phase 1).

| Feed | Section | Phase 1 source (checked on the camera) |
|---|---|---|
| recorderd | `recording` | `/tmp/rec_status` (`0`, `1`, `2` = event lock; NUL after it), `since` = its mtime when recording starts (kept through locks; moved with the clock when a phone sets it, Phase 1 local time); `audio` from nvconf `Camera.Menu.ApkGetMic`; `mode` from `Camera.Menu.Timelapse` |
| recorderd | `cameras` | front `ok` while cardv records, `Camera.Menu.VideoRes`/`EnCodingFormat`; rear from nvconf `RearCamStatus` (`DISCONNECT` → `absent`, shown as *Rear camera not connected*). Never set by us (D18) |
| recorderd | `sd` | `/mnt/mmc` in `/proc/mounts`, statvfs; not mounted: IP6303 `SDINSERT` tells `error` from `missing` |
| recorderd | `gps` | last line of the newest `GPSData*.txt` (heading 1/100°, speed cm/s; flushed every ~4 s, so speed lags that much). `A` → `fix: 2d` (the log has no fix type or satellites) |
| powerd | `power` | IP6303 `DC`, `ACC`, `VBAT`, `CHG`; `pct` = the battery driver's `capacity`. No `parking` (cardv does not say) |
| powerd | `thermal` | IP6303 `NTC` and `TEMP_R` (`Temperature 81`) through powerd's own `heat` logic; `actions` empty because nothing acts on heat in Phase 1 |
| netd | `wifi` | netd `status` every 5 s; station count from `iw` while the hotspot is up |
| commands | | `photo` → FIFO `capture`; `mark` → `lock 1` (cardv locks the current clip for 30 s; not recorderd's 30 s before/after); `mic on/off` → nvconf + `audiorec 0/1`; `video …` → `unsupported` (cardv owns the video layer); powerd `settings`/`set` → `unsupported` (the Parking page says *Power service not available*) |

Packaging: the lab slot must stay under the stock bootcmd read (0x780000; 712 KiB headroom before
shell). shell alone is 574 KiB gzipped; a second binary with its own std and serde_json did not
fit, so stockbridge is linked into the shell binary behind the feature `stockbridge` (+85 KiB)
and runs as its own process and supervisor service (`shell stockbridge`).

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
| Key codes of the 4 keys and power | **Confirmed** (camera, 19 Dec 2026): 139, 103, 108, 28 left to right; 116 power (docs/CAMERA-ISSUES.md U3) | `shell probe-keys` |
| `FBIOPUT_VSCREENINFO` accepts 4444 and a 1024-line virtual height | **Works** on the camera (screenshots read ARGB4444 from the panned page) | `shell run` log, or `fbset` |
| Overlay alpha | straight (not premultiplied) per-pixel alpha | look at the screen |
| Panel off | `FBIOBLANK` | look at the screen |
| Backlight for `screen_dim` | unknown | `ls /sys/class/backlight /sys/class/pwm` |
| Input device name | **`soc:adc-keys`** (`event0`), matched by `input_name_matches` | `cat /proc/bus/input/devices` |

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
- `assets/fonts/GoogleSans-{Bold,Regular}-dtt.ttf`: Google Sans 14.000 (the M3 tree's
  `dtt-os/assets/fonts/GoogleSans.ttf`), OFL-1.1 (`assets/fonts/OFL-GoogleSans.txt`). Only the
  boot screen's "DTT OS" uses it. Made with fontTools 4.68.0: `instancer` at wght 700 / 400,
  opsz 18, GRAD 0, then `Subsetter` with the text `DTOS `, `kern` kept, no hinting.
- `assets/logo/dtt-logo-paths.json`: the DTT mark v3 (owner approved 2026-12-11), copied
  unchanged from the M3 tree (`dtt-os/assets/logo/`). `build.rs` rasterises it at 192 px
  (ring even-odd, letters clipped by the clip circle).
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
bench · `src/png_out.rs` simulator PNGs and the U-Boot logo · `src/jpeg.rs` baseline JPEG
encoder for that logo (simulator only, T.81 Annex K tables) · `src/perf.rs` Performance screens
(model, views, keys, layouts; `perf::style` is their only font and colour table) ·
`sim/screens.script` every screen · `sim/performance.script` the Performance screens
(`cargo run -p shell --bin shell-sim -- shell/sim/performance.script OUTDIR`; five in
[`screens/`](screens/) as `perf-*.png`).

Simulator script lines: `at <ms> key k1|k2|k3|k4|power [hold_ms]`, `at <ms> status <json>`,
`at <ms> event <json>`, `at <ms> sample <json>` (a perfd live sample), `at <ms> phone-pair <name> <check>`, `at <ms> phone-fail`,
`at <ms> down|up camweb|recorderd|powerd|perfd`, `at <ms> boot`, `at <ms> snap <name>`. The fake camweb behaves like the
display-file contract (countdown, new code after a failure, `closing` after approval).

## Boot screen

The camera binary starts on the DTT OS boot screen (`screens::boot`), the M3's boot frame
(`dtt-os/bootlogo/CONTRACTS.md` "Frame geometry") scaled by 32/15 to the panel: the mark,
"DTT OS", eight step icons over a progress line, and what is starting. Bootloader, kernel and
system are done when the shell runs; the memory card, camera, recording and Wi-Fi steps follow
the status feeds; then "Ready". It gives way to the driving view 1 s after ready (at least
2.5 s after start), stops waiting for Wi-Fi after 12 s, gives up after 30 s, and any key skips
it (the key does nothing else). Approval and shutdown overlays still take precedence.

The power-on logo U-Boot shows from MISC is the same screen at its first step
(`screens::boot_logo`), so the shell continues it: `shell-sim --uboot-logo OUT.jpg` writes it as
the 480×854 baseline JPEG U-Boot takes (`os/board/a800s/misc/boot0_480x854.jpg`, see there).
`shell-sim --misc-pictures DIR` writes it and U-Boot's six update pictures
(`screens::MiscPicture`: updating, update done, update failed, install the update?, connect the
car charger, battery low) in the same colours, under their MISC file names.

## Limitations

- Client names outside Latin-1 show as `?` (only a Latin-1 subset of Roboto is built in).
- The QR payload in the simulator is illustrative; camweb defines the real one.
- `wifi-details`: when neither camweb nor the netd feed answers, the passphrase shows "Not available".
- recorderd and netd sockets are proposals; in Phase 1 stockbridge serves them, otherwise the REC
  pill says *Not recording*.
- Settings that belong to recorderd (resolution, bitrate, format) are not editable here.
