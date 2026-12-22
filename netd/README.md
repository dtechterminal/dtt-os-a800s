# netd: network daemon for DTT OS

netd owns the camera's Wi-Fi:

- the hotspot (hostapd and udhcpd);
- the home Wi-Fi client (wpa_supplicant and udhcpc);
- the mDNS name `dashcam.local`, answered on home Wi-Fi only;
- the firewall (PLAN §11 S1).

camweb asks it for the hotspot details and for passphrase rotation over a local socket. netd also includes the **Phase 1 stopgap** (S1, S2) for the stock firmware with the 350d autorun.

Status (18 Dec 2026): written and tested on the host and in an emulated ARMv7 container. **It has not run on a camera.** Phase 0 has not run yet, so every hardware fact below comes from the firmware images (Evidence) or is marked *Phase 0*.

## What it does

| Area | Behaviour | Source |
|---|---|---|
| Identity | SSID `DTT-A800S-XXXX`. The BSSID is the Wi-Fi MAC read at first start, or a random locally administered MAC if that MAC is unusable. netd records it in `state.json` and sets it on the interface before every hostapd start, so it never changes: not on reboot, not on fallback, not on rotation. | CONTRACTS |
| Band | Channels are tried in this order: 5 GHz channel 36 (preferred), then 40, 44 and 48, then 2.4 GHz channel 6 (`--fallback-channel`). A channel is used only if the driver reports it usable (`iw phy`: not disabled, no-IR or radar). HT40 is used on 36+40 and 44+48 when the driver offers it. If hostapd exits within 2 s, or dies 3 times in a row on one channel, netd moves to the next. If every channel fails, the hotspot stays down and netd retries every 60 s. **With concurrent home Wi-Fi the hotspot moves to the home network's channel** when that is one of these channels and usable (see "Concurrent home Wi-Fi" below); a 2.4 GHz home network means a 2.4 GHz hotspot. | CONTRACTS, PLAN §5 |
| Security | **The DTT OS image is WPA2-PSK only** (owner, 19 Dec 2026): hostapd and wpa_supplicant are built with hostap's internal crypto and no SAE, so there is no OpenSSL in the slot (os/README.md), the capability check finds no SAE (`caps.rs` looks for a message only SAE code prints; from 2.10 `sae_password` alone is there without SAE too), and `status` reports `wpa3: false`. `post-build.sh` fails the build if SAE or OpenSSL come back. The SAE path below stays for builds that have it. Always `wpa=2`, `rsn_pairwise=CCMP`, `auth_algs=1`, `ap_isolate=1`. `WPA-PSK SAE` with `ieee80211w=1` and `sae_require_mfp=1` (API `wpa3-sae-transition`) only when hostapd has SAE and PMF and the driver has BIP-CMAC. Otherwise `WPA-PSK` (`wpa2-psk`), with PMF optional if supported. Never open, TKIP, WEP or WPS. `hostapd::check` re-validates every generated file before it is written. | CONTRACTS, UI-12, PLAN S3, S4 |
| Passphrase | CONTRACTS format (4×5 from 31 symbols, about 99 bits), rejection-sampled from `getrandom`. Saved (`state.json`, mode 0600, atomic write) before anyone sees it. Rotation (`rotate`, *Forget all*) saves first, emits an event, and restarts hostapd after `apply_in_s` (default 10 s) so the reply reaches the phone over the old network. | CONTRACTS, API.md §10.4 |
| DHCP | udhcpd on the hotspot hands out `192.168.1.10`–`.20`/24. It advertises **no router and no DNS**, so phones keep mobile data for the internet and use the hotspot only for the camera. | PLAN §5 |
| Home Wi-Fi | wpa_supplicant with RSN/CCMP (SAE and PMF only when supported), the SSID written in hex, plus udhcpc. Both run only while a home network is configured (about 3.6 MB PSS together on the camera); without one there is no `wlan1` and neither process. When the driver allows AP and station at once (`iw` combination with total ≥ 2), netd adds `wlan1` and keeps the hotspot, which follows the home network's channel (below). Otherwise home mode stops the hotspot, and clearing the home network brings it back. | API.md §10.4 |
| mDNS | A minimal responder (A/ANY for `dashcam.local`, QU and legacy-unicast replies, known-answer suppression, announcement). It runs only while home Wi-Fi has an address, is bound to that address, and ignores packets from outside its subnet. | CONTRACTS |
| Firewall (S1) | `iptables-restore` input: one chain `dtt-<iface>` per interface, jumped to from INPUT; FORWARD DROP; loopback untouched. On the hotspot: only DHCP (udp 67) and camweb (tcp 8080). On home Wi-Fi: camweb, mDNS, DHCP client and replies (conntrack if present, else a stateless fallback). Everything else is dropped, including RTSP 554 and the vendor web/CGI on 80. The rules are dry-run (`--test`), applied, read back with `iptables-save` and rolled back if they are not in place. IPv6 gets matching rules, or `disable_ipv6=1` when there is no ip6tables. **Applied only when the kernel has netfilter and the tools exist; otherwise the status is `unavailable` and nothing changes.** | PLAN §11 S1 |

