# Diagnostics and problem reports

How a problem with the camera, the app or Android Auto reaches a GitHub issue with enough logs
to fix it, and without the owner's private data. The issue tracker is public: anything in a
report can be read by anyone.

The pieces:

| Piece | Where | What |
|---|---|---|
| Log store | camera, `dtt-supervisor` (`[supervisor.log]`, supervisor/README.md "Logs") | every service's output and kernel warnings, the last 8 boots, redacted as written |
| Diagnostics bundle | camera, camweb `GET /api/v1/diagnostics` (API.md §19) | a ZIP: logs, versions, status, temperatures, card, faults, settings, netd |
| Redaction rules | `core/src/redact.rs` (`dtt_core::redact`) | one set of rules, used by the supervisor, camweb, the app (UniFFI) and `diagbundle` |
| App log | `app/phone/.../diag/AppLog.kt` | both packages' own log files, 512 KiB each at most |
| Report a problem | app, Settings › System › Diagnostics | collects, redacts, previews, then GitHub + zip |
| Issue forms | `.github/ISSUE_TEMPLATE/{camera,app,android-auto}.yml` | the fields the app fills in |
| `diagbundle` | `tools/diagbundle` | unpacks, summarises and checks a report on a computer |

Nothing is uploaded by the camera or the app. The owner opens the issue in the browser and
attaches the zip.

## On the camera

### Log store

The supervisor already starts every service, so it captures their stdout and stderr (a pty per
service), its own output and `/dev/kmsg` at warning level or worse. Release images keep them;
nothing depends on `dtt-sdlog` (lab images only), which still gets its console copy.

| | Card (`/mnt/mmc/.dtt-logs`) | `/data/logs` (fallback) | RAM (`/run/dtt/log`) |
|---|---|---|---|
| Used | while the card is mounted read-write | no card after 120 s, or card write errors | always (current boot) |
| Kept | 8 boots, at most 4 MiB | 8 boots, at most 512 KiB | 512 KiB (`current.log`) |
| Per boot | 512 KiB: first part + newest 3 of 4 | 128 KiB, same | |
| Write budget | ≤ 1 MiB/h, one append every 30 s (120/h) | ≤ 128 KiB/h, every 5 min (12/h) | |
| After a failure | stored within 10 s | within 60 s | |

- Lines are `<uptime s> <source>: <text>`; a `log: wall clock` line every 10 minutes places
  them in time. Each source may burst 2,000 lines, then 20/s; more is dropped and counted.
- Recording never waits for logging: a reader thread only fills a 256 KiB buffer, and a writer
  thread does all file work every 2 s. A slow card loses log lines, not frames. Files are
  opened, appended, `fdatasync`ed and closed each time, so cardv can always unmount the card;
  4 MiB is far below the ~500 MB of "other files" at which cardv complains about the card.
- The card holds only the hidden `.dtt-logs` folder; a card formatted in the camera loses it.
- Redaction happens before anything is written (below). The supervisor also learns the hotspot
  and home-network passphrases and names once a minute from netd's and hostapd's files and
  replaces them wherever they appear.
- A clean shutdown stores the rest (5 s at most). A power cut loses at most the last 30 s (card)
  or 5 minutes (`/data`).

### Diagnostics bundle

