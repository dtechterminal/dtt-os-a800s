# Boot tiers, RAM and CPU (Phase 1)

What starts when on the A800S, what it costs, and the next steps that need the owner. The mechanism is in supervisor/README.md "Boot tiers". The numbers come from the lab15b snapshot (19 Dec 2026, recording, uptime 477 s; PSS in kB, CPU over 5 s; kept outside the repo under `~/a800s-dtt-build/lab/mem-snapshot/`). Linux sees 118.9 MiB (MemAvailable 75 MiB). The user processes add up to 26.8 MiB PSS.

## What starts when

| Service | Before | Now |
|---|---|---|
| powerd | boot | boot |
| cardv (cardv-wrapper) | boot | boot (no `after`, no gate: recording never waits on Wi-Fi) |
| stockbridge, ui (`shell run --camweb-ctl …`) | after cardv; ui draws at `/tmp/cardv_rec` + 2 s | unchanged |
| wifi-driver → netd (hostapd, udhcpd) | boot, in parallel with cardv's start | `/tmp/cardv_rec` + 2 s, or 20 s after the supervisor started without it |
| camweb | after cardv starts | `/tmp/cardv_rec` + 2 s, or 20 s |
| wpa_supplicant, udhcpc | only with a home network (netd) | unchanged (already on demand) |
| updater | boot, always running | on demand: `start:updater` from camweb, or at boot while `/data/updater/pending` marks a trial; exits after 120 s idle |
| GPS mux (thread of cardv-wrapper) | not present | boot, with cardv: it must own `/dev/ttyS3` before cardv opens it, so it cannot wait; a pty and a 2 Hz copy for cardv, `/tmp/gps.sock` for perfd |
| perfd (Performance) | not present | on demand: `start:perfd` from camweb when the app opens Performance or calls its API, or from the shell when the screen opens Timing; exits after 120 s with no hold, test or lap session (a plain subscriber such as the shell's feed does not keep it). Never at boot, never critical. Telemetry sidecars are off: they would need perfd running whenever cardv records (always on), which waits for the `.tlm` folder check on the camera and the owner |
| rearfix | boot, scans the card every 60 s for the whole drive | once per boot, 120 s after recording starts, nice 19, then exits |
| speedcamd (speed-camera alerts) | – (new) | `/tmp/cardv_rec` + 5 s, or 20 s (always 20 s in recorder switch boots); user speedcam, not critical, nice 5; holds no GPS connection and no voice pack without a list or with alerts off, and sleeps in `poll` (wakes every 5 s for its files) (speedcam/README.md) |
| dropbear, dtt-sdlog | lab images only | unchanged |

Hotspot timing (estimate, to be measured on the next lab boot): the lab10 log has the first clip at about 8 s after power-on and the hotspot at about 13 s, because Wi-Fi came up in parallel with cardv. With the gate, the driver loads at about 10 s and the hotspot should be up at about 16 s, so roughly 3 s later. Phones and Android Auto connect right after the car starts, so the delay is kept at 2 s, the stock firmware's own settle time after `/tmp/cardv_rec`. If the first clip shows no stall with Wi-Fi beside it, lower it to 0–1 s.

## Expected savings

hostapd and wpa_supplicant are now built with their internal crypto instead of OpenSSL: about 1.6 MB RSS each, against 5,480 and 5,548 kB RSS (3,458 and 3,526 kB PSS) in the lab15b snapshot. Their rows below use that RSS, which is an upper bound for their PSS; the other figures are lab15b PSS.

| Change | RAM | CPU | When |
|---|---|---|---|
| updater on demand | 820 kB PSS | ~0 at steady state (0 ticks in the 5 s sample) | every boot without an update in progress |
| rearfix once per boot | 864 kB PSS after its pass | its per-minute scan of every rear folder (directory reads and `stat`s, a burst every 60 s that the 5 s sample missed) for the whole drive | every boot |
| wpa_supplicant + udhcpc only with a home network | about 1,600 kB RSS + 157 kB PSS, about 1.7 MiB (was 3,526 + 157 = 3,683 kB PSS with OpenSSL) | 0.2% of a core or less | cameras without home Wi-Fi. Already netd's behaviour: the lab camera runs them only because the lab image joins the lab access point (`debug-wifi`) |
| Wi-Fi and camweb delayed | none at steady state (they run seconds later) | moves the driver load, USB enumeration, hostapd and camweb start out of cardv's first seconds | every boot |
| Wi-Fi idle-off (design below, not built) | about 1,600 kB RSS + 113 kB PSS (hostapd, udhcpd) while off (was 3,458 + 113 kB PSS), plus radio power and heat | hostapd's beacon work | only when the owner turns it on |

Total at steady state on a camera without home Wi-Fi: 820 + 864 + about 1,760 = about 3,440 kB, about 3.4 MiB (5,367 kB with the OpenSSL builds). The internal-crypto builds themselves already took about 3.8 MiB RSS off hostapd (always running) and as much off wpa_supplicant where it runs, so the camera starts from more MemAvailable than lab15b's 75 MiB; take a new snapshot before quoting a figure. On the lab camera (home network configured) the saving is 1.7 MiB (updater and rearfix). The CPU change is in the boot burst and rearfix's minute timer, not the steady state: every one of our own processes used 0.6% of a core or less in the sample, against cardv's 36.8%.

**Debug images cost more** (lab15b, RSS): dtt-sdlog twice (the `daemon` 1,176 kB and the `supervisor` wrapper 1,008 kB), busybox `script` 520 kB and dropbear 932 kB, about 3.6 MB; the lab Wi-Fi link (wpa_supplicant about 1.6 MB and udhcpc 456 kB) about 2.1 MB more. Since the lab network is not saved (`home_set` with `persist: false`, netd/README.md), `debug-wifi` also stays resident as a busybox `sh` that sets it again after a netd restart: about 1 MB RSS, about 0.2 MB PSS (most of a busybox `sh` is shared; dtt-ui's was 150 kB PSS). Release images have none of these, so lab memory figures overstate a release image by about 6 MB RSS.

## The "shell (camweb-ctl)" process

It is the screen UI, not part of camweb. pid 1104 is `/usr/bin/shell run --camweb-ctl /run/dtt/camweb.ctl`, then the child of `/bin/sh /usr/sbin/dtt-ui` (pid 562, 150 kB): the `ui` service. Since `dtt-ui` `exec`s the shell, the shell has the service's pid and the `sh` is gone. `--camweb-ctl` only tells the shell where camweb's control socket is (for the pairing QR code, browser sign-in and the settings it shares with camweb). A process listing truncated to the name and the last flag shows it as "shell (camweb-ctl)".

- 2,645 kB PSS (3,196 kB RSS), 0.6% of a core.
- It is resident because it is the screen: it draws the overlay on `/dev/fb0`, reads the keys (power key held → powerd `shutdown`), runs the screen-off timer and the driving view. The owner's table puts the screen in the boot tier, so it cannot be on demand without losing the screen. If it exits, `dtt-ui` clears the overlay and cardv's plain live view stays.
- What could still shrink:
  1. Done: the 150 kB `sh dtt-ui` parent stayed only to clear the overlay after the shell exited. The shell now clears it itself on an error, a panic, a fatal signal and SIGTERM (`shell/src/device.rs` `guard_overlay`, tests `shell/tests/overlay_exit.rs`), and `dtt-ui` `exec`s it. On a SIGKILL nobody clears it, but the next start redraws.
  2. Find the big mappings in the shell's 2.6 MB with `/proc/<pid>/smaps` on the next lab run (read-only), before guessing. The glyph tables were already cut on api-core (`97fcf67`).

## tmpfs sizes

rcS mounted `/tmp`, `/run` and `/dev/shm` without `size=`, so each could grow to half of RAM (60,852 kB each in the lab15b `df`), 178 MiB together against 118.9 MiB of Linux memory. tmpfs pages cannot be reclaimed or swapped, so a runaway writer would end in the OOM killer. The limits now (rcS) are ceilings: tmpfs takes pages only as files are written.

| Mount | Measured (lab15b, recording, 477 s) | What lives there (from the code) | Limit |
|---|---|---|---|
| `/tmp` | 44 kB | sockets (`perfd.sock`, `gps.sock`, `powerd.sock`, `recorderd.sock`, `netd.sock` feed); cardv's `cgi_config.bin` and `net_config.bin` (nvconf RAM stores, KB each), `cardv_fifo`, `cardv_rec`, `rec_status`, `BanyaVersion`; `camweb-display.json`; the lab MI tracer's log only when the card has no `dtt-lab/` | 16 MiB |
| `/run` | 24 kB | `/run/dtt` (control sockets, `vendor-bringup.done`, the watermark link; the updater's `fw_setenv` script and lock in `/run/dtt/updater`, one ENV image); `/run/netd` (hostapd, udhcpd and wpa_supplicant configs, leases, wpa control sockets); lab images: `dropbear`, `recorderd` copied from the card by `dtt-lab-recorderd` (about 1.5 MB, briefly twice while it is replaced) and `mitrace.so`; the `/run/dtt-sdlog` card mount (not counted: another file system) | 8 MiB |
| `/dev/shm` | 4 kB | the nvconf semaphore `sem.sem_nvconf` (one page); Shmem was 72 kB system-wide | 4 MiB |
| `/run/dtt-update` | (added after lab15b) | one update package while it is uploaded, verified and installed; empty otherwise | 12 MiB |

Not in these mounts, so not limited by them:

- **The vendor-image OTA** is a file on the card that U-Boot reads.
- **Debug buffers.** dtt-sdlog keeps its RAM copies in `/.dtt-sdlog` on the rootfs (ramfs, debug images only), before rcS mounts anything.

Headroom: 16 MiB is about 370 times what `/tmp` held, 8 MiB about 60 times the lab `/run` with recorderd's copy, and 4 MiB a thousand times `/dev/shm`. Together at most 28 MiB, below the 75 MiB MemAvailable of the snapshot. `/run/dtt-update` adds at most 12 MiB, and only during an update: a release package is about 5.3 MB, held from the upload until it is installed or cancelled. It is in RAM because the card's file system belongs to root (vfat mounted without `uid=`), so camweb cannot write it, and `/data` has about 6.2 MiB free when empty, less than a package beside the logs. It is a mount of its own so that a package can never fill `/run`. Free memory with a package staged while recording is a camera check, not measured yet. The measurement is one snapshot 8 minutes into recording; whether cardv adds anything to `/tmp` over a long drive is the camera check (`df /tmp /run /dev/shm` after an hour of recording). A full `/tmp` makes a write there fail (ENOSPC) instead of taking memory from the recorder.

## Wi-Fi idle-off (design only)

Setting: *Turn Wi-Fi off after N minutes with no phone*. **Default off.** Not built here: it touches netd (state, timer, two commands), camweb (the setting in `GET`/`PATCH /api/v1/settings`), stockbridge (the relay) and the shell (menu entry), which is more than a small change while other agents rework the image layout.

- **Owner:** netd, which already sees associated phones (`iw dev wlan0 station dump`, used by the concurrent home Wi-Fi rules). Stored in `/data/netd/state.json` as `idle_off_min`: 0 (off, default), or 5–120.
- **Rule:** hotspot mode, no home network running, and no station associated for `idle_off_min` minutes in a row (counted from netd's start and from the last station seen). Then stop hostapd and udhcpd and set `wlan0` down. netd stays up (680 kB), and so does the driver module: reloading it means the vendor script and USB enumeration again. `status`/events report `hotspot.state = "off"` with `reason: "idle"`.
- **How it comes back:**
  1. the screen menu: *Settings → Wi-Fi → Turn on*, and opening the pairing screen. shell → stockbridge's netd feed → netd `{"cmd":"hotspot_on"}`, which resets the timer;
  2. a reboot, or the next ignition: the hotspot always starts at boot, whatever the setting;
  3. not from the phone: with the hotspot off there is no link, and DECISIONS D10 rules out Bluetooth. While it is off, the app and Android Auto cannot connect until one of the above. That is why it stays off by default.
- **Never:** while a phone is associated, during a pairing window, or while an update is in progress (the updater running).

## MMA media heap (design note; needs the owner, D4)

The kernel command line reserves `mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000`: 382.6 MiB of the 512 MiB for SigmaStar media buffers. Linux gets the rest (118.9 MiB MemTotal). In the snapshot 154.0 MiB of the heap is in use (vpe 48.3, sys 48.1, venc 41.4, vif 11.8, the rest under 3 MiB each), so 228.6 MiB sits unused, in one free chunk.

The unused part is not all spare:

- the bench camera has **no rear camera connected** (CAMERA-ISSUES R1: "Cam [1] NOT Existed"), so the rear 1080p pipeline (its VIF, VPE and VENC buffers) was not allocated. D18 makes the rear camera always on;
- no phone live view, playback, photo capture or event lock was active, and each allocates while it runs;
- `recorderd` (Phase 2) will set up its own pipeline and has its own needs.

Proposal for the owner:

1. Measure the peak on the lab camera with the rear camera connected: recording, phone live view on front and rear, a photo, an event lock, playback, all at once. Read `/proc/mi_modules/mi_sys_mma/mma_heap_name0` (not `/proc/mi_modules/common/config_info`, which streams forever).
2. New size = peak × 1.25, rounded up to 4 MiB. With a peak of 200 MiB, for example, that is a 252 MiB heap, and Linux gains about 130 MiB.
3. The size is in the bootargs: the stock `bootargs` that the stock `bootcmd` uses today, and `dtt_args` once the updater has armed our boot script. Both live in the U-Boot environment (ENV0, a single copy). Changing them is an environment write outside "boot command and boot counter", so it falls under D4: **the owner's decision; no agent writes it.** Better done once, after recorderd's pipeline is known, than twice.
4. Risk: a heap too small for an allocation means cardv (or recorderd) cannot start its pipeline, so no recording. The owner's camera has no UART, so the way back (an SD card image that rewrites the environment) must be confirmed before the first try.
