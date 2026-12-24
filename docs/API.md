# DTT OS local API, v1

Draft, 18 Dec 2026. Normative contract between the camera (`camweb`, server) and its clients: the shared Rust `core/` crate (used by the Android app through UniFFI, D12/D13) and the camweb web UI. This is the "open local API" of [PLAN.md](PLAN.md) §1. Shared names live in [CONTRACTS.md](CONTRACTS.md); machine-readable test vectors live in [`contracts/vectors/`](../contracts/vectors/README.md).

camweb is being rewritten in Rust (owner decision, 18 Dec 2026, reversing D3), so server and clients share one implementation of the protocol types, signing and parsing in `core/`. The Go camweb in `camweb/` is the reference for today's behaviour (§13 maps its endpoints to v1).

"Go camweb" below means the version before the Rust port. It was deleted at parity on 18 Dec 2026; its files (`camweb/*.go`) are in commit `82f1a15`.

The key words MUST, MUST NOT, SHOULD and MAY are used as in RFC 2119. Items marked **(open)** wait for an owner decision (§15).

Contents: 1 Overview · 2 Conventions · 3 Pairing · 4 Request authentication · 5 Status push · 6 Home still · 7 Live view · 8 Files · 9 UI-8 features · 10 Settings, actions, time, network, clients · 11 Updates · 12 Endpoint index · 13 Migration from Go camweb · 14 Implementation notes · 15 Open questions · 16 Test vectors · 17 Performance mode · 18 Speed cameras

---

## 1. Overview

| Item | Value |
|---|---|
| Transport | HTTP/1.1 over TCP, no TLS in v1 (§14.3) |
| Address | `192.168.1.1:8080` on the camera hotspot; `dashcam.local:8080` on home Wi-Fi |
| Base path | `/api/v1` |
| Push channel | One WebSocket: `GET /api/v1/events` (§5) |
| Live video | Framed fMP4 over a streaming HTTP response: `GET /api/v1/live/{camera}` (§7) |
| Auth | Phones: HMAC-SHA256 request signatures with a per-phone key from pairing (§4). Browsers: a session cookie from a sign-in code (§4.6) |
| Telemetry | None. The camera makes no outbound connections for the API, and the API has no analytics fields. |

**Versioning.** The major version is in the path. v1 changes are additive only: new endpoints, new optional fields, new enum values, new event kinds. Clients MUST ignore unknown fields and MUST treat unknown enum values as "unknown" rather than failing. A breaking change means `/api/v2`, served alongside v1 for at least one release. `api_revision` (`"1.0"`, `"1.1"`, …) in `hello` and `status` names the additive revision. Revision 1.1 (18 Dec 2026): QR pairing with button approval (§3, UI-12) and the bad-signature back-off (§4.7).

**Feature flags.** Not every build can do everything: Phase 1 runs our OS with the stock recorder `cardv` (PLAN §9), which has no still-picture source, no hashing and no marks. `GET /api/v1/hello` returns `features`, and clients MUST hide what is absent. An endpoint for an absent feature returns 501 `not_supported`.

