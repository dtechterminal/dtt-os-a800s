# dtt-emu: the A800S in an emulator

`dtt-emu` runs a DTT OS SD image the way the camera would, on a copy of the
owner's own flash, and reports what worked. It is a host tool; nothing here
goes onto the camera.

| Stage | How it is emulated | Faithful to | Not covered |
|---|---|---|---|
| Flash | One file, 128 MiB SPI-NAND geometry (128 KiB blocks, 2 KiB pages, 64 B OOB), the camera's bad blocks. Built from the Phase 0 backup. | the owner's bytes in every partition, bad-block skipping | ECC, bit flips, SPI-NAND on-die ECC |
| U-Boot | Host model (`src/uboot.rs`): ENV0 with CRC, the SD update check and script on every power-on, `bootcmd` with U-Boot 2015.01's simple parser and its limits (`fwpack::uboot`: a command of 512 bytes or more refused, a `;`-token cut at 511 once expanded; either fails the boot or the SD update, where the camera would boot a cut command line), `nand read.e/write.e/erase.part`, `fatload`, `env export -t -s` / `env import -t`, `bootm` (uImage magic + CRCs; fails on `bootargs` over the 496 bytes 70mai's `bootm` copies, passes the kernel `bootargs` + ` Acc=0 gsnr=0 upd=0`; `initrd=` read with `memparse`). U-Boot's own `setenv PackTime` is applied after the script and never saved, as the owner's camera behaved (an image that left PackTime to U-Boot updated again on every power-on, 19 Dec 2026). | the commands our image and our boot script use; update rules from U-Boot's strings (PHASE0.md §8) | the real U-Boot binary; DC-power check; boot logo; where the real U-Boot applies its `setenv PackTime` |
| SD card | One raw image (`src/sd.rs`): MBR, one FAT32 partition from 1 MiB, written and read on the host with `fatfs`. It holds `FW_DR2800.bin` and stays in for every power-on. In the guest it is the second virtio disk (`vdb`, `vdb1`), named by `dtt.sdlog=vdb1,vdb` on the command line for the debug image's logger. | the card U-Boot reads, the card Linux mounts vfat | the SD host and its timing; on the camera the SD driver is a stock module loaded by `bringup.sh`, here the disk is there from the start |
| Kernel | Linux 7.3.9 for QEMU `virt` (Cortex-A7, 2 cores, 160 MiB: about the 110 MiB the camera leaves its userland, since this kernel is larger than the stock one). The stock uImage is checked by `bootm` but cannot run in QEMU (SigmaStar SoC). | the bootargs U-Boot passes, incl. `mtdparts=` and `ubi.mtd=` | the stock 4.9 kernel and its drivers |
| NAND in Linux | nandsim, patched (`kernel/patches/`): named `nand0`, no ECC (a data-only page program leaves the OOB as it was, as a real chip does), the flash file as backing store with every write durable at once. | partition names and numbers, MTD ioctls, mtdblock, UBI/UBIFS on the real UBI image | — |
| Write protect | The patch adds `/dev/apk_nand_protect`: it keeps the last value and logs every erase with that value and the process. `nandsim.protect_blocks=a-b,...` refuses those blocks unless the value is `0`. | that our code lowers it around its writes | what the real driver protects (unknown) |
| Watchdog | i6300esb, with `--watchdog` (off by default in `verify`); a reset ends QEMU and the next power-on goes through U-Boot again. | supervisor petting and reset | Off by default because cardv and zkgui cannot run here, so the supervisor would let it reset the board 300 s into every boot. |
| Userland | Our `slot.img` exactly as U-Boot loads it (the `initrd=` window), our rcS, supervisor and services. | everything of ours | SigmaStar hardware: cardv, zkgui and the Wi-Fi driver fail to start (no `/dev/mi*`, no SSV6x5x). After the first bring-up has run, `verify` stops cardv and the `ui` service through the supervisor and says so in the report: their crash loop reruns the bring-up and saturates the emulated CPU. |

Killing QEMU is a power cut: nandsim writes each page straight to the file.

The console is a command channel. Commands run under `cat | sh` with echo off.
Each command's output goes to a file and comes back with a per-line prefix, so
kernel and service messages on the same UART can't mix into results. Every line
sent is followed by empty lines: QEMU's UART holds the last few received bytes
until more arrive, and without the padding a command can sit unseen.

## Build the emulator kernel

```
tools/emu/kernel/build.sh       # Docker; output ~/a800s-dtt-build/emu/zImage
```

It downloads Linux (sha256 pinned from the signed kernel.org list) and applies
`kernel/patches/`. It builds `multi_v7_defconfig` with every module turned off,
plus `kernel/emu.config`. The only modules are nandsim, UBI and UBIFS, and the
build checks that set. A second pass puts `guest/preinit` and those modules
into the kernel's built-in initramfs.

