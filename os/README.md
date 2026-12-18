# os/: DTT OS Phase 1 userland (Buildroot external tree)

Builds the Phase 1 root filesystem for the 70mai A800S (SigmaStar SSC8629G, Cortex-A7, ARMv7 hard-float), PLAN §4 and §9 Phase 1. The image boots on the **stock kernel (Linux 4.9.84)**, which stays until Phase 5. The output is one gzip cpio initramfs, `slot.img`, which is what one A/B slot holds (updater/README.md).

**Phase 0 has not run.** Partition offsets, sizes and the environment are predictions from the 2.2.31ww image (PHASE0.md §4). Nothing here has booted on a camera. Lines marked PHASE0 depend on it.

## Build

Docker is required; nothing else is needed on the host. Tested on macOS arm64 (Docker 29.8, 10 CPUs). It should also work on any Linux x86-64 or arm64 host with Docker; the release workflow uses ubuntu-24.04.

```sh
os/build.sh                      # cargo-builds our ARMv7 binaries, then Buildroot in Docker
DTT_SKIP_CARGO=1 os/build.sh     # reuse os/out/bins
DTT_RELEASE_VERSION=1.2.0 DTT_RELEASE_COUNTER=42 os/build.sh   # release identity (/etc/dtt/release.json)
DTT_REQUIRE_ALL=n os/build.sh    # allow a missing binary (layout tests only; never a release)
```

