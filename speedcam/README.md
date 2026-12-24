# speedcam: spoken speed-camera alerts

`speedcamd` tells the driver about speed cameras ahead, through the camera's own speaker, early
enough to slow down gently, and again at 200, 100 and 10 metres. The paired phone fetches the
camera list (India from netbus.in, other countries from OpenStreetMap, tools/speedcamgen/README.md), converts it and pushes it to camweb whenever it
changes (API.md §18); speedcamd reads what camweb stored. The screen shows the distance
(shell/README.md, "Speed camera ahead").

```
phone ──PUT /api/v1/speedcams (gzip JSON)──► camweb ──/data/speedcams/speedcams.bin──► speedcamd
phone ──PUT /api/v1/speedcams/voice────────► camweb ──/data/speedcams/voice.dttvoice──►    │
phone ──PATCH /api/v1/settings─────────────► camweb ──/data/speedcams/settings.json──►    │
GPS chip ─► mux /tmp/gps.sock (subscribe) ──────────────────────────────────────────►    │
                    cardv boot:  cardv ◄── /tmp/cardv_fifo: audioplay ◄────────────────────┤
                recorderd boot:  recorderd ◄── /tmp/recorderd-audio.sock: play ◄───────────┤
                                 shell ◄── /tmp/speedcam.sock: `speedcam` section ◄────────┘
```

On the camera it is the `speedcamd` applet of `dtt` (dtt/README.md), started by the supervisor
(`services.toml`, and `services-recorderd.toml` in recorder switch boots with `--audio
recorderd`): user `speedcam`, no capabilities, not critical, in the delayed tier
(`/tmp/cardv_rec` + 5 s, or 20 s), nice 5, stopped after 3 quick failures in a row. It never
starts, stops or reconfigures the recorder, and nothing it does can stop recording or reset the
board. The GPS mux runs in both boot types (cardv-wrapper's thread with cardv, recorderd's own
with recorderd), on the same `/tmp/gps.sock`, so its feed is the same.

## Build and test

```sh
cargo test -p speedcam        # engine, index, speech, player (both outputs), feed, sim tracks, and the whole service against perf's GPS simulator
cargo clippy -p speedcam --all-targets -- -D warnings
cargo run -p speedcam --bin speedcamd -- run --dir DIR --gps-socket SOCK --fifo FILE --ring-dir DIR --feed-socket SOCK
cargo run -p speedcam --bin speedcamd -- run --dir DIR --fifo FILE --ring-dir DIR --stock-store FILE --feed-socket none --sim-track bench --volume-min
```

`dtt_core::speedcams` (list format, checks, stored file, settings, clip ids) and camweb's
`v1/speedcams.rs` (endpoints) have their own tests. The voice clips: voice/README.md and
`voicegen --set speedcam`.

## How it decides

Source: `src/engine.rs` (pure, tested with synthetic tracks), `src/index.rs`, `src/geo.rs`.

- **Index.** The list is kept as records sorted by 0.01° cell (about 1.1 km); a search is one
  binary search per cell row within 1.5 km. 50,000 cameras (the limit) are 1.0 MB in memory and
  a search takes microseconds.
- **Ahead.** A camera counts when, for two fixes in a row: it is in front (bearing to it within
  30° of the course, or any bearing inside 60 m), within a lateral corridor of 30 m + 5° of the
  distance, closing at least half the speed over the last 0.9 s or more, and, when the list gives
  a bearing, enforcing traffic heading within 45° of our course (for a bidirectional camera,
  the bearing or its opposite: a camera on the road we cross is not ours) and not on a road beside
  ours (next point).
  It is dropped after 3 misses. Only the nearest such camera is announced; cameras within 60 m of
  it share its callouts (pairs on one pole, both carriageways).
- **On our road** (`off_road_m`), when the list gives a bearing. A road that leaves the car at its
  course and passes the camera at the camera's bearing shows the camera between those two angles; what
  is outside them is a sideways offset. Smoothed over the fixes, more than 28 m + 2% of the distance
  is another road. So a parallel road is told from a bend, which the course alone cannot. Within 60 m
  of the camera it is not asked.
