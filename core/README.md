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
| `pairing` | `KeySchedule` (HKDF-SHA256, salt = session id), `client_confirm`, `seal_bundle` / `open_bundle` (ChaCha20-Poly1305), `public_key_id`, `new_kid` and `Bundle`. **Phone:** `PairingClient` (SPAKE2 side B) → `ConfirmedSession` → `PairingResult`. **Camera:** `PairingServer`, the window state machine. Codes last 120 s and sessions 30 s. It allows 5 failures, rotates the code after each wrong confirm, takes 1 start per second and closes 3 s after confirm. It holds at most 8 phone keys. Unconfirmed keys are discarded. |
| `media` | `Category`, `Camera`, `FolderKind` and camera folders. `ClipName` covers parse, format, `clip_id`, `path`, thumbnail and manifest paths. `MediaPath::parse` (routing for `/media/...`), `parse_gps_line`, `parse_gps_log` and `downsample`. |
| `events` | `Message` (the envelope), `Status` with all state sections (`apply` merges a `state` delta), `Event`/`EventKind`, and `EventStream` (the camera's replay ring of 256, snapshot/resumed/heartbeat). `ResumeCursor` and `CursorStep` are the phone side. Also close codes, `reconnect_delay` and `parse_resume_query`. |
| `incident` | `ManifestBuilder` (running per-fragment and whole-file SHA-256), `manifest_bytes` (one-space pretty JSON + LF), `DeviceKey` (Ed25519) and `ManifestEnvelope`. `verify` / `verify_reader` follow the §8 order: signature (stop on failure), format, layout, fragments, then the whole file. |
| `encoding`, `time` | hex, base64url, `lv_cat`, SHA-256, random ids, strict RFC 3339. |
| `client` (feature `client`) | `ApiClient`: blocking, `Send + Sync`. It covers `hello`, `pair` + `confirm_pairing`, `status`, `still` (ETag), `files`, `open_download` / `download` (Range, If-Range), `mark`, `settings` / `patch_settings`, `set_time`, `call_json` (any other v1 JSON endpoint, signed the same way; not exported through UniFFI), and `open_events` → `EventSocket`. It adds `X-Camweb` on unsafe methods and signs every call, with retry-once. |
| `ffi` (feature `uniffi`) | Kotlin API, package `uniffi.dtt_core`. Objects: `DttClient`, `DttEventSocket` and `PairingSession` (side B without networking). Functions: `cursorOnMessage`, `reconnectDelayMs`, `parseClipName`, `formatClipName`, `parseGpsLine`, `parseGpsLog`, `publicKeyId`, `verifyIncident` and `verifyIncidentFile`. Errors are thrown as `DttException.*`. |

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
cargo test -p dtt-core --all-features       # + client tests against an in-test camera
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
- The 64-bit libraries are 16 KB page-aligned.
- The app needs `net.java.dev.jna:jna:5.17.0@aar` (Apache-2.0 OR LGPL-2.1; use it under Apache-2.0).
  It does not need kotlinx-coroutines.
- All calls block. Run them on `Dispatchers.IO`.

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
- The Kotlin API has been checked by compiling the generated bindings and running a JVM smoke
  test against the host library. It has not been run on a device yet.
