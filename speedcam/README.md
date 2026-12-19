# speedcam: spoken speed-camera alerts

`speedcamd` tells the driver about speed cameras ahead, through the camera's own speaker, early
enough to slow down gently, and again at 200, 100 and 10 metres. The paired phone fetches the
camera list (for India from netbus.in, plus OSM), converts it and pushes it to camweb whenever it
changes (API.md §18); speedcamd reads what camweb stored. The screen shows the distance
(shell/README.md, "Speed camera ahead").

```
phone ──PUT /api/v1/speedcams (gzip JSON)──► camweb ──/data/speedcams/speedcams.bin──► speedcamd
phone ──PUT /api/v1/speedcams/voice────────► camweb ──/data/speedcams/voice.dttvoice──►    │
phone ──PATCH /api/v1/settings─────────────► camweb ──/data/speedcams/settings.json──►    │
GPS chip ─► mux /tmp/gps.sock (subscribe) ──────────────────────────────────────────►    │
                                   cardv ◄── /tmp/cardv_fifo: AoVol, audioplay ◄──────────┤
                                   shell ◄── /tmp/speedcam.sock: `speedcam` section ◄─────┘
```

On the camera it is the `speedcamd` applet of `dtt` (dtt/README.md), started by the supervisor
(`services.toml`): not critical, in the delayed tier (`/tmp/cardv_rec` + 5 s), nice 5, stopped
after 3 quick failures in a row. It never starts, stops or reconfigures cardv, and nothing it does
can stop recording or reset the board.

## Build and test

```sh
cargo test -p speedcam        # engine, index, speech, player, feed, and the whole service against perf's GPS simulator
cargo clippy -p speedcam --all-targets -- -D warnings
cargo run -p speedcam --bin speedcamd -- run --dir DIR --gps-socket SOCK --fifo FILE --ring-dir DIR --feed-socket SOCK
```

`dtt_core::speedcams` (list format, checks, stored file, settings, clip ids) and camweb's
`v1/speedcams.rs` (endpoints) have their own tests. The voice clips: voice/README.md and
`voicegen --set speedcam`.

## How it decides

Source: `src/engine.rs` (pure, tested with synthetic tracks), `src/index.rs`, `src/geo.rs`.

- **Index.** The list is kept as 12-byte records sorted by 0.01° cell (about 1.1 km); a search
  is one binary search per cell row within 1.5 km. 200,000 cameras are about 3.2 MB in memory
  and a search takes microseconds.
- **Ahead.** A camera counts when, for two fixes in a row: it is in front (bearing to it within
  30° of the course, or any bearing inside 60 m), within a lateral corridor of 30 m + 5° of the
  distance, closing at least half the speed over the last 0.9 s or more, and, when the list gives
  a bearing and it is not bidirectional, enforcing traffic heading within 45° of our course.
  It is dropped after 3 misses. Only the nearest such camera is announced; cameras within 60 m of
  it share its callouts (pairs on one pole, both carriageways).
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
- **GPS.** No fix, a void fix or a missing position: nothing is announced; 10 s without a valid fix
  forgets everything. Time is the process's monotonic clock, so an unset or jumping wall clock
  does not matter. The mux connection is dropped while there is nothing to do.

### Trade-offs

- **Parallel roads, service roads.** A camera watching the other direction is never announced
  when the list gives its bearing. One beside a parallel road in the same direction is the weak
  case: the corridor widens with distance (so a camera ahead on our own road is not lost to GPS
  error far out), so a camera on a road 40 m to the side is inside it beyond about 115 m. Its early
  warning and 200 m callout can be said; closer in it leaves the corridor and the 100 and 10 m
  callouts are not. A narrower far corridor would miss real cameras on curving approaches; the
  owner can turn off types that cause this most (`speedcam_types`).
- **Flyovers and underpasses.** GPS has no usable height here, so a camera on the road below or
  above, in the same direction, is announced. Asking for a bearing in the list is the main defence;
  the alternative (map matching) needs a road map on the camera.