- **Passed.** Distance more than 50 m above the closest seen, growing by 15 m for two fixes, or
  behind us beyond 15 m. A passed camera is ignored until it is more than 300 m away or the car
  turns round (over 135°) with it ahead again.
- **Course.** RMC course over ground above 2 m/s, lightly smoothed; from the track (8 m moves)
  without it. Nothing is announced below 10 km/h.
- **Early warning**, once: due at `1.5 s × v + (v² − v_limit²) / (2 × 1.2 m/s²)`, at least 10 s of
  travel, limit 60 km/h when the list has none, at most 1 km; corrected for half a fix interval
  and 0.4 s of audio start. Said as "… ahead, in N metres" in 50 m steps from 250 m, with "Speed
  limit X" when known. The sentence (its real length, from the voice pack) must end 1 s before
  the 200 m mark: when the warning distance is too close for that (100 km/h towards a 60 km/h
  camera: due at 278 m, a 4.1 s sentence needs 342 m), it is said earlier, never dropped; only a
  warning that would then be beyond 1 km is skipped. Under 250 m due, the callouts are enough.
- **Callouts**: 200 m (if more than 140 m are left), 100 m (if more than 60 m), 10 m (if not yet
  5 m past), once each per pass. When one is due, larger ones not yet said are skipped. They wait
  for a previous sound to end only briefly (1.5 s, 0.3 s for 10 m), else they are skipped.
- **Too fast** (`speedcam_overspeed`, on by default). From where the early warning is due (at
  least 200 m) until the camera is passed, when the list has its limit: two fixes above the limit
  plus the tolerance (`speedcam_overspeed_tolerance`, default 5 km/h) turn the screen's badge red
  with the limit; 2 km/h below ends it. Said once per pass, after the 200 or 100 m callout, or alone
  when nothing else is due. The speed is the GPS speed, not the speedometer's (which reads a little
  high). It is about cameras only: the limits of other roads are not known here.
- **Rest reminder** (`src/rest.rs`, `speedcam_rest_reminder`, off by default). After 90, 120 or 180
  minutes of driving: "take a break", 60 s on the screen, again every 30 minutes. A pause up to 2
  minutes counts as driving; 15 minutes without driving start the count again. It waits while a camera
  is ahead. It needs no list and works with alerts off. The count is in memory only: a camera that
  loses power with the ignition starts from zero, also after a short stop.
- **GPS.** No fix, a void fix or a missing position: nothing is announced; 10 s without a valid fix
  forgets everything. Time is the process's monotonic clock, so an unset or jumping wall clock
  does not matter. The mux connection is dropped while there is nothing to do.

### Trade-offs

- **Parallel roads, service roads.** A camera watching the other direction is never announced
  when the list gives its bearing, and one beside a parallel road 45 m away or more is not either
  (`tests/drives.rs`, with 3 m of GPS noise). A road nearer than about 30 m (a service road, the
  local lanes of a motorway) cannot be told apart. A camera without a bearing (4 of 91 in Estonia, 19 of 284 in
  Slovenia, most of India's government records) has only the old corridor, which widens with distance: on a road 40 m to the side it is
  inside beyond about 115 m, so its early warning and 200 m callout can be said and the 100 and 10 m
  ones are not. The owner can turn off types that cause this most (`speedcam_types`).
- **Section control.** Each end (or each camera the map has) is announced as an average-speed camera with
  its limit. The average over the section is not measured, and nothing is said inside it.
- **Red-light cameras** are announced like the others, also at a green light: the camera cannot see it.
- **Flyovers and underpasses.** GPS has no usable height here, so a camera on the road below or
  above, in the same direction, is announced. Asking for a bearing in the list is the main defence;
  the alternative (map matching) needs a road map on the camera.
- **Bends.** A camera more than 30° off the course (a sharp bend before it) is picked up only once
  the road straightens or within 60 m. The debounce (two fixes) costs 0.5–1 s:
  the engine gets a fix every 0.4 to 0.5 s, also while another client makes the chip send 10 Hz
  (recorderd does).
- **Jitter.** A fix jumping sideways can drop a camera for a fix; three misses are needed to forget
  it, and a said callout is never repeated in the same pass.

## Sound

The speaker belongs to the recorder of the boot: cardv (Phase 1) or recorderd (the recorder
switch, docs/RECORDERD-VALIDATION.md G6). speedcamd never opens MI_AO itself. `--audio cardv`
(default, `services.toml`) or `--audio recorderd` (`services-recorderd.toml`, set by
os/board/a800s/recorder-services).

### Volume

The user's speaker volume (the stock *Speaker volume*, or recorderd's `speaker_volume`: 0/40/70/
100, Off/Low/Medium/High) rules: an alert is never louder than it, and `speedcam_volume` can
only make alerts quieter. With the speaker **off**, the alert is on the screen only, unless the
user turned on `speedcam_speak_when_speaker_off` ("Speak alerts with the speaker off", default
off; owner, 20 Dec 2026): then it is spoken at the quietest speaker step, 40 (the stock Low,
−20 dB; `SPEAKER_OFF_VOLUME`), or `speedcam_volume` if lower. With the speaker on, the setting
changes nothing. It is about speed-camera alerts only: speedcamd never changes the user's
speaker setting, and no other sound is made louder (but see the cardv note below).