`GET /api/v1/diagnostics?boots=3` (API.md §19), signed like every other call, one at a time. The
ZIP has `manifest.json`, `versions.json` (release, git revision, recorder and its firmware,
PackTime, recorderd MD5, kernel), `status.json`, `system.json` (uptime, memory, temperatures,
card without serial or CID, the supervisor's service table), `recorderd.json`, `netd.json`,
`settings.json` (enumerated, boolean and numeric values only), `events.json` (faults, heat,
storage), `activity.jsonl` (last 200 entries) and `logs/` (this boot and the previous ones).
camweb redacts every file again with the secrets it knows.

## Redaction

`dtt_core::redact` (core/src/redact.rs) is the only implementation; everything that shares
text goes through it. It works line by line and on JSON by key, and is idempotent (redacting a
redacted file changes nothing, which `diagbundle check` relies on).

| What | Rule | Becomes |
|---|---|---|
| Known secrets | words learned from configuration or passed in (≥ 6 characters), anywhere | `[secret]` |
| Private keys | PEM `PRIVATE KEY` blocks | `[private key]` |
| Secret keys | values of `passphrase`, `password`, `psk`, `pass`, `pwd`, `secret`, `token`, `api_key`, `hmac…`, `cookie`, `authorization`, `session_id`, `signature`, `seed`, `salt`, `nonce`, `pin`, any `…key`/`…keys` (but `key_id`/`kid` stay) | `[redacted]` |
| Network names | values of any key containing `ssid` | `[ssid]` |
| Identities | `serial`, `sn`, `imei`, `imsi`, `iccid`, `msisdn`, `phone`, `email`, `username`, `account`, `owner`, `hostname`, `cid`, `camera_id`, `android_id`, `device_id`, device/Bluetooth/car names | `[id]` |
| Codes | `code`, `pairing_code`, `check_code` | `[code]` |
| GPS in NMEA | `$GxRMC`/`GGA`/`GLL`/…: latitude, longitude and hemispheres emptied, checksum `*--`; time, speed and course stay | |
| GPS in logs | the camera's `time,A,lat,lon,…` lines; `lat`/`lon`/`latitude`/`longitude`/`coords` values; decimal coordinate pairs anywhere (also in file names such as `lap_51.5007_-0.1246.csv`); `track`/`route`/`points` arrays; the speed-camera id in speedcamd's lines from before 22 Dec 2026 (`passed camera ID (closest N m)`: the list it came from is public) | `[gps]` |
| MAC addresses | anywhere; the maker's prefix (OUI) stays | `aa:bb:cc:xx:xx:xx` |
| E-mail addresses | anywhere | `[email]` |
| Phone numbers | `+` and 8–15 digits | `[phone]` |
| IMEIs | 15 digits with a valid Luhn check | `[imei]` |

Settings in the camera bundle are an allow-list: only enumerated, boolean and numeric values;
free text becomes `[text]`. Card details leave out the serial and CID. Time stays everywhere
(it is needed to read a log); speed, temperatures and versions stay.

Tests: `cargo test -p dtt-core redact` (15 tests with synthetic, real-looking samples: NMEA,
GPS log lines, hostapd and wpa_supplicant configurations, netd state, a service log, the
activity log, JSON documents, PEM keys, UTF-8), plus the supervisor's
`log_store_keeps_service_output` and camweb's `bundle_is_signed_complete_and_redacted`, which
check the store and the bundle end to end for leaks.

## In the app

### App log

`AppLog` (app/phone/src/main/kotlin/dtt/a800s/diag/AppLog.kt) writes info, warnings and errors
to `files/logs/app-0.log`, rotated to `app-1.log` at 256 KiB, through a bounded queue and a
background thread (callers never wait; a full queue drops lines and says so). It mirrors
logcat; `d` is logcat only. Uncaught exceptions are written with their stack before the
process ends. The link's state changes, live view and Android Auto, Library, Performance,
updates, speed cameras and exit reasons log through it.

Both packages keep their own log. "A800S live" (`dtt.a800s.live`) has no network and no
dtt-core; its `LogProvider` lends its two files read-only to the phone app, behind the
signature permission `LIVE_BRIDGE`.

### Report a problem

Settings › System › Diagnostics › **Report a problem**:

1. **What happened.** Camera, app or Android Auto; a short title; what happened (required);
   steps; *Include the camera's logs* (when the camera is connected and offers `diagnostics`).
2. **Collect.** The app log, the live package's log, this process's logcat (3,000 lines), the
   last exit reasons, versions (app, live package, phone model, Android), and the camera's
   bundle (`boots=3`, up to a minute).
3. **Redact.** Every file, the title, the description and the steps go through
   `dtt_core::redact`, with the hotspot name and passphrase, the camera's name, id and BSSID,
   the car's Bluetooth name and address and the phone's own name as known secrets. If the
   library cannot be loaded nothing can be shared.
4. **Preview.** The issue text and every file in the zip, each readable in full on the
   screen, under a notice that GitHub issues are public.
5. **Share.** *Open GitHub issue* opens the kind's form prefilled (title, labels, description,
   steps, versions, the log excerpt: the trouble lines and the last lines per source, the
   newest that fit in a 7,500-character URL). *Save zip to Downloads* (`Download/DTT/`) or
   *Share zip*. The owner reviews the form on GitHub, attaches the zip and submits.

The zip (`dtt-report-YYYYMMDD-HHMMSS.zip`, `dtt-diag-report-v1`):

```
report.json       format, kind, time, app/phone versions, camera versions, files, notes
issue.md          the issue as the form shows it, with the whole excerpt
app/app.log       this app's log
app/live.log      the "A800S live" package's log
app/logcat.txt    this process's logcat
app/exits.txt     why the app's last runs ended (Android 11+)
camera/…          the camera's bundle, redacted again on the phone
```

## Reading a report

```
cargo run -p diagbundle -- summary dtt-report-20261220-081000.zip
cargo run -p diagbundle -- unpack dtt-report-20261220-081000.zip /tmp/report
cargo run -p diagbundle -- check dtt-report-20261220-081000.zip
```

`summary` prints the report's title, description and versions as the app wrote them,
the camera's versions, temperatures, card, services that restarted, per-log line
counts, the interesting lines and the last lines of each log; `unpack` extracts with safe paths; `check` exits 1 and names the
lines if the current redaction rules would still change something (a leak, or a report made
with older rules). A zip from an issue is not trusted: control characters in it are printed as
escapes (`\u{1b}`), so a log line can not drive the terminal.

## Trying it on a camera

On a release (or lab) image with this branch:

1. Boot, record for a few minutes, then `ls -la /mnt/mmc/.dtt-logs /run/dtt/log` (lab shell):
   `boot-NNNNN-00.log` grows every 30 s; `current.log` and `versions.json` exist; the card
   folder stays under 4 MiB after several reboots, and at most 8 boots are kept.
2. `grep -E '[0-9]{4}\.[0-9]{4},[NS]' /mnt/mmc/.dtt-logs/*` finds nothing; no line holds the
   hotspot passphrase, SSID or a full MAC address.
3. Kill a service (`kill -SEGV $(pidof recorderd)` on a lab image): its last lines and the
   supervisor's restart are on the card within ~10 s.
4. Pull the card while recording: recording goes on, the store moves to `/data/logs` (≤ 12
   writes an hour); put it back: cardv mounts it without "Card error".
5. In the app: Settings › System › Report a problem, include the camera, Collect. The preview
   lists `camera/…` files; *Save zip*; `diagbundle summary` and `diagbundle check` on a
   computer (check passes).
6. *Open GitHub issue*: the form opens with the fields filled; do not submit test issues to the
   public repository.
7. With "A800S live" used in the car once, the report holds `app/live.log`.
