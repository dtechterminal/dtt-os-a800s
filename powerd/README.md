# powerd: power and heat

Temperatures, battery and PMU, ignition (ACC) and parking mode, heat steps, the watchdog, and a
clean shutdown on power loss (PLAN §5; Phase 3). Rust, one thread, static ARMv7 musl binary.

Status (19 Dec 2026): runs in every DTT OS image in its Phase 1 mode (below), where it has taken
over the stock UI's two system jobs: the heat power-off and the IP6303 watchdog feed. Both
verified on the owner's camera (docs/CAMERA-ISSUES.md H4). Parking, ignition and power-loss
decisions are built and tested against fakes only. All hardware access is behind traits
(`Sensors`, `Watchdog`, `PowerControl`); the sysfs paths come from the stock firmware and are
marked where Phase 0 must confirm them.

## Phase 1 on the camera

The image runs `shell powerd run --config /etc/dtt/powerd.json --watchdog none --pmu-watchdog
87654321` as the supervisor service `powerd` (root, critical, listed first so it stops last;
os/board/a800s/rootfs_overlay/etc/dtt/services.toml). It is linked into the shell binary
(feature `powerd`): its own binary is 253 KiB gzipped, the subcommand adds 34 KiB, and the slot
must stay under the stock bootcmd read.