| Speaker | `speedcam_speak_when_speaker_off` OFF | ON |
|---|---|---|
| Off | screen only | `min(speedcam_volume, 40)` |
| Low/Medium/High | `min(speedcam_volume, speaker)` | the same |
| Unknown (cardv store unreadable) | screen only | screen only |

`player::cardv_level` and `player::recorderd_level` hold the decision, with their tests.

### cardv boots

Findings, from cardv's code and the stock boot log (offline, no camera access):

- **Through cardv's FIFO, yes.** `audioplay <prio> <path>` queues a WAV (priority 0–2; above is
  dropped; the same path already queued is not added twice); the stock UI used it for button clicks
  (`hand fifo =audioplay 1 /customer/audio/Button.wav` then `ApkSpeakerOn on!`, 25 times in the
  stock log while recording). `AoVol <dB>` sets the volume of every cardv sound; −100 is "off" and
  `ApkAddSound` then drops sounds (`… but volume off` in DTT boot logs). It needs cardv's audio-out
  enabled, which its log shows (`Init Ao success`).
- **A second MI_AO user: no.** cardv holds device 0 from boot; opening it again from another process
  is untested and could disturb cardv. Rejected.
- **ALSA/OSS: none.** No sound major in `/proc/devices`; only `/dev/mi_ao` and `/dev/mi_ai`.
- **Format.** The stock prompts are 16 kHz mono 16-bit PCM WAV, and cardv starts playback at
  16 kHz.

- **One command per read.** cardv acts on the first line of each read of its FIFO only. On the
  camera (20 Dec, cardv boot, `--volume-min`), `AoVol -33` and `audioplay` written back to back
  reached cardv in one read twice out of four: it set the volume and never played the sound
  (docs/CAMERA-ISSUES.md R15). Each `AoVol` also makes cardv queue its own volume sound.

So speedcamd writes its sentence as one 16 kHz mono PCM WAV into a ring of four files under
`/tmp/dtt-speedcam` and sends `audioplay 1 <file>`: one line in one non-blocking `write()` (no
reader: nothing is sent, nothing waits). The file is deleted 1.5 s after the sound's estimated
end (tmpfs is size-limited). Before each alert it reads the stock *Speaker volume* from cardv's
settings store (`Camera.Menu.ApkGetVol` in `/tmp/cgi_config.bin`: OFF, VOL4 −20 dB, VOL7 −10 dB,
VOL10 0 dB). OFF, or a store it cannot read: nothing is played, the screen still shows the
alert (OFF with `speedcam_speak_when_speaker_off` on: the `AoVol` path below). Else the alert plays at the lower of `speedcam_volume` (`round((v − 100) / 3)` dB:
70 → −10, the stock "Medium") and the stock level, the same rule as recorderd's: cardv plays
at the stock level, so the samples are scaled down by the difference (`player::scaled`).
`AoVol` is never sent in normal use.

