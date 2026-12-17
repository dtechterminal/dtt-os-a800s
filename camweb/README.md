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
./build.sh                       # cross-compiles dist/camweb/camweb: static ARMv7 (musl) binary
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
  [`src/settings.rs`](src/settings.rs).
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

camweb is Rust (owner decision D3), one crate in the repository's Cargo workspace. The web UI in
`web/` is embedded in the binary at build time (`build.rs`).

```sh
cargo run -p camweb -- -mock -listen 127.0.0.1:8080   # simulated camera: ffmpeg-made SD card + fake RTSP (H.264 front, H.265 rear)
cargo test -p camweb                                   # 41 tests; the media/live ones need ffmpeg and ffprobe
cargo clippy -p camweb --all-targets -- -D warnings
cargo fmt -p camweb --check
./build.sh                                             # release build for the camera
```

`build.sh` builds `--target armv7-unknown-linux-musleabihf` (installed by `rust-toolchain.toml`) and
links with `rust-lld`, which ships with the Rust toolchain, so no cross C toolchain or system-wide
install is needed. Output: `dist/camweb/camweb` (static ELF, ARM EABI5 hard-float, about 1.0 MB)
and `dist/autorun_camweb.sh`.

Command-line flags are the same as before: `-listen`, `-sd`, `-rtsp`, `-rtsp-control`,
`-max-viewers`, `-password`, `-log`, `-mock`, `-mock-dir`.

### Layout

| Path | What |
|---|---|
| `src/main.rs`, `src/cli.rs` | flags (Go `flag` syntax and usage text), logging, runtime |
| `src/server.rs`, `src/router.rs` | HTTP server, security headers/CSP, Basic auth, CSRF header, ServeMux-style routing (307 clean-path redirects, 405 + `Allow`) |
| `src/api.rs` | the `/api/*` and `/media/*` handlers |
| `src/state.rs` | shared state passed to handlers (no globals) |
| `src/device/` | camera access: `real.rs` (nvconf, cardv FIFO, `/proc/mounts`, …), `mock.rs` (simulated camera), `nvconf.rs` (output parsing) |
| `src/live/` | RTSP client (TCP-interleaved), RTP depacketizer, SPS parsing, fMP4 muxer, live manager (viewer limit, `rtsp 1/0` with 20 s off-delay), fake RTSP server for mock mode and tests |
| `src/files.rs`, `src/gps.rs`, `src/configtxt.rs`, `src/firmware.rs`, `src/settings.rs` | SD-card files, GPS logs, `config.txt`, firmware staging, settings schema |
| `src/serve_content.rs`, `src/static_files.rs` | file responses with Range/If-Range and the conditional headers; embedded UI |
| `src/httputil.rs`, `src/gojson.rs`, `src/sys.rs` | Go-compatible JSON output and request decoding, query parsing, time and syscalls |
| `src/for_core/` | clip-name and GPS-line parsing, kept apart so they can move to `core/` (dtt-core) |
| `tests/` | `api.rs`, `media.rs`, `unit.rs`, `live_manager.rs`; `data/go_json_decode.json` |

### HTTP stack and memory

hyper 1.x (HTTP/1.1 server only) on a single-threaded tokio runtime, with a blocking pool of at
most 8 threads (256 KiB stacks) for SD-card, nvconf and FIFO work. Files and live video are
streamed through small bounded channels (64 KiB chunks), so memory does not grow with file size or
viewer speed. Frameworks on top of hyper (axum, actix-web) add layers and dependencies this API does
not need; thread-per-connection servers (tiny_http) cannot do the long-lived live response cheaply.
Every dependency is MIT or Apache-2.0 (or dual-licensed with one of them): base64, hyper,
hyper-util, libc, serde, serde_json, tokio and their dependencies.

Measured peak RSS (release build, macOS arm64, mock mode, 18 Dec 2026): **15.7 MiB** while serving
two live viewers (front H.264 and rear H.265, 200 fragments each) and two concurrent downloads of a
100 MiB clip. That includes mock mode's in-process fake RTSP server and its 5.3 MB of test video.
The Go version measured 29.1 MiB under the same load. Budget: 30 MB (PLAN.md §7). Not yet
measured on the camera.

## Port from Go: status and evidence

The Go version was the behaviour reference until the Rust port reached parity; it was then deleted
(D3). Evidence, 18 Dec 2026:

