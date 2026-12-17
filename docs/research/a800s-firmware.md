# A800S stock firmware: findings

Source: official `FW_DR2800.bin` 2.2.30ww and 2.2.31ww (packed 2026-02-04), split with `tools/firmware/split.py`. Firmware images are not in this repo. Evidence is given as the file and string or function it comes from.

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

## Display

- `fbdev.ini`: 896×512, two buffers, GOP overlay; formats ARGB8888/4444/1555 with colour key.
- `cardv` drives the video through `MI_DISP_EnableVideoLayer`/`MI_DISP_BindVideoLayer`; the UI (`libzkgui.so`, FlyThings) draws in software with FreeType, libpng and libjpeg. No `libmi_gfx` (2D engine) is shipped.

## Security problems in stock

- `rcS` starts `busybox telnetd` on every boot; root has a DES-crypt password hash.
- `customer/ssh/etc/ssh_host_*_key` are identical in 2.2.30 and 2.2.31, so presumably shared by every unit.
- Config.cgi enforces a signkey check (`APKCheckMd5`/`ApicalCheckMd5Simplify`); camweb does not use the CGI.

## 2.2.30 → 2.2.31

The only functional change: `libzkgui.so` raises the year cap from 2026 to 2037 (years above 2026 used to fall back to 2021; the date picker allowed 2021–2026). The rest is build stamps and a kernel/U-Boot rebuild from SDK commit g3007c27 → g084bb1f.
