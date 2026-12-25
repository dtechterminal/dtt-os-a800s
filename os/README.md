# os/: DTT OS Phase 1 userland (Buildroot external tree)

Builds the Phase 1 root filesystem for the 70mai A800S (SigmaStar SSC8629G, Cortex-A7, ARMv7 hard-float), PLAN §4 and §9 Phase 1. The image boots on the **stock kernel (Linux 4.9.84)**, which stays until Phase 5. The output is one gzip cpio initramfs, `slot.img`, which is what one A/B slot holds (updater/README.md).

**Phase 0 has not run.** Partition offsets, sizes and the environment are predictions from the 2.2.31ww image (PHASE0.md §4). Nothing here has booted on a camera. Lines marked PHASE0 depend on it.

## Build

Docker is required; nothing else is needed on the host. Tested on macOS arm64 (Docker 29.8, 10 CPUs). It should also work on any Linux x86-64 or arm64 host with Docker; the release workflow uses ubuntu-24.04.

```sh
os/build.sh                      # cargo-builds our ARMv7 binaries, then Buildroot in Docker
DTT_SKIP_CARGO=1 os/build.sh     # reuse os/out/bins
DTT_RELEASE_VERSION=1.2.0 DTT_RELEASE_COUNTER=10200 os/build.sh   # release identity (/etc/dtt/release.json)
DTT_RELEASE_BUILD=1 DTT_RELEASE_VERSION=1.2.0 DTT_RELEASE_COUNTER=10200 os/build.sh   # release image (below)
DTT_BR_DIR=/abs/dir os/build.sh  # Buildroot tree in a host directory instead of a volume (Linux; CI)
DTT_REQUIRE_ALL=n os/build.sh    # allow a missing binary (layout tests only; never a release)
DTT_DEBUG_SDLOG=1 os/build.sh    # debug image: boot log on the SD card (below; never a release)
```

