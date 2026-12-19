# Camera issues and fixes (A800S, owner's camera)

One row per issue found on the real camera, with its fix and how the fix was verified.
Newest first within each section. Status: **open**, **fixing**, **fixed** (verified on the camera),
**wontfix** (with reason). Agents: add a row when you find an issue, update it when you fix it, and
say how you verified it (screenshot path, log line, API response). Never paste secrets here.

How to reach the camera, take screenshots, inject keys and flash over the air: see
"Lab access" at the end.

## Boot, flash, system

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| S8 | Camera powered off during a lab test (19 Dec, 988 s uptime) | An agent injected code 116 (KEY_POWER) through `virtual_input` while the stock UI ran; the stock UI powers the camera off on a power key press (boot-8.txt: `[Video] key [Power] Press`, `ApkPowerOff by:key`, then a clean busybox poweroff at 1004 s). Not caused by the `rec 0` sent at 896 s | Rule: never inject 116 (or any code not identified) while the stock UI runs; the owner pressed power to recover | boot-8.txt lines 20394–20592 | fixed (procedure) |
| S7 | Boot logo stays on screen although zkgui runs and draws | zkgui started before cardv set up the display (stock starts it after `/tmp/cardv_rec`) | `dtt-stock-ui` waits for the bring-up marker, `/dev/fb0`, `/tmp/cardv_rec`, then 2 s (a3c73db) | lab4: stock-ui 0 restarts, owner saw the REC screen after boot | fixed |
| S6 | Stock UI: `check_UI_authorization ERROR: open mtd device failed` | mtd-perms removed `/dev/mtdblock9` (KEY_CUST); the stock UI reads it | Protected block nodes kept, root-only, `BLKROSET` read-only (8a9ea22). The check itself is not analysed or bypassed (owner rule) | lab2: no error; `/sys/block/mtdblock9/ro` = 1 | fixed |
| S5 | Screen stuck on boot logo; zkgui draws nothing | `/etc/EasyUI.cfg` (stock rootfs) missing: no font, no resources | fwpack vendor copies it to `/customer/.vendor/etc`, rootfs links it (8a9ea22) | lab2: `initEasyUICfg ok!`, framebuffer shows REC screen | fixed |
| S4 | Board resets ~40 s into every boot, no log | ip6303 battery driver's software watchdog (`SWWDOG`) is fed by the stock UI; the UI never started (S5) | S5 fixes it; temporary lab feeder removed (0b5c7cb) | 90 s with no feeder: stayed up; lab3 soak | fixed |
| S3 | Wi-Fi: `insmod ssv6x5x.ko: unknown symbol` | Driver loaded before bring-up loaded usbcore/ehci | `dtt-wifi-driver` waits for the bring-up marker and wlan0 (8f654fc) | lab1: `wifi-driver: wlan0 is there`, AP-ENABLED | fixed |
| S2 | SD update ran again at every power-on | Vendor image load ran over U-Boot's stack | English-only prompts, VENDOR_MAX, load-end check (90aff6f) | green tick, no loop | fixed |
| S1 | Lab hotspot passphrase visible in the SD boot log (`ps` args) | dtt-debug-lab passes it on netd's command line | dtt-sdlog redacts it (8a9ea22) | lab2+ logs | fixed |