The exceptions are the stock speaker OFF with `speedcam_speak_when_speaker_off` on, and the
lab bench (`--volume-min`) with it OFF (or unknown), where cardv would play nothing: `AoVol
<level>` (−20 dB, or `speedcam_volume`'s if lower; the lab's −33) goes alone, speedcamd waits
until cardv has read it (the FIFO's unread count, `FIONREAD`, back to 0, and at least 200 ms;
no read within 1 s: no sound), then sends the `audioplay`, and puts the stock level back 1.5 s
after the sound (read again then, so a speaker the user turned on meanwhile stays on; the level
it had if the store cannot be read). An alert while cardv is still at that `AoVol` sends no
second one. With the speaker on, both are scaled like any alert.

`AoVol` is cardv's volume for every sound it plays, so for the few seconds of an alert spoken
with the speaker off anything else cardv plays (a button click) is heard at that level too, and
each `AoVol` makes cardv queue its own volume sound (CAMERA-ISSUES R15). Not yet checked on the
camera for this setting: whether that volume sound is heard before the alert.

Only ring names can be sent: the names cardv treats as commands (`Power_Off.wav` powers off,
`Factory_reset_Please_restart_device.wav` resets and reboots, `AOOpen`/`AOClose`) are refused by
`player::safe_path`.

### recorderd boots

There is no cardv, so no FIFO. recorderd plays the alerts through MI_AO (docs/RECORDERD-VALIDATION.md
G3) on the interface below (`recorderd run --audio-socket`, `recorderd/src/speaker.rs`). If the
socket is not there, the connection fails, speedcamd logs `cannot play through recorderd: …
alerts on the screen only` once, and the screen badge works as in a cardv boot. No ring files are
written in this mode.

#### recorderd audio socket (recorderd, G3)

