# dtt-fwpack

Builds a DTT Dashcam SD update image (`FW_DR2800.bin`) on top of a stock 70mai A800S
image, and the vendor image (`/customer`) it needs. A host tool and a library;
the library also builds for `wasm32-unknown-unknown`, so the owner site builds
the same image in the browser (`web/`, below). Rust only: no squashfs-tools, no C.

Nothing this tool produces may be committed: the kernel and the vendor image are
70mai/SigmaStar content. The one file made with it that is published is the release's
`FW_DR2800.bin`, built by the release workflow (D29). Keep your own output under
`~/a800s-dtt-build/` or similar, outside the repo and out of cloud sync.

For a card for your camera, use `dtt-install` ([tools/install](../install/README.md)): it does all
of this in one step, with the options below that have run on a camera
(`--boot-env stock --mma-heap 0x10000000`). `pack`'s own default, `ab`, has not.

## Commands

```
dtt-fwpack vendor STOCK_FW_DR2800.bin OUTDIR [--voice en.dttvoice]
dtt-fwpack misc --stock STOCK_FW_DR2800.bin --file NAME=PATH... -o misc.img
dtt-fwpack pack --stock STOCK_FW_DR2800.bin --slot slot.img --vendor vendor.sqfs \
               [--misc misc.img] [--packtime YYYYMMDDhhmmss] [--boot-env ab|stock] \
               [--mma-heap stock|0xSIZE] -o FW_DR2800.bin
dtt-fwpack check FW_DR2800.bin
```

`vendor` reads the stock `customer.es` squashfs (`src/sqfs.rs`), cuts it down to
what the stock recorder needs, adds `/customer/.vendor` (os/README.md §Vendor
image) and writes `OUTDIR/vendor.sqfs`, all in memory (`src/tree.rs`). It also
writes the tree to `OUTDIR/tree/` for inspection. Every stock command prints
whether the stock image is one the owner site accepts (`sdcard::KNOWN_STOCK`);
the command line goes on with others.

| path | from |
|---|---|
| `.vendor/lib` | stock rootfs `/lib` (glibc, libfuse, the MI libraries) |
| `.vendor/bootconfig` | stock rootfs `/bootconfig` (kernel modules, cardv, ISP files), without its sounds and ADAS data, with links for the clip watermark (below) |
| `.vendor/bin/lfs` | stock rootfs `/bin/lfs`, the littlefs FUSE program for `/misc` |
| `.vendor/bringup.sh` | generated from stock `/bootconfig/demo.sh` plus the `/misc` mount from stock rcS |
| `.vendor/wifi-driver.sh` | generated from `checkModule()` in stock `/customer/wifi/ApkAp.sh` |
| `.vendor/SOURCE` | sha256 and PackTime of the stock image used |
| `.dtt/voice/en.dttvoice` | only with `--voice`: the built-in voice pack camweb and recorderd fall back to (CONTRACTS "Voice prompts") |

Generation is fail-closed: every stock line is classified as kept or dropped, and
an unknown line stops the build, so a new stock release cannot slip a new daemon
into our boot. `bringup.sh` loads modules and sets up devices only; cardv,
zkgui, telnetd and the stock Wi-Fi start are left out (dtt-supervisor starts
what we keep, see `os/board/a800s/rootfs_overlay/etc/dtt/services.toml`). The
dropped lines are listed in a comment at the end of the script.

The stock tree is cut down the same way (`src/vendor.rs`, `strip_customer` and
`strip_bootconfig`). Each removed entry is printed with its size:

| kept | why |
|---|---|
| `config`, `etc` | mount points |
| `modules` | kernel modules |
| `wifi/nvconf`, `wifi/cgi_config.bin`, `wifi/net_config.bin` | the settings store cardv, camweb and stockbridge use, and its two links to the RAM copies |
| `wifi/webserver/www/cgi-bin/{cgi,net}_config.bin` | factory defaults cardv and nvconf copy back on a reset |
| `wifi/lib/{cfg80211,mac80211,ssv6x5x}.ko`, `ssv6x5x-wifi.cfg` | the Wi-Fi driver `wifi-driver.sh` loads |

