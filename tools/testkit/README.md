# Camera test kit

Builds `out/camera-test-kit/` (git-ignored): what the owner copies to the SD card to try our stack on the stock 70mai firmware with the 350d autorun, and the Phase 1 slot image for size and review, marked not for flashing (PLAN §9 Phase 0/1, §11).

Status (18 Dec 2026): built and smoke-tested in an emulated ARMv7 container under the camera's own busybox 1.20.2 and 350d autorun hook. **Not yet run on the camera.** Phase 0 has not run.

| File | What |
|---|---|
| `build.sh` | Builds camweb and netd (static musl ARMv7, rust-lld), lays out the card, checks it, runs `os/build.sh` for the slot image (`--no-slot` skips it), writes `MANIFEST.txt` and `SHA256SUMS` |
| `autorun_dtt_camweb.sh` | The kit's camweb launcher for the card root |
| `OWNER-README.md` | The owner's guide: kit or Phase 0, what each part changes, how to see it working, logs, removal. Copied to the kit root as `README.md` and to the card as `README-DTT-TEST-KIT.md` |
| `NOT-FOR-FLASHING.md` | Goes next to `slot.img`: the Phase 0 steps that gate it |
| `smoke.sh` | Runs the built card kit in Docker (linux/arm/v7, no network) and checks it (below) |

## Build and test

```sh
tools/testkit/build.sh             # SD-card kit + slot image (Docker running)
tools/testkit/build.sh --no-slot   # SD-card kit only
tools/testkit/smoke.sh             # alpine busybox
DTT_CAMERA_ROOTFS=~/a800s-rootfs tools/testkit/smoke.sh   # the camera's busybox and autorun hook
```

`DTT_CAMERA_ROOTFS` is a rootfs you extracted from your own 350d `FW_DR2800.bin` outside the repo (`fwtool split`, then `gzip -dc rootfs.es | bsdtar -xf -`). `smoke.sh` imports it as a local Docker image for the run and deletes it afterwards. Never commit it.

Output:

```
out/camera-test-kit/
  README.md                       the owner's guide
  MANIFEST.txt, SHA256SUMS        size and sha256 of every file
  sd-card/                        copy its contents to the card root
    autorun_dtt_camweb.sh         this directory's launcher
    autorun_dtt_net.sh            netd/stopgap/autorun_dtt_net.sh, unchanged
    README-DTT-TEST-KIT.md
    dtt-kit/camweb, BUILD.txt     (+ en.dttvoice once voice/packs/en.dttvoice exists)
    dtt-net/netd                  no ENABLE: the stopgap stays off
  phase1-slot-image-NOT-FOR-FLASHING/
    slot.img, sizes.txt, BUILD.txt, legal-*.csv, NOT-FOR-FLASHING.md
```

`build.sh` refuses to finish if the card tree holds a firmware update or vendor trigger file (`FW_*`, `*.bin`, `FORCEUPD*`, `SKIPMD5*`, `UPD*`, `Apk_*`, `EUIAUTH*`), a `config.txt` or `dtt-net/ENABLE`; if an autorun file contains `exit`, a shell option, `reboot`, or a flash, env, UBI, settings-store, recorder or module command; or if the two autorun files, sourced one after the other in one shell under `sh` and `dash`, do not return or write to a card without the kit. It also checks that both binaries are static 32-bit ARM ELF files and that `slot.img` fits the slot maximum.

`smoke.sh` mounts a copy of the card at `/mnt/mmc` and, with `DTT_CAMERA_ROOTFS`, runs the camera's own `/bootconfig/bin/check_for_mmc.sh`, which sources the autorun files. It checks that:
- the hook gets control back;
- camweb runs once from `/tmp`, in real mode, and a second run of the hook (350d runs it again after parking mode) does not start another;
- `hello.features` is exactly `events, live, files, gps, time, clients, voice`;
- the SSID comes from `/tmp/hostapd.conf`, and the passphrase goes to a 0600 file in RAM and never reaches the card;
- `dtt-kit/data/` and `dtt-kit/logs/` are written, and nothing else on the card except 350d's `autorun_debug.txt`;
- the container's own filesystem is unchanged;
- the launcher logs camweb's exit;
- with `autorun_phase0.sh` in the card root, camweb is not started and `launcher.log` says why.

## What the kit runs, and why only that

