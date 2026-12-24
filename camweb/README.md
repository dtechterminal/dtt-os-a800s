# camweb: local web app for the 70mai A800S

A telemetry-free replacement for the 70mai phone app, for the **A800S (DR2800)**. It runs on the
camera itself, so you open it in any phone or laptop browser connected to the camera's Wi-Fi:

```
http://192.168.1.1:8080/      (hotspot mode; in STA mode use the camera's IP)
```

No account, no cloud, no analytics, no third-party code. The page is served from the camera and
the browser enforces a Content-Security-Policy that blocks connections to anything else.

## API

camweb serves the **v1 API** of [`docs/API.md`](../docs/API.md) under `/api/v1/` and the web UI at
`/`. All protocol logic (request signing and verification, pairing, the events stream, media names,
GPS lines, incident manifests) comes from the shared crate [`dtt-core`](../core/README.md); camweb
has no second implementation of any of it. The old unauthenticated routes (`/api/status`,
`/api/settings`, `/api/nvconf`, `/api/action`, `/api/time`, `/api/files*`, `/media/*`,
`/api/live`, `/api/gps*`, `/api/config`, `PUT /api/firmware`, `/api/debug/fifo`) and the HTTP Basic
`camweb_password` are gone (API.md §13); any other `/api/*` path is a JSON 404.

| Area | Endpoints | Phase 1 (stock `cardv`) | Mock mode |
|---|---|---|---|
| Discovery | `hello` | yes | yes |
| Pairing | `pair/start`, `pair/finish`, `pair/confirm` (QR code or code, button approval; hotspot only) | yes | yes |
| Browser sign-in | `web/login`, `web/logout` (cookie session) | yes | yes |
| Status | `status`, `events` (WebSocket), `events/history` | yes (sampled from the stock recorder) | yes |
| Live | `live/{front,rear}` | yes (stock RTSP) | yes (fake RTSP) |
| Files | `files`, `files/summary`, `files/delete`, `media/{path}`, `gps`, `gps/{name}/points` | yes | yes |
| Settings, actions, time, clients | `settings` (GET/PATCH), `actions/{name}`, `time`, `clients` | yes | yes |
| Home still | `still/{camera}` | no: `still` absent, 501 | ffmpeg-made JPEGs |
| Thumbnails | `thumb/{path}` | no: `thumbs` absent, 501 | ffmpeg-made `.t_` JPEGs |
| Fragment index | `index/{path}` (API.md §8.8) | no: `clip_index` absent, 501 | yes, but the mock's own clips are not fragmented: 422 |
| Mark, not an event | `moments`, `files/not-event` | no: `moments`, `not_event` absent, 501 | simulated |
| Incident hashes | `manifest/{path}` | no: `incident` absent, 501 | signed manifests (all fragments `catch_up`) |
| Network | `network`, `network/home`, `network/hotspot/rotate` | no: `network` absent, 501 (needs `netd`) | simulated |
| Update | `update`, `update/package/{sha256}`, `update/install` | with `-updater-socket` (services.toml): upload staged on the card or in `/data/update`, verify and install by `dtt-updater` (`src/v1/updater.rs`, started on demand with `-updater-on-demand`); without it absent, 501 | simulated |
| Camera screen settings | settings `driving_view`, `driving_keys` and `language` (group `Camera screen`, API.md §10.1): validated here, forwarded to the shell's socket (`-shell-socket`, default `/run/dtt/shell.sock`; `none` turns them off), which owns `/data/shell.json` and shows a change at once. While the shell does not answer, `GET` leaves the group out and a `PATCH` naming it is refused (503 `camera_unavailable`) before anything is applied | yes, with cardv or recorderd as the recorder | in memory |
| Language of the screen | `screen/language` (GET/PUT, API.md §10.8): the pack's header and checksum are checked here, the rest by the shell; kept as `<data>/language.dttlang`. Not offered with `-shell-socket none` | yes | yes |
| Start picture | `start-picture` (GET/PUT/DELETE, API.md §10.7): the finished file, checked and kept as `<data>/start-picture.bin` for the shell | yes | yes |
| Speed cameras | `speedcams` (GET/PUT), `speedcams/voice` (GET/PUT), settings `speedcam_*` (API.md §18) | yes: stored in `/data/speedcams` for speedcamd (speedcam/README.md), with cardv or recorderd as the recorder | yes (`<data>/speedcams`) |
| Performance, telemetry | `performance/*`, `telemetry/{clip_id}` (API.md §17, §8.7) | with `-perfd-socket /tmp/perfd.sock`: proxied to perfd (perf/README.md); off without it. The camera adds `-perfd-on-demand`: camweb asks the supervisor `start:perfd` (`-supervisor-socket`, default `/run/dtt/supervisor.sock`) when Performance is wanted (an events connection with `?performance=1`, a Performance request in the last minute, or an armed test or lap session) and perfd does not answer, and lets go of perfd otherwise, which then exits when idle. The section reads `inactive` while perfd is stopped that way, `unavailable` only when it did not start within 10 s. Only `performance` is offered then, not `telemetry` (perfd writes sidecars only when it runs while recording) | perfd and a simulated GPS run in-process (off with `-mock-phase1`) |