| left out | why |
|---|---|
| `UI` | the stock screen UI (zkgui). The DTT Dashcam shell draws the screen |
| `audio`, `audios`, `bootconfig/bin/Power_On.wav`, `scan.wav` | stock sounds. cardv plays none without the stock UI: its volume stays off ("ApkAddSound … but volume off" in every boot log) |
| `ssh`, `htop`, `i2c_read_write`, `riux32_r`, `riux32_w`, `gadget`, `bootconfig/terminfo`, `bootconfig/bin/riu_r`, `bootconfig/bin/wait_rec.sh` | stock debug tools and scripts nothing runs |
| the rest of `wifi` | the stock hotspot (hostapd, wpa_supplicant, iw, goahead and its web server with a TLS key shared by every unit, scripts, libnl). netd runs the hotspot with our own programs |

A top-level entry that is neither kept nor known as left out stops the build, and
so does a missing kept entry. The seven `bootconfig/bin/70mai*.bmp` watermarks
(the "70mai" cardv burns into every clip) are left out and replaced by symbolic
links to `/run/dtt/watermark/<same name>`: `/usr/sbin/dtt-watermark` points that
directory at the DTT OS logo or at blank bitmaps of the stock sizes
(`/usr/share/dtt/watermark/{dtt,off}`, drawn by `shell-sim --watermarks`) each time
cardv starts, following camweb's `watermark` setting (docs/API.md §10.1). The ADAS
data (`bootconfig/bin/adas.dat`, `adas/`) are left out: the camera's ADAS is not
used (owner, 19 Dec 2026). cardv still links `libADAS_LINUX.so` and `libadas.so`,
so those stay, and so does `apkkmsg`, which cardv starts.
Built from 2.2.31ww the image is 6,463,488 bytes (the same tree through
mksquashfs, as the command line did before: 6,467,584); with the whole stock
tree and only the English prompts it was 16,171,008.

`--voice` checks the pack with dtt-core's `voicepack::parse`, the camera's own
parser (format, the 1.5 MiB limit, every required clip, hashes, 16 kHz IMA ADPCM),
before anything else is done. The build stops if the stock tree already has a
`.vendor` or `.dtt` directory. Without `--voice` the image has no built-in pack and
the camera has no voice prompts until a phone installs one. The pack to give it
is `voice/packs/en.dttvoice` (`voicegen pack`, voice/README.md).

`pack` writes this update script and the three payloads, then the
`12345678#PackTime` / `MYMD5=` trailer U-Boot checks:

| section | payload | written to |
|---|---|---|
| `kernel.es` | stock uImage (≤ 0x240000, the bootcmd read) | KERNEL, RECOVERY |
| `rootfs.es` | our `os/out/slot.img` (≤ 0x780000) | rootfs (slot A) |
| `misc.es` (only with `--misc`) | littlefs image from `dtt-fwpack misc` (≤ 0x480000) | MISC |
| `customer.es` | vendor squashfs (≤ 0x2738000, the largest load U-Boot survives) | customer |
| `set_config` | — | the boot-slot variables (below), `setenv PackTime <the image's>`, then `saveenv` (initrd_high/size/block as stock) |

Unlike a stock image, ours never writes CIS, IPL\*, UBOOT\*, KEY_CUST or UBI and
never sets `bootargs` or `mtdparts`. It writes MISC only when given `--misc` (owner,
19 Dec 2026: our power-on logo, as the 350d custom builds change MISC). Every stock
update rewrites MISC as well, so stock firmware restores it. It does set `PackTime`, explicitly, right
before the final `saveenv`. U-Boot skips the update only when the card's
PackTime *equals* the env's (`strcmp`, disassembled from the 18 Dec 2026
UBOOT0 dump and stock 2.2.31ww U-Boot, 20 Dec 2026): an older PackTime is
installed too, so give every image a fresh one and never leave an old image
on the card. Stock U-Boot has a `setenv PackTime %s` of its own, but
where it applies it is unknown. The owner's camera (modded U-Boot 1.0.19ww)
ran the same update again on the next power-on, in a loop, with an image that
left it to U-Boot (19 Dec 2026). The camera keeps its own boot chain, its
factory data on MISC and `/config`. Its env already matches stock 2.2.31ww
(Phase 0 `fw_printenv`). `pack` reads the written file back and runs the
same checks as `check`.