| Feature | Endpoints | Phase 1 (stock `cardv`) | Phase 2+ (`recorderd`) |
|---|---|---|---|
| `events` | §5 | yes (camweb samples stock state internally) | yes |
| `still` | §6 | no | yes |
| `live` | §7 | yes (RTSP remux, as today) | yes |
| `files`, `gps` | §8 | yes | yes |
| `thumbs` | §8.3 | no (clients fall back to the low-res companion) | yes |
| `clip_index` | §8.8 | no (the stock recorder's clips have no fragments) | yes |
| `moments`, `not_event`, `incident` | §9 | no | yes |
| `settings`, `actions`, `time`, `network`, `clients` | §10 | yes | yes |
| `update` | §11 | yes | yes |
| `diagnostics` | §19 | yes | yes |

---

## 2. Conventions

### 2.1 JSON

- `Content-Type: application/json` (UTF-8). Request bodies are at most 64 KiB unless an endpoint says otherwise (413 `too_large`).
- A body has to arrive: a JSON body whole within 30 s, an upload (§10.6, §11, §18) with no pause of 30 s or more. Otherwise 400 `bad_request` ("upload interrupted") and the connection closes.
- Keys are `snake_case`. Units are in the key name: `_bytes` (integer), `_s` (seconds, number), `_ms`, `_c` (°C), `_mps` (m/s), `_deg`, `_mv`, `_pct`.
- Optional fields are omitted when unknown. `null` appears only where this document shows it.
- Integers stay below 2^53.
- Binary values in JSON are base64url without padding (`_b64u` in vectors). Identifiers and hashes are lowercase hex.
- Every JSON response carries `Cache-Control: no-store` unless stated otherwise.

### 2.2 Time

- **Instants** are RFC 3339 UTC with a `Z` and whole seconds: `"2026-12-18T09:00:00Z"`. Field names end in `_at`, or are called `time`.
- **Camera wall time** taken from clip names is local time without a zone: `local_time: "2026-12-17T10:15:00"`. Clip names use the camera's local time when recording (CONTRACTS).
- The camera's clock can be wrong (the RTC can lose its time). `status.device.time_valid` is `false` until the time is set in this boot by the phone, GPS or NTP, or a GPS fix agrees with it (recorderd). Instants are still reported, and clients SHOULD mark them as unverified.
- The system clock holds **UTC** in every boot type (CONTRACTS "Camera clock"): the RTC's at boot, then whatever the phone (`PUT /time`) or GPS set, and the RTC follows when it was more than 10 s off, else at the recorder's next clean stop. The zone (`utc_offset_s`) is kept in a file on the camera and survives reboots; clip names, the video stamp, the camera's screen and Performance results add it, in cardv and recorderd boots alike. API instants are the clock as it is (see §15, Q9).

### 2.3 Errors

Any status ≥ 400 that has a body uses:

```json
{"error": {"code": "file_in_use", "message": "The file is still being recorded.", "retry_after_s": 30}}
```

`code` is stable and machine-readable. `message` is for logs and may change. `retry_after_s` and `details` are optional. 429 and 503 also carry `Retry-After`. 401 responses always carry `Dtt-Epoch` and `Dtt-Time` (§4.3).

| HTTP | Codes |
|---|---|
| 400 | `bad_request`, `invalid_json`, `invalid_value`, `unknown_setting`, `bad_voice_pack`, `bad_speedcams`, `bad_picture`, `bad_language_pack`, `bad_route` |
| 401 | `auth_required`, `unknown_key`, `bad_signature`, `stale_epoch`, `clock_skew`, `replay`, `session_expired` |
| 403 | `csrf_header_missing`, `origin_mismatch`, `host_not_allowed`, `not_on_hotspot`, `pairing_denied` |
| 404 | `not_found`, `no_thumbnail`, `not_hashed`, `no_telemetry` |
| 409 | `busy`, `pairing_closed`, `session_replaced`, `approval_pending`, `approval_timeout`, `upload_offset_mismatch`, `file_in_use`, `protected`, `event_space_full`, `confirm_required`, `no_fix`, `no_heading`, `no_line`, `no_session`, `moving`, `pack_missing`, `language_pack_missing`, `language_pack_version` |
| 413 | `too_large`, `maps_full` |
| 416 | (no body) range not satisfiable |
| 422 | `not_fragmented` |
| 429 | `too_many_attempts`, `rate_limited` |
| 501 | `not_supported` |
| 507 | `no_space` |
| 503 | `pairing_mode`, `sd_missing`, `sd_busy`, `too_many_viewers`, `camera_unavailable`, `heat`, `unavailable` |

### 2.4 Pagination

Lists that can grow use cursors: `?limit=` (default 50, max 200) and `?cursor=`. The response is `{"items": [...], "next_cursor": "…"}`, with `next_cursor: null` on the last page. Cursors are opaque strings that stay valid while the underlying items exist. A cursor whose item is gone resumes at the next older item. `total` MAY be included when it is cheap.

### 2.5 Hosts, origins, CORS

- The server accepts only these `Host` values: `192.168.1.1`, `dashcam.local`, and the camera's current home-Wi-Fi IPv4 address, each with or without `:8080`. Anything else gets 403 `host_not_allowed`, which blocks DNS rebinding.
- No CORS headers are ever sent, so cross-origin scripts cannot read responses.
- Every non-GET/HEAD request from every client MUST carry `X-Camweb: 1` (CONTRACTS); otherwise 403 `csrf_header_missing`. A cross-site page cannot add that header without a preflight, and the preflight is never granted.
- If a request has an `Origin` header, it MUST equal `http://` + `Host`; otherwise 403 `origin_mismatch`. WebSocket upgrades from browsers MUST carry a matching `Origin`.
- The security headers of today's camweb stay: CSP `connect-src 'self'`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `nosniff`, and the same `Permissions-Policy`.
- Connections: at most 24 from one address and 64 in all (an open events socket does not count). One more is closed at once, without an answer; the client closes some and tries again.
- A request that cannot be authenticated (no signature and no session, an unknown key id, an unknown or expired session) gets its 401 before its body is read.

---

## 3. Pairing (D10, UI-12)

Pairing gives a phone what it needs to reach the camera on its own afterwards:

| Output | Use |
|---|---|
| Per-phone 256-bit API key (derived, never sent) | HMAC request signing (§4) |
| Key id `kid` (16 hex) | Names the key in requests, listing and revocation |
| Hotspot SSID, passphrase, security type | `WifiNetworkSpecifier` |
| Hotspot BSSID | Pinned in every `WifiNetworkSpecifier` request, because the CDM bypass only applies to SSID+exact-BSSID requests (spikes/connect findings) |
| `camera_id` and the camera's device public key (Ed25519) | Identifying the camera, and verifying Incident packs (§9.3) |

The camera display shows a QR code (UI-12). It carries the hotspot details and a one-time 128-bit pairing secret, which is the password of a PAKE (§3.3). Under the QR code the display shows a 6-digit code and the passphrase as text, for phones that cannot scan. After the PAKE the camera asks its user to approve the named phone with a button press, showing a 4-digit check code that the phone shows too. The hotspot keeps its passphrase throughout: it never runs open.

### 3.1 Bootstrap and the QR payload (decided, Q1)

The phone must join the hotspot before it can talk to the camera. Options:

| Option | Verdict |
|---|---|
| **QR code on the camera display** with SSID, BSSID, passphrase, security, `camera_id` and a one-time secret | **Decided** (UI-12, 18 Dec 2026). One scan; the phone joins the WPA2 network directly. |
| Type the passphrase (about 23 characters) and the 6-digit code shown on the display | The fallback when scanning fails. |
| Open hotspot during a pairing window | Was the v1.0 choice (D15). Dropped by UI-12: anyone in range could join, and hostapd had to switch security without changing the BSSID. |
| Fixed factory passphrase; passphrase derived from the code; pairing over home Wi-Fi first | Rejected: one secret shared by every unit; offline brute force of a captured handshake; needs home Wi-Fi before any phone is paired. |
| Standard `WIFI:` QR, Wi-Fi Easy Connect (DPP), WPS, Wi-Fi Aware, Bluetooth, NFC | Rejected (UI-12): no secret for the PAKE, or not available on the camera. |

**QR payload.** The text is `DTT1:` followed by the Base45 encoding (RFC 9285) of a binary body. Every character is in the QR alphanumeric set, so encoders SHOULD use alphanumeric mode with error correction level M.

| Offset | Bytes | Field |
|---|---|---|
| 0 | 8 | `camera_id` (its 16 hex digits as bytes) |
| 8 | 16 | Pairing secret: random, new for every window and after every failed attempt |
| 24 | 6 | Hotspot BSSID |
| 30 | 1 | Security: 0 `wpa2-psk`, 1 `wpa3-sae-transition`, 2 `wpa3-sae` |
| 31 | 1 | SSID length *n*, 1–32 |
| 32 | *n* | SSID, UTF-8 |
| 32+*n* | 1 | Passphrase length *m*, 8–63 |
| 33+*n* | *m* | Passphrase, printable ASCII (0x20–0x7E) |

There are no trailing bytes. Parsers MUST reject any other prefix (`qr_not_dtt`), invalid Base45 (including lowercase letters, which some scanners produce by case-folding), other security values, lengths out of range and trailing bytes (`qr_invalid`). A later format uses a new prefix (`DTT2:`). The body is 33 + *n* + *m* bytes: with a `DTT-A800S-3F9A` SSID and a 23-character passphrase the text has 110 characters (QR version 5-M); the largest possible payload has 197 (version 8-M). Vectors: `contracts/vectors/pairing_qr.json`.

The SSID is whatever the hotspot uses, so in Phase 1 the QR code also works with the stock `70mai_…` SSID. Camera-side, `camweb` learns the SSID, BSSID and passphrase from `netd` (Phase 1: command-line flags or the stock configuration; camweb README).

The QR code holds the passphrase and the secret, so it is shown only on the camera display, only while the window is open, and never served over HTTP. Someone who photographs it can try to pair within the window: their request then asks for approval on the camera (§3.2) under the name they gave, and the owner should press *Deny* unless their own phone shows the same check code. That is no protection against someone who has the QR code and is also between the phone and the camera, for example with a copy of the hotspot, while the window is open: they can pair with the camera in the phone's name and pick a `sid` for the phone that gives the same check code (§3.3). A key gained that way is listed with the other clients and can be revoked (§10.5).

### 3.2 Flow

1. **Camera:** the user chooses *Pair a phone* on the camera display, or the first-run screen offers it. The camera opens the pairing window for 2:00 with a fresh secret and code, and shows the QR code, the SSID suffix, the code and the passphrase. While the window is open, every endpoint except `hello` and `pair/*` returns 503 `pairing_mode`.
2. **App:** scans the QR code and parses it (§3.1).
3. **App:** runs the Companion Device Manager association with a `WifiDeviceFilter` for exactly the SSID and BSSID from the QR code. Only that camera matches, so the user just confirms it.
4. **App:** requests SSID + BSSID + passphrase with `WifiNetworkSpecifier` (no dialog, CDM bypass), then calls `GET /api/v1/hello` and checks that `camera_id` equals the QR code's and that `pairing.state == "open"`.
5. **App:** `POST /api/v1/pair/start` with `"method": "qr"`, then `POST /api/v1/pair/finish` with its key confirmation (§3.4). The camera checks it and returns `kid` and the sealed bundle.
6. **Camera:** asks *Pair "Pixel 9 Pro"? 4821* with *Approve* and *Deny* for 60 s. `4821` is the check code (§3.3).
7. **App:** opens the bundle and checks that `bssid` and `ssid` equal the QR code's (a mismatch aborts pairing). It shows the same check code and asks the user to press *Approve* on the camera, and meanwhile sends `POST /api/v1/pair/confirm`, signed with the new key (§4), every second while it answers 202.
8. **Camera:** *Approve* lets the next `pair/confirm` activate the key (200). *Deny* answers 403 `pairing_denied`; no answer within 60 s, or no `pair/confirm` within 30 s of approval, answers 409 `approval_timeout`. In both cases the issued key is discarded. The window closes 3 s after the key is activated, or 5 s after a denial or timeout.
9. **App:** stores the key, passphrase and BSSID, and opens `GET /api/v1/events`.

**Fallback (no QR code).** The user types the 6-digit code and the passphrase shown on the display. The app's CDM filter is then `^DTT-A800S-[0-9A-F]{4}$` and the user picks the camera whose suffix matches the display; the app joins with the typed passphrase, sends `"method": "code"`, and checks that `bundle.bssid` equals the BSSID of the CDM association. Steps 6–9 are the same. This filter does not match the stock SSID, so in Phase 1 the fallback needs the hotspot renamed (or the QR code).

Approval states, as the display and `hello` show them:

| State | Meaning | `pair/confirm` answers |
|---|---|---|
| `pending` | The display asks; up to 60 s | 202 `{"state": "pending", "expires_in_s": 41}`, `Retry-After: 1` |
| `approved` | *Approve* pressed; the phone has 30 s to confirm | 200 `{"ok": true, "state": "approved"}` (activates the key) |
| `denied` | *Deny* pressed | 403 `pairing_denied` |
| `timeout` | Nobody answered, or the phone did not confirm | 409 `approval_timeout` |

### 3.3 Cryptography

| Step | Choice | Why |
|---|---|---|
| PAKE | SPAKE2 over Ed25519 from the RustCrypto `spake2` crate (`Ed25519Group`). Camera = side A, client = side B. Password = the 16 raw bytes of the QR secret (method `qr`) or the 6 ASCII digits of the code (method `code`). Identity A = `"dtt-a800s camera " + camera_id`, identity B = `"dtt-a800s client"` | A balanced PAKE: a recorded exchange gives no offline test of guesses, and each online attempt tests one guess. The crate is the mature, widely deployed Rust implementation, and both ends use it, so interop is by construction. |
| Key schedule | `PRK = HKDF-Extract(salt = sid, IKM = K)`, where K is the 32-byte SPAKE2 output. `K_confirm = Expand(PRK, "dtt-pair-v1 confirm", 32)`, `K_seal = Expand(PRK, "dtt-pair-v1 seal", 32)`, `api_key = Expand(PRK, "dtt-pair-v1 api-key", 32)`. HKDF-SHA256 throughout | Standard KDF, the same hash as request signing, and separate keys per purpose. Unchanged from v1.0. |
| Check code | `check = Expand(PRK, "dtt-pair-v1 check", 4)` read as a big-endian u32, modulo 10000, as 4 digits with leading zeros | Both sides derive it from the same transcript, so the user can tell their own phone from another one that asks at the same time. It is not secret, and it does not show that nobody is in between: `sid` comes from the camera side alone and nothing commits either side beforehand, so whoever knows the PAKE password and sits between the two can try `sid` values (about 10,000) until the codes agree. |
| Key confirmation | `client_confirm = HMAC-SHA256(K_confirm, lv_cat("client", sid, msg_a, msg_b, client_name_utf8))`. `lv_cat` prefixes each part with its LEB128 length | The camera must see proof of the password before it reveals anything. The tag also binds the transcript and the client name. |
| Bundle | `sealed = ChaCha20-Poly1305(K_seal, nonce = 12 zero bytes, aad = lv_cat("bundle", sid, kid_ascii), bundle_json)` | An AEAD with no AES (PLAN §7). A zero nonce is safe because each `K_seal` is used for exactly one message. Decryption also authenticates the camera to the phone. |
| API key | Derived on both sides and never transmitted. Stored on the camera in `/data` (UBI `dtt` volume), and on the phone in Android Keystore-wrapped storage | Nothing secret crosses the network after the PAKE. |

`sid` is 16 random bytes chosen by the camera per session. The vectors in `contracts/vectors/pairing.json` start from K and cover every later step, including the check code.

Guessing: with the QR secret an attacker's chance per attempt is 2^-128. With the code it is about 10^-6, at most 5 attempts per window, and every window needs someone at the camera. Either way a successful guess still needs the button.

### 3.4 Endpoints

All three are served only on the hotspot interface (403 `not_on_hotspot` on home Wi-Fi) and need `X-Camweb: 1`. On the hotspot means: addressed to the hotspot address, from an address in the hotspot's /24 (a device on the home network can route the hotspot address through the camera). It does not help where the home network uses the same /24. `start` and `finish` are open (unauthenticated).

`POST /api/v1/pair/start`
```json
{"client_name": "Pixel 9 Pro", "client_kind": "phone", "method": "qr", "msg_b": "<b64u, 33 bytes>"}
```
→ 200
```json
{"session": "<b64u sid>", "msg_a": "<b64u, 33 bytes>", "expires_in_s": 30}
```
- `client_name`: 1–64 bytes of UTF-8, shown on the camera display and in the client list.
- `method`: `qr` or `code` (absent means `code`, as in v1.0). Anything else is 400 `invalid_value`. A phone that uses the wrong password for its method fails at `finish` like a wrong code.
- The camera computes K right away. A session expires 30 s after `start` or when the code expires, whichever is first.
- There is one session at a time. A new `start` replaces an unfinished one (the old one gets 409 `session_replaced`).
- At most 1 `start` per second (429 `rate_limited`). Outside a window: 409 `pairing_closed`. While a phone waits for approval: 409 `approval_pending`.

`POST /api/v1/pair/finish`
```json
{"session": "<b64u sid>", "confirm": "<b64u, 32 bytes>"}
```
→ 200
```json
{"kid": "4f0efcf031324339", "sealed": "<b64u>"}
```
- A correct `confirm` starts the approval (§3.2 step 6). The window then accepts no other session.
- A wrong `confirm` counts as one failed attempt: 401 `bad_signature`, the session is discarded, and the camera shows a **new** QR code (new secret) and a **new** code with a new 2:00 countdown.
- After 5 failed attempts in one window, the window closes (429 `too_many_attempts`). The user must start pairing again on the camera.

The bundle (plaintext of `sealed`):
```json
{"v":1,"kid":"…","camera_id":"…","camera_name":"DTT-A800S-3F9A","ssid":"DTT-A800S-3F9A",
 "passphrase":"k7m2p-xq4rt-9hnwe-c3vja","security":"wpa2-psk","bssid":"02:3c:7a:91:3f:9a",
 "address":"192.168.1.1","port":8080,"device_key":"<b64u Ed25519 public key>","device_key_id":"…"}
```
`security` is `wpa2-psk`, or `wpa3-sae-transition`/`wpa3-sae` if `netd` supports it. Clients MUST ignore unknown fields.

`POST /api/v1/pair/confirm`: HMAC-signed with the new key (§4), empty body. Answers as in the approval table of §3.2: 202 while pending (the client re-signs with a new nonce and asks again after `Retry-After`), 200 `{"ok": true, "state": "approved"}` once approved, which activates the key, and 403 `pairing_denied` or 409 `approval_timeout`. A repeated `confirm` within the 3 s close delay (a lost response) is answered 200 again. A key that is not activated before the window closes is discarded. A v1.0 client that treats any 2xx as success MUST NOT be used with a v1.1 camera: it would store a key the camera never activates (`api_revision` `"1.1"` signals the approval step).

`GET /api/v1/hello` shows the approval as `pairing.approval` while the window is in it: `{"state": "open", "approval": "pending", "approval_expires_in_s": 41}`. The code, secret, QR payload and check code never appear in `hello`.

### 3.5 Unpairing and revocation

- `GET /api/v1/clients` and `DELETE /api/v1/clients/{kid}` (§10.5). A client may revoke itself, which is how it unpairs.
- The camera display can list clients, revoke one, or *Forget all*. *Forget all* revokes every key and session, then has netd change the hotspot passphrase (applied 2 s later), so every phone must pair again. If netd does not do it, the keys are revoked all the same and the screen says that the password did not change.
- Revoking a key immediately closes that client's event socket (close code 4002), live streams and downloads.
- A revoked phone still knows the passphrase and can join the hotspot, but cannot use the API. To keep it off the network as well, rotate the passphrase (§10.4). Phones that are offline at that moment must then pair again.
- The app's *Paired phones* screen lists the clients, revokes one, and offers *Forget all others*: it revokes every other client and, where the camera has the `network` feature, rotates the passphrase while staying paired itself. The app asks for the phone's biometric or device credential first (PLAN §11 S9).
- A client that gets 401 `unknown_key` MUST stop using that key: repeated failures from one address are blocked (§4.7).
- Limits: 8 phone keys and 8 browser sessions. Pairing a 9th phone fails until one is revoked (409 `busy`, with `details.limit`).

---

## 4. Request authentication

### 4.1 Which endpoints need what

| Endpoints | Phone (HMAC) | Browser (cookie) | No auth |
|---|---|---|---|
| `GET /` and static web assets | | | yes |
| `GET /api/v1/hello` | | | yes |
| `POST /api/v1/pair/start`, `/pair/finish`, `/web/login` | | | yes (hotspot only) |
| `POST /api/v1/pair/confirm` | yes (the new key) | | |
| Everything else under `/api/v1` | yes | yes | |

All authenticated clients have the same rights in v1.

`GET /api/v1/hello` → 200 (open; reveals nothing secret):
```json
{"api": 1, "api_revision": "1.1", "product": "dtt-os-a800s", "model": "A800S",
 "camera_id": "3f9a1c0e5b7d2468", "ssid": "DTT-A800S-3F9A",
 "epoch": "5e560bcdeef6592b", "time": "2026-12-18T09:00:00Z", "time_valid": false,
 "paired": true, "pairing": {"state": "open", "code_expires_in_s": 87, "attempts_left": 5},
 "web_login": {"state": "closed"}, "features": ["events", "live", "files", "gps", "settings",
 "actions", "time", "network", "clients", "update", "voice", "speedcams"]}
```

### 4.2 Signature

The client sends these headers on every signed request. All values are lowercase ASCII.

| Header | Format | Content |
|---|---|---|
| `Dtt-Key-Id` | `^[0-9a-f]{16}$` | `kid` from pairing |
| `Dtt-Epoch` | `^[0-9a-f]{16}$` | Server epoch (§4.3) |
| `Dtt-Timestamp` | `^[0-9]{1,12}$` | Unix seconds **in camera time** (§4.3) |
| `Dtt-Nonce` | `^[0-9a-f]{32}$` | 16 fresh random bytes per request |
| `Dtt-Content-SHA256` | `^[0-9a-f]{64}$` | SHA-256 of the exact body bytes. Required when the body is non-empty; optional otherwise, and if present it must be the empty-string hash |
| `Dtt-Signature` | `^[0-9a-f]{64}$` | `HMAC-SHA256(api_key, canonical_string)` |

The canonical string is nine lines joined by LF (`0x0A`), with no trailing LF:

```
DTT1-HMAC-SHA256
<method>
<canonical path>
<canonical query>
<body sha256 hex>
<key id>
<epoch>
<timestamp>
<nonce>
```

- **Method:** as sent, one of `GET HEAD POST PUT PATCH DELETE`. Anything else, including lowercase, is a 400 `bad_request`.
- **Canonical path:** the request path as received, before any routing or cleaning.
  - It MUST start with `/`. `/` alone is canonical.
  - Split the rest on `/`. Empty segments (`//`, a trailing `/`) are rejected.
  - Percent-decode each segment (here `+` is a literal plus) and reject a decoded `.` or `..`.
  - Re-encode the bytes: `A–Z a–z 0–9 - . _ ~` stay as they are; every other byte becomes `%XX` with uppercase hex. An encoded `/` stays `%2F` inside its segment. Raw non-ASCII input is taken as its UTF-8 bytes.
  - Invalid percent-escapes are rejected.
- **Canonical query:** the raw query string after `?` (empty if there is none).
  - Split on `&` and drop empty pieces. Split each piece at the first `=`; a missing `=` means an empty value, and an empty name is kept.
  - Percent-decode the name and value, with `+` as a space, and re-encode them with the path rule.
  - Sort the pairs by encoded name, then encoded value (bytewise), and join them as `name=value` with `&`.
  - Clients SHOULD send the canonical form, and MUST send a literal `+` as `%2B`.
- **Not signed:** the host (it differs between hotspot and home Wi-Fi), `Range`, `If-*`, `Accept`. They only shape reads of content that is already authorised.

The server checks in this order:
0. Source address blocked after repeated bad signatures → 429 `rate_limited` with `Retry-After` (§4.7).
1. Malformed headers → 400 `bad_request`.
2. Unknown or revoked `kid` → 401 `unknown_key`.
3. Wrong epoch → 401 `stale_epoch`.
4. `|timestamp − camera_now| > 120 s` → 401 `clock_skew`.
5. Constant-time HMAC comparison fails → 401 `bad_signature`.
6. Nonce already seen for this `kid` → 401 `replay`.
7. Only then the nonce is recorded, so unauthenticated junk cannot fill the cache.

Bodies are hashed while they are read. Bodies up to 64 KiB are read fully before the handler runs. Uploads stream into a temporary file and are committed only if the hash matches; a mismatch is 401 `bad_signature`.

### 4.3 Clock, epoch, replay

The camera clock may be wrong at boot, and may later be stepped by the phone, GPS or NTP. Signatures therefore never depend on the camera clock being correct:

- **Camera time, not phone time.** Every response, including 401s, carries `Dtt-Time` (camera Unix seconds) and `Dtt-Epoch`. The client keeps `offset = Dtt-Time − phone_now` from the latest response and signs with `timestamp = phone_now + offset`. The 120 s window then only has to absorb network delay and drift during a session.
- **Epoch.** The server picks a random 64-bit `epoch` when camweb starts, and picks a new one whenever the wall clock is stepped: by `PUT /api/v1/time`, by GPS or NTP, or when camweb notices the wall-minus-monotonic difference move by more than 2 s. A request whose `Dtt-Epoch` is not the current one is refused. So a request captured before a reboot or clock step can never be replayed, even when a resetting clock repeats old timestamps.
- **Nonce cache.** The server keeps `(kid, nonce)` pairs for 300 s of monotonic time, which is longer than any timestamp the window still accepts within one epoch. The cache holds at most 8192 entries, about 330 KB. When it is full, signed requests get 503 `busy`; that takes more than 27 signed requests a second sustained, from paired clients only.
- **Client retry rule.** On 401 `stale_epoch` or `clock_skew`, the client takes `Dtt-Epoch`/`Dtt-Time` from the response, re-signs with a new nonce and retries **once**. This is safe for any method, because a 401 means the request was not executed. The event socket also pushes `epoch_changed` (§5), so connected clients rarely hit this.

### 4.4 What HMAC does and does not give

- It does give: authentication and integrity of requests, replay protection, and per-phone revocation.
- It does not give confidentiality or response authenticity. On the hotspot, WPA2/WPA3 provides both against outsiders, because the PSK handshake also proves the access point knows the passphrase. On home Wi-Fi, other devices on the LAN can read and alter traffic. §14.3 covers TLS as a later option.
- Endpoints that reveal secrets (`network/hotspot/rotate`) are hotspot-only.

### 4.5 Key material at rest

- Camera: `/data` (UBI `dtt` volume, PLAN §4) holds the client table (`kid`, name, kind, 32-byte key, created and last-seen times), the device Ed25519 key and `camera_id`. The file is mode 0600 and owned by camweb. Factory reset erases it.
- App: the key is wrapped with an Android Keystore key. It never appears in logs or backups.

### 4.6 Web UI authentication (decided, Q2)

Browsers cannot hold a phone key comfortably. More importantly, they have no WebCrypto (`crypto.subtle`) on a plain-HTTP origin, because that is not a secure context, so they cannot run the PAKE or HMAC without shipping crypto in JavaScript. v1 therefore uses a sign-in code and a cookie:

1. On the camera display, *Sign in a browser* shows a separate 6-digit code (valid 2:00). The hotspot keeps its passphrase, as it always does.
2. The browser loads `http://192.168.1.1:8080/` and sends `POST /api/v1/web/login {"code": "492817", "name": "Laptop"}` with `X-Camweb: 1`.
3. → 200 with `Set-Cookie: dtt_session=<43-char base64url of 32 random bytes>; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000` and body `{"kid": "…"}`. The camera stores only SHA-256 of the token. The session appears in `GET /api/v1/clients` as `kind: "browser"` and can be revoked there.
4. A wrong code counts as a failure. After 5 failures, or when the code expires, sign-in closes. At most 1 attempt per second.
5. `POST /api/v1/web/logout` ends the session and clears the cookie.

Trade-offs:
- The code travels in clear inside WPA2. It is single-use and short-lived, and anyone able to read it on the hotspot already holds the PSK.
- The cookie is a bearer token with the same exposure.
- By default `web/login` is hotspot-only and sessions are refused on home Wi-Fi (403 `not_on_hotspot`). A setting `web_on_home_wifi` (off by default) can lift that (Q2).
- The Go camweb's HTTP Basic password (`camweb_password` in `config.txt`) is removed in v1.
- Where a browser user gets the hotspot passphrase is Q3. The recommendation is a *Wi-Fi details* screen on the camera display (physical access is the root of trust), plus *Share* in the app.

CSRF protection for cookie requests is `SameSite=Strict`, plus the required `X-Camweb: 1` on non-GET requests, plus the `Origin` check (§2.5). WebSocket upgrades from browsers are authorised by cookie plus a matching `Origin`. Media elements (`<img>`, `<video>`) work because the cookie is sent with them.

### 4.7 Back-off after bad signatures (PLAN §11 S5)

The camera counts failed signed requests per source IP address: 401 `bad_signature` and `unknown_key` (also on `pair/confirm`). Stale epochs, clock skew and replays do not count, because honest clients cause them and recover by themselves.

| Rule | Value |
|---|---|
| Failures that start a block | 10 within 60 s |
| First block | 30 s; each further block doubles, up to 15 min |
| While blocked | Every signed request from that address gets 429 `rate_limited` with `Retry-After`, before its signature is checked. Unsigned endpoints (`hello`, `pair/start`, `pair/finish`, `web/login`, which have their own limits) and cookie requests are not affected |
| Forgetting | An address with no failures for 10 min after its last block ends starts again at 30 s |
| Table size | 256 addresses; the least recently failing one is dropped beyond that |

On the hotspot every phone has its own address. On home Wi-Fi a NAT could put several devices behind one address; that is accepted, because only clients that keep sending bad signatures cause blocks.

---

## 5. Status push: `GET /api/v1/events`

There is one WebSocket per client, which replaces polling (PLAN §7). Subprotocol: `Sec-WebSocket-Protocol: dtt-events.v1`.

- **Authentication.** Phones sign the upgrade GET like any request. Browsers use the cookie and a matching `Origin`.
- **Connection limits.** One events connection per `kid`: a new one replaces the old, which is closed with code 4001 `replaced`. This clears half-open sockets after Wi-Fi drops. There are at most 16 connections in total (one per client).
- **Message direction.** Server → client: one JSON object per text frame, normally under 1 KB. Clients send nothing except WebSocket control frames. The server ignores client text frames, and closes with 1008 after 10 of them.
- **Close codes.** `4000` camera shutting down or rebooting · `4001` replaced · `4002` key or session revoked · `4003` the client fell too far behind (send buffer over 64 KB) · `1001` camweb restarting.

### 5.1 Envelope and sequencing

```json
{"type": "state", "stream": "9b4016925a383755", "seq": 42, "time": "2026-12-18T09:00:01Z", "data": {…}}
```

| `type` | Meaning |
|---|---|
| `snapshot` | First message of a fresh connection. `data` is the full state (§5.2), and `seq` is the last sequence number it includes. |
| `resumed` | First message of a successful resume. `{"seq": <since>, "replay": n}` is followed by the n missed messages, each with its original `seq`. |
| `state` | Changed sections. Each key in `data` replaces that whole section. |
| `event` | Something happened (§5.3). |
| `heartbeat` | Sent after 15 s without other messages. Carries the current `seq`. |
| `performance` | Live Performance sample, only on connections opened with `?performance=1` (§17.2). Unnumbered, not replayed. |

- `stream` is a random 64-bit id chosen when camweb starts. `seq` starts at 1 for each stream and increases by 1 for every `state` and `event` message. `snapshot`, `resumed` and `heartbeat` do not use up a number.
- **Resume.** Reconnect with `?stream=<id>&since=<last seq seen>`. If the stream matches and the server's ring buffer (the last 256 messages) still holds `since+1`, it sends `resumed` and replays. Otherwise it sends a `snapshot`, with `"lost": true` if events may have been missed. In that case the client reads `GET /api/v1/events/history` (§5.4).
- **Heartbeat and liveness.** The client treats 40 s without any message as a dead connection. It reconnects with backoff of 1, 2, 4, 8 s, capped at 15 s, and only while it wants status (app in the foreground, or the foreground service running for triggers).
- **Change rate.** `gps` at most 1 Hz while moving. `thermal` at most every 10 s, unless the heat step changes. `sd.free_bytes` on a change of 64 MB or more, or on a state change. Everything else on change.

### 5.2 State sections

The same object is returned by `GET /api/v1/status`, which is meant for a one-off read such as a widget refresh, and not for polling.

| Section | Fields |
|---|---|
| `device` | `camera_id`, `model`, `os_version`, `api_revision`, `uptime_s`, `time`, `time_valid`, `time_source` (`unset`/`phone`/`gps`/`ntp`), `utc_offset_s`, `country` (§10.3; `""` until a phone gives one), `epoch` |
| `recording` | `state` (`recording`/`stopped`/`starting`/`error`/`unknown`), `mode` (`normal`/`parking`/`lapse`), `audio`, `since`, `event_active` (an event or marked clip is being written) |
| `cameras` | `front`, `rear`: `state` (`ok`/`absent`/`no_signal`/`error`; `absent`: not configured, or no camera on the cable, shown as "not connected"), `resolution`, `fps`, `codec` |
| `sd` | `state` (`ok`/`missing`/`error`/`full`/`formatting`/`slow`/`needs_format`), `total_bytes`, `free_bytes`, `protected_bytes`, `write_latency_ms` (recent p95), `loop_ok` (the loop can still free space). recorderd's `slow`: over the last 10 s, writing took more than nine tenths of the time (more than half where the write-back is left to the kernel, `writeback=kernel`; paced, the card writer waits for the card in every write, so the share is the card's whole duty and a healthy card is well above half), or writes that neither sync nor wait for the card between their slices have a p95 above 200 ms (a write that syncs waits for seconds of video, one that paces its write-back for the megabytes before it; neither is slow by itself). A card that cannot take the recording's rate is `slow` by the first rule within about 10 s; one that just can is `slow` for some seconds after a stall, while it catches up |
| `gps` | `fix` (`none`/`2d`/`3d`), `satellites`, `lat`, `lon`, `speed_mps`, `heading_deg`, `hdop`. Position fields are omitted without a fix |
| `thermal` | `step` 0–3, `step_name` (`normal`/`warm`/`hot`/`critical`), `soc_c`, `battery_c`, `actions` (any of `screen_dim`, `live_off`, `downloads_paused`, `fps_reduced`, `shutdown_pending`, cumulative: step 1 `screen_dim`, step 2 adds `live_off` and `downloads_paused`, step 3 adds `fps_reduced`; while parked at step 2 or above both channels drop to their lowest rate and keep recording; there is no `rear_off`: the rear camera never turns off on its own, D18). Not sent yet by the camera: `step`, `step_name` and `actions` are left out, because a step of 2 ends live view in the app too, and the owner decides about that first (camweb `HEAT_STEP_TO_CLIENTS`; mock mode sends them). Thresholds belong to `powerd` (stock shuts down at an NTC reading of 85 °C, research §Heat) |
| `power` | `source` (`acc`/`usb`/`battery`), `acc`, `parking`, `battery.mv`, `battery.charging`, optional `battery.pct`, optional `shutdown_in_s`, and with it `shutdown_reason` (`power_loss`/`low_battery`/`acc_off`/`heat`/`parking_timeout`/`request`) |
| `wifi` | `mode` (`hotspot`/`home`/`pairing`/`off`), `band` (`5ghz`/`2.4ghz`), `channel`, `clients` (stations on the hotspot), `home.configured`, `home.connected`, optional `home.ssid` |
| `activity` | `live_viewers`, `downloads`, `downloads_throttled`, `event_clients` |
| `update` | `state` (§11), optional `version`, optional `progress_pct` |
| `performance` | Feature `performance` only: §17.1 |