`hello.features` lists what the build can do and clients hide the rest. `-mock-phase1` runs the
simulator with only the Phase 1 features, to develop against what the real camera will report.

**Home still in Phase 1.** API.md §6 wants one frame of the low-resolution stream through the
hardware JPEG encoder. The stock recorder offers no such source: it has no preview-JPEG output,
and its `capture` command writes a full-resolution photo to the SD card (SD wear, an entry in the
album, seconds of latency). Decoding the RTSP stream and re-encoding on the camera's CPU is ruled
out. So Phase 1 reports `still` as absent (501 `not_supported`); clients use live view on tap.
`recorderd` (Phase 2) will provide the real source. Mock mode encodes 8 frames per camera and size
once with ffmpeg and cycles through them, one per second while recording, with the §6 headers
(`ETag "<counter>-<size>"`, `Dtt-Captured-At`, `Dtt-Refresh-S`, 304).

### Pairing, sign-in and the camera display

Phones pair by scanning the QR code on the camera display, or by typing the 6-digit code and the
passphrase shown under it; the camera then asks for a button press to approve the named phone,
showing a 4-digit check code the phone shows too (API.md §3, UI-12). The hotspot keeps its
passphrase throughout. Phones sign every request. Browsers have no WebCrypto on a plain-HTTP page,
so they sign in with a separate 6-digit code and get an `HttpOnly; SameSite=Strict` cookie (§4.6);
the camera stores only its SHA-256.

**Hotspot details.** The QR code and the pairing bundle carry the hotspot's SSID, BSSID, passphrase
and security type. camweb gets them through the `HotspotSource` trait (`src/hotspot.rs`). On the camera,
`NetdHotspot` asks netd (`{"v":1,"cmd":"hotspot"}` on `/run/netd/netd.sock`, `-netd-socket PATH`,
`-netd-socket none` to skip) at start, then holds a `subscribe` connection and asks again on
every `hotspot` event (rotation, applied, state, channel: events never carry the passphrase) and
after every reconnect (netd restarted or dropped it; retried after 0.5 s, doubling to 5 s). So
nothing is polled; it keeps the last good answer and lets the
`-hotspot-*` flags below win field by field. camweb must be able to open the socket (netd makes it
0600 today: see docs/CAMERA-ISSUES.md). When netd is unreachable, or in mock mode, `StaticHotspot`
reads them once at start: from
`-hotspot-ssid`, `-hotspot-bssid`, `-hotspot-security` (`wpa2-psk`, `wpa3-sae-transition`,
`wpa3-sae`; default `wpa2-psk`) and `-hotspot-passphrase-file` (a file, so the passphrase is not
visible in `ps`), else from the stock configuration (`nvconf` `wireless.ap.ssid` and
`wireless.ap.wpa.psk`, `/sys/class/net/wlan0/address`), else (mock) a stable fake derived from
`camera_id`. Without a BSSID or passphrase there is no QR code (`qr_error` says which flag is
missing) and only the typed code works.

There is no display service (`shell`) yet, so camweb exposes what the display shows through two
local-only mechanisms that `shell` will use:

- **Display file** `/tmp/camweb-display.json` (`-display-file`; mode 0600, replaced atomically),
  rewritten every second while a window is open and once when both close:

  ```json
  {"pairing": {"state": "open", "qr": "DTT1:…", "code": "123456", "code_expires_in_s": 87,
               "attempts_left": 5, "ssid_suffix": "3F9A", "passphrase": "k7m2p-xq4rt-9hnwe-c3vja"},
   "web_login": {"state": "closed"}, "ssid": "DTT-A800S-3F9A", "uptime_ms": 123456}
  ```

  While a phone waits for the button, `pairing` is `{"state": "open", "ssid_suffix": "3F9A",
  "approval": {"state": "pending", "client_name": "Pixel 9 Pro", "check_code": "4821",
  "expires_in_s": 52}}` (`approved` once pressed, until the phone confirms). After a confirm,
  denial or timeout it is `{"state": "closing", "closes_in_s": 3, "approval": {…, "state":
  "approved" | "denied" | "timeout"}}` for 3 s (5 s after a denial or timeout), then `closed`.
  `qr` is missing (with `qr_error`) when the hotspot details are incomplete. Extensions beyond the
  shape agreed with `shell`: `passphrase` (the typed fallback needs it on screen), `qr_error`, and
  `approval.expires_in_s`.
