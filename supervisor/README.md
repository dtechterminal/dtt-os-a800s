# dtt-supervisor

Starts, watches and stops every DTT OS service on the camera (PLAN §9 Phase 1, S14). It has two binaries:

| Binary | What |
|---|---|
| `dtt-supervisor` | the service supervisor, plus `dtt-supervisor ctl OP [NAME]` (a socket client for scripts and inittab) |
| `cardv-wrapper` | runs the stock recorder (`cardv`) in Phase 1: vendor bring-up once per boot, ordered stop |

Nothing here has run on the camera (Phase 0 has not run). The tests start real processes on the host: `tests/runtime.rs` runs the real binaries with `sh` and `sleep`. `tests/core.rs` runs the state machine with fakes.

## Init: busybox init + Rust supervisor (decision)

**Decision: busybox `init` stays PID 1. `dtt-supervisor` is its single `::respawn:` entry.**

| | busybox init + dtt-supervisor | Rust PID 1 |
|---|---|---|
| What PID 1 must do | reap orphans, never exit, handle SIGTERM/SIGUSR2 reboot and poweroff, run `::shutdown:` | the same, written and tested by us. A panic or bug is a kernel panic, and with `panic=5` a reboot loop |
| If the supervisor crashes | init respawns it. Its services get SIGTERM from the kernel (`PR_SET_PDEATHSIG`), so the new supervisor starts them again without duplicates | the camera reboots |
| Serial console | `console::askfirst:-/bin/sh`, independent of our code | we would have to provide it |
| Shutdown, reboot | busybox `reboot`/`poweroff`, `::shutdown:` runs `dtt-supervisor ctl shutdown` then `sync` and `umount -a -r` | ours |
| Cost | busybox is already in the image (GPL-2.0, unmodified) | none extra, but more code on the critical path |

Busybox init is small, well known, and already handles the PID 1 edge cases. Everything specific to DTT OS (order, users, capabilities, restart policy, watchdog, health) lives in an ordinary process that can crash and come back. A Rust PID 1 can be reconsidered for Phase 5 (own kernel), when boot time matters more.

Boot order: `::sysinit:` mounts `/proc` and `/sys`, then runs `/etc/init.d/rcS` (tmpfs, mdev, the UBI volume `dtt` with `/data` and `/pkg`, the vendor image, sysctls). Then `::respawn:/usr/bin/dtt-supervisor --config /etc/dtt/services.toml`. A reboot is `kill(1, SIGTERM)`. busybox init then runs the `::shutdown:` lines (supervisor stops services in reverse order, sync, unmount read-only) and reboots.

## services.toml

The shipped file is `os/board/a800s/rootfs_overlay/etc/dtt/services.toml`. `tests/core.rs` parses it and checks that camweb, netd and updater are not root.