* **Go test suite** run once as the baseline (Go 1.27.3): 15 tests passed. Every Go test has a Rust
  counterpart (`TestSPSParsing` → `sps_parsing`, `TestDepacketizer*` → `depacketizer_*`,
  `TestRTSPClientAgainstFakeServer`, `TestFMP4Decodes` (ffprobe), `TestConfigTxtUpdate`,
  `TestResolveMediaPath`, `TestNvParsing`, `TestStageFirmware`, `TestDeleteMediaRules`,
  `TestGPSParse`, `TestAPISettingsAndActions`, `TestAPIFilesAndMedia`, `TestAPIAuth`,
  `TestAPILiveStream`), plus tests for what Go took from its standard library: Range and
  conditional requests, routing and redirects, flag parsing, JSON encoding and request decoding
  (235 cases recorded from the Go decoder in `tests/data/go_json_decode.json`), and the contract
  vectors in `contracts/vectors/`.
* **Side by side in mock mode:** both binaries on copies of the same simulated SD card, 199 requests
  covering every endpoint (status, settings, nvconf, actions, time, files and summary, delete with
  the 90 s rule, media and Range/If-Range/conditional requests, static files, routing edge cases,
  405/307/404, CSRF, config.txt, GPS, firmware upload, debug FIFO log). Status, headers (except
  `Date` and transfer framing) and bodies were compared after normalising clock values: **199 of
  199 identical**, and the SD cards were byte-identical afterwards. Basic auth was compared
  separately (401/200/403 cases): identical.
* **Live stream:** 60 fragments per camera from both servers: the framed message sequences (meta,
  init, key and normal fragments) and the resulting fMP4 files are **byte-identical**. ffprobe on
  both: H.264 Main 1280×720 25 fps and HEVC Main 1280×720 25 fps, 60 frames each, no decode errors.
* **ARMv7 build:** the static binary from `build.sh` was run in an emulated `linux/arm/v7` container
  in mock mode and compared with the Go binary the same way: identical except the SD-card path in
  two error messages (`/sd` in the container), and the live fMP4 output is byte-identical.

Differences that remain, all deliberate or outside what clients see:

* Transfer framing and header order: Go sent bodies over 2 KB chunked and sorted header names;
  camweb sends `Content-Length` and its own header order. Header values are the same.
* `PUT /api/config` with several new unknown keys appends them in sorted order (Go: random map order).
* Rejected firmware uploads: Go answered 400 and closed the connection after reading 256 KB, so
  clients could see a reset instead of the response; camweb reads (and discards) the rest of the
  upload, up to the 96 MiB limit, and the client gets the 400.
* Content types come from a fixed table (`.mp4` video/mp4, `.ts` video/mp2t, `.mov`
  video/quicktime, `.txt`, `.jpg`, UI files). Go used the system's `mime.types` and content
  sniffing, so on a camera without `/etc/mime.types` Go may have sent `.ts`/`.mov` differently.
* Writing to a full cardv FIFO returns an error at once (Go's runtime poller waited for space).
* A GPS point with a non-finite number is sent as `null` (Go failed to encode and sent an empty 200).
* Error messages that quote operating-system or `exec` errors follow Go's wording but are not
  guaranteed to match it word for word. JSON error messages escape unassigned Unicode code points
  differently (no Unicode tables in the binary).
* A `Range` header with more than one range is ignored (whole file, 200), as in the Go binary built
  with Go 1.26+ (the `go 1.22` module defaulted to `httpservecontentmaxranges=1`). A Go binary built
  with Go 1.25 or older would have answered multipart/byteranges.

## Limitations

* **Not yet run on a real A800S.** The earlier Go binary was exercised in an emulated ARMv7
  container with stubs of `nvconf`, the cardv FIFO and the vendor's default settings store, and the
  UI and live pipeline were tested in WebKit against the simulator. The Rust binary has the same
  behaviour (see above) and was run in mock mode in an emulated ARMv7 container. Things to watch
  on first real use: whether the camera's RTSP stream needs `rtsp 1` (use `-rtsp-control=false`
  if live view interferes), the exact output format of `nvconf get`, and how `app 14` (format)
  behaves.
* `ParkingLimitHours` and `SpeedCamAlert` exist only on some firmware builds.
* GPS log columns beyond time/fix/lat/lon are undocumented; speed is shown as written by the camera.
* Installing official firmware removes the custom firmware, so camweb stops starting.
* ADAS calibration still has to be done on the camera's screen.
