# Shared identifiers

Names every component and the app agree on. Change them here first. The API that uses them is specified in [API.md](API.md); test vectors are in [`contracts/vectors/`](../contracts/vectors/README.md). Rows marked *(proposed)* wait for an owner decision listed in API.md §15.

## Camera, network, pairing

| Identifier | Value | Used by |
|---|---|---|
| Camera hotspot SSID | `DTT-A800S-XXXX` (last 4 hex of the Wi-Fi MAC). Phase 1 may keep the stock `70mai_…` SSID: the QR code carries whatever SSID the hotspot uses | netd, app, shell (pairing screen) |
| CDM filter | With a QR code: exactly the SSID (`^` + quoted SSID + `$`) and the BSSID from the QR code. Fallback without a QR code: `^DTT-A800S-[0-9A-F]{4}$` (anchored: CDM matches with `find()`) | app |
| Hotspot BSSID | Fixed per camera (no MAC randomisation), the same on 5 GHz and on the 2.4 GHz fallback. The app pins it in every `WifiNetworkSpecifier` (CDM bypass needs SSID + exact BSSID) | netd, app |
| Hotspot band | 5 GHz, channels 36–48 (FCC grant 5180–5240 MHz); 2.4 GHz fallback channels 1–11 | netd |
| Hotspot security | WPA2/WPA3-PSK, CCMP only, per-camera passphrase, carried by the pairing QR code and bundle. Never open, also not while pairing (UI-12). Names: `wpa2-psk`, `wpa3-sae-transition`, `wpa3-sae` | netd, app |
| Hotspot passphrase | 4 groups of 5 characters from `23456789abcdefghjkmnpqrstuvwxyz`, joined by `-` (e.g. `k7m2p-xq4rt-9hnwe-c3vja`, about 99 bits). Random per camera at first boot; rotated by API or *Forget all* | netd, camweb, app |
| Camera address | `192.168.1.1` on the hotspot; `dashcam.local` via mDNS on home Wi-Fi | netd, app, camweb |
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
| Control socket | `/tmp/camweb.ctl` (mode 0600): `pair-open`, `pair-approve`, `pair-deny`, `pair-close`, `login-open`, `login-close`, `status`, `clients`, `revoke <kid>`, `forget-all` (camweb README) | camweb, shell |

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
| Clip name | `%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s`, e.g. `NO20261217-101500-000101F.mp4`. Camera letter `F` or `B`; extensions `mp4`/`jpg`/`ts`, lower or upper case. Local time | recorderd, camweb, core |
| Clip type codes | `NO` Normal, `EV` Event, `PA` Parking, `TL` Lapse, `PH` Photo (as in the camweb mock; to confirm on a real card). *(proposed, Q5)* `MK` marked moment, stored in `Event` | recorderd, camweb, core |
| Clip id | `<Category>/<clip name without camera letter and extension>`, e.g. `Normal/NO20261217-101500-000101` | camweb, core |
| GPS log | `/mnt/mmc/GPSData*.txt`. A `$V0n` header, then lines `ts,status,lat,lon,speed,heading,a1,a2,a3,clip,0,0,0` (stock `"%lld,%c,%f,%f,%d,%d,%.2f,%.2f,%.2f,%s,0,0,0"`). Units to confirm in Phase 0 | recorderd, camweb, core |
| Persistent data | `/data` (UBI `data` volume): client keys, device key, `camera_id`, event history | camweb, recorderd |

## Signing keys

| Identifier | Value | Used by |
|---|---|---|
| Device key | Ed25519, generated on the camera at first boot, never exported; signs Incident manifests. Public key delivered in the pairing bundle | recorderd, camweb, core |
| Key ids (device and release) | First 8 bytes of SHA-256(public key), as 16 lowercase hex characters | recorderd, updater, core |
| Release key | Ed25519, held offline by the owner; signs `dtt-update-manifest-v1`. Public key built into the updater | updater |
| Format names | `dtt-incident-manifest-v1`, `dtt-incident-pack-v1`, `dtt-update-manifest-v1` | recorderd, updater, core, app |

## Recovery and Phase 1 only

| Identifier | Value | Used by |
|---|---|---|
| SD recovery image | `FW_DR2800.bin` (+ `FORCEUPD.txt` to force) | owner, updater docs |
| Stock control FIFO (Phase 1 only) | `/tmp/cardv_fifo` | camweb |
| Stock settings store (Phase 1 only) | `nvconf get/set 0|1 KEY [VAL]` | camweb |
| Stock live source (Phase 1 only) | `rtsp://127.0.0.1/liveRTSP/av4` (front), `av5` (rear) | camweb |