1. `cargo build --release --locked --target armv7-unknown-linux-musleabihf -p dtt-supervisor -p dtt-updater -p camweb -p netd`. These are static musl binaries linked with `rust-lld`, so no cross C toolchain is needed. They are copied to `os/out/bins/`.
2. `docker build` of `os/docker/Dockerfile` (Debian trixie-slim plus Buildroot's host packages, user uid 1000).
3. In the container (`os/docker/inside.sh`), Buildroot 2026.11 is downloaded and checked against its SHA-256. The SHA-256 is taken from `buildroot-2026.11.tar.xz.sign`, signed by the Buildroot release key, and pinned in `build.sh`. Then the steps run in order:
   1. `make dtt_a800s_defconfig`
   2. `make`
   3. `make legal-info`
   4. with `DTT_LEGAL_SOURCES=1` (default in a release build): `board/a800s/legal-sources.py` packs the corresponding source into `/out/sources.tar` ("GPL and other copyleft in the image" below)
4. Buildroot's tree, downloads and output live in the Docker volume `dtt-os-br` (about 5.5 GB). The first build took 19 minutes; a rebuild after changing our binaries takes about 1 minute. `DTT_BR_VOLUME=<name>` builds in another volume: lab builds use a fresh one, since a lab build in a volume that last built a normal image stops at "lab: dropbear is not built". Seeding the new volume with `dl/` and the Buildroot tree from `dtt-os-br` saves the downloads.

Output in `os/out/` (git-ignored):

- `slot.img`: the initramfs padded to 2048-byte pages
- `rootfs.cpio.gz`: Buildroot's archive, recompressed by `post-image.sh` with `pigz -11` (zopfli's deflate, still plain gzip for the kernel's unpacker; about 4% smaller than `gzip -9`: lab + GPS mux at 605d586, 8,015,872 → 7,677,952 B). The build stops if it does not unpack to the same archive
- `sizes.txt`
- `legal-manifest.csv` and `legal-host-manifest.csv`
- `sources.tar` (release builds and `DTT_LEGAL_SOURCES=1` only): the corresponding source

The build fails if the image is over the slot maximum, within 64 KiB of what `bootcmd` reads of it, or more than 64 KiB over the recorded size of its kind ("The size gate" below); `os/out` then keeps the image from before. It also fails if `post-build.sh` finds anything that must be gone (below).

### Release image

Only the release workflow (RELEASING.md) builds the images that are published, with `DTT_RELEASE_BUILD=1`. Lab and debug images are never released:

| | Lab / debug image | Release image |
|---|---|---|
| Switches | `DTT_DEBUG_SDLOG=1`, `DTT_DEBUG_LAB_DIR`, `DTT_LAB_*` | none: `build.sh` refuses each of them, `DTT_SKIP_CARGO`, `DTT_REQUIRE_ALL=n` and `DTT_RELEASE_PUBKEYS` (a test key) |
| SSH | dropbear, key login, the lab key | none: `post-build.sh` removes dropbear, its keys and the lab files from every non-lab build and fails if any SSH server, host key or SSH configuration is left |
| Identity | `0.0.0-dev`, counter 0 | `DTT_RELEASE_VERSION` X.Y.Z and `DTT_RELEASE_COUNTER` ≥ 1 (required), from the tag |
| Release key | committed key, or a test key via `DTT_RELEASE_PUBKEYS` | the committed key (`updater/keys/release-pubkeys.txt`) |

Before signing, `tools/release/check-slot.py slot.img VERSION COUNTER` unpacks the image and checks it again: no dropbear, SSH key or configuration, lab or SD-log file, no lab or SD-log line in `inittab` or `services.toml`, the exact `/etc/dtt/release.json`, zero padding only, and the stock `bootcmd` read limit. In CI the Buildroot tree is a host directory (`DTT_BR_DIR`), so its `dl/` downloads can be cached; nothing compiled is reused between releases. A first build on a GitHub runner (4 vCPU) is expected to take about an hour.

## What is in the image

| | |
|---|---|
| C library | musl 1.2.6, Buildroot toolchain (GCC 15.3), Cortex-A7, NEON-VFPv4, EABIhf, `-Os`, SSP strong, full RELRO, `_FORTIFY_SOURCE=2`. Kernel headers 4.9.337 (matches the stock 4.9 ABI) |
| Init | busybox init + mdev; `dtt-supervisor` starts every service (supervisor/README.md) |
| busybox 1.38.0 | default applets minus the network servers and flash writers listed below; plus `udhcpc` and `udhcpd`. Not setuid (`board/a800s/permissions.txt`) |
| Wi-Fi | hostapd 2.12 and wpa_supplicant 2.12 (nl80211, WPA2-PSK/CCMP only, hostap's internal crypto, no EAP server, no VLAN), iw 6.17, libnl 3.12. No OpenSSL and no WPA3/SAE (owner, 19 Dec 2026; docs/CAMERA-ISSUES.md S9). `post-build.sh` fails the build if `libssl`/`libcrypto` or SAE come back. A build volume that still has the OpenSSL builds is cleaned once by `docker/inside.sh` |
| Flash | mtd-utils `ubiattach`, `ubimkvol`, `ubirmvol`, `ubinfo` only; uboot-tools `fw_printenv`/`fw_setenv` |
| Ours | `/usr/bin/dtt`, one static multi-call binary (dtt/README.md). `/usr/bin/dtt-supervisor`, `cardv-wrapper`, `dtt-updater`, `camweb`, `netd`, `perfd` and `shell` are symlinks to it; it runs the applet named by argv[0] (`shell powerd` and `shell stockbridge` as before). `/usr/bin/recorderd` is a binary of its own (dynamic glibc 2.30 for the SigmaStar libraries, `recorderd/build.sh`), run only when the recorder switch selects it ("Recorder switch"); `/usr/sbin/dtt-recorderd` starts it |
| Config | `/etc/inittab`, `/etc/init.d/rcS`, `/etc/mdev.conf`, `/etc/dtt/services.toml`, `/etc/dtt/services-recorderd.toml` (made at build time, "Recorder switch"), `/etc/dtt/layout.toml`, `/etc/dtt/release.json`, `/etc/dtt/powerd.json` (Phase 1 mode, powerd/README.md), `/etc/fw_env.config` |

**Gone, enforced by `post-build.sh`** (the build fails if any is present):

- telnetd and telnet; every SSH server, and any SSH host key or configuration (the stock image ships one shared host key)
- ftpd, tftpd, httpd, inetd, tcpsvd, udpsvd, `nc -l`
- `devmem`
- `flash_erase`, `flash_eraseall`, `flashcp`, `nandwrite`, `nanddump`, `mtd_debug`, `flash_unlock`, `ubiupdatevol`

Only `dtt-updater` writes flash, and only the slot partitions and ENV (updater/README.md "Boot-chain refusal").

**Serial console** is the debug path: `console::askfirst:-/bin/sh` on the stock UART. Physical access already means full control (PLAN §11 S8). PHASE0: the UART device and `console=` value come from the stock `bootargs`; this tree does not change them.

## Sizes against budgets

Measured on 19 Dec 2026 (commit after `7c7879c`: the `dtt` multi-call binary, no OpenSSL). The two steps, against `ac188f4` (seven separate binaries, OpenSSL for WPA3):

| `slot.img` | normal | lab + GPS mux |
|---|---|---|
| seven binaries, OpenSSL (`ac188f4`) | 7,487,488 B | 7,643,136 B |
| `dtt` multi-call, OpenSSL | 6,144,000 B | — |
| `dtt`, no OpenSSL or zlib (now) | 3,938,304 B | 4,091,904 B |

| | Size | Budget | Headroom |
|---|---|---|---|
| `slot.img` (compressed, read by U-Boot) | 3,938,304 B (3.76 MiB) | stock `bootcmd` read 0x780000 = 7,864,320 B | 3,834 KiB |
| | | slot maximum 0x900000 minus 2 erase blocks = 9,175,040 B | 5,114 KiB |
| Unpacked initramfs (ramfs, in RAM) | 8,159,232 B (7.8 MiB) | — | counts against the RAM budget (PLAN §7) |
| Kernel | stock uImage 0x215217 B | 0x240000 read by `bootcmd` (unchanged, D4) | 175 KiB |

recorderd (dtt/README.md "Not in `dtt`") is in the image for the recorder switch: about 750 KB of the slot (748,118 B with `pigz -11` when measured alone; the image sizes above are from before it).

Largest items, uncompressed:

| Item | Size |
|---|---|
| `dtt` (camweb, shell, netd, dtt-supervisor, cardv-wrapper, dtt-updater, perfd) | 4.0 MB |
| busybox | 0.9 MB |
| hostapd | 0.9 MB |
| wpa_supplicant | 0.8 MB |
| musl `libc.so` | 0.6 MB |
| iw | 0.2 MB |

A later saving is to build hostapd and wpa_supplicant as one multicall binary.

### The size gate

`post-image.sh` runs `board/a800s/slot-size-gate` on the padded `slot.img` and adds its line to `sizes.txt`. Two checks (`tools/emu/tests/slot_size.rs` runs them):

- **The limit.** The `bootcmd` in effect reads 0x780000 = 7,864,320 bytes of rootfs (the stock one; fwpack never changes it). An image over that boots a truncated initramfs, and `post-image.sh` has refused it since lab15c (8,026,112 B). The gate stops 64 KiB earlier, so the last step before the limit is a decision (CAMERA-ISSUES S9: lab6 had 14 KiB left).
- **Growth.** Each kind of image has its recorded size in `board/a800s/slot-size-baseline.txt`, and a build more than 64 KiB over its line fails. The kinds differ by more than that (a lab image carries dropbear), so one figure for all of them would be too low for the lab image or too loose for the release. A growth that is meant gets its new size in the file (the failed build prints the line), with the reason in the commit message. A kind without a line is not checked for growth; `sizes.txt` says so.

| Kind | Switches | Recorded `slot.img` (21 Dec 2026) |
|---|---|---|
| `normal` | none (release images too) | 5,265,408 B |
| `debug` | `DTT_DEBUG_SDLOG=1` | 5,271,552 B |
| `lab` | and `DTT_DEBUG_LAB_DIR` | 5,419,008 B |
| `lab-recorder` | and `DTT_LAB_RECORDER=1` | 5,419,008 B |
| `lab-mitrace` | and `DTT_LAB_MI_TRACE=1` | 5,419,008 B |

`slot.img` is padded to 2 KiB, and the three lab kinds fall on the same size. The lab sizes are of builds with a stand-in `wifi.conf` and public key of the usual length.

## Flash layout (proposed; PHASE0)

| mtd | Name | Offset | Size | DTT OS use |
|---|---|---|---|---|
| — | CIS | 0x0000000 | 0x140000 | **never written** |
| 0–4 | IPL0, IPL_CUST0/1, UBOOT0/1 | 0x0140000 | to 0x380000 | **never written** (boot chain) |
| 5 | ENV0 | 0x0380000 | 0x40000 | U-Boot environment: our A/B variables only (updater/README.md) |
| 6 | KERNEL | 0x03C0000 | 4 MiB | stock kernel, unchanged; boots slot A |
| 7 | RECOVERY | 0x07C0000 | 4 MiB | stock kernel (identical copy), unchanged; boots slot B |
| 8 | rootfs | 0x0BC0000 | 9 MiB | **slot A** (`slot.img`). The stock `bootcmd` boots it too |
| 9 | KEY_CUST | 0x14C0000 | 0xA0000 | **never written** (per-unit factory data) |
| 10 | MISC | 0x1560000 | 0x480000 | littlefs: U-Boot's logos and `config.ini`; our power-on logo when packed with `--misc` (tools/fwpack/README.md), else untouched |
| 11 | customer | 0x19E0000 | 53 MiB (of 62) | vendor read-only image (below) |
| 12 | ROOTFS_B | 0x4EE0000 | 9 MiB | **slot B**: new, the last 9 MiB of the stock customer partition |
| 13 | UBI | 0x57E0000 | 40 MiB | UBI: stock `edog`, `miservice`; new `dtt` (76 LEBs, 9.2 MiB; `/data` and `/pkg`) |

- **Splitting `customer`.** Only Linux sees it, through the `mtdparts=` in our `dtt_args`. U-Boot's own `mtdparts` variable is never changed; U-Boot reads slot B by absolute offset. Numbering up to `customer` is unchanged, so `fw_env.config` (`/dev/mtd5`) still holds. `ubi.mtd=UBI` attaches by name.
- **Proposed:** mark the boot chain read-only in the same kernel `mtdparts` (`...(IPL0)ro,...`). The kernel then refuses writes even from root.
- **`dtt`** is our one UBI volume, created by rcS on first boot. The owner's UBI has 81 free LEBs of 124 KiB next to the stock volumes, and `dtt` takes 76 of them. One UBIFS there has 6.2 MiB free. Separate `data` and `pkg` volumes on the same LEBs had 4.3 MiB, because each UBIFS keeps its own journal and index (measured in dtt-emu). rcS mounts the volume at `/run/dtt-vol` and bind-mounts its `data` directory at `/data` (`nosuid,nodev,noexec`) and its `pkg` directory at `/pkg` (`nosuid,nodev`). Then it unmounts `/run/dtt-vol`, so no exec mount reaches `/data`'s files. `/data` and `/pkg` share the free space.
- **Keys and data (S6)** live only in `/data` on the `dtt` volume (`nosuid,nodev,noexec`). Each service has its own 0700 directory: `/data/camweb` (device key, client keys, `camera_id`), `/data/netd` (hotspot passphrase), `/data/updater`. Nothing secret is ever on the SD card (FAT, removable).
- **`/pkg`** (exec allowed) holds service-scope updates per slot: `/pkg/<a|b>/bin/<name>`.
- **`miservice`** stays mounted at `/config`. The stock `cardv` reads its settings there (`nvconf`, CONTRACTS "Phase 1 only").

## Vendor image

Phase 1 still runs the stock recorder (`cardv`), its kernel modules and libraries (glibc 2.30) and the Wi-Fi driver. The stock UI (`zkgui`) is not in the image any more: the DTT OS shell draws the screen and powerd holds the overheat power-off ("Screen UI"). These are 70mai's files. They are **never committed**. Of the release files only `FW_DR2800.bin` holds them; CI builds it from the stock image it downloads (D29).

They go into one read-only squashfs, built from the stock firmware by the release workflow, or by the owner on their own computer. It is mounted at `/customer`:

- what cardv needs of the stock `customer` partition, at the stock paths: kernel modules, `wifi/nvconf` and its settings stores, and the Wi-Fi driver. The stock UI, sounds, voice prompts, hotspot programs and debug tools are left out (tools/fwpack/README.md)
- `/customer/.vendor/lib`: the stock rootfs `/lib` (glibc, vendor libraries)
- `/customer/.vendor/bootconfig`: the stock `/bootconfig` (modules, ISP files, encoder firmware, `cardv`), without the ADAS data (not used). The seven "70mai" clip watermark bitmaps are links into `/run/dtt/watermark`, which `/usr/sbin/dtt-watermark` points at the DTT OS logo (`/usr/share/dtt/watermark/dtt`, the default) or at blank bitmaps (`off`) before each cardv start, from camweb's `watermark` setting (docs/API.md §10.1); the same script exports the camera's zone as `TZ` for cardv (docs/CONTRACTS.md "Camera clock": the system clock holds UTC, and cardv names and stamps its clips with glibc `localtime()`, read once per cardv start)
- `/customer/.vendor/bin/lfs`: the stock littlefs FUSE program; `bringup.sh` mounts MISC (`/dev/mtdblock10`) at `/misc` with it, as stock rcS does, because cardv reads `/misc/config.ini` and the factory test files there
- `/customer/.vendor/bringup.sh`: the module loading and device setup from the stock `demo.sh`, without starting anything that listens on the network
- `/customer/.vendor/wifi-driver.sh`: the driver loading from `checkModule()` in the stock `/customer/wifi/ApkAp.sh`
- `/customer/.dtt/voice/en.dttvoice`: the built-in voice pack (CONTRACTS "Voice prompts"), when the image is built with `--voice`. It is on flash for both slots, so it costs no RAM in the ramfs

`tools/fwpack` builds this image from a stock update image and packs the SD update image (tools/fwpack/README.md).

Our image provides `/bootconfig` → `/customer/.vendor/bootconfig` and `/lib/ld-linux-armhf.so.3` → the vendor loader as symlinks, so the stock binaries run unchanged next to musl.

`dtt-fwpack vendor` builds this squashfs from the stock `FW_DR2800.bin`. It must be at most 0x2738000 bytes (stock's own customer size): U-Boot loads it at 0x21000000 in one piece, and a larger load runs over U-Boot's stack at 0x23AE6ED0, so U-Boot crashes and the update re-runs at every power-on (seen on the camera, 19 Dec 2026). Built from 2.2.31ww it is 7,008,256 bytes.

## First install (outline only; PHASE0)

Not designed in detail until Phase 0 confirms the layout. It must write only:

- `customer` (the vendor image)
- `rootfs` (slot A)
- ENV: the SD script's one `saveenv` sets the boot-slot variables (armed, slot A; tools/fwpack "Boot slots", updater/README.md "SD install resets the boot slots"), or `dtt-updater arm` from a lab image, which keeps the stock `bootcmd` in `dtt_stock_bootcmd`

It never writes IPL, IPL_CUST, UBOOT, CIS or KEY_CUST, and never uses a vendor flashing tool that does. Recovery stays the SD-card path (`FW_DR2800.bin` + `FORCEUPD.txt`, PLAN §8): our image boots the slot A it writes whatever the slots said before (`--boot-env stock` restores 70mai's `bootcmd`), and a stock image restores the stock firmware and environment, including the stock `bootcmd`.

## Debug image: boot log on the SD card

The owner's camera has no UART. `DTT_DEBUG_SDLOG=1 os/build.sh` builds an image whose only extra is a boot log on the card, read off it afterwards. A normal image has none of it: `post-build.sh` installs it only with the switch and fails a normal build that still has any of it. `sizes.txt` says `DEBUG IMAGE`.

| | |
|---|---|
| Files | `/usr/sbin/dtt-sdlog` (`board/a800s/debug-sdlog/`), `/etc/dtt/debug-sdlog` (the flag rcS checks), busybox `script` and `fsync` (`debug-sdlog/busybox.fragment`, added by `docker/inside.sh`; busybox is rebuilt whenever the mode changes) |
| inittab | `::sysinit:/usr/sbin/dtt-sdlog rcS` and `::respawn:/usr/sbin/dtt-sdlog supervisor` instead of rcS and the supervisor; `::shutdown:/usr/sbin/dtt-sdlog stop` after the supervisor's `ctl shutdown`, before `sync` and `umount -a -r` |
| rcS | every command is `step …`. A debug image prints `rcS: [<exit status>] <command>`; a normal one only runs it. Messages go through `say`, to the console as before |
| Output | `/dtt-log/boot-<n>.txt` on the card, `n` the next free number. Every line is `[<uptime> <source>] …`: `log` (the daemon's snapshots), `rcS`, `svc` (dtt-supervisor and every service it runs: cardv and ours) |
| Content | At start: `release.json`, `uname`, `/proc/cmdline`, `/proc/mtd`, `ls -l /dev/mtd*`, `/proc/mounts`, `kernel.panic`, the watchdog's sysfs, pstore if the kernel has one, all of dmesg. After rcS: mounts, `/dev/mtd*` and `/dev/ubi*`, `ubinfo -a` (or `/sys/class/ubi`), `df`, the U-Boot variables `PackTime`, `SdUpgradeImage`, `forceupd`, `bootcmd`, `bootargs`, `initrd_*`, `dtt_*`, meminfo. Every 5 s for 10 minutes, then every 30 s: date, uptime, new dmesg lines, `ctl status`, `ps`, `free`, watchdog |
| Secrets | none: netd's hotspot and home passphrases and the stock nvconf Wi-Fi passphrase (`wireless.ap.wpa.psk`, `Camera.Menu.WifiPasswd`) are replaced by `[redacted]` in everything written. Keys are never read |

How it works, and why:

- **Nothing waits for the card.** rcS and the supervisor's output are appended to files in RAM (`/.dtt-sdlog/`, on the initramfs, so it exists before `/run`). One daemon, started by rcS right after `mdev -s`, copies new bytes to the card and runs `fsync` on the log file (a global `sync` would wait for the recorder's video and UBIFS). A slow card, or none, cannot block the supervisor (and so its watchdog pets) or the recorder. The services' RAM file is emptied once it is past 256 KiB and all of it is on the card: the daemon reads its size again after the copy and copies what came meanwhile first (up to three times), so only a line written in the instant between that last read and the emptying can be lost. Until 21 Dec 2026 the size was read once, before the pass copied the other streams, and everything the services wrote from then until the emptying was cut off with the rest. A file that is written during every one of those copies is left for the next pass; past 1 MiB it is emptied all the same (it is RAM), and the log says so (`dtt-sdlog: svc.out emptied at N bytes while it was being written`).
- **It must not disturb the card it shares with the recording.** Until 21 Dec 2026 the daemon copied every second and ran `fsync` every time, with nothing new too; on vfat an `fsync` also writes the FAT blocks other files dirtied (mainline 4.9; not checked on the vendor kernel), and each pass made about 9 processes. The 20 Dec drop evidence came from such an image. Now a copy pass runs every 5 s, a pass with nothing new is one `ls` and no `fsync`, and between passes the daemon waits in a builtin `read` on a pipe (no process). So the log file is synced at most 12 times a minute. The price: a watchdog reset, panic or power cut loses up to the last 5 s of log, where it was 1 s. A test that needs that second asks for it: `dtt-sdlog fast [SECONDS]` over SSH (`fast off` ends it), or a file `dtt-log/fast` on the card, which makes every boot copy each second from its start. That costs one `ls` a second, and an `fsync` in every second that has something new. The acceptance run (docs/RECORDERD-VALIDATION.md "ACCEPT") turns `fast` on for its 30 minutes, so a reset during it loses one second of log; whether the daemon then disturbs the card is what its comparison with the daemon stopped measures (not run on the camera yet). `/.dtt-sdlog/stats` counts the daemon's passes, the passes that appended (each ran one `fsync`) and its snapshots.
- **The snapshots are as before**, every 5 s for 10 minutes and then every 30 s, and each makes about 30 processes. In the emulated camera (`tools/emu` step 5a, 21 Dec 2026), 30 s of the first 10 minutes had 198 new processes, about 190 of them in the 6 snapshots (29 to 39 each), and 22 of the 30 seconds had 0 or 1. So in the first 10 minutes of a boot the daemon still makes about 6 processes a second, and after that about 1 (6 `ls` and one snapshot in 30 s). Not measured on the camera.
- **The card appears only after rcS on the camera.** The SD driver (`kdrv_sdmmc`, `mmc_core`, `mmc_block`) and vfat are stock modules that `bringup.sh` loads when cardv-wrapper starts. So the daemon does not hold rcS up: it looks every second, notes when 10 s have passed, and keeps looking. Everything logged before then is written first, stamped with the time it was copied. If the board resets before bringup loads the SD driver, nothing reaches the card.
- **Its own mount.** The card is mounted vfat at `/run/dtt-sdlog` (`rw,noatime,nosuid,nodev,noexec`), not `/mnt/mmc`. When cardv mounts the same card at `/mnt/mmc`, Linux gives it the same superblock, so cardv's own mount options for it are ignored. The daemon never remounts the card once it is unmounted (shutdown's `umount -a -r`).
- **A pty for the services.** `dtt-sdlog supervisor` runs dtt-supervisor under busybox `script` with stdin `/dev/null`. The services write to a pty, as they write to the console in a normal image. On a pipe, glibc programs (cardv, zkgui) would buffer their output and lose it when they crash. `script` exits when the supervisor exits, so init respawns it as before. The supervisor's exit status is logged.
- **Nothing else changes.** The supervisor configuration is the same, including `critical_down_reset_s = 300`, so the log shows the real behaviour.

- **Clean shutdown or reset.** On a reboot or poweroff through init (the supervisor's own reboots go that way too), `dtt-sdlog stop` wakes the daemon at once, and it copies the rest, writes `dtt-sdlog: clean shutdown at uptime … s, asked at … s`, syncs and unmounts the card (the stop waits at most 10 s). A watchdog reset, a kernel panic (`kernel.panic = 5`) or a power cut never writes that line.

### Debug image: lab access

`DTT_DEBUG_SDLOG=1 DTT_DEBUG_LAB_DIR=<dir> os/build.sh` also lets the camera be reached for bench testing without the owner. `<dir>` lives off the repo: `wifi.conf` (`LAB_SSID=`, `LAB_PSK=`: the lab access point, a rooted phone's hotspot) and one or more `*.pub` SSH keys. `docker/inside.sh` adds dropbear (server only) to the build. `post-build.sh` installs `debug-sdlog/dtt-debug-lab`, `/root/.ssh/authorized_keys` and `/etc/dtt/debug-lab/wifi.conf`, and appends `debug-sdlog/services-lab.toml` to `services.toml`:

| Service | What it does |
|---|---|
| `debug-wifi` | after netd: `home_set` with the lab access point and `persist: false` (never saved in `/data/netd/state.json`, so a release image flashed later does not join it; a copy saved by an older lab image is removed, netd/README.md), then `mode hotspot` (AP + station at once: the camera hotspot stays up for the app). It stays (a `sh` that checks netd's socket inode every 5 s) and sets the lab network again when netd restarts, since netd forgets an unsaved network then |
| `debug-sshd` | dropbear on port 22: key login only (`-s`), host keys made in RAM on first use (`-R`) |

The GPS mux (`cardv-wrapper --gps-mux`, DECISIONS D20, perf/README.md) is in the shipping `services.toml` since 20 Dec 2026, after lab15b to lab17a ran it on the camera with cardv recording: cardv reads the GPS from a pty and `/tmp/gps.sock` serves the on-demand Performance daemon. `DTT_LAB_GPS_MUX` is gone (`build.sh` refuses it). `post-build.sh` (4d) checks in every image, in `services.toml` and the recorder switch's `services-recorderd.toml`, that cardv's exec has exactly the shipping `--gps-mux` line, that perfd is on demand and not critical, and that camweb points at its socket (`supervisor/tests/core.rs` runs that section).

`DTT_LAB_RECORDER=1` (lab builds only; `build.sh` refuses it otherwise) makes `recorderd` record in place of cardv in every boot, so cardv never runs (docs/CAMERA-ISSUES.md R8: recorderd's burn-in after a killed cardv crashes the kernel). `recorder-services --lab` rewrites `services.toml` (tested by `supervisor/tests/core.rs`) as for the recorder switch (below), except that the service runs `/usr/sbin/dtt-lab-recorderd`, is not critical and nothing reboots when it exits (SSH stays up), and camweb gets only `-recorderd-live` (live view; its settings stay cardv's, and a lab boot may have no recorderd). `dtt-lab-recorderd` runs `dtt-recorderd --card-bin /mnt/mmc/dtt-lab/recorderd --sd /mnt/mmc/dtt-test/lab-recorder --lab-card-stall on`: the vendor bring-up, the card mount, then recorderd from the card, copied to `/run/dtt` first, so a lab binary needs no new image. `--lab-card-stall on` lets a bench script stall this recorder's card writer for a known time over the socket (recorderd/README.md "Card stall on request"); in a lab image that records through the recorder switch, `lab_card_stall=on` in `/data/recorder` does the same. No other image obeys either. In a lab image `lab_restart_front=S[,EVERY,COUNT]` and `lab_restart_rear=S[,EVERY,COUNT]` in `/data/recorder` make `dtt-recorderd` pass `--lab-restart-front` / `--lab-restart-rear` on: recorderd restarts that camera's chain on that schedule, to check that its feed threads read the new channels (recorderd/README.md "Forced restarts"). Only a value of that shape in digits is passed, only next to `/usr/sbin/dtt-debug-lab`, and `post-build.sh` fails an image whose services ask for a restart schedule. Each restart stops that camera's recording for about a second, in every boot until the line is taken out. Put it on the card before the update. Without it the boot has no recorder and the camera stays reachable over SSH. Until recorderd drives the display the panel shows the shell without a live view. Over-the-air updates work as before (U-Boot reads the card itself).

**Lab rule: never record into the card root.** The card holds the owner's footage. Any recorderd run on it (the `DTT_LAB_RECORDER` service, `recorderd run`, `hw-test --out`) uses a directory under `/mnt/mmc/dtt-test/<run>/` until the owner says otherwise. A recorderd from before the R12 fix deleted 566 of cardv's clips, Event clips among them, from the card root (docs/CAMERA-ISSUES.md R12). `dtt-lab-recorderd` records into `/mnt/mmc/dtt-test/lab-recorder`, and `post-build.sh` fails a lab image whose launcher passes `--sd /mnt/mmc` itself.

`DTT_LAB_MI_TRACE=1` (lab builds only; `build.sh` refuses it otherwise or together with `DTT_LAB_RECORDER`) starts cardv through `/usr/sbin/dtt-lab-mitrace` (`debug-sdlog/dtt-lab-mitrace`, placed after cardv-wrapper's `--`: the card appears only once the wrapper's vendor bring-up has loaded the SD driver), which preloads the MI call tracer (`tools/mitrace`, docs/CAMERA-ISSUES.md R7) so cardv's MI_SYS/SNR/VIF/VPE/DIVP/AI/RGN/AO/DISP/VDISP/PANEL calls are logged from boot (cardv cannot be restarted within a boot, R4). The library is not in the image: build it with `cargo zigbuild -p mitrace --release --target armv7-unknown-linux-gnueabihf.2.30` and put `libmitrace.so` on the card as `dtt-lab/mitrace.so`. The launcher waits up to 10 s for dtt-sdlog's mount (`/run/dtt-sdlog`; cardv mounts `/mnt/mmc` only later, itself), copies the library to `/run/dtt` (the card is mounted `noexec`) and sets `LD_PRELOAD`; the tracer writes `dtt-lab/mitrace-cardv-<pid>.log` on the card (`dtt-lab/` must exist; otherwise `/tmp`). Safety valve: `dtt-lab/mitrace.fail` is written before a traced start and removed once cardv has run for 90 s; a boot that finds it starts cardv untraced (delete it to trace again). Without the library cardv starts untraced. `post-build.sh` checks the exec edit and fails any other image that has the launcher.

Every lab image also has a kernel module of its own, `dtt_i2c_sleep` (`/usr/lib/dtt_i2c_sleep.ko`, about 9 KB) and `/usr/sbin/dtt-lab-i2c-sleep on|off|status` (`debug-sdlog/dtt-lab-i2c-sleep`): with it the motion sensor's I2C reads sleep in place of spinning ([board/a800s/modules/dtt_i2c_sleep/README.md](board/a800s/modules/dtt_i2c_sleep/README.md)). Nothing loads it at boot, and a reboot ends it. `post-build.sh` takes the prebuilt `.ko` from the repository, stops if it is older than its source, and fails an image that loads it at boot or, unless it is a lab image, has any kernel module but `dtt_flash_cpu` and `dtt_vstage`.

`dtt_vstage` (`/usr/lib/dtt_vstage.ko`, about 12 KB) is in every image: `dtt-recorderd` loads it before recorderd and passes `--card-io direct` (recorderd/README.md "Direct card writing", [board/a800s/modules/dtt_vstage/README.md](board/a800s/modules/dtt_vstage/README.md)). With `card_io=cached` in `/data/recorder` it is not loaded.

The screen UI is the same as in every image (below, "Screen UI"); lab images used to switch between the stock UI and the shell with `/data/lab-ui`, which is gone with the stock UI.

No watchdog feeding in `dtt-debug-lab`: the ip6303 battery driver resets the board about 30 s after it loads unless something writes its `SWWDOG` attribute; `powerd` does. Our first images reset ~40 s into every boot because nothing fed it: the stock UI, which fed it then, never started.

Every other build removes all of it again, and `post-build.sh` fails any build that is not a lab build and still has dropbear, `/etc/dropbear` or SSH host keys. Over-the-air iteration: copy a new `FW_DR2800.bin` to the card (cardv mounts it at `/mnt/mmc`), `sync`, `reboot`. U-Boot runs its SD update on every boot.

Reading it: power off, take the card out, read `dtt-log/boot-*.txt` on a computer. The highest number is the last boot. A boot whose log does not end with `clean shutdown` ended in a reset or a power cut; its last lines are from up to 5 s before it (1 s with `fast`). `dtt-emu verify` checks all of this on an emulated card (tools/emu/README.md).

## Recorder switch

Every image carries both recorders (docs/RECORDERD-VALIDATION.md G6). recorderd records unless `/data/recorder` says `recorder=cardv` (docs/DECISIONS.md D28): dtt-supervisor runs `/etc/dtt/services-recorderd.toml` instead of `services.toml` (supervisor/README.md "Recorder switch": the attempts count, the fall-back to cardv after 2 boots in a row in which recorderd did not reach recording or crashed before it settled, and why anything unexpected means cardv).

`post-build.sh` makes `services-recorderd.toml` from the final `services.toml` (lab services included) with `board/a800s/recorder-services`, and checks the result:

- the `cardv` service becomes `recorderd`: `/usr/sbin/dtt-recorderd`, critical, `restart = "never"`, `reboot_on_exit = true` (it starts once per boot, a second MI start is not known to be safe, CAMERA-ISSUES R5; if it exits, the supervisor reboots), `stable_s = 120`, cardv's `LD_LIBRARY_PATH`;
- `stockbridge` stays for the shell's Wi-Fi feed only (`--netd-only`, `/tmp/netd.sock`, no longer tied to cardv); recorderd serves `/tmp/recorderd.sock` itself;
- `rearfix` goes (it hides cardv's rear-clip fault, CAMERA-ISSUES R3);
- the services gated on cardv's first clip (`wait_for_file = "/tmp/cardv_rec"`: Wi-Fi, camweb, the updater's trial check) wait for recorderd's, `/tmp/recorderd_rec` (`run --ready-file`), instead of their 20 s timeout;
- `after = ["cardv"]` becomes `after = ["recorderd"]`; camweb's `restart:cardv` rule goes (restarting recorderd would be a second MI start);
- camweb gets `-recorderd /tmp/recorderd.sock`: settings, actions, moments, stills, deletes, the time zone, status and live view from recorderd, and the owner's cardv settings carried over once (G1, G5; camweb/README.md "recorderd as the recorder");
- the `[supervisor.recorder]` table goes.

`dtt-recorderd [--card-bin PATH] [--sd DIR] [--lab-card-stall SPEC]` does what cardv-wrapper and cardv did before recording: the vendor bring-up once per boot, the card mount at `/mnt/mmc` (up to 20 s; without a card recorderd starts anyway and reports it), the kernel's dirty limits for a recorderd boot (`vm_dirty=`, below), then `exec recorderd run --data /data --socket /tmp/recorderd.sock --socket-group dtt-ctl --powerd /tmp/powerd.sock --sd DIR` (the socket 0660 group `dtt-ctl`: camweb is not root). DIR is `--sd`, else `sd=` in `/data/recorder`, else the card root; only `/mnt/mmc` or below. **Lab rule** (below): on the owner's card set `sd=/mnt/mmc/dtt-test/<run>` until the owner says otherwise.

A lab run in its own folder, over SSH on a lab image: `printf 'recorder=recorderd\nsd=/mnt/mmc/dtt-test/v16\n' > /data/recorder; sync; dtt-supervisor ctl reboot`. cardv: `echo recorder=cardv > /data/recorder`, reboot (it deletes the oldest ordinary clips at once: it keeps about 18 % of the card free). After a fall-back: `rm /data/recorder.attempts`. `sd_quota_mb=N` in the same file passes `--sd-quota-mb N` (a positive whole number, only for an `sd=` below the card root): recorderd's loop keeps its folder under N MB, so a lab run cannot pile up foreign files that make cardv refuse the card (CAMERA-ISSUES S13). It must hold the open clip set plus 64 MB, or recording stops with `sd.state: full` (docs/APP-E2E.md part C).

Three more keys of that file are for comparing how the card is written, and are honoured in every image (recorderd/README.md "Write-back paced by the card writer"). `writeback=paced` (the default) or `writeback=kernel` is passed on as `--writeback`: whether recorderd's card writer paces its own write-back or leaves it to the kernel, as before. The launcher always passes it: a `recorderd run` that gets no `--writeback` (an older launcher, a start by hand) leaves the write-back to the kernel, because nothing has set the dirty limits for pacing then. `writer_mb=N` (a whole number from 16 to 64) is passed on as `--writer-mb`: the megabytes of video the card writer's queue may hold before whole GOPs are left out of the files; without the key 40 when paced and 32 with the kernel's write-back. `vm_dirty=` sets the kernel's dirty limits for the boot, after rcS has set the stock ratios: `bytes` is `vm.dirty_background_bytes` 2 MiB and `vm.dirty_bytes` 6 MiB (the default with `writeback=paced`), `ratio` is the stock 5 and 20 (the default with `writeback=kernel`, so that one line is the recorder of before), and `BG_KB,LIMIT_KB` is any other pair in KiB (whole numbers, the first below the second, the second from 1024 to 999999). dtt-recorderd logs what it set; a value it does not take is said there and the default stays. All three are read when recorderd starts, so a change needs a reboot. cardv boots keep rcS's ratios. The comparison's four lines, each with `recorder=recorderd` and the `sd=` of the run: nothing (paced, bytes); `writeback=kernel` (kernel, ratios: before S15); `writeback=kernel` with `vm_dirty=bytes`; `vm_dirty=ratio` (paced with the ratios).

One more key of that file, honoured in every image too, says how recorderd copies the encoded frames out of the encoders' buffers (recorderd/README.md "Cached ring read"): `venc_read=cached` (through a cached mapping of the buffer, its cache lines dropped before and after every read; what recorderd does without the key), `venc_read=direct` (from the mapping the encoder hands out, which is not cached; the read of before, 30 MB/s) or `venc_read=verify` (cached, and every such byte read again the direct way and compared: for a check on the camera, it costs both copies). It is passed on as `--venc-read` and read when recorderd starts; dtt-recorderd logs it, and a value that is not one of the three is said there and recorderd's own choice stays. `venc_layout=` (passed on as `--venc-layout`) says how it finds the NAL units in those frames (recorderd/README.md "NAL units without a scan"): `trust` (from the encoder's packs, checked by a scan now and then; what recorderd does without the key), `scan` (every byte is searched) or, in lab images only, `verify` (every byte searched and compared with what the packs say).

`tune=KEY=VALUE[,KEY=VALUE...]` in the same file, in every image, sets the switches of the CPU work (recorderd/README.md "Switches for the CPU work"), for example `tune=ae=pace,display_fps=15`: `ae` (`off`, `count`, `pace`, `rest`), `display_fps` and `display_off_fps` (5 to 30), `engine_batch_ms` (0 to 100), `mic_idle` (0 or 1), `feed_batch_ms` (0 to 100). Without the line the list is `ae=rest,engine_batch_ms=100,mic_idle=1,feed_batch_ms=100`; a line replaces all of it (`tune=ae=off`: everything off). dtt-recorderd passes the list on as `--tune` if it knows every key and value in it; otherwise it says so and passes nothing, and recorderd's own choice stays. Read when recorderd starts. In a bench run (`lab_card_stall=on`, or the lab launcher) the socket op `lab_tune` changes them while recording.

In this boot powerd runs with `/etc/dtt/powerd-recorderd.json` (`stock_recorder` off: parking, ignition and power-loss shutdown, recorderd closing its clips first, heat steps acted on), and dtt-recorderd unmounts `/misc` after the bring-up (only cardv reads it; lfs exits, about 1.2 MB). recorderd drives the panel itself in this boot (`run --display`, G2: cardv's MI_DISP set-up from an MI trace, the shell over the live front picture; the picture-in-picture layouts show the front until the rear inset is traced; `display_rear=on` in `/data/recorder` passes `--display-rear`, the rear full screen for the shell's rear viewer, off until it passes RECORDERD-VALIDATION V8r). Missing in a recorderd boot until the gaps close (docs/RECORDERD-VALIDATION.md): the stock sounds and voice prompts (G3: recorderd serves only speedcamd's alerts, `run --audio-socket /tmp/recorderd-audio.sock`, speedcam/README.md "recorderd audio socket"), the G5 leftovers (the shell's settings pages list cardv's ids), and a card inserted after boot (G8: nothing mounts it).

## Screen UI

The DTT OS shell is the screen UI in every image (shell/README.md); the stock UI (`zkgui`) is no longer started. services.toml:

| Service | What it does |
|---|---|
| `powerd` | `shell powerd`: the heat power-off and the IP6303 watchdog feed, the stock UI's two system jobs (powerd/README.md "Phase 1 on the camera") |
| `stockbridge` | `shell stockbridge`: the Phase 1 feeds the shell reads, from cardv's files and netd (shell/README.md "Phase 1 data path") |
| `ui` | `/usr/sbin/dtt-ui`: waits for cardv's display and first recording (as stock demo.sh did for the stock UI), sends cardv `disp start` (its live view replaces the boot logo, docs/CAMERA-ISSUES.md U13; the write gives up after 2 s if cardv does not read its FIFO), then `exec`s `shell run` (no `sh` stays resident) |

**Fail-safe: plain live view.** `ui` is not critical, so a UI failure never resets the board or touches cardv. Whenever the shell ends, `/dev/fb0` is zeroed (alpha 0 in every pixel format, both pages), so the panel shows cardv's live view alone. The shell does it itself on every way out (`shell/src/device.rs` `guard_overlay`): an error return, a panic (hook), SIGABRT, SIGSEGV, SIGBUS, SIGILL, SIGFPE (cleared in the handler, then the default action), and SIGTERM, SIGINT or SIGHUP (the loop stops, the overlay is cleared, then the process ends by that signal). Only SIGKILL (the supervisor's stop after 10 s, the OOM killer) leaves the last frame, which the next start draws over. So `dtt-ui` `exec`s the shell instead of waiting as a `/bin/sh` (about 150 kB) to run `dd` afterwards; any exit other than a requested stop is a failure and the supervisor restarts it. After 3 starts in a row that do not stay up for 120 s (`stable_s`, `max_failures`) the supervisor stops restarting it (`state: failed`): the live view stays and cardv keeps recording. `dtt-supervisor ctl restart ui` tries again.

What the stock UI did that nothing does now (docs/CAMERA-ISSUES.md S10): power-off on power loss, on ignition off, on low battery and when the card is removed (powerd has the first three, off until an unplug test); parking mode (cardv's parking recording is driven from the UI); the settings it pushed to cardv at start, such as the speaker volume (cardv's stays off, so no stock sound plays); its setup screens and its app pairing. The power key switches the camera off when held 3 s in the shell (U15). The shell covers the rest of the screen (shell/README.md).

## SD card access

In Phase 1 the stock `cardv` (root) mounts the card at `/mnt/mmc` itself. With vfat defaults, files are world-readable, so camweb (group `media`) can list and download. Deleting needs write access, so the mount options must give group `media` write access (`gid=media,umask=0002`). PHASE0: find where cardv mounts the card and whether it can be pre-mounted with those options. Otherwise camweb's delete and `format_sd` need a root helper. That would be a small supervisor-run service with a socket that allows only those two operations.

## GPL and other copyleft in the image

From `os/out/legal-manifest.csv` (Buildroot `legal-info`, target packages):

| Package | Version | Licence | Notes |
|---|---|---|---|
| busybox | 1.38.0 | GPL-2.0 (+ bzip2-1.0.6 for its bzip2 code) | unmodified; config fragment `board/a800s/busybox.fragment` |
| mtd-utils | 2.3.1 | GPL-2.0 | `ubiattach`, `ubimkvol`, `ubirmvol`, `ubinfo` |
| uboot-tools | 2026.07 | GPL-2.0+ | `fw_printenv`/`fw_setenv` |
| linux-headers | 4.9.337 | GPL-2.0 (with syscall note) | headers only, nothing linked |
| gcc runtime (`libgcc_s`, `libatomic`) | 15.3.0 | GPL-3.0 with GCC Runtime Library Exception | |
| libnl | 3.12.0 | LGPL-2.1+ | dynamically linked by hostapd, wpa_supplicant, iw |
| `dtt_flash_cpu.ko`, our kernel module | with the image | GPL-2.0 | "Our kernel modules" below |
| skeleton-init-common, skeleton-init-sysv | Buildroot 2026.11 | GPL-2.0-or-later | Buildroot's base rootfs files and init scripts (Buildroot itself is GPL-2.0) |

Non-copyleft:

| Package | Licence |
|---|---|
| musl | MIT |
| hostapd, wpa_supplicant | BSD-3-Clause |
| iw | ISC |
| dropbear (lab images only, `DTT_DEBUG_LAB=1`; never in a release image) | MIT, BSD-2-Clause and others |
| our binaries | MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`) |

Every release carries the corresponding source as `dtt-dashcam-X.Y.Z-sources.tar` (about 250 MB, uncompressed tar of compressed archives). `board/a800s/legal-sources.py` writes it in the build container right after `make legal-info`, from `output/legal-info`:

| In the tar | What |
|---|---|
| `SOURCES.md` | the package table (version, licence, archive, SHA-256, patches) and how to rebuild |
| `sources/<package>-<version>/` | the upstream archive, Buildroot's patches and hash file of every target package whose licence is GPL or LGPL |
| `licenses/` | the licence files of every target package |
| `buildroot.config`, `manifest.csv`, `legal-info.sha256`, `README` | Buildroot's configuration and legal-info files |
| `buildroot/buildroot-2026.11.tar.xz` | Buildroot itself (GPL-2.0): the skeleton and init scripts in the image come from it |
| `dtt-os/` | this directory (the BR2_EXTERNAL tree) without `out/` |
| `configs/busybox.config` | the busybox configuration the image was built with |

### Our kernel modules

`board/a800s/modules/` has kernel modules of our own, GPL-2.0 unlike the rest of the repository: they use kernel functions that only GPL modules may. `dtt_flash_cpu` is in every image (`rcS` loads it: [board/a800s/modules/dtt_flash_cpu/README.md](board/a800s/modules/dtt_flash_cpu/README.md)); so is `dtt_vstage`, which `dtt-recorderd` loads ([board/a800s/modules/dtt_vstage/README.md](board/a800s/modules/dtt_vstage/README.md)); `dtt_i2c_sleep` is in lab images only. The duties that come with giving someone the `.ko`:

- **Source, build files and licence text with it.** They are in the module's directory (its `.c`, `Kbuild`, `kernel.config`, `build.sh`, `Dockerfile`, `COPYING`), next to the prebuilt `.ko` in the repository, and `legal-sources.py` packs the whole of `os/` into `sources.tar` as `dtt-os/`. `SOURCES.md` names the directory. A release image carries `dtt_flash_cpu.ko` and `dtt_vstage.ko`: `tools/release/check-sources.py` refuses a release whose `sources.tar` lacks the source of either.
- Buildroot's `legal-manifest.csv` does not know our modules (they are not Buildroot packages). The kernel headers they are compiled with are named by address and SHA-256 in each module's `inside.sh`; to have everything in one place, add `linux-4.9.84.tar.xz` (about 90 MB) with `legal-sources.py --extra`. The stock kernel itself stays on the owner's camera and is not ours to give.

The script fails if a GPL/LGPL package has no source or the tar is over GitHub's 2 GiB asset limit; the release workflow then checks the tar again with `tools/release/check-sources.py` against the released `legal-manifest.csv` and does not publish without it. Local builds make it with `DTT_LEGAL_SOURCES=1 os/build.sh`. The vendor files (stock kernel, glibc, vendor libraries) are not in our image; they stay on the owner's camera.

## Files

| Path | What |
|---|---|
| `external.desc`, `external.mk`, `Config.in` | the BR2_EXTERNAL tree (`DTT_A800S`) |
| `configs/dtt_a800s_defconfig` | the configuration |
| `package/dtt-bins/` | installs our prebuilt binaries (from `DTT_PREBUILT_DIR`): `dtt` and `recorderd` |
| `board/a800s/recorder-services` | makes recorderd's services file from cardv's ("Recorder switch"; `--lab` for `DTT_LAB_RECORDER`) |
| `board/a800s/rootfs_overlay/` | inittab, rcS, mdev.conf, `/etc/dtt/*` |
| `board/a800s/busybox.fragment` | busybox applets removed or added |
| `board/a800s/users.table` | service users and groups |
| `board/a800s/permissions.txt` | drops busybox setuid |
| `board/a800s/post-build.sh`, `post-image.sh` | the "must be gone" checks; slot.img and the size checks |
| `board/a800s/modules/` | our own kernel modules (GPL-2.0): source, build script, tests and the prebuilt `.ko` ("Our kernel modules") |
| `board/a800s/legal-sources.py` | the release's corresponding-source tar (`sources.tar`) from `make legal-info` |
| `docker/` | build container |

## Depends on Phase 0

- `/proc/mtd`, `fw_printenv`, and the stock `bootargs`: the console UART, `mtdparts`, and the initrd address and length.
- Whether `customer` has 9 MiB free at its end once the vendor image is rebuilt.
- Whether `/dev/watchdog` exists, and its timeout.
- What `/dev/apk_nand_protect` does: the stock `demo.sh` writes `2` to it before starting the recorder.
- Where and how `cardv` mounts the SD card, whether it opens network ports, and its FIFO stop command.
- Whether the stock kernel has `CONFIG_BLK_DEV_RAM`, which decides how it treats data after the initramfs.
- The RAM left for the 13.4 MiB ramfs next to the stock media stack.