`misc --stock STOCK.bin --file NAME=PATH…` builds that littlefs image (`src/lfs.rs`):
the stock image's MISC files with each NAME replaced, laid out as the stock one
(disk version 2.0, 128 KiB blocks, the directory in blocks 0 and 1, one block per
file, commits ending on 0x400). NAME must already be a stock MISC file. The
power-on logo is `boot0_480x854.jpg` (`config.ini` `[LOGO]` `m_sLogoFile0`, drawn
by the `bootlogo 0 0 0 0` at the start of the stock bootcmd); ours is
`os/board/a800s/misc/boot0_480x854.jpg`. `config.ini` and the rest come from the
stock image at build time and are never in the repository (D9). On the owner's
camera MISC holds exactly the 2.2.31ww stock files (read back 19 Dec 2026, same
sha256 as stock's `misc.es`), so the panel settings U-Boot reads are unchanged.
The output is checked by reading it back; littlefs-python 0.19.2 (littlefs 2.x)
reads every file of it identically, as it does the stock image.

`check` parses an image and verifies the trailer MD5 and file size, that every
payload lies inside the file, and that the script is made only of allowed lines.
Those are `fatload` to 0x21000000, `nand erase.part` / `nand write.e` to
KERNEL, RECOVERY, rootfs, MISC or customer, the three initrd `setenv`s, the
boot-slot block, `setenv PackTime` to the header's own value, and `saveenv`. It
also checks that the script ends with `setenv PackTime <header PackTime>` and
`saveenv`, that no line is longer than 480 bytes, and that the boot-slot block
is one contiguous run right before `setenv PackTime`, equal byte for byte (with
its `dtt_env.es` section in `ab` mode) to what `pack` writes for the one
`nand write.e … rootfs LEN` in the script (either mode). It then measures what
U-Boot will run on the environment the image leaves, in every trial state, with
U-Boot 2015.01's parser (`src/uboot.rs`): every script line, boot command and
expanded `;`-token within 480 bytes (U-Boot refuses 512 or more and cuts a token
at 511), every slot's kernel command line within 496 bytes (70mai's `bootm`
copies it into a 516-byte buffer to append ` Acc=0 gsnr=0 upd=0`), also for the
largest slot. It prints the mode, the values and the lengths
(`U-Boot limits: ok (longest script line …)`). `phase0-host fwcheck` is an
independent second check.

### Boot slots (`--boot-env`)

The SD install rewrites slot A (rootfs), so the script also resets the U-Boot
variables that choose the boot slot, in the same `saveenv` (`src/bootenv.rs`;
updater/README.md "SD install resets the boot slots" has the table of every
variable and who writes it). Whatever the camera's state (stock `bootcmd`, armed,
slot B confirmed, a trial pending), the next power-on boots the slot A just
written:

- `--boot-env ab` (default): exactly what `dtt-updater arm` writes, for slot A
  of the written length: `dtt_boot_a`, `dtt_boot_b`, `dtt_t_a1..3`,
  `dtt_t_b1..3`, `dtt_t_` (`echo`), `dtt_args` (the stock image's `setenv
  bootargs` line without `initrd=` and the first of two `loglevel=`, with
  `mtdparts=` and `ROOTFS_B` (sizes in k/m, `bootenv::MTDPARTS`) in place of
  `$(mtdparts)`, `panic=5` added), `dtt_a_bootargs` (slot A's whole kernel
  command line: `dtt_args initrd=528M,<length> dtt.slot=a`), `dtt_len_a` (the
  slot length, `0x…`), `dtt_slot=a`, `dtt_try` deleted and the A/B `bootcmd`.
  The camera is armed: slot packages install from the app. `dtt_a_bootargs` is
  about 490 bytes, more than any command U-Boot runs, so these variables are not
  `setenv` lines: they are a text block in the image's own section `dtt_env.es`
  (`name=value` lines, `name=` deletes, a NUL), and the script runs
  `setenv bootcmd '<70mai's>`, `fatload mmc 0 0x21000000 $(SdUpgradeImage)
  <size> <offset>` and `env import -t 0x21000000 <size>` (no `-d`). If the import
  does not run, 70mai's `bootcmd` still boots slot A.
- `--boot-env stock` (recovery): 70mai's own `bootcmd` (reads 0x780000 of
  rootfs, the path every camera booted before A/B), `dtt_len_a`, `dtt_slot=a`,
  `dtt_try` deleted, as plain `setenv` lines (only commands 70mai's scripts use,
  no section added). The camera is not armed. For a camera on which the A/B boot
  does not come up; the board's SD auto-upgrade runs before `bootcmd`, so it
  works whatever the environment holds.

Both keep `dtt_counter`, `dtt_floor` (anti-rollback), `dtt_len_b`,
`dtt_b_bootargs` and `dtt_stock_bootcmd`. The SD install erases all of `customer` in U-Boot's table,
which includes slot B, so slot B holds nothing until the next slot update.
Values with `;` or `$` are written as 70mai's script writes its `bootcmd`: with
an opening quote only, so U-Boot neither splits nor expands them.
`tools/emu/tests/emu.rs` runs the script through the U-Boot model and checks the
result against the updater's own `arm` (`slots::arm_changes`).

## Library, browser build and equivalence

The command line is a thin layer over the library (`fwpack`):

| module | what |
|---|---|
| `image` | parse, pack and check update images; `open_stock`, `verify_packed` |
| `sqfs` | squashfs 4.0 reader and writer (xz, 128 KiB blocks) |
| `tree` | the in-memory file tree the vendor image is built in |
| `vendor` | `vendor::build`: the stock customer tree to `vendor.sqfs` (the `vendor` command) |
| `lfs` | littlefs, `lfs::replace` (the `misc` command) |
| `sdcard` | `build_install` = `vendor` + `misc` + `pack --misc --boot-env stock --mma-heap 0x10000000` in one call, for `dtt-install` and the site; `check_install` (an image has exactly that boot set-up); `identify_stock` (a supported, unmodified 70mai image, with a plain reason when not); `check_ours` (an image may go on a card: writes only KERNEL, RECOVERY, rootfs, MISC, customer; never IPL, IPL_CUST, UBOOT, CIS, KEY_CUST) |
| `sdset` | the signed dash-cam SD set the owner site serves (`dtt-sdcard-set-v1`, updater/README.md) |
| `synth` | a synthetic stock image with no vendor bytes, for tests |

Supported stock images (`sdcard::KNOWN_STOCK`, by SHA-256 of the whole file):
2.2.31ww, PackTime 20260204112820, sha256 `82f36778…677ef5c` (the file the 70mai
app downloads as 2.3.31ww). Add a version only after it has been tested on the
camera. The site refuses every other file, naming the supported ones; the
command line warns and goes on.

**Why our own squashfs.** The squashfs crates that write images were checked on
19 Dec 2026 (`cargo info`): backhand 0.25.5 (MIT/Apache) depends on xxhash-rust,
which is BSL-1.0 (not on the allowed list, deny.toml), and its xz support is C
liblzma; fs-squashfs 0.3.0 pulls getrandom, tempfile, chrono and anyhow; the
others only read. `sqfs.rs` writes what the camera needs and nothing more: xz
through lzma-rust2 0.26.1 (Apache-2.0, pure Rust), one LZMA2 filter with a
128 KiB dictionary and CRC32 check (the kernel's squashfs-xz preallocates a
dictionary of the block size when the image has no compressor options, as
mksquashfs's images have none); files under 128 KiB and file tails in
fragments; a block stored raw when xz does not make it smaller; no export
table, no deduplication, no xattrs, every entry owned by root, mkfs time 0,
children sorted by name. The output depends only on the input: the same stock
image gives the same bytes on every host, at every optimisation level.

**Equivalence with the earlier mksquashfs build** (`tests/equivalence.rs`, on
the synthetic image; skipped where squashfs-tools are missing):
- `dtt-fwpack vendor` + `misc` + `pack --misc --boot-env stock --mma-heap 0x10000000` from the command line and
  `sdcard::build_install` give the same `FW_DR2800.bin`, byte for byte;
- `unsquashfs` reads our image as the tree we wrote (contents, types, link
  targets; modes, setuid included, and owners from `unsquashfs -lln`);
- an image `mksquashfs` makes of the same tree with the flags `vendor` used
  before reads back with `sqfs::read` exactly as ours does.

On the owner's 2.2.31ww (19 Dec 2026, local only, nothing kept), against the
mksquashfs build of api-core ac45a30 (logo watermark links, no ADAS data): the
two `vendor.sqfs` hold the same 209 entries with identical contents, types,
owners, sizes and link targets. Unsquashfs (squashfs-tools 4.7.5) lists 81
differences, all permission bits, all in the old image: 42 links stored 0755
(the macOS host's link mode; the stock and our seven watermark links have
0777) and 39 `modules/4.9.84/*.ko` stored 0755 (the host's umask dropped the
stock's group-write when the old build unpacked them; the new image keeps the
stock 0775). The kernel ignores link modes, and root reads both module modes.
The wasm build (`web/`) and the command line also gave the same
`FW_DR2800.bin` from it (synthetic slot and pictures), sha256 `35d7f6c5…`,
10,113,107 bytes, in 6.5 s in V8.

**The browser build (`web/`, crate dtt-fwpack-web).** `web/build.sh OUT` builds
`fwpack.wasm` (release, about 560 KB, no imports but `env.dtt_progress`),
`fwpack.json` (its SHA-256) and `release-keys.json` (the keys the site pins:
`DTT_RELEASE_PUBKEYS`; none gives `[]` and the site says "Not available yet".
The release key the updater trusts is in `updater/keys/release-pubkeys.txt`:
`DTT_RELEASE_PUBKEYS=$(sed 's/#.*//' updater/keys/release-pubkeys.txt | xargs)`); that folder is what `webflash/tools/build-site.sh
--dashcam DIR` takes. The module has a plain C ABI (`web/src/lib.rs`) and does
no I/O. Its install call checks the set's signature against the pinned keys,
every set file against the signed manifest, the stock file against the
supported list and the built image with `check_install`, so the page cannot skip
a check. `--fixture` adds `OUT/test/` for the site's page tests: a build with
the `test-stock` feature (accepts the synthetic image and carries the mark
`DTT-FWPACK-TEST-BUILD-NOT-FOR-RELEASE`, which build-site.sh refuses), the
synthetic stock image, a set signed by `dtt-release` with a throwaway key, and
the sha256 the command line builds from them.

## Not yet proven on hardware

- That the camera's U-Boot accepts an image without the boot-chain sections. The
  installed U-Boot is from the hand-modified 1.0.19ww, for which there is no image.
- `/misc` through `lfs` on our musl rootfs: it relies on `/lib/ld-linux-armhf.so.3`
  (post-build.sh), `.vendor/lib` and FUSE built into the stock kernel. Stock
  2.2.31ww mounts it the same way and ships no fuse module.
- Stock `demo.sh` turns NAND write protection on (`echo 2 > /dev/apk_nand_protect`),
  and `bringup.sh` keeps it. dtt-updater lowers it only around its own writes
  (updater/README.md). That `0` is the right value to lower it is unconfirmed.
- The vendor squashfs from our own writer (no mksquashfs). In `dtt-emu verify` the
  emulator kernel mounts it at `/customer`, runs `.vendor/bringup.sh` and loads the
  vendor `.ko` files. The camera's own kernel has not mounted one yet.

Agents never flash; the owner flashes by SD card when they decide to (D8).