```toml
[supervisor]
socket = "/run/dtt/supervisor.sock"
socket_group = "dtt-ctl"          # mode 0660
watchdog = "/dev/watchdog"        # optional; PHASE0 whether it exists
watchdog_interval_s = 5
critical_down_reset_s = 300       # stop petting if a critical service is down this long
pkg_dir = "/pkg"                  # updater overrides: /pkg/<slot>/bin/<name>
oom_score_adj = -1000             # the supervisor's own, set at start ("OOM priorities")

[supervisor.control]              # who may change state (below)
camweb = ["reboot", "restart:cardv", "start:updater", "start:perfd"]

[supervisor.recorder]             # the recorder switch (below); read from --config's file only
file = "/data/recorder"           # `recorder=recorderd` selects `config`
config = "/etc/dtt/services-recorderd.toml"
attempts = "/data/recorder.attempts"
max_attempts = 2                  # boots in a row without recorderd recording, then cardv
service = "recorderd"             # its stable_s of running clears `attempts`
ready = "/tmp/recorderd_rec"      # optional: this file seen while it runs clears `attempts` too

[[service]]
name = "camweb"
exec = ["/usr/bin/camweb", "-data", "/data/camweb"]
user = "camweb"                   # default root; root may not take capabilities
group = "camweb"                  # default: the user's primary group
supplementary_groups = ["dtt-ctl", "media"]
capabilities = ["CAP_SYS_TIME"]   # ambient set; nothing else survives exec
after = ["cardv"]                 # first-start ordering ("Dependencies"); only earlier services
requires = []                     # hard: every (re)start waits until these run ("Dependencies")
critical = true                   # never given up on; counts for the watchdog
restart = "always"                # always | on-failure | never
oneshot = false                   # true: must exit 0 before dependants start
wait_for_file = "/tmp/cardv_rec"  # first start waits for this file ("Boot tiers")
wait_for_timeout_s = 20           # ...or this long after the supervisor started (0: no limit)
start_delay_s = 2                 # then this long; restarts and explicit starts do not wait
on_demand = false                 # true: only `ctl start`/`restart` start it ("Boot tiers")
boot_if_file = "/data/x/pending"  # on_demand only: also at boot if this file exists then
stop_signal = "SIGTERM"
stop_timeout_s = 10               # then SIGKILL to the process group
backoff_min_ms = 500              # doubles per quick failure, to backoff_max_ms
backoff_max_ms = 60000
stable_s = 30                     # running this long resets the backoff
max_failures = 10                 # non-critical services stop being restarted
pkg_override = true               # run /pkg/<slot>/bin/camweb if present
env = ["RUST_LOG=info"]           # environment is cleared except PATH
working_dir = "/"
nice = 0
oom_score_adj = 300               # -1000..1000, written at spawn; absent: 0 ("OOM priorities")
reboot_on_exit = false            # true: starts once per boot; an exit it did not ask for reboots
kill_group_on_exit = false        # true: its own exit also kills what is left of its process group
# oneshot only: run it again with `arg` when the kernel says so ("Driver restart")
restart_on_kernel = { all = ["MAX SDIO Error"], count = 1, within_s = 60, arg = "reload" }
```

## Behaviour

- **Start.** Services start in file order. The first start waits for the `after` list and the gate (`wait_for_file`, `start_delay_s`); every start waits for `requires` ("Dependencies", "Boot tiers"). `on_demand` services start only when asked for. A failed spawn counts as a failure.
- **Restart.** Exits are restarted per `restart`, with exponential backoff. After `max_failures` quick failures a non-critical service is marked `failed`. A critical service keeps being retried at `backoff_max_ms`.
- **Children left behind.** A stop signals the whole process group. A service that dies on its own leaves its children running, reparented to the supervisor; with `kill_group_on_exit` they get SIGKILL before it is started again. Only netd has it: a new netd does not know the old hostapd, udhcpd and wpa_supplicant and would start a second set on the same interface. Never cardv or recorderd: their group holds what the vendor bring-up started, which runs once per boot.
- **Watchdog.** The supervisor writes to the watchdog every `watchdog_interval_s`. It stops when a critical service has been down for `critical_down_reset_s`, and the hardware then resets the camera. A service is down from the moment it is due to start (its `after` list up and its gate open) until it runs, and from any exit or stop until it runs again. While it waits for its `after` list, its first-start gate or a `start` request it is not down: a delayed Wi-Fi service never counts, and neither does a critical service whose non-critical dependency gave up (netd when the Wi-Fi driver fails), because a reset would cut the recording for the sake of Wi-Fi. If the device is missing, it runs without one and says so on the console. The magic close `V` is never written, so the watchdog stays armed while the supervisor is restarted.
- **Shutdown** (SIGTERM, or `ctl shutdown`). The supervisor stops services one by one in reverse file order: `stop_signal` to the process group, then SIGKILL after `stop_timeout_s`. It answers `ctl shutdown` when all are stopped, then exits 0. busybox init does not respawn during shutdown.
- **Child setup** (in the forked child, before `exec`). This order is required on Linux 4.9: `setsid`; drop every capability not listed from the bounding set; `PR_SET_KEEPCAPS`; `setgroups`, `setresgid`, `setresuid`; `capset` (permitted = inheritable = effective = listed); raise the listed caps to the ambient set; `PR_SET_NO_NEW_PRIVS`; `PR_SET_PDEATHSIG` = SIGTERM. Ambient capabilities exist since 4.3. stdin is `/dev/null`; stdout and stderr are the supervisor's (the console).
- **Slot.** `dtt.slot=` from `/proc/cmdline` picks `/pkg/<slot>/bin` overrides. A slot update therefore never runs binaries left over from the other slot.