`guest/preinit` runs first as PID 1. It loads nandsim on the flash file, and
UBI with the `ubi.*` parameters from the command line, as the camera's
built-in UBI does. Then it `exec`s the image's own `/init`. The initramfs also
holds `/dev/console`, `/dev/null` and `/dev/hvc0`, like a stock kernel's
default initramfs, because the stock rootfs ships an empty `/dev`. It is part of the
emulator kernel, never of `slot.img`.

## Run

```
cargo build --release -p dtt-emu
target/release/dtt-emu verify \
    --backup ~/a800s-phase0/20261218-combined --bad 186,768 \
    --image ~/a800s-dtt-build/image-…/FW_DR2800.bin \
    --kernel ~/a800s-dtt-build/emu/zImage --work ~/a800s-dtt-build/emu-run
```

`--bad` lists absolute erase blocks: MISC block 15 (186) and UBI PEB 65 (768),
from the Phase 0 dumps. The tool checks them against the per-partition counts
in `info/ecc_before.txt`.

`verify` takes these steps and writes `report.md` plus one `console-N.log` per
boot:

1. Builds the flash file from the backup.
2. Makes the SD card (`sd.img`) with the image on it, and runs the SD update.
   Checks the writes and the environment change (PackTime, the initrd
   variables and exactly the boot-slot variables the image's mode sets,
   tools/fwpack README "Boot slots"; `mtdparts` kept, and `bootargs` too, but for the
   media heap size the image's own script sets with `--mma-heap`), that
   ENV0 on flash records the image's PackTime, and that CIS, IPL, UBOOT,
   KEY_CUST, MISC and UBI are byte-identical afterwards.
3. Power-on 1, U-Boot: with the card still in, the update check must say
   "current image is updated, return!" (every power-on checks this). Then the
   boot: with an A/B image (`--boot-env ab`, the default) our `bootcmd` boots
   slot A at once (`dtt.slot=a`, `initrd=` of the exact slot length,
   `ROOTFS_B` in `mtdparts`); with `--boot-env stock`, 70mai's `bootcmd`.
   Then `bootm` and the initrd window.
4. Linux: partitions, mounts, device-node permissions, NAND protection,
   supervisor status, `dtt-updater status`. `/data` and `/pkg` must be bind
   mounts of the UBI volume `dtt` (`/data` noexec, `/pkg` not), `/pkg` the
   updater's and `/run/dtt-update` camweb's 12 MiB tmpfs, and our
   services must run (no SIGILL from the `cortex-a7` build). cardv never
   records here, so Wi-Fi and camweb start when their gate times out (20 s);
   the updater must be stopped after boot (on demand) and run after
   `ctl start updater`. The same for perfd (Performance): stopped after boot,
   then `ctl start perfd` (as camweb asks) gives a running perfd with
   `/tmp/perfd.sock` 0660 root:dtt-ctl that answers `perfd ctl status`.
   Navigation is an add-on (navd/README.md): `ctl start navd` must answer
   `not installed`. The
   shipping cardv exec has `--gps-mux`; QEMU has no GPS chip, so the mux must
   fall back (cardv keeps the UART) and leave no link or moved node. If the vendor image
   has `/customer/.dtt/voice/en.dttvoice`, camweb's startup log must name it as
   the built-in pack (by sha256); if not, it must report none.
5. `dtt-updater arm` with the k/m partition table of updater/README.md. After
   an A/B image it only checks: slot A matches and every variable is set
   already, so it must answer `"changed":[]` (no write).
   A debug image then has its SD log daemon checked while it runs (5a): in at
   least 15 of 30 seconds at most 2 processes are made (the snapshots of the
   first 10 minutes make their own every 5 s; the loop before made about 9
   every second), a copy pass runs every 5 s, a line appended to a stream is in
   the card log within 6 s, and `dtt-sdlog fast` copies every second while only
   the passes that appended run an `fsync`. The `fsync` calls themselves are
   counted by `tests/sdlog.rs`, which runs the daemon's copy pass in `sh` with
   a counting `fsync` and `ls` on `PATH`.
6. A clean reboot, then power-on 2 (our boot script if armed). `/data` must
   persist. A debug image (`DTT_DEBUG_SDLOG=1`, os/README.md) must have left
   `/dtt-log/boot-1.txt` on the card. It must hold the rcS steps, cardv's own
   output and how it ended, cardv-wrapper's GPS mux line, `ctl status`, the
   system snapshots, and none of the camera's passphrases. Its last line must
   say that the daemon wrote "clean shutdown" within 2 s of `dtt-sdlog stop`,
   and the line appended in 5a must be in it. Before the reboot,
   perfd must have exited on its own after 120 s idle and stayed stopped.
7. A power cut during a `/data` write, then power-on 3. `/data` must mount. A
   debug image must have written `boot-1` to `boot-3`. cardv is stopped before
   camweb's first start here: camweb must still start (20 s fallback), restart,
   and the updater and perfd must start on request, with cardv left stopped.

7b. (Without `DTT_EMU_UPDATE`.) The recorder of the image as shipped, power-ons 4 to 6. Every
   other boot has `dtt_emu.recorder=cardv` on its command line: preinit then turns the image's
   `by_default = true` (supervisor/README.md "Recorder switch") off in RAM, because recorderd
   ends at once without the camera's hardware and reboots the board. Here it stays on: two
   starts in a row must run recorderd and end in a reboot, and the third must have cardv as
   its recorder, with `2` and the image's version in `/data/recorder.attempts`.

With `DTT_EMU_NAVD=<os/out/navd>` in the environment, `verify` also puts that program where the
updater puts the navigation add-on, and starts it: it must run as `navd`, on `/tmp/navd.sock` 0660
navd:dtt-nav, which camweb and speedcam can write to and netd cannot.

With `DTT_EMU_UPDATE=<file.dttpkg>` in the environment, `verify` also installs that slot package,
the way an app update goes (first run on 22 Dec 2026: installed into slot B, booted on trial and confirmed).
The package must be signed with a key the image under test trusts and have a higher counter: a
release package on a lab image, or one made with a lab key on an image built with
`DTT_RELEASE_PUBKEYS` (updater/README.md). It is the only test of `MtdFlash` before a camera.

- 7a, third boot: camweb's user stages the package in `/run/dtt-update`, the updater's user
  verifies and installs it on `/dev/mtdN` (nandsim): erase, write, read-back, the environment
  write. An old override in `/pkg/b/bin` must be gone, and a boot check before the reboot must
  leave the trial at `b3`.
- 8: on the flash file, only ENV0, MISC, `customer` (its last 9 MiB are slot B) and UBI may have
  changed, the vendor image is kept and slot B holds the package's image. Power-on 4 boots slot B
  on trial; the updater confirms it (by hand, since cardv never comes up here), and U-Boot's next
  power-on boots slot B as the confirmed one.

The card's logs are copied to `sdlog/` in the work directory.

Debug images (fixed 20 Dec 2026): step 4 used to wait for cardv's exit 139 before parking it.
The current vendor image's cardv (no ADAS data) no longer crashes early; it runs until its UI
authorization check reboots the emulated board, about 27 s in, which broke the console channel
for every later check (lab9, lab16a). Debug images are now parked like normal ones, once camweb
has started on its 20 s fallback, and the SD log check takes cardv's own output and any end
the wrapper reports (`cardv exited (143)` when parked).

### The stock baseline

```
target/release/dtt-emu stock \
    --backup ~/a800s-phase0/20261218-combined --bad 186,768 \
    --kernel ~/a800s-dtt-build/emu/zImage --work ~/a800s-dtt-build/emu-stock [--settle 90]
```

`stock` powers on the owner's flash exactly as it is, with no SD card, then
does a clean `reboot` and powers on again. It checks the partitions and the
stock mounts (`/customer`, `/config`, `/misc`). It also checks that a stock boot
leaves CIS, IPL, UBOOT, ENV0, KERNEL, RECOVERY and rootfs untouched. The report
lists processes, erases, and the console errors that come from missing
SigmaStar hardware and 4.9.84 modules. Run it first: anything that fails under
both stock and our image is the emulator, not us.

The stock inittab gives no console shell, and the stock cardv reads the serial
console. So for this mode the emulator kernel's preinit (`dtt_emu.shell=1`)
opens a root shell on a virtio console (`hvc0`, a Unix socket on the host,
`shell-N.log`) that nothing in the firmware reads. The flash is not touched by
the harness.

With `--image FW_DR2800.bin` (a test image in our update format that keeps
the stock userland, such as "stock + logger": the stock kernel, a stock rootfs
plus a logger, the stock `customer.es`), `stock` first runs U-Boot's SD update
from a card that then stays in. The update must run without `FORCEUPD.txt`,
write only KERNEL, RECOVERY, rootfs and customer, and save its PackTime. Then
both power-ons must say "current image is updated, return!", and Linux gets the
card as `vdb` (`dtt.sdlog=vdb1,vdb`). Pack such images with `--boot-env stock`:
the stock userland is what 70mai's `bootcmd` boots, and the report checks the
environment against whichever mode the image has. If the rootfs carries
`etc/init.d/dtt-stocklog`, its `dtt-log/stock-boot-<n>.txt` is read back after
each boot (sections, fw_printenv PackTime, heartbeat schedule, no passphrases)
and copied to `sdlog/`. Stock 2.2.31ww reboots the emulated board about 25 s
into every boot ("Ui auth error": the UI authorization fails without the
SigmaStar hardware, with an unmodified stock rootfs too). So in this mode the
harness stops cardv and zkgui (SIGSTOP) as soon as they start, and the report
says so. Use `--settle 660` to see the logger switch from 5 s to 30 s at
uptime 600.

The stock 2.2.31ww SD image is not emulated. Its script rewrites CIS, IPL and
UBOOT (`writecis`) and erases and recreates UBI (`ubi part/create/write`),
which the U-Boot model does not implement.

Other commands: `flash`, `sd-update`, and `boot`. `boot` is interactive: the
console is on your terminal, and Ctrl-A X quits.

The backup, the flash file and the run directory contain the owner's secrets
and 70mai content: keep them under `~/a800s-dtt-build/`, never in the repo.