- **Socket** `/tmp/recorderd-audio.sock`, a Unix stream socket served by recorderd, mode 0660,
  group `dtt-audio` (speedcamd's user is a member; nobody else needs it yet). A socket of its own,
  not an op on `/tmp/recorderd.sock`: that one carries `settings_patch`, `delete` and `action`,
  which an alert service must not be able to reach (and it is 0600 root today).
- **Request**, one per connection: one JSON line (at most 256 bytes) followed by exactly `bytes`
  bytes of WAV:
  ```json
  {"op":"play","volume":70,"bytes":131116}
  ```
  `volume` 1–100 on the `speedcam_volume` scale (100 full, 70 the stock Medium, 40 Low, 1 the
  lowest). The WAV is RIFF/WAVE, PCM s16le, mono, 16,000 Hz (`speech::wav`: 44-byte header),
  at most 524,288 bytes (16 s). Optional `"force": true`: play even when the speaker is off,
  at `volume`. speedcamd sends it in the lab (`--volume-min`), and with
  `speedcam_speak_when_speaker_off` on as a second request, only after a `speaker_off` reply,
  at 40 or `speedcam_volume` if lower (`player::recorderd_level`).
- **What recorderd does**: queues it behind whatever is playing (its own prompts or an earlier
  `play`), at most one waiting; plays it at the lower of `volume` and its own speaker volume
  setting (`speaker_volume`: 0, 40, 70 or 100; 0 refuses it unless `force`); never changes its
  own prompt volume; never touches recording, the clip's audio track or the mic.
- **Reply**, one JSON line, sent once the clip is queued (not when it ends):
  ```json
  {"ok":true,"duration_ms":4096,"volume":40}
  {"ok":false,"error":"speaker_off","message":"speaker volume is off"}
  ```
  `volume` is the level applied. Errors: `speaker_off` (speedcamd shows the badge only and
  says `speaker off` on the feed, or retries with `force` as above), `busy` (one already waiting), `bad_clip` (not the format
  above, or too long), `invalid_value` (bad JSON, unknown op, volume out of range),
  `unavailable` (audio out not open). speedcamd waits at most 2 s for the reply.
- **Test**: `player::tests::recorderd_audio_socket` and
  `daemon::tests::bench_run_through_recorderd_at_the_lowest_volume` run against a stand-in.

### Speech

From the speed-camera voice pack the phone pushes (`DTTVOX01`, 89 clips, 0.93 to 1.39 MB;
voice/README.md); the sequence is decoded from IMA ADPCM and joined with 90 ms gaps.
The early warning's parts are joined in the pack's `order` (`speech::clips_in`): English
"Speed camera ahead" "in 450 metres." "Speed limit 60."; Hindi, distance first, "साढ़े चार सौ
मीटर आगे" "स्पीड कैमरा।" "स्पीड लिमिट साठ।".
Without a pack, a chime: two tones for the early warning and 200/100 m, three short beeps for
10 m. A pack without `sc_over_limit` or `sc_rest` (the two optional clips) gives high-low-high-low for
too fast and three falling tones for the rest reminder.

## Guidance

The engine is navd's, the navigation add-on (navd/README.md): speedcamd asks it over its socket and
stays the one that speaks. Without the add-on camweb stores no route, so nothing here runs.

speedcamd also follows the route the phone sent and says the turns (`src/guide.rs`;
docs/NAVIGATION.md "Camera processes"), because it owns the speaker: one process, one queue.

- **No route: nothing.** One `stat` of `/tmp/nav/route.bin` at the 5 s file check. No thread, no
  pack, no open file, no GPS connection of its own.
- **A route** (the file appeared or changed): a worker thread ("nav", 256 KiB of stack) reads
  the route and hands it to navd, which opens the pack with its id in `/mnt/mmc/.dtt-maps` (32
  pages of 8 KiB kept) and follows with the fixes the daemon already gets. The main thread hands each fix over without
  waiting (one it has no time for is dropped) and gets back the `nav` section and the clip ids.
  The worker waits for navd, and navd for the card, so a slow or pulled card cannot delay a
  camera alert. navd gone: up to 10 tries, 1 s apart, then the section says `lost`.
  The GPS connection and the voice pack are held while a route is followed, as for alerts.
- **Who speaks first.** Camera callouts are never held back by guidance. A turn is said when the
  speaker is free and no callout is due before the sentence would end (the early warning's zone
  for a camera not yet announced, then the 200, 100 and 10 m marks). A turn that waited is said
  with its distance as it is now; too near for that, the manoeuvre alone; too near for that,
  nothing. "Route changed" and "arrived" are dropped after 12 s. The rest reminder waits for
  both. Known gap: a camera that first comes into range under about 200 m (a list reloaded on
  the way, a GPS fix that just came back) while a turn is being said loses that one callout.
- **Voice.** The clips are optional in a pack (`dtt_core::voicepack::GUIDANCE_CLIPS`): a
  sentence is spoken only when the pack has every clip of it, else one soft chime of two rising
  tones. Prompts play at the speed-camera volume; with that OFF the screen still guides.
- **The end.** Arrived: the worker and the pack are let go; the section stays `arrived` until
  the phone removes the route. The pack file gone or changed (looked at every 5 s by the
  worker: the card pulled, the pack removed), a page that fails its checksum, a read error, a
  route that does not fit, no pack with the route's id: state `lost`, one chime, the worker
  ends, and nothing is tried again until the route file changes. None of these can panic the
  daemon: the worker returns errors, and what it sends is the only thing the main thread reads.
- **Files** (CONTRACTS "Maps and the route"): `/tmp/nav-follow/route.bin` and `guidance.json`,
  in RAM, removed with the route. Nothing is written to the card or to flash.
- **Too fast at a camera without a limit.** While the car is on the route, the limit of the
  route's road from the map (when it has one) stands in for a camera whose list entry has no
  limit. Off the route, without a route or without a limit in the map: as before.
- **Log.** That guidance started (`guidance: a route to follow`), each prompt as
  `guidance: a prompt, 1.8 s: played`, and how it ended (`guidance ended: arrived`, or why it
  was lost). Never the turn, the road, the position, the pack's name or id.

**Cost** (estimates from the code, not measured on a camera; the `dtt` binary grew by
79,432 bytes, 46 KB gzipped, measured). Without a route: no memory, one
`stat` in 5 s. With a route: the thread's stack (256 KiB reserved, a few tens of KiB touched
unless a way back is searched), up to 256 KiB of pack pages, 4 bytes an edge for the route and
about 12 bytes an edge and 16 bytes a point of its line: about 0.5 MiB for a 100 km route, up
to about 6 MiB for the largest route camweb takes (50,000 edges). A fix: a walk over the few
hundred metres of line around the car, on the order of 0.1 M instructions, twice a second: well
under 0.1 % of one core. A wrong turn: the search for the way back, up to 4,000 edges (about
65–100 ms of one core, 176 KiB), and when that finds none a new route of up to 50,000 edges
(up to about 1 s of one core and 2–3 MiB for its duration), on the worker at the daemon's nice
5, plus whatever pages it needs from the card. One small file written to RAM a second.