- **Bends.** A camera more than 30° off the course (a sharp bend before it) is picked up only once
  the road straightens or within 60 m. The debounce (two fixes) costs 0.5–1 s at cardv's 2 Hz.
- **Jitter.** A fix jumping sideways can drop a camera for a fix; three misses are needed to forget
  it, and a said callout is never repeated in the same pass.

## Sound

The speaker belongs to cardv in Phase 1 (it opens MI_AO device 0 at its start). Findings, from
cardv's code and the stock boot log (offline, no camera access):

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

So speedcamd writes its sentence as one 16 kHz mono PCM WAV into a ring of four files under
`/tmp/dtt-speedcam`, sends `AoVol` (only when the level changes or every 300 s) and
`audioplay 1 <file>`, each one non-blocking write (no reader: nothing is sent, nothing waits), and
1.5 s after the sound puts back the stock speaker volume from cardv's settings store
(`Camera.Menu.ApkGetVol`), since `AoVol` is global. Only ring names can be sent: the names cardv
treats as commands (`Power_Off.wav` powers off, `Factory_reset_Please_restart_device.wav` resets
and reboots, `AOOpen`/`AOClose`) are refused by `player::safe_path`. Volume setting 0–100 maps
to `round((v − 100) / 3)` dB (70 → −10, the stock "Medium"); 0 plays nothing (screen only).

Speech comes from the speed-camera voice pack the phone pushes (`DTTVOX01`, 45 clips, about
550 KB in English; voice/README.md); the sequence is decoded from IMA ADPCM and joined with
90 ms gaps. Without a pack, a chime: two tones for the early warning and 200/100 m, three short
beeps for 10 m. Phase 2: recorderd owns the speaker and takes the same "say" requests.

## Files, settings, feed

All in docs/CONTRACTS.md "Speed cameras". speedcamd only reads `/data/speedcams/` (written by
camweb, re-read when a file changes, checked every 5 s), writes only its ring under `/tmp`, and
serves `/tmp/speedcam.sock` (0600) for shell: `status`, `subscribe`, section `speedcam`.

**Log.** One stderr line when a list, voice pack or setting is loaded, one per early warning
("speed_fixed ahead (Early { distance_m: 450 }, limit Some(60))") and one per camera passed after
an announcement (with its id), plus the first failure of each kind. Nothing goes to the activity
log (`/data/activity.jsonl`): that is recorderd's signed evidence log, and an alert is not evidence
of anything recorded. Nothing goes to the card.

**Idle.** With no list or alerts off it holds no GPS connection and wakes every 200 ms only to
check its files and feed. While driving: one fix every 0.5 s (cardv's 2 Hz), a grid search and a
few comparisons each.

**Memory.** About 3.2 MB for 200,000 cameras (16 bytes each in memory; the ids stay on flash),
plus the voice pack (about 0.55 MB) and a few hundred KB for one sentence.

## Open points

- **The mux.** `/tmp/gps.sock` exists only when cardv runs under `cardv-wrapper --gps-mux`
  (API.md §17.8), which is not yet on in the image; until then speedcamd idles. The socket is
  root-only (0600), so speedcamd runs as root. Proposal: the mux socket 0660 with a group
  (`gps`), and speedcamd as its own user in that group and `camweb`'s (to read `/data/speedcams`)
  and `cardv-ctl` (the FIFO and the settings store), with no capabilities.
- **List size.** 2 MiB gzipped holds about 140,000 cameras (14 bytes each gzipped, compact JSON),
  below the 200,000-camera limit. Enough for India today; raise the gzip limit if a list needs it.
- **On the camera** (none of this has run on one yet): that `audioplay` with a `/tmp` path plays
  while recording, whether `VoiceSwitch` or anything else gates it, the start latency (assumed
  0.4 s), that putting the stock volume back 1.5 s after does not cut the tail, that the clip and
  recording are unaffected, and the volume levels in a car.
