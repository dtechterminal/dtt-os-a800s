# recorderd validation: the gate for replacing cardv

recorderd becomes the camera's default recorder only when every **gate** check below has passed
on the owner's camera. The stock `cardv` stays in the image as the fallback (gap G6). This file
is the plan; results go in docs/CAMERA-ISSUES.md (one row per finding) and in a results column
here once a turn has run.

Owner decisions this plan follows (19–20 Dec 2026):

- recorderd is the priority path to replacing cardv.
- The rear-picture checks wait until the end, when the camera is back in the car. They are
  marked **car, at the end** below. On the bench the rear input is dark (no rear camera), which
  checks the pipeline but not the picture.
- Power cuts on the real board are unclean resets, and the owner's budget has 1 left. They are
  an owner decision (V18). Until then the evidence is the simulated `tests/power_cut.rs`.

## Ground rules for every camera turn

- Camera access only with the coordinator's go, one agent at a time. Release it when done.
- **Never record into the card root.** The card holds the owner's footage. Every recorderd run
  uses `--sd /mnt/mmc/dtt-test/<run>/`. DTT_LAB_RECORDER boots use
  `/mnt/mmc/dtt-test/lab-recorder` (CAMERA-ISSUES R12: a recorderd from before the fix
  deleted 566 of cardv's clips, Event clips among them).
- Never restart cardv in a boot (R4). Never create burn-in regions in a boot where cardv ran
  (R8). A second MI start in one boot after recorderd crashed is not known to be safe (R5): a
  recorderd crash test ends with a reboot, not a restart (V6).
- Heat: log the SoC temperature (`TEMP_R`) and the battery NTC every 30 s. Abort above 95 °C
  SoC. Stopping to cool down is fine.
- Stream kmsg over a second SSH session (one reader of `/proc/kmsg` only). Save dmesg at the
  start of each run. On a kernel BUG or Oops: stop and report.
- End every turn with `dtt-supervisor ctl reboot` into the normal image. After each OTA boot,
  rename the `FW_*.bin` so none is left on the card. Confirm the recorder records after each
  reboot. Never the power key or a watchdog reset.
- Camera logs, clips and run directories stay in `~/a800s-dtt-build/` (off the repo).
- **Leave no lab files on the card.** Stock cardv counts files that are not its own and, past
  some amount, unmounts the card and records nothing ("Card_Other_Files.wav", "unmount ok1";
  CAMERA-ISSUES S13: about 600 MB of run33 clips and `FW_DR2800.bin.*` copies cost about 20
  minutes of recording over two boots). The threshold is not measured. Every turn plan ends
  with: pull the `dtt-test/<run>` directories to the Mac, delete them from the card, and keep
  at most `FW_DR2800.bin.final` and `FW_DR2800.bin.keep`. A run longer than a few minutes
  (V2, V4) is pulled and deleted before the next boot in which cardv records.

## Images and binaries

| Name | Build | Use |
|---|---|---|
| lab17a | lab access, `DTT_LAB_MI_TRACE=1`, `DTT_LAB_GPS_MUX=1` | cardv traced from boot (MI_AI, MI_RGN, SYS/SNR/VIF/VPE/DIVP) |
| lab17b | lab access, `DTT_LAB_RECORDER=1` | recorderd records instead of cardv; cardv never runs in the boot |
| final | lab access, no lab switches | the normal image every turn ends on |
| `dtt-lab/recorderd` on the card | `recorderd/build.sh` | the recorderd that lab17b's service and the manual runs use |
| recorder switch | every image from G6 on: `/usr/bin/recorderd` plus `/etc/dtt/services-recorderd.toml` | `recorder=recorderd` (and `sd=/mnt/mmc/dtt-test/<run>`) in `/data/recorder`, then reboot: recorderd is the service in a normal image (os/README.md "Recorder switch") |

## Checks

Gate = must pass before recorderd is the default. Where = bench (the camera on the desk, lab
access) or car.

| # | Check | How | Pass | Gate | Where |
|---|---|---|---|---|---|
| V1 | Start-up time and clip continuity | lab17b boot, the service records into `dtt-test/lab-recorder`. Read the "card recovery" and "recording" log lines. ffprobe every clip; compare each clip's last PTS with the next one's first | First frame recorded within 3 s of the bring-up's end. No PTS gap over 2 frame intervals inside a clip or across clip boundaries. `dropped_aus` 0. The first clip starts at the bring-up (no gap like run30's 18.8 s) | yes | bench |
| V2 | Multi-hour run | `recorderd run --sd /mnt/mmc/dtt-test/v2 --seconds 10800`, 2160p30 front, low stream, rear input, mic on, burn-in on | 3 h with no restart. Clip count = minutes recorded. Every clip decodes (`ffmpeg -v error -f null`). `dropped_aus` 0. RSS growth under 2 MB/h. Write latency p95 under 200 ms. CPU logged every minute. `activity_verify` ok | yes | bench |
| V3 | Heat | During V2: SoC and NTC every 30 s. Then the `heat` op steps 0→3→0 for 2 min each | SoC stays under 95 °C (abort rule). Each heat step changes the encoder rates as in the D18 table within 2 s, with no gap in the clip | yes | bench |
| V4 | Loop deletion on a nearly full folder | `--sd /mnt/mmc/dtt-test/v4 --sd-quota-mb 1024`: the quota makes the test folder look full without filling the card. Put stock-format sample files (copies of a stock clip header) in every category folder of the test folder first. Record 30 min | Oldest Normal sets go first, recorderd's and stock-format alike. Free space stays above the 64 MB floor. The Event, Photo, Parking and Lapse stock-format files and recorderd's Event clips are all still there. `sd.state` and `loop_ok` match. Nothing outside `dtt-test/v4` changes (md5 of a listing of the card root before and after) | yes | bench |
| V5 | Event lock from a G-sensor tap | The owner taps the camera, or the camera is tapped at the next visit. Until then use the `mark` op (MK) for the lock path; the impact path is covered by `tests/e2e_sim.rs` | An EV set in `Event` with `event_pre_s`/`event_post_s` around the tap. Manifest signed and verifiable. `recover`/`activity` entries. The loop never deletes it | yes | bench (owner tap) |
| V6 | Recovery after a clean stop and after a recorderd crash | Clean: SIGTERM to recorderd → `recorderd-clean.json` written → reboot → the next start logs "0 clips checked". Crash: `kill -9` recorderd mid-clip (recorderd only, never the board) → `ctl reboot` → the next start checks only the newest set and cuts its torn tail | Clean: start-up recovery scans 0 clips. Crash: the torn clip is cut back to its last fragment and plays; every older clip is unchanged (md5); stock-format files untouched | yes | bench |
| V7 | Live view to the app | App Home live view and camweb `/api/v1/live/front` with recorderd recording (needs G1) | Starts within 2 s; 10 min session; latency under 1 s; 4 viewers max; no gap in the recording while viewers come and go | yes | bench |
| V8 | The screen's live picture | The shell's live view with recorderd (needs G2): `video front`, `front+rear`, `off`. Then (R18), rear camera connected with a picture: open and close the menu 50 times (hold the menu open over 10 s at least 5 times), and cycle `video` through `off`, `front`, `front+rear`, `front+rear-high`, `rear` 200 times over the socket; `dmesg` must show no `output not finished` or `no wakeup event` for mod 14/15, `status` no `display.out.stall` | The picture shows within 2 s of boot-up recording; layouts switch; the panel never freezes (the clock and the menu move on the panel); recording unaffected | yes | bench (rear layout: car, at the end) |
| V8r | The rear full screen on the panel (`--display-rear`) | Rear camera with a picture. recorderd/README.md "Rear full screen on the camera display", steps 1–4: `hw-test --rear-display 50`; then a switch boot with `display_rear=on`, 50 `video rear` ↔ `video front+rear-high` toggles over the socket with the shell stopped, and 20 holds of PHOTO with the shell | Every switch answers ok in under 50 ms; `dmesg \| grep -c "output not finished"` and `no wakeup event` stay 0; `status` `display.out.rear` `ready`, `stalls` 0; the rear stream's fps and PTS gaps as without the rear preview; the rear fills the panel the right way up | no (`display_rear` stays off until it passes) | bench (rear camera on the desk) or car |
| V9 | Photos and stills | `action photo`; `still small/large` for front and rear | A 4K `PH…F.jpg` with the burn-in in `Photo/Front`; stills within 1 s, at most one encode per second per size | yes | bench |
| V10 | Settings | Every setting the app and the screen change (API.md §11; G5 lists them), each changed through camweb and the screen, then a reboot | Each applies (live or at the next start, as documented) and survives a reboot in `/data/recorderd.json`. The owner's current cardv settings carry over at the switch (G5) | yes | bench |
| V11 | Sounds | Start-up, record start/stop, event, photo and low-card prompts (needs G3) | Each prompt plays once at the set volume; the voice pack setting is honoured | yes, or a documented owner deferral | bench |
| V12 | Microphone | In V1, V2 and three separate lab17b boots: the clip's audio track and `/proc/mi_modules/mi_ai` `TotalReadFrmCnt` | Audio in every clip of every boot (R9 was intermittent) | yes | bench |
| V13 | Burn-in | lab17b boot (cardv never ran): stamp and logo on the front and rear main clips and on photos | Visible, correct time; `MI_RGN_AttachToChn` succeeds (R10); redraw CPU logged; no Oops | yes | bench (rear picture: car, at the end) |
| V14 | 1080p60 | `front_mode 1080p60` in the run's `--data` directory | 60 fps by PTS over 3 min; heat logged | yes | bench |
| V15 | GPS | GPS mux on, recorderd a client; perfd still gets its feed | Track in the GPS log and the burn-in; perfd unaffected | yes | bench (fix: car or window) |
| V16 | Coexistence | camweb, shell, netd, perfd, powerd, supervisor with recorderd as the service | No restarts in 3 h; camweb file list shows durations (A36); app pairing and downloads work; `open_files` refuses downloads of open clips | yes | bench |
| V17 | Rear picture | Real rear camera: picture, 25 fps, 30/30 bind and second DIVP parity, burn-in, PiP | Picture correct and stable; rear never below 15 fps | yes | **car, at the end** |
| V18 | Power cut | Owner decision (one unclean reset left). Until then: `tests/power_cut.rs` (every truncation class, playable result) | If run: every clip plays after the cut; recovery cuts only the open set | owner decision | car or bench |
| V19 | Fallback to cardv | (a) Switch on (`/data/recorder`), boot: recorderd records, `/data/recorder.attempts` is gone once it records (`/tmp/recorderd_rec`, about 13 s), so a power cut after that is no failure. (b) `kill -9` recorderd once it has settled: the supervisor reboots (no second MI start); the next boot is recorderd again. (c) Remove `/data/recorder`, boot. The crash-loop fall-back (2 boots without recording, or crashing before 120 s, then cardv) is covered by `supervisor/tests/recorder.rs`; on the camera only if a turn allows two short crash boots | (a) and (b) as described, no Oops; (c) cardv records; recorderd's clips stay readable by camweb and the app | yes | bench |
| V20 | Parking | powerd's parking signal (`power.parking`) with recorderd connected to powerd (G4) | Rates drop to the parking row of the D18 table; Event on a parking tap | yes, or a documented deferral (cardv is never told to park on this camera either) | car |
| V21 | Feed threads outlive channel restarts and MI errors | A lab image with `lab_restart_front=60,20,20` in `/data/recorder`, one boot of at least 8 min; then the same with `lab_restart_rear=60,20,20` (on the bench the rear delivers the decoder's dark picture); then the line taken out (recorderd/README.md "Forced restarts"). Read the `--lab-restart-…` log lines, the thread names, and `status` with `detail`. Not run on the camera yet (21 Dec 2026) | Every restart's line says when frames came again; none says `FAILED` or `NO frames`; the last line ends in `ok`. Every `venc-*` thread is there after the 20 restarts. `pipeline.feeds.<stream>.fed` goes on rising. `reopens` (20 or more if every restart killed the reader's descriptor), `duplicates`, `empty_wakes` and `pipeline.feed_errors` are written down per stream: a `feed_errors` value above 0 says an MI call failed around a restart, and the feed went on. No `recording_error` for a stream that came back within 2 s. ACCEPT unchanged in a boot without the line | yes | bench (a rear cable pull: car, at the end) |
| V22 | Incident hashing off the engine (S04) | Lab recorder boot at the default 45 Mbit/s front cap. MARK once a minute for 10 min (every set protected) with `recorderd live-probe --camera rear --seconds 600 --gap-ms 100` running. Read `status` with `detail` at the end, the `recorderd: manifest …` log lines and the `hasher` row of the thread table. Pull 3 Event clips with manifest and signature. Then: Format card right after a mark; Not an event and a delete of an Event clip while its hashing runs. Not run on the camera yet (21 Dec 2026) | `pipeline.engine.slow_inputs` 0 and the slowest step in `video/fragment` at most 80 ms (the S01 baseline should show 300 to 500 ms there if the estimate of the old cost is right). `pipeline.dropped` all 0; the ledger says `frames ok`. `pipeline.hasher`: `failed` 0, `live_share` at least 0.99 at the default caps this run uses, 45 Mbit/s front and 12 rear (also under ACCEPT), `max_held_bytes` at most `budget_bytes`. These two are for caps at which a front second fits the 8 MiB (up to 67 Mbit/s); from 68 Mbit/s a front fragment alone is larger, `max_held_bytes` may be that one fragment (up to 10 MB at 80 Mbit/s), a rear fragment that comes while it is held is read back, and no `live_share` figure is set for those caps (recorderd/README.md "A fragment larger than the 8 MiB"); written down: `fragments`, `whole_ram_bytes` against `ram_bytes`, the hasher's ms/s. `dtt_core::incident::verify` accepts each of the 3 clips, and each manifest line says `signed` at most 60 s after the close. The format succeeds (no `Formatting the card failed`). After Not an event and after the delete no `.manifest.partial`, `.json` or `.sig` of that clip is on the card, also 30 s later. ACCEPT unchanged | yes | bench |
| V23 | Live view from the feed threads (S05) | Lab recorder boot, recording 4K at the default cap, both viewers at once for 5 min: `recorderd live-probe --camera front --seconds 300` and `recorderd live-probe --camera rear --seconds 300`. Meanwhile MARK three times and one Library delete from the app. Then `status` with `detail` (`pipeline.live`, `pipeline.threads`, `pipeline.feeds`). The same run on the build before this stage (S04), both pairs of reports kept. Then the phone: the app's live view of each camera for 5 min over the hotspot, screen on, and once with the phone in its 30 Hz doze state; keep the `DttLive` session line of each (`adb logcat -s DttLive`). Not run on the camera or the phone yet (21 Dec 2026) | One criterion, the same for both cameras and for both builds, from live-probe's report: `arrival_gap_ms.p999` at most 2 × `frame_ms` and `gaps_over_3_frames` 0 (no interval over three frame periods: 100 ms at 30 fps, 120 ms at 25); `media_gaps` 0 and `end` `time`. The S04 build is expected to fail it with a once-a-second pattern in `worst_arrival_gaps_at_s_ms`; if it passes too, the stage's gain is not shown by this check, and that is written down. `pipeline.live.<camera>`: `published` equals `access_units` less what came before the first key frame; `waited` 0; `slow_viewers` 0; `deferred` and `work_ms` over the uptime written down. `pipeline.feeds.front_low.fed` equals `pipeline.live.front.access_units` (and `rear_main` for the rear). In the thread table `venc-rear-main` rises by at most 20 ms/s (at 1 GHz) against the S04 build. The ledger says `frames ok`; ACCEPT unchanged. On the bench the rear is the decoder's dark picture at about 18 kbit/s: its figures check the path, not the load. live-probe reads recorderd's socket on the camera: it does not show what the Wi-Fi link delivers. For that, the phone's `DttLive` lines of both builds are compared (`longest gap`, dropped frames): the new build is not worse, with the screen on and in doze | yes (socket criterion); the phone figures are a comparison, not a gate, until the app reports arrival gaps | bench; rear picture and Android Auto in the car, at the end |
| V24 | Fragments written with `writev`, no copy at the cut (S14) | Lab recorder boot, recording 4K at the default 45 Mbit/s front cap for 10 min, MARK twice. Then `status` with `detail` and `grep VmHWM /proc/$(pidof recorderd)/status`, then one card stall of 2 s with `VmRSS` read before it and 30 s after it. The same on the build before this stage (S05), both sets of figures kept. Pull the two newest closed clip sets and one Event set with manifest and signature. Then 5 abrupt resets (`reboot -f`) while recording, one of them within 2 s of a MARK, and the recovery lines of each next start. If the lab image offers a 60 fps front mode: 2 min in it with audio, for the two-call path. Not run on the camera yet (21 Dec 2026) | `pipeline.engine.steps.cut`: `max_ms` under 2 (the plan's estimate) and `over_5_ms` 0, against 30 to 45 ms expected of the S05 build, which has no such row: there `pipeline.engine.slowest` is read, if it names `video/fragment`. `pipeline.engine.steps.fragment.max_ms` under 5 is the plan's criterion; that step also holds the conversion of the key frame that made the cut due, so if it is over 5 with `cut` under 2, that is written down as the conversion's, not as this stage's. Written down: every step's `max_ms` and `over_20_ms` (the plan's budget from this stage on is no engine step over 20 ms). `pipeline.writer.writev`: at 30 fps `calls` equals `fragments` and `max_buffers` is at most 64 (with `writeback=kernel` in `/data/recorder`: since S15 the default paced write-back ends a call at every slice of 1 MiB, so there `calls` is about the megabytes written; V25); at 60 fps with audio `max_buffers` is over 64 and that stream's fragments take two calls each; `short` is written down (0 expected: a short write of a fragment is not an error, the rest goes with the next call). Clips: frame counts as the ledger says and `ffmpeg -v error -i X -f null -` prints nothing. Event clips: `dtt_core::incident::verify` accepts them and `pipeline.hasher.live_share` is at least 0.99 (the digests came from the buffers the write used). After each reset: recovery keeps every file up to its last synced fragment (at most 2 s lost), every kept clip plays, protected clips' manifests verify. `VmHWM` at least 8 MB under the earlier build's (the plan's figure). Written down for both builds and not judged, because they depend on glibc's mmap threshold, which moves at run time (recorderd/README.md "Fragments: one `writev`, no copy at the cut"): the minor faults a second of the main thread (the engine) and of each `venc-*` thread in `pipeline.threads`, and `VmRSS` before a 2 s card stall and 30 s after it (`lab_card_stall`; the freed sample buffers go back to malloc's heap, not to the kernel). ACCEPT unchanged | yes (the cut, the clips, the resets); `VmHWM` and the fault counts are comparisons | bench |
| V25 | Write-back paced by the card writer, dirty limits in bytes (S15) | Lab image with the recorder switch, the card as it is (98 % full). ACCEPT with the `dd` load four times, a reboot before each (the writer's maxima are kept since its start), with these lines in `/data/recorder` beside `recorder=recorderd`, the run's `sd=` and `lab_card_stall=on`: **A** nothing more (paced, 2 MiB and 6 MiB); **B** `writeback=kernel` (the recorder of before S15: kernel, ratios 5 and 20); **C** `writeback=kernel` and `vm_dirty=bytes`; **D** `vm_dirty=ratio` (paced with the ratios). Then A and B once without the `dd`. Kept of each run: the launcher's line `recorderd: write-back …; vm.…` and recorderd's `recorderd: write-back …` from the log, `status` with `detail` before and after (`pipeline.writer.writeback`, `.vm`, `.write`, `.sync`, `.slowest_by_kind`, `.max_bytes`, `.slow_ops`, the ledger), `sd.state` through the run, and `grep -E '^(Dirty\|Writeback):' /proc/meminfo` once a second through two of the `dd` windows. If A drops frames in the `dd` minutes: once more with `vm_dirty=1536,4608` and once with `vm_dirty=3072,12288`, to see which way the limit has to move. Apart from the stage, by hand in one run of A, for the syncs of 5 to 6.5 s: `echo 500 > /sys/block/mmcblk0/queue/iosched/write_expire` (the `deadline` scheduler's wait before it serves a write it has passed over, 5000 ms by default), and `pipeline.writer.slowest_by_kind.sync` and `.journal` against the run without it. And in run B, for what the 29.4 s were: once a second through a `dd` window, `cat /proc/$(pidof recorderd)/task/*/wchan` beside the threads' names (`comm`), for where the `card-writer` thread sleeps (`balance_dirty_pages` is the dirty limit; a wait for a buffer under `fat_alloc_clusters` is the allocation table). Not run on the camera yet (21 Dec 2026) | The settings are what was asked: in A `writeback.mode` is `paced`, `vm.dirty_bytes` 6291456, `vm.dirty_background_bytes` 2097152 and both ratios 0; in B `kernel`, the ratios 20 and 5 and both byte values 0. In A and D `writeback.max_held_bytes` is at most 2097152 and `wait_errors` 0; in B and C `writeback.wait.n` is 0 and `max_held_bytes` 0. With the `dd`, A against B (B is expected to repeat 21 Dec: thousands of frames dropped at the card writer, a `write` of many seconds): in A no frame dropped by the card writer in the `dd` minutes (`ledger.streams.<stream>.dropped_by.writer` does not rise), `slowest_by_kind.write` under 2,000 ms, `writer.max_bytes` under its 32 MiB budget, and `Dirty` + `Writeback` in `/proc/meminfo` stay near 6 MiB (some overshoot is the kernel's) where B's go to tens of MB. The stalls of 1 s and 2 s lose nothing, as before. Without the `dd`, A is not worse than B: 0 frames dropped, `sd.state` never `slow` where B's was not, and the card writer's busy time (`write.n` × `write.mean_ms` + `sync.n` × `sync.mean_ms`, over the run's seconds) within a tenth of B's; `writeback.slice` stays short (p99 at most 50 ms: a slice's `writev` is a copy of 1 MiB; anything long is time inside `write`, asleep at the dirty limit or finding free clusters), and what a fragment waits for the card is in `writeback.wait`. Written down and not judged: C and D (D is expected to be the worst with the `dd`: the recorder holds 2 MiB of a queue the `dd` may fill with 36 MB), `writeback.slice` and `.wait` of every run, `slow_ops` (a paced front fragment is over 150 ms as a rule), the hand run with `write_expire`. A front-only bench run does not show the worst case: with the rear camera the recorder needs about 1.5 MB/s more of the card | yes: A against B with the `dd`, and A without it; C, D and `write_expire` are comparisons | bench; with the rear camera in the car, at the end |

## ACCEPT: the scripted worst-case run

One run that every stage of the pipeline restructure repeats, so a change is judged against the
same load and the same table. The script is a lab helper off the repo
(`~/a800s-dtt-build/lab/stress-r20.sh`, on the Mac); it runs on the camera over SSH, beside the
recorder of a lab boot. **Not run on the camera yet** (21 Dec 2026): only against a stand-in.

For 30 minutes:

- a live viewer on each camera the whole time (`recorderd live-probe`);
- MARK every 60 s;
- a card write load in a 10 s window of every minute (`dd` with `conv=fsync`, 64 MiB at a time,
  into `/mnt/mmc/dtt-test/stress`);
- a closed front clip read to `/dev/null` every 5 minutes, as a download stand-in;
- card stalls of 1 s, 2 s and 2.5 s at known times, in minutes with no clip read: the card
  writer holds one write for that long (`lab_card_stall`, recorderd/README.md "Card stall on
  request"). The `dd` load stalls the card too, but for a time nobody chose, so it cannot say
  how long a stall is ridden through.

It prints the frame ledger of the run per stream, the encoders' bit rates, the pipeline deltas,
the card writer's `write` and `fdatasync` times, each stall's outcome and both live-probe
reports, then `ACCEPT PASS` or `ACCEPT FAIL` with the reasons. It fails when:

- the front main stream averaged under 40 Mbit/s (a still scene does not load the card path;
  point the camera at something that moves, or at a screen playing video);
- a frame was lost outside the stall windows, or a stall of 2.2 s or less lost one, or a frame
  is unaccounted for (the 2.5 s stall is past what the pipeline must ride through: its drops
  are counted and shown, not judged). A lost frame is any of these, each read as the rise
  between two status replies with `detail`:
  - a stream's `dropped` or `unaccounted` (`pipeline.ledger.streams.<stream>`);
  - a frame the encoder left out before the feed got it (`pipeline.feeds.<stream>.pts.missing`,
    or `seq.missing` where the encoder numbers its frames). No stream's `dropped` shows
    these, and it is how a reader that falls behind the encoder's ring loses frames;
  - a gap in the presentation times of what went into the files
    (`pipeline.ledger.streams.<stream>.file_pts.gaps`);
  - the recorder's own count (`pipeline.ledger.lost`), and a `frames LOST` line it printed
    (`pipeline.ledger.lost_lines`) that the stalls do not explain: at most two lines for a
    stall that lost frames (its window is under 30 s, the ledger's period is 30 s), and one
    for frames lost just before the run.

  Until 21 Dec 2026 only the first of these failed a run: a made-up run with 45 frames left
  out at the encoder, `pipeline.ledger.lost` 45 and two `frames LOST` lines passed.
  The recorder does not judge gaps while the frame rate is lowered (a heat step, parking), and
  its ledger line then says `frame rate lowered, not judged`. What the run's lines say that of
  is counted and noted, not judged; a run whose collected log does not have those lines is
  judged on the counters alone;
- a stall was not taken, a mark failed, the front viewer ended early, the recorder restarted,
  or the run's files are still on the card.

Rules that go with it:

- **Front-only on the bench.** The bench has no rear camera, and the table says so in its first
  and last line. The owner requirement (no dropped frames, both cameras, worst case) is not
  met by any bench run: it needs one ACCEPT with the rear camera connected, in the car, before
  a stage is called done for it.
- The recorder must take card stalls: a `DTT_LAB_RECORDER=1` image, or `lab_card_stall=on` in
  `/data/recorder` of a lab image with the recorder switch (os/README.md). No other image's
  recorder takes them.
- The debug image's log daemon copies every second during the run (`SDLOG=fast`, the
  default), as a test wants it; `SDLOG=stop` and `SDLOG=run` (every 5 s) are the other two
  arms of the comparison in os/README.md "Debug image".
- Only the `dd` file is on the card, and it is deleted; the rest is in `/tmp/accept` and comes
  to the Mac. The marks' Event clips are moved back to Normal afterwards (`not_event`):
  30 marks protect about 11 GB that the loop would never delete.
- The longest `write` and `fdatasync` are kept since the recorder's start: reboot before a run
  whose maxima are to be compared. `stress-r20.sh --compare RUN_A RUN_B` prints two runs' writer
  times side by side.
- The verdict has a check of its own, on the Mac and without a camera:
  `stress-r20-selftest.sh` beside the script makes up eleven runs (nothing lost; frames dropped,
  left out by the encoder, or missing from the files, outside the stalls and inside the 1 s
  one; losses in the 2.5 s stall only; a lowered frame rate with and without the recorder's
  lines; frames lost just before the run) and compares each `ACCEPT PASS` or `ACCEPT FAIL`
  with what it should be. It says nothing about a real run.

## Order of camera turns

1. **lab17a trace boot** (cardv's MI_AI and MI_RGN setup) followed by a lab17b boot (mic first,
   then the burn-in fix 625f9c2, then 1080p60 c5598eb). Ends on the final image.
2. **Validation turn 1** (lab17b, bench): V1, V6 clean, V12, V13, V14, V9, V4.
3. **Validation turn 2** (lab17b, bench): V2 with V3 inside it (3 h), then V6 crash.
4. After G1–G6 land: **validation turn 3**: V7, V8, V10, V11, V16, V19.
5. **In the car, at the end**: V17, V15 fix, V20, V5 tap if not done, V18 if the owner agrees.

## Parity gaps that block the switch

Estimates are engineering days offline plus the camera turns needed to prove them.

| # | Gap | Today | Work | Estimate |
|---|---|---|---|---|
| G1 | Live view source for the app | camweb remuxes cardv's RTSP stream (`live/rtsp.rs`). recorderd already serves API.md §7 live frames on its socket (framed mode, op `live`) | camweb relays recorderd's frames unchanged when recorderd is the recorder. **Done offline**: `camweb -recorderd-live /tmp/recorderd.sock` (tested against a stand-in recorderd); the recorderd service's camweb line must pass it (G6) | V7 |
| G2 | The screen's video layer | cardv drives MI_DISP; the shell draws on fb0 above it. recorderd has the `video` op and the `VideoOut` trait, but no SigmaStar implementation, so the panel shows the shell without a picture | MI_DISP setup and binds from the low streams (VPE port 2, rear DIVP) for the layouts; DISP is shared with fb0, so trace cardv's MI_DISP calls first (the MI_DISP, MI_VDISP and MI_PANEL hooks are in `tools/mitrace`; needs a lab17a-style trace boot) **Done (front)**: `run --display` with cardv's chain from trace1 (`hal/sigmastar/display.rs`). sw2: the splash is gone (DISP owns the panel), DISP takes 30 fps from DIVP 14, `video front` binds the preview in; the shell is opaque when stationary. sw3 (f908295, daylight): the S23 camera app's view of the panel matches the clip frame from the same second in framing and orientation (not mirrored or rotated), with no stamp (the preview path; burn-in is on the encoded stream only). Open: the rear and picture-in-picture layouts (need a rear camera to trace). Not cosmetic: with `video off` VDISP had no input, and in the car (boot 139) the panel froze for as long as the menu stayed open (CAMERA-ISSUES R18); the preview is now bound at start and never unbound by a layout change | 2 days + 2 turns |
| G3 | Sounds (MI_AO) | cardv plays the stock prompts. recorderd plays nothing; camweb stores voice packs (`dttvoice`) but nothing plays them. speedcamd's alerts are on the screen only in these boots | MI_AO player in recorderd: IMA ADPCM decode, the catalog's triggers, volume and mute settings; trace cardv's MI_AO setup (hooks in `tools/mitrace`, same trace boot as G2). Also serve `/tmp/recorderd-audio.sock` (`play`, 0660 `dtt-audio`) for speedcamd, exactly as speedcam/README.md "recorderd audio socket" and CONTRACTS "Audio, recorderd boots" define it **Done for speedcamd**: `run --audio-socket` (`src/speaker.rs`, MI_AO as trace1 with the GPIO 8 amplifier, `hal/sigmastar/sound.rs`), setting `speaker_volume` (camweb carries `ApkGetVol` over, also on cameras migrated before it). Camera (switch boot, f908295): the speedcamd `--volume-min --audio recorderd` bench played its 4 announcements at −33 dB (chimes; no voice pack in `/data/speedcams`). An S23 next to the camera recorded each one, 0.03–0.13 s before the logged time, at +10 to +12 dB over the room floor; the tones were exact (880/1320 Hz, 3 × 1760 Hz) and unclipped. Clips recorded on with no gap; the amplifier was off afterwards. Open: speech from a voice pack through the socket, the voice prompts (`say`, IMA ADPCM, the catalog triggers) and the shell's sounds | 2 days + 1 turn |
| G4 | Parking and powerd | recorderd maps powerd's `parking`/`acc` and heat steps, but the lab service starts it without `--powerd` | Pass `--powerd /tmp/powerd.sock` in the recorderd service. **Done** for the lab recorder service (`dtt-lab-recorderd`); test in the car | car |
| G5 | Settings store | camweb's settings read and write cardv's nvconf store (A42, saved to flash by cardv-wrapper, A43). recorderd keeps its own `/data/recorderd.json` (`settings_get`/`settings_patch`) | **Done offline** (camweb `-recorderd`, camweb/README.md "recorderd as the recorder"; the switch's services file passes it): settings, actions, moments, Not an event, deletes, stills, the time zone and the status sections go to recorderd; the owner's nvconf values carry over once; `factory_reset` resets recorderd's settings (action `reset_settings`). Left: recorderd's events (`clip_saved`, `moment_marked`) still come from camweb's card scan, not recorderd's `subscribe`; downloads use camweb's growing-file check, not `open_files`; the shell's settings pages use recorderd's ids when camweb answers with them (clip length, the speed/place and logo burn-in; the front mode already did) | V10 |
| G6 | Service switch and cardv fallback | The normal image runs cardv; recorderd only in lab images, from the card | **Done offline**: `/usr/bin/recorderd` in every image; the recorder switch (`/data/recorder`) runs `services-recorderd.toml`, made at build time from `services.toml`; the `recorderd` service starts once per boot and reboots on exit (`reboot_on_exit`, R5); 2 boots in a row in which it does not settle (120 s) fall back to cardv (supervisor/README.md "Recorder switch") | V19 |
| G8 | Card hot-plug | cardv mounts the card itself, also when it is inserted after boot | `dtt-recorderd` mounts the card once at start (20 s); a card inserted later is not mounted, and a removed card is not unmounted cleanly. Needs an mdev hook or a recorderd-side mount watcher **Done offline**: mdev's hook `dtt-card-hotplug` mounts a card inserted later at /mnt/mmc and lets a removed one go, only in a switch boot (`/run/dtt/recorderd-boot`); recorderd's card watcher turns the mount changes into `SdInserted`/`SdRemoved` within 1 s. Open: a card swap on the bench | 0.5 day + bench |
| G7 | Rear parity | rear bound 30/30 into one DIVP; cardv binds into DIVP 1 and 4 (R7 notes) | Match cardv's rear binds | 1 day + car |

Not gaps (recorderd already does them): stills and photos (`still`, `action photo`), Event lock
and Incident manifests, GPS mux and the perfd feed, heat steps, the shell's status feed
(`/tmp/recorderd.sock`, which stockbridge serves for cardv today), clip naming and folders,
and loop deletion under the owner's rules (R12).