- `/etc/dtt/powerd.json` sets `power.stock_recorder`: the stock `cardv` records, so powerd only
  guards against heat and feeds the watchdog. It reports external power, ignition and the
  battery (`battery.pct` from the driver's `capacity`), but never parks and never shuts down for
  ignition off, power loss or a parking limit, and `thermal.actions` lists only
  `shutdown_pending` (nothing lowers bitrate yet). Without the stock UI, nothing shuts the
  camera down on power loss, low battery or the power key (docs/CAMERA-ISSUES.md S10); turning
  those on needs the DC/ACC values checked with the cable pulled (Hardware paths).
- `power.stock_power_off` (with `stock_recorder`; off by default) brings back what the stock UI
  did: power-off on power loss (after the 2 s grace), on a low battery (on battery below
  `battery_shutdown_mv`, 3.4 V, at once instead of after the grace), and on ignition off when
  the ignition wire is connected (after 10 s; never parking, which cardv cannot be told to do).
  On the owner's camera the battery gives no hold-up power (docs/CAMERA-ISSUES.md S12): pulling
  the cable switches the camera off at once, so the power-loss and low-battery parts cannot run
  there until the battery is replaced. The ignition-off part needs no battery.
- Heat: the stock rule, NTC above 84 °C for more than 10 one-second checks, then 5 s of
  *Too hot* on the shell, then `sync` and power-off through init. The chip (`TEMP_R`, 84–87 °C
  on the bench) is reported only.
- `/dev/watchdog` belongs to dtt-supervisor; powerd feeds only the IP6303's `SWWDOG`
  (`87654321`, the stock UI's value; the PMU resets the board about 30 s after its driver loads
  unless it is written). Kick errors are logged when they change, not every 5 s (the attribute
  appears only once the vendor bring-up has loaded the driver, ~8 s after boot).
- The stock UI, which did both jobs before, is no longer in the vendor image
  (docs/CAMERA-ISSUES.md S11): powerd is the only one.

## Build and test

```sh
cargo test -p powerd                       # one test end to end over the socket
cargo clippy -p powerd --all-targets -- -D warnings
sh powerd/build.sh                         # powerd/dist/powerd (ARMv7, static, ~0.5 MB)
cargo run -p powerd -- sim powerd/sim/drive-park.script   # a scenario through the decision core
```

On the camera: `powerd run` (socket `/tmp/powerd.sock`, settings `/data/powerd.json`, watchdog
`/dev/watchdog`; `--root DIR` for a fake sysfs tree, `--config FILE` for thresholds,
`--watchdog none`, `--pmu-watchdog VALUE`), and `powerd probe [--watch]`, which prints every
sensor read-only (the Phase 0 probe; it never opens the watchdog and never writes).

## Heat steps (API.md §5.2 `thermal`)

Driven by the battery thermistor (NTC), the value the stock firmware's own overheat check uses.
Proposed thresholds from `docs/research/picture-quality.md` §5, to calibrate with Phase 0 curves:

| Step | NTC | `actions` | Who acts |
|---|---|---|---|
| 0 normal | < 70 °C | – | |
| 1 warm | ≥ 70 | `screen_dim` | shell (backlight), recorderd lowers bitrate on both channels |
| 2 hot | ≥ 76 | `screen_dim`, `live_off`, `downloads_paused` | camweb refuses updates; live view goes on (DECISIONS D24), and only the shell stops its own; recorderd lowers bitrate further |
| 3 critical | ≥ 81 | + `fps_reduced` | recorderd lowers frame rate on both channels |
| shutdown (driving) | > 84 for more than 10 samples (the stock rule) | + `shutdown_pending` | everyone, see Shutdown |

- While camweb sends a clip (a shared `flock` on `/run/dtt/download.lock`), the step is 0 and the chip
  is at most 95 °C, the processor runs at 1200 MHz instead of the 800 MHz the camera starts with,
  which makes the download about 8 % faster (`src/clock.rs`). Then the limits are as they were.
- Rising needs 5 consecutive samples above a threshold (steps can jump). Falling needs the value
  below the threshold minus 3 °C for 60 s. Failed reads keep the last value.
- The chip sensor (`TEMP_R`) is read and reported as `soc_c` but drives no step until Phase 0
  shows its format; `soc_steps_c` in the config file turns it on.
- `thermal` is published at most every 10 s unless the step or actions change (API §5.1).
- **D18: the rear camera never turns off on its own.** No step produces `rear_off`; the action
  list cannot contain it (`heat::ACTIONS`), and a test runs every step and every parking
  transition to check that no output mentions the rear camera. Heat lowers bitrate and frame rate
  on both channels; parking records front and rear.
- **Parked above step 2:** `fps_reduced` (both channels at their lowest rate) and recording
  continues. powerd does not start a heat shutdown while parked; only the hardware cut-off stops
  the camera (D18). While driving, the software heat shutdown above 84 °C stays (see open
  questions).

## Ignition and parking (API.md §5.2 `power`, §5.3 `power` events)

| Condition | Result |
|---|---|
| External power, ACC on | `source: acc`; `acc_on` (and `parking_end` if parked) |
| ACC off, ACC wired, parking on | `acc_off` with `parking_in_s` (default 300), then `parking_start` |
| ACC off, ACC wired, parking off | `acc_off` with `shutdown_in_s: 10`, `shutdown_pending`, shutdown |
| In parking for `parking.max_h` (default 24 h) | `shutdown_pending`, shutdown (`parking_timeout`) |
| External power without ACC ever seen (USB cable) | `source: usb`, never parks |
| External power lost | `source: battery`, `shutdown_pending` after a 2 s grace (engine cranking), cancelled if power returns before files start closing; `battery_low` below 3.5 V |
| On battery below 3.4 V (`battery_shutdown_mv`) | the power-loss countdown ends at once, reason `low_battery` |

"ACC wired" is the `power.acc_wired` setting: `auto` (ACC has been seen on since boot), `yes`
or `no`.

powerd goes by the ignition's level, not by the moment it changes, so a change that falls into a
power dip is not lost and a setting applies at once: turning the guard off while parked (or during
the delay) sends `parking_end` and `shutdown_pending` and switches the camera off after 10 s,
turning it on again before that starts the delay over, `yes` starts it with the ignition already
off, `no` ends parking. Nothing is decided before ACC was read once: the driver's file appears
about 8 s after boot, and not read is not off.

A restart while parked (recorderd ended, a panic, the watchdog) finds the ignition off, which under
`auto` looks like a USB cable. So parking leaves a marker, the file `powerd.parked` beside the
settings, if the ignition was seen on in that run: it is written when the delay starts and removed
when the ignition comes on, the guard is turned off or the wire is set to `no`. A restart with the
marker there and the ignition still off parks again after the delay, with a new `parking.max_h`.
The marker serves three restarts of one stop (the file's length in bytes is the count); a camera
that restarts more often than that while parked needs `power.acc_wired` set to `yes`, which has no
such limit and is the right setting for every hardwired camera. "ACC seen" itself is not stored: a
camera moved to a USB cable would park during every drive. With the marker it does so in its first
drive only, because a run that used the marker also removes it when it switches off in order, as it
does when the cable's power goes. With a battery too weak for that it is the first three.

Settings (`settings`, `set <id> <json>` on the socket; stored atomically in
`/data/powerd.json`): `parking.enabled` (true), `parking.delay_s` (300, 0–3600),
`parking.max_h` (24, 1–168), `power.acc_wired` (`auto`). There is no rear-camera setting (D18).

The `power` section adds two optional fields to API.md §5.2, both additive:
`shutdown_reason` (`power_loss`, `low_battery`, `acc_off`, `heat`, `parking_timeout`, `request`) next to
`shutdown_in_s`, so the display can say why.

## Shutdown

1. A reason starts a countdown; `power.shutdown_in_s` and a `power` event `shutdown_pending`
   go out (and `thermal.actions` gains `shutdown_pending` for heat).
2. When it expires, every connection that sent `participate <name>` gets
   `{"type":"prepare_shutdown","reason":…,"deadline_ms":3000}`. recorderd closes its current
   fragments and the clip index, then sends `ready`.
3. When all participants are ready (or the deadline passes, logged with the names still
   waiting), powerd calls `sync()` and powers off through init (`kill -USR2 1`, busybox init's
   poweroff, which runs the inittab shutdown actions); if that fails, `reboot(RB_POWER_OFF)`,
   which reaches the IP6303 driver's `pm_power_off` hook.
4. powerd keeps kicking the watchdog for 30 s after that, then stops, so a hung shutdown ends in a
   watchdog reset.

## Watchdog

`/dev/watchdog` (the SoC watchdog stock `cardv` opens) is kicked every 5 s from the main loop,
so a stuck powerd resets the camera. SIGTERM (a planned stop) disarms it with the magic close.
The IP6303 also has a software watchdog (`SWWDOG`; stock writes `87654321`; the driver logs
"swdog feed" and "swdog disable (1000S)" and reboots when it times out). It is off unless
`--pmu-watchdog VALUE` is given; the image gives `87654321`, which the camera's driver logs as
`value=87654321 swdog feed!!` and which keeps the board up without the stock UI (camera, 19 Dec
2026). Other values are not understood. In Phase 1 dtt-supervisor owns `/dev/watchdog`
(`--watchdog none`); powerd may take it over when recorderd replaces `cardv`.

## Hardware paths

| Name | Path | Known | Phase 0 |
|---|---|---|---|
| ntc | `/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC` | Battery thermistor in °C; stock overheat check reads it | **Confirmed** on the camera: integer °C (`50`) |
| soc | `/sys/devices/virtual/mstar/msys/TEMP_R` | Chip temperature; stock factory tests only | Camera prints `Temperature 85` (°C); reported only, drives no step |
| vbat | `…/ip6303/VBAT` | Attribute exists (`ip6303_battery_VBAT_show`) | **To confirm:** units (mV assumed): `powerd probe` on DC and on battery |
| charging | `…/ip6303/CHG` | Attribute exists | **To confirm:** meaning (0/1 assumed): `powerd probe` charging and full |
| dc | `…/ip6303/DC` | Attribute exists (`gpioDcDet`; driver logs `ACC OFF, DC=%d`) | **To confirm:** 1 = external power; speed of change on a cut: `powerd probe --watch` |
| acc | `…/ip6303/ACC` | Attribute exists (`ApkGetACC`); the driver also reports ACC through `adc-keys` | **To confirm:** 1 = ignition on, and its value on USB without the hardwire kit: `powerd probe` |
| capacity | `/sys/class/power_supply/battery/capacity` | The driver's charge estimate, % (89–91 on DC) | How it tracks VBAT on battery |
| pmu_swwdog | `…/ip6303/SWWDOG` | See Watchdog | `87654321` feeds (camera); other values unknown |
| watchdog | `/dev/watchdog` | Stock `cardv` opens it | **To confirm:** present in `ls_dev.txt`; timeout and magic close |

Evidence: strings of `ip6303_battery.ko`, `adc-keys.ko`, `cardv` and `libzkgui.so` from the stock
2.2.31ww image (read-only, not in this repo). `phase0.sh` already collects `temps.txt`,
`ls_ip6303.txt` and `power_supply.txt`; the ACC/DC/VBAT/CHG values need `powerd probe` (or `cat`)
with the ignition on and off.

## Socket protocol

`/tmp/powerd.sock`, mode 0600, at most 16 connections, one command per line (≤ 256 bytes), one
JSON line per reply:

| Command | Reply |
|---|---|
| `status` | `{"ok":true,"data":{"thermal":…,"power":…}}` |
| `subscribe` | `{"type":"snapshot","data":{…}}`, then `{"type":"state","data":{<changed sections>}}` and `{"type":"event","data":{"kind":"heat"\|"power",…}}` (API §5.3 shapes, no `history_id`) |
| `settings` | `{"ok":true,"settings":{…},"schema":[…]}` |
| `set <id> <json>` | `{"ok":true}` or `{"ok":false,"error":…}` |
| `participate <name>` | `{"ok":true}`; later `{"type":"prepare_shutdown","reason":…,"deadline_ms":…}` |
| `ready` | `{"ok":true}` (files closed) |
| `shutdown` | `{"ok":true}`; orderly shutdown with reason `request` |

A subscriber more than 64 KB behind is dropped. camweb maps the sections into `GET /status` and
the events WebSocket, and stores `heat`/`power` events in its history.

## Reading the sensors

External power and ignition are read 4 times a second, the rest once a second. The sysfs files stay
open and are read again at offset 0, which asks the driver again (22 Dec 2026; before, each
read walked the path's nine directories and links). A read that fails or gives no number, as after a driver was unloaded,
opens the path anew, now and at every later read until it gives a number again; a driver that is
loaded late is found the same way (`open_files_follow_the_drivers`).

## Measurements

Peak RSS 2.0 MiB on macOS arm64 (release, fake sysfs tree, one subscriber). The ARMv7 binary is
519 KB. Not measured on the camera.

## Layout

`src/daemon.rs` decisions (no I/O) · `src/heat.rs` steps and actions · `src/settings.rs` ·
`src/hw.rs` traits, sysfs, watchdogs, power-off, path table, probe · `src/server.rs` socket ·
`src/run.rs` loop · `src/sim.rs` scenario runner and fakes · `tests/socket.rs` end to end.

## Open questions

- D18 says only the hardware cut-off stops the camera when parked above step 2. Should the
  software heat shutdown while *driving* (NTC above 84 °C for 11 s, the stock rule) also go, or
  stay as it is now?
- Whether the IP6303 has its own thermal cut-off (the "hardware cut-off"), and at what
  temperature: the driver and its datasheet need checking.
- ACC on plain USB power: if `ACC` reads 1 without the hardwire kit, `auto` would park when the
  USB power stays on with the engine off. `power.acc_wired` covers it either way.
- Hold-up time on the internal battery after a power cut: decides whether the 2 s grace and
  3 s file-closing deadline fit.