1. `cargo build --release --locked --target armv7-unknown-linux-musleabihf -p dtt-supervisor -p dtt-updater -p camweb -p netd`. These are static musl binaries linked with `rust-lld`, so no cross C toolchain is needed. They are copied to `os/out/bins/`.
2. `docker build` of `os/docker/Dockerfile` (Debian trixie-slim plus Buildroot's host packages, user uid 1000).
3. In the container (`os/docker/inside.sh`), Buildroot 2026.11 is downloaded and checked against its SHA-256. The SHA-256 is taken from `buildroot-2026.11.tar.xz.sign`, signed by the Buildroot release key, and pinned in `build.sh`. Then the steps run in order:
   1. `make dtt_a800s_defconfig`
   2. `make`
   3. `make legal-info`
4. Buildroot's tree, downloads and output live in the Docker volume `dtt-os-br` (about 5.5 GB). The first build took 19 minutes; a rebuild after changing our binaries takes about 1 minute.

Output in `os/out/` (git-ignored):

- `slot.img`: the initramfs padded to 2048-byte pages
- `rootfs.cpio.gz`
- `sizes.txt`
- `legal-manifest.csv` and `legal-host-manifest.csv`

The build fails if the image is over the slot maximum. It also fails if `post-build.sh` finds anything that must be gone (below).

## What is in the image

| | |
|---|---|
| C library | musl 1.2.6, Buildroot toolchain (GCC 15.3), Cortex-A7, NEON-VFPv4, EABIhf, `-Os`, SSP strong, full RELRO, `_FORTIFY_SOURCE=2`. Kernel headers 4.9.337 (matches the stock 4.9 ABI) |
| Init | busybox init + mdev; `dtt-supervisor` starts every service (supervisor/README.md) |
| busybox 1.38.0 | default applets minus the network servers and flash writers listed below; plus `udhcpc` and `udhcpd`. Not setuid (`board/a800s/permissions.txt`) |
| Wi-Fi | hostapd 2.12 and wpa_supplicant 2.12 (nl80211, WPA3-SAE, no EAP server, no VLAN), iw 6.17, libnl 3.12, OpenSSL 3.5 (the legacy provider is removed) |
| Flash | mtd-utils `ubiattach`, `ubimkvol`, `ubirmvol`, `ubinfo` only; uboot-tools `fw_printenv`/`fw_setenv` |
| Ours | `/usr/bin/dtt-supervisor`, `cardv-wrapper`, `dtt-updater`, `camweb`, `netd` |
| Config | `/etc/inittab`, `/etc/init.d/rcS`, `/etc/mdev.conf`, `/etc/dtt/services.toml`, `/etc/dtt/layout.toml`, `/etc/dtt/release.json`, `/etc/fw_env.config` |

**Gone, enforced by `post-build.sh`** (the build fails if any is present):

- telnetd and telnet; every SSH server, and any SSH host key or configuration (the stock image ships one shared host key)
- ftpd, tftpd, httpd, inetd, tcpsvd, udpsvd, `nc -l`
- `devmem`
- `flash_erase`, `flash_eraseall`, `flashcp`, `nandwrite`, `nanddump`, `mtd_debug`, `flash_unlock`, `ubiupdatevol`

Only `dtt-updater` writes flash, and only the slot partitions and ENV (updater/README.md "Boot-chain refusal").

**Serial console** is the debug path: `console::askfirst:-/bin/sh` on the stock UART. Physical access already means full control (PLAN §11 S8). PHASE0: the UART device and `console=` value come from the stock `bootargs`; this tree does not change them.

## Sizes against budgets

Measured on 18 Dec 2026 (`tools/testkit/build.sh`, commit after `9893ba7`). The image contains dtt-supervisor, cardv-wrapper, dtt-updater, camweb and netd. The first build, without netd, was 6,567,936 B.

| | Size | Budget | Headroom |
|---|---|---|---|
| `slot.img` (compressed, read by U-Boot) | 6,975,488 B (6.65 MiB) | stock `bootcmd` read 0x780000 = 7,864,320 B | 868 KiB |
| | | slot maximum 0x900000 minus 2 erase blocks = 9,175,040 B | 2,148 KiB |
| Unpacked initramfs (ramfs, in RAM) | 14,080,512 B (13.4 MiB) | — | counts against the RAM budget (PLAN §7) |
| Kernel | stock uImage 0x215217 B | 0x240000 read by `bootcmd` (unchanged, D4) | 175 KiB |

Largest items, uncompressed:

| Item | Size |
|---|---|
| `libcrypto` | 3.4 MB |
| camweb | 1.8 MB |
| hostapd | 1.2 MB |
| wpa_supplicant | 1.1 MB |
| dtt-updater | 0.9 MB |
| busybox | 0.9 MB |
| `libssl` | 0.8 MB |
| dtt-supervisor | 0.6 MB |
| netd | 0.6 MB |
| cardv-wrapper | 0.4 MB |

A later saving is to build hostapd and wpa_supplicant as one multicall binary, or to share one Rust multicall binary.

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
| 10 | MISC | 0x1560000 | 0x480000 | stock boot logo; untouched |
| 11 | customer | 0x19E0000 | 53 MiB (of 62) | vendor read-only image (below) |
| 12 | ROOTFS_B | 0x4EE0000 | 9 MiB | **slot B**: new, the last 9 MiB of the stock customer partition |
| 13 | UBI | 0x57E0000 | 40 MiB | UBI: stock `edog`, `miservice`; new `dtt` (76 LEBs, 9.2 MiB; `/data` and `/pkg`) |

- **Splitting `customer`.** Only Linux sees it, through the `mtdparts=` in our `dtt_args`. U-Boot's own `mtdparts` variable is never changed; U-Boot reads slot B by absolute offset. Numbering up to `customer` is unchanged, so `fw_env.config` (`/dev/mtd5`) still holds. `ubi.mtd=UBI` attaches by name.
- **Proposed:** mark the boot chain read-only in the same kernel `mtdparts` (`...(IPL0)ro,...`). The kernel then refuses writes even from root.
- **`dtt`** is our one UBI volume, created by rcS on first boot. The owner's UBI has 81 free LEBs of 124 KiB next to the stock volumes, and `dtt` takes 76 of them. One UBIFS there has 6.2 MiB free. Separate `data` and `pkg` volumes on the same LEBs had 4.3 MiB, because each UBIFS keeps its own journal and index (measured in dtt-emu). rcS mounts the volume at `/run/dtt-vol` and bind-mounts its `data` directory at `/data` (`nosuid,nodev,noexec`) and its `pkg` directory at `/pkg` (`nosuid,nodev`). Then it unmounts `/run/dtt-vol`, so no exec mount reaches `/data`'s files. `/data` and `/pkg` share the free space.
- **Keys and data (S6)** live only in `/data` on the `dtt` volume (`nosuid,nodev,noexec`). Each service has its own 0700 directory: `/data/camweb` (device key, client keys, `camera_id`), `/data/netd` (hotspot passphrase), `/data/updater`. Nothing secret is ever on the SD card (FAT, removable).
- **`/pkg`** (exec allowed) holds service-scope updates per slot: `/pkg/<a|b>/bin/<name>`.
- **`miservice`** stays mounted at `/config`. The stock `cardv` reads its settings there (`nvconf`, CONTRACTS "Phase 1 only").

## Vendor image (never distributed)

Phase 1 still runs the stock recorder (`cardv`), its kernel modules and libraries (glibc 2.30), the stock UI (`zkgui`, which holds the overheat power-off) and the Wi-Fi driver. These are 70mai's files. They are **never committed, never in a release, never built in CI** (D9).

The owner builds one read-only squashfs on their own computer from their own firmware. It is mounted at `/customer`:

- the stock `customer` partition content (`/customer/...`, as the stock paths expect)
- `/customer/.vendor/lib`: the stock rootfs `/lib` (glibc, vendor libraries)
- `/customer/.vendor/bootconfig`: the stock `/bootconfig` (modules, ISP files, encoder firmware, `cardv`)
- `/customer/.vendor/bin/lfs`: the stock littlefs FUSE program; `bringup.sh` mounts MISC (`/dev/mtdblock10`) at `/misc` with it, as stock rcS does, because cardv and zkgui read `/misc/config.ini` and the factory test files there
- `/customer/.vendor/bringup.sh`: the module loading and device setup from the stock `demo.sh`, without starting anything that listens on the network
- `/customer/.vendor/wifi-driver.sh`: the driver loading from `checkModule()` in the stock `/customer/wifi/ApkAp.sh`
- `/customer/.dtt/voice/en.dttvoice`: the built-in voice pack (CONTRACTS "Voice prompts"), when the image is built with `--voice`. It is on flash for both slots, so it costs no RAM in the ramfs

`tools/fwpack` builds this image from a stock update image and packs the SD update image (tools/fwpack/README.md).

Our image provides `/bootconfig` → `/customer/.vendor/bootconfig` and `/lib/ld-linux-armhf.so.3` → the vendor loader as symlinks, so the stock binaries run unchanged next to musl.

PHASE0: the tool that builds this squashfs (a `fwtool` subcommand, reading the owner's `FW_DR2800.bin`) is not written yet. Its size must fit 53 MiB: the stock customer squashfs uses 39.2 MiB, and the vendor `/lib` plus `/bootconfig` are about 14 MB unpacked before compression.

## First install (outline only; PHASE0)

Not designed in detail until Phase 0 confirms the layout. It must write only:

- `customer` (the vendor image)
- `rootfs` (slot A)
- ENV, through `dtt-updater arm`, which keeps the stock `bootcmd` in `dtt_stock_bootcmd`

It never writes IPL, IPL_CUST, UBOOT, CIS or KEY_CUST, and never uses a vendor flashing tool that does. Recovery stays the stock SD-card path (`FW_DR2800.bin` + `FORCEUPD.txt`, PLAN §8). That path restores the stock firmware and environment, including the stock `bootcmd`.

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

Non-copyleft:

| Package | Licence |
|---|---|
| musl | MIT |
| hostapd, wpa_supplicant | BSD-3-Clause |
| iw | ISC |
| OpenSSL | Apache-2.0 |
| zlib | Zlib |
| our binaries | no licence file yet |

Releases must ship or offer the corresponding source of the GPL and LGPL packages. `make legal-info` collects it under `output/legal-info/sources/` in the build volume. The vendor files (stock kernel, glibc, vendor libraries) are not in our image; they stay on the owner's camera.

## Files

| Path | What |
|---|---|
| `external.desc`, `external.mk`, `Config.in` | the BR2_EXTERNAL tree (`DTT_A800S`) |
| `configs/dtt_a800s_defconfig` | the configuration |
| `package/dtt-bins/` | installs our prebuilt binaries (from `DTT_PREBUILT_DIR`) |
| `board/a800s/rootfs_overlay/` | inittab, rcS, mdev.conf, `/etc/dtt/*` |
| `board/a800s/busybox.fragment` | busybox applets removed or added |
| `board/a800s/users.table` | service users and groups |
| `board/a800s/permissions.txt` | drops busybox setuid |
| `board/a800s/post-build.sh`, `post-image.sh` | the "must be gone" checks; slot.img and the size checks |
| `docker/` | build container |

## Depends on Phase 0

- `/proc/mtd`, `fw_printenv`, and the stock `bootargs`: the console UART, `mtdparts`, and the initrd address and length.
- Whether `customer` has 9 MiB free at its end once the vendor image is rebuilt.
- Whether `/dev/watchdog` exists, and its timeout.
- What `/dev/apk_nand_protect` does: the stock `demo.sh` writes `2` to it before starting the recorder.
- Where and how `cardv` mounts the SD card, whether it opens network ports, and its FIFO stop command.
- Whether the stock kernel has `CONFIG_BLK_DEV_RAM`, which decides how it treats data after the initramfs.
- The RAM left for the 13.4 MiB ramfs next to the stock media stack.