- **Driver restart** (`restart_on_kernel`, wifi-driver). The log store's reader sees every kernel message of level warning or worse; `count` of them within `within_s` that have all the words of `all` mean the driver this oneshot loaded has died, and it runs again with `arg` appended (also when that run fails and is retried). At once the first time, then at most after 1, 2, 4 … 60 minutes; an hour without trouble starts over. The trouble is remembered over the wait, because the Wi-Fi driver says only once or twice that it has given the chip up (docs/CAMERA-ISSUES.md A61). Messages while the oneshot runs and for 2 s after are the old driver's and do not count. `dtt-wifi-driver reload` stops netd, unloads the driver, cuts the chip's power for 3 s, loads it and starts netd, whatever came of it. It never reboots the camera: Wi-Fi is not worth a gap in the recording. Needs `[supervisor.log] kmsg`.
- **Once per boot** (`reboot_on_exit`, recorderd). The service starts once; `start` and `restart` requests are refused ("starts once per boot"), and any exit the supervisor did not ask for, exit 0 included, makes it reboot the camera cleanly (as `ctl reboot`). A stop the supervisor asked for (`ctl stop`, shutdown) does not. Needs `restart = "never"`, and no `oneshot` or `on_demand`. Why: a second MI start in one boot is not known to be safe (docs/CAMERA-ISSUES.md R5, R8), and the camera must record.

## OOM priorities

Linux has 118.9 MiB beside the media heap (docs/BOOT-TIERS.md), so when memory runs out the kernel's OOM killer picks a process by its badness, which `/proc/<pid>/oom_score_adj` (-1000 to 1000) shifts. -1000 means never.

- `[supervisor] oom_score_adj`: the supervisor writes its own at start. -1000 in the shipped file: without the supervisor nothing restarts the recorder.
- `[[service]] oom_score_adj`: written in the child after fork, before the privilege drop (lowering it needs CAP_SYS_RESOURCE, which root has there), and inherited by everything the service starts. It is always written: a service without the field gets 0, the kernel default, not the supervisor's -1000. A failed write (no `/proc`) does not stop the service from starting.
- Shipped values: -1000 for cardv (cardv-wrapper, its bring-up, cardv) and powerd (heat power-off, PMU watchdog feed); 300 camweb, 400 the updater (A/B: a kill mid-install leaves the running slot as it was), 500 perfd, so the services the supervisor can restart or start again on request go first; the rest 0. In the recorder switch file `recorder-services` writes the recorderd block itself, so recorderd's -1000 has to be added there.
- Tests: `tests/oom.rs` (parsing, range, shipped values, formatting), `tests/runtime.rs` `oom_score_adj_is_written_at_spawn` (Linux).

## Recorder switch

Our recorder, recorderd, records unless something says otherwise. Which recorder runs is chosen once, when the supervisor starts (docs/RECORDERD-VALIDATION.md G6; `src/recorder.rs`, `tests/recorder.rs`). The file named by `--config` (`/etc/dtt/services.toml`, cardv) may name a second file in `[supervisor.recorder]`: `/etc/dtt/services-recorderd.toml`, the same services with recorderd in place of cardv. The image makes it at build time with `os/board/a800s/recorder-services` (os/README.md "Recorder switch").