## Files, settings, feed

All in docs/CONTRACTS.md "Speed cameras". speedcamd only reads `/data/speedcams/` (written by
camweb, re-read when a file changes, checked every 5 s), writes only its ring under `/tmp` (cardv
boots), and serves `/tmp/speedcam.sock` (0600) for shell: `status`, `subscribe`, section
`speedcam` (`voice` reads `off` while `speedcam_volume` is 0 or the last alert was silent
because the speaker is off).

**Log.** One stderr line when a list, voice pack or setting is loaded, one per announcement
(`say "200 m" at 205 m, 85 km/h, 1.7 s of speech: played (-20 dB)`, or `screen only
(speaker off)`) and one per camera passed after an announcement (its type and the closest
distance; never its id or place in the list, which is public and would show the route in a
problem report), plus the first failure of each kind. Nothing goes to the activity log (`/data/activity.jsonl`): that is
recorderd's signed evidence log, and an alert is not evidence of anything recorded. Nothing goes
to the card.

**Idle.** No helper processes. Two threads: main and GPS (a third while a route is followed, "Guidance"). With no list or alerts off, and no rest reminder, it holds no
GPS connection, the GPS thread is parked, the voice pack is not loaded, and the main thread
sleeps in `poll` until the 5 s file check or a feed client. With a list but no fix it is
connected to the mux and the GPS thread reads its lines; the main thread is woken only by the
first fix. While driving: one fix every 0.4 to 0.5 s (2 Hz with cardv; of recorderd's
10 Hz the GPS thread passes on every fourth), a grid search and a few comparisons each.

**Memory.** 20 bytes a camera in memory (the ids stay on flash): 1.0 MB at the 50,000-camera
limit, 25 KB for the 1,244 netbus.in cameras of today. While alerts are on the voice
pack's file is held open with only its header in memory (since 24 Dec 2026; before, all 0.55 MB of it);
it is read whole once, to check it, and one sentence takes a few hundred KB while it is said.

The matching, the too-fast warning and the rest reminder add 16 bytes per tracked camera (a handful at a
time), under 100 bytes for the clock, and a few comparisons per fix. With the rest reminder on and
no list, the GPS connection and the voice pack's header are held too.

