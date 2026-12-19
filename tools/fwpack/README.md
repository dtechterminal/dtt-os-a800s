# dtt-fwpack

Builds a DTT OS SD update image (`FW_DR2800.bin`) on top of a stock 70mai A800S
image, and the vendor image (`/customer`) it needs. Host tool; Rust only.

Nothing this tool produces may be committed or distributed: the kernel and the
vendor image are 70mai/SigmaStar content (D9). Keep the output under
`~/a800s-dtt-build/` or similar, outside the repo and out of cloud sync.

## Commands

```
dtt-fwpack vendor STOCK_FW_DR2800.bin OUTDIR [--voice en.dttvoice]
dtt-fwpack pack --stock STOCK_FW_DR2800.bin --slot slot.img --vendor vendor.sqfs \
               [--packtime YYYYMMDDhhmmss] -o FW_DR2800.bin
dtt-fwpack check FW_DR2800.bin
```

`vendor` unpacks the stock `customer.es` squashfs, cuts it down to what the stock
recorder needs and adds `/customer/.vendor` (os/README.md §Vendor image):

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
| `UI` | the stock screen UI (zkgui). The DTT OS shell draws the screen |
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
Built from 2.2.31ww the image is 7,008,256 bytes; with the whole stock tree and
only the English prompts it was 16,171,008.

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
| `set_config` | — | `setenv PackTime <the image's>`, then `saveenv` (initrd_high/size/block as stock) |

Unlike a stock image, ours never writes CIS, IPL\*, UBOOT\*, KEY_CUST or UBI and
does not set `bootargs`/`bootcmd`. It writes MISC only when given `--misc` (owner,
19 Dec 2026: our power-on logo, as the 350d custom builds change MISC). Every stock
update rewrites MISC as well, so stock firmware restores it. It does set `PackTime`, explicitly, right
before the final `saveenv`. U-Boot updates only when the card's PackTime is
newer than the env's. Stock U-Boot has a `setenv PackTime %s` of its own, but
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
KERNEL, RECOVERY, rootfs, MISC or customer, the three initrd `setenv`s, `setenv
PackTime` to the header's own value, and `saveenv`. It also checks that the
script ends with `setenv PackTime <header PackTime>` and `saveenv`.
`phase0-host fwcheck` is an independent second check.

## Not yet proven on hardware

- That the camera's U-Boot accepts an image without the boot-chain sections. The
  installed U-Boot is from the hand-modified 1.0.19ww, for which there is no image.
- `/misc` through `lfs` on our musl rootfs: it relies on `/lib/ld-linux-armhf.so.3`
  (post-build.sh), `.vendor/lib` and FUSE built into the stock kernel. Stock
  2.2.31ww mounts it the same way and ships no fuse module.
- Stock `demo.sh` turns NAND write protection on (`echo 2 > /dev/apk_nand_protect`),
  and `bringup.sh` keeps it. dtt-updater lowers it only around its own writes
  (updater/README.md). That `0` is the right value to lower it is unconfirmed.

Agents never flash; the owner flashes by SD card when they decide to (D8).
