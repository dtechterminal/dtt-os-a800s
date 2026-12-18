# Phase 0 tools

Scripts for the Phase 0 checklist in [docs/PHASE0.md](../../docs/PHASE0.md) (PLAN §9): back up the flash, record system facts and measure CPU, RAM, SD and heat while the stock recorder runs. Nothing here writes to the camera's flash.

Status: tested against a fake camera tree on macOS (`sh`, `dash`), on busybox 1.36 ash (alpine container) and on the camera's own busybox 1.20.2 (emulated ARMv7, from an extracted rootfs). First real run on 18 Dec 2026 (owner's A800S, firmware 1.0.19ww): `backup` dumped mtd0–mtd11, then stalled while hashing the 62 MiB `mtd11` on the camera; `rawpull.sh` finished the rest over Wi-Fi (docs/PHASE0.md Results).

| File | Runs on | Use |
|---|---|---|
| `phase0.sh` | camera | Read-only collector: `info`, `backup`, `sample MINUTES [SECS]`, `all MINUTES [SECS]`, `selfcheck`. Writes only to `/mnt/mmc/phase0/out/<date>-<mode>/`. |
| `autorun_phase0.sh` | camera | One-shot launcher for the 350d firmware's SD autorun. Reads its arguments from `/mnt/mmc/phase0/run.txt` (default `backup`). |
| `src/` (crate `phase0-host`) | computer | `verify` a backup, `summary` of the samples, `compare` two backups, `fwcheck` an SD update image, `net` for the network and CPU facts (PLAN §11 S1–S3). Rust; exit status 0 = PASS, 1 = FAIL, 2 = usage error. |
| `rawpull.sh`, `autorun_rawpull.sh` | camera | Serves raw reads of `mtd11`, `mtd12` and the UBI volumes on TCP ports (`tcpsvd` + `dd`, nice 19) for 60 min, so the computer does the hashing. Port list in the script header; connect to 9099 to stop. Reach it through a phone on the camera hotspot (`busybox nc 192.168.1.1 PORT`, check the SSID first: other networks use 192.168.1.1 too). |
| `tests/phase0.rs` | computer | Tests for all of the above (`cargo test`). |

## Safety

