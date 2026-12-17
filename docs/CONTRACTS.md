# Shared identifiers

Names every component and the app agree on. Change them here first.

| Identifier | Value | Used by |
|---|---|---|
| Camera hotspot SSID | `DTT-A800S-XXXX` (last 4 hex of the Wi-Fi MAC) | netd, app (CDM filter), shell (pairing screen) |
| Hotspot band | 5 GHz, channels 36–48 (FCC grant 5180–5240 MHz); 2.4 GHz fallback channels 1–11 | netd |
| Hotspot security | WPA2/WPA3-PSK, CCMP only, per-camera passphrase exchanged at pairing | netd, app |
| Camera address | `192.168.1.1` on the hotspot; `dashcam.local` via mDNS on home Wi-Fi | netd, app, camweb |
| API port | `8080` (camweb) | camweb, app |
| Pairing code | 6 digits, valid 2:00, shown on the camera display | shell, camweb, app |
| CSRF header | `X-Camweb: 1` on every non-GET request | camweb, app, web UI |
| SD card root | `/mnt/mmc` | recorderd, camweb |
| Recording folders | `Normal`, `Event`, `Parking`, `Lapse`, `Photo`, each with `Front` and `Back`; low-res copies in `.s_Front` | recorderd, camweb |
| Clip name | `%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s`, e.g. `NO20261217-101500-000101F.mp4` | recorderd, camweb, app |
| GPS log | `/mnt/mmc/GPSData*.txt`, lines `ts,status,lat,lon,…` | recorderd, camweb |
| SD recovery image | `FW_DR2800.bin` (+ `FORCEUPD.txt` to force) | owner, updater docs |
| Stock control FIFO (Phase 1 only) | `/tmp/cardv_fifo` | camweb |
| Stock settings store (Phase 1 only) | `nvconf get/set 0|1 KEY [VAL]` | camweb |