## Display UI (`shell`, DTT OS)

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| U10 | Clock pill (and the stock UI's clock) shows UTC after boot, local time once a phone connects | Phase 1: camweb `PUT /time` sets the system clock to local time (API.md §2.2); at boot the RTC gives UTC (02:27 at boot 12) | none in Phase 1; Phase 2 keeps UTC + `utc_offset_s` | `image/41-driving.png` (07:50 local), boot-12.txt `=== pass` lines 02:27 → 07:58 | open (Phase 2) |
| U9 | Lab test sent 7 `mark`s and 2 mic toggles instead of menu keys | Minimal view hides the key labels; the first press only shows them (5 s, by design) and the script's keys shifted by one | Tests press once more in minimal view | `image/37-display-full-again.png` after the fix | wontfix (by design) |
| U8 | Mic on/off did nothing during a lock; mic state read wrong | cardv ignores `MenuSet ApkSetMic` once during a lock; nvconf edits `/tmp/cgi_config.bin`, `/config/` is the persisted copy | stockbridge sends `audiorec 0` (on) / `audiorec 1` (off) after nvconf, reads the `/tmp` store first (2a048a1) | `24-mic-on.png`, `25-mic-off.png`; cardv logs `audiorec` un-mute/mute | fixed |
| U7 | Toasts ("Photo saved", "Moment saved") never visible | The rear-camera banner is permanent (R1) and took the only banner slot | Toast in a second row under a standing fault (2a048a1) | `20-photo-toast.png`, `21-photo-saved.png`, `image/44-lock-toast.png` | fixed |
| U6 | "Not recording" while a clip is locked | `/tmp/rec_status` is `2` during an event lock (`0`/`1` otherwise, NUL after it) | `2` counts as recording, `since` kept through 1 ↔ 2 (2a048a1) | `22-lock-toast.png`, `23-lock-*.png`: REC keeps counting during the lock | fixed |
| U5 | REC timer jumped by 5:30 h right after boot | A phone joined the hotspot and camweb set the clock to local time (+19 800 s); `since` was `rec_status`' mtime from before | stockbridge watches wall minus monotonic time and moves `since` with a clock set (4586961) | boot-12.txt line 2578 `stockbridge: the clock was set by 19800 s; recording since follows it`; `image/50-image2-shell-boot.png` REC 00:01:48 (before the fix: `image/36-driving-minimal.png` REC 05:36:10) | fixed |
| U3 | Buttons: codes are 28, 103, 108, 139 (Enter, Up, Down, Menu), not 59–62 | Phase 0 guess in `Settings::default().keymap` | Key map from the stock UI's reaction to injected clicks (`echo <code> 255`): 139 = k1 (mic; ✕ in dialogs; ← in Settings), 103 = k2 (lock: cardv logs `key [Up]` then `lock 1`), 108 = k3 (gallery prompt), 28 = k4 (Settings; ✓). 116 = power: the driver's key bitmap has it and cardv logs `key [Power]` for it (S8). Defaults set in `Settings::default()` | `~/a800s-dtt-build/lab/screens/shell-e2e/keymap/stock-0{0..3}*.png`; boot-5/6/8 logs | fixed |
| U4 | Key injection sends only key-down by default; shell's short press needs the release | `virtual_input` takes `<code> [type]`: 0 release, 1 press, 2 long press, 255 press and release (its own help text: `cat virtual_input`) | Tests inject `<code> 255` | probe-keys shows down and up | fixed |
| U2 | No key reached shell | Name match: the device is `soc:adc-keys`; and the stock UI grabs `event0` (pausing it is not enough, it must exit) | `input_name_matches` (a3c73db); lab test stops stock-ui | probe-keys shows codes | fixed (name); grab: by design while stock UI runs |
| U1 | Shell shows "Not recording" and `--` km/h; most menu pages empty | No recorderd/powerd/netd feeds on the camera yet (Phase 2/3) | `stockbridge` serves the feeds from cardv, the IP6303 sysfs and netd (795d441, 2a048a1; shell/README.md "Phase 1 data path") | `~/a800s-dtt-build/lab/screens/shell-e2e/01..25-*.png` (lab-shell.sh), `~/a800s-dtt-build/lab/screens/shell-e2e/image/30..51-*.png` (from the lab image, PackTime 20261219022543): driving, menu, all 8 pages, pairing, paired phones, Wi-Fi details, photo/lock/mic, power key | fixed |

## Recording, cameras

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| R1 | Rear camera not detected (`bRearCamSignal=0`) | Unknown: stock 2.2.31ww shows the same; rear clips exist up to 13 Dec (1.0.19ww). Cable? | ask owner | | open |

## camweb / API / app

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| A4 | camweb cannot read netd: `netd: no hotspot details from /run/netd/netd.sock (Permission denied (os error 13))` | camweb's user is not allowed on netd's socket | need for the camweb agent (not changed here) | boot-12.txt line 709 | open |
| A3 | camweb has no `wifi-details` ctl command (shell's *Wi-Fi details*) | not implemented | shell falls back to netd `hotspot` through stockbridge; need for the camweb agent | `image/47-wifi-details.png` | open (camweb) |
| A2 | `nvconf` fails from camweb's environment (`libpthread`) | camweb runs it with `LD_LIBRARY_PATH=/lib:/customer/wifi/lib`; it needs `/customer/.vendor/lib:/customer/wifi/lib` | stockbridge uses the vendor path; need for the camweb agent | `nvconf` by hand with each path | open (camweb) |
| A1 | `hello.ssid` empty; features lack network/update/voice | Phase 1 design: camweb refuses features whose services are missing; no `-hotspot-ssid` flags | open | `GET /api/v1/hello` from the phone | open |

## Heat

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| H3 | SoC 84–87 °C during the shell tests (NTC 49 °C) | 4K recording, hotspot with a phone, lab extras | none: NTC stayed far below the 75 °C pause line and the 84 °C cut-off | `~/a800s-dtt-build/lab/cam-watch.log` 07:31–07:53 | open (watch) |
| H2 | Recording paused for heat during lab tests (owner allowed it) | – | `echo "rec 0" > /tmp/cardv_fifo` at 01:25:39 UTC: `rec_status` 1 → 0, cardv logs `hand fifo =rec 0`, no new clip after NO20261219-012527 (the 01:26:27 clip never appeared). Before: NTC 46 °C, SoC 81 °C. The camera was then powered off by S8 (not by the pause); after the reboot it records again (NTC 46 °C, SoC 74 °C at boot). Coordinator asked not to pause again | boot-8.txt line 19810 | done |
| H1 | Camera feels hot on the desk | 4K recording + Wi-Fi always on + lab extras; NTC 47 °C, SoC 81 °C (stock cut-off NTC 84 °C) | Watcher logs temps every 2 min, stops the SD logger above NTC 70 °C | `~/a800s-dtt-build/lab/cam-watch.log` | monitoring |

## Lab access (bench testing without the owner)

- Lab image: `DTT_DEBUG_SDLOG=1 DTT_DEBUG_LAB_DIR=~/a800s-dtt-build/lab os/build.sh` (dropbear SSH, key login only; netd joins the S23 hotspot `dtt-lab`). os/README.md "Debug image: lab access".
- SSH: `~/a800s-dtt-build/lab/cam-ssh.sh '<command>'` (adb forward + relay on the S23; stdin works for copying files: `cam-ssh.sh 'cat > /run/x' < x`). Camera IP on the hotspot: 10.85.62.195.
- Screenshot: `~/a800s-dtt-build/lab/cam-screen.sh out.png [argb1555|argb4444]` (stock UI draws ARGB1555, shell ARGB4444; the video layer is not in the framebuffer).
- Inject a key press: `echo "<code> 255" > /sys/devices/soc0/soc/soc:adc-keys/virtual_input` (press and release, U4; 139, 103, 108, 28 = k1..k4 left to right). **Never inject 116 (power) while the stock UI runs: it powers the camera off (S8).** In shell 116 only blanks the panel.
- Shell as the screen UI from the lab image: `echo shell > /data/lab-ui; dtt-supervisor ctl reboot` (`rm /data/lab-ui` for the stock UI). A shell start that does not keep running for 120 s renames the flag to `/data/lab-ui.failed` and runs the stock UI (os/README.md). Verified 19 Dec: shell boots as UI, `stockbridge --system-jobs` feeds SWWDOG (no reset in 250+ s), fail-safe renamed the flag and zkgui came back (`image/51-failsafe-stock-ui.png`).
- `~/a800s-dtt-build/lab/e2e-step.sh NAME CODE...` injects keys into shell (refuses while zkgui runs) and saves `screens/shell-e2e/image/NAME.png`.
- An OTA of the slot keeps `/pkg/<slot>/bin` overrides (the `dtt` UBI volume): camweb runs from `/pkg/a/bin/camweb` (the camweb agent's build), not from the image.
- Shell instead of the stock UI for up to 240 s: `/run/lab-ui2.sh [seconds]` on the camera (copy from `~/a800s-dtt-build/lab/`); it stops stock-ui (critical: the supervisor resets after 300 s down), feeds the ip6303 watchdog and watches NTC, then restarts stock-ui.
- OTA: copy `FW_DR2800.bin` to `/mnt/mmc/` (check md5), `sync`, `dtt-supervisor ctl reboot`; back in 2–3 min.
- Temperatures: `cat /sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC` (°C), `cat /sys/class/mstar/msys/TEMP_R` (SoC).