### Concurrent home Wi-Fi

The ssv6x5x driver runs the hotspot (`wlan0`) and the home station (`wlan1`) at the same time **on one channel only** (`#channels <= 1`). A home network on another channel can never be joined: wpa_supplicant logs "Authentication request to the driver failed", puts the BSS on its ignore list and disables the network for a while (CAMERA-ISSUES A18, A29). So in concurrent mode (`concurrent_home`, hotspot up, a home network configured) netd moves the hotspot to the home network's channel. Code: `Netd::follow_home` in `src/daemon.rs`, timers in `daemon::follow`, `iw` parsers in `src/scan.rs`.

- **Where the hotspot runs.** netd reads the hotspot's operating frequency from the interface (`iw dev wlan0 info`, `channel 40 (5200 MHz), …`), not from hostapd.conf's `channel=`. They can differ: with `[HT40+]` on 36, hostapd 2.7 makes 40 the primary when it sees beacons on 40 and none on 36 ("Switch own primary and secondary channel to get secondary channel with no Beacons from other BSSes"). A home network on 40 does exactly that (CAMERA-ISSUES A57). netd logs `hotspot: runs on channel 40 (5200 MHz), not the configured 36 (5180 MHz)` once and uses 40 for everything below. If `iw` gives no channel, the configured one counts.
- **Station link.** Every 10 s netd asks `iw dev wlan1 link`. While it is connected nothing happens (it is on the hotspot's channel by definition). If `iw` gives no answer, a home address counts as connected.
- **No off-channel scans while a phone is on the hotspot.** Every scan of another channel takes the shared radio off the hotspot's channel for a moment (dmesg `chan change ch N, type 0, off_chan 1`). That stalls a phone's live video: 51 % ping loss with wpa_supplicant scanning, 8 % without (A57). So wpa_supplicant scans only the hotspot's frequency (`scan_freq`, below), and netd scans other channels itself only once no station has been on the hotspot for 60 s (`follow::QUIET_S`; `iw dev wlan0 station dump` each 10 s link check while the station is not connected; if the list cannot be read, netd assumes a phone). The 60 s count from netd's first look after start, so a phone that joins soon after boot never meets a scan of other channels. netd logs each change: `home: scans stay on the hotspot's 5200 MHz (a phone is connected to it)` (or `(its station list cannot be read)`, `(until it has had no phone for 60 s)`) and `home: no phone on the hotspot for 60 s; netd may scan every channel for "…"`. A phone joining stops the scans at the next link check. Once it has been gone for 60 s, the next link check scans at once.
- **Finding the channel.** Once the station has been unconnected for 20 s (and, for full scans, the hotspot has had no phone for 60 s), and then at most every 60 s, netd looks for BSSes of the home SSID. With no phone for 60 s it scans every channel itself (`iw dev wlan1 scan`, the kernel's cache if that fails). Otherwise it only reads the kernel's scan cache (`iw dev wlan1 scan dump`, no air time), which wpa_supplicant fills from the hotspot's frequency. Entries last seen over 30 s ago are ignored, and a BSSID listed on two channels counts on the one seen most recently (a router that just changed channel). The SSID must match exactly (iw's `\xNN` escapes are decoded).
- **Staying.** If a BSS of the home network is on the hotspot's channel and within 10 dB of the strongest one, the hotspot stays (two access points of one network on different channels). If the station still has not joined after 120 s, netd restarts wpa_supplicant, at most every 300 s: a stale BSS or a temporary disable can otherwise keep it off for 20 minutes (A29).
- **Moving.** Otherwise netd takes the strongest BSS on a channel the hotspot may use: a contract channel (5 GHz 36–48, 2.4 GHz 1–11) that `iw phy` reports usable (not disabled, no-IR, passive or radar). A dual-band network with its 5 GHz radio on a DFS channel is therefore followed on 2.4 GHz. netd logs `hotspot: following home network to channel N`, puts that channel first in the plan list (HT40 pairing as usual) and restarts hostapd, then restarts wpa_supplicant (no wpa_cli on the image), which also drops its scan cache, ignore list and back-off. If hostapd will not start there, the usual order applies (36, 40, …), and that channel is not tried again for 30 min (`hostapd_failed`).
- **Blocked.** If no BSS of the home network is on a usable channel (DFS 52–144, 149 and other channels outside the FCC grant, no-IR, or the 30 min `hostapd_failed` back-off), the hotspot stays where it is, because the phone app depends on it. `status` reports `capabilities.concurrent_blocked` = `{"band", "channel", "reason"}` with reason `dfs`, `outside_contract`, `driver` or `hostapd_failed` (otherwise `null`). netd logs this once per change.
- **Against flapping.** At most one move every 300 s. While a phone is associated to the hotspot (`iw dev wlan0 station dump`), or when that cannot be read, the hotspot moves only once home Wi-Fi has failed for 600 s: a move drops the phone for a few seconds. Each deferral is logged once. With a phone there, netd only has the scan cache to go by, so in practice the hotspot moves only if the cache still shows the home network elsewhere. Otherwise it moves once the phone has been gone 60 s. Home Wi-Fi on another channel waits while a phone uses the hotspot. It is not lost: the camera follows the home network once the phone leaves.
- **Station frequency.** wpa_supplicant gets `freq_list=<hotspot frequency>` and `scan_freq=<hotspot frequency>` in its network block, plus the global `freq_list=<hotspot frequency>`. So it never tries a BSS on another channel and never scans one. In wpa_supplicant 2.7 a network's `scan_freq` sets the frequencies of every normal scan. Its retry list after a failed connection and the global `freq_list` are used only when no network has set one. Scheduled scans use the global `freq_list` only. Only the operating (primary) frequency is listed, not the other half of an HT40 pair: a scan visit there is still a channel change. A station can share the AP's channel only with the same control (primary) channel (cfg80211's channel compatibility rule), so a BSS whose primary is the other half cannot be joined anyway. Whenever the hotspot's frequency changes, netd restarts wpa_supplicant with the new one: in the same tick when netd restarted hostapd (a fallback after 3 deaths, a retry after every channel failed, a rotation that landed elsewhere), after a follow move, and within 10 s when hostapd or the driver moved it (the HT40 primary switch). The log reads `home: restarting wpa_supplicant (the hotspot is now at 5200 MHz, wpa_supplicant was set to 5180 MHz)`.
- Hotspot-only mode (no home network), single-interface drivers and home mode with the hotspot down are unchanged. Clearing or replacing the home network leaves the hotspot where it is. After a reboot the hotspot starts on 36 again. With no phone, it follows a home network on another channel within about 60–70 s (the 60 s without a phone count from netd's first look). A home network on the hotspot's channel is joined at once.

Seen on the camera (A57): ssv6x5x does scan other channels from `wlan1` while the AP beacons, and the hotspot's stations lose frames meanwhile. Not verified on the camera yet: whether it accepts an HT40 AP next to a station associated in HT20, and how long phones take to find the hotspot on its new channel.

All system access goes through the `Sys` trait (`src/sys.rs`): files, commands, processes, randomness, time. `RealSys` is the only implementation that touches the system. `FakeSys` (`src/fake.rs`) runs everything in memory in the tests.

## Socket contract (netd ↔ camweb)

camweb is the only client. It needs no changes to its HTTP API: it fills `GET /api/v1/network`, the pairing QR and bundle, and `POST /api/v1/network/hotspot/rotate` from these replies. The other agent's `HotspotInfo` seam in camweb is the place to plug it in.

- **Transport:** a Unix stream socket at `/run/netd/netd.sock` (`--socket`), mode 0600 (`--socket-mode`). It must be owned by the user camweb runs as. At most 8 connections. A connection that sends nothing for 60 s is closed, except after `subscribe`.
- **Framing:** one JSON object per line (`\n`), UTF-8, at most 4096 bytes per line. A longer line gets `too_large` and the connection is closed. Every message carries `"v": 1`. Requests may carry an `"id"` (any JSON value), which the reply echoes. Clients must ignore unknown fields.
- **Replies:** `{"v":1,"id":…,"ok":true, …result fields}` or `{"v":1,"id":…,"ok":false,"error":{"code":…,"message":…}}`. Codes: `bad_request` (not JSON, wrong `v`, no `cmd`), `unknown_command`, `invalid_value`, `unavailable` (for example, the state could not be saved; nothing changed), `too_large`, `busy` (too many connections; for `rotate` and `home_clear` also: netd was busy for 4 s, for example starting hostapd, and nothing changed).

| `cmd` | Request fields | Reply fields |
|---|---|---|
| `hotspot` | none | `hotspot`: `ssid`, `bssid`, `passphrase`, `security` (`wpa2-psk` or `wpa3-sae-transition`), `address`, `port`, `generation`, `state` (`up`/`down`); `band` (`5ghz`/`2.4ghz`) and `channel` when up; `applies_in_s` while a rotation is pending. |
| `status` | none | `mode` (`hotspot`/`home`), `hotspot` (as above, **without `passphrase`**), `home` (`configured`, `connected`, `running`, `ssid`, `ip`, `mdns`; `band` and `channel` of the home network once seen), `firewall` (`state`: `not_applied`, `unavailable`, `applied`, `failed`, with details), `capabilities` (`wpa3`, `pmf`, `concurrent_home`, `concurrent_blocked`: `null` or `{"band","channel","reason"}` when the hotspot cannot follow the home network, `netfilter`). |
| `rotate` | `apply_in_s` 0–60 (default 10), `reason` `api`, `forget_all` or `owner` (default `api`) | `hotspot` (new passphrase, `generation` + 1), `apply_in_s`. camweb sends it for *Forget all* (2 s) and, with `home_clear`, for a factory reset (5 s), both with reason `forget_all` |
| `home_set` | `ssid` (1–32 bytes), `passphrase` (8–63 printable ASCII); `persist` (default `true`; `false` runs the network until netd stops without saving it, see below) | `home` |
| `home_clear` | `apply_in_s` 0–60 (default 0): the network is forgotten and saved at once, its link is dropped (and home mode goes back to the hotspot) after this. With one interface for both it is dropped sooner if the hotspot starts sooner (a `rotate` due first): dropped later it would take the hotspot's address. Clears a `persist: false` network and the saved one | `home` |
| `mode` | `mode`: `hotspot` or `home` (`home` needs a home network) | `mode` |
| `subscribe` | none | `{"ok":true}`, then events on this connection until the client closes it |

`persist: false` is for debug images only: `dtt-debug-lab wifi` joins the lab access point with it, so the lab network never reaches `state.json` and a release image flashed later does not run wpa_supplicant and udhcpc for it. While such a network runs, every save (`rotate`, `mode`, …) writes the home network `state.json` had instead, and `hotspot` mode if that leaves none, so home mode is never saved without a saved network to run. A saved home network with the same SSID is removed from `state.json` (an older debug image saved the lab network there). A release image cannot recognise such an old entry itself: nothing in `state.json` tells it from the owner's own network, and a release image does not know the lab SSID. So a camera that goes from an old debug image straight to a release image keeps joining the lab network until `home_clear` (the app's *Forget home network*, or `netd ctl '{"v":1,"cmd":"home_clear"}'` on the lab image); one boot of a debug image with this change removes it.

Events, one per line after `subscribe`:

```json
{"v":1,"event":"hotspot","reason":"state|rotated|applied","hotspot":{…as in status, never the passphrase}}
{"v":1,"event":"home","home":{"configured":true,"connected":true,"running":true,"ssid":"…","ip":"192.168.0.50","mdns":true}}
```

`rotated` means the passphrase has changed and is saved, and hostapd will restart after `applies_in_s`. `applied` means hostapd now runs with it. On either event camweb fetches the new passphrase with `hotspot`. Events never carry a passphrase. A subscriber that falls 64 events behind is dropped and has to reconnect.

Example:

```sh
netd ctl hotspot
netd ctl '{"v":1,"id":1,"cmd":"rotate","apply_in_s":0,"reason":"forget_all"}'
```

## Phase 1 stopgap (stock firmware with the 350d autorun)

`stopgap/autorun_dtt_net.sh` plus `netd stopgap` apply as much of S1 and S2 as the stock firmware allows. It is **off unless the card has `dtt-net/ENABLE`**. It writes nothing to flash itself. The command is behind the cargo feature `stopgap`, on by default: `netd/build.sh` and the tests have it, and the camera image's own binary (dtt/) is built without it, because no DTT OS image can run it (about 10 KB compressed).

Card layout (`netd/build.sh` makes `dist/`):

```
/autorun_dtt_net.sh      sourced by the 350d boot script; never exits; returns at once
/dtt-net/netd            static ARMv7 binary, copied to /tmp/dtt-netd and run in the background
/dtt-net/ENABLE          create to enable; optional lines "s1=off", "s2=off"
/dtt-net/ROTATE          optional: new passphrase at the next power-up (renamed to ROTATE.done first)
/dtt-net/bin/            optional: static iptables-restore and iptables-save (S1 only)
/dtt-net/stopgap.log     what was done or skipped and why; never the passphrase
```

What it does, in order. On any doubt it skips the step and logs why.

1. **Fingerprint.** `/customer/scripts/cfg_common.sh` must exist (the 350d firmware), and the sha256 of `/customer/wifi/ApkAp.sh` must be one of the two 350d 2.2.31ww builds it was checked against (`stopgap::KNOWN_APKAP`). Otherwise it changes nothing. Stock 2.2.31ww never runs SD scripts at all.
2. **S2: per-camera passphrase.** It needs `config.txt` on the card, with `wifi_mode` empty or `AP`. It generates a CONTRACTS passphrase once and keeps it in `/data/dtt-net/hotspot.json` (or `dtt-net/data/` on the card when `/data` is not writable). It backs up `config.txt` once to `dtt-net/config.txt.before-dtt`, then replaces exactly one `wifi_ap_pass=` line (keeping CRLF) and reads it back. 350d imports `config.txt` into nvconf at boot and `ApkAp.sh` builds `/tmp/hostapd.conf` from it, so the new passphrase takes effect at the **next power-up**. The log says `applied`, `pending` or `active` (when `/tmp/hostapd.conf` already uses it). If the record is lost (for example, `/data` was not persistent), it adopts a valid passphrase already in `config.txt`, so paired phones keep working. Without `config.txt`, 350d forces `12345678` and the stopgap does not create the file.
3. **S1: firewall.** It needs `/proc/net/ip_tables_names` **and** `iptables-restore`/`iptables-save` (in PATH or `dtt-net/bin/`, copied to `/tmp/dtt-net-bin`). It refuses if the filter table already holds rules it did not write. It applies the `Either`-role chain on `wlan0`: tcp 8080, the DHCP server and client, stateless replies, everything else dropped. If `config.txt` has `telnet=1` or `ftpd=1`, those ports stay open and the log carries a warning, because the owner asked for them.

Limits that cannot be fixed on stock:

- hostapd 2.7 there has no SAE and no PMF (Evidence E9), and `ApkAp.sh` writes `wpa=3` with TKIP for WPA1. The stopgap leaves `ApkAp.sh` alone: changing it would mean writing the customer partition.
- The stateless S1 fallback accepts UDP from source ports 53 and 123, and TCP without SYN, on `wlan0`. That is needed for the STA case without conntrack. It allows no new TCP connection to 554 or 80, but a UDP service would be reachable from those source ports.

## Phase 0 dependencies

Read these after Phase 0 step 7 (`phase0-host net <out>` prints them):

1. **Netfilter**: is `/proc/net/ip_tables_names` present, and what are `CONFIG_NETFILTER`, `CONFIG_IP_NF_IPTABLES`, `CONFIG_NF_CONNTRACK` and `CONFIG_IP6_NF_IPTABLES`? The firmware ships no iptables tool and no netfilter module. If netfilter is not built in, S1 by firewall is impossible on the stock kernel, both for the stopgap and for netd until our own kernel (Phase 2).
2. **iptables tool licence**: if netfilter exists, the owner must decide whether to put a static GPL-2.0 `iptables-restore`/`iptables-save` on the card (`dtt-net/bin/`). netd does not ship one.
3. **Exposed services**: `info/socket_owners.txt` and `proc_net_sockets.txt`. Is live555 RTSP (554) bound to `0.0.0.0`? Is goahead (80) up in AP mode? Does cardv's RTSP-over-HTTP tunnel listen on a port, possibly 8080, which would collide with camweb?
4. **hostapd / wpa_supplicant build options** (`info/wifi_bins.txt`): confirms no `sae_password`/`ieee80211w` on the camera, and whether the driver lists BIP-CMAC (`00-0f-ac:6`) in `iw phy`. This decides `wpa2-psk` versus `wpa3-sae-transition`.
5. **Driver** (`iw_phy.txt`): which of channels 36–48 are usable (no-IR or radar flags), HT40 on 5 GHz, and whether an AP + managed combination exists (concurrent home Wi-Fi). Also whether the driver accepts a MAC change while down (the fixed BSSID). netd falls back to hostapd `bssid=` and logs it.
6. **Passphrase storage** (`info/passphrase_locations.txt`): which of `wireless.ap.wpa.psk`, `Camera.Menu.WifiPasswd`, `CFG.wifi_ap_pass` and `/tmp/hostapd.conf` agree with the running hostapd, and their shapes. This confirms the S2 path through `config.txt`.
7. **Persistence of `/data`**: whether `/data` exists and survives reboots on the camera. If it does not, the stopgap keeps its record on the card.
8. **Autorun timing**: whether `ApkAp.sh` has already started the hotspot when `autorun_*.sh` runs (from `stopgap.log` and `/tmp/hostapd.conf` timestamps). It only changes whether S2 shows `pending` or `active` on the first boot.
9. **CPU features** (`auxv.bin`, `cpuinfo.txt`): NEON and VFPv4 on a Cortex-A7 would allow `-C target-cpu=cortex-a7` for all product crates.

## Build

```sh
sh netd/build.sh          # dist/dtt-net/netd (static musl ARMv7, rust-lld) + dist/autorun_dtt_net.sh
cargo run -p netd -- render --iw-list some-iw-list.txt   # see the generated configs on the computer
```

## Test

```sh
cargo test -p netd        # 33 unit + 34 integration tests: FakeSys daemon over a real Unix socket,
                          # stopgap scenarios, autorun sourced by sh
# ARMv7 (emulated): build the test binaries, then run them in alpine linux/arm/v7
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld \
  cargo test -p netd --no-run --target armv7-unknown-linux-musleabihf
docker run --rm --platform linux/arm/v7 --network none -v <copy of the test binaries>:/b:ro \
  -v "$PWD/netd:$PWD/netd:ro" alpine:3.20 sh -c 'for b in /b/*; do $b; done'
```

The integration tests cover:

- first start: WPA2/CCMP on channel 36 with the hardware BSSID, no router or DNS in DHCP, file modes;
- fallback to 2.4 GHz with the same BSSID;
- all channels failing: down, never open, and the 60 s retry;
- a crash-looping hostapd moves to the next channel;
- a dead udhcpd, and a dead udhcpc while wpa_supplicant runs, is started again: at once, then after 5 s doubling to 60 s while it keeps dying (the hotspot still counts as `up`);
- rotation: saved first, applied later, never in events or logs, and a rotation that cannot be saved changes nothing; two in a row; `busy` while hostapd starts, with nothing changed later either;
- a factory reset on the home network: the link stays until the answer is out, then the hotspot starts once with the new passphrase; a power cut in between;
- the firewall applied against a fake kernel table;
- single-interface home mode;
- concurrent home Wi-Fi with a real mDNS query on loopback;
- the hotspot following the home network (`tests/follow.rs`): 40, 2.4 GHz 11, a dual-band network on DFS, DFS 100 and 149 blocked, at most one move per 300 s and the 10 dB stay margin, a phone on the hotspot, a channel hostapd fails on, a stuck station, hotspot-only and single-interface unchanged;
- the full socket contract, including every error code;
- the stopgap: disabled, unknown firmware, apply, pending, active, ROTATE, adopting a lost record, STA mode, a read-only card, S1 with tools on the card, a foreign rule set, owner-enabled telnet/FTP;
- the autorun script: sourced, no `exit`, off by default.

The generated rule sets (`netd render`, with and without `--conntrack`) were loaded with `iptables-legacy-restore --test`, then for real, and the same for ip6tables, in a Debian container with `NET_ADMIN`. `iptables-legacy-save` prints the chain and jump lines exactly as `firewall::installed` expects.

On 18 Dec 2026 the release binary was also run through `autorun_dtt_net.sh` under the camera's own busybox 1.20.2 ash (linux/arm/v7 emulation, firmware files outside the repo) with the real 350d `ApkAp.sh` and `cfg_common.sh`. First boot: S2 `applied`. Second boot: `pending`. S1 skipped (no tools). `config.txt` kept CRLF.

## Dependencies

All MIT OR Apache-2.0, latest stable on crates.io when checked (18 Dec 2026):

- `serde` 1.0.230
- `serde_json` 1.0.157
- `getrandom` 0.4.4 (passphrases, random BSSID)
- `socket2` 0.6.7 (mDNS multicast options)
- `libc` 0.2.191 (`kill`, `signal`)
- `sha2` 0.11.3 (stopgap fingerprint)

No async runtime. Threads: socket accept, one per connection, mDNS.

## Evidence

The firmware facts are in docs/PHASE0.md, Evidence E9. They come from the images in `~/a800s-firmware/` (stock = `350d-2.2.31ww-OTA-repo`, PackTime 20260204112820; 350d = `350d-2.2.31ww-repo` and `350d-2.2.31ww-release`), split with `fwtool` outside the repo. Nothing from them is in the repo.
