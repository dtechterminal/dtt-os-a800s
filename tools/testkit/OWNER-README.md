# DTT OS camera test kit (A800S with the 350d firmware)

This kit runs our camera web app and API (`camweb`) on your camera **from the SD card**, next to the stock 70mai recorder. It installs nothing on the camera and writes nothing to its flash. To remove it, delete the files from the card.

You need:
- the A800S running the 350d custom firmware, which runs `autorun_*.sh` files from the card at power-up. Your card shows it does: `debug.txt` has `check_for_mmc.sh detected` lines and there is an `Autorun_completed/` folder;
- a laptop or phone to join the camera's Wi-Fi;
- for the app: the DTT app built for the real camera (`app/`: `./gradlew assembleDebug -Pdtt.camera=core`; the default build only talks to a simulated camera);
- for pairing and browser sign-in: telnet to the camera, until our own camera display (`shell`) exists. Put `telnet=1` in the card's `config.txt` for the test and take it out afterwards (telnet is a root shell open to anyone on the camera's Wi-Fi).

## Kit or Phase 0 card: one at a time

The same card can carry this kit or the Phase 0 checklist (`docs/PHASE0.md` in the repo), not both at once.

| | This kit | Phase 0 card |
|---|---|---|
| What it is for | Trying camweb, the API and the app on the stock firmware | Backing up the flash and measuring CPU, RAM, SD and heat **of the stock camera** |
| Flash | Writes none | Steps 1–7 read only; step 8 (the recovery test) writes everything on purpose |
| Card root | `autorun_dtt_camweb.sh`, `autorun_dtt_net.sh` | `autorun_phase0.sh` and nothing else that starts with `autorun_` |
| Needed before Phase 1 is flashed | No | **Yes** (the gate below) |

**To switch to Phase 0:** move `autorun_dtt_camweb.sh` and `autorun_dtt_net.sh` off the card (or into the `dtt-kit/` folder: only files in the card root are run). The `dtt-kit/` and `dtt-net/` folders can stay. As a safety net, the kit's launcher also refuses to start camweb when it sees `autorun_phase0.sh` in the card root, so a Phase 0 run stays stock even if you forget. The netd stopgap is off anyway unless you enabled it (below); if you did, remove `dtt-net/ENABLE` too.

**To switch back:** put the two `autorun_dtt_*.sh` files back in the card root and make sure `autorun_phase0.sh` is not there (Phase 0 moves it into `Autorun_completed/` after its run).

The kit writes no flash, so it does not need the Phase 0 backup to be safe to try. The Phase 0 backup still has to come first before anything is ever flashed (Phase 1).

## What is in the kit and what each part changes

| On the card | What it does | What it changes |
|---|---|---|
| `autorun_dtt_camweb.sh` | At every power-up, copies `dtt-kit/camweb` to the camera's RAM (`/tmp`) and starts it in the background, about 10 s after boot (up to 60 s more while it waits for the hotspot). Never moves itself, never calls `exit`. | RAM only, plus the files in `dtt-kit/` on the card |
| `dtt-kit/camweb` | The web app and API on port 8080 (the real camera mode, not the simulator), with these parts on: status and events, live view (front and rear), the album (list, download, **delete**), GPS logs, setting the camera clock, paired phones, and voice packs. | Its keys and paired phones in `dtt-kit/data/`; your recordings only when you delete one; the camera clock when the app or browser sets it |
| `dtt-kit/data/` | Made at the first start: the camera's identity and signing key, paired phones, browser sessions, recent events, an installed voice pack. | Card only. The card is FAT, so anyone holding the card can read these keys: fine for a test, not for daily use (our own OS keeps them on the camera). |
| `dtt-kit/logs/` | `launcher.log` (what the launcher did) and `camweb.log`, with the two previous power-ups as `.1` and `.2`. | Card only |
| `dtt-kit/BUILD.txt` | Build date, commit, sizes and sha256 of the binaries. | — |
| `autorun_dtt_net.sh`, `dtt-net/netd` | The netd stopgap. **Off**: it does nothing unless you create `dtt-net/ENABLE` (below). | Nothing while off |

What camweb does **not** offer in this kit, on purpose: camera settings and actions. Changing a setting makes the stock firmware save it to its settings store in the camera's flash, and the actions include factory reset and **formatting the card** (your recordings). So the kit starts camweb without them: their endpoints answer `501 not_supported` and the app hides them. Change settings on the camera's own menu as usual. Recording keeps running under the stock recorder the whole time; camweb never starts or stops it.

Not in the kit, and why:
- `recorderd` (our recorder): its camera backend is not written yet, and it would fight the stock recorder for the cameras and the encoder.
- `shell` (our camera display): the stock UI owns the screen and buttons; the key codes and display format come from Phase 0.
- `powerd`: it arms the hardware watchdog and can switch the camera off; the stock firmware does that job today.
- `dtt-supervisor`, `dtt-updater`: parts of our own OS (Phase 1); the updater writes flash.
- `dtt-bench` and the Phase 0 scripts: separate cards with their own instructions.

## Put it on the card

1. Turn the camera off and take the card out. Put it in the computer.
2. In the card's root folder, move these off the card if they are there: `autorun_camweb.sh` and the `camweb/` folder (an older camweb install: it would start camweb with settings writes on, and the kit refuses to run next to it), `autorun_phase0.sh`, `autorun_bench.sh`. Leave everything else as it is: `config.txt`, your recordings, `Autorun_completed/`.
3. Copy **the contents** of the kit's `sd-card/` folder into the card's root folder. The card root then has `autorun_dtt_camweb.sh`, `autorun_dtt_net.sh`, `README-DTT-TEST-KIT.md`, `dtt-kit/` and `dtt-net/`.
4. Optional, for pairing: add the line `telnet=1` to `config.txt` (350d setting).
5. Eject the card, put it in the camera, power on. Wait one minute.

