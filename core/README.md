# dtt-core

The shared protocol core of DTT OS (package `dtt-core`, library `dtt_core`). It implements
the normative contract [docs/API.md](../docs/API.md), API v1. Two programs use it:

- **camweb**, on the camera (armv7, musl, static), uses the server side;
- **the Android app** uses the client side, through UniFFI bindings for Kotlin.

Every case in `contracts/vectors/*.json` is checked by `cargo test -p dtt-core`.

## Layout and API

| Module | What it holds |
|---|---|
| `auth` | `canonical_path`, `canonical_query`, `CanonicalRequest` (the 9-line `DTT1-HMAC-SHA256` string, `mac`, `sign`), `AuthHeaders` (parse and emit), `AuthError` (code and HTTP status). **Server:** `Verifier<K: KeyLookup>`, which applies the §4.2 check order. It has a ±120 s window, a bounded nonce cache (8192 entries, 300 s monotonic TTL, filled only after a valid MAC, 503 `busy` when full), and a constant-time compare. `BodyHash::Deferred` and `Verified::check_body` cover streamed uploads. **Phone:** `ClientSigner` tracks the camera-time offset and epoch from `Dtt-Time` and `Dtt-Epoch`. `call_with_retry` implements the retry-once rule for `stale_epoch` and `clock_skew`. |
| `pairing` | `KeySchedule` (HKDF-SHA256, salt = session id, plus the 4-digit check code), `client_confirm`, `seal_bundle` / `open_bundle` (ChaCha20-Poly1305), `public_key_id`, `new_kid` and `Bundle`. `PairingPassword`: the QR secret (method `qr`) or the 6-digit code (method `code`). **Phone:** `PairingClient` (SPAKE2 side B) → `ConfirmedSession` → `PairingResult` (with `check_code`). **Camera:** `PairingServer`, the window state machine: a fresh secret and code per window, valid 120 s; sessions 30 s; 5 failures, a new secret and code after each wrong confirm; 1 start per second; after `finish` the button approval (`approve`, `deny`, 60 s, then 30 s for the phone's confirm) and `confirm` → `ConfirmOutcome` (pending, activated, already active); closes 3 s after activation or 5 s after a denial or timeout. It holds at most 8 phone keys. Keys not activated are discarded. |
| `pairing_qr` | The QR payload of API.md §3.1: `PairingQr::encode` / `parse` (`DTT1:` + Base45 body, strict), `QrError` (`qr_not_dtt`, `qr_invalid`), `parse_mac`, `format_mac`, `ssid_suffix`. Base45 (RFC 9285) is in `encoding`. |
| `media` | `Category`, `Camera`, `FolderKind` and camera folders. `ClipName` covers parse, format, `clip_id`, `path`, thumbnail and manifest paths. `MediaPath::parse` (routing for `/media/...`), `ClipIndex` (API.md §8.8), `parse_gps_line`, `parse_gps_log` and `downsample`. |
| `events` | `Message` (the envelope), `Status` with all state sections (`apply` merges a `state` delta), `Event`/`EventKind`, and `EventStream` (the camera's replay ring of 256, snapshot/resumed/heartbeat). `ResumeCursor` and `CursorStep` are the phone side. Also close codes, `reconnect_delay` and `parse_resume_query`. |
| `incident` | `ManifestBuilder` (running per-fragment and whole-file SHA-256), `manifest_bytes` (one-space pretty JSON + LF), `DeviceKey` (Ed25519) and `ManifestEnvelope`. `verify` / `verify_reader` follow the §8 order: signature (stop on failure), format, layout, fragments, then the whole file. |
| `encoding`, `time` | hex, base64url, `lv_cat`, SHA-256, random ids, strict RFC 3339. |
| `client` (feature `client`) | `ApiClient`: blocking, `Send + Sync`, every phone-facing v1 endpoint. Discovery and pairing: `hello`, `pair_qr` (QR payload) or `pair` (typed code), then `confirm_pairing` (→ `Confirmation::Pending` until the camera's button, then `Approved`) or `await_approval` (polls it), `clients`, `revoke_client`, `unpair`. State: `status`, `open_events` → `EventSocket`, `events_history`. Media: `still` (ETag), `open_live` → `LiveStream`, `files`, `files_summary`, `thumbnail` (ETag), `open_download` / `download` (Range, If-Range), `download_with_progress`, `download_file` (resume), `clip_index`, `download_range_to_file` (one part, at its offset), `delete_files`, `gps_logs`, `gps_points`, `gps_log` (raw log parsed on the phone). UI-8: `mark`, `moments`, `not_event`, `manifest`. Control: `settings` / `patch_settings`, `action`, `set_time`, `network`, `set_home_wifi`, `forget_home_wifi`, `rotate_hotspot_passphrase`. Updates: `update_status`, `update_upload_progress`, `upload_update_chunk`, `upload_update_file` (resume, progress), `cancel_update`, `install_update`. `call_json` signs any other v1 JSON call (not exported through UniFFI). `SocketCloser` ends a stream from another thread. It adds `X-Camweb` on unsafe methods and signs every call, with retry-once. |
| `ffi` (feature `uniffi`) | Kotlin API, package `uniffi.dtt_core` (public in Rust too, for tests). Objects: `DttClient` (every `ApiClient` call above except `call_json`, `open_download` and `download`; plus `downloadToFile`, `downloadToFileWithProgress`, `downloadRangeToFile`, `uploadUpdateFile`), `DttEventSocket`, `DttLiveStream` and `PairingSession` (side B without networking, with `checkCode`). `DttClient.pairQr` takes the scanned text; `confirmPairing` returns `Confirmation.Pending`/`Approved` and keeps the pending key until approved; `PairingOutcome.checkCode` is shown to the user. Callback interface: `TransferListener`. Functions: `cursorOnMessage`, `reconnectDelayMs`, `parseClipName`, `formatClipName`, `parseGpsLine`, `parseGpsLog`, `publicKeyId`, `parsePairingQr` (→ `PairingQrInfo`: camera, SSID, BSSID, security, passphrase, SSID suffix; the secret stays in Rust), `verifyIncident` and `verifyIncidentFile`. Errors are thrown as `DttException.*`. |

### Features

| Feature | Adds |
|---|---|
| (none) | Protocol core only. This is what camweb uses. |
| `client` | `ApiClient` (ureq, tungstenite, socket2). |
| `uniffi` | `client` + the UniFFI scaffolding. |
| `bindgen` | `uniffi` + the `uniffi-bindgen` binary (host tool, used to generate Kotlin). |

## Build and test

```sh
cargo test -p dtt-core                      # core + every contract vector
cargo test -p dtt-core --all-features       # + client and ffi tests against an in-test camera
cargo test -p camweb --test client_v1       # every client call end to end against camweb (mock)
cargo clippy -p dtt-core --all-targets --all-features -- -D warnings
cargo fmt -p dtt-core --check
```

## Android libraries and Kotlin bindings

This produces `core/android/`, which is git-ignored:

- `jniLibs/<abi>/libdtt_core.so` for arm64-v8a, armeabi-v7a and x86_64;
- `kotlin/uniffi/dtt_core/dtt_core.kt`.

Run from the repository root. The prerequisites only need doing once:

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
export ANDROID_NDK_HOME="$HOME/Library/Android/sdk/ndk/30.0.16248370"

# 1. Shared libraries. API 29 = Android 10, the first with WifiNetworkSpecifier.
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 --platform 29 -o core/android/jniLibs \
  rustc --release -p dtt-core --lib --features uniffi --crate-type cdylib

# 2. A host (unstripped) build of the same library, to read the UniFFI metadata from.
cargo rustc -p dtt-core --lib --features uniffi --crate-type cdylib

# 3. Kotlin bindings (on Linux the file is target/debug/libdtt_core.so).
cargo run -p dtt-core --features bindgen --bin uniffi-bindgen -- generate --no-format \
  --language kotlin --out-dir core/android/kotlin target/debug/libdtt_core.dylib
```

Notes:

- The library is built with `cargo rustc --crate-type cdylib` rather than `crate-type` in
  Cargo.toml. That keeps camera builds (musl, static) free of the "dropping unsupported
  crate type" warning.
- Bindings are generated from the host build because the release profile strips symbols, and
  the UniFFI metadata goes with them. Both builds come from the same source and features, so
  the checksums match.
- The 64-bit libraries are 16 KB page-aligned. Sizes (release, stripped, 18 Dec 2026):
  arm64-v8a 1 143 512 bytes, armeabi-v7a 874 412, x86_64 1 374 352 (before the full v1 client:
  1 033 568, 787 884, 1 237 544).
- The app needs `net.java.dev.jna:jna:5.17.0@aar` (Apache-2.0 OR LGPL-2.1; use it under Apache-2.0)
  and `androidx.annotation` (Apache-2.0; Compose apps already have it through `androidx.core`).
- `uniffi.toml` sets `android_cleaner = true` (checked against uniffi_bindgen 0.33.0, where the
  option exists and defaults to `android`). The bindings then use `android.system.SystemCleaner`
  on API 34+ behind `@RequiresApi` and a `Build.VERSION` check, and JNA's cleaner below that,
  instead of probing `java.lang.ref.Cleaner` (API 33), which lint reported as `NewApi` at
  minSdk 29. The bindings were compiled with kotlinc 2.2.21 against `android.jar` (API 36), JNA
  5.17.0 and androidx.annotation.
  It does not need kotlinx-coroutines.
- All calls block. Run them on `Dispatchers.IO`. `disconnect()` on `DttEventSocket` and
  `DttLiveStream` is the exception: it returns at once from any thread (see below).

## Streams, cancelling and progress

**Events socket.** `DttEventSocket.nextMessage()` holds the socket's lock while it blocks
(up to 40 s). `disconnect()` no longer waits for that lock: each stream keeps a `SocketCloser`
holding a `dup` of its TCP socket, and `disconnect()` calls `shutdown(Both)` on it, which wakes
the blocked `recv` at once on Linux, Android and macOS. The reader then gets
`DttException.Closed(code = 1000)`, as does every later `nextMessage()`. If no thread is
reading, `disconnect()` first sends a close frame (normal closure, at most 1 s for the send
buffer). Measured: 0.03 to 0.5 ms from `disconnect()` to the reader's return (macOS, loopback,
in the core and camweb tests). No polling, no read timeouts, and no lock shared with the reader.

**Live view** (`DttClient.openLive(camera)` → `DttLiveStream`, API.md §7). The streaming HTTP
response is read as framed messages, as camweb sends them: `[kind u8][length u32 BE][payload]`
inside an ordinary chunked HTTP/1.1 body (chunk boundaries do not align with messages and do not
matter). `nextMessage()` returns a `LiveMessage`:

| kind | `LiveMessage` | Payload |
|---|---|---|
| 1 | `Meta(codec, format, width, height)` | JSON; `codec` is RFC 6381 (`avc1.…`, `hvc1.…`), `format` `h264`/`h265` |
| 2 | `Init(bytes)` | MP4 init segment: `ftyp` + `moov`, one video track, timescale 90 000 |
| 3 | `Fragment(bytes, key = false)` | `moof` + `mdat`, one access unit |
| 5 | `Fragment(bytes, key = true)` | the same for a key frame (start or resync here) |
| 4 | `Stopped(code, detail)` | §2.3 error object; the camera ends the stream (`heat`, `slow_client`, `session_limit`, `revoked`, `unavailable`) |
| other | skipped | §7: clients MUST ignore unknown kinds |

The stream starts with `Meta`, `Init`, then a key `Fragment`; a new `Meta` + `Init` pair means
the parameter sets changed (re-initialise the decoder; sequence numbers restart at 1 and decode
times at 0). `nextMessage()` returns `null` when the stream has ended, after `Stopped`, or after
`disconnect()`, which works like the events socket's. Payloads are capped at 16 MiB. Errors
before the stream starts are `DttException.Api` (503 `too_many_viewers` with
`retryAfterS = 5`, `heat`, `camera_unavailable`). Feed `Init` and the fragments to the player
in order (for example a Media3 `DataSource` that concatenates them as one fMP4 stream, or
MediaCodec with your own demuxer).

**Downloads with progress.** `downloadToFileWithProgress(path, dest, resume, ifRange,
listener)` calls `TransferListener.onProgress(TransferProgress(bytesDone, totalBytes, etag))`
once after the response head, at most every 100 ms, and once at the end. `bytesDone` counts
from the start of the file (a resumed download starts at what `dest` held). Keep `etag` with
the partial file: after a failure or a cancel, call again with `resume = true` and `ifRange =
etag` (206 appends; 200 means the file changed and `dest` is rewritten; a file that is already
complete is recognised by a `HEAD` and nothing is transferred). Return `false` to stop: the call
returns `DownloadOutcome(info, cancelled = true)`. A `DttException` thrown by the listener stops
the transfer and is rethrown; other exceptions become `DttException.InvalidInput`. Cancelling
takes effect at the next report, so during a camera-side pause (§8.4, up to 30 s) it waits for
the next bytes.

**Parts of a file.** `clipIndex(path)` says where a recorderd clip's fragments are (API.md §8.8).
`downloadRangeToFile(path, dest, start, end, ifRange, listener)` fetches the bytes `start..=end`
(to the end when `end` is null) and writes each at its own offset in `dest`, which is created if
missing, never shortened and not synced: parts can come in any order, also two at a time. Pass the
index's `etag` as `ifRange`; a file that is no longer that one is `DttException.Api(412,
file_changed)` and nothing is written. One thread receives and the calling one writes and reports,
so the listener is also called (every 100 ms) while nothing arrives, with `etag` and `totalBytes`
null until the camera has answered. Returning `false` closes the connection at once, which frees
the download's place on the camera; the result is then shorter than what was asked for
(`bytesWritten`). Only a connection still being made is waited for (`connect_timeout_ms`). A
`dest` that cannot be written is `DttException.File`, with `full` when the phone has no room.

**Update upload.** `uploadUpdateFile(path, listener)` hashes the file, asks the camera how much
it already holds, and sends 4 MiB chunks, each signed with its own body hash; an
`upload_offset_mismatch` resynchronises from the camera's count. Then wait for state
`verified` (`updateStatus()` or `update` events) and call `installUpdate(sha256)`.

**Unpairing.** `unpair()` revokes the phone's own key (`DELETE /clients/{kid}`); the camera
closes its events socket with 4002, then the key is forgotten. A key the camera no longer knows
counts as unpaired. On other errors the key is kept so the call can be retried.

## Network binding (`android_setsocknetwork`)

The camera link is an app-only `WifiNetworkSpecifier` network. It is not the phone's default
network, so a plain `connect()` to `192.168.1.1` would leave on the wrong interface.

To fix this, the app passes `Network.getNetworkHandle()` as `ClientConfig.network_handle`.
Every socket the client opens, for both HTTP and the events WebSocket, goes through
`client::net::connect`, which does three things in order:

1. creates the socket with socket2;
2. calls the NDK's `android_setsocknetwork(handle, fd)`;
3. only then connects.

With a handle set, the host must be an IP literal, because DNS would use the default
network. `ClientConfig::validate` enforces this. On non-Android hosts a handle is refused
rather than ignored.

Live view uses a `ureq` agent of its own per stream (so its sockets can be shut down from another
thread), built with the same connector, so it is bound the same way.

This is the crate's only hand-written `unsafe` (`#![deny(unsafe_code)]` elsewhere). The
UniFFI-generated scaffolding is the other exception.

## Dependencies and licences

Versions are the latest stable on crates.io at the time of writing.

| Crate | Version | Licence | Why |
|---|---|---|---|
| base64 | 0.23.1 | MIT OR Apache-2.0 | base64url (pairing fields) |
| chacha20poly1305 | 0.11.0 | Apache-2.0 OR MIT | bundle seal |
| ed25519-dalek | 3.0.0 | BSD-3-Clause | device key, incident signatures |
| getrandom | 0.4.4 | MIT OR Apache-2.0 | nonces, codes, kids |
| hkdf / hmac / sha2 | 0.13.0 / 0.13.0 / 0.11.3 | MIT OR Apache-2.0 | key schedule, request MAC, hashes |
| spake2 | 0.4.0 | MIT OR Apache-2.0 | PAKE (0.5 is still a pre-release) |
| rand_core (0.6) | 0.6.4 | MIT OR Apache-2.0 | feeds spake2 from getrandom 0.4 |
| serde / serde_json | 1.0.230 / 1.0.157 | MIT OR Apache-2.0 | JSON |
| subtle | 2.6.1 | BSD-3-Clause | constant-time compare |
| zeroize | 1.9.2 | Apache-2.0 OR MIT | secret wiping |
| ureq (`client`) | =3.6.0 | MIT OR Apache-2.0 | HTTP/1.1. The pin is exact because its `unversioned` transport API is used. |
| tungstenite (`client`) | 0.30.0 | MIT OR Apache-2.0 | events WebSocket |
| socket2 (`client`) | 0.6.7 | MIT OR Apache-2.0 | socket before connect |
| uniffi (`uniffi`) | 0.33.0 | **MPL-2.0** (D13 exception) | Kotlin bindings |

Transitive dependencies with licences other than plain MIT/Apache:

- **Default build:** curve25519-dalek 4 and 5 (BSD-3-Clause); memchr (Unlicense OR MIT);
  unicode-ident, build-time only (`(MIT OR Apache-2.0) AND Unicode-3.0`).
- **`uniffi`:** uniffi_core, uniffi_macros, uniffi_meta, uniffi_pipeline and
  uniffi_internal_macros (MPL-2.0); rustix (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT).
- **`bindgen` (host tool only):** uniffi_bindgen, uniffi_udl and uniffi_parse_rs (MPL-2.0);
  target-lexicon (Apache-2.0 WITH LLVM-exception).

Dependency counts (`cargo tree -e normal,build`) are 56 crates for the default build, 71 with
`client` and 102 with `uniffi`.

spake2 0.4 brings older RustCrypto copies with it: curve25519-dalek 4, sha2 0.10, hkdf 0.12,
hmac 0.12 and digest 0.10.

### Size on the camera (Q4)

Built for `armv7-unknown-linux-musleabihf` with the workspace release profile (`opt-level =
"z"`, LTO, stripped, static). The test program used everything camweb needs: the verifier,
EventStream, the manifest builder plus Ed25519, and media and GPS parsing.

| Binary | Size |
|---|---|
| hello world (baseline) | 307 KB |
| core without pairing | 657 KB (+350 KB) |
| core with pairing | 710 KB (+53 KB for SPAKE2 and the duplicate crates) |

## Contract readings (docs/API.md ambiguities)

- An unknown or expired pairing session is `401 session_expired`.
- Invalid `msg_b` is `400 bad_request` and does not use up an attempt.
- `busy` (8 phone keys) is checked at `pair/start`, after the rate limit.
- When the code expires, the window closes.
- A `pair/start` without `method` is the code method (v1.0 clients). The QR secret and the code
  rotate together after a wrong confirm, so a photographed QR code is useless after one failure.
- `pair_qr` checks that `hello.camera_id` equals the QR code's (`Protocol` error otherwise) and
  that the bundle's `ssid` and `bssid` equal it (`BundleInvalid`). A phone that aborts after
  `finish` leaves the camera asking for approval until the 60 s timeout.
- `confirm_pairing` treats 202, and a 200 whose `state` is `pending`, as pending; a 200 without
  `state` (a v1.0 camera) as approved.
- The phone also checks `bundle.device_key_id` against `device_key`, and a mismatch fails
  `open`.
- A device-key-id mismatch in an incident manifest counts as a signature failure (step 1).
- `lost` (snapshot) and `replay` (resumed) are top-level envelope fields, as in the vectors.
- The GPS `clip` column is matched by shape only, as in the vector generator.
- `MediaPath::parse` is stricter than camweb's `resolveMediaPath`: it rejects `..` and empty
  segments instead of cleaning them.
- Thumbnail names keep the camera letter (`<Category>/.t_Front/<base>F.jpg`).
- A `416` without an error body is reported with the code `range_not_satisfiable`. Other
  bodiless errors get `http_<status>`.
- Streamed uploads can defer the body hash (`BodyHash::Deferred`). `Verified::check_body`
  must be called after reading the body.
- The `camweb_today` fields in `clip_names.json` are cross-checked in the tests but not
  implemented as an API.

## Limitations

- The client is blocking (one thread per call; ureq keeps connections alive). It has no
  HTTPS, since API v1 is plain HTTP on the camera link.
- With a network handle, only IP literals work. The app resolves mDNS names itself.
- With `android_cleaner = true` the bindings read `android.os.Build.VERSION.SDK_INT`. The app's
  host smoke test (app/README.md) still runs on the JVM: its unit tests return default values, so
  `SDK_INT` is 0 there and the bindings take the JNA cleaner path.
- The Kotlin API has been checked by compiling the generated bindings and running a JVM smoke
  test against the host library. It has not been run on a device yet.
