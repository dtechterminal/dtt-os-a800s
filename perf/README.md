# perf: Performance mode

Timed driving tests from the camera's GPS and accelerometer:
- acceleration;
- distance from a standing start (1/8, 1/4, 1/2 mile, custom), with the trap speed;
- deceleration, with stopping distance and MFDD;
- the road grade of each test from GPS altitude;
- lap timing against a reference lap;
- live, average and maximum speed;
- per-clip telemetry sidecars for the app's video overlays.

The contract is API.md §17 (Performance) and §8.7 (telemetry). The GPS sharing is DECISIONS D20. The look is our own and the name is "Performance": no third-party product names, logos or styling.

Status (20 Dec 2026): in every image. The GPS mux runs in cardv-wrapper from boot (it ran with cardv recording in lab15b, lab16a, lab16a2 and lab17a), and perfd runs **on demand** (below, "On the camera"). Everything that needs a fix is still to be checked on a drive; see "Camera checks".

## Pieces

| Module | What it does |
|---|---|
| `nmea` | NMEA parsing and the epoch assembler. RMC, GGA, GSA (per-system satellites used), GSV (in view), GST (accuracy) become one `Fix` per epoch |
| `kin` | Pure kinematics: interpolated crossings, distance, quality grading (API.md §17.4) |
| `run` | Pure acceleration, deceleration and distance test logic: arming, start and end detection, rollout, the ECE R13 MFDD |
| `grade` | Road grade of a test from GPS altitude: `elevation_change_m`, `slope_pct` (API.md §17.3) |
| `lap` | Pure lap timing: line crossings on a local tangent plane, best lap, the running delta at equal distance |
| `accel` | The MC3413: register decode and a read-only `I2C_RDWR` reader. Mounting calibration: gravity at rest, then the forward axis from GPS acceleration |
| `fusion` | GPS + accelerometer speed fusion, and re-timing on the fused trace |
| `engine` | Ties the above together. Builds the `performance` section and the live sample, and keeps the clock offset between the camera and GPS |
| `store` | Results under `DTT/Performance` on the card |
| `export` | CSV and VBO exports |
| `sidecar`, `watch` | Telemetry sidecars for the recorder's clips (inotify on the camera) |
| `mux`, `muxd` | The GPS mux that `cardv-wrapper --gps-mux` runs (D20) |
| `daemon` | `perfd`: one thread, one `poll` loop, the `/tmp/perfd.sock` socket |
| `sim` | A simulated chip (a pty obeying `$PCAS02`) under a real mux, driving a scripted route |

## Build, test, run

```sh
cargo test -p perf                       # unit tests plus the end-to-end daemon tests
cargo clippy -p perf --all-targets -- -D warnings
cargo clippy --target armv7-unknown-linux-musleabihf -p perf -p dtt-supervisor -- -D warnings

# host development: a simulated chip and mux, then perfd against it
cargo run -p perf --bin perfd -- sim --gps-socket $TMPDIR/gps.sock --speed 1
cargo run -p perf --bin perfd -- run --sd $TMPDIR/sd --socket $TMPDIR/perfd.sock \
    --gps-socket $TMPDIR/gps.sock --recorder-socket none --powerd-socket none \
    --settings $TMPDIR/perfd.json
cargo run -p perf --bin perfd -- gps --gps-socket $TMPDIR/gps.sock --rate 10
```

Mock camweb (`camweb -mock`) starts perfd and its simulator in-process, so `/api/v1/performance` works with no camera (camweb README).

### `perfd gps`: GPS measurements

It prints one line a second: fixes, valid fixes, satellites, HDOP, GST accuracy, bytes and lines. To compare constellation modes on a drive:

```sh
perfd gps --rate 10 --alternate gps_bds,gps_bds_glonass --every 60 --seconds 1800 \
    --log /mnt/mmc/DTT/gnss.csv
```

Each CSV row holds:
- `unix_s`, `mode`, `fixes`, `valid`, `sats`, `hdop`, `acc_m`;
- `ttf_s`: seconds from the mode switch to the first valid fix;
- `used_gps|glo|gal|bds` and `view_gps|glo|gal|bds`.

On exit it puts the mux back in its previous mode.

## perfd