### 5.3 Event kinds

Events that are also stored in history (§5.4) carry `history_id`.

| `kind` | Data | Stored |
|---|---|---|
| `gsensor` | `g_peak`, `parking`, `clip_ids` | yes |
| `moment_marked` | `moment_id`, `clip_ids` (sent once the post-window has been written) | yes |
| `not_event` | `moved` (`{old_clip_id: new_clip_id}`) | yes |
| `clip_saved` | `clip_id`, `category`. For Event, marked and Photo clips only: loop clips would be too chatty, and `sd` changes cover them | no |
| `storage` | `level` (`warning`/`critical`), `reason` (`low_space`/`slow_writes`/`write_error`/`card_removed`/`needs_format`/`events_overwritten`/`event_space_full`), optional `free_bytes` | yes |
| `heat` | `step`, `previous_step`, `actions` | yes |
| `power` | `change` (`acc_on`/`acc_off`/`parking_start`/`parking_end`/`battery_low`/`shutdown_pending`), optional `parking_in_s`, optional `shutdown_in_s` | yes |
| `recording_error` | `message` | yes |
| `client` | `change` (`paired`/`revoked`), `kid`, `name`, `client_kind` | yes |
| `epoch_changed` | `epoch`, `reason` (`clock_set`/`clock_jump`) | no |
| `update` | `state`, optional `version`, optional `code` (on failure) | yes |
| `performance_result` | `result_id`, `result_kind` (`accel`/`decel`/`lap`), `time_s`, `quality` (§17) | yes |

Examples: `contracts/vectors/events.json`.

### 5.4 History

`GET /api/v1/events/history?after=<history_id>&limit=` → `{"items": [{"history_id": 118, "time": "…", "kind": "gsensor", …}], "next_cursor": …}`, oldest first. The camera keeps the last 500 stored events in `/data`. This lets a phone that was away (parking) learn what happened. Written rarely, at most one write per event.

---

## 6. Home still picture (UI-10)

`GET /api/v1/still/{camera}?size=small|large`, where `camera` is `front` or `rear`. The default size is `small`.

- **Source.** One frame of the low-resolution stream through the hardware JPEG encoder: `small` about 640×360, `large` about 1280×720. There is no SD access and no software encoding.
- **Cost control.** The server encodes at most one frame per second per camera and size, and shares that frame between all clients.
- **Response.** `200 image/jpeg` with these headers:

| Header | Value |
|---|---|
| `Cache-Control` | `private, no-cache` (the client may keep the image but must revalidate) |
| `ETag` | `"<frame counter>-<size>"`. `If-None-Match` with the current tag gets 304, for example when the picture has not changed because recording is stopped |
| `Dtt-Captured-At` | Capture instant (RFC 3339) |
| `Dtt-Refresh-S` | Suggested refresh interval: 3 normally; 5 when `thermal.step` ≥ 1, on battery, or when the SD card is slow |

- **Errors.** 503 `camera_unavailable` (rear camera absent or no signal) or 503 `heat` (step 3).
- **Client rules (normative for the app).**
  - Refresh every `Dtt-Refresh-S` seconds, never faster than every 2 s and never slower than every 5 s while the picture is on screen.
  - Stop when it is off screen, when the sheet is raised, or when the app is in the background.
  - Live video (§7) starts only on tap, or when the picture stays in view (the app sets the dwell; 8 s suggested). Stills stop while live video plays.

---

## 7. Live view

`GET /api/v1/live/{camera}`, where `camera` is `front` or `rear`. It is a long-lived streaming HTTP response (not a WebSocket), with the framing of today's Go camweb (`camweb/live.go`), unchanged:

```
repeat: [kind u8][length u32 big-endian][payload: length bytes]
```

| kind | Payload |
|---|---|
| 1 | JSON metadata, e.g. `{"codec":"hvc1.1.6.L150.B0","width":1280,"height":720,"format":"h265"}`. `codec` is an RFC 6381 string; `format` is `h264` or `h265` |
| 2 | MP4 init segment (`ftyp`+`moov`, one video track, timescale 90 000) |
| 3 | Media fragment (`moof`+`mdat`) for one non-key access unit |
| 4 | Error. v1: the §2.3 error object. Today: `{"error":"…"}` |
| 5 | Media fragment for a key frame, where clients can resync |

- **Stream order.** The stream starts with kind 1 and kind 2 at the first key frame. A new 1+2 pair is sent whenever the parameter sets change. Clients MUST ignore unknown kinds, so audio may be added later as a new kind.
- **Content.** The low-resolution stream only, repackaged and never re-encoded (PLAN §7). For the rear camera, which stream that is remains to be decided (Q7). There is no audio in v1.
- **Viewers.** At most 2 live viewers in total. A third gets 503 `too_many_viewers` with `Retry-After: 5`.
- **Server stop rules.** The server ends a stream with a kind 4 frame when:
  - the heat step reaches 2 or higher (`heat`): in mock mode only. On the camera live view goes on while it is hot (DECISIONS D24);
  - the client stops reading for 5 s (`slow_client`; no frame is sent if writes are blocked);
  - the stream has run for 10 minutes (`session_limit`). The app may reconnect if the view is still visible;
  - the client's key is revoked (`revoked`);
  - the rear camera is no longer on the cable, so `cameras.rear.state` became `absent` (`camera_unavailable`, rear streams only, within about 4 s; the picture itself goes on as a dark frame at full rate, so a client cannot see it from the frames). A new request then gets 503 `camera_unavailable` until the camera is back. `no_signal` does not end a stream this way: the recorder restarts the camera's channel;
  - the recorder restarts its stream, after which the client reconnects.