Measured 20 Dec 2026, before those and with the whole pack in memory, under qemu-system-arm (Cortex-A7, the emulator kernel, the release `dtt`
multicall binary from the slot's ramfs; `/proc/PID/status`):

| State | VmSize (VSZ) | VmRSS | RssAnon | CPU |
|---|---|---|---|---|
| Idle: no list (the camera today) | 4,624 KB | 2,196–2,324 KB | 48 KB | 10 ms in 10 s |
| 50,000-camera list, alerts on, voice pack, no GPS mux | 6,180 KB | 4,260 KB | 1,600 KB | 0 in 10 s after loading |
| Bench run (`--sim-track bench --volume-min`) at sim 45 s | 5,056 KB | 3,416 KB (peak 3,672) | 628 KB | |

Most of the RSS is pages of the shared `dtt` binary (the slot's ramfs), not speedcamd's own.

## Defaults pending owner

Decided conservatively until the owner says otherwise:

- **Language**: the app's own (English when there is no voice for it) until the owner picks one of the
  eight in *Settings › Speed cameras › Alert voice*; the app pushes that pack.
- **Volume** (decided by the owner, 20 Dec 2026): the user's speaker volume rules. Alerts are
  never louder than it, and with it OFF (the stock default on a camera set up by the stock UI)
  the badge shows and nothing is played, unless the user turns on
  `speedcam_speak_when_speaker_off` (default off): then they are spoken at the Low level ("Volume"
  above). `speedcam_volume` (default 70) can only make alerts quieter. The lab flag
  `--volume-min` is the other exception, by hand, for a bench run.
- **List size**: at most 50,000 cameras and 2 MiB gzipped (16 MiB unzipped) per list
  (`dtt_core::speedcams::MAX_CAMERAS`, `MAX_GZIP_BYTES`, `MAX_JSON_BYTES`): 1.0 MB in
  speedcamd, a few MB for a moment in camweb while it checks a list, at most about 4 MB on
  `/data` with 64-byte ids. 40 times today's Indian list (1,244 cameras, 27 KB gzipped).
- **GPS socket**: least privilege. The mux socket is `root:gps` 0660 when the image has a `gps`
  group (perf::muxd, so in both boot types), else 0600 as before. speedcamd runs as user
  `speedcam` (groups `gps` for the mux, `cardv-ctl` for cardv's FIFO and settings store,
  `dtt-audio` for recorderd's audio socket), no capabilities; `/data/speedcams` is
  `camweb:speedcam` 2750 so it reads what camweb writes and cannot change it. perfd stays root
  (its own reasons, supervisor/README.md).

## Bench test

`speedcamd run --sim-track FILE|bench [--volume-min]` plays a recorded or synthetic track through
the whole pipeline (engine, speech, the recorder's speaker, the screen badge) with no GPS fix
needed, then exits. Lab only: by hand, with the service stopped first; never in a services file.
`bench` is the built-in track (`sim::bench_track`, the same as `bench/approach.track`): one
approach at 100 km/h to a fixed camera with a 60 km/h limit, slowing to 60 km/h from 300 m,
51 s. A track's `camera` lines replace the stored list for the run (alerts on, all types); the
voice pack and `speedcam_volume` come from `/data/speedcams`. Format: `src/sim.rs`.

On the camera (cardv boot; in a recorder switch boot add `--audio recorderd`):

```sh
dtt-supervisor ctl stop speedcamd
speedcamd run --sim-track bench --volume-min     # about 52 s, then it exits
dtt-supervisor ctl start speedcamd
```

Expected log (host run with the English pack; times ±0.5 s):

```
speedcamd: bench run: 103 fixes over 51.0 s, 1 track camera(s) through cardv, lowest volume (lab)
speedcamd: voice pack English · Kokoro Heart (1ec32ff5…)
speedcamd: sim 26.5 s: say "speed_fixed ahead, in 350 m, limit 60" at 364 m, 100 km/h, 4.5 s of speech: played (-33 dB)
speedcamd: sim 31.0 s: say "over the limit" at 241 m, 91 km/h, 0.4 s of speech: played (-33 dB)
speedcamd: sim 32.5 s: say "200 m" at 205 m, 85 km/h, 1.7 s of speech: played (-33 dB)
speedcamd: sim 37.0 s: say "100 m" at 111 m, 65 km/h, 1.8 s of speech: played (-33 dB)
speedcamd: sim 42.5 s: say "10 m" at 18 m, 60 km/h, 0.8 s of speech: played (-33 dB)
speedcamd: sim 44.5 s: passed a speed_fixed camera (closest 1 m)
speedcamd: bench run done: 5 announcement(s) played
```

Without a voice pack the early warning is the chime at about 300 m (sim 28 s). Without
`--volume-min` and the stock speaker OFF: `speaker off: alerts on the screen only, no sound`, and
`screen only (speaker off)` on each line. The shell's badge shows the distance from 1,000 m (sim
4 s) until the camera is passed.

## Open points

- **On the camera, cardv** (20 Dec, chimes, speaker OFF, `--volume-min`): `audioplay` with a
  `/tmp` path plays while recording, the clips record on, −33 dB is audible (+12 dB over a quiet
  room's floor on a phone next to the camera), and the sound starts within 0.1 s of the logged
  time. Two of four were lost to R15 (fixed since, not yet rerun). Still open: the rerun with
  speech, the scaled levels with the speaker on, and the volume levels in a car.
- **On the camera, recorderd boots** (20 Dec, chimes): the bench run with `--audio recorderd`
  played all four at the replied level, within 0.13 s of the logged time; the clips recorded
  on. Open: speech.
