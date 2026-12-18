# NOT FOR FLASHING until Phase 0 passes

`slot.img` here is the DTT OS Phase 1 userland (os/README.md): a gzip cpio initramfs for one A/B slot, built by `os/build.sh`. It is in the test kit **for its size and for review only**.

- **Do not flash it. Do not copy it to the SD card.** Nothing in this kit can install it, and nothing should: there is no installer yet, and building one is blocked on Phase 0.
- It has never booted on a camera.
- The flash layout it assumes (slot A in `rootfs`, slot B in the last 9 MiB of `customer`, our variables in the U-Boot environment) is a **prediction** from the 2.2.31ww image, not a measurement of your camera.
- It needs a vendor squashfs built from your own firmware (`/customer`, with the stock recorder, libraries and Wi-Fi driver). The tool that builds it is not written yet.

Files: `slot.img`, `sizes.txt` (size against the budgets, from the build), `BUILD.txt` (sha256, commit, binaries inside), `legal-manifest.csv` and `legal-host-manifest.csv` (Buildroot `legal-info`: the GPL and LGPL packages and their licences, os/README.md "GPL and other copyleft in the image").

## The gate: Phase 0 steps that must pass first (docs/PHASE0.md)

Every one of these, recorded in the Results section of docs/PHASE0.md:

1. **Step 1, label check.** Model A800S, FCC ID 2AOK9-A800S, rear camera present; and from `info/`: `uname` 4.9.84 and `lsmod` with `mhal`, `imx415_MIPI`, `tp9950_MIPI`. Otherwise this image is for a different board.
2. **Step 3, backup.** `phase0/out/<date>-backup/DONE` says `RESULT=PASS`, with `size N/N rc=0 ok` for every partition.
3. **Step 4, verify.** `phase0-host verify` prints `RESULT: PASS`, and the backup exists in two places off the card and off the repo.
4. **Step 5, layout.** The real `/proc/mtd`, offsets, UBI volumes and used extents are recorded. Every difference from the predicted table (PHASE0.md step 5, os/README.md "Flash layout") must be carried into `os/board/a800s/rootfs_overlay/etc/dtt/layout.toml` and the updater's boot script, and this image rebuilt, before any install is designed. In particular: KERNEL, RECOVERY and `rootfs` offsets and sizes, the `customer` size and whether its last 9 MiB are free, the UBI partition, and the `bootcmd` read lengths (0x240000 kernel, 0x780000 rootfs).
5. **Step 6, budgets.** Recording 4K + 1080p with the screen on: min MemAvailable ≥ 80 MB (this image unpacks to about 13.4 MiB of RAM), idle CPU avg ≥ 25%, NTC max < 80 °C.
6. **Step 7, unconfirmed items**, the ones os/README.md "Depends on Phase 0" lists: `fw_printenv` (`bootcmd`, `bootargs`, the console UART, `mtdparts`, initrd address and length, a single env copy at `/dev/mtd5`), the kernel config (`CONFIG_BLK_DEV_RAM`, if `config.gz` exists), `/dev/watchdog`, how `cardv` mounts the card and which ports it opens.
7. **Step 8, the SD recovery test (D14).** The vendor `FW_DR2800.bin` + `FORCEUPD.txt` path was run on purpose, the camera came back, and `phase0-host compare` reported `0 unexpected difference(s)`. This is the path back to stock if a Phase 1 install goes wrong, so it must be proven on this camera first.

Even with all of these passed, the image is still not installable: the first install (os/README.md "First install") has to be designed against the measured layout, the vendor squashfs tool written, and U-Boot's acceptance of an image without the boot-chain sections tested (PLAN §8). Any install will write only `customer`, `rootfs` and the U-Boot environment, and never IPL, IPL_CUST, UBOOT, CIS or KEY_CUST.
