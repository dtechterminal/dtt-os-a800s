# Phase 0 checklist: the owner's camera

Draft, 18 Dec 2026. PLAN §9 Phase 0 and §10 action 3. Scripts are in [tools/phase0/](../tools/phase0/README.md).

The owner does every step on the camera; agents never touch it (D8). Steps 1–7 only **read** the flash. Step 8 (recovery test) **writes** the flash on purpose and is marked RISKY. Step 9 is optional and its risk is unknown. Do the steps in order and do not start step 8 before step 4 has passed.

All `cargo run` commands below are run from the repo folder (`cd ~/dtt-os-a800s`).

Hard rules: never write IPL, IPL_CUST, UBOOT or CIS with our own images. No 70mai firmware or backup files in the repo (the backup contains 70mai firmware *and* your secrets). Phase 0 is read-only apart from step 8.

## What you need

- The camera running the 350d custom firmware, with `config.txt` and, if you want telnet, `telnet=1`.
- The SD card you record on, with at least **512 MB free**. Leave the recordings on it.
- A mains USB power adapter and cable for the camera (DC power). Do not use the car while cranking or a power bank that switches off.
- A computer with Rust ([rustup](https://rustup.rs); the repo pins the toolchain in `rust-toolchain.toml`) and an SD card reader, plus a folder **outside the repo** for the results, e.g. `~/a800s-phase0/`.
- For step 8 only: the exact `FW_DR2800.bin` you installed (the 350d zip) and `FORCEUPD.txt`, kept off-repo with their sha256. The known builds and their PackTimes are in [research/a800s-firmware.md](research/a800s-firmware.md#known-images-checked-18-dec-2026). Copies downloaded on 18 Dec 2026 are in `~/a800s-firmware/` (see its `SOURCES.md`).

## Order and risk

| Step | What | Flash | Risk |
|---|---|---|---|
| 1 | Label check: A800S, not A800 | none | none |
| 2 | Prepare the card | none | none |
| 3 | Info + full flash backup (`backup`) | read | none (recording continues; possible frame drops during the dump) |
| 4 | Verify the backup on the computer, keep 2 copies | none | none |
| 5 | Confirm the partition layout (PLAN §4) | none | none |
| 6 | Measure CPU, RAM, SD and heat while recording (`sample 25`) | none | none |
| 7 | Read the unconfirmed items from the collected files | none | none |
| 8 | **RISKY: SD recovery tested on purpose (PLAN §8)** | **writes everything, boot chain included** | brick if power is cut during the first seconds |
| 9 | Optional: `Apk_USB_Serial.txt` test | none expected | unknown (factory flag) |

---

## Step 1: label check

The original A800 is a different board: the 70mai app calls it `MAI4KHisiDashCam` (HiSilicon), while the A800S is `Mai2800MstarDashCam` (SigmaStar), firmware code name DR2800 (research §Model and chip). The plan only applies to the A800S.

1. Read the label on the camera body (usually under the mount). Record the model and FCC ID.
2. Read the label on the rear camera (the A800S-1 kit includes one). Record its model.
3. Camera menu → About/Firmware version: record the version string.

Pass: model **A800S**; FCC ID **2AOK9-A800S** (research §Radios); a rear camera present. Fail: anything else. Stop and report.

Software cross-check (after step 3, from `info/`): `uname.txt` shows Linux `4.9.84`, and `lsmod.txt` lists `mhal`, `imx415_MIPI` and `tp9950_MIPI`. If they do not, it is not a DR2800 board.

## Step 2: prepare the card

On the computer, from the repo:

```sh
sh tools/phase0/phase0.sh selfcheck          # must print "selfcheck ok"
shasum -a 256 tools/phase0/phase0.sh tools/phase0/autorun_phase0.sh   # record in Results
```

Copy to the SD card root:

```
/autorun_phase0.sh      (from tools/phase0/)
/phase0/phase0.sh
/phase0/run.txt         containing the single line:  backup
```

Move `autorun_camweb.sh` (and any other `autorun_*.sh`, including the test kit's `autorun_dtt_camweb.sh` and `autorun_dtt_net.sh`) off the card for Phase 0, for two reasons:
- The measurement must be stock.
- The 350d boot script `/bootconfig/bin/check_for_mmc.sh` *sources* each `autorun_*.sh` in turn in one shell, so any `exit` in an earlier file stops the later ones. Copies of `autorun_camweb.sh` made before 18 Dec 2026 have that `exit` and would stop `autorun_phase0.sh` (Evidence E5).

## Step 3: info and full flash backup (read-only)

1. Camera on DC power, card inserted, power on. It boots and records as usual. When the card is mounted, the launcher moves itself to `/Autorun_completed/` and runs `phase0.sh backup` in the background.
2. Wait **15 minutes**. The dump reads about 128 MiB of SPI NAND twice and writes about 160 MB to the card; its speed is not measured yet.
3. Power off with the button, take the card out and check that `phase0/out/<date>-backup/DONE` exists and says `RESULT=PASS`. If `DONE` is missing, put `autorun_phase0.sh` back in the root and repeat. `phase0/last_run.txt` has the console output.

With telnet instead: `sh /mnt/mmc/phase0/phase0.sh backup` (prints progress, ends with `RESULT=PASS`).

What it does (all reads):
- System facts into `info/`: `/proc/mtd`, `/proc/partitions`, `/proc/cmdline`, `cpuinfo`, `meminfo`, `mounts`, `df`, `dmesg`, `lsmod`, `ps`, `top`, `/proc/tty/driver/*`, `/proc/consoles`, `/proc/config.gz` if it exists, `fw_printenv`, `/sys/class/mtd` and `/sys/class/ubi`, temperatures, CPU clocks, SD card, network and `iw`, filtered hostapd keys (no passphrase or SSID), and `nvconf get` for the recording settings.
- `dd` of every `/dev/mtdN` into `flash/mtdN-NAME.img`. A second read of each device is hashed and compared with the image. The script records `SHA256SUMS`, `MD5SUMS`, the `dd` status and the ECC/bad-block counters before and after.
- `dd` of every UBI volume (`/dev/ubi0_N`) and a `tar` of `/config`, `/edog` and `/misc`.

Expected (predicted from the 350d image, Evidence E1–E4; to confirm):

| | Expected |
|---|---|
| `uname -r` | `4.9.84`, armv7l |
| `/proc/mtd` | 13 partitions, erase size `00020000` (128 KiB), see step 5 |
| `/proc/cmdline` | `ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 … mtdparts=…`, no `console=` |
| MemTotal | about 115–125 MB (LX_MEM minus the media heaps leaves about 127 MiB before the kernel's own reservations) |
| `fw_env.config` | `/dev/mtd5 0x0 0x20000 0x40000` |
| Mounts | `/` ramfs (initrd), `/config` = `ubi0:miservice`, `/edog` = `ubi0:edog` (ubifs), `/customer` squashfs on `mtdblock11`, `/misc` littlefs (via `lfs`) on `mtdblock10`, `/mnt/mmc` vfat on `mmcblk0p1` |

Pass: `DONE` says `RESULT=PASS`; the log shows `size N/N rc=0 ok` for every partition. Fail: any `FAIL` line, or no `DONE`.

## Step 4: verify the backup on the computer

```sh
mkdir -p ~/a800s-phase0 && cp -R /Volumes/<card>/phase0/out/<date>-backup ~/a800s-phase0/
cargo run --release -p phase0-host -- verify ~/a800s-phase0/<date>-backup
```

It checks the following:
- every partition in `/proc/mtd` has an image of exactly that size;
- the SHA-256 and MD5 computed on the computer match the camera's sums (this proves the copy off the card);
- the camera's second read matched (UBI and ENV may change while running, which is a warning, not a failure);
- the ECC counters did not move;
- the U-Boot environment CRC is valid (it prints `PackTime`, `bootcmd`, `bootargs`, `mtdparts`);
- the UBI volume images match their sums.

It also prints the used extent of each partition, the kernel config options that matter if `config.gz` exists, and the differences from the predicted layout.

Then copy the folder to a second disk. Never put it in the repo or in cloud sync you do not control: it contains the Wi-Fi passphrase, the root password hash, SSH host keys and 70mai firmware.

Pass: `RESULT: PASS` and two copies exist. Fail: any `FAIL:` line. Redo step 3 with a fresh run.

## Step 5: confirm the partition layout (PLAN §4)

Predicted layout. The sizes come from the 350d image (Evidence E1, E2). The device numbers come from `fw_env.config` (`mtd5`), `rcS` (`mtdblock10` = MISC), `demo.sh` (`mtdblock11` = customer, UBI default `12`). The names of mtd0–mtd5 are a guess from the CIS partition table types.

| mtd | Name | Offset | Size | Written by an SD update | Notes |
|---|---|---|---|---|---|
| — | CIS | 0x0000000 | 0x140000 | yes (`writecis`) | not in `/proc/mtd` (`mtdparts del CIS`), so **not in the backup**; rebuilt from the image by every update |
| 0 | IPL0 | 0x0140000 | 0x0C0000 | yes | boot chain, one copy |
| 1 | IPL_CUST0 | 0x0200000 | 0x060000 | yes | boot chain |
| 2 | IPL_CUST1 | 0x0260000 | 0x060000 | yes | boot chain |
| 3 | UBOOT0 | 0x02C0000 | 0x060000 | yes | boot chain |
| 4 | UBOOT1 | 0x0320000 | 0x060000 | yes | boot chain |
| 5 | ENV | 0x0380000 | 0x040000 | `saveenv` | U-Boot env (0x20000 used) |
| 6 | KERNEL | 0x03C0000 | 0x400000 (4 MiB) | yes | `bootcmd` reads only 0x240000 of it |
| 7 | RECOVERY | 0x07C0000 | 0x400000 (4 MiB) | yes, same image | booted only if `bootm` of KERNEL fails |
| 8 | rootfs | 0x0BC0000 | 0x900000 (9 MiB) | yes | gzip cpio, unpacked to a ramfs `/`; both kernels use it |
| 9 | KEY_CUST | 0x14C0000 | 0x0A0000 | **no** | probably per-unit factory data; U-Boot has an `erase KEY_CUST factory test result` message (trigger unknown) |
| 10 | MISC | 0x1560000 | 0x480000 | **yes** | littlefs, boot logo and scripts: not factory data |
| 11 | customer | 0x19E0000 | 0x3E00000 (62 MiB) | yes | squashfs, 39 MiB used in 350d |
| 12 | UBI | 0x57E0000 | 0x2820000 (40 MiB) | **erased** + volumes recreated | `edog` 16 MiB → `/edog`, `miservice` 10 MiB → `/config` |

Total: 128 MiB SPI NAND (CIS partition table: 2048-byte pages, 64 pages per block, 1024 blocks).

Record: the actual `/proc/mtd`, offsets if `dmesg` prints them, the UBI volumes (`ubi_sysfs.txt`: name, `data_bytes`, `reserved_ebs`) and the used extents from step 4.

Pass: the actual layout recorded. Any difference from the table is a finding for PLAN §4, not a failure.

## Step 6: measure CPU, RAM, SD and heat while recording (PLAN §7)

Set up the camera exactly as it will be used:
- Front camera at 4K (`3840x2160P30`), rear camera plugged in, loop recording on.
- Screen saver **off** (screen on all the time).
- Wi-Fi in your normal mode with no phone connected, and camweb not installed.
- DC power.
- Record the ambient temperature and whether the camera is in the sun.

Note that 350d raises the front bitrate to about 50 Mbit/s ("High quality video compression (50Mbit/s + minQP 16)", 350d README), so the SD load is above stock. Record the real bitrate (below).

1. Put `/autorun_phase0.sh` back in the card root and set `/phase0/run.txt` to `sample 25` (or `all 25` to combine with a fresh backup).
2. Power on and leave it for **35 minutes**. The script waits for recording (`/tmp/cardv_rec` or `/tmp/rec_status` = 1), then 60 s more, then takes a sample every 5 s for 25 minutes. Each sample is one `grep` over `/proc/stat`, `/proc/meminfo`, `/proc/diskstats`, temperatures, CPU clock, `rec_status` and every `/proc/<pid>/stat`. That is about 5 KB/s written to the card, which is small beside the video.
3. Watch for heat: if the screen warns or the camera switches itself off, note the time.
4. Copy `phase0/out/<date>-sample` off the card and run:

```sh
cargo run --release -p phase0-host -- summary ~/a800s-phase0/<date>-sample
ffprobe -hide_banner /Volumes/<card>/Normal/Front/<a clip>.mp4   # optional: codec, resolution, fps, bitrate
ffprobe -hide_banner /Volumes/<card>/Normal/Back/<a clip>.mp4
```

Optional baseline (telnet only): stop recording on the screen, then `sh /mnt/mmc/phase0/phase0.sh sample 5` gives the not-recording numbers.

What the summary reports:

| Measure | Source |
|---|---|
| CPU busy, idle and iowait (avg, p95/p5) and per-process CPU (% of all cores) | `/proc/stat`, `/proc/<pid>/stat` (USER_HZ 100) |
| MemTotal, MemAvailable min/avg, MemFree, Cached, Shmem, Unevictable (ramfs), Dirty, Writeback, RSS per process | `/proc/meminfo`, stat field 24 |
| SD write MB/s, write latency (ms per completed write, overall/p95/max per interval), busy %, in-flight | `/proc/diskstats` for `mmcblk0` |
| NTC (°C, the value the stock overheat check reads) and TEMP_R (chip; output format unknown, first number used) | `…/ip6303/NTC`, `/sys/devices/virtual/mstar/msys/TEMP_R` (research §Heat) |
| CPU clock | `scaling_cur_freq` if cpufreq exists |

Pass criteria. These are findings for PLAN §7, not a test of the camera:
- Recording in 100% of samples, run ≥ 25 min, NTC trend over the last quarter ≤ 0.2 °C/min (steady state).
- **Heat: NTC max < 80 °C.** Stock powers off when NTC > 84 for more than 10 checks, about 11 s (research §Heat). Failing this is a real problem and must be reported.
- CPU budget fits if idle avg ≥ 25% (15% ours + 10% margin) and idle p5 ≥ 15%.
- RAM budget fits if min MemAvailable ≥ 80 MB (64 MB ours + 16 MB margin).
- Use `--replaced name1,name2` to count stock processes Phase 1 removes (for example `goahead`, `telnetd`, `tcpsvd`).
- SD: Dirty does not grow over the run. Record the latency numbers as the baseline for the "pause downloads when SD write latency rises" rule.

## Step 7: unconfirmed items (from the files of steps 3 and 6)

No extra camera action. Read these files and fill in Results. For the network and CPU rows, run `phase0-host net <out folder>` (any `info`, `backup` or `all` folder): it prints the S1 exposure table, the netfilter verdict, the S3 Wi-Fi security verdict, the S2 passphrase shapes and the CPU features as Markdown for the Results section. `phase0.sh` collects them read-only. It prints versions only (`-v`) and starts, stops, loads and reconfigures nothing. The passphrase and the SSID are never written: only their length, character classes and kind (for example `digits-only` or `known-default`).

| Item | Where | What we know so far |
|---|---|---|
| Serial ports | `info/tty.txt` (`/proc/tty/driver/*`), `ls_dev.txt`, `ls_sys_tty.txt` | U-Boot knows ttyS1 (PAD_VSYNC_OUT/HSYNC_OUT), ttyS2 (FUART RTS/CTS), ttyS3 (FUART TX/RX); GPS uses ttyS3 (research §Boot) |
| Kernel console | `consoles.txt`, `cmdline.txt` | 350d `bootargs` has no `console=` and `loglevel=0`; the console must come from the kernel's built-in command line or device tree |
| `/proc/mtd` vs UBI volumes | `mtd.txt`, `ubi_sysfs.txt`, `mounts.txt` | step 5 table |
| Kernel config | `config.gz` (step 4 prints key options) | unknown whether IKCONFIG is on; the 350d kernel uses SigmaStar compression type 9, so it was not checked offline |
| Loaded modules | `lsmod.txt` | `demo.sh` loads `mhal apk_misc adc-keys ip6303_battery comGsnr mi_* imx415_MIPI tp9950_MIPI fbdev_video`, then fat/vfat/mmc from `/customer/modules`; Wi-Fi `ssv6x5x` from `/customer/wifi` |
| Wi-Fi chip, bands, channel in use | `dmesg.txt`, `iw_list.txt`, `iw_info_wlan0.txt`, `iw_reg.txt`, `wifi_conf_nosecrets.txt` | stock `hostapd_5G.conf`: `channel=36`, `hw_mode=a`, `ieee80211n=1`, no 802.11ac; `hostapd_2_4G.conf`: `channel=7`; FCC 5180–5240 MHz only. Record whether `iw list` shows 5 GHz channels above 48 as enabled |
| NAND chip | `dmesg.txt` | CIS lists GigaDevice, Winbond and MXIC parts; which one is fitted is unknown |
| RAM split | `cmdline.txt`, `meminfo.txt`, `iomem.txt` | LX_MEM 0x1ffe0000; media heap 0x17E9C000 (382.6 MiB) |
| SD bus | `sdcard.txt` (`/sys/kernel/debug/mmc*/ios` only if debugfs is mounted) | unknown |
| Watchdog | `ls_dev.txt` (the script never opens it) | IP6303 has one (PLAN §2) |
| Exposed services (S1) | `socket_owners.txt`, `proc_net_sockets.txt`, `netstat_tulpn.txt`, `netstat_an.txt`, `cmdlines.txt` | cardv contains live555 `RTSPServer` (554) and `handleHTTPCmd` (RTSP-over-HTTP tunnel; its port is unknown and could be 8080, camweb's port); `run_goahead.sh` starts goahead on `$IPADDR:80` with `Config.cgi` and `FWupload.cgi`; 350d starts `busybox telnetd` and `tcpsvd -vE 0.0.0.0 21 ftpd -w /` (unauthenticated FTP with write access to `/`) when enabled in `config.txt` (E7, E9) |
| Netfilter (S1) | `netfilter.txt`, `netfilter_tables.txt`, `ko_files.txt`, `config.gz` (`phase0-host net` prints `CONFIG_NETFILTER`, `CONFIG_IP_NF_IPTABLES`, `CONFIG_NF_CONNTRACK`, `CONFIG_IPV6` …) | no iptables/xtables/nft binary and no netfilter `.ko` in any image; kernel options unknown (E9). If `/proc/net/ip_tables_names` is absent, no firewall is possible on the stock kernel |
| hostapd / wpa_supplicant (S3) | `wifi_bins.txt` (path, sha256, `-v`, compiled-in keywords), `iw_phy.txt` | both v2.7, built without SAE, PMF (`ieee80211w`), WPS, DPP, OWE, 802.11ac (E9). Check the sha256 against E9 and whether `iw phy` lists BIP-CMAC (`00-0f-ac:6`) and an AP + managed interface combination |
| Hotspot passphrase and SSID (S2) | `passphrase_locations.txt` (shapes only), `wifi_conf_nosecrets.txt`, `scripts_sha256.txt` | stock: `wireless.ap.wpa.psk` (default `ABCDEFGH`, replaced at the first AP start by 8 digits from `$RANDOM`) and `Camera.Menu.WifiPasswd`; 350d: `config.txt` `wifi_ap_pass` (default `12345678`), imported as `CFG.wifi_ap_pass`; `/tmp/hostapd.conf` holds the running one (E9). `scripts_sha256.txt` gives the `ApkAp.sh` hash the netd stopgap checks |
| AP address | `nvconf_get.txt`, `ip_addr.txt`, `udhcpd_conf.txt` | `ApkAp.sh` falls back to `192.168.1.1` (matches CONTRACTS); stock udhcpd hands out .10–.20 with `opt router 192.168.1.1` and no DNS |
| CPU features | `cpuinfo.txt`, `auxv.bin` (AT_HWCAP), `cpu_sysfs.txt`, `uname.txt` | ARMv7 (`v7l`), two cores expected; NEON/VFPv4 and the CPU part (Cortex-A7 = `0xc07`) unconfirmed. Decides whether product builds may use `-C target-cpu=cortex-a7` |

## Step 8: RISKY: SD recovery tested on purpose (PLAN §8)

This writes the whole flash from the SD card. Here is what a `FW_DR2800.bin` update does, from its own script (Evidence E1):
- rewrites **CIS, IPL0, IPL_CUST0/1, UBOOT0/1**, KERNEL, RECOVERY, rootfs, MISC and customer;
- rewrites `mtdparts` and saves the U-Boot environment;
- **erases the whole UBI partition** and recreates `edog` and `miservice`, so camera settings return to the image defaults. U-Boot also has "skip erase UBI" code paths; when they apply is unconfirmed.

If the power is cut while the boot chain is being written (the first seconds), SD recovery can no longer help. The last resort is then a clip and programmer on the SPI NAND.

Preconditions. Tick every one before you start:

- [ ] Step 4 passed and the backup exists in two places off the card and off the repo.
- [ ] The image is **the build that is installed now**. `cargo run --release -p phase0-host -- fwcheck <path>/FW_DR2800.bin --env ~/a800s-phase0/<date>-backup` says `RESULT: PASS`. That means:
  - the `MYMD5` trailer matches (U-Boot checks it: `UBOOT_MD5_SignKeyCheck`);
  - the flash type is `spinand`;
  - the image `PackTime` equals the installed `PackTime` from `fw_printenv`.

  If `fw_printenv` has no `PackTime`, use the same 350d zip you installed and record its sha256. Do not continue on a guess.
- [ ] The image and its sha256 are stored off-repo (`.gitignore` blocks `*.bin`; never force-add it).
- [ ] DC power from a mains USB adapter with a known-good cable. U-Boot refuses without DC ("please insert DC to update..."), but a supply that drops out mid-write is the real risk. The battery is charged (on DC for 30 min first).
- [ ] The SD card holds only `FW_DR2800.bin`, `FORCEUPD.txt` (needed because the PackTime is the same; U-Boot otherwise says "current image is updated, return!") and `config.txt`. No `autorun_*.sh`, no `SKIPMD5.txt`, no other `Apk_*` or `UPD*` files.
- [ ] You accept that camera settings may reset, and you have noted them (or rely on `files-config.tar` in the backup to read them back by hand).

Procedure:
1. Camera off. Insert the card. Connect DC. Power on.
2. Do not touch anything. Record what the screen shows (U-Boot progress bar), how long it takes, and when it reboots by itself (350d: "Wait till reboot").
3. When it is recording again: power off, take the card out, and **delete `FW_DR2800.bin` and `FORCEUPD.txt`** on the computer. U-Boot sets `forceupd=1` and prints "already forceupded!" on a repeat; do not rely on that.
4. Prepare the card as in step 2 (`run.txt` = `backup`), run step 3 again, then:

```sh
cargo run --release -p phase0-host -- verify  ~/a800s-phase0/<after>
cargo run --release -p phase0-host -- compare ~/a800s-phase0/<before> ~/a800s-phase0/<after>
```

Expected: IPL0, IPL_CUST0/1, UBOOT0/1, KERNEL, RECOVERY, rootfs, customer and KEY_CUST **identical**. MISC identical or changed. ENV changed (`forceupd`, `PackTime`). UBI changed. `fw_printenv` `PackTime` = image PackTime.

Pass: the camera boots and records, and `compare` reports `0 unexpected difference(s)`.

If something goes wrong:
- Stuck on the update screen: keep DC connected and wait at least 10 minutes before doing anything.
- Boots to a logo loop or old state: power off, put `FW_DR2800.bin` + `FORCEUPD.txt` back and power on again. The 350d README also documents a button force update: hold Power + Right, wait for it to switch off, release Power and keep holding Right.
- Nothing at all on the screen, even after a retry: stop. Do not try a programmer yourself. Report with the backup folder.

## Step 9: optional, unknown risk: `Apk_USB_Serial.txt`

Claim under test (PLAN §8): this file makes U-Boot add `fa=usbse` to the boot arguments, "which likely enables a USB serial console". What the 350d image shows:
- No Linux userland file or kernel module mentions `usbse` or `fa=`.
- `g_serial.ko`, `u_serial.ko` and `usb_f_acm.ko` ship in `/customer/modules`, but `demo.sh` has `#modprobe g_serial use_acm=1` commented out.
- `libzkgui.so` reads `/proc/cmdline` in `ApkGetFactoryMode`.

So the flag may put the UI into a factory mode instead of giving a console. U-Boot also contains `erase KEY_CUST factory test result`, next to the `EUIAUTH.txt` string. Nothing shows that it follows from this flag, but that is not ruled out either.

Preconditions: step 4 passed, with the KEY_CUST hash recorded.

1. Card: an empty file `Apk_USB_Serial.txt` in the root, plus `autorun_phase0.sh` with `run.txt` = `info`.
2. Connect the camera's USB port (the one 350d USB-disk mode uses) to the computer with a data cable, then power on.
3. On the computer: `ls /dev/cu.usbmodem* /dev/cu.usbserial* 2>/dev/null` (macOS) or `dmesg | tail` (Linux). Note anything new, and what the camera screen shows.
4. Power off. Delete `Apk_USB_Serial.txt`. In the new `info/`, check whether `cmdline.txt` contains `fa=usbse`, and look at `lsmod.txt` (`g_serial`?), `ls_dev.txt` (`ttyGS0`?) and `consoles.txt`.
5. Run step 3 (`backup`) again and `compare` with the first backup. KEY_CUST must be identical, and `cmdline.txt` must no longer have `fa=`.

Pass: the result is recorded either way. Fail: KEY_CUST changed. Report it; the backup holds the old copy.

---

## Results (fill in)

Camera and setup

| Item | Value |
|---|---|
| Date, who | 18 Dec 2026, owner (camera) and agent (Mac-side checks) |
| Body label: model / FCC ID | not yet read |
| Rear camera label | not yet read |
| Firmware version (menu) / 350d build / installed PackTime | Not 350d and not 2.2.31ww: `libzkgui.so` carries `1.0.19ww`, env `PackTime=20230421131331`, kernel `#53 … Fri Apr 7 2023`, customer squashfs made 2023-04-21. IPL and IPL_CUST equal 2.2.31ww; UBOOT, KERNEL, rootfs, MISC and customer differ from every image in `~/a800s-firmware/`. Menu version to be read by the owner. |
| sha256 of `phase0.sh` and `autorun_phase0.sh` used | `4ff2b28d…004f`, `898b781c…f9a5` (card copy, 18 Dec) |
| SD card (brand, size, `sdcard.txt` name/manfid) | `ED2S5`, manfid `0x1b`, oemid `SM` (Samsung), 07/2021, 128 GB; bus 4-bit SD high-speed at 48 MHz |
| Power during tests | Mac USB: 11 s boot loop (brownout once recording starts). Mains 5 V adapter: fine. |

Backup (steps 3–4)

| Item | Value |
|---|---|
| Backup folder name, `verify` result | `20261218-171719-backup` (SD, stopped after the `mtd11` dd) + `20261218-wifi` (FTP file pull) + `20261218-rawpull` (`mtd12` over Wi-Fi) → combined view `20261218-combined`. `verify`: **FAIL by the letter**: no `DONE`, and no camera-side sums for `mtd11`/`mtd12`. mtd0–mtd10: size, sha256, md5 and re-read all ok. Substitutes: `mtd11` unsquashfs rc=0 and all 729 files + 16 links equal to the live `/customer`; `mtd12` read twice over Wi-Fi with equal sha256, every PEB has a `UBI#` header except the bad one, and the files rebuilt from it equal the live `/config`. Owner to accept or rerun. |
| Dump duration (from `phase0.log`) | mtd0–mtd10 in 11 s; mtd11 dd 7.4 s (8.4 MB/s); the run then stalled while hashing mtd11 on the camera |
| Bad blocks / ECC changes | 1 bad block in MISC (mtd10), 1 in UBI (mtd12, PEB 65). `ecc_failures` 0 everywhere; corrected bits rise slowly while running (mtd11 25→97 in one minute of reads) |
| Where the two copies are | `~/a800s-phase0/` and `~/a800s-phase0-copy2/` (chmod 700) |

Layout (step 5)

| mtd | name | size | used extent | matches prediction? |
|---|---|---|---|---|
| (CIS) | — | 0x140000 | — | yes: not exposed, total 0x7ec0000 = 128 MiB − 0x140000 |
| 0 | IPL0 | 768 KiB | 768 KiB | yes |
| 1 | IPL_CUST0 | 384 KiB | 384 KiB | yes |
| 2 | IPL_CUST1 | 384 KiB | 384 KiB | yes |
| 3 | UBOOT0 | 384 KiB | 256 KiB | yes |
| 4 | UBOOT1 | 384 KiB | 256 KiB | yes |
| 5 | **ENV0** | 256 KiB | 128 KiB | size yes; name is `ENV0`, not `ENV` |
| 6 | KERNEL | 4 MiB | 2.12 MiB | yes |
| 7 | RECOVERY | 4 MiB | 2.12 MiB | yes |
| 8 | rootfs | 9 MiB | 7.00 MiB | yes (gzip cpio) |
| 9 | KEY_CUST | 640 KiB | 128 KiB | yes |
| 10 | MISC | 4.5 MiB | 2.75 MiB | yes (littlefs via `lfs`), 1 bad block |
| 11 | customer | 62 MiB | 34.12 MiB | yes (squashfs) |
| 12 | UBI | 40.12 MiB | whole | yes, 1 bad PEB |

`bootcmd` and `mtdparts` are as predicted (`nand read.e … KERNEL 0x240000`, rootfs `0x780000`, RECOVERY fallback).

UBI volumes and mounts: 320 PEBs of 128 KiB (LEB 126976), 81 free, 1 bad. `ubi0_0` `edog` 133 LEBs (16.1 MiB), mounted `/edog`, **empty**. `ubi0_1` `miservice` 83 LEBs (10.1 MiB), mounted `/config` (`cgi_config.bin`, `net_config.bin`, `token`). `/misc` = littlefs (FUSE `lfs`), `/customer` = squashfs on `mtdblock11`, `/mnt/mmc` = vfat.

Measurements (step 6). Paste the `summary` output and fill in:

| Item | Value |
|---|---|
| Run length, interval, % recording | |
| Ambient °C, sun/shade | |
| Front clip: codec, resolution, fps, bitrate (ffprobe) | |
| Rear clip: codec, resolution, fps, bitrate | |
| CPU busy avg / p95; idle avg / p5; iowait avg | |
| Top processes (cardv, zkgui, …) CPU and RSS | |
| MemTotal; MemAvailable min / avg; Unevictable | |
| SD write MB/s avg / max; latency overall / p95 / max (ms); busy % | |
| NTC start / max / trend; TEMP_R start / max (raw format) | |
| CPU clock | |
| Budget check: CPU / RAM / heat | |

Unconfirmed items (step 7)

| Item | Finding |
|---|---|
| Serial ports and console | `ms_uart` ttyS0–3; console = **ttyS0** (`/proc/consoles`), tx 3352 bytes at the snapshot; ttyS3 has rx traffic (GPS). **`g_serial` is loaded** (`/dev/ttyGS0-3` registered) without `Apk_USB_Serial.txt`. |
| Kernel config available? key options | no `/proc/config.gz` |
| Modules loaded | `mhal`, `mi_*`, `drv_ms_cus_imx415_MIPI`, `drv_ms_cus_tp9950_MIPI`, `fbdev_video`, `apk_misc`, `adc_keys`, `ip6303_battery`, `mc3413` (G-sensor), fat/vfat/msdos/ntfs, `mmc_*`, `kdrv_sdmmc`, USB (`ehci_hcd`, `usb_storage`, `udc_msb250x`, `libcomposite`, `g_serial`, `u_serial`), `nfs`/`sunrpc` |
| Wi-Fi chip, 5 GHz channels enabled, channel in use, 802.11ac? | `ssv6x5x` driver in `/customer/wifi/lib` (not loaded at the snapshot: AP was off). `iw` failed (missing `libnl` in the script's environment). Seen from a phone on 18 Dec: 5 GHz **channel 40**, advertising `WPA-PSK-TKIP` + `RSN-PSK-CCMP` (mixed WPA1/WPA2) |
| NAND chip | SPI NAND **MID 0x98 (Kioxia/Toshiba), DID 0xE2**, 2048-byte pages, 64 pages/block, 64-byte spare: not one of the CIS-listed GigaDevice/Winbond/MXIC parts |
| `/proc/cmdline` | as the env `bootargs` plus `Acc=0 gsnr=1 upd=0`; no `console=` |
| Other | MemTotal 121704 kB. Watchdog `/dev/watchdog` + `/dev/watchdog0` (`/soc/watchdog` at 0x1f006000). BusyBox 1.20.2 `nanddump` loops forever after a bad block (sends 0xFF): never use it here. Busybox `ftpd` refuses device nodes (550). |

Network and CPU (step 7, paste `phase0-host net` and fill in)

| Item | Finding |
|---|---|
| Listening sockets reachable from the hotspot (proto/port/process) | tcp/21 `tcpsvd … ftpd -w /` (anonymous, writable `/`), tcp/23 `busybox telnetd` (root password set), tcp/554 `cardv` RTSP, udp/59847 `cardv`; all on `0.0.0.0`, started at every boot without any `config.txt` |
| RTSP 554 on `0.0.0.0`? goahead 80 up in AP mode? anything on 8080? | 554 yes. 80 and 8080 not listening at the snapshot (AP off then) |
| `/proc/net/ip_tables_names`; `CONFIG_NETFILTER` / `IP_NF_IPTABLES` / `NF_CONNTRACK` / `IPV6`; S1 verdict | all absent, no IPv6, no config.gz. **S1 firewall not possible** on this kernel |
| hostapd and wpa_supplicant sha256 = E9? SAE / PMF / WPS / DPP keywords | both sha256 = E9; hostapd has no `sae_password`, no `ieee80211w`, no WPS/DPP |
| `iw phy`: channels 36–48 usable, HT40, BIP-CMAC, AP + station combination | not collected (`iw` could not load `libnl`) |
| Running hostapd: `wpa`, pairwise ciphers, passphrase kind and length; where the same value is stored | AP off at the snapshot. Stored passphrase: 8 characters, lowercase class, kind `mixed` (not the predicted 8 digits), same value in nvconf 1 `wireless.ap.wpa.psk` and nvconf 0 `Camera.Menu.WifiPasswd`; no `config.txt` values |
| `ApkAp.sh` sha256 (stopgap fingerprint); `/data` present and writable? | `255a2f894837485a1e54244493e6fdb0d06c1ae92bde455cabb1e5a357fc5be8`: neither stock 2.2.31ww nor 350d, so the netd stopgap's fingerprint check will refuse it. It never reads the SD card. |
| CPU part, Features, AT_HWCAP / AT_HWCAP2; build-target verdict | 2 × Cortex-A7 (`0xc07`), NEON, VFPv4, idiva/idivt, LPAE; HWCAP `0x003fb8d6`. `-C target-cpu=cortex-a7` is safe |

Recovery test (step 8)

| Item | Value |
|---|---|
| Image file, sha256, PackTime, `fwcheck` result | **Blocked (18 Dec):** the installed build is 1.0.19ww (PackTime 20230421131331) and no copy of it exists in `~/a800s-firmware/`. Every known image would be an *upgrade* that also rewrites a different U-Boot. Owner decision needed. |
| Screen during update, duration, reboot | |
| `compare` result | |
| Settings after the update (reset?) | |
| Pass/fail | |

`Apk_USB_Serial.txt` (step 9)

| Item | Value |
|---|---|
| `fa=usbse` in cmdline? new USB device on the computer? screen? | |
| KEY_CUST unchanged? | |

---

## Findings that refine PLAN (to confirm on the device)

From the 350d image (Evidence below); stock 2.2.31ww may differ in details.

- §4: MISC is rewritten by every SD update and holds the boot logo and scripts, so it is not read-only factory data. The partition the update never writes is KEY_CUST (and ENV); that is where per-unit data most likely lives.
- §4: KERNEL and RECOVERY are 4 MiB each, but `bootcmd` reads only 0x240000 (2.25 MiB) of the kernel and 0x780000 of rootfs. A larger slot image needs a `bootcmd` change (an env write, D4). RECOVERY is tried only when `bootm` of KERNEL fails (bad image), and both boot the same rootfs, so it is not an independent slot B today.
- §4: rootfs is a 9 MiB partition unpacked into a ramfs at boot (about 14 MiB of RAM for 350d), out of the roughly 127 MiB Linux gets.
- §8: an SD update always rewrites CIS, IPL, IPL_CUST and UBOOT, saves the env and erases UBI. The rule "our images never include the boot chain" is ours to keep; the vendor path does not keep it. Whether U-Boot accepts an image without the boot-chain sections is unknown and must be tested before Phase 1 relies on it.
- §8: U-Boot checks a trailer `MYMD5=<md5 of the first FILE_SIZE bytes> FILE_SIZE=<n>` (plain MD5, verified on the 350d image; `SKIPMD5.txt` skips it). It compares `PackTime` with the env using `strcmp` and skips only when they are equal ("current image is updated, return!"); an older PackTime is installed too (disassembly of the 18 Dec 2026 UBOOT0 dump and the stock 2.2.31ww U-Boot at load address 0x23e00000, 20 Dec 2026). On equal, `FORCEUPD.txt` overrides that unless env `forceupd` is 1 ("already forceupded!"), and it sets `forceupd=1`. It also knows `UPDPWROFF.txt`, `UPDWAIT.txt` and `EUIAUTH.txt` (effects unknown).
- §8: `Apk_USB_Serial.txt` → `fa=usbse` has no consumer in the Linux userland; a console is less likely than a factory mode (step 9).
- §8: the 350d README documents a button-triggered force update (Power + Right).
- §11 S1: no image ships iptables, xtables, nft or a netfilter module (E9). Unless the stock kernel has netfilter built in, S1 cannot be met with a firewall on the stock firmware. The services themselves (cardv RTSP, goahead) would have to stop listening on Wi-Fi, which is only possible with our own firmware.
- §11 S3: the stock hostapd and wpa_supplicant (2.7) were built without SAE and without PMF (E9). WPA3 needs our own hostapd build, and a driver with BIP-CMAC. Until then the hotspot is WPA2-PSK, CCMP only (netd), and the stock one even keeps TKIP for WPA1 (`wpa=3`).
- §11 S2: the stock passphrase is 8 digits from the shell's `$RANDOM` (about 27 bits, and `$RANDOM` is not a CSPRNG), and 350d with a `config.txt` defaults to `12345678`. The netd stopgap replaces it with a CONTRACTS passphrase through `config.txt` (350d only; stock runs no SD scripts).
- camweb: the `exit` in `camweb/autorun_camweb.sh` ended the 350d autorun loop (scripts are sourced), so autorun files sorting after it never ran. Fixed 18 Dec 2026: the script no longer calls `exit`.

## Evidence

- **E1** 350d `FW_DR2800.bin` from `Firmware/FW_DR2800_2.2.31ww.zip` in <https://github.com/350d/70Mai_A800S_Firmware> (55,636,051 bytes, sha256 `fe932ca8ff964bf2d69d1d824f7544345018e5152f86b05a57905e4a07ad3707`, header `#PackTime 20260824145138,spinand`). Examined outside the repo with `phase0-host fwcheck` (`tools/phase0`) and a header parser. The update script contains:
  - `writecis`;
  - `mtdparts del CIS` and `setenv mtdparts $(mtdparts),0xA0000(KEY_CUST),0x480000(MISC),0x3E00000(customer),-(UBI)`;
  - `nand erase.part UBI`, `ubi create edog 0x1000000`, `ubi create miservice 0xA00000`;
  - writes of IPL0, IPL_CUST0/1, UBOOT0/1, KERNEL, RECOVERY (same payload), rootfs, MISC and customer;
  - `setenv bootargs ubi.mtd=UBI,2048 rootfstype=ramfs initrd=0x21000000,0x900000 LX_MEM=0x1ffe0000 mma_heap=mma_heap_name0,miu=0,sz=0x17E9C000 …`;
  - `bootcmd` = `nand read.e 0x22000000 KERNEL 0x240000; nand read.e 0x21000000 rootfs 0x780000; bootm 0x22000000; nand read.e 0x22000000 RECOVERY 0x240000; …`;
  - a trailer `… MYMD5=c495544e3b33663820a85e2ad0129b46 FILE_SIZE=55635992`, which equals the MD5 of the first 55,635,992 bytes.
- **E2** CIS partition-info block (offset 0x9000 of E1): 2048-byte pages, 64 pages per block, 1024 blocks; records start/count/backup blocks 10/1/5, 16/1/2, 19/1/2, 22/2/1, 25/2/1, 28/1/1, 30/32, 62/32, 94/72. These give the step 5 offsets.
- **E3** rootfs of E1:
  - `/etc/fw_env.config` = `/dev/mtd5 0x0 0x20000 0x40000`;
  - `/etc/fw_setenv -> fw_printenv`;
  - `/etc/init.d/rcS` runs `lfs … --block_count=36 … /dev/mtdblock10 /misc`;
  - BusyBox v1.20.2 with `dd`, `sha256sum`, `md5sum`, `nanddump`, `tar`, `top`, `iostat`, `mpstat` and no `ubinfo`.
- **E4** `/bootconfig/demo.sh` in E3 (350d version):
  - module list;
  - `mount -t ubifs ubi0:miservice /config` and `ubi0:edog /edog`, with the UBI mtd default `12`;
  - `mount -t squashfs /dev/mtdblock11 /customer`;
  - `cardv -o -N 1_3`;
  - `#modprobe g_serial use_acm=1`;
  - an `apk_nand_protect` unlock.
- **E5** `/bootconfig/bin/check_for_mmc.sh` in E3: `for f in /mnt/mmc/autorun_*.sh … source $f > /mnt/mmc/autorun_debug.txt`, started from `rcS` as `source /bootconfig/bin/check_for_mmc.sh &`.
- **E6** U-Boot of E1 (xz payload) strings:
  - `FORCEUPD.txt`, `current image is updated, return!`, `already forceupded!`, `setenv forceupd 1`, `setenv PackTime %s`;
  - `please insert DC to update...`, `UBOOT_MD5_SignKeyCheck`, `SKIPMD5.txt`;
  - `skip erase UBI`, `erase KEY_CUST factory test result: %s`, `EUIAUTH.txt`, `UPDPWROFF.txt`, `UPDWAIT.txt`;
  - `Apk_USB_Serial.txt` / `fa=usbse`;
  - UART pad strings.
- **E7** `customer` squashfs of E1:
  - `wifi/hostapd_5G.conf` (`channel=36`, `hw_mode=a`, `ieee80211n=1`, `wpa_pairwise=TKIP`);
  - `wifi/ApkAp.sh` (default `192.168.1.1`; starts `busybox telnetd` and `tcpsvd -vE 0.0.0.0 21 ftpd -w /`);
  - `UI/lib/libzkgui.so` (paths `…/ip6303/NTC`, `…/ip6303/AGING_NTC`, `…/msys/TEMP_R`, `/proc/cmdline`, `ApkGetFactoryMode`);
  - `modules/4.9.84/g_serial.ko`.
- **E8** [research/a800s-firmware.md](research/a800s-firmware.md): model and board, FCC ID, recovery files, U-Boot UARTs, the overheat rule (NTC > 84 for more than 10 checks).
- **E9** Wi-Fi and network userland of three images in `~/a800s-firmware/`, split with `fwtool split` and `unsquashfs` outside the repo. Stock = `350d-2.2.31ww-OTA-repo/extracted/FW_DR2800.bin` (PackTime 20260204112820); 350d = `350d-2.2.31ww-repo/extracted/FW_DR2800.bin` (E1) and `350d-2.2.31ww-release/FW_DR2800.bin` (PackTime 20260821121436).
  - `customer/wifi/hostapd` (sha256 `753d50e1e7cb5d09845043271912baf8c5189589ae6a8cfc1fcb2a7a3b4a6cb4`) and `customer/wifi/wpa_supplicant` (`43927b434b0ea73613bc1d99a94f7a0ba63d6715ab70fc763bab83a649156572`): v2.7, identical in all three. Config keywords are whole NUL-terminated strings in the binary, checked against hostapd v2.7 `hostapd/config_file.c` (zephyrproject-rtos/hostap commit `c2c6c01bb8b6`, "Update version to v2.7"). Absent: `sae_password` (CONFIG_SAE), `ieee80211w` (CONFIG_IEEE80211W), `wps_state`, `dpp_connector`, `owe_groups`, `ieee80211ac`, `ieee80211ax`. Present: `ap_isolate`, `bssid`, `country_code`, `sae_groups`. wpa_supplicant has no `ieee80211w` or `pmf` (so no PMF and no usable SAE).
  - `customer/wifi/iw` (`d45320cb3a80c6100cc722a09372b8f302478cd875ced90667cb9e40f31a259c`). No `iptables*`, `xtables*`, `nft`, `tc` or netfilter `.ko` in rootfs, customer or `modules/4.9.84`. The kernel (SigmaStar compression type 9) could not be unpacked to check its config.
  - BusyBox 1.20.2 (`rootfs/bin/busybox`, `68da93bc107b50a5d6cd14473f40123160220ddd879edd208f24a5cac95f79ee`, same in stock and 350d) has `netstat` (with `-p`), `strings`, `readlink`, `find`, `grep -F -f`, `pidof`, `ip`, `nc`, `telnetd`, `tcpsvd`, `ftpd`, `udhcpc`/`udhcpd`. It has no `tc` and no `iptables`, and `sed` has `-r` but not `-E`. `phase0.sh` was run under this binary (linux/arm/v7 emulation, the `PHASE0_ROOTFS` test in `tools/phase0`): `all` (info, backup, sample) passed and the self-check refused all 68 forbidden lines.
  - Stock `customer/wifi/ApkAp.sh` (`71652da391de6a557868d85e35cad51d965406ff0bb1d5b01c20c2a22c25dac9`): SSID `70mai_A800S_${MODE}_<last 4 of MAC>` in nvconf 1 `wireless.ap.ssid`. The passphrase is in nvconf 1 `wireless.ap.wpa.psk` (default `ABCDEFGH` in `webserver/www/cgi-bin/net_config.bin`, replaced at the first AP start by digits from `$RANDOM`) and in nvconf 0 `Camera.Menu.WifiPasswd`. The script writes `/tmp/hostapd.conf` with `wpa=3`, `wpa_pairwise=TKIP`, `rsn_pairwise=CCMP`, starts udhcpd with `customer/wifi/udhcpd-ap.conf` (.10–.20, `opt router 192.168.1.1`, no DNS), and runs `run_goahead.sh` (goahead on `$IPADDR:80`, `cgi-bin/Config.cgi`, `FWupload.cgi`).
  - 350d `customer/wifi/ApkAp.sh`: 24 Aug build `c4c4d5602ac8c2ee210edb2ec3358cb9523afe0c7c8cc21d761f6ea2f5721a66`, 21 Aug build `fe44c1b914f7557a6d91dd849b375674752b8004ced4932d14a92a9d523fd29d`. In `start_ap`, with `config.txt` present it uses SSID `cfg_get wifi_ap_ssid` (default `70mai_A800S`) and passphrase `cfg_get wifi_ap_pass` (default `12345678`). With a card but no `config.txt` it uses a hard-coded `12345678`; without a card it uses nvram. It writes the passphrase back to `wireless.ap.wpa.psk` and `Camera.Menu.WifiPasswd`, and builds the same `wpa=3`/TKIP `/tmp/hostapd.conf`. `wifi_ap_band` defaults to 2.4G. `apply_debug_services` starts telnetd for `telnet=1` and `tcpsvd … ftpd -w /` for `ftpd=1`.
  - 350d `customer/scripts/cfg_common.sh` (`301eeb67a9010f16fb96013f38dfc495c165da96c28d01f9429b69dd09a72142`): `cfg_import_once` copies each `config.txt` `key=value` (CR stripped) into nvconf 1 `CFG.<key>` once per boot (stamp in `/tmp`); `cfg_get` reads `CFG.<key>`.
  - cardv (`bootconfig/bin/cardv`) contains live555 `RTSPServer` and `handleHTTPCmd`; the port of the HTTP tunnel is not in the strings.
- 350d README and `Firmware/README.md`: autorun naming, `config.txt` keys, the 50 Mbit/s bitrate, the button force update.
