# stockbridge

**Phase 1 only.** Serves the local feeds that `shell` reads (recorderd, powerd and the proposed
netd feed; docs/CONTRACTS.md "Local services") from what the camera has while the stock recorder
`cardv` still records. It goes away when recorderd and powerd bind the same sockets; shell does
not change. Why a separate adapter and not Phase 1 code in shell: shell/README.md "Phase 1 data
path".

On the camera it is linked into the shell binary (slot size) and runs as its own supervisor
service, `stockbridge` (lab images only, os/README.md "Debug image: lab access"):

```
shell stockbridge [--system-jobs]          # the service (dtt-lab-ui bridge)
shell stockbridge query /tmp/powerd.sock status
```

On a host: `cargo run -p stockbridge -- --root <fake tree>`; `cargo test -p stockbridge`.

## Options

| Option | Default | |
|---|---|---|
| `--root DIR` | `/` | camera file system (a fake tree in tests) |
| `--recorderd SOCK` | `/tmp/recorderd.sock` | recorderd feed served |
| `--powerd SOCK` | `/tmp/powerd.sock` | powerd feed served |
| `--netd-feed SOCK` | `/tmp/netd.sock` | netd feed served (`wifi`) |
| `--netd SOCK` | `/run/netd/netd.sock` | netd's own socket, read with `status` and `hotspot` |
| `--nvconf PATH` | `/customer/wifi/nvconf` | only to change the microphone setting |
| `--iw PATH` | `/customer/wifi/iw` | station count while the hotspot is up |
| `--system-jobs` | off | the stock UI's two system jobs (below) |
| `--pmu-feed VALUE` | `87654321` | value written to the IP6303 `SWWDOG` |

## Sources

Each section and command, with the camera evidence, is in shell/README.md "Phase 1 data path".
In short: `/tmp/rec_status` and its mtime (`since` moves with the clock when camweb sets it to the
phone's local time), the nvconf store `/tmp/cgi_config.bin` (the live copy;
`/config/cgi_config.bin` is the persisted one and is read only when the live one is missing),
`/proc/mounts` and statvfs of `/mnt/mmc`, the newest `/mnt/mmc/GPSData*.txt`, the IP6303 sysfs
and the battery driver's `capacity`, `TEMP_R`, and netd `status`. Values a source does not give
are left out, never defaulted. Events: `clip_saved` for a new `Photo/Front` file or `Event/Front`
clip; `moment_marked` instead when the `Event/Front` clip comes within 90 s of a `mark`.

Commands go to cardv's FIFO `/tmp/cardv_fifo`: `photo` → `capture`, `mark` → `lock 1`,
`mic on|off` → nvconf `Camera.Menu.ApkGetMic` then `audiorec 0|1`. Everything recorderd or powerd
has that cardv cannot do answers `unsupported`.

## System jobs (`--system-jobs`)

Only when shell, not the stock UI, is the screen UI (`/data/lab-ui` says `shell`):

- writes `87654321` to the IP6303 `SWWDOG` every 5 s (dmesg: `swdog feed!!`); without it the
  PMU resets the camera;
- the stock overheat power-off through powerd's `heat` logic: NTC above 84 °C for more than 10
  checks → `thermal.actions` `["shutdown_pending"]` and `power.shutdown_in_s`, then after 5 s
  `sync` and power off through init (`kill -USR2 1`).

Verified on the camera (19 Dec 2026): stock UI stopped, 20 feeds in 100 s, no reset
(docs/CAMERA-ISSUES.md). The heat path is tested on the host only.