- `phase0.sh` greps its own source before it does anything and refuses to run (exit 3) if it contains a flash, UBI or env writing tool, a write redirect into `/dev`, `/sys` or `/proc`, a recorder control (the cardv FIFO, `nvconf set`), a power or module command, or `rm`. The pattern list is `FORBID` at the top of the script; each entry has one bracketed letter so the list does not match itself. The tests check that each forbidden line is refused, under `sh`, `dash` and busybox ash.
- A second list, `FORBID_NET`, refuses network changes: `iptables`/`ip6tables` with an option or input, `iptables-restore`, `nft`, `hostapd_cli`, `wpa_cli`, hostapd or wpa_supplicant started with a config, `ifconfig … up/down`, `ip link/addr/route … set/add/del/flush`, `iw … set/del/connect/add`, `kill`/`killall`/`pkill`, `udhcpc`/`udhcpd`, `ifup`/`ifdown`, `sysctl`, `telnetd`, `tcpsvd`, `ftpd -…`, and the stock Wi-Fi scripts (`ApkAp.sh`, `ap.sh`, `sta.sh`, `net_toggle.sh`, `cfg_common.sh`, `cli`, `rf`, …). The tests feed both lists 68 forbidden lines.
- The network facts (`info`) are read-only. `hostapd`, `wpa_supplicant` and `iw` are run only with `-v`, to print their version. Their build options come from `strings`. iptables is never run: `command -v` only finds it. Sockets come from `/proc/net` and `/proc/<pid>/fd` links, and `netstat` only reads. The hotspot passphrase and SSID are never written, only their shapes (length, character classes, `digits-only`/`known-default`/`contracts-format`, and which stores hold the same value). `grep -r` never descends into `/tmp`, which holds the cardv control FIFO.
- This is a text check, not a sandbox: it catches mistakes and careless edits, not a command hidden behind a variable. Review changes to the script as well.
- Flash is read through the `/dev/mtdN` character devices with `dd` (read-only open). Each partition is read twice: once into the image and once more to hash the device, so an unstable read shows up. UBI volumes are read through `/dev/ubi0_N`. `nanddump` is in the busybox but is not used: OOB data is only useful with a chip programmer, and busybox 1.20.2 `nanddump` sends 0xFF without end after a bad block (seen on the owner's `mtd12`).
- Busybox 1.20 has no `ubinfo`. The UBI facts come from `/sys/class/ubi`.
- `fw_printenv` is run from `/etc/fw_printenv` (or `/config/bin/fw_printenv`). It reads the environment and nothing else. `fw_setenv` is the same binary under another name, and the self-check refuses any script that mentions it.
- The backup holds secrets: the Wi-Fi passphrase and settings in UBI, the root password hash in rootfs, and the SSH host keys in `customer`. It also holds 70mai firmware. Keep it on the owner's computer and never commit it.

## How to run

Copy the scripts to the SD card (FAT):

```
/autorun_phase0.sh          # from tools/phase0/
/phase0/phase0.sh
/phase0/run.txt             # one line, e.g. "backup" or "all 25"
```

Leave `config.txt` (350d settings) on the card and remove `autorun_camweb.sh`. The baseline has to be stock, and the 350d boot script *sources* each autorun file, so an `exit` in an older copy of `autorun_camweb.sh` (before 18 Dec 2026) stops any autorun file that sorts after it.

At power-up the launcher moves itself to `/Autorun_completed/` and runs `phase0.sh` in the background. Its output goes to `/phase0/last_run.txt`, and the run is finished when `/phase0/out/<date>-<mode>/DONE` exists.

With telnet (350d `config.txt`: `telnet=1`):

```sh
sh /mnt/mmc/phase0/phase0.sh info
sh /mnt/mmc/phase0/phase0.sh backup
nohup sh /mnt/mmc/phase0/phase0.sh sample 25 >/dev/null 2>&1 &   # survives the telnet session ending
```

On the computer, from the repo, with the card's `phase0/out/<folder>` copied somewhere outside the repo:

```sh
cargo run --release -p phase0-host -- verify  ~/a800s-phase0/20261220-101500-backup
cargo run --release -p phase0-host -- summary ~/a800s-phase0/20261220-103000-all [--replaced cardv,zkgui]
cargo run --release -p phase0-host -- compare ~/a800s-phase0/<before> ~/a800s-phase0/<after>
cargo run --release -p phase0-host -- fwcheck ~/a800s-fw/FW_DR2800.bin --env ~/a800s-phase0/<backup>
cargo run --release -p phase0-host -- net     ~/a800s-phase0/<any info/backup/all folder>   # S1-S3 and CPU
sh tools/phase0/phase0.sh selfcheck      # works on the computer too
```

## How to test

```sh
cargo test -p phase0-host                    # sh and dash (if installed)
PHASE0_DOCKER=1 cargo test -p phase0-host    # also busybox ash in alpine:3.20 (--network none)
PHASE0_ROOTFS=/path/to/extracted/rootfs cargo test -p phase0-host camera_busybox   # the camera's own busybox
docker run --rm -v "$PWD/tools/phase0:/mnt:ro" koalaman/shellcheck:stable -s busybox /mnt/phase0.sh /mnt/autorun_phase0.sh
```

`PHASE0_ROOTFS` points at a rootfs the owner extracted from their own firmware (never in the repo). The test runs `phase0.sh all` and the self-check of every forbidden line under that rootfs's `bin/busybox` (1.20.2 on the A800S), in a `linux/arm/v7` Debian container. It was run on 18 Dec 2026 with the 350d 2.2.31ww rootfs and passed.

Temp files go to `$PHASE0_TEST_TMP` if set, else the system temp folder. The tests build a fake camera (`/proc/mtd`, `/dev/mtdN` files with a valid U-Boot environment, `/sys/class/mtd` and `ubi`, temperatures, processes, stub commands). They run every mode through `PHASE0_ROOT` and `PHASE0_SD`, then check the following:

- the images match the fake devices byte for byte;
- `verify` passes, and fails on a flipped byte, a truncated image or a differing re-read;
- no Wi-Fi passphrase or SSID is collected, in any output file;
- the network facts: socket owners, netfilter absent or present, hostapd/wpa_supplicant keywords from `strings`, passphrase shapes and where the same value is stored, `auxv.bin`; that nothing but `-v` is ever run (stub programs record any other call); and the `net` report and its S1, S2 and S3 verdicts;
- `summary` gives the expected numbers on synthetic samples;
- `compare` flags a changed KERNEL;
- `fwcheck` accepts a good image and rejects a damaged one or one with a different installed PackTime.

## Evidence

- Camera userland facts come from the update-script header and rootfs of the 350d `FW_DR2800.bin` (PackTime `20260824145138`), checked outside the repo. They are cited in docs/PHASE0.md §Evidence: busybox 1.20.2 applets (`dd`, `sha256sum`, `md5sum`, `nanddump`, `tar`, `top`), `/etc/fw_env.config` = `/dev/mtd5`, autorun sourcing in `/bootconfig/bin/check_for_mmc.sh`, and the sysfs temperature paths in `libzkgui.so`.
- Temperature paths and the 85 °C cut-off: [docs/research/a800s-firmware.md](../../docs/research/a800s-firmware.md) §Heat.
- `phase0-host` is a port of the former `phase0_host.py` (D3: Rust only, 18 Dec 2026). Before the Python was deleted, both were run on the same 210 inputs (the test's synthetic samples, 80 randomised noisy sample files, fake-camera backups with damage, `compare`, `fwcheck` on test images and on the four images in `~/a800s-firmware/`, usage errors) and gave identical output and exit codes.
