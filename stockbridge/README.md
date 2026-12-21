# stockbridge

**Phase 1 only.** Serves the local feeds that `shell` reads (recorderd and the proposed netd feed;
docs/CONTRACTS.md "Local services") from what the camera has while the stock recorder `cardv`
still records. It goes away when recorderd binds the same socket; shell does not change. The
powerd feed comes from powerd itself (below). Why a separate adapter and not Phase 1 code in shell: shell/README.md "Phase 1 data
path".

On the camera it is linked into the shell binary (slot size) and runs as its own supervisor
service, `stockbridge` (lab images only, os/README.md "Debug image: lab access"):

```
shell stockbridge                          # the service
shell stockbridge query /tmp/powerd.sock status   # any local feed, also powerd's
```

On a host: `cargo run -p stockbridge -- --root <fake tree>`; `cargo test -p stockbridge`.

## Options

| Option | Default | |
|---|---|---|
| `--root DIR` | `/` | camera file system (a fake tree in tests) |
| `--recorderd SOCK` | `/tmp/recorderd.sock` | recorderd feed served |
| `--netd-feed SOCK` | `/tmp/netd.sock` | netd feed served (`wifi`) |
| `--netd SOCK` | `/run/netd/netd.sock` | netd's own socket, read with `status` and `hotspot` |
| `--nvconf PATH` | `/customer/wifi/nvconf` | only to change the microphone setting |
| `--iw PATH` | `/usr/sbin/iw` (ours) | station count while the hotspot is up |

## Sources

Each section and command, with the camera evidence, is in shell/README.md "Phase 1 data path".
In short: `/tmp/rec_status` and its mtime (`since` moves with the clock when a phone sets a clock
that was off; the clock holds UTC), the nvconf store `/tmp/cgi_config.bin` (the live copy;
`/config/cgi_config.bin` is the persisted one and is read only when the live one is missing),
`/proc/mounts` and statvfs of `/mnt/mmc`, the newest `/mnt/mmc/GPSData*.txt`, the IP6303
`SDINSERT` flag, and netd `status`. Values a source does not give
are left out, never defaulted. Events: `clip_saved` for a new `Photo/Front` file or `Event/Front`
clip; `moment_marked` instead when the `Event/Front` clip comes within 90 s of a `mark`.

Commands go to cardv's FIFO `/tmp/cardv_fifo`: `photo` → `capture`, `mark` → `lock 1`,
`mic on|off` → nvconf `Camera.Menu.ApkGetMic` then `audiorec 0|1`, and the shell's view switch
`video front|rear|front+rear|front+rear-high` → `disp switch 0|1|2|2` (the stock UI's command;
sent only when the camera changes, since each one restarts cardv's preview; `video off` and
`video sleep` answer ok and send nothing, the shell's opaque views cover the picture). With no rear signal cardv keeps
the front (bench); the rear and both-camera indices are checked in the car with the rear camera.
Everything recorderd has that cardv cannot do answers `unsupported`.

## powerd

The powerd feed (`thermal`, `power`), the IP6303 watchdog feed and the heat power-off used to be
here (`--system-jobs`, while shell replaced the stock UI in lab images). They are powerd's own
now: powerd runs in every image from the same binary (`shell powerd`, powerd/README.md "Phase 1
on the camera"), and binds `/tmp/powerd.sock` itself.