- **Control socket** `/tmp/camweb.ctl` (`-ctl-socket`; Unix stream socket, mode 0600). One command
  per line, one JSON line back: `pair-open` (`{"ok", "qr", "code", "ssid", "passphrase",
  "expires_in_s"}`), `pair-approve` and `pair-deny` (the camera's button), `pair-close`,
  `login-open`, `login-close`, `status` (the display file's content), `clients`, `revoke <kid>`,
  `forget-all` (`{"ok", "revoked", "rotated"}`; `rotated`: netd changed the Wi-Fi passphrase, false
  when it refused or did not answer), `settings` (`{"ok", "values"}`, the values of `GET /api/v1/settings`) and
  `setting <id> <value>` (one setting, validated and applied as `PATCH /api/v1/settings`; the
  camera's Camera menus), `wifi-details` (`{"ok", "ssid", "passphrase"}` for shell's *Wi-Fi details*, which
  shows the passphrase for joining; from netd's `hotspot` answer, else the flags or the stock
  configuration; `{"ok":false,"error":"unavailable"}` while the SSID or passphrase is unknown),
  `watermark` (`{"ok", "on"}`) and `watermark on|off` (`{"ok", "on", "changed"}`) for shell's
  *DTT OS logo* row (the `watermark` setting below).

Until `shell` exists, pair over telnet: `camweb -ctl pair-open` prints the QR code in UTF-8 half
blocks (light modules drawn, so it scans from a dark terminal), the fallback code and the
passphrase; scan it from the app, check the check code in `camweb -ctl status`, then
`camweb -ctl pair-approve` (or `pair-deny`). Browser sign-in: `camweb -ctl login-open`. In mock
mode the codes and the QR payload are also logged, and `POST /api/v1/debug/pairing/open` (returns
`code` and `qr`), `/debug/pairing/approve`, `/debug/pairing/deny` and `/debug/web-login/open`
(loopback only) stand in for the display.

**Back-off.** 10 failed signatures (`bad_signature`, `unknown_key`) from one source address within
60 s block that address for 30 s, doubling per block up to 15 min; blocked addresses get 429
`rate_limited` with `Retry-After` on every signed request (API.md §4.7, `SourceLimiter` in
`src/v1/auth.rs`).

**Bodies that never end.** A phone that walks out of Wi-Fi range sends neither FIN nor RST, and the
camera has nothing to send while it reads a body, so TCP never notices. Every body goes through
`auth::next_data`: 30 s without data is an interrupted upload (400), and a JSON body has 30 s as a
whole (API.md §2.1). An update chunk that ends this way is cut back and the next one is accepted.

**What a stranger can hold.** Someone who knows the hotspot's passphrase but has no key gets the 401
before the body of a request is read (`auth::may_pass`), and at most 24 connections of one address
and 64 in all are kept (`server.rs`). The limit per address is the one that matters: with only the
total, one device could lock the owner out. So that a phone that lost the hotspot a few times does
not run into its own limit, the kernel drops a connection after 60 s without an acknowledgement
(`TCP_USER_TIMEOUT`; the default is about 15 minutes).

### Data directory

`-data` (default `/data`; mock mode: `$TMPDIR/camweb-mock-data`) holds, mode 0700, files 0600, each
written atomically (temp file, fsync, rename, fsync of the directory):

| File | Contents |
|---|---|
| `device.json` | `camera_id` and the device Ed25519 key (signs incident manifests) |
| `clients.json` | paired phones (`kid`, name, API key) and browser sessions (token SHA-256, expiry). A write that failed is tried again every 5 minutes; a revocation that is not on flash yet says `"saved": false` |
| `camweb.json` | camweb's own state: time source, UTC offset, `web_on_home_wifi`, hotspot passphrase (mock only: on the camera netd owns it), installed version (mock) |
| `history.jsonl` | the last 500 stored events (§5.4) |

The stock 350d firmware may have no writable `/data`, so `autorun_camweb.sh` uses `/data/camweb`
when `/data` is writable and `/mnt/mmc/camweb/data` otherwise. On the SD card the keys go with the
card and formatting it unpairs everything. The card is FAT, which has no file permissions: anyone who takes the card out can read the per-phone API keys and the device signing key, and then sign requests as a paired phone. That is acceptable only as a Phase 1 stopgap. From Phase 1's own userland the keys live in `/data` on the UBI `dtt` volume (PLAN §4). *Factory reset* erases the directory (new `camera_id`,
new device key, every client unpaired), `clients.json` first, so that a power cut on the way leaves
no phone paired.

*Factory reset* and *Forget all* also change the hotspot passphrase, and a reset clears the home
network. netd owns both: camweb revokes the keys first, then sends netd `rotate` (reason
`forget_all`) and, for a reset, `home_clear`, with a delay (`apply_in_s`: 2 s for *Forget all*, 5 s
for a reset) so that the answer gets out before hostapd restarts. netd saves the new passphrase
before it answers, so after a power cut the camera starts with one that its screen shows. camweb
waits 6 s for netd (netd itself gives up after 4 s with nothing changed); if the answer was lost it
asks once more which passphrase holds. `rotated` and `home_cleared` say what came of it. The same
holds in boots with the stock recorder; there camweb also resets cardv's settings (`FactoryReset`
on its FIFO) first.

