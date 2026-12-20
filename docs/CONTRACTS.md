# Shared identifiers

Names every component and the app agree on. Change them here first. The API that uses them is specified in [API.md](API.md); test vectors are in [`contracts/vectors/`](../contracts/vectors/README.md). Rows marked *(proposed)* wait for an owner decision listed in API.md §15.

## Camera, network, pairing

| Identifier | Value | Used by |
|---|---|---|
| Camera hotspot SSID | `DTT-A800S-XXXX` (last 4 hex of the Wi-Fi MAC). Phase 1 may keep the stock `70mai_…` SSID: the QR code carries whatever SSID the hotspot uses | netd, app, shell (pairing screen) |
| CDM filter | With a QR code: exactly the SSID (`^` + quoted SSID + `$`) and the BSSID from the QR code. Fallback without a QR code: `^DTT-A800S-[0-9A-F]{4}$` (anchored: CDM matches with `find()`) | app |
| Hotspot BSSID | Fixed per camera (no MAC randomisation), the same on 5 GHz and on the 2.4 GHz fallback. The app pins it in every `WifiNetworkSpecifier` (CDM bypass needs SSID + exact BSSID) | netd, app |
| Hotspot band | 5 GHz, channels 36–48 (FCC grant 5180–5240 MHz); 2.4 GHz fallback channels 1–11. With concurrent home Wi-Fi the hotspot moves to the home network's channel when it is one of these and usable for an access point (never DFS or no-IR); otherwise it stays and netd's `status` reports `concurrent_blocked` (netd/README.md "Concurrent home Wi-Fi") | netd |
| Hotspot security | Never open, also not while pairing (UI-12, PLAN S4). WPA2-PSK, CCMP only (`wpa2-psk`); WPA3-SAE transition (`wpa3-sae-transition`) or SAE only (`wpa3-sae`), both with PMF, only when hostapd and the driver support SAE, PMF and BIP-CMAC (the stock hostapd 2.7 does not: PHASE0 E9; the DTT OS image builds hostapd without SAE, so it is WPA2-PSK only: owner, 19 Dec 2026). Per-camera passphrase, carried by the pairing QR code and bundle | netd, app |
| Hotspot passphrase | 4 groups of 5 characters from `23456789abcdefghjkmnpqrstuvwxyz`, joined by `-` (e.g. `k7m2p-xq4rt-9hnwe-c3vja`, about 99 bits). Random per camera at first boot; rotated by API or *Forget all* | netd, camweb, app |
| Camera address | `192.168.1.1` on the hotspot; `dashcam.local` via mDNS on home Wi-Fi | netd, app, camweb |
| Hotspot DHCP | `192.168.1.10`–`192.168.1.20`/24, lease 1 h; no router and no DNS advertised (phones keep mobile data) | netd, app |
| Hotspot firewall (S1) | Inbound on the hotspot: tcp 8080 and DHCP (udp 67) only; on home Wi-Fi also mDNS (udp 5353) and DHCP-client replies; everything else dropped, no forwarding. Applied only where the kernel has netfilter | netd |
| perfd socket | *(D20)* `/tmp/perfd.sock`, mode 0660 group `dtt-ctl` on the camera; perfd runs on demand there (supervisor `start:perfd` from camweb or the shell, exits 120 s after the last hold, test or lap session; plain subscribers do not keep it: services.toml, camweb README): `status`, `subscribe [live]` (section `performance`; event `performance_result`; with `live` also `{"type":"sample","data":LiveSample}` per fix), `hold <name> <s>` (keeps performance mode on for 1–600 s; default 30), `release <name>`, `setup <json>`, `arm [json]`, `cancel`, `line set [json]`, `line clear`, `lap start`, `lap stop`, `reference <json>`, `reference clear`, `speed reset`, `results [n]` (newest n ≤ 20 summaries, for the camera's history), `delete <id>`, `gps mode <name>`, `gps rate 10\|20\|25` (20 and 25: the mux's GPS-only high-rate profile while performance mode holds the chip; the chip ignores them on the bench, docs/research/a800s-firmware.md "Above 10 Hz"). Errors `{"ok":false,"error":"invalid_value\|not_found\|no_fix\|no_heading\|no_line\|no_session\|busy\|unavailable","message":…}` (perf/README.md) | perfd, camweb, shell |
| GPS mux socket | *(D20)* `/tmp/gps.sock` (root, 0660 group `gps` when the system has that group, else 0600; `perf::muxd`): `subscribe` (every raw NMEA line from the chip), `rate 0\|2\|5\|10` (a lease for this connection; the highest wins, 2 Hz with none), `rate 20\|25 gps` (the same lease as the "GPS only, high rate" profile: trimmed `$PCAS03`, `$PCAS04,1`, the rate; cardv's sentence set and the mode go back when it ends; refused below 115200 baud), `mode 1..7\|chip` (CASIC `$PCAS04`, volatile), `status`. Served by the mux in `cardv-wrapper --gps-mux` in Phase 1 (every image since 20 Dec 2026), by recorderd itself in recorder switch boots | cardv-wrapper, perfd, recorderd, speedcamd |
| GPS mux nodes | *(D20)* the real UART renamed to `/dev/dtt-gps-uart`; `/dev/ttyS3` a symlink to the mux's pty slave while the mux runs; restored on exit | cardv-wrapper |
| netd socket | `/run/netd/netd.sock`, Unix stream, mode 0600; one JSON object per line, at most 4096 bytes, `"v": 1`; commands `hotspot`, `status`, `rotate`, `home_set`, `home_clear`, `mode`, `subscribe` ([netd/README.md](../netd/README.md#socket-contract-netd--camweb)) | netd, camweb |
| API port | `8080` (camweb) | camweb, app |
| Allowed `Host` values | `192.168.1.1`, `dashcam.local`, the current home-Wi-Fi IPv4, each with or without `:8080` | camweb |
| Pairing QR code | `DTT1:` + Base45 (RFC 9285) of `camera_id`(8) ‖ secret(16) ‖ BSSID(6) ‖ security(1: 0 wpa2-psk, 1 wpa3-sae-transition, 2 wpa3-sae) ‖ SSID length(1) ‖ SSID ‖ passphrase length(1) ‖ passphrase (API.md §3.1). Alphanumeric mode, ECC level M. Shown on the camera display only while the pairing window is open | shell, camweb, core, app |
| Pairing secret | 16 random bytes, new for every window and after every failed attempt, valid 2:00; the SPAKE2 password of method `qr` | camweb, core |
| Pairing code | 6 digits, valid 2:00, shown under the QR code with the passphrase (the typed fallback). The SPAKE2 password of method `code`; a new code (and secret) after each failed attempt; at most 5 failures per window | shell, camweb, app |
| Pairing approval | After `pair/finish` the camera display asks to approve `client_name` for 60 s, showing the check code; the phone then has 30 s to confirm. States `pending`, `approved`, `denied`, `timeout` | shell, camweb, core, app |
| Check code | 4 digits: `HKDF-Expand(PRK, "dtt-pair-v1 check", 4)` as a big-endian u32 mod 10000, shown on the camera and the phone | core, camweb, shell, app |
| Browser sign-in code | 6 digits, valid 2:00, shown on the camera display under *Sign in a browser*; separate from the pairing code | shell, camweb, web UI |
| `camera_id` | 16 lowercase hex characters, random at first boot, kept in `/data` | camweb, app |
| Pairing SPAKE2 | `spake2` crate, `Ed25519Group`. Camera = side A, identity `dtt-a800s camera <camera_id>`; client = side B, identity `dtt-a800s client` | core, camweb |
| Pairing key labels | HKDF-SHA256 with salt = session id; info `dtt-pair-v1 confirm`, `dtt-pair-v1 seal`, `dtt-pair-v1 api-key`, `dtt-pair-v1 check`. Confirm tag over `lv_cat("client", sid, msg_a, msg_b, client_name)`; bundle AAD `lv_cat("bundle", sid, kid)` | core, camweb |
| Client limits | 8 phone keys and 8 browser sessions per camera | camweb |
| Bad-signature back-off | 10 failed signatures (`bad_signature`, `unknown_key`) from one address in 60 s block it for 30 s, doubling to 15 min (API.md §4.7) | camweb |
| Display file | `/tmp/camweb-display.json` (mode 0600), written by camweb for `shell`: `pairing` (`state`, `qr`, `code`, `code_expires_in_s`, `attempts_left`, `ssid_suffix`, `passphrase`, `approval` {`state`, `client_name`, `check_code`, `expires_in_s`}), `web_login`, `ssid`, `uptime_ms` (camweb README) | camweb, shell |
| Control socket | `/tmp/camweb.ctl` (mode 0600): `pair-open`, `pair-approve`, `pair-deny`, `pair-close`, `login-open`, `login-close`, `status`, `clients`, `revoke <kid>`, `forget-all`, `settings`, `setting <id> <value>`, `wifi-details` (camweb README) | camweb, shell |

## API

| Identifier | Value | Used by |
|---|---|---|
| API base path | `/api/v1` (major version in the path; v1 changes are additive) | camweb, core, web UI |
| Key id (`kid`) | 16 lowercase hex characters (64 random bits), assigned by the camera at pairing or browser sign-in | camweb, core |
| Signature scheme | `DTT1-HMAC-SHA256`: HMAC-SHA256 with the per-phone 32-byte key over the 9-line canonical string (API.md §4.2) | camweb, core |
| Request auth headers | `Dtt-Key-Id`, `Dtt-Epoch`, `Dtt-Timestamp` (camera Unix seconds), `Dtt-Nonce` (32 hex), `Dtt-Content-SHA256` (64 hex, required with a body), `Dtt-Signature` (64 hex) | camweb, core |
| Response headers | `Dtt-Epoch`, `Dtt-Time` (camera Unix seconds) on every API response. Stills add `Dtt-Captured-At` and `Dtt-Refresh-S` | camweb, core |
| Epoch | 16 lowercase hex characters; new at camweb start and on every wall-clock step | camweb, core |
| Signature window and replay cache | ±120 s of camera time; nonces kept for 300 s (monotonic), at most 8192 | camweb |
| CSRF header | `X-Camweb: 1` on every non-GET/HEAD request, from every client | camweb, core, web UI |
| Browser session cookie | `dtt_session` (43-character base64url token; `HttpOnly; SameSite=Strict; Path=/`; 30 days) | camweb, web UI |
| Events WebSocket | `GET /api/v1/events`, subprotocol `dtt-events.v1`, resume with `?stream=<16 hex>&since=<seq>`. Close codes 4000 shutdown, 4001 replaced, 4002 revoked, 4003 too slow | camweb, core, web UI |
| Live stream | `GET /api/v1/live/{front\|rear}`: streaming HTTP, frames `[kind u8][len u32 BE][payload]`. Kinds: 1 meta JSON, 2 init segment, 3 fragment, 4 error JSON, 5 key-frame fragment | camweb, core, web UI |
| Camera names in paths | `front`, `rear` (folders `Front`, `Back`; clip letters `F`, `B`) | all |

## Storage

| Identifier | Value | Used by |
|---|---|---|
| SD card root | `/mnt/mmc` | recorderd, camweb |
| Recording folders | `Normal`, `Event`, `Parking`, `Lapse`, `Photo`, each with `Front` and `Back`. Low-res copies in `.s_Front` (`.s_Back` where written) | recorderd, camweb |
| Thumbnail sidecar (new) | `<Category>/.t_<Front\|Back>/<clip name without extension>.jpg`: hardware JPEG written at clip start | recorderd, camweb |
| Incident hash sidecar (new) | `<Category>/.h_<Front\|Back>/<clip name>.manifest.json` and `.manifest.sig` (64-byte Ed25519 signature) | recorderd, camweb, core |
| Incident journal (new) | `<Category>/.h_<Front\|Back>/<clip name>.manifest.partial`: JSON lines (header, then one fragment record per hashed fragment) while a protected clip is being written; replaced by the signed manifest when the clip closes, or completed and signed at the next start after a power cut. camweb ignores it | recorderd |
| Manifest `clock` field | *(proposed, additive to API.md §9.5)* `{"camera_utc", "camera_valid", "camera_source", "gps_utc"?, "camera_minus_gps_ms"?}`: the camera clock beside GPS time when the clip was protected | recorderd, core, app |
| Clip name | `%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s`, e.g. `NO20261217-101500-000101F.mp4`. Camera letter `F` or `B`; extensions `mp4`/`jpg`/`ts`, lower or upper case. Local time | recorderd, camweb, core |
| Clip type codes | `NO` Normal, `EV` Event, `PA` Parking, `TL` Lapse, `PH` Photo (as in the camweb mock; to confirm on a real card). marked moments are `EV` in `Event` with `reason` `marked` (Q5, CAMERA-ISSUES R16; `MK` only on cards from an earlier recorderd) | recorderd, camweb, core |
| Clip id | `<Category>/<clip name without camera letter and extension>`, e.g. `Normal/NO20261217-101500-000101` | camweb, core |
| GPS log | `/mnt/mmc/GPSData*.txt`. A `$V0n` header, then lines `ts,status,lat,lon,heading,speed,a1,a2,a3,clip,0,0,0` (stock `"%lld,%c,%f,%f,%d,%d,%.2f,%.2f,%.2f,%s,0,0,0"`): Unix seconds, `A` valid / `V` invalid, decimal degrees, **heading in 1/100 degree, speed in cm/s** (checked on the camera against 2265 one-second fix pairs of a drive: column 5 follows the bearing, column 6 = 27.78 × km/h; API.md Q8). `ts` is UTC from the GPS. Parsers convert at once (API.md §8.6): dtt-core's `GpsPoint` and camweb's `/gps/{name}/points` carry `heading` in degrees and `speed` in km/h, never the raw columns. cardv flushes it about every 4 s | recorderd, camweb, core, stockbridge |
| Persistent data | `/data` (UBI `dtt` volume, `noexec`): client keys, device key, `camera_id`, event history | camweb, recorderd |
| Identity file | `/data/device.json` `{"v":1,"camera_id","device_key"}` (64-hex Ed25519 seed), mode 0600. Whoever starts first creates it, atomically (`link()`, fails if present) | camweb, recorderd |
| Activity log (S11) | `/data/activity.jsonl`: one line per entry, `<sha256 hex> <entry JSON>`; hash = SHA-256(`lv_cat("dtt-activity-v1", previous hash hex, entry JSON)`), genesis 64 zeros. Entry `{seq, at, time_valid, gps_at?, kind, by, data}`; kinds include `boot`, `recover`, `record`, `stop`, `protect`, `mark`, `delete`, `not_event`, `format`, `settings`, `time`, `fault`, `checkpoint`. A `checkpoint` entry (every 64 entries, at start and stop) has `data` `{head_seq, head, device_key_id, sig}`, `sig` = base64url Ed25519 by the device key over `lv_cat("dtt-activity-checkpoint-v1", head_seq as decimal, head)` | recorderd, camweb, core |
| recorderd files | `/data/recorderd.json` (settings), `/data/recorderd-state.json` (time zone, time source, next moment id) | recorderd |
| Telemetry sidecar (new) | `<Category>/.tlm/<clip name without camera letter and extension>.jsonl`, one per clip for both cameras: `dtt-telemetry` version 1 JSON Lines (header, per-fix records, marks, fused samples; API.md §8.7, `core::telemetry`). Recorder-neutral: perfd writes it in Phase 1, recorderd later. Moves with its clip on a lock, deleted with the clip's last recording; perfd removes orphans (no recording left, older than 10 min) because cardv's loop deletion does not know it | perfd, recorderd, camweb, core, app |
| Performance results (new) | `/mnt/mmc/DTT/Performance/<result id>.json` (ResultDetail without trace, API.md §17.6; distance tests add `trap_speed_mps`, tests add `elevation_change_m`/`slope_pct`; readers ignore fields they do not know) and `<result id>.rows.csv` (the full trace), written atomically. Result id `YYYYMMDD-HHMMSS-a\|d\|l[-n]`, GPS time. Never under the 70mai folders | perfd, camweb |
| perfd settings | `/data/perfd.json` `{"gps_mode": "chip"\|<mode>, "gps_rate_hz": 10\|20\|25}` (API.md §17.7) | perfd |

## Signing keys

| Identifier | Value | Used by |
|---|---|---|
| Device key | Ed25519, generated on the camera at first boot, never exported; signs Incident manifests. Public key delivered in the pairing bundle | recorderd, camweb, core |
| Key ids (device and release) | First 8 bytes of SHA-256(public key), as 16 lowercase hex characters | recorderd, updater, core |
| Release key | Ed25519, held offline by the owner; signs `dtt-update-manifest-v1`. Public key built into the updater | updater |
| Format names | `dtt-incident-manifest-v1`, `dtt-incident-pack-v1`, `dtt-update-manifest-v1` | recorderd, updater, core, app |
| Update signature | Ed25519 (`verify_strict`) over `"dtt-update-manifest-v1\0" ‖ SHA-512(manifest bytes)` (87 bytes); container `DTTUPD01` (updater/README.md "Package format") | updater |

## Camera services and updater

| Identifier | Value | Used by |
|---|---|---|
| Supervisor socket | `/run/dtt/supervisor.sock` (0660, group `dtt-ctl`), JSON lines: `status`, `restart`/`start`/`stop` + `name`, `reboot`, `shutdown`. Callers other than root need a `[supervisor.control]` rule (supervisor/README.md). `status` entries may add `waiting_on` (the services a waiting service waits for), `waiting_for` (its readiness file) and `on_demand: true` | supervisor, updater, camweb |
| Boot tiers | At boot: powerd, the recorder; screen once it records. Delayed: wifi-driver → netd, camweb start when `/tmp/cardv_rec` exists plus 2 s (20 s at most). On demand: updater (camweb `start:updater`), rearfix once per boot. `after` orders the first start only: camweb, netd and the updater run, restart and start on request with cardv stopped; only stockbridge `requires` cardv running. A service waiting for its gate or a `start` is not down for `critical_down_reset_s` (supervisor/README.md "Dependencies", "Boot tiers") | supervisor, camweb, os |
| Recording-started file (Phase 1) | `/tmp/cardv_rec`, created by the stock cardv when its first clip starts; the Wi-Fi tier, camweb, rearfix and `dtt-ui` wait for it. recorderd provides an equivalent at the cutover | cardv, supervisor, ui |
| Updater on demand | camweb sends `{"op":"start","name":"updater"}` to the supervisor socket, then waits for `/run/dtt/updater.sock`; if a connection fails later (idle exit after 120 s), it starts it again. `/data/updater/pending` exists exactly while a slot install waits for its trial boot: the supervisor then starts the updater at boot (`boot_if_file`) | camweb, updater, supervisor |
| Updater socket | `/run/dtt/updater.sock` (0660, group `dtt-update`), JSON lines: `status`, `verify`/`install` + `path`, `confirm` (updater/README.md "Socket") | updater, camweb |
| Update staging | `/mnt/mmc/.dtt-update/<package sha256>` (or `/data/update/`); the updater accepts no other path | camweb, updater |
| Update failure codes (proposed additions) | `bad_manifest`, `delta_base`, `refused`, `busy`, `unhealthy`, `not_armed`, `io`; `status.code` `rolled_back` | updater, camweb, app |
| Service users | `camweb` 1001, `netd` 1002, `updater` 1003; groups `dtt-ctl` (control sockets), `media` (SD card), `dtt-update` (updater socket), `mtdw` (slot and ENV flash nodes), `cardv-ctl` (Phase 1 stock FIFO and nvconf) | os, supervisor |
| Per-service data | `/data/camweb`, `/data/netd`, `/data/updater` (0700, owned by the service user) | camweb, netd, updater |
| Service overrides | `/pkg/<a\|b>/bin/<name>` (UBI `dtt` volume, shared with `/data`), run instead of `/usr/bin/<name>` when present | updater, supervisor |
| Running slot | `dtt.slot=a\|b` on the kernel command line | updater, supervisor |
| U-Boot variables (ours) | `bootcmd`, `dtt_*` only (`dtt_slot`, `dtt_try`, `dtt_len_a/b`, `dtt_counter`, `dtt_floor`, `dtt_args`, `dtt_boot_a/b`, `dtt_t_*`, `dtt_stock_bootcmd`) | updater |
| Release identity | `/etc/dtt/release.json` `{"product","version","counter"}` in every image | os, updater |

## Local services (camera only)

Unix stream sockets under `/tmp`, mode 0600, one command per line (at most 256 bytes) and one JSON line back. A `subscribe` connection then receives `{"type":"snapshot","data":{…}}` followed by `{"type":"state","data":{<changed sections>}}` and `{"type":"event","data":{…}}` lines; sections and events use the API.md §5.2/§5.3 shapes (no `history_id`, no `seq`). Rows marked *(proposed)* are defined by shell or powerd and wait for their owner component.

| Identifier | Value | Used by |
|---|---|---|
| powerd socket | `/tmp/powerd.sock`: `status`, `subscribe` (sections `thermal`, `power`; events `heat`, `power`), `settings`, `set <id> <json>`, `participate <name>`, `ready`, `shutdown` (powerd/README.md) | powerd, camweb, shell, recorderd |
| Shutdown handshake | powerd sends `{"type":"prepare_shutdown","reason":"power_loss\|low_battery\|acc_off\|heat\|parking_timeout\|request","deadline_ms":3000}` to every `participate` connection; each answers `ready` once its files are closed; then powerd syncs and powers off | powerd, recorderd |
| Heat actions | `screen_dim`, `live_off`, `downloads_paused`, `fps_reduced`, `shutdown_pending`. Never `rear_off` (D18) | powerd, camweb, recorderd, shell |
| `power.shutdown_reason` | *(proposed, additive to API.md §5.2)* reason next to `shutdown_in_s` | powerd, shell, app |
| powerd setting ids | `parking.enabled`, `parking.delay_s`, `parking.max_h`, `power.acc_wired` (`auto`/`yes`/`no`) | powerd, shell, camweb |
| recorderd socket, line mode | `/tmp/recorderd.sock`: `status`, `subscribe` (sections `recording`, `cameras`, `sd`, `gps`; events `gsensor`, `moment_marked`, `not_event`, `clip_saved`, `storage`, `recording_error`), `photo`, `mark` (30 s before and after), `mic on\|off` (the `audio` setting), `video front+rear\|front+rear-high\|front\|rear\|off` (screen only, recording unaffected). Errors `{"ok":false,"error":"<code>","message":…}` (recorderd/README.md) | recorderd, shell |
| recorderd socket, framed mode | Same socket; a connection whose first byte is `0x10` uses frames `[kind u8][len u32 BE][payload]`: `0x10` request JSON `{"op":…}`, `0x11` response JSON (`{"ok":true,…}` or the API.md §2.3 error object), `0x12` binary body (stills), `0x13` push JSON (`snapshot`, `state`, `event`, `clock`, `heartbeat`, `lost`), kinds 1–5 the API.md §7 live frames after `live`. Ops: `hello`, `status`, `subscribe`, `live`, `still`, `mark`, `moments`, `not_event`, `delete`, `open_files`, `settings_get`, `settings_patch`, `action`, `time`, `activity_verify`, `heat`, `video`, `prepare_shutdown` (recorderd/README.md, "Socket") | recorderd, camweb |
| recorderd as powerd client | `participate recorderd` and `subscribe` on powerd's socket: `thermal.step` lowers bitrate and frame rate on both channels (D18), `power.parking`/`power.acc` switch parking recording; `prepare_shutdown` closes and syncs every file, then `ready` | recorderd, powerd |
| netd socket | *(proposed)* `/tmp/netd.sock`: `subscribe` (section `wifi`, plus the additive `hotspot` {`ssid`, `state`} and `home.ip`), `wifi-details` → `{"ok":true,"ssid":…,"passphrase":…}`. Phase 1: served by stockbridge from netd's `/run/netd/netd.sock` | netd, shell, stockbridge |
| camweb display file | `/tmp/camweb-display.json`: `pairing.state` (`open`/`closing`/`closed`), `pairing.qr`, `pairing.code`, `pairing.code_expires_in_s`, `pairing.attempts_left`, `pairing.ssid_suffix`, `pairing.approval` (`state` `pending`/`approved`/`denied`/`timeout`, `client_name`, `check_code`), `web_login`, `ssid`, `uptime_ms` | camweb, shell |
| camweb control socket | `/tmp/camweb.ctl`: `pair-open`, `pair-close`, `pair-approve`, `pair-deny`, `login-open`, `login-close`, `status`, `clients`, `revoke <kid>`, `forget-all`, `settings` → `{"ok":true,"values":{<id>:<value>}}` and `setting <id> <value>` (the camera settings of `GET`/`PATCH /api/v1/settings`, validated the same way; shell: front resolution, clip length), `wifi-details` → `{"ok":true,"ssid":…,"passphrase":…}` for the pairing code view and *Wi-Fi details* (the passphrase is shown for joining the hotspot), or `{"ok":false,"error":"unavailable","message":…}` while camweb doesn't know the SSID or passphrase (shell then asks the netd feed) | camweb, shell |

## Camera display

| Identifier | Value | Used by |
|---|---|---|
| Panel | 896×512 GOP overlay `/dev/fb0`, ARGB4444 by default, two pages by panning | shell |
| Rear picture-in-picture | *(Two dots)* `x=586 y=326 w=284 h=160` on the panel for `video front+rear` (Live view while moving), `x=586 y=162 w=284 h=160` for `video front+rear-high` (Live view while stopped, above the key row); `video rear` shows the rear camera full screen (Aim). recorderd places the rear video window there; shell draws a 2 px frame round it and a see-through `REAR` label inside, only after recorderd answered `ok` | shell, recorderd |
| Keys | `soc:adc-keys` evdev device (`/dev/input/event0`); four soft keys under the screen, left to right `k1`=139 (KEY_MENU), `k2`=103 (KEY_UP), `k3`=108 (KEY_DOWN), `k4`=28 (KEY_ENTER), and power = 116 (KEY_POWER; the stock UI powers off on it). Bench injection: `echo <code> 255 > /sys/devices/soc0/soc/soc:adc-keys/virtual_input` (0 release, 1 press, 2 long, 255 press and release). docs/CAMERA-ISSUES.md U3 | shell, powerd |
| shell settings | `/data/shell.json`: `driving_view` (`live`/`speed`/`clock`/`off`; the old `full`/`minimal` read as `live`/`speed`), `screen_off_s`, `speed_unit`, `forget_all_hold` (S10, off), `forget_all_key`, `keymap`, `backlight` | shell |

## Voice prompts (UI-13)

| Identifier | Value | Used by |
|---|---|---|
| Clips | `voice/clips/<lang>/<id>.wav`, 16 kHz mono IMA ADPCM (256-byte blocks), listed with sha256 in `voice/clips/manifest.json`; ids and text in `voice/catalog.toml` (= `dtt_core::voicepack::REQUIRED_CLIPS`) | voicegen |
| Voice pack | `DTTVOX01` + u32 LE header length + JSON header (`v`, `language`, `label`, `source`, `clips[{id, len, sha256, samples}]`) + the clips in header order; at most 1.5 MiB, 256 clips, 15 s a clip; id = SHA-256 of the file (`dtt_core::voicepack`). Made by `voicegen pack` into `voice/packs/<lang>.dttvoice` | voicegen, camweb, app, recorderd |
| Packs on the camera | Built-in: `/customer/.dtt/voice/en.dttvoice` (English: Kokoro-82M `af_heart` for now, Sarvam Simran once Sarvam credits are topped up; voice/README.md), in the vendor image (`dtt-fwpack vendor --voice`), the same for both slots; none when the image was built without one. Active: `voice/active.dttvoice` in camweb's data directory (`/data/camweb/voice/active.dttvoice`) when the app installed one, else the built-in. camweb writes `active.dttvoice.tmp`, fsyncs, renames; recorderd re-reads the pack before each prompt when its mtime changed | camweb, recorderd |
| Packs in the app | Assets `voice/<lang>.dttvoice` for every pack except built-in English; the app installs the one for its language, or `DELETE`s back to English (API §10.6) | app |
| Settings | `voice.mode` `off`/`important`/`all` (default `important`); `voice.volume` 0–10 (default 7); `voice.deter` bool (parked "this vehicle is being recorded", default off) | recorderd, app |
| Say request | JSON line to the audio owner: `{"v":1,"say":["pair_request","digit_4","digit_7","digit_1","digit_9","pair_press"],"level":"important"}`. Unknown ids refuse the whole request. `important` pre-empts `all`; the same sequence is not repeated within 30 s; at most 3 queued | shell, powerd, netd, camweb → recorderd |
| Recording | The mic track is muted while a prompt plays, so prompts never end up in clips | recorderd |
| Sequences | Pairing: `pair_request` + four `digit_*` + `pair_press`. Parking summary: `parked_none`, or `parked_one`, or `parked_many_pre` + `digit_2`…`digit_9` or `more_than_nine` + `parked_many_post` | shell, recorderd |

## Speed cameras

Spoken speed-camera alerts (speedcam/README.md, API.md §18). The phone fetches and converts the list; camweb checks and stores it; speedcamd announces; shell shows the distance.

| Identifier | Value | Used by |
|---|---|---|
| List document (v1) | Gzipped JSON `{"format":"dtt-speedcams","v":1,"version","fetched_at","sources":[{name,licence,attribution,updated}],"cameras":[{id,lat,lon,type,limit_kmh,bearing_deg,bidirectional,layer}]}`; `type` `speed_fixed`/`red_light`/`average_speed`/`mobile`/`other`; `layer` `govt`/`osm`; `bearing_deg` = the course of the traffic the camera enforces (null: unknown); limits and checks in API.md §18.1 and `dtt_core::speedcams` (`parse_json`). Unknown fields ignored | app, camweb, core |
| Endpoints | `GET`/`PUT /api/v1/speedcams` (summary `{version,count,fetched_at,sources}`; 404 without a list; 400 `bad_speedcams`, 413 `too_large`), `GET`/`PUT /api/v1/speedcams/voice`; feature `speedcams` | app, camweb |
| Settings | `speedcam_alerts` `ON`/`OFF` (ON), `speedcam_volume` `"0"`…`"100"` step 10 (`"70"`; `"0"` screen only), `speedcam_types` `ALL`/`NO_MOBILE`/`SPEED_ONLY` (ALL), `speedcam_speak_when_speaker_off` `ON`/`OFF` (OFF; ON: with the speaker off, alerts at level 40 or `speedcam_volume` if lower); group `Speed cameras`, `apply: live` | app, camweb, speedcamd |
| Files | `/data/speedcams/` (rcS: `camweb:speedcam` 2750, so files take group speedcam; files 0640, written temp + fsync + rename): `speedcams.bin` (`DTTSCAM1`: header JSON = the summary, then 12-byte records sorted by 0.01° cell, then the ids; `dtt_core::speedcams::encode_store`), `voice.dttvoice`, `settings.json` (`{"alerts","volume","types","speak_when_speaker_off"}`, `dtt_core::speedcams::Settings`; a missing field is its default). Factory reset deletes all three. speedcamd re-reads a file when its size, inode or mtime changes (checked every 5 s) | camweb, speedcamd |
| Voice pack | `DTTVOX01` (as Voice prompts) with the clip set `dtt_core::speedcams::VOICE_CLIPS` (45 ids, `voice/speedcam/catalog.toml`); built by `voicegen pack --set speedcam` into `voice/packs/speedcam-<lang>.dttvoice`; not in the firmware, the app pushes it. Without one speedcamd chimes | voicegen, app, camweb, speedcamd |
| GPS | speedcamd: one connection to the mux `/tmp/gps.sock` (API.md §17.8; `root:gps` 0660, served by cardv-wrapper in cardv boots and by recorderd in recorder switch boots), `subscribe` only: no `rate` lease, never `mode`; read on its own thread. Disconnects while it has nothing to do (no list, alerts off) | speedcamd |
| Volume | Never louder than the user's speaker volume. With it off: nothing, unless `speedcam_speak_when_speaker_off` is ON (owner, 20 Dec 2026): then level `SPEAKER_OFF_VOLUME` 40 (the stock Low, −20 dB) or `speedcam_volume` if lower, speed-camera alerts only (speedcam/README.md "Volume"). `speedcam_volume` can only make alerts quieter. Lab only: `speedcamd run --sim-track … --volume-min` (level 1, −33 dB, also with the speaker off) | speedcamd |
| Audio, cardv boots | speedcamd (`--audio cardv`, the default) reads the stock *Speaker volume* before each alert (`Camera.Menu.ApkGetVol` in `/tmp/cgi_config.bin`: `OFF` −100, `VOL4` −20, `VOL7` −10, `VOL10` 0); `OFF` or unreadable: nothing is sent (`OFF` with `speedcam_speak_when_speaker_off` ON: the `AoVol` path below at the alert's level, −20 dB or lower; unreadable: nothing). Else it writes a 16 kHz mono 16-bit PCM WAV to `/tmp/dtt-speedcam/say-<0-3>.wav` (a ring of four), its samples scaled down from the stock level to the alert's (the lower of `speedcam_volume` 1–100 → `round((v − 100) / 3)` dB and the stock level), and sends `audioplay 1 /tmp/dtt-speedcam/say-N.wav` on the stock control FIFO as one line in one `O_NONBLOCK` `write()` (cardv acts on the first line of each read only); the file is deleted 1.5 s after the announcement's estimated end. `AoVol` (cardv's global volume; each one also queues cardv's own volume sound) is never sent, except with the speaker OFF by a lab bench (`--volume-min`; also unknown) or with `speedcam_speak_when_speaker_off` ON: `AoVol <alert dB>` alone (not again while cardv is still at it), the `audioplay` only once cardv has read it (FIONREAD 0, at least 200 ms), and the stock level (read again then) back 1.5 s after the sound. cardv queues it (priority 1; it drops a path already queued) and plays it on the speaker it owns. Never sent: any path outside the ring, and the names cardv treats as commands (`Power_Off.wav` powers off, `Factory_reset_Please_restart_device.wav` resets and reboots, `AOOpen`/`AOClose`). No FIFO reader (cardv down): nothing is sent, nothing waits | speedcamd |
| Audio, recorderd boots | `/tmp/recorderd-audio.sock` (`run --audio-socket`), recorderd, 0660 group `dtt-audio`; one request per connection: the line `{"op":"play","volume":1-100,"bytes":N[,"force":true]}` then N bytes of WAV (PCM s16le mono 16 kHz, N ≤ 524,288); reply line `{"ok":true,"duration_ms":D,"volume":applied}` once queued, or `{"ok":false,"error":"speaker_off"\|"busy"\|"bad_clip"\|"invalid_value"\|"unavailable","message":…}`. recorderd plays at the lower of `volume` and its speaker setting, refuses `speaker_off` unless `force` (then it plays at `volume`), queues one behind what plays, never touches recording. speedcamd uses it with `--audio recorderd` (the recorder switch's services file); `force` only in the lab (`--volume-min`) and, with `speedcam_speak_when_speaker_off` ON, as a second request after a `speaker_off` reply, at `volume` 40 or `speedcam_volume` if lower. The cap is recorderd's `speaker_volume` (0/40/70/100, the stock Off/Low/Medium/High; camweb carries the stock `ApkGetVol` over). speedcam/README.md "recorderd audio socket" | speedcamd, recorderd |
| speedcamd socket | `/tmp/speedcam.sock` (0600): `status` → `{"ok":true,"data":{"speedcam":…}}`; `subscribe` → snapshot, then `state` lines when the section changes. Section `speedcam`: `enabled` (alerts on and a list), `cameras` (count), `voice` `pack`/`chime`/`off` (`off`: `speedcam_volume` 0, or the last alert was silent because the speaker is off), `gps` `fix`/`no_fix`/`no_mux`/`sim` (bench run), `alert` `{distance_m (to 10 m), type, limit_kmh}` for the nearest camera ahead within 1 km, else null | speedcamd, shell |

## Recovery and Phase 1 only

| Identifier | Value | Used by |
|---|---|---|
| SD recovery image | `FW_DR2800.bin` (+ `FORCEUPD.txt` to force) | owner, updater docs |
| Stock control FIFO (Phase 1 only) | `/tmp/cardv_fifo`. Seen on the camera (cardv logs `hand fifo =<cmd>`): `rec 0`/`rec 1`, `capture` (photo into `Photo/Front`), `lock 1` (event lock: moves the current clip to `Event`, 30 s, `rec_status` reads `2` meanwhile), `audiorec 0` un-mute / `audiorec 1` mute, `MenuSet <Prop>=<v>`, `app <n>`, `audioplay <prio> <path>` (the stock button sound, `audioplay 1 /customer/audio/Button.wav`), `AoVol <dB>`. Speed-camera use of the last two: Speed cameras, Audio | camweb, stockbridge, speedcamd |
| Stock recorder status (Phase 1 only) | `/tmp/rec_status`: `0`, `1` or `2` (event lock) followed by a NUL; its mtime is the last change. Settings store: `nvconf` edits `/tmp/cgi_config.bin` (RAM), `/config/cgi_config.bin` is the persisted copy, which cardv-wrapper writes from the RAM copy once it settles (temporary file and rename, A43); readers take the RAM copy first; `RearCamStatus` `CONNECT`/`DISCONNECT`. nvconf needs `LD_LIBRARY_PATH=/customer/.vendor/lib:/customer/wifi/lib` in our rootfs | camweb, stockbridge |
| Stock settings store (Phase 1 only) | `nvconf get/set 0|1 KEY [VAL]` | camweb |
| Stock live source (Phase 1 only) | `rtsp://127.0.0.1/liveRTSP/av0` (front), `av1` (rear); other channels answer 404 | camweb |
| Stock hotspot (Phase 1 only) | `ApkAp.sh` writes `/tmp/hostapd.conf` at each AP start (`wpa=3`, `wpa_pairwise=TKIP`, `rsn_pairwise=CCMP`). Passphrase in nvconf 1 `wireless.ap.wpa.psk` and nvconf 0 `Camera.Menu.WifiPasswd`; on 350d from `config.txt` `wifi_ap_pass` (imported as nvconf 1 `CFG.wifi_ap_pass`) | netd stopgap |
| Stopgap card files (Phase 1 only) | `/autorun_dtt_net.sh`; `/dtt-net/netd`, `ENABLE` (off without it), `ROTATE`, `bin/`, `stopgap.log` | netd stopgap |