## See it working

1. Join the camera's Wi-Fi from a laptop or phone. It is the hotspot you have today: 350d takes the name and passphrase from `config.txt` (`wifi_ap_ssid`, default `70mai_A800S`; `wifi_ap_pass`, default `12345678`).
2. Open **http://192.168.1.1:8080/**. You get the sign-in screen. If the page does not load, check `dtt-kit/logs/` (below).
3. Sign in a browser: telnet to the camera (`telnet 192.168.1.1`, log in as the 350d README says), run `/tmp/camweb -ctl login-open` and type the 6-digit code it prints into the page within two minutes.
4. Pair the app: in the telnet session run `/tmp/camweb -ctl pair-open`. It prints a QR code in the terminal (make the window tall enough). In the app choose *Pair* and scan it. When the app shows a 4-digit check code, compare it with `/tmp/camweb -ctl status`, then approve with `/tmp/camweb -ctl pair-approve` (or `pair-deny`). The typed 6-digit code is no use here: the app accepts it only for hotspots named `DTT-A800S-XXXX`.

What to try, in the app or the browser:
- Home: recording state, SD card space, Wi-Fi, temperature. There is no still picture on stock (the app shows live view on tap instead).
- Live view of the front and the rear camera; it stops when you leave the screen.
- The album: browse Normal, Event, Parking and Photo, play and download a clip, delete one you do not need (it is really deleted). Clips still being written cannot be deleted.
- GPS logs and trips, if the camera has a GPS fix.
- Setting the camera clock from the phone.
- Paired phones and browser sessions: list them, remove one.
- Camera voice: shows English as the built-in voice. Nothing is spoken yet: on stock firmware the stock recorder owns the speaker, and our player comes with `recorderd`. This kit has no voice pack file yet, so choosing another language has nothing to install.

Not available on stock (hidden or shown as unavailable): still pictures, thumbnails, Mark this moment, Not an event, Incident hashes, hotspot and home Wi-Fi management, updates, settings and actions.

## Logs (on the card)

| File | What |
|---|---|
| `dtt-kit/logs/launcher.log` | One block per power-up: started or not, and why; where the hotspot details came from; when camweb exited and with what status |
| `dtt-kit/logs/camweb.log` | camweb's own log, copied from RAM every 15 s (so the last 15 s before a power cut may be missing). It never contains passphrases, keys or codes |
| `dtt-kit/logs/*.1`, `*.2` | The two previous power-ups |
| `dtt-net/stopgap.log` | Only if you enabled the stopgap |
| `debug.txt`, `autorun_debug.txt` | 350d's own traces of the autorun |

If camweb stops, it is not restarted until the next power-up; `launcher.log` says so and `camweb.log` says why. Please send both logs with any report.

## The netd stopgap (optional, off by default)

It replaces the hotspot passphrase with a long per-camera one (PLAN §11 S2), on 350d only. To turn it on, create an empty file `dtt-net/ENABLE` on the card. At the next power-up it:
- checks that this is a 350d build it knows, and otherwise changes nothing;
- needs `config.txt` on the card, and keeps a copy of it once as `dtt-net/config.txt.before-dtt`;
- replaces the `wifi_ap_pass=` line in `config.txt` with the new passphrase. The camera uses it from the **power-up after that**. Every phone and laptop then has to join again with the new passphrase; it is written in `config.txt` on the card;
- skips the firewall (S1): the kit carries no iptables tools.

What it changes: `config.txt` on the card. 350d copies `config.txt` into the camera's settings store at every power-up anyway, so after that power-up the new passphrase is also stored there, just as when you edit `config.txt` by hand. To undo it, copy `dtt-net/config.txt.before-dtt` back over `config.txt` and delete `dtt-net/ENABLE`.

## Remove it

1. If you enabled the stopgap: copy `dtt-net/config.txt.before-dtt` back over `config.txt` first.
2. Delete from the card root: `autorun_dtt_camweb.sh`, `autorun_dtt_net.sh`, `README-DTT-TEST-KIT.md`, and the folders `dtt-kit/` and `dtt-net/`.
3. Take `telnet=1` out of `config.txt` if you added it.
4. Power the camera off and on. Nothing of the kit is left: it ran from RAM and kept its files on the card.
5. In the app, remove the camera (*Paired phones* on the camera side is gone with `dtt-kit/data/`).

To pause it without deleting anything, create an empty file `dtt-kit/DISABLE`.

## What this kit does not do

- It writes no flash: no partition, no boot chain, no U-Boot environment, no settings. There is no firmware file in it, and nothing that installs one.
- It does not change the stock recorder, the screen, the buttons, the Wi-Fi setup or any camera setting (the stopgap changes `config.txt` only if you turn it on).
- It does not survive removing the files: the camera is back to plain 350d at the next power-up.

## The Phase 1 image in the kit: not for flashing until Phase 0 passes

The folder `phase1-slot-image-NOT-FOR-FLASHING/` next to `sd-card/` holds our own OS image (`slot.img`). It is there for size and review only. **Do not put it on the card and do not flash it.** It has never booted on a camera, there is no installer for it, and the partition layout it assumes is a prediction. Its own `NOT-FOR-FLASHING.md` lists the Phase 0 steps that must pass first.