## Requirements

* A800S running the **350d custom firmware** (<https://github.com/350d/70Mai_A800S_Firmware>), which
  runs `autorun_*.sh` scripts from the SD card at boot. Stock firmware doesn't run user code.
* A browser with Media Source Extensions for live view: Safari 17.1+ on iPhone, Chrome/Edge/Firefox
  on Android and desktop. Rear-camera live view and 4K originals are H.265; Firefox can't decode
  those, while Safari and Chrome with hardware HEVC can.

### Without the Android app

What someone with an iPhone or a laptop gets from this page: join the camera's Wi-Fi with the
password from its screen (*Phone › Wi-Fi*), open `http://192.168.1.1:8080/`, and sign in with the
6-digit code of *Sign in a browser*. The session lasts 30 days, for that browser only. After that:

* **Works:** live view of both cameras, photo, start and stop recording, mark a moment; the clips by
  kind with preview, download and delete; every camera setting; clock (set by itself at sign-in when
  the camera's is not set, more than 5 s off, or in another time zone), format, restart, factory reset;
  GPS tracks as GPX; signing out other phones and browsers; installing a downloaded `.dttpkg`.
* **Not there:** home Wi-Fi where netd is not offered; the voice and speed-camera lists (the app
  sends those); Incident packs with their signatures; the start picture; trips on a map; alerts while
  the page is closed; the car's screen.
* **Know:** the camera's Wi-Fi has no internet. An iPhone may ask to leave it: stay. 4K originals
  and the rear live view are H.265, which Safari plays and Firefox does not. *Preview* plays the
  small copy, where a clip has one.
* **Tested** in Chrome on Android against the mock. Not yet in Safari on an iPhone.

## Install

```sh
./build.sh                       # cross-compiles dist/camweb/camweb: static ARMv7 (musl) binary
```

Copy the contents of `dist/` to the root of the SD card:

```
/autorun_camweb.sh
/camweb/camweb
```

Restart the camera, join its Wi-Fi, open `http://192.168.1.1:8080/` and sign in with the code from
`camweb -ctl login-open`. The autorun script copies the binary to `/tmp` (RAM) and starts it on
every boot. Logs go to `/tmp/camweb.log` (telnet in to read them).

## How it talks to the camera

camweb doesn't use the vendor's `Config.cgi`. That CGI requires per-request signatures tied to the
official app's pairing. camweb runs on the camera as root and does the same work directly. Everything
below was taken from firmware 2.2.31ww and the official app's DR2800 configuration:

* **Settings:** `nvconf set 0 Camera.Menu.<key> <value>` (`/customer/wifi/nvconf`, run with
  `LD_LIBRARY_PATH` including `/customer/.vendor/lib` for its glibc; it needs `/dev/shm/sem.sem_nvconf`
  and `/tmp/cgi_config.bin`, `/tmp/net_config.bin` writable), then `MenuSet <prop>=<value>` written to
  `/tmp/cardv_fifo`, which is exactly what `Config.cgi` does. Property names and allowed values are in
  [`src/settings.rs`](src/settings.rs); the v1 setting ids are these property names (API.md §10.1).
* **Restart camera:** `{"op":"reboot"}` to dtt-supervisor (`-supervisor-socket`; services.toml
  grants it), which closes the clips first. camweb's own user may not signal init. Without a
  supervisor (started from the card on stock firmware, as root) it runs busybox `reboot`.
* **Recorder:** `rec 0/1`, `capture`, `app 14` (format), `FactoryReset 0`, `rtsp 1/0` on the FIFO.
* **Live:** live555 RTSP at `rtsp://127.0.0.1/liveRTSP/av0` (front) / `av1` (rear), TCP-interleaved.
  camweb turns the streamer on while someone is watching and off 20 s after the last viewer leaves.
  v1 stop rules: heat step 2 (mock mode only for now, see *recorderd as the recorder*), 5 s without reading, 10-minute sessions, revocation, the rear camera
  gone from the cable (`cameras.rear.state` `absent`).
* **Files:** `/mnt/mmc/{Normal,Event,Parking,Lapse,Photo}/{Front,Back}`, with low-res previews in
  `.s_Front`. Only these folders and `GPSData*.txt` are reachable (`dtt_core::media`). Files
  modified in the last 90 s are `growing` while recording and cannot be deleted. Downloads: 128 KiB
  reads at idle I/O priority, at most 2 at once. recorderd's `sd.state` `slow` does not hold them up: a
  download makes the recorder's writes take longer by itself, and a player would keep stopping
  (only the mock's latency pauses them, up to 30 s). Each has a thread that reads up to 6 chunks
  ahead of the network into the same 6 buffers, so nothing is allocated, cleared or handed between
  threads for a chunk but the chunk itself. Its place is free as soon as the client closes the
  connection, and a third download waits up to 1 s for one. While it is held, camweb holds a shared
  `flock` on `download.lock` beside its control socket: powerd keeps the processor's clock up.
* **Fragment index:** `GET /api/v1/index/{path}` walks a recorderd clip with the reader the clip
  lengths use (`src/files.rs`): one 1 KB read a fragment on the blocking pool, at idle I/O
  priority, stopped (503 `sd_busy`) when the card is about to be formatted, and as soon as
  the client closes the connection. One clip at a time; the next waits up to 3 s.
* **Status:** sampled every 2 s (recording, SD with the 64 MB rule, new Event and Photo files,
  activity, temperatures: SoC from `/sys/class/mstar/msys/TEMP_R`, battery from the ip6303 `NTC`;
  recording from `/tmp/rec_status`, `"1\0"` when recording) and every 10 s (cameras, mode, audio, Wi-Fi), pushed as changed
  sections on the events stream. With recorderd as the recorder the sampler rests while nothing
  uses it, see *recorderd as the recorder*.
* **Clip listing:** `GET /api/v1/files` opens no recording. A page reads each recording folder
  and each sidecar folder of its clips once, asks for the size and date of its own files, and
  reads the first kilobyte of each saved clip's manifest (`reason`). Clip lengths it does not
  know are left out and read afterwards on a thread that exists only for that: one clip at a
  time, newest first, 100 ms apart, nice 19 and idle I/O class, at most 400 waiting. It goes by
  the status's `sd.state` (sampled every 2 s, also when nothing else uses the status; recorderd's own, while with cardv nothing says
  `slow`): while that is `slow` no further clip is opened (after 30 s of it the waiting ones are
  dropped), and in any state but `ok`, `full` and `slow` the clip being read is closed at its next
  read and the rest are dropped. `format_sd` does the same first, waits up to 2 s for the file to
  be closed, and no clip is opened for 30 s, so that the card can be unmounted. Lengths are kept
  in memory only, by size and date of the file.
* **Time:** `PUT /api/v1/time` takes UTC plus offset, sets the system clock to UTC, the RTC
  too if the clock was more than 10 s off (a write costs the recording frames), and writes the zone file `utc_offset_s` in the data directory (CONTRACTS "Camera clock"). In
  recorderd boots camweb asks recorderd (`clock`) at start, after each clock jump and every 30 s
  while the clock has no source, whether GPS set the clock or found it right, and then reports
  `time_source: gps`. The epoch rotates on every set, and when the wall-minus-monotonic
  clock moves by more than 2 s (`clock_jump`).

## Development

camweb is Rust (owner decision D3), one crate in the repository's Cargo workspace. The web UI in
`web/` (plain HTML/JS, no build step) is embedded in the binary at build time (`build.rs`).

```sh
cargo run -p camweb -- -mock -listen 127.0.0.1:8080   # simulated camera: ffmpeg-made SD card + fake RTSP (H.264 front, H.265 rear)
camweb -ctl login-open -ctl-socket <path>             # (or POST /api/v1/debug/web-login/open) sign-in code for the UI
cargo test -p camweb --all-features                   # 56 tests; the media/live ones need ffmpeg and ffprobe
cargo clippy -p camweb --all-targets --all-features -- -D warnings
cargo fmt -p camweb --check
./build.sh                                             # release build for the camera
```

The end-to-end tests (`tests/api.rs`, `tests/api_files.rs`) drive camweb in mock mode with
dtt-core's own blocking client (feature `client`): pairing with the QR code and with the typed
code, button approval and denial through the control socket, the display file, the attempt limits
and the bad-signature back-off (`tests/pairing_qr.rs`), signed requests and their rejections (replay, stale epoch, skew, bad body hash), epoch
rotation, events with resume and replacement, revocation closing sockets with 4002, browser sign-in
with cookie, CSRF and Origin checks, live, Range and If-Range downloads, download slots and SD
latency, delete rules, GPS, settings, actions, network, update and factory reset, and the
mock-only Mark, not-an-event, still and manifest features.

`build.sh` builds `--target armv7-unknown-linux-musleabihf` (installed by `rust-toolchain.toml`) and
links with `rust-lld`, which ships with the Rust toolchain, so no cross C toolchain or system-wide
install is needed. Output: `dist/camweb/camweb` (static ELF, ARM EABI5 hard-float, 1.69 MB; 1.0 MB
before v1, the difference is mostly dtt-core's cryptography) and `dist/autorun_camweb.sh`.

Flags: `-listen`, `-sd`, `-rtsp`, `-rtsp-control`, `-max-viewers`, `-log`, `-mock`, `-mock-dir`,
and new with v1: `-data` (data directory), `-hotspot-ip` (default `192.168.1.1`; the pairing
bundle's address and an allowed `Host`), `-hotspot-ssid`, `-hotspot-bssid`, `-hotspot-security`,
`-hotspot-passphrase-file`, `-netd-socket` (see *Hotspot details*), `-perfd-socket` (Performance; `none` turns it off), `-perfd-on-demand` and `-supervisor-socket` (perfd started on demand; the same socket restarts the camera), `-updater-socket`, `-updater-on-demand` and `-update-data-dir` (updates through dtt-updater, started on demand; the `/data` staging, default `/data/update`, used when the RAM disk `/run/dtt-update` is missing or too small; the card is the last choice, since only root can write it), `-recorderd-live` (live view relays recorderd's API.md §7 frames from its socket instead of remuxing cardv's RTSP stream; for images where recorderd records, docs/RECORDERD-VALIDATION.md G1), `-recorderd` (recorderd is the recorder: see *recorderd as the recorder*), `-ctl-socket`, `-display-file`, `-ctl <command>`
(send one control command and exit), `-mock-phase1`, `-voice-builtin`, `-shell-socket` (the camera screen's settings, above) and `-speedcams-dir` (default `/data/speedcams` on the camera, `<data>/speedcams` in mock mode). `-password` is gone.

`-features LIST` (real camera only) replaces `hello.features` with a comma-separated subset of
the Phase 1 features (`events`, `live`, `files`, `gps`, `settings`, `actions`, `time`, `clients`)
plus `voice`; anything else is refused at start. A feature left out answers 501
`not_supported`. The camera test kit ([tools/testkit](../tools/testkit/README.md)) uses
`-features events,live,files,gps,time,clients,voice`: without `settings` and `actions` nothing
writes the stock settings store in flash (`nvconf set`, `FactoryReset`) or formats the card, and
`voice` stores packs (nothing plays them until `recorderd`).

### Layout

| Path | What |
|---|---|
| `src/main.rs`, `src/cli.rs`, `src/lib.rs` | flags (Go `flag` syntax and usage text), logging, runtime, start-up |
| `src/server.rs`, `src/router.rs` | HTTP server, security headers/CSP, Host allowlist, Origin and `X-Camweb` checks, routing |
| `src/v1/` | the v1 API: `mod.rs` (state, routes, dispatch with `Dtt-Time`/`Dtt-Epoch`, clock watch), `auth.rs` (HMAC via `dtt_core::auth::Verifier`, cookie sessions), `pairing.rs`, `events.rs` (hub, WebSocket connections, status sampler), `listing.rs` (the clip listing), `files.rs` (downloads, delete, thumbnails, GPS logs), `control.rs` (status, history, live, settings, actions, time, network, clients), `update.rs`, `mockrec.rs` (mock-only recorderd features and debug routes), `screen.rs` (the camera screen's settings, forwarded to the shell), `store.rs` (data directory), `ws.rs` (RFC 6455 framing), `http.rs` (error objects) |
| `src/ctl.rs` | the local control socket, and the QR code as terminal text |
| `src/hotspot.rs` | `HotspotSource` (hotspot SSID, BSSID, passphrase, security): `NetdHotspot` (netd's socket) and `StaticHotspot` (flags, stock configuration) |
| `src/state.rs` | shared state passed to handlers (no globals) |
| `src/device/` | camera access: `real.rs` (nvconf, cardv FIFO, `/proc/mounts`, …), `mock.rs` (simulated camera), `nvconf.rs` (output parsing) |
| `src/live/` | RTSP client (TCP-interleaved), RTP depacketizer, SPS parsing, fMP4 muxer, live manager (viewer limit, `rtsp 1/0` with 20 s off-delay, v1 stop rules), fake RTSP server for mock mode and tests |
| `src/files.rs`, `src/settings.rs` | folder summary and MP4 duration, settings schema |
| `src/lengths.rs` | clip lengths for the listing: kept in memory, the missing ones read in the background |
| `src/serve_content.rs`, `src/static_files.rs` | file responses with Range/If-Range and the conditional headers; embedded UI |
| `src/httputil.rs`, `src/sys.rs` | JSON output, query parsing, time and syscalls |
| `web/` | the UI: sign-in screen, events WebSocket with resume and backoff, live, album, settings, device (time, storage, GPS, Wi-Fi, update, phones and browsers) |
| `tests/` | `api.rs`, `api_files.rs`, `client_v1.rs`, `pairing_qr.rs` (end to end with dtt-core's client), `media.rs`, `unit.rs`, `live_manager.rs`, `held_connections.rs` (bodies and connections that never end), `restart.rs` (Restart camera through the supervisor), `reset_wifi.rs` (*Forget all* and factory reset with the real netd on its fake system, and with one that is silent, gone or whose answer is lost) |

### HTTP stack and memory

hyper 1.x (HTTP/1.1 server only, with upgrades for the events WebSocket) on a single-threaded
tokio runtime, with a blocking pool of at most 8 threads (256 KiB stacks) for SD-card, nvconf and
FIFO work. Files and live video are streamed through small bounded channels, so memory does not
grow with file size or viewer speed. The events WebSocket is a small RFC 6455 server in
`src/v1/ws.rs` (text frames out, control frames in), so no WebSocket crate is linked into the
camera binary; tungstenite is a dev-dependency for the browser-style tests. Every dependency is MIT
or Apache-2.0 (or dual-licensed with one of them): base64, dtt-core (path), hyper, hyper-util,
libc, qrcodegen 1.8.0 (MIT, no dependencies; the terminal QR code), serde, serde_json, sha1 0.11.0 (WebSocket accept key), sha2 0.11.3 (update package and
upload hashing), tokio, zeroize 1.9.2, and their dependencies.

Measured peak RSS (release build, macOS arm64, mock mode, 18 Dec 2026): **16.8 to 18.6 MiB** over
three runs while serving two live viewers (front H.264 and rear H.265, 200 fragments each), two
concurrent downloads of a 100 MiB clip and two events WebSockets, all as browser sessions. That
includes mock mode's in-process fake RTSP server and its test video. The Go-parity port measured
15.7 MiB without v1 and event sockets. Budget: 30 MB (PLAN.md §7). Not yet measured on the camera.

### Contract readings

Where API.md left room, camweb does this:

* `network` is in API.md's Phase 1 example `features`, but Phase 1 has no `netd`, so the real
  camera reports it absent (501). *Forget all* on the camera's screen and a factory reset change
  the passphrase without it: they ask netd directly. `update` is offered when camweb runs with `-updater-socket` (the camera's
  services.toml does).
* `hello.pairing.state` can also be `closing` (the 3 s after a confirm, 5 s after a denial or
  timeout); the pairing gate (503 `pairing_mode`, `Retry-After` the seconds left) applies while it
  is `open`, waiting for approval or `closing`. While waiting, `hello.pairing` adds `approval` and
  `approval_expires_in_s`.
* A wrong browser sign-in code is 401 `bad_signature`, a closed sign-in window 409
  `pairing_closed`, the fifth failure 429 `too_many_attempts` (the window closes), more than one
  attempt per second 429 `rate_limited`, a ninth browser session 409 `busy` with `details.limit`.
* Browser sessions last 30 days of camera time. A browser revoking itself also gets the cookie
  cleared.
* The `Host` allowlist (hotspot IP, `dashcam.local`, the connection's local address, and
  `localhost` in mock mode; port absent, the listening port or 8080) also covers the static UI.
  More than one `Host` header is 400.
* `settings.apply` is `live` (stock `MenuSet`) except for `watermark`. `web_on_home_wifi` is an
  `ON`/`OFF` enum setting owned by camweb.
* `watermark` (`ON`/`OFF`, `apply: restart`, owned by camweb): the DTT OS logo cardv burns into
  every clip. The choice is `<data dir>/watermark` (`dtt` or `off`, missing = `dtt`), which
  `/usr/sbin/dtt-watermark` reads each time the supervisor starts cardv. cardv reads the bitmaps
  only when it starts, so a change takes effect the next time the camera starts. camweb does not
  restart cardv: a second cardv start in one boot fails to mount the SD card and the camera reset
  (docs/CAMERA-ISSUES.md R4). The schema has no ADAS, LDWS, FCWS or SAG settings: the camera's
  ADAS is not used and its data are not in the image.
* The files listing adds `total`. Clip ids use the folder's category. `reason` is only filled
  where it is known: with `recorderd` (and the mock), an `EV` clip's reason comes from its
  manifest, or the manifest journal while it is written (`marked` for a marked moment, else
  `gsensor`); `marked` for an older `MK` clip. Phase 1 omits it for `EV`.
* `events/history` takes `after` and returns `next_cursor` = the last `history_id` returned.
* Mock Mark copies the overlapping clips to `Event` as `EV` with a `marked` manifest (the real `recorderd` moves them).
* The mock updater accepts any package whose SHA-256 matches; a package starting with
  `dtt-mock-fail:<code>` fails verification with that code, for client testing. With
  `-updater-socket` the updater's own codes pass through (`failed.code`), and `armed` is left
  out of `GET /update` until the updater has answered once.
* `/api/v1/debug/*` exists only in mock mode and only from loopback; the Phase 1 raw nvconf editor
  of the Go UI is gone.

## Port from Go: status and evidence

The Go version was the behaviour reference until the Rust port reached parity; it was then deleted
(D3). The routes compared below have since been replaced by v1 (see API); the evidence is kept as
the record of the port. Evidence, 18 Dec 2026:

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
* Phase 1 status is sampled from the stock recorder: no `gps`, `power` or real `write_latency_ms`
  sections or `gsensor`/`heat`/`power` events (they need `recorderd`/`powerd`); `clip_saved` comes
  from polling the Event and Photo folders.
* Until `shell` exists, the pairing QR code, codes and the approval button go through `camweb -ctl`
  over telnet. The QR rendering was checked by parsing its payload, not by scanning a terminal with
  a phone.
* The web UI's update card hashes the package in JavaScript (no WebCrypto on plain HTTP), which
  takes a few seconds for large packages.

## recorderd as the recorder

With `-recorderd /tmp/recorderd.sock` (the recorder switch's services file, os/README.md "Recorder switch"; docs/RECORDERD-VALIDATION.md G5) the routes Phase 1 answers from cardv's FIFO and nvconf go to recorderd's socket in its framed mode (`v1/recorder.rs`, one short connection per call, 5 s timeout):

| Route | recorderd op |
|---|---|
| `GET /api/v1/settings` | `settings_get`: recorderd's schema and typed values (its burn-in ids replace the clip `watermark`), plus camweb's `web_on_home_wifi` and `speedcam_*` |
| `PATCH /api/v1/settings` | `settings_patch` (all-or-nothing); `speedcam_*` are checked first and never sent to recorderd; they and `web_on_home_wifi` are applied only after recorderd accepted the rest |
| `POST /api/v1/actions/record_start`, `record_stop`, `photo`, `format_sd` | `action` (`reboot` and `factory_reset` stay camweb's; recorderd's settings survive a factory reset for now) |
| `POST/GET /api/v1/moments`, `POST /api/v1/files/not-event` | `mark`, `moments`, `not_event` |
| `POST /api/v1/files/delete` | `delete` (recorderd owns the card and knows its open files) |
| `GET /api/v1/still/{camera}` | `still` (ETag, `If-None-Match`, `Dtt-Refresh-S` from recorderd) |
| `PUT /api/v1/time` | `time` after camweb set the clock (the zone for clip names) |
| events sampler | `status`: the `recording`, `cameras`, `sd` and `gps` sections, and `heat_step` (powerd's, which camweb's user cannot ask): updates are refused from step 2. `thermal.step` and ending live view at step 2 stay off behind `recorder::HEAT_STEP_TO_CLIENTS`: live view goes on in a hot camera (DECISIONS D24) |
| live view | `live` (as `-recorderd-live`) |
| screen settings (ctl `settings`, `setting <id> <value>`) | `settings_get`/`settings_patch`, the text typed by the schema |

**The sampler rests while nobody looks** (22 Dec 2026). A round asks recorderd for its status and
lists the Event and Photo folders. It runs every 2 s with an events client, a live viewer or a
download, while the clock has no source, after a clock jump, and when the card goes or comes back
(checked every 2 s: the history has `card_removed`). Otherwise a reader asks for one round first and
waits at most 1 s for it: `GET /status`, a new events connection, live view, an update upload or
install, the diagnostics bundle. After that second the state before it is served, said once in the
log. Clips saved while nobody was connected are replayed to a resumed events connection as before,
with the time of that round. The 1 s ticker always runs, so pairing and sign-in windows close on time.

`hello.features` adds `still`, `thumbs`, `clip_index`, `moments`, `not_event` and `incident`. recorderd's errors pass through with their code, details and `Retry-After`; recorderd not answering is 503 `recorder_unavailable`: after 5 s, or 35 s for Not an event and delete, which are answered when the card has done them.

**Carry-over.** At the first start with recorderd, camweb copies the owner's cardv settings (the persisted nvconf store, `/config/cgi_config.bin`) into recorderd's, once (`/data/camweb/recorderd-migrated`; retried every 10 s for 10 min while recorderd starts): clip length, microphone, G-sensor and parking sensitivity, front resolution (from the next start), anti-flicker (`50HZ` only: `60HZ` is the stock factory value, set whether or not anyone chose it), speed and GPS stamps, speed unit, date format, and the DTT logo from camweb's watermark setting. Only values recorderd's schema allows are sent.

**Anti-flicker by country** (`src/v1/mains.rs`, API.md §10.3). The phone sends its country with `PUT /time`; camweb keeps it in its prefs and sets the recorder's anti-flicker to that country's mains (recorderd's `anti_flicker`, or cardv's `Flicker` through nvconf and `MenuSet`), now and at each start of either recorder, until a client changes the anti-flicker in the settings (`flicker_by_user` in the prefs).