| `/data/recorder` | `/data/recorder.attempts` | This boot |
|---|---|---|
| `recorder=` anything but `recorderd` (`recorder=cardv`) | (not read) | cardv |
| absent, no `recorder=` in it, or `recorder=recorderd` | absent, below `max_attempts`, or counted by an image of another version | recorderd; the count goes up by one before any service starts (written through a synced temporary file) |
| the same | `max_attempts` or more, or not a number | cardv, with a console line saying why |

The first two rows are for `by_default = true`, which the image has. Without it only `recorder=recorderd` means recorderd.

- **Recording clears the count.** The supervisor removes the attempts file (and syncs the directory) as soon as the `service` is running and its `ready` file exists (`/tmp/recorderd_rec`, written by `recorderd run --ready-file` when its first clip opens, about 13 s after boot, or, without a card or with recording off, once frames have come for 5 s; tmpfs, so it is new every boot), or once the service has run for its `stable_s` (120 s in the generated file), whichever is first. So a power cut after recording started (engine start, unplugging: two such boots sent the car's camera to cardv on 20 Dec) is not a failure.
- **What counts.** A boot counts when recorderd crashes, hangs the board or loses power before it records; and when it exits on its own after recording but before its `stable_s` (a crash; `reboot_on_exit` reboots the camera): the supervisor writes this boot's count back before it asks init to reboot, so a crash loop after recording starts also ends on cardv after two boots. An exit during a shutdown (powerd's ignition-off or power-loss shutdown, `ctl shutdown`) does not count. A recorderd that settles and fails later is tried again at the next boot. After `max_attempts` boots in a row that count, cardv records until an image of another version is installed or someone removes `/data/recorder.attempts`: the file has the number and the version in `/etc/dtt/release.json` (`image`), and a count with another version, or none, is over. Lab images all have the same version, so there the file has to go by hand.
- **Anything unexpected means cardv:** the second file missing or invalid, its `service` missing, or the count not writable (without the count a crash loop would never end). A camera whose /data is not mounted (`mount`) records with cardv: the count would be in RAM.
- `ctl` needs only the socket, which both files name, so `inittab`'s `ctl shutdown` works with either.
- The switch file also carries recorderd's `sd=` (where it records; `dtt-recorderd`). Nothing writes the file yet: the lab sets it over SSH, and the app has no switch between the recorders.

## Dependencies

Two kinds, both naming earlier services only (no cycles):

| | `after` (first-start ordering) | `requires` (requires running) |
|---|---|---|
| First start | waits until each has come up once this boot: started (a oneshot: finished with 0) | waits until each is up now: running (a oneshot: done) |
| Restarts after an exit | not held back | held back while one is not up |
| `start`/`restart` request | not held back (an explicit start means now) | held back |
| Never comes up | the wait ends at the service's `wait_for_timeout_s` (if set), with a console line | waits |
| The dependency stops later | no effect | no effect on the running service (no cascade), only on its next start |

`after` keeps the boot quiet and ordered; it never ties a running service to another's state. Phone access and updates are the recovery path when the recorder is down, so camweb, netd and the updater run, restart and can be started with cardv stopped. `requires` is for a service that cannot work without the other: in the shipped file only `stockbridge`, whose feeds are cardv's files and FIFO.

`ctl status` says what a waiting service waits for: `"waiting_on": ["cardv"]` (services, either kind), else `"waiting_for": "/tmp/cardv_rec"` (its readiness file).

## Boot tiers

Only what the camera needs to record starts at boot (the owner, 19 Dec 2026: "why run stuff that is not needed for the camera to function during boot?"). Savings, the Wi-Fi idle-off design and the media heap note: [docs/BOOT-TIERS.md](../docs/BOOT-TIERS.md). The shipped `services.toml`:

| Tier | Services | How |
|---|---|---|
| At boot | `powerd`, `cardv` (later `recorderd`) | no `after`, no gate: nothing the recorder needs waits on Wi-Fi |
| Once recording | `stockbridge`, `ui` | stockbridge `requires = ["cardv"]`; ui `after = ["cardv"]`, and `dtt-ui` itself waits for `/tmp/cardv_rec` plus 2 s before it draws (CAMERA-ISSUES S7) |
| Delayed | `wifi-driver` → `netd` (hostapd, udhcpd), `camweb` | `wait_for_file = "/tmp/cardv_rec"`, `start_delay_s = 2`, `wait_for_timeout_s = 20` |
| On demand | `perfd` | `on_demand`; camweb's rule `start:perfd` when the app opens Performance; `run --idle-exit-s 120` and `restart = "on-failure"`; not critical, `max_failures = 3` |
| On demand | `updater` | `on_demand`; camweb's rule `start:updater`; `boot_if_file = "/data/updater/pending"` for a trial boot, which then waits like camweb (after camweb, `/tmp/cardv_rec` + 2 s, 20 s at most); `serve --idle-exit-s 120` and `restart = "on-failure"` |
| On demand | `mapstore` | `on_demand`; camweb's rule `start:mapstore` when a phone sends or removes a map pack; `--idle-exit-s 120` and `restart = "on-failure"`; not critical, `max_failures = 3` |
| Once per boot | `rearfix` | `oneshot`, `restart = "never"`, `--once`, gate `/tmp/cardv_rec` + 120 s (60 s timeout), `nice = 19` |
| Inside netd | wpa_supplicant, udhcpc | only while a home network is configured (netd/README.md) |

**First-start gate.** A service with `wait_for_file` is not started before that file exists, polled every 200 ms (`GATE_POLL_MS`), or before `wait_for_timeout_s` after the supervisor started, when it starts anyway and says so on the console (0: no limit). Then `start_delay_s` from the moment its dependencies were up and the file there. The same timeout also ends the wait for `after` services that never came up. The gate applies once per boot: restarts after an exit, and `start` or `restart` requests, do not wait for it. `/tmp/cardv_rec` is the stock recorder's "recording started" file (the stock `demo.sh` started the Wi-Fi driver after it, with its `wait_rec.sh`); `recorderd` will provide its own equivalent at the Phase 2 cutover.

Delay chosen without a camera measurement (no camera access for this change): in the lab10 boot log, cardv's first clip starts about 8 s after power-on and the hotspot was up at about 13 s with Wi-Fi started in parallel. With the gate, the driver loads at about 10 s and the hotspot should be up at about 16 s. 2 s is the stock firmware's own settle time after `/tmp/cardv_rec` (its UI rule, S7). Measure on the next lab boot: `/tmp/cardv_rec` mtime, `wlan0 is there`, netd's first `hotspot` line; shorten to 0–1 s if the first clip shows no stall with Wi-Fi beside it.

**On demand.** An `on_demand` service is `stopped` at boot (`ctl status` adds `"on_demand": true`) unless `boot_if_file` exists when the supervisor starts. `start` (or `restart`) from a permitted caller starts it at once (only `requires` holds it). A `boot_if_file` start goes through its `after` ordering and gate like a first start. With `restart = "on-failure"` an exit 0 leaves it `stopped` until it is asked for again. It may not be `critical`, may have a gate only with `boot_if_file`, and no other service may name it in `after` or `requires` (it might never start). Config errors say so.

## Logs

`[supervisor.log]` (src/journal.rs) keeps what the services print, so a problem can be read
after the fact from the phone (`GET /api/v1/diagnostics`, docs/API.md §19) or from the card,
without a UART. docs/DIAGNOSTICS.md describes the whole report.

