# camweb: local web app for the 70mai A800S

A telemetry-free replacement for the 70mai phone app, for the **A800S (DR2800)**. It runs on the
camera itself, so you open it in any phone or laptop browser connected to the camera's Wi-Fi:

```
http://192.168.1.1:8080/      (hotspot mode; in STA mode use the camera's IP)
```

No account, no cloud, no analytics, no third-party code. The page is served from the camera and
the browser enforces a Content-Security-Policy that blocks connections to anything else.

## Features

| Official app | camweb |
|---|---|
| Live view, front and rear | ✅ RTSP from the camera remuxed to fragmented MP4 (Media Source Extensions) |
| Take photo, start/stop recording | ✅ |
| Album: loop, emergency, parking, time-lapse, photos; front/rear | ✅ thumbnails from the camera's low-res preview stream, play, download, delete, multi-select |
| Settings (resolution, codec, clip length, audio, parking mode, G-sensor, ADAS, watermarks, screen, volume, voice, language, time zone, Wi-Fi at boot…) | ✅ same property names and values as the official app |
| Time sync from phone | ✅ |
| Wi-Fi name and password | ✅ via the custom firmware's `config.txt` (also STA mode, telnet, FTP, GPS time sync) |
| Format SD card, factory reset, restart | ✅ |
| Firmware update | ✅ upload any `FW_DR2800.bin` (installed on the next restart) |
| GPS track ("wheel path") | ✅ drawn without map tiles; GPX export |
| Raw settings editor | ✅ extra: view and edit every nvconf value |
| Cloud, community, account, remote access | ❌ deliberately left out |

## Requirements

* A800S running the **350d custom firmware** (<https://github.com/350d/70Mai_A800S_Firmware>), which
  runs `autorun_*.sh` scripts from the SD card at boot. Stock firmware doesn't run user code.
* A browser with Media Source Extensions for live view: Safari 17.1+ on iPhone, Chrome/Edge/Firefox
  on Android and desktop. Rear-camera live view and 4K originals are H.265; Firefox can't decode
  those, while Safari and Chrome with hardware HEVC can.

## Install

```sh
./build.sh                       # cross-compiles dist/camweb/camweb for ARMv7
```

Copy the contents of `dist/` to the root of the SD card:

```
/autorun_camweb.sh
/camweb/camweb
```

Restart the camera, join its Wi-Fi and open `http://<camera-ip>:8080/`. The autorun script copies
the binary to `/tmp` (RAM) and starts it on every boot. Logs go to `/tmp/camweb.log`
(telnet in to read them).

**Optional password:** add `camweb_password=<something>` to `config.txt` (or set it on the Device
tab). The browser will then ask for it (any user name).

## How it talks to the camera

camweb doesn't use the vendor's `Config.cgi`. That CGI requires per-request signatures tied to the
official app's pairing. camweb runs on the camera as root and does the same work directly. Everything
below was taken from firmware 2.2.31ww and the official app's DR2800 configuration:

* **Settings:** `nvconf set 0 Camera.Menu.<key> <value>`, then `MenuSet <prop>=<value>` written to
  `/tmp/cardv_fifo`, which is exactly what `Config.cgi` does. Property names and allowed values are in
  [`settings.go`](settings.go).
* **Recorder:** `rec 0/1`, `capture`, `app 14` (format), `FactoryReset 0`, `rtsp 1/0` on the FIFO.
* **Live:** live555 RTSP at `rtsp://127.0.0.1/liveRTSP/av4` (front) / `av5` (rear), TCP-interleaved.
  camweb turns the streamer on while someone is watching and off 20 s after the last viewer leaves.
* **Files:** `/mnt/mmc/{Normal,Event,Parking,Lapse,Photo}/{Front,Back}`, with low-res previews in
  `.s_Front`. Only these folders and `GPSData*.txt` are reachable over HTTP. Files modified in
  the last 90 s are protected from deletion while recording.
* **Time:** sets the system clock to the phone's local wall-clock time (the camera keeps local time).
* **Firmware:** validated (`#PackTime …,spinand` header, size), staged as `.FW_DR2800.bin`,
  renamed to `FW_DR2800.bin`, plus `FORCEUPD.txt` if requested.

## Development

```sh
go test ./...                              # needs ffmpeg/ffprobe for the media tests
go run . -mock -listen 127.0.0.1:8080      # simulated camera: ffmpeg-made SD card + fake RTSP (H.264 front, H.265 rear)
```

The tests cover SPS parsing, RTP depacketizing (FU-A/STAP-A, H.265 FU/AP, packet-loss resync), the
RTSP client against a fake server, fMP4 output decoded by ffprobe, path restrictions, config.txt
editing, firmware staging and the HTTP API (CSRF header, auth, settings → nvconf/FIFO, Range
requests, delete rules, live stream).

## Limitations

* **Not yet run on a real A800S.** The ARM binary was exercised in an emulated ARMv7 container
  with stubs of `nvconf`, the cardv FIFO and the vendor's default settings store, and the UI and
  live pipeline were tested in WebKit against the simulator. Things to watch on first real use:
  whether the camera's RTSP stream needs `rtsp 1` (use `-rtsp-control=false` if live view interferes),
  the exact output format of `nvconf get`, and how `app 14` (format) behaves.
* `ParkingLimitHours` and `SpeedCamAlert` exist only on some firmware builds.
* GPS log columns beyond time/fix/lat/lon are undocumented; speed is shown as written by the camera.
* Installing official firmware removes the custom firmware, so camweb stops starting.
* ADAS calibration still has to be done on the camera's screen.