The socket is `/tmp/perfd.sock`, mode 0600 (`--socket-mode 660 --socket-group dtt-ctl` on the camera), and follows the CONTRACTS local-service protocol. Its commands are listed in CONTRACTS "perfd socket". `perfd ctl COMMAND...` sends one and prints the reply line (exit 1 when perfd is not there or answers `ok: false`), e.g. `perfd ctl status` over SSH.

### On the camera: on demand

perfd is linked into `/usr/bin/dtt` (`/usr/bin/perfd` is a link to it), like every daemon. Nothing the camera needs to record depends on it, so it does not start at boot (docs/BOOT-TIERS.md). services.toml:

- camweb (`-perfd-on-demand`) asks the supervisor `start:perfd` when Performance is wanted and perfd's socket does not answer: an events connection with `?performance=1` (the app's Performance screen), a Performance request in the last minute, or perfd reporting an armed test or a lap session. Otherwise camweb drops its subscription.
- recorderd (recorder switch boots, `burnin_performance`) subscribes `live` for the performance card it burns into the front video, and only that: it never holds perfd or asks for it, so the card shows while something else keeps perfd running (recorderd/README.md "Burn-in").
- `perfd run --idle-exit-s 120` exits 0 once 120 s pass with no hold, no armed or running test and no lap session; `restart = "on-failure"` leaves it stopped until camweb or the shell asks again. A subscribed client alone does not keep it: the screen (shell) stays subscribed to perfd's feed for as long as it runs and reconnects every 2 s, so whoever shows Performance holds perfd instead (`hold camweb 30` or `hold shell 30`, renewed every 10 s), and perfd exits 120 s after the last hold ran out. A crash is restarted, at most 3 times in a row (`max_failures`).
- Not critical: a perfd failure never resets the board, and perfd never touches cardv itself (the GPS rate goes through the mux lease; a clip lock is a `mark` to stockbridge).
- `--sidecars off`: telemetry sidecars would need perfd running whenever cardv records, which is always on. They stay off until cardv's tolerance of `.tlm` folders has been checked on the camera and the owner wants that resident process; camweb then offers only `performance`, not `telemetry`.
- Root: `/dev/i2c-2` (read only) and `/mnt/mmc` (results). `/tmp/gps.sock` alone would not need it any more (`root:gps` 0660).
- With the recorder switch on recorderd (G6, `services-recorderd.toml`, made by `recorder-services`), perfd's service, camweb's flags and the `start:perfd` rule are the same; only `after` follows cardv's rename to recorderd (`post-build.sh` 4d checks both files). There is no cardv-wrapper there: recorderd runs the same mux (`perf::muxd`, `recorderd/src/hal/devices.rs` `start_gps_mux`) on the real `/dev/ttyS3`, with no pty, serves `/tmp/gps.sock` (`root:gps` 0660, the same `perf::muxd` code) and is itself a 10 Hz client of it. perfd connects to that socket as usual and leases up to 10 Hz (or `rate 20|25 gps`) the same way; when perfd leaves, the chip goes back to recorderd's 10 Hz, not 2 Hz. Socket clients are not decimated (only cardv's pty is), so while perfd holds `rate 20|25 gps` recorderd gets every line at that rate, GPS only; the high-rate set keeps the RMC, GGA and GSA it parses, but how its GPS log and burn-in take 20 to 25 Hz is part of V15. If recorderd's mux did not start (it logs `GPS mux on /dev/ttyS3 not started`), perfd has no GPS and its section says so; nothing else changes. perfd and recorderd both read the MC3413 read-only (`perf::accel::i2c::Chip`), and perfd's `mark` goes to recorderd's own `/tmp/recorderd.sock`. Not yet checked on the camera (RECORDERD-VALIDATION V15).

Which features would need it always on: telemetry sidecars (they cover a clip only while perfd runs) and clip locks for runs nobody watches. Timed runs, lap timing and live speed only need it while the app is on Performance or a test or lap session is armed, which keeps it running.

**Sensors only when wanted.** The GPS lease is 10 Hz only while one of these holds:
- a `hold <name> <s>` is live (camweb holds while a client watches, the shell while its Performance screen shows);
- a test is armed or running;
- a lap session is open.

Otherwise the chip stays at 2 Hz.

A lap session that nobody stops does not hold them for ever: 60 minutes without a crossing of the line, before the first one or since the last, end it. What was saved after its last lap stays exactly as it is, and `performance_result` is sent for it. Only when that save failed are the laps saved at the end, without what was driven after the last one.

**Accelerometer.** It is read at the chip's own output rate, 32 Hz with cardv's configuration, for as long as perfd runs (also in the 120 s before an idle exit). Each read is due one period after the last one was due, and the loop sleeps until then. Duplicate samples are skipped. perfd never writes a chip register: cardv's G-sensor owns them.

**No GPS.** After 2 s without a line from the mux the last fix no longer counts: the section shows no fix, an armed test waits for GPS, and a start line is refused with `no_fix`. A running test (which a 3 s gap ends) and a lap session are left alone.

**Heat.** perfd subscribes to powerd for `thermal`:
- From step 2, a watcher's hold no longer keeps the 10 Hz.
- From step 3, or with `shutdown_pending`, tests end, a lap session is saved and stopped, and new ones are refused with `heat`.

**Clip locks.** After a test, and after a new best lap, perfd sends `mark` to `/tmp/recorderd.sock`. In Phase 1 stockbridge answers it with cardv's `lock 1`. `--recorder-socket none` turns this off.

**Results.** Stored as `DTT/Performance/<id>.json` plus `<id>.rows.csv`, written atomically. Never under the 70mai folders.

**Settings.** Kept in `/data/perfd.json`, holding `gps_mode` (API.md §17.7) and `gps_rate_hz` (10, or 20/25 for the GPS-only high-rate profile: `gps rate N` on the socket; GPS only only while performance mode holds the chip). Above 10 Hz, the fusion weighs each GPS speed by √(0.1 s / interval), so a second of 20 Hz fixes counts like a second of 10 Hz ones: the chip may interpolate above 10 Hz, and its fixes would then not be independent.

## Fusion

A two-state Kalman filter fuses the GPS Doppler speed with the accelerometer's forward axis:
- **State.** Speed and accelerometer bias.
- **Predict.** At every accelerometer sample, with process noise 0.25 (m/s²)² for acceleration and 1e-4 for the bias.
- **Update.** Each GPS speed is applied at its own epoch: the filter rewinds to a 3 s history and replays it. σ = 0.08 m/s × max(HDOP, 1).
- **Output.** Speed, `g_long` and `g_lat` at the accelerometer's rate.
- **Uses.** Saved tests are re-timed on the fused trace (`timing: "fused"`). The telemetry sidecar gets `{"f":[…]}` lines.

It improves the timing of speed crossings between GPS fixes. That matters most at 2 Hz and through gear shifts. In the tests, a fused crossing landed within 0.03 s of the truth, where 2 Hz GPS alone was further off.

What it does **not** do, without a gyroscope:
- No better position, heading or lap-line crossings (laps use GPS positions).
- No road-grade compensation in the filter: a slope reads as a little acceleration until the GPS update corrects it. The grade of a saved test comes from GPS altitude instead (`grade`), and is reported, not applied.
- It assumes the camera is fixed in its mount. A large change of the gravity vector (about 5°) makes it learn the axis again, and fusion is off until it has.
- The output rate is the chip's ODR, 32 Hz, not the 100 Hz first asked for. Going faster would mean changing SRTFR, which belongs to cardv.
- ±2 g full scale: kerb strikes clip.

An accelerometer-triggered deceleration (`trigger: accel`) is not re-timed: its start is the trigger itself.

## Telemetry sidecars

The file is `<Category>/.tlm/<clip base>.jsonl` (API.md §8.7, `core::telemetry`).

**Writing.** perfd finds new clips by watching for new files. It writes a header with the camera clock's clip start (`created`, within about ±0.5 s), a 1 s lead-in from a ring buffer, one record per fix, marks, and fused lines.

**Locks and endings.**
- A lock (Normal → Event) moves the sidecar.
- A clip ends 5 s after its file stops growing.
- cardv's loop deletion does not know about sidecars, so perfd removes orphans: no recording left, older than 10 min.

**Camera check.** Whether cardv tolerates a `.tlm` folder inside its category folders still needs checking on the camera (cardv may scan those folders). If it doesn't, the folder moves under `DTT/`, and only `core::telemetry::sidecar_path` changes.

## GPS mux (D20)

The chip (`/dev/ttyS3`) has one reader, and cardv must keep getting NMEA for its GPS log and its burnt-in speed. `cardv-wrapper --gps-mux` (in every image's services.toml since 20 Dec 2026; `post-build.sh` checks the line) sets up the sharing before it starts cardv:
1. It renames the UART node to `/dev/dtt-gps-uart`.
2. It opens a raw pty and atomically symlinks `/dev/ttyS3` to the pty slave.
3. It serves `/tmp/gps.sock`.

Once running:
- cardv gets 2 Hz, decimated at the `.000`/`.500` epochs.
- cardv's own `$P…` commands pass to the chip, except `$PCAS00`, `$PCAS02` and `$PCAS04`.
- Every step rolls back on failure, so cardv keeps the real UART. The node is restored on exit.
- Line speed: the chip starts at 9600 baud after power-on, and cardv switches it to 115200 with `$PCAS01,5` soon after it starts. The mux opens the UART at 9600, forwards cardv's `$PCAS01` at the old speed, then follows it. If no line with a good checksum arrives for 3 s, it tries the other of 9600 and 115200. The first lab15 image opened the UART at 115200: the mux got no lines, cardv got no GPS, and the chip never got the 2 Hz rate.
- After a read of the chip the mux waits before the next, so a burst of sentences takes a few reads: 25 ms while nobody has a lease above 2 Hz (at 115200 baud at most 288 bytes, the tty keeps 4 KiB), 5 ms with one. Lines arrive later by at most that (`Mux::batch`).

**Clients.** Up to 8 at once on `/tmp/gps.sock` (root; 0660 group `gps` when `/etc/group` has it, as in the camera image, so speedcamd reads it as its own user; else 0600; CONTRACTS "GPS mux socket"). A `gps` member can also send `rate` and `mode` (volatile chip settings); speedcamd only subscribes. A
second always-on reader, such as the planned speed-camera alerts, connects the way perfd does:
- one long-lived connection, `subscribe`, then read every line as it comes; reconnect with a
  back-off when the socket is gone (cardv-wrapper restarted, or the mux fell back to giving
  cardv the UART) and expect the chip's rate to be whatever the leases say;
- a lease (`rate 2|5|10`) only for what it needs, on the same connection: leases are per
  connection, the highest wins, and when one goes the next highest takes over (2 Hz with none).
  Alerts at driving speed need 1–2 Hz, which cardv's own 2 Hz already gives, so no lease is
  needed; a `rate 5` would keep the chip at 5 Hz all drive long;
- never `mode` or `rate 20|25 gps`: the constellation mode and the high-rate profile are global
  and belong to perfd (§17.7);
- keep reading: a client whose unread output passes 64 KiB is dropped (the others and cardv
  never wait for it), so a busy service must read on its own thread;
- root, or a change to the socket's mode and owner (it is cardv-wrapper's, 0600 root today);
  give such a service its own group then rather than running it as root.
`many_clients_leases_and_a_stalled_reader` (muxd.rs) tests exactly this.

`perfd mux` runs a mux of its own on the plain UART, for checks while cardv is stopped (`perf/camera/high-rate-standalone.sh`). It refuses while another mux or any process has the GPS, moves the chip to 115200 baud and serves `/tmp/gps.sock`. At most `--seconds` (default 150) later, or on SIGTERM, it puts back 2 Hz, cardv's sentence set and the chip's constellation mode.

## Camera checks

Run on lab15b (bench, no fix): docs/research/a800s-firmware.md, "Performance mode: camera checks". lab16a (the first multi-call image), lab16a2 and lab17a ran `--gps-mux` too, with cardv recording, 0 restarts and no Oops. Results:
- the pty and cardv's GPS log work;
- 2 Hz by default and 10 Hz on a lease;
- the chip is an AT6558R;
- modes 3 and 7 work, and there is no Galileo.

Still open: everything that needs a fix.

The planned list:
- cardv on the pty;
- 10 Hz with a fix and the bytes per epoch;
- the GPS identity (`$PCAS06`, boot banner);
- the sustained MC3413 read rate next to `comGsnr`;
- whether cardv tolerates `.tlm` folders;
- the clip `lock 1` path through stockbridge;
- constellation modes 3 and 7.

A drive (owner) is needed for:
- real 0–100 and 100–0 runs against a reference;
- fused timing versus GPS timing;
- the constellation comparison log;
- the mounting calibration in a moving car.