- **Sources.** Each service start gets its own pseudo-terminal for stdout and stderr (raw mode;
  a pty and not a pipe, so cardv and other glibc programs stay line-buffered and lose nothing
  when they crash; a pipe if no pty can be had). Children the service starts (hostapd under
  netd) inherit it and are logged under the service's name. The supervisor's own stdout and
  stderr go through a pipe (tag `supervisor`), and `/dev/kmsg` records of level warning or worse
  (tag `kernel`, with the kernel's timestamp). Lines: `<uptime s> <source>: <text>`, at most
  1,000 bytes, control characters and colour codes removed. Every 10 minutes a `log: wall clock`
  line places the uptimes in time.
- **Never blocking.** A reader thread only reads and appends to a 256 KiB buffer in memory
  (the oldest lines go when it is full; counted). Each source has a budget of 2,000 lines in a
  burst and 20 a second after that; beyond it lines are dropped and the count is logged. A writer
  thread does all file work every 2 s, so a slow or dying card can only lose lines, never stall a
  service's writes (and so never cardv or recorderd). The console copy (`console = "stderr"`, the
  console in a release image and dtt-sdlog's pty in a debug one) is non-blocking too.
- **Redaction before writing.** The writer runs every line through `dtt_core::redact` with the
  secrets it learns once a minute from `secret_files` (netd's state, hostapd's and
  wpa_supplicant's configurations, the lab's wifi.conf): passphrases and network names are
  replaced wherever they appear, and GPS positions, MAC addresses beyond the OUI, e-mail
  addresses and the rest of the rules (docs/DIAGNOSTICS.md) never reach a file. netd owns some
  of those files, so only regular files of at most 64 KiB are read (`dtt_core::clock::read_small`):
  a FIFO or a link there cannot stop the log writer.
- **Where.** The current boot in RAM, `/run/dtt/log/current.log` (tmpfs, at most 512 KiB: the
  older half goes when it is full) and `state.json` (the boot number and kernel sequence, so a
  supervisor restarted by init in the same boot carries on). The last 8 boots in the first
  available store: the card (`/mnt/mmc/.dtt-logs`, only while `/mnt/mmc` is mounted
  read-write), else after `fallback_after_s` (120 s: the card is mounted by the recorder's
  bring-up) or a write error, `/data/logs`. Files `boot-NNNNN-PP.log`, each part a quarter of
  `boot_kb` and starting with a `# dtt-log boot … boot_id … release …` header; per boot the first
  part and the newest three stay. A new boot removes the oldest boots beyond `keep_boots` or
  beyond `total_kb`. Directories 0750 and files 0640, group `dtt-ctl` (camweb reads them).
- **Write budget** (`hour_kb`, a token bucket that starts full; what does not fit waits in RAM up
  to `boot_kb`). Card: 1 MiB an hour at most, one append + `fdatasync` every 30 s (120 a
  hour), within 10 s of a failure. /data (UBI on NAND): 128 KiB an hour at most, every 5 minutes
  (12 a hour), within 60 s of a failure. A regular write in the second after a failure does
  not count as the failure's: the service's last lines may only come after it. Files are opened, appended, synced and closed each time:
  an open file would keep cardv from unmounting the card (format, `Card_Other_Files`). The card
  store holds at most 4 MB, far below the ~500 MB of other files cardv tolerates.
- **Shutdown** (`ctl shutdown`/`reboot`, SIGTERM from init): after the last service stopped the
  writer stores the rest (64 KiB beyond the budget, at most 5 s), then the supervisor exits. A
  power cut loses at most the last 30 s (card) or 5 minutes (/data); a crash is stored sooner.
- **Versions.** At start the writer puts `/run/dtt/log/versions.json`: the release and the
  U-Boot variables `PackTime` and `dtt_*` read through `fw_env` (only those; the supervisor runs
  as root, camweb does not), for the diagnostics bundle.
- Without `[supervisor.log]` services write to the supervisor's stdout and stderr, as before.

## Control socket

`/run/dtt/supervisor.sock`, mode 0660, group `dtt-ctl`. One JSON request per line, one reply line.
The supervisor answers in its main loop, so a request has 1 s in all to arrive (then the connection is dropped), and the loop takes one client a turn: exits, restarts and the watchdog have theirs between two slow clients.

```
{"op":"status"}                      → {"ok":true,"slot":"a","shutting_down":false,"watchdog_ok":true,
                                        "services":[{"name":"camweb","state":"running","pid":312,"restarts":0,
                                        "failures":0,"uptime_s":41,"critical":true}, ...]}
{"op":"restart","name":"camweb"}     → {"ok":true}
{"op":"start"|"stop","name":"..."}   → {"ok":true}
{"op":"stop","name":"cardv","reason":"recorderd bench run"} → {"ok":true}
{"op":"reboot"}                      → {"ok":true}      (then a clean shutdown and reboot)
{"op":"shutdown"}                    → {"ok":true,"stopped":true}  (when everything has stopped)
error                                → {"ok":false,"error":"not permitted" | "unknown service" | "bad request" | ...}
```

**Stop requests.** While a service stopped by `stop` is `stopping` or `stopped`, `status` adds
`"stop_request": {"since_s": 45, "reason": "..."}` (`reason` null when none was given; at most
80 characters kept). `start` and `restart` clear it. `dtt-supervisor ctl stop NAME [REASON...]`
sends the reason. The shell reads it: cardv stopped for a test shows the "Test running ·
Recording paused" card (shell/README.md "Test running and switch boots").

**Who may do what (S14).** The caller is identified by `SO_PEERCRED`.

- Root, and the supervisor's own user, may do everything.
- Any other user may call `status`. Everything else needs a rule in `[supervisor.control]`: `op` (any service) or `op:service`.
- Shipped rules:
  - camweb: `reboot` (`POST /api/v1/actions/reboot`), `restart:cardv` (settings whose `apply` is `restart`), `start:updater` (the updater runs on demand: camweb starts it before it talks to the updater socket) and `start:perfd` (Performance, on demand the same way).
  - updater: `restart:camweb`, `restart:netd` and `reboot`.
  - netd: nothing; it is not in `dtt-ctl`, so it cannot open the socket.

## Users and capabilities (S14)

| Service | User | Capabilities | Groups | Why |
|---|---|---|---|---|
| `cardv` (stock recorder, via cardv-wrapper) | **root** | all | — | The vendor bring-up `insmod`s the SigmaStar modules, creates `/dev/mi_*` nodes and writes sysfs. cardv opens root-only `/dev/mi*` and mounts the SD card. Vendor binary, cannot be changed. Gone in Phase 2 (`recorderd`) |
| `powerd` (`shell powerd`) | **root** | all | — | Writes the IP6303 `SWWDOG` attribute and powers the camera off on heat (powerd/README.md "Phase 1 on the camera"). Critical |
| `stockbridge` (`shell stockbridge`) | **root** | all | — | Reads cardv's root-owned files and nvconf store for the screen UI |
| `ui` (`dtt-ui`, the DTT OS shell) | **root** | all | — | Draws on `/dev/fb0` and sends `disp start` to cardv's FIFO. The stock UI (zkgui) is not in the vendor image any more |
| `wifi-driver` (oneshot, delayed tier) | **root** | all | — | `insmod` of the vendor Wi-Fi module, once cardv records; again when the driver died ("Driver restart") |
| `netd` | netd (1002) | `CAP_NET_ADMIN`, `CAP_NET_RAW`, `CAP_NET_BIND_SERVICE` | none | Interfaces, addresses, routes, nl80211; DHCP raw sockets and port 67. hostapd and wpa_supplicant run as its children and inherit only these. They parse radio frames from anyone in range, so never dtt-ctl: that group may stop recording and format the card through recorderd's socket |
| `camweb` | camweb (1001) | `CAP_SYS_TIME` | dtt-ctl, media, dtt-update, cardv-ctl, netd-ctl | `PUT /api/v1/time` sets the clock (UTC) and, when it was far off, the RTC (`/dev/rtc0`, group camweb by mdev.conf). Port 8080 needs nothing. recorderd (root) sets the clock from GPS (CONTRACTS "Camera clock") |
| `perfd` (on demand) | **root** | all | — | Reads the MC3413 on `/dev/i2c-2` (read only, root-only node), connects to the GPS mux `/tmp/gps.sock` (`root:gps` 0660), writes results to `/mnt/mmc/DTT/Performance` (cardv's vfat mount, root-only writes). Not critical: a failure never resets the board. Not running unless camweb started it |
| `updater` (on demand) | updater (1003) | none | dtt-ctl, mtdw, media, dtt-update | Writes only the slot partitions and ENV (`/dev/mtdN` group `mtdw`, set by `dtt-updater mtd-perms`). Not running unless camweb started it or a trial boot waits for confirmation |
| `rearfix` (oneshot, once per boot) | sdfix (1004) | `CAP_DAC_OVERRIDE`, `CAP_FOWNER` | media | `camweb rearfix --once`: hides the stock rear clip's disabled track on the card (CAMERA-ISSUES R3), one pass 120 s after recording starts, then exits. The stock recorder mounts the card root-only, so writing those files needs DAC override, and putting their modified time back needs FOWNER. No network. Gone with `recorderd` |
| `mapstore` (on demand) | sdfix (1004), group dtt-ctl | `CAP_DAC_OVERRIDE` | media | `camweb mapstore`: the one writer of `/mnt/mmc/.dtt-maps` (map packs, API.md §20). camweb checks a pack and cannot write the card; this writes, names and removes files in that folder only, over `/run/dtt/mapstore.sock` (0660 dtt-ctl). No network. Started by camweb's rule `start:mapstore`, exits after 120 s idle |
| `speedcamd` | speedcam (1005) | none | gps, cardv-ctl, dtt-audio | Speed-camera alerts (speedcam/README.md): reads the GPS mux (`root:gps` 0660, perf::muxd), `/data/speedcams` (`camweb:speedcam` 2750, read only), plays through cardv's FIFO and reads its settings store (`cardv-ctl`, cardv-wrapper's `--share`) or, in recorder switch boots, recorderd's audio socket (`dtt-audio`, proposed for G3). Not critical |
| `dtt-supervisor` | root | all | — | PID 1's child; sets up the other services, writes the watchdog, signals init |

Root in Phase 1 is limited to the vendor stack (cardv, module loading) and the Phase 1 screen and power services that stand in for the stock UI (powerd, stockbridge, ui). Those processes have no network listener of their own. Each one is a Phase 2 or Phase 3 replacement target. PHASE0: whether the stock `cardv` still opens network ports (RTSP on 554) when started with `-o -N 1`. If it does, those ports must be firewalled to loopback until `recorderd`.

## cardv-wrapper

```
cardv-wrapper [--bringup SCRIPT] [--marker FILE] [--fifo PATH --stop-cmd TEXT] [--grace-s N] -- CARDV ARGS...
```

1. Runs the vendor bring-up script once per boot (`--marker`, default `/run/dtt/vendor-bringup.done`). The script is generated from the owner's firmware when the vendor image is built. It is not in this repository.
2. Starts cardv in its own process group, with `PR_SET_PDEATHSIG`.
3. On SIGTERM: writes the FIFO stop command (if given), waits `--grace-s`, sends SIGTERM to the group, waits 3 s, then SIGKILL. A recording is closed rather than cut.
4. Exits with cardv's status, so the supervisor applies its restart policy.

PHASE0: the stock FIFO (`/tmp/cardv_fifo`, CONTRACTS) stop command, and how long cardv takes to close a clip.

## Checks

```sh
cargo test -p dtt-supervisor                 # state machine (fakes), real processes, scripts
cargo clippy -p dtt-supervisor --all-targets -- -D warnings
cargo build --release --target armv7-unknown-linux-musleabihf -p dtt-supervisor
```
