# recorderd: the recorder (Phase 2)

`recorderd` replaces the stock `cardv` (PLAN §5, phase 2). It records the front camera (IMX415,
4K H.265) and the rear camera (TP9950 AHD, 1080p H.265) into power-safe fragmented MP4 clips,
loops the SD card, detects impacts, protects and hashes Event clips (Incident manifests signed by
the device key), keeps the hash-chained activity log (S11), writes the GPS log and thumbnails,
and serves camweb and shell over a local socket.

Status: everything above the media hardware is built and tested against simulated hardware
(ffmpeg-made H.265 and audio, scripted GPS, G-sensor and power traces). The SigmaStar backend is
a stub (`hal::sigmastar`, feature `sigmastar`) until the MI headers are available; see
[SigmaStar integration](#sigmastar-integration). `recorderd run` therefore exits with "no
camera backend".

## Build and test

```sh
cargo test -p recorderd                      # unit + integration tests (ffmpeg/ffprobe needed)
cargo test -p recorderd --all-features       # adds the S7 encryption test
cargo clippy -p recorderd --all-targets --all-features -- -D warnings
recorderd/build.sh                           # static ARMv7 musl binary (build check)
cargo run --release -p recorderd -- sim --sd /tmp/sd --data /tmp/data --seconds 300 \
    --impact 70:3.0 [--socket /tmp/recorderd.sock] [--powerd /tmp/powerd.sock] [--speed 1]
cargo run --release -p recorderd -- recover --sd DIR        # the boot recovery pass on a card copy
cargo run --release -p recorderd -- verify-log --data DIR   # check activity.jsonl
```

The tests generate their media once with ffmpeg (`FFMPEG`/`FFPROBE` override the paths; default
`/opt/homebrew/bin/ff*`, then `PATH`) into `target/tmp/media`, and check every clip with
`ffprobe -count_frames`.

| Test file | What it proves |
|---|---|
| `tests/power_cut.rs` | A clip cut at every byte of the init segment, at every box boundary and 1–15 bytes either side, at every box midpoint and at 200 random offsets (AAC, PCM, and hev1 video-only variants) is repaired to exactly the last complete fragment, parses cleanly, and ffprobe decodes every kept frame. Zero-filled tails (FAT size updated before data) are cut. An Event clip cut mid-fragment by a power loss gets its Incident manifest completed from the journal at the next start; dtt-core's verifier accepts it. |
| `tests/d18_rear.rs` | D18: rear signal loss is a reported fault (event, activity log, `cameras.rear.state = no_signal`, channel restarts every 5 s) that recovers by itself while the front keeps recording; heat steps 0–3 and parking set both channels, the rear never below 15 fps or 0 bit/s; only a whole-camera stop stops the rear, and no setting or command switches it off. |
| `tests/e2e_sim.rs` | Loop recording with audio, impact → Event, Mark this moment, Not an event, thumbnails, GPS log lines, signed manifests verified with the device key, events on the bus, activity log verified, tampering detected. |
| `tests/loop_storage.rs` | Oldest-first deletion keeps the 64 MB floor and never touches Event clips; a card with only protected clips left stops recording with `loop_ok: false` and a `low_space` event; a slow card shows in `write_latency_ms`, `sd.state: slow` and a `slow_writes` event. |
| `tests/ipc.rs` | The reference client for camweb (framed mode: hello, status, subscribe, live view assembled into an fMP4 that ffprobe plays, stills with ETags, settings, mark, delete of an open file, heat) and for shell (line mode). |
| `tests/powerd.rs` | Against a stand-in powerd: heat steps and parking from powerd's `subscribe`, and `prepare_shutdown` answered with `ready` within the deadline, after every file is closed and playable. |
| `tests/encryption.rs` | S7 prototype: round trip, cut files open to a playable prefix, tampering, reordering and record transplant are detected. |

## Architecture

One engine thread owns all state and all clip writes; everything else talks to it through one
bounded queue (`runner::queue`, 512 inputs, about 2 s of three video streams and audio).

| Thread | Work |
|---|---|
| source feeders (one per stream, audio, GPS, G-sensor, PMU) | block on the HAL, push inputs; video and audio are dropped (counted) if the queue is full, never blocked |
| engine (`engine.rs`) | muxing, clip sets, rotation, loop, events, protection, live-hash of protected fragments, GPS log, status; I/O priority realtime 4 (best effort 0 if refused) |
| hasher (`incident.rs`) | catch-up hashing of fragments written before an impact, whole-file hashes, manifest signing; best-effort 7 I/O priority |
| socket (`ipc.rs`) | one thread per connection (max 16); live view from `live.rs` (GOP cache, at most 4 viewers per camera) |
| powerd client (`powerd.rs`) | heat steps, parking and ACC from powerd; the shutdown handshake |

Modules: `hal` (traits, `sim`, `sigmastar` stub) · `h265` (NAL, parameter sets, SPS) · `mp4`
(write/parse fMP4) · `clip` (one file) · `recovery` · `storage` (names, sets, loop, latency) ·
`incident` · `activity` · `gps` · `gsensor` · `settings` · `policy` (D18 rates) · `identity` ·
`live` · `ipc` · `powerd` · `runner` · `simulation` · `sys` (fsync, ioprio, statvfs) · `crypto`
(S7, feature) · `timefmt`.

### HAL

`hal/mod.rs`: `VideoSource` (Annex-B access units with PTS and key flag per stream: front main
4K, front low-res, rear main 1080p, optional rear low-res), `AudioSource` (AAC or PCM),
`JpegEncoder` (thumbnail, small/large still, photo), `EncoderControl` (`set_rate`, `restart`;
there is deliberately no way to switch a channel off, D18), `GpsPort` (NMEA lines), `MotionSensor`
(g and dps samples), `Pmu` (ACC, parking, power-loss warning, battery, SD), `Storage` (root,
space, mounted, a write hook), `Clock`, `VideoOut` (the screen's video layer for shell). `hal::sim`
implements all of them for tests and `recorderd sim`.

## Clips and power safety

Every clip is one fragmented MP4 written append-only: `ftyp`+`moov` (written and fsynced when
the file is created), then one `moof`+`mdat` per fragment (0.5 s at 30 fps; audio interleaved
per fragment). Nothing earlier in the file is ever rewritten (no `mehd`, no `mfra`, no size
fix-ups), so:

- Any prefix of the file that ends at a fragment boundary is a complete, playable fMP4.
- The Incident hashes of fragments already written stay valid (API.md §9.5).

Video is `hvc1` (parameter sets in `hvcC`, stripped from samples; `hev1` selectable), 90 kHz
timescale, durations from PTS. Audio is AAC (`mp4a`+`esds`) or 16-bit PCM (`sowt`). A change of
parameter sets (resolution, after a channel restart) starts a new clip set.

**Fsync policy** (`clip::FsyncPolicy`): the init segment and directory entry on create;
`fdatasync` every 2 fragments for loop clips (≤ 1 s lost on a power cut) and every fragment for
protected clips; everything on a power-loss warning, on `prepare_shutdown`, and on close.
Directories are synced after create, rename and delete.

**Recovery** (`recovery.rs`, at every start and on card insertion) walks every clip: box sizes,
`moof` structure, increasing `mfhd` sequence, `trun` data offsets inside the `mdat`, and every
H.265 sample's NAL length chain and NAL header (zero-filled data fails), then `ftruncate`s to the
last complete fragment. Files without a complete init segment are deleted. Half-finished Event
moves (front moved, rear not) are completed. Pending Incident journals are completed and signed.
Each repair is one `recover` activity entry.

**I/O priorities** (`sys::set_io_priority`, Linux `ioprio_set`): engine realtime class level 4
(falls back to best effort 0), hasher best effort 7, other threads unchanged.

## Storage

- Names from `dtt_core::media` (CONTRACTS "Clip name"); the camera letter `F`/`B`, low-res in
  `.s_<Camera>`, thumbnails in `.t_<Camera>`, hashes in `.h_<Camera>`. Folders `Normal`,
  `Event` (EV impact, MK marked), `Parking` (PA), `Photo` (PH). One clip set (front, front
  low-res, rear) shares one index and start time; the front main stream leads rotation at key
  frames (`clip_length_s`, 60/120/180 s).
- **Loop** (`storage::make_room`): before each set and every 10 s, free space must be at least
  64 MB plus 1.5 clip sets at the measured bit rate. Oldest sets go first (by index), only
  `Normal`/`Parking`/`Lapse` sets that are not EV/MK and contain no open file. `Event` and
  `Photo` are never deleted by the loop. If nothing deletable is left and free space is under
  64 MB, recording stops with `sd.state: full`, `loop_ok: false` and a `storage` event
  (`low_space`). `sd.free_bytes` is reported with 64 MB hysteresis so it does not chatter.
- **Write latency**: each fragment write (write + any fsync) is timed; `sd.write_latency_ms` is
  the p95 of the last 64 writes; above 200 ms (camweb's `SD_LATENCY_LIMIT_MS`) the card is
  `slow`, a `slow_writes` event goes out once, and stills refresh every 5 s instead of 3.

## Events and evidence

- **G-sensor** (`gsensor.rs`): gravity is tracked with a 2 s low-pass, an impact is the dynamic
  magnitude over the threshold, peak taken over 300 ms, then 5 s cooldown. Thresholds are
  settings: driving `low`/`mid`/`high` = 2.0/1.5/1.0 g, parking 0.8/0.5/0.3 g, or `off`. These
  numbers are placeholders until Phase 0 G-sensor traces (open question).
- **Impact**: protects `event_pre_s` before and `event_post_s` after (defaults 10/10) as EV.
  **Mark this moment**: `mark` protects as MK (pre 0–60 s, post 10–60 s). Sets that overlap a
  window move to `Event` with their code (rename of files, thumbnails and low-res; the open
  set's files are renamed in place). **Not an event** moves EV/MK sets back to `Normal`, stops
  their hashing and removes their manifests.
- **Incident hashing** (API.md §9.5): a protected clip being written is hashed per fragment as
  written (`live`), fragments already on the card when the impact came are read back by the
  hasher (`catch_up`). Every hash is appended to a journal (`.manifest.partial`) before the
  manifest exists, so a power cut loses nothing: the next start finishes the journal against the
  recovered file and signs it. The manifest is dtt-core's `Manifest` plus one additive field,
  `clock` (camera clock, its source and validity, GPS UTC and camera − GPS in ms), so a viewer
  can see how far the camera clock was from GPS time. Signed with the device key from
  `/data/device.json` (shared with camweb; created atomically by whoever starts first).
- **Activity log** (S11, `activity.rs`, `/data/activity.jsonl`): every delete, format, Not an
  event, protect, mark, settings change, time change, start/stop, recovery and channel fault is a
  hash-chained line; signed checkpoints every 64 entries and at start and stop let a phone that
  remembers the newest checkpoint detect a rollback. `activity_verify` and `recorderd
  verify-log` check it. Someone with the camera in hand (the device key is on it) can rewrite
  the whole log; the chain protects against edits through the API and partial tampering.
- **Clock**: recorderd keeps UTC. Until the clock is valid (`time` from camweb, or ntp), the
  first GPS fix sets it; GPS time is also recorded beside the camera clock in every manifest and
  in activity entries (`gps_at`).
- **GPS log**: `GPSData<n>.txt` in the stock line format and units (CONTRACTS "GPS log": column 5
  the heading in 0.01°, column 6 the speed in cm/s, `ts` UTC), one line per second with a fix;
  `a1`–`a3` are the strongest G-sensor reading in that second. Retention by
  `gps_log_days`.

## D18: the rear camera never turns off on its own

`policy.rs` holds the only rate table; every change sets both channels:

| Heat step (powerd) | Front | Rear |
|---|---|---|
| 0 | 45 Mbit/s, 30 fps | 8 Mbit/s, 30 fps |
| 1 | 40 Mbit/s, 30 fps | 6 Mbit/s, 30 fps |
| 2 | 30 Mbit/s, 30 fps | 6 Mbit/s, 15 fps |
| 3 | 30 Mbit/s, 15 fps | 4 Mbit/s, 15 fps |
| parking (any step, capped) | ≤ 8 Mbit/s, ≤ 15 fps | ≤ 4 Mbit/s, 15 fps |

From docs/research/picture-quality.md §5 (front resolution and parking time-lapse changes need
the real VENC and are not modelled). The rear never goes below 15 fps or 0 bit/s; there is no
setting, command or heat action that turns it off. If the rear (or any configured stream)
delivers nothing for 2 s while recording, that is a fault: its file is closed complete, a
`recording_error` event and a `fault` activity entry go out, `cameras.rear.state` is
`no_signal`, and the channel is restarted every 5 s; when frames return, a `recovered` entry is
logged and the rear rejoins at the next clip set. A whole-camera stop (owner `record_stop`, power
loss, powerd's shutdown, card full) stops front and rear together.

## Socket

`/tmp/recorderd.sock`, mode 0600, at most 16 connections (CONTRACTS "Local services"). The first
byte of a connection selects its mode.

### Line mode (shell)

One command per line (≤ 256 bytes), one JSON line back: `{"ok":true,…}` or
`{"ok":false,"error":"<code>","message":"…"}`.

| Command | Reply |
|---|---|
| `status` | `{"ok":true,"data":{"recording":…,"cameras":…,"sd":…,"gps":…}}` (API.md §5.2 shapes) |
| `subscribe` | `{"type":"snapshot","data":{…}}`, then `{"type":"state","data":{<changed sections>}}` and `{"type":"event","data":{"kind":…}}` (API.md §5.3, no `seq`/`history_id`) |
| `photo` | `{"ok":true,"clip_id":…}`; JPEG from both cameras into `Photo/<Camera>` |
| `mark` | `{"ok":true,"moment_id":…,"clip_ids_pending":true}`; 30 s before and after |
| `mic on` / `mic off` | the `audio` setting; takes effect from the next clip |
| `video front+rear` / `video front+rear-high` / `video front` / `video rear` / `video off` | what the screen's video layer shows (the rear picture at CONTRACTS "Rear picture-in-picture"); recording is unaffected |

recorderd publishes only `recording`, `cameras`, `sd` and `gps`; `power` and `thermal` are
powerd's.

### Framed mode (camweb)

A connection whose first byte is `0x10` uses frames `[kind u8][length u32 BE][payload]`, the
live-stream framing of API.md §7, so camweb forwards live frames unchanged.

| Kind | Direction | Payload |
|---|---|---|
| 1–5 | recorderd → camweb | API.md §7 live frames (1 meta, 2 init, 3 fragment, 4 error, 5 key-frame fragment), after `live` |
| `0x10` | camweb → recorderd | request JSON `{"op":…}` |
| `0x11` | recorderd → camweb | response JSON: `{"ok":true,…}` or `{"error":{"code","message","details"?}}` (API.md §2.3) |
| `0x12` | recorderd → camweb | binary body after a response with `"length"` (stills) |
| `0x13` | recorderd → camweb | push JSON after `subscribe` |

| `op` | Request fields | Response |
|---|---|---|
| `hello` | – | `proto` (1), `server`, `version`, `features` |
| `status` | – | `status` (API.md §5.2 sections owned by recorderd) |
| `subscribe` | – | `{"ok":true}`, then pushes `snapshot`, `state`, `event`, `clock` (`{utc, source}` when the clock is set), `heartbeat` every 15 s of silence, `lost` if the client fell 256 messages behind (resubscribe) |
| `live` | `camera` | `{"ok":true}` then live frames until the connection closes; error frame (kind 4) `unavailable` after 5 s without video, `slow_client` if it falls behind its queue; `too_many_viewers` (4 per camera). Front = low-res stream; rear = rear low-res if present, else rear main (API.md Q7) |
| `still` | `camera`, `size` (`small`/`large`), `if_none_match` | `etag`, `captured_at`, `refresh_s` (3, or 5 on a slow card), `not_modified`, `length`, then a `0x12` JPEG unless not modified. At most one hardware encode per second per camera and size |
| `mark` | `at`?, `pre_s` (0–60), `post_s` (10–60), `by`? | `moment_id`, `clip_ids_pending` (API.md §9.1) |
| `moments` | – | `items` |
| `not_event` | `ids`, `by`? | `moved` {old id: new id}, `failed` {id: error} |
| `delete` | `paths`?, `ids`?, `include_protected`, `by`? | `deleted`, `failed` (`file_in_use` with `retry_after_s`, `protected`, `not_found`) |
| `open_files` | – | `open`: paths being written (camweb refuses downloads of them as API.md §8 says) |
| `settings_get` | – | `schema`, `values` (API.md §11 shapes; ids below) |
| `settings_patch` | `values`, `by`? | `applied`; all-or-nothing, `unknown_setting`/`invalid_value` with per-id `details` |
| `action` | `name` (`record_start`, `record_stop`, `photo`, `format_sd`), `by`? | per action |
| `time` | `utc_offset_s`, `source`, `by`? | after camweb sets the system clock (API.md §10.3): zone for clip names, source |
| `activity_verify` | – | the verification report (head, entries, checkpoints) |
| `heat` | `step` | `step`; normally from powerd, kept for tests and Phase 1 tooling |
| `video` | `layout` | as in line mode |
| `prepare_shutdown` | `reason` | `closed`; as powerd's handshake |

Settings ids: `clip_length_s` (60/120/180), `audio`, `gsensor_sensitivity`,
`gsensor_parking_sensitivity` (`off`/`low`/`mid`/`high`), `event_pre_s` (0–30), `event_post_s`
(5–30), `gps_log_days` (0/7/30/90), and with the `encryption` feature `encryption`. There is no
rear-camera setting (D18).

### With powerd

recorderd connects to `/tmp/powerd.sock` (`--powerd`), sends `participate recorderd` and
`subscribe`, and maps `thermal.step` to the D18 rate table and `power.parking`/`power.acc` to
parking recording. On `prepare_shutdown` it flushes, fsyncs and closes every clip (front and
rear together), checkpoints the activity log, and answers `ready` within `deadline_ms`; Incident
manifests still being hashed are finished from their journals at the next start, so the
handshake does not wait for the hasher. It retries the connection every 2 s.

## CPU and memory (simulation)

`recorderd sim --seconds 300 --impact 70:3.0` (release, macOS arm64 host, 1280×720 front and
rear plus 640×360 low-res at 30 fps, AAC): 5 clip sets, 15 files, 900 fragments, 149 MB, 2
signed manifests; process CPU (all threads) 0.7–1.1 s for 300 simulated seconds across runs
(0.23–0.35 % of one core), max RSS 12.4–12.6 MiB, `write_latency_ms` p95 about 6 ms; all 15
files pass `ffprobe -count_frames`. With `--audio pcm --power-loss 100`, recording stops at
100 s with 6 complete files (HEVC + `pcm_s16le`) and both Event manifests signed.

This is not the camera. On the SSC8629G (2× Cortex-A7, no SHA extensions) the costs that scale
with bit rate are: one extra copy of each access unit into the fragment buffer (about 6.6 MB/s
at 45 + 8 Mbit/s), SHA-256 of protected clips (live hashing on the engine thread, catch-up on
the hasher; NEON-less SHA-256 on an A7 is in the tens of MB/s, so hashing a 53 Mbit/s Event
clip could take a noticeable share of one core while protected), and fsyncs. Phase 0 step 6
measures the CPU budget (PLAN §7, < 15 %); measure these on the device before relying on them.
Memory is bounded by the queue (512 inputs), the live GOP cache (≤ 300 access units per
camera) and one fragment per open file.

## SigmaStar integration

Nothing in this repository comes from the SigmaStar SDK or from 70mai firmware. Evidence below
is from reading the stock firmware image read-only (`~/a800s-firmware/`, split with
`tools/firmware`), not copied.

**What the stock recorder uses.** `cardv` (rootfs `/bootconfig/bin/cardv`) links
`libmi_sys`, `libmi_sensor`, `libmi_vif`, `libmi_isp`, `libmi_vpe`, `libmi_divp`,
`libmi_venc`, `libmi_ai`, `libmi_ao`, `libmi_rgn`, `libmi_disp`, `libmi_vdisp`, `libmi_panel`,
`libmi_iqserver`, `libmi_common`, `libcus3a`, `libispalgo`, plus ffmpeg's `libavformat`/
`libavcodec`, `libfdk-aac` and `libg711`. Kernel modules (`/bootconfig/modules/4.9.84`):
`mhal.ko` (names the chip family infinity6e), `mi_*.ko`, `imx415_MIPI.ko`, `tp9950_MIPI.ko`,
`comGsnr.ko` (SC7A20 or MC3413/MC3416 G-sensor over I2C, reported as input events),
`ip6303_battery.ko`, `adc-keys.ko`. GPS is NMEA on `/dev/ttyS3`.

**MI modules recorderd needs** (Infinity6E naming; the "SCL" and "JPE" modules of newer
families do not exist here):

| Need | Module | Notes |
|---|---|---|
| init, binding, PTS | SYS | bind VIF→VPE→VENC, PTS base synced to `CLOCK_MONOTONIC` |
| sensor modes | SNR | IMX415 4K30 (and the other modes for heat step 3 / parking); TP9950 as an analog decoder source |
| capture | VIF | two devices: MIPI (front), MIPI/BT.656 from TP9950 (rear) |
| ISP and IQ | ISP + `libcus3a`/`libispalgo` | load the stock IQ bin at start; AE limits (picture-quality.md §4) |
| scaling | VPE (+ DIVP) | main and low-res outputs per camera |
| H.265 and JPEG | VENC | H.265 channels per stream, `MI_VENC_GetFd`+`select`, rate control at run time (`set_rate`), `RequestIdr`; JPEG as a VENC channel type |
| microphone | AI | 16 kHz mono PCM; AAC needs an encoder that meets the licence rule (fdk-aac does not; see Audio) |
| screen video layer | DISP (+ VDISP, PANEL) | shell's `video` layouts, rear picture-in-picture |

**Bindings, once headers are available.** Two routes, both keeping SigmaStar files out of the
repository:

1. The owner supplies the MI headers for Infinity6E locally (from an SDK they are licensed to
   use). A `build.rs` behind feature `sigmastar` runs `bindgen` against a path from an
   environment variable (`DTT_MI_INCLUDE`), with an allowlist of the functions above; the
   generated file lives in `OUT_DIR` only. The libraries are opened at run time with
   `dlopen` from the camera's own `/bootconfig/lib`, so nothing vendor-made is linked or shipped.
2. Hand-written `#[repr(C)]` declarations for only the structs and functions used, checked
   against a licence-compatible independent description. OpenIPC's divinus (MIT) declares the
   Infinity6/6E MI structs itself (`src/hal/star/i6_*.h`) and also loads `libmi_*.so` with
   `dlopen`; its snapshot path uses a VENC MJPEG channel, matching JPEG-on-VENC above.
   Declarations would be written from such sources, struct sizes checked on the device in a
   Phase 0 probe (read-only), not copied from vendor headers.

**OpenIPC, research only** (licences from the GitHub API, 18 Dec 2026):

| Repository | Licence | Relevance |
|---|---|---|
| OpenIPC/divinus | MIT | Own MI declarations for Infinity6/6E; dlopen of `libmi_*.so`; usable as a reference under MIT |
| OpenIPC/firmware | MIT (repository) | `sigmastar-osdrv-infinity6e` package ships vendor kernel modules and libraries as blobs; those blobs are SigmaStar's, not MIT |
| OpenIPC/opensigmastar | GPL-3.0 | Kernel and MI headers for other families (infinity2m, iford, …), not Infinity6E; GPL, so not usable here |
| OpenIPC/linux | GPL-3.0 | Kernel trees |
| OpenIPC/majestic | no licence (closed) | Streamer, not usable |
| OpenIPC/research | MIT (repository) | `star/include/infinity6e` holds SigmaStar headers with SigmaStar's copyright: cite, do not copy |

### Audio

The stock firmware encodes AAC with fdk-aac, whose licence is not MIT, Apache or BSD, so it
cannot be used. recorderd records PCM (`sowt`, 16 kHz mono, about 256 kbit/s) by default on the
hardware path; AAC support is in the muxer for when an encoder that meets the licence rule is
found (open question). ffmpeg plays `sowt` in MP4 (tested); playback in the app's player is to be checked.

## S7: encrypted recordings (prototype, feature `encryption`)

Design (`crypto.rs`), off by default and not optimised:

- A 256-bit recording key per camera, generated on the camera, stored in `/data` wrapped for
  each paired phone (sealed to the phone key at pairing, like the pairing bundle), never on the
  card. `key_id` = first 8 bytes of SHA-256 of the key.
- `.dtte` file: 32-byte header (`DTTE1`, random `file_id`, `key_id`), then one record per init
  segment and per `moof`+`mdat`: `len u32 | index u32 | ChaCha20-Poly1305(ciphertext + tag)`.
  Per-file key = HKDF-SHA256(recording key, salt `file_id`, info `dtt-clip-v1`); nonce = record
  index; AAD = header ‖ index. Records cannot be reordered, moved between files or altered.
- Power safety is the same: records are appended with the same fsync policy, a cut file opens to
  a prefix of whole records, which is a playable fMP4 prefix (tested).
- Incident hashes would cover the ciphertext records (what is on the card), so manifests verify
  without the key; the app decrypts for export.
- Contract impact if adopted: a `.dtte` extension in CONTRACTS, API.md §8 downloads of
  ciphertext plus a key-unwrap endpoint, camweb cannot make thumbnails or live view from files
  (live view is unaffected: it comes from the encoder), and the recovery pass learns the record
  framing.
- Cost to measure: ChaCha20 on a Cortex-A7 with NEON is plausible at 53 Mbit/s but unmeasured.

## Dependencies

All already in the workspace lockfile; versions checked as latest stable on crates.io
(18 Dec 2026): `serde` 1.0.230, `serde_json` 1.0.157 (MIT/Apache-2.0), `sha2` 0.11.3,
`hkdf` 0.13.0, `chacha20poly1305` 0.11.0 (MIT/Apache-2.0), `ed25519-dalek` 3.0.0
(BSD-3-Clause), `libc` 0.2.191 (MIT/Apache-2.0), `zeroize` 1.9.2 (MIT/Apache-2.0), and
`dtt-core` from this repository.

## Open questions

- G-sensor thresholds and axes, the GPS log's columns 7–9 on the stock camera (API.md Q8), and
  the G-sensor's real sample rate: Phase 0 traces.
- FAT and fsync on this kernel's SD driver: whether `fdatasync` every 2 fragments holds the
  latency budget at 53 Mbit/s, and which I/O scheduler is in use (ioprio needs CFQ/BFQ).
- VENC headroom for a rear low-res stream (API.md Q7) and for 4K30 + rear + low-res + JPEG at
  once.
- An AAC encoder under MIT/Apache/BSD, or keep PCM.
- Key management for S7, if S7 is wanted.
- The MI header source the owner is comfortable with (route 1 or 2 above).
