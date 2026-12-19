# A800S stock firmware: findings

Source: official `FW_DR2800.bin` 2.2.30ww and 2.2.31ww (packed 2026-02-04), split with `fwtool split` ([tools/firmware](../../tools/firmware/)). Firmware images are not in this repo. Evidence is given as the file and string or function it comes from.

## Model and chip

- The firmware code name is DR2800 and the 70mai app's model class is `Mai2800MstarDashCam` (SigmaStar, formerly MStar). The original A800 is a different board: the app labels it `MAI4KHisiDashCam` (HiSilicon).
- `mhal.ko` names `infinity6e` and was built under `I6x_Series/Customer/Dr0011/sdk`. The Wi-Fi driver was built under `SSC8629/…/wifi_5G/ssv6x5x`. DashCamTalk lists the SoC as SSC8629G.

## Radios

- Wi-Fi: iComm SSV6006 family (`ssv6006_turismoC`), SDIO, with 5 GHz calibration code; `hostapd_5G.conf` uses channel 36. The stock 5 GHz config allows TKIP (`wpa_pairwise=TKIP`).
- Bluetooth: none. No Bluetooth driver, stack or tool in any partition (matches for "bluetooth" were libnl's protocol-name table and `…ConfigAttr` substrings). The app's `Mai2800MstarDashCam.supportBLE()` returns `false`. FCC ID 2AOK9-A800S (granted 2020-12-29, EMTEK Shenzhen) lists only 2412–2462 MHz and 5180–5240 MHz.

## Boot and recovery

- Update script header `#PackTime …,spinand`; the image writes CIS, IPL0 (single copy), IPL_CUST0/1, UBOOT0/1, KERNEL and RECOVERY (same image), rootfs, MISC, customer, and UBI volumes `edog` and `miservice`.
- U-Boot (uImage, LZMA) checks the SD card for `FW_DR2800.bin` (env `SdUpgradeImage`, alternative `FW_DR28001.bin`), compares PackTime with the device, honours `FORCEUPD.txt`, and refuses without DC power ("please insert DC to update...").
- U-Boot reads factory flag files from the SD card: `Apk_USB_Serial.txt` (`fa=usbse`), `Apk_USB_Storage.txt` (`fa=msdc`), `APK_FACTORY_MODE.txt`, `APK_FACTORY_PCCAM.txt`.
- U-Boot UART options: ttyS1 on PAD_VSYNC_OUT/PAD_HSYNC_OUT, ttyS2 on PAD_FUART_RTS/CTS, ttyS3 on PAD_FUART_TX/RX (GPS uses `/dev/ttyS3`).

## Heat

- Overheat shutdown is in `libzkgui.so` `ApkBatteryHandle`, called about once a second from `g_ApkMiscTask` (`usleep(1000000)`).
- It reads `/sys/class/power_supply/battery/subsystem/battery/device/ip6303/NTC`, which `ip6303_battery.ko` fills with `g_BatTemp` in °C (via the `ntcMap` table, −30 to 125 °C).
- If the value is above 84 for more than 10 consecutive checks, it calls `ApkPowerOff("temp")`: 85 °C for about 11 s.
- The chip temperature (`/sys/devices/virtual/mstar/msys/TEMP_R`, `ApkGetCPUTemp`) is only read by factory tests.
- The shutdown message `IDS_DS_POWEROFF_HIGHTEMP` is empty in every language except Chinese ("高温，即将关机"); there is no voice prompt.

## GPS and motion sensors (measured on the owner's A800S, 19 Dec 2026, lab11)

- GPS: on `/dev/ttyS3`, held by `cardv`. The chip starts at 9600 baud, 1 Hz; cardv sends `$PCAS02,500` (2 Hz), `$PCAS03,1,1,1,2,1,0,0,0` (sentence mix) and `$PCAS01,5` (115200 baud), then reads at 115200 (camera, lab15 boot log through the mux, 19 Dec 2026). On the bench the chip reports `$GPTXT,01,01,01,ANTENNA OPEN`: no antenna fix indoors. It answers `$PCAS06` with `$GPTXT,01,01,02,SW=URANUS5,V5.3.0.0`. **Corrected 19 Dec 2026:** an earlier version of this page said "Unicore firmware". The evidence points to a CASIC-protocol receiver instead. `$PCAS02` (rate), `$PCAS04` (constellations) and `$PCAS06` (identity) are commands of the CASIC multi-mode receiver protocol of Hangzhou Zhongke Microelectronics, which the AT6558 chip family and modules such as the ATGM336H use; their datasheets point to that protocol document. Unicore's receivers use their own `$CFG…` command set. **Confirmed on the camera (lab15b, 19 Dec 2026):** `$PCAS06,6` answers `IC=AT6558R-5N-32-1C580901`, so the receiver is an AT6558R. The other replies: `$PCAS06,0` gives `SW=URANUS5,V5.3.0.0`, `,2` gives `MO=GB` (GPS + BeiDou), `,3` gives `CI=00000000` and `,5` gives `BS=,`. `,1`, `,4`, `,7`, `,8` and `,9` give no reply.
- Default output: NMEA 4.1 at **2 Hz** (`hhmmss.000` / `.500`), with GPS + BeiDou (`$GNRMC`, `$GNGGA`, `$GNGLL`, two `$GNGSA` with system IDs 1 and 4, `$GPGSV`, `$BDGSV`). That is about 235 bytes an epoch with no fix.
- `$PCAS02,100*1E` switched it to **10 Hz**: a steady 10 fixes a second for 10 s, measured without a fix. `$PCAS02,500*1A` put it back to 2 Hz. Nothing was saved (`$PCAS00` was not sent), so a power cycle restores the default. 10 Hz with a fix and moving is not measured yet.
- The stock GPS log (`GPSData*.txt`) records once a second, in whole seconds, so it uses half the chip's default rate.
- Accelerometer: **mCube MC3413** on i2c-2 at 0x4c (product code `0x3B` = 0x10). It is driven by `comGsnr.ko` (`/dev/gsensor`, `I2C_NUM=2`, `LEVEL=1`). Decoded against the MC3413 datasheet (APS-048-0029 v1.7 §11; `perf/src/accel.rs`):
  - MODE `0x07` = 0xc1: WAKE, interrupt pin push-pull, active high.
  - SRTFR `0x08` = 0x00: **32 Hz** output data rate, tap detection off.
  - OUTCFG `0x20` = 0x04: **±2 g, 12 bits, 1024 LSB/g**.
  - Samples are in `0x0D`–`0x12`, little-endian 16-bit.

  ±2 g clips any axis above 2 g. That is enough for braking and cornering plus gravity, but not for kerb strikes.
- The `da380_acc` entry at i2c-2 0x27 is a driver candidate with no chip behind it: reads time out and `i2cdetect` sees nothing there.
- No gyro chip answers on I2C. `mi_gyro.ko` and `/dev/mi_gyro` are loaded anyway.
- Other I2C devices: GT911 touch at i2c-0 0x5d, and the IP6303 power chip at i2c-2 0x30 (in use).

## Performance mode: camera checks

**Run on lab15b (19 Dec 2026, bench, GPS antenna open, so no fix).** The image is api-core with `DTT_LAB_GPS_MUX=1`, so the mux is in cardv's exec from boot; cardv is never restarted.
- The `/pkg` override planned below cannot work. The rootfs is an initramfs, and cardv's exec starts with `/bin/sh /usr/sbin/dtt-watermark`, which `pkg_override` cannot replace. So the mux went in through a lab image instead.
- pty: `/dev/ttyS3` → `/dev/pts/1`, the UART is at `/dev/dtt-gps-uart`, and cardv holds the pty (fd 23). `GPSData000008.txt` keeps growing and recording keeps going. The first lab15 image opened the UART at 115200 and got no lines (perf/README.md "GPS mux"); lab15b follows cardv's `$PCAS01,5`.
- Rate: 2 Hz by default (20 `$GNRMC` in 10 s). A `rate 10` lease gives 10 Hz (110 in about 11 s), and the rate goes back to 2 Hz when the lease is released. Without a fix the chip's RMC has no time, so the mux cannot decimate: cardv got every line while 10 Hz was on. With a fix this needs checking again.
- Identity: AT6558R (above).
- Constellations: below.
- Not run: 10 Hz with a fix, bytes per epoch while moving, and the burnt-in speed. These need a fix.

The plan as first written: Rules: no `$PCAS00` (save to flash) at any point, and no writes to the MC3413.

**GPS identity.**
- Send `$PCAS06,0` … `$PCAS06,5` through the mux socket and record the `$GPTXT` replies.
- Catch the boot banner by reading the UART during a cold power-up.
- Expected for a CASIC chip: `MA=CASIC`, `IC=AT6558…`, `SW=URANUS5…`.

**10 Hz under load.** With a fix and moving, check four things at `$PCAS02,100`:
- that 10 Hz holds (`perfd gps --rate 10 --seconds 60`);
- the bytes per epoch;
- that the 115200 baud UART keeps up (it carries about 11.5 KB/s; GSV for three constellations at 10 Hz is the risk);
- that cardv's log still gets its 1 Hz from the 2 Hz decimated copy.

**pty sharing with cardv.** cardv is never stopped, started or restarted within a boot: on lab14 a cardv restart ended in an SD mount failure (`SD0=NEEDFORMAT`) and an unclean reset (CAMERA-ISSUES R4). So the mux goes in at boot:
1. Install a `/pkg/a/bin/cardv-wrapper` override that adds `--gps-mux`.
2. Check there is no `FW_*.bin` on `/mnt/mmc`, then run `dtt-supervisor ctl reboot`. cardv starts fresh under the mux.
3. Run the checks:
   - `devpts` is mounted;
   - `/dev/ttyS3` is a symlink to the pty and the UART is at `/dev/dtt-gps-uart`;
   - cardv holds the pty and keeps logging (`ls -l /proc/<cardv>/fd`, `GPSData*.txt` growing);
   - the burnt-in speed still updates.
4. Remove the override and reboot the same way, then confirm `/dev/ttyS3` is the plain UART again.

If the camera is not back within 5 minutes of a reboot, stop.

**Accelerometer rate.**
- Read `0x0D`–`0x12` in a loop with combined `I2C_RDWR` transfers, alongside `comGsnr`. Count distinct samples a second (duplicates mean the loop outran the 32 Hz ODR).
- Record the transfer time and any EBUSY or NAK errors while cardv's driver polls.
- No register writes: the rate cannot go above 32 Hz without changing SRTFR, which belongs to cardv's G-sensor.
- So fused output runs at 32 Hz, not the 100 Hz first asked for.

## Constellations

**Observed (bench, no fix, 19 Dec 2026):** GPS + BeiDou. Two `$GNGSA` with system ids 1 and 4, `$GPGSV` and `$BDGSV`, and no `$GLGSV`.

CASIC `$PCAS04,<n>` selects the constellations, and the change is volatile when `$PCAS00` is not sent:

| n | Constellations |
|---|---|
| 1 | GPS |
| 2 | BeiDou |
| 3 | GPS + BeiDou (the power-on mode here) |
| 4 | GLONASS |
| 5 | GPS + GLONASS |
| 6 | BeiDou + GLONASS |
| 7 | GPS + BeiDou + GLONASS |

No Galileo value is known for this firmware.

**Checked on lab15b (bench, no fix):**
- `mode 7` gives `MO=GBR`, and `$GLGSV` appears next to `$GPGSV` and `$BDGSV`.
- `$PCAS04,8` to `,15` are acknowledged by the mux but ignored by the chip. Tried after mode 7, it stays `GBR`. Tried from mode 3 (`8`, `12`, `15`), it stays `GB`. No `$GAGSV` ever appears.
- So this AT6558R firmware has no Galileo. `mode chip` puts back `MO=GB`.

**Planned check (bench, through the mux):**
1. Record the current mode (the GSA system ids and GSV talkers).
2. `mode 7`: check whether `$GLGSV` and a GSA with system id 2 appear, and whether 10 Hz still holds.
3. Try `$PCAS04` values above 7 for a Galileo option, looking for `$GAGSV` or system id 3.
4. Restore with `mode chip` (`$PCAS04,3`).

**Drive (needs the owner):**
- Run `perfd gps --rate 10 --alternate gps_bds,gps_bds_glonass --every 60 --seconds 1800 --log /mnt/mmc/DTT/gnss.csv`. It logs a row a second with satellites used and in view per system, HDOP, GST accuracy and the time to the first valid fix after each switch.
- The mode with more satellites used and lower HDOP, while still holding 10 Hz, becomes the Performance default (API.md §17.7). Until then the default is `chip`.

## Above 10 Hz (GPS only?)

The owner heard that the chip "goes past 10 Hz on GPS only". What the sources say (19 Dec 2026):
- **Confirmed (vendor documents).** The AT6558R datasheet gives "定位更新率 1Hz (最大 10Hz)", and the AT6558 datasheet gives "Maximum 10Hz". The CASIC protocol specification lists `$PCAS02` intervals 1000, 500, 250, 200 and 100 ms only, and says nothing about a faster rate with fewer constellations. Its `$PCAS03` has eight fields (GGA, GLL, GSA, GSV, RMC, VTG, ZDA, TXT) and no GST.
- **Hearsay.** A Bangle.js 2 forum user (AT6558, firmware V4.2.0.3, not our URANUS5 V5.3.0.0) reports that the binary CFG-RATE command accepted 1000, 500, 200, 100 and 50 ms ("yes, 20Hz!") and NACKed everything else. That is an ACK only: nobody counted 20 fixes a second.
- **The likely source of "past 10 Hz on GPS only".** That rule is u-blox's. The M8 family is up to 18 Hz on one GNSS and 10 Hz on several. Nothing found says the same for CASIC chips.
- **So:** possible, undocumented, and to be measured (on the bench the chip ignores `$PCAS02` at 50 and 40 ms: "Bench result" below). perf supports 20 and 25 Hz as an explicit profile (`rate 20|25 gps` on the mux, `gps rate 20|25` on perfd). It is GPS only and puts everything back afterwards. The mux's `measured_hz` shows whether the chip obeys.

**Line load at 115200 baud (about 11,500 bytes/s)**, with a fix and estimated sentence lengths (GGA ~78, GLL ~50, GSA ~65 per system, RMC ~72 bytes, GSV ~70 per four satellites):

| Sentences | Per epoch | 10 Hz | 20 Hz | 25 Hz |
|---|---|---|---|---|
| cardv's set, GPS + BeiDou (GSV every 2nd epoch) | ~540 B | 5.4 KB/s (47%) | 10.8 KB/s (94%) | too much |
| cardv's set, GPS only | ~370 B | 3.7 KB/s | 7.4 KB/s (64%) | 9.3 KB/s (80%) |
| high-rate profile: GGA, GSA, RMC, GSV every 5th epoch, GPS only | ~260 B | 2.6 KB/s | 5.2 KB/s (45%) | 6.5 KB/s (56%) |

cardv's decimated copy is two epochs a second whatever the rate (`.000` and `.500`; at 25 Hz, `.000` only, since `.500` is not an epoch). It goes over the pty, which has no baud limit. GSV every fifth epoch still reaches cardv at 20 Hz. Without a fix the epochs carry no time; the mux then keeps one in rate/2, so cardv still gets about 2 Hz.

**Bench check (`perf/camera/high-rate-check.sh`; result below).** Ten seconds each of 10 Hz in the chip's mode, 10 Hz GPS only, 20 Hz and 25 Hz in the profile, counting RMC a second, bytes a second and the mux's status. Then it checks that 2 Hz and `MO=GB` came back. The reboot afterwards is `dtt-supervisor ctl reboot`, after checking that there is no `FW_*.bin` on the card. The settings are volatile anyway.

On lab15b, whose cardv-wrapper has the old mux, the check runs without a flash: `perf/camera/high-rate-standalone.sh`.
1. Copy `/tmp/perfd`, the check and the runner first.
2. Run `dtt-supervisor ctl stop cardv`. Stop only; never restart cardv in the same boot (CAMERA-ISSUES R4).
3. The runner waits until cardv and cardv-wrapper are gone and `/dev/ttyS3` is the plain UART again.
4. It starts `perfd mux`, a mux of its own. That mux sends `$PCAS01,5` at 9600 and moves to 115200, as cardv does.
5. It runs the check, logging the SoC temperature (`TEMP_R`) before each step.
6. It stops the mux, which puts back 2 Hz, cardv's sentence set and `$PCAS04,3`, then removes the `/tmp` files.
7. Then `dtt-supervisor ctl reboot`.

cardv is critical, so the supervisor lets the watchdog reset the board 300 s after it stops (`critical_down_reset_s`). From stop to reboot must therefore stay well under that: the runner waits at most 30 s and runs the mux for at most 120 s. cardv does not record meanwhile.

**Is the no-fix rate a valid proxy?** Only one way round:
- If the chip ignores `$PCAS02,50` without a fix, it is very unlikely to take it with one, because command parsing does not depend on the fix.
- If it does output 20 epochs a second without a fix, that shows the command is taken and the mux, the line and cardv's copy cope. It does not show 20 real fixes a second. Without a fix the chip is not solving positions (no tracking or PVT load), and the sentences are about half as long.
- A drive is needed. It has to show RMC a second with a valid fix, and that consecutive fixes are independent: speeds that change each epoch, not interpolated steps. It also has to measure bytes a second with full sentences.

**Bench result (lab15b, 19 Dec 2026, 14:13 UTC; standalone runner, no fix, open antenna).** The chip ignores 50 and 40 ms. Stop to reboot took 75 s.

| Step | RMC/s | Bytes/s | Lines/s | Mux status |
|---|---|---|---|---|
| before (`PCAS06,2`) | 2 | 470 | 12 | rate 2, `MO=GB` |
| 10 Hz, chip's mode | 10 | 2,350 | 60 | measured 10.0 |
| 10 Hz, GPS only | 10 | 1,810 | 45 | measured 10.0, constellation 1 |
| 20 Hz, profile (`$PCAS02,50`) | 2 (4 in the first second) | 258–302 | 6–7 | measured 2.0, profile `gps_high_rate` |
| 25 Hz, profile (`$PCAS02,40`) | 2 | 258–302 | 6–7 | measured 2.0, profile `gps_high_rate` |
| after (`PCAS06,2`) | 2 | 470 | 12 | rate 2, `MO=GB`, profile `normal` |

In the profile, the trimmed sentence set took (6–7 lines a second at 2 Hz: GGA, GSA and RMC each epoch, GSV every fifth), but the rate stayed at the 500 ms set before it. By the proxy argument above, `$PCAS02` below 100 ms is not worth a drive on this firmware (URANUS5 V5.3.0.0). The binary CFG-RATE that the Bangle.js report used is untried. With cardv stopped, the SoC went from 88 °C to 81 °C in 10 s and to 79 °C at 65 s.

## Display

- `fbdev.ini`: 896×512, two buffers, GOP overlay; formats ARGB8888/4444/1555 with colour key.
- `cardv` drives the video through `MI_DISP_EnableVideoLayer`/`MI_DISP_BindVideoLayer`; the UI (`libzkgui.so`, FlyThings) draws in software with FreeType, libpng and libjpeg. No `libmi_gfx` (2D engine) is shipped.

## Security problems in stock

- `rcS` starts `busybox telnetd` on every boot; root has a DES-crypt password hash.
- `customer/ssh/etc/ssh_host_*_key` are identical in 2.2.30 and 2.2.31, so presumably shared by every unit.
- Config.cgi enforces a signkey check (`APKCheckMd5`/`ApicalCheckMd5Simplify`); camweb does not use the CGI.

## 2.2.30 → 2.2.31

The only functional change: `libzkgui.so` raises the year cap from 2026 to 2037 (years above 2026 used to fall back to 2021; the date picker allowed 2021–2026). The rest is build stamps and a kernel/U-Boot rebuild from SDK commit g3007c27 → g084bb1f.

## Known images (checked 18 Dec 2026)

70mai ships firmware only through its app's OTA; there is no official download page. Newest official version found: 2.2.31ww (the 70mai app offered the same image on 18 Dec 2026). Images are kept outside the repo.

| Build | PackTime | `FW_DR2800.bin` sha256 | Source |
|---|---|---|---|
| Stock 2.2.31ww (OTA capture) | 20260204112820 | `82f36778c2e80f1750edef8a31dd8f2bad3a89b8b0eeb9ae26d7579be677ef5c` | 350d repo `Firmware/FW_DR2800_2.2.31ww_OTA.zip`. **Confirmed stock on 18 Dec 2026:** byte-identical to the file the 70mai app (`com.banyac.midrive.app.intl`) downloaded for the owner's camera, `Android/data/…/files/ota/dashcam/OTA_1174_FULL_39001003user_2.3.31ww_full.bin` (the app labels it 2.3.31ww). |
| 350d custom 2.2.31ww, 24 Aug 2026 (newest) | 20260824145138 | `fe932ca8ff964bf2d69d1d824f7544345018e5152f86b05a57905e4a07ad3707` | 350d repo `Firmware/FW_DR2800_2.2.31ww.zip` |
| 350d custom 2.2.31ww, 21 Aug 2026 | 20260821121436 | `3bf2c8cd860d3655731a70e2ad474fa92ff295e7cd96d4e63a09233432feb5c2` | 350d GitHub release `2.2.31ww` |
| hsnk2011 "official 2.2.31ww recovery" (modified, not stock) | 20261104191919 | `abb84b70c7a0c2bf680b32f31ea9e1638b1b6522cc350c7a89d84b3c79a36d51` | hsnk2011/70mai-a800s-map-firmware v3.9.1 |

What the comparison showed:
- All four have a valid `MYMD5` trailer.
- Split per partition with `fwtool split` (`tools/firmware`), CIS, IPL, IPL_CUST, UBOOT, KERNEL and the `edog`/`miservice` volumes are identical across all four. The non-stock builds change only customer, MISC and rootfs.
- So any of these images rewrites the same boot chain on update.
- Match the camera's `fw_printenv` `PackTime` against this table to identify the installed build (PHASE0.md step 8).