- **Phase 1 behaviour.** In Phase 1 the source is stock RTSP (`rtsp://127.0.0.1/liveRTSP/av0`/`av1`). camweb turns the streamer on for the first viewer and off 20 s after the last one, as it does today.
- **Client rules (normative).**
  - Start only on tap or sustained view (UI-10).
  - Stop when the sheet is raised, the app goes to the background or the screen turns off.
  - In Android Auto, live video may run while driving as a rear-view display (UI-11, replacing UI-7's parked-only rule). It is an app-side rule; the camera does not know where a viewer is shown. A rear-view client reconnects after `session_limit` while its view is still visible.
  - A client SHOULD hold one live stream at a time, and switch cameras by closing one stream and opening the other.

---

## 8. Files

### 8.1 Layout and names

SD root `/mnt/mmc`. Folders are `Normal`, `Event`, `Parking`, `Lapse` and `Photo`, each with `Front` and `Back`, and low-resolution companions in `.s_<Camera>`. Clip names follow `%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s` (CONTRACTS). v1 adds two sidecar folders written by `recorderd` (CONTRACTS): `.t_<Camera>` for thumbnails and `.h_<Camera>` for incident hashes.

Parsing rules (core and camweb share them; vectors in `clip_names.json`):
- The shape is camweb's `fileNameRe`, except that the camera letter is restricted to `F` (front) or `B` (rear) and the date and time must be a real calendar instant.
- Extensions: `mp4|MP4|jpg|JPG|ts|TS`.
- Type codes: `NO` Normal, `EV` Event, `PA` Parking, `TL` Lapse, `PH` Photo. Marked moments are `EV` clips with `reason` `marked` (§9.1); `MK` (marked) may still appear on cards written by an earlier recorderd. An unknown type is still valid, with category `null`, and the folder decides.
- `clip_id` = `<Category>/<name without camera letter and extension>`, e.g. `Normal/NO20261217-101500-000101`. It groups the front and rear files of one clip.
- `path` = `<Category>/<Front|Back|.s_Front|…>/<name>`, as in the Go camweb today.

### 8.2 Listing

`GET /api/v1/files?category=Event&camera=all|front|rear&limit=50&cursor=…` (newest first, by `local_time` then index)

```json
{"items": [{
  "id": "Event/EV20261217-101642-000201", "category": "Event", "type": "EV",
  "local_time": "2026-12-17T10:16:42", "index": 201, "duration_s": 60.0,
  "protected": true, "reason": "gsensor", "hashed": true,
  "files": [
    {"camera": "front", "name": "EV20261217-101642-000201F.mp4", "path": "Event/Front/EV20261217-101642-000201F.mp4",
     "size_bytes": 187654321, "modified_at": "2026-12-17T09:17:42Z", "kind": "video", "growing": false,
     "thumb": true, "low_res_path": "Event/.s_Front/EV20261217-101642-000201F.mp4"},
    {"camera": "rear", "name": "EV20261217-101642-000201B.mp4", "path": "Event/Back/EV20261217-101642-000201B.mp4",
     "size_bytes": 61234567, "modified_at": "2026-12-17T09:17:42Z", "kind": "video", "growing": false, "thumb": true}
  ]}],
 "next_cursor": "…"}
```

- `kind` is `video` or `photo`.
- `growing` is true while the recorder may still append, which includes the 90 s protection window of today's camweb. With `recorderd` it goes by `recording.state` (§5.2): 90 s after the last write while it records or does not answer, 10 s once it says that it has stopped. A file dated more than 90 s in the future (the clock was ahead and has been corrected) is closed.
- `duration_s` is optional. A listing never waits for the card to find a length: it gives the ones the camera knows, and the others are read after the answer, newest clip first, in the background at the lowest priority (a recorderd clip takes a read per fragment, one a second of video). A later listing has them, so a client that wants the lengths asks for the page again after a while. At most 400 clips wait to be read; a clip past that is read after another listing with it. None is read while `sd.state` is `slow` (clips that waited 30 s for that are dropped, as past the 400) or the card is missing, failing or being formatted. Without a length for good are clips whose file does not say one (a damaged file) and photos; without one for now are clips still being written or closed in the last 10 s. Lengths are not kept over a restart of the camera.
- `protected` is true for Event and marked clips; `reason` is `gsensor`, `parking`, `manual` or `marked`.
- `hashed` is true when a manifest exists.

`GET /api/v1/files/summary` → `[{"category":"Event","camera":"front","count":12,"bytes":2147483648,"low_bytes":134217728}, …]`. `low_bytes` (additive, 24 Dec 2026) is the low-resolution copies of the same clips.

### 8.3 Thumbnails

`GET /api/v1/thumb/{path}`: the JPEG that `recorderd` wrote with the hardware encoder at clip start, in `.t_<Camera>/<name without extension>.jpg`. It is served with `Cache-Control: private, max-age=86400` and a strong `ETag`. 404 `no_thumbnail` when there is none, as on all Phase 1 clips; the client then falls back to a frame of the low-resolution companion.

### 8.4 Media download

`GET /api/v1/media/{path}`: any recording, companion or `GPSData*.txt` that the Go camweb's `resolveMediaPath` allows. Nothing else on the card is reachable.

- **Ranges.** `Range` with a single range only (206; 416 if unsatisfiable). Multiple ranges get 200 with the full body. `If-Range` is honoured.
- **Caching.** Closed files: strong `ETag` (`"<size>-<mtime ns>"`, the time rounded down to 2 s as the card's FAT keeps it, so a file that has not changed keeps its tag) and `Cache-Control: private, max-age=86400`. Growing files: no `ETag`, `Cache-Control: no-store`.
- `?download=1` adds `Content-Disposition: attachment; filename=…`.
- **Low I/O priority** (normative semantics; PLAN §7, "recording always wins"):
  - The server reads in chunks of at most 256 KiB, at idle I/O class.
  - It reads a few chunks ahead of the network (camweb: 6 of 128 KiB, its memory for a download).
  - It serves at most 2 downloads at once (503 `busy`, `Retry-After`). A download has ended when its client closes the connection, whatever the server is waiting for then. A third request waits up to 1 s for one to end before it is refused, so a player can close one connection and open the next at once.
  - A camera MAY hold downloads up while its recorder cannot keep up: 503 `sd_busy` with `Retry-After` before any bytes are sent; during a transfer it **pauses** sending and keeps the connection open for up to 30 s, then closes it. `sd.state` `slow` (§5.2) alone is no reason: it says that writes take long, and a download makes them take longer. camweb does it in mock mode only.
  - The client MUST tolerate stalls, and MUST resume with `Range` and `If-Range` rather than starting over.
  - `activity.downloads_throttled` is true while at least one download is paused.
- Phones add the signature headers to every request (also range requests from the media player). Browsers rely on the cookie.

### 8.5 Delete

`POST /api/v1/files/delete`
```json
{"paths": ["Normal/Front/NO20261217-101500-000101F.mp4"], "ids": ["Normal/NO20261217-101600-000102"], "include_protected": false}
```
→ 200 `{"deleted": ["…"], "failed": {"<path or id>": {"code": "file_in_use", "message": "…"}}}`

- At most 500 entries.
- An `id` deletes every camera's file of that clip.
- Deleting a recording also deletes its companions (`.s_`, `.t_`, `.h_`). Companions cannot be deleted on their own.
- **Recent-file protection (as today):** a file the recorder has open, or that was modified less than 90 s ago while recording, fails with `file_in_use`.
- Protected clips (Event, marked or hashed) fail with `protected` unless `include_protected` is true.

### 8.6 GPS logs

- `GET /api/v1/gps` → `[{"name": "GPSData000001.txt", "size_bytes": 53000, "modified_at": "…"}]`, newest first.
- Raw log: `GET /api/v1/media/GPSData000001.txt` (Range supported). Trips, maps and G-force are computed on the phone from raw logs (PLAN §7).
- `GET /api/v1/gps/{name}/points?max=5000` → `[{"t": 1797584400, "lat": 52.52, "lon": 13.405, "speed": 36.0, "heading": 270.12}]`, parsed with the v1 line rules and evenly downsampled: `t` UTC Unix seconds, `speed` km/h, `heading` degrees from north. This is for the web UI.

Line format (stock; checked on the owner's A800S, Q8): a `$V0n` header, then `ts,status,lat,lon,heading,speed,a1,a2,a3,clip,0,0,0` (`"%lld,%c,%f,%f,%d,%d,%.2f,%.2f,%.2f,%s,0,0,0"`). `ts` is UTC Unix seconds from the GPS, column 5 the heading in 0.01° (0–35999) and column 6 the speed in cm/s. The Go camweb's `gps.go` named columns 5 and 6 `speed,heading`; that was wrong. v1 line rules (vectors `gps_lines.json`, with the Go camweb's result next to each):
- Trim spaces. Skip empty lines and `$` headers. Require at least 6 fields.
- `status` must be `A`.
- `ts` must be 1–12 digits.
- `lat`/`lon` must be plain decimals and not both 0.
- A value above 90 (latitude) or 180 (longitude) is read as NMEA `ddmm.mmmm`, using the camweb heuristic. After conversion, values outside ±90/±180 are rejected.
- Columns 5, 6 and `a1–a3` are numbers, or `null` when invalid. The parser converts at once: `heading` = column 5 / 100 (degrees), `speed` = column 6 × 0.036 (km/h, computed as × 36 / 1000). Nothing after the parser sees the raw columns.
- `clip` is set when field 10 is a valid clip name.
- Differences from the Go camweb: it treats a bad `ts` as 0, accepts exponent notation, keeps out-of-range values, turns invalid speed into 0 and passes columns 5 and 6 on raw under swapped names.
- The heuristic misreads `ddmm` values within about 1° of the equator or 2° of the prime meridian. The meaning of `a1–a3` needs a Phase 0 sample (Q8).

### 8.7 Clip telemetry

Feature `telemetry`. A clip can have a telemetry sidecar: GPS fixes at the GPS rate, the camera clock and the accelerometer, written while the clip records. The format is recorder-neutral: in Phase 1 `perfd` writes it next to cardv's clips, and later `recorderd` writes the same file (CONTRACTS "Storage"). The app's overlays (Clean, Evidence, Performance, Trip) read it; plain video players use the generated `.srt`.

- Listings (§8.2) add `"telemetry": true|false` to each clip while the feature is on.
- `GET /api/v1/telemetry/{clip_id}` (also `?format=jsonl`) → the sidecar as is, `application/x-ndjson`. `GET /api/v1/telemetry/{clip_id}?format=srt&units=kmh|mph` → SubRip, `application/x-subrip`, named `<base>F.srt` so players pick it up next to the front file. Both are `Cache-Control: no-store` while the file is still growing (changed in the last 10 s) and `private, max-age=60` afterwards.
- Errors: 404 `not_found` (not a clip id), 404 `no_telemetry`, 400 `invalid_value` (format or units), 503 `sd_missing`.
- Deleting a clip (§8.5) deletes its sidecar with its last recording. A lock (Normal → Event) moves it with the clip; `find_sidecar` also looks in the other categories by time and index, because the type code changes on a move.

**File.** `<Category>/.tlm/<clip base>.jsonl`, one file for both cameras, JSON Lines (`core::telemetry`):

1. Header, the first line:
   ```json
   {"format":"dtt-telemetry","version":1,"clip_id":"Normal/NO20261219-101500-000101","clip_start_local":"2026-12-19T10:15:00.240","clip_start_source":"created","writer":"perfd","gps":{"receiver":"URANUS5","rate_hz":10.0},"accel":{"chip":"MC3413","range_g":2.0,"rate_hz":32.0,"axes":"chip"},"fields":["t_ms","offset_ms","lat","lon","speed_mps","heading_deg","alt_m","fix","sats","hdop","acc_m","ax","ay","az","g_long","g_lat"]}
   ```
   `clip_start_source`: `recorder` (the recorder knows the first frame's time), `created` (the file appeared then; Phase 1, about ±0.5 s) or `name` (the second in the clip name).
2. Records: arrays in `fields` order, one per GPS fix. `t_ms` is GPS time (UTC Unix ms). `offset_ms` is the camera clock minus GPS time, so the camera local time is `t_ms + offset_ms`, and the clip time is that minus `clip_start_local`. `fix` is 0, 2 or 3. `acc_m` is the 1σ horizontal accuracy from `GST`. `ax`/`ay`/`az` are in g on the chip's own axes, averaged since the previous record. `g_long` (forward positive) and `g_lat` (left positive) are in the vehicle frame, once the mounting is learned. Unknown values are `null`. New fields are only appended; readers map by name.
3. Marks, objects at any point after the header: `{"mark":"test_start"|"test_end"|"lap","t_ms":…,"result_id":"…","lap":3,"time_s":6.17,"label":"0–100 km/h"}`.
4. Fused samples at the accelerometer rate, once the axis is learned: `{"f":[t_ms,speed_mps,g_long,g_lat]}` (§17.6).

Readers skip unknown objects and malformed lines (a power cut can cut the last one). A sidecar starts with up to 1 s of fixes from before the clip appeared.

**SRT.** At most two cues a second from the clip's first frame. Text: camera local date and time, position, speed in the asked unit, heading and satellites. CRLF line ends.

### 8.8 Fragment index

Feature `clip_index`. `recorderd`'s clips are fragmented MP4 (`ftyp`, `moov`, then one `moof` and `mdat` after the other) without an index of their own, so a player can neither seek in one nor know its length before it has all of it. `GET /api/v1/index/{path}` says where the fragments are. `path` is that of a recording or its low-resolution companion, as in §8.4.

```json
{"size": 262144000, "etag": "\"262144000-1797584400000000000\"", "init_size": 1204, "track_id": 1, "timescale": 90000,
 "fragments": [[1204, 2184533, 0, 45000, 0], [2185737, 2179120, 45000, 45000, null], …]}
```

- `size` is the file's size and `etag` the strong `ETag` its download has (§8.4). Use it as `If-Range` for every part. It is `null` while the file may still grow; `size` and `fragments` are then those of this moment.
- `init_size`: bytes before the first fragment. `track_id` and `timescale` (ticks a second) are the video track's.
- A fragment is `[offset, size, start_ticks, duration_ticks, key]`. It goes from its `moof` to the next one. `key` is the ticks from its start to its first key frame of the video track, `null` when it has none. The recorder cuts fragments by time, so a key frame can lie anywhere in one. To start at a time, read from the last fragment whose key frame is not after it, and drop the pictures before that key frame. A fragment that is cut off at the end of the file is left out.
- The camera reads the head of each fragment and never the media (one read of 1 KB a fragment), at idle I/O class. It keeps nothing, so ask once for a clip. It looks up one clip at a time: another request waits up to 3 s for its turn, then gets 503 `sd_busy` with `Retry-After: 1`. When the client closes the connection it stops.
- Errors: 404 `not_found` (also for paths that are no recording), 422 `not_fragmented` (a clip of the stock recorder, a damaged file, or a clip without a whole fragment yet: download all of it), 503 `sd_missing`, 503 `sd_busy` with `Retry-After` (the card is being formatted, or other lookups hold the turn).

---

## 9. UI-8 features

### 9.1 Mark this moment

`POST /api/v1/moments {"at": 1797584430, "pre_s": 30, "post_s": 30}`
- `at` is in camera time and defaults to now.
- `pre_s` ranges from 0 to 60 and `post_s` from 10 to 60.

→ 202 `{"moment_id": 7, "clip_ids_pending": true}`

- The recorder protects every clip that overlaps `[at−pre_s, at+post_s]`. It moves them into `Event` with type code `EV`, as the stock recorder's locked clips, and hashes them (§9.3). The manifest and the files listing say `reason: "marked"` (Q5). A clip that is already an Event keeps its reason. Clip ids are final once moved: `moment_marked` and `GET /moments` name the `Event/EV…` ids.
- 409 `event_space_full` (recorderd): the owner keeps old event clips and their share of the card is full (§10.1 "Card space"). The recording goes on in normal clips and nothing is protected.
- When the post window has been written, the event `moment_marked` lists the final `clip_ids`.
- A clip that is already an event stays `EV`.
- `GET /api/v1/moments` lists them, newest first.

### 9.2 Not an event

`POST /api/v1/files/not-event {"ids": ["Event/EV20261217-101642-000201"]}` → 200 `{"moved": {"Event/EV20261217-101642-000201": "Normal/NO20261217-101642-000201"}, "failed": {}}`

- The clip moves back to `Normal`, its type code becomes `NO`, it loses protection (so the loop may overwrite it), and its hash manifests are deleted.
- The event is recorded in history. There is no other effect in v1. In particular, nothing is sent anywhere.
- Applies to `EV` clips (impacts and marked moments; also `MK` from an earlier recorderd). Otherwise the entry fails with `invalid_value`.

### 9.3 Incident pack: per-fragment hashes

The camera records proof for Event and marked clips only (PLAN §7). The app assembles and verifies the pack.

**On the camera.**
- Hashing runs while a clip is flagged.
- `recorderd` hashes each fragment with SHA-256 from the bytes it wrote, on its hasher thread, right after the write (`"hashed": "live"`). Fragment 0 is the init segment (`ftyp`+`moov`); after that, one fragment per `moof`+`mdat`.
- Fragments written before the trigger, in the current or previous clip, are re-read once and hashed straight away (`"hashed": "catch_up"`). So is a fragment written while flagged whose bytes the hasher could not keep in memory (it holds at most 8 MiB not yet hashed, or one fragment where a single one is larger: a front second from about 68 Mbit/s). The manifest records which hashes are which; the format is unchanged.
- When the clip closes, `recorderd` writes the manifest and signs its exact bytes with the camera's **device key**. That is an Ed25519 key generated on the camera at first boot, kept in `/data` and never exported. It is unrelated to 70mai's signing (D9) and separate from the release key (§11).
- If power is cut first, the manifest is completed and signed at the next boot, and `signed_at` shows the delay.
- Files: `.h_<Camera>/<name>.manifest.json` and `.h_<Camera>/<name>.manifest.sig` (64 raw bytes).

| Choice | Why |
|---|---|
| SHA-256 | Verifiable by anyone with `sha256sum`. The cost is acceptable because only event and marked clips are hashed. |
| Ed25519 device key | Small, fast to verify, deterministic signatures, no AES. The public key reaches the phone authenticated, inside the pairing bundle. |
| Signing raw manifest bytes | Avoids JSON canonicalisation bugs. |

`GET /api/v1/manifest/{path}` → `{"manifest": "<b64u exact bytes>", "signature": "<b64u 64 bytes>", "device_key_id": "<16 hex>"}`, or 404 `not_hashed`.

Manifest (`format: dtt-incident-manifest-v1`; example in `incident_manifest.json`):
```json
{"format": "dtt-incident-manifest-v1", "camera_id": "…", "device_key_id": "…",
 "clip_id": "Event/EV20261218-100002-000502", "reason": "gsensor",
 "file": {"path": "Event/Front/EV20261218-100002-000502F.mp4", "size_bytes": 987, "sha256": "…"},
 "hash_alg": "sha256", "time_valid": true, "started_at": "…", "closed_at": "…",
 "fragments": [{"i": 0, "offset": 0, "length": 96, "sha256": "…", "hashed": "catch_up", "at": "…"}, …],
 "signed_at": "…"}
```
`device_key_id` = the first 8 bytes of SHA-256(public key), in hex.

**Verification** (the core does this; the vectors include tampered cases):
1. `device_key_id` must match the device key received at pairing, which is also stored in the pack. Then the Ed25519 signature over the manifest bytes must verify. If it does not, **stop**.
2. `format` and `hash_alg` must be known. The fragments must be contiguous from offset 0 to `size_bytes`, and the file size must equal `size_bytes`.
3. Hash each `file[offset : offset+length]` and compare. The result is reported per fragment, so damage can be located.
4. Compare the SHA-256 of the whole file.

**Pack** (built by the app):
- A ZIP with stored, uncompressed entries containing:
  - `incident.json`: pack index with the format `dtt-incident-pack-v1`, the camera id, the device public key, the list of entries with their SHA-256, the creation time and the app version;
  - each clip file;
  - for each clip, `<name>.manifest.json` and `<name>.manifest.sig`;
  - optionally an unsigned GPS log excerpt;
  - a `README.txt` explaining how to verify with `sha256sum` and any Ed25519 tool.
- The pack index itself is unsigned. Trust comes from the camera-signed manifests.

---

## 10. Settings, actions, time, network, clients

### 10.1 Settings

`GET /api/v1/settings` →
```json
{"schema": [{"id": "VideoRes", "group": "Recording", "label": "Video resolution", "help": "…", "type": "enum",
             "options": [{"value": "3840x2160P30", "label": "4K 2160p"}], "apply": "live"}],
 "values": {"VideoRes": "3840x2160P30"}}
```

`PATCH /api/v1/settings {"values": {"VideoRes": "1920x1080P30", "SpeedUnit": "mph"}}` → 200 `{"applied": {"VideoRes": "restart", "SpeedUnit": "live"}}`

- Atomic: every value is validated first. Any invalid value means 400 `invalid_value` (or `unknown_setting`), with `details.errors` listing the failures, and nothing is applied.
- Setting ids are opaque. Clients render forms only from the schema. In Phase 1 the ids are the stock property names from the Go camweb's `settings.go`. From Phase 2, `recorderd`/`powerd` define their own ids, and the schema carries them, so clients need no change.
- `apply` tells whether a change takes effect live or after a restart. In Phase 1 a `restart` setting takes effect the next time the camera starts; nothing restarts on its own (restarting the stock recorder within a boot is not safe, CAMERA-ISSUES R4).
- `watermark` (group `Watermark`, `ON`/`OFF`, default `ON`, `apply: restart`): the DTT OS logo in the corner of every clip, front and rear; `OFF` leaves clips without a logo. The stock recorder reads it only when it starts, so a change takes effect the next time the camera starts. dtt-core: `SETTING_WATERMARK`, `watermark_on()`, `set_watermark(on)`.
- `front_mode` (Phase 2, recorderd; group `Video`; `2160p30` default, `1440p30`; `1080p60` is not offered while it records at 30 fps, CAMERA-ISSUES R11; `apply: restart`): the front camera's resolution and frame rate. `restart` here means recorderd restarts its own pipeline; the camera does not reboot and the stock recorder is not involved. Phase 1 has no such id: the stock `VideoRes` has no 60 fps mode, so clients built from the schema never offer 1080p60 while the stock recorder records. The front bit rate (`front_bitrate_mbps`) is given as the 4K value and scaled to the mode (1080p60: 45 → 20 Mbit/s); the rear stays 1080p30. Status `cameras.front` then reports `resolution` `1920x1080` and `fps` 60.
- Burn-in (Phase 2, recorderd; group `Burn-in`, all `apply: live`): `burnin_logo`, `burnin_datetime`, `burnin_speed`, `burnin_gps`, `burnin_background`, `burnin_date_format`, `burnin_time_format`, `burnin_speed_unit` (the stamp), and `burnin_performance` (bool, default `true`, additive 20 Dec 2026): while a Performance test is armed, waiting or timing, for 10 s after its result, and while a lap session is open, a card on the front main stream with the speed, the test name, its state, the timer in hundredths, the result with its quality, split times of distance tests, and for laps the lap clock, the delta to the reference, last and best (§17, recorderd/README.md "Burn-in"). Cardv boots have none of these ids.
- Card space (recorderd; group `Card space`, all `apply: live`; additive 24 Dec 2026): `card_event_percent` and `card_parking_percent` (0, 5, 10, 15, 20, 30, 40, 50; default 0), `card_event_full` and `card_parking_full` (`overwrite`, `keep`; defaults `keep` and `overwrite`). 0 is the rule without a share: event clips are never deleted, and parking clips are looped with normal ones. With a share, `overwrite` deletes the oldest clips of that kind to make room for a new one, and `keep` never deletes any: while the share is full, or normal clips are down to the last ten minutes, new ones are saved as normal clips; an impact then sends `gsensor` with an empty `clip_ids`, marks get 409 `event_space_full`, and one `storage` event says `event_space_full`. Refused (`invalid_value`): the two above 80 % together, and `card_parking_full: keep` without a share for event clips. Before recording would stop for want of space, the oldest parking and then event clips of an `overwrite` share go, whatever their share. Only recorderd's own clips count. Making a share smaller deletes clips, so clients ask first. Cardv boots have none of these ids: the stock recorder has no such setting (its own shares are fixed inside it), and it is not patched.
- There are no driver-assistance settings (ADAS, lane departure, forward collision, car-ahead-moved): the camera's ADAS is not used.
- Speed-camera alerts (group `Speed cameras`, all `apply: live`, §18): `speedcam_alerts`, `speedcam_volume`, `speedcam_types`, `speedcam_speak_when_speaker_off`, `speedcam_overspeed`, `speedcam_overspeed_tolerance`, `speedcam_rest_reminder`.
- Route guidance (group `Navigation`, `apply: live`, §20.4): `route_guidance`, default `OFF`.
- The camera's own screen (group `Camera screen`, all `apply: live`, with the stock recorder and with recorderd): `driving_view` (label "Screen while driving"; `live`, `speed`, `clock`, `off`; default `live`): what the screen shows while the car moves; `driving_keys` (label "Buttons while driving"; `hidden`, `shown`; default `hidden`): with `shown` the driving views also carry the four key labels, each `SAVE` because every key saves the moment while moving (owner, 20 Dec 2026); `language` (label "Language of the camera's screen"; `en`, `hi`, `es`, `pt`, `ru`, `tr`, `pl`, `fa`, the app's own codes; default `en`; `pt` is Brazilian): the language of the menus and messages on the camera's screen, not of the clips or the API's texts. All but `en` need their pack on the camera first (§10.8), else 409 `language_pack_missing`. The camera's menu (Device › More › More) sets it too, so read it before showing it. The screen (shell) owns them; camweb validates and forwards them (CONTRACTS "shell socket"), and the screen changes at once. While the screen does not answer, `GET` leaves the group out and a `PATCH` naming them fails with 503 `camera_unavailable` before anything is applied.

### 10.2 Actions

`POST /api/v1/actions/{name}` with `name` one of `record_start`, `record_stop`, `photo`, `reboot`, `format_sd`, `factory_reset`.

- `format_sd` and `factory_reset` need the body `{"confirm": "<name>"}`; without it, 409 `confirm_required`.
- Response: 200 `{"ok": true}` (`factory_reset`: see below), or 202 for `reboot` once the supervisor has accepted it: the event sockets then close with 4000 and the camera stops its services. If it refuses or does not answer, 503 `unavailable`; nothing was closed and the camera goes on. On a slow link the 202 can be lost with the connection.
- `factory_reset` erases camweb's data in `/data`, including every key, changes the hotspot passphrase and removes the saved home network, so all clients must pair again. In that order: the keys go first, then netd is asked, so a netd that is down or busy never keeps a phone paired. Refused with 503 `pairing_mode` while a pairing is open (§3.2).
- `factory_reset` → 200 `{"ok": true, "rotated": true, "home_cleared": true}` (additive, 22 Dec 2026). `rotated`: the hotspot passphrase changes; the hotspot restarts with it 5 s after the answer. `home_cleared`: no home network is saved any more. `false`: netd refused or did not answer within 6 s, and nothing changed there; *Forget all* on the camera's screen changes the passphrase later. The new passphrase is never in the answer: it is on the camera's screen (QR code or *Wi-Fi*). `"saved": false` as in §10.5. Right after the answer the caller's event sockets close with 4002. Missing fields (older firmware): the passphrase did not change. A client whose answer was lost knows from close code 4002 or 401 `unknown_key` that the reset happened.
- `format_sd` with recorderd (additive 21 Dec 2026): when the recorder records to the card's own mount point (`/mnt/mmc`), the whole card is formatted again, FAT32 with the volume label `DTTOS`, so every file goes, not only clips. The reply comes at once (`{"ok": true, "formatting": true}`); the format runs on its own thread while live view goes on. Meanwhile status `sd.state` is `formatting`, and `photo`, marks, deletes and `not_event` get 503 `sd_busy`; `record_start`/`record_stop` set what happens when the card is back. Recording resumes on the empty card, numbered from 1. If the card cannot be unmounted (a file is open on it) or `mkdosfs` fails, the card stays as it was, recording resumes, and a `recording_error` event says why. A lab run in a folder on the card (`sd=/mnt/mmc/dtt-test/<run>`) only clears recorderd's folders and GPS logs there.

### 10.3 Time

`PUT /api/v1/time {"utc": "2026-12-18T09:00:00Z", "utc_offset_s": 3600, "source": "phone", "country": "DE"}` → 200 `{"time": "…", "epoch": "<new>"}`

- Valid range: 2024–2099. Phase 1 with stock `cardv` keeps the stock limit of 2020–2037 (of local time).
- The camera sets the system clock to `utc` (and the RTC, at once or when recording stops) and keeps `utc_offset_s` as its zone (CONTRACTS "Camera clock"). The screen and recorderd's clip names follow the zone at once; stock `cardv` takes a new zone at its next start.
- Setting the time rotates the epoch (§4.3). The response headers already carry the new epoch.
- GPS: with recorderd, a fix sets a clock that was never set and steps one that is more than 2 s off (after two fixes that agree); `time_source` becomes `gps` for the boot and the epoch rotates (`clock_jump`). A fix that agrees with a clock nothing has set in this boot (the RTC was right) also makes it `gps`, within 30 s and without a step or a new epoch, so a phone does not set it. In cardv boots only the phone sets it.
- If the clock is GPS-disciplined (`time_source: gps`) and the requested time differs by less than 2 s, the camera answers 200 without changing anything.
- App policy: set the time on connect when `time_valid` is false, or when the offset is more than 2 s and there is no GPS fix, or when the zone is not the phone's, or when the camera reports a `country` (the field is present) that is not the phone's.
- `country` (optional): where the phone is, ISO 3166-1 alpha-2 (the app takes the mobile network's, else the SIM's, else the locale's); anything other than two letters is `invalid_value`. The camera keeps it (`device.country`, kept by a factory reset) and sets the anti-flicker to that country's mains: 60 Hz in the 60 Hz countries (`dtt_core::mains`: US, CA, MX, Central America, BR, CO, VE, EC, PE, KR, TW, PH, SA and a few more), 50 Hz elsewhere, unchanged in Japan (both). recorderd boots set `anti_flicker` (`50`/`60`), cardv boots `Flicker` (`50HZ`/`60HZ`); a boot of the other recorder catches up when it starts. Once a client changes the anti-flicker through `PATCH /settings` to another value, the country no longer sets it (until a factory reset).
- recorderd's own default is 50 Hz. The stock `Flicker` (factory value `60HZ`, set whether or not anyone chose it) is no longer carried over to recorderd; only `50HZ` is.

### 10.4 Network

- `GET /api/v1/network` → `{"hotspot": {"ssid", "bssid", "band", "channel", "security"}, "home": {"configured", "ssid", "connected", "ip"}}`. Passphrases are never returned here.
- `PUT /api/v1/network/home {"ssid": "…", "passphrase": "…"}` stores home Wi-Fi. The passphrase can only be written. `DELETE /api/v1/network/home` removes it.
- `POST /api/v1/network/hotspot/rotate` (hotspot only) → 200 `{"passphrase": "…", "apply_in_s": 10}`. The calling phone stores the new passphrase. Other paired phones that are not connected at that moment must pair again. If netd is down, busy or refuses: 503 `unavailable`, and the passphrase stays.

The SSID and BSSID are fixed (CONTRACTS) and cannot be changed through the API.

### 10.5 Clients

- `GET /api/v1/clients` → `[{"kid": "…", "kind": "phone|browser", "name": "…", "created_at": "…", "last_seen_at": "…", "current": true}]`.
- `DELETE /api/v1/clients/{kid}` → 200 `{"ok": true}` (§3.5). `{"ok": true, "saved": false}` (additive, 22 Dec 2026): the key is refused from now on, but the camera could not write its client list; it tries again every 5 minutes, and until that works a restart brings the key back. The client tells the user so.

### 10.6 Voice (UI-13)

The camera speaks its prompts from one voice pack. Firmware carries a built-in English pack; a paired phone can replace it with any valid pack and put the built-in one back. The format is `dtt_core::voicepack` (CONTRACTS, Voice prompts): `DTTVOX01`, a JSON header, then 16 kHz mono IMA ADPCM clips. A pack's id is the SHA-256 of the file.

- `GET /api/v1/voice` →
  ```json
  {"active": {"id": "9f2c…", "language": "hi", "label": "हिन्दी · Ritu", "source": "sarvam:bulbul:v4-flash:ritu_hi_customer:pace1", "builtin": false, "clips": 43},
   "builtin": {"id": "51ab…", "language": "en", "label": "English · Simran"},
   "required": ["rec_started", "…"], "max_bytes": 1572864}
  ```
  `required` lists the clip ids this firmware plays; a pack without one of them is refused.
- `PUT /api/v1/voice/pack`, body the pack (`Content-Type: application/octet-stream`, at most `max_bytes`, signed like any body, §4) → 200 with the `GET` document. The camera checks the whole pack (format, header, every clip's hash and audio format, every required id) before writing anything, then replaces the active pack atomically; the next prompt uses it. A pack already active is a 200 with no change.
  - 400 `bad_voice_pack` with `details.reason` (e.g. `"clip digit_4: sha256 differs"`); 413 `too_large`.
- `DELETE /api/v1/voice/pack` → 200 with the `GET` document, the built-in pack active again. Also what *Factory reset* does.
- Mode, volume and the parked warning stay ordinary settings (§10.1): `voice.mode`, `voice.volume`, `voice.deter`.
- The app keeps the camera in its own language unless the owner picked a voice by hand: English means the built-in pack, any other language the pack the app carries for it.

### 10.7 Start picture

The owner's picture on the camera's screen while it starts, in place of the DTT OS start screen (feature `start_picture`, with either recorder). The phone crops and converts it; the camera takes only the finished file (CONTRACTS "Start picture", 688,148 bytes).

- `GET /api/v1/start-picture` → `{"id": "085a965d", "width": 896, "height": 512, "bytes": 688148}`. `id` is the checksum in the file's header; `null` means the DTT OS start screen.
- `PUT /api/v1/start-picture`, body the file (`Content-Type: application/octet-stream`, signed like any body, §4) → 200 with the `GET` document. The camera checks length, header and checksum before it writes anything, then replaces the old picture atomically; the same picture again is a 200 with nothing written. 400 `bad_picture` with `details.reason` (`length`, `header`, `size` or `checksum`); 413 `too_large`.
- `DELETE /api/v1/start-picture` → 200 with the `GET` document. *Factory reset* removes the picture too.

### 10.8 Language of the camera's screen

The firmware's screens are in English. The phone carries the other languages as packs (CONTRACTS "Language packs") and sends the one the owner picks (feature `screen_language`, with either recorder); the setting `language` (§10.1) then shows it. The camera keeps one pack.

- `GET /api/v1/screen/language` → `{"styles": "b2d03a11", "language": "hi", "id": "0c1d2e3f", "missing": 0, "max_bytes": 393216}`. `styles`: what a pack must be made for (its header's field; `null`: any, the mock camera). `language` and `id` (the checksum in the header) are of the pack that is there, `null` without one. `missing`: how many of this firmware's texts the pack does not have; they show in English.
- `PUT /api/v1/screen/language`, body the pack (`Content-Type: application/octet-stream`, signed like any body, §4) → 200 with the `GET` document. It replaces the pack atomically and the screen uses it at once if `language` is set to it; the same pack again is a 200 with nothing written. 400 `bad_language_pack` with `details.reason`; 409 `language_pack_version` with `details.styles` when it is made for other firmware; 413 `too_large`; 503 `camera_unavailable` when the screen does not answer. After a refusal the pack before stays, except when only the screen's own, full check fails: then there is none, and the screen is in English.
- `PATCH /api/v1/settings` with a `language` whose pack is not there → 409 `language_pack_missing`, nothing applied. `en` always works. Replacing the pack while `language` names the old one shows English until the setting is changed too.
- *Factory reset* removes the pack and sets `language` to `en`.
- The app sends the pack before it changes the setting. On connecting it sends its pack again if the camera's `language` has none, or one with `missing` > 0 that is not the app's.
- It shows from the next start. The bootloader's own logo comes first, for as long as it always has: the camera's screen program starts only once recording runs, and nothing here writes the bootloader's partitions.

---

## 11. Updates (D5)

The updater design (PLAN §5: Ed25519-signed manifest, anti-rollback counter, zstd deltas, restart scopes) owns the package format. The API only moves packages and reports status.

- **Upload** (resumable, chunked): `PUT /api/v1/update/package/{sha256}?offset=N&size=TOTAL` with an `application/octet-stream` body of at most 4 MiB.
  - `{sha256}` is the hash of the whole package. `size` is required with `offset=0`.
  - Each chunk is signed with its own body hash (§4). The offset is in the query, so it is signed too.
  - A wrong offset gets 409 `upload_offset_mismatch` with `details.received_bytes`.
  - Response: `{"received_bytes": N}`.
  - A chunk that stops arriving for 30 s (the phone left Wi-Fi range) is dropped and the package cut back to the chunk's start. Until then another chunk gets 409 `busy`; the client waits and reads the progress again.
  - `&addon=1` with `offset=0`: the package is an add-on (§20.5), which needs no A/B set-up; `not_armed` is then not a reason to refuse it, here or at `install`. The updater decides whether it is one.
- **Resume:** `GET /api/v1/update/package/{sha256}` → `{"received_bytes", "size_bytes"}`.
- **Cancel:** `DELETE /api/v1/update/package/{sha256}`.
- **Staging.** The camera writes the package to the first of these that camweb can write and that has room for the package plus 1 MiB: its RAM (`/run/dtt-update`, a 12 MB tmpfs), `/data/update`, the SD card (`/mnt/mmc/.dtt-update`; on the camera only root can write the mounted card). So an update needs no card. A package in RAM is gone after a restart; the client uploads it again. The first chunk (`offset=0`) checks the space for the whole `size` and removes packages left from earlier uploads; no place with room gets 507 `no_space` (`details.needed_bytes`).
- **Completion.** When `received_bytes == size`, the camera checks the package's SHA-256, then the updater (`dtt-updater`, updater/README.md "Socket (for camweb)") checks the release signature, the product and hardware, the counter and, for a slot package, `armed`. It then moves to `verified` (`staged.version` is the manifest's), or to `failed` with a code: `bad_hash`, `bad_signature`, `rollback`, `wrong_product`, `no_space` or `not_armed`, or another of the updater's codes (`bad_manifest`, `delta_base`, `refused`, `busy`, `io`; updater/README.md "Failure codes"), or `updater_unavailable`. A failed package is removed; the client uploads it again.
- **Armed** (`armed` in the status): whether the camera can install slot packages. Every release package is a slot package (a new userland in the other A/B slot, updater/README.md). It needs the A/B boot script in the camera's U-Boot environment, which a one-time SD-card install of a current `FW_DR2800.bin` puts there (or `dtt-updater arm` on a lab image). While `armed` is `false`:
  - an upload's first chunk (`offset=0`) gets 409 `not_armed`, before any byte is staged;
  - `install` gets 409 `not_armed`;
  - clients read `armed` before uploading and tell the user the camera needs that one-time setup over the card instead of sending the package. A camera that omits the field predates it; clients upload and handle a `not_armed` failure the same way.
- **Install:** `POST /api/v1/update/install {"sha256": "…"}` → 202. Progress arrives as events: `installing` with `progress_pct` (the updater's), then `restarting` for a slot package (the camera reboots into the new slot and confirms it after 60 s of healthy services; the next `GET /update` after the reboot has the new `current`), or `idle` with the new `current` for a service package. A failure is `failed` with the updater's code.
- **Status:** `GET /api/v1/update` → `{"state": "idle|receiving|verifying|verified|installing|restarting|failed", "current": {"version", "counter"}, "armed": true|false, "staged": {"version", "sha256"}, "progress_pct", "code"}`. `current` and `armed` are the updater's (`dtt-updater status`, asked at most every 5 s, not while it verifies or installs); `armed` is left out while the updater has not answered.
- **Refusals:**
  - 503 `heat` at step 2 or higher (uploads and `install`; `Retry-After` 60). camweb has the step from recorderd's `status`; in cardv boots nothing tells it, and updates are not refused.
  - 503 `sd_missing` when there is no staging location at all (no card and no updater directory).
  - 507 `no_space` (upload at `offset=0`) when no staging location has room for the package.
  - 503 `updater_unavailable` (upload at `offset=0`) when the updater does not answer and cannot be started (`Retry-After`).
  - 409 `busy` for an upload or cancel while a package is verified or installed, or the camera restarts.
  - `install` gets 409 `busy` while an event clip is being written.
  - 409 `not_armed` (upload at `offset=0`, and `install`) while `armed` is `false`.
  - Uploads are written at low I/O priority, like downloads (§8.4).
- **Manifest shape**, for the updater to refine:

```json
{"format": "dtt-update-manifest-v1", "product": "dtt-os-a800s", "hardware": ["A800S-1"],
 "version": "1.2.0", "counter": 42, "min_counter": 40, "created_at": "…", "release_key_id": "<16 hex>",
 "restart": "service|reboot",
 "components": [{"name": "camweb", "scope": "service", "size_bytes": 1234567, "sha256": "…",
                 "compression": "zstd", "delta": {"from_sha256": "…", "algo": "zstd-patch"}}]}
```

The manifest is signed with Ed25519 by the release key (over a fixed message that binds its exact bytes; updater/README.md "Package format"). The release workflow signs in CI (DECISIONS D22). The public key is built into the updater (`updater/keys/release-pubkeys.txt`). Releases are published on GitHub with a `release.json` index that names the package, its SHA-256 (the upload id) and its counter; the app downloads the package from there and uploads it here (RELEASING.md "How the app finds releases"). It is not the device key, and never anything of 70mai's (D9). The container (how manifest, signature and payloads are laid out) belongs to the updater.

The Go camweb's `PUT /api/firmware` (staging a vendor `FW_DR2800.bin` for the bootloader) is not part of v1. SD-card recovery stays a manual, last-resort path (PLAN §8).

---

## 12. Endpoint index

| Method and path | Auth | § |
|---|---|---|
| `GET /api/v1/hello` | open | 4.1 |
| `POST /api/v1/pair/start`, `/pair/finish` | open, hotspot, pairing window | 3.4 |
| `POST /api/v1/pair/confirm` | HMAC (new key); 202 until approved on the camera | 3.4 |
| `POST /api/v1/web/login` | open, hotspot | 4.6 |
| `POST /api/v1/web/logout` | cookie | 4.6 |
| `GET /api/v1/status` | auth | 5.2 |
| `GET /api/v1/events` (WebSocket) | auth | 5 |
| `GET /api/v1/events/history` | auth | 5.4 |
| `GET /api/v1/still/{camera}` | auth | 6 |
| `GET /api/v1/live/{camera}` | auth | 7 |
| `GET /api/v1/files`, `/files/summary` | auth | 8.2 |
| `GET /api/v1/thumb/{path}` | auth | 8.3 |
| `GET /api/v1/media/{path}` | auth | 8.4 |
| `POST /api/v1/files/delete` | auth | 8.5 |
| `GET /api/v1/gps`, `/gps/{name}/points` | auth | 8.6 |
| `GET /api/v1/telemetry/{clip_id}` (`?format=jsonl|srt`) | auth | 8.7 |
| `GET /api/v1/index/{path}` | auth | 8.8 |
| `POST /api/v1/moments`, `GET /api/v1/moments` | auth | 9.1 |
| `POST /api/v1/files/not-event` | auth | 9.2 |
| `GET /api/v1/manifest/{path}` | auth | 9.3 |
| `GET /api/v1/settings`, `PATCH /api/v1/settings` | auth | 10.1 |
| `POST /api/v1/actions/{name}` | auth | 10.2 |
| `PUT /api/v1/time` | auth | 10.3 |
| `GET /api/v1/network`, `PUT`/`DELETE /api/v1/network/home`, `POST /api/v1/network/hotspot/rotate` | auth (rotate: hotspot only) | 10.4 |
| `GET /api/v1/clients`, `DELETE /api/v1/clients/{kid}` | auth | 10.5 |
| `GET /api/v1/voice`, `PUT /api/v1/voice/pack`, `DELETE /api/v1/voice/pack` | auth | 10.6 |
| `GET`, `PUT`, `DELETE /api/v1/start-picture` | auth | 10.7 |
| `GET`, `PUT /api/v1/screen/language` | auth | 10.8 |
| `GET /api/v1/update`, `PUT`/`GET`/`DELETE /api/v1/update/package/{sha256}`, `POST /api/v1/update/install` | auth | 11 |
| `GET /api/v1/performance`, `/performance/presets`, `PUT /api/v1/performance/test`, `POST /api/v1/performance/arm`, `/cancel`, `/speed/reset`, `PUT /api/v1/performance/gps` | auth | 17.1–17.3, 17.7 |
| `POST`/`DELETE /api/v1/performance/lap/line`, `POST /api/v1/performance/lap/start`, `/lap/stop`, `PUT`/`DELETE /api/v1/performance/lap/reference` | auth | 17.5 |
| `GET /api/v1/performance/results`, `GET`/`DELETE /api/v1/performance/results/{id}`, `GET /api/v1/performance/results/{id}/export` | auth | 17.6 |
| `GET`/`PUT /api/v1/speedcams`, `GET`/`PUT /api/v1/speedcams/voice` | auth | 18 |
| `GET /api/v1/diagnostics` | auth | 19 |
| `GET /api/v1/nav`, `PUT`/`DELETE /api/v1/nav/packs/{id}`, `PUT`/`DELETE /api/v1/nav/route` | auth | 20 |
| `GET /api/v1/debug/*` | auth, development builds only | 13 |
| `POST /api/v1/debug/pairing/open`, `/pairing/approve`, `/pairing/deny`, `/web-login/open` | mock only, loopback only, no auth (stand-ins for the camera display) | camweb README |

---

## 13. Migration: Go camweb today → Rust camweb v1

The old routes are unauthenticated, so they are removed in the same release that turns on v1 authentication. There is no period in production where both are served.

| Go camweb today | Rust camweb v1 | Change |
|---|---|---|
| `GET /api/status` | `GET /api/v1/status`, plus push on `/api/v1/events` | Reshaped into sections (§5.2). `nvconf`-derived fields (`newParkingVideo`) become settings or events; `adasCalibrated` is dropped (ADAS is not used) |
| `GET /api/settings` | `GET /api/v1/settings` | `prop` → `id`; `store` (nvconf key) hidden; `apply` added |
| `POST /api/settings {prop,value}` | `PATCH /api/v1/settings {values}` | Batch, atomic |
| `GET`/`POST /api/nvconf` | removed (`/api/v1/debug/nvconf` in development builds, Phase 1 only) | Raw store access is not part of the API |
| `POST /api/action {action}` | `POST /api/v1/actions/{name}` | Destructive actions need `confirm` |
| `POST /api/time {year…second}` (local wall time) | `PUT /api/v1/time {utc, utc_offset_s}` | UTC plus offset; rotates the epoch |
| `GET /api/files?category&camera&offset&limit` | `GET /api/v1/files?category&camera&cursor&limit` | Grouped by clip, cursor pagination, `camera=all` |
| `GET /api/files/summary` | `GET /api/v1/files/summary` | Kept |
| `POST /api/files/delete {paths}` | `POST /api/v1/files/delete {paths, ids, include_protected}` | Error objects; protection of protected clips |
| `GET /media/{path}` | `GET /api/v1/media/{path}` | Under `/api/v1`, authenticated; low-priority semantics |
| `GET /api/live?cam=front\|rear` | `GET /api/v1/live/{camera}` | Same framing; kind 4 uses the v1 error object; stop rules |
| `GET /api/gps` | `GET /api/v1/gps` | Kept, snake_case fields |
| `GET /api/gps/{name}` (points JSON) | `GET /api/v1/gps/{name}/points`; raw at `/api/v1/media/{name}` | v1 line rules (§8.6) |
| `PUT /api/firmware` (vendor image) | removed; `/api/v1/update/*` (DTT signed packages) | D5 |
| `GET`/`PUT /api/config` (350d `config.txt`) | removed; Wi-Fi via `/api/v1/network` | The 350d custom firmware is gone in our OS |
| `GET /api/debug/fifo` (mock) | `/api/v1/debug/fifo` (mock only) | |
| HTTP Basic `camweb_password` | removed; browser sign-in (§4.6) | |
| `X-Camweb: 1` | kept, all clients | |
| `GET /` static UI | kept (open; holds no secrets) | |

---

## 14. Implementation notes

### 14.1 Rust crates (latest stable, checked on crates.io 18 Dec 2026)

| Purpose | Crate | Version | Licence |
|---|---|---|---|
| PAKE | `spake2` (RustCrypto) | 0.4.0 | MIT OR Apache-2.0 |
| HMAC / SHA-256 / HKDF | `hmac` / `sha2` / `hkdf` | 0.13.0 / 0.11.3 / 0.13.0 | MIT OR Apache-2.0 |
| AEAD | `chacha20poly1305` | 0.11.0 | Apache-2.0 OR MIT |
| Device and release signatures | `ed25519-dalek` | 3.0.0 | BSD-3-Clause |
| Constant-time compare | `subtle` | 2.6.1 | BSD-3-Clause |
| Randomness | `getrandom` | 0.4.4 | MIT OR Apache-2.0 |
| Wiping secrets | `zeroize` | 1.9.2 | Apache-2.0 OR MIT |
| WebSocket protocol | `tungstenite` | 0.30.0 | MIT OR Apache-2.0 |
| JSON / base64 | `serde` 1.0.230, `serde_json` 1.0.157 / `base64` 0.23.1 | | MIT OR Apache-2.0 |

- **Caveat on `spake2` 0.4.0** (2023): it depends on the previous generation of `curve25519-dalek` (^4), `sha2` (^0.10), `hkdf` (^0.12) and `rand_core` (^0.6), so builds contain two copies of those crates. Measure the size cost when the core is built for ARMv7. The alternatives are to accept it, or to move to `spake2` 0.5 when it leaves pre-release (`0.5.0-pre.0` came out in Jan 2026).
- **Rejected:**
  - `pakery-cpace`/`pakery-spake2` 0.6.2 (MIT/Apache, current generation): about a year old and little used.
  - `pake-cpace` 0.1.8: ISC licence, which is not on the allowed list, and it follows an old CPace draft.
  - `cpace` 0.1.0: from 2020, unmaintained.
- The HTTP server framework is a choice for the camweb rewrite, not for this contract.

### 14.2 Budgets (Cortex-A7, camweb target under 30 MB)

| Item | Cost |
|---|---|
| Nonce cache | ≤ 8192 entries, about 330 KB |
| Event ring buffer | 256 messages of up to 1 KB each |
| WebSocket connections | ≤ 16 |
| Live viewers | ≤ 2 |
| Downloads | ≤ 2 at once, 768 KiB of buffers each |
| Upload chunks | ≤ 4 MiB each, streamed to storage |
| HMAC verification | One SHA-256 pass over the body |
| Pairing | Rare; two scalar multiplications |
| Bad-signature back-off | ≤ 256 source addresses, a few KB |
| Hashing of event and marked clips | SHA-256 at the clip bit rate, in `recorderd` |

The SHA-256 hashing is the largest CPU cost here. Measure it in Phase 2 against the PLAN §7 budget of 15%.

### 14.3 TLS later

v1 runs over plain HTTP, protected by WPA2/WPA3 on the hotspot (§4.4). If TLS is added (for home Wi-Fi), it should use ChaCha20-Poly1305 suites (PLAN §7). The phone could pin the device key from pairing, for example with a self-signed certificate whose key is certified by the device key. HMAC stays in place regardless.

---

## 15. Decisions and open questions

Decided 18 Dec 2026 under the owner's blanket approval, taking each recommendation (DECISIONS D15). Any of them can be revisited.

| # | Decision |
|---|---|
| Q1 Bootstrap | QR code on the camera display with a one-time secret, then button approval (§3.1, UI-12). Fallback: type the code and the passphrase. The open pairing window decided first (D15) is dropped: the hotspot never runs open. |
| Q2 Browser sign-in | Code-based session cookie (§4.6). Web UI on home Wi-Fi: off by default, setting `web_on_home_wifi`. |
| Q3 Passphrase for browsers | Yes, a *Wi-Fi details* screen on the camera display, plus *Share* in the app. |
| Q4 PAKE crate | `spake2` 0.4.0 now. Move to 0.5 when it ships, and measure the duplicate-dependency size on ARMv7 in Phase 1. |
| Q5 Marked clips | `EV` in the `Event` folder with `reason` `marked` (manifest, files listing, activity log). Decided 20 Dec 2026, replacing the `MK` type code: stock cardv counts only its own prefixes as recordings and refuses a card with more than 500 MB of other files (CAMERA-ISSUES R16). |
| Q6 Device key | Per-camera Ed25519 key, regenerated on factory reset. Old packs verify with the key stored in them. |
| Q7 Rear live stream | Rear live uses the rear 1080p stream until Phase 2 measures whether the VENC has room for a low-resolution rear stream, then `recorderd` adds one if it does. Front live stays low-res only. |
| Q9 Camera clock | Decided 20 Dec 2026 (car test): the system clock holds UTC in both boot types and the zone lives in one file (CONTRACTS "Camera clock"). Stock `cardv` names and stamps with glibc `localtime()`, so it gets the zone as `TZ` when it starts. Before, the clock held local time once a phone had set it and UTC after every boot (U10, A49). |

Still open, waiting for Phase 0 data from a real card:
- **Q8 GPS log.** Units of `ts` (UTC or local) and `speed`, the meaning of columns 7–9, and whether coordinates are decimal degrees or NMEA (the camweb mock writes degrees; its test uses `ddmm`). Lab answer (owner's A800S, 19 Dec 2026, CAMERA-ISSUES A20): `ts` is UTC Unix seconds from the GPS; column 5 is the heading in 0.01° and column 6 the speed in cm/s (the Go camweb had them as `speed,heading`), checked against the burnt-in speed of seven clips. §8.6, dtt-core's parser (and so camweb's `/gps/{name}/points`, the app and recorderd's log writer) follow it: points carry `heading` in degrees and `speed` in km/h. Columns 7–9 still unknown.
- **Q10 Clip type codes.** `NO`/`EV`/`PA`/`TL`/`PH` come from the camweb mock. Confirm them from a real card.

---

## 16. Test vectors

`contracts/vectors/` holds language-neutral JSON, generated by the Rust crate `contract-vectors-gen` in `contracts/vectors/gen/` (`cargo run -p contract-vectors-gen`; add `-- --check` to fail if any file is stale). The generator pins its primitives to RFC 4231, RFC 5869, RFC 8439 and RFC 8032 test vectors before writing anything. The `core/` tests MUST pass all of them. See [contracts/vectors/README.md](../contracts/vectors/README.md).

| File | Covers |
|---|---|
| `hmac.json` | Canonical path and query, canonical string, signature, headers; reject and verify cases |
| `clip_names.json` | Parse and format: v1 result and the Go camweb's current result |
| `gps_lines.json` | Line parse: v1 result and the Go camweb's current result |
| `pairing.json` | HKDF key schedule, key confirmation, check code, sealed bundle (from the SPAKE2 output on) |
| `pairing_qr.json` | QR payloads (`DTT1:` + Base45 body), rejected payloads, RFC 9285 Base45 cases |
| `events.json` | Event socket messages |
| `incident_manifest.json` | Manifest, signature, fragment hashes, tampered cases |

---

## 17. Performance mode

Feature `performance`. These are timed driving tests from the camera's GPS and accelerometer:
- acceleration (0–100 km/h, 0–60 mph, or custom speeds), and distance from a standing start (1/8, 1/4, 1/2 mile, 0–400 m, or a custom distance) with the trap speed;
- deceleration, with stopping distance and MFDD;
- lap timing against a reference lap;
- live, average and maximum speed.

Results are saved on the card and can be exported as CSV or VBO. The name in the UI is "Performance", and it has its own look. No third-party product names or marks are used.

The service is `perfd` (perf/README.md, CONTRACTS "perfd socket"). camweb proxies the commands and reads results and telemetry from the card. The GPS is shared with the recorder through the mux (§17.8, DECISIONS D20 proposed). Units follow §2.1. In m/s, 100 km/h = 27.777… and 60 mph = 26.8224.

**Activity.** The GPS runs at 10 Hz and live samples flow only while something wants performance mode:
- a client looking (an events connection with `?performance=1`, or any Performance request in the last minute);
- an armed or running test;
- a lap session.

Otherwise the chip stays at the recorder's 2 Hz, and the section's `state` is `inactive`.

**Heat** (powerd's `thermal`, §5.2):
- From step 2 (`hot`), only a test or a lap session keeps performance mode on; looking at it no longer does.
- From step 3 (`critical`), or with `shutdown_pending`, an armed or running test is dropped, and a lap session is stopped with its laps saved.
- While that lasts, `arm` and `lap/start` answer 503 `heat` with `Retry-After`.
- The rear camera is never affected (D18).

### 17.1 State: `GET /api/v1/performance`

This returns the `performance` section. It is also a §5.2 section on the events socket and in `GET /api/v1/status`, and it changes on state changes, not on every fix. When perfd is not running, it is `{"state": "unavailable"}`. On the camera perfd runs on demand: while it is stopped because nothing needs it, the section is `inactive`, and the first Performance request or `?performance=1` events connection starts it (this request waits up to 3 s for perfd's own section). It is `unavailable` only when perfd did not start. A camera whose perfd runs on demand offers `performance` without `telemetry` (§8.7: sidecars need perfd running while the camera records).

| Field | Meaning |
|---|---|
| `state` | `unavailable`, `inactive`, `idle`, `waiting` (armed, start condition not met), `armed` (starts on the next start condition), `running`, `done` (a result was just saved; the test re-arms) |
| `waiting_for` | While `waiting`: `stop`, `slow_down`, `speed_up`, `gps`, `accel_axis` |
| `test` | The current setup (§17.3) |
| `gps` | `rate_hz` (measured, rounded to 0.5), `fix` (`none`/`2d`/`3d`), `satellites`, `quality` (`good`/`fair`/`poor`/`none`, §17.4), `mode` (constellation setting, §17.7), `used` (`{gps, glonass, galileo, bds}` satellites used) |
| `accel` | `state` (`absent`/`calibrating`/`ready`), `range_g`, `rate_hz`, `axis_learned` |
| `lap` | `state` (`off`/`waiting`/`timing`), `line` (§17.5), `laps`, `last_lap_s`, `best_lap_s`, `reference_lap_s`, `reference` (`session_best`/`result`) |
| `last_result_id` | The newest saved result |

### 17.2 Live samples

Open the events socket with `?performance=1` (it combines with `stream`/`since`). Such a connection also gets one frame per GPS fix, up to 10 a second:

```json
{"type":"performance","stream":"9b4016925a383755","seq":42,"time":"2026-12-19T10:15:00Z","data":{"time":"2026-12-19T10:15:00.300Z","valid":true,"speed_mps":12.41,"heading_deg":88.2,"lat":52.52,"lon":13.405,"satellites":14,"rate_hz":10.0,"g_long":0.42,"g_lat":-0.03,"g_source":"accel","max_speed_mps":27.9,"avg_speed_mps":14.2,"trip_distance_m":1830.0,"trip_time_s":129.0,"run":{"elapsed_s":3.1,"distance_m":21.4}}}
```

- These frames take no sequence number (`seq` repeats the last one). They are not kept for resume, and they are dropped rather than queued when the connection's send buffer is over half full. They are for display only. Results come from the camera's own timing.
- `run` is present while a test runs. `lap` (`lap`, `elapsed_s`, `distance_m`, `delta_s` against the reference at the same distance, negative meaning ahead) is present during a lap session.
- `g_source` is `accel` once the mounting is learned (§17.6). Otherwise it is `gps` (the speed change between fixes), and `g_lat` is absent.
- `max_speed_mps`, `avg_speed_mps` (moving), `trip_distance_m` and `trip_time_s` run until `POST /api/v1/performance/speed/reset`.

**On the video.** With recorderd recording (recorder switch boots), `burnin_performance` (§10.1) burns the running test or lap session into the front clips: speed and timer follow the live samples, the result stays 10 s. recorderd only subscribes to perfd's live feed; it never holds performance mode or starts perfd, so the card shows only while something else (the camera's Timing screen, the app, an armed test or a lap session) keeps perfd running.

A saved test or lap session sends the stored event `performance_result` (§5.3) with `result_id`, `result_kind`, `time_s` and `quality`. The section with the new `last_result_id` goes out before it.

### 17.3 Tests

- `GET /api/v1/performance/presets` → `{"items": [{"id": "0_100_kmh", "label": "0–100 km/h", "test": {…}}, …]}`. The presets are `0_100_kmh`, `0_60_mph`, `100_0_kmh` and `60_0_mph`.
- `PUT /api/v1/performance/test` with a setup → the setup as stored. `{"preset": "0_60_mph"}` alone is enough. Custom setups look like `{"preset": "custom", "kind": "accel"|"decel", "start_speed_mps", "end_speed_mps", "rollout", "trigger": "speed"|"accel", "accel_trigger_g", "unit": "kmh"|"mph", "end_distance_m"}`. `end_distance_m` (optional, additive) makes a distance test: standing acceleration that ends when that many metres have been covered since the start; `end_speed_mps` is then ignored. Labels (`TestSetup::label`) name 60 ft, 1/8 mile, 1000 ft, 1/4 mile, 1/2 mile and 1 mile, and other distances in metres.
- `POST /api/v1/performance/arm` (an optional setup body sets the test first) → `{"ok": true}`. The test then re-arms itself after every result until `POST /api/v1/performance/cancel`.

Rules (`TestSetup::validate`, 400 `invalid_value` otherwise):
- Speeds must be 0–300 km/h.
- Acceleration must end at least 5 km/h above its start.
- Deceleration must start at least 5 km/h above its end and at 10 km/h or more.
- `rollout` (one foot, 0.3048 m, drag-strip style) applies to standing acceleration starts only.
- `accel_trigger_g` must be 0.1–1.5, with a default of 0.3.
- `end_distance_m` must be 10–3000 m, on a standing acceleration test (start speed 0) only. Rollout applies as for any standing start: the distance counts from the end of the first foot, as on a drag strip.

| Test | Waits for | Starts | Ends |
|---|---|---|---|
| Standing acceleration | Standing still: under 0.3 m/s for 0.3 s | Movement over 0.5 m/s. The launch instant is extrapolated back to 0 m/s; with rollout, timing starts after one foot | Speed crosses the end speed upward |
| Distance (`end_distance_m`) | As standing acceleration | As standing acceleration | The distance since the start reaches `end_distance_m`, solved within the segment where it happens |
| Rolling acceleration | 3 km/h below the start speed | Speed crosses the start speed upward | Speed crosses the end speed upward |
| Deceleration, `trigger: speed` | 2 km/h above the start speed | Speed crosses the start speed downward | Speed crosses the end speed downward. At 0, below 0.3 m/s, with the stop extrapolated to 0 |
| Deceleration, `trigger: accel` | As above, plus a learned axis | Two accelerometer samples in a row at −`accel_trigger_g` or beyond | As above |

- Crossings are interpolated between the samples on either side of them, never snapped to a sample.
- With the accelerometer's axis learned, a saved test is re-timed on the fused speed (§17.6). The result then says `timing: "fused"`; otherwise it says `gps`.
- A run is aborted (not saved) on any of these:
  - a standing run stops again for 1 s;
  - a rolling run falls 3 km/h below its start;
  - a deceleration speeds up 5 km/h past its start;
  - more than 3 s pass between valid fixes;
  - no end comes within 120 s.
- Deceleration results add `distance_m` (stopping distance) and `mfdd_mps2`. MFDD is ECE R13's mean fully developed deceleration, (v_b² − v_e²) / (25.92·(s_e − s_b)) in km/h and metres, between 0.8·v0 and 0.1·v0.
- `trigger: accel` results add `start_speed_mps` (the actual speed at the trigger) and `corrected_distance_m` = distance × (nominal / actual)².
- Distance results add `trap_speed_mps`, the speed at the end distance. They keep `timing: "gps"`: fusion improves speed crossings, not position.
- Every test result adds the road grade from GPS altitude when the fixes carry one and the test covered 10 m or more: `elevation_change_m` (end minus start, each the mean of the fixes within 0.5 s, positive uphill) and `slope_pct` (that over the test's distance, in percent). They describe the stretch; the measured time is never corrected (perf/src/grade.rs).
- After a saved test, perfd asks the recorder to lock the current clip (Phase 1: cardv `lock 1`). The result lists the overlapping clips in `clips` (§17.6).

### 17.4 Quality

Every result and lap carries `quality` and `quality_notes`, from the fixes between its start and end:

| Note | `good` needs | `fair` needs | Otherwise |
|---|---|---|---|
| `low_rate` | ≥ 8 Hz | ≥ 1.8 Hz | `poor` |
| `gap` (longest between valid fixes) | ≤ 0.25 s | ≤ 0.6 s | `poor` |
| `invalid_fix` | none invalid | — | `poor` |
| `few_satellites` (fewest) | ≥ 6 | 5 | `poor` |
| `high_hdop` (highest) | ≤ 2.0 | ≤ 4.0 | `poor` |

The worst row wins. The live `gps.quality` uses the same thresholds on the newest fix and the measured rate. Results also carry `rate_hz`, `max_gap_s`, `min_satellites` and `max_hdop`.

The test-state colours on the camera and in the app follow the state, not the quality:

| State | Colour |
|---|---|
| `waiting` | amber |
| `armed` | green |
| `running` | blue |
| `done` | white |
| no fix or `poor` | red |

### 17.5 Lap timing

- `POST /api/v1/performance/lap/line` with no body (or only `width_m`) sets the start/finish line through the current position, across the current heading. It needs a fix (409 `no_fix`) and movement (409 `no_heading`). `{"lat", "lon", "heading_deg", "width_m"}` sets the line explicitly: width 4–200 m, default 30 m. The response is the line.
- `DELETE /api/v1/performance/lap/line`.
- `POST /api/v1/performance/lap/start` (409 `no_line` without a line) and `POST /api/v1/performance/lap/stop` → `{"result_id": "…"|null}`. The result is `null` when no lap was completed.
- `PUT /api/v1/performance/lap/reference {"result_id", "lap"}` compares against a lap of a saved session (by default its best). `DELETE` goes back to the session's best lap.

A crossing counts when a segment between two fixes no more than 2 s apart crosses the line from behind to in front (along `heading_deg`), within its width, and at least 10 s after the previous crossing. Its instant is interpolated along the segment. The running `delta_s` compares time at the same distance into the lap. A session is saved as one result of kind `lap`, updated after every lap, with `laps_list`, `line`, `time_s` = best lap and `laps`. A new best lap locks the current clip. Sector times are not in v1.

### 17.6 Results, exports and timing sources

- `GET /api/v1/performance/results?limit=1-200&cursor=` → `{"items": [ResultSummary…], "next_cursor"}`, newest first.
- `GET /api/v1/performance/results/{id}?max=2-20000` → the summary fields plus `laps_list`, `line` and `trace` (at most `max` points, default 2000, evenly downsampled). Each trace point is `{t_s, speed_mps, distance_m, lat, lon, heading_deg, g_long, alt_m}` (`alt_m`, GPS altitude, added; absent without one), with `t_s` relative to the start and negative in the 2 s lead-in.
- `DELETE /api/v1/performance/results/{id}`.
- `GET /api/v1/performance/results/{id}/export?format=csv|vbo` downloads the full trace:
  - CSV: header row, then `time_utc`, `t_s` and `distance_m` counted from the start, speed in km/h, mph and m/s, `lat`, `lon`, `heading_deg`, `alt_m`, `satellites`, `hdop`, `g_long`, `valid`.
  - VBO: the plain-text format that common motorsport analysis tools import. It has CRLF line ends, latitude in minutes north positive, longitude in minutes **west positive**, and velocity in km/h.
- A result id is `YYYYMMDD-HHMMSS-a|d|l` in GPS time, with `-n` added on a clash. It is safe as a file name. An unknown id gives 404 `not_found`.

`ResultSummary` has these fields:
- `id`, `kind`, `test`;
- `started_at` (GPS time) and `local_time` (camera clock);
- `time_s`, `distance_m`, `start_speed_mps`, `mfdd_mps2`, `corrected_distance_m`, `peak_g`, `trap_speed_mps`, `elevation_change_m`, `slope_pct`;
- `quality`, `quality_notes`, `timing`, `rate_hz`, `max_gap_s`, `min_satellites`, `max_hdop`;
- `laps`;
- `clips`: `[{clip_id, clip_from_s, clip_to_s, result_from_s}]`, the clips the result overlaps (from 2 s before the start). A GPS instant `t` of the result lies `clip_from_s + (t − started_at − result_from_s)` seconds into that clip. The clip's telemetry (§8.7) has `test_start`/`test_end`/`lap` marks with the same `result_id`.
  - `GET /api/v1/performance/results/{id}` gives the clips as they are on the card when it is read (`perf::clips`): an id the clip lock renamed (`Normal/NO…` → `Event/EV…`) is given under its new id, and a result saved without clips (perfd on demand writes no sidecars, so it saves none) gets them from the clip names and lengths, good to about half a second (`local_time` is whole seconds). The listing (`results`) gives `clips` as saved.

**Fusion.** perfd fuses the 10 Hz GPS Doppler speed with the accelerometer's longitudinal axis. It uses a two-state Kalman filter (speed and accelerometer bias) that predicts at every accelerometer sample. GPS updates are applied at their own epoch by replaying a 3 s history, and are weighted by HDOP. The mounting is learned automatically: gravity while standing, then the forward axis from GPS acceleration. The fused speed comes at the accelerometer's output rate (32 Hz with the stock configuration; perfd does not change the chip's registers). Saved tests are re-timed on it (`timing: "fused"`), interpolating crossings between fused samples.

The limits: without a gyroscope, fusion does not improve position, heading or road grade, and it assumes the camera does not move in its mount. A changed mount is detected (gravity moves) and relearned. Lap timing uses GPS positions only.

### 17.7 GPS settings

`PUT /api/v1/performance/gps {"mode": "…"}` → `{"ok": true, "mode"}`. It sets the receiver's constellations:
- `chip` (leave the chip as it is; the A800S default is GPS + BeiDou);
- `gps`, `bds`, `gps_bds`;
- `glonass`, `gps_glonass`, `bds_glonass`, `gps_bds_glonass`.

The setting is kept in `/data/perfd.json`, re-sent whenever perfd connects to the mux, and shown as `performance.gps.mode`. It is sent as a volatile CASIC `$PCAS04` and never saved to the chip's flash, so a power cycle returns the chip to its own mode. An unknown mode gives 400 `invalid_value`. The default stays `chip` until a drive shows which mode gives more satellites and lower HDOP at 10 Hz (docs/research/a800s-firmware.md "Constellations"). Galileo is not offered: no CASIC Galileo option is known for this chip.

### 17.8 GPS sharing (proposed, D20)

The chip (`/dev/ttyS3`, 115200 baud) has one reader. cardv opens it for its GPS log and its burnt-in speed. In Phase 1, `cardv-wrapper --gps-mux` starts a mux before it starts cardv, as follows:
1. It renames the UART node to `/dev/dtt-gps-uart`.
2. It points `/dev/ttyS3` at a pty, so cardv reads the pty.
3. It serves `/tmp/gps.sock`.

The mux behaves as follows:
- cardv gets the NMEA stream decimated to 2 Hz (the `.000`/`.500` epochs).
- cardv's `$P…` commands pass through to the chip, except `$PCAS00` (save to flash), `$PCAS02` (rate) and `$PCAS04` (constellations), which belong to the mux.
- Socket clients get every line.
- A `rate 2|5|10` lease per connection sets the chip's rate; the highest lease wins. The rate is re-sent if the measured rate falls below 0.7× the lease.
- `rate 20 gps` and `rate 25 gps` are the "GPS only, high rate" profile as a lease: a trimmed sentence set (`$PCAS03,1,0,1,5,1,0,0,0`), GPS only (`$PCAS04,1`), then the rate. When it ends, the rate, cardv's own `$PCAS03` and the constellation mode go back. Rates above 10 Hz are not documented for the chip, and on the bench it ignores 50 and 40 ms; `status` `measured_hz` says what it does (docs/research/a800s-firmware.md "Above 10 Hz").

Any setup failure leaves cardv on the real UART, and exit restores the node. Whether cardv accepts a pty in place of its UART needs the camera (perf/README.md "Camera checks"). `recorderd` (Phase 2) will own the UART directly and serve the same socket.

## 18. Speed cameras

Spoken speed-camera alerts (speedcam/README.md). The phone downloads the list (India from netbus.in, other countries from OpenStreetMap through tools/speedcamgen), converts it to the format below and pushes it whenever it changes; the camera keeps the last good list and announces cameras ahead through its own speaker, and shows the distance on its screen. Feature flag `speedcams` (Phase 1 included). The format, checks and stored file are `dtt_core::speedcams`.

### 18.1 The list: `PUT /api/v1/speedcams`

Body: the list as gzipped JSON, `Content-Type: application/gzip` (or `application/x-gzip`; anything else is 400 `bad_request`), at most 2 MiB gzipped, signed like any body (§4).

```json
{"format": "dtt-speedcams", "v": 1, "version": "2026-12-20.1", "fetched_at": "2026-12-20T04:00:00Z",
 "sources": [{"name": "netbus.in", "licence": "…", "attribution": "…", "updated": "2026-12-19"}],
 "cameras": [{"id": "nb-81234", "lat": 12.9716, "lon": 77.5946, "type": "speed_fixed", "limit_kmh": 60,
              "bearing_deg": 182.0, "bidirectional": false, "layer": "govt"}]}
```

- `version` 1–64 characters, any text the phone chooses; `fetched_at` RFC 3339; `sources` at most 16 (`name`, `licence`, `attribution`, `updated`: text up to 256 characters; `licence`, `attribution` and `updated` may be empty).
- `cameras` at most 50,000. Each: `id` 1–64 bytes, unique in the list; `lat` −90…90, `lon` −180…180 (stored to 1e-7°); `type` one of `speed_fixed`, `red_light`, `average_speed`, `mobile`, `other`; `limit_kmh` 1–250 or `null`; `bearing_deg` 0…360 or `null`: the course (compass heading) of the traffic the camera enforces, so a car driving at that heading is announced and one driving the other way is not (not the direction the lens points); `bidirectional` (true: both directions; `bearing_deg` then says which road, and a car driving across it is not told); `layer` `govt` or `osm`. Unknown fields are ignored (changes within v1 are additive).
- The camera checks the whole list (streamed, without holding the JSON) before it writes anything, then replaces the stored list atomically (`/data/speedcams/speedcams.bin`); a refused list leaves the old one in place. The same `version` with the same count is a 200 with nothing written.
- → 200 with the summary below. 400 `bad_speedcams` with `details.reason` (e.g. `"camera 12: lat out of range"`, `"duplicate id nb-1"`, `"body is not gzip"`); 413 `too_large` (over 2 MiB gzipped, over 16 MiB unzipped, more than 50,000 cameras).

`GET /api/v1/speedcams` → `{"version", "count", "fetched_at", "sources"}`, or 404 `not_found` with no list. The phone compares `version` to decide whether to push. *Factory reset* (§10.2) deletes the list, the voice pack and the settings.

### 18.2 Voice: `GET`/`PUT /api/v1/speedcams/voice`

The alerts speak from their own voice pack: the `DTTVOX01` format of §10.6, with the speed-camera clip set (`dtt_core::speedcams::VOICE_CLIPS`, 45 clips: `sc_ahead_<type>`, `sc_in_250`…`sc_in_1000`, `sc_limit_20`…`sc_limit_120`, `sc_at_200`/`100`/`10`). It is not in the firmware: the app carries `voice/packs/speedcam-<lang>.dttvoice` (English, Hindi, Spanish, Portuguese, Russian, Turkish, Polish, Persian) and pushes the one the owner picks (*Settings › Speed cameras › Alert voice*; the app's own language until then, English when there is no voice for it). The packs also have optional clips: `sc_over_limit` and `sc_rest` (`OPTIONAL_VOICE_CLIPS`; a pack without them is taken, and the camera chimes for those), and turn-by-turn guidance (`dtt_core::voicepack::GUIDANCE_CLIPS`, ids in voice/README.md). Firmware from before them takes the pack and ignores those clips. Without a pack the camera chimes instead of speaking.

A speed-camera pack's header may carry `"order": ["distance", "type", "limit"]`: the early warning's parts in that order (any permutation of `type`, `distance`, `limit`; without it, `type, distance, limit`). The Hindi, Russian, Turkish, Polish and Persian packs have it: "साढ़े चार सौ मीटर आगे" "स्पीड कैमरा।" "स्पीड लिमिट साठ।". English, Spanish and Portuguese packs leave it out. Firmware from before the field refuses a pack that has it (400 `bad_voice_pack`, reason `header: unknown field ``order`` …`); the app then says to update the camera, and the camera keeps the pack it had.

- `GET` → `{"active": {"id", "language", "label", "clips"} | null, "required": [ids], "max_bytes": 1572864}`.
- `PUT`, body the pack (`application/octet-stream`, at most `max_bytes`, signed) → 200 with the `GET` document. Checked whole (every clip and every required id) before it replaces the active pack atomically. 400 `bad_voice_pack` with `details.reason`; 413 `too_large`.

### 18.3 Settings

Ordinary settings (§10.1), group `Speed cameras`, `apply: live` (speedcamd picks them up within 5 s):

| id | values | default |
|---|---|---|
| `speedcam_alerts` | `ON`, `OFF` | `ON` |
| `speedcam_volume` | `"0"`, `"10"` … `"100"` (`"0"`: screen only, nothing is played). Never louder than the camera's speaker volume, and nothing is played while that is off unless `speedcam_speak_when_speaker_off` is `ON` (speedcam/README.md "Volume") | `"70"` |
| `speedcam_types` | `ALL`, `NO_MOBILE`, `SPEED_ONLY` (fixed and average speed only) | `ALL` |
| `speedcam_speak_when_speaker_off` | `ON`, `OFF`. `ON`: while the camera's speaker volume is off, alerts are still spoken, at the speaker's quietest step (`"40"`, the stock Low) or `speedcam_volume` if lower; with the speaker on nothing changes. `OFF`: with the speaker off, alerts are on the screen only. Speed-camera alerts only, no other sound (owner, 20 Dec 2026) | `OFF` |
| `speedcam_overspeed` | `ON`, `OFF`: warn when too fast near a camera whose limit is in the list | `ON` |
| `speedcam_overspeed_tolerance` | `"0"`, `"5"`, `"10"`, `"15"`, `"20"` km/h over that limit before the warning | `"5"` |
| `speedcam_rest_reminder` | `OFF`, `"90"`, `"120"`, `"180"` minutes of driving; works without a list and with `speedcam_alerts` `OFF` | `OFF` |

### 18.4 What the camera says

With a list, alerts on and a GPS fix, above about 10 km/h, for the nearest camera ahead only (in the direction of travel, closing in, and facing the car when the list gives a bearing):

- **Early warning**, once per camera: "Speed camera ahead, in 450 metres. Speed limit 60." (Hindi: "साढ़े चार सौ मीटर आगे स्पीड कैमरा। स्पीड लिमिट साठ।") The distance is where a driver at the current speed has 1.5 s to react and can slow to the limit (60 km/h when unknown) at 1.2 m/s², or at least 10 s of travel; said in 50 m steps from 250 m to 1 km, and only when the sentence ends before the 200 m mark.
- **Callouts**, once each per pass: "Camera in two hundred metres", "Camera in one hundred metres", "Ten metres" (Hindi: "दो सौ मीटर आगे कैमरा।", "सौ मीटर आगे कैमरा।", "दस मीटर।").
- **Too fast** (`speedcam_overspeed`), once per pass: from where the early warning is due (at least 200 m) to the camera, when its limit is known, above that limit plus the tolerance for two fixes: "Watch your speed." after the callout, or alone. The screen's badge is red with the limit while it lasts.
- **Break** (`speedcam_rest_reminder`): "You have been driving for a long time. Please take a break.", then every 30 minutes of driving. A stop of 15 minutes, or switching the camera off, starts the count again.

The camera's speaker is the stock recorder's in Phase 1: the alerts go through its control FIFO (CONTRACTS "Speed cameras"). Nothing about the alerts is written to the activity log or the card.

## 19. Diagnostics

`GET /api/v1/diagnostics?boots=N` → 200 `application/zip`, `Content-Disposition: attachment; filename="dtt-camera-20261220-091530.zip"` (`dtt-camera-up<uptime>.zip` while the clock is not valid). Authenticated like every other call (HMAC or the browser session); feature `diagnostics` (additive, 20 Dec 2026). What the app's *Report a problem* attaches to a GitHub issue (docs/DIAGNOSTICS.md); nothing is ever uploaded by the camera.

- `boots`: how many previous boots of the log store to add, newest first, `0`-`8`, default `3`. Anything else is 400 `invalid_value`. Logs stop at 3 MiB before compression; what is left out is named in `manifest.json` `notes`.
- One bundle at a time: 503 `busy` with `retry_after_s` while another is being made. Making one reads and compresses a few MiB (about a second on the camera), on camweb's blocking pool.
- The archive is a plain ZIP (deflate, `dtt_core::bundle`):

| File | Content |
|---|---|
| `manifest.json` | `{"format": "dtt-diag-camera-v1", "created", "time_valid", "uptime_s", "api_revision", "model", "boots_asked", "redaction", "known_secrets", "notes", "files": [{"name", "bytes"}]}` |
| `versions.json` | `release` (`/etc/dtt/release.json`), `camweb`, `git_rev`, `os_version`, `recorder_firmware`, `recorder` (`cardv`/`recorderd`), `recorderd_md5`, `boot` (the U-Boot `PackTime` and `dtt_*` variables, from the supervisor), `kernel`, `cmdline` |
| `status.json` | the status document (§5.2) |
| `system.json` | `uptime`, `loadavg`, `memory`, `temperatures` (SoC, battery NTC, thermal zones), `card` (mount, file system, total and free bytes; the card's `name`, `manfid`, `oemid`, `date`, `type`: never its serial or CID), `supervisor` (its `status` reply: each service's state, restarts and failures) |
| `recorderd.json` | recorderd's `status` with its pipeline's instruments (the frame ledger, per-thread CPU, the card's write and sync times, what the live streams' feeds published, the preflight; recorderd/README.md "Instruments"); recorderd boots only |
| `netd.json` | netd's `status`, passphrases and network names redacted |
| `settings.json` | `{"values"}`: enumerated, boolean and numeric settings; any free-text value is `"[text]"` |
| `events.json` | the last 100 history items (§5.4): heat, storage, faults; in `client` items the `name` is always `[id]`, also of clients that are gone |
| `activity.jsonl` | the last 200 entries of `/data/activity.jsonl` (CONTRACTS "Activity log"), hashes kept, entries redacted (so their hashes no longer verify) |
| `logs/current.log` | this boot from the supervisor's log store (supervisor/README.md "Logs") |
| `logs/<card\|data>/boot-NNNNN.log` | previous boots, each the first part and the newest parts that were kept |

- **Redaction** (docs/DIAGNOSTICS.md, `dtt_core::redact`): every file goes through the shared rules (GPS positions, MAC addresses beyond the OUI, e-mail addresses, phone numbers, IMEIs, values of secret, SSID and identity keys) and the secrets camweb knows: the hotspot passphrase and SSID, the home network's name, the paired clients' names and the camera id, each replaced by `[secret]` wherever it appears. The log store was already redacted when it was written. No key material is ever read.

---

## 20. Maps and the route

Offline maps and turn-by-turn guidance on the camera's own screen (docs/NAVIGATION.md). The phone holds the map files, searches, computes the route and sends both; the camera draws the map, follows the route and speaks. Feature flag `nav` (Phase 1 included; additive, 24 Dec 2026): a camera without it has none of these endpoints, and the app shows nothing of maps. Formats: `dtt_nav` (`.dttmap` packs, `DTTMAP01`; routes, `DTTRTE01`), CONTRACTS "Maps and the route".

The camera never sends a position, a destination or a route to anyone, never logs them, and they are not in the diagnostics bundle (§19): the route is kept in RAM only, and the log says "a route was stored" and no more.

### 20.1 State: `GET /api/v1/nav`

```json
{"packs": [{"id": "5f0c…32 hex", "name": "Luxembourg", "credit": "© OpenStreetMap contributors",
            "bytes": 21364560, "built": 1798070400, "data": 1797984000, "bbox": [5.73, 49.44, 6.53, 50.18]}],
 "max_bytes": 201326592, "used_bytes": 21364560, "other_bytes": 0, "free_bytes": 5368709120, "card": true,
 "chunk_bytes": 4194304, "route_edges": 50000, "moving": false,
 "position": {"lat": 49.6117, "lon": 6.1300, "speed_mps": 0.0, "course_deg": null},
 "upload": {"id": "…", "size": 5551045, "received_bytes": 4194304, "state": "receiving", "error": null},
 "addon": true, "guidance_on": true, "route": {"pack": "5f0c…", "edges": 412, "ms": 1260000}, "guidance": null}
```

- `packs`: the readable packs in the card's `.dtt-maps` folder (at most 64 files are looked at), from each file's checked header. `id` names this build of the pack; `bbox` is west, south, east, north; `data` the date of the map data or `null`. A pack copied to the card with a computer is listed like one that was sent.
- `max_bytes`: all files in the folder together, 192 MiB while the stock recorder records (it tolerates 500 MB of files that are not its own) and 2 GiB with recorderd. `used_bytes` counts every file there; `other_bytes` those that are not readable packs (an unfinished upload, a damaged file). `free_bytes` is the card's; `null` and `card: false` without a card.
- `moving`: `true` at 2 m/s and more (the GPS mux), `false` below, `null` without a fix or a mux. Only `true` refuses card writes. `position`: the same fix (at most 10 s old), for the phone to start a route from, `null` without one; the camera hands it to the paired phone only, as the status document's `gps` section does with recorderd.
- `upload`: the pack being sent or checked, else `null`. `state` `receiving`, `verifying` (the camera is reading it back) or `failed` with `error` `bad_pack` (not a pack, a wrong checksum), `wrong_id` (the file's id is not the one in the path) or `unreadable`. A failed upload is removed and stays listed until the next one starts.
- `addon`: navigation is installed (§20.5). Without it `packs` still lists what is on the card. A client treats a camera that leaves the field out as having it.
- `guidance_on`: the setting `route_guidance` (§20.4).
- `route`: the route the camera holds (its pack, number of edges, driving time), else `null`.
- `guidance`: where the drive stands (docs/NAVIGATION.md "The `nav` section": `state`, `turn`, `exit`, `dist_m`, `road`, `left_m`, `left_s`), `null` while nothing follows the route (no route, or the first seconds after one was sent). `state` is `on`, `off` (off the route, looking for a way back), `arrived` or `lost`: the camera cannot use the map or the route (the card or the pack is gone or damaged, or the route does not fit the pack) and has stopped guiding; only `state` is there then. A client treats a state it does not know as no guidance.

### 20.2 Packs: `PUT`/`DELETE /api/v1/nav/packs/{id}`

`PUT /api/v1/nav/packs/{id}?offset=N&size=TOTAL`, body one chunk of the file (at most 4 MiB, `Content-Type: application/octet-stream`, signed like any body, §4) → 200 `{"received_bytes", "state"}`. `id` is the 32 lowercase hex digits of the pack's header. As for update packages (§11): chunks in order, `size` with `offset=0`, which starts over and drops an earlier unfinished upload (one upload at a time); `409 upload_offset_mismatch` with `details.received_bytes` otherwise; a chunk that fails or is cut off leaves the file as it was before it. `GET /api/v1/nav` `upload.received_bytes` says where to go on.

- Before anything is written: 409 `addon_missing` (§20.5); 400 `invalid_value` (id, offset, a size under 1 KiB); 503 `sd_missing`; **409 `moving`** (`retry_after_s` 10: the card is not written while the car moves, asked before every chunk); 413 `maps_full` when the folder would pass `max_bytes` (`details`: `max_bytes`, `used_bytes` of what would stay, `size`; a pack with the same id is replaced and does not count); 507 `no_space` when the card has less than the size plus 8 MiB free; 409 `busy` while another chunk is written or a pack is checked; 413 `too_large` for a chunk over 4 MiB or past `size`.
- Each chunk is on the card before its answer (one `fdatasync`), so at most 4 MiB wait in memory.
- With the last chunk the answer says `"state": "verifying"`: the camera opens the file as a pack (header CRC, sizes, the id against the path) and reads every section against its CRC-32, off the request. Then the file gets its name (`<id>.dttmap`, replacing the same id, also under another file name) and `upload` becomes `null`; or it is removed and `upload.state` is `failed`. Poll `GET /api/v1/nav`. Estimated at about 10 s per 100 MB from the card's read speed; not measured on the camera.
- Behind the CRCs the camera trusts nothing either: every reader of a pack checks every number it uses (docs/NAVIGATION.md "Hostile files"), so a file made to pass the CRCs can show a wrong map but not crash or exhaust the screen program.

`DELETE /api/v1/nav/packs/{id}` → 200 with the §20.1 document: the pack (every file with that id), an upload of it, and a route on it. 409 `moving`, 503 `sd_missing`, 404 `not_found`.

*Factory reset* (§10.2) removes the route. The packs are files on the card, like the clips, and stay; *Format card* removes them.

### 20.3 The route: `PUT`/`DELETE /api/v1/nav/route`

`PUT /api/v1/nav/route`, body the route (`dtt_nav::session::encode`: `DTTRTE01`, the pack's id, where on the first and last edge it starts and ends, the driving time, the edge numbers, CRC-32; 44 bytes and 4 per edge, at most 50,000 edges, `Content-Type: application/octet-stream`, signed) → 200 with the §20.1 document. It replaces the route being driven; guidance starts within about 5 s, with a GPS fix. Allowed while moving: it is not a card write.

- 400 `bad_route` with `details.reason`: `format` (not a route, wrong CRC, no or too many edges), `map` (the pack cannot be opened) or `impossible` (an edge that is not in the pack, edges that do not follow each other, a forbidden turn). Nothing more is said or logged about why.
- 409 `addon_missing`: navigation is not installed (§20.5). 503 `navd_unavailable` (`Retry-After` 5): it is, but does not answer.
- 409 `guidance_off`: the owner has route guidance switched off (§20.4).
- 409 `pack_missing` (`details.pack`): no pack with the route's id is on the card. The phone sends the pack, then the route.
- 413 `too_large` over 200,044 bytes.

`DELETE /api/v1/nav/route` → 200 with the §20.1 document: guidance ends. Removing a route that is not there is no error.

### 20.4 The switch

Setting `route_guidance` (§10.1; group `Navigation`, `ON`/`OFF`, `apply: live`, **default `OFF`**), listed by a camera with the feature `nav`. While it is `OFF` the camera takes no route, so nothing is followed, drawn as a route or spoken; `OFF` also ends the route being driven. Map packs, the map screen and the compass are not under it. A factory reset is `OFF` again. The app shows Navigation on its main screen only while it is `ON`; the switch and the maps are in Settings › Navigation. The switch can be `ON` without the add-on: it is the owner's wish, and tells the app to install the add-on again after an update of the camera.

### 20.5 The add-on

Navigation is not part of the firmware (owner, 24 Dec 2026). It is a program, `navd` (navd/README.md), in a signed package of its own in each release (`addons` in `release.json`, RELEASING.md), and belongs to exactly that release.

- **Install:** `GET /api/v1/update` `current.version` names the release; the client fetches that release's package and sends it as an update (§11) with `addon=1`: upload, `verified`, `install`. It ends in `idle`, not a restart, and recording goes on. The updater refuses the package of another release with `wrong_release`.
- **Remove:** `DELETE /api/v1/nav/addon` → 200 with the §20.1 document: `route_guidance` goes `OFF`, the route ends and the program is removed. The maps stay on the card. One that is not there is no error. 409 `busy` while a package is checked or installed, 503 `updater_unavailable`.
- An update of the camera, over Wi-Fi or by SD card, drops the add-on. While `guidance_on` is `true` and `addon` is `false` the app installs the new release's by itself.