| Component | In the kit | Why |
|---|---|---|
| camweb | yes, real mode (not `-mock`) | The API and web UI read the stock recorder through nvconf reads, the SD card and the stock RTSP server; nothing on stock needs replacing. |
| netd stopgap | yes, **off** unless `dtt-net/ENABLE` | As documented in netd/README.md. The kit ships no iptables tools, so S1 is skipped; S2 edits only `config.txt` on the card. |
| recorderd | no | Its SigmaStar backend is a stub (`run` exits "no camera backend"), and a second recorder would fight `cardv` for the sensors, ISP and encoder. `sim` would write simulated clips onto the owner's card. |
| shell | no | The stock `zkgui` owns `/dev/fb0` and the keys; the key codes and display format wait for Phase 0. |
| powerd | no | `run` arms `/dev/watchdog` and can power the camera off; stock does both today. `probe` is a Phase 0 tool. |
| dtt-supervisor, dtt-updater | no | Parts of our own OS; the updater writes flash. |
| dtt-bench, Phase 0 scripts | no | Their own cards and READMEs (tools/bench, tools/phase0). |

### camweb on stock

What camweb needs on the stock firmware, and what the launcher does about it:

- **No flash writes.** In real mode the only paths that write the camera's flash are `PATCH /settings` (`nvconf set`, stored on the UBI `miservice` volume at `/config`) and the `factory_reset` action (`FactoryReset 0` to `cardv`). `format_sd` would erase the owner's recordings. The launcher therefore starts camweb with `-features events,live,files,gps,time,clients,voice` (new flag, camweb/README.md): `settings` and `actions` are absent, so those endpoints answer 501 `not_supported` and the app hides them. Recording start and stop and the photo action go with them: they are in the same feature. What is left writes only to the card (`dtt-kit/data/`, deletes the owner asks for) and sets the system clock.
- **Data on the card, always.** `-data /mnt/mmc/dtt-kit/data`. The 350d rootfs has no `/data`; its root is a ramfs, so a `/data` made there is lost at every power-up. The card keeps pairing across power-ups and keeps "delete the files" a complete removal. The keys are readable by anyone with the card (FAT; camweb/README.md "Data directory"), acceptable for a test.
- **Voice.** `voice` is offered (`-voice-builtin /mnt/mmc/dtt-kit/en.dttvoice`). Packs are checked and stored in `dtt-kit/data/voice/`; nothing plays them on stock (the stock recorder owns the speaker; the player is recorderd's, Phase 2). No pack exists yet: the clips need a `voicegen render` (paid Sarvam call), so `GET /voice` reports built-in English with `id: null`, and `build.sh` adds `en.dttvoice` once `voice/packs/en.dttvoice` exists.
- **Hotspot details for the QR code.** 350d's `ApkAp.sh` writes `/tmp/hostapd.conf` at each AP start and copies the SSID and passphrase to nvconf. In STA mode it copies the home SSID and a masked passphrase there instead. So the launcher waits up to 60 s for `/tmp/hostapd.conf` and passes its `ssid=` as `-hotspot-ssid` and its `wpa_passphrase=` through a 0600 file in `/tmp` (`-hotspot-passphrase-file`, never on the command line or the card). Without the file, camweb falls back to nvconf. The BSSID is `wlan0`'s MAC (camweb's default).
- **Nothing keeps the card busy.** The 350d hook runs the autorun files with stdout on the card (`autorun_debug.txt`). The launcher's background subshell has stdin, stdout and stderr on `/dev/null` and works from `/`. camweb runs from `/tmp/camweb` and logs to `/tmp/dtt-kit-camweb.log`; the subshell appends new lines to `dtt-kit/logs/camweb.log` every 15 s and closes it each time. So no file on the card stays open, and USB-disk mode or a format from the camera menu can still unmount it. Limits: the RAM log is emptied after 1 MiB has been copied (2 MiB if the card cannot be written), and the card copy stops at 4 MiB per power-up. The logs of the two previous power-ups are kept as `.1` and `.2`.
- **Refusals**, each logged in `launcher.log`: `dtt-kit/DISABLE` exists; `autorun_phase0.sh` is in the card root (Phase 0 must measure stock); an older `autorun_camweb.sh` is in the card root (it would start camweb with every Phase 1 feature, settings writes included, and the two would fight over port 8080).
- No restart: if camweb exits, the launcher logs the status and leaves it until the next power-up.

## Depends on Phase 0 (or the first real run)

- Whether anything else listens on port 8080 (`cardv`'s RTSP-over-HTTP tunnel port is unknown; PHASE0 step 7). camweb then fails to bind, and `launcher.log` and `camweb.log` say so.
- When the autorun runs relative to the AP start (`launcher.log` notes whether `/tmp/hostapd.conf` was there), and whether the hotspot BSSID equals `wlan0`'s MAC.
- How `cardv` and 350d's USB-disk mode unmount the card while camweb serves a download.
- camweb's limitations on first real use (camweb/README.md "Limitations"): `rtsp 1`, `nvconf get` output, RAM and CPU next to the stock recorder.
