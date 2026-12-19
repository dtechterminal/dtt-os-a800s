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
| U3 | Buttons: codes are 28, 103, 108, 139 (Enter, Up, Down, Menu), not 59–62 | Phase 0 guess in `Settings::default().keymap` | Key map from the stock UI's reaction to injected clicks (`echo <code> 255`): 139 = k1 (mic; ✕ in dialogs; ← in Settings), 103 = k2 (lock: cardv logs `key [Up]` then `lock 1`), 108 = k3 (gallery prompt), 28 = k4 (Settings; ✓). 116 = power: the driver's key bitmap has it and cardv logs `key [Power]` for it (S8). Defaults set in `Settings::default()` | `~/a800s-dtt-build/lab/screens/shell-e2e/keymap/stock-0{0..3}*.png`; boot-5/6/8 logs | fixed |
| U4 | Key injection sends only key-down by default; shell's short press needs the release | `virtual_input` takes `<code> [type]`: 0 release, 1 press, 2 long press, 255 press and release (its own help text: `cat virtual_input`) | Tests inject `<code> 255` | probe-keys shows down and up | fixed |
| U2 | No key reached shell | Name match: the device is `soc:adc-keys`; and the stock UI grabs `event0` (pausing it is not enough, it must exit) | `input_name_matches` (a3c73db); lab test stops stock-ui | probe-keys shows codes | fixed (name); grab: by design while stock UI runs |
| U1 | Shell shows "Not recording" and `--` km/h; most menu pages empty | No recorderd/powerd/netd feeds on the camera yet (Phase 2/3) | open | | open |

## Recording, cameras

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| R1 | Rear camera not detected (`bRearCamSignal=0`) | Unknown: stock 2.2.31ww shows the same; rear clips exist up to 13 Dec (1.0.19ww). Cable? | ask owner | | open |

## camweb / API / app

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| A1 | `hello.ssid` empty; features lack network/update/voice | Phase 1 design: camweb refuses features whose services are missing; no `-hotspot-ssid` flags | open | `GET /api/v1/hello` from the phone | open |

## Heat

| # | Issue | Cause | Fix | Verified | Status |
|---|---|---|---|---|---|
| H2 | Recording paused for heat during lab tests (owner allowed it) | – | `echo "rec 0" > /tmp/cardv_fifo` at 01:25:39 UTC: `rec_status` 1 → 0, cardv logs `hand fifo =rec 0`, no new clip after NO20261219-012527 (the 01:26:27 clip never appeared). Before: NTC 46 °C, SoC 81 °C. The camera was then powered off by S8 (not by the pause); after the reboot it records again (NTC 46 °C, SoC 74 °C at boot). Coordinator asked not to pause again | boot-8.txt line 19810 | done |
| H1 | Camera feels hot on the desk | 4K recording + Wi-Fi always on + lab extras; NTC 47 °C, SoC 81 °C (stock cut-off NTC 84 °C) | Watcher logs temps every 2 min, stops the SD logger above NTC 70 °C | `~/a800s-dtt-build/lab/cam-watch.log` | monitoring |

## Lab access (bench testing without the owner)

- Lab image: `DTT_DEBUG_SDLOG=1 DTT_DEBUG_LAB_DIR=~/a800s-dtt-build/lab os/build.sh` (dropbear SSH, key login only; netd joins the S23 hotspot `dtt-lab`). os/README.md "Debug image: lab access".
- SSH: `~/a800s-dtt-build/lab/cam-ssh.sh '<command>'` (adb forward + relay on the S23; stdin works for copying files: `cam-ssh.sh 'cat > /run/x' < x`). Camera IP on the hotspot: 10.85.62.195.
- Screenshot: `~/a800s-dtt-build/lab/cam-screen.sh out.png [argb1555|argb4444]` (stock UI draws ARGB1555, shell ARGB4444; the video layer is not in the framebuffer).
- Inject a key press: `echo <code> > /sys/devices/soc0/soc/soc:adc-keys/virtual_input` (codes 28, 103, 108, 139).
- Shell instead of the stock UI for up to 240 s: `/run/lab-ui2.sh [seconds]` on the camera (copy from `~/a800s-dtt-build/lab/`); it stops stock-ui (critical: the supervisor resets after 300 s down), feeds the ip6303 watchdog and watches NTC, then restarts stock-ui.
- OTA: copy `FW_DR2800.bin` to `/mnt/mmc/` (check md5), `sync`, `dtt-supervisor ctl reboot`; back in 2–3 min.
- Temperatures: `cat /sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC` (°C), `cat /sys/class/mstar/msys/TEMP_R` (SoC).
